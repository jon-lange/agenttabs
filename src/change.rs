use crate::{Error, Result};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::Path,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

pub fn stamp(path: &Path) -> Result<u64> {
    let meta = path.metadata()?;
    if meta.is_file()
        && let Ok(d) = meta.modified()?.duration_since(UNIX_EPOCH)
        && let Ok(ns) = u64::try_from(d.as_nanos())
    {
        return Ok(ns);
    }
    Err(Error::new("usage", "--changed needs a regular file with a valid modification time"))
}

#[derive(Default)]
pub(crate) struct History {
    requests: VecDeque<Request>,
    pub(crate) reloaded: bool,
    loader: String,
    clock: Option<(Instant, SystemTime)>,
}

#[derive(Default, Clone)]
pub(crate) struct Request {
    pub(crate) id: String,
    pub(crate) url: String,
    start: f64,
    status: u64,
    cached: bool,
    done: bool,
    failed: bool,
}

impl History {
    pub(crate) fn event(&mut self, method: &str, p: &Value, frame: &str) {
        let Some(id) = p["requestId"].as_str() else { return };
        if method == "Network.requestWillBeSent" {
            self.requests.retain(|r| r.id != id);
            if p["frameId"] != frame {
                return;
            }
            if p["type"] == "Document" {
                self.clock = Some((Instant::now(), SystemTime::now()));
                self.requests.clear();
                self.reloaded = true;
                self.loader = p["loaderId"].as_str().unwrap_or_default().into();
                return;
            }
            if !matches!(p["type"].as_str(), Some("Script" | "Stylesheet"))
                || p["loaderId"] != self.loader
                || p["request"]["method"] != "GET"
            {
                return;
            }
            let Some(url) = p["request"]["url"].as_str().and_then(address) else { return };
            if self.requests.len() == 128 {
                self.requests.pop_front();
            }
            self.requests.push_back(Request {
                id: id.into(),
                url: url.into(),
                start: p["wallTime"].as_f64().unwrap_or_default(),
                ..Default::default()
            });
            return;
        }
        let Some(r) = self.requests.iter_mut().rev().find(|r| r.id == id) else { return };
        match method {
            "Network.requestServedFromCache" => r.cached = true,
            "Network.responseReceived" => {
                let response = &p["response"];
                r.status = response["status"].as_u64().unwrap_or_default();
                r.cached |=
                    ["fromServiceWorker", "fromDiskCache", "fromPrefetchCache"].iter().any(|k| response[k] == true);
            }
            "Network.loadingFinished" => r.done = true,
            "Network.loadingFailed" => {
                r.failed = true;
                r.done = true;
            }
            _ => {}
        }
    }

    pub(crate) fn latest(&self, file: &str, ns: u64, page: &str) -> Option<&Request> {
        if self
            .clock
            .is_some_and(|(mono, wall)| wall.elapsed().ok().is_none_or(|d| d.abs_diff(mono.elapsed()).as_millis() > 10))
        {
            return None;
        }
        let origin = origin(page)?;
        self.requests
            .iter()
            .filter(|r| r.start > ns as f64 / 1e9)
            .filter_map(|r| {
                let path = r.url.strip_prefix(origin)?.strip_prefix('/')?;
                let n = path.split('/').rev().zip(file.split('/').rev()).take_while(|(a, b)| a == b).count();
                (n >= 2).then_some((n, r))
            })
            .max_by_key(|(n, _)| *n)
            .map(|(_, r)| r)
    }
}

fn origin(url: &str) -> Option<&str> {
    let (scheme, rest) = url.split_once("://")?;
    let (host, _) = rest.split_once('/')?;
    (matches!(scheme, "http" | "https") && !host.contains('@')).then(|| &url[..scheme.len() + 3 + host.len()])
}
fn address(url: &str) -> Option<&str> {
    let url = url.split(['?', '#']).next()?;
    origin(url)?;
    (url.len() <= 2048 && !url.contains("/@fs/") && !url.split('/').any(|s| matches!(s, "Users" | "home")))
        .then_some(url)
}

impl Request {
    pub(crate) fn ready(&self) -> bool {
        self.done
    }
    pub(crate) fn verify(&self) -> Result<()> {
        if self.failed || self.status != 200 || self.cached {
            let why = if self.cached || self.status == 304 {
                "cache or service worker cannot prove a fresh update"
            } else {
                "request failed"
            };
            return Err(Error::new("change_failed", format!("{}: {why} (HTTP {})", self.url, self.status))
                .with("status", json!(self.status)));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "http://localhost/";

    fn start(history: &mut History, id: &str, url: &str) {
        history.event(
            "Network.requestWillBeSent",
            &json!({
                "requestId":id,"loaderId":"","frameId":"top","type":"Stylesheet","wallTime":2.0,
                "request":{"method":"GET","url":url}
            }),
            "top",
        );
    }

    #[test]
    fn longest_same_origin_suffix_wins_and_history_expires() {
        let mut h = History::default();
        let file = "app/src/site.css";
        start(&mut h, "1", "http://localhost/app/src/site.css?t=7");
        start(&mut h, "2", "http://localhost/src/site.css");
        start(&mut h, "3", "http://localhost.evil/app/src/site.css");
        assert_eq!(h.latest(file, 1, PAGE).unwrap().id, "1");
        assert!(h.latest(file, 2_000_000_000, PAGE).is_none());
        h.clock = Some((Instant::now(), UNIX_EPOCH));
        assert!(h.latest(file, 1, PAGE).is_none());
        h.clock = None;
        for n in 4..140 {
            start(&mut h, &n.to_string(), "http://localhost/assets/style.css");
        }
        assert!(h.latest(file, 1, PAGE).is_none());
    }

    #[test]
    fn cached_and_unfinished_responses_are_not_evidence() {
        for flag in ["fromDiskCache", "fromServiceWorker", "fromPrefetchCache"] {
            let mut h = History::default();
            start(&mut h, "1", "http://localhost/src/site.css");
            h.event("Network.responseReceived", &json!({"requestId":"1","response":{"status":200,flag:true}}), "top");
            assert!(!h.latest("src/site.css", 1, PAGE).unwrap().ready());
            h.event("Network.loadingFinished", &json!({"requestId":"1"}), "top");
            assert!(h.latest("src/site.css", 1, PAGE).unwrap().verify().is_err());
        }
    }
}
