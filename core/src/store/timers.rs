use super::{now_ms, NodeStore};
use rusqlite::params;
use serde::{Deserialize, Serialize};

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

