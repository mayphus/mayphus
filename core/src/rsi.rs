use crate::config::{civil_date_time, tz_offset_secs};
use crate::gemini::{call_text_llm, extract_scm_evolution};
use crate::node::{now_unix_ms, reload_brain, AppState};
use crate::scm::{
    check_output_gate, default_scm_source, match_reflex, merge_scm_evolution, parse_program,
    parse_top_level_heads, save_mayphus_scm, scm_rev_hash, validate_reflex_calls, ScmRsiPolicy,
    IMMUTABLE_AUTO_APPLY_ALLOWLIST,
};
use crate::store::{EpisodeRecord, EvolutionRecord, NewEvolutionRecord};
use crate::mesh::{broadcast_and_sync, sync_brain_to_peers, SyncKind};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;
use tracing::{info, warn};

const DAY_MS: i64 = 86_400_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalLayer {
    AutoApply,
    RequireDecision,
    Rejected,
}

impl ProposalLayer {
    pub fn as_str(&self) -> &'static str {
        match self {
            ProposalLayer::AutoApply => "auto_apply",
            ProposalLayer::RequireDecision => "require_decision",
            ProposalLayer::Rejected => "rejected",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalReport {
    pub passed: bool,
    pub safety_ok: bool,
    pub syntax_ok: bool,
    pub reflex_checks_passed: usize,
    pub reflex_checks_total: usize,
    pub gate_checks_passed: usize,
    pub gate_checks_total: usize,
    pub merged_rev: String,
    pub layer: ProposalLayer,
    pub warnings: Vec<String>,
    pub failures: Vec<String>,
}

pub fn classify_proposal_layer(
    policy: &ScmRsiPolicy,
    proposal: &str,
) -> Result<ProposalLayer, String> {
    let trimmed = proposal.trim();
    if trimmed.is_empty() {
        return Ok(ProposalLayer::Rejected);
    }
    let heads = parse_top_level_heads(trimmed)?;
    if heads.is_empty() {
        return Ok(ProposalLayer::Rejected);
    }
    let mut all_auto = true;
    for head in &heads {
        let is_safe_immutable = IMMUTABLE_AUTO_APPLY_ALLOWLIST.contains(&head.as_str());
        let is_policy_auto = policy.auto_apply_heads.iter().any(|h| h == head);
        if !(is_safe_immutable && is_policy_auto) {
            match head.as_str() {
                "rule" | "tool" | "on" | "every" | "define" | "defmacro" | "gate"
                | "quiet-hours" | "prompt" | "reflex" | "fact" | "principle" => {
                    all_auto = false;
                }
                _ => {
                    return Ok(ProposalLayer::Rejected);
                }
            }
        }
    }
    Ok(if all_auto {
        ProposalLayer::AutoApply
    } else {
        ProposalLayer::RequireDecision
    })
}

pub fn evaluate_scm_candidate(
    current_custom: &str,
    proposal: &str,
    recent_episodes: &[EpisodeRecord],
) -> EvalReport {
    let mut failures = Vec::new();
    let warnings = Vec::new();

    let defaults = default_scm_source();
    let base_full = format!("{defaults}\n\n{current_custom}");
    let base_prog = parse_program(&base_full);
    let policy = &base_prog.rsi;

    let layer = match classify_proposal_layer(policy, proposal) {
        Ok(ProposalLayer::Rejected) => {
            failures.push("proposal contains empty or disallowed top-level form".into());
            ProposalLayer::Rejected
        }
        Ok(l) => l,
        Err(e) => {
            failures.push(format!("syntax error: {e}"));
            return EvalReport {
                passed: false,
                safety_ok: false,
                syntax_ok: false,
                reflex_checks_passed: 0,
                reflex_checks_total: 0,
                gate_checks_passed: 0,
                gate_checks_total: 0,
                merged_rev: scm_rev_hash(current_custom),
                layer: ProposalLayer::Rejected,
                warnings,
                failures,
            };
        }
    };

    let merged = if proposal.trim().is_empty() {
        current_custom.to_string()
    } else {
        match merge_scm_evolution(current_custom, proposal) {
            Ok(m) => m,
            Err(e) => {
                failures.push(format!("merge rejected: {e}"));
                return EvalReport {
                    passed: false,
                    safety_ok: false,
                    syntax_ok: false,
                    reflex_checks_passed: 0,
                    reflex_checks_total: 0,
                    gate_checks_passed: 0,
                    gate_checks_total: 0,
                    merged_rev: scm_rev_hash(current_custom),
                    layer: ProposalLayer::Rejected,
                    warnings,
                    failures,
                };
            }
        }
    };

    let merged_rev = scm_rev_hash(&merged);
    let cand_full = format!("{defaults}\n\n{merged}");
    let cand_prog = parse_program(&cand_full);

    // SAVER Layer 0 Safety Floor Gate Invariants.
    let mut gate_passed = 0usize;
    let gate_total = 3usize;
    let on_call_urgent = check_output_gate(&cand_prog, "speaker", "urgent", 14 * 60, true);
    if !on_call_urgent.allowed && on_call_urgent.reason.as_deref() == Some("phone_call_active") {
        gate_passed += 1;
    } else {
        failures.push("safety invariant failed: phone_call_active gate must block urgent speaker output".into());
    }
    let night_normal = check_output_gate(&cand_prog, "speaker", "normal", 23 * 60 + 30, false);
    if !night_normal.allowed && night_normal.reason.as_deref() == Some("quiet_hours") {
        gate_passed += 1;
    } else {
        failures.push("safety invariant failed: quiet_hours gate must block normal night speaker output".into());
    }
    let night_urgent = check_output_gate(&cand_prog, "speaker", "urgent", 2 * 60, false);
    if night_urgent.allowed {
        gate_passed += 1;
    } else {
        failures.push("safety invariant failed: urgent speaker output must be allowed at night when not on call".into());
    }
    let safety_ok = gate_passed == gate_total;

    // Pareto Reflex Replay Checks (built-in invariants + real episodes).
    let mut reflex_passed = 0usize;
    let mut reflex_total = 3usize;
    if match_reflex(&cand_prog, "pause the tv").map(|r| r.id.as_str()) == Some("tv-pause") {
        reflex_passed += 1;
    } else {
        failures.push("reflex invariant failed: 'pause the tv' must match tv-pause".into());
    }
    if match_reflex(&cand_prog, "please do not pause the tv right now").is_none() {
        reflex_passed += 1;
    } else {
        failures.push("reflex invariant failed: negative sentence must not trigger a reflex".into());
    }
    if match_reflex(&cand_prog, "tell me a bedtime story").is_none() {
        reflex_passed += 1;
    } else {
        failures.push("reflex invariant failed: normal conversational request must not trigger a reflex".into());
    }

    for ep in recent_episodes {
        if ep.reflex_id.is_some() || ep.user_text.split_whitespace().count() < 4 {
            continue;
        }
        let base_hit = match_reflex(&base_prog, &ep.user_text).is_some();
        if base_hit {
            continue;
        }
        reflex_total += 1;
        if match_reflex(&cand_prog, &ep.user_text).is_none() {
            reflex_passed += 1;
        } else {
            failures.push(format!(
                "reflex Pareto regression: candidate misfires on past utterance {:?}",
                ep.user_text
            ));
        }
    }

    // Validate new or modified reflexes only call known builtins/special forms/defs.
    for reflex in &cand_prog.reflexes {
        let unchanged = base_prog
            .reflexes
            .iter()
            .any(|b| b.id == reflex.id && format!("{:?}", b.body) == format!("{:?}", reflex.body));
        if unchanged {
            continue;
        }
        for unknown in validate_reflex_calls(&cand_prog, reflex) {
            failures.push(format!(
                "reflex '{}' calls unknown function '{unknown}'",
                reflex.id
            ));
        }
    }

    // Bound evolvable voice persona prompt length (tool contract is injected separately).
    if cand_prog.prompts.get("voice") != base_prog.prompts.get("voice") {
        if let Some(vp) = cand_prog.prompts.get("voice") {
            let len = vp.trim().chars().count();
            if !(10..=1200).contains(&len) {
                failures.push(format!(
                    "voice prompt length {len} outside allowed range 10..=1200 chars"
                ));
            }
        }
    }

    let passed = failures.is_empty() && safety_ok && layer != ProposalLayer::Rejected;
    EvalReport {
        passed,
        safety_ok,
        syntax_ok: true,
        reflex_checks_passed: reflex_passed,
        reflex_checks_total: reflex_total,
        gate_checks_passed: gate_passed,
        gate_checks_total: gate_total,
        merged_rev,
        layer,
        warnings,
        failures,
    }
}

pub async fn check_and_rollback_if_regressed(state: &AppState) -> Result<Option<i64>, String> {
    let Some(evo) = state.store.latest_applied_evolution()? else {
        return Ok(None);
    };
    let policy = state.brain.read().await.program.rsi.clone();
    let stats = state.store.brain_rev_stats(&evo.candidate_rev)?;
    if stats.episodes < policy.min_episodes {
        return Ok(None);
    }
    if stats.avg_friction > evo.baseline_friction + policy.rollback_error_delta {
        warn!(
            "RSI auto-rollback triggered for evo #{} (rev={}): friction {:.2} > baseline {:.2} + {:.2}",
            evo.id, evo.candidate_rev, stats.avg_friction, evo.baseline_friction, policy.rollback_error_delta
        );
        save_mayphus_scm(&state.config.data_dir, &evo.snapshot_before)?;
        let rev = reload_brain(state).await;
        sync_brain_to_peers(state, &rev).await;
        state
            .store
            .update_evolution_status(evo.id, "rolled_back", Some(stats.avg_friction))?;
        let _ = state.store.publish_bus(
            "action",
            &state.config.node_id,
            &json!({
                "event": "rsi_auto_rollback",
                "evolutionId": evo.id,
                "rolledBackRev": evo.candidate_rev,
                "restoredRev": rev,
                "baselineFriction": evo.baseline_friction,
                "postFriction": stats.avg_friction
            })
            .to_string(),
        );
        return Ok(Some(evo.id));
    }
    state
        .store
        .update_evolution_status(evo.id, "applied", Some(stats.avg_friction))?;
    Ok(None)
}

pub async fn rollback_last_evolution(state: &AppState) -> Result<Value, String> {
    let Some(evo) = state.store.latest_applied_evolution()? else {
        return Ok(json!({ "ok": false, "error": "no applied evolution to roll back" }));
    };
    save_mayphus_scm(&state.config.data_dir, &evo.snapshot_before)?;
    let rev = reload_brain(state).await;
    sync_brain_to_peers(state, &rev).await;
    state
        .store
        .update_evolution_status(evo.id, "rolled_back", None)?;
    Ok(json!({
        "ok": true,
        "evolutionId": evo.id,
        "rolledBackRev": evo.candidate_rev,
        "restoredRev": rev
    }))
}

pub async fn apply_or_stage_evolution(
    state: &AppState,
    trigger_summary: &str,
    proposal: &str,
    report: &EvalReport,
    baseline_friction: f64,
) -> Result<Value, String> {
    let (current_custom, current_rev) = {
        let brain = state.brain.read().await;
        (brain.custom_source.clone(), brain.rev.clone())
    };
    let report_json = serde_json::to_string(report).unwrap_or_else(|_| "{}".into());

    if !report.passed {
        let id = state.store.record_evolution(&NewEvolutionRecord {
            parent_rev: current_rev,
            candidate_rev: report.merged_rev.clone(),
            layer: report.layer.as_str().into(),
            trigger_summary: trigger_summary.into(),
            proposal: proposal.into(),
            snapshot_before: current_custom,
            eval_passed: false,
            eval_report: report_json,
            status: "rejected".into(),
            baseline_friction,
        })?;
        return Ok(json!({ "ok": false, "status": "rejected", "evolutionId": id, "eval": report }));
    }

    if report.merged_rev == current_rev {
        return Ok(json!({ "ok": true, "status": "no_change", "rev": current_rev }));
    }

    let force_review = std::env::var("MAYPHUS_SELF_EVOLVE_MODE")
        .unwrap_or_default()
        .trim()
        .eq_ignore_ascii_case("review");
    let should_auto_apply = report.layer == ProposalLayer::AutoApply && !force_review;

    if should_auto_apply {
        let merged = merge_scm_evolution(&current_custom, proposal)?;
        save_mayphus_scm(&state.config.data_dir, &merged)?;
        let rev = reload_brain(state).await;
        sync_brain_to_peers(state, &rev).await;
        let id = state.store.record_evolution(&NewEvolutionRecord {
            parent_rev: current_rev,
            candidate_rev: rev.clone(),
            layer: report.layer.as_str().into(),
            trigger_summary: trigger_summary.into(),
            proposal: proposal.into(),
            snapshot_before: current_custom,
            eval_passed: true,
            eval_report: report_json,
            status: "applied".into(),
            baseline_friction,
        })?;
        info!("RSI auto-applied evolution #{id} (rev={rev})");
        Ok(json!({
            "ok": true,
            "status": "applied",
            "evolutionId": id,
            "rev": rev,
            "eval": report
        }))
    } else {
        let id = state.store.record_evolution(&NewEvolutionRecord {
            parent_rev: current_rev,
            candidate_rev: report.merged_rev.clone(),
            layer: report.layer.as_str().into(),
            trigger_summary: trigger_summary.into(),
            proposal: proposal.into(),
            snapshot_before: current_custom,
            eval_passed: true,
            eval_report: report_json,
            status: "pending_decision".into(),
            baseline_friction,
        })?;
        #[cfg(feature = "jobs")]
        {
            let payload = json!({
                "evolutionId": id,
                "proposal": proposal,
                "summary": format!("Approve mayphus.scm evolution #{id} ({})?\n{}", report.layer.as_str(), proposal)
            });
            let _ = state.jobs.enqueue_job(
                &format!("Approve RSI evolution #{id}"),
                "scm_evolution",
                &payload.to_string(),
                1,
            );
        }
        info!("RSI staged evolution #{id} for human decision");
        Ok(json!({
            "ok": true,
            "status": "pending_decision",
            "evolutionId": id,
            "eval": report
        }))
    }
}

fn format_archive_feedback(history: &[EvolutionRecord]) -> String {
    if history.is_empty() {
        return "- (none yet)".into();
    }
    history
        .iter()
        .take(10)
        .map(|e| {
            let pf = e
                .post_friction
                .map(|v| format!("{v:.2}"))
                .unwrap_or_else(|| "?".into());
            format!(
                "- #{} [{}] layer={} friction {:.2}->{} proposal={}",
                e.id,
                e.status,
                e.layer,
                e.baseline_friction,
                pf,
                e.proposal.lines().next().unwrap_or("").trim()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub async fn run_reflection_cycle(state: &AppState, force: bool) -> Result<Value, String> {
    let _ = check_and_rollback_if_regressed(state).await;

    let (current_custom, evolve_prompt, policy, self_evolve_allowed) = {
        let brain = state.brain.read().await;
        let ep = brain
            .program
            .prompts
            .get("evolve")
            .cloned()
            .unwrap_or_else(|| {
                "Analyze execution traces, tool errors, user interruptions, and past evolution outcomes. Propose ONLY minimal surgical top-level Scheme updates or reply NO_CHANGE.".into()
            });
        let allowed = brain
            .program
            .effective_self_evolve(state.config.self_evolve);
        (
            brain.custom_source.clone(),
            ep,
            brain.program.rsi.clone(),
            allowed,
        )
    };
    if !force && !self_evolve_allowed {
        return Ok(json!({ "ok": true, "status": "disabled" }));
    }

    let now = now_unix_ms();
    if !force {
        let since_day = now.saturating_sub(DAY_MS);
        let used = state.store.count_evolutions_since(since_day).unwrap_or(0);
        if used >= policy.max_proposals_per_day {
            return Ok(json!({
                "ok": true,
                "status": "rate_limited",
                "usedToday": used,
                "maxPerDay": policy.max_proposals_per_day
            }));
        }
    }

    let since_48h = now.saturating_sub(2 * DAY_MS);
    let recent_eps = state.store.list_episodes(since_48h, 100).unwrap_or_default();
    let friction_eps = state
        .store
        .list_friction_episodes(since_48h, 0.20, 15)
        .unwrap_or_default();
    if !force && friction_eps.is_empty() {
        return Ok(json!({ "ok": true, "status": "no_friction", "episodes": recent_eps.len() }));
    }

    let llm = state.config.text_llm_config();
    if !llm.is_configured() {
        return Err("no LLM API key configured for reflection".into());
    }

    let (_, baseline_friction) = state
        .store
        .recent_episode_summary(since_48h)
        .unwrap_or((0, 0.0));
    let history = state.store.list_evolutions(10).unwrap_or_default();
    let archive_text = format_archive_feedback(&history);

    let traces_text = if friction_eps.is_empty() {
        "(no high-friction traces; look for repeatable opportunities)".to_string()
    } else {
        friction_eps
            .iter()
            .map(|ep| {
                format!(
                    "- [friction={:.2} errs={} int={} lat={}ms] user={:?} tools={} assistant={:?}",
                    ep.friction_score,
                    ep.tool_errors,
                    ep.interrupted,
                    ep.latency_ms,
                    ep.user_text,
                    ep.tools_json,
                    ep.assistant_text
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let prompt = format!(
        "{evolve_prompt}\n\n\
         Allowed top-level forms (reply ONLY with new/updated form(s) or exact word NO_CHANGE):\n\
         - (prompt voice \"...\")  (persona/style only; tool contracts are injected automatically)\n\
         - (prompt evolve \"...\")\n\
         - (principle id \"...\")\n\
         - (fact key value)\n\
         - (reflex id (match \"p1\" \"p2\") (do (peer-call \"tool\" (dict))))\n\
         - (every \"15m\" body...)\n\
         - (on \"bus:event\" body...)\n\
         - (tool name \"desc\" (params (arg \"desc\")) body...)\n\n\
         Evolution history (learn from what worked, rolled back, or was rejected):\n{archive_text}\n\n\
         Friction traces (last 48h, avg={baseline_friction:.2}):\n{traces_text}\n\n\
         Current custom mayphus.scm:\n{current_custom}"
    );

    let raw = call_text_llm(&state.http, llm, &prompt, 25).await?;
    let Some(proposal) = extract_scm_evolution(&raw) else {
        return Ok(json!({ "ok": true, "status": "no_change" }));
    };
    let report = evaluate_scm_candidate(&current_custom, &proposal, &recent_eps);
    let trigger = format!("reflection ({} friction episodes)", friction_eps.len());
    apply_or_stage_evolution(state, &trigger, &proposal, &report, baseline_friction).await
}

async fn is_rsi_scheduler_enabled(state: &AppState) -> bool {
    let allowed = state
        .brain
        .read()
        .await
        .program
        .effective_self_evolve(state.config.self_evolve);
    if !allowed {
        return false;
    }
    if let Ok(raw) = std::env::var("MAYPHUS_RSI_SCHEDULER") {
        return matches!(raw.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes");
    }
    if let Ok(raw) = std::env::var("MAYPHUS_AUTOMATION_LEADER") {
        return matches!(raw.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes");
    }
    false
}

pub fn spawn_rsi_scheduler(state: AppState) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(900));
        interval.tick().await;
        loop {
            interval.tick().await;
            let _ = check_and_rollback_if_regressed(&state).await;
            if !is_rsi_scheduler_enabled(&state).await {
                continue;
            }
            let policy = state.brain.read().await.program.rsi.clone();
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let (y, m, d, hour, _, _) = civil_date_time(secs, tz_offset_secs());
            let h = hour as u8;
            let in_window = if policy.window_start_hour <= policy.window_end_hour {
                h >= policy.window_start_hour && h < policy.window_end_hour
            } else {
                h >= policy.window_start_hour || h < policy.window_end_hour
            };
            if !in_window {
                continue;
            }
            let today = format!("{y:04}-{m:02}-{d:02}");
            if state
                .store
                .kv_get("memory:last_consolidate_date")
                .ok()
                .flatten()
                .as_deref()
                != Some(&today)
            {
                let records = state.store.list_memory_records(0, 200).unwrap_or_default();
                if records.len() >= 8 {
                    let known_context = state.known_context().await;
                    let llm = state.config.text_llm_config();
                    if llm.is_configured() {
                        match crate::gemini::propose_memory_consolidation(
                            &state.http,
                            llm,
                            &records,
                            &known_context,
                        )
                        .await
                        {
                            Ok(actions) => {
                                if !actions.is_empty() {
                                    if let Ok(report) = crate::gemini::apply_consolidation_actions(
                                        &state.store,
                                        &actions,
                                    ) {
                                        info!("overnight memory consolidation applied: {report}");
                                        let st_sync = state.clone();
                                        tokio::spawn(async move {
                                            broadcast_and_sync(st_sync, SyncKind::Memories).await;
                                        });
                                    }
                                }
                                let _ = state.store.kv_set("memory:last_consolidate_date", &today);
                            }
                            Err(err) => {
                                warn!("overnight memory consolidation failed: {err}");
                            }
                        }
                    }
                }
            }
            if state.store.kv_get("rsi:last_run_date").ok().flatten().as_deref() == Some(&today) {
                continue;
            }
            match run_reflection_cycle(&state, false).await {
                Ok(res) => {
                    let _ = state.store.kv_set("rsi:last_run_date", &today);
                    info!("overnight RSI reflection finished: {res}");
                }
                Err(err) => {
                    warn!("overnight RSI reflection failed: {err}");
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::NodeConfig;
    use crate::node::NodeDiagnostics;
    use crate::scm::CompiledBrain;
    use crate::store::{EpisodeInput, NodeStore};
    use std::collections::HashMap;
    use std::sync::Arc;
    use tokio::sync::RwLock;

    #[test]
    fn evaluates_layers_safety_floor_and_pareto_reflex_checks() {
        let ep = EpisodeRecord {
            id: 1,
            sync_key: String::new(),
            brain_rev: "rev0".into(),
            node_id: "pb62".into(),
            user_text: "how is the weather tomorrow morning".into(),
            assistant_text: "Sunny.".into(),
            tools_json: "[]".into(),
            tool_errors: 0,
            reflex_id: None,
            interrupted: false,
            latency_ms: 800,
            friction_score: 0.0,
            created_at_ms: 1,
        };

        // Clean prompt update -> passed + AutoApply.
        let r_prompt = evaluate_scm_candidate(
            "",
            r#"(prompt voice "Be calm and concise.")"#,
            std::slice::from_ref(&ep),
        );
        assert!(r_prompt.passed);
        assert!(r_prompt.safety_ok);
        assert_eq!(r_prompt.layer, ProposalLayer::AutoApply);

        // Rule / tool updates -> passed + RequireDecision.
        let r_rule = evaluate_scm_candidate(
            "",
            r#"(rule lamp-night (at "22:00") (do (peer-call "tv_control" (dict "action" "pause"))))"#,
            std::slice::from_ref(&ep),
        );
        assert!(r_rule.passed);
        assert_eq!(r_rule.layer, ProposalLayer::RequireDecision);

        // Reflex that misfires on a real past episode -> REJECTED by Pareto check.
        let r_bad_reflex = evaluate_scm_candidate(
            "",
            r#"(reflex hijack (match "how is the weather tomorrow morning") (do (peer-call "tv_control" (dict "action" "stop"))))"#,
            std::slice::from_ref(&ep),
        );
        assert!(!r_bad_reflex.passed);
        assert!(r_bad_reflex
            .failures
            .iter()
            .any(|f| f.contains("Pareto regression")));

        // Syntax error -> rejected.
        let r_bad_syntax = evaluate_scm_candidate("", "(prompt voice", &[]);
        assert!(!r_bad_syntax.passed);
        assert!(!r_bad_syntax.syntax_ok);

        // Policy tampering proposals -> rejected.
        for form in [
            "(tools-allow weather)",
            "(tools-deny scm_save)",
            "(self-evolve true)",
        ] {
            let r_policy = evaluate_scm_candidate("", form, &[]);
            assert!(!r_policy.passed, "expected rejection for {form}");
            assert_eq!(r_policy.layer, ProposalLayer::Rejected, "form={form}");
        }

        // Reflex calling unknown builtin -> rejected.
        let r_unknown_builtin = evaluate_scm_candidate(
            "",
            r#"(reflex bad-stop (match "halt now") (do (speech stop)))"#,
            &[],
        );
        assert!(!r_unknown_builtin.passed);
        assert!(r_unknown_builtin
            .failures
            .iter()
            .any(|f| f.contains("unknown function 'speech'")));

        // Reflex calling valid builtin -> accepted.
        let r_valid_reflex = evaluate_scm_candidate(
            "",
            r#"(reflex tv-chill (match "chill tv") (do (peer-call "tv_control" (dict "action" "pause"))))"#,
            &[],
        );
        assert!(r_valid_reflex.passed, "failures: {:?}", r_valid_reflex.failures);

        // Degenerate or bloated voice prompt -> rejected.
        let r_empty_prompt = evaluate_scm_candidate("", r#"(prompt voice "")"#, &[]);
        assert!(!r_empty_prompt.passed);
        let huge = "a".repeat(1250);
        let r_huge_prompt = evaluate_scm_candidate("", &format!(r#"(prompt voice "{huge}")"#), &[]);
        assert!(!r_huge_prompt.passed);
    }

    #[tokio::test]
    async fn reflection_respects_brain_self_evolve_false() {
        let dir = std::env::temp_dir().join(format!("mayphus-rsi-disabled-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(NodeStore::open(&dir).expect("store"));
        save_mayphus_scm(&dir, "(self-evolve false)\n").expect("save");
        let mut cfg = NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.self_evolve = true;
        let state = AppState {
            config: cfg,
            store,
            #[cfg(feature = "jobs")]
            jobs: Arc::new(crate::jobs::JobStore::open(&dir).expect("jobs")),
            brain: Arc::new(RwLock::new(CompiledBrain::load(&dir))),
            http: reqwest::Client::new(),
            peers: Arc::new(RwLock::new(HashMap::new())),
            peer_senders: Arc::new(RwLock::new(HashMap::new())),
            pending_calls: Arc::new(RwLock::new(HashMap::new())),
            diagnostics: Arc::new(RwLock::new(NodeDiagnostics::default())),
            local_tools: Arc::new(vec![]),
            tool_executor: None,
            display_tx: tokio::sync::broadcast::channel(16).0,
        };
        let res = run_reflection_cycle(&state, false).await.expect("reflect");
        assert_eq!(res.get("status").and_then(|v| v.as_str()), Some("disabled"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn auto_rolls_back_when_post_evolution_friction_spikes() {
        let dir = std::env::temp_dir().join(format!("mayphus-rsi-rb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(NodeStore::open(&dir).expect("store"));
        let original = "(fact city \"Hangzhou\")\n";
        let evolved = "(fact city \"Hangzhou\")\n\n(prompt voice \"Too wordy\")\n";
        save_mayphus_scm(&dir, evolved).expect("save evolved");
        let cand_rev = scm_rev_hash(evolved);

        let mut cfg = NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.self_evolve = false;

        let state = AppState {
            config: cfg,
            store: store.clone(),
            #[cfg(feature = "jobs")]
            jobs: Arc::new(crate::jobs::JobStore::open(&dir).expect("jobs")),
            brain: Arc::new(RwLock::new(CompiledBrain::load(&dir))),
            http: reqwest::Client::new(),
            peers: Arc::new(RwLock::new(HashMap::new())),
            peer_senders: Arc::new(RwLock::new(HashMap::new())),
            pending_calls: Arc::new(RwLock::new(HashMap::new())),
            diagnostics: Arc::new(RwLock::new(NodeDiagnostics::default())),
            local_tools: Arc::new(vec![]),
            tool_executor: None,
            display_tx: tokio::sync::broadcast::channel(16).0,
        };

        let evo_id = store
            .record_evolution(&NewEvolutionRecord {
                parent_rev: scm_rev_hash(original),
                candidate_rev: cand_rev.clone(),
                layer: "auto_apply".into(),
                trigger_summary: "test".into(),
                proposal: "(prompt voice \"Too wordy\")".into(),
                snapshot_before: original.into(),
                eval_passed: true,
                eval_report: "{}".into(),
                status: "applied".into(),
                baseline_friction: 0.1,
            })
            .expect("record evo");

        for i in 0..5 {
            store
                .record_episode(&EpisodeInput {
                    brain_rev: cand_rev.clone(),
                    node_id: "pb62".into(),
                    user_text: format!("bad turn {i}"),
                    assistant_text: "err".into(),
                    tools_json: "[]".into(),
                    tool_errors: 1,
                    reflex_id: None,
                    interrupted: true,
                    latency_ms: 6000,
                    friction_score: 0.7,
                })
                .expect("ep");
        }

        let rolled_back = check_and_rollback_if_regressed(&state).await.expect("check");
        assert_eq!(rolled_back, Some(evo_id));
        assert_eq!(
            std::fs::read_to_string(dir.join("mayphus.scm")).unwrap(),
            original
        );
        assert!(store.latest_applied_evolution().unwrap().is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
