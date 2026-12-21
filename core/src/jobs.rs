use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRecord {
    pub id: i64,
    pub title: String,
    pub kind: String,
    pub payload_json: String,
    pub status: String,
    pub attempts: u32,
    pub max_attempts: u32,
    pub last_error: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub run_after_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobStep {
    pub id: i64,
    pub job_id: i64,
    pub step_name: String,
    pub status: String,
    pub output: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionRecord {
    pub id: i64,
    pub job_id: i64,
    pub question: String,
    pub status: String,
    pub answer: Option<String>,
    pub created_at_ms: i64,
    pub resolved_at_ms: Option<i64>,
}

pub struct JobStore {
    conn: Mutex<Connection>,
}

impl JobStore {
    pub fn open(data_dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(data_dir).map_err(|e| format!("create data dir: {e}"))?;
        let db_path = data_dir.join("jobs.db");
        let conn = Connection::open(db_path).map_err(|e| format!("open jobs.db: {e}"))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 3000;
             CREATE TABLE IF NOT EXISTS jobs (
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               title TEXT NOT NULL,
               kind TEXT NOT NULL,
               payload_json TEXT NOT NULL,
               status TEXT NOT NULL DEFAULT 'queued',
               attempts INTEGER NOT NULL DEFAULT 0,
               max_attempts INTEGER NOT NULL DEFAULT 3,
               last_error TEXT,
               created_at_ms INTEGER NOT NULL,
               updated_at_ms INTEGER NOT NULL,
               run_after_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_jobs_status_run_after ON jobs(status, run_after_ms, id);
             CREATE TABLE IF NOT EXISTS job_steps (
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               job_id INTEGER NOT NULL,
               step_name TEXT NOT NULL,
               status TEXT NOT NULL,
               output TEXT NOT NULL,
               created_at_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS decisions (
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               job_id INTEGER NOT NULL,
               question TEXT NOT NULL,
               status TEXT NOT NULL DEFAULT 'pending',
               answer TEXT,
               created_at_ms INTEGER NOT NULL,
               resolved_at_ms INTEGER
             );
             CREATE INDEX IF NOT EXISTS idx_decisions_status ON decisions(status, id);",
        )
        .map_err(|e| format!("init jobs schema: {e}"))?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn enqueue_job(
        &self,
        title: &str,
        kind: &str,
        payload_json: &str,
        max_attempts: u32,
    ) -> Result<i64, String> {
        let ts = now_ms();
        let max_att = max_attempts.max(1);
        let conn = self.conn.lock().map_err(|_| "jobs lock poisoned")?;
        conn.execute(
            "INSERT INTO jobs (title, kind, payload_json, status, attempts, max_attempts, created_at_ms, updated_at_ms, run_after_ms)
             VALUES (?1, ?2, ?3, 'queued', 0, ?4, ?5, ?5, ?5)",
            params![title, kind, payload_json, max_att, ts],
        )
        .map_err(|e| format!("enqueue job: {e}"))?;
        Ok(conn.last_insert_rowid())
    }

    pub fn recover_interrupted(&self) -> Result<usize, String> {
        let ts = now_ms();
        let conn = self.conn.lock().map_err(|_| "jobs lock poisoned")?;
        conn.execute(
            "UPDATE jobs SET status = 'queued', updated_at_ms = ?1 WHERE status = 'running'",
            params![ts],
        )
        .map_err(|e| format!("recover jobs: {e}"))
    }

    pub fn claim_next_due(&self, at_ms: i64) -> Result<Option<JobRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "jobs lock poisoned")?;
        conn.execute_batch("BEGIN IMMEDIATE")
            .map_err(|e| format!("begin claim: {e}"))?;
        let res = (|| -> Result<Option<JobRecord>, String> {
            let mut stmt = conn
                .prepare(
                    "SELECT id, title, kind, payload_json, status, attempts, max_attempts, last_error, created_at_ms, updated_at_ms, run_after_ms
                     FROM jobs
                     WHERE status = 'queued' AND run_after_ms <= ?1
                     ORDER BY id ASC
                     LIMIT 1",
                )
                .map_err(|e| format!("prepare claim: {e}"))?;
            let mut rows = stmt
                .query_map(params![at_ms], row_to_job)
                .map_err(|e| format!("query claim: {e}"))?;
            let Some(job) = rows.next().transpose().map_err(|e| format!("read job: {e}"))? else {
                return Ok(None);
            };
            drop(rows);
            drop(stmt);
            let new_attempts = job.attempts + 1;
            conn.execute(
                "UPDATE jobs SET status = 'running', attempts = ?1, updated_at_ms = ?2 WHERE id = ?3",
                params![new_attempts, at_ms, job.id],
            )
            .map_err(|e| format!("mark running: {e}"))?;
            Ok(Some(JobRecord {
                status: "running".into(),
                attempts: new_attempts,
                updated_at_ms: at_ms,
                ..job
            }))
        })();
        finish_tx(&conn, res)
    }

    pub fn record_step(
        &self,
        job_id: i64,
        step_name: &str,
        status: &str,
        output: &str,
    ) -> Result<i64, String> {
        let ts = now_ms();
        let conn = self.conn.lock().map_err(|_| "jobs lock poisoned")?;
        conn.execute(
            "INSERT INTO job_steps (job_id, step_name, status, output, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![job_id, step_name, status, output, ts],
        )
        .map_err(|e| format!("record step: {e}"))?;
        Ok(conn.last_insert_rowid())
    }

    pub fn mark_done(&self, job_id: i64) -> Result<(), String> {
        let ts = now_ms();
        let conn = self.conn.lock().map_err(|_| "jobs lock poisoned")?;
        conn.execute(
            "UPDATE jobs SET status = 'done', updated_at_ms = ?1 WHERE id = ?2",
            params![ts, job_id],
        )
        .map_err(|e| format!("mark done: {e}"))?;
        Ok(())
    }

    pub fn mark_retry_or_failed(
        &self,
        job_id: i64,
        error: &str,
        backoff_ms: i64,
    ) -> Result<String, String> {
        let ts = now_ms();
        let conn = self.conn.lock().map_err(|_| "jobs lock poisoned")?;
        let (attempts, max_attempts): (u32, u32) = conn
            .query_row(
                "SELECT attempts, max_attempts FROM jobs WHERE id = ?1",
                params![job_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|e| format!("load job attempts: {e}"))?;
        let next_status = if attempts >= max_attempts {
            "failed"
        } else {
            "queued"
        };
        let run_after = if next_status == "queued" {
            ts + backoff_ms.max(0)
        } else {
            ts
        };
        conn.execute(
            "UPDATE jobs SET status = ?1, last_error = ?2, updated_at_ms = ?3, run_after_ms = ?4 WHERE id = ?5",
            params![next_status, error, ts, run_after, job_id],
        )
        .map_err(|e| format!("update retry/failed: {e}"))?;
        Ok(next_status.into())
    }

    pub fn request_decision(&self, job_id: i64, question: &str) -> Result<i64, String> {
        let ts = now_ms();
        let conn = self.conn.lock().map_err(|_| "jobs lock poisoned")?;
        conn.execute_batch("BEGIN IMMEDIATE")
            .map_err(|e| format!("begin decision: {e}"))?;
        let res = (|| -> Result<i64, String> {
            conn.execute(
                "INSERT INTO decisions (job_id, question, status, created_at_ms)
                 VALUES (?1, ?2, 'pending', ?3)",
                params![job_id, question, ts],
            )
            .map_err(|e| format!("insert decision: {e}"))?;
            let did = conn.last_insert_rowid();
            conn.execute(
                "UPDATE jobs SET status = 'waiting_decision', updated_at_ms = ?1 WHERE id = ?2",
                params![ts, job_id],
            )
            .map_err(|e| format!("pause job for decision: {e}"))?;
            Ok(did)
        })();
        finish_tx(&conn, res)
    }

    pub fn resolve_decision(
        &self,
        decision_id: i64,
        approved: bool,
        answer: &str,
    ) -> Result<i64, String> {
        let ts = now_ms();
        let conn = self.conn.lock().map_err(|_| "jobs lock poisoned")?;
        conn.execute_batch("BEGIN IMMEDIATE")
            .map_err(|e| format!("begin resolve: {e}"))?;
        let res = (|| -> Result<i64, String> {
            let job_id: i64 = conn
                .query_row(
                    "SELECT job_id FROM decisions WHERE id = ?1",
                    params![decision_id],
                    |r| r.get(0),
                )
                .map_err(|e| format!("decision not found: {e}"))?;
            let d_status = if approved { "approved" } else { "rejected" };
            let j_status = if approved { "queued" } else { "cancelled" };
            conn.execute(
                "UPDATE decisions SET status = ?1, answer = ?2, resolved_at_ms = ?3 WHERE id = ?4",
                params![d_status, answer, ts, decision_id],
            )
            .map_err(|e| format!("resolve decision: {e}"))?;
            conn.execute(
                "UPDATE jobs SET status = ?1, updated_at_ms = ?2, run_after_ms = ?2 WHERE id = ?3",
                params![j_status, ts, job_id],
            )
            .map_err(|e| format!("resume/cancel job: {e}"))?;
            Ok(job_id)
        })();
        finish_tx(&conn, res)
    }

    pub fn list_jobs(&self, limit: usize) -> Result<Vec<JobRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "jobs lock poisoned")?;
        let mut stmt = conn
            .prepare(
                "SELECT id, title, kind, payload_json, status, attempts, max_attempts, last_error, created_at_ms, updated_at_ms, run_after_ms
                 FROM jobs ORDER BY id DESC LIMIT ?1",
            )
            .map_err(|e| format!("prepare list_jobs: {e}"))?;
        let rows = stmt
            .query_map(params![limit.min(200) as i64], row_to_job)
            .map_err(|e| format!("query list_jobs: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("read list_jobs: {e}"))
    }

    pub fn list_pending_decisions(&self, limit: usize) -> Result<Vec<DecisionRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "jobs lock poisoned")?;
        let mut stmt = conn
            .prepare(
                "SELECT id, job_id, question, status, answer, created_at_ms, resolved_at_ms
                 FROM decisions WHERE status = 'pending' ORDER BY id ASC LIMIT ?1",
            )
            .map_err(|e| format!("prepare decisions: {e}"))?;
        let rows = stmt
            .query_map(params![limit.min(200) as i64], |r| {
                Ok(DecisionRecord {
                    id: r.get(0)?,
                    job_id: r.get(1)?,
                    question: r.get(2)?,
                    status: r.get(3)?,
                    answer: r.get(4)?,
                    created_at_ms: r.get(5)?,
                    resolved_at_ms: r.get(6)?,
                })
            })
            .map_err(|e| format!("query decisions: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("read decisions: {e}"))
    }
}

fn finish_tx<T>(conn: &Connection, res: Result<T, String>) -> Result<T, String> {
    match res {
        Ok(val) => {
            conn.execute_batch("COMMIT")
                .map_err(|e| format!("commit tx: {e}"))?;
            Ok(val)
        }
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(err)
        }
    }
}

fn row_to_job(r: &rusqlite::Row<'_>) -> rusqlite::Result<JobRecord> {
    Ok(JobRecord {
        id: r.get(0)?,
        title: r.get(1)?,
        kind: r.get(2)?,
        payload_json: r.get(3)?,
        status: r.get(4)?,
        attempts: r.get(5)?,
        max_attempts: r.get(6)?,
        last_error: r.get(7)?,
        created_at_ms: r.get(8)?,
        updated_at_ms: r.get(9)?,
        run_after_ms: r.get(10)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("mayphus-jobs-{tag}-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&p);
        p
    }

    #[test]
    fn job_lifecycle_recovery_retry_and_dead_letter() {
        let dir = temp_dir("life");
        let store = JobStore::open(&dir).expect("open jobs db");
        let jid = store.enqueue_job("Sync memory", "sync", "{}", 2).unwrap();

        let claimed = store.claim_next_due(now_ms()).unwrap().expect("job due");
        assert_eq!(claimed.id, jid);
        assert_eq!(claimed.attempts, 1);
        assert_eq!(claimed.status, "running");

        store.record_step(jid, "fetch", "ok", "got 3 notes").unwrap();
        assert_eq!(store.recover_interrupted().unwrap(), 1);

        let reclaimed = store.claim_next_due(now_ms()).unwrap().expect("reclaimed");
        assert_eq!(reclaimed.attempts, 2);

        let s1 = store.mark_retry_or_failed(jid, "timeout", 0).unwrap();
        assert_eq!(s1, "failed");
        assert!(store.claim_next_due(now_ms()).unwrap().is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decision_pauses_and_resumes_job() {
        let dir = temp_dir("dec");
        let store = JobStore::open(&dir).expect("open jobs db");
        let jid = store.enqueue_job("Deploy firmware", "deploy", "{}", 3).unwrap();
        let _ = store.claim_next_due(now_ms()).unwrap().unwrap();

        let did = store.request_decision(jid, "Proceed with flash?").unwrap();
        assert_eq!(store.list_pending_decisions(10).unwrap().len(), 1);
        assert_eq!(store.list_jobs(10).unwrap()[0].status, "waiting_decision");

        let resumed = store.resolve_decision(did, true, "yes").unwrap();
        assert_eq!(resumed, jid);
        assert!(store.list_pending_decisions(10).unwrap().is_empty());
        assert_eq!(store.list_jobs(10).unwrap()[0].status, "queued");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
