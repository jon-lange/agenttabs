use command_fds::{CommandFdExt, FdMapping};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    process::{Child, Command},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const FRAME_LIMIT: u64 = 64 * 1024 * 1024;
const RING: usize = 50;
const MAX_UNWRITTEN: usize = 1024;
pub const ISOLATED_WORLD: &str = "agenttabs";
pub const BINDING: &str = "__atEvent";

#[derive(Default)]
pub struct Tab {
    pub main_frame: String,
    pub url: String,
    pub context: Option<String>,
    pub documents: u64,
    pub own_navigations: u64,
    pub answered_document: String,
    pub loaded: HashSet<String>,
    pub loaders_oldest_first: VecDeque<String>,
    pub problems: VecDeque<String>,
    pub inflight: HashMap<String, String>,
    pub images: HashMap<String, String>,
    pub hits: HashMap<u64, Value>,
    pub dead: Option<String>,
}

impl Tab {
    fn problem(&mut self, text: String) {
        if self.problems.len() == RING {
            self.problems.pop_front();
        }
        self.problems.push_back(text.chars().take(300).collect());
    }

    pub fn arrived(&self, loader: &str) -> bool {
        self.loaded.contains(loader)
            || self.loaders_oldest_first.iter().skip_while(|l| *l != loader).any(|l| self.loaded.contains(l))
    }
}

#[derive(Default)]
pub struct TabState {
    tab: Mutex<Tab>,
    changed: Condvar,
}

impl TabState {
    fn invalidate(mut tab: MutexGuard<'_, Tab>) -> MutexGuard<'_, Tab> {
        tab.dead = Some("interrupted tab update".into());
        tab.context = None;
        tab.hits.clear();
        tab
    }

    pub fn lock(&self) -> MutexGuard<'_, Tab> {
        self.tab.lock().unwrap_or_else(|e| Self::invalidate(e.into_inner()))
    }
    pub fn wait<T>(&self, end: Instant, mut ready: impl FnMut(&mut Tab) -> Option<T>) -> Option<T> {
        let mut tab = self.lock();
        loop {
            if let Some(v) = ready(&mut tab) {
                return Some(v);
            }
            let left = end.checked_duration_since(Instant::now())?;
            tab = self
                .changed
                .wait_timeout(tab, left)
                .map(|pair| pair.0)
                .unwrap_or_else(|e| Self::invalidate(e.into_inner().0));
        }
    }
}

type Reply = std::result::Result<Value, String>;

#[derive(Default)]
struct Routes {
    pending: HashMap<u64, mpsc::Sender<Reply>>,
    tabs: HashMap<String, Arc<TabState>>,
    closed: Option<String>,
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

fn apply(tab: &mut Tab, method: &str, p: &Value) -> Option<(&'static str, Value)> {
    match method {
        "Runtime.executionContextCreated" => {
            let c = &p["context"];
            if c["name"] == ISOLATED_WORLD && c["auxData"]["frameId"] == tab.main_frame.as_str() {
                tab.context = c["uniqueId"].as_str().map(str::to_owned);
                tab.documents += 1;
            }
        }
        "Page.frameNavigated" if p["frame"]["id"] == tab.main_frame.as_str() => tab.url = text(&p["frame"]["url"]),
        "Page.frameRequestedNavigation" if p["frameId"] == tab.main_frame.as_str() => tab.own_navigations += 1,
        "Page.navigatedWithinDocument" if p["frameId"] == tab.main_frame.as_str() => tab.url = text(&p["url"]),
        "Runtime.executionContextDestroyed" => {
            if tab.context.as_deref() == p["executionContextUniqueId"].as_str() {
                tab.context = None;
            }
        }
        "Runtime.executionContextsCleared" => tab.context = None,
        "Page.lifecycleEvent" if p["name"] == "init" && p["frameId"] == tab.main_frame.as_str() => {
            if tab.loaders_oldest_first.len() == 16 {
                tab.loaders_oldest_first.pop_front();
            }
            tab.loaders_oldest_first.push_back(text(&p["loaderId"]));
        }
        "Page.lifecycleEvent" if p["name"] == "load" && p["frameId"] == tab.main_frame.as_str() => {
            if tab.loaded.len() > 16 {
                tab.loaded.clear();
            }
            tab.loaded.insert(text(&p["loaderId"]));
        }
        "Runtime.bindingCalled" if p["name"] == BINDING => {
            if let Ok(v) = serde_json::from_str::<Value>(p["payload"].as_str().unwrap_or(""))
                && let Some(token) = v["token"].as_u64()
            {
                if tab.hits.len() > 64 {
                    tab.hits.clear();
                }
                let first = tab.hits.entry(token).or_insert_with(|| v.clone());
                if first.get("hit").is_none() {
                    *first = v;
                }
            }
        }
        "Runtime.exceptionThrown" => {
            let d = &p["exceptionDetails"];
            let what = d["exception"]["description"].as_str().or(d["text"].as_str());
            tab.problem(format!("exception: {}", what.unwrap_or("unknown")));
        }
        "Runtime.consoleAPICalled" if p["type"] == "error" || p["type"] == "assert" => {
            let parts: Vec<_> = p["args"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|a| {
                    a["value"]
                        .as_str()
                        .map(str::to_owned)
                        .or(a["description"].as_str().map(str::to_owned))
                        .unwrap_or_else(|| a["value"].to_string())
                })
                .collect();
            tab.problem(format!("console.error: {}", parts.join(" ")));
        }
        "Network.requestWillBeSent" => {
            if p["redirectResponse"].is_object() && p["type"] == "Document" && p["frameId"] == tab.main_frame.as_str() {
                tab.answered_document = text(&p["loaderId"]);
            }
            if !matches!(p["type"].as_str(), Some("EventSource" | "WebSocket" | "Ping")) && tab.inflight.len() < 1000 {
                tab.inflight.insert(text(&p["requestId"]), text(&p["request"]["url"]));
                if p["type"] == "Image" {
                    tab.images.entry(text(&p["requestId"])).or_insert_with(|| text(&p["request"]["url"]));
                }
            }
        }
        "Network.responseReceived" => {
            if p["type"] == "Document" && p["frameId"] == tab.main_frame.as_str() {
                tab.answered_document = text(&p["loaderId"]);
            }
            let r = &p["response"];
            if r["status"].as_u64().unwrap_or(0) >= 400 {
                tab.problem(format!("HTTP {}: {}", r["status"], r["url"].as_str().unwrap_or("")));
            }
        }
        "Network.loadingFinished" => {
            tab.inflight.remove(p["requestId"].as_str().unwrap_or(""));
            tab.images.remove(p["requestId"].as_str().unwrap_or(""));
        }
        "Network.loadingFailed" => {
            tab.images.remove(p["requestId"].as_str().unwrap_or(""));
            if let Some(url) = tab.inflight.remove(p["requestId"].as_str().unwrap_or(""))
                && p["canceled"] != true
            {
                tab.problem(format!("request failed: {url} ({})", p["errorText"].as_str().unwrap_or("")));
            }
        }
        "Page.javascriptDialogOpening" => {
            tab.problem(format!("dialog dismissed: {} {}", p["type"].as_str().unwrap_or(""), p["message"]));
            return Some(("Page.handleJavaScriptDialog", json!({"accept": p["type"] == "beforeunload"})));
        }
        "Inspector.targetCrashed" => tab.dead = Some("the page's renderer process crashed".into()),
        "Inspector.detached" | "Target.detachedFromTarget" => tab.dead = Some("the tab was closed".into()),
        _ => {}
    }
    None
}

pub struct Transport {
    counter: AtomicU64,
    routes: Mutex<Routes>,
    pipe: UnixStream,
    outbox: mpsc::SyncSender<Vec<u8>>,
    disconnected: Condvar,
}

impl Transport {
    pub fn spawn(mut cmd_with_child_pipe_ends: Command) -> std::result::Result<(Arc<Self>, Child), String> {
        let err = |e: std::io::Error| e.to_string();
        let (pipe, input) = UnixStream::pair().map_err(err)?;
        let (output, reader) = UnixStream::pair().map_err(err)?;
        let (outbox, unwritten) = mpsc::sync_channel::<Vec<u8>>(MAX_UNWRITTEN);
        let mut writer = pipe.try_clone().map_err(err)?;
        cmd_with_child_pipe_ends
            .fd_mappings(vec![
                FdMapping { parent_fd: input.into(), child_fd: 3 },
                FdMapping { parent_fd: output.into(), child_fd: 4 },
            ])
            .map_err(|e| e.to_string())?;
        let child = cmd_with_child_pipe_ends.spawn().map_err(|e| format!("cannot start the browser: {e}"))?;
        drop(cmd_with_child_pipe_ends);
        let wire = Arc::new(Self {
            counter: AtomicU64::new(1),
            routes: Mutex::default(),
            pipe,
            outbox,
            disconnected: Condvar::new(),
        });
        thread::Builder::new()
            .name("cdp-writer".into())
            .spawn(move || {
                let _ = unwritten.iter().try_for_each(|data| writer.write_all(&data));
                let _ = writer.shutdown(std::net::Shutdown::Both);
            })
            .map_err(err)?;
        let inbox = wire.clone();
        thread::Builder::new()
            .name("cdp-reader".into())
            .spawn(move || {
                let reason = inbox.read_loop(reader);
                inbox.disconnect(reason);
            })
            .map_err(err)?;
        Ok((wire, child))
    }

    fn read_loop(&self, input: UnixStream) -> String {
        let mut reader = BufReader::with_capacity(64 * 1024, input);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.by_ref().take(FRAME_LIMIT).read_until(0, &mut buf) {
                Ok(0) => return "the browser exited".into(),
                Err(e) => return e.to_string(),
                Ok(_) => {}
            }
            if buf.pop() != Some(0) {
                return "truncated or oversized browser message".into();
            }
            match serde_json::from_slice(&buf) {
                Ok(msg) => self.dispatch(msg),
                Err(e) => return format!("bad browser message: {e}"),
            }
            if buf.capacity() > 1 << 20 {
                buf = Vec::new();
            }
        }
    }

    fn dispatch(&self, mut msg: Value) {
        if let Some(id) = msg["id"].as_u64() {
            let mut routes = crate::recover(&self.routes);
            if let Some(tx) = routes.pending.remove(&id) {
                let _ = tx.send(match msg.get("error") {
                    Some(e) => Err(e["message"].as_str().unwrap_or("browser error").to_owned()),
                    None if msg["result"].is_object() => Ok(msg["result"].take()),
                    None => Err("missing or invalid browser result".into()),
                });
            } else {
                drop(routes);
                self.undo(&msg["result"]);
            }
            return;
        }
        let method = msg["method"].as_str().unwrap_or("");
        let session =
            if method == "Target.detachedFromTarget" { &msg["params"]["sessionId"] } else { &msg["sessionId"] };
        let Some(session) = session.as_str() else { return };
        let Some(state) = crate::recover(&self.routes).tabs.get(session).cloned() else { return };
        let answer = apply(&mut state.lock(), method, &msg["params"]);
        state.changed.notify_all();
        if let Some((method, params)) = answer {
            let _ = self.post(Some(session), method, params);
        }
    }

    fn disconnect(&self, reason: String) {
        let mut routes = crate::recover(&self.routes);
        for (_, tx) in routes.pending.drain() {
            let _ = tx.send(Err(reason.clone()));
        }
        for (_, state) in routes.tabs.drain() {
            state.lock().dead = Some(reason.clone());
            state.changed.notify_all();
        }
        routes.closed = Some(reason);
        self.disconnected.notify_all();
        drop(routes);
        let _ = self.pipe.shutdown(std::net::Shutdown::Both);
    }

    pub fn wait_for_disconnect(&self, timeout: Duration) {
        let routes = crate::recover(&self.routes);
        drop(
            self.disconnected
                .wait_timeout_while(routes, timeout, |r| r.closed.is_none())
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }

    pub fn closed(&self) -> bool {
        crate::recover(&self.routes).closed.is_some()
    }

    pub fn track(&self, session: &str, main_frame: &str) -> Arc<TabState> {
        let state = Arc::new(TabState::default());
        state.lock().main_frame = main_frame.to_owned();
        crate::recover(&self.routes).tabs.insert(session.to_owned(), state.clone());
        state
    }
    pub fn untrack(&self, session: &str) {
        crate::recover(&self.routes).tabs.remove(session);
    }

    pub fn post(
        &self,
        session: Option<&str>,
        method: &'static str,
        params: Value,
    ) -> std::result::Result<Pending<'_>, String> {
        let id = self.counter.fetch_add(1, Ordering::Relaxed);
        let mut req = json!({"id": id, "method": method, "params": params});
        if let Some(session) = session {
            req["sessionId"] = json!(session);
        }
        let mut data = serde_json::to_vec(&req).map_err(|e| e.to_string())?;
        data.push(0);
        let (tx, rx) = mpsc::channel();
        {
            let mut routes = crate::recover(&self.routes);
            if let Some(err) = &routes.closed {
                return Err(err.clone());
            }
            routes.pending.insert(id, tx);
        }
        let pending = Pending { wire: self, id, rx, method };
        if self.outbox.try_send(data).is_err() {
            self.disconnect("the browser stopped reading".into());
            return Err(format!("{method}: the browser stopped reading"));
        }
        Ok(pending)
    }

    pub fn undo(&self, made: &Value) {
        for (key, method) in [("browserContextId", "Target.disposeBrowserContext"), ("targetId", "Target.closeTarget")]
        {
            if let Some(id) = made[key].as_str() {
                let _ = self.post(None, method, json!({key: id}));
            }
        }
    }
}

pub struct Pending<'a> {
    wire: &'a Transport,
    id: u64,
    rx: mpsc::Receiver<Reply>,
    pub method: &'static str,
}

impl Pending<'_> {
    pub fn poll(&self, slice: Duration) -> Option<Reply> {
        match self.rx.recv_timeout(slice) {
            Ok(r) => Some(r),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(_) => Some(Err("the browser exited".into())),
        }
    }
    pub fn wait(self, limit: Duration) -> Reply {
        self.poll(limit)
            .unwrap_or_else(|| Err("no reply from the browser".into()))
            .map_err(|e| format!("{}: {e}", self.method))
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        crate::recover(&self.wire.routes).pending.remove(&self.id);
        if let Ok(Ok(unread)) = self.rx.try_recv() {
            self.wire.undo(&unread);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_do_not_count_as_loading_but_failures_are_kept() {
        let mut t = Tab::default();
        for (id, kind) in [("1", "EventSource"), ("2", "Fetch")] {
            apply(&mut t, "Network.requestWillBeSent", &json!({"requestId":id,"type":kind,"request":{"url":"/x"}}));
        }
        assert_eq!(t.inflight.len(), 1);
        apply(&mut t, "Network.loadingFailed", &json!({"requestId":"2","errorText":"net::ERR"}));
        assert!(t.inflight.is_empty() && t.problems[0].contains("/x"));
    }

    #[test]
    fn the_first_guard_report_wins_and_the_ring_is_bounded() {
        let mut t = Tab::default();
        for hit in ["false", "true"] {
            apply(
                &mut t,
                "Runtime.bindingCalled",
                &json!({"name":BINDING,"payload":format!("{{\"token\":7,\"hit\":{hit}}}")}),
            );
        }
        assert_eq!(t.hits[&7]["hit"], false);
        for i in 0..200 {
            t.problem(i.to_string());
        }
        assert_eq!((t.problems.len(), t.problems.back().unwrap().as_str()), (RING, "199"));
    }
}
