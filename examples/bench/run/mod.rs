mod laptop;
mod load;
mod race;
mod soak;
use crate::common::*;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use std::os::unix::net::UnixStream;

struct Client {
    server: Preview,
    socket: UnixStream,
}
impl Client {
    fn new(dir: &Path, root: impl Into<PathBuf>) -> Self {
        Self { server: Preview::new(root, Duration::ZERO), socket: UnixStream::connect(dir.join("run.sock")).unwrap() }
    }
    fn rpc(&mut self, mut req: Value) -> Value {
        req["id"] = json!(1);
        agenttabs::daemon::ask(&self.socket, &req).unwrap()
    }
    fn save_request(&self, session: &str, name: &str, mut req: Value) -> Value {
        req["session"] = json!(session);
        req["url"] = json!(self.server.url);
        req["steps"] = json!([
            {"fill":{"label":"Name"},"value":name},{"click":{"role":"button","name":"Save"}},
            {"expect":{"css":"#toast"},"text":format!("Saved {name}")}]);
        req
    }
    fn save(&mut self, session: &str, name: &str, req: Value) -> Value {
        self.rpc(self.save_request(session, name, req))
    }
}
fn visual(r: &Value) -> bool {
    r["ok"] == true && r["steps"][2]["checked"] == "visual"
}
fn parallel<T: Send, R: Send>(items: &mut [T], f: impl Fn(&mut T) -> R + Sync) -> Vec<R> {
    thread::scope(|s| {
        let jobs: Vec<_> = items.iter_mut().map(|x| s.spawn(|| f(x))).collect();
        jobs.into_iter().map(|h| h.join().unwrap()).collect()
    })
}
fn num(v: &Value) -> f64 {
    v.as_f64().unwrap()
}
fn count(v: &Value) -> usize {
    v.as_u64().filter(|n| *n > 0).expect("positive count required") as usize
}
fn median(values: impl Iterator<Item = f64>) -> f64 {
    let mut v: Vec<_> = values.collect();
    v.sort_by(f64::total_cmp);
    (v[v.len() / 2] + v[(v.len() - 1) / 2]) / 2.
}
fn round(x: f64, scale: f64) -> f64 {
    (x * scale).round_ties_even() / scale
}
fn browser() -> PathBuf {
    let default = || {
        PathBuf::from(env::var_os("HOME").unwrap())
            .join("Library/Caches/ms-playwright/chromium_headless_shell-1255")
            .join("chrome-headless-shell-mac-arm64/chrome-headless-shell")
    };
    env::var_os("AGENTTABS_BROWSER").map(PathBuf::from).unwrap_or_else(default).canonicalize().unwrap()
}
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        loop {
            let r = (self.0.next_u32() >> (n as u32).leading_zeros()) as usize;
            if r < n {
                return r;
            }
        }
    }
    fn order<T: Copy>(&mut self, mut modes: Vec<T>) -> Vec<T> {
        (0..modes.len()).map(|_| modes.swap_remove(self.below(modes.len()))).collect()
    }
}
fn args(defaults: Value) -> Value {
    let options = crate::common::args(2, defaults);
    let built = binary_built_beside_this_example();
    if options["binary"].as_str().unwrap_or(&built) == built && !Path::new(&built).is_file() {
        build_cli()
    }
    options
}
fn driver(dir: &Path, mut spec: Value) -> Command {
    spec["browser"] = json!(browser());
    spec["dir"] = json!(dir);
    let path = dir.join("run.json");
    fs::write(&path, spec.to_string()).unwrap();
    let mut cmd = Command::new("node");
    for (k, _) in env::vars_os().filter(|(k, _)| k.as_encoded_bytes().starts_with(b"AGENT_BROWSER_")) {
        cmd.env_remove(k);
    }
    cmd.arg("bench/race.cjs")
        .arg(path)
        .env("AGENTTABS_DIR", dir)
        .env("AGENTTABS_BROWSER", browser())
        .env("AGENT_BROWSER_SOCKET_DIR", dir)
        .stdout(Stdio::piped());
    cmd
}
pub fn main() {
    match env::args().nth(1).as_deref() {
        Some("race") => race::run(),
        Some("laptop") => laptop::run(),
        Some("typist") => laptop::typist(),
        Some("thinking") => load::thinking(),
        Some("soak") => soak::run(),
        Some("burst") => load::burst(),
        _ => panic!("expected race, burst, thinking, soak or laptop"),
    }
}
