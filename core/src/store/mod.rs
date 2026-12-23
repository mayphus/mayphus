mod memory;
mod messages;
mod rsi;
mod timers;

pub use memory::{
    memory_recall_score, memory_recall_score_tiered, normalize_memory_tier, MemoryRecord,
    MEMORY_PRUNE_MIN_SCORE, MEMORY_VOICE_MIN_SCORE,
};
pub use messages::{MessageSyncRecord, ThreadMessage};
pub use rsi::{
    compute_friction_score, EpisodeInput, EpisodeRecord, EvolutionRecord, NewEvolutionRecord,
    RevStats,
};
pub use timers::TimerRecord;

pub(crate) use crate::node::now_unix_ms as now_ms;
use memory::prune_decayed_memories_conn;
use rusqlite::{params, Connection};
use std::path::Path;
use std::sync::Mutex;

pub struct NodeStore {
    conn: Mutex<Connection>,
}

impl NodeStore {
    pub fn open(data_dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
        let db_path = data_dir.join("mayphus.db");
        let conn = Connection::open(&db_path).map_err(|e| e.to_string())?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA busy_timeout=3000;
             PRAGMA wal_autocheckpoint=100;
             PRAGMA journal_size_limit=524288;
             CREATE TABLE IF NOT EXISTS messages (
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               thread_id TEXT NOT NULL,
               role TEXT NOT NULL,
               text TEXT NOT NULL,
               created_at_ms INTEGER NOT NULL,
               sync_key TEXT
             );
             CREATE INDEX IF NOT EXISTS idx_messages_thread ON messages(thread_id, id);
             CREATE INDEX IF NOT EXISTS idx_messages_thread_ts ON messages(thread_id, created_at_ms, id);
             CREATE TABLE IF NOT EXISTS devices (
               token TEXT PRIMARY KEY,
               node_id TEXT NOT NULL,
               name TEXT NOT NULL,
               device_kind TEXT NOT NULL,
               created_at_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS bus_frames (
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               kind TEXT NOT NULL,
               sender TEXT NOT NULL,
               payload TEXT NOT NULL,
               created_at_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS memories (
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               note TEXT NOT NULL,
               norm_key TEXT NOT NULL UNIQUE,
               source TEXT NOT NULL DEFAULT 'runtime',
               created_at_ms INTEGER NOT NULL,
               deleted_at_ms INTEGER,
               last_seen_ms INTEGER NOT NULL DEFAULT 0,
               hits INTEGER NOT NULL DEFAULT 1,
               strength REAL NOT NULL DEFAULT 1.0,
               tier TEXT NOT NULL DEFAULT 'working'
             );
             CREATE TABLE IF NOT EXISTS kv (
               key TEXT PRIMARY KEY,
               value TEXT NOT NULL,
               updated_at_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS episodes (
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               brain_rev TEXT NOT NULL,
               node_id TEXT NOT NULL,
               user_text TEXT NOT NULL,
               assistant_text TEXT NOT NULL,
               tools_json TEXT NOT NULL DEFAULT '[]',
               tool_errors INTEGER NOT NULL DEFAULT 0,
               reflex_id TEXT,
               interrupted INTEGER NOT NULL DEFAULT 0,
               latency_ms INTEGER NOT NULL DEFAULT 0,
               friction_score REAL NOT NULL DEFAULT 0.0,
               created_at_ms INTEGER NOT NULL,
               sync_key TEXT
             );
             CREATE INDEX IF NOT EXISTS idx_episodes_rev ON episodes(brain_rev, id);
             CREATE INDEX IF NOT EXISTS idx_episodes_ts ON episodes(created_at_ms);
             CREATE TABLE IF NOT EXISTS evolution_archive (
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               parent_rev TEXT NOT NULL,
               candidate_rev TEXT NOT NULL,
               layer TEXT NOT NULL,
               trigger_summary TEXT NOT NULL,
               proposal TEXT NOT NULL,
               snapshot_before TEXT NOT NULL,
               eval_passed INTEGER NOT NULL,
               eval_report TEXT NOT NULL,
               status TEXT NOT NULL,
               baseline_friction REAL NOT NULL DEFAULT 0.0,
               post_friction REAL,
               created_at_ms INTEGER NOT NULL,
               updated_at_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_evo_status ON evolution_archive(status, id);
             CREATE TABLE IF NOT EXISTS timers (
               id TEXT PRIMARY KEY,
               kind TEXT NOT NULL,
               label TEXT NOT NULL,
               fire_at_ms INTEGER NOT NULL,
               duration_ms INTEGER NOT NULL DEFAULT 0,
               status TEXT NOT NULL DEFAULT 'active',
               node_id TEXT NOT NULL,
               created_at_ms INTEGER NOT NULL,
               updated_at_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_timers_status_fire ON timers(status, fire_at_ms);
             CREATE INDEX IF NOT EXISTS idx_timers_updated ON timers(updated_at_ms);
             CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
               note, content='memories', content_rowid='id', tokenize='unicode61'
             );
             CREATE TRIGGER IF NOT EXISTS memories_ai AFTER INSERT ON memories BEGIN
               INSERT INTO memories_fts(rowid, note) VALUES (new.id, new.note);
             END;
             CREATE TRIGGER IF NOT EXISTS memories_ad AFTER DELETE ON memories BEGIN
               INSERT INTO memories_fts(memories_fts, rowid, note) VALUES('delete', old.id, old.note);
             END;
             CREATE TRIGGER IF NOT EXISTS memories_au AFTER UPDATE ON memories BEGIN
               INSERT INTO memories_fts(memories_fts, rowid, note) VALUES('delete', old.id, old.note);
               INSERT INTO memories_fts(rowid, note) VALUES (new.id, new.note);
             END;
             CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
               text, content='messages', content_rowid='id', tokenize='unicode61'
             );
             CREATE TRIGGER IF NOT EXISTS messages_ai AFTER INSERT ON messages BEGIN
               INSERT INTO messages_fts(rowid, text) VALUES (new.id, new.text);
             END;
             CREATE TRIGGER IF NOT EXISTS messages_ad AFTER DELETE ON messages BEGIN
               INSERT INTO messages_fts(messages_fts, rowid, text) VALUES('delete', old.id, old.text);
             END;
             CREATE TRIGGER IF NOT EXISTS messages_au AFTER UPDATE ON messages BEGIN
               INSERT INTO messages_fts(messages_fts, rowid, text) VALUES('delete', old.id, old.text);
               INSERT INTO messages_fts(rowid, text) VALUES (new.id, new.text);
             END;",
        )
        .map_err(|e| e.to_string())?;

        // Idempotent schema migrations for pre-sync databases.
        ensure_column(&conn, "messages", "sync_key", "TEXT")?;
        ensure_column(&conn, "episodes", "sync_key", "TEXT")?;
        ensure_column(&conn, "memories", "deleted_at_ms", "INTEGER")?;
        ensure_column(&conn, "memories", "last_seen_ms", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_column(&conn, "memories", "hits", "INTEGER NOT NULL DEFAULT 1")?;
        ensure_column(&conn, "memories", "strength", "REAL NOT NULL DEFAULT 1.0")?;
        ensure_column(&conn, "memories", "tier", "TEXT NOT NULL DEFAULT 'working'")?;
        conn.execute_batch(
            "UPDATE memories SET last_seen_ms = created_at_ms WHERE last_seen_ms <= 0;
             UPDATE memories SET hits = 1 WHERE hits < 1;
             UPDATE memories SET strength = CASE WHEN source IN ('scm', 'api') THEN 3.0 ELSE 1.0 END WHERE strength <= 0.0;
             UPDATE memories SET tier = 'profile' WHERE tier = 'working' AND source IN ('scm', 'api');",
        )
        .map_err(|e| e.to_string())?;
        memory::dedup_memory_norm_keys_conn(&conn)?;
        conn.execute_batch(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_messages_sync_key ON messages(sync_key) WHERE sync_key IS NOT NULL;
             CREATE UNIQUE INDEX IF NOT EXISTS idx_episodes_sync_key ON episodes(sync_key) WHERE sync_key IS NOT NULL;
             CREATE INDEX IF NOT EXISTS idx_messages_thread_ts ON messages(thread_id, created_at_ms, id);",
        )
        .map_err(|e| e.to_string())?;

        // Backfill or repair FTS indexes when opening an existing database.
        ensure_fts_healthy(&conn, "memories_fts");
        ensure_fts_healthy(&conn, "messages_fts");

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }


    pub fn enroll_device(&self, node_id: &str, name: &str, device_kind: &str) -> Result<String, String> {
        let now = now_ms();
        let token = generate_device_token();
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        conn.execute(
            "INSERT INTO devices (token, node_id, name, device_kind, created_at_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![token, node_id, name, device_kind, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(token)
    }

    pub fn verify_token(&self, token: &str) -> Option<String> {
        let conn = self.conn.lock().ok()?;
        conn.query_row(
            "SELECT node_id FROM devices WHERE token = ?1",
            params![token],
            |row| row.get(0),
        )
        .ok()
    }

    pub fn publish_bus(&self, kind: &str, sender: &str, payload: &str) -> Result<i64, String> {
        let now = now_ms();
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        conn.execute(
            "INSERT INTO bus_frames (kind, sender, payload, created_at_ms) VALUES (?1, ?2, ?3, ?4)",
            params![kind, sender, payload, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(conn.last_insert_rowid())
    }

    pub fn tail_bus(&self, limit: usize) -> Result<Vec<serde_json::Value>, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let mut stmt = conn
            .prepare("SELECT id, kind, sender, payload, created_at_ms FROM bus_frames ORDER BY id DESC LIMIT ?1")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![limit as i64], |row| {
                let id: i64 = row.get(0)?;
                let kind: String = row.get(1)?;
                let sender: String = row.get(2)?;
                let payload_str: String = row.get(3)?;
                let ts: i64 = row.get(4)?;
                let payload: serde_json::Value =
                    serde_json::from_str(&payload_str).unwrap_or(serde_json::Value::String(payload_str));
                Ok(serde_json::json!({ "id": id, "kind": kind, "sender": sender, "payload": payload, "ts": ts }))
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        out.reverse();
        Ok(out)
    }

    pub fn kv_get(&self, key: &str) -> Result<Option<String>, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let mut stmt = conn
            .prepare("SELECT value FROM kv WHERE key = ?1")
            .map_err(|e| e.to_string())?;
        let mut rows = stmt.query(params![key]).map_err(|e| e.to_string())?;
        if let Some(row) = rows.next().map_err(|e| e.to_string())? {
            let val: String = row.get(0).map_err(|e| e.to_string())?;
            Ok(Some(val))
        } else {
            Ok(None)
        }
    }

    pub fn kv_set(&self, key: &str, value: &str) -> Result<(), String> {
        let now = now_ms();
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        conn.execute(
            "INSERT INTO kv (key, value, updated_at_ms) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at_ms = excluded.updated_at_ms",
            params![key, value, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }


    pub fn prune_old_episodes(&self, keep_last: usize) -> Result<usize, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let deleted = conn
            .execute(
                "DELETE FROM episodes WHERE id NOT IN (SELECT id FROM episodes ORDER BY created_at_ms DESC, id DESC LIMIT ?1)",
                params![keep_last as i64],
            )
            .map_err(|e| e.to_string())?;
        Ok(deleted)
    }

    pub fn prune_old_bus_frames(&self, keep_last: usize) -> Result<usize, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let deleted = conn
            .execute(
                "DELETE FROM bus_frames WHERE id NOT IN (SELECT id FROM bus_frames ORDER BY id DESC LIMIT ?1)",
                params![keep_last as i64],
            )
            .map_err(|e| e.to_string())?;
        Ok(deleted)
    }

    pub fn checkpoint_wal(&self) -> Result<(i64, i64), String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            Ok((r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
        })
        .map_err(|e| e.to_string())
    }

    pub fn maintenance(
        &self,
        keep_messages: usize,
        keep_episodes: usize,
        keep_bus_frames: usize,
    ) -> Result<(usize, usize, usize), String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        ensure_fts_healthy(&conn, "messages_fts");
        let pruned_msgs = match conn.execute(
            "DELETE FROM messages WHERE id NOT IN (SELECT id FROM messages ORDER BY created_at_ms DESC, id DESC LIMIT ?1)",
            params![keep_messages as i64],
        ) {
            Ok(n) => n,
            Err(_) => {
                let _ = conn.execute("INSERT INTO messages_fts(messages_fts) VALUES('rebuild')", []);
                conn.execute(
                    "DELETE FROM messages WHERE id NOT IN (SELECT id FROM messages ORDER BY created_at_ms DESC, id DESC LIMIT ?1)",
                    params![keep_messages as i64],
                )
                .map_err(|e| e.to_string())?
            }
        };
        let pruned_eps = conn
            .execute(
                "DELETE FROM episodes WHERE id NOT IN (SELECT id FROM episodes ORDER BY created_at_ms DESC, id DESC LIMIT ?1)",
                params![keep_episodes as i64],
            )
            .map_err(|e| e.to_string())?;
        let pruned_bus = conn
            .execute(
                "DELETE FROM bus_frames WHERE id NOT IN (SELECT id FROM bus_frames ORDER BY id DESC LIMIT ?1)",
                params![keep_bus_frames as i64],
            )
            .map_err(|e| e.to_string())?;
        let _ = prune_decayed_memories_conn(&conn);
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA optimize;");
        Ok((pruned_msgs, pruned_eps, pruned_bus))
    }
}

fn ensure_fts_healthy(conn: &Connection, fts_table: &str) {
    let check_sql = format!("INSERT INTO {fts_table}({fts_table}, rank) VALUES('integrity-check', 1)");
    if conn.execute(&check_sql, []).is_err() {
        let rebuild_sql = format!("INSERT INTO {fts_table}({fts_table}) VALUES('rebuild')");
        let _ = conn.execute(&rebuild_sql, []);
    }
}

fn ensure_column(conn: &Connection, table: &str, col: &str, def: &str) -> Result<(), String> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(|e| e.to_string())?;
    let cols = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(|e| e.to_string())?;
    for c in cols {
        if c.map_err(|e| e.to_string())? == col {
            return Ok(());
        }
    }
    conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {col} {def}"), [])
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn build_fts_query(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('%') || trimmed.contains('_') {
        return None;
    }
    let mut terms = Vec::new();
    for part in trimmed.split(|c: char| !c.is_alphanumeric()) {
        if part.is_empty() {
            continue;
        }
        let has_non_ascii = !part.is_ascii();
        if has_non_ascii || part.len() >= 2 {
            terms.push(format!("\"{}\"*", part.replace('"', "")));
            if terms.len() >= 8 {
                break;
            }
        }
    }
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" OR "))
    }
}

pub(super) fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}


fn generate_device_token() -> String {
    let mut bytes = [0u8; 24];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| {
            use std::io::Read;
            f.read_exact(&mut bytes)
        })
        .is_ok();
    if !filled {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let pid = std::process::id() as u128;
        let mixed = nanos ^ (pid.rotate_left(32)) ^ (&bytes as *const _ as usize as u128);
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = ((mixed >> ((i % 16) * 8)) ^ (i as u128 * 37)) as u8;
        }
    }
    let mut hex = String::with_capacity(4 + bytes.len() * 2);
    hex.push_str("mph_");
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_and_reads_messages() {
        let dir = std::env::temp_dir().join(format!("mayphus-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = NodeStore::open(&dir).expect("open store");
        store.append_message("general", "user", "hello").expect("insert");
        store.append_message("general", "assistant", "hi there").expect("insert");
        let msgs = store.list_messages("general", 10).expect("list");
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].text, "hello");
        assert_eq!(msgs[1].text, "hi there");

        let tok = store.enroll_device("mi8", "Mi 8", "android").expect("enroll");
        let tok2 = store.enroll_device("mi8", "Mi 8", "android").expect("enroll 2");
        assert!(tok.starts_with("mph_") && tok.len() == 52);
        assert_ne!(tok, tok2);
        assert_eq!(store.verify_token(&tok).as_deref(), Some("mi8"));

        assert!(store.add_memory("User prefers dark mode", "voice").expect("mem1"));
        assert!(!store.add_memory("  user   prefers DARK mode ", "voice").expect("mem dup"));
        let mems = store.list_memories(10).expect("list mems");
        assert_eq!(mems.len(), 1);
        assert!(store.read_memory().contains("User prefers dark mode"));

        store.publish_bus("sense", "mi8", r#"{"ok":true}"#).expect("publish");
        let frames = store.tail_bus(5).expect("tail");
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0]["kind"], "sense");

        store.append_message("general", "user", "third").expect("insert 3");
        store.append_message("general", "assistant", "fourth").expect("insert 4");
        let recent = store.list_recent_messages("general", 3, 60_000).expect("recent");
        assert_eq!(recent.len(), 3);
        assert_eq!(recent[0].text, "hi there");
        assert_eq!(recent[2].text, "fourth");
        assert_eq!(store.list_recent_messages("general", 10, -1).expect("expired").len(), 0);
        let pruned = store.prune_old_messages("general", 2).expect("prune");
        assert_eq!(pruned, 2);
        let left = store.list_messages("general", 10).expect("after prune");
        assert_eq!(left.len(), 2);
        assert_eq!(left[0].text, "third");
        assert_eq!(left[1].text, "fourth");

        assert_eq!(store.kv_get("rule:test").expect("kv empty"), None);
        store.kv_set("rule:test", "2026-12-20").expect("kv set");
        assert_eq!(store.kv_get("rule:test").expect("kv get").as_deref(), Some("2026-12-20"));
        store.kv_set("rule:test", "2026-12-21").expect("kv overwrite");
        assert_eq!(store.kv_get("rule:test").expect("kv get2").as_deref(), Some("2026-12-21"));

        store.add_memory("Battery charge limit 100%", "voice").expect("mem pct");
        assert_eq!(store.search_memories("dark", 10).expect("search mem"), vec!["User prefers dark mode".to_string()]);
        assert_eq!(store.search_memories("100%", 10).expect("search pct"), vec!["Battery charge limit 100%".to_string()]);
        assert!(store.search_messages("100%", 10).expect("search msg pct").is_empty());

        // Memory sync records & dedup merge across nodes.
        assert_eq!(store.count_memories().expect("mem count"), 2);
        let recs = store.list_memory_records(0, 10).expect("mem records");
        assert_eq!(recs.len(), 2);
        let incoming = vec![
            recs[0].clone(),
            MemoryRecord {
                note: "Likes oolong tea".into(),
                norm_key: String::new(),
                source: "peer:mi8".into(),
                created_at_ms: 1_700_000_000_000,
                deleted_at_ms: None,
                last_seen_ms: 0,
                hits: 1,
                strength: 1.0,
                tier: "working".into(),
            },
        ];
        assert_eq!(store.merge_memories(&incoming).expect("merge"), 1);
        assert_eq!(store.count_memories().expect("mem count after"), 3);
        assert_eq!(store.merge_memories(&incoming).expect("merge dup"), 0);

        // FTS5 multi-word recall & BM25 ranking.
        store
            .add_memory("Desk lamp brightness 1% at night", "voice")
            .expect("mem desk lamp");
        let oolong = store
            .search_memories("oolong beverage", 5)
            .expect("fts oolong");
        assert_eq!(oolong, vec!["Likes oolong tea".to_string()]);
        let desk = store
            .search_memories("desk lights", 5)
            .expect("fts desk");
        assert_eq!(desk, vec!["Desk lamp brightness 1% at night".to_string()]);
        assert_eq!(
            store.search_messages("third", 5).expect("fts msg").len(),
            1
        );

        // Friction scoring, episodes, rev stats, and evolution_archive lifecycle.
        assert!((compute_friction_score(0, false, 1200, "hello") - 0.0).abs() < 1e-6);
        assert!(compute_friction_score(1, true, 6000, "no, wrong light") >= 0.99);
        store
            .record_episode(&EpisodeInput {
                brain_rev: "revA".into(),
                node_id: "pb62".into(),
                user_text: "turn on lamp".into(),
                assistant_text: "ok".into(),
                tools_json: "[]".into(),
                tool_errors: 0,
                reflex_id: None,
                interrupted: false,
                latency_ms: 900,
                friction_score: 0.0,
            })
            .expect("ep1");
        store
            .record_episode(&EpisodeInput {
                brain_rev: "revA".into(),
                node_id: "pb62".into(),
                user_text: "wrong, turn off desk lamp".into(),
                assistant_text: "sorry".into(),
                tools_json: "[{\"name\":\"ha_service\",\"ok\":false}]".into(),
                tool_errors: 1,
                reflex_id: None,
                interrupted: true,
                latency_ms: 6000,
                friction_score: 0.9,
            })
            .expect("ep2");
        let stats = store.brain_rev_stats("revA").expect("rev stats");
        assert_eq!(stats.episodes, 2);
        assert!((stats.avg_friction - 0.45).abs() < 1e-6);
        assert_eq!(store.list_friction_episodes(0, 0.5, 10).unwrap().len(), 1);
        assert_eq!(store.prune_old_episodes(1).unwrap(), 1);
        assert_eq!(store.list_episodes(0, 10).unwrap().len(), 1);

        let evo_id = store
            .record_evolution(&NewEvolutionRecord {
                parent_rev: "rev0".into(),
                candidate_rev: "revA".into(),
                layer: "auto_apply".into(),
                trigger_summary: "test".into(),
                proposal: "(fact x 1)".into(),
                snapshot_before: "".into(),
                eval_passed: true,
                eval_report: "{}".into(),
                status: "applied".into(),
                baseline_friction: 0.2,
            })
            .expect("record evo");
        assert_eq!(store.latest_applied_evolution().unwrap().unwrap().id, evo_id);
        assert_eq!(store.count_evolutions_since(0).unwrap(), 1);
        store
            .update_evolution_status(evo_id, "rolled_back", Some(0.6))
            .expect("rollback status");
        assert!(store.latest_applied_evolution().unwrap().is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merges_messages_episodes_and_runs_maintenance() {
        let dir = std::env::temp_dir().join(format!("mayphus-sync-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = NodeStore::open(&dir).expect("open store");
        let base_ts = now_ms() - 60_000;

        // Interleaved cross-device message merge + dedup (sync_key and legacy match).
        let m1 = MessageSyncRecord {
            sync_key: String::new(),
            thread_id: "general".into(),
            role: "user".into(),
            text: "from echo dot".into(),
            created_at_ms: base_ts + 1_000,
        };
        let m2 = MessageSyncRecord {
            sync_key: String::new(),
            thread_id: "general".into(),
            role: "assistant".into(),
            text: "reply on echo dot".into(),
            created_at_ms: base_ts + 2_000,
        };
        assert_eq!(store.merge_messages(&[m1.clone(), m2.clone()]).unwrap(), 2);
        assert_eq!(store.merge_messages(&[m1.clone(), m2.clone()]).unwrap(), 0);
        store.append_message("general", "user", "follow-up on mac").unwrap();
        let ordered = store.list_recent_messages("general", 10, 3_600_000).unwrap();
        assert_eq!(ordered.len(), 3);
        assert_eq!(ordered[0].text, "from echo dot");
        assert_eq!(ordered[1].text, "reply on echo dot");
        assert_eq!(ordered[2].text, "follow-up on mac");

        let recs = store.list_recent_message_records("general", 3_600_000, 10).unwrap();
        assert_eq!(recs.len(), 3);
        assert!(recs.iter().all(|r| !r.sync_key.is_empty()));
        assert_eq!(store.merge_messages(&recs).unwrap(), 0);

        // Edge episode rollup preserves remote node_id and deduplicates idempotently.
        let ep = EpisodeRecord {
            id: 99,
            sync_key: String::new(),
            brain_rev: "revE".into(),
            node_id: "echo-dot".into(),
            user_text: "what's the weather".into(),
            assistant_text: "clear".into(),
            tools_json: "[{\"name\":\"weather\",\"ok\":false}]".into(),
            tool_errors: 1,
            reflex_id: None,
            interrupted: true,
            latency_ms: 4200,
            friction_score: 0.7,
            created_at_ms: base_ts + 3_000,
        };
        assert_eq!(store.merge_episodes(std::slice::from_ref(&ep)).unwrap(), 1);
        assert_eq!(store.merge_episodes(std::slice::from_ref(&ep)).unwrap(), 0);
        let friction = store.list_friction_episodes(0, 0.5, 10).unwrap();
        assert_eq!(friction.len(), 1);
        assert_eq!(friction[0].node_id, "echo-dot");
        let (ep_cnt, _) = store.recent_episode_summary(0).unwrap();
        assert_eq!(ep_cnt, 1);

        // Maintenance prunes messages, episodes, and bus_frames and truncates WAL.
        for i in 0..5 {
            store.publish_bus("sense", "echo-dot", &format!("{{\"i\":{i}}}")).unwrap();
        }
        let (pm, pe, pb) = store.maintenance(2, 1, 2).unwrap();
        assert_eq!(pm, 1);
        assert_eq!(pe, 0);
        assert_eq!(pb, 3);
        assert_eq!(store.tail_bus(10).unwrap().len(), 2);
        let _ = store.checkpoint_wal().unwrap();

        // Simulate a drifted/corrupt messages_fts entry and verify maintenance self-heals.
        {
            let conn = store.conn.lock().unwrap();
            let _ = conn.execute(
                "INSERT INTO messages_fts(rowid, text) VALUES (999999, 'ghost row')",
                [],
            );
            assert!(conn
                .execute(
                    "INSERT INTO messages_fts(messages_fts, rank) VALUES('integrity-check', 1)",
                    [],
                )
                .is_err());
        }
        assert!(store.maintenance(1, 1, 2).is_ok());
        {
            let conn = store.conn.lock().unwrap();
            assert!(conn
                .execute(
                    "INSERT INTO messages_fts(messages_fts, rank) VALUES('integrity-check', 1)",
                    [],
                )
                .is_ok());
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn forgets_memories_with_tombstones_and_blocks_stale_resurrection() {
        let d1 = std::env::temp_dir().join(format!("mayphus-tombstone-1-{}", std::process::id()));
        let d2 = std::env::temp_dir().join(format!("mayphus-tombstone-2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d1);
        let _ = std::fs::remove_dir_all(&d2);
        let s1 = NodeStore::open(&d1).expect("open s1");
        let s2 = NodeStore::open(&d2).expect("open s2");

        s1.add_memory("User communicates in both Chinese and Korean.", "voice_synthesis").unwrap();
        let active = s1.list_memory_records_for_sync(0, 10).unwrap();
        assert_eq!(s2.merge_memories(&active).unwrap(), 1);
        assert_eq!(s2.count_memories().unwrap(), 1);

        // Forget on s1 hides from reads, searches, and counts.
        let forgot = s1.forget_memory("Chinese and Korean").unwrap();
        assert_eq!(forgot, vec!["User communicates in both Chinese and Korean.".to_string()]);
        assert_eq!(s1.count_memories().unwrap(), 0);
        assert!(s1.list_memories(10).unwrap().is_empty());
        assert!(s1.search_memories("Korean", 10).unwrap().is_empty());
        assert!(s1.list_memory_records(0, 10).unwrap().is_empty());

        // Tombstone is included in sync records and propagates to s2.
        let sync_recs = s1.list_memory_records_for_sync(0, 10).unwrap();
        assert_eq!(sync_recs.len(), 1);
        assert!(sync_recs[0].deleted_at_ms.is_some());
        assert_eq!(s2.merge_memories(&sync_recs).unwrap(), 1);
        assert_eq!(s2.count_memories().unwrap(), 0);

        // Stale active record must NOT resurrect the forgotten memory.
        assert_eq!(s2.merge_memories(&active).unwrap(), 0);
        assert_eq!(s2.count_memories().unwrap(), 0);

        // Explicit re-addition revives cleanly.
        std::thread::sleep(std::time::Duration::from_millis(2));
        assert!(s1.add_memory("User communicates in both Chinese and Korean.", "voice").unwrap());
        assert_eq!(s1.count_memories().unwrap(), 1);

        let _ = std::fs::remove_dir_all(&d1);
        let _ = std::fs::remove_dir_all(&d2);
    }

    #[test]
    fn decays_reinforces_and_prunes_living_memories() {
        let now = now_ms();
        let day = 86_400_000i64;
        assert!(memory_recall_score("voice_synthesis", 1, 1.0, now - 20 * day, now) < MEMORY_VOICE_MIN_SCORE);
        assert!(memory_recall_score("voice_synthesis", 3, 2.0, now - 20 * day, now) > MEMORY_VOICE_MIN_SCORE);
        assert!(memory_recall_score("scm", 1, 3.0, now - 20 * day, now) > MEMORY_VOICE_MIN_SCORE);

        let dir = std::env::temp_dir().join(format!("mayphus-decay-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = NodeStore::open(&dir).expect("open store");

        // Repeat add_memory and explicit reinforce_memory bump hits & strength; search_memories must NOT inflate.
        assert!(store.add_memory("User likes green tea", "voice_synthesis").unwrap());
        assert!(!store.add_memory("User likes green tea", "voice_synthesis").unwrap());
        let _ = store.search_memories("green tea", 5).unwrap();
        let recs_after_search = store.list_memory_records(0, 10).unwrap();
        assert_eq!(recs_after_search[0].hits, 2);
        assert_eq!(store.reinforce_memory("green tea").unwrap(), 1);
        let recs = store.list_memory_records(0, 10).unwrap();
        assert_eq!(recs[0].hits, 3);
        assert!(recs[0].strength >= 1.75);

        // Add stale working memory (40 days old), pinned preference (40 days old), and scm profile (40 days old).
        store.add_memory("Passing topic about Xiamen", "voice_synthesis").unwrap();
        store
            .add_memory_tiered("User prefers no apologies", "voice_synthesis", "preference")
            .unwrap();
        store.add_memory("User lives in Hangzhou", "scm").unwrap();
        {
            let conn = store.conn.lock().unwrap();
            let old = now - 40 * day;
            conn.execute(
                "UPDATE memories SET created_at_ms = ?1, last_seen_ms = ?1 WHERE note LIKE '%Xiamen%' OR note LIKE '%Hangzhou%' OR note LIKE '%apologies%'",
                params![old],
            )
            .unwrap();
        }

        let ranked = store.list_active_memories_ranked(10).unwrap();
        assert!(ranked.iter().any(|m| m.contains("Hangzhou")));
        assert!(ranked.iter().any(|m| m.contains("apologies")));
        assert!(ranked.iter().any(|m| m.contains("green tea")));
        assert!(!ranked.iter().any(|m| m.contains("Xiamen")));

        let pruned = store.prune_decayed_memories().unwrap();
        assert_eq!(pruned, 1);
        assert_eq!(store.count_memories().unwrap(), 3);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn voice_memory_quotas_and_curly_apostrophe_dedup() {
        let dir = std::env::temp_dir().join(format!("mayphus-voice-mem-quota-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = NodeStore::open(&dir).expect("open store");

        // Curly vs straight apostrophe must deduplicate into one record.
        assert!(store.add_memory_tiered("User’s desk lamp is dim", "voice_synthesis", "profile").unwrap());
        assert!(!store.add_memory_tiered("User's desk lamp is dim", "voice_synthesis", "profile").unwrap());
        assert_eq!(store.count_memories().unwrap(), 1);

        // Add 2 preferences, 2 profiles, and 6 strong working memories.
        store.add_memory_tiered("Never apologize unnecessarily", "voice_synthesis", "preference").unwrap();
        store.add_memory_tiered("Keep answers brief", "voice_synthesis", "preference").unwrap();
        store.add_memory_tiered("Lives in Hangzhou", "voice_synthesis", "profile").unwrap();
        for i in 0..6 {
            let note = format!("Working task number {i}");
            store.add_memory_tiered(&note, "voice_synthesis", "working").unwrap();
            // Boost working notes so raw score would crowd out profile/preference without quotas.
            for _ in 0..8 {
                let _ = store.reinforce_memory(&note);
            }
        }

        let voice = store.list_active_memories_for_voice(6).unwrap();
        assert_eq!(voice.len(), 6);
        assert!(voice.iter().any(|m| m.contains("Never apologize")));
        assert!(voice.iter().any(|m| m.contains("Keep answers brief")));
        assert!(voice.iter().any(|m| m.contains("Lives in Hangzhou")));
        assert!(voice.iter().any(|m| m.contains("desk lamp")));
        let working_count = voice.iter().filter(|m| m.starts_with("Working task")).count();
        assert_eq!(working_count, 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dedup_legacy_memory_norm_keys_on_open() {
        let dir = std::env::temp_dir().join(format!("mayphus-mem-dedup-mig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let now = now_ms();
        {
            let store = NodeStore::open(&dir).expect("open store");
            let conn = store.conn.lock().unwrap();
            // Simulate a legacy row whose norm_key still contains a curly apostrophe.
            conn.execute(
                "INSERT INTO memories (note, norm_key, source, created_at_ms, deleted_at_ms, last_seen_ms, hits, strength, tier)
                 VALUES (?1, ?2, 'voice_synthesis', ?3, NULL, ?4, 3, 2.5, 'preference')",
                params![
                    "User’s smart-home setup includes Home Assistant.",
                    "user’s smart-home setup includes home assistant.",
                    now - 10_000,
                    now - 1_000
                ],
            )
            .unwrap();
            // Simulate a canonical row synced later with lower hits/strength/tier.
            conn.execute(
                "INSERT INTO memories (note, norm_key, source, created_at_ms, deleted_at_ms, last_seen_ms, hits, strength, tier)
                 VALUES (?1, ?2, 'voice_synthesis', ?3, NULL, ?4, 1, 2.0, 'profile')",
                params![
                    "User's smart-home setup includes Home Assistant.",
                    "user's smart-home setup includes home assistant.",
                    now - 5_000,
                    now - 5_000
                ],
            )
            .unwrap();
        }

        let reopened = NodeStore::open(&dir).expect("reopen store");
        assert_eq!(reopened.count_memories().unwrap(), 1);
        let recs = reopened.list_memory_records(0, 10).unwrap();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].norm_key, "user's smart-home setup includes home assistant.");
        assert_eq!(recs[0].hits, 3);
        assert!((recs[0].strength - 2.5).abs() < 1e-6);
        assert_eq!(recs[0].tier, "preference");
        assert_eq!(recs[0].last_seen_ms, now - 1_000);
        let found = reopened.search_memories("Home Assistant", 5).unwrap();
        assert_eq!(found.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
