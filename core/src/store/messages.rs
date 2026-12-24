use super::{build_fts_query, escape_like, now_ms, NodeStore};
pub use crate::types::ThreadMessage;
use rusqlite::params;
use serde::{Deserialize, Serialize};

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


pub const CONTEXT_WINDOW_MS: i64 = 30 * 60 * 1000;
const CONTEXT_RESET_KV_KEY: &str = "context:reset_ms";

impl NodeStore {
    pub fn reset_conversation_context(&self) -> Result<i64, String> {
        let ts = now_ms();
        self.kv_set(CONTEXT_RESET_KV_KEY, &ts.to_string())?;
        Ok(ts)
    }

    pub fn list_recent_context_messages(
        &self,
        thread_id: &str,
        limit: usize,
        max_age_ms: i64,
    ) -> Result<Vec<ThreadMessage>, String> {
        let reset_ms = self
            .kv_get(CONTEXT_RESET_KV_KEY)
            .ok()
            .flatten()
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0);
        let cutoff = now_ms().saturating_sub(max_age_ms).max(reset_ms);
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


}

pub(super) fn message_sync_key(thread_id: &str, role: &str, text: &str, created_at_ms: i64) -> String {
    crate::profile::fnv1a_hex(&format!("{thread_id}\0{role}\0{created_at_ms}\0{}", text.trim()))
}
