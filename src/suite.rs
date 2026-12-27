use crate::{Error, Result, daemon, visual::Image};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::Mutex,
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

fn picture(path: &Path, step: u64) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{step}.png"));
    name.into()
}

pub fn save(req: &Value, path: &Path) -> Result<()> {
    save_with_evidence(req, &Value::Null, path)
}

pub fn save_with_evidence(req: &Value, reply: &Value, path: &Path) -> Result<()> {
    let mut test = json!({"version": 1, "url": req["url"], "steps": req["steps"]});
    if let Some(v) = req.get("deadline_ms") {
        test["deadline_ms"] = v.clone();
    }
    let mut pictures = Vec::new();
    for (i, step) in reply["steps"].as_array().into_iter().flatten().enumerate() {
        if let Some(shot) = step["shot"].as_str() {
            pictures.push(i);
            let whole = fs::read(shot)?;
            let own = match step.get("crop") {
                Some(area) => Image::decode(&whole)?
                    .crop(area)
                    .ok_or_else(|| Error::new("bad_image", "the picture does not contain this step"))?
                    .encode()?,
                None => whole,
            };
            crate::private::write(&picture(path, i as u64), own)?;
        }
    }
    if !pictures.is_empty() {
        test["pictures"] = json!(pictures);
    }
    crate::private::write(path, serde_json::to_vec_pretty(&test).map_err(|e| Error::new("bad_test", e.to_string()))?)?;
    Ok(())
}

pub fn load(path: &Path) -> Result<Value> {
    let bad = |e: String| Error::new("bad_test", format!("{}: {e}", path.display()));
    let test: Value =
        serde_json::from_slice(&fs::read(path).map_err(|e| bad(e.to_string()))?).map_err(|e| bad(e.to_string()))?;
    if test["version"] != 1 || !test["steps"].is_array() {
        return Err(bad("expected version 1 with steps".into()));
    }
    Ok(test)
}

fn discover(path: PathBuf, files: &mut Vec<PathBuf>) -> Result<()> {
    if !path.is_dir() {
        files.push(path);
        return Ok(());
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() || (kind.is_file() && entry.path().extension().is_some_and(|e| e == "json")) {
            discover(entry.path(), files)?;
        }
    }
    Ok(())
}

fn shuffle(files: &mut [PathBuf], mut seed: u64) {
    files.sort();
    for i in (1..files.len()).rev() {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        files.swap(i, ((seed >> 32) as usize) % (i + 1));
    }
}

struct Suite<'a> {
    dir: &'a Path,
    url: Option<&'a str>,
    build: Option<&'a str>,
    artifacts: PathBuf,
}

pub fn run(dir: &Path, args: &[String]) -> Result<bool> {
    let mut suite = Suite { dir, url: None, build: None, artifacts: dir.join("results") };
    let mut seed = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() as u64;
    let mut jobs = usize::MAX;
    let mut junit = None;
    let mut files = vec![];
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or_else(|| Error::new("usage", format!("missing value for {arg}")));
        match arg.as_str() {
            "--url" => suite.url = Some(value()?),
            "--build" => suite.build = Some(value()?),
            "--jobs" => {
                jobs = value()?
                    .parse()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| Error::new("usage", "--jobs needs a positive integer"))?
            }
            "--seed" => seed = value()?.parse().map_err(|_| Error::new("usage", "--seed needs an unsigned integer"))?,
            "--junit" => junit = Some(Path::new(value()?)),
            a if a.starts_with("--") => return Err(Error::new("usage", format!("unknown option {a}"))),
            _ => discover(arg.into(), &mut files)?,
        }
    }
    if files.is_empty() {
        return Err(Error::new("usage", "test needs at least one test file"));
    }
    if let Some(parent) = junit.and_then(Path::parent) {
        fs::create_dir_all(parent)?;
        suite.artifacts = parent.join("agenttabs-results");
    }
    eprintln!("agenttabs test --seed {seed}");
    shuffle(&mut files, seed);
    let status = daemon::connect(dir).and_then(|c| daemon::ask(&c, &json!({"op":"status"})));
    let limit = status.as_ref().ok().and_then(|s| s["limit"].as_u64()).unwrap_or(1) as usize;
    let mut rows = vec![Value::Null; files.len()];
    let pending = Mutex::new(files.iter().enumerate().zip(&mut rows));
    thread::scope(|scope| {
        for _ in 0..jobs.min(limit).min(files.len()) {
            scope.spawn(|| {
                loop {
                    let Some(((i, path), row)) = crate::recover(&pending).next() else { break };
                    *row = match &status {
                        Ok(_) => suite.replay(i, path).unwrap_or_else(|e| problem("could-not-run", &e)),
                        Err(e) => problem("could-not-run", e),
                    };
                    row["test"] = json!(path.to_string_lossy());
                }
            });
        }
    });
    for row in &rows {
        println!("{row}");
    }
    if let Some(path) = junit {
        crate::private::write(path, report(&rows))?;
    }
    Ok(rows.iter().all(|r| r["ok"] == true))
}

fn problem(outcome: &str, e: &Error) -> Value {
    json!({"ok":false,"outcome":outcome,"error":{"kind":e.kind,"message":e.message}})
}

impl Suite<'_> {
    fn replay(&self, i: usize, path: &Path) -> Result<Value> {
        let mut req = load(path)?;
        let fields = req.as_object_mut().ok_or_else(|| Error::new("bad_test", "expected a test object"))?;
        fields.remove("version");
        let pictures = fields.remove("pictures").unwrap_or_default();
        if fields.contains_key("op") || fields.contains_key("build") {
            return Err(Error::new("bad_test", "invalid saved test"));
        }
        fields.entry("shot").or_insert_with(|| json!("failure"));
        req["session"] = json!(format!("test-{}-{i}", std::process::id()));
        req["ephemeral"] = json!(true);
        if let Some(url) = self.url {
            req["url"] = json!(url);
        }
        if let Some(build) = self.build {
            req["build"] = json!(build);
        }
        let conn = UnixStream::connect(self.dir.join("run.sock"))?;
        let acts = req["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|s| ["click", "fill", "press"].iter().any(|k| s.get(k).is_some()));
        let reply = match daemon::ask(&conn, &req) {
            Ok(reply) => reply,
            Err(e) => return Ok(problem(if acts { "unverified" } else { "could-not-run" }, &e)),
        };
        if reply["ok"] == true {
            let checked =
                |kind| reply["steps"].as_array().into_iter().flatten().filter(|s| s["checked"] == kind).count();
            if checked("visual") > 0 {
                let checks = json!({"visual":checked("visual"),"semantic":checked("semantic")});
                return Ok(json!({"ok":true,"outcome":"passed","checks":checks}));
            }
            return Ok(problem("unverified", &Error::new("no_visual_check", "no visual check confirmed on screen")));
        }
        let err = &reply["error"];
        let kind = err["kind"].as_str().unwrap_or("daemon");
        let outcome = match kind {
            "stale_build" | "image_loading" | "uncertain" | "click_incomplete" | "unstable" => "unverified",
            "clipped" | "covered" | "not_painted" | "visual_change" | "not_found" | "hidden" | "still_present"
            | "text_mismatch" | "ambiguous" | "disabled" | "occluded" | "not_visible" | "not_editable"
            | "intercepted" | "moving" => "failed",
            "browser_crashed" | "page_crashed" | "browser" | "deadline" | "cancelled"
                if acts && reply.get("steps").is_some() =>
            {
                "unverified"
            }
            _ => "could-not-run",
        };
        let mut row = json!({"ok":false,"outcome":outcome,"error":err});
        if let Some(detail) = row["error"].as_object_mut() {
            detail.remove("action");
            detail.remove("shot");
            detail.remove("diff");
            for key in ["problems", "evidence_error"] {
                if let Some(value) = reply.get(key) {
                    detail.insert(key.into(), value.clone());
                }
            }
        }
        let saved_step = err["step"].as_u64().filter(|i| pictures.as_array().is_some_and(|p| p.contains(&json!(i))));
        if let Some(shot) = err["shot"].as_str().or(reply["shot"].as_str())
            && let Err(e) = self.evidence(path, saved_step, shot, &mut row["error"])
        {
            row["error"]["evidence_error"] = json!(e.message);
        }
        Ok(row)
    }

    fn evidence(&self, path: &Path, step: Option<u64>, shot: &str, error: &mut Value) -> Result<()> {
        let dir = crate::private::tempdir(&self.artifacts, "failure-")?.keep();
        let actual = dir.join("actual.png");
        crate::private::write(&actual, fs::read(shot)?)?;
        error["shot"] = json!(actual);
        let Some(step) = step else { return Ok(()) };
        let saved = picture(path, step);
        if saved.is_file() {
            let before = dir.join("saved.png");
            crate::private::write(&before, fs::read(saved)?)?;
            error["saved"] = json!(before);
            let diff = dir.join("diff.png");
            difference(&Image::decode(&fs::read(before)?)?, &Image::decode(&fs::read(actual)?)?, &diff)?;
            error["diff"] = json!(diff);
        }
        Ok(())
    }
}

fn difference(before: &Image, after: &Image, path: &Path) -> Result<()> {
    let width = before.width.max(after.width);
    let height = before.height.max(after.height);
    if width.saturating_mul(height) > 16_777_216 {
        return Err(Error::new("bad_image", "difference image too large"));
    }
    let mut rgb = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let pixel = |img: &Image| {
                let i = (y * img.width + x) * 3;
                (x < img.width && y < img.height).then(|| [img.rgb[i], img.rgb[i + 1], img.rgb[i + 2]])
            };
            rgb.extend(if pixel(before) == pixel(after) { [255; 3] } else { [230, 0, 0] });
        }
    }
    crate::private::write(path, Image { width, height, rgb }.encode()?)?;
    Ok(())
}

fn escape(s: &str) -> String {
    s.replace(|c: char| c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}'), " ")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn report(rows: &[Value]) -> String {
    let failures = rows.iter().filter(|r| r["outcome"] == "failed").count();
    let errors = rows.iter().filter(|r| r["ok"] != true).count() - failures;
    let mut xml = format!(
        "<testsuite name=\"agenttabs\" tests=\"{}\" failures=\"{failures}\" errors=\"{errors}\">\n",
        rows.len()
    );
    for row in rows {
        xml.push_str(&format!("<testcase name=\"{}\">", escape(row["test"].as_str().unwrap_or_default())));
        if row["ok"] != true {
            let outcome = row["outcome"].as_str().unwrap_or_default();
            let tag = if outcome == "failed" { "failure" } else { "error" };
            let reason = escape(row["error"]["message"].as_str().unwrap_or_default());
            let detail = escape(&row["error"].to_string());
            xml.push_str(&format!("<{tag} type=\"{outcome}\" message=\"{reason}\">{detail}</{tag}>"));
        }
        xml.push_str("</testcase>\n");
    }
    xml + "</testsuite>\n"
}
