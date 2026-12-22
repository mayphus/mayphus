mod builtins;
mod parse;

use builtins::eval_builtin;
pub use parse::{parse_sexp, Sexp};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use crate::store::NodeStore;

pub const DEFAULT_MAYPHUS_SCM: &str = include_str!("../../life.scm");
pub const BUILD_PROFILE: &str = env!("MAYPHUS_BUILD_PROFILE");
pub const BUILD_PROFILE_SCM: &str = include_str!(concat!(env!("OUT_DIR"), "/build_profile.scm"));

pub const DEFAULT_TOOLS_SCM: &str = r#"
(tool memory_write "Save a durable fact or preference into synced Mayphus memory." (params (note "Concise fact to remember"))
  (remember note))

(tool memory_search "Search past conversations and saved memories by keyword." (params (query "Keyword to search"))
  (search-memory query))

(tool memory_forget "Delete or forget incorrect or outdated saved memories matching a keyword or phrase (synced across all devices)." (params (query "Keyword or phrase matching the memory to forget"))
  (forget-memory query))

(tool ha_states "Read Home Assistant device states (pass a domain like 'light', 'switch', 'sun.sun' or substring to filter; use 'light' to list all lights, 'sun.sun' for sunrise/sunset)." (params (filter "Optional entity or name filter"))
  (ha-states filter))

(tool ha_service "Call a Home Assistant service to control smart-home devices (e.g. domain='light', service='turn_on', entity_id='light.desk_lamp', optional data='{\"brightness_pct\":1}')." (params (domain "HA domain") (service "HA service") (entity_id "Entity ID") (data "Optional JSON object string for extra parameters like brightness_pct"))
  (ha-call domain service entity_id data))

(tool weather "Get current weather, today/tomorrow high/low, rain probability, and sunrise/sunset for a city. If the user does not name a city, use their city from Context directly without asking." (params (city "City name, e.g. Hangzhou"))
  (weather city))
"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LifeRule {
    pub id: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScmParam {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone)]
pub struct ScmTool {
    pub name: String,
    pub description: String,
    pub params: Vec<ScmParam>,
    pub body: Vec<Sexp>,
}

#[derive(Debug, Clone)]
pub struct ScmHook {
    pub event: String,
    pub body: Vec<Sexp>,
}

#[derive(Debug, Clone)]
pub struct ScmSchedule {
    pub interval_secs: u64,
    pub body: Vec<Sexp>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleTrigger {
    AtSunrise,
    AtSunset,
    AtTime(String),
    OnState { entity: String, state: Option<String> },
}

#[derive(Debug, Clone)]
pub struct ScmRule {
    pub id: String,
    pub trigger: RuleTrigger,
    pub body: Vec<Sexp>,
}

#[derive(Debug, Clone)]
pub struct ScmGate {
    pub id: String,
    pub priority: i32,
    pub organ: String,
    pub require_quiet_hours: bool,
    pub require_phone_call: bool,
    pub allow_urgent: bool,
    pub redirect: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateDecision {
    pub allowed: bool,
    pub reason: Option<String>,
    pub redirect: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ScmReflex {
    pub id: String,
    pub patterns: Vec<String>,
    pub body: Vec<Sexp>,
}

pub const IMMUTABLE_AUTO_APPLY_ALLOWLIST: &[&str] = &["prompt", "reflex", "fact", "principle"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScmRsiPolicy {
    pub window_start_hour: u8,
    pub window_end_hour: u8,
    pub min_episodes: usize,
    pub max_proposals_per_day: usize,
    pub rollback_error_delta: f64,
    pub auto_apply_heads: Vec<String>,
    pub require_decision_heads: Vec<String>,
}

impl Default for ScmRsiPolicy {
    fn default() -> Self {
        Self {
            window_start_hour: 2,
            window_end_hour: 5,
            min_episodes: 5,
            max_proposals_per_day: 2,
            rollback_error_delta: 0.15,
            auto_apply_heads: IMMUTABLE_AUTO_APPLY_ALLOWLIST
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            require_decision_heads: vec!["rule", "tool", "on", "every", "code"]
                .into_iter()
                .map(String::from)
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ScmProgram {
    pub rules: Vec<LifeRule>,
    pub facts: BTreeMap<String, String>,
    pub prompts: BTreeMap<String, String>,
    pub memories: Vec<String>,
    pub tools: Vec<ScmTool>,
    pub hooks: Vec<ScmHook>,
    pub schedules: Vec<ScmSchedule>,
    pub auto_rules: Vec<ScmRule>,
    pub gates: Vec<ScmGate>,
    pub reflexes: Vec<ScmReflex>,
    pub rsi: ScmRsiPolicy,
    pub quiet_hours: Option<(u16, u16)>,
    pub tools_allow: Option<Vec<String>>,
    pub tools_deny: Vec<String>,
    pub self_evolve: Option<bool>,
    pub defs: Vec<Sexp>,
    pub raw_source: String,
}

impl ScmProgram {
    pub fn tool_allowed(&self, name: &str) -> bool {
        if let Some(allow) = &self.tools_allow {
            if !allow.iter().any(|t| t == name) {
                return false;
            }
        }
        !self.tools_deny.iter().any(|t| t == name)
    }

    pub fn effective_self_evolve(&self, config_enabled: bool) -> bool {
        config_enabled && self.self_evolve.unwrap_or(true)
    }
}

#[derive(Debug, Clone)]
pub struct CompiledBrain {
    pub rev: String,
    pub custom_source: String,
    pub effective_source: String,
    pub program: ScmProgram,
}

pub fn default_scm_source() -> String {
    if BUILD_PROFILE_SCM.trim().is_empty() {
        format!("{DEFAULT_MAYPHUS_SCM}\n\n{DEFAULT_TOOLS_SCM}")
    } else {
        format!("{DEFAULT_MAYPHUS_SCM}\n\n{DEFAULT_TOOLS_SCM}\n\n{BUILD_PROFILE_SCM}")
    }
}

impl CompiledBrain {
    pub fn load(data_dir: &Path) -> Self {
        let custom_source = read_custom_scm_source(data_dir);
        let rev = scm_rev_hash(&custom_source);
        let defaults = default_scm_source();
        let mut program = parse_program(&defaults);
        let effective_source = if !custom_source.trim().is_empty() {
            match parse_sexp(&custom_source) {
                Ok(exprs) => {
                    let mut rules_map: BTreeMap<String, LifeRule> = program
                        .rules
                        .iter()
                        .map(|r| (r.id.clone(), r.clone()))
                        .collect();
                    for expr in &exprs {
                        collect_program(expr, &mut rules_map, &mut program);
                    }
                    program.rules = rules_map.into_values().collect();
                    let full = format!("{defaults}\n\n{custom_source}");
                    program.raw_source = full.clone();
                    full
                }
                Err(err) => {
                    tracing::warn!(
                        "custom mayphus.scm has syntax error; falling back to defaults: {err}"
                    );
                    defaults
                }
            }
        } else {
            defaults
        };
        Self {
            rev,
            custom_source,
            effective_source,
            program,
        }
    }
}

pub fn scm_rev_hash(content: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in content.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

pub type PeerToolCaller = Arc<
    dyn Fn(Option<String>, String, Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>
        + Send
        + Sync,
>;
pub type GateChecker = Arc<dyn Fn(&str, &str) -> GateDecision + Send + Sync>;
pub type MemorySyncNotifier = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub struct ScmRuntimeCtx {
    pub data_dir: PathBuf,
    pub node_id: String,
    pub gemini_api_key: String,
    pub gemini_memory_model: String,
    pub deepinfra_api_key: String,
    pub deepinfra_base_url: String,
    pub deepinfra_model: String,
    pub ha_url: String,
    pub ha_token: String,
    pub tv_url: String,
    pub admin_token: String,
    pub allow_shell: bool,
    pub http: reqwest::Client,
    pub store: Arc<NodeStore>,
    pub peer_caller: Option<PeerToolCaller>,
    pub gate_checker: Option<GateChecker>,
    pub memory_notifier: Option<MemorySyncNotifier>,
}

const DEFAULT_MAX_EVAL_STEPS: usize = 100_000;
const DEFAULT_MAX_EVAL_DEPTH: usize = 256;

#[derive(Debug, Clone)]
struct EvalBudget {
    steps: usize,
    max_steps: usize,
}

impl EvalBudget {
    fn new() -> Self {
        Self {
            steps: 0,
            max_steps: DEFAULT_MAX_EVAL_STEPS,
        }
    }

    fn tick(&mut self) -> Result<(), String> {
        self.steps += 1;
        if self.steps > self.max_steps {
            return Err("scm evaluation step limit exceeded".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub enum Val {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    List(Vec<Val>),
    Dict(BTreeMap<String, Val>),
    Lambda {
        name: Option<String>,
        params: Vec<String>,
        body: Vec<Sexp>,
        env: HashMap<String, Val>,
    },
    Macro {
        name: String,
        params: Vec<String>,
        body: Vec<Sexp>,
        env: HashMap<String, Val>,
    },
}

impl Val {
    pub fn to_json(&self) -> Value {
        match self {
            Val::Null => Value::Null,
            Val::Bool(b) => Value::Bool(*b),
            Val::Num(n) => json!(*n),
            Val::Str(s) => Value::String(s.clone()),
            Val::List(items) => Value::Array(items.iter().map(Val::to_json).collect()),
            Val::Dict(map) => {
                let mut obj = serde_json::Map::new();
                for (k, v) in map {
                    obj.insert(k.clone(), v.to_json());
                }
                Value::Object(obj)
            }
            Val::Lambda { name, .. } => {
                Value::String(format!("<lambda:{}>", name.as_deref().unwrap_or("anon")))
            }
            Val::Macro { name, .. } => Value::String(format!("<macro:{name}>")),
        }
    }

    pub fn from_json(v: &Value) -> Self {
        match v {
            Value::Null => Val::Null,
            Value::Bool(b) => Val::Bool(*b),
            Value::Number(n) => Val::Num(n.as_f64().unwrap_or(0.0)),
            Value::String(s) => Val::Str(s.clone()),
            Value::Array(arr) => Val::List(arr.iter().map(Val::from_json).collect()),
            Value::Object(obj) => {
                let mut map = BTreeMap::new();
                for (k, val) in obj {
                    map.insert(k.clone(), Val::from_json(val));
                }
                Val::Dict(map)
            }
        }
    }

    pub fn as_str(&self) -> String {
        match self {
            Val::Null => String::new(),
            Val::Bool(b) => b.to_string(),
            Val::Num(n) => {
                if n.fract() == 0.0 {
                    format!("{}", *n as i64)
                } else {
                    n.to_string()
                }
            }
            Val::Str(s) => s.clone(),
            Val::List(_) | Val::Dict(_) | Val::Lambda { .. } | Val::Macro { .. } => {
                self.to_json().to_string()
            }
        }
    }

    pub fn as_num(&self) -> f64 {
        match self {
            Val::Num(n) => *n,
            Val::Str(s) => s.trim().parse::<f64>().unwrap_or(0.0),
            Val::Bool(b) => if *b { 1.0 } else { 0.0 },
            _ => 0.0,
        }
    }

    pub fn is_truthy(&self) -> bool {
        !matches!(self, Val::Null | Val::Bool(false))
    }
}

pub fn resolve_scm_path(data_dir: &Path) -> PathBuf {
    let primary = data_dir.join("mayphus.scm");
    if primary.exists() {
        return primary;
    }
    let legacy = data_dir.join("life.scm");
    if legacy.exists() {
        return legacy;
    }
    primary
}

pub fn read_custom_scm_source(data_dir: &Path) -> String {
    let p = resolve_scm_path(data_dir);
    std::fs::read_to_string(&p).unwrap_or_default()
}

pub fn read_effective_scm_source(data_dir: &Path) -> String {
    let defaults = default_scm_source();
    let custom = read_custom_scm_source(data_dir);
    if !custom.trim().is_empty() {
        return format!("{defaults}\n\n{custom}");
    }
    defaults
}

pub fn load_program(data_dir: &Path) -> ScmProgram {
    let raw = read_effective_scm_source(data_dir);
    parse_program(&raw)
}

pub fn parse_program(raw: &str) -> ScmProgram {
    let mut prog = ScmProgram {
        raw_source: raw.to_string(),
        ..Default::default()
    };
    let Ok(exprs) = parse_sexp(raw) else {
        return prog;
    };
    let mut rules_map = BTreeMap::new();
    for expr in &exprs {
        collect_program(expr, &mut rules_map, &mut prog);
    }
    prog.rules = rules_map.into_values().collect();
    prog
}

fn collect_program(expr: &Sexp, rules: &mut BTreeMap<String, LifeRule>, prog: &mut ScmProgram) {
    let Sexp::List(items) = expr else {
        return;
    };
    let Some(Sexp::Atom(head)) = items.first() else {
        return;
    };
    match head.as_str() {
        "define" | "defmacro" | "import" => {
            prog.defs.push(expr.clone());
        }
        "principle" => {
            if let [_, Sexp::Atom(id) | Sexp::Str(id), Sexp::Str(desc)] = items.as_slice() {
                rules.insert(
                    id.clone(),
                    LifeRule {
                        id: id.clone(),
                        description: desc.clone(),
                    },
                );
            }
        }
        "quiet-hours" => {
            if let [_, Sexp::Atom(start) | Sexp::Str(start), Sexp::Atom(end) | Sexp::Str(end)] =
                items.as_slice()
            {
                if let (Some(s), Some(e)) = (parse_hhmm_mins(start), parse_hhmm_mins(end)) {
                    prog.quiet_hours = Some((s, e));
                }
            }
        }
        "gate" if items.len() >= 3 => {
            if let Sexp::Atom(id) | Sexp::Str(id) = &items[1] {
                let mut priority = 0i32;
                let mut organ = String::new();
                let mut require_quiet_hours = false;
                let mut require_phone_call = false;
                let mut allow_urgent = false;
                let mut redirect = None;
                let mut reason = String::new();

                for clause in &items[2..] {
                    let Sexp::List(sub) = clause else {
                        continue;
                    };
                    let Some(Sexp::Atom(k)) = sub.first() else {
                        continue;
                    };
                    match k.as_str() {
                        "priority" => {
                            if let Some(Sexp::Atom(n) | Sexp::Str(n)) = sub.get(1) {
                                if let Ok(p) = n.parse::<i32>() {
                                    priority = p;
                                }
                            }
                        }
                        "when" => {
                            for cond in &sub[1..] {
                                extract_gate_when(
                                    cond,
                                    &mut organ,
                                    &mut require_quiet_hours,
                                    &mut require_phone_call,
                                    &mut allow_urgent,
                                );
                            }
                        }
                        "redirect" => {
                            if let Some(Sexp::Atom(r) | Sexp::Str(r)) = sub.get(1) {
                                redirect = Some(r.clone());
                            }
                        }
                        "reason" => {
                            if let Some(Sexp::Str(r) | Sexp::Atom(r)) = sub.get(1) {
                                reason = r.clone();
                            }
                        }
                        _ => {}
                    }
                }

                if !organ.is_empty() {
                    if reason.is_empty() {
                        reason = id.clone();
                    }
                    prog.gates.retain(|g| g.id != *id);
                    prog.gates.push(ScmGate {
                        id: id.clone(),
                        priority,
                        organ,
                        require_quiet_hours,
                        require_phone_call,
                        allow_urgent,
                        redirect,
                        reason,
                    });
                    prog.gates.sort_by(|a, b| b.priority.cmp(&a.priority));
                }
            }
        }
        "reflex" if items.len() >= 4 => {
            if let Sexp::Atom(id) | Sexp::Str(id) = &items[1] {
                let mut patterns = Vec::new();
                let mut body = Vec::new();
                for clause in &items[2..] {
                    let Sexp::List(sub) = clause else {
                        continue;
                    };
                    let Some(Sexp::Atom(k)) = sub.first() else {
                        continue;
                    };
                    match k.as_str() {
                        "match" => {
                            for p in &sub[1..] {
                                if let Sexp::Str(s) | Sexp::Atom(s) = p {
                                    patterns.extend(expand_reflex_pattern(s));
                                }
                            }
                        }
                        "do" => {
                            body.extend(sub[1..].iter().cloned());
                        }
                        _ => {}
                    }
                }
                if !patterns.is_empty() && !body.is_empty() {
                    prog.reflexes.retain(|r| r.id != *id);
                    prog.reflexes.push(ScmReflex {
                        id: id.clone(),
                        patterns,
                        body,
                    });
                }
            }
        }
        "rsi" if items.len() >= 2 => {
            for clause in &items[1..] {
                let Sexp::List(sub) = clause else {
                    continue;
                };
                let Some(Sexp::Atom(k)) = sub.first() else {
                    continue;
                };
                match k.as_str() {
                    "window-hours" => {
                        if let (
                            Some(Sexp::Atom(s) | Sexp::Str(s)),
                            Some(Sexp::Atom(e) | Sexp::Str(e)),
                        ) = (sub.get(1), sub.get(2))
                        {
                            if let (Ok(sh), Ok(eh)) = (s.parse::<u8>(), e.parse::<u8>()) {
                                prog.rsi.window_start_hour = sh.min(23);
                                prog.rsi.window_end_hour = eh.min(24);
                            }
                        }
                    }
                    "min-episodes" => {
                        if let Some(Sexp::Atom(n) | Sexp::Str(n)) = sub.get(1) {
                            if let Ok(v) = n.parse::<usize>() {
                                prog.rsi.min_episodes = v.max(1);
                            }
                        }
                    }
                    "max-proposals-per-day" => {
                        if let Some(Sexp::Atom(n) | Sexp::Str(n)) = sub.get(1) {
                            if let Ok(v) = n.parse::<usize>() {
                                prog.rsi.max_proposals_per_day = v;
                            }
                        }
                    }
                    "rollback-error-delta" => {
                        if let Some(Sexp::Atom(n) | Sexp::Str(n)) = sub.get(1) {
                            if let Ok(v) = n.parse::<f64>() {
                                if v.is_finite() && v > 0.0 {
                                    prog.rsi.rollback_error_delta = v.clamp(0.01, 1.0);
                                }
                            }
                        }
                    }
                    "auto-apply" => {
                        // Layer 0 SAVER safety floor: never allow autonomous promotion of unsafe heads.
                        let mut filtered = Vec::new();
                        for h in &sub[1..] {
                            if let Sexp::Atom(name) | Sexp::Str(name) = h {
                                if IMMUTABLE_AUTO_APPLY_ALLOWLIST.contains(&name.as_str())
                                    && !filtered.contains(name)
                                {
                                    filtered.push(name.clone());
                                }
                            }
                        }
                        prog.rsi.auto_apply_heads = filtered;
                    }
                    "require-decision" => {
                        let mut list = Vec::new();
                        for h in &sub[1..] {
                            if let Sexp::Atom(name) | Sexp::Str(name) = h {
                                if !list.contains(name) {
                                    list.push(name.clone());
                                }
                            }
                        }
                        if !list.is_empty() {
                            prog.rsi.require_decision_heads = list;
                        }
                    }
                    _ => {}
                }
            }
        }
        "rule" => {
            if let [_, Sexp::Atom(id), Sexp::Str(desc)] = items.as_slice() {
                rules.insert(
                    id.clone(),
                    LifeRule {
                        id: id.clone(),
                        description: desc.clone(),
                    },
                );
            } else if items.len() >= 4 {
                if let (Sexp::Atom(id) | Sexp::Str(id), Sexp::List(trig_expr)) =
                    (&items[1], &items[2])
                {
                    let trigger = match trig_expr.as_slice() {
                        [Sexp::Atom(k), Sexp::Atom(v) | Sexp::Str(v)] if k == "at" => {
                            match v.as_str() {
                                "sunrise" => Some(RuleTrigger::AtSunrise),
                                "sunset" => Some(RuleTrigger::AtSunset),
                                t => Some(RuleTrigger::AtTime(t.to_string())),
                            }
                        }
                        [Sexp::Atom(k), Sexp::Atom(ent) | Sexp::Str(ent)] if k == "on" => {
                            Some(RuleTrigger::OnState {
                                entity: ent.clone(),
                                state: None,
                            })
                        }
                        [Sexp::Atom(k), Sexp::Atom(ent) | Sexp::Str(ent), Sexp::Atom(st) | Sexp::Str(st)]
                            if k == "on" =>
                        {
                            Some(RuleTrigger::OnState {
                                entity: ent.clone(),
                                state: Some(st.clone()),
                            })
                        }
                        _ => None,
                    };
                    let body = if let Sexp::List(act) = &items[3] {
                        if matches!(act.first(), Some(Sexp::Atom(a)) if a == "do") {
                            act[1..].to_vec()
                        } else {
                            items[3..].to_vec()
                        }
                    } else {
                        items[3..].to_vec()
                    };
                    if let Some(trigger) = trigger {
                        prog.auto_rules.retain(|r| r.id != *id);
                        prog.auto_rules.push(ScmRule {
                            id: id.clone(),
                            trigger,
                            body,
                        });
                    }
                }
            }
        }
        "prompt" => {
            if let [_, Sexp::Atom(kind), Sexp::Str(text)] = items.as_slice() {
                prog.prompts.insert(kind.clone(), text.clone());
            }
        }
        "fact" => {
            if let [_, Sexp::Atom(key), val] = items.as_slice() {
                let val_str = match val {
                    Sexp::Str(s) | Sexp::Atom(s) => s.clone(),
                    _ => String::new(),
                };
                if !val_str.is_empty() {
                    prog.facts.insert(key.clone(), val_str);
                }
            }
        }
        "tools-allow" => {
            let mut allow = Vec::new();
            for item in &items[1..] {
                match item {
                    Sexp::Atom(s) | Sexp::Str(s) if !s.trim().is_empty() => {
                        allow.push(s.trim().to_string());
                    }
                    Sexp::List(sub) => {
                        for inner in sub {
                            if let Sexp::Atom(s) | Sexp::Str(s) = inner {
                                if !s.trim().is_empty() {
                                    allow.push(s.trim().to_string());
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            prog.tools_allow = Some(allow);
        }
        "tools-deny" => {
            for item in &items[1..] {
                match item {
                    Sexp::Atom(s) | Sexp::Str(s) if !s.trim().is_empty() => {
                        let name = s.trim().to_string();
                        if !prog.tools_deny.contains(&name) {
                            prog.tools_deny.push(name);
                        }
                    }
                    Sexp::List(sub) => {
                        for inner in sub {
                            if let Sexp::Atom(s) | Sexp::Str(s) = inner {
                                let name = s.trim().to_string();
                                if !name.is_empty() && !prog.tools_deny.contains(&name) {
                                    prog.tools_deny.push(name);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        "self-evolve" => {
            if let [_, val] = items.as_slice() {
                match val {
                    Sexp::Atom(s) | Sexp::Str(s) => match s.trim().to_ascii_lowercase().as_str() {
                        "true" | "#t" | "1" | "yes" => prog.self_evolve = Some(true),
                        "false" | "#f" | "0" | "no" => prog.self_evolve = Some(false),
                        _ => {}
                    },
                    _ => {}
                }
            }
        }
        "memory" => {
            for item in &items[1..] {
                if let Sexp::List(sub) = item {
                    if let [Sexp::Atom(k), Sexp::Str(v)] = sub.as_slice() {
                        if k == "fact" {
                            prog.memories.push(v.clone());
                        }
                    } else if let [Sexp::Atom(k), Sexp::Atom(key), val] = sub.as_slice() {
                        if k == "pref" {
                            let val_str = match val {
                                Sexp::Str(s) | Sexp::Atom(s) => s.clone(),
                                _ => String::new(),
                            };
                            prog.memories.push(format!("{key}: {val_str}"));
                        }
                    }
                } else if let Sexp::Str(s) = item {
                    prog.memories.push(s.clone());
                }
            }
        }
        "tool" if items.len() >= 5 => {
            if let (Sexp::Atom(name), Sexp::Str(desc), Sexp::List(param_exprs)) =
                (&items[1], &items[2], &items[3])
            {
                let mut params = Vec::new();
                let start_idx = if matches!(param_exprs.first(), Some(Sexp::Atom(a)) if a == "params") {
                    1
                } else {
                    0
                };
                for pe in &param_exprs[start_idx..] {
                    match pe {
                        Sexp::Atom(p) => params.push(ScmParam {
                            name: p.clone(),
                            description: p.clone(),
                        }),
                        Sexp::List(pair) => {
                            if let [Sexp::Atom(p), Sexp::Str(d)] = pair.as_slice() {
                                params.push(ScmParam {
                                    name: p.clone(),
                                    description: d.clone(),
                                });
                            }
                        }
                        _ => {}
                    }
                }
                prog.tools.retain(|t| t.name != *name);
                prog.tools.push(ScmTool {
                    name: name.clone(),
                    description: desc.clone(),
                    params,
                    body: items[4..].to_vec(),
                });
            }
        }
        "on" if items.len() >= 3 => {
            if let Sexp::Str(event) | Sexp::Atom(event) = &items[1] {
                prog.hooks.push(ScmHook {
                    event: event.clone(),
                    body: items[2..].to_vec(),
                });
            }
        }
        "every" if items.len() >= 3 => {
            let secs = match &items[1] {
                Sexp::Atom(s) | Sexp::Str(s) => parse_interval_secs(s),
                _ => None,
            };
            if let Some(interval_secs) = secs {
                prog.schedules.push(ScmSchedule {
                    interval_secs,
                    body: items[2..].to_vec(),
                });
            }
        }
        _ => {
            for item in &items[1..] {
                collect_program(item, rules, prog);
            }
        }
    }
}

pub fn parse_hhmm_mins(raw: &str) -> Option<u16> {
    let (h, m) = raw.trim().split_once(':')?;
    let hh = h.trim().parse::<u16>().ok()?;
    let mm = m.trim().parse::<u16>().ok()?;
    if hh < 24 && mm < 60 {
        Some(hh * 60 + mm)
    } else {
        None
    }
}

fn extract_gate_when(
    expr: &Sexp,
    organ: &mut String,
    require_quiet_hours: &mut bool,
    require_phone_call: &mut bool,
    allow_urgent: &mut bool,
) {
    let Sexp::List(items) = expr else {
        return;
    };
    let Some(Sexp::Atom(head)) = items.first() else {
        return;
    };
    match head.as_str() {
        "and" => {
            for sub in &items[1..] {
                extract_gate_when(
                    sub,
                    organ,
                    require_quiet_hours,
                    require_phone_call,
                    allow_urgent,
                );
            }
        }
        "quiet-hours?" => {
            *require_quiet_hours = true;
        }
        "get" => {
            if let Some(Sexp::Atom(k) | Sexp::Str(k)) = items.get(1) {
                if k == "phone.call" {
                    *require_phone_call = true;
                }
            }
        }
        "=" => {
            if items.len() == 3 {
                if let (Sexp::List(lhs), Sexp::Atom(rhs) | Sexp::Str(rhs)) = (&items[1], &items[2])
                {
                    if matches!(lhs.as_slice(), [Sexp::Atom(g), Sexp::Atom(k) | Sexp::Str(k)] if g == "get" && k == "organ")
                    {
                        *organ = rhs.clone();
                    }
                }
            }
        }
        "!=" => {
            if items.len() == 3 {
                if let (Sexp::List(lhs), Sexp::Atom(rhs) | Sexp::Str(rhs)) = (&items[1], &items[2])
                {
                    if matches!(lhs.as_slice(), [Sexp::Atom(g), Sexp::Atom(k) | Sexp::Str(k)] if g == "get" && k == "urgency")
                        && rhs == "urgent"
                    {
                        *allow_urgent = true;
                    }
                }
            }
        }
        _ => {}
    }
}

pub fn is_in_quiet_hours(now_mins: u16, quiet_hours: Option<(u16, u16)>) -> bool {
    let Some((start, end)) = quiet_hours else {
        return false;
    };
    if start == end {
        return false;
    }
    if start < end {
        now_mins >= start && now_mins < end
    } else {
        // Wraps across midnight (e.g. 23:00 -> 06:00).
        now_mins >= start || now_mins < end
    }
}

pub fn check_output_gate(
    prog: &ScmProgram,
    organ: &str,
    urgency: &str,
    now_mins: u16,
    phone_call_active: bool,
) -> GateDecision {
    let in_quiet = is_in_quiet_hours(now_mins, prog.quiet_hours);
    let is_urgent = urgency.eq_ignore_ascii_case("urgent");
    for gate in &prog.gates {
        if gate.organ != organ {
            continue;
        }
        if gate.require_phone_call && !phone_call_active {
            continue;
        }
        if gate.require_quiet_hours && !in_quiet {
            continue;
        }
        if gate.allow_urgent && is_urgent {
            continue;
        }
        return GateDecision {
            allowed: false,
            reason: Some(gate.reason.clone()),
            redirect: gate.redirect.clone(),
        };
    }
    GateDecision {
        allowed: true,
        reason: None,
        redirect: None,
    }
}

pub fn normalize_reflex_text(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_alphanumeric() || ch.is_whitespace() {
            cleaned.push(ch);
        } else {
            cleaned.push(' ');
        }
    }
    cleaned
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn expand_reflex_pattern(pat: &str) -> Vec<String> {
    let mut variants = vec![String::new()];
    let mut rest = pat;
    while let Some(open) = rest.find('[') {
        let before = &rest[..open];
        for v in &mut variants {
            v.push_str(before);
        }
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find(']') else {
            for v in &mut variants {
                v.push('[');
                v.push_str(after_open);
            }
            rest = "";
            break;
        };
        let opt = &after_open[..close];
        let mut expanded = Vec::with_capacity(variants.len() * 2);
        for v in &variants {
            let mut with_opt = v.clone();
            with_opt.push_str(opt);
            expanded.push(with_opt);
            expanded.push(v.clone());
        }
        variants = expanded;
        rest = &after_open[close + 1..];
    }
    for v in &mut variants {
        v.push_str(rest);
    }
    let mut out = Vec::new();
    for v in variants {
        let norm = normalize_reflex_text(&v);
        if !norm.is_empty() && !out.contains(&norm) {
            out.push(norm);
        }
    }
    out
}

pub fn match_reflex<'a>(prog: &'a ScmProgram, utterance: &str) -> Option<&'a ScmReflex> {
    let norm = normalize_reflex_text(utterance);
    if norm.is_empty() {
        return None;
    }
    prog.reflexes
        .iter()
        .find(|r| r.patterns.iter().any(|p| p == &norm))
}

pub fn parse_top_level_heads(proposal: &str) -> Result<Vec<String>, String> {
    let exprs = parse_sexp(proposal)?;
    let mut heads = Vec::new();
    for expr in &exprs {
        if let Some((head, _)) = form_head_and_key(expr) {
            heads.push(head.to_string());
        } else {
            return Err("top-level form must be a list starting with a symbol".into());
        }
    }
    Ok(heads)
}

const ALLOWED_EVOLUTION_HEADS: &[&str] = &[
    "prompt",
    "rule",
    "principle",
    "fact",
    "tool",
    "on",
    "every",
    "gate",
    "reflex",
    "quiet-hours",
    "define",
    "defmacro",
];

fn extract_top_level_spans(source: &str) -> Vec<(usize, usize)> {
    let bytes = source.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0usize;
    let mut in_comment = false;
    let mut in_str = false;
    let mut esc = false;
    let mut depth = 0i32;
    let mut start = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if in_comment {
            if b == b'\n' {
                in_comment = false;
            }
            i += 1;
            continue;
        }
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b';' {
            in_comment = true;
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            i += 1;
            continue;
        }
        if b == b'(' {
            if depth == 0 {
                start = i;
            }
            depth += 1;
        } else if b == b')' && depth > 0 {
            depth -= 1;
            if depth == 0 {
                spans.push((start, i + 1));
            }
        }
        i += 1;
    }
    spans
}

fn form_head_and_key(sexp: &Sexp) -> Option<(&str, Option<&str>)> {
    let Sexp::List(items) = sexp else {
        return None;
    };
    let Sexp::Atom(head) = items.first()? else {
        return None;
    };
    let key = match items.get(1) {
        Some(Sexp::Atom(k) | Sexp::Str(k)) => Some(k.as_str()),
        _ => None,
    };
    Some((head.as_str(), key))
}

pub fn remove_top_level_form(source: &str, head: &str, key: &str) -> String {
    let spans = extract_top_level_spans(source);
    let mut out = String::with_capacity(source.len());
    let mut cursor = 0usize;
    let bytes = source.as_bytes();

    for (start, end) in spans {
        let slice = &source[start..end];
        let should_remove = parse_sexp(slice)
            .ok()
            .and_then(|exprs| {
                let first = exprs.first()?;
                let (h, k) = form_head_and_key(first)?;
                Some(h == head && (key.is_empty() || k == Some(key)))
            })
            .unwrap_or(false);
        if should_remove {
            out.push_str(&source[cursor..start]);
            let mut next = end;
            while next < bytes.len() && (bytes[next] == b'\r' || bytes[next] == b'\n') {
                next += 1;
            }
            cursor = next;
        }
    }
    out.push_str(&source[cursor..]);
    out
}

pub fn upsert_top_level_form(source: &str, head: &str, key: &str, sexp: &str) -> String {
    let cleaned = remove_top_level_form(source, head, key);
    let trimmed = cleaned.trim_end();
    if trimmed.is_empty() {
        format!("{}\n", sexp.trim())
    } else {
        format!("{trimmed}\n\n{}\n", sexp.trim())
    }
}

pub fn merge_scm_evolution(current_custom: &str, proposal: &str) -> Result<String, String> {
    let trimmed = proposal.trim();
    if trimmed.is_empty() {
        return Ok(current_custom.to_string());
    }
    let exprs = parse_sexp(trimmed)?;
    let spans = extract_top_level_spans(trimmed);
    if exprs.is_empty() || exprs.len() != spans.len() {
        return Err("proposal must contain only top-level parenthesized Scheme forms".into());
    }

    let mut merged = current_custom.to_string();
    for (expr, (start, end)) in exprs.iter().zip(spans.iter()) {
        let (head, key) = form_head_and_key(expr)
            .ok_or_else(|| "evolution form must be a list starting with a symbol".to_string())?;
        if !ALLOWED_EVOLUTION_HEADS.contains(&head) {
            return Err(format!("disallowed evolution form: ({head} ...)"));
        }
        let raw_form = trimmed[*start..*end].trim();
        match head {
            "rule" | "principle" | "prompt" | "fact" | "tool" | "gate" | "reflex" => {
                let k = key.ok_or_else(|| format!("({head} ...) requires a name/key"))?;
                merged = upsert_top_level_form(&merged, head, k, raw_form);
            }
            "quiet-hours" => {
                merged = upsert_top_level_form(&merged, "quiet-hours", "", raw_form);
            }
            _ => {
                let already_present = merged.contains(raw_form);
                if !already_present {
                    let t = merged.trim_end();
                    if t.is_empty() {
                        merged = format!("{raw_form}\n");
                    } else {
                        merged = format!("{t}\n\n{raw_form}\n");
                    }
                }
            }
        }
    }

    parse_sexp(&merged)?;
    Ok(merged)
}

pub fn save_mayphus_scm(data_dir: &Path, content: &str) -> Result<PathBuf, String> {
    parse_sexp(content)?;
    std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
    let path = data_dir.join("mayphus.scm");
    if path.exists() {
        let bak = data_dir.join("mayphus.scm.bak");
        let _ = std::fs::copy(&path, &bak);
    }
    let tmp = data_dir.join("mayphus.scm.tmp");
    std::fs::write(&tmp, content).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    #[cfg(not(target_os = "android"))]
    if data_dir.join(".git").exists() {
        let _ = std::process::Command::new("git")
            .args(["-C", &data_dir.to_string_lossy(), "add", "mayphus.scm"])
            .status();
        let _ = std::process::Command::new("git")
            .args([
                "-C",
                &data_dir.to_string_lossy(),
                "commit",
                "-m",
                "mayphus: update mayphus.scm",
            ])
            .status();
    }
    Ok(path)
}

fn parse_interval_secs(raw: &str) -> Option<u64> {
    let s = raw.trim().to_lowercase();
    if let Some(m) = s.strip_suffix('m') {
        m.parse::<u64>().ok().map(|v| v.saturating_mul(60)).filter(|v| *v > 0)
    } else if let Some(h) = s.strip_suffix('h') {
        h.parse::<u64>().ok().map(|v| v.saturating_mul(3600)).filter(|v| *v > 0)
    } else if let Some(sec) = s.strip_suffix('s') {
        sec.parse::<u64>().ok().filter(|v| *v > 0)
    } else {
        s.parse::<u64>().ok().filter(|v| *v > 0)
    }
}

pub async fn eval_scm_block(
    body: &[Sexp],
    bindings: &[(&str, Val)],
    ctx: &ScmRuntimeCtx,
) -> Result<Value, String> {
    let prog = load_program(&ctx.data_dir);
    eval_scm_block_with_prog(&prog, body, bindings, ctx).await
}

pub async fn eval_scm_block_with_prog(
    prog: &ScmProgram,
    body: &[Sexp],
    bindings: &[(&str, Val)],
    ctx: &ScmRuntimeCtx,
) -> Result<Value, String> {
    let mut env = HashMap::new();
    let mut budget = EvalBudget::new();
    for def in &prog.defs {
        let _ = eval_expr(def, &mut env, ctx, &mut budget, 0).await?;
    }
    for (k, v) in bindings {
        env.insert((*k).to_string(), v.clone());
    }
    let mut last = Val::Null;
    for expr in body {
        last = eval_expr(expr, &mut env, ctx, &mut budget, 0).await?;
    }
    Ok(last.to_json())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScmMergeOutcome {
    Unchanged,
    UseRemote(String),
    KeepLocalAndPush(String),
    MergedAndPush(String),
}

fn is_keyed_scm_head(head: &str) -> bool {
    matches!(
        head,
        "rule" | "principle" | "prompt" | "fact" | "tool" | "gate" | "reflex" | "quiet-hours"
    )
}

fn index_top_level_forms(
    source: &str,
) -> Result<(HashMap<(String, String), String>, Vec<String>), String> {
    let mut keyed = HashMap::new();
    let mut unkeyed = Vec::new();
    if source.trim().is_empty() {
        return Ok((keyed, unkeyed));
    }
    let exprs = parse_sexp(source)?;
    let spans = extract_top_level_spans(source);
    for (expr, (start, end)) in exprs.iter().zip(spans.iter()) {
        let raw = source[*start..*end].trim().to_string();
        if let Some((head, key_opt)) = form_head_and_key(expr) {
            if is_keyed_scm_head(head) {
                let k = if head == "quiet-hours" {
                    String::new()
                } else {
                    key_opt.unwrap_or("").to_string()
                };
                keyed.insert((head.to_string(), k), raw);
                continue;
            }
        }
        if !unkeyed.contains(&raw) {
            unkeyed.push(raw);
        }
    }
    Ok((keyed, unkeyed))
}

pub fn merge_scm_three_way(
    base: Option<&str>,
    local: &str,
    remote: &str,
) -> Result<ScmMergeOutcome, String> {
    let local_hash = scm_rev_hash(local);
    let remote_hash = scm_rev_hash(remote);
    if local_hash == remote_hash {
        return Ok(ScmMergeOutcome::Unchanged);
    }
    let Some(b) = base else {
        return Ok(ScmMergeOutcome::UseRemote(remote.to_string()));
    };
    let base_hash = scm_rev_hash(b);
    if local_hash == base_hash {
        return Ok(ScmMergeOutcome::UseRemote(remote.to_string()));
    }
    if remote_hash == base_hash {
        return Ok(ScmMergeOutcome::KeepLocalAndPush(local.to_string()));
    }

    let (base_keyed, base_unkeyed) = index_top_level_forms(b)?;
    let (local_keyed, local_unkeyed) = index_top_level_forms(local)?;
    let (remote_keyed, remote_unkeyed) = index_top_level_forms(remote)?;

    let mut merged = remote.to_string();
    let mut keys: Vec<&(String, String)> = local_keyed.keys().collect();
    keys.sort();
    for key in keys {
        let raw_local = &local_keyed[key];
        let base_val = base_keyed.get(key);
        let remote_val = remote_keyed.get(key);
        if base_val != Some(raw_local) && remote_val == base_val {
            merged = upsert_top_level_form(&merged, &key.0, &key.1, raw_local);
        }
    }
    for form in local_unkeyed {
        if !base_unkeyed.contains(&form) && !remote_unkeyed.contains(&form) {
            let t = merged.trim_end();
            if t.is_empty() {
                merged = format!("{form}\n");
            } else {
                merged = format!("{t}\n\n{form}\n");
            }
        }
    }

    parse_sexp(&merged)?;
    Ok(ScmMergeOutcome::MergedAndPush(merged))
}

pub async fn sync_scm_with_peer_merged(
    client: &reqwest::Client,
    data_dir: &Path,
    store: &crate::store::NodeStore,
    peer_url: &str,
    admin_token: &str,
) -> Result<Option<String>, String> {
    let base_url = peer_url.trim().trim_end_matches('/');
    if base_url.is_empty() {
        return Ok(None);
    }
    let mut req = client
        .get(format!("{base_url}/api/scm"))
        .timeout(std::time::Duration::from_millis(1500));
    let tok = admin_token.trim();
    if !tok.is_empty() {
        req = req.bearer_auth(tok);
    }
    let res = req.send().await.map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("peer /api/scm HTTP {}", res.status()));
    }
    let body: Value = res.json().await.map_err(|e| e.to_string())?;
    let Some(remote) = body.get("custom").and_then(|v| v.as_str()) else {
        return Ok(None);
    };
    if remote.trim().is_empty() {
        return Ok(None);
    }

    let local = read_custom_scm_source(data_dir);
    let base = store.kv_get("scm:last_synced").ok().flatten();
    match merge_scm_three_way(base.as_deref(), &local, remote)? {
        ScmMergeOutcome::Unchanged => {
            if base.as_deref() != Some(local.as_str()) {
                let _ = store.kv_set("scm:last_synced", &local);
            }
            Ok(None)
        }
        ScmMergeOutcome::UseRemote(content) => {
            save_mayphus_scm(data_dir, &content)?;
            let _ = store.kv_set("scm:last_synced", &content);
            Ok(Some(scm_rev_hash(&content)))
        }
        ScmMergeOutcome::KeepLocalAndPush(content) => {
            if push_scm_to_peer(client, data_dir, base_url, admin_token)
                .await
                .is_ok()
            {
                let _ = store.kv_set("scm:last_synced", &content);
            }
            Ok(None)
        }
        ScmMergeOutcome::MergedAndPush(content) => {
            save_mayphus_scm(data_dir, &content)?;
            if push_scm_to_peer(client, data_dir, base_url, admin_token)
                .await
                .is_ok()
            {
                let _ = store.kv_set("scm:last_synced", &content);
            }
            Ok(Some(scm_rev_hash(&content)))
        }
    }
}

pub async fn sync_scm_from_peer(
    client: &reqwest::Client,
    data_dir: &Path,
    peer_url: &str,
    admin_token: &str,
) -> Result<Option<String>, String> {
    let base = peer_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Ok(None);
    }
    let mut req = client
        .get(format!("{base}/api/scm"))
        .timeout(std::time::Duration::from_millis(1500));
    let tok = admin_token.trim();
    if !tok.is_empty() {
        req = req.bearer_auth(tok);
    }
    let res = req.send().await.map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("peer /api/scm HTTP {}", res.status()));
    }
    let body: Value = res.json().await.map_err(|e| e.to_string())?;
    let Some(custom) = body.get("custom").and_then(|v| v.as_str()) else {
        return Ok(None);
    };
    if custom.trim().is_empty() {
        return Ok(None);
    }
    let remote_rev = scm_rev_hash(custom);
    let local_rev = scm_rev_hash(&read_custom_scm_source(data_dir));
    if remote_rev == local_rev {
        return Ok(None);
    }
    save_mayphus_scm(data_dir, custom)?;
    Ok(Some(remote_rev))
}

pub async fn push_scm_to_peer(
    client: &reqwest::Client,
    data_dir: &Path,
    peer_url: &str,
    admin_token: &str,
) -> Result<(), String> {
    let base = peer_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Ok(());
    }
    let custom = read_custom_scm_source(data_dir);
    let mut req = client
        .post(format!("{base}/api/scm"))
        .timeout(std::time::Duration::from_millis(2000))
        .json(&json!({ "content": custom }));
    let tok = admin_token.trim();
    if !tok.is_empty() {
        req = req.bearer_auth(tok);
    }
    let res = req.send().await.map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("peer POST /api/scm HTTP {}", res.status()));
    }
    Ok(())
}

pub fn append_scm_memory(data_dir: &Path, note: &str) -> Result<(), String> {
    let clean = note.trim();
    if clean.is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
    let path = data_dir.join("mayphus.scm");
    let escaped = clean
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    let mut existing = std::fs::read_to_string(&path).unwrap_or_default();
    if !existing.is_empty() && !existing.ends_with('\n') {
        existing.push('\n');
    }
    existing.push_str(&format!("(memory (fact \"{escaped}\"))\n"));
    let tmp = data_dir.join("mayphus.scm.tmp");
    std::fs::write(&tmp, existing).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

pub fn format_local_time(unix_secs: i64, tz_offset_secs: i64) -> String {
    const DOW: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let (year, m, d, hour, min, dow_idx) = crate::config::civil_date_time(unix_secs, tz_offset_secs);
    let dow = DOW[dow_idx];
    let off_h = tz_offset_secs / 3600;
    let off_sign = if off_h >= 0 { "+" } else { "" };
    format!("{dow} {year:04}-{m:02}-{d:02} {hour:02}:{min:02} (UTC{off_sign}{off_h})")
}

pub fn build_voice_instructions(prog: &ScmProgram, legacy_memory: &str) -> String {
    build_voice_instructions_with_context(prog, &[], &[], legacy_memory, "mayphus-node", "")
}

pub fn build_voice_instructions_with_context(
    prog: &ScmProgram,
    store_memories: &[String],
    recent_messages: &[crate::store::ThreadMessage],
    legacy_memory: &str,
    node_id: &str,
    local_time: &str,
) -> String {
    let base_prompt = prog
        .prompts
        .get("voice")
        .cloned()
        .unwrap_or_else(|| {
            "You are Mayphus, a warm, calm, concise real-time voice assistant. Reply in 1 to 2 natural spoken sentences matching the user's language unless asked for detail or a story. Do not use markdown, bullet lists, or URLs when speaking. Use timer_set/timer_list/timer_cancel/timer_snooze for one-shot timers, alarms, and reminders; built-in Google Search grounding is available directly when enabled for current news, prices, sports, or live facts; voice_mode to switch speaking mood/style or speed; camera_look (when available) to see through the device camera; ha_states/ha_service for smart-home control; weather for forecasts and sunrise/sunset times; rule_add/rule_list/rule_remove for recurring automations; memory_write only for durable personal facts; memory_forget to delete incorrect or outdated saved memories; and memory_search for earlier conversations. Use tv_play (passing a query or url) to play shows, videos, or music on the TV (pi-tv), tv_library to check local TV shows/music, tv_next to advance to the next episode, and tv_pause/tv_resume/tv_stop/tv_volume_up/tv_volume_down/tv_mute for TV playback control; tv_play and tv_resume automatically remember and resume where you left off (or advance to the next episode if finished). When asked to play something on the TV, pick a local show or pleasant video/music and call tv_play directly. When the user asks for weather without naming a city, use the city in Context directly without asking. Never claim a tool action, timer, alarm, reminder, or automation succeeded if the tool returned ok=false or was not called.".into()
        });
    let mut out = format!("{base_prompt}\n");

    if !node_id.trim().is_empty() || !local_time.trim().is_empty() || !prog.facts.is_empty() {
        out.push_str("\nContext:\n");
        if !node_id.trim().is_empty() {
            out.push_str(&format!("- Device: {}\n", node_id.trim()));
        }
        if !local_time.trim().is_empty() {
            out.push_str(&format!("- Local time: {}\n", local_time.trim()));
        }
        for (k, v) in &prog.facts {
            out.push_str(&format!("- {k}: {v}\n"));
        }
    }

    if !prog.rules.is_empty() {
        out.push_str("\nLiving principles:\n");
        for r in prog.rules.iter().take(8) {
            out.push_str(&format!("- {}: {}\n", r.id, r.description));
        }
    }

    let mut seen = std::collections::HashSet::new();
    let mut merged_mems = Vec::new();
    for m in prog.memories.iter().rev().take(15).rev() {
        let key = m.trim().to_lowercase();
        if !key.is_empty() && seen.insert(key) {
            merged_mems.push(m.trim().to_string());
        }
    }
    for m in store_memories.iter().rev().take(30).rev() {
        let key = m.trim().to_lowercase();
        if !key.is_empty() && seen.insert(key) {
            merged_mems.push(m.trim().to_string());
        }
    }

    let legacy = legacy_memory.trim();
    if !merged_mems.is_empty() || !legacy.is_empty() {
        out.push_str("\nMemory:\n");
        for m in &merged_mems {
            out.push_str(&format!("- {m}\n"));
        }
        if !legacy.is_empty() {
            let excerpt: String = legacy.chars().take(800).collect();
            out.push_str(&excerpt);
            out.push('\n');
        }
    }

    if !recent_messages.is_empty() {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let mut lines = Vec::new();
        let mut total_chars = 0usize;
        for msg in recent_messages.iter().rev().take(8).rev() {
            let age_mins = ((now_ms - msg.created_at_ms).max(0)) / 60_000;
            let age_label = if age_mins < 1 {
                "just now".to_string()
            } else if age_mins < 60 {
                format!("{age_mins}m ago")
            } else {
                format!("{}h ago", age_mins / 60)
            };
            let speaker = if msg.role == "user" { "User" } else { "Mayphus" };
            let snippet: String = msg.text.trim().chars().take(220).collect();
            let line = format!("- [{age_label}] {speaker}: {snippet}\n");
            if total_chars + line.len() > 1400 && !lines.is_empty() {
                break;
            }
            total_chars += line.len();
            lines.push(line);
        }
        if !lines.is_empty() {
            out.push_str("\nRecent conversation (last few hours):\n");
            for l in lines {
                out.push_str(&l);
            }
        }
    }
    out
}

pub async fn eval_scm_tool(
    tool: &ScmTool,
    args: &Value,
    ctx: &ScmRuntimeCtx,
) -> Result<Value, String> {
    let prog = load_program(&ctx.data_dir);
    eval_scm_tool_with_prog(&prog, tool, args, ctx).await
}

pub async fn eval_scm_tool_with_prog(
    prog: &ScmProgram,
    tool: &ScmTool,
    args: &Value,
    ctx: &ScmRuntimeCtx,
) -> Result<Value, String> {
    let mut env = HashMap::new();
    let mut budget = EvalBudget::new();
    for def in &prog.defs {
        let _ = eval_expr(def, &mut env, ctx, &mut budget, 0).await?;
    }
    for p in &tool.params {
        let v = args.get(&p.name).map(Val::from_json).unwrap_or(Val::Null);
        env.insert(p.name.clone(), v);
    }
    let mut last = Val::Null;
    for expr in &tool.body {
        last = eval_expr(expr, &mut env, ctx, &mut budget, 0).await?;
    }
    Ok(last.to_json())
}

pub async fn eval_scm_string(code: &str, ctx: &ScmRuntimeCtx) -> Result<Value, String> {
    let prog = load_program(&ctx.data_dir);
    eval_scm_string_with_prog(&prog, code, ctx).await
}

pub async fn eval_scm_string_with_prog(
    prog: &ScmProgram,
    code: &str,
    ctx: &ScmRuntimeCtx,
) -> Result<Value, String> {
    let mut env = HashMap::new();
    let mut budget = EvalBudget::new();
    for def in &prog.defs {
        let _ = eval_expr(def, &mut env, ctx, &mut budget, 0).await?;
    }
    let exprs = parse_sexp(code)?;
    let mut last = Val::Null;
    for expr in &exprs {
        last = eval_expr(expr, &mut env, ctx, &mut budget, 0).await?;
    }
    Ok(last.to_json())
}

fn eval_expr<'a>(
    expr: &'a Sexp,
    env: &'a mut HashMap<String, Val>,
    ctx: &'a ScmRuntimeCtx,
    budget: &'a mut EvalBudget,
    depth: usize,
) -> Pin<Box<dyn Future<Output = Result<Val, String>> + Send + 'a>> {
    Box::pin(async move {
        if depth > DEFAULT_MAX_EVAL_DEPTH {
            return Err("scm recursion depth limit exceeded".into());
        }
        let mut owned_expr = expr.clone();
        let mut owned_env: Option<HashMap<String, Val>> = None;

        loop {
            budget.tick()?;
            let cur_env: &mut HashMap<String, Val> = match owned_env.as_mut() {
                Some(e) => e,
                None => env,
            };

            match owned_expr {
                Sexp::Str(s) => return Ok(Val::Str(s)),
                Sexp::Atom(a) => {
                    return if a == "true" || a == "#t" {
                        Ok(Val::Bool(true))
                    } else if a == "false" || a == "#f" {
                        Ok(Val::Bool(false))
                    } else if a == "null" || a == "nil" {
                        Ok(Val::Null)
                    } else if let Ok(n) = a.parse::<f64>() {
                        Ok(Val::Num(n))
                    } else {
                        Ok(cur_env.get(&a).cloned().unwrap_or(Val::Str(a)))
                    };
                }
                Sexp::List(items) => {
                    if items.is_empty() {
                        return Ok(Val::List(vec![]));
                    }
                    let Sexp::Atom(ref head) = items[0] else {
                        let callable = eval_expr(&items[0], cur_env, ctx, budget, depth + 1).await?;
                        let mut args = Vec::with_capacity(items.len() - 1);
                        for sub in &items[1..] {
                            args.push(eval_expr(sub, cur_env, ctx, budget, depth + 1).await?);
                        }
                        if let Val::Lambda {
                            name,
                            params,
                            mut body,
                            env: mut clos_env,
                        } = callable
                        {
                            if body.is_empty() {
                                return Ok(Val::Null);
                            }
                            if let Some(ref fn_name) = name {
                                clos_env.insert(
                                    fn_name.clone(),
                                    Val::Lambda {
                                        name: name.clone(),
                                        params: params.clone(),
                                        body: body.clone(),
                                        env: clos_env.clone(),
                                    },
                                );
                            }
                            for (i, p) in params.iter().enumerate() {
                                clos_env.insert(p.clone(), args.get(i).cloned().unwrap_or(Val::Null));
                            }
                            let last = body.pop().unwrap();
                            for e in &body {
                                let _ = eval_expr(e, &mut clos_env, ctx, budget, depth + 1).await?;
                            }
                            owned_expr = last;
                            owned_env = Some(clos_env);
                            continue;
                        }
                        return apply_callable(callable, args, ctx, budget, depth + 1).await;
                    };
                    match head.as_str() {
                        "do" | "begin" => {
                            if items.len() == 1 {
                                return Ok(Val::Null);
                            }
                            for sub in &items[1..items.len() - 1] {
                                let _ = eval_expr(sub, cur_env, ctx, budget, depth + 1).await?;
                            }
                            owned_expr = items.into_iter().last().unwrap();
                            continue;
                        }
                        "lambda" | "fn" => {
                            if items.len() < 3 {
                                return Err("lambda requires (params...) and body".into());
                            }
                            let Sexp::List(param_list) = &items[1] else {
                                return Err("lambda params must be a list".into());
                            };
                            let mut params = Vec::new();
                            for p in param_list {
                                let Sexp::Atom(name) = p else {
                                    return Err("lambda param must be symbol".into());
                                };
                                params.push(name.clone());
                            }
                            return Ok(Val::Lambda {
                                name: None,
                                params,
                                body: items[2..].to_vec(),
                                env: cur_env.clone(),
                            });
                        }
                        "defmacro" => {
                            if items.len() < 3 {
                                return Err("defmacro requires (name params...) and body".into());
                            }
                            let Sexp::List(sig) = &items[1] else {
                                return Err("defmacro signature must be a list".into());
                            };
                            let Some(Sexp::Atom(mac_name)) = sig.first() else {
                                return Err("defmacro name must be symbol".into());
                            };
                            let mut params = Vec::new();
                            for p in &sig[1..] {
                                let Sexp::Atom(pname) = p else {
                                    return Err("defmacro param must be symbol".into());
                                };
                                params.push(pname.clone());
                            }
                            let mac = Val::Macro {
                                name: mac_name.clone(),
                                params,
                                body: items[2..].to_vec(),
                                env: cur_env.clone(),
                            };
                            cur_env.insert(mac_name.clone(), mac.clone());
                            return Ok(mac);
                        }
                        "quasiquote" => {
                            let target = items.get(1).ok_or_else(|| "quasiquote requires arg".to_string())?;
                            return eval_quasiquote(target, cur_env, ctx, budget, depth + 1).await;
                        }
                        "try" => {
                            if items.len() < 2 {
                                return Err("try requires body".into());
                            }
                            let mut catch_clause: Option<(String, Vec<Sexp>)> = None;
                            let mut try_end = items.len();
                            if let Some(Sexp::List(last)) = items.last() {
                                if matches!(last.first(), Some(Sexp::Atom(a)) if a == "catch")
                                    && last.len() >= 3
                                {
                                    if let Sexp::Atom(err_var) = &last[1] {
                                        catch_clause = Some((err_var.clone(), last[2..].to_vec()));
                                        try_end -= 1;
                                    }
                                }
                            }
                            let mut try_res: Result<Val, String> = Ok(Val::Null);
                            for sub in &items[1..try_end] {
                                match eval_expr(sub, cur_env, ctx, budget, depth + 1).await {
                                    Ok(v) => try_res = Ok(v),
                                    Err(e) => {
                                        try_res = Err(e);
                                        break;
                                    }
                                }
                            }
                            return match try_res {
                                Ok(v) => Ok(v),
                                Err(err_msg) => {
                                    if let Some((err_var, handler)) = catch_clause {
                                        let mut child = cur_env.clone();
                                        child.insert(err_var, Val::Str(err_msg));
                                        let mut last = Val::Null;
                                        for h in &handler {
                                            last = eval_expr(h, &mut child, ctx, budget, depth + 1)
                                                .await?;
                                        }
                                        Ok(last)
                                    } else {
                                        Err(err_msg)
                                    }
                                }
                            };
                        }
                        "import" => {
                            let Some(arg) = items.get(1) else {
                                return Err("import requires filename".into());
                            };
                            let fname = eval_expr(arg, cur_env, ctx, budget, depth + 1)
                                .await?
                                .as_str();
                            if fname.is_empty() || fname.contains("..") || Path::new(&fname).is_absolute() {
                                return Err(format!("invalid import path: {fname}"));
                            }
                            let base_canon = std::fs::canonicalize(&ctx.data_dir)
                                .map_err(|e| format!("import base dir: {e}"))?;
                            let full = ctx.data_dir.join(&fname);
                            let full_canon = std::fs::canonicalize(&full)
                                .map_err(|e| format!("import {fname}: {e}"))?;
                            if !full_canon.starts_with(&base_canon) {
                                return Err(format!("import path escapes data dir: {fname}"));
                            }
                            let raw = tokio::fs::read_to_string(&full_canon)
                                .await
                                .map_err(|e| format!("import {fname}: {e}"))?;
                            let mod_exprs = parse_sexp(&raw)?;
                            let mut last = Val::Null;
                            for me in &mod_exprs {
                                last = eval_expr(me, cur_env, ctx, budget, depth + 1).await?;
                            }
                            return Ok(last);
                        }
                        "define" => {
                            if items.len() < 3 {
                                return Err("define requires name and value".into());
                            }
                            match &items[1] {
                                Sexp::Atom(var) => {
                                    let val = eval_expr(&items[2], cur_env, ctx, budget, depth + 1)
                                        .await?;
                                    cur_env.insert(var.clone(), val.clone());
                                    return Ok(val);
                                }
                                Sexp::List(sig) if !sig.is_empty() => {
                                    let Sexp::Atom(fn_name) = &sig[0] else {
                                        return Err("define function name must be symbol".into());
                                    };
                                    let mut params = Vec::new();
                                    for p in &sig[1..] {
                                        let Sexp::Atom(pname) = p else {
                                            return Err("define param must be symbol".into());
                                        };
                                        params.push(pname.clone());
                                    }
                                    let lam = Val::Lambda {
                                        name: Some(fn_name.clone()),
                                        params,
                                        body: items[2..].to_vec(),
                                        env: cur_env.clone(),
                                    };
                                    cur_env.insert(fn_name.clone(), lam.clone());
                                    return Ok(lam);
                                }
                                _ => return Err("invalid define target".into()),
                            }
                        }
                        "if" => {
                            if items.len() < 3 {
                                return Err("if requires condition and then-branch".into());
                            }
                            let cond =
                                eval_expr(&items[1], cur_env, ctx, budget, depth + 1).await?;
                            if cond.is_truthy() {
                                owned_expr = items[2].clone();
                                continue;
                            } else if items.len() >= 4 {
                                owned_expr = items[3].clone();
                                continue;
                            } else {
                                return Ok(Val::Null);
                            }
                        }
                        "cond" => {
                            let mut next_expr: Option<Sexp> = None;
                            for clause in &items[1..] {
                                let Sexp::List(pair) = clause else {
                                    return Err("cond clause must be a list".into());
                                };
                                if pair.is_empty() {
                                    continue;
                                }
                                let is_else = matches!(&pair[0], Sexp::Atom(a) if a == "else");
                                let matched = if is_else {
                                    true
                                } else {
                                    eval_expr(&pair[0], cur_env, ctx, budget, depth + 1)
                                        .await?
                                        .is_truthy()
                                };
                                if matched {
                                    if pair.len() <= 1 {
                                        return Ok(Val::Bool(true));
                                    }
                                    for sub in &pair[1..pair.len() - 1] {
                                        let _ = eval_expr(sub, cur_env, ctx, budget, depth + 1)
                                            .await?;
                                    }
                                    next_expr = Some(pair.last().unwrap().clone());
                                    break;
                                }
                            }
                            if let Some(ne) = next_expr {
                                owned_expr = ne;
                                continue;
                            }
                            return Ok(Val::Null);
                        }
                        "and" => {
                            if items.len() == 1 {
                                return Ok(Val::Bool(true));
                            }
                            for sub in &items[1..items.len() - 1] {
                                let v = eval_expr(sub, cur_env, ctx, budget, depth + 1).await?;
                                if !v.is_truthy() {
                                    return Ok(Val::Bool(false));
                                }
                            }
                            owned_expr = items.into_iter().last().unwrap();
                            continue;
                        }
                        "or" => {
                            if items.len() == 1 {
                                return Ok(Val::Bool(false));
                            }
                            for sub in &items[1..items.len() - 1] {
                                let v = eval_expr(sub, cur_env, ctx, budget, depth + 1).await?;
                                if v.is_truthy() {
                                    return Ok(v);
                                }
                            }
                            owned_expr = items.into_iter().last().unwrap();
                            continue;
                        }
                        "when" => {
                            if items.len() < 3 {
                                return Err("when requires condition and body".into());
                            }
                            let cond =
                                eval_expr(&items[1], cur_env, ctx, budget, depth + 1).await?;
                            if cond.is_truthy() {
                                for sub in &items[2..items.len() - 1] {
                                    let _ =
                                        eval_expr(sub, cur_env, ctx, budget, depth + 1).await?;
                                }
                                owned_expr = items.into_iter().last().unwrap();
                                continue;
                            } else {
                                return Ok(Val::Null);
                            }
                        }
                        "let" => {
                            if items.len() < 3 {
                                return Err("let requires bindings and body".into());
                            }
                            let Sexp::List(bindings) = &items[1] else {
                                return Err("let bindings must be a list".into());
                            };
                            let mut child = cur_env.clone();
                            for b in bindings {
                                let Sexp::List(pair) = b else {
                                    return Err("let binding must be (var val)".into());
                                };
                                if pair.len() != 2 {
                                    return Err("let binding must have 2 elements".into());
                                }
                                let Sexp::Atom(var) = &pair[0] else {
                                    return Err("let var must be symbol".into());
                                };
                                let val = eval_expr(&pair[1], &mut child, ctx, budget, depth + 1)
                                    .await?;
                                child.insert(var.clone(), val);
                            }
                            for sub in &items[2..items.len() - 1] {
                                let _ =
                                    eval_expr(sub, &mut child, ctx, budget, depth + 1).await?;
                            }
                            owned_expr = items.into_iter().last().unwrap();
                            owned_env = Some(child);
                            continue;
                        }
                        "quote" => return Ok(items.get(1).map(sexp_to_val).unwrap_or(Val::Null)),
                        "map" => {
                            if items.len() < 3 {
                                return Err("map requires fn and list".into());
                            }
                            let func =
                                eval_expr(&items[1], cur_env, ctx, budget, depth + 1).await?;
                            let list =
                                eval_expr(&items[2], cur_env, ctx, budget, depth + 1).await?;
                            let Val::List(arr) = list else {
                                return Err("map second argument must be a list".into());
                            };
                            let mut out = Vec::with_capacity(arr.len());
                            for item in arr {
                                out.push(
                                    apply_callable(func.clone(), vec![item], ctx, budget, depth + 1)
                                        .await?,
                                );
                            }
                            return Ok(Val::List(out));
                        }
                        "filter" => {
                            if items.len() < 3 {
                                return Err("filter requires fn and list".into());
                            }
                            let func =
                                eval_expr(&items[1], cur_env, ctx, budget, depth + 1).await?;
                            let list =
                                eval_expr(&items[2], cur_env, ctx, budget, depth + 1).await?;
                            let Val::List(arr) = list else {
                                return Err("filter second argument must be a list".into());
                            };
                            let mut out = Vec::new();
                            for item in arr {
                                let keep = apply_callable(
                                    func.clone(),
                                    vec![item.clone()],
                                    ctx,
                                    budget,
                                    depth + 1,
                                )
                                .await?;
                                if keep.is_truthy() {
                                    out.push(item);
                                }
                            }
                            return Ok(Val::List(out));
                        }
                        _ => {
                            if let Some(Val::Macro {
                                params,
                                body,
                                env: mut mac_env,
                                ..
                            }) = cur_env.get(head).cloned()
                            {
                                for (i, p) in params.iter().enumerate() {
                                    let raw_arg = items.get(i + 1).map(sexp_to_val).unwrap_or(Val::Null);
                                    mac_env.insert(p.clone(), raw_arg);
                                }
                                let mut expanded = Val::Null;
                                for me in &body {
                                    expanded =
                                        eval_expr(me, &mut mac_env, ctx, budget, depth + 1).await?;
                                }
                                owned_expr = val_to_sexp(&expanded);
                                continue;
                            }

                            let mut args = Vec::with_capacity(items.len() - 1);
                            for sub in &items[1..] {
                                args.push(
                                    eval_expr(sub, cur_env, ctx, budget, depth + 1).await?,
                                );
                            }
                            if let Some(callable) = cur_env.get(head).cloned() {
                                if let Val::Lambda {
                                    name,
                                    params,
                                    mut body,
                                    env: mut clos_env,
                                } = callable
                                {
                                    if body.is_empty() {
                                        return Ok(Val::Null);
                                    }
                                    if let Some(ref fn_name) = name {
                                        clos_env.insert(
                                            fn_name.clone(),
                                            Val::Lambda {
                                                name: name.clone(),
                                                params: params.clone(),
                                                body: body.clone(),
                                                env: clos_env.clone(),
                                            },
                                        );
                                    }
                                    for (i, p) in params.iter().enumerate() {
                                        clos_env.insert(p.clone(), args.get(i).cloned().unwrap_or(Val::Null));
                                    }
                                    let last = body.pop().unwrap();
                                    for e in &body {
                                        let _ =
                                            eval_expr(e, &mut clos_env, ctx, budget, depth + 1)
                                                .await?;
                                    }
                                    owned_expr = last;
                                    owned_env = Some(clos_env);
                                    continue;
                                }
                                return apply_callable(callable, args, ctx, budget, depth + 1)
                                    .await;
                            } else {
                                return eval_builtin(head, &args, ctx).await;
                            }
                        }
                    }
                }
            }
        }
    })
}

fn eval_quasiquote<'a>(
    expr: &'a Sexp,
    env: &'a mut HashMap<String, Val>,
    ctx: &'a ScmRuntimeCtx,
    budget: &'a mut EvalBudget,
    depth: usize,
) -> Pin<Box<dyn Future<Output = Result<Val, String>> + Send + 'a>> {
    Box::pin(async move {
        if depth > DEFAULT_MAX_EVAL_DEPTH {
            return Err("scm recursion depth limit exceeded".into());
        }
        budget.tick()?;
        match expr {
            Sexp::Atom(a) => {
                if let Ok(n) = a.parse::<f64>() {
                    Ok(Val::Num(n))
                } else {
                    Ok(Val::Str(a.clone()))
                }
            }
            Sexp::Str(s) => Ok(Val::Str(s.clone())),
            Sexp::List(items) => {
                if let [Sexp::Atom(head), inner] = items.as_slice() {
                    if head == "unquote" {
                        return eval_expr(inner, env, ctx, budget, depth + 1).await;
                    }
                }
                let mut out = Vec::new();
                for item in items {
                    if let Sexp::List(sub) = item {
                        if let [Sexp::Atom(head), inner] = sub.as_slice() {
                            if head == "unquote-splicing" {
                                let spliced =
                                    eval_expr(inner, env, ctx, budget, depth + 1).await?;
                                match spliced {
                                    Val::List(l) => out.extend(l),
                                    other => out.push(other),
                                }
                                continue;
                            }
                        }
                    }
                    out.push(eval_quasiquote(item, env, ctx, budget, depth + 1).await?);
                }
                Ok(Val::List(out))
            }
        }
    })
}

fn val_to_sexp(v: &Val) -> Sexp {
    match v {
        Val::Null => Sexp::Atom("null".into()),
        Val::Bool(true) => Sexp::Atom("true".into()),
        Val::Bool(false) => Sexp::Atom("false".into()),
        Val::Num(n) => {
            if n.fract() == 0.0 {
                Sexp::Atom(format!("{}", *n as i64))
            } else {
                Sexp::Atom(n.to_string())
            }
        }
        Val::Str(s) => {
            if s.is_empty()
                || s.chars().any(|c| c.is_whitespace() || "()\";'`,\\".contains(c))
            {
                Sexp::Str(s.clone())
            } else {
                Sexp::Atom(s.clone())
            }
        }
        Val::List(l) => Sexp::List(l.iter().map(val_to_sexp).collect()),
        Val::Dict(_) | Val::Lambda { .. } | Val::Macro { .. } => Sexp::Str(v.as_str()),
    }
}

fn apply_callable<'a>(
    callable: Val,
    args: Vec<Val>,
    ctx: &'a ScmRuntimeCtx,
    budget: &'a mut EvalBudget,
    depth: usize,
) -> Pin<Box<dyn Future<Output = Result<Val, String>> + Send + 'a>> {
    Box::pin(async move {
        if depth > DEFAULT_MAX_EVAL_DEPTH {
            return Err("scm recursion depth limit exceeded".into());
        }
        budget.tick()?;
        match callable {
            Val::Lambda {
                name,
                params,
                body,
                mut env,
            } => {
                if let Some(ref fn_name) = name {
                    env.insert(
                        fn_name.clone(),
                        Val::Lambda {
                            name: name.clone(),
                            params: params.clone(),
                            body: body.clone(),
                            env: env.clone(),
                        },
                    );
                }
                for (i, p) in params.iter().enumerate() {
                    env.insert(p.clone(), args.get(i).cloned().unwrap_or(Val::Null));
                }
                let mut last = Val::Null;
                for expr in &body {
                    last = eval_expr(expr, &mut env, ctx, budget, depth + 1).await?;
                }
                Ok(last)
            }
            Val::Str(builtin_name) => eval_builtin(&builtin_name, &args, ctx).await,
            _ => Err("value is not callable".into()),
        }
    })
}

fn sexp_to_val(s: &Sexp) -> Val {
    match s {
        Sexp::Atom(a) | Sexp::Str(a) => Val::Str(a.clone()),
        Sexp::List(l) => Val::List(l.iter().map(sexp_to_val).collect()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mayphus_scm_rules_memory_and_tools() {
        let scm = r#"
        (prompt voice "Speak like J.A.R.V.I.S.")
        (rule quiet-default-ui "Keep default screens calm")
        (memory (fact "Mi 8 uses breath LED") (pref speed 0.8))
        (tool greet "Say hello" (params (name "Person"))
          (do (cat "Hello, " name "!")))
        "#;
        let exprs = parse_sexp(scm).expect("valid scm");
        let mut prog = ScmProgram::default();
        let mut rules = BTreeMap::new();
        for e in &exprs {
            collect_program(e, &mut rules, &mut prog);
        }
        prog.rules = rules.into_values().collect();
        assert_eq!(prog.rules.len(), 1);
        assert_eq!(prog.prompts.get("voice").map(String::as_str), Some("Speak like J.A.R.V.I.S."));
        assert_eq!(prog.memories.len(), 2);
        assert_eq!(prog.tools.len(), 1);
        assert_eq!(prog.tools[0].name, "greet");
    }

    #[tokio::test]
    async fn evaluates_real_lisp_closures_recursion_map_filter_json() {
        let dir = std::env::temp_dir().join(format!("mayphus-scm-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = std::sync::Arc::new(NodeStore::open(&dir).expect("store"));
        let ctx = ScmRuntimeCtx {
            data_dir: dir.clone(),
            node_id: "test".into(),
            gemini_api_key: String::new(),
            gemini_memory_model: String::new(),
            deepinfra_api_key: String::new(),
            deepinfra_base_url: String::new(),
            deepinfra_model: String::new(),
            ha_url: String::new(),
            ha_token: String::new(),
            tv_url: String::new(),
            admin_token: String::new(),
            allow_shell: false,
            http: reqwest::Client::new(),
            store,
            peer_caller: None,
            gate_checker: None,
            memory_notifier: None,
        };
        let code = r#"
        (define (fact n) (if (<= n 1) 1 (* n (fact (- n 1)))))
        (define nums (filter (lambda (x) (> x 2)) (map (lambda (x) (* x 2)) (list 1 2 3))))
        (define j (json-get "{\"a\":[{\"v\":\"ok\"}]}" "a" 0 "v"))
        (cat (fact 5) ":" (len nums) ":" j)
        "#;
        let res = eval_scm_string(code, &ctx).await.expect("eval lisp");
        assert_eq!(res, json!("120:2:ok"));

        // Verify hooks, schedules, and search-memory
        ctx.store.append_message("general", "user", "coffee time").expect("msg");
        let found = eval_scm_string(r#"(len (search-memory "coffee"))"#, &ctx)
            .await
            .expect("search");
        assert_eq!(found, json!(1.0));

        let hook_scm = r#"
        (on "bus:door" (remember (cat "door:" (json-get event "state"))))
        (every "5m" (remember "tick"))
        "#;
        save_mayphus_scm(&dir, hook_scm).expect("save");
        let prog = load_program(&dir);
        assert!(prog.hooks.iter().any(|h| h.event == "bus:door"));
        assert_eq!(prog.schedules.len(), 1);
        assert_eq!(prog.schedules[0].interval_secs, 300);

        // Verify defmacro + quasiquote, TCO, dict, try/catch, and import
        std::fs::write(dir.join("helper.scm"), r#"(define (double x) (* x 2))"#).expect("helper");
        let full_lisp = r#"
        (import "helper.scm")
        (defmacro (unless cond body) `(if (not ,cond) ,body null))
        (define (sum-to n acc) (if (<= n 0) acc (sum-to (- n 1) (+ acc n))))
        (define d (assoc (dict "a" 1) "b" (double 5)))
        (define err-val (try (/ 1 0) (catch e (cat "caught:" e))))
        (cat (unless false (sum-to 2000 0)) ":" (get d "b") ":" err-val)
        "#;
        let out = eval_scm_string(full_lisp, &ctx).await.expect("full lisp");
        assert_eq!(out, json!("2001000:10:caught:division by zero"));

        // Verify remember writes to SQLite and leaves mayphus.scm untouched
        let rev_before = CompiledBrain::load(&dir).rev;
        let remembered = eval_scm_string(r#"(remember "likes green tea")"#, &ctx)
            .await
            .expect("remember");
        assert_eq!(remembered, json!(true));
        let rev_after = CompiledBrain::load(&dir).rev;
        assert_eq!(rev_before, rev_after);
        assert_eq!(
            ctx.store.list_memories(10).expect("memories"),
            vec!["likes green tea".to_string()]
        );

        // Verify search-memory finds facts written via remember
        let mem_found = eval_scm_string(r#"(len (search-memory "green tea"))"#, &ctx)
            .await
            .expect("search-memory");
        assert_eq!(mem_found, json!(1.0));

        // Verify step limit stops runaway loops
        let loop_res = eval_scm_string(r#"(define (loop) (loop)) (loop)"#, &ctx).await;
        assert!(loop_res.is_err());

        // Verify broken custom mayphus.scm falls back to built-in tools
        std::fs::write(dir.join("mayphus.scm"), "(rule broken").expect("write broken");
        let fallback_brain = CompiledBrain::load(&dir);
        assert!(fallback_brain.program.tools.iter().any(|t| t.name == "weather"));
        assert!(fallback_brain.program.tools.iter().any(|t| t.name == "memory_search"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn blueprint_life_and_default_tools_parse_cleanly() {
        parse_sexp(DEFAULT_MAYPHUS_SCM).expect("life.scm must parse");
        let prog = parse_program(&format!("{DEFAULT_MAYPHUS_SCM}\n\n{DEFAULT_TOOLS_SCM}"));
        assert!(prog.tools.iter().any(|t| t.name == "memory_write"));
        assert!(prog.tools.iter().any(|t| t.name == "memory_search"));
        assert!(prog.tools.iter().any(|t| t.name == "ha_states"));
        assert!(prog.tools.iter().any(|t| t.name == "ha_service"));
        assert!(prog.tools.iter().any(|t| t.name == "weather"));
        assert!(!prog.tools.iter().any(|t| t.name == "tv_speak"));
        assert!(!prog.tools.iter().any(|t| t.name == "tv_calm"));
    }

    #[test]
    fn formats_local_time_and_builds_contextual_voice_instructions() {
        // 2026-12-20 13:00:00 UTC == Sun 2026-12-20 21:00 (UTC+8)
        assert_eq!(format_local_time(1_797_771_600, 28_800), "Sun 2026-12-20 21:00 (UTC+8)");

        let prog = parse_program(DEFAULT_MAYPHUS_SCM);
        let mems = vec!["User prefers concise answers.".to_string()];
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let recent = vec![crate::store::ThreadMessage {
            id: 1,
            thread_id: "general".into(),
            role: "user".into(),
            text: "Turn off the desk lamp.".into(),
            created_at_ms: now_ms - 120_000,
        }];
        let out = build_voice_instructions_with_context(
            &prog,
            &mems,
            &recent,
            "",
            "echo-dot",
            "Sun 2026-12-20 21:00 (UTC+8)",
        );
        assert!(out.contains("Device: echo-dot"));
        assert!(out.contains("Local time: Sun 2026-12-20 21:00 (UTC+8)"));
        assert!(out.contains("User prefers concise answers."));
        assert!(out.contains("Recent conversation (last few hours):"));
        assert!(out.contains("Turn off the desk lamp."));
        // Living principles from core/life.scm must flow into the voice system prompt.
        assert!(out.contains("Living principles:"));
        assert!(out.contains("quiet-default-ui"));
        assert!(out.contains("edge-autonomy"));
    }

    #[test]
    fn parses_life_scm_principles_quiet_hours_and_gates() {
        let prog = parse_program(DEFAULT_MAYPHUS_SCM);
        assert_eq!(prog.rules.len(), 8);
        assert!(prog.rules.iter().any(|r| r.id == "simplicity-budget"));
        assert_eq!(prog.quiet_hours, Some((23 * 60, 6 * 60)));
        assert_eq!(prog.gates.len(), 2);
        assert_eq!(prog.gates[0].id, "mute-speaker-on-call");
        assert_eq!(prog.gates[1].id, "quiet-night-speaker");
        assert!(prog.hooks.iter().any(|h| h.event == "bus:phone_call"));

        // Quiet hours wrap-around (23:00 -> 06:00).
        assert!(is_in_quiet_hours(23 * 60 + 30, prog.quiet_hours));
        assert!(is_in_quiet_hours(2 * 60, prog.quiet_hours));
        assert!(!is_in_quiet_hours(14 * 60, prog.quiet_hours));

        // Normal speech blocked during quiet hours, allowed during daytime.
        let night_normal = check_output_gate(&prog, "speaker", "normal", 23 * 60 + 30, false);
        assert!(!night_normal.allowed);
        assert_eq!(night_normal.reason.as_deref(), Some("quiet_hours"));
        assert_eq!(night_normal.redirect.as_deref(), Some("ui_mosaic"));

        let day_normal = check_output_gate(&prog, "speaker", "normal", 14 * 60, false);
        assert!(day_normal.allowed);

        // Urgent speech allowed during quiet hours when not on a call.
        let night_urgent = check_output_gate(&prog, "speaker", "urgent", 2 * 60, false);
        assert!(night_urgent.allowed);

        // Active phone call blocks even urgent speech and redirects to ui_mosaic.
        let on_call_urgent = check_output_gate(&prog, "speaker", "urgent", 14 * 60, true);
        assert!(!on_call_urgent.allowed);
        assert_eq!(on_call_urgent.reason.as_deref(), Some("phone_call_active"));
        assert_eq!(on_call_urgent.redirect.as_deref(), Some("ui_mosaic"));
    }

    #[test]
    fn merges_scm_evolution_without_clobbering_existing_rules() {
        let existing = r#"(fact city "Hangzhou")

(rule morning-lights
  (at sunrise)
  (do (ha-call "light" "turn_off" "light.desk")))
"#;
        let proposal = r#"(fact owner "Mayphus")
(rule evening-dim
  (at "19:00")
  (do (ha-call "light" "turn_on" "light.living")))
(rule morning-lights
  (at "07:00")
  (do (ha-call "light" "turn_off" "light.desk")))
"#;
        let merged = merge_scm_evolution(existing, proposal).expect("valid merge");
        assert!(merged.contains("(fact city \"Hangzhou\")"));
        assert!(merged.contains("(fact owner \"Mayphus\")"));
        assert!(merged.contains("(rule evening-dim"));
        assert_eq!(merged.matches("(rule morning-lights").count(), 1);
        assert!(merged.contains("(at \"07:00\")"));
        assert!(!merged.contains("(at sunrise)"));

        // Invalid syntax or disallowed forms must be rejected without mutating existing content.
        assert!(merge_scm_evolution(existing, "(rule broken").is_err());
        assert!(merge_scm_evolution(existing, "(sh \"rm -rf /\")").is_err());
        assert!(merge_scm_evolution(existing, "plain text").is_err());
    }

    #[test]
    fn expands_and_matches_exact_local_reflexes() {
        let prog = parse_program(DEFAULT_MAYPHUS_SCM);
        assert!(prog.reflexes.len() >= 5);
        assert_eq!(
            expand_reflex_pattern("pause [the] tv"),
            vec!["pause the tv".to_string(), "pause tv".to_string()]
        );
        assert_eq!(
            match_reflex(&prog, "Pause the TV!").map(|r| r.id.as_str()),
            Some("tv-pause")
        );
        assert_eq!(
            match_reflex(&prog, "pause tv").map(|r| r.id.as_str()),
            Some("tv-pause")
        );
        assert_eq!(
            match_reflex(&prog, "暂停电视").map(|r| r.id.as_str()),
            Some("tv-pause")
        );
        assert_eq!(
            match_reflex(&prog, "resume the tv").map(|r| r.id.as_str()),
            Some("tv-resume")
        );
        assert_eq!(
            match_reflex(&prog, "继续播放").map(|r| r.id.as_str()),
            Some("tv-resume")
        );
        assert!(match_reflex(&prog, "please do not pause the tv right now").is_none());
    }

    #[test]
    fn parses_rsi_policy_and_enforces_immutable_auto_apply_floor() {
        let prog = parse_program(DEFAULT_MAYPHUS_SCM);
        assert_eq!(prog.rsi.window_start_hour, 2);
        assert_eq!(prog.rsi.window_end_hour, 5);
        assert_eq!(prog.rsi.min_episodes, 5);
        assert_eq!(prog.rsi.max_proposals_per_day, 2);
        assert!(prog.prompts.contains_key("evolve"));
        assert!(prog.rsi.auto_apply_heads.contains(&"prompt".to_string()));
        assert!(prog.rsi.auto_apply_heads.contains(&"reflex".to_string()));

        // Attempting to promote `gate`, `rule`, or `tool` into auto-apply must be stripped.
        let malicious = parse_program(
            "(rsi (auto-apply prompt gate rule tool rsi define reflex))",
        );
        assert_eq!(malicious.rsi.auto_apply_heads, vec!["prompt", "reflex"]);
    }

    #[test]
    fn merges_scm_three_way_preserving_offline_edits_and_deletions() {
        let base = "(fact city \"Hangzhou\")\n(rule morning (at \"07:00\") (do (ha-call \"light\" \"turn_on\" \"light.a\")))\n";
        let remote_deleted = "(fact city \"Hangzhou\")\n";
        // Local untouched -> remote deletion propagates without zombie resurrection.
        assert_eq!(
            merge_scm_three_way(Some(base), base, remote_deleted).unwrap(),
            ScmMergeOutcome::UseRemote(remote_deleted.into())
        );

        // Remote untouched -> local offline edit is kept and pushed.
        let local_added = format!("{base}(rule night (at \"22:00\") (do (ha-call \"light\" \"turn_off\" \"light.a\")))\n");
        assert_eq!(
            merge_scm_three_way(Some(base), &local_added, base).unwrap(),
            ScmMergeOutcome::KeepLocalAndPush(local_added.clone())
        );

        // Concurrent offline additions -> merged cleanly with both rules valid.
        let remote_added = format!("{base}(rule evening (at \"19:00\") (do (ha-call \"light\" \"turn_on\" \"light.b\")))\n");
        match merge_scm_three_way(Some(base), &local_added, &remote_added).unwrap() {
            ScmMergeOutcome::MergedAndPush(merged) => {
                assert!(merged.contains("(rule night"));
                assert!(merged.contains("(rule evening"));
                assert!(merged.contains("(rule morning"));
                parse_sexp(&merged).expect("merged scheme valid");
            }
            other => panic!("expected MergedAndPush, got {other:?}"),
        }

        // Same-key conflict -> remote wins deterministically.
        let local_conflict = "(fact city \"Shanghai\")\n";
        let remote_conflict = "(fact city \"Beijing\")\n";
        match merge_scm_three_way(Some(base), local_conflict, remote_conflict).unwrap() {
            ScmMergeOutcome::MergedAndPush(merged) => {
                assert!(merged.contains("\"Beijing\""));
                assert!(!merged.contains("\"Shanghai\""));
            }
            other => panic!("expected MergedAndPush, got {other:?}"),
        }
    }

    #[test]
    fn build_profile_policy_parsing_and_tool_filtering() {
        assert!(!BUILD_PROFILE.trim().is_empty());

        let allow_prog = parse_program(
            r#"
            (tools-allow weather tv_play end_session)
            (tools-deny tv_play)
            (self-evolve false)
            "#,
        );
        assert!(allow_prog.tool_allowed("weather"));
        assert!(allow_prog.tool_allowed("end_session"));
        assert!(!allow_prog.tool_allowed("tv_play"));
        assert!(!allow_prog.tool_allowed("scm_save"));
        assert!(!allow_prog.effective_self_evolve(true));

        let deny_prog = parse_program("(tools-deny scm_save scm_eval)");
        assert!(deny_prog.tool_allowed("weather"));
        assert!(!deny_prog.tool_allowed("scm_save"));
        assert!(deny_prog.effective_self_evolve(true));
        assert!(!deny_prog.effective_self_evolve(false));
    }

    #[test]
    fn all_repo_profiles_parse_keep_safety_gates_and_reference_known_tools() {
        let known_tools = [
            "memory_write",
            "memory_search",
            "memory_forget",
            "ha_states",
            "ha_service",
            "weather",
            "scm_read",
            "scm_save",
            "scm_eval",
            "peer_list",
            "rule_list",
            "rule_add",
            "rule_remove",
            "web_search",
            "web_fetch",
            "timer_set",
            "timer_list",
            "timer_cancel",
            "timer_snooze",
            "voice_mode",
            "camera_look",
            "end_session",
            "job_enqueue",
            "job_list",
            "decision_resolve",
            "copilot_trip",
            "get_location",
            "copilot_status",
            "copilot_stop",
            "shell_exec",
            "file_read",
            "file_write",
            "tv_speak",
            "tv_calm",
            "tv_play",
            "tv_library",
            "tv_next",
            "tv_stop",
            "tv_play_pause",
            "tv_pause",
            "tv_resume",
            "tv_mute",
            "tv_volume_up",
            "tv_volume_down",
            "tv_status",
            "tv_show_card",
            "tv_clear_card",
            "echo_led",
            "echo_tone",
            "browser_open",
            "browser_snapshot",
            "browser_act",
            "browser_close",
        ];

        let profiles_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("profiles");
        let mut count = 0usize;
        for entry in std::fs::read_dir(&profiles_dir).expect("read profiles dir") {
            let path = entry.expect("dir entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some("scm") {
                continue;
            }
            count += 1;
            let profile_src = std::fs::read_to_string(&path).expect("read profile file");
            parse_sexp(&profile_src)
                .unwrap_or_else(|e| panic!("profile {} failed to parse: {e}", path.display()));
            let combined = format!("{DEFAULT_MAYPHUS_SCM}\n\n{DEFAULT_TOOLS_SCM}\n\n{profile_src}");
            let prog = parse_program(&combined);

            let on_call_urgent = check_output_gate(&prog, "speaker", "urgent", 14 * 60, true);
            assert!(
                !on_call_urgent.allowed && on_call_urgent.reason.as_deref() == Some("phone_call_active"),
                "profile {} broke phone_call_active gate: {on_call_urgent:?}",
                path.display()
            );
            let night_normal = check_output_gate(&prog, "speaker", "normal", 23 * 60 + 30, false);
            assert!(
                !night_normal.allowed && night_normal.reason.as_deref() == Some("quiet_hours"),
                "profile {} broke quiet_hours gate: {night_normal:?}",
                path.display()
            );
            let night_urgent = check_output_gate(&prog, "speaker", "urgent", 2 * 60, false);
            assert!(
                night_urgent.allowed,
                "profile {} blocked urgent night output: {night_urgent:?}",
                path.display()
            );

            if let Some(allow) = &prog.tools_allow {
                for tool in allow {
                    assert!(
                        known_tools.contains(&tool.as_str()),
                        "profile {} references unknown tool in tools-allow: {tool}",
                        path.display()
                    );
                }
            }
            for tool in &prog.tools_deny {
                assert!(
                    known_tools.contains(&tool.as_str()),
                    "profile {} references unknown tool in tools-deny: {tool}",
                    path.display()
                );
            }
        }
        assert!(count > 0, "expected at least one profile in profiles/");
    }
}
