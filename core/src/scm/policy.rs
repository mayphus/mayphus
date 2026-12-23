use super::parse::Sexp;
use super::ScmProgram;
use serde::{Deserialize, Serialize};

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

pub(super) fn extract_gate_when(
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

