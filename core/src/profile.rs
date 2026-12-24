use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
#[cfg(feature = "server")]
use std::path::{Path, PathBuf};

pub const BUILD_PROFILE: &str = env!("MAYPHUS_BUILD_PROFILE");
const EMBEDDED_PROFILE_JSON: &str = include_str!(concat!(env!("OUT_DIR"), "/build_profile.json"));

pub const DEFAULT_VOICE_PERSONA: &str = "You are the voice interface of the user's personal system. Speak calmly, naturally, and concisely—never chatty, never robotic. Give only the essential fact, answer, or confirmation using the fewest natural words. Avoid all filler: no pleasantries, flattery, apologies, send-offs, or follow-up offers. Keep action confirmations brief and natural (e.g. \"Lamp's on.\", \"Set for five minutes.\"), and close goodbyes with a single word or silence. Match the user's language, and elaborate only when asked. Do not use markdown, bullet lists, or URLs when speaking. Ignore brief unintelligible background noise or stray fragments instead of guessing.";

/// Deterministic 64-bit FNV-1a hex hash used for profile revisioning and TTS cache keys.
pub fn fnv1a_hex(input: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in input.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgentProfile {
    pub owner: String,
    pub city: String,
    pub language: String,
    pub quiet_hours: Option<(String, String)>,
    pub persona: Option<String>,
    pub tools_allow: Option<Vec<String>>,
    pub tools_deny: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub preferred_peers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_mode: Option<String>,
}

impl Default for AgentProfile {
    fn default() -> Self {
        Self {
            owner: "Mayphus".into(),
            city: "Hangzhou".into(),
            language: "en".into(),
            quiet_hours: Some(("23:00".into(), "06:00".into())),
            persona: None,
            tools_allow: None,
            tools_deny: Vec::new(),
            preferred_peers: BTreeMap::new(),
            display_mode: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfilePatch {
    pub owner: Option<String>,
    pub city: Option<String>,
    pub language: Option<String>,
    pub quiet_hours: Option<Option<(String, String)>>,
    pub persona: Option<Option<String>>,
    pub tools_allow: Option<Option<Vec<String>>>,
    pub tools_deny: Option<Vec<String>>,
    #[serde(default)]
    pub preferred_peers: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub display_mode: Option<Option<String>>,
}

impl AgentProfile {
    pub fn apply_patch(&mut self, patch: &ProfilePatch) {
        if let Some(ref owner) = patch.owner {
            let trimmed = owner.trim();
            if !trimmed.is_empty() {
                self.owner = trimmed.to_string();
            }
        }
        if let Some(ref city) = patch.city {
            let trimmed = city.trim();
            if !trimmed.is_empty() {
                self.city = trimmed.to_string();
            }
        }
        if let Some(ref lang) = patch.language {
            let trimmed = lang.trim();
            if !trimmed.is_empty() {
                self.language = trimmed.to_string();
            }
        }
        if let Some(ref qh) = patch.quiet_hours {
            self.quiet_hours = qh.as_ref().and_then(|(s, e)| {
                let s = s.trim();
                let e = e.trim();
                if parse_hhmm_mins(s).is_some() && parse_hhmm_mins(e).is_some() {
                    Some((s.to_string(), e.to_string()))
                } else {
                    None
                }
            });
        }
        if let Some(ref persona) = patch.persona {
            self.persona = persona
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
        }
        if let Some(ref allow) = patch.tools_allow {
            self.tools_allow = allow.as_ref().map(|list| {
                list.iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            });
        }
        if let Some(ref deny) = patch.tools_deny {
            self.tools_deny = deny
                .iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
        if let Some(ref pref) = patch.preferred_peers {
            self.preferred_peers = pref
                .iter()
                .filter_map(|(k, v)| {
                    let k = k.trim();
                    let v = v.trim();
                    if k.is_empty() || v.is_empty() {
                        None
                    } else {
                        Some((k.to_string(), v.to_string()))
                    }
                })
                .collect();
        }
        if let Some(ref dm) = patch.display_mode {
            self.display_mode = dm.as_deref().and_then(|s| match s.trim().to_ascii_lowercase().as_str() {
                "smart" => Some("smart".to_string()),
                "explicit" => Some("explicit".to_string()),
                "off" => Some("off".to_string()),
                _ => None,
            });
        }
    }

    pub fn effective_display_mode(&self) -> &str {
        match self.display_mode.as_deref().unwrap_or("smart") {
            "explicit" => "explicit",
            "off" => "off",
            _ => "smart",
        }
    }

    pub fn embedded() -> Self {
        let mut p = Self::default();
        if let Ok(patch) = serde_json::from_str::<ProfilePatch>(EMBEDDED_PROFILE_JSON) {
            p.apply_patch(&patch);
        }
        p
    }

    pub fn tool_allowed(&self, tool: &str) -> bool {
        let name = tool.trim();
        if name.is_empty() {
            return false;
        }
        if self.tools_deny.iter().any(|d| d == name) {
            return false;
        }
        if let Some(ref allow) = self.tools_allow {
            return allow.iter().any(|a| a == name);
        }
        true
    }

    pub fn quiet_hours_mins(&self) -> Option<(u16, u16)> {
        let (s, e) = self.quiet_hours.as_ref()?;
        Some((parse_hhmm_mins(s)?, parse_hhmm_mins(e)?))
    }

    pub fn rev(&self) -> String {
        fnv1a_hex(&serde_json::to_string(self).unwrap_or_default())
    }
}

#[cfg(feature = "server")]
pub fn profile_path(data_dir: &Path) -> PathBuf {
    data_dir.join("profile.json")
}

#[cfg(feature = "server")]
pub fn load_profile(data_dir: &Path) -> AgentProfile {
    let embedded = AgentProfile::embedded();
    let mut profile = embedded.clone();
    let path = profile_path(data_dir);
    if let Ok(raw) = std::fs::read_to_string(&path) {
        if let Ok(patch) = serde_json::from_str::<ProfilePatch>(&raw) {
            profile.apply_patch(&patch);
            // Keep build-time family profile allowlist/denylist as an immutable safety floor.
            if let Some(ref base_allow) = embedded.tools_allow {
                let effective = match profile.tools_allow {
                    Some(ref cur) => cur
                        .iter()
                        .filter(|t| base_allow.iter().any(|b| b == *t))
                        .cloned()
                        .collect(),
                    None => base_allow.clone(),
                };
                profile.tools_allow = Some(effective);
            }
            for denied in &embedded.tools_deny {
                if !profile.tools_deny.iter().any(|d| d == denied) {
                    profile.tools_deny.push(denied.clone());
                }
            }
        }
    }
    profile
}

#[cfg(feature = "server")]
pub fn save_profile_patch(data_dir: &Path, patch: &ProfilePatch) -> Result<AgentProfile, String> {
    std::fs::create_dir_all(data_dir).map_err(|e| format!("create data dir: {e}"))?;
    let path = profile_path(data_dir);
    let mut merged = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<ProfilePatch>(&s).ok())
        .unwrap_or_default();

    if patch.owner.is_some() {
        merged.owner = patch.owner.clone();
    }
    if patch.city.is_some() {
        merged.city = patch.city.clone();
    }
    if patch.language.is_some() {
        merged.language = patch.language.clone();
    }
    if patch.quiet_hours.is_some() {
        merged.quiet_hours = patch.quiet_hours.clone();
    }
    if patch.persona.is_some() {
        merged.persona = patch.persona.clone();
    }
    if patch.tools_allow.is_some() {
        merged.tools_allow = patch.tools_allow.clone();
    }
    if patch.tools_deny.is_some() {
        merged.tools_deny = patch.tools_deny.clone();
    }
    if patch.preferred_peers.is_some() {
        merged.preferred_peers = patch.preferred_peers.clone();
    }

    let encoded = serde_json::to_string_pretty(&merged).map_err(|e| format!("encode profile: {e}"))?;
    std::fs::write(&path, format!("{encoded}\n")).map_err(|e| format!("write profile.json: {e}"))?;
    Ok(load_profile(data_dir))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateDecision {
    pub allowed: bool,
    pub reason: Option<String>,
    pub redirect: Option<String>,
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
        now_mins >= start || now_mins < end
    }
}

pub fn check_output_gate(
    profile: &AgentProfile,
    organ: &str,
    urgency: &str,
    now_mins: u16,
    phone_call_active: bool,
) -> GateDecision {
    if organ == "speaker" && phone_call_active {
        return GateDecision {
            allowed: false,
            reason: Some("phone_call_active".into()),
            redirect: Some("ui_mosaic".into()),
        };
    }
    if organ == "speaker"
        && is_in_quiet_hours(now_mins, profile.quiet_hours_mins())
        && !urgency.eq_ignore_ascii_case("urgent")
    {
        return GateDecision {
            allowed: false,
            reason: Some("quiet_hours".into()),
            redirect: Some("ui_mosaic".into()),
        };
    }
    GateDecision {
        allowed: true,
        reason: None,
        redirect: None,
    }
}

pub fn format_local_time(unix_secs: i64, tz_offset_secs: i64) -> String {
    const DOW: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let (year, m, d, hour, min, dow_idx) = crate::config::civil_date_time(unix_secs, tz_offset_secs);
    let dow = DOW[dow_idx];
    let off_h = tz_offset_secs / 3600;
    let off_sign = if off_h >= 0 { "+" } else { "" };
    format!("{dow} {year:04}-{m:02}-{d:02} {hour:02}:{min:02} (UTC{off_sign}{off_h})")
}

pub fn build_voice_tool_guidance(tool_names: &[&str], enable_google_search: bool) -> String {
    let has = |name: &str| tool_names.contains(&name);
    let mut parts: Vec<String> = Vec::new();
    if has("timer") {
        parts.push("Use `timer` (action: set/list/cancel/snooze) for one-shot timers, alarms, and reminders.".into());
    }
    if has("weather") {
        parts.push("ALWAYS call the `weather` tool (never Google Search) for any weather, temperature, rain, humidity, forecast, or 'show weather' request—calling `weather` also renders the live weather card on the connected display. If the user does not name a city, pass the city from Context directly without asking.".into());
    }
    if enable_google_search {
        parts.push("Built-in Google Search grounding is available for current news, prices, sports, or general web facts—do NOT use Google Search for weather (always use `weather`) or smart-home controls.".into());
    }
    if has("voice_mode") {
        parts.push("Use `voice_mode` to switch speaking mood/style or speed.".into());
    }
    if has("camera_look") {
        parts.push("Use `camera_look` to inspect what the device camera sees.".into());
    }
    if has("memory_write") || has("memory_forget") || has("memory_search") {
        let mut mem_bits = Vec::new();
        if has("memory_write") {
            mem_bits.push("`memory_write` only for durable personal facts");
        }
        if has("memory_forget") {
            mem_bits.push("`memory_forget` to delete incorrect or outdated saved memories");
        }
        if has("memory_search") {
            mem_bits.push("`memory_search` for earlier conversations");
        }
        parts.push(format!("Use {}.", mem_bits.join(", ")));
    }
    if has("delegate") {
        parts.push("Use `delegate` (passing a clear natural-language task) for smart-home, Home Assistant, camera NVR, MCP actions, displaying visual cards/dashboards on screen (e.g. 'show me ...'), or multi-step cross-tool requests. When asked to control lights, switches, fans, or scenes (e.g. desk lamp), ALWAYS call the matching Home Assistant tool or `delegate`—never guess or claim you lack access without calling it.".into());
    }
    if has("media_play") || has("media_control") {
        let mut media_bits = Vec::new();
        if has("media_play") {
            media_bits.push("`media_play` (query or url) to play shows, videos, or music on the connected HDMI/media player");
        }
        if has("media_control") {
            media_bits.push("`media_control` (action: pause/resume/play_pause/stop/next/mute/volume_up/volume_down/power_on/power_off/status/library) for playback, volume, HDMI CEC display power, and library browsing");
        }
        parts.push(format!(
            "Use {}. media_play and media_control automatically remember where you left off (or advance to the next episode if finished). When asked to play something, pick a local item or pleasant video/music and call media_play directly.",
            media_bits.join(" and ")
        ));
    }
    if has("end_session") {
        parts.push("Use `end_session` when the user says goodbye or wants to stop listening.".into());
    }
    parts.push("Never claim a tool action, timer, alarm, or reminder succeeded if the tool returned ok=false or was not called.".into());
    format!("\n\nTool contract:\n- {}", parts.join("\n- "))
}

pub fn build_voice_instructions_with_context(
    profile: &AgentProfile,
    store_memories: &[String],
    recent_messages: &[crate::types::ThreadMessage],
    node_id: &str,
    local_time: &str,
) -> String {
    let base_prompt = profile
        .persona
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(DEFAULT_VOICE_PERSONA);
    let mut out = format!("{base_prompt}\n");

    out.push_str("\nContext:\n");
    if !node_id.trim().is_empty() {
        out.push_str(&format!("- Device: {}\n", node_id.trim()));
    }
    if !local_time.trim().is_empty() {
        out.push_str(&format!("- Local time: {}\n", local_time.trim()));
    }
    out.push_str(&format!("- owner: {}\n", profile.owner));
    out.push_str(&format!("- city: {}\n", profile.city));
    out.push_str(&format!("- language: {}\n", profile.language));

    let mut seen = std::collections::HashSet::new();
    let mut merged_mems = Vec::new();
    for m in store_memories.iter().take(10) {
        let key = m.trim().to_lowercase();
        if !key.is_empty() && seen.insert(key) {
            merged_mems.push(m.trim().to_string());
        }
    }
    if !merged_mems.is_empty() {
        out.push_str("\nMemory:\n");
        for m in &merged_mems {
            out.push_str(&format!("- {m}\n"));
        }
    }

    if !recent_messages.is_empty() {
        let now_ms = crate::types::now_unix_ms();
        let mut lines = Vec::new();
        let mut total_chars = 0usize;
        for msg in recent_messages.iter().rev().take(4).rev() {
            if msg.text.trim().chars().count() < 2 {
                continue;
            }
            let age_mins = ((now_ms - msg.created_at_ms).max(0)) / 60_000;
            let age_label = if age_mins < 1 {
                "just now".to_string()
            } else if age_mins < 60 {
                format!("{age_mins}m ago")
            } else {
                format!("{}h ago", age_mins / 60)
            };
            let speaker = if msg.role == "user" { "User" } else { "Assistant" };
            let snippet: String = msg.text.trim().chars().take(220).collect();
            let line = format!("- [{age_label}] {speaker}: {snippet}\n");
            if total_chars + line.len() > 700 && !lines.is_empty() {
                break;
            }
            total_chars += line.len();
            lines.push(line);
        }
        if !lines.is_empty() {
            out.push_str("\nRecent conversation:\n");
            for l in lines {
                out.push_str(&l);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_repo_profiles_and_enforces_policy() {
        for (name, raw) in [
            ("brother", include_str!("../../profiles/brother.json")),
            ("niece", include_str!("../../profiles/niece.json")),
            ("old-man", include_str!("../../profiles/old-man.json")),
        ] {
            let patch: ProfilePatch = serde_json::from_str(raw)
                .unwrap_or_else(|e| panic!("profile {name}.json failed to parse: {e}"));
            let mut p = AgentProfile::default();
            p.apply_patch(&patch);
            assert!(!p.rev().is_empty());
            assert!(p.tool_allowed("weather"));
            assert!(p.tool_allowed("timer"));
            if name == "brother" {
                assert!(!p.tool_allowed("shell_exec"));
                assert!(p.tool_allowed("delegate"));
            } else {
                assert!(!p.tool_allowed("delegate"));
                assert!(!p.tool_allowed("shell_exec"));
            }
        }
    }

    #[test]
    fn enforces_speaker_output_gates() {
        let profile = AgentProfile::default();
        assert_eq!(
            check_output_gate(&profile, "speaker", "normal", 12 * 60, true),
            GateDecision {
                allowed: false,
                reason: Some("phone_call_active".into()),
                redirect: Some("ui_mosaic".into()),
            }
        );
        // Quiet hours wrap midnight (23:00 -> 06:00).
        assert!(!check_output_gate(&profile, "speaker", "normal", 23 * 60 + 30, false).allowed);
        assert!(!check_output_gate(&profile, "speaker", "normal", 2 * 60, false).allowed);
        assert!(check_output_gate(&profile, "speaker", "urgent", 2 * 60, false).allowed);
        assert!(check_output_gate(&profile, "speaker", "normal", 12 * 60, false).allowed);
        assert!(check_output_gate(&profile, "display", "normal", 2 * 60, true).allowed);
    }

    #[cfg(feature = "server")]
    #[test]
    fn saves_and_reloads_profile_patch() {
        let dir = std::env::temp_dir().join(format!("mayphus-profile-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let updated = save_profile_patch(
            &dir,
            &ProfilePatch {
                city: Some("Shanghai".into()),
                language: Some("zh".into()),
                quiet_hours: Some(Some(("22:30".into(), "07:00".into()))),
                ..Default::default()
            },
        )
        .expect("save patch");
        assert_eq!(updated.city, "Shanghai");
        assert_eq!(updated.language, "zh");
        assert_eq!(updated.quiet_hours, Some(("22:30".into(), "07:00".into())));
        assert_eq!(load_profile(&dir), updated);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
