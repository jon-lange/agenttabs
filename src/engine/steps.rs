use super::state::Run;
use super::state::ms;
use crate::Result;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
impl Run<'_> {
    pub(super) fn all(&mut self, req: &Value, reply: &mut Value) -> Result<()> {
        if let Some(url) = req["url"].as_str() {
            let t = Instant::now();
            self.goto(url)?;
            *crate::recover(&self.slot.lost) = None;
            reply["timing"]["open_ms"] = json!(ms(t));
        }
        self.page()?;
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
                    let action = if let Some(loc) = step.get("fill") { json!({"fill":loc}) } else { step.clone() };
                    return Err(e.with("step", json!(i)).with("action", action));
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
        if (req["steps"].as_array().is_some_and(|s| !s.is_empty()) || req.get("build").is_some())
            && let Ok(mut v) = self.view()
        {
            if req["steps"].as_array().is_some_and(|steps| steps.iter().any(|s| s.get("fill").is_some()))
                && let Some(controls) = v["controls"].as_array_mut()
            {
                for control in controls.iter_mut().filter_map(Value::as_object_mut) {
                    control.remove("value");
                }
            }
            reply["view"] = v;
        }
    }
}
