use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const MEMORY_VOICE_MIN_SCORE: f64 = 0.25;
pub const MEMORY_PRUNE_MIN_SCORE: f64 = 0.05;

fn default_memory_hits() -> u32 {
    1
}

fn default_memory_strength() -> f64 {
    1.0
}

fn default_memory_tier() -> String {
    "working".to_string()
}

pub fn normalize_memory_key(raw: &str) -> String {
    raw.trim()
        .replace(['’', '‘'], "'")
        .replace(['“', '”'], "\"")
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn normalize_memory_tier(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "preference" | "pref" => "preference",
        "profile" | "people" | "person" | "fact" => "profile",
        _ => "working",
    }
}

pub fn memory_tier_rank(tier: &str) -> u8 {
    match normalize_memory_tier(tier) {
        "preference" => 2,
        "profile" => 1,
        _ => 0,
    }
}

pub fn higher_memory_tier<'a>(a: &'a str, b: &'a str) -> &'static str {
    if memory_tier_rank(a) >= memory_tier_rank(b) {
        normalize_memory_tier(a)
    } else {
        normalize_memory_tier(b)
    }
}

pub fn memory_tier_min_strength(tier: &str, source: &str) -> f64 {
    match normalize_memory_tier(tier) {
        "preference" => 3.0,
        "profile" => {
            if matches!(source, "scm" | "api") {
                3.0
            } else {
                2.0
            }
        }
        _ => {
            if matches!(source, "scm" | "api") {
                3.0
            } else {
                1.0
            }
        }
    }
}

pub fn memory_recall_score_tiered(
    tier: &str,
    source: &str,
    hits: u32,
    strength: f64,
    last_seen_ms: i64,
    now_ms: i64,
) -> f64 {
    let eff_tier = normalize_memory_tier(tier);
    let tau_days = match eff_tier {
        "preference" => 730.0,
        "profile" => {
            if hits <= 1 {
                180.0
            } else {
                730.0
            }
        }
        _ => {
            if matches!(source, "scm" | "api") {
                if hits <= 1 {
                    180.0
                } else {
                    730.0
                }
            } else {
                match hits {
                    0 | 1 => 10.0,
                    2 => 30.0,
                    3 => 90.0,
                    4 => 180.0,
                    _ => 730.0,
                }
            }
        }
    };
    let dt_ms = now_ms.saturating_sub(last_seen_ms).max(0) as f64;
    let tau_ms = tau_days * 86_400_000.0;
    strength.max(0.1) * (-dt_ms / tau_ms).exp()
}

pub fn memory_recall_score(
    source: &str,
    hits: u32,
    strength: f64,
    last_seen_ms: i64,
    now_ms: i64,
) -> f64 {
    let tier = if matches!(source, "scm" | "api") {
        "profile"
    } else {
        "working"
    };
    memory_recall_score_tiered(tier, source, hits, strength, last_seen_ms, now_ms)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MemoryRecord {
    pub note: String,
    pub norm_key: String,
    pub source: String,
    pub created_at_ms: i64,
    #[serde(default)]
    pub deleted_at_ms: Option<i64>,
    #[serde(default)]
    pub last_seen_ms: i64,
    #[serde(default = "default_memory_hits")]
    pub hits: u32,
    #[serde(default = "default_memory_strength")]
    pub strength: f64,
    #[serde(default = "default_memory_tier")]
    pub tier: String,
}

pub struct ScoredMemory<'a> {
    pub rec: &'a MemoryRecord,
    pub score: f64,
    pub seen_ms: i64,
    pub fading: bool,
}

pub fn score_and_sort_memories(records: &[MemoryRecord], now_ms: i64) -> Vec<ScoredMemory<'_>> {
    let mut scored: Vec<ScoredMemory<'_>> = records
        .iter()
        .map(|rec| {
            let seen_ms = if rec.last_seen_ms > 0 {
                rec.last_seen_ms
            } else {
                rec.created_at_ms
            };
            let score = memory_recall_score_tiered(
                &rec.tier,
                &rec.source,
                rec.hits,
                rec.strength,
                seen_ms,
                now_ms,
            );
            ScoredMemory {
                rec,
                score,
                seen_ms,
                fading: score < MEMORY_VOICE_MIN_SCORE,
            }
        })
        .collect();
    scored.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.seen_ms.cmp(&a.seen_ms))
    });
    scored
}

pub fn filter_memories_by_query<'a>(
    scored: Vec<ScoredMemory<'a>>,
    query: &str,
) -> Vec<ScoredMemory<'a>> {
    let tokens: Vec<String> = query
        .to_lowercase()
        .split_whitespace()
        .map(str::to_string)
        .collect();
    if tokens.is_empty() {
        return scored;
    }
    scored
        .into_iter()
        .filter(|m| {
            let hay = format!("{} {}", m.rec.note, m.rec.source).to_lowercase();
            tokens.iter().all(|tok| hay.contains(tok))
        })
        .collect()
}

pub fn scored_to_json(items: &[ScoredMemory<'_>]) -> Vec<Value> {
    items
        .iter()
        .map(|m| {
            let mut val = serde_json::to_value(m.rec).unwrap_or_else(|_| json!({}));
            if let Some(obj) = val.as_object_mut() {
                obj.insert("score".into(), json!(m.score));
                obj.insert("fading".into(), json!(m.fading));
            }
            val
        })
        .collect()
}

/// Portable, SQLite-free living memory store (for WASM/browser/edge nodes).
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LocalMemoryStore {
    #[serde(default)]
    pub records: Vec<MemoryRecord>,
}

impl LocalMemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_tiered(&mut self, note: &str, source: &str, tier: &str, now_ms: i64) -> bool {
        let clean = note.trim();
        if clean.is_empty() {
            return false;
        }
        let eff_tier = normalize_memory_tier(tier);
        let norm_key = normalize_memory_key(clean);
        let init_strength = memory_tier_min_strength(eff_tier, source);
        if let Some(existing) = self.records.iter_mut().find(|r| r.norm_key == norm_key) {
            existing.source = source.to_string();
            existing.last_seen_ms = now_ms;
            let next_tier = higher_memory_tier(&existing.tier, eff_tier);
            existing.tier = next_tier.to_string();
            if existing.deleted_at_ms.is_some() {
                existing.note = clean.to_string();
                existing.deleted_at_ms = None;
                existing.created_at_ms = now_ms;
                existing.hits = existing.hits.max(1);
                existing.strength = existing.strength.max(init_strength);
            } else {
                existing.hits = existing.hits.saturating_add(1);
                existing.strength = (existing.strength + 0.5).max(init_strength);
            }
            return true;
        }
        self.records.push(MemoryRecord {
            note: clean.to_string(),
            norm_key,
            source: source.to_string(),
            created_at_ms: now_ms,
            deleted_at_ms: None,
            last_seen_ms: now_ms,
            hits: 1,
            strength: init_strength,
            tier: eff_tier.to_string(),
        });
        true
    }

    pub fn forget(&mut self, query: &str, now_ms: i64) -> usize {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return 0;
        }
        let tokens: Vec<&str> = q.split_whitespace().collect();
        let mut removed = 0usize;
        for rec in &mut self.records {
            if rec.deleted_at_ms.is_some() {
                continue;
            }
            let norm = rec.norm_key.to_lowercase();
            let hay = format!("{} {}", rec.note, rec.source).to_lowercase();
            let matched = if q == "all" {
                true
            } else {
                norm == q || tokens.iter().all(|tok| hay.contains(tok))
            };
            if matched {
                rec.deleted_at_ms = Some(now_ms);
                removed += 1;
            }
        }
        removed
    }

    pub fn active_records(&self) -> Vec<MemoryRecord> {
        self.records
            .iter()
            .filter(|r| r.deleted_at_ms.is_none())
            .cloned()
            .collect()
    }

    pub fn list_scored(&self, now_ms: i64, limit: usize) -> Vec<Value> {
        let active = self.active_records();
        let mut scored = score_and_sort_memories(&active, now_ms);
        scored.truncate(limit);
        scored_to_json(&scored)
    }

    pub fn search_scored(&self, query: &str, now_ms: i64, limit: usize) -> Vec<Value> {
        let active = self.active_records();
        let scored = score_and_sort_memories(&active, now_ms);
        let mut filtered = filter_memories_by_query(scored, query);
        filtered.truncate(limit);
        scored_to_json(&filtered)
    }

    pub fn prompt_context(&self, now_ms: i64, limit: usize) -> String {
        let active = self.active_records();
        let scored = score_and_sort_memories(&active, now_ms);
        scored
            .into_iter()
            .filter(|m| !m.fading)
            .take(limit)
            .map(|m| format!("- {}", m.rec.note))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_memory_reinforces_decays_and_forgets() {
        let mut store = LocalMemoryStore::new();
        let t0 = 1_700_000_000_000i64;
        assert!(store.add_tiered("Prefers pour-over coffee", "user", "working", t0));
        assert!(store.add_tiered("prefers   pour-over coffee", "user", "preference", t0 + 1000));
        assert_eq!(store.active_records().len(), 1);
        let listed = store.list_scored(t0 + 1000, 10);
        assert_eq!(listed[0]["tier"], "preference");
        assert_eq!(listed[0]["hits"], 2);
        assert!(listed[0]["score"].as_f64().unwrap() >= 3.0);

        assert!(store.add_tiered("Lives in Hangzhou", "user", "working", t0));
        // After 40 days, working memory with 1 hit decays below preference memory.
        let later = t0 + 40 * 86_400_000;
        let later_list = store.list_scored(later, 10);
        assert_eq!(later_list[0]["note"], "Prefers pour-over coffee");
        assert!(later_list[1]["score"].as_f64().unwrap() < MEMORY_VOICE_MIN_SCORE);
        assert_eq!(later_list[1]["fading"], true);

        let hits = store.search_scored("coffee", later, 5);
        assert_eq!(hits.len(), 1);
        assert!(store.prompt_context(later, 10).contains("pour-over"));

        assert_eq!(store.forget("coffee", later + 10), 1);
        assert_eq!(store.active_records().len(), 1);
    }
}
