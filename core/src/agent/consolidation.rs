use crate::config::tz_offset_secs;
use crate::llm::{apply_consolidation_actions, propose_memory_consolidation};
use crate::mesh::{broadcast_and_sync, SyncKind};
use crate::node::{local_hhmm_mins, now_unix_ms, AppState};
use crate::prompt::{is_in_quiet_hours, DEFAULT_QUIET_HOURS};
use std::time::Duration;
use tracing::{info, warn};

/// Sleep-time memory maintenance: once per 24h during quiet hours, consolidate duplicates
/// via the configured text LLM and prune decayed working memories.
pub fn spawn_memory_maintenance_loop(state: AppState) {
    tokio::spawn(async move {
        let mut last_run_ms: i64 = 0;
        loop {
            tokio::time::sleep(Duration::from_secs(3600)).await;
            let now = now_unix_ms();
            if now.saturating_sub(last_run_ms) < 20 * 3_600_000 {
                continue;
            }
            if !is_in_quiet_hours(local_hhmm_mins(tz_offset_secs()), Some(DEFAULT_QUIET_HOURS)) {
                continue;
            }
            last_run_ms = now;

            let mut changed = state.store.prune_decayed_memories().unwrap_or(0) > 0;
            let llm = state.config.text_llm_config();
            if llm.is_configured() {
                let records = state.store.list_memory_records(0, 200).unwrap_or_default();
                let known = state.known_context().await;
                match propose_memory_consolidation(&state.http, llm, &records, &known).await {
                    Ok(actions) if !actions.is_empty() => {
                        match apply_consolidation_actions(&state.store, &actions) {
                            Ok(summary) => {
                                info!("sleep-time memory consolidation: {summary}");
                                changed = true;
                            }
                            Err(e) => warn!("memory consolidation apply failed: {e}"),
                        }
                    }
                    Ok(_) => {}
                    Err(e) => warn!("memory consolidation skipped: {e}"),
                }
            }
            if changed {
                broadcast_and_sync(state.clone(), SyncKind::Memories).await;
            }
        }
    });
}

