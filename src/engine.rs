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
use state::{Deadline, Gate, Picture, Run, Session, Tabs, cancelled, ms, surplus};
use std::{
    collections::VecDeque,
    fs,
    path::Path,
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const STEPS: [&str; 5] = ["fill", "click", "press", "expect", "read"];
const CONTEXTS_BEFORE_IDLE_RETIREMENT: u64 = 1024;

const NO_SESSION_CAN_HAVE_THIS_PREFIX: &str = "once.";

pub fn runs_without_an_open_page(req: &Value) -> Result<()> {
    let usage = |m| Err(Error::new("usage", m));
    if req.get("session").is_some() {
        return Ok(());
    }
    let mut steps = req["steps"].as_array().into_iter().flatten();
    if steps.any(|s| STEPS.iter().any(|kind| s[*kind].get("ref").is_some())) {
        return usage("a reference works only in the session that returned it; pass -s SESSION without --url");
    }
    if req.get("url").is_none() {
        return usage("pass --url URL for a one-off check, or -s SESSION to go on with an open page");
    }
    Ok(())
}

fn keep_unnamed_pictures(shots: &Path) -> VecDeque<Picture> {
    let inside = |dir: &Path| fs::read_dir(dir).into_iter().flatten().flatten().map(|f| f.path());
    let mut kept = Vec::new();
    for folder in inside(shots) {
        if folder.file_name().is_some_and(|n| n.to_string_lossy().starts_with(NO_SESSION_CAN_HAVE_THIS_PREFIX)) {
            let _ = fs::remove_dir(&folder);
            kept.extend(inside(&folder).map(Picture::found));
        } else {
            let _ = fs::remove_dir_all(folder);
        }
    }
    kept.sort_by_key(|p| p.answered);
    kept.into()
}

fn validate(req: &Value) -> Result<()> {
    let bad = |m: String| Err(Error::new("bad_request", m));
    if let Some(k) = req.as_object().and_then(|o| {
        o.keys().find(|k| {
            !["id", "op", "session", "url", "build", "steps", "deadline_ms", "shot", "view", "ephemeral"]
                .contains(&k.as_str())
        })
    }) {
        return bad(format!("unknown field {k}"));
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
        let _ = fs::remove_dir_all(opt.dir.join("profiles"));
        let started = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
        let engine = Self {
            answered: Mutex::new(keep_unnamed_pictures(&opt.dir.join("shots"))),
            unnamed_folder: format!("{NO_SESSION_CAN_HAVE_THIS_PREFIX}{started}"),
            opt,
            browser: Mutex::default(),
            stopping: AtomicBool::new(false),
            sessions: Mutex::default(),
            expired: Mutex::default(),
            unnamed: Mutex::default(),
            gate: Gate::default(),
            tokens: AtomicU64::new(1),
        };
        engine.sweep(Duration::MAX);
        engine
    }

    fn browser(&self) -> Result<Arc<Browser>> {
        let mut b = self.browser.lock()?;
        if self.stopping.load(Ordering::Relaxed) {
            return Err(Error::new("stopping", "the daemon is stopping; nothing was done"));
        }
        if let Some(browser) = b.as_ref().filter(|b| !b.wire.closed()) {
            browser.context_requests.fetch_add(1, Ordering::Relaxed);
            return Ok(browser.clone());
        }
        if let Some(given_up) = b.take() {
            let mut process = crate::recover(&given_up.child);
            process.kill()?;
            process.wait()?;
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
        self.release(slot);
        let _ = fs::remove_dir_all(self.shot_dir(name, slot));
    }

    fn release(&self, slot: &Session) {
        slot.closing.store(true, Ordering::Relaxed);
        crate::recover(&slot.tabs).take();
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

    fn unnamed_slot(&self) -> Result<Arc<Session>> {
        let slot = self.slot("", true);
        let mut unnamed = self.unnamed.lock()?;
        unnamed.retain(|s| s.strong_count() > 0);
        unnamed.push(Arc::downgrade(&slot));
        Ok(slot)
    }

    fn give_back(
        &self,
        slot: &Session,
        mut tabs: MutexGuard<Option<Tabs>>,
        reply: &mut Value,
        result: Result<()>,
    ) -> Result<()> {
        let opened = tabs.take().is_some_and(|t| t.context.is_some());
        drop(tabs);
        self.release(slot);
        let mut answered = crate::recover(&self.answered);
        answered.extend(crate::recover(&slot.shots).drain(..).map(Picture::answered_now));
        if !opened {
            return result;
        }
        reply["page"] = json!("given back with its storage; name a session (-s NAME) to keep it");
        for control in reply.pointer_mut("/view/controls").and_then(Value::as_array_mut).into_iter().flatten() {
            control.as_object_mut().map(|c| c.remove("ref"));
        }
        if reply["timing"].get("open_ms").is_none() {
            return result;
        }
        let advice =
            "the page is gone; to look, open the url with see -s NAME. Doing the steps again repeats their effects";
        result.map_err(|e| e.with("look_again", json!(advice)))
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
        for old in surplus(&mut crate::recover(&self.answered), Instant::now()) {
            let _ = fs::remove_file(&old);
            let _ = old.parent().map(fs::remove_dir);
        }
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
        self.stopping.store(true, Ordering::Relaxed);
        let browser = crate::recover(&self.browser).take();
        let names: Vec<_> = crate::recover(&self.sessions).keys().cloned().collect();
        for n in names {
            self.close(&n);
        }
        let unnamed: Vec<_> = crate::recover(&self.unnamed).iter().filter_map(Weak::upgrade).collect();
        for slot in unnamed {
            self.release(&slot);
        }
        drop(browser);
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
        runs_without_an_open_page(req)?;
        let valid = |n: &&str| {
            (1..=64).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        };
        let bad = || Error::new("bad_request", "session must be 1 to 64 letters, digits, - or _");
        let name = req.get("session").map(|s| s.as_str().filter(valid).ok_or_else(bad)).transpose()?;
        let end = start + Duration::from_millis(req["deadline_ms"].as_u64().unwrap_or(10_000).clamp(1, 600_000));
        let slot = match name {
            Some(n) => self.sessions.lock()?.entry(n.into()).or_insert_with(|| self.slot(n, false)).clone(),
            None => self.unnamed_slot()?,
        };
        *crate::recover(&slot.used) = Some(start);
        let deadline = Deadline { end, cancel };
        let _mine = slot.gate.enter(1, deadline)?;
        let _pass = self.gate.enter(self.opt.active, deadline)?;
        reply["timing"] = json!({"queue_ms": ms(start)});
        let mut guard = slot.tabs.lock()?;
        if slot.closing.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let result = self.enter(req, &slot, &mut guard, name.unwrap_or(&self.unnamed_folder), deadline, reply);
        *crate::recover(&slot.used) = Some(Instant::now());
        if name.is_none() { self.give_back(&slot, guard, reply, result) } else { result }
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
            *guard = Some(Tabs { context: None, browser, page: None, unreported: Default::default() });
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
    use super::state::{JUST_ANSWERED, MAX_PICTURE_BYTES, MAX_PICTURES};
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
    fn old_pictures_leave_in_order_once_there_are_too_many_or_they_are_too_big() {
        let now = Instant::now();
        let picture = |name: String, bytes| Picture { path: name.into(), bytes, answered: now };
        let later = now + JUST_ANSWERED + Duration::from_millis(1);
        let many = || (0..MAX_PICTURES + 2).map(|i| picture(i.to_string(), 1)).collect::<VecDeque<_>>();
        assert!(surplus(&mut many(), now + JUST_ANSWERED).is_empty());
        assert_eq!(surplus(&mut many(), later), [Path::new("0"), Path::new("1")]);
        let mut big: VecDeque<_> = ["a", "b", "c"].map(|n| picture(n.into(), MAX_PICTURE_BYTES / 2)).into();
        assert_eq!(surplus(&mut big, later), [Path::new("a")]);
        assert_eq!(big.len(), 2);
    }

    #[test]
    fn a_new_engine_counts_the_pictures_it_finds_and_clears_named_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let shots = dir.path().join("shots");
        let picture = |folder: &str, age| {
            crate::private::create_dir_all(&shots.join(folder)).unwrap();
            let file = fs::File::create(shots.join(folder).join("1.png")).unwrap();
            file.set_len(MAX_PICTURE_BYTES / 2).unwrap();
            file.set_modified(std::time::SystemTime::now() - age).unwrap();
        };
        let start = || drop(Engine::new(Options { browser: "unused".into(), dir: dir.path().into(), active: 1 }));
        let left = || {
            let mut names: Vec<_> = fs::read_dir(&shots).unwrap().map(|f| f.unwrap().file_name()).collect();
            names.sort();
            names
        };
        for (folder, age) in [("once.1-1", 0), ("once.1-3", 9), ("once.1-5", 5), ("once-1-7", 0)] {
            picture(folder, Duration::from_secs(age));
        }
        start();
        assert_eq!(left(), ["once.1-1", "once.1-3", "once.1-5"]);
        picture("once.1-3", 2 * JUST_ANSWERED);
        start();
        assert_eq!(left(), ["once.1-1", "once.1-5"]);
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

    #[test]
    fn an_engine_that_was_shut_down_starts_no_browser() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let browser = crate::daemon::find_browser().unwrap();
        let engine = Engine::new(Options { dir: dir.path().into(), browser, active: 1 });
        engine.shutdown();
        let request = json!({"url": "http://127.0.0.1:1/"});
        let reply = engine.run(&request, &AtomicBool::new(false));
        assert_eq!(reply["error"]["kind"], "stopping", "{reply}");
        assert!(engine.status()["browser_pid"].is_null());
    }

    struct Stall {
        engine: Engine,
        pid: String,
        _dir: tempfile::TempDir,
    }

    impl Stall {
        fn new() -> Self {
            let dir = tempfile::tempdir_in("/tmp").unwrap();
            let browser = crate::daemon::find_browser().unwrap();
            let engine = Engine::new(Options { dir: dir.path().into(), browser, active: 4 });
            assert_eq!(engine.run(&asks("warm", 9000), &AtomicBool::new(false))["error"]["kind"], "navigation");
            let pid = engine.status()["browser_pid"].to_string();
            Self { engine, pid, _dir: dir }
        }

        fn signal(&self, name: &str) {
            assert!(std::process::Command::new("kill").args([name, &self.pid]).status().unwrap().success());
        }

        fn contexts_and_pages(&self) -> (usize, usize) {
            let browser = self.engine.browser().unwrap();
            let ask =
                |method| browser.wire.post(None, method, json!({})).unwrap().wait(Duration::from_secs(9)).unwrap();
            let targets = ask("Target.getTargets")["targetInfos"].as_array().unwrap().clone();
            let contexts = ask("Target.getBrowserContexts")["browserContextIds"].as_array().unwrap().len();
            (contexts, targets.iter().filter(|t| t["type"] == "page").count())
        }

        fn settles_at(&self, expected: (usize, usize)) {
            let end = Instant::now() + Duration::from_secs(5);
            while self.contexts_and_pages() != expected {
                assert!(Instant::now() < end, "left {:?}, expected {expected:?}", self.contexts_and_pages());
            }
        }
    }

    fn asks(session: &str, deadline_ms: u64) -> Value {
        let mut request = json!({"url": "http://127.0.0.1:1/", "deadline_ms": deadline_ms, "shot": "none"});
        if !session.is_empty() {
            request["session"] = json!(session);
        }
        request
    }

    #[test]
    fn a_context_the_browser_makes_too_late_is_disposed_of_and_the_answer_is_in_time() {
        let stall = Stall::new();
        for session in ["late", ""] {
            for (cancelled, deadline_ms, kind) in [(false, 600, "deadline"), (true, 9000, "cancelled")] {
                stall.signal("-STOP");
                let start = Instant::now();
                let reply = stall.engine.run(&asks(session, deadline_ms), &AtomicBool::new(cancelled));
                let took = start.elapsed();
                stall.signal("-CONT");
                assert_eq!(reply["error"]["kind"], kind, "{reply}");
                let blamed = reply["error"]["message"].as_str().unwrap();
                assert!(cancelled || blamed.contains("the browser did not answer"), "{reply}");
                assert!(took < Duration::from_millis(1600), "answered after {took:?}: {reply}");
                stall.settles_at((1, 1));
            }
        }
        assert_eq!(stall.engine.run(&asks("late", 9000), &AtomicBool::new(false))["error"]["kind"], "navigation");
        stall.settles_at((2, 2));
    }

    #[test]
    fn a_page_the_browser_makes_too_late_is_closed_and_the_answer_is_in_time() {
        let stall = Stall::new();
        stall.signal("-STOP");
        let start = Instant::now();
        stall.engine.park(Duration::ZERO);
        let reply = stall.engine.run(&asks("warm", 600), &AtomicBool::new(false));
        let took = start.elapsed();
        stall.signal("-CONT");
        assert_eq!(reply["error"]["kind"], "deadline", "{reply}");
        assert!(took < Duration::from_millis(1600), "answered after {took:?}: {reply}");
        stall.settles_at((1, 0));
    }

    #[test]
    fn leaving_a_stalled_browser_takes_no_longer_with_more_sessions() {
        let stall = Stall::new();
        for session in ["a", "b", "c", "d", "e"] {
            stall.engine.run(&asks(session, 9000), &AtomicBool::new(false));
        }
        stall.signal("-STOP");
        let start = Instant::now();
        assert!(stall.engine.close("a"));
        let closed = start.elapsed();
        stall.engine.shutdown();
        let left = start.elapsed();
        assert!(closed < Duration::from_millis(500), "closed after {closed:?}");
        assert!(left < Duration::from_millis(4500), "left after {left:?}");
    }

    #[test]
    fn a_context_whose_answer_arrived_unread_is_disposed_of() {
        let stall = Stall::new();
        let browser = stall.engine.browser().unwrap();
        let made = browser.wire.post(None, "Target.createBrowserContext", json!({})).unwrap();
        browser.wire.post(None, "Browser.getVersion", json!({})).unwrap().wait(Duration::from_secs(9)).unwrap();
        drop(made);
        stall.settles_at((1, 1));
    }

    #[test]
    fn a_browser_that_dies_while_it_makes_a_context_is_reported_at_once() {
        let stall = Stall::new();
        stall.signal("-STOP");
        let reply = std::thread::scope(|s| {
            let run = s.spawn(|| stall.engine.run(&asks("late", 9000), &AtomicBool::new(false)));
            while stall.engine.status()["active"] != 1 {}
            stall.signal("-9");
            run.join().unwrap()
        });
        assert_eq!(reply["error"]["kind"], "browser_crashed", "{reply}");
        assert_eq!(stall.engine.run(&asks("late", 9000), &AtomicBool::new(false))["error"]["kind"], "navigation");
        stall.settles_at((1, 1));
    }
    #[test]
    fn a_browser_that_never_reads_again_is_replaced_once_its_queue_is_full() {
        let stall = Stall::new();
        let hung = stall.engine.browser().unwrap();
        stall.signal("-STOP");
        let refused = (0..5000).find_map(|_| hung.wire.post(None, "Browser.getVersion", json!({})).err());
        assert!(refused.is_some_and(|e| e.contains("stopped reading")));
        drop(hung);
        let start = Instant::now();
        let reply = stall.engine.run(&asks("next", 9000), &AtomicBool::new(false));
        assert_eq!(reply["error"]["kind"], "navigation", "{reply}");
        assert!(start.elapsed() < Duration::from_secs(6), "replaced after {:?}", start.elapsed());
        assert_ne!(stall.engine.status()["browser_pid"].to_string(), stall.pid);
        let gone = std::process::Command::new("kill").args(["-0", &stall.pid]).status().unwrap();
        assert!(!gone.success(), "the hung browser is still there");
    }
}
