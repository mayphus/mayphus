pub mod a2ui;
#[cfg(feature = "server")]
pub mod actions;
#[cfg(feature = "server")]
pub mod director;
#[cfg(feature = "server")]
pub mod standby;
#[cfg(feature = "server")]
pub mod visuals;
#[cfg(feature = "web")]
pub mod web;

#[cfg(feature = "server")]
mod hooks {
    use mayphus::node::{now_unix_ms, AppState, UiHooks};
    use serde_json::{json, Value};
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{atomic::AtomicBool, Arc};

    pub struct DefaultUi;

    impl UiHooks for DefaultUi {
        fn build_timer_card(
            &self,
            rec: &mayphus::types::TimerRecord,
            now_ms: i64,
            tz_offset_secs: i64,
            fired: bool,
        ) -> Option<Value> {
            Some(crate::a2ui::build_timer_surface(
                rec,
                now_ms,
                tz_offset_secs,
                fired,
            ))
        }

        fn build_tool_card(&self, name: &str, res: &Value) -> Option<Value> {
            if let Some(card) = res.get("a2uiCard").cloned() {
                if card.is_object() {
                    return Some(card);
                }
            }
            if name == "timer" {
                let timer_val = res.get("timer").cloned()?;
                let rec: mayphus::types::TimerRecord =
                    serde_json::from_value(timer_val).ok()?;
                return Some(crate::a2ui::build_timer_surface(
                    &rec,
                    now_unix_ms(),
                    mayphus::config::tz_offset_secs(),
                    false,
                ));
            }
            if name == "navigate" {
                return crate::a2ui::build_nav_surface(res);
            }
            if name != "weather" {
                return None;
            }
            crate::a2ui::build_weather_surface(res)
        }

        fn render_ui_show(
            &self,
            state: &AppState,
            args: &Value,
        ) -> Pin<Box<dyn Future<Output = Value> + Send>> {
            let state = state.clone();
            let mut effective_args = args.clone();
            Box::pin(async move {
                let has_img_url = effective_args
                    .get("imageUrl")
                    .and_then(Value::as_str)
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false);
                if !has_img_url {
                    let img_prompt = effective_args
                        .get("imagePrompt")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                    let img_query = effective_args
                        .get("imageQuery")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                    let title_fb = effective_args
                        .get("title")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from);

                    if let Some(prompt) = img_prompt {
                        let shared_card_id = effective_args
                            .get("cardId")
                            .and_then(Value::as_str)
                            .map(String::from)
                            .unwrap_or_else(|| format!("gen-{}", now_unix_ms()));
                        if let Some(obj) = effective_args.as_object_mut() {
                            obj.insert("cardId".into(), json!(shared_card_id));
                        }
                        if !state.config.gemini_api_key.trim().is_empty()
                            && !crate::visuals::has_cached_generated_picture(
                                &state.config.data_dir,
                                &prompt,
                            )
                        {
                            let preview_title = effective_args
                                .get("title")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or("Creating visual");
                            let preview_sub = effective_args
                                .get("subtitle")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            let preview_accent = effective_args
                                .get("accent")
                                .and_then(Value::as_str)
                                .unwrap_or("#3B82F6");
                            if let Ok(preview) = crate::a2ui::build_dynamic_surface(&json!({
                                "kind": "statement",
                                "layout": "statement",
                                "cardId": shared_card_id,
                                "eyebrow": "Visualizing",
                                "title": preview_title,
                                "subtitle": preview_sub,
                                "accent": preview_accent,
                                "ttlSecs": 60
                            })) {
                                mayphus::node::spawn_display_forward(
                                    &state,
                                    "display_show_card",
                                    preview,
                                );
                            }
                        }
                        let gen_res = if !state.config.gemini_api_key.trim().is_empty() {
                            crate::visuals::generate_picture(
                                &state.http,
                                &state.config.data_dir,
                                &state.config.gemini_api_key,
                                &prompt,
                            )
                            .await
                        } else {
                            Err("missing GEMINI_API_KEY".into())
                        };
                        match gen_res {
                            Ok(pic) => {
                                if let Some(obj) = effective_args.as_object_mut() {
                                    obj.insert("imageUrl".into(), json!(pic.image_src));
                                }
                            }
                            Err(e) => {
                                tracing::warn!("ui_show: image generation failed ({e}); trying photo fallback");
                                if let Some(fb) = img_query.or(title_fb) {
                                    if let Ok(pic) = crate::visuals::fetch_real_picture(
                                        &state.http,
                                        &state.config.data_dir,
                                        &fb,
                                    )
                                    .await
                                    {
                                        if let Some(obj) = effective_args.as_object_mut() {
                                            obj.insert("imageUrl".into(), json!(pic.image_src));
                                        }
                                    }
                                }
                            }
                        }
                    } else if let Some(q) = img_query {
                        if let Ok(pic) =
                            crate::visuals::fetch_real_picture(&state.http, &state.config.data_dir, &q)
                                .await
                        {
                            if let Some(obj) = effective_args.as_object_mut() {
                                obj.insert("imageUrl".into(), json!(pic.image_src));
                            }
                        }
                    }
                }
                let img_url = effective_args
                    .get("imageUrl")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let force_split = effective_args
                    .get("layout")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().eq_ignore_ascii_case("split"))
                    .unwrap_or(false);
                let has_chart = effective_args
                    .get("chart")
                    .and_then(|c| c.get("points"))
                    .and_then(Value::as_array)
                    .map(|a| a.len() >= 2)
                    .unwrap_or(false);
                let has_rich_content = has_chart
                    || force_split
                    || ["metrics", "items", "progress", "actions"]
                        .iter()
                        .any(|k| {
                            effective_args
                                .get(*k)
                                .and_then(Value::as_array)
                                .map(|a| !a.is_empty())
                                .unwrap_or(false)
                        })
                    || ["body", "svg"].iter().any(|k| {
                        effective_args
                            .get(*k)
                            .and_then(Value::as_str)
                            .map(|s| !s.trim().is_empty())
                            .unwrap_or(false)
                    });
                if let (Some(url), false) = (img_url, has_rich_content) {
                    let title = effective_args
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let subtitle = effective_args
                        .get("subtitle")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let accent = effective_args
                        .get("accent")
                        .and_then(Value::as_str)
                        .unwrap_or("#3B82F6");
                    let ttl_secs = effective_args
                        .get("ttlSecs")
                        .and_then(Value::as_u64)
                        .unwrap_or(45);
                    let alt = effective_args
                        .get("imageQuery")
                        .or_else(|| effective_args.get("imagePrompt"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(title);
                    let cid = effective_args.get("cardId").and_then(Value::as_str);
                    let card = crate::a2ui::build_picture_surface(
                        title,
                        subtitle,
                        Some(url),
                        alt,
                        accent,
                        ttl_secs,
                        cid,
                    );
                    return json!({ "ok": true, "shown": true, "a2uiCard": card });
                }
                match crate::a2ui::build_dynamic_surface(&effective_args) {
                    Ok(card) => json!({ "ok": true, "shown": true, "a2uiCard": card }),
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            })
        }

        fn execute_a2ui_action(
            &self,
            state: &AppState,
            name: &str,
            context: &Value,
        ) -> Pin<Box<dyn Future<Output = Value> + Send>> {
            let state = state.clone();
            let name = name.to_string();
            let context = context.clone();
            Box::pin(async move {
                crate::actions::execute_a2ui_action(&state, &name, &context).await
            })
        }

        fn looks_like_weather_query(&self, user_text: &str) -> bool {
            crate::director::looks_like_weather_query(user_text)
        }

        fn spawn_visual_director(
            &self,
            state: AppState,
            user_text: String,
            assistant_text: String,
            expected_gen: u64,
            emitted_flag: Option<Arc<AtomicBool>>,
        ) {
            if let Some(flag) = emitted_flag {
                crate::director::spawn_visual_director_with_flag(
                    state,
                    user_text,
                    assistant_text,
                    expected_gen,
                    flag,
                );
            } else {
                crate::director::spawn_visual_director(
                    state,
                    user_text,
                    assistant_text,
                    expected_gen,
                );
            }
        }

        #[cfg(feature = "web")]
        fn public_routes(&self) -> axum::Router<AppState> {
            crate::web::public_routes()
        }

        #[cfg(feature = "web")]
        fn protected_routes(&self) -> axum::Router<AppState> {
            crate::web::protected_routes()
        }
    }

    pub fn hooks() -> Arc<dyn UiHooks> {
        Arc::new(DefaultUi)
    }

    pub fn standby_hook() -> mayphus::NodeStartHook {
        Box::new(|state| {
            crate::standby::spawn_standby_loop(state);
        })
    }
}

#[cfg(feature = "server")]
pub use hooks::{hooks, standby_hook, DefaultUi};

#[cfg(all(test, feature = "server"))]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn builds_weather_card_from_wrapped_tool_result() {
        let wrapped = json!({
            "ok": true,
            "result": {
                "location": "Hangzhou, China",
                "condition": "Overcast",
                "temperature_c": 2.9,
                "feels_like_c": 1.0,
                "humidity_pct": 80.0,
                "wind_kmh": 9.0,
                "today": { "low_c": -6.0, "high_c": 4.8, "rain_prob_pct": 10.0 },
                "tomorrow": { "low_c": -3.0, "high_c": 7.0, "rain_prob_pct": 20.0 }
            }
        });
        let hooks = hooks();
        let card = hooks
            .build_tool_card("weather", &wrapped)
            .expect("weather card");
        assert_eq!(card["type"], "show_card");
        assert_eq!(card["kind"], "weather");
        assert_eq!(card["a2ui"]["version"], "1.0");
        assert!(card.get("title").is_none());

        let nav = hooks
            .build_tool_card(
                "navigate",
                &json!({
                    "ok": true,
                    "active": true,
                    "destination": "West Lake",
                    "eta_min": 12,
                    "summary": "5.0 km · ~12 min · 4 lights",
                    "next_steps": ["Turn right"]
                }),
            )
            .expect("nav card");
        assert_eq!(nav["kind"], "nav");
        assert_eq!(nav["sticky"], true);
        let comps = card
            .pointer("/a2ui/createSurface/components")
            .and_then(serde_json::Value::as_array)
            .unwrap();
        assert!(comps
            .iter()
            .any(|c| c["id"] == "temp" && c["component"] == "Text" && c["text"] == "3°"));
        assert!(comps.iter().any(|c| c["id"] == "sub"
            && c["component"] == "Text"
            && c["text"]
                .as_str()
                .unwrap()
                .contains("Hangzhou, China")));
        assert!(comps
            .iter()
            .any(|c| c["component"] == "Badge" && c["text"] == "Rain 10%"));
        assert!(hooks.build_tool_card("memory_write", &wrapped).is_none());
    }
}
