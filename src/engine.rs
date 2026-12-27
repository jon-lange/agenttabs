mod browser;

mod state;

mod page;

mod capture;

mod input;

mod steps;

use crate::{Error, Result};
use browser::Browser;
pub use browser::Options;
use serde_json::{Value, json};
pub use state::Engine;
use state::{Deadline, Gate, Run, Session, Tabs, cancelled, field, ms};
use std::{
    fs,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

const STEPS: [&str; 5] = ["fill", "click", "press", "expect", "read"];
const CONTEXTS_BEFORE_IDLE_RETIREMENT: u64 = 1024;

fn validate(req: &Value) -> Result<()> {
    let bad = |m: String| Err(Error::new("bad_request", m));
    if let Some(k) = req.as_object().and_then(|o| {
        o.keys().find(|k| {
            !["id", "op", "session", "url", "build", "changed", "steps", "deadline_ms", "shot", "view", "ephemeral"]
                .contains(&k.as_str())
        })
    }) {
        return bad(format!("unknown field {k}"));
    }
    if req.get("changed").is_some() && req.get("url").is_some() {
        return bad("--changed requires an already open page, omit --url".into());
    }
    if let Some(u) = req.get("url")
        && !u.as_str().is_some_and(|u| u.starts_with("http://") || u.starts_with("https://"))
    {
        return bad("url must be http or https".into());
    }
    if let Some(s) = req.get("shot")
        && !matches!(s.as_str(), Some("region" | "view" | "failure" | "none"))
    {
        return bad("shot is region, view, failure or none".into());
    }
    let steps = match req.get("steps") {
        None => return Ok(()),
        Some(s) => s.as_array().ok_or_else(|| Error::new("bad_request", "steps must be an array"))?,
    };
    if steps.len() > 64 {
        return bad("at most 64 steps".into());
    }
    for (i, s) in steps.iter().enumerate() {
        let kinds: Vec<_> = STEPS.iter().filter(|k| s.get(**k).is_some()).collect();
        let [kind] = kinds[..] else { return bad(format!("steps[{i}] needs exactly one of {}", STEPS.join(", "))) };
        let ok = if *kind == "press" { s[*kind].is_string() } else { s[*kind].is_object() };
        if !ok || (*kind == "fill" && !s["value"].is_string()) {
            return bad(format!("steps[{i}]: malformed {kind}"));
        }
        let extra = match *kind {
            "fill" => &["value"][..],
            "expect" => &["text", "contains", "gone", "golden", "update_golden"][..],
            _ => &[],
        };
        if req.get("changed").is_some() && !matches!(*kind, "expect" | "read") {
            return bad(format!("steps[{i}]: --changed only looks; run {kind} in a second call once it has passed"));
        }
        if s.get("golden").is_some_and(|g| !g.as_str().is_some_and(|g| Path::new(g).is_absolute())) {
            return bad(format!("steps[{i}]: golden must be an absolute path"));
        }
        if let Some(k) = s
            .as_object()
            .ok_or_else(|| Error::new("bad_request", "step must be an object"))?
            .keys()
            .find(|k| k != kind && !extra.contains(&k.as_str()))
        {
            return bad(format!("steps[{i}]: {kind} does not take {k}"));
        }
    }
    Ok(())
}

fn what_was_lost(kind: &str) -> &'static str {
    match kind {
        "browser_crashed" => "the browser exited; this session's page and storage are gone",
        "session_expired" => "this session was closed after a long idle time; its page and storage are gone",
        "page_released" => "this page was put away while idle and its state is gone",
        _ => "the page's process ended and its state is gone",
    }
}

impl Engine {
    pub fn new(opt: Options) -> Self {
        for abandoned in ["profiles", "shots"] {
            let _ = fs::remove_dir_all(opt.dir.join(abandoned));
        }
        Self {
            opt,
            browser: Mutex::default(),
            sessions: Mutex::default(),
            expired: Mutex::default(),
            gate: Gate::default(),
            tokens: AtomicU64::new(1),
        }
    }

    fn browser(&self) -> Result<Arc<Browser>> {
        let mut b = self.browser.lock()?;
        if let Some(browser) = b.as_ref().filter(|b| !b.wire.closed()) {
            browser.context_requests.fetch_add(1, Ordering::Relaxed);
            return Ok(browser.clone());
        }
        let browser = Browser::launch(&self.opt)?;
        *b = Some(browser.clone());
        Ok(browser)
    }

    pub fn session_count(&self) -> usize {
        crate::recover(&self.sessions).len()
    }

    pub fn status(&self) -> Value {
        let names: Vec<_> = crate::recover(&self.sessions).iter().map(|(n, s)| (n.clone(), s.clone())).collect();
        let list: Vec<_> = names
            .iter()
            .map(|(n, s)| {
                json!({
                        "session": n, "busy": crate::recover(&s.gate.state).0 > 0,
                        "parked": *crate::recover(&s.lost) == Some("page_released"),
                "idle_s": crate::recover(&s.used).map(|t| t.elapsed().as_secs()),
                    })
            })
            .collect();
        let g = crate::recover(&self.gate.state);
        json!({"ok": true, "active": g.0, "queued": g.2.len(), "limit": self.opt.active, "sessions": list,
            "browser_pid": crate::recover(&self.browser).as_ref().map(|b| crate::recover(&b.child).id())})
    }

    pub fn close(&self, name: &str) -> bool {
        let Some(slot) = crate::recover(&self.sessions).remove(name) else { return false };
        self.discard(name, &slot);
        true
    }

    fn discard(&self, name: &str, slot: &Session) {
        slot.closing.store(true, Ordering::Relaxed);
        crate::recover(&slot.tabs).take();
        let _ = fs::remove_dir_all(self.shot_dir(name, slot));
        let mut browser = crate::recover(&self.browser);
        if let Some(b) = browser.as_ref()
            && b.context_requests.load(Ordering::Relaxed) >= CONTEXTS_BEFORE_IDLE_RETIREMENT
            && Arc::strong_count(b) == 1
            && self.session_count() == 0
        {
            browser.take();
        }
    }

    fn slot(&self, name: &str, claimed: bool) -> Arc<Session> {
        let expired = crate::recover(&self.expired).remove(name) && !claimed;
        Arc::new(Session {
            serial: self.tokens.fetch_add(1, Ordering::Relaxed),
            claimed,
            lost: Mutex::new(expired.then_some("session_expired")),
            ..Session::default()
        })
    }

    pub fn claim(&self, name: &str) -> bool {
        let mut sessions = crate::recover(&self.sessions);
        let free = !sessions.contains_key(name);
        if free {
            sessions.insert(name.into(), self.slot(name, true));
        }
        free
    }

    pub fn sweep(&self, idle: Duration) {
        let mut sessions = crate::recover(&self.sessions);
        let old: Vec<_> = sessions
            .iter()
            .filter(|(_, s)| {
                !s.claimed && Arc::strong_count(s) == 1 && crate::recover(&s.used).is_some_and(|t| t.elapsed() > idle)
            })
            .map(|(n, _)| n.clone())
            .collect();
        let old: Vec<_> = old.into_iter().filter_map(|n| sessions.remove_entry(&n)).collect();
        crate::recover(&self.expired).extend(old.iter().map(|(n, _)| n.clone()));
        drop(sessions);
        for (name, slot) in old {
            self.discard(&name, &slot);
        }
    }

    pub fn park(&self, idle: Duration) {
        let sessions: Vec<_> = crate::recover(&self.sessions).values().cloned().collect();
        let never = AtomicBool::new(false);
        for slot in &sessions {
            let Ok(_mine) = slot.gate.enter(1, Deadline { end: Instant::now(), cancel: &never }) else { continue };
            let Ok(mut guard) = slot.tabs.lock() else { continue };
            if crate::recover(&slot.used).is_none_or(|t| t.elapsed() < idle) {
                continue;
            }
            let Some(tabs) = guard.as_mut().filter(|t| t.page.is_some()) else { continue };
            tabs.unreported =
                tabs.page.as_ref().map(|p| std::mem::take(&mut p.state.lock().problems)).unwrap_or_default();
            tabs.discard_page();
            *crate::recover(&slot.lost) = Some("page_released");
        }
    }

    pub fn shutdown(&self) {
        let names: Vec<_> = crate::recover(&self.sessions).keys().cloned().collect();
        for n in names {
            self.close(&n);
        }
        crate::recover(&self.browser).take();
    }

    pub fn run(&self, req: &Value, cancel: &AtomicBool) -> Value {
        let start = Instant::now();
        let mut reply = json!({"id": req["id"], "session": req["session"]});
        let result = self.admit(req, cancel, start, &mut reply);
        reply["ok"] = json!(result.is_ok());
        if let Err(e) = result {
            reply["error"] = e.to_json();
        }
        reply["timing"]["total_ms"] = json!(ms(start));
        reply
    }

    fn admit(&self, req: &Value, cancel: &AtomicBool, start: Instant, reply: &mut Value) -> Result<()> {
        validate(req)?;
        let name = req["session"].as_str().unwrap_or("");
        if name.is_empty() || name.len() > 64 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        {
            return Err(Error::new("bad_request", "session must be 1 to 64 letters, digits, - or _"));
        }
        let end = start + Duration::from_millis(req["deadline_ms"].as_u64().unwrap_or(10_000).clamp(1, 600_000));
        let slot = self.sessions.lock()?.entry(name.into()).or_insert_with(|| self.slot(name, false)).clone();
        *crate::recover(&slot.used) = Some(start);
        let deadline = Deadline { end, cancel };
        let _mine = slot.gate.enter(1, deadline)?;
        let _pass = self.gate.enter(self.opt.active, deadline)?;
        reply["timing"] = json!({"queue_ms": ms(start)});
        let mut guard = slot.tabs.lock()?;
        if slot.closing.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let result = self.enter(req, &slot, &mut guard, name, deadline, reply);
        *crate::recover(&slot.used) = Some(Instant::now());
        result
    }

    fn enter(
        &self,
        req: &Value,
        slot: &Session,
        guard: &mut Option<Tabs>,
        name: &str,
        deadline: Deadline<'_>,
        reply: &mut Value,
    ) -> Result<()> {
        let url = req["url"].as_str();
        if let Some(t) = guard.as_mut() {
            if t.browser.wire.closed() {
                *crate::recover(&slot.lost) = Some("browser_crashed");
                *guard = None;
            } else if t.page.as_ref().is_some_and(|p| p.state.lock().dead.is_some()) {
                *crate::recover(&slot.lost) = Some("page_crashed");
            }
        }
        if let Some(kind) = *crate::recover(&slot.lost) {
            if let Some(t) = guard.as_mut() {
                t.discard_page();
            }
            if url.is_none() {
                return Err(Error::new(kind, format!("{}; nothing was done, open the url again", what_was_lost(kind))));
            }
            reply["recovered_from"] = json!(kind);
        }
        if guard.is_none() {
            if url.is_none() {
                return Err(Error::new("no_page", "this session has no page yet; pass a url"));
            }
            let browser = self.browser()?;
            let made = browser
                .wire
                .call(None, "Target.createBrowserContext", json!({"disposeOnDetach": true}))
                .map_err(|e| Error::new("browser", e))?;
            *guard = Some(Tabs {
                context: field(&made, "browserContextId")?,
                browser,
                page: None,
                unreported: Default::default(),
            });
        }
        let mut run = Run {
            engine: self,
            name,
            slot,
            tabs: guard.as_mut().ok_or_else(|| Error::new("browser", "missing browser context"))?,
            deadline,
        };
        run.trim_previous_shots()?;
        let result = run.all(req, reply).map_err(|mut e| {
            if matches!(e.kind.as_str(), "browser" | "page_crashed") && run.tabs.browser.wire.closed() {
                e.kind = "browser_crashed".into();
            }
            e
        });
        if let Some(p) = &run.tabs.page {
            let mut tab = p.state.lock();
            reply["url"] = json!(tab.url);
            let problems: Vec<_> = tab.problems.drain(..).collect();
            if !problems.is_empty() {
                reply["problems"] = json!(problems);
            }
        }
        if let Err(error) = &result {
            run.explain(req, reply);
            if req["shot"] != "none" && error.detail.get("shot").is_none() && !run.stopped() {
                match run.capture(None).and_then(|(png, _)| run.save(&png)) {
                    Ok(path) => reply["shot"] = json!(path),
                    Err(e) => reply["evidence_error"] = json!(e.message),
                }
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worn_browser_retires_only_after_the_last_session_leaves() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let engine =
            Engine::new(Options { dir: dir.path().into(), browser: crate::daemon::find_browser().unwrap(), active: 1 });
        assert!(engine.claim("first"));
        for _ in 1..CONTEXTS_BEFORE_IDLE_RETIREMENT {
            engine.browser().unwrap();
        }
        let pid = engine.status()["browser_pid"].clone();
        assert!(pid.is_number());
        assert!(engine.close("first"));
        assert_eq!(engine.status()["browser_pid"], pid);
        assert!(engine.claim("held"));
        assert!(engine.claim("other"));
        engine.browser().unwrap();
        assert!(engine.close("other"));
        assert_eq!(engine.status()["browser_pid"], pid);
        assert!(engine.close("held"));
        assert!(engine.status()["browser_pid"].is_null());
    }

    #[test]
    fn requests_are_checked_before_the_browser_starts() {
        let ok = json!({"session":"a","url":"http://x/","steps":[{"fill":{"css":"#n"},"value":"v"},{"press":"Enter"},{"expect":{"css":"p"},"text":"t"}]});
        assert!(validate(&ok).is_ok());
        for bad in [
            json!({"eval": "x"}),
            json!({"url": "file:///etc/passwd"}),
            json!({"steps": [{"click": {}, "read": {}}]}),
            json!({"steps": [{"fill": {}}]}),
            json!({"steps": [{"click": "x"}]}),
            json!({"steps": [{"click": {}, "text": "x"}]}),
            json!({"shot": "big"}),
        ] {
            assert_eq!(validate(&bad).unwrap_err().kind, "bad_request", "{bad}");
        }
    }

    #[test]
    fn the_gate_is_first_come_first_served_and_forgets_those_who_leave() {
        let (g, never) = (Gate::default(), AtomicBool::new(false));
        let soon = |ms| Instant::now() + Duration::from_millis(ms);
        let first = g.enter(1, Deadline { end: soon(10), cancel: &never }).ok().unwrap();
        assert_eq!(g.enter(1, Deadline { end: soon(10), cancel: &never }).err().unwrap().kind, "deadline");
        assert_eq!(
            g.enter(1, Deadline { end: soon(1000), cancel: &AtomicBool::new(true) }).err().unwrap().kind,
            "cancelled"
        );
        drop(first);
        assert!(g.enter(1, Deadline { end: soon(10), cancel: &never }).is_ok());
        let s = g.state.lock().unwrap();
        assert_eq!((s.0, s.2.len()), (0, 0));
    }

    #[test]
    fn a_poisoned_gate_refuses_admission() {
        let gate = Gate::default();
        let _ = std::panic::catch_unwind(|| {
            let _guard = gate.state.lock().unwrap();
            panic!("interrupted admission");
        });
        let result = gate.enter(1, Deadline { end: Instant::now(), cancel: &AtomicBool::new(false) });
        assert_eq!(result.err().unwrap().kind, "poisoned");
    }
}
