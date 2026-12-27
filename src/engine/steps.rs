use super::state::Run;
use super::state::ms;
use crate::Result;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
impl Run<'_> {
    fn change(&self, spec: &Value, reply: &mut Value, previous: Option<&str>) -> Result<String> {
        use super::state::{CANCELLATION_INTERVAL, cancelled};
        use crate::{Error, change::stamp};
        let path = std::path::Path::new(spec["path"].as_str().unwrap_or(""));
        let ns = spec["mtime_ns"].as_u64().unwrap_or_default();
        let file = spec["file"]
            .as_str()
            .filter(|f| path.ends_with(f) && !std::path::Path::new(f).is_absolute())
            .ok_or_else(|| Error::new("bad_request", "invalid changed file"))?;
        let state = &self.page()?.state;
        loop {
            if self.stopped() {
                return Err(cancelled());
            }
            if !path.is_absolute() || stamp(path).ok() != Some(ns) {
                return Err(Error::new("changed_again", format!("{file} changed again or disappeared")));
            }
            let end = (Instant::now() + CANCELLATION_INTERVAL).min(self.deadline.end);
            let event = state.wait(end, |t| {
                if t.history.reloaded {
                    return Some(None);
                }
                let latest = t.history.latest(file, ns, &t.url);
                (previous.is_some() || latest.is_some_and(|r| r.ready())).then(|| latest.cloned())
            });
            if state.lock().history.reloaded {
                reply["reloaded"] = json!(true);
                return Err(Error::new("reloaded", "page reloaded and may have lost state; open it again"));
            }
            if let Some(r) = event {
                let r = r
                    .filter(|r| previous.is_none_or(|id| id == r.id))
                    .ok_or_else(|| Error::new("update_raced", "another update interrupted verification"))?;
                reply["changed"] = json!({"file":file,"url":r.url});
                r.verify()?;
                return Ok(r.id);
            }
            if self.left().is_zero() {
                return Err(Error::new(
                    "change_unseen",
                    format!(
                        "no completed script or style request for {file} after the edit; bundled files and bare names cannot be verified"
                    ),
                ));
            }
        }
    }

    pub(super) fn all(&mut self, req: &Value, reply: &mut Value) -> Result<()> {
        if let Some(url) = req["url"].as_str() {
            let t = Instant::now();
            self.goto(url)?;
            *crate::recover(&self.slot.lost) = None;
            reply["timing"]["open_ms"] = json!(ms(t));
        }
        self.page()?;
        let Some(spec) = req.get("changed") else { return self.perform(req, reply) };
        let id = self.change(spec, reply, None)?;
        let frames = "new Promise(done => requestAnimationFrame(() =>
            requestAnimationFrame(() => requestAnimationFrame(() => done({})))))";
        self.ask(|_| frames.into())?;
        self.change(spec, reply, Some(&id))?;
        if self.left().is_zero() {
            return Err(crate::Error::new("deadline", "the page did not draw two frames in time"));
        }
        let result = self.perform(req, reply);
        self.change(spec, reply, Some(&id))?;
        result
    }

    fn perform(&mut self, req: &Value, reply: &mut Value) -> Result<()> {
        if let Some(want) = req["build"].as_str() {
            let v = self.ask(|ms| format!("__at.awaitBuild({},{ms})", json!(want)))?;
            reply["build"] = json!(super::state::field(&v, "build")?);
        }
        let mut steps = Vec::new();
        let input = req["steps"].as_array().map_or(&[][..], Vec::as_slice);
        let shot = req["shot"].as_str().unwrap_or("region");
        while let Some(step) = input.get(steps.len()) {
            let i = steps.len();
            let t = Instant::now();
            let done = if shot != "none" && i + 1 < input.len() {
                match self.group(&input[i..], shot) {
                    Ok(mut group) if !group.is_empty() => {
                        let share = ms(t) / group.len() as f64;
                        for v in &mut group {
                            v["ms"] = json!(share);
                        }
                        steps.extend(group);
                        continue;
                    }
                    Ok(_) => self.step(step, shot),
                    Err(e) => Err(e),
                }
            } else {
                self.step(step, shot)
            };
            match done {
                Ok(mut v) => {
                    v["ms"] = json!(ms(t));
                    steps.push(v);
                }
                Err(e) => {
                    reply["steps"] = json!(steps);
                    return Err(e.with("step", json!(i)).with("action", step.clone()));
                }
            }
        }
        if !steps.is_empty() {
            reply["steps"] = json!(steps);
        }
        if req["view"] == true {
            reply["view"] = self.view()?;
        }
        if req["shot"] == "view" {
            reply["shot"] = json!(self.save(&self.capture(None)?.0)?);
        }
        Ok(())
    }

    fn view(&self) -> Result<Value> {
        let mut v = self.ask(|_| "__at.view(1500,60)".into())?;
        let waiting = self.waiting();
        if v["readyState"] != "complete" || waiting.as_array().is_some_and(|w| !w.is_empty()) {
            v["loading"] = json!(true);
            v["waiting_for"] = waiting;
        }
        Ok(v)
    }

    pub(super) fn explain(&mut self, req: &Value, reply: &mut Value) {
        if self.stopped() || self.page().is_ok_and(|p| p.state.lock().dead.is_some()) {
            return;
        }
        self.deadline.end = Instant::now() + Duration::from_millis(1500);
        if (req["steps"].as_array().is_some_and(|s| !s.is_empty())
            || req.get("build").is_some()
            || req.get("changed").is_some())
            && let Ok(v) = self.view()
        {
            reply["view"] = v;
        }
    }
}
