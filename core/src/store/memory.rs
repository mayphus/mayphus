use super::{build_fts_query, escape_like, now_ms, NodeStore};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

type ExistingMemoryRow = (i64, i64, Option<i64>, i64, i64, f64, String);
type DedupMemoryRow = (i64, String, String, i64, Option<i64>, i64, i64, f64, String);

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

pub fn normalize_memory_key(raw: &str) -> String {
    raw.trim()
        .replace(['’', '‘'], "'")
        .replace(['“', '”'], "\"")
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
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

impl NodeStore {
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
        let norm_key = normalize_memory_key(clean);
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
        let norm_q = normalize_memory_key(q);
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
        let norm_q = normalize_memory_key(q);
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

    /// Returns highest-scoring active memories for voice injection with reserved tier quotas
    /// (up to 4 preference, 4 profile, 2 working), filling any remaining capacity by score.
    pub fn list_active_memories_for_voice(&self, limit: usize) -> Result<Vec<String>, String> {
        if limit == 0 {
            return Ok(vec![]);
        }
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
        let mut scored: Vec<(f64, i64, i64, String, String)> = Vec::new();
        for row in rows {
            let (id, note, source, hits, strength, last_seen_ms, tier) =
                row.map_err(|e| e.to_string())?;
            let score = memory_recall_score_tiered(&tier, &source, hits, strength, last_seen_ms, now);
            if score >= MEMORY_VOICE_MIN_SCORE {
                scored.push((score, last_seen_ms, id, normalize_memory_tier(&tier).to_string(), note));
            }
        }
        scored.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| b.2.cmp(&a.2))
        });

        let mut picked = vec![false; scored.len()];
        let mut out: Vec<String> = Vec::with_capacity(limit.min(scored.len()));
        let mut pref_cnt = 0usize;
        let mut prof_cnt = 0usize;
        let mut work_cnt = 0usize;

        // Pass 1: reserve tier slots in score order.
        for (idx, (_, _, _, tier, note)) in scored.iter().enumerate() {
            if out.len() >= limit {
                break;
            }
            let take = match tier.as_str() {
                "preference" if pref_cnt < 4 => {
                    pref_cnt += 1;
                    true
                }
                "profile" if prof_cnt < 4 => {
                    prof_cnt += 1;
                    true
                }
                "working" if work_cnt < 2 => {
                    work_cnt += 1;
                    true
                }
                _ => false,
            };
            if take {
                picked[idx] = true;
                out.push(note.clone());
            }
        }

        // Pass 2: fill any remaining capacity with highest-scoring leftovers.
        if out.len() < limit {
            for (idx, (_, _, _, _, note)) in scored.iter().enumerate() {
                if out.len() >= limit {
                    break;
                }
                if !picked[idx] {
                    out.push(note.clone());
                }
            }
        }

        Ok(out)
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
        let norm_q = normalize_memory_key(q);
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
                normalize_memory_key(clean)
            } else {
                normalize_memory_key(&rec.norm_key)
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
            let existing: Option<ExistingMemoryRow> = conn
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


}


pub(super) fn dedup_memory_norm_keys_conn(conn: &Connection) -> Result<usize, String> {
    let rows: Vec<DedupMemoryRow> = {
        let mut stmt = conn
            .prepare(
                "SELECT id, note, norm_key, created_at_ms, deleted_at_ms, last_seen_ms, hits, strength, tier
                 FROM memories
                 ORDER BY id ASC",
            )
            .map_err(|e| e.to_string())?;
        let iter = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        iter.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };

    let mut fixed = 0usize;
    for (id, note, norm_key, row_created, row_deleted, row_seen, row_hits, row_strength, row_tier) in rows {
        let canon = normalize_memory_key(&note);
        if canon.is_empty() || norm_key == canon {
            continue;
        }
        let existing: Option<(i64, Option<i64>, i64, i64, f64, String)> = conn
            .query_row(
                "SELECT id, deleted_at_ms, last_seen_ms, hits, strength, tier
                 FROM memories
                 WHERE norm_key = ?1",
                params![canon],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .ok();
        match existing {
            None => {
                conn.execute(
                    "UPDATE memories SET norm_key = ?1 WHERE id = ?2",
                    params![canon, id],
                )
                .map_err(|e| e.to_string())?;
                fixed += 1;
            }
            Some((keep_id, keep_deleted, keep_seen, keep_hits, keep_strength, keep_tier))
                if keep_id != id =>
            {
                let next_seen = keep_seen.max(row_seen);
                let next_hits = keep_hits.max(row_hits);
                let next_strength = keep_strength.max(row_strength);
                let next_tier = higher_memory_tier(&keep_tier, &row_tier);
                let next_deleted = match (keep_deleted, row_deleted) {
                    (Some(kd), None) if row_created >= kd => None,
                    (kd, _) => kd,
                };
                conn.execute(
                    "UPDATE memories
                     SET last_seen_ms = ?1, hits = ?2, strength = ?3, tier = ?4, deleted_at_ms = ?5
                     WHERE id = ?6",
                    params![next_seen, next_hits, next_strength, next_tier, next_deleted, keep_id],
                )
                .map_err(|e| e.to_string())?;
                conn.execute("DELETE FROM memories WHERE id = ?1", params![id])
                    .map_err(|e| e.to_string())?;
                fixed += 1;
            }
            _ => {}
        }
    }
    Ok(fixed)
}

pub(super) fn prune_decayed_memories_conn(conn: &Connection) -> Result<usize, String> {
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

pub struct ScoredMemory<'a> {
    pub rec: &'a MemoryRecord,
    pub score: f64,
    pub seen_ms: i64,
    pub fading: bool,
}

pub fn score_and_sort_memories(records: &[MemoryRecord], now_ms: i64) -> Vec<ScoredMemory<'_>> {
    let mut scored: Vec<ScoredMemory<'_>> = records
        .iter()
        .map(|rec| {
            let seen_ms = if rec.last_seen_ms > 0 {
                rec.last_seen_ms
            } else {
                rec.created_at_ms
            };
            let score = memory_recall_score_tiered(
                &rec.tier,
                &rec.source,
                rec.hits,
                rec.strength,
                seen_ms,
                now_ms,
            );
            ScoredMemory {
                rec,
                score,
                seen_ms,
                fading: score < MEMORY_VOICE_MIN_SCORE,
            }
        })
        .collect();
    scored.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.seen_ms.cmp(&a.seen_ms))
    });
    scored
}

pub fn filter_memories_by_query<'a>(
    scored: Vec<ScoredMemory<'a>>,
    query: &str,
) -> Vec<ScoredMemory<'a>> {
    let tokens: Vec<String> = query
        .to_lowercase()
        .split_whitespace()
        .map(str::to_string)
        .collect();
    if tokens.is_empty() {
        return scored;
    }
    scored
        .into_iter()
        .filter(|m| {
            let hay = format!("{} {}", m.rec.note, m.rec.source).to_lowercase();
            tokens.iter().all(|tok| hay.contains(tok))
        })
        .collect()
}

pub fn scored_to_json(items: &[ScoredMemory<'_>]) -> Vec<serde_json::Value> {
    items
        .iter()
        .map(|m| {
            let mut val = serde_json::to_value(m.rec).unwrap_or_else(|_| serde_json::json!({}));
            if let Some(obj) = val.as_object_mut() {
                obj.insert("score".into(), serde_json::json!(m.score));
                obj.insert("fading".into(), serde_json::json!(m.fading));
            }
            val
        })
        .collect()
}
