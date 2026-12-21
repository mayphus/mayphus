use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadMessage {
    pub id: i64,
    pub thread_id: String,
    pub role: String,
    pub text: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MemoryRecord {
    pub note: String,
    pub norm_key: String,
    pub source: String,
    pub created_at_ms: i64,
}

pub struct NodeStore {
    conn: Mutex<Connection>,
    memory_path: PathBuf,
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
             CREATE TABLE IF NOT EXISTS messages (
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               thread_id TEXT NOT NULL,
               role TEXT NOT NULL,
               text TEXT NOT NULL,
               created_at_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_messages_thread ON messages(thread_id, id);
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
               created_at_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS kv (
               key TEXT PRIMARY KEY,
               value TEXT NOT NULL,
               updated_at_ms INTEGER NOT NULL
             );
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

        // Backfill FTS indexes when opening an existing pre-FTS database.
        let mem_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))
            .unwrap_or(0);
        let mem_fts_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM memories_fts", [], |r| r.get(0))
            .unwrap_or(0);
        if mem_count != mem_fts_count {
            let _ = conn.execute("INSERT INTO memories_fts(memories_fts) VALUES('rebuild')", []);
        }
        let msg_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))
            .unwrap_or(0);
        let msg_fts_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM messages_fts", [], |r| r.get(0))
            .unwrap_or(0);
        if msg_count != msg_fts_count {
            let _ = conn.execute("INSERT INTO messages_fts(messages_fts) VALUES('rebuild')", []);
        }

        Ok(Self {
            conn: Mutex::new(conn),
            memory_path: data_dir.join("MEMORY.md"),
        })
    }

    pub fn append_message(&self, thread_id: &str, role: &str, text: &str) -> Result<i64, String> {
        let now = now_ms();
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        conn.execute(
            "INSERT INTO messages (thread_id, role, text, created_at_ms) VALUES (?1, ?2, ?3, ?4)",
            params![thread_id, role, text, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(conn.last_insert_rowid())
    }

    pub fn list_messages(&self, thread_id: &str, limit: usize) -> Result<Vec<ThreadMessage>, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, thread_id, role, text, created_at_ms
                 FROM messages WHERE thread_id = ?1
                 ORDER BY id DESC LIMIT ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![thread_id, limit as i64], |row| {
                Ok(ThreadMessage {
                    id: row.get(0)?,
                    thread_id: row.get(1)?,
                    role: row.get(2)?,
                    text: row.get(3)?,
                    created_at_ms: row.get(4)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        out.reverse();
        Ok(out)
    }

    pub fn list_recent_messages(
        &self,
        thread_id: &str,
        limit: usize,
        max_age_ms: i64,
    ) -> Result<Vec<ThreadMessage>, String> {
        let cutoff = now_ms().saturating_sub(max_age_ms);
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, thread_id, role, text, created_at_ms
                 FROM messages
                 WHERE thread_id = ?1 AND created_at_ms >= ?2
                 ORDER BY id DESC LIMIT ?3",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![thread_id, cutoff, limit as i64], |row| {
                Ok(ThreadMessage {
                    id: row.get(0)?,
                    thread_id: row.get(1)?,
                    role: row.get(2)?,
                    text: row.get(3)?,
                    created_at_ms: row.get(4)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        out.reverse();
        Ok(out)
    }

    pub fn prune_old_messages(&self, thread_id: &str, keep_last: usize) -> Result<usize, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let deleted = conn
            .execute(
                "DELETE FROM messages
                 WHERE thread_id = ?1
                   AND id NOT IN (
                     SELECT id FROM messages WHERE thread_id = ?1 ORDER BY id DESC LIMIT ?2
                   )",
                params![thread_id, keep_last as i64],
            )
            .map_err(|e| e.to_string())?;
        Ok(deleted)
    }

    pub fn search_messages(&self, query: &str, limit: usize) -> Result<Vec<ThreadMessage>, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        if let Some(fts_q) = build_fts_query(query) {
            if let Ok(mut stmt) = conn.prepare(
                "SELECT m.id, m.thread_id, m.role, m.text, m.created_at_ms
                 FROM messages_fts f
                 JOIN messages m ON m.id = f.rowid
                 WHERE messages_fts MATCH ?1
                 ORDER BY bm25(messages_fts)
                 LIMIT ?2",
            ) {
                if let Ok(rows) = stmt.query_map(params![fts_q, limit as i64], |row| {
                    Ok(ThreadMessage {
                        id: row.get(0)?,
                        thread_id: row.get(1)?,
                        role: row.get(2)?,
                        text: row.get(3)?,
                        created_at_ms: row.get(4)?,
                    })
                }) {
                    let mut out = Vec::new();
                    for row in rows.flatten() {
                        out.push(row);
                    }
                    if !out.is_empty() {
                        return Ok(out);
                    }
                }
            }
        }
        let q = format!("%{}%", escape_like(query.trim()));
        let mut stmt = conn
            .prepare(
                "SELECT id, thread_id, role, text, created_at_ms
                 FROM messages WHERE text LIKE ?1 ESCAPE '\\'
                 ORDER BY id DESC LIMIT ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![q, limit as i64], |row| {
                Ok(ThreadMessage {
                    id: row.get(0)?,
                    thread_id: row.get(1)?,
                    role: row.get(2)?,
                    text: row.get(3)?,
                    created_at_ms: row.get(4)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        out.reverse();
        Ok(out)
    }

    pub fn search_memories(&self, query: &str, limit: usize) -> Result<Vec<String>, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        if let Some(fts_q) = build_fts_query(query) {
            if let Ok(mut stmt) = conn.prepare(
                "SELECT m.note
                 FROM memories_fts f
                 JOIN memories m ON m.id = f.rowid
                 WHERE memories_fts MATCH ?1
                 ORDER BY bm25(memories_fts)
                 LIMIT ?2",
            ) {
                if let Ok(rows) =
                    stmt.query_map(params![fts_q, limit as i64], |row| row.get::<_, String>(0))
                {
                    let mut out = Vec::new();
                    for row in rows.flatten() {
                        out.push(row);
                    }
                    if !out.is_empty() {
                        return Ok(out);
                    }
                }
            }
        }
        let q = format!("%{}%", escape_like(query.trim()));
        let mut stmt = conn
            .prepare(
                "SELECT note FROM memories
                 WHERE note LIKE ?1 ESCAPE '\\'
                 ORDER BY id DESC LIMIT ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![q, limit as i64], |row| row.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        out.reverse();
        Ok(out)
    }

    pub fn read_memory(&self) -> String {
        let mut lines = Vec::new();
        if let Ok(notes) = self.list_memories(200) {
            for n in notes {
                lines.push(format!("- {n}"));
            }
        }
        let legacy = std::fs::read_to_string(&self.memory_path).unwrap_or_default();
        let legacy_trim = legacy.trim();
        if !legacy_trim.is_empty() {
            if !lines.is_empty() {
                lines.push(String::new());
            }
            lines.push(legacy_trim.to_string());
        }
        lines.join("\n")
    }

    pub fn append_memory(&self, note: &str) -> Result<(), String> {
        self.add_memory(note, "runtime").map(|_| ())
    }

    pub fn add_memory(&self, note: &str, source: &str) -> Result<bool, String> {
        let clean = note.trim();
        if clean.is_empty() {
            return Ok(false);
        }
        let norm_key = clean.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ");
        let now = now_ms();
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let inserted = conn
            .execute(
                "INSERT OR IGNORE INTO memories (note, norm_key, source, created_at_ms) VALUES (?1, ?2, ?3, ?4)",
                params![clean, norm_key, source, now],
            )
            .map_err(|e| e.to_string())?;
        Ok(inserted > 0)
    }

    pub fn list_memories(&self, limit: usize) -> Result<Vec<String>, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let mut stmt = conn
            .prepare("SELECT note FROM memories ORDER BY id DESC LIMIT ?1")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![limit as i64], |row| row.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        out.reverse();
        Ok(out)
    }

    pub fn list_memory_records(&self, since_ms: i64, limit: usize) -> Result<Vec<MemoryRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT note, norm_key, source, created_at_ms
                 FROM memories
                 WHERE created_at_ms >= ?1
                 ORDER BY created_at_ms ASC, id ASC
                 LIMIT ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![since_ms, limit.min(1000) as i64], |row| {
                Ok(MemoryRecord {
                    note: row.get(0)?,
                    norm_key: row.get(1)?,
                    source: row.get(2)?,
                    created_at_ms: row.get(3)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn merge_memories(&self, records: &[MemoryRecord]) -> Result<usize, String> {
        if records.is_empty() {
            return Ok(0);
        }
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let mut inserted_total = 0usize;
        let fallback_now = now_ms();
        for rec in records {
            let clean = rec.note.trim();
            if clean.is_empty() {
                continue;
            }
            let norm_key = if rec.norm_key.trim().is_empty() {
                clean.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ")
            } else {
                rec.norm_key.trim().to_lowercase()
            };
            let source = if rec.source.trim().is_empty() {
                "sync"
            } else {
                rec.source.trim()
            };
            let ts = if rec.created_at_ms > 0 {
                rec.created_at_ms
            } else {
                fallback_now
            };
            let n = conn
                .execute(
                    "INSERT OR IGNORE INTO memories (note, norm_key, source, created_at_ms)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![clean, norm_key, source, ts],
                )
                .map_err(|e| e.to_string())?;
            inserted_total += n;
        }
        Ok(inserted_total)
    }

    pub fn count_memories(&self) -> Result<usize, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM memories", [], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        Ok(count.max(0) as usize)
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
}

fn build_fts_query(raw: &str) -> Option<String> {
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

fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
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

        let _ = std::fs::remove_dir_all(&dir);
    }
}
