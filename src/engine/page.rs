use super::state::Run;
use super::state::{CANCELLATION_INTERVAL, Page, cancelled, field};
use crate::transport::{BINDING, ISOLATED_WORLD, Pending, Transport};
use crate::{Error, Result};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
const HELPER: &str = include_str!("../page.js");

fn document_replaced(e: &str) -> bool {
    [
        "Cannot find context",
        "context was destroyed",
        "navigated or closed",
        "Promise was collected",
        "uniqueContextId not found",
    ]
    .iter()
    .any(|m| e.contains(m))
}
impl Run<'_> {
    pub(super) fn stopped(&self) -> bool {
        self.deadline.cancel.load(Ordering::Relaxed) || self.slot.closing.load(Ordering::Relaxed)
    }

    pub(super) fn left(&self) -> Duration {
        self.deadline.end.saturating_duration_since(Instant::now())
    }

    pub(super) fn page(&self) -> Result<&Page> {
        self.tabs.page.as_ref().ok_or_else(|| Error::new("no_page", "this session has no page yet; pass a url"))
    }

    pub(super) fn wire(&self) -> &Transport {
        &self.tabs.browser.wire
    }

    pub(super) fn settle(&self, p: Pending<'_>, end: Instant) -> std::result::Result<Value, Error> {
        loop {
            if let Some(r) = p.poll(CANCELLATION_INTERVAL.min(end.saturating_duration_since(Instant::now()))) {
                return r.map_err(|e| Error::new("browser", e));
            }
            if self.stopped() {
                if let Ok(page) = self.page() {
                    let ctx = page.state.lock().context.clone();
                    let _ = self.wire().post(
                        Some(&page.session),
                        "Runtime.evaluate",
                        json!({"expression": "__at.abort()", "uniqueContextId": ctx}),
                    );
                }
                return Err(cancelled());
            }
            if let Ok(page) = self.page()
                && let Some(d) = page.state.lock().dead.clone()
            {
                return Err(Error::new(if self.wire().closed() { "browser_crashed" } else { "page_crashed" }, d));
            }
            if Instant::now() >= end {
                let silent = match self.tabs.page {
                    Some(_) => format!("the page did not answer {} in time; it may be busy", p.method),
                    None => format!("the browser did not answer {} in time; the url was not opened", p.method),
                };
                return Err(Error::new("deadline", silent));
            }
        }
    }

    pub(super) fn command(&self, method: &'static str, params: Value) -> Result<Value> {
        self.answer(Some(&self.page()?.session), method, params)
    }

    fn answer(&self, session: Option<&str>, method: &'static str, params: Value) -> Result<Value> {
        let p = self.wire().post(session, method, params).map_err(|e| Error::new("browser", e))?;
        self.settle(p, self.deadline.end)
    }

    pub(super) fn open_tab(&mut self) -> Result<()> {
        let e = |m| Error::new("browser", m);
        if self.tabs.context.is_none() {
            let made = self.answer(None, "Target.createBrowserContext", json!({"disposeOnDetach": true}))?;
            self.tabs.context = Some(field(&made, "browserContextId")?);
        }
        let blank = json!({"url": "about:blank", "browserContextId": self.tabs.context});
        let made = self.answer(None, "Target.createTarget", blank)?;
        let target = field(&made, "targetId")?;
        let got = self
            .answer(None, "Target.attachToTarget", json!({"targetId": target, "flatten": true}))
            .inspect_err(|_| self.wire().undo(&made))?;
        let session = field(&got, "sessionId")?;
        let main_frame_id = &target;
        let state = self.wire().track(&session, main_frame_id);
        state.lock().problems = std::mem::take(&mut self.tabs.unreported);
        self.tabs.page = Some(Page { target, session: session.clone(), state });
        let mut waiting = Vec::new();
        for (method, params) in [
            ("Page.enable", json!({})),
            ("Page.setLifecycleEventsEnabled", json!({"enabled": true})),
            ("Runtime.enable", json!({})),
            ("Network.enable", json!({"maxTotalBufferSize": 0, "maxResourceBufferSize": 0})),
            ("Runtime.addBinding", json!({"name": BINDING, "executionContextName": ISOLATED_WORLD})),
            ("Page.addScriptToEvaluateOnNewDocument", json!({"source": HELPER, "worldName": ISOLATED_WORLD})),
        ] {
            waiting.push(self.wire().post(Some(&session), method, params).map_err(e)?);
        }
        for p in waiting {
            self.settle(p, self.deadline.end)?;
        }
        Ok(())
    }

    pub(super) fn goto(&mut self, url: &str) -> Result<()> {
        if self.tabs.page.is_none() {
            self.open_tab().inspect_err(|_| self.tabs.discard_page())?;
        }
        let page = self.page()?;
        let nav = loop {
            let own_navigations = {
                let mut tab = page.state.lock();
                tab.inflight.clear();
                tab.images.clear();
                tab.own_navigations
            };
            let nav = self.command("Page.navigate", json!({"url": url}))?;
            let tab = page.state.lock();
            let overtaken_by_the_page = nav["errorText"] == "net::ERR_ABORTED"
                && nav["isDownload"] != true
                && tab.own_navigations != own_navigations
                && nav["loaderId"] != tab.answered_document.as_str();
            drop(tab);
            if !overtaken_by_the_page {
                break nav;
            }
        };
        if let Some(e) = nav["errorText"].as_str().filter(|e| !e.is_empty()) {
            return Err(Error::new("navigation", format!("{url}: {e}")));
        }
        if nav["isDownload"] == true {
            return Err(Error::new("navigation", format!("{url} is a download")));
        }
        let Some(loader) = nav["loaderId"].as_str() else { return Ok(()) };
        loop {
            let slice = (Instant::now() + CANCELLATION_INTERVAL).min(self.deadline.end);
            let seen = page.state.wait(slice, |t| t.dead.clone().map(Err).or(t.arrived(loader).then_some(Ok(()))));
            match seen {
                Some(Ok(())) => return Ok(()),
                Some(Err(d)) => return Err(Error::new("page_crashed", d)),
                None if self.stopped() => return Err(cancelled()),
                None if self.left().is_zero() => {
                    return Err(Error::new("still_loading", format!("{url} did not finish loading in time"))
                        .with("waiting_for", self.waiting()));
                }
                None => {}
            }
        }
    }

    pub(super) fn waiting(&self) -> Value {
        self.page().map(|p| json!(p.state.lock().inflight.values().take(5).collect::<Vec<_>>())).unwrap_or(json!([]))
    }

    pub(super) fn ask(&self, call: impl Fn(u128) -> String) -> Result<Value> {
        loop {
            let page = self.page()?;
            let slice = (Instant::now() + CANCELLATION_INTERVAL).min(self.deadline.end);
            let ctx = page.state.wait(slice, |t| t.dead.clone().map(Err).or(t.context.clone().map(Ok)));
            let ctx = match ctx {
                Some(Ok(c)) => c,
                Some(Err(d)) => return Err(Error::new("page_crashed", d)),
                None if self.stopped() => return Err(cancelled()),
                None if self.left().is_zero() => return Err(Error::new("deadline", "the page never became ready")),
                None => continue,
            };
            let expr = call(self.left().as_millis());
            let p = self
                .wire()
                .post(
                    Some(&page.session),
                    "Runtime.evaluate",
                    json!({"expression": expr, "uniqueContextId": ctx, "awaitPromise": true, "returnByValue": true}),
                )
                .map_err(|e| Error::new("browser", e))?;
            match self.settle(p, self.deadline.end + Duration::from_millis(500)) {
                Ok(v) => return unpack(v),
                Err(e) if e.kind == "browser" && document_replaced(&e.message) && !self.left().is_zero() => {
                    let mut t = page.state.lock();
                    if t.context.as_deref() == Some(&ctx) {
                        t.context = None;
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }
}
fn unpack(v: Value) -> Result<Value> {
    if let Some(e) = v.get("exceptionDetails") {
        return Err(Error::new(
            "page_script",
            e["exception"]["description"].as_str().or(e["text"].as_str()).unwrap_or("script failed"),
        ));
    }
    let mut v = v["result"]["value"].clone();
    if !v.is_object() {
        return Err(Error::new("browser", "expected an object from the page helper"));
    }
    match v.get_mut("err").map(Value::take) {
        None => Ok(v),
        Some(mut e) => {
            let kind = field(&e, "kind")?;
            let message = field(&e, "message")?;
            let o = e.as_object_mut().ok_or_else(|| Error::new("browser", "invalid page error"))?;
            o.remove("kind");
            o.remove("message");
            Err(Error { kind, message, detail: e })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_helper_replies_are_browser_errors() {
        for value in [json!({"err":true}), json!({"err":{}}), json!(42), Value::Null] {
            assert_eq!(unpack(json!({"result":{"value":value}})).unwrap_err().kind, "browser");
        }
    }
}
