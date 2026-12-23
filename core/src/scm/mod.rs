#[cfg(feature = "server")]
mod builtins;
#[cfg(feature = "server")]
mod eval;
#[cfg(feature = "server")]
mod merge;
mod parse;
mod policy;
mod prompt;

#[cfg(feature = "server")]
pub use builtins::KNOWN_SCM_BUILTINS;
#[cfg(feature = "server")]
pub use eval::{
    eval_scm_block, eval_scm_block_with_prog, eval_scm_string, eval_scm_string_with_prog,
    eval_scm_tool, eval_scm_tool_with_prog, GateChecker, MemorySyncNotifier, PeerToolCaller,
    ScmRuntimeCtx, Val, KNOWN_SCM_SPECIAL_FORMS,
};
#[cfg(feature = "server")]
pub use merge::{
    append_scm_memory, merge_scm_evolution, merge_scm_three_way, parse_top_level_heads,
    push_scm_to_peer, remove_top_level_form, save_mayphus_scm, sync_scm_from_peer,
    sync_scm_with_peer_merged, upsert_top_level_form, ScmMergeOutcome,
};
pub use parse::{parse_sexp, Sexp};
pub use policy::{
    check_output_gate, expand_reflex_pattern, is_in_quiet_hours, match_reflex,
    normalize_reflex_text, parse_hhmm_mins, GateDecision, ScmGate, ScmReflex, ScmRsiPolicy,
    IMMUTABLE_AUTO_APPLY_ALLOWLIST,
};
pub use prompt::{
    build_voice_instructions, build_voice_instructions_with_context, build_voice_tool_guidance,
    format_local_time,
};

use policy::extract_gate_when;
use serde::{Deserialize, Serialize};
#[cfg(feature = "server")]
use serde_json::Value;
use std::collections::BTreeMap;
#[cfg(feature = "server")]
use std::collections::HashMap;
use std::path::{Path, PathBuf};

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

#[derive(Debug, Clone, Default)]
pub struct ScmProgram {
    pub rules: Vec<LifeRule>,
    pub facts: BTreeMap<String, String>,
    pub prompts: BTreeMap<String, String>,
    pub memories: Vec<String>,
    pub tools: Vec<ScmTool>,
    pub hooks: Vec<ScmHook>,
    pub schedules: Vec<ScmSchedule>,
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

    pub fn known_context(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .facts
            .iter()
            .map(|(k, v)| format!("fact {k} = {v}"))
            .collect();
        for r in self.reflexes.iter().take(12) {
            out.push(format!("reflex {}", r.id));
        }
        if !self.schedules.is_empty() {
            out.push(format!("{} scheduled scm rule(s)", self.schedules.len()));
        }
        out
    }
}

#[cfg(feature = "server")]
fn collect_def_names(defs: &[Sexp]) -> std::collections::HashSet<String> {
    let mut names = std::collections::HashSet::new();
    for def in defs {
        if let Sexp::List(items) = def {
            let head = items.first().and_then(|s| match s {
                Sexp::Atom(a) => Some(a.as_str()),
                _ => None,
            });
            if matches!(head, Some("define") | Some("defmacro")) {
                match items.get(1) {
                    Some(Sexp::Atom(n)) => {
                        names.insert(n.clone());
                    }
                    Some(Sexp::List(sig)) => {
                        if let Some(Sexp::Atom(n)) = sig.first() {
                            names.insert(n.clone());
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    names
}

#[cfg(feature = "server")]
fn walk_unknown_calls(
    expr: &Sexp,
    known: &std::collections::HashSet<String>,
    locals: &std::collections::HashSet<String>,
    unknown: &mut Vec<String>,
) {
    let Sexp::List(items) = expr else {
        return;
    };
    let Some(Sexp::Atom(head)) = items.first() else {
        for item in items {
            walk_unknown_calls(item, known, locals, unknown);
        }
        return;
    };
    if head == "quote" {
        return;
    }
    if !known.contains(head) && !locals.contains(head) && !unknown.contains(head) {
        unknown.push(head.clone());
    }
    match head.as_str() {
        "lambda" | "fn" if items.len() >= 3 => {
            let mut next_locals = locals.clone();
            if let Sexp::List(params) = &items[1] {
                for p in params {
                    if let Sexp::Atom(name) = p {
                        next_locals.insert(name.clone());
                    }
                }
            }
            for body in &items[2..] {
                walk_unknown_calls(body, known, &next_locals, unknown);
            }
        }
        "let" if items.len() >= 3 => {
            let mut next_locals = locals.clone();
            if let Sexp::List(bindings) = &items[1] {
                for b in bindings {
                    if let Sexp::List(pair) = b {
                        if pair.len() == 2 {
                            walk_unknown_calls(&pair[1], known, &next_locals, unknown);
                            if let Sexp::Atom(var) = &pair[0] {
                                next_locals.insert(var.clone());
                            }
                        }
                    }
                }
            }
            for body in &items[2..] {
                walk_unknown_calls(body, known, &next_locals, unknown);
            }
        }
        "define" if items.len() >= 3 => {
            let mut next_locals = locals.clone();
            if let Sexp::List(sig) = &items[1] {
                for p in sig {
                    if let Sexp::Atom(name) = p {
                        next_locals.insert(name.clone());
                    }
                }
            }
            for body in &items[2..] {
                walk_unknown_calls(body, known, &next_locals, unknown);
            }
        }
        _ => {
            for item in &items[1..] {
                walk_unknown_calls(item, known, locals, unknown);
            }
        }
    }
}

#[cfg(feature = "server")]
pub fn validate_reflex_calls(prog: &ScmProgram, reflex: &ScmReflex) -> Vec<String> {
    let mut known: std::collections::HashSet<String> = KNOWN_SCM_BUILTINS
        .iter()
        .chain(KNOWN_SCM_SPECIAL_FORMS.iter())
        .map(|s| (*s).to_string())
        .collect();
    known.extend(collect_def_names(&prog.defs));
    let locals = std::collections::HashSet::new();
    let mut unknown = Vec::new();
    for expr in &reflex.body {
        walk_unknown_calls(expr, &known, &locals, &mut unknown);
    }
    unknown
}

#[cfg(feature = "server")]
const KNOWN_TOP_LEVEL_HEADS: &[&str] = &[
    "define", "defmacro", "import", "principle", "quiet-hours", "gate",
    "reflex", "rsi", "rule", "prompt", "fact", "tools-allow", "tools-deny",
    "self-evolve", "memory", "tool", "on", "every",
];

#[cfg(feature = "server")]
pub fn diagnose_scm_source(custom_source: &str) -> Vec<String> {
    let mut diags = Vec::new();
    if custom_source.trim().is_empty() {
        return diags;
    }
    let exprs = match parse_sexp(custom_source) {
        Ok(e) => e,
        Err(err) => {
            diags.push(format!("syntax error: {err}"));
            return diags;
        }
    };
    for expr in &exprs {
        let Sexp::List(items) = expr else {
            continue;
        };
        let Some(Sexp::Atom(head)) = items.first() else {
            continue;
        };
        if !KNOWN_TOP_LEVEL_HEADS.contains(&head.as_str()) {
            diags.push(format!(
                "unrecognized top-level form '({head} ...)' (ignored by runtime)"
            ));
            continue;
        }
        if head == "rule" && !matches!(items.as_slice(), [_, Sexp::Atom(_), Sexp::Str(_)]) {
            diags.push(
                "unsupported (rule ...) form is ignored by runtime; use (every ...) or (on ...) for automations"
                    .to_string(),
            );
        }
    }
    let custom_prog = parse_program(custom_source);
    let eff_prog = parse_program(&format!("{}\n\n{custom_source}", default_scm_source()));
    for r in &custom_prog.reflexes {
        for unknown in validate_reflex_calls(&eff_prog, r) {
            diags.push(format!("reflex '{}' calls unknown function '{unknown}'", r.id));
        }
    }
    diags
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
    pub fn load_embedded() -> Self {
        let defaults = default_scm_source();
        let program = parse_program(&defaults);
        Self {
            rev: scm_rev_hash(&defaults),
            custom_source: String::new(),
            effective_source: defaults,
            program,
        }
    }

    #[cfg(feature = "server")]
    pub fn load(data_dir: &Path) -> Self {
        let custom_source = read_custom_scm_source(data_dir);
        let rev = scm_rev_hash(&custom_source);
        let defaults = default_scm_source();
        let mut program = parse_program(&defaults);
        let effective_source = if !custom_source.trim().is_empty() {
            for diag in diagnose_scm_source(&custom_source) {
                tracing::warn!("mayphus.scm diagnostic: {diag}");
            }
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

pub fn load_embedded_program() -> ScmProgram {
    parse_program(&default_scm_source())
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


#[cfg(feature = "server")]
pub async fn trigger_scm_hooks(state: &crate::node::AppState, event_name: &str, payload: Value) {
    let prog = state.brain.read().await.program.clone();
    let ctx = crate::node::scm_ctx(state, state.config.allow_eval_shell);
    for hook in &prog.hooks {
        if hook.event == event_name || hook.event == "*" {
            let ev_val = Val::from_json(&payload);
            if let Err(err) =
                eval_scm_block_with_prog(&prog, &hook.body, &[("event", ev_val)], &ctx).await
            {
                tracing::warn!("scm hook '{}' failed: {err}", hook.event);
            }
        }
    }
}

#[cfg(feature = "server")]
fn schedule_key(interval_secs: u64, body: &[Sexp]) -> String {
    scm_rev_hash(&format!("{interval_secs}:{body:?}"))
}

#[cfg(feature = "server")]
pub fn spawn_scm_scheduler(state: crate::node::AppState) {
    tokio::spawn(async move {
        let mut last_run: HashMap<String, tokio::time::Instant> = HashMap::new();
        let started_at = tokio::time::Instant::now();
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            let prog = state.brain.read().await.program.clone();
            if prog.schedules.is_empty() {
                last_run.clear();
                continue;
            }
            let now = tokio::time::Instant::now();
            let mut active_keys = std::collections::HashSet::with_capacity(prog.schedules.len());
            let ctx = crate::node::scm_ctx(&state, state.config.allow_eval_shell);
            for sched in &prog.schedules {
                let key = schedule_key(sched.interval_secs, &sched.body);
                active_keys.insert(key.clone());
                let prev = last_run.get(&key).copied().unwrap_or(started_at);
                if now.saturating_duration_since(prev)
                    >= std::time::Duration::from_secs(sched.interval_secs)
                {
                    last_run.insert(key, now);
                    if let Err(err) = eval_scm_block_with_prog(&prog, &sched.body, &[], &ctx).await
                    {
                        tracing::warn!("scm schedule ({}s) failed: {err}", sched.interval_secs);
                    }
                }
            }
            last_run.retain(|k, _| active_keys.contains(k));
        }
    });
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use super::*;
    use crate::store::NodeStore;
    use serde_json::json;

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
        assert!(prog.tools.iter().any(|t| t.name == "weather"));
        assert!(!prog.tools.iter().any(|t| t.name == "ha_states"));
        assert!(!prog.tools.iter().any(|t| t.name == "ha_service"));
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
        let recent = vec![
            crate::store::ThreadMessage {
                id: 1,
                thread_id: "general".into(),
                role: "user".into(),
                text: "Turn off the desk lamp.".into(),
                created_at_ms: now_ms - 120_000,
            },
            crate::store::ThreadMessage {
                id: 2,
                thread_id: "general".into(),
                role: "assistant".into(),
                text: "Lamp's off.".into(),
                created_at_ms: now_ms - 115_000,
            },
        ];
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
        assert!(!out.contains("You are Mayphus"));
        assert!(out.contains("You are the voice interface of the user's personal system."));
        assert!(out.contains("Assistant: Lamp's off."));
        assert!(!out.contains("] Mayphus:"));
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
  (do (peer-call "tv_control" (dict "action" "pause"))))
"#;
        let proposal = r#"(fact owner "Mayphus")
(rule evening-dim
  (at "19:00")
  (do (peer-call "tv_control" (dict "action" "resume"))))
(rule morning-lights
  (at "07:00")
  (do (peer-call "tv_control" (dict "action" "pause"))))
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
        let base = "(fact city \"Hangzhou\")\n(rule morning (at \"07:00\") (do (peer-call \"tv_control\" (dict \"action\" \"pause\"))))\n";
        let remote_deleted = "(fact city \"Hangzhou\")\n";
        // Local untouched -> remote deletion propagates without zombie resurrection.
        assert_eq!(
            merge_scm_three_way(Some(base), base, remote_deleted).unwrap(),
            ScmMergeOutcome::UseRemote(remote_deleted.into())
        );

        // Remote untouched -> local offline edit is kept and pushed.
        let local_added = format!("{base}(rule night (at \"22:00\") (do (peer-call \"tv_control\" (dict \"action\" \"stop\"))))\n");
        assert_eq!(
            merge_scm_three_way(Some(base), &local_added, base).unwrap(),
            ScmMergeOutcome::KeepLocalAndPush(local_added.clone())
        );

        // Concurrent offline additions -> merged cleanly with both rules valid.
        let remote_added = format!("{base}(rule evening (at \"19:00\") (do (peer-call \"tv_control\" (dict \"action\" \"resume\"))))\n");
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
            "weather",
            "scm_read",
            "scm_save",
            "scm_eval",
            "peer_list",
            "web_search",
            "timer",
            "voice_mode",
            "camera_look",
            "delegate",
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
            "tv_control",
            "tv_show_card",
            "tv_clear_card",
            "echo_led",
            "echo_tone",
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

    #[test]
    fn voice_instructions_keep_top_ranked_memories_and_filter_eng_principles() {
        let prog = parse_program(DEFAULT_MAYPHUS_SCM);
        let mems: Vec<String> = (0..15).map(|i| format!("mem-rank-{i}")).collect();
        let out = build_voice_instructions_with_context(
            &prog,
            &mems,
            &[],
            "",
            "macbook",
            "Wed 2026-12-23 12:00 (UTC+8)",
        );
        assert!(out.contains("mem-rank-0"));
        assert!(out.contains("mem-rank-9"));
        assert!(!out.contains("mem-rank-10"));
        assert!(!out.contains("mem-rank-14"));

        // Engineering-only principles omitted; user-facing principles kept.
        assert!(!out.contains("no-redundant-docs"));
        assert!(!out.contains("fast-invariant-tests"));
        assert!(!out.contains("simplicity-budget"));
        assert!(out.contains("quiet-default-ui"));
        assert!(out.contains("edge-autonomy"));

        let guidance = build_voice_tool_guidance(&["timer", "delegate"], false);
        assert!(guidance.contains("`timer`"));
        assert!(guidance.contains("`delegate`"));
        assert!(!guidance.contains("`camera_look`"));
        assert!(!guidance.contains("Google Search"));
        assert!(guidance.contains("Never claim a tool action"));
    }

    #[test]
    fn validates_reflex_calls_against_known_builtins() {
        let bad = parse_program(r#"(reflex stop-speech (match "stop") (do (speech stop)))"#);
        assert_eq!(validate_reflex_calls(&bad, &bad.reflexes[0]), vec!["speech"]);

        let ok = parse_program(r#"(reflex tv-pause (match "pause tv") (do (peer-call "tv_control" (dict "action" "pause"))))"#);
        assert!(validate_reflex_calls(&ok, &ok.reflexes[0]).is_empty());
    }

    #[test]
    fn diagnoses_legacy_forms_and_unknown_reflex_builtins() {
        let legacy = r#"
(fact city "Hangzhou")
(situation at_desk (priority 50))
(rule desk-lamp-sunrise (at sunrise) (do (ha-call "light" "turn_on")))
(reflex stop-speech (match "stop") (do (speech stop)))
"#;
        let diags = diagnose_scm_source(legacy);
        assert!(diags.iter().any(|d| d.contains("unrecognized top-level form '(situation")));
        assert!(diags.iter().any(|d| d.contains("unsupported (rule ...) form")));
        assert!(diags.iter().any(|d| d.contains("reflex 'stop-speech' calls unknown function 'speech'")));

        let clean = r#"
(fact city "Hangzhou")
(principle quiet-default-ui "Stay calm.")
(gate custom-tv-block (priority 95) (when (= (get organ) tv_popup)) (redirect notify) (reason "blocked"))
(reflex tv-chill (match "chill tv") (do (peer-call "tv_control" (dict "action" "pause"))))
"#;
        assert!(diagnose_scm_source(clean).is_empty(), "unexpected diagnostics: {:?}", diagnose_scm_source(clean));
    }
}
