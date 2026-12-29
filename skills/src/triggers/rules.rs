//! Portable trigger matching, guardrail, and prompt-building helpers.

use super::{
    AttentionConfig, IncomingEvent, JudgmentRecord, StateCondition, TimelineEvent, TriggerRule,
};
use serde_json::json;
use std::collections::HashMap;

pub fn ha_ws_url(ha_http_url: &str) -> Option<String> {
    let trimmed = ha_http_url.trim().trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("https://") {
        if rest.is_empty() {
            return None;
        }
        Some(format!("wss://{rest}/api/websocket"))
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        if rest.is_empty() {
            return None;
        }
        Some(format!("ws://{rest}/api/websocket"))
    } else {
        None
    }
}

pub fn matches_rule_transition(rule: &TriggerRule, ev: &IncomingEvent) -> bool {
    if !rule.enabled {
        return false;
    }
    if !rule.source.trim().eq_ignore_ascii_case(ev.source.trim()) {
        return false;
    }
    if rule.entity.trim() != ev.entity.trim() {
        return false;
    }
    let to_norm = ev.to.trim();
    if let Some(from_val) = ev.from.as_deref() {
        if from_val.trim().eq_ignore_ascii_case(to_norm) {
            return false;
        }
    }
    if let Some(ref req_from) = rule.from {
        let Some(actual_from) = ev.from.as_deref() else {
            return false;
        };
        if !actual_from.trim().eq_ignore_ascii_case(req_from.trim()) {
            return false;
        }
    }
    if let Some(ref req_to) = rule.to {
        if !to_norm.eq_ignore_ascii_case(req_to.trim()) {
            return false;
        }
    }
    true
}

pub fn conditions_hold(when: &[StateCondition], states: &HashMap<String, String>) -> bool {
    for cond in when {
        let cur = states
            .get(cond.entity.trim())
            .map(|s| s.trim())
            .unwrap_or("");
        if let Some(ref eq) = cond.equals {
            if !cur.eq_ignore_ascii_case(eq.trim()) {
                return false;
            }
        }
        if let Some(ref neq) = cond.not_equals {
            if cur.eq_ignore_ascii_case(neq.trim()) {
                return false;
            }
        }
    }
    true
}

pub fn is_quiet_hours_now(now_unix_secs: i64, tz_offset_secs: i64) -> bool {
    let (_, _, _, hour, _, _) = mayphus::config::civil_date_time(now_unix_secs, tz_offset_secs);
    !(6..23).contains(&hour)
}

pub fn build_agent_triage_prompt(
    rule: &TriggerRule,
    ev: &IncomingEvent,
    states: &HashMap<String, String>,
    local_time: &str,
    quiet: bool,
) -> String {
    let from_str = ev.from.as_deref().unwrap_or("unknown");
    let mut lines = Vec::new();
    lines.push(format!("[Sensor Event Trigger: {}]", rule.id));
    if !rule.description.trim().is_empty() {
        lines.push(format!("Rule description: {}", rule.description.trim()));
    }
    lines.push(format!("Source: {}", ev.source));
    lines.push(format!(
        "Entity transition: {} ({} -> {})",
        ev.entity, from_str, ev.to
    ));
    lines.push(format!("Local time: {local_time} (quiet_hours={quiet})"));

    let mut presence_keys: Vec<String> = states
        .iter()
        .filter(|(k, v)| {
            (k.starts_with("person.") || k.starts_with("device_tracker.")) && !is_transient_state(v)
        })
        .map(|(k, _)| k.clone())
        .collect();
    presence_keys.sort();
    presence_keys.truncate(6);

    let mut snap_keys: Vec<String> = presence_keys;
    for cond in &rule.when {
        if !snap_keys.contains(&cond.entity) && states.contains_key(&cond.entity) {
            snap_keys.push(cond.entity.clone());
        }
    }
    if !snap_keys.is_empty() {
        lines.push("Relevant context snapshot:".to_string());
        for k in snap_keys {
            if let Some(v) = states.get(&k) {
                lines.push(format!("- {k} = {v}"));
            }
        }
    }
    if !ev.payload.is_null() && ev.payload != json!({}) {
        lines.push(format!("Payload: {}", ev.payload));
    }

    if let Some(ref p) = rule.prompt {
        if !p.trim().is_empty() {
            lines.push(format!("\nInstructions:\n{}", p.trim()));
        }
    }

    if rule.allow_call {
        lines.push(
            "\nNotification policy: Calls (phone_call / desk_phone_call) ARE permitted ONLY if genuinely urgent and warranted."
                .to_string(),
        );
    } else {
        lines.push(
            "\nNotification policy: DO NOT call phone_call or desk_phone_call for this trigger. Use at most speaker_speak, display card, sms_send (concise <=60 chars), or NOOP."
                .to_string(),
        );
    }
    lines.push(
        "CRITICAL: Staying silent is preferred over false alarms. If no action or notification is needed right now, respond with exactly `NOOP`."
            .to_string(),
    );
    lines.join("\n")
}

pub fn is_transient_state(state: &str) -> bool {
    let s = state.trim();
    s.is_empty() || s.eq_ignore_ascii_case("unavailable") || s.eq_ignore_ascii_case("unknown")
}

pub fn matches_any_prefix(entity: &str, prefixes: &[String]) -> bool {
    let ent = entity.trim().to_ascii_lowercase();
    prefixes.iter().any(|p| {
        let pref = p.trim().to_ascii_lowercase();
        !pref.is_empty() && ent.starts_with(&pref)
    })
}

pub fn is_watched_entity(cfg: &AttentionConfig, entity: &str) -> bool {
    let ent = entity.trim();
    if cfg
        .ignore_entities
        .iter()
        .any(|ig| ig.trim().eq_ignore_ascii_case(ent))
    {
        return false;
    }
    matches_any_prefix(ent, &cfg.watch_prefixes)
}

pub fn is_salient_entity(cfg: &AttentionConfig, entity: &str) -> bool {
    is_watched_entity(cfg, entity) && matches_any_prefix(entity, &cfg.salient_prefixes)
}

#[allow(clippy::too_many_arguments)]
pub fn build_attention_prompt(
    reason: &str,
    local_time: &str,
    quiet: bool,
    timeline: &[TimelineEvent],
    watched_snapshot: &[(String, String)],
    recent_actions: &[JudgmentRecord],
    calls_left: usize,
    sms_left: usize,
) -> String {
    let mut lines = Vec::new();
    lines.push("[Autonomous Situational Attention Check]".to_string());
    lines.push(format!("Trigger reason: {reason}"));
    lines.push(format!("Local time: {local_time} (quiet_hours={quiet})"));
    lines.push(format!(
        "Remaining autonomous budgets this hour: calls_left={calls_left}, sms_left={sms_left}"
    ));

    if timeline.is_empty() {
        lines.push("\nRecent sensory timeline: (no recent events)".to_string());
    } else {
        lines.push("\nRecent sensory timeline (oldest to newest):".to_string());
        let start = timeline.len().saturating_sub(20);
        for ev in &timeline[start..] {
            let from_s = ev.from.as_deref().unwrap_or("*");
            let tag = if ev.salient { "salient" } else { "context" };
            lines.push(format!(
                "- [{}] ({}/{tag}) {}: {} -> {}",
                ev.local_hhmmss, ev.source, ev.entity, from_s, ev.to
            ));
        }
    }

    if !watched_snapshot.is_empty() {
        lines.push("\nCurrent home state snapshot:".to_string());
        for (entity, val) in watched_snapshot.iter().take(40) {
            lines.push(format!("- {entity} = {val}"));
        }
    }

    if !recent_actions.is_empty() {
        lines.push("\nYour recent autonomous actions (do not repeat unnecessarily):".to_string());
        for act in recent_actions.iter().take(3) {
            lines.push(format!(
                "- [{}] tools={:?} summary={}",
                act.reason, act.tools, act.summary
            ));
        }
    }

    lines.push("\nJudgment instructions:".to_string());
    lines.push(
        "Review the combined timeline, home state, local time, and your memories. \
         Judge whether anything genuinely unusual, forgotten, helpful, or urgent is happening."
            .to_string(),
    );
    lines.push(
        "- Normal everyday activity requires NO action. Strongly prefer `NOOP` over unnecessary alerts."
            .to_string(),
    );
    lines.push(
        "- For obvious quiet housekeeping (e.g. a light left on while away or late at night with no activity), you may fix it quietly without disturbing the owner."
            .to_string(),
    );
    lines.push(
        "- If notifying the owner is warranted, pick the least intrusive channel: \
         display card / `speaker_speak` (if home and awake) -> `desk_phone_call` (if home) -> \
         concise plain-text `sms_send` (<= 60 chars) -> `phone_call` (ONLY for genuine urgency)."
            .to_string(),
    );
    if quiet {
        lines.push(
            "- It is currently quiet hours (23:00-06:00). Do NOT speak aloud or call unless there is a genuine security or safety emergency."
                .to_string(),
        );
    }
    if calls_left == 0 {
        lines.push(
            "- Call budget exhausted: DO NOT invoke `phone_call` or `desk_phone_call`.".to_string(),
        );
    }
    if sms_left == 0 {
        lines.push("- SMS budget exhausted: DO NOT invoke `sms_send`.".to_string());
    }
    lines.push(
        "If nothing needs action or notification right now, respond with exactly `NOOP`."
            .to_string(),
    );
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::triggers::{ReflexAction, TriggerFile, TriggerLayer};

    #[test]
    fn converts_ha_http_url_to_ws_url() {
        assert_eq!(
            ha_ws_url("http://127.0.0.1:8123"),
            Some("ws://127.0.0.1:8123/api/websocket".into())
        );
        assert_eq!(
            ha_ws_url("https://ha.example.com/"),
            Some("wss://ha.example.com/api/websocket".into())
        );
        assert_eq!(ha_ws_url("ftp://bad"), None);
        assert_eq!(ha_ws_url(""), None);
    }

    #[test]
    fn matches_transitions_and_conditions() {
        let rule = TriggerRule {
            id: "lamp_off".into(),
            enabled: true,
            layer: TriggerLayer::Reflex,
            description: "Turn off desk lamp when away".into(),
            source: "ha".into(),
            entity: "person.alice".into(),
            from: Some("home".into()),
            to: Some("not_home".into()),
            for_secs: 300,
            cooldown_secs: 600,
            when: vec![StateCondition {
                entity: "light.desk_lamp".into(),
                equals: Some("on".into()),
                not_equals: None,
            }],
            allow_call: false,
            allow_quiet_hours: false,
            action: Some(ReflexAction::HaService {
                domain: "light".into(),
                service: "turn_off".into(),
                data: json!({ "entity_id": "light.desk_lamp" }),
            }),
            prompt: None,
        };

        let ok_ev = IncomingEvent {
            source: "ha".into(),
            entity: "person.alice".into(),
            from: Some("home".into()),
            to: "not_home".into(),
            payload: json!({}),
        };
        assert!(matches_rule_transition(&rule, &ok_ev));

        let noop_ev = IncomingEvent {
            from: Some("not_home".into()),
            ..ok_ev.clone()
        };
        assert!(!matches_rule_transition(&rule, &noop_ev));

        let wrong_src = IncomingEvent {
            source: "webhook".into(),
            ..ok_ev.clone()
        };
        assert!(!matches_rule_transition(&rule, &wrong_src));

        let mut states = HashMap::new();
        states.insert("light.desk_lamp".into(), "on".into());
        assert!(conditions_hold(&rule.when, &states));
        states.insert("light.desk_lamp".into(), "off".into());
        assert!(!conditions_hold(&rule.when, &states));
    }

    #[test]
    fn quiet_hours_and_agent_prompt_guardrails() {
        // 2026-12-29 00:00:00 UTC == 08:00 CST (+8)
        let utc_midnight = 1_798_502_400i64;
        let tz = 28_800i64;
        assert!(!is_quiet_hours_now(utc_midnight + 14 * 3600 + 59 * 60, tz)); // 22:59
        assert!(is_quiet_hours_now(utc_midnight + 15 * 3600, tz)); // 23:00
        assert!(is_quiet_hours_now(utc_midnight + 21 * 3600 + 59 * 60, tz)); // 05:59
        assert!(!is_quiet_hours_now(utc_midnight + 22 * 3600, tz)); // 06:00

        let rule = TriggerRule {
            id: "print_done".into(),
            enabled: true,
            layer: TriggerLayer::Agent,
            description: "3D printer finished".into(),
            source: "ha".into(),
            entity: "binary_sensor.printer_printing".into(),
            from: Some("on".into()),
            to: Some("off".into()),
            for_secs: 0,
            cooldown_secs: 60,
            when: vec![],
            allow_call: false,
            allow_quiet_hours: false,
            action: None,
            prompt: Some("Tell the user the print finished.".into()),
        };
        let ev = IncomingEvent {
            source: "ha".into(),
            entity: "binary_sensor.printer_printing".into(),
            from: Some("on".into()),
            to: "off".into(),
            payload: json!({}),
        };
        let mut states = HashMap::new();
        states.insert("person.alice".into(), "home".into());
        states.insert("device_tracker.alice_phone".into(), "unavailable".into());
        let p = build_agent_triage_prompt(&rule, &ev, &states, "2026-12-29 22:15", false);
        assert!(p.contains("DO NOT call phone_call or desk_phone_call"));
        assert!(p.contains("respond with exactly `NOOP`"));
        assert!(p.contains("person.alice = home"));
        assert!(!p.contains("device_tracker.alice_phone"));
    }

    #[test]
    fn parses_starter_triggers_json() {
        let raw = r#"{
          "triggers": [
            {
              "id": "away-desk-lamp-off",
              "layer": "reflex",
              "entity": "person.alice",
              "from": "home",
              "to": "not_home",
              "forSecs": 300,
              "cooldownSecs": 600,
              "when": [{ "entity": "light.desk_lamp", "equals": "on" }],
              "action": {
                "type": "ha_service",
                "domain": "light",
                "service": "turn_off",
                "data": { "entity_id": "light.desk_lamp" }
              }
            },
            {
              "id": "away-person-security",
              "layer": "agent",
              "entity": "binary_sensor.hallway_person_occupancy",
              "from": "off",
              "to": "on",
              "forSecs": 10,
              "cooldownSecs": 900,
              "allowCall": true,
              "allowQuietHours": true,
              "when": [{ "entity": "person.alice", "equals": "not_home" }],
              "prompt": "Nobody is home but hallway motion detected a person. Assess whether it is unusual."
            }
          ]
        }"#;
        let parsed: TriggerFile = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed.triggers.len(), 2);
        assert_eq!(parsed.triggers[0].layer, TriggerLayer::Reflex);
        assert_eq!(parsed.triggers[1].layer, TriggerLayer::Agent);
        assert!(parsed.triggers[1].allow_call);
    }

    #[test]
    fn attention_filters_and_prompt_budget_guardrails() {
        let cfg = AttentionConfig {
            enabled: true,
            ignore_entities: vec!["light.ignore_me".into()],
            ..AttentionConfig::default()
        };
        assert!(is_transient_state("unavailable"));
        assert!(is_transient_state("UNKNOWN"));
        assert!(is_transient_state(""));
        assert!(!is_transient_state("on"));

        assert!(is_watched_entity(&cfg, "light.desk_lamp"));
        assert!(!is_watched_entity(&cfg, "light.ignore_me"));
        assert!(!is_watched_entity(&cfg, "sensor.internet_latency"));

        assert!(is_salient_entity(&cfg, "lock.front_door"));
        assert!(!is_salient_entity(&cfg, "light.desk_lamp"));

        let custom = AttentionConfig {
            enabled: true,
            watch_prefixes: vec!["binary_sensor.hallway_person".into()],
            salient_prefixes: vec!["binary_sensor.hallway_person".into()],
            ..AttentionConfig::default()
        };
        assert!(is_salient_entity(&custom, "binary_sensor.hallway_person_occupancy"));

        let tl = vec![TimelineEvent {
            at_ms: 1,
            local_hhmmss: "22:30:05".into(),
            source: "ha".into(),
            entity: "person.alice".into(),
            from: Some("home".into()),
            to: "not_home".into(),
            salient: true,
        }];
        let snap = vec![("person.alice".into(), "not_home".into())];
        let prompt = build_attention_prompt(
            "salient_events",
            "2026-12-29 23:10",
            true,
            &tl,
            &snap,
            &[],
            0,
            0,
        );
        assert!(prompt.contains("person.alice: home -> not_home"));
        assert!(prompt.contains("quiet hours (23:00-06:00)"));
        assert!(prompt.contains("Call budget exhausted"));
        assert!(prompt.contains("SMS budget exhausted"));
        assert!(prompt.contains("NOOP"));
    }
}
