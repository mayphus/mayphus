use crate::a2ui::{build_dynamic_surface, build_picture_surface, build_weather_surface};
use mayphus::llm::call_fast_json_llm;
use mayphus::node::{now_unix_ms, spawn_display_forward, AppState};
use crate::visuals::{
    fetch_real_picture, generate_picture, has_cached_generated_picture, has_cached_picture,
};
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
    if u.is_empty() && a.is_empty() {
        return true;
    }
    if u.is_empty() {
        return true;
    }
    if SKIP_EXACT_PHRASES.contains(&u.as_str()) {
        return true;
    }
    const CLOSING_FILLER_TOKENS: &[&str] = &[
        "ok", "okay", "alright", "all", "right", "thanks", "thank", "you", "bye", "goodbye",
        "see", "good", "night", "close", "stop", "never", "mind", "nevermind", "that's", "thats",
        "done", "好的", "好", "行", "谢谢", "再见", "拜拜", "晚安", "关闭",
    ];
    const FAREWELL_TOKENS: &[&str] = &[
        "bye", "goodbye", "night", "close", "再见", "拜拜", "晚安", "关闭",
    ];
    let tokens: Vec<&str> = u
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '，' | '.' | '。' | '!' | '！' | ';'))
        .filter(|t| !t.is_empty())
        .collect();
    if (1..=3).contains(&tokens.len()) {
        let all_closing = tokens.iter().all(|t| CLOSING_FILLER_TOKENS.contains(t));
        let has_farewell = tokens.iter().any(|t| FAREWELL_TOKENS.contains(t))
            || tokens
                .windows(2)
                .any(|w| w == ["see", "you"] || w == ["good", "night"]);
        let all_skip = tokens.iter().all(|t| SKIP_EXACT_PHRASES.contains(t));
        if (all_closing && has_farewell) || all_skip {
            return true;
        }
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
        "none" | "keep" | "clear" | "previous" | "statement" | "picture" | "card" | "svg" => {
            Some(parsed)
        }
        _ => None,
    }
}

fn build_director_prompt(
    user_text: &str,
    assistant_text: &str,
    current_screen: Option<&str>,
    recent_turns: &[String],
) -> String {
    let assistant_line = if assistant_text.trim().is_empty() {
        "Assistant: (just starting to speak — only act immediately if User explicitly wants a visual, picture, chart, or navigation; otherwise return \"none\")"
            .to_string()
    } else {
        format!("Assistant: {assistant_text}")
    };
    let screen_block = match current_screen {
        Some(s) if !s.trim().is_empty() => format!("\nCurrent screen: {s}\n"),
        _ => "\nCurrent screen: (idle / blank)\n".to_string(),
    };
    let history_block = if recent_turns.is_empty() {
        String::new()
    } else {
        format!("Recent conversation:\n{}\n", recent_turns.join("\n"))
    };
    format!(
        r##"You are the Ambient Living Whiteboard behind a calm #000000 home display running alongside a voice assistant.
The user should NEVER need to say "show on screen". Your job is to turn speech into effortless spatial visual understanding — like an invisible artist quietly sketching the right Keynote slide whenever visuals help the ear, and staying pure black when conversation is trivial.
{screen_block}{history_block}
Principles:
- Restraint: greetings, confirmations, trivial chit-chat -> "none" (or "keep" if the current slide is still being discussed).
- Complete checklists: when the user asks a how-to or multi-step procedure, include the complete end-to-end steps (3-5 concise items) on the slide at once, even if the assistant is only partway through speaking.
- Natural visual memory anchor: whenever the assistant mentions concrete real-world things, numbers, comparisons, steps, or memorable core ideas that ears can't easily hold, proactively put the best visual form on screen WITHOUT waiting for a command.
- Living continuity: check "Current screen". If the user builds on, compares, translates, or simplifies what's on screen, output the full evolved "card" or "statement". If still discussing the same unchanged slide, return "keep".
- Voice alignment: match the exact names, numbers, and thesis from "Assistant".

Return ONLY ONE valid JSON object (no markdown, no explanation):
1) Quiet / no change (greetings, confirmations, trivial chit-chat):
   {{"action":"none"}}

2) Keep current slide visible & extend its timer to 90s (continuing to discuss what's already on screen):
   {{"action":"keep"}}

3) Go back to the previous slide ("go back", "previous slide", "上一页"):
   {{"action":"previous"}}

4) Clear the screen back to black ("clear", "dismiss", "hide the display"):
   {{"action":"clear"}}
   NEVER return "clear" for conversational goodbyes ("goodbye", "bye", "thanks") — ONLY when the user explicitly asks to clear, dismiss, or hide the display.

5) Keynote statement slide (conceptual takeaways, quotes, punchy explanations, bilingual phrases, simplified rules):
   {{"action":"statement","eyebrow":"<1-2 word topic>","title":"<short punchy headline <= 12 words>","subtitle":"<brief supporting line>","accent":"#RRGGBB","ttlSecs":90}}

6) Real photograph or AI illustration flashcard (ONLY for simple flashcard / "show me" requests like "cat", "dog", "show me an apple"):
   {{"action":"picture","imageMode":"photo","query":"<clean English Wikipedia noun phrase>","title":"<short clear label>","subtitle":"<brief caption>","accent":"#RRGGBB","ttlSecs":90}}
   For imaginative/creative/story scenes not found on Wikipedia, set "imageMode":"generate" and provide "prompt":"<vivid English visual description>".

7) Adaptive structured slide — choose the best visual mode:
   - "layout":"split" + "imageQuery" (real Wikipedia photo): real-world subjects, science, places, animals, history, tech (e.g. Jupiter, James Webb, Voyager 1).
   - "layout":"backdrop" + "imagePrompt" (moody dark-background editorial illustration, NO text): recommendations, cartoons/movies/books, stories, recipes, travel ideas, lifestyle lists, or atmospheric concepts where a dimmed full-screen poster backdrop elevates the card (e.g. gentle toddler cartoons like Sarah and Duck / Bluey / Puffin Rock).
   - "layout":"auto" (no image): numeric charts, operational status, or quick confirmations.
   Pair with 2-3 concise metrics or items/body facts matching the assistant's speech; include "chart" for deterministic line/bar charts; when evolving the current slide, output the full updated slide:
   {{"action":"card","kind":"info","layout":"auto","title":"...","subtitle":"...","body":"...","imageQuery":"<optional photo>","imagePrompt":"<optional AI illustration>","chart":{{"type":"line","unit":"°C","points":[{{"label":"Mon","value":12}}]}},"metrics":[{{"value":"...","label":"..."}}],"items":[{{"title":"...","subtitle":"...","trailing":"..."}}],"progress":[{{"label":"...","value":0}}],"badges":["..."],"accent":"#RRGGBB","ttlSecs":90}}

8) Minimal dark-mode SVG diagram (ONLY for architecture diagrams, clock faces, or geometry sketches):
   {{"action":"svg","title":"...","subtitle":"...","svg":"<svg viewBox='0 0 400 240' xmlns='http://www.w3.org/2000/svg'>...</svg>","accent":"#RRGGBB","ttlSecs":90}}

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
        let current_screen = state.display.active_card_summary();
        let recent_turns: Vec<String> = state
            .store
            .list_recent_context_messages("general", 4, mayphus::store::CONTEXT_WINDOW_MS)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|m| {
                let txt = mayphus::types::truncate_chars_ellipsis(m.text.trim(), 120);
                if txt.is_empty() {
                    None
                } else {
                    let who = if m.role == "user" { "User" } else { "Assistant" };
                    Some(format!("- {who}: {txt}"))
                }
            })
            .collect();
        let prompt = build_director_prompt(
            &user_text,
            &assistant_text,
            current_screen.as_deref(),
            &recent_turns,
        );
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
            "keep" => {
                if let Some(cur) = state.display.active_card() {
                    if cur.get("kind").and_then(Value::as_str) != Some("standby") {
                        state.display.extend_active_ttl(90);
                        let mut ka = json!({ "type": "show_card", "keepAlive": true, "ttlSecs": 90 });
                        if let Some(cid) = cur.get("cardId").and_then(Value::as_str) {
                            ka["cardId"] = json!(cid);
                        }
                        emitted.store(true, Ordering::Relaxed);
                        tracing::info!("visual director: keep alive active slide");
                        let st_bg = state.clone();
                        tokio::spawn(async move {
                            let owners = {
                                let peers = st_bg.peers.read().await;
                                mayphus::node::pick_display_peers_from_map(
                                    &peers,
                                    st_bg.config.display_peer.as_deref(),
                                )
                            };
                            let mut join_set = tokio::task::JoinSet::new();
                            for owner in owners {
                                let st = st_bg.clone();
                                let c = ka.clone();
                                join_set.spawn(async move {
                                    let _ = mayphus::mesh::call_peer_tool(
                                        &st,
                                        &owner,
                                        "display_show_card",
                                        &c,
                                    )
                                    .await;
                                });
                            }
                            while join_set.join_next().await.is_some() {}
                        });
                    }
                }
            }
            "clear" => {
                tracing::info!("visual director: clear display");
                emitted.store(true, Ordering::Relaxed);
                spawn_display_forward(&state, "display_clear_card", json!({}));
            }
            "previous" => {
                if let Some(prev) = state.display.previous_card() {
                    tracing::info!("visual director: previous slide");
                    emitted.store(true, Ordering::Relaxed);
                    spawn_display_forward(&state, "display_show_card", prev);
                }
            }
            "statement" => {
                let mut stmt_args = decision.clone();
                if let Some(obj) = stmt_args.as_object_mut() {
                    obj.insert("layout".into(), json!("statement"));
                    obj.entry("kind".to_string()).or_insert_with(|| json!("statement"));
                    obj.entry("cardId".to_string())
                        .or_insert_with(|| json!(format!("stmt-{}", now_unix_ms())));
                    obj.entry("ttlSecs".to_string()).or_insert_with(|| json!(90));
                }
                if let Ok(card) = build_dynamic_surface(&stmt_args) {
                    tracing::info!("visual director: statement slide");
                    emitted.store(true, Ordering::Relaxed);
                    spawn_display_forward(&state, "display_show_card", card);
                }
            }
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
                    .unwrap_or(90);
                let card_id = format!("pic-{}", now_unix_ms());
                let cached = !query.is_empty() && has_cached_picture(&state.config.data_dir, query);

                let mut wait_gen = expected_gen;
                let will_generate = image_mode == "generate"
                    && !state.config.gemini_api_key.trim().is_empty();
                if will_generate {
                    let p = prompt_opt.unwrap_or(label_fallback);
                    if !has_cached_generated_picture(&state.config.data_dir, p) {
                        if let Ok(preview) = build_dynamic_surface(&json!({
                            "kind": "statement",
                            "layout": "statement",
                            "cardId": card_id,
                            "eyebrow": "Visualizing",
                            "title": title,
                            "subtitle": subtitle,
                            "accent": accent,
                            "ttlSecs": ttl_secs
                        })) {
                            emitted.store(true, Ordering::Relaxed);
                            spawn_display_forward(&state, "display_show_card", preview);
                            wait_gen = state.display.generation();
                        }
                    }
                }

                let pic_res = if will_generate {
                    let p = prompt_opt.unwrap_or(label_fallback);
                    generate_picture(
                        &state.http,
                        &state.config.data_dir,
                        &state.config.gemini_api_key,
                        p,
                    )
                    .await
                    .map(|pic| (pic, "generated"))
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
                        if state.display.generation() == wait_gen {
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
                let card_id = card_args
                    .get("cardId")
                    .and_then(Value::as_str)
                    .map(String::from)
                    .unwrap_or_else(|| format!("slide-{}", now_unix_ms()));
                if let Some(obj) = card_args.as_object_mut() {
                    obj.insert("cardId".into(), json!(card_id));
                }
                let mut wait_gen = expected_gen;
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
                            if !has_cached_generated_picture(&state.config.data_dir, &prompt) {
                                if let Ok(preview) = build_dynamic_surface(&card_args) {
                                    emitted.store(true, Ordering::Relaxed);
                                    spawn_display_forward(&state, "display_show_card", preview);
                                    wait_gen = state.display.generation();
                                }
                            }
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
                if state.display.generation() == wait_gen {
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
        assert!(should_skip_visual_director("Okay, goodbye.", "Goodbye."));
        assert!(should_skip_visual_director("Alright, bye!", "Bye."));
        assert!(should_skip_visual_director("Thanks, see you.", "See you."));
        assert!(should_skip_visual_director("好的，再见", "再见。"));
        assert!(should_skip_visual_director("close", "Goodbye."));
        assert!(should_skip_visual_director("好的", "好的。"));
        assert!(should_skip_visual_director("   ", ""));

        assert!(!should_skip_visual_director("Show me a cat", "Here is a cat."));
        assert!(!should_skip_visual_director("Jupiter", "Jupiter is a gas giant."));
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
        assert_eq!(parse_director_decision(r#"{"action":"keep"}"#).unwrap()["action"], "keep");
        assert_eq!(parse_director_decision(r#"{"action":"clear"}"#).unwrap()["action"], "clear");
        assert_eq!(parse_director_decision(r#"{"action":"previous"}"#).unwrap()["action"], "previous");
        assert_eq!(
            parse_director_decision(r#"{"action":"statement","title":"Key idea"}"#).unwrap()["action"],
            "statement"
        );
    }

    #[test]
    fn prompt_handles_empty_assistant_and_stateful_context() {
        let early = build_director_prompt("cat", "", None, &[]);
        assert!(early.contains("User: cat"));
        assert!(early.contains("just starting to speak"));
        assert!(early.contains("idle / blank"));

        let turns = vec!["- User: Tell me about Saturn".to_string()];
        let full = build_director_prompt(
            "Compare with Jupiter",
            "Jupiter is much larger.",
            Some("kind=overview; title=Saturn; metrics=[Moons:146]"),
            &turns,
        );
        assert!(full.contains("Current screen: kind=overview; title=Saturn"));
        assert!(full.contains("NEVER need to say \"show on screen\""));
        assert!(full.contains("- User: Tell me about Saturn"));
        assert!(full.contains("Assistant: Jupiter is much larger."));
    }
}
