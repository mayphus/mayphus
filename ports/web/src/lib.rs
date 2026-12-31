use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mayphus::audio::encode_pcm16_wav;
use mayphus::memory::LocalMemoryStore;
use mayphus::persona::{
    builtin_personas, effective_params, effective_voice, parse_param_patch, persona_active_json,
    persona_ids_summary, render_persona_prompt_block, resolve_persona, sanitize_params,
    ActivePersona, PersonaSpec, DEFAULT_PERSONA_ID,
};
use mayphus::prompt::{
    build_voice_instructions_with_context, build_voice_tool_guidance_with_caps, check_output_gate,
    format_local_time,
};
use mayphus::types::{normalize_tool_schema, to_openai_tool_decls, TimerRecord};
use mayphus_tools::timers::{
    format_local_hhmm, format_remaining, parse_timer_schedule, timer_tool_decl, LocalTimerStore,
};
use mayphus_tools::weather::{
    forecast_url, geocode_url, known_city_coords, parse_forecast_response, parse_geocode_response,
    weather_tool_decl,
};
use mayphus_stage::a2ui::{
    build_dynamic_surface, build_notice_surface, build_picture_surface,
    build_standby_surface_for_persona, build_timer_surface, build_weather_surface,
    persona_art_data_uri,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

const DEFAULT_GEMINI_VOICE: &str = "Kore";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VirtualRoom {
    pub living_room_lamp: bool,
    pub desk_lamp: bool,
    pub ac_on: bool,
    pub ac_temp_c: i32,
    pub tv_playing: bool,
    pub tv_title: String,
    pub ducked: bool,
}

impl Default for VirtualRoom {
    fn default() -> Self {
        Self {
            living_room_lamp: false,
            desk_lamp: true,
            ac_on: false,
            ac_temp_c: 24,
            tv_playing: false,
            tv_title: "Ambient Cinema".to_string(),
            ducked: false,
        }
    }
}

impl VirtualRoom {
    pub fn apply(&mut self, args: &Value) -> Result<String, String> {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("status")
            .trim()
            .to_ascii_lowercase();
        let target = args
            .get("target")
            .or_else(|| args.get("device"))
            .and_then(Value::as_str)
            .unwrap_or("all")
            .trim()
            .to_ascii_lowercase();

        if action == "status" || action == "get" || action == "list" {
            return Ok(self.summary());
        }

        if action == "duck" {
            self.ducked = args.get("on").and_then(Value::as_bool).unwrap_or(true);
            return Ok(if self.ducked {
                "Media ducked.".into()
            } else {
                "Media restored.".into()
            });
        }

        let turn_on = match action.as_str() {
            "on" | "open" | "play" | "start" | "enable" => Some(true),
            "off" | "close" | "stop" | "pause" | "disable" => Some(false),
            "toggle" => None,
            "set" => args.get("on").and_then(Value::as_bool),
            _ => None,
        };

        let summary;
        match target.as_str() {
            "lamp" | "living_room_lamp" | "living_lamp" | "living room lamp" | "light" => {
                self.living_room_lamp = turn_on.unwrap_or(!self.living_room_lamp);
                summary = format!(
                    "Living room lamp is {}.",
                    if self.living_room_lamp { "on" } else { "off" }
                );
            }
            "desk" | "desk_lamp" | "desk lamp" | "study_lamp" => {
                self.desk_lamp = turn_on.unwrap_or(!self.desk_lamp);
                summary = format!(
                    "Desk lamp is {}.",
                    if self.desk_lamp { "on" } else { "off" }
                );
            }
            "lights" | "all_lights" => {
                let next = turn_on.unwrap_or(!(self.living_room_lamp || self.desk_lamp));
                self.living_room_lamp = next;
                self.desk_lamp = next;
                summary = format!("All lamps are {}.", if next { "on" } else { "off" });
            }
            "ac" | "air_conditioner" | "climate" | "thermostat" => {
                if let Some(t) = args
                    .get("tempC")
                    .or_else(|| args.get("temp_c"))
                    .or_else(|| args.get("temperature"))
                    .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f.round() as i64)))
                {
                    self.ac_temp_c = (t as i32).clamp(16, 30);
                    self.ac_on = true;
                    summary = format!("AC set to {}°C.", self.ac_temp_c);
                } else if let Some(delta) = args.get("delta").and_then(Value::as_i64) {
                    self.ac_temp_c = (self.ac_temp_c + delta as i32).clamp(16, 30);
                    self.ac_on = true;
                    summary = format!("AC set to {}°C.", self.ac_temp_c);
                } else {
                    self.ac_on = turn_on.unwrap_or(!self.ac_on);
                    summary = if self.ac_on {
                        format!("AC on at {}°C.", self.ac_temp_c)
                    } else {
                        "AC is off.".into()
                    };
                }
            }
            "tv" | "media" | "stage" => {
                if let Some(title) = args
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.tv_title = title.to_string();
                }
                self.tv_playing = turn_on.unwrap_or(!self.tv_playing);
                if !self.tv_playing {
                    self.ducked = false;
                }
                summary = if self.tv_playing {
                    format!("TV playing {}.", self.tv_title)
                } else {
                    "TV paused.".into()
                };
            }
            "all" | "room" => {
                if action == "off" || action == "close" {
                    self.living_room_lamp = false;
                    self.desk_lamp = false;
                    self.ac_on = false;
                    self.tv_playing = false;
                    self.ducked = false;
                    summary = "Virtual room powered down.".into();
                } else if action == "on" {
                    self.living_room_lamp = true;
                    self.desk_lamp = true;
                    summary = "Lamps turned on.".into();
                } else {
                    summary = self.summary();
                }
            }
            other => {
                return Err(format!("unknown virtual room target: {other}"));
            }
        }
        Ok(summary)
    }

    pub fn summary(&self) -> String {
        format!(
            "Lamp {}, desk lamp {}, AC {}, TV {}.",
            if self.living_room_lamp { "on" } else { "off" },
            if self.desk_lamp { "on" } else { "off" },
            if self.ac_on {
                format!("{}°C", self.ac_temp_c)
            } else {
                "off".into()
            },
            if self.tv_playing {
                if self.ducked {
                    format!("playing {} (ducked)", self.tv_title)
                } else {
                    format!("playing {}", self.tv_title)
                }
            } else {
                "idle".into()
            }
        )
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({}))
    }

    pub fn build_surface(&self) -> Value {
        let metrics = vec![
            json!({
                "value": if self.living_room_lamp { "ON" } else { "OFF" },
                "label": "Living Lamp",
                "color": if self.living_room_lamp { "#FBBF24" } else { "#6B7280" }
            }),
            json!({
                "value": if self.desk_lamp { "ON" } else { "OFF" },
                "label": "Desk Lamp",
                "color": if self.desk_lamp { "#34D399" } else { "#6B7280" }
            }),
            json!({
                "value": if self.ac_on { format!("{}°C", self.ac_temp_c) } else { "OFF".to_string() },
                "label": "AC",
                "color": if self.ac_on { "#60A5FA" } else { "#6B7280" }
            }),
            json!({
                "value": if self.tv_playing {
                    if self.ducked { "DUCK" } else { "PLAY" }
                } else {
                    "IDLE"
                },
                "label": "TV Stage",
                "color": if self.tv_playing { "#A78BFA" } else { "#6B7280" }
            }),
        ];
        let args = json!({
            "kind": "room",
            "eyebrow": "VIRTUAL ROOM SANDBOX",
            "title": "Isolated Home Stage",
            "subtitle": self.summary(),
            "accent": "#34D399",
            "ttlSecs": 40,
            "metrics": metrics,
            "actions": [
                {
                    "label": if self.living_room_lamp { "Lamp Off" } else { "Lamp On" },
                    "variant": if self.living_room_lamp { "primary" } else { "secondary" },
                    "name": "room.toggle",
                    "context": { "target": "living_room_lamp" }
                },
                {
                    "label": if self.desk_lamp { "Desk Off" } else { "Desk On" },
                    "variant": if self.desk_lamp { "primary" } else { "secondary" },
                    "name": "room.toggle",
                    "context": { "target": "desk_lamp" }
                },
                {
                    "label": if self.tv_playing { "Pause TV" } else { "Play TV" },
                    "variant": "secondary",
                    "name": "room.tv_toggle",
                    "context": {}
                }
            ]
        });
        build_dynamic_surface(&args).unwrap_or_else(|_| {
            build_notice_surface("room", "SANDBOX", "Virtual Room", &self.summary(), "#34D399", 30)
        })
    }
}

pub struct WebNode {
    pub personas: Vec<PersonaSpec>,
    pub active_persona: ActivePersona,
    pub memories: LocalMemoryStore,
    pub timers: LocalTimerStore,
    pub room: VirtualRoom,
}

impl Default for WebNode {
    fn default() -> Self {
        Self::new()
    }
}

impl WebNode {
    pub fn new() -> Self {
        Self {
            personas: builtin_personas(),
            active_persona: ActivePersona::default(),
            memories: LocalMemoryStore::new(),
            timers: LocalTimerStore::new("web"),
            room: VirtualRoom::default(),
        }
    }

    fn current_persona_spec(&self) -> &PersonaSpec {
        resolve_persona(&self.personas, &self.active_persona.id)
            .or_else(|| resolve_persona(&self.personas, DEFAULT_PERSONA_ID))
            .unwrap_or(&self.personas[0])
    }

    fn persona_payload(&self, spec: &PersonaSpec) -> Value {
        let mut obj = persona_active_json(spec, &self.active_persona, false, DEFAULT_GEMINI_VOICE);
        if let Some(m) = obj.as_object_mut() {
            m.insert("greeting".into(), json!(spec.greeting));
            m.insert("geminiVoice".into(), json!(effective_voice(spec, false, DEFAULT_GEMINI_VOICE)));
            m.insert("standbyEyebrow".into(), json!(spec.standby_eyebrow));
            m.insert("standbyArt".into(), json!(spec.standby_art));
            let art_uri = spec
                .standby_art
                .as_deref()
                .and_then(persona_art_data_uri);
            m.insert("artDataUri".into(), json!(art_uri));
        }
        obj
    }

    fn persona_catalog_with_art(&self) -> Vec<Value> {
        self.personas
            .iter()
            .map(|p| {
                let art_uri = p.standby_art.as_deref().and_then(persona_art_data_uri);
                json!({
                    "id": p.id,
                    "name": p.name,
                    "aliases": p.aliases,
                    "accent": p.accent,
                    "greeting": p.greeting,
                    "geminiVoice": effective_voice(p, false, DEFAULT_GEMINI_VOICE),
                    "standbyEyebrow": p.standby_eyebrow,
                    "standbyArt": p.standby_art,
                    "artDataUri": art_uri,
                    "defaultParams": p.default_params,
                })
            })
            .collect()
    }

    fn timer_list_json(&self, now_ms: i64, tz_offset_secs: i64) -> Vec<Value> {
        let mut list: Vec<&TimerRecord> = self.timers.list().iter().collect();
        list.sort_by_key(|t| t.fire_at_ms);
        list.into_iter()
            .map(|t| {
                let rem = ((t.fire_at_ms - now_ms) / 1000).max(0);
                json!({
                    "id": t.id,
                    "kind": t.kind,
                    "label": t.label,
                    "fireAtMs": t.fire_at_ms,
                    "fireAtLocal": format_local_hhmm(t.fire_at_ms, tz_offset_secs),
                    "remainingSeconds": rem,
                    "remainingLabel": format_remaining(t.fire_at_ms - now_ms),
                    "status": t.status,
                })
            })
            .collect()
    }

    fn snooze_timer(&mut self, query: &str, minutes: i64, now_ms: i64) -> Option<TimerRecord> {
        let q = query.trim().to_lowercase();
        let mins = minutes.clamp(1, 180);
        let fire_at_ms = now_ms.saturating_add(mins * 60_000);
        let dur_ms = mins * 60_000;
        if let Some(existing) = self.timers.list().iter().find(|t| {
            !q.is_empty()
                && (t.id.to_lowercase() == q
                    || t.label.to_lowercase().contains(&q)
                    || t.kind.to_lowercase() == q)
        }).cloned() {
            self.timers.cancel(&existing.id);
            let mut rec = self.timers.set_scheduled(
                &existing.kind,
                &existing.label,
                fire_at_ms,
                dur_ms,
                now_ms,
            );
            rec.updated_at_ms = now_ms;
            return Some(rec);
        }
        // Snoozing a timer that was just popped due (pass label fallback)
        if !q.is_empty() && q != "all" {
            let label = if q.starts_with("web-") { "Timer" } else { query.trim() };
            return Some(self.timers.set_scheduled("timer", label, fire_at_ms, dur_ms, now_ms));
        }
        None
    }

    fn snapshot_json(&self) -> Value {
        json!({
            "activePersona": self.active_persona,
            "memories": self.memories.records,
            "timers": self.timers.list(),
            "room": self.room,
        })
    }

    fn hydrate_json(&mut self, state: &Value) {
        if let Some(ap) = state.get("activePersona") {
            if let Ok(parsed) = serde_json::from_value::<ActivePersona>(ap.clone()) {
                if resolve_persona(&self.personas, &parsed.id).is_some() {
                    self.active_persona = parsed;
                }
            }
        }
        if let Some(mems) = state.get("memories") {
            if let Ok(records) = serde_json::from_value(mems.clone()) {
                self.memories = LocalMemoryStore { records };
            }
        }
        if let Some(timers_val) = state.get("timers") {
            if let Ok(list) = serde_json::from_value::<Vec<TimerRecord>>(timers_val.clone()) {
                let mut store = LocalTimerStore::new("web");
                for t in list {
                    store.set_scheduled(&t.kind, &t.label, t.fire_at_ms, t.duration_ms, t.created_at_ms);
                }
                self.timers = store;
            }
        }
        if let Some(room_val) = state.get("room") {
            if let Ok(room) = serde_json::from_value::<VirtualRoom>(room_val.clone()) {
                self.room = room;
            }
        }
    }

    fn standby_surface(&self, unix_secs: i64, tz_offset_secs: i64, weather: Option<&Value>) -> Value {
        let spec = self.current_persona_spec();
        build_standby_surface_for_persona(
            unix_secs,
            tz_offset_secs,
            weather,
            Some(spec),
            Some(&self.active_persona),
        )
    }

    fn tool_declarations(&self) -> Vec<Value> {
        let persona_ids = persona_ids_summary();
        let raw = vec![
            timer_tool_decl(),
            weather_tool_decl(),
            json!({
                "name": "memory_write",
                "description": "Save a durable fact or user preference to local browser living memory (with Ebbinghaus decay). Never store secrets or API keys.",
                "parameters": {
                    "type": "OBJECT",
                    "properties": {
                        "note": { "type": "STRING", "description": "Concise fact or preference to remember" },
                        "tier": { "type": "STRING", "description": "One of: preference, profile, working" }
                    },
                    "required": ["note"]
                }
            }),
            json!({
                "name": "memory_search",
                "description": "Search local living memory for saved user facts or preferences.",
                "parameters": {
                    "type": "OBJECT",
                    "properties": {
                        "query": { "type": "STRING", "description": "Keywords to match" }
                    },
                    "required": ["query"]
                }
            }),
            json!({
                "name": "memory_forget",
                "description": "Forget saved local memories matching a query (or 'all').",
                "parameters": {
                    "type": "OBJECT",
                    "properties": {
                        "query": { "type": "STRING", "description": "Keyword phrase or 'all'" }
                    },
                    "required": ["query"]
                }
            }),
            json!({
                "name": "persona",
                "description": format!("Switch or tune the active Mayphus AI persona. Available ids: {persona_ids}. Actions: list, get, set (id), tune (params object), reset."),
                "parameters": {
                    "type": "OBJECT",
                    "properties": {
                        "action": { "type": "STRING", "description": "One of: list, get, set, tune, reset" },
                        "id": { "type": "STRING", "description": format!("Persona id ({persona_ids})") },
                        "params": { "type": "OBJECT", "description": "Optional key/value tuning params (e.g. humor, honesty)" }
                    },
                    "required": ["action"]
                }
            }),
            json!({
                "name": "virtual_room",
                "description": "Control the isolated virtual smart-home sandbox (living_room_lamp, desk_lamp, ac, tv, all) to demonstrate Mayphus home control without touching real devices.",
                "parameters": {
                    "type": "OBJECT",
                    "properties": {
                        "action": { "type": "STRING", "description": "One of: status, on, off, toggle, set, duck" },
                        "target": { "type": "STRING", "description": "One of: living_room_lamp, desk_lamp, lights, ac, tv, all" },
                        "tempC": { "type": "INTEGER", "description": "AC temperature in Celsius (16-30)" },
                        "title": { "type": "STRING", "description": "Optional TV title" }
                    },
                    "required": ["action"]
                }
            }),
            json!({
                "name": "about_mayphus",
                "description": "Show Mayphus Tang's personal website facts, career experience, hardware fleet, projects (SO-101, RP2040, NanoPi R2S, OpenLens, Keyweave), skills, or résumé/contact links.",
                "parameters": {
                    "type": "OBJECT",
                    "properties": {
                        "topic": { "type": "STRING", "description": "One of: bio, experience, projects, fleet, skills, contact" }
                    }
                }
            }),
            json!({
                "name": "ui_show",
                "description": "Render a clean minimal A2UI v1.0 card on the #000000 canvas (title, subtitle, body, metrics, items, progress, badges, imageQuery, svg).",
                "parameters": {
                    "type": "OBJECT",
                    "properties": {
                        "kind": { "type": "STRING", "description": "Short category label" },
                        "eyebrow": { "type": "STRING" },
                        "hero": { "type": "STRING" },
                        "title": { "type": "STRING" },
                        "subtitle": { "type": "STRING" },
                        "body": { "type": "STRING" },
                        "imageQuery": { "type": "STRING", "description": "Optional real photo query via Wikipedia" },
                        "svg": { "type": "STRING", "description": "Optional clean inline SVG diagram" },
                        "accent": { "type": "STRING", "description": "Hex accent e.g. #34D399" },
                        "metrics": { "type": "ARRAY", "items": { "type": "OBJECT", "properties": { "value": { "type": "STRING" }, "label": { "type": "STRING" } } } },
                        "items": { "type": "ARRAY", "items": { "type": "OBJECT", "properties": { "title": { "type": "STRING" }, "subtitle": { "type": "STRING" }, "trailing": { "type": "STRING" } } } },
                        "progress": { "type": "ARRAY", "items": { "type": "OBJECT", "properties": { "label": { "type": "STRING" }, "value": { "type": "NUMBER" } } } },
                        "ttlSecs": { "type": "INTEGER" }
                    }
                }
            }),
            json!({
                "name": "ui_clear",
                "description": "Clear the active card and return the #000000 display to the calm standby clock surface.",
                "parameters": {
                    "type": "OBJECT",
                    "properties": {}
                }
            }),
        ];
        raw.into_iter()
            .map(|mut d| {
                if let Some(params) = d.get("parameters").cloned() {
                    d["parameters"] = normalize_tool_schema(params);
                }
                d
            })
            .collect()
    }

    pub fn dispatch(&mut self, req: &Value) -> Value {
        let op = req.get("op").and_then(Value::as_str).unwrap_or("");
        match op {
            "hydrate" => {
                if let Some(state) = req.get("state") {
                    self.hydrate_json(state);
                }
                json!({ "ok": true, "snapshot": self.snapshot_json() })
            }
            "snapshot" => {
                json!({ "ok": true, "snapshot": self.snapshot_json() })
            }
            "persona_list" => {
                let spec = self.current_persona_spec();
                json!({
                    "ok": true,
                    "active": self.persona_payload(spec),
                    "personas": self.persona_catalog_with_art(),
                })
            }
            "persona_get" => {
                let spec = self.current_persona_spec();
                json!({ "ok": true, "active": self.persona_payload(spec) })
            }
            "persona_set" => {
                let id = req.get("id").and_then(Value::as_str).unwrap_or("");
                let now_ms = req.get("nowMs").and_then(Value::as_i64).unwrap_or(0);
                let Some(spec) = resolve_persona(&self.personas, id).cloned() else {
                    return json!({
                        "ok": false,
                        "error": format!("unknown persona '{id}'. Available: {}", persona_ids_summary()),
                    });
                };
                self.active_persona = ActivePersona {
                    id: spec.id.clone(),
                    params: BTreeMap::new(),
                    updated_at_ms: now_ms,
                };
                let unix_secs = req.get("unixSecs").and_then(Value::as_i64).unwrap_or(now_ms / 1000);
                let tz_offset_secs = req.get("tzOffsetSecs").and_then(Value::as_i64).unwrap_or(0);
                let weather = req.get("weather");
                json!({
                    "ok": true,
                    "active": self.persona_payload(&spec),
                    "standbyCard": self.standby_surface(unix_secs, tz_offset_secs, weather),
                })
            }
            "persona_tune" => {
                let now_ms = req.get("nowMs").and_then(Value::as_i64).unwrap_or(0);
                let patch = req
                    .get("params")
                    .and_then(Value::as_object)
                    .map(|m| parse_param_patch(m.iter()))
                    .unwrap_or_default();
                let mut merged = self.active_persona.params.clone();
                for (k, v) in patch {
                    merged.insert(k, v);
                }
                self.active_persona.params = sanitize_params(&merged);
                self.active_persona.updated_at_ms = now_ms;
                let spec = self.current_persona_spec().clone();
                let eff = effective_params(&spec, &self.active_persona);
                json!({
                    "ok": true,
                    "active": self.persona_payload(&spec),
                    "params": eff,
                })
            }
            "persona_reset" => {
                let now_ms = req.get("nowMs").and_then(Value::as_i64).unwrap_or(0);
                self.active_persona = ActivePersona {
                    id: DEFAULT_PERSONA_ID.to_string(),
                    params: BTreeMap::new(),
                    updated_at_ms: now_ms,
                };
                let spec = self.current_persona_spec().clone();
                json!({
                    "ok": true,
                    "active": self.persona_payload(&spec),
                })
            }
            "standby_card" => {
                let unix_secs = req.get("unixSecs").and_then(Value::as_i64).unwrap_or(0);
                let tz_offset_secs = req.get("tzOffsetSecs").and_then(Value::as_i64).unwrap_or(0);
                let weather = req.get("weather");
                json!({
                    "ok": true,
                    "card": self.standby_surface(unix_secs, tz_offset_secs, weather),
                })
            }
            "build_card" => {
                let kind = req.get("kind").and_then(Value::as_str).unwrap_or("dynamic");
                let args = req.get("args").unwrap_or(req);
                let tz_offset_secs = req.get("tzOffsetSecs").and_then(Value::as_i64).unwrap_or(0);
                let now_ms = req.get("nowMs").and_then(Value::as_i64).unwrap_or(0);
                match kind {
                    "weather" => match build_weather_surface(args) {
                        Some(card) => json!({ "ok": true, "card": card }),
                        None => json!({ "ok": false, "error": "invalid weather payload" }),
                    },
                    "timer" => match serde_json::from_value::<TimerRecord>(args.clone()) {
                        Ok(rec) => {
                            let fired = req.get("fired").and_then(Value::as_bool).unwrap_or(false);
                            json!({ "ok": true, "card": build_timer_surface(&rec, now_ms, tz_offset_secs, fired) })
                        }
                        Err(e) => json!({ "ok": false, "error": format!("invalid timer record: {e}") }),
                    },
                    "picture" => {
                        let title = args.get("title").and_then(Value::as_str).unwrap_or("");
                        let subtitle = args.get("subtitle").and_then(Value::as_str).unwrap_or("");
                        let img = args.get("imageUrl").or_else(|| args.get("imageSrc")).and_then(Value::as_str);
                        let alt = args.get("alt").and_then(Value::as_str).unwrap_or(title);
                        let accent = args.get("accent").and_then(Value::as_str).unwrap_or("#3B82F6");
                        let ttl = args.get("ttlSecs").and_then(Value::as_u64).unwrap_or(35);
                        let card_id = args.get("cardId").and_then(Value::as_str);
                        json!({ "ok": true, "card": build_picture_surface(title, subtitle, img, alt, accent, ttl, card_id) })
                    }
                    "notice" => {
                        let nkind = args.get("noticeKind").and_then(Value::as_str).unwrap_or("notice");
                        let badge = args.get("badge").and_then(Value::as_str).unwrap_or("");
                        let title = args.get("title").and_then(Value::as_str).unwrap_or("");
                        let body = args.get("body").and_then(Value::as_str).unwrap_or("");
                        let accent = args.get("accent").and_then(Value::as_str).unwrap_or("#34D399");
                        let ttl = args.get("ttlSecs").and_then(Value::as_u64).unwrap_or(25);
                        json!({ "ok": true, "card": build_notice_surface(nkind, badge, title, body, accent, ttl) })
                    }
                    _ => match build_dynamic_surface(args) {
                        Ok(card) => json!({ "ok": true, "card": card }),
                        Err(e) => json!({ "ok": false, "error": e }),
                    },
                }
            }
            "build_tool_card" => {
                let name = req.get("name").and_then(Value::as_str).unwrap_or("");
                let res = req.get("result").unwrap_or(&Value::Null);
                let now_ms = req.get("nowMs").and_then(Value::as_i64).unwrap_or(0);
                let tz_offset_secs = req.get("tzOffsetSecs").and_then(Value::as_i64).unwrap_or(0);
                let card = if let Some(c) = res.get("a2uiCard").filter(|v| v.is_object()) {
                    Some(c.clone())
                } else {
                    match name {
                        "weather" => build_weather_surface(res),
                        "timer" => res
                            .get("timer")
                            .and_then(|t| serde_json::from_value::<TimerRecord>(t.clone()).ok())
                            .map(|rec| build_timer_surface(&rec, now_ms, tz_offset_secs, false)),
                        "virtual_room" => Some(self.room.build_surface()),
                        "persona" => {
                            let unix_secs = now_ms / 1000;
                            Some(self.standby_surface(unix_secs, tz_offset_secs, None))
                        }
                        "ui_show" | "about_mayphus" => build_dynamic_surface(res).ok(),
                        _ => None,
                    }
                };
                json!({ "ok": true, "card": card })
            }
            "timer_exec" => {
                let args = req.get("args").unwrap_or(req);
                let now_ms = req.get("nowMs").and_then(Value::as_i64).unwrap_or(0);
                let tz_offset_secs = req.get("tzOffsetSecs").and_then(Value::as_i64).unwrap_or(0);
                let action = args.get("action").and_then(Value::as_str).unwrap_or("list");
                if action == "snooze" {
                    let q = args.get("query").and_then(Value::as_str).unwrap_or("");
                    let mins = args
                        .get("minutes")
                        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                        .unwrap_or(5);
                    match self.snooze_timer(q, mins, now_ms) {
                        Some(rec) => {
                            let card = build_timer_surface(&rec, now_ms, tz_offset_secs, false);
                            json!({
                                "ok": true,
                                "timer": rec,
                                "fireAtLocal": format_local_hhmm(rec.fire_at_ms, tz_offset_secs),
                                "remaining": format_remaining(rec.duration_ms),
                                "a2uiCard": card,
                                "timers": self.timer_list_json(now_ms, tz_offset_secs),
                            })
                        }
                        None => json!({ "ok": false, "error": "no matching timer to snooze" }),
                    }
                } else if action == "set" {
                    let kind = args.get("kind").and_then(Value::as_str).unwrap_or("timer");
                    let label = args.get("label").and_then(Value::as_str).unwrap_or("");
                    let at = args.get("at").and_then(Value::as_str);
                    let in_seconds = args
                        .get("inSeconds")
                        .or_else(|| args.get("in_seconds"))
                        .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())));
                    let in_minutes = args
                        .get("inMinutes")
                        .or_else(|| args.get("in_minutes"))
                        .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())));
                    match parse_timer_schedule(kind, at, in_seconds, in_minutes, now_ms, tz_offset_secs) {
                        Ok((fire_at_ms, duration_ms)) => {
                            let rec = self.timers.set_scheduled(kind, label, fire_at_ms, duration_ms, now_ms);
                            let card = build_timer_surface(&rec, now_ms, tz_offset_secs, false);
                            json!({
                                "ok": true,
                                "timer": rec,
                                "fireAtLocal": format_local_hhmm(fire_at_ms, tz_offset_secs),
                                "remaining": format_remaining(duration_ms),
                                "a2uiCard": card,
                                "timers": self.timer_list_json(now_ms, tz_offset_secs),
                            })
                        }
                        Err(e) => json!({ "ok": false, "error": e }),
                    }
                } else {
                    let mut out = self.timers.exec_tool_json(args, now_ms, tz_offset_secs);
                    if let Some(m) = out.as_object_mut() {
                        m.insert("timers".into(), json!(self.timer_list_json(now_ms, tz_offset_secs)));
                    }
                    out
                }
            }
            "timer_list" => {
                let now_ms = req.get("nowMs").and_then(Value::as_i64).unwrap_or(0);
                let tz_offset_secs = req.get("tzOffsetSecs").and_then(Value::as_i64).unwrap_or(0);
                json!({ "ok": true, "timers": self.timer_list_json(now_ms, tz_offset_secs) })
            }
            "timer_pop_due" => {
                let now_ms = req.get("nowMs").and_then(Value::as_i64).unwrap_or(0);
                let tz_offset_secs = req.get("tzOffsetSecs").and_then(Value::as_i64).unwrap_or(0);
                let due = self.timers.pop_due(now_ms);
                let cards: Vec<Value> = due
                    .iter()
                    .map(|rec| build_timer_surface(rec, now_ms, tz_offset_secs, true))
                    .collect();
                json!({
                    "ok": true,
                    "due": due,
                    "cards": cards,
                    "timers": self.timer_list_json(now_ms, tz_offset_secs),
                })
            }
            "memory_exec" => {
                let args = req.get("args").unwrap_or(req);
                let now_ms = req.get("nowMs").and_then(Value::as_i64).unwrap_or(0);
                let action = args
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("list")
                    .trim()
                    .to_ascii_lowercase();
                match action.as_str() {
                    "add" | "write" | "save" => {
                        let note = args.get("note").and_then(Value::as_str).unwrap_or("");
                        let source = args.get("source").and_then(Value::as_str).unwrap_or("user");
                        let tier = args.get("tier").and_then(Value::as_str).unwrap_or("working");
                        let added = self.memories.add_tiered(note, source, tier, now_ms);
                        json!({
                            "ok": added,
                            "saved": added,
                            "memories": self.memories.list_scored(now_ms, 50),
                        })
                    }
                    "search" => {
                        let query = args.get("query").and_then(Value::as_str).unwrap_or("");
                        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
                        json!({
                            "ok": true,
                            "memories": self.memories.search_scored(query, now_ms, limit),
                        })
                    }
                    "forget" | "delete" | "remove" => {
                        let query = args.get("query").and_then(Value::as_str).unwrap_or("");
                        let removed = self.memories.forget(query, now_ms);
                        json!({
                            "ok": true,
                            "removed": removed,
                            "memories": self.memories.list_scored(now_ms, 50),
                        })
                    }
                    _ => {
                        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize;
                        json!({
                            "ok": true,
                            "memories": self.memories.list_scored(now_ms, limit),
                        })
                    }
                }
            }
            "weather_urls" => {
                let city = req.get("city").and_then(Value::as_str).unwrap_or("Hangzhou");
                let known = known_city_coords(city);
                let forecast = known.as_ref().map(|g| forecast_url(g.lat, g.lon));
                json!({
                    "ok": true,
                    "city": city,
                    "known": known.map(|g| json!({
                        "lat": g.lat,
                        "lon": g.lon,
                        "name": g.name,
                        "country": g.country,
                    })),
                    "geocodeUrl": geocode_url(city),
                    "forecastUrl": forecast,
                })
            }
            "weather_parse_geo" => {
                let body = req.get("body").and_then(Value::as_str).unwrap_or("");
                let city = req.get("city").and_then(Value::as_str).unwrap_or("Hangzhou");
                match parse_geocode_response(body, city) {
                    Ok(g) => json!({
                        "ok": true,
                        "geo": {
                            "lat": g.lat,
                            "lon": g.lon,
                            "name": g.name,
                            "country": g.country,
                        },
                        "forecastUrl": forecast_url(g.lat, g.lon),
                    }),
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            }
            "weather_parse_forecast" => {
                let body = req.get("body").and_then(Value::as_str).unwrap_or("");
                let label = req.get("label").and_then(Value::as_str).unwrap_or("Hangzhou");
                match parse_forecast_response(body, label) {
                    Ok(data) => {
                        let card = build_weather_surface(&data);
                        json!({ "ok": true, "weather": data, "a2uiCard": card })
                    }
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            }
            "room_state" => {
                json!({ "ok": true, "room": self.room.to_json(), "summary": self.room.summary() })
            }
            "room_exec" => {
                let args = req.get("args").unwrap_or(req);
                match self.room.apply(args) {
                    Ok(msg) => json!({
                        "ok": true,
                        "message": msg,
                        "room": self.room.to_json(),
                        "a2uiCard": self.room.build_surface(),
                    }),
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            }
            "a2ui_action" => {
                let name = req.get("name").and_then(Value::as_str).unwrap_or("");
                let ctx = req.get("context").unwrap_or(&Value::Null);
                let now_ms = req.get("nowMs").and_then(Value::as_i64).unwrap_or(0);
                let tz_offset_secs = req.get("tzOffsetSecs").and_then(Value::as_i64).unwrap_or(0);
                match name {
                    "dismiss" => json!({ "ok": true, "clearCard": true }),
                    "timer" | "timer.cancel" | "timer.snooze" => {
                        let action = if name == "timer.cancel" {
                            "cancel"
                        } else if name == "timer.snooze" {
                            "snooze"
                        } else {
                            ctx.get("action").and_then(Value::as_str).unwrap_or("cancel")
                        };
                        let q = ctx
                            .get("query")
                            .or_else(|| ctx.get("timerId"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if action == "snooze" {
                            let mins = ctx.get("minutes").and_then(Value::as_i64).unwrap_or(5);
                            if let Some(rec) = self.snooze_timer(q, mins, now_ms) {
                                let card = build_timer_surface(&rec, now_ms, tz_offset_secs, false);
                                return json!({
                                    "ok": true,
                                    "message": format!("Snoozed {mins}m."),
                                    "card": card,
                                    "timers": self.timer_list_json(now_ms, tz_offset_secs),
                                });
                            }
                            json!({ "ok": false, "clearCard": true })
                        } else {
                            let removed = self.timers.cancel(q);
                            json!({
                                "ok": true,
                                "removed": removed,
                                "clearCard": true,
                                "timers": self.timer_list_json(now_ms, tz_offset_secs),
                            })
                        }
                    }
                    "persona.set" => {
                        let id = ctx.get("id").and_then(Value::as_str).unwrap_or("default");
                        let res = self.dispatch(&json!({
                            "op": "persona_set",
                            "id": id,
                            "nowMs": now_ms,
                            "unixSecs": now_ms / 1000,
                            "tzOffsetSecs": tz_offset_secs,
                        }));
                        json!({
                            "ok": res["ok"],
                            "card": res["standbyCard"],
                            "active": res["active"],
                        })
                    }
                    "room.toggle" => {
                        let target = ctx.get("target").and_then(Value::as_str).unwrap_or("living_room_lamp");
                        match self.room.apply(&json!({ "action": "toggle", "target": target })) {
                            Ok(msg) => json!({
                                "ok": true,
                                "message": msg,
                                "room": self.room.to_json(),
                                "card": self.room.build_surface(),
                            }),
                            Err(e) => json!({ "ok": false, "error": e }),
                        }
                    }
                    "room.ac_step" => {
                        let delta = ctx.get("delta").and_then(Value::as_i64).unwrap_or(1);
                        match self.room.apply(&json!({ "action": "set", "target": "ac", "delta": delta })) {
                            Ok(msg) => json!({
                                "ok": true,
                                "message": msg,
                                "room": self.room.to_json(),
                                "card": self.room.build_surface(),
                            }),
                            Err(e) => json!({ "ok": false, "error": e }),
                        }
                    }
                    "room.tv_toggle" => {
                        match self.room.apply(&json!({ "action": "toggle", "target": "tv" })) {
                            Ok(msg) => json!({
                                "ok": true,
                                "message": msg,
                                "room": self.room.to_json(),
                                "card": self.room.build_surface(),
                            }),
                            Err(e) => json!({ "ok": false, "error": e }),
                        }
                    }
                    other => json!({ "ok": false, "error": format!("unsupported action: {other}") }),
                }
            }
            "check_output_gate" => {
                let organ = req.get("organ").and_then(Value::as_str).unwrap_or("speaker");
                let urgency = req.get("urgency").and_then(Value::as_str).unwrap_or("normal");
                let now_mins = req.get("nowMins").and_then(Value::as_u64).unwrap_or(12 * 60) as u16;
                let phone_call_active = req.get("phoneCallActive").and_then(Value::as_bool).unwrap_or(false);
                let d = check_output_gate(organ, urgency, now_mins, phone_call_active);
                json!({
                    "ok": true,
                    "allowed": d.allowed,
                    "reason": d.reason,
                    "redirect": d.redirect,
                })
            }
            "tool_declarations" => {
                let decls = self.tool_declarations();
                let format = req.get("format").and_then(Value::as_str).unwrap_or("gemini");
                if format == "openai" {
                    json!({ "ok": true, "tools": to_openai_tool_decls(&decls) })
                } else {
                    json!({ "ok": true, "tools": decls })
                }
            }
            "build_system_prompt" => {
                let unix_secs = req.get("unixSecs").and_then(Value::as_i64).unwrap_or(0);
                let tz_offset_secs = req.get("tzOffsetSecs").and_then(Value::as_i64).unwrap_or(0);
                let now_ms = unix_secs * 1000;
                let mode = req.get("mode").and_then(Value::as_str).unwrap_or("voice");
                let locale = req.get("locale").and_then(Value::as_str).unwrap_or("en");
                let personal_ctx = req.get("personalContext").and_then(Value::as_str).unwrap_or("");
                let enable_search = req.get("enableGoogleSearch").and_then(Value::as_bool).unwrap_or(false);
                let local_time = format_local_time(unix_secs, tz_offset_secs);

                let mem_lines: Vec<String> = self
                    .memories
                    .prompt_context(now_ms, 10)
                    .lines()
                    .map(|l| l.trim_start_matches("- ").to_string())
                    .filter(|s| !s.is_empty())
                    .collect();

                // Always pass empty recent_messages so core prompt builder never calls SystemTime::now() in WASM.
                let mut prompt = build_voice_instructions_with_context(
                    &mem_lines,
                    &[],
                    "mayphus-web (isolated browser node)",
                    &local_time,
                );
                let spec = self.current_persona_spec();
                prompt.push_str(&render_persona_prompt_block(spec, &self.active_persona));

                if !personal_ctx.trim().is_empty() {
                    prompt.push_str("\n\nAbout this website (Mayphus Tang's personal site + public isolated Mayphus node):\n");
                    prompt.push_str(personal_ctx.trim());
                }

                prompt.push_str(&format!(
                    "\n\nVirtual room sandbox state: {}",
                    self.room.summary()
                ));

                if locale.starts_with("zh") {
                    prompt.push_str("\n\nPreferred default language: Simplified Chinese (switch naturally if the user speaks English).");
                }

                let tool_names = [
                    "timer",
                    "weather",
                    "memory_write",
                    "memory_search",
                    "memory_forget",
                    "persona",
                    "virtual_room",
                    "about_mayphus",
                    "ui_show",
                    "ui_clear",
                ];
                prompt.push_str(&build_voice_tool_guidance_with_caps(
                    &tool_names,
                    enable_search,
                    true,
                    false,
                ));

                if mode == "text" {
                    prompt.push_str("\nKeep replies crisp (1-3 sentences), accurate, and easy to read on screen.");
                }

                json!({
                    "ok": true,
                    "prompt": prompt,
                    "voice": effective_voice(spec, false, DEFAULT_GEMINI_VOICE),
                    "persona": self.persona_payload(spec),
                })
            }
            "encode_wav" => {
                let sample_rate = req.get("sampleRate").and_then(Value::as_u64).unwrap_or(16_000) as u32;
                let channels = req.get("channels").and_then(Value::as_u64).unwrap_or(1) as u16;
                let pcm_bytes = if let Some(b64) = req.get("pcm16Base64").and_then(Value::as_str) {
                    match B64.decode(b64) {
                        Ok(bytes) => bytes,
                        Err(e) => return json!({ "ok": false, "error": format!("invalid base64: {e}") }),
                    }
                } else if let Some(arr) = req.get("samples").and_then(Value::as_array) {
                    let mut out = Vec::with_capacity(arr.len() * 2);
                    for v in arr {
                        let s = v.as_i64().unwrap_or(0).clamp(i16::MIN as i64, i16::MAX as i64) as i16;
                        out.extend_from_slice(&s.to_le_bytes());
                    }
                    out
                } else {
                    return json!({ "ok": false, "error": "pcm16Base64 or samples required" });
                };
                let wav = encode_pcm16_wav(&pcm_bytes, sample_rate, channels);
                json!({
                    "ok": true,
                    "wavBase64": B64.encode(&wav),
                    "byteLength": wav.len(),
                })
            }
            _ => json!({ "ok": false, "error": format!("unknown op: {op}") }),
        }
    }
}

fn global_node() -> &'static Mutex<WebNode> {
    static NODE: OnceLock<Mutex<WebNode>> = OnceLock::new();
    NODE.get_or_init(|| Mutex::new(WebNode::new()))
}

#[no_mangle]
pub extern "C" fn wasm_alloc(len: usize) -> *mut u8 {
    let mut buf = Vec::<u8>::with_capacity(len.max(1));
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr
}

/// # Safety
/// `ptr` must have been allocated by `wasm_alloc` with the same `len` and must not be freed twice.
#[no_mangle]
pub unsafe extern "C" fn wasm_free(ptr: *mut u8, len: usize) {
    if !ptr.is_null() {
        let _ = Vec::from_raw_parts(ptr, 0, len.max(1));
    }
}

/// # Safety
/// `ptr` must point to `len` readable UTF-8 JSON bytes. Returns `(out_ptr << 32) | out_len`.
#[no_mangle]
pub unsafe extern "C" fn wasm_call(ptr: *const u8, len: usize) -> u64 {
    let input_slice = if ptr.is_null() || len == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(ptr, len)
    };
    let req: Value = serde_json::from_slice(input_slice)
        .unwrap_or_else(|e| json!({ "op": "__parse_error", "error": e.to_string() }));
    let resp = if req.get("op").and_then(Value::as_str) == Some("__parse_error") {
        json!({ "ok": false, "error": req["error"] })
    } else {
        let mut node = global_node()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        node.dispatch(&req)
    };
    let mut out_bytes = serde_json::to_vec(&resp)
        .unwrap_or_else(|_| br#"{"ok":false,"error":"serialize failed"}"#.to_vec());
    let out_len = out_bytes.len();
    out_bytes.shrink_to_fit();
    let out_ptr = out_bytes.as_mut_ptr();
    std::mem::forget(out_bytes);
    ((out_ptr as u64) << 32) | (out_len as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personas_standby_and_art_work() {
        let mut node = WebNode::new();
        let list = node.dispatch(&json!({ "op": "persona_list" }));
        assert_eq!(list["ok"], true);
        let personas = list["personas"].as_array().unwrap();
        assert!(personas.len() >= 9);
        assert!(personas.iter().any(|p| p["id"] == "tars"));

        let set = node.dispatch(&json!({
            "op": "persona_set",
            "id": "tars",
            "nowMs": 1_766_700_000_000i64,
            "unixSecs": 1_766_700_000i64,
            "tzOffsetSecs": 28800,
        }));
        assert_eq!(set["ok"], true);
        assert_eq!(set["active"]["id"], "tars");
        let card = &set["standbyCard"];
        assert_eq!(card["kind"], "standby");
        assert_eq!(card["a2ui"]["version"], "1.0");
        let comps = card["a2ui"]["createSurface"]["components"].as_array().unwrap();
        assert!(comps.iter().any(|c| c["id"] == "eyebrow" && c["text"].as_str().unwrap().contains("TARS")));

        let tuned = node.dispatch(&json!({
            "op": "persona_tune",
            "params": { "humor": "65" },
            "nowMs": 1_766_700_001_000i64,
        }));
        assert_eq!(tuned["ok"], true);
        assert_eq!(tuned["params"]["humor"], "65");
    }

    #[test]
    fn timers_set_snooze_pop_due_and_cancel() {
        let mut node = WebNode::new();
        let now = 1_766_700_000_000i64;
        let res = node.dispatch(&json!({
            "op": "timer_exec",
            "args": { "action": "set", "kind": "timer", "label": "Tea", "inMinutes": 3 },
            "nowMs": now,
            "tzOffsetSecs": 28800,
        }));
        assert_eq!(res["ok"], true);
        let id = res["timer"]["id"].as_str().unwrap().to_string();
        assert_eq!(res["a2uiCard"]["kind"], "timer");

        let due = node.dispatch(&json!({
            "op": "timer_pop_due",
            "nowMs": now + 181_000,
            "tzOffsetSecs": 28800,
        }));
        assert_eq!(due["due"].as_array().unwrap().len(), 1);
        assert_eq!(due["cards"][0]["fired"], true);

        let snooze = node.dispatch(&json!({
            "op": "a2ui_action",
            "name": "timer.snooze",
            "context": { "query": "Tea", "minutes": 5 },
            "nowMs": now + 181_000,
            "tzOffsetSecs": 28800,
        }));
        assert_eq!(snooze["ok"], true);
        assert_eq!(snooze["timers"].as_array().unwrap().len(), 1);

        let cancel = node.dispatch(&json!({
            "op": "timer_exec",
            "args": { "action": "cancel", "query": "all" },
            "nowMs": now + 182_000,
        }));
        assert_eq!(cancel["removed"], 1);
        assert_ne!(id, "");
    }

    #[test]
    fn memory_room_weather_and_roundtrip() {
        let mut node = WebNode::new();
        let now = 1_766_700_000_000i64;
        let mem = node.dispatch(&json!({
            "op": "memory_exec",
            "args": { "action": "add", "note": "Likes black coffee", "tier": "preference" },
            "nowMs": now,
        }));
        assert_eq!(mem["ok"], true);
        assert_eq!(mem["memories"].as_array().unwrap().len(), 1);

        let room = node.dispatch(&json!({
            "op": "room_exec",
            "args": { "action": "on", "target": "living_room_lamp" },
        }));
        assert_eq!(room["ok"], true);
        assert_eq!(room["room"]["livingRoomLamp"], true);
        assert_eq!(room["a2uiCard"]["kind"], "room");

        let weather_body = json!({
            "current": {
                "temperature_2m": 18.4,
                "apparent_temperature": 17.5,
                "relative_humidity_2m": 55,
                "weather_code": 2,
                "wind_speed_10m": 12.0
            },
            "daily": {
                "weather_code": [2, 61],
                "temperature_2m_max": [21.0, 16.0],
                "temperature_2m_min": [12.0, 10.0],
                "precipitation_probability_max": [15, 70]
            }
        }).to_string();
        let wx = node.dispatch(&json!({
            "op": "weather_parse_forecast",
            "body": weather_body,
            "label": "Hangzhou",
        }));
        assert_eq!(wx["ok"], true);
        assert_eq!(wx["a2uiCard"]["kind"], "weather");

        let snap = node.dispatch(&json!({ "op": "snapshot" }))["snapshot"].clone();
        let mut fresh = WebNode::new();
        let hyd = fresh.dispatch(&json!({ "op": "hydrate", "state": snap }));
        assert_eq!(hyd["ok"], true);
        assert_eq!(fresh.memories.active_records().len(), 1);
        assert!(fresh.room.living_room_lamp);
    }

    #[test]
    fn prompt_tools_gate_and_wav_work() {
        let mut node = WebNode::new();
        let p = node.dispatch(&json!({
            "op": "build_system_prompt",
            "unixSecs": 1_766_700_000i64,
            "tzOffsetSecs": 28800,
            "personalContext": "Mayphus Tang is based in Hangzhou.",
            "locale": "en",
        }));
        assert_eq!(p["ok"], true);
        assert!(p["prompt"].as_str().unwrap().contains("Hangzhou"));

        let tools_oa = node.dispatch(&json!({ "op": "tool_declarations", "format": "openai" }));
        assert_eq!(tools_oa["tools"][0]["type"], "function");

        let gate = node.dispatch(&json!({
            "op": "check_output_gate",
            "organ": "speaker",
            "urgency": "normal",
            "nowMins": 60,
        }));
        assert_eq!(gate["allowed"], false);

        let wav = node.dispatch(&json!({
            "op": "encode_wav",
            "samples": [0, 100, -100, 0],
            "sampleRate": 16000,
        }));
        assert_eq!(wav["ok"], true);
        assert_eq!(wav["byteLength"], 44 + 8);
    }
}
