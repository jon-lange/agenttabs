use super::browser::{Browser, Options};
use crate::{Error, Result, transport::TabState};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
pub(super) const CANCELLATION_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Default)]
pub(super) struct Gate {
    pub(super) state: Mutex<(usize, u64, VecDeque<u64>)>,
    pub(super) changed: Condvar,
}
pub(super) struct Pass<'a>(&'a Gate);

#[derive(Clone, Copy)]
pub(super) struct Deadline<'a> {
    pub(super) end: Instant,
    pub(super) cancel: &'a AtomicBool,
}

impl Gate {
    pub(super) fn enter(&self, limit: usize, deadline: Deadline<'_>) -> Result<Pass<'_>> {
        let mut s = self.state.lock()?;
        let me = s.1;
        s.1 += 1;
        s.2.push_back(me);
        loop {
            if s.0 < limit && s.2.front() == Some(&me) {
                s.2.pop_front();
                s.0 += 1;
                self.changed.notify_all();
                return Ok(Pass(self));
            }
            let late = Instant::now() >= deadline.end;
            if late || deadline.cancel.load(Ordering::Relaxed) {
                s.2.retain(|t| *t != me);
                self.changed.notify_all();
                return Err(if late {
                    Error::new("deadline", "the deadline passed while queued; nothing was done")
                } else {
                    cancelled()
                });
            }
            s = self.changed.wait_timeout(s, CANCELLATION_INTERVAL)?.0;
        }
    }
}
impl Drop for Pass<'_> {
    fn drop(&mut self) {
        crate::recover(&self.0.state).0 -= 1;
        self.0.changed.notify_all();
    }
}

pub(super) fn cancelled() -> Error {
    Error::new("cancelled", "the request was cancelled")
}

pub(super) struct Page {
    pub(super) target: String,
    pub(super) session: String,
    pub(super) state: Arc<TabState>,
}

pub(super) struct Parked {
    pub(super) url: String,
    pub(super) digest: Value,
    pub(super) storage: Value,
    pub(super) problems: VecDeque<String>,
}

pub(super) struct Tabs {
    pub(super) browser: Arc<Browser>,
    pub(super) context: String,
    pub(super) page: Option<Page>,
    pub(super) parked: Option<Parked>,
}

impl Drop for Tabs {
    fn drop(&mut self) {
        if let Some(p) = &self.page {
            self.browser.wire.untrack(&p.session);
        }
        let _ = self.browser.wire.call(None, "Target.disposeBrowserContext", json!({"browserContextId": self.context}));
    }
}

#[derive(Default)]
pub(super) struct Session {
    pub(super) serial: u64,
    pub(super) closing: AtomicBool,
    pub(super) gate: Gate,
    pub(super) tabs: Mutex<Option<Tabs>>,
    pub(super) shots: Mutex<VecDeque<PathBuf>>,
    pub(super) used: Mutex<Option<Instant>>,
}

pub(super) struct Run<'a> {
    pub(super) engine: &'a Engine,
    pub(super) name: &'a str,
    pub(super) slot: &'a Session,
    pub(super) tabs: &'a mut Tabs,
    pub(super) deadline: Deadline<'a>,
}

pub struct Engine {
    pub(super) opt: Options,
    pub(super) browser: Mutex<Option<Arc<Browser>>>,
    pub(super) sessions: Mutex<HashMap<String, Arc<Session>>>,
    pub(super) gate: Gate,
    pub(super) tokens: AtomicU64,
}
pub(super) fn field(v: &Value, key: &str) -> Result<String> {
    v[key].as_str().map(str::to_owned).ok_or_else(|| Error::new("browser", format!("missing {key} in a browser reply")))
}

pub(super) fn ms(t: Instant) -> f64 {
    (t.elapsed().as_secs_f64() * 1e4).round() / 10.
}
impl Tabs {
    pub(super) fn discard_page(&mut self) {
        if let Some(p) = self.page.take() {
            self.browser.wire.untrack(&p.session);
            let _ = self.browser.wire.call(None, "Target.closeTarget", json!({"targetId": p.target}));
        }
    }
}
impl Engine {
    pub(super) fn shot_dir(&self, name: &str, slot: &Session) -> PathBuf {
        self.opt.dir.join("shots").join(format!("{name}-{}", slot.serial))
    }
}
