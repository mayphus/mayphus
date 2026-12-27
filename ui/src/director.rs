use crate::a2ui::{build_dynamic_surface, build_picture_surface, build_weather_surface};
use mayphus::llm::call_fast_json_llm;
use mayphus::node::{now_unix_ms, spawn_display_forward, AppState};
use crate::visuals::{fetch_real_picture, generate_picture, has_cached_picture};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

const SKIP_EXACT_PHRASES: &[&str] = &[
    "ok",
    "okay",
    "yes",
    "no",
    "yeah",
    "yep",
    "nope",
    "sure",
    "thanks",
    "thank you",
    "bye",
    "goodbye",
    "see you",
    "hello",
    "hi",
    "hey",
    "good night",
    "good morning",
    "good afternoon",
    "good evening",
    "stop",
    "never mind",
    "nevermind",
    "nothing",
    "got it",
    "alright",
    "all right",
    "hm",
    "hmm",
    "uh",
    "um",
    "好的",
    "好",
    "行",
    "嗯",
    "哦",
    "谢谢",
    "多谢",
    "再见",
    "拜拜",
    "你好",
    "嗨",
    "没事",
    "不用了",
    "停",
    "停止",
    "晚安",
    "早上好",
];

const WEATHER_KEYWORDS: &[&str] = &[
    "weather",
    "forecast",
    "temperature",
    "raining",
    "rain today",
    "rain tomorrow",
    "humidity",
    "天气",
    "气温",
    "温度",
    "下雨",
    "预报",
    "几度",
];

fn strip_edge_punct(s: &str) -> String {
    s.trim()
        .trim_matches(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '.' | ',' | '!' | '?' | ';' | ':' | '"' | '\'' | '。' | '，' | '！' | '？' | '；' | '：' | '、'
                )
        })
        .to_lowercase()
}

/// Fast 0ms filter: skip obvious conversational filler while keeping short concrete nouns like "cat" or "猫".
pub fn should_skip_visual_director(user_text: &str, assistant_text: &str) -> bool {
    let u = strip_edge_punct(user_text);
    let a = strip_edge_punct(assistant_text);
    if u.is_empty() {
        return true;
    }
    if u.is_empty() && a.is_empty() {
        return true;
    }
    if SKIP_EXACT_PHRASES.contains(&u.as_str()) {
        return true;
    }
    false
}

pub fn looks_like_weather_query(user_text: &str) -> bool {
    let lower = user_text.to_lowercase();
    WEATHER_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

fn extract_known_weather_city(text: &str) -> Option<String> {
    let lower = text.to_lowercase();
    [
        "hangzhou", "杭州", "beijing", "北京", "shanghai", "上海", "shenzhen", "深圳",
        "guangzhou", "广州", "chengdu", "成都", "hong kong", "香港", "taipei", "台北",
        "tokyo", "东京", "singapore", "新加坡", "san francisco", "new york", "london",
    ]
    .into_iter()
    .find(|c| lower.contains(c))
    .map(String::from)
}

fn extract_weather_city(user_text: &str) -> Option<String> {
    let trimmed = user_text.trim();
    if let Some(known) = extract_known_weather_city(trimmed) {
        return Some(known);
    }
    // Check simple English "in <City>" phrase, rejecting languages and filler words.
    let lower = trimmed.to_ascii_lowercase();
    if let Some(idx) = lower.find(" in ") {
        let rest = trimmed[idx + 4..].trim();
        let cleaned: String = rest
            .split(&['?', '!', '.', ',', ';'][..])
            .next()
            .unwrap_or("")
            .split_whitespace()
            .take(3)
            .filter(|w| {
                !matches!(
                    w.to_ascii_lowercase().as_str(),
                    "today" | "tomorrow" | "now" | "tonight" | "right"
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        let first_word = cleaned
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let blocked = matches!(
            first_word.as_str(),
            "" | "english"
                | "chinese"
                | "mandarin"
                | "japanese"
                | "korean"
                | "french"
                | "spanish"
                | "german"
                | "the"
                | "my"
                | "our"
                | "here"
                | "there"
                | "room"
                | "bedroom"
                | "living"
                | "kitchen"
                | "house"
                | "home"
        );
        if !blocked {
            return Some(cleaned);
        }
    }
    None
}

pub fn parse_director_decision(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let unfenced = if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest
            .strip_prefix("json")
            .or_else(|| rest.strip_prefix("JSON"))
            .unwrap_or(rest);
        after_lang
            .trim()
            .strip_suffix("```")
            .unwrap_or(after_lang)
            .trim()
    } else {
        trimmed
    };
    let parsed: Value = serde_json::from_str(unfenced).ok().or_else(|| {
        let start = unfenced.find('{')?;
        let end = unfenced.rfind('}')?;
        if end > start {
            serde_json::from_str(&unfenced[start..=end]).ok()
        } else {
            None
        }
    })?;
    if !parsed.is_object() {
        return None;
    }
    let action = parsed
        .get("action")
        .and_then(Value::as_str)?
        .trim()
        .to_ascii_lowercase();
    match action.as_str() {
        "none" | "picture" | "card" | "svg" => Some(parsed),
        _ => None,
    }
}

fn build_director_prompt(user_text: &str, assistant_text: &str) -> String {
    let assistant_line = if assistant_text.trim().is_empty() {
        "Assistant: (currently speaking — decide from User request alone; return \"none\" unless User clearly wants a visual/picture)"
            .to_string()
    } else {
        format!("Assistant: {assistant_text}")
    };
    format!(
        r##"You are the silent Visual Companion Director for a calm #000000 home display running alongside a voice assistant.
Decide whether this voice turn deserves a visual on screen right now. Keep the display QUIET whenever a visual does not genuinely help.

Return ONLY ONE valid JSON object (no markdown, no explanation):
1) Quiet / no display needed (default for chit-chat, opinions, confirmations, simple Q&A):
   {{"action":"none"}}

2) Real photograph or AI illustration flashcard (use when the user or a child names, teaches, or asks to see a concrete thing or creative scene):
   {{"action":"picture","imageMode":"photo","query":"<clean English Wikipedia noun phrase>","title":"<short clear label>","subtitle":"<brief bilingual or kid-friendly caption>","accent":"#RRGGBB","ttlSecs":45}}
   For imaginative/creative/story scenes not found on Wikipedia, set "imageMode":"generate" and provide "prompt":"<vivid English visual description>".
   Example: User="cat" or "猫" -> {{"action":"picture","imageMode":"photo","query":"Cat","title":"Cat","subtitle":"猫","accent":"#F59E0B","ttlSecs":45}}

3) Adaptive structured card (use "layout":"split" to pair a photo/illustration with facts on wide screens, or include "chart" for deterministic line/bar charts):
   {{"action":"card","kind":"info","layout":"auto","title":"...","subtitle":"...","body":"...","imageQuery":"<optional photo>","imagePrompt":"<optional AI illustration>","chart":{{"type":"line","unit":"°C","points":[{{"label":"Mon","value":12}}]}},"metrics":[{{"value":"...","label":"..."}}],"items":[{{"title":"...","subtitle":"...","trailing":"..."}}],"progress":[{{"label":"...","value":0}}],"badges":["..."],"accent":"#RRGGBB","ttlSecs":45}}

4) Minimal dark-mode SVG diagram (ONLY when a crisp vector visual like a clock face, architecture diagram, or geometry sketch communicates better than a chart or photo):
   {{"action":"svg","title":"...","subtitle":"...","svg":"<svg viewBox='0 0 400 240' xmlns='http://www.w3.org/2000/svg'>...</svg>","accent":"#RRGGBB","ttlSecs":45}}

Turn:
User: {user_text}
{assistant_line}"##
    )
}

pub fn spawn_visual_director(
    state: AppState,
    user_text: String,
    assistant_text: String,
    expected_gen: u64,
) {
    spawn_visual_director_with_flag(
        state,
        user_text,
        assistant_text,
        expected_gen,
        Arc::new(AtomicBool::new(false)),
    );
}

pub fn spawn_visual_director_with_flag(
    state: AppState,
    user_text: String,
    assistant_text: String,
    expected_gen: u64,
    emitted: Arc<AtomicBool>,
) {
    tokio::spawn(async move {
        let mode = state.config.display_mode.as_str();
        if mode == "off" || mode == "explicit" {
            return;
        }
        let has_local_display = state.display.subscriber_count() > 0;
        let has_peer_display = {
            let peers = state.peers.read().await;
            !mayphus::node::pick_display_peers_from_map(&peers, state.config.display_peer.as_deref())
                .is_empty()
        };
        if !has_local_display && !has_peer_display {
            return;
        }

        // Guaranteed weather card safety net even if Gemini Live bypassed the weather tool via googleSearch.
        if looks_like_weather_query(&user_text) {
            let city = extract_weather_city(&user_text)
                .or_else(|| extract_weather_city(&assistant_text))
                .or_else(|| state.config.weather_city.clone())
                .or_else(|| {
                    state
                        .store
                        .list_active_memories_for_voice(10)
                        .ok()
                        .and_then(|mems| {
                            mems.into_iter()
                                .find_map(|m| extract_known_weather_city(&m))
                        })
                });
            if let Some(city) = city {
                let wx_res = match mayphus_skills::weather::fetch_weather(&state.http, &city).await {
                    Ok(wx) => Ok(wx),
                    Err(first_err) => {
                        tracing::debug!("visual director: weather fetch retry for '{city}': {first_err}");
                        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                        mayphus_skills::weather::fetch_weather(&state.http, &city).await
                    }
                };
                match wx_res {
                    Ok(wx) => {
                        if state.display.generation() == expected_gen {
                            if let Some(card) = build_weather_surface(&wx) {
                                tracing::info!("visual director: weather fallback card for '{city}'");
                                emitted.store(true, Ordering::Relaxed);
                                spawn_display_forward(&state, "display_show_card", card);
                            }
                        }
                    }
                    Err(err) => {
                        tracing::warn!("visual director: weather fetch failed for '{city}': {err}");
                    }
                }
            }
            return;
        }

        if should_skip_visual_director(&user_text, &assistant_text) {
            return;
        }
        let llm = state.config.text_llm_config();
        if !llm.is_configured() {
            return;
        }
        let prompt = build_director_prompt(&user_text, &assistant_text);
        let raw = match call_fast_json_llm(&state.http, llm, &prompt, 6).await {
            Ok(s) => s,
            Err(e) => {
                tracing::debug!("visual director skipped (llm): {e}");
                return;
            }
        };
        if state.display.generation() != expected_gen {
            return;
        }
        let Some(decision) = parse_director_decision(&raw) else {
            return;
        };
        let action = decision
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("none")
            .to_ascii_lowercase();
        match action.as_str() {
            "picture" => {
                let image_mode = decision
                    .get("imageMode")
                    .and_then(Value::as_str)
                    .unwrap_or("photo")
                    .trim()
                    .to_ascii_lowercase();
                let prompt_opt = decision
                    .get("prompt")
                    .or_else(|| decision.get("imagePrompt"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let query = decision
                    .get("query")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                if query.is_empty() && prompt_opt.is_none() {
                    return;
                }
                let label_fallback = if !query.is_empty() {
                    query
                } else {
                    prompt_opt.unwrap_or("")
                };
                let title = decision
                    .get("title")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(label_fallback);
                let subtitle = decision
                    .get("subtitle")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let accent = decision
                    .get("accent")
                    .and_then(Value::as_str)
                    .unwrap_or("#3B82F6");
                let ttl_secs = decision
                    .get("ttlSecs")
                    .and_then(Value::as_u64)
                    .unwrap_or(45);
                let card_id = format!("pic-{}", now_unix_ms());
                let cached = !query.is_empty() && has_cached_picture(&state.config.data_dir, query);

                let pic_res = if image_mode == "generate"
                    && !state.config.gemini_api_key.trim().is_empty()
                {
                    let p = prompt_opt.unwrap_or(label_fallback);
                    match generate_picture(
                        &state.http,
                        &state.config.data_dir,
                        &state.config.gemini_api_key,
                        p,
                    )
                    .await
                    {
                        Ok(pic) => Ok((pic, "generated")),
                        Err(e) if !query.is_empty() => {
                            tracing::debug!("visual director: generate failed ({e}), falling back to photo");
                            fetch_real_picture(&state.http, &state.config.data_dir, query)
                                .await
                                .map(|pic| (pic, "real"))
                        }
                        Err(e) => Err(e),
                    }
                } else {
                    let q = if !query.is_empty() {
                        query
                    } else {
                        prompt_opt.unwrap_or("")
                    };
                    fetch_real_picture(&state.http, &state.config.data_dir, q)
                        .await
                        .map(|pic| (pic, if cached { "cached" } else { "real" }))
                };

                match pic_res {
                    Ok((pic, tag)) => {
                        if state.display.generation() == expected_gen {
                            let full_card = build_picture_surface(
                                title,
                                subtitle,
                                Some(&pic.image_src),
                                &pic.alt,
                                accent,
                                ttl_secs,
                                Some(&card_id),
                            );
                            tracing::info!("visual director: {tag} picture '{label_fallback}'");
                            emitted.store(true, Ordering::Relaxed);
                            spawn_display_forward(&state, "display_show_card", full_card);
                        }
                    }
                    Err(e) => {
                        tracing::debug!("visual director: no picture for '{label_fallback}': {e}");
                    }
                }
            }
            "card" => {
                let mut card_args = decision.clone();
                let has_img_url = card_args
                    .get("imageUrl")
                    .and_then(Value::as_str)
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false);
                if !has_img_url {
                    let img_prompt = card_args
                        .get("imagePrompt")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                    let img_query = card_args
                        .get("imageQuery")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                    let resolved = if let Some(prompt) = img_prompt {
                        if !state.config.gemini_api_key.trim().is_empty() {
                            generate_picture(
                                &state.http,
                                &state.config.data_dir,
                                &state.config.gemini_api_key,
                                &prompt,
                            )
                            .await
                            .ok()
                        } else {
                            None
                        }
                    } else if let Some(q) = img_query {
                        fetch_real_picture(&state.http, &state.config.data_dir, &q)
                            .await
                            .ok()
                    } else {
                        None
                    };
                    if let Some(pic) = resolved {
                        if let Some(obj) = card_args.as_object_mut() {
                            obj.insert("imageUrl".into(), json!(pic.image_src));
                        }
                    }
                }
                if state.display.generation() == expected_gen {
                    if let Ok(card) = build_dynamic_surface(&card_args) {
                        tracing::info!("visual director: dynamic card");
                        emitted.store(true, Ordering::Relaxed);
                        spawn_display_forward(&state, "display_show_card", card);
                    }
                }
            }
            "svg" => {
                let args = json!({
                    "kind": "diagram",
                    "title": decision.get("title").cloned().unwrap_or_else(|| json!("")),
                    "subtitle": decision.get("subtitle").cloned().unwrap_or_else(|| json!("")),
                    "svg": decision.get("svg").cloned().unwrap_or_else(|| json!("")),
                    "accent": decision.get("accent").cloned().unwrap_or_else(|| json!("#3B82F6")),
                    "ttlSecs": decision.get("ttlSecs").cloned().unwrap_or_else(|| json!(45))
                });
                if let Ok(card) = build_dynamic_surface(&args) {
                    tracing::info!("visual director: svg diagram");
                    emitted.store(true, Ordering::Relaxed);
                    spawn_display_forward(&state, "display_show_card", card);
                }
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_filler_but_keeps_concrete_nouns() {
        assert!(should_skip_visual_director("ok", "Got it."));
        assert!(should_skip_visual_director("Thanks!", "You're welcome."));
        assert!(should_skip_visual_director("Goodbye.", "Bye."));
        assert!(should_skip_visual_director("好的", "好的。"));
        assert!(should_skip_visual_director("   ", ""));

        assert!(!should_skip_visual_director("cat", "That's a cat."));
        assert!(!should_skip_visual_director("猫", "这是猫。"));
        assert!(!should_skip_visual_director("What is photosynthesis?", "Plants convert light..."));
        assert!(!should_skip_visual_director("apple", "An apple is a fruit."));
    }

    #[test]
    fn detects_weather_queries_and_city_override() {
        assert!(looks_like_weather_query("What's the weather?"));
        assert!(looks_like_weather_query("Will it rain today?"));
        assert!(looks_like_weather_query("今天杭州天气怎么样"));
        assert!(!looks_like_weather_query("cat"));

        assert_eq!(extract_weather_city("What's the weather?"), None);
        assert_eq!(
            extract_weather_city("User prefers Mayphus to speak in English."),
            None
        );
        assert!(should_skip_visual_director("", "In Hangzhou, it's clear."));
        assert_eq!(extract_weather_city("Weather in Tokyo tomorrow?").as_deref(), Some("tokyo"));
        assert_eq!(extract_weather_city("上海今天几度").as_deref(), Some("上海"));
        assert_eq!(
            extract_weather_city("It's 18°C and cloudy in Hangzhou.").as_deref(),
            Some("hangzhou")
        );
        assert_eq!(
            extract_weather_city("杭州今天多云，18度。").as_deref(),
            Some("杭州")
        );
    }

    #[test]
    fn parses_director_json_with_or_without_fences() {
        assert_eq!(
            parse_director_decision(r#"{"action":"none"}"#).unwrap()["action"],
            "none"
        );
        let fenced = "```json\n{\"action\":\"picture\",\"query\":\"Cat\",\"title\":\"Cat\",\"subtitle\":\"猫\"}\n```";
        let pic = parse_director_decision(fenced).expect("fenced picture");
        assert_eq!(pic["action"], "picture");
        assert_eq!(pic["query"], "Cat");

        let card = parse_director_decision(r#"prefix {"action":"card","title":"Steps","items":[{"title":"Boil water"}]} suffix"#)
            .expect("card decision");
        assert_eq!(card["action"], "card");

        assert!(parse_director_decision(r#"{"action":"unknown"}"#).is_none());
        assert!(parse_director_decision("not json").is_none());
    }

    #[test]
    fn prompt_handles_empty_assistant_for_early_launch() {
        let early = build_director_prompt("cat", "");
        assert!(early.contains("User: cat"));
        assert!(early.contains("currently speaking"));

        let full = build_director_prompt("cat", "That is a cat.");
        assert!(full.contains("Assistant: That is a cat."));
    }
}
