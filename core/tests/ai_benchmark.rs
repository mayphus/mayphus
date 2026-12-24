use mayphus_core::a2ui::build_search_surface_from_grounding;
use mayphus_core::agent::builtin_agent_tool_decls;
use mayphus_core::gemini::build_gemini_live_setup;
use mayphus_core::profile::{check_output_gate, AgentProfile, ProfilePatch};
use mayphus_core::store::{memory_recall_score, NodeStore, MEMORY_VOICE_MIN_SCORE};
use mayphus_core::timers::{
    build_timer_card, format_local_hhmm, format_remaining, parse_timer_schedule,
};
use mayphus_core::voice::{
    build_tool_card, encode_realtime_image_frame, resolve_voice_speed,
    should_suppress_media_duck_restore_tool, voice_mode_directive,
};
use serde_json::json;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mayphus-bench-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[test]
fn bench_01_weather_card_pure_a2ui() {
    let res = json!({
        "ok": true,
        "result": {
            "location": "Hangzhou & West Lake",
            "condition": "Light Rain",
            "temperature_c": 18.4,
            "feels_like_c": 17.0,
            "humidity_pct": 82.0,
            "wind_kmh": 14.0,
            "today": { "low_c": 14.0, "high_c": 21.0, "rain_prob_pct": 70.0 }
        }
    });
    let card = build_tool_card("weather", &res).expect("weather card");
    assert_eq!(card["type"], "show_card");
    assert_eq!(card["kind"], "weather");
    assert_eq!(card["a2ui"]["version"], "0.8");
    assert!(card.get("title").is_none());
    assert!(card.get("svg").is_none());
    let comps = card["a2ui"]["components"].as_array().unwrap();
    assert!(comps.iter().any(|c| c["id"] == "temp" && c["component"]["Text"]["text"] == "18°"));
    assert!(comps.iter().any(|c| c["id"] == "sub" && c["component"]["Text"]["text"].as_str().unwrap().contains("Hangzhou & West Lake")));
    assert!(comps.iter().any(|c| c["component"]["Badge"]["text"] == "Rain 70%"));
}

#[test]
fn bench_02_grounding_a2ui_surface() {
    let grounding = json!({
        "webSearchQueries": ["今天杭州亚运会新闻 & 动态"],
        "groundingChunks": [
            { "web": { "title": "Example News", "uri": "https://www.example.com/news" } }
        ]
    });
    let card = build_search_surface_from_grounding(
        "fallback",
        "Hangzhou announced new transit lines opening next quarter with expanded night service.",
        &grounding,
    )
    .expect("search card");
    assert_eq!(card["kind"], "search");
    assert_eq!(card["a2ui"]["version"], "0.8");
    assert!(card.get("title").is_none());
    assert!(card.get("svg").is_none());
    let comps = card["a2ui"]["components"].as_array().unwrap();
    assert!(comps.iter().any(|c| c["id"] == "query" && c["component"]["Text"]["text"] == "今天杭州亚运会新闻 & 动态"));
    assert!(comps.iter().any(|c| c["component"]["Badge"]["text"] == "example.com"));
}

#[test]
fn bench_03_timer_set_countdown_card_and_fire_lifecycle() {
    let dir = temp_dir("timer-lifecycle");
    let store = NodeStore::open(&dir).expect("store");
    let now = now_ms();
    let (fire_at, dur) = parse_timer_schedule("timer", None, None, Some(10.0), now, 28_800).unwrap();
    let rec = store.create_timer("timer", "Brew Tea", fire_at, dur, "pb62").unwrap();
    assert_eq!(rec.status, "active");
    assert_eq!(format_remaining(dur), "10:00");

    let card = build_timer_card(&rec, now, 28_800, false);
    assert_eq!(card["kind"], "timer");
    assert!(card.get("title").is_none());
    assert_eq!(card["a2ui"]["version"], "0.8");
    let comps = card["a2ui"]["components"].as_array().unwrap();
    assert!(comps.iter().any(|c| c["id"] == "label" && c["component"]["Text"]["text"] == "Brew Tea"));
    assert!(comps.iter().any(|c| c["component"]["Button"]["action"]["name"] == "timer"
        && c["component"]["Button"]["action"]["context"]["action"] == "cancel"));

    assert!(store.due_timers(now).unwrap().is_empty());
    assert_eq!(store.due_timers(fire_at + 1).unwrap().len(), 1);
    assert!(store.mark_timer_fired(&rec.id, fire_at + 1).unwrap());
    // Atomic double-fire guard
    assert!(!store.mark_timer_fired(&rec.id, fire_at + 2).unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bench_04_alarm_wall_clock_rollover_and_snooze() {
    let dir = temp_dir("alarm-snooze");
    let store = NodeStore::open(&dir).expect("store");
    let now = now_ms();
    let tz = 28_800i64;
    let cur_hhmm = format_local_hhmm(now, tz);
    // Same HH:MM must roll forward to tomorrow (~24h)
    let (fire_at, dur) = parse_timer_schedule("alarm", Some(&cur_hhmm), None, None, now, tz).unwrap();
    assert!((23 * 3_600_000..=24 * 3_600_000 + 60_000).contains(&dur));
    assert_eq!(format_local_hhmm(fire_at, tz), cur_hhmm);

    let alarm = store.create_timer("alarm", "Wake up", now - 1000, 0, "mi8").unwrap();
    assert!(store.mark_timer_fired(&alarm.id, now).unwrap());
    let snoozed = store.snooze_timer("wake", 5).unwrap().expect("snoozed alarm");
    assert_eq!(snoozed.status, "active");
    assert!(snoozed.fire_at_ms >= now + 4 * 60_000);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bench_05_reminder_cancel_and_lww_mesh_merge() {
    let d1 = temp_dir("rem-merge-1");
    let d2 = temp_dir("rem-merge-2");
    let s1 = NodeStore::open(&d1).expect("s1");
    let s2 = NodeStore::open(&d2).expect("s2");
    let now = now_ms();

    let rem = s1
        .create_timer("reminder", "Take medicine", now + 3_600_000, 3_600_000, "pb62")
        .unwrap();
    let active_snapshot = s1.list_timers_for_sync(0, 10).unwrap();
    assert_eq!(s2.merge_timers(&active_snapshot).unwrap(), 1);
    assert_eq!(s2.list_timers(false).unwrap().len(), 1);

    let cancelled = s1.cancel_timers("medicine").unwrap();
    assert_eq!(cancelled.len(), 1);
    assert_eq!(cancelled[0].id, rem.id);
    let cancel_snapshot = s1.list_timers_for_sync(0, 10).unwrap();
    assert_eq!(s2.merge_timers(&cancel_snapshot).unwrap(), 1);
    assert!(s2.list_timers(false).unwrap().is_empty());

    // Stale active record must not resurrect cancelled reminder
    assert_eq!(s2.merge_timers(&active_snapshot).unwrap(), 0);
    assert!(s2.list_timers(false).unwrap().is_empty());

    let _ = std::fs::remove_dir_all(&d1);
    let _ = std::fs::remove_dir_all(&d2);
}

#[test]
fn bench_07_tv_ducking_guard() {
    assert!(should_suppress_media_duck_restore_tool("media_control", &json!({ "action": "pause" })));
    assert!(should_suppress_media_duck_restore_tool("media_control", &json!({ "action": "stop" })));
    assert!(!should_suppress_media_duck_restore_tool("weather", &json!({})));
}

#[test]
fn bench_08_builtin_agent_tools_include_active_memory() {
    let tools = builtin_agent_tool_decls();
    let names: Vec<&str> = tools
        .iter()
        .filter_map(|t| t.get("name").and_then(|v| v.as_str()))
        .collect();
    for expected in ["timer", "weather", "memory_search", "memory_write", "memory_forget"] {
        assert!(names.contains(&expected), "missing {expected} in {names:?}");
    }
}

#[test]
fn bench_09_living_memory_ebbinghaus_decay_reinforcement_and_tombstone_forget() {
    let now = now_ms();
    let day = 86_400_000i64;
    assert!(memory_recall_score("voice_synthesis", 1, 1.0, now - 25 * day, now) < MEMORY_VOICE_MIN_SCORE);
    assert!(memory_recall_score("voice_synthesis", 4, 2.5, now - 25 * day, now) > MEMORY_VOICE_MIN_SCORE);

    let dir = temp_dir("mem-bench");
    let store = NodeStore::open(&dir).expect("store");
    assert!(store.add_memory("User prefers oolong tea", "voice_synthesis").unwrap());
    assert!(!store.add_memory("User prefers oolong tea", "voice_synthesis").unwrap());
    let recs = store.list_memory_records(0, 10).unwrap();
    assert_eq!(recs[0].hits, 2);
    let forgot = store.forget_memory("oolong").unwrap();
    assert_eq!(forgot.len(), 1);
    assert_eq!(store.count_memories().unwrap(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bench_10_voice_mode_directives_and_speed_presets() {
    assert_eq!(voice_mode_directive("brief").map(|(m, _)| m), Some("brief"));
    assert_eq!(voice_mode_directive("story").map(|(m, _)| m), Some("storyteller"));
    assert_eq!(voice_mode_directive("teacher").map(|(m, _)| m), Some("tutor"));
    assert!(voice_mode_directive("unknown-mode").is_none());

    assert!((resolve_voice_speed(Some(&json!("faster")), 0.85).unwrap() - 0.97).abs() < 0.01);
    assert!((resolve_voice_speed(Some(&json!("slower")), 0.85).unwrap() - 0.73).abs() < 0.01);
    assert!((resolve_voice_speed(Some(&json!(2.5)), 0.85).unwrap() - 1.4).abs() < 0.01);
    assert!((resolve_voice_speed(Some(&json!(0.2)), 0.85).unwrap() - 0.65).abs() < 0.01);
}

#[test]
fn bench_11_multimodal_vision_frame_encoding_and_validation() {
    let encoded = encode_realtime_image_frame("aGVsbG8=", "image/jpeg").expect("valid jpeg");
    let v: serde_json::Value = serde_json::from_str(&encoded).unwrap();
    assert_eq!(v["realtimeInput"]["video"]["mimeType"], "image/jpeg");
    assert_eq!(v["realtimeInput"]["video"]["data"], "aGVsbG8=");

    assert!(encode_realtime_image_frame("aGVsbG8=", "image/svg+xml").is_err());
    assert!(encode_realtime_image_frame("", "image/jpeg").is_err());
    assert!(encode_realtime_image_frame(&"A".repeat(3_000_000), "image/jpeg").is_err());
}

#[test]
fn bench_12_output_safety_gates_call_and_quiet_hours() {
    let profile = AgentProfile::default();
    let call = check_output_gate(&profile, "speaker", "urgent", 14 * 60, true);
    assert!(!call.allowed && call.reason.as_deref() == Some("phone_call_active"));

    let night = check_output_gate(&profile, "speaker", "normal", 23 * 60 + 30, false);
    assert!(!night.allowed && night.reason.as_deref() == Some("quiet_hours"));

    let urgent_night = check_output_gate(&profile, "speaker", "urgent", 2 * 60, false);
    assert!(urgent_night.allowed);
}

#[test]
fn bench_13_profile_policy_enforcement_and_known_tools() {
    let patch: ProfilePatch = serde_json::from_str(
        r#"{"toolsAllow":["weather","timer","end_session"],"toolsDeny":["timer_admin"]}"#,
    )
    .unwrap();
    let mut profile = AgentProfile::default();
    profile.apply_patch(&patch);
    assert!(profile.tool_allowed("weather"));
    assert!(profile.tool_allowed("timer"));
    assert!(!profile.tool_allowed("timer_admin"));
    assert!(!profile.tool_allowed("shell_exec"));
}

#[test]
fn bench_16_native_google_search_and_grounding_a2ui_card() {
    let setup = build_gemini_live_setup(
        "gemini-live-1",
        "Aoede",
        "Be warm and concise.",
        &[json!({ "name": "timer" })],
        None,
        true,
    );
    let tools = setup["setup"]["tools"].as_array().unwrap();
    assert_eq!(tools[0], json!({ "googleSearch": {} }));
    assert_eq!(tools[1]["functionDeclarations"][0]["name"], "timer");

    let grounding = json!({
        "webSearchQueries": ["hangzhou weather weekend"],
        "groundingChunks": [
            { "web": { "title": "Weather", "uri": "https://www.weather.com/hangzhou" } }
        ]
    });
    let card = build_search_surface_from_grounding("weather", "Sunny and cool.", &grounding)
        .expect("grounding card");
    assert_eq!(card["kind"], "search");
    assert_eq!(card["a2ui"]["version"], "0.8");
    assert!(card.get("title").is_none());
    let comps = card["a2ui"]["components"].as_array().unwrap();
    assert!(comps.iter().any(|c| c["id"] == "query" && c["component"]["Text"]["text"] == "hangzhou weather weekend"));
    assert!(comps.iter().any(|c| c["component"]["Badge"]["text"] == "weather.com"));
}

#[test]
fn bench_17_standalone_profile_gates_google_search() {
    let niece_patch: ProfilePatch =
        serde_json::from_str(include_str!("../../profiles/niece.json")).unwrap();
    let mut niece = AgentProfile::default();
    niece.apply_patch(&niece_patch);
    assert!(niece.tool_allowed("timer"));
    assert!(!niece.tool_allowed("web_search"));

    let old_man_patch: ProfilePatch =
        serde_json::from_str(include_str!("../../profiles/old-man.json")).unwrap();
    let mut old_man = AgentProfile::default();
    old_man.apply_patch(&old_man_patch);
    assert!(old_man.tool_allowed("timer"));
    assert!(!old_man.tool_allowed("web_search"));

    let setup = build_gemini_live_setup(
        "gemini-live-1",
        "Aoede",
        "Hi",
        &[],
        None,
        niece.tool_allowed("web_search"),
    );
    let has_search = setup["setup"]
        .get("tools")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().any(|t| t.get("googleSearch").is_some()))
        .unwrap_or(false);
    assert!(!has_search);
}
