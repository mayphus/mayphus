use super::{call_text_llm, TextLlmConfig};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryUpdate {
    Add {
        tier: String,
        note: String,
    },
    Reinforce(String),
    Replace {
        old: String,
        new: String,
        tier: String,
    },
    Forget(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ConsolidationAction {
    Drop {
        note: String,
    },
    Merge {
        olds: Vec<String>,
        new: String,
        tier: String,
    },
    Retier {
        note: String,
        tier: String,
    },
}

pub fn is_rejected_memory_candidate(note: &str) -> bool {
    let clean = note.trim();
    if clean.chars().count() < 8 {
        return true;
    }
    let lower = clean
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('’', "'");
    let stripped = lower.trim_end_matches(['.', '!', '?', '。']);

    // Trivial / vague boilerplate with zero recall value.
    if matches!(
        stripped,
        "user has a tv"
            | "user has a television"
            | "the user has a tv"
            | "the user has a television"
            | "user has a phone"
            | "user has a computer"
    ) || lower.contains("project they want reviewed")
        || lower.contains("want reviewed, optimized, and fixed")
    {
        return true;
    }

    // Temporary assistant capability/limitation chatter.
    const CAPABILITY_MARKERS: &[&str] = &[
        "cannot access camera",
        "can't access camera",
        "no camera access",
        "camera is inaccessible",
        "does not support direct static image",
        "not direct static image display",
        "supports video playback through the assistant",
        "assistant cannot",
        "assistant is unable",
        "摄像头对助手不可访问",
        "无法查看摄像头",
        "助手无法",
    ];
    if CAPABILITY_MARKERS.iter().any(|m| lower.contains(m)) {
        return true;
    }

    // Self-debugging meta-chatter about Mayphus internals.
    const DEBUG_MARKERS: &[&str] = &[
        "amazon fire os",
        "fire os as its underlying",
        "underlying system is fire os",
        "alexa or direct speech",
        "activated via alexa",
        "connected to the assistant via an api",
        "private smart-home system is connected",
        "mayphus debugging",
        "wake word model",
    ];
    if DEBUG_MARKERS.iter().any(|m| lower.contains(m)) {
        return true;
    }

    false
}

fn split_tier_and_note(raw: &str) -> (String, String) {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some((tag, body)) = rest.split_once(']') {
            let norm = crate::store::normalize_memory_tier(tag).to_string();
            return (norm, body.trim().to_string());
        }
    }
    let lower = trimmed.to_lowercase();
    let inferred = if lower.starts_with("user prefers")
        || lower.starts_with("prefers ")
        || lower.starts_with("never ")
        || lower.starts_with("always ")
        || lower.contains("communicates in")
    {
        "preference"
    } else if lower.starts_with("user lives in")
        || lower.starts_with("user is in ")
        || lower.starts_with("user's family")
        || lower.starts_with("user has a daughter")
        || lower.starts_with("user has a son")
        || lower.starts_with("user is allergic")
    {
        "profile"
    } else {
        "working"
    };
    (inferred.to_string(), trimmed.to_string())
}

pub fn parse_memory_updates(raw: &str) -> Vec<MemoryUpdate> {
    let text = raw.trim();
    if text.is_empty() || text.eq_ignore_ascii_case("NONE") {
        return vec![];
    }
    let mut out = Vec::new();
    for line in text.lines() {
        let cleaned = line.trim().trim_start_matches(['-', '*', '•', ' ']).trim();
        if cleaned.is_empty() || cleaned.eq_ignore_ascii_case("NONE") {
            continue;
        }
        let upper = cleaned.to_uppercase();
        if let Some(rest) = cleaned
            .strip_prefix("ADD:")
            .or_else(|| upper.starts_with("ADD:").then(|| &cleaned[4..]))
        {
            let (tier, note) = split_tier_and_note(rest);
            if !note.is_empty() && !is_rejected_memory_candidate(&note) {
                out.push(MemoryUpdate::Add { tier, note });
            }
        } else if let Some(rest) = cleaned
            .strip_prefix("REINFORCE:")
            .or_else(|| upper.starts_with("REINFORCE:").then(|| &cleaned[10..]))
        {
            let q = rest.trim();
            if !q.is_empty() {
                out.push(MemoryUpdate::Reinforce(q.to_string()));
            }
        } else if let Some(rest) = cleaned
            .strip_prefix("REPLACE:")
            .or_else(|| upper.starts_with("REPLACE:").then(|| &cleaned[8..]))
        {
            let pair = rest.split_once("=>").or_else(|| rest.split_once("->"));
            if let Some((old, new_raw)) = pair {
                let o = old.trim();
                let (tier, new_note) = split_tier_and_note(new_raw);
                if !o.is_empty() && !new_note.is_empty() && !is_rejected_memory_candidate(&new_note) {
                    out.push(MemoryUpdate::Replace {
                        old: o.to_string(),
                        new: new_note,
                        tier,
                    });
                }
            }
        } else if let Some(rest) = cleaned
            .strip_prefix("FORGET:")
            .or_else(|| upper.starts_with("FORGET:").then(|| &cleaned[7..]))
        {
            let q = rest.trim();
            if !q.is_empty() {
                out.push(MemoryUpdate::Forget(q.to_string()));
            }
        }
        // Intentionally ignore unprefixed lines (commentary, markdown, prose).
        if out.len() >= 4 {
            break;
        }
    }
    out
}

pub fn parse_consolidation_actions(raw: &str) -> Vec<ConsolidationAction> {
    let text = raw.trim();
    if text.is_empty()
        || text.eq_ignore_ascii_case("NONE")
        || text.eq_ignore_ascii_case("NO_CHANGE")
    {
        return vec![];
    }
    let mut out = Vec::new();
    for line in text.lines() {
        let cleaned = line.trim().trim_start_matches(['-', '*', '•', ' ']).trim();
        if cleaned.is_empty()
            || cleaned.eq_ignore_ascii_case("NONE")
            || cleaned.eq_ignore_ascii_case("NO_CHANGE")
        {
            continue;
        }
        let upper = cleaned.to_uppercase();
        if let Some(rest) = cleaned
            .strip_prefix("DROP:")
            .or_else(|| upper.starts_with("DROP:").then(|| &cleaned[5..]))
        {
            let note = rest.trim();
            if note.chars().count() >= 2 {
                out.push(ConsolidationAction::Drop {
                    note: note.to_string(),
                });
            }
        } else if let Some(rest) = cleaned
            .strip_prefix("MERGE:")
            .or_else(|| upper.starts_with("MERGE:").then(|| &cleaned[6..]))
        {
            let pair = rest.split_once("=>").or_else(|| rest.split_once("->"));
            if let Some((olds_raw, new_raw)) = pair {
                let olds: Vec<String> = olds_raw
                    .split('|')
                    .map(|s| s.trim().to_string())
                    .filter(|s| s.chars().count() >= 2)
                    .collect();
                let (tier, new_note) = split_tier_and_note(new_raw);
                if !olds.is_empty() && !is_rejected_memory_candidate(&new_note) {
                    out.push(ConsolidationAction::Merge {
                        olds,
                        new: new_note,
                        tier,
                    });
                }
            }
        } else if let Some(rest) = cleaned
            .strip_prefix("RETIER:")
            .or_else(|| upper.starts_with("RETIER:").then(|| &cleaned[7..]))
        {
            let pair = rest.split_once("=>").or_else(|| rest.split_once("->"));
            if let Some((note_raw, tier_raw)) = pair {
                let note = note_raw.trim();
                let tier_clean = tier_raw.trim().trim_matches(['[', ']']);
                if note.chars().count() >= 2 && !tier_clean.is_empty() {
                    out.push(ConsolidationAction::Retier {
                        note: note.to_string(),
                        tier: crate::store::normalize_memory_tier(tier_clean).to_string(),
                    });
                }
            }
        }
    }
    out
}

pub async fn synthesize_session_memory_updates(
    client: &reqwest::Client,
    llm: TextLlmConfig<'_>,
    transcript: &str,
    existing_memories: &[String],
    known_context: &[String],
) -> Result<Vec<MemoryUpdate>, String> {
    if !llm.is_configured() || transcript.trim().len() < 12 {
        return Ok(vec![]);
    }
    let existing = existing_memories
        .iter()
        .take(40)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n- ");
    let context_block = if known_context.is_empty() {
        "(none)".to_string()
    } else {
        known_context.join("\n- ")
    };
    let prompt = format!(
        "Maintain Mayphus's high-signal living personal memory from this voice conversation.\n\
         Return 0 to 4 lines using ONLY these exact prefixes (no numbering, no markdown, no commentary):\n\
         - ADD: [preference|profile|working] <concise durable fact in English>\n\
         - REINFORCE: <exact existing memory clearly confirmed again>\n\
         - REPLACE: <old conflicting existing memory> => [preference|profile|working] <updated fact in English>\n\
         - FORGET: <existing memory the user explicitly asked to forget or said is wrong>\n\n\
         Memory tiers:\n\
         - [preference]: lasting interaction style, language, or personal rules (e.g. never apologize, keep replies brief).\n\
         - [profile]: durable facts about the user, family/people, tastes, routines, health/diet.\n\
         - [working]: ongoing projects, trips, or multi-day topics.\n\n\
         Strict rejection rules (reply NONE instead):\n\
         - Write stored notes in concise canonical English.\n\
         - NEVER save temporary assistant capabilities or limitations (e.g. camera unavailable, display limitations).\n\
         - NEVER save debugging chatter about Mayphus internals (Fire OS, Alexa wake word, HA API setup).\n\
         - NEVER save trivial obvious facts (e.g. 'User has a TV') or vague statements ('User has a project').\n\
         - NEVER duplicate facts or automations already in Already Known Context.\n\
         - Skip weather checks, timers, alarms, TV controls, light toggles, trivia, and one-off questions.\n\
         - Do NOT infer language, nationality, or location from a single short or ambiguous foreign ASR snippet.\n\
         If nothing qualifies, reply with exactly: NONE\n\n\
         Already Known Context (do NOT duplicate):\n- {context_block}\n\n\
         Existing Memory:\n- {existing}\n\n\
         Conversation:\n{transcript}"
    );
    let text = call_text_llm(client, llm, &prompt, 15).await?;
    Ok(parse_memory_updates(&text))
}

pub async fn propose_memory_consolidation(
    client: &reqwest::Client,
    llm: TextLlmConfig<'_>,
    records: &[crate::store::MemoryRecord],
    known_context: &[String],
) -> Result<Vec<ConsolidationAction>, String> {
    if !llm.is_configured() || records.is_empty() {
        return Ok(vec![]);
    }
    let items = records
        .iter()
        .map(|r| format!("- [{}] (hits={}) {}", r.tier, r.hits, r.note))
        .collect::<Vec<_>>()
        .join("\n");
    let context_block = if known_context.is_empty() {
        "(none)".to_string()
    } else {
        known_context.join("\n- ")
    };
    let prompt = format!(
        "Perform a careful sleep consolidation pass over Mayphus's active personal memories.\n\
         Goal: keep memory small, accurate, non-duplicated, and strictly about the USER.\n\
         Reply with 0+ lines using ONLY these exact prefixes (no prose, no markdown):\n\
         - DROP: <exact note to remove because it is trivial, vague, outdated, assistant capability/limitation, debugging chatter, or duplicates Already Known Context>\n\
         - MERGE: <exact note 1> | <exact note 2> => [preference|profile|working] <single crisp English note>\n\
         - RETIER: <exact note> => [preference|profile|working]\n\
         If active memory is already clean, reply with exactly: NO_CHANGE\n\n\
         Already Known Context (duplicates should be DROPped):\n- {context_block}\n\n\
         Active Memories:\n{items}"
    );
    let raw = call_text_llm(client, llm, &prompt, 25).await?;
    Ok(parse_consolidation_actions(&raw))
}

pub fn apply_consolidation_actions(
    store: &crate::store::NodeStore,
    actions: &[ConsolidationAction],
) -> Result<Value, String> {
    let mut dropped = 0usize;
    let mut merged = 0usize;
    let mut retiered = 0usize;
    for action in actions {
        match action {
            ConsolidationAction::Drop { note } => {
                dropped += store.forget_memory(note).unwrap_or_default().len();
            }
            ConsolidationAction::Merge { olds, new, tier } => {
                for old in olds {
                    let _ = store.forget_memory(old);
                }
                if store
                    .add_memory_tiered(new, "consolidation", tier)
                    .unwrap_or(false)
                {
                    merged += 1;
                }
            }
            ConsolidationAction::Retier { note, tier } => {
                retiered += store.set_memory_tier(note, tier).unwrap_or(0);
            }
        }
    }
    Ok(json!({
        "dropped": dropped,
        "merged": merged,
        "retiered": retiered,
        "totalActions": actions.len()
    }))
}
