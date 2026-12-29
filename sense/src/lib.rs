//! Layered sensor/event trigger engine (`L0 Reflex` zero-LLM + `L1 Agent` contextual triage).
//!
//! Subscribes to Home Assistant `state_changed` events over WebSocket on `automation_leader` nodes
//! and exposes `/api/events` + `/api/triggers*` routes. Rules live in plain JSON at
//! `{data_dir}/triggers.json`. Adds zero voice tools to keep the live voice toolset lean.

mod rules;
mod engine;
mod ha_ws;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use rules::*;
pub use engine::{spawn_periodic_attention_loop, SenseModule, TriggerEngine};
pub use ha_ws::spawn_ha_ws_loop;

/// Attach the proactive sensory trigger and attention loop module to a node.
pub fn attach(opts: &mut mayphus::NodeRunOptions) {
    opts.modules.push(std::sync::Arc::new(SenseModule::new()));
}

fn default_true() -> bool {
    true
}

fn default_source() -> String {
    "ha".to_string()
}

fn default_cooldown() -> u64 {
    300
}

fn default_urgency() -> String {
    "normal".to_string()
}

fn default_watch_prefixes() -> Vec<String> {
    vec![
        "person.".into(),
        "device_tracker.".into(),
        "light.".into(),
        "climate.".into(),
        "lock.".into(),
        "cover.".into(),
        "alarm_control_panel.".into(),
    ]
}

fn default_salient_prefixes() -> Vec<String> {
    vec![
        "person.".into(),
        "lock.".into(),
        "alarm_control_panel.".into(),
    ]
}

fn default_coalesce_secs() -> u64 {
    15
}

fn default_min_interval_secs() -> u64 {
    180
}

fn default_periodic_secs() -> u64 {
    3600
}

fn default_max_calls_per_hour() -> usize {
    1
}

fn default_max_sms_per_hour() -> usize {
    3
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttentionConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_watch_prefixes")]
    pub watch_prefixes: Vec<String>,
    #[serde(default = "default_salient_prefixes")]
    pub salient_prefixes: Vec<String>,
    #[serde(default)]
    pub ignore_entities: Vec<String>,
    #[serde(default = "default_coalesce_secs")]
    pub coalesce_secs: u64,
    #[serde(default = "default_min_interval_secs")]
    pub min_interval_secs: u64,
    #[serde(default = "default_periodic_secs")]
    pub periodic_secs: u64,
    #[serde(default)]
    pub allow_quiet_periodic: bool,
    #[serde(default = "default_max_calls_per_hour")]
    pub max_calls_per_hour: usize,
    #[serde(default = "default_max_sms_per_hour")]
    pub max_sms_per_hour: usize,
}

impl Default for AttentionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            watch_prefixes: default_watch_prefixes(),
            salient_prefixes: default_salient_prefixes(),
            ignore_entities: Vec::new(),
            coalesce_secs: default_coalesce_secs(),
            min_interval_secs: default_min_interval_secs(),
            periodic_secs: default_periodic_secs(),
            allow_quiet_periodic: false,
            max_calls_per_hour: default_max_calls_per_hour(),
            max_sms_per_hour: default_max_sms_per_hour(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineEvent {
    pub at_ms: i64,
    pub local_hhmmss: String,
    pub source: String,
    pub entity: String,
    #[serde(default)]
    pub from: Option<String>,
    pub to: String,
    pub salient: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JudgmentRecord {
    pub at_ms: i64,
    pub reason: String,
    pub event_count: usize,
    pub outcome: String,
    pub tools: Vec<String>,
    pub summary: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerLayer {
    Reflex,
    Agent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateCondition {
    pub entity: String,
    #[serde(default)]
    pub equals: Option<String>,
    #[serde(default)]
    pub not_equals: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReflexAction {
    HaService {
        domain: String,
        service: String,
        #[serde(default)]
        data: Value,
    },
    Tool {
        tool: String,
        #[serde(default)]
        args: Value,
        #[serde(default)]
        node_id: Option<String>,
    },
    Announce {
        #[serde(default = "default_urgency")]
        urgency: String,
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TriggerRule {
    pub id: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub layer: TriggerLayer,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_source")]
    pub source: String,
    pub entity: String,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub for_secs: u64,
    #[serde(default = "default_cooldown")]
    pub cooldown_secs: u64,
    #[serde(default)]
    pub when: Vec<StateCondition>,
    #[serde(default)]
    pub allow_call: bool,
    #[serde(default)]
    pub allow_quiet_hours: bool,
    #[serde(default)]
    pub action: Option<ReflexAction>,
    #[serde(default)]
    pub prompt: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TriggerFile {
    #[serde(default)]
    pub triggers: Vec<TriggerRule>,
    #[serde(default)]
    pub attention: AttentionConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IncomingEvent {
    #[serde(default = "default_source")]
    pub source: String,
    pub entity: String,
    #[serde(default)]
    pub from: Option<String>,
    pub to: String,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FireRecord {
    pub trigger_id: String,
    pub layer: TriggerLayer,
    pub entity: String,
    pub transition: String,
    pub at_ms: i64,
    pub outcome: String,
    pub summary: String,
}
