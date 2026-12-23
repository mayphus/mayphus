use super::{now_ms, NodeStore};
use rusqlite::params;
use serde::{Deserialize, Serialize};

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


impl NodeStore {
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
