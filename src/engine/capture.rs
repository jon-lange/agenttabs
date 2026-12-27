use super::state::{CANCELLATION_INTERVAL, Run, cancelled};
use crate::visual::{self, Image};
use crate::{Error, Result};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};
const WIDTH: f64 = 1280.;
const HEIGHT: f64 = 720.;
const KEEP_PREVIOUS_SHOTS: usize = 20;
impl Run<'_> {
    fn unmet(&self, step: &Value, shot: &str, mut e: Error) -> Error {
        if let Some(w) = e.detail.as_object_mut() {
            for k in ["words", "scroll", "rect"] {
                if let Some(v) = w.remove(k)
                    && k == "rect"
                    && shot != "none"
                    && v["width"].as_f64().is_some_and(|w| w > 0.)
                    && let Ok((png, ..)) = self.capture(Some(&v))
                    && let Ok(path) = self.save(&png)
                {
                    w.insert("shot".into(), json!(path));
                }
            }
        }
        let waiting = self.waiting();
        let loading = e.detail["readyState"].as_str().is_some_and(|s| s != "complete")
            || e.detail["busy"] == true
            || waiting.as_array().is_some_and(|w| !w.is_empty());
        e = e.with("loading", json!(loading)).with("expected", step["text"].clone());
        if loading { e.with("waiting_for", waiting) } else { e }
    }

    pub(super) fn group(&self, steps: &[Value], shot: &str) -> Result<Vec<Value>> {
        let count = steps
            .iter()
            .take_while(|s| s["expect"].is_object() && s.get("gone").is_none() && s.get("golden").is_none())
            .count();
        let mut results = Vec::new();
        if count < 2 {
            return Ok(results);
        }
        let steps = json!(&steps[..count]);
        for _ in 0..2 {
            let batch =
                self.ask(|ms| format!("__at.group({steps},{ms})")).map_err(|e| self.unmet(&steps[0], shot, e))?;
            let Some(seen) = batch["seen"].as_array() else { break };
            if !self.images_loading_in(&batch["rect"])?.is_empty() {
                break;
            }
            let requested = self.requested_images()?;
            let (png, origin) = self.capture(Some(&batch["rect"]))?;
            if requested != self.requested_images()? && !self.images_loading_in(&batch["rect"])?.is_empty() {
                break;
            }
            if self.ask(|_| "__at.confirmGroup()".into())?["same"] != true {
                if self.left().is_zero() {
                    break;
                }
                continue;
            }
            let img = Image::decode(&png)?;
            for m in seen {
                if !visual::missing_words(&img, origin, 1., &m["words"]).is_empty() {
                    break;
                }
                let mut result = observation(m, &img, origin);
                if shot != "failure" && seen.len() > 1 {
                    let (x, y, w, h) = frame(&m["rect"]);
                    result["crop"] = json!([x - origin.0, y - origin.1, w, h]);
                }
                results.push(result);
            }
            if shot != "failure" && !results.is_empty() {
                let path = json!(self.save(&png)?);
                for result in &mut results {
                    result["shot"] = path.clone();
                }
            }
            break;
        }
        Ok(results)
    }

    pub(super) fn expect(&self, step: &Value, shot: &str) -> Result<Value> {
        let spec =
            json!({"loc": step["expect"], "text": step["text"], "contains": step["contains"], "gone": step["gone"]});
        let mut unpainted_since: Option<Instant> = None;
        loop {
            let seen = match self.ask(|ms| format!("__at.expect({spec},{ms})")) {
                Ok(v) => v,
                Err(e) => return Err(self.unmet(step, shot, e)),
            };
            if step["gone"] == true && seen["gone"] == true {
                return Ok(json!({"gone": true}));
            }
            if !seen["observed"].is_string() || !seen["words"].is_array() || !seen["rect"].is_object() {
                return Err(Error::new("browser", "invalid observation"));
            }
            if shot == "none" {
                return Ok(json!({"observed": seen["observed"], "checked": "semantic"}));
            }
            if self.waited_for_images_in(&seen["rect"])? {
                continue;
            }
            let requested = self.requested_images()?;
            let (png, origin) = self.capture(Some(&seen["rect"]))?;
            if requested != self.requested_images()? && self.waited_for_images_in(&seen["rect"])? {
                continue;
            }
            if self.ask(|_| format!("__at.confirm({spec})"))?["same"] != true {
                if self.left().is_zero() {
                    return Err(Error::new("unstable", "the text kept changing while it was being photographed"));
                }
                continue;
            }
            let img = Image::decode(&png)?;
            let missing = visual::missing_words(&img, origin, 1., &seen["words"]);
            if !missing.is_empty() {
                let since = *unpainted_since.get_or_insert_with(Instant::now);
                if since.elapsed() < Duration::from_millis(300) && !self.left().is_zero() {
                    self.ask(|_| "new Promise(resolve => requestAnimationFrame(() => resolve({})))".into())?;
                    continue;
                }
                return Err(Error::new(
                    "not_painted",
                    format!(
                        "the DOM says this text is visible, but the screenshot does not show: {}",
                        missing.join(" ")
                    ),
                )
                .with("observed", seen["observed"].clone())
                .with("expected", step["text"].clone())
                .with("loading", json!(false))
                .with("shot", json!(self.save(&png)?)));
            }
            let mut out = observation(&seen, &img, origin);
            if shot != "failure" {
                out["shot"] = json!(self.save(&png)?);
            }
            if let Some(path) = step["golden"].as_str() {
                out["golden"] = self.golden(Path::new(path), step["update_golden"] == true, &img)?;
            }
            return Ok(out);
        }
    }

    fn requested_images(&self) -> Result<HashMap<String, String>> {
        Ok(self.page()?.state.lock().images.clone())
    }

    fn images_loading_in(&self, rect: &Value) -> Result<Vec<Value>> {
        let requested = self.requested_images()?;
        if requested.is_empty() {
            return Ok(Vec::new());
        }
        let requested = json!(requested.values().collect::<Vec<_>>());
        let (x, y, w, h) = frame(rect);
        let seen = self.ask(|_| format!("__at.imagesLoadingIn({requested},{x},{y},{},{})", x + w, y + h))?;
        Ok(seen["urls"].as_array().cloned().unwrap_or_default())
    }

    fn waited_for_images_in(&self, rect: &Value) -> Result<bool> {
        let page = self.page()?;
        let before = self.requested_images()?;
        let loading = self.images_loading_in(rect)?;
        if loading.is_empty() {
            return Ok(false);
        }
        loop {
            let slice = (Instant::now() + CANCELLATION_INTERVAL).min(self.deadline.end);
            if page.state.wait(slice, |t| (t.dead.is_some() || t.images != before).then_some(())).is_some() {
                return Ok(true);
            }
            if self.stopped() {
                return Err(cancelled());
            }
            if self.left().is_zero() {
                return Err(Error::new("image_loading", "an image in this part of the page has not finished loading, so the picture would show an older state")
                    .with("loading", json!(true))
                    .with("waiting_for", json!(loading)));
            }
        }
    }

    fn golden(&self, path: &Path, update: bool, img: &Image) -> Result<Value> {
        if update {
            if let Some(d) = path.parent() {
                crate::private::create_dir_all(d)?;
            }
            crate::private::write(path, img.encode()?)?;
            return Ok(json!("written"));
        }
        let want = Image::decode(
            &fs::read(path).map_err(|e| Error::new("golden_missing", format!("{}: {e}", path.display())))?,
        )?;
        let (info, diff) = visual::compare(&want, img);
        if info["changed"] == 0.0 {
            return Ok(json!("same"));
        }
        let mut e = Error::new("visual_change", format!("the pixels differ from {}", path.display()))
            .with("difference", info)
            .with("golden", json!(path))
            .with("shot", json!(self.save(&img.encode()?)?));
        if let Some(d) = diff {
            e = e.with("diff", json!(self.save(&d.encode()?)?));
        }
        Err(e)
    }

    pub(super) fn capture(&self, rect: Option<&Value>) -> Result<(Vec<u8>, (f64, f64))> {
        let mut p = json!({"format": "png", "optimizeForSpeed": true});
        let mut origin = (0., 0.);
        if let Some(r) = rect {
            let (x, y, w, h) = frame(r);
            let scroll = self.ask(|_| "({x:scrollX,y:scrollY})".into())?;
            p["clip"] = json!({"x": x + scroll["x"].as_f64().unwrap_or(0.), "y": y + scroll["y"].as_f64().unwrap_or(0.), "width": w, "height": h, "scale": 1});
            origin = (x, y);
        }
        let got = self.command("Page.captureScreenshot", p)?;
        let png = got["data"]
            .as_str()
            .and_then(visual::from_base64)
            .ok_or_else(|| Error::new("browser", "no screenshot data"))?;
        Ok((png, origin))
    }

    pub(super) fn trim_previous_shots(&self) -> Result<()> {
        let mut shots = self.slot.shots.lock()?;
        let excess = shots.len().saturating_sub(KEEP_PREVIOUS_SHOTS);
        for old in shots.drain(..excess) {
            let _ = fs::remove_file(old);
        }
        Ok(())
    }

    pub(super) fn save(&self, png: &[u8]) -> Result<PathBuf> {
        let dir = self.engine.shot_dir(self.name, self.slot);
        crate::private::create_dir_all(&dir)?;
        let path = dir.join(format!("{}.png", self.engine.tokens.fetch_add(1, Ordering::Relaxed)));
        crate::private::write(&path, png)?;
        self.slot.shots.lock()?.push_back(path.clone());
        Ok(path)
    }
}

fn frame(rect: &Value) -> (f64, f64, f64, f64) {
    let pad = 8.;
    let n = |k: &str| rect[k].as_f64().unwrap_or(0.);
    let x = (n("x") - pad).floor().clamp(0., WIDTH - 1.);
    let y = (n("y") - pad).floor().clamp(0., HEIGHT - 1.);
    let w = ((n("x") + n("width") + pad).ceil().min(WIDTH) - x).max(1.);
    let h = ((n("y") + n("height") + pad).ceil().min(HEIGHT) - y).max(1.);
    (x, y, w, h)
}

fn observation(seen: &Value, img: &Image, origin: (f64, f64)) -> Value {
    let why = seen["why"].as_str().or_else(|| {
        visual::busy_background(img, origin, &seen["words"])
            .then_some("the background behind the text is not flat, so text cannot be told apart from it")
    });
    let mut out = json!({"observed": seen["observed"], "checked": "visual"});
    if let Some(why) = why {
        out["checked"] = json!("semantic");
        out["why"] = json!(why);
    }
    out
}
