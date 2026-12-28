use crate::node::AppState;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::broadcast;
use tracing::warn;

type CachedDisplayCard = Option<(Value, Option<std::time::Instant>)>;

const MAX_DISPLAY_HISTORY: usize = 5;

#[derive(Clone)]
pub struct DisplayHandle {
    tx: broadcast::Sender<Value>,
    latest: Arc<std::sync::RwLock<CachedDisplayCard>>,
    history: Arc<std::sync::RwLock<Vec<Value>>>,
    generation: Arc<AtomicU64>,
}

impl DisplayHandle {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(32);
        Self {
            tx,
            latest: Arc::new(std::sync::RwLock::new(None)),
            history: Arc::new(std::sync::RwLock::new(Vec::new())),
            generation: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn from_sender(tx: broadcast::Sender<Value>) -> Self {
        Self {
            tx,
            latest: Arc::new(std::sync::RwLock::new(None)),
            history: Arc::new(std::sync::RwLock::new(Vec::new())),
            generation: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    pub fn bump_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::SeqCst).wrapping_add(1)
    }

    pub fn sender(&self) -> broadcast::Sender<Value> {
        self.tx.clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.tx.subscribe()
    }

    pub fn subscriber_count(&self) -> usize {
        self.tx.receiver_count()
    }

    pub fn show_card(&self, mut card: Value) {
        if card.get("keepAlive").and_then(Value::as_bool) == Some(true) {
            let ttl_secs = card
                .get("ttlSecs")
                .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
                .unwrap_or(25);
            self.extend_active_ttl(ttl_secs);
            return;
        }
        let incoming_standby = card.get("kind").and_then(Value::as_str) == Some("standby");
        let force = card.get("force").and_then(Value::as_bool) == Some(true);
        if incoming_standby && !force {
            if let Some(cur) = self.active_card() {
                if cur.get("kind").and_then(Value::as_str) != Some("standby") {
                    return;
                }
            }
        }
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Some(obj) = card.as_object_mut() {
            obj.entry("type".to_string())
                .or_insert_with(|| json!("show_card"));
        }
        let sticky = card.get("sticky").and_then(Value::as_bool) == Some(true);
        let expiry = if sticky {
            None
        } else {
            let ttl_secs = card
                .get("ttlSecs")
                .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
                .unwrap_or(30)
                .clamp(3, 3600);
            Some(std::time::Instant::now() + Duration::from_secs(ttl_secs))
        };
        if let Ok(mut guard) = self.latest.write() {
            *guard = Some((card.clone(), expiry));
        }
        if !incoming_standby {
            if let Ok(mut hist) = self.history.write() {
                let incoming_id = card
                    .get("cardId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let replaced = incoming_id
                    .and_then(|id| {
                        hist.last_mut().and_then(|last| {
                            if last.get("cardId").and_then(Value::as_str) == Some(id) {
                                *last = card.clone();
                                Some(())
                            } else {
                                None
                            }
                        })
                    })
                    .is_some();
                if !replaced {
                    hist.push(card.clone());
                    if hist.len() > MAX_DISPLAY_HISTORY {
                        let excess = hist.len() - MAX_DISPLAY_HISTORY;
                        hist.drain(0..excess);
                    }
                }
            }
        }
        let _ = self.tx.send(card);
    }

    pub fn extend_active_ttl(&self, secs: u64) -> bool {
        let eff_secs = secs.clamp(10, 180);
        let extended = if let Ok(mut guard) = self.latest.write() {
            if let Some((ref mut card, ref mut expiry)) = *guard {
                let is_standby = card.get("kind").and_then(Value::as_str) == Some("standby");
                let expired = expiry.is_some_and(|exp| std::time::Instant::now() >= exp);
                if is_standby || expired {
                    if expired {
                        *guard = None;
                    }
                    false
                } else {
                    if card.get("sticky").and_then(Value::as_bool) != Some(true) {
                        *expiry = Some(std::time::Instant::now() + Duration::from_secs(eff_secs));
                    }
                    if let Some(obj) = card.as_object_mut() {
                        obj.insert("ttlSecs".into(), json!(eff_secs));
                    }
                    true
                }
            } else {
                false
            }
        } else {
            false
        };
        if extended {
            let _ = self.tx.send(json!({ "type": "keep_alive", "ttlSecs": eff_secs }));
        }
        extended
    }

    pub fn previous_card(&self) -> Option<Value> {
        let mut hist = self.history.write().ok()?;
        if hist.len() < 2 {
            return None;
        }
        hist.pop();
        hist.last().cloned()
    }

    pub fn active_card_summary(&self) -> Option<String> {
        let card = self.active_card()?;
        let kind = card.get("kind").and_then(Value::as_str).unwrap_or("card");
        if kind == "standby" {
            return None;
        }
        let layout = card.get("layout").and_then(Value::as_str).unwrap_or("");
        let mut parts: Vec<String> = Vec::new();
        if !layout.is_empty() {
            parts.push(format!("kind={kind}, layout={layout}"));
        } else {
            parts.push(format!("kind={kind}"));
        }
        if let Some(pic) = card.get("picture").and_then(Value::as_object) {
            if let Some(t) = pic.get("title").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                parts.push(format!("title={t}"));
            }
            if let Some(s) = pic.get("subtitle").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                parts.push(format!("subtitle={s}"));
            }
        } else if let Some(wx) = card.get("weather").and_then(Value::as_object) {
            let loc = wx.get("location").and_then(Value::as_str).unwrap_or("");
            let cond = wx.get("condition").and_then(Value::as_str).unwrap_or("");
            let temp = wx.get("temperatureC").and_then(Value::as_f64);
            if let Some(t) = temp {
                parts.push(format!("weather={loc} {cond} {t:.0}°C"));
            }
        } else if let Some(comps) = card
            .pointer("/a2ui/createSurface/components")
            .and_then(Value::as_array)
        {
            let mut metrics = Vec::new();
            let mut items = Vec::new();
            let mut progs = Vec::new();
            for c in comps {
                let comp = c.get("component").and_then(Value::as_str).unwrap_or("");
                match comp {
                    "Text" => {
                        let id = c.get("id").and_then(Value::as_str).unwrap_or("");
                        let txt = c.get("text").and_then(Value::as_str).unwrap_or("").trim();
                        if txt.is_empty() {
                            continue;
                        }
                        match id {
                            "title" | "hero" | "headline" => parts.push(format!("{id}={txt}")),
                            "subtitle" => parts.push(format!("subtitle={txt}")),
                            "body" => parts.push(format!(
                                "body={}",
                                crate::types::truncate_chars_ellipsis(txt, 140)
                            )),
                            _ => {}
                        }
                    }
                    "Metric" if metrics.len() < 4 => {
                        let lbl = c.get("label").and_then(Value::as_str).unwrap_or("");
                        let val = c.get("value").and_then(Value::as_str).unwrap_or("");
                        if !val.is_empty() {
                            metrics.push(if lbl.is_empty() {
                                val.to_string()
                            } else {
                                format!("{lbl}:{val}")
                            });
                        }
                    }
                    "ListItem" if items.len() < 5 => {
                        let t = c.get("title").and_then(Value::as_str).unwrap_or("");
                        let tr = c
                            .get("badge")
                            .or_else(|| c.get("trailing"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if !t.is_empty() {
                            items.push(if tr.is_empty() {
                                t.to_string()
                            } else {
                                format!("{t} ({tr})")
                            });
                        }
                    }
                    "Progress" if progs.len() < 4 => {
                        let lbl = c.get("label").and_then(Value::as_str).unwrap_or("");
                        let val = c.get("value").and_then(Value::as_u64).unwrap_or(0);
                        if !lbl.is_empty() {
                            progs.push(format!("{lbl} {val}%"));
                        }
                    }
                    "Image" => parts.push("has_image=true".into()),
                    "Svg" => {
                        let id = c.get("id").and_then(Value::as_str).unwrap_or("svg");
                        parts.push(format!("has_{id}=true"));
                    }
                    _ => {}
                }
            }
            if !metrics.is_empty() {
                parts.push(format!("metrics=[{}]", metrics.join(", ")));
            }
            if !items.is_empty() {
                parts.push(format!("items=[{}]", items.join(", ")));
            }
            if !progs.is_empty() {
                parts.push(format!("progress=[{}]", progs.join(", ")));
            }
        }
        Some(crate::types::truncate_chars_ellipsis(&parts.join("; "), 500))
    }

    pub fn clear_card(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut guard) = self.latest.write() {
            *guard = None;
        }
        let _ = self.tx.send(json!({ "type": "clear_card" }));
    }

    pub fn active_card(&self) -> Option<Value> {
        let mut guard = self.latest.write().ok()?;
        let (card, expiry) = guard.as_ref()?;
        if let Some(exp) = expiry {
            if std::time::Instant::now() >= *exp {
                *guard = None;
                return None;
            }
        }
        Some(card.clone())
    }
}

impl Default for DisplayHandle {
    fn default() -> Self {
        Self::new()
    }
}

pub fn pick_display_peers_from_map(
    peers: &HashMap<String, Value>,
    preferred: Option<&str>,
) -> Vec<String> {
    if let Some(pref) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
        if peers.contains_key(pref) {
            return vec![pref.to_string()];
        }
    }
    crate::mesh::find_peers_with_feature(peers, "display")
}

pub fn spawn_display_forward(state: &AppState, tool: &'static str, args: Value) {
    if tool == "display_clear_card" {
        state.display.clear_card();
    } else {
        state.display.show_card(args.clone());
    }
    let state = state.clone();
    tokio::spawn(async move {
        let owners = {
            let peers = state.peers.read().await;
            pick_display_peers_from_map(&peers, state.config.display_peer.as_deref())
        };
        if owners.is_empty() {
            return;
        }
        let futs = owners.into_iter().map(|owner| {
            let st = state.clone();
            let args_c = args.clone();
            async move {
                let res = crate::mesh::call_peer_tool(&st, &owner, tool, &args_c).await;
                if res.get("ok").and_then(Value::as_bool) != Some(true) {
                    warn!("display forward {tool} -> {owner} failed: {res}");
                }
            }
        });
        futures_util::future::join_all(futs).await;
    });
}

pub async fn forward_display_sync(state: &AppState, tool: &'static str, args: Value) -> Value {
    if tool == "display_clear_card" {
        state.display.clear_card();
    } else {
        state.display.show_card(args.clone());
    }
    let local_subscribers = state.display.subscriber_count();
    let owners = {
        let peers = state.peers.read().await;
        pick_display_peers_from_map(&peers, state.config.display_peer.as_deref())
    };

    let futs = owners.into_iter().map(|owner| {
        let st = state.clone();
        let args_c = args.clone();
        async move {
            let res = crate::mesh::call_peer_tool(&st, &owner, tool, &args_c).await;
            let peer_ok = res.get("ok").and_then(Value::as_bool) == Some(true);
            let inner = res.get("result");
            let subscribers = inner
                .and_then(|r| r.get("subscribers"))
                .and_then(Value::as_u64);
            let media_playing = inner
                .and_then(|r| r.get("mediaPlaying"))
                .and_then(Value::as_bool);
            let visible = inner
                .and_then(|r| r.get("visible"))
                .and_then(Value::as_bool)
                .unwrap_or(peer_ok);
            let err_msg = res
                .get("error")
                .and_then(Value::as_str)
                .map(String::from);

            let mut target_warnings = Vec::new();
            if !peer_ok {
                let reason = err_msg.clone().unwrap_or_else(|| "unknown error".into());
                warn!("display forward {tool} -> {owner} failed: {reason}");
                target_warnings.push(format!("{owner}: {reason}"));
            } else {
                if subscribers == Some(0) {
                    target_warnings.push(format!(
                        "{owner}: no active display canvas subscribed to /api/display/events"
                    ));
                }
                if media_playing == Some(true) && !visible {
                    target_warnings.push(format!(
                        "{owner}: media is currently playing fullscreen and may cover the card"
                    ));
                }
            }

            let mut entry = json!({
                "nodeId": owner,
                "ok": peer_ok,
                "visible": visible,
            });
            if let Some(s) = subscribers {
                entry["subscribers"] = json!(s);
            }
            if let Some(mp) = media_playing {
                entry["mediaPlaying"] = json!(mp);
            }
            if let Some(e) = err_msg {
                entry["error"] = json!(e);
            }
            (entry, peer_ok, visible, target_warnings)
        }
    });

    let results = futures_util::future::join_all(futs).await;
    let mut targets = Vec::with_capacity(results.len());
    let mut warnings = Vec::new();
    let mut any_peer_ok = false;
    let mut any_peer_visible = false;
    for (entry, peer_ok, peer_visible, mut tw) in results {
        any_peer_ok |= peer_ok;
        any_peer_visible |= peer_visible;
        targets.push(entry);
        warnings.append(&mut tw);
    }

    let delivered = local_subscribers > 0 || any_peer_ok;
    let visible = local_subscribers > 0 || any_peer_visible;
    let mut report = json!({
        "ok": delivered,
        "visible": visible,
        "localSubscribers": local_subscribers,
        "targets": targets,
        "warnings": warnings,
    });
    if !delivered {
        report["error"] = json!("no active display subscribers or reachable display peers");
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_all_display_peers_or_preferred_override() {
        let mut peers = HashMap::new();
        peers.insert(
            "pi4".into(),
            json!({ "features": ["display", "media", "speaker"] }),
        );
        peers.insert(
            "mi8".into(),
            json!({ "features": ["display", "voice"] }),
        );
        peers.insert(
            "echo-dot".into(),
            json!({ "features": ["voice", "speaker"] }),
        );
        assert_eq!(
            pick_display_peers_from_map(&peers, None),
            vec!["mi8".to_string(), "pi4".to_string()]
        );
        assert_eq!(
            pick_display_peers_from_map(&peers, Some("pi4")),
            vec!["pi4".to_string()]
        );
        assert_eq!(
            pick_display_peers_from_map(&peers, Some("offline")),
            vec!["mi8".to_string(), "pi4".to_string()]
        );
    }

    #[test]
    fn standby_does_not_clobber_active_card_unless_forced_or_cleared() {
        let disp = DisplayHandle::new();
        let mut rx = disp.subscribe();

        let weather = json!({
            "kind": "weather",
            "ttlSecs": 45,
            "a2ui": { "createSurface": { "components": [] } }
        });
        disp.show_card(weather);
        let gen_after_weather = disp.generation();
        let _ = rx.try_recv().expect("weather broadcast");

        let standby = json!({
            "kind": "standby",
            "sticky": true,
            "a2ui": { "createSurface": { "components": [] } }
        });
        disp.show_card(standby.clone());
        assert_eq!(disp.generation(), gen_after_weather);
        assert_eq!(disp.active_card().unwrap()["kind"], "weather");
        assert!(rx.try_recv().is_err(), "standby must not broadcast over active card");

        let mut forced = standby.clone();
        forced["force"] = json!(true);
        disp.show_card(forced);
        assert!(disp.generation() > gen_after_weather);
        assert_eq!(disp.active_card().unwrap()["kind"], "standby");
        assert_eq!(rx.try_recv().unwrap()["kind"], "standby");

        disp.show_card(json!({ "kind": "picture", "ttlSecs": 45 }));
        let _ = rx.try_recv().unwrap();
        disp.clear_card();
        let _ = rx.try_recv().unwrap();
        disp.show_card(standby);
        assert_eq!(disp.active_card().unwrap()["kind"], "standby");
    }

    #[test]
    fn summarizes_active_card_extends_ttl_and_navigates_history() {
        let disp = DisplayHandle::new();
        let mut rx = disp.subscribe();

        disp.show_card(json!({ "kind": "standby", "sticky": true }));
        assert!(disp.active_card_summary().is_none());
        let _ = rx.try_recv().unwrap();

        disp.show_card(json!({
            "kind": "overview",
            "layout": "split",
            "cardId": "c1",
            "ttlSecs": 45,
            "a2ui": {
                "createSurface": {
                    "components": [
                        { "id": "image", "component": "Image", "url": "data:image/jpeg;base64,AAAA" },
                        { "id": "title", "component": "Text", "text": "Saturn" },
                        { "id": "m0", "component": "Metric", "label": "Moons", "value": "146" }
                    ]
                }
            }
        }));
        let _ = rx.try_recv().unwrap();
        let summary = disp.active_card_summary().expect("summary");
        assert!(summary.contains("Saturn"));
        assert!(summary.contains("Moons:146"));
        assert!(!summary.contains("base64"));

        let gen_before = disp.generation();
        assert!(disp.extend_active_ttl(60));
        assert_eq!(disp.generation(), gen_before);
        let ka = rx.try_recv().expect("keep_alive");
        assert_eq!(ka["type"], "keep_alive");
        assert_eq!(ka["ttlSecs"], 60);

        // Slim keepAlive payload via show_card extends TTL without overwriting card or bumping gen.
        disp.show_card(json!({ "keepAlive": true, "ttlSecs": 25 }));
        assert_eq!(disp.generation(), gen_before);
        let ka2 = rx.try_recv().expect("keep_alive via show_card");
        assert_eq!(ka2["type"], "keep_alive");
        assert_eq!(ka2["ttlSecs"], 25);
        assert_eq!(disp.active_card().expect("active card")["cardId"], "c1");

        // Progressive replace with same cardId must not duplicate history.
        disp.show_card(json!({
            "kind": "overview",
            "cardId": "c1",
            "a2ui": { "createSurface": { "components": [{ "id": "title", "component": "Text", "text": "Saturn v2" }] } }
        }));
        assert!(disp.previous_card().is_none());

        disp.show_card(json!({
            "kind": "board",
            "cardId": "c2",
            "a2ui": { "createSurface": { "components": [{ "id": "title", "component": "Text", "text": "Jupiter" }] } }
        }));
        let prev = disp.previous_card().expect("previous card");
        assert_eq!(prev["cardId"], "c1");
    }
}
