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
pub struct MessageSyncRecord {
    #[serde(default)]
    pub sync_key: String,
    pub thread_id: String,
    pub role: String,
    pub text: String,
    pub created_at_ms: i64,
}

pub const MEMORY_VOICE_MIN_SCORE: f64 = 0.25;
pub const MEMORY_PRUNE_MIN_SCORE: f64 = 0.05;

fn default_memory_hits() -> u32 {
    1
}

fn default_memory_strength() -> f64 {
    1.0
}

fn default_memory_tier() -> String {
    "working".to_string()
}

pub fn normalize_memory_tier(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "preference" | "pref" => "preference",
        "profile" | "people" | "person" | "fact" => "profile",
        _ => "working",
    }
}

fn memory_tier_rank(tier: &str) -> u8 {
    match normalize_memory_tier(tier) {
        "preference" => 2,
        "profile" => 1,
        _ => 0,
    }
}

fn higher_memory_tier<'a>(a: &'a str, b: &'a str) -> &'static str {
    if memory_tier_rank(a) >= memory_tier_rank(b) {
        normalize_memory_tier(a)
    } else {
        normalize_memory_tier(b)
    }
}

fn memory_tier_min_strength(tier: &str, source: &str) -> f64 {
    match normalize_memory_tier(tier) {
        "preference" => 3.0,
        "profile" => {
            if matches!(source, "scm" | "api") {
                3.0
            } else {
                2.0
            }
        }
        _ => {
            if matches!(source, "scm" | "api") {
                3.0
            } else {
                1.0
            }
        }
    }
}

pub fn memory_recall_score_tiered(
    tier: &str,
    source: &str,
    hits: u32,
    strength: f64,
    last_seen_ms: i64,
    now_ms: i64,
) -> f64 {
    let eff_tier = normalize_memory_tier(tier);
    let tau_days = match eff_tier {
        "preference" => 730.0,
        "profile" => {
            if hits <= 1 {
                180.0
            } else {
                730.0
            }
        }
        _ => {
            if matches!(source, "scm" | "api") {
                if hits <= 1 {
                    180.0
                } else {
                    730.0
                }
            } else {
                match hits {
                    0 | 1 => 10.0,
                    2 => 30.0,
                    3 => 90.0,
                    4 => 180.0,
                    _ => 730.0,
                }
            }
        }
    };
    let dt_ms = now_ms.saturating_sub(last_seen_ms).max(0) as f64;
    let tau_ms = tau_days * 86_400_000.0;
    strength.max(0.1) * (-dt_ms / tau_ms).exp()
}

pub fn memory_recall_score(
    source: &str,
    hits: u32,
    strength: f64,
    last_seen_ms: i64,
    now_ms: i64,
) -> f64 {
    let tier = if matches!(source, "scm" | "api") {
        "profile"
    } else {
        "working"
    };
    memory_recall_score_tiered(tier, source, hits, strength, last_seen_ms, now_ms)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TimerRecord {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub fire_at_ms: i64,
    pub duration_ms: i64,
    pub status: String,
    pub node_id: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MemoryRecord {
    pub note: String,
    pub norm_key: String,
    pub source: String,
    pub created_at_ms: i64,
    #[serde(default)]
    pub deleted_at_ms: Option<i64>,
    #[serde(default)]
    pub last_seen_ms: i64,
    #[serde(default = "default_memory_hits")]
    pub hits: u32,
    #[serde(default = "default_memory_strength")]
    pub strength: f64,
    #[serde(default = "default_memory_tier")]
    pub tier: String,
}

#[derive(Debug, Clone)]
pub struct EpisodeInput {
    pub brain_rev: String,
    pub node_id: String,
    pub user_text: String,
    pub assistant_text: String,
    pub tools_json: String,
    pub tool_errors: u32,
    pub reflex_id: Option<String>,
    pub interrupted: bool,
    pub latency_ms: u64,
    pub friction_score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpisodeRecord {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub sync_key: String,
    pub brain_rev: String,
    pub node_id: String,
    pub user_text: String,
    pub assistant_text: String,
    pub tools_json: String,
    pub tool_errors: u32,
    pub reflex_id: Option<String>,
    pub interrupted: bool,
    pub latency_ms: u64,
    pub friction_score: f64,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevStats {
    pub brain_rev: String,
    pub episodes: usize,
    pub avg_friction: f64,
    pub tool_error_rate: f64,
    pub interruption_rate: f64,
}

#[derive(Debug, Clone)]
pub struct NewEvolutionRecord {
    pub parent_rev: String,
    pub candidate_rev: String,
    pub layer: String,
    pub trigger_summary: String,
    pub proposal: String,
    pub snapshot_before: String,
    pub eval_passed: bool,
    pub eval_report: String,
    pub status: String,
    pub baseline_friction: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvolutionRecord {
    pub id: i64,
    pub parent_rev: String,
    pub candidate_rev: String,
    pub layer: String,
    pub trigger_summary: String,
    pub proposal: String,
    pub snapshot_before: String,
    pub eval_passed: bool,
    pub eval_report: String,
    pub status: String,
    pub baseline_friction: f64,
    pub post_friction: Option<f64>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

pub fn compute_friction_score(
    tool_errors: u32,
    interrupted: bool,
    latency_ms: u64,
    user_text: &str,
) -> f64 {
    let mut score = 0.0f64;
    score += 0.45 * (tool_errors.min(2) as f64);
    if interrupted {
        score += 0.25;
    }
    if latency_ms > 5_000 {
        score += 0.15;
    }
    let lower = user_text.to_lowercase();
    const CORRECTION_CUES: &[&str] = &[
        "not that",
        "that's wrong",
        "wrong",
        "no, ",
        "不对",
        "错了",
        "不是那个",
    ];
    if CORRECTION_CUES.iter().any(|cue| lower.contains(cue)) {
        score += 0.25;
    }
    score.clamp(0.0, 1.0)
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
            memory_path: data_dir.join("MEMORY.md"),
        })
    }

    pub fn append_message(&self, thread_id: &str, role: &str, text: &str) -> Result<i64, String> {
        let now = now_ms();
        let sync_key = message_sync_key(thread_id, role, text, now);
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        conn.execute(
            "INSERT INTO messages (thread_id, role, text, created_at_ms, sync_key) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![thread_id, role, text, now, sync_key],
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
                 ORDER BY created_at_ms DESC, id DESC LIMIT ?3",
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

    pub fn list_recent_message_records(
        &self,
        thread_id: &str,
        max_age_ms: i64,
        limit: usize,
    ) -> Result<Vec<MessageSyncRecord>, String> {
        let cutoff = now_ms().saturating_sub(max_age_ms);
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT COALESCE(sync_key, ''), thread_id, role, text, created_at_ms
                 FROM messages
                 WHERE thread_id = ?1 AND created_at_ms >= ?2
                 ORDER BY created_at_ms DESC, id DESC LIMIT ?3",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![thread_id, cutoff, limit.clamp(1, 100) as i64], |row| {
                let raw_key: String = row.get(0)?;
                let thread_id: String = row.get(1)?;
                let role: String = row.get(2)?;
                let text: String = row.get(3)?;
                let created_at_ms: i64 = row.get(4)?;
                let sync_key = if raw_key.trim().is_empty() {
                    message_sync_key(&thread_id, &role, &text, created_at_ms)
                } else {
                    raw_key
                };
                Ok(MessageSyncRecord {
                    sync_key,
                    thread_id,
                    role,
                    text,
                    created_at_ms,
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

    pub fn merge_messages(&self, records: &[MessageSyncRecord]) -> Result<usize, String> {
        if records.is_empty() {
            return Ok(0);
        }
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let fallback_now = now_ms();
        let mut inserted = 0usize;
        for rec in records {
            let role = rec.role.trim();
            let text = rec.text.trim();
            if role.is_empty() || text.is_empty() {
                continue;
            }
            let thread_id = if rec.thread_id.trim().is_empty() {
                "general"
            } else {
                rec.thread_id.trim()
            };
            let ts = if rec.created_at_ms > 0 {
                rec.created_at_ms
            } else {
                fallback_now
            };
            let sync_key = if rec.sync_key.trim().is_empty() {
                message_sync_key(thread_id, role, text, ts)
            } else {
                rec.sync_key.trim().to_string()
            };
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM messages
                        WHERE sync_key = ?1
                           OR (thread_id = ?2 AND role = ?3 AND created_at_ms = ?4 AND text = ?5)
                    )",
                    params![sync_key, thread_id, role, ts, text],
                    |r| r.get(0),
                )
                .unwrap_or(false);
            if exists {
                continue;
            }
            let n = conn
                .execute(
                    "INSERT OR IGNORE INTO messages (thread_id, role, text, created_at_ms, sync_key)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![thread_id, role, text, ts, sync_key],
                )
                .map_err(|e| e.to_string())?;
            inserted += n;
        }
        Ok(inserted)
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
        let mut matched: Vec<(i64, String)> = Vec::new();
        if let Some(fts_q) = build_fts_query(query) {
            if let Ok(mut stmt) = conn.prepare(
                "SELECT m.id, m.note
                 FROM memories_fts f
                 JOIN memories m ON m.id = f.rowid
                 WHERE memories_fts MATCH ?1 AND m.deleted_at_ms IS NULL
                 ORDER BY bm25(memories_fts)
                 LIMIT ?2",
            ) {
                if let Ok(rows) =
                    stmt.query_map(params![fts_q, limit as i64], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                    })
                {
                    for row in rows.flatten() {
                        matched.push(row);
                    }
                }
            }
        }
        if matched.is_empty() {
            let q = format!("%{}%", escape_like(query.trim()));
            let mut stmt = conn
                .prepare(
                    "SELECT id, note FROM memories
                     WHERE deleted_at_ms IS NULL AND note LIKE ?1 ESCAPE '\\'
                     ORDER BY id DESC LIMIT ?2",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![q, limit as i64], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|e| e.to_string())?;
            for row in rows {
                matched.push(row.map_err(|e| e.to_string())?);
            }
            matched.reverse();
        }
        Ok(matched.into_iter().map(|(_, n)| n).collect())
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
        let tier = if matches!(source, "scm" | "api") {
            "profile"
        } else {
            "working"
        };
        self.add_memory_tiered(note, source, tier)
    }

    pub fn add_memory_tiered(&self, note: &str, source: &str, tier: &str) -> Result<bool, String> {
        let clean = note.trim();
        if clean.is_empty() {
            return Ok(false);
        }
        let eff_tier = normalize_memory_tier(tier);
        let norm_key = clean.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ");
        let now = now_ms();
        let init_strength = memory_tier_min_strength(eff_tier, source);
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let existing: Option<(i64, Option<i64>, String)> = conn
            .query_row(
                "SELECT id, deleted_at_ms, tier FROM memories WHERE norm_key = ?1",
                params![norm_key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .ok();
        match existing {
            None => {
                conn.execute(
                    "INSERT INTO memories (note, norm_key, source, created_at_ms, deleted_at_ms, last_seen_ms, hits, strength, tier)
                     VALUES (?1, ?2, ?3, ?4, NULL, ?4, 1, ?5, ?6)",
                    params![clean, norm_key, source, now, init_strength, eff_tier],
                )
                .map_err(|e| e.to_string())?;
                Ok(true)
            }
            Some((id, Some(_), _)) => {
                conn.execute(
                    "UPDATE memories
                     SET note = ?1,
                         source = ?2,
                         created_at_ms = ?3,
                         deleted_at_ms = NULL,
                         last_seen_ms = ?3,
                         hits = hits + 1,
                         strength = MAX(strength, ?4),
                         tier = ?5
                     WHERE id = ?6",
                    params![clean, source, now, init_strength, eff_tier, id],
                )
                .map_err(|e| e.to_string())?;
                Ok(true)
            }
            Some((id, None, cur_tier)) => {
                let next_tier = higher_memory_tier(&cur_tier, eff_tier);
                if matches!(source, "scm" | "api") {
                    conn.execute(
                        "UPDATE memories
                         SET source = ?1,
                             last_seen_ms = ?2,
                             hits = hits + 1,
                             strength = MIN(5.0, MAX(strength + 0.5, ?3)),
                             tier = ?4
                         WHERE id = ?5",
                        params![source, now, init_strength, next_tier, id],
                    )
                    .map_err(|e| e.to_string())?;
                } else {
                    conn.execute(
                        "UPDATE memories
                         SET last_seen_ms = ?1,
                             hits = hits + 1,
                             strength = MIN(5.0, MAX(strength + 0.5, ?2)),
                             tier = ?3
                         WHERE id = ?4",
                        params![now, init_strength, next_tier, id],
                    )
                    .map_err(|e| e.to_string())?;
                }
                Ok(false)
            }
        }
    }

    pub fn set_memory_tier(&self, query: &str, tier: &str) -> Result<usize, String> {
        let q = query.trim();
        if q.chars().count() < 2 {
            return Ok(0);
        }
        let eff_tier = normalize_memory_tier(tier);
        let min_strength = memory_tier_min_strength(eff_tier, "consolidation");
        let norm_q = q.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ");
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let exact = conn
            .execute(
                "UPDATE memories
                 SET tier = ?1, strength = MAX(strength, ?2)
                 WHERE deleted_at_ms IS NULL AND norm_key = ?3",
                params![eff_tier, min_strength, norm_q],
            )
            .map_err(|e| e.to_string())?;
        if exact > 0 {
            return Ok(exact);
        }
        let like = format!("%{}%", escape_like(&q.to_lowercase()));
        let sub = conn
            .execute(
                "UPDATE memories
                 SET tier = ?1, strength = MAX(strength, ?2)
                 WHERE deleted_at_ms IS NULL AND LOWER(note) LIKE ?3 ESCAPE '\\'",
                params![eff_tier, min_strength, like],
            )
            .map_err(|e| e.to_string())?;
        Ok(sub)
    }

    pub fn reinforce_memory(&self, query: &str) -> Result<usize, String> {
        let q = query.trim();
        if q.chars().count() < 2 {
            return Ok(0);
        }
        let norm_q = q.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ");
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let now = now_ms();
        let exact = conn
            .execute(
                "UPDATE memories
                 SET last_seen_ms = ?1,
                     hits = hits + 1,
                     strength = MIN(5.0, strength + 0.5)
                 WHERE deleted_at_ms IS NULL AND norm_key = ?2",
                params![now, norm_q],
            )
            .map_err(|e| e.to_string())?;
        if exact > 0 {
            return Ok(exact);
        }
        let like = format!("%{}%", escape_like(&q.to_lowercase()));
        let sub = conn
            .execute(
                "UPDATE memories
                 SET last_seen_ms = ?1,
                     hits = hits + 1,
                     strength = MIN(5.0, strength + 0.5)
                 WHERE deleted_at_ms IS NULL AND LOWER(note) LIKE ?2 ESCAPE '\\'",
                params![now, like],
            )
            .map_err(|e| e.to_string())?;
        Ok(sub)
    }

    pub fn list_active_memories_ranked(&self, limit: usize) -> Result<Vec<String>, String> {
        let now = now_ms();
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, note, source, hits, strength, last_seen_ms, tier
                 FROM memories
                 WHERE deleted_at_ms IS NULL",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?.max(1) as u32,
                    r.get::<_, f64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, String>(6)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut scored: Vec<(f64, i64, i64, String)> = Vec::new();
        for row in rows {
            let (id, note, source, hits, strength, last_seen_ms, tier) =
                row.map_err(|e| e.to_string())?;
            let score = memory_recall_score_tiered(&tier, &source, hits, strength, last_seen_ms, now);
            if score >= MEMORY_VOICE_MIN_SCORE {
                scored.push((score, last_seen_ms, id, note));
            }
        }
        scored.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| b.2.cmp(&a.2))
        });
        Ok(scored.into_iter().take(limit).map(|(_, _, _, n)| n).collect())
    }

    pub fn prune_decayed_memories(&self) -> Result<usize, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        prune_decayed_memories_conn(&conn)
    }

    pub fn forget_memory(&self, query: &str) -> Result<Vec<String>, String> {
        let q = query.trim();
        if q.chars().count() < 2 {
            return Err("query must be at least 2 characters".into());
        }
        let norm_q = q.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ");
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;

        // 1) Exact norm_key match.
        let mut matched: Vec<(i64, String)> = {
            let mut stmt = conn
                .prepare("SELECT id, note FROM memories WHERE deleted_at_ms IS NULL AND norm_key = ?1")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![norm_q], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(|e| e.to_string())?;
            rows.filter_map(Result::ok).collect()
        };

        // 2) Case-insensitive substring fallback.
        if matched.is_empty() {
            let like = format!("%{}%", escape_like(&q.to_lowercase()));
            let mut stmt = conn
                .prepare(
                    "SELECT id, note FROM memories
                     WHERE deleted_at_ms IS NULL AND LOWER(note) LIKE ?1 ESCAPE '\\'
                     ORDER BY id DESC LIMIT 20",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![like], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(|e| e.to_string())?;
            matched = rows.filter_map(Result::ok).collect();
        }

        // 3) FTS5 fallback.
        if matched.is_empty() {
            if let Some(fts_q) = build_fts_query(q) {
                if let Ok(mut stmt) = conn.prepare(
                    "SELECT m.id, m.note
                     FROM memories_fts f
                     JOIN memories m ON m.id = f.rowid
                     WHERE memories_fts MATCH ?1 AND m.deleted_at_ms IS NULL
                     ORDER BY bm25(memories_fts) LIMIT 10",
                ) {
                    if let Ok(rows) =
                        stmt.query_map(params![fts_q], |r| Ok((r.get(0)?, r.get(1)?)))
                    {
                        matched = rows.filter_map(Result::ok).collect();
                    }
                }
            }
        }

        let now = now_ms();
        let mut forgotten = Vec::new();
        for (id, note) in matched {
            let n = conn
                .execute(
                    "UPDATE memories SET deleted_at_ms = ?1 WHERE id = ?2 AND deleted_at_ms IS NULL",
                    params![now, id],
                )
                .map_err(|e| e.to_string())?;
            if n > 0 {
                forgotten.push(note);
            }
        }
        Ok(forgotten)
    }

    pub fn list_memories(&self, limit: usize) -> Result<Vec<String>, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let mut stmt = conn
            .prepare("SELECT note FROM memories WHERE deleted_at_ms IS NULL ORDER BY id DESC LIMIT ?1")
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
                "SELECT note, norm_key, source, created_at_ms, deleted_at_ms, last_seen_ms, hits, strength, tier
                 FROM memories
                 WHERE deleted_at_ms IS NULL AND created_at_ms >= ?1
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
                    deleted_at_ms: row.get(4)?,
                    last_seen_ms: row.get(5)?,
                    hits: row.get::<_, i64>(6)?.max(1) as u32,
                    strength: row.get(7)?,
                    tier: row.get(8)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn list_memory_records_for_sync(&self, since_ms: i64, limit: usize) -> Result<Vec<MemoryRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT note, norm_key, source, created_at_ms, deleted_at_ms, last_seen_ms, hits, strength, tier
                 FROM memories
                 WHERE COALESCE(deleted_at_ms, created_at_ms) >= ?1
                 ORDER BY COALESCE(deleted_at_ms, created_at_ms) ASC, id ASC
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
                    deleted_at_ms: row.get(4)?,
                    last_seen_ms: row.get(5)?,
                    hits: row.get::<_, i64>(6)?.max(1) as u32,
                    strength: row.get(7)?,
                    tier: row.get(8)?,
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
        let mut merged = 0usize;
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
            let last_seen = if rec.last_seen_ms > 0 {
                rec.last_seen_ms
            } else {
                ts
            };
            let hits = rec.hits.max(1);
            let tier = if rec.tier.trim().is_empty() {
                if matches!(source, "scm" | "api") {
                    "profile"
                } else {
                    "working"
                }
            } else {
                normalize_memory_tier(&rec.tier)
            };
            let default_strength = memory_tier_min_strength(tier, source);
            let strength = if rec.strength > 0.0 {
                rec.strength
            } else {
                default_strength
            };
            let existing: Option<(i64, i64, Option<i64>, i64, i64, f64, String)> = conn
                .query_row(
                    "SELECT id, created_at_ms, deleted_at_ms, last_seen_ms, hits, strength, tier
                     FROM memories WHERE norm_key = ?1",
                    params![norm_key],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
                )
                .ok();
            match existing {
                None => {
                    conn.execute(
                        "INSERT INTO memories (note, norm_key, source, created_at_ms, deleted_at_ms, last_seen_ms, hits, strength, tier)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                        params![clean, norm_key, source, ts, rec.deleted_at_ms, last_seen, hits as i64, strength, tier],
                    )
                    .map_err(|e| e.to_string())?;
                    merged += 1;
                }
                Some((id, local_created, local_deleted, local_last_seen, local_hits, local_strength, local_tier)) => {
                    if let Some(dt) = rec.deleted_at_ms {
                        if local_deleted.is_none() && dt >= local_created {
                            conn.execute(
                                "UPDATE memories SET deleted_at_ms = ?1 WHERE id = ?2",
                                params![dt, id],
                            )
                            .map_err(|e| e.to_string())?;
                            merged += 1;
                        } else if local_deleted.map(|ld| dt > ld).unwrap_or(false) {
                            conn.execute(
                                "UPDATE memories SET deleted_at_ms = ?1 WHERE id = ?2",
                                params![dt, id],
                            )
                            .map_err(|e| e.to_string())?;
                        }
                    } else if let Some(ld) = local_deleted {
                        // Only revive if explicitly re-created strictly after deletion.
                        if ts > ld {
                            conn.execute(
                                "UPDATE memories SET note = ?1, source = ?2, created_at_ms = ?3, deleted_at_ms = NULL, last_seen_ms = ?4, hits = ?5, strength = ?6, tier = ?7 WHERE id = ?8",
                                params![clean, source, ts, last_seen.max(local_last_seen), hits.max(local_hits.max(1) as u32) as i64, strength.max(local_strength), tier, id],
                            )
                            .map_err(|e| e.to_string())?;
                            merged += 1;
                        }
                    } else {
                        // Monotonic merge of reinforcement metadata & durability tier without triggering broadcast loops.
                        let next_seen = local_last_seen.max(last_seen);
                        let next_hits = local_hits.max(hits as i64);
                        let next_strength = local_strength.max(strength);
                        let next_tier = higher_memory_tier(&local_tier, tier);
                        if next_seen > local_last_seen
                            || next_hits > local_hits
                            || next_strength > local_strength
                            || next_tier != local_tier
                        {
                            let _ = conn.execute(
                                "UPDATE memories SET last_seen_ms = ?1, hits = ?2, strength = ?3, tier = ?4 WHERE id = ?5",
                                params![next_seen, next_hits, next_strength, next_tier, id],
                            );
                        }
                    }
                }
            }
        }
        Ok(merged)
    }

    pub fn count_memories(&self) -> Result<usize, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM memories WHERE deleted_at_ms IS NULL", [], |row| row.get(0))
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

    pub fn record_episode(&self, ep: &EpisodeInput) -> Result<i64, String> {
        let now = now_ms();
        let sync_key = episode_sync_key(
            &ep.node_id,
            &ep.brain_rev,
            now,
            &ep.user_text,
            &ep.assistant_text,
            &ep.tools_json,
            ep.tool_errors,
            ep.interrupted,
            ep.latency_ms,
        );
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        conn.execute(
            "INSERT INTO episodes (brain_rev, node_id, user_text, assistant_text, tools_json, tool_errors, reflex_id, interrupted, latency_ms, friction_score, created_at_ms, sync_key)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                ep.brain_rev,
                ep.node_id,
                ep.user_text,
                ep.assistant_text,
                ep.tools_json,
                ep.tool_errors as i64,
                ep.reflex_id,
                if ep.interrupted { 1i64 } else { 0i64 },
                ep.latency_ms as i64,
                ep.friction_score,
                now,
                sync_key
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(conn.last_insert_rowid())
    }

    pub fn list_episodes(&self, since_ms: i64, limit: usize) -> Result<Vec<EpisodeRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, brain_rev, node_id, user_text, assistant_text, tools_json, tool_errors, reflex_id, interrupted, latency_ms, friction_score, created_at_ms, COALESCE(sync_key, '')
                 FROM episodes WHERE created_at_ms >= ?1
                 ORDER BY created_at_ms DESC, id DESC LIMIT ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![since_ms, limit.min(500) as i64], row_to_episode)
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        out.reverse();
        Ok(out)
    }

    pub fn merge_episodes(&self, records: &[EpisodeRecord]) -> Result<usize, String> {
        if records.is_empty() {
            return Ok(0);
        }
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let fallback_now = now_ms();
        let mut inserted = 0usize;
        for rec in records {
            let node_id = rec.node_id.trim();
            if node_id.is_empty()
                || (rec.user_text.trim().is_empty() && rec.assistant_text.trim().is_empty())
            {
                continue;
            }
            let ts = if rec.created_at_ms > 0 {
                rec.created_at_ms
            } else {
                fallback_now
            };
            let sync_key = if rec.sync_key.trim().is_empty() {
                episode_sync_key(
                    node_id,
                    &rec.brain_rev,
                    ts,
                    &rec.user_text,
                    &rec.assistant_text,
                    &rec.tools_json,
                    rec.tool_errors,
                    rec.interrupted,
                    rec.latency_ms,
                )
            } else {
                rec.sync_key.trim().to_string()
            };
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM episodes
                        WHERE sync_key = ?1
                           OR (node_id = ?2 AND created_at_ms = ?3 AND user_text = ?4 AND assistant_text = ?5)
                    )",
                    params![sync_key, node_id, ts, rec.user_text, rec.assistant_text],
                    |r| r.get(0),
                )
                .unwrap_or(false);
            if exists {
                continue;
            }
            let n = conn
                .execute(
                    "INSERT OR IGNORE INTO episodes (brain_rev, node_id, user_text, assistant_text, tools_json, tool_errors, reflex_id, interrupted, latency_ms, friction_score, created_at_ms, sync_key)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                    params![
                        rec.brain_rev,
                        node_id,
                        rec.user_text,
                        rec.assistant_text,
                        rec.tools_json,
                        rec.tool_errors as i64,
                        rec.reflex_id,
                        if rec.interrupted { 1i64 } else { 0i64 },
                        rec.latency_ms as i64,
                        rec.friction_score,
                        ts,
                        sync_key
                    ],
                )
                .map_err(|e| e.to_string())?;
            inserted += n;
        }
        Ok(inserted)
    }

    pub fn list_friction_episodes(
        &self,
        since_ms: i64,
        min_friction: f64,
        limit: usize,
    ) -> Result<Vec<EpisodeRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, brain_rev, node_id, user_text, assistant_text, tools_json, tool_errors, reflex_id, interrupted, latency_ms, friction_score, created_at_ms, COALESCE(sync_key, '')
                 FROM episodes WHERE created_at_ms >= ?1 AND friction_score >= ?2
                 ORDER BY friction_score DESC, id DESC LIMIT ?3",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(
                params![since_ms, min_friction, limit.min(200) as i64],
                row_to_episode,
            )
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn brain_rev_stats(&self, brain_rev: &str) -> Result<RevStats, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let (count, avg_f, err_cnt, int_cnt): (i64, f64, i64, i64) = conn
            .query_row(
                "SELECT COUNT(*), COALESCE(AVG(friction_score), 0.0),
                        COALESCE(SUM(CASE WHEN tool_errors > 0 THEN 1 ELSE 0 END), 0),
                        COALESCE(SUM(CASE WHEN interrupted != 0 THEN 1 ELSE 0 END), 0)
                 FROM episodes WHERE brain_rev = ?1",
                params![brain_rev],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .map_err(|e| e.to_string())?;
        let n = count.max(0) as usize;
        let denom = if n == 0 { 1.0 } else { n as f64 };
        Ok(RevStats {
            brain_rev: brain_rev.to_string(),
            episodes: n,
            avg_friction: avg_f,
            tool_error_rate: (err_cnt as f64) / denom,
            interruption_rate: (int_cnt as f64) / denom,
        })
    }

    pub fn recent_episode_summary(&self, since_ms: i64) -> Result<(usize, f64), String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let (count, avg_f): (i64, f64) = conn
            .query_row(
                "SELECT COUNT(*), COALESCE(AVG(friction_score), 0.0)
                 FROM episodes WHERE created_at_ms >= ?1",
                params![since_ms],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|e| e.to_string())?;
        Ok((count.max(0) as usize, avg_f))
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

    pub fn record_evolution(&self, rec: &NewEvolutionRecord) -> Result<i64, String> {
        let now = now_ms();
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        conn.execute(
            "INSERT INTO evolution_archive (parent_rev, candidate_rev, layer, trigger_summary, proposal, snapshot_before, eval_passed, eval_report, status, baseline_friction, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)",
            params![
                rec.parent_rev,
                rec.candidate_rev,
                rec.layer,
                rec.trigger_summary,
                rec.proposal,
                rec.snapshot_before,
                if rec.eval_passed { 1i64 } else { 0i64 },
                rec.eval_report,
                rec.status,
                rec.baseline_friction,
                now
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(conn.last_insert_rowid())
    }

    pub fn list_evolutions(&self, limit: usize) -> Result<Vec<EvolutionRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, parent_rev, candidate_rev, layer, trigger_summary, proposal, snapshot_before, eval_passed, eval_report, status, baseline_friction, post_friction, created_at_ms, updated_at_ms
                 FROM evolution_archive ORDER BY id DESC LIMIT ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![limit.min(200) as i64], row_to_evolution)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn latest_applied_evolution(&self) -> Result<Option<EvolutionRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, parent_rev, candidate_rev, layer, trigger_summary, proposal, snapshot_before, eval_passed, eval_report, status, baseline_friction, post_friction, created_at_ms, updated_at_ms
                 FROM evolution_archive WHERE status = 'applied' ORDER BY id DESC LIMIT 1",
            )
            .map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query_map([], row_to_evolution)
            .map_err(|e| e.to_string())?;
        rows.next()
            .transpose()
            .map_err(|e| e.to_string())
    }

    pub fn update_evolution_status(
        &self,
        id: i64,
        status: &str,
        post_friction: Option<f64>,
    ) -> Result<(), String> {
        let now = now_ms();
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        match post_friction {
            Some(pf) => {
                conn.execute(
                    "UPDATE evolution_archive SET status = ?1, post_friction = ?2, updated_at_ms = ?3 WHERE id = ?4",
                    params![status, pf, now, id],
                )
                .map_err(|e| e.to_string())?;
            }
            None => {
                conn.execute(
                    "UPDATE evolution_archive SET status = ?1, updated_at_ms = ?2 WHERE id = ?3",
                    params![status, now, id],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }

    pub fn count_evolutions_since(&self, since_ms: i64) -> Result<usize, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM evolution_archive WHERE created_at_ms >= ?1 AND status IN ('applied', 'pending_decision')",
                params![since_ms],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        Ok(count.max(0) as usize)
    }
}

fn prune_decayed_memories_conn(conn: &Connection) -> Result<usize, String> {
    let now = now_ms();
    let mut stmt = conn
        .prepare(
            "SELECT id, source, hits, strength, last_seen_ms, tier
             FROM memories
             WHERE deleted_at_ms IS NULL AND source = 'voice_synthesis' AND tier = 'working' AND hits <= 1",
        )
        .map_err(|e| e.to_string())?;
    let rows: Vec<(i64, String, u32, f64, i64, String)> = stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get::<_, i64>(2)?.max(1) as u32,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .collect();
    let mut pruned = 0usize;
    for (id, source, hits, strength, last_seen_ms, tier) in rows {
        if memory_recall_score_tiered(&tier, &source, hits, strength, last_seen_ms, now)
            < MEMORY_PRUNE_MIN_SCORE
        {
            let n = conn
                .execute(
                    "UPDATE memories SET deleted_at_ms = ?1 WHERE id = ?2 AND deleted_at_ms IS NULL",
                    params![now, id],
                )
                .map_err(|e| e.to_string())?;
            pruned += n;
        }
    }
    Ok(pruned)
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

fn message_sync_key(thread_id: &str, role: &str, text: &str, created_at_ms: i64) -> String {
    crate::scm::scm_rev_hash(&format!("{thread_id}\0{role}\0{created_at_ms}\0{}", text.trim()))
}

#[allow(clippy::too_many_arguments)]
fn episode_sync_key(
    node_id: &str,
    brain_rev: &str,
    created_at_ms: i64,
    user_text: &str,
    assistant_text: &str,
    tools_json: &str,
    tool_errors: u32,
    interrupted: bool,
    latency_ms: u64,
) -> String {
    crate::scm::scm_rev_hash(&format!(
        "{node_id}\0{brain_rev}\0{created_at_ms}\0{}\0{}\0{tools_json}\0{tool_errors}\0{interrupted}\0{latency_ms}",
        user_text.trim(),
        assistant_text.trim()
    ))
}

fn row_to_episode(r: &rusqlite::Row<'_>) -> rusqlite::Result<EpisodeRecord> {
    let id = r.get(0)?;
    let brain_rev: String = r.get(1)?;
    let node_id: String = r.get(2)?;
    let user_text: String = r.get(3)?;
    let assistant_text: String = r.get(4)?;
    let tools_json: String = r.get(5)?;
    let tool_errors = r.get::<_, i64>(6)?.max(0) as u32;
    let reflex_id = r.get(7)?;
    let interrupted = r.get::<_, i64>(8)? != 0;
    let latency_ms = r.get::<_, i64>(9)?.max(0) as u64;
    let friction_score = r.get(10)?;
    let created_at_ms = r.get(11)?;
    let raw_key: String = r.get(12)?;
    let sync_key = if raw_key.trim().is_empty() {
        episode_sync_key(
            &node_id,
            &brain_rev,
            created_at_ms,
            &user_text,
            &assistant_text,
            &tools_json,
            tool_errors,
            interrupted,
            latency_ms,
        )
    } else {
        raw_key
    };
    Ok(EpisodeRecord {
        id,
        sync_key,
        brain_rev,
        node_id,
        user_text,
        assistant_text,
        tools_json,
        tool_errors,
        reflex_id,
        interrupted,
        latency_ms,
        friction_score,
        created_at_ms,
    })
}

fn row_to_evolution(r: &rusqlite::Row<'_>) -> rusqlite::Result<EvolutionRecord> {
    Ok(EvolutionRecord {
        id: r.get(0)?,
        parent_rev: r.get(1)?,
        candidate_rev: r.get(2)?,
        layer: r.get(3)?,
        trigger_summary: r.get(4)?,
        proposal: r.get(5)?,
        snapshot_before: r.get(6)?,
        eval_passed: r.get::<_, i64>(7)? != 0,
        eval_report: r.get(8)?,
        status: r.get(9)?,
        baseline_friction: r.get(10)?,
        post_friction: r.get(11)?,
        created_at_ms: r.get(12)?,
        updated_at_ms: r.get(13)?,
    })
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

impl NodeStore {
    pub fn create_timer(
        &self,
        kind: &str,
        label: &str,
        fire_at_ms: i64,
        duration_ms: i64,
        node_id: &str,
    ) -> Result<TimerRecord, String> {
        static TIMER_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let clean_kind = match kind.trim().to_ascii_lowercase().as_str() {
            "alarm" => "alarm",
            "reminder" => "reminder",
            _ => "timer",
        };
        let clean_label = if label.trim().is_empty() {
            match clean_kind {
                "alarm" => "Alarm".to_string(),
                "reminder" => "Reminder".to_string(),
                _ => "Timer".to_string(),
            }
        } else {
            label.trim().to_string()
        };
        let now = now_ms();
        let seq = TIMER_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let clean_node = if node_id.trim().is_empty() {
            "node"
        } else {
            node_id.trim()
        };
        let id = format!("{clean_node}-{now}-{seq}");
        let rec = TimerRecord {
            id,
            kind: clean_kind.to_string(),
            label: clean_label,
            fire_at_ms,
            duration_ms: duration_ms.max(0),
            status: "active".to_string(),
            node_id: clean_node.to_string(),
            created_at_ms: now,
            updated_at_ms: now,
        };
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        conn.execute(
            "INSERT INTO timers (id, kind, label, fire_at_ms, duration_ms, status, node_id, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                rec.id,
                rec.kind,
                rec.label,
                rec.fire_at_ms,
                rec.duration_ms,
                rec.status,
                rec.node_id,
                rec.created_at_ms,
                rec.updated_at_ms
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(rec)
    }

    pub fn list_timers(&self, include_finished: bool) -> Result<Vec<TimerRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let sql = if include_finished {
            "SELECT id, kind, label, fire_at_ms, duration_ms, status, node_id, created_at_ms, updated_at_ms
             FROM timers
             ORDER BY fire_at_ms ASC, created_at_ms ASC
             LIMIT 200"
        } else {
            "SELECT id, kind, label, fire_at_ms, duration_ms, status, node_id, created_at_ms, updated_at_ms
             FROM timers
             WHERE status = 'active'
             ORDER BY fire_at_ms ASC, created_at_ms ASC
             LIMIT 200"
        };
        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], row_to_timer)
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn list_timers_for_sync(
        &self,
        since_ms: i64,
        limit: usize,
    ) -> Result<Vec<TimerRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, kind, label, fire_at_ms, duration_ms, status, node_id, created_at_ms, updated_at_ms
                 FROM timers
                 WHERE updated_at_ms >= ?1
                 ORDER BY updated_at_ms ASC
                 LIMIT ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![since_ms, limit.min(500) as i64], row_to_timer)
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn merge_timers(&self, records: &[TimerRecord]) -> Result<usize, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let mut merged = 0usize;
        for rec in records {
            if rec.id.trim().is_empty() {
                continue;
            }
            let existing: Option<(i64, String)> = conn
                .query_row(
                    "SELECT updated_at_ms, status FROM timers WHERE id = ?1",
                    params![rec.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .ok();
            let incoming_terminal = matches!(rec.status.as_str(), "cancelled" | "fired");
            let should_apply = match existing {
                None => true,
                Some((cur_ts, cur_status)) => {
                    let cur_terminal = matches!(cur_status.as_str(), "cancelled" | "fired");
                    rec.updated_at_ms > cur_ts
                        || (rec.updated_at_ms == cur_ts && incoming_terminal && !cur_terminal)
                }
            };
            if !should_apply {
                continue;
            }
            conn.execute(
                "INSERT INTO timers (id, kind, label, fire_at_ms, duration_ms, status, node_id, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(id) DO UPDATE SET
                   kind = excluded.kind,
                   label = excluded.label,
                   fire_at_ms = excluded.fire_at_ms,
                   duration_ms = excluded.duration_ms,
                   status = excluded.status,
                   node_id = excluded.node_id,
                   created_at_ms = excluded.created_at_ms,
                   updated_at_ms = excluded.updated_at_ms",
                params![
                    rec.id,
                    rec.kind,
                    rec.label,
                    rec.fire_at_ms,
                    rec.duration_ms,
                    rec.status,
                    rec.node_id,
                    rec.created_at_ms,
                    rec.updated_at_ms
                ],
            )
            .map_err(|e| e.to_string())?;
            merged += 1;
        }
        Ok(merged)
    }

    pub fn cancel_timers(&self, query: &str) -> Result<Vec<TimerRecord>, String> {
        let q = query.trim().to_lowercase();
        let active = self.list_timers(false)?;
        if active.is_empty() {
            return Ok(vec![]);
        }
        let targets: Vec<TimerRecord> = if q.is_empty() {
            if active.len() == 1 {
                active
            } else {
                return Err(format!(
                    "{} active timers found; specify a label, kind, id, or 'all'",
                    active.len()
                ));
            }
        } else if q == "all" {
            active
        } else {
            active
                .into_iter()
                .filter(|t| {
                    t.id.eq_ignore_ascii_case(&q)
                        || t.label.to_lowercase().contains(&q)
                        || t.kind.to_lowercase().contains(&q)
                })
                .collect()
        };
        if targets.is_empty() {
            return Ok(vec![]);
        }
        let now = now_ms();
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let mut cancelled = Vec::with_capacity(targets.len());
        for mut t in targets {
            let changed = conn
                .execute(
                    "UPDATE timers SET status = 'cancelled', updated_at_ms = ?1 WHERE id = ?2 AND status = 'active'",
                    params![now, t.id],
                )
                .map_err(|e| e.to_string())?;
            if changed > 0 {
                t.status = "cancelled".to_string();
                t.updated_at_ms = now;
                cancelled.push(t);
            }
        }
        Ok(cancelled)
    }

    pub fn snooze_timer(&self, query: &str, minutes: u64) -> Result<Option<TimerRecord>, String> {
        let q = query.trim().to_lowercase();
        let mins = minutes.clamp(1, 180) as i64;
        let now = now_ms();
        let recent_fired_cutoff = now.saturating_sub(15 * 60_000);
        let all = self.list_timers(true)?;
        let matches_q = |t: &&TimerRecord| -> bool {
            if q.is_empty() {
                return true;
            }
            t.id.eq_ignore_ascii_case(&q)
                || t.label.to_lowercase().contains(&q)
                || t.kind.to_lowercase().contains(&q)
        };
        // Prefer the most recently fired (within 15 min), otherwise nearest active.
        let candidate = all
            .iter()
            .filter(|t| t.status == "fired" && t.updated_at_ms >= recent_fired_cutoff)
            .filter(matches_q)
            .max_by_key(|t| t.updated_at_ms)
            .or_else(|| {
                all.iter()
                    .filter(|t| t.status == "active")
                    .filter(matches_q)
                    .min_by_key(|t| t.fire_at_ms)
            })
            .cloned();
        let Some(mut rec) = candidate else {
            return Ok(None);
        };
        let new_fire = now.saturating_add(mins * 60_000);
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let changed = conn
            .execute(
                "UPDATE timers SET status = 'active', fire_at_ms = ?1, duration_ms = ?2, updated_at_ms = ?3 WHERE id = ?4",
                params![new_fire, mins * 60_000, now, rec.id],
            )
            .map_err(|e| e.to_string())?;
        if changed == 0 {
            return Ok(None);
        }
        rec.status = "active".to_string();
        rec.fire_at_ms = new_fire;
        rec.duration_ms = mins * 60_000;
        rec.updated_at_ms = now;
        Ok(Some(rec))
    }

    pub fn due_timers(&self, now_ms: i64) -> Result<Vec<TimerRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, kind, label, fire_at_ms, duration_ms, status, node_id, created_at_ms, updated_at_ms
                 FROM timers
                 WHERE status = 'active' AND fire_at_ms <= ?1
                 ORDER BY fire_at_ms ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![now_ms], row_to_timer)
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn mark_timer_fired(&self, id: &str, now_ms: i64) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned".to_string())?;
        let changed = conn
            .execute(
                "UPDATE timers SET status = 'fired', updated_at_ms = ?1 WHERE id = ?2 AND status = 'active'",
                params![now_ms, id],
            )
            .map_err(|e| e.to_string())?;
        Ok(changed > 0)
    }
}

fn row_to_timer(row: &rusqlite::Row<'_>) -> rusqlite::Result<TimerRecord> {
    Ok(TimerRecord {
        id: row.get(0)?,
        kind: row.get(1)?,
        label: row.get(2)?,
        fire_at_ms: row.get(3)?,
        duration_ms: row.get(4)?,
        status: row.get(5)?,
        node_id: row.get(6)?,
        created_at_ms: row.get(7)?,
        updated_at_ms: row.get(8)?,
    })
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
}
