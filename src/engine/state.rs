use super::browser::{Browser, Options};
use crate::{Error, Result, transport::TabState};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};
pub(super) const CANCELLATION_INTERVAL: Duration = Duration::from_millis(100);
pub(super) const MAX_PICTURES: usize = 1000;
pub(super) const MAX_PICTURE_BYTES: u64 = 256 * 1024 * 1024;
pub(super) const JUST_ANSWERED: Duration = Duration::from_secs(60);

pub(super) struct Picture {
    pub(super) path: PathBuf,
    pub(super) bytes: u64,
    pub(super) answered: Instant,
}

impl Picture {
    pub(super) fn answered_now(path: PathBuf) -> Self {
        let _ = fs::File::open(&path).and_then(|f| f.set_modified(SystemTime::now()));
        Self::found(path)
    }

    pub(super) fn found(path: PathBuf) -> Self {
        let (now, file) = (Instant::now(), path.metadata().ok());
        let age = file.as_ref().and_then(|f| f.modified().ok()?.elapsed().ok()).unwrap_or_default();
        Self { bytes: file.map_or(0, |f| f.len()), path, answered: now.checked_sub(age).unwrap_or(now) }
    }
}

pub(super) fn surplus(oldest_first: &mut VecDeque<Picture>, now: Instant) -> Vec<PathBuf> {
    let mut bytes: u64 = oldest_first.iter().map(|p| p.bytes).sum();
    let mut old = Vec::new();
    while (oldest_first.len() > MAX_PICTURES || bytes > MAX_PICTURE_BYTES)
        && oldest_first.front().is_some_and(|p| now.saturating_duration_since(p.answered) > JUST_ANSWERED)
        && let Some(picture) = oldest_first.pop_front()
    {
        bytes -= picture.bytes;
        old.push(picture.path);
    }
    old
}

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

pub(super) struct Tabs {
    pub(super) browser: Arc<Browser>,
    pub(super) context: Option<String>,
    pub(super) page: Option<Page>,
    pub(super) unreported: VecDeque<String>,
}

impl Drop for Tabs {
    fn drop(&mut self) {
        if let Some(p) = &self.page {
            self.browser.wire.untrack(&p.session);
        }
        let Some(context) = self.context.take() else { return };
        let context = json!({"browserContextId": context});
        let disposing = self.browser.wire.post(None, "Target.disposeBrowserContext", context);
        let _ = disposing.map(|p| p.wait(Duration::from_secs(1)));
    }
}

#[derive(Default)]
pub(super) struct Session {
    pub(super) claimed: bool,
    pub(super) lost: Mutex<Option<&'static str>>,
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
    pub(super) stopping: AtomicBool,
    pub(super) sessions: Mutex<HashMap<String, Arc<Session>>>,
    pub(super) expired: Mutex<HashSet<String>>,
    pub(super) unnamed: Mutex<Vec<Weak<Session>>>,
    pub(super) unnamed_folder: String,
    pub(super) answered: Mutex<VecDeque<Picture>>,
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
            self.browser.wire.undo(&json!({"targetId": p.target}));
        }
    }
}
impl Engine {
    pub(super) fn shot_dir(&self, name: &str, slot: &Session) -> PathBuf {
        self.opt.dir.join("shots").join(format!("{name}-{}", slot.serial))
    }
}
