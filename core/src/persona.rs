use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

pub const DEFAULT_PERSONA_ID: &str = "default";
const MAX_PARAM_ENTRIES: usize = 8;
const MAX_PARAM_KEY_CHARS: usize = 24;
const MAX_PARAM_VAL_CHARS: usize = 40;

include!(concat!(env!("OUT_DIR"), "/embedded_personas.rs"));

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonaSpec {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub greeting: String,
    #[serde(default)]
    pub gemini_voice: String,
    #[serde(default)]
    pub qwen_voice: String,
    #[serde(default = "default_accent")]
    pub accent: String,
    #[serde(default)]
    pub led_rgb: Option<String>,
    #[serde(default)]
    pub standby_eyebrow: Option<String>,
    #[serde(default)]
    pub standby_art: Option<String>,
    #[serde(default)]
    pub default_params: BTreeMap<String, String>,
}

fn default_accent() -> String {
    "#34D399".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivePersona {
    #[serde(default = "default_persona_id")]
    pub id: String,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

fn default_persona_id() -> String {
    DEFAULT_PERSONA_ID.to_string()
}

impl Default for ActivePersona {
    fn default() -> Self {
        Self {
            id: DEFAULT_PERSONA_ID.to_string(),
            params: BTreeMap::new(),
            updated_at_ms: 0,
        }
    }
}

fn parse_persona_spec(raw: &str) -> Option<PersonaSpec> {
    let mut spec = serde_json::from_str::<PersonaSpec>(raw).ok()?;
    spec.id = spec.id.trim().to_ascii_lowercase();
    if spec.id.is_empty() {
        return None;
    }
    if spec.name.trim().is_empty() {
        spec.name = spec.id.clone();
    }
    if spec.accent.trim().is_empty() {
        spec.accent = default_accent();
    }
    Some(spec)
}

/// Built-in persona catalog embedded at compile time from git-tracked `personas/*.json`.
/// Keeps `"default"` first and orders the remaining personas by `id`.
pub fn builtin_personas() -> Vec<PersonaSpec> {
    let mut catalog: Vec<PersonaSpec> = Vec::new();
    for (_file, raw) in EMBEDDED_PERSONAS_JSON {
        let Some(spec) = parse_persona_spec(raw) else {
            continue;
        };
        if let Some(existing) = catalog.iter_mut().find(|p| p.id == spec.id) {
            *existing = spec;
        } else {
            catalog.push(spec);
        }
    }
    catalog.sort_by(|a, b| {
        let a_def = a.id == DEFAULT_PERSONA_ID;
        let b_def = b.id == DEFAULT_PERSONA_ID;
        b_def.cmp(&a_def).then_with(|| a.id.cmp(&b.id))
    });
    catalog
}

/// Overlay `*.json` persona definitions from `dir` onto `builtin_personas()`.
pub fn load_persona_catalog_from_dir(dir: &Path) -> Vec<PersonaSpec> {
    let mut catalog = builtin_personas();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return catalog;
    };
    let mut files: Vec<_> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    files.sort();
    for path in files {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Some(spec) = parse_persona_spec(&raw) else {
            continue;
        };
        if let Some(existing) = catalog.iter_mut().find(|p| p.id == spec.id) {
            *existing = spec;
        } else {
            catalog.push(spec);
        }
    }
    catalog.sort_by(|a, b| {
        let a_def = a.id == DEFAULT_PERSONA_ID;
        let b_def = b.id == DEFAULT_PERSONA_ID;
        b_def.cmp(&a_def).then_with(|| a.id.cmp(&b.id))
    });
    catalog
}

/// Returns the git-tracked embedded persona catalog (`personas/*.json`).
/// If `MAYPHUS_PERSONAS_DIR` is explicitly set, overlays `*.json` from that directory.
pub fn load_persona_catalog() -> Vec<PersonaSpec> {
    match std::env::var("MAYPHUS_PERSONAS_DIR") {
        Ok(val) if !val.trim().is_empty() => load_persona_catalog_from_dir(Path::new(val.trim())),
        _ => builtin_personas(),
    }
}

fn normalize_lookup(raw: &str) -> String {
    raw.trim()
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '.' | '-' | '_' | '\'' | '·'))
        .collect()
}

pub fn resolve_persona<'a>(catalog: &'a [PersonaSpec], query: &str) -> Option<&'a PersonaSpec> {
    let norm = normalize_lookup(query);
    if norm.is_empty() {
        return None;
    }
    catalog.iter().find(|p| {
        normalize_lookup(&p.id) == norm
            || normalize_lookup(&p.name) == norm
            || p.aliases.iter().any(|a| normalize_lookup(a) == norm)
    })
}

pub fn sanitize_params(raw: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (k, v) in raw {
        if out.len() >= MAX_PARAM_ENTRIES {
            break;
        }
        let ck: String = k
            .trim()
            .to_ascii_lowercase()
            .chars()
            .take(MAX_PARAM_KEY_CHARS)
            .collect();
        let cv: String = v.trim().chars().take(MAX_PARAM_VAL_CHARS).collect();
        if !ck.is_empty() && !cv.is_empty() {
            out.insert(ck, cv);
        }
    }
    out
}

pub fn effective_params(spec: &PersonaSpec, active: &ActivePersona) -> BTreeMap<String, String> {
    let mut merged = spec.default_params.clone();
    if active.id == spec.id {
        for (k, v) in sanitize_params(&active.params) {
            merged.insert(k, v);
        }
    }
    merged
}

pub fn effective_voice(spec: &PersonaSpec, uses_qwen: bool, default_voice: &str) -> String {
    let chosen = if uses_qwen {
        spec.qwen_voice.trim()
    } else {
        spec.gemini_voice.trim()
    };
    if chosen.is_empty() {
        default_voice.to_string()
    } else {
        chosen.to_string()
    }
}

pub fn parse_param_patch<'a, I>(raw: I) -> BTreeMap<String, String>
where
    I: IntoIterator<Item = (&'a String, &'a serde_json::Value)>,
{
    let mut out = BTreeMap::new();
    for (k, v) in raw {
        let val_str = match v {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Number(n) => n.to_string(),
            serde_json::Value::Bool(b) => b.to_string(),
            _ => continue,
        };
        out.insert(k.clone(), val_str);
    }
    out
}

pub fn persona_active_json(
    spec: &PersonaSpec,
    active: &ActivePersona,
    uses_qwen: bool,
    default_voice: &str,
) -> serde_json::Value {
    let voice = effective_voice(spec, uses_qwen, default_voice);
    let eff_params = effective_params(spec, active);
    serde_json::json!({
        "id": spec.id,
        "name": spec.name,
        "voice": voice,
        "accent": spec.accent,
        "params": eff_params,
        "updatedAtMs": active.updated_at_ms,
    })
}

pub fn persona_catalog_json(
    catalog: &[PersonaSpec],
    uses_qwen: bool,
    default_voice: &str,
) -> Vec<serde_json::Value> {
    catalog
        .iter()
        .map(|p| {
            serde_json::json!({
                "id": p.id,
                "name": p.name,
                "aliases": p.aliases,
                "accent": p.accent,
                "voice": effective_voice(p, uses_qwen, default_voice),
                "defaultParams": p.default_params,
            })
        })
        .collect()
}

pub fn persona_ids_summary() -> String {
    load_persona_catalog()
        .into_iter()
        .map(|p| p.id)
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn render_persona_prompt_block(spec: &PersonaSpec, active: &ActivePersona) -> String {
    if spec.id == DEFAULT_PERSONA_ID || spec.prompt.trim().is_empty() {
        return String::new();
    }
    let mut out = format!(
        "\n\nActive shared persona: {} (id: {})\n{}\n",
        spec.name.trim(),
        spec.id,
        spec.prompt.trim()
    );
    let params = effective_params(spec, active);
    if !params.is_empty() {
        let pairs: Vec<String> = params.iter().map(|(k, v)| format!("{k}={v}")).collect();
        out.push_str(&format!("Active persona parameters: {}\n", pairs.join(", ")));
    }
    out.push_str(
        "Stay concisely in character while matching the user's language, keeping spoken replies \
         plain text without markdown/lists/URLs, and never fabricating tool results or hardware actions.",
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_hex_rgb(s: &str, len: usize) -> bool {
        s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
    }

    #[test]
    fn embedded_persona_json_files_are_valid_and_ordered() {
        assert_eq!(EMBEDDED_PERSONAS_JSON.len(), 9);
        for (file, raw) in EMBEDDED_PERSONAS_JSON {
            let spec = parse_persona_spec(raw).unwrap_or_else(|| panic!("invalid persona JSON: {file}"));
            assert!(!spec.id.is_empty(), "{file}: empty id");
            assert!(!spec.name.is_empty(), "{file}: empty name");
            let hex = spec.accent.strip_prefix('#').unwrap_or("");
            assert!(is_hex_rgb(hex, 6), "{file}: bad accent {}", spec.accent);
            if let Some(rgb) = spec.led_rgb.as_deref() {
                assert!(is_hex_rgb(rgb, 6), "{file}: bad ledRgb {rgb}");
            }
        }
        let cat = builtin_personas();
        assert_eq!(cat.len(), 9);
        assert_eq!(cat[0].id, "default");
    }

    #[test]
    fn resolves_builtin_personas_by_id_name_and_aliases() {
        let cat = builtin_personas();
        assert_eq!(resolve_persona(&cat, "default").map(|p| p.id.as_str()), Some("default"));
        assert_eq!(resolve_persona(&cat, "reset").map(|p| p.id.as_str()), Some("default"));
        assert_eq!(resolve_persona(&cat, "shaniu").map(|p| p.id.as_str()), Some("shaniu"));
        assert_eq!(resolve_persona(&cat, "2001").map(|p| p.id.as_str()), Some("hal9000"));
        assert_eq!(resolve_persona(&cat, "HAL 9000").map(|p| p.id.as_str()), Some("hal9000"));
        assert_eq!(resolve_persona(&cat, "J.A.R.V.I.S.").map(|p| p.id.as_str()), Some("jarvis"));
        assert_eq!(resolve_persona(&cat, "Samantha").map(|p| p.id.as_str()), Some("her"));
        assert_eq!(resolve_persona(&cat, "interstellar").map(|p| p.id.as_str()), Some("tars"));
        assert_eq!(resolve_persona(&cat, "portal").map(|p| p.id.as_str()), Some("glados"));
        assert_eq!(resolve_persona(&cat, "550W").map(|p| p.id.as_str()), Some("moss"));
        assert_eq!(resolve_persona(&cat, "big hero 6").map(|p| p.id.as_str()), Some("baymax"));
        assert!(resolve_persona(&cat, "nonexistent_role").is_none());
    }

    #[test]
    fn loads_custom_and_override_json_personas_from_explicit_dir() {
        let dir = std::env::temp_dir().join(format!("mayphus-persona-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        std::fs::write(
            dir.join("01_override.json"),
            r##"{"id":"hal9000","name":"HAL Custom","prompt":"Custom HAL prompt.","geminiVoice":"Fenrir","accent":"#FF0000"}"##,
        )
        .unwrap();
        std::fs::write(
            dir.join("02_custom.json"),
            r##"{"id":"doraemon","name":"Doraemon","aliases":["robot cat"],"prompt":"You are Doraemon.","geminiVoice":"Puck","accent":"#0EA5E9"}"##,
        )
        .unwrap();
        std::fs::write(dir.join("03_bad.json"), "{not json").unwrap();

        let cat = load_persona_catalog_from_dir(&dir);
        assert_eq!(cat.len(), 10);
        let hal = resolve_persona(&cat, "hal9000").expect("overridden hal9000");
        assert_eq!(hal.name, "HAL Custom");
        assert_eq!(hal.gemini_voice, "Fenrir");
        let dora = resolve_persona(&cat, "robot cat").expect("custom doraemon");
        assert_eq!(dora.id, "doraemon");
        assert_eq!(dora.accent, "#0EA5E9");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merges_params_selects_voice_and_renders_prompt_block() {
        let cat = builtin_personas();
        let def = resolve_persona(&cat, "default").unwrap();
        assert_eq!(effective_voice(def, false, "Charon"), "Charon");
        assert_eq!(effective_voice(def, true, "Tina"), "Tina");
        assert!(render_persona_prompt_block(def, &ActivePersona::default()).is_empty());

        let tars = resolve_persona(&cat, "tars").unwrap();
        assert_eq!(effective_voice(tars, false, "Charon"), "Fenrir");
        assert_eq!(effective_voice(tars, true, "Tina"), "Ethan");
        let active = ActivePersona {
            id: "tars".into(),
            params: [("humor".to_string(), "40".to_string())].into_iter().collect(),
            updated_at_ms: 100,
        };
        let eff = effective_params(tars, &active);
        assert_eq!(eff.get("humor").map(String::as_str), Some("40"));
        assert_eq!(eff.get("honesty").map(String::as_str), Some("90"));
        let block = render_persona_prompt_block(tars, &active);
        assert!(block.contains("TARS"));
        assert!(block.contains("humor=40"));
        assert!(block.contains("honesty=90"));
    }
}
