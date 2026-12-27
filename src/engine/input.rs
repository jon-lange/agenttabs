use super::state::CANCELLATION_INTERVAL;
use super::state::Run;
use crate::transport::Pending;
use crate::{Error, Result};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
fn key_code(key: &str) -> Option<(u32, &'static str)> {
    Some(match key {
        "Enter" => (13, "\r"),
        "Tab" => (9, ""),
        "Escape" => (27, ""),
        "Backspace" => (8, ""),
        "Delete" => (46, ""),
        "ArrowLeft" => (37, ""),
        "ArrowUp" => (38, ""),
        "ArrowRight" => (39, ""),
        "ArrowDown" => (40, ""),
        "PageUp" => (33, ""),
        "PageDown" => (34, ""),
        "Home" => (36, ""),
        "End" => (35, ""),
        _ => return None,
    })
}
impl Run<'_> {
    pub(super) fn step(&mut self, step: &Value, shot: &str) -> Result<Value> {
        if let Some(key) = step["press"].as_str() {
            let Some((code, text)) = key_code(key) else {
                return Err(Error::new("bad_request", format!("unknown key {key}")));
            };
            let down = if text.is_empty() { "rawKeyDown" } else { "keyDown" };
            self.ask(|_| "(__at.disarm(), {})".into())?;
            for kind in [down, "keyUp"] {
                let text = if kind == "keyDown" { text } else { "" };
                self.command(
                    "Input.dispatchKeyEvent",
                    json!({"type": kind, "key": key, "code": key, "windowsVirtualKeyCode": code, "text": text}),
                )?;
            }
            return Ok(json!({"pressed": key}));
        }
        if let Some(loc) = step.get("fill") {
            return self.act(
                "fill",
                loc,
                step["value"].as_str().ok_or_else(|| Error::new("bad_request", "fill needs a string"))?,
            );
        }
        if let Some(loc) = step.get("click") {
            return self.act("click", loc, "");
        }
        if let Some(loc) = step.get("read") {
            return self.ask(|ms| format!("__at.value({loc},{ms})")).map(|v| json!({"read": v["value"]}));
        }
        self.expect(step, shot)
    }

    fn act(&self, kind: &str, loc: &Value, value: &str) -> Result<Value> {
        let page = self.page()?;
        let mut blocked = None;
        loop {
            if self.left().is_zero() {
                return Err(blocked.unwrap_or_else(|| Error::new("deadline", "no time left to act")));
            }
            let token = self.engine.tokens.fetch_add(1, Ordering::Relaxed);
            let prepared_document = page.state.lock().documents;
            let at = self.ask(|ms| format!("__at.prep({},{loc},{ms},{token},{})", json!(kind), value.is_empty()))?;
            if kind == "fill" && value.is_empty() && at["done"] == true {
                return Ok(json!({"filled": ""}));
            }
            if !at["target"].is_string() || !at["x"].is_number() || !at["y"].is_number() {
                return Err(Error::new("browser", "invalid input target"));
            }
            if page.state.lock().documents != prepared_document {
                continue;
            }
            let input: Vec<(&'static str, Value)> = if kind == "click" {
                ["mouseMoved", "mousePressed", "mouseReleased"]
                    .map(|t| {
                        (
                            "Input.dispatchMouseEvent",
                            json!({
                    "type": t, "x": at["x"], "y": at["y"], "button": if t == "mouseMoved" { "none" } else { "left" },
                    "buttons": u8::from(t == "mousePressed"), "clickCount": u8::from(t != "mouseMoved")}),
                        )
                    })
                    .into()
            } else if value.is_empty() {
                ["rawKeyDown", "keyUp"]
                    .map(|t| {
                        (
                            "Input.dispatchKeyEvent",
                            json!({"type": t, "key": "Backspace", "code": "Backspace", "windowsVirtualKeyCode": 8}),
                        )
                    })
                    .into()
            } else {
                vec![("Input.insertText", json!({"text": value}))]
            };
            let mut sent = Vec::new();
            for (m, p) in input {
                sent.push(self.wire().post(Some(&page.session), m, p).map_err(|e| uncertain(&e))?);
            }
            let end = self.deadline.end.max(Instant::now() + Duration::from_millis(500));
            let hit = self.verdict(token, &mut sent, end)?;
            let confirmed = hit["hit"].as_bool().ok_or_else(|| uncertain("malformed guard verdict"))?;
            if confirmed {
                for p in sent {
                    let _ = self.settle(p, end);
                }
                if kind == "click" {
                    return Ok(json!({"clicked": at["target"]}));
                }
                let now = self.ask(|ms| format!("__at.value({loc},{ms})")).ok().map(|v| v["value"].clone());
                let mut out = json!({"filled": at["target"]});
                if let Some(now) = now.filter(|v| v.is_string() && v != value) {
                    out["value_now"] = now;
                }
                return Ok(out);
            }
            for p in sent {
                let _ = self.settle(p, end);
            }
            blocked = Some(Error::new(
                "intercepted",
                format!(
                    "{} moved or was covered; the input was blocked before it reached {}",
                    at["target"].as_str().unwrap_or("the target"),
                    hit["by"].as_str().unwrap_or("another element")
                ),
            ));
        }
    }

    fn verdict(&self, token: u64, sent: &mut Vec<Pending<'_>>, end: Instant) -> Result<Value> {
        let page = self.page()?;
        let mut renderer_flushed = false;
        loop {
            let slice = (Instant::now() + CANCELLATION_INTERVAL).min(end);
            let seen = page.state.wait(slice, |t| {
                let said = t.hits.get(&token).is_some_and(|h| h.get("hit").is_some());
                said.then(|| t.hits.remove(&token)).flatten().map(Ok).or(t.dead.clone().map(Err))
            });
            if let Some(h) = seen {
                let h = h.map_err(|d| uncertain(&d))?;
                if h.get("pressed").is_some_and(|v| !v.is_boolean()) || (h["hit"] == false && !h["by"].is_string()) {
                    return Err(uncertain("malformed guard verdict"));
                }
                return if h["pressed"] == true { Err(click_incomplete()) } else { Ok(h) };
            }
            if renderer_flushed && page.state.lock().hits.contains_key(&token) {
                return Err(click_incomplete());
            }
            sent.retain(|p| p.poll(Duration::ZERO).is_none());
            if sent.is_empty() && !renderer_flushed {
                if let Ok(p) = self.wire().post(Some(&page.session), "Runtime.evaluate", json!({"expression": "0"})) {
                    let _ = self.settle(p, end);
                }
                renderer_flushed = true;
                continue;
            }
            if self.stopped() {
                return Err(uncertain("cancelled"));
            }
            if Instant::now() >= end {
                return Err(uncertain("the page never confirmed it"));
            }
        }
    }
}
fn uncertain(why: &str) -> Error {
    Error::new(
        "uncertain",
        format!("input was sent but its effect is unknown ({why}); it was not repeated. Observe before trying again"),
    )
}

fn click_incomplete() -> Error {
    Error::new("click_incomplete", "the press reached the target but it moved or vanished before release; not repeated")
}
