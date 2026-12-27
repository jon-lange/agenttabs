use libproc::{
    libproc::{file_info::ListFDs, proc_pid::listpidinfo},
    processes::{ProcFilter, pids_by_type},
};
use std::net::Shutdown;

use super::*;

const STORAGE: &str = r#"
const inspect = document.body.appendChild(document.createElement('button'));
inspect.id = 'inspect';
inspect.textContent = 'Check storage';
const cookies = document.body.appendChild(document.createElement('output'));
cookies.id = 'cookies';
const stored = document.body.appendChild(document.createElement('output'));
stored.id = 'stored';
$('#add').addEventListener('submit', () => {
  const value = $('#name').value;
  document.cookie = value + '=' + value + '; Path=/';
  localStorage.setItem(value, value);
});
inspect.onclick = () => {
  cookies.value = document.cookie;
  stored.value = Object.values(localStorage).join(',');
};
"#;

fn isolated(reply: &Value, name: &str) -> Result<(), String> {
    if reply["steps"][1]["read"] != format!("{name}={name}") {
        return Err("cookie missing or shared".into());
    }
    if reply["steps"][2]["read"] != name {
        return Err("localStorage missing or shared".into());
    }
    Ok(())
}

fn preview(root: &Path) {
    copy_app(root);
    write!(fs::OpenOptions::new().append(true).open(root.join("app.js")).unwrap(), "{STORAGE}").unwrap();
}

fn expected(reply: &Value, error: &str, own: &str) -> bool {
    let clean = reply.to_string().split("soak").skip(1).all(|part| {
        let digits = part.bytes().take_while(u8::is_ascii_digit).count();
        digits == 0 || !part[digits..].starts_with('x') || part.starts_with(&own[4..])
    });
    clean
        && if error.is_empty() {
            reply["ok"] == true && reply.get("error").is_none()
        } else {
            reply["ok"] == false && reply["error"]["kind"] == error
        }
}

fn within(row: &Value, limits: &Value) -> bool {
    limits.as_object().unwrap().iter().all(|(key, limit)| row[key].as_f64().is_some_and(|value| value <= num(limit)))
}

fn wait(mut ready: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while !ready() {
        if start.elapsed() > ms(5000) {
            return false;
        }
        thread::park_timeout(ms(20));
    }
    true
}

fn status(socket: &UnixStream) -> Value {
    agenttabs::daemon::ask(socket, &json!({"op":"status"})).unwrap_or_default()
}

fn role(command: &str) -> &'static str {
    if command.contains("--type=renderer") {
        "renderers"
    } else if command.contains("--type=gpu-process") {
        "gpu"
    } else if command.contains("--utility-sub-type=network.mojom.NetworkService") {
        "network"
    } else {
        "utilities"
    }
}

fn footprint(daemon: u32, browser: Option<u64>, mut visit: impl FnMut(i32)) -> (meter::Sample, Value) {
    let mut processes = std::collections::HashMap::new();
    let sample = meter::visit_tree(&[daemon], &mut Default::default(), |pid, bytes| {
        processes.insert(pid, bytes as f64 / 1048576.);
        visit(pid);
    });
    let mut parts = json!({"daemon":0.,"browser":0.,"renderers":0.,"gpu":0.,"network":0.,"utilities":0.});
    let ids = processes.keys().map(i32::to_string).collect::<Vec<_>>().join(",");
    if ids.is_empty() {
        return (sample, Value::Null);
    }
    for line in output("ps", &["-ww", "-p", &ids, "-o", "pid=,command="]).lines() {
        let Some(pid) = line.split_whitespace().next().and_then(|s| s.parse::<i32>().ok()) else { continue };
        let Some(mib) = processes.remove(&pid) else { continue };
        let key = if pid as u32 == daemon {
            "daemon"
        } else if Some(pid as u64) == browser {
            "browser"
        } else {
            role(line)
        };
        parts[key] = json!(num(&parts[key]) + mib);
    }
    (sample, if processes.is_empty() { parts } else { Value::Null })
}

fn crash(browser: u64) -> bool {
    let renderers = || {
        output("ps", &["-Ao", "pid=,ppid=,command="])
            .lines()
            .filter(|line| line.contains("--type=renderer"))
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                let pid = fields.next()?.parse::<u32>().ok()?;
                (fields.next()?.parse::<u64>().ok()? == browser).then_some(pid)
            })
            .collect::<Vec<_>>()
    };
    if !wait(|| renderers().len() == 1) {
        return false;
    }
    let [pid] = renderers()[..] else { return false };
    Command::new("kill").args(["-9", &pid.to_string()]).status().is_ok_and(|s| s.success())
        && wait(|| !renderers().contains(&pid))
}

struct Job {
    client: Client,
    session: String,
    name: String,
    case: &'static str,
    latency: f64,
    result: Result<(), String>,
}

impl Job {
    fn check(&self, r: &Value, error: &str) -> Result<(), String> {
        if r["session"] == self.session && expected(r, error, &self.name) {
            return Ok(());
        }
        Err(format!("wanted {error:?}, got ok={} kind={}; check session and isolation", r["ok"], r["error"]["kind"]))
    }

    fn save(&mut self) -> Result<(), String> {
        let start = Instant::now();
        let req = self.client.save_request(
            &self.session,
            &self.name,
            json!({"view":true,"ephemeral":true,"deadline_ms":30000}),
        );
        let r = self.request(req, if self.case == "clipped" { "clipped" } else { "" })?;
        self.latency = start.elapsed().as_secs_f64() * 1000.;
        let bug = self.case == "clipped";
        let proof = if bug { &r["error"] } else { &r["steps"][2] };
        let ink = proof["shot"].as_str().and_then(|p| ink_rows(p).ok()).ok_or("missing PNG")?;
        if r["url"] != self.client.server.url
            || proof["observed"] != format!("Saved {}", self.name)
            || self.client.server.people() != [self.name.as_str()]
            || if bug { proof["step"] != 2 || ink > 6 } else { !visual(&r) || ink < 9 }
        {
            return Err(format!("save evidence mismatch, ink rows {ink}"));
        }
        Ok(())
    }

    fn request(&self, mut request: Value, error: &str) -> Result<Value, String> {
        request["session"] = json!(self.session);
        let r = agenttabs::daemon::ask(&self.client.socket, &request).map_err(|e| e.kind)?;
        self.check(&r, error)?;
        Ok(r)
    }

    fn storage(&self) -> Result<(), String> {
        let req = json!({"session":self.session,"steps":[
            {"click":{"css":"#inspect"}},{"read":{"css":"#cookies"}},{"read":{"css":"#stored"}}]});
        let reply = agenttabs::daemon::ask(&self.client.socket, &req).map_err(|e| e.kind)?;
        if reply["ok"] == true {
            isolated(&reply, &self.name)?;
        }
        self.check(&reply, "")
    }

    fn disconnect(&self, watch: &UnixStream) -> Result<(), String> {
        let req = json!({"session":self.session,"steps":[{"expect":{"css":"#never"}}]});
        writeln!(&self.client.socket, "{req}").map_err(|e| e.to_string())?;
        let observed = |busy| {
            status(watch)["sessions"].as_array().is_some_and(|sessions| {
                if busy {
                    sessions.iter().any(|s| s["session"] == self.session && s["busy"] == true)
                } else {
                    sessions.iter().all(|s| s["session"] != self.session)
                }
            })
        };
        if !wait(|| observed(true)) || self.client.socket.shutdown(Shutdown::Both).is_err() || !wait(|| observed(false))
        {
            return Err("disconnect did not cancel and release session".into());
        }
        Ok(())
    }

    fn exercise(&self, watch: &UnixStream, root: &Path, browser: u64) -> Result<(), String> {
        let url = &self.client.server.url;
        let verify = json!({"expect":{"css":"#people li"},"text":self.name});
        match self.case {
            "stale" => {
                let old = build_id(root);
                fs::write(root.join("app.css"), BUG).map_err(|e| e.to_string())?;
                let new = build_id(root);
                let r = self.request(json!({"build":new,"deadline_ms":750,"steps":[verify]}), "stale_build")?;
                if new == old || r["error"]["observed"] != old {
                    return Err("wrong stale build".into());
                }
            }
            "crash" => {
                if !crash(browser) {
                    return Err("could not isolate renderer".into());
                }
                self.request(json!({"view":true}), "page_crashed")?;
                let r = self.request(json!({"url":url,"steps":[verify]}), "")?;
                if r["steps"][0]["checked"] != "visual" {
                    return Err("no visual recovery".into());
                }
            }
            "disconnect" => return self.disconnect(watch),
            _ => {}
        }
        Ok(())
    }

    fn close(&mut self) {
        let closed = agenttabs::daemon::ask(&self.client.socket, &json!({"op":"close","session":self.session}));
        if self.result.is_ok()
            && (!closed.is_ok_and(|r| r["ok"] == true) || self.client.server.people() != [self.name.as_str()])
        {
            self.result = Err("close or POST mismatch".into());
        }
    }
}

fn files(dir: &Path) -> usize {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return 0,
        Err(e) => panic!("{e}"),
    };
    entries
        .map(|e| {
            let e = e.unwrap();
            if e.path().is_dir() { files(&e.path()) } else { 1 }
        })
        .sum()
}

struct Batch {
    mib: f64,
    times: Vec<f64>,
}

fn window(batches: &[Batch]) -> Value {
    let mut times: Vec<_> = batches.iter().flat_map(|b| b.times.iter().copied()).collect();
    times.sort_by(f64::total_cmp);
    json!({"mib":batches.iter().map(|b| b.mib).sum::<f64>()/batches.len() as f64,
        "p95_ms":times[(times.len()*95).div_ceil(100)-1],"samples":times.len()})
}

fn drift(batches: &[Batch], limits: &Value) -> Value {
    let n = batches.len().div_ceil(10);
    let first = window(&batches[..n]);
    let last = window(&batches[batches.len() - n..]);
    let delta = json!({"growth_mib":num(&last["mib"])-num(&first["mib"]),
        "p95_ratio":num(&last["p95_ms"])/num(&first["p95_ms"])});
    let caps = json!({"growth_mib":limits["growth_mib"],"p95_ratio":limits["p95_ratio"]});
    json!({"first":first,"last":last,"delta":delta,"within":within(&delta,&caps)})
}

struct Live {
    client: Client,
    session: String,
    draft: String,
}

impl Live {
    fn open(dir: &Path, n: usize) -> Self {
        let mut live = Self { client: Client::new(dir, APP), session: format!("live{n}"), draft: format!("draft {n}") };
        let r = live.client.rpc(json!({"session":live.session,"url":live.client.server.url,"shot":"none",
            "steps":[{"fill":{"label":"Name"},"value":live.draft}]}));
        assert_eq!(r["ok"], true, "{r}");
        live
    }

    fn keeps_its_draft(&mut self) -> bool {
        let r = self.client.rpc(json!({"session":self.session,"steps":[{"read":{"label":"Name"}}]}));
        r["ok"] == true && r["steps"][0]["read"] == json!(self.draft) && r.get("recovered_from").is_none()
    }
}

fn passing(status: &Value) -> usize {
    let sessions = status["sessions"].as_array().unwrap();
    sessions.iter().filter(|s| !s["session"].as_str().unwrap().starts_with("live")).count()
}

struct Run {
    live: Vec<Live>,
    daemon: Daemon,
    watch: UnixStream,
    browser: Option<u64>,
    caps: Value,
    batches: Vec<Batch>,
    done: usize,
    unexpected: usize,
}

impl Run {
    fn floor(&self, phase: &str) -> bool {
        let mut previous = None;
        let mut stable = 0;
        let mut floor = Value::Null;
        let settled = wait(|| {
            thread::park_timeout(ms(250));
            let state = status(&self.watch);
            let (sample, parts) = footprint(self.daemon.child.id(), self.browser, |_| {});
            if passing(&state) != 0
                || state["active"] != 0
                || state["browser_pid"].as_u64() != self.browser
                || self.live.is_empty() && parts["renderers"] != 0.
                || parts["daemon"] == 0.
                || if self.browser.is_some() { parts["browser"] == 0. } else { sample.procs != 1 }
            {
                previous = None;
                stable = 0;
                return false;
            }
            if previous.is_some_and(|m: f64| (m - sample.mib).abs() <= 0.5) {
                stable += 1;
            } else {
                stable = 0;
            }
            previous = Some(sample.mib);
            floor = json!({"mib":sample.mib,"by_type_mib":parts,"browser_pid":self.browser});
            stable >= 3
        });
        println!("{}", json!({"idle":phase,"done":self.done,"settled":settled,"floor":floor}));
        settled
    }

    fn batch(&mut self, n: usize, case: &'static str, chosen: usize) -> bool {
        let dir = self.daemon.dir.path();
        let root = tempfile::tempdir_in(dir).unwrap();
        let app = root.path().join("app");
        let normal = root.path().join("normal");
        preview(&normal);
        preview(&app);
        if case == "clipped" {
            write!(fs::OpenOptions::new().append(true).open(app.join("app.css")).unwrap(), "{BUG}").unwrap();
        }
        let mut jobs: Vec<_> = (0..n)
            .map(|i| {
                let client = Client::new(dir, if i == chosen { &app } else { &normal });
                client.server.freeze();
                client.socket.set_read_timeout(Some(ms(35000))).unwrap();
                Job {
                    client,
                    session: format!("client{i}"),
                    name: format!("soak{}x", self.done + i),
                    case: if i == chosen { case } else { "save" },
                    latency: 0.,
                    result: Ok(()),
                }
            })
            .collect();
        parallel(&mut jobs, |j| j.result = j.save());
        parallel(&mut jobs, |j| {
            if j.result.is_ok() {
                j.result = j.storage();
            }
        });
        let status_before = status(&self.watch);
        let browser = status_before["browser_pid"].as_u64();
        if self.browser.is_none() {
            self.browser = browser;
        }
        let mut fds = 0;
        let mut complete = true;
        let mut saw_browser = false;
        let (sample, parts) = footprint(self.daemon.child.id(), browser, |pid| {
            saw_browser |= browser == Some(pid as u64);
            match listpidinfo::<ListFDs>(pid, 4096) {
                Ok(list) => fds += list.len(),
                Err(_) => complete = false,
            }
        });
        let usage = json!({"fds":fds,"processes":sample.procs,"shots":files(&dir.join("shots"))});
        let budget = within(&usage, &self.caps);
        let measured = complete
            && !parts.is_null()
            && sample.mib > 0.
            && saw_browser
            && status_before["pid"] == self.daemon.child.id()
            && browser == self.browser
            && passing(&status_before) == n;
        jobs.swap(0, chosen);
        parallel(&mut jobs[1..], Job::close);
        let job = &mut jobs[0];
        if job.result.is_ok() {
            job.result = match browser {
                Some(pid) if measured => job.exercise(&self.watch, &app, pid),
                _ => Err("lost browser, session or resource sample".into()),
            };
        }
        if case != "disconnect" || job.result.is_err() {
            job.close();
        }
        let empty = wait(|| files(&dir.join("shots")) == 0);
        let after = status(&self.watch);
        let retired = after.get("browser_pid") == Some(&Value::Null);
        let clean = empty
            && passing(&after) == 0
            && if retired {
                let pid = self.daemon.child.id();
                wait(|| pids_by_type(ProcFilter::ByProgramGroup { pgrpid: pid }).is_ok_and(|p| p == [pid]))
            } else {
                after["browser_pid"].as_u64() == browser
            };
        if retired && clean {
            self.browser = None;
        }
        let outcomes: Vec<_> = jobs.iter().map(|j| {
            json!({"value":j.name,"case":j.case,"expected":j.result.is_ok(),"error":j.result.as_ref().err(),"ms":j.latency})
        }).collect();
        self.done += n;
        self.unexpected += jobs.iter().filter(|j| j.result.is_err()).count();
        let turn = self.done / n % self.live.len().max(1);
        let kept = self.live.get_mut(turn).is_none_or(Live::keeps_its_draft);
        let ok = budget && measured && clean && kept && self.unexpected == 0;
        println!(
            "{}",
            json!({"done":self.done,"unexpected":self.unexpected,"outcomes":outcomes,"retired":retired,
            "browser_pid":browser,"mib":sample.mib,"by_type_mib":parts,"usage":usage,"within":budget,"measured":measured,"clean":clean,"live_kept":kept,"ok":ok})
        );
        if ok {
            self.batches.push(Batch { mib: sample.mib, times: jobs.iter().map(|j| j.latency).collect() });
        }
        ok
    }

    fn finish(&mut self) -> bool {
        let pid = self.daemon.child.id();
        for mut live in self.live.drain(..) {
            live.client.rpc(json!({"op":"close","session":live.session}));
        }
        let sessions = status(&self.watch)["sessions"].clone();
        let stopped = self.daemon.stop();
        let dir = self.daemon.dir.path();
        let profiles = fs::read_dir(dir.join("profiles")).map(|v| v.count()).ok();
        let shots = files(&dir.join("shots"));
        let group = || pids_by_type(ProcFilter::ByProgramGroup { pgrpid: pid });
        let gone = wait(|| group().is_ok_and(|p| p.is_empty()));
        let ok = stopped && gone && sessions == json!([]) && profiles == Some(0) && shots == 0;
        println!(
            "{}",
            json!({"stopped":stopped,"sessions":sessions,"profiles":profiles,"shots":shots,
            "remaining_pids":group().ok(),"clean":ok})
        );
        ok
    }
}

pub fn run() {
    let a =
        args(json!({"clients":10,"live":0,"count":0,"seconds":0,"seed":1,"binary":binary_built_beside_this_example()}));
    let clients = count(&a["clients"]);
    let seconds = num(&a["seconds"]);
    let total = a["count"].as_u64().unwrap() as usize;
    assert!((seconds > 0.) != (total > 0), "choose --count or --seconds");
    let limits: Value = serde_json::from_str(include_str!("../../../bench/soak.json")).unwrap();
    let mut rng = Rng::new(a["seed"].as_u64().unwrap());
    let daemon = Daemon::start(a["binary"].as_str().unwrap(), None);
    let watch = UnixStream::connect(daemon.dir.path().join("run.sock")).unwrap();
    watch.set_read_timeout(Some(ms(5000))).unwrap();
    let live = a["live"].as_u64().unwrap() as usize;
    let caps = json!({"fds":count(&limits["fds"])+64*live,"processes":count(&limits["processes"])+2*live,"shots":clients*count(&limits["shots_per_client"])});
    println!(
        "{}",
        json!({"seed":a["seed"],"clients":clients,"live":live,"count":total,"seconds":seconds,
        "daemon_pid":daemon.child.id(),"version":limits["version"],"caps":caps})
    );
    let live = (0..live).map(|n| Live::open(daemon.dir.path(), n)).collect();
    let mut run = Run { live, daemon, watch, browser: None, caps, batches: vec![], done: 0, unexpected: 0 };
    let start = Instant::now();
    let mut cases = vec![];
    let mut ok = true;
    let mut first = true;
    while if total > 0 { run.done < total } else { start.elapsed().as_secs_f64() < seconds } {
        if cases.is_empty() {
            cases = rng.order(vec!["clipped", "stale", "disconnect"]);
            if run.live.is_empty() {
                cases.insert(rng.below(4), "crash");
            }
        }
        let n = if total > 0 { clients.min(total - run.done) } else { clients };
        if !run.batch(n, cases.pop().unwrap(), rng.below(n)) {
            ok = false;
            break;
        }
        if first && (if total > 0 { run.done * 10 >= total } else { start.elapsed().as_secs_f64() * 10. >= seconds }) {
            first = false;
            if !run.floor("first") {
                ok = false;
                break;
            }
        }
    }
    if ok {
        ok = run.floor("last");
    }
    ok &= run.finish();
    if run.batches.len() > 1 && run.batches.last().unwrap().times.len() < clients {
        run.batches.pop();
    }
    let trend = if run.batches.is_empty() { Value::Null } else { drift(&run.batches, &limits) };
    ok &= trend["within"] == true;
    println!("{}", json!({"done":run.done,"unexpected":run.unexpected,"drift":trend,"ok":ok}));
    drop(run);
    if !ok {
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_is_separate_from_other_utilities() {
        for (args, kind) in [
            ("--type=utility --utility-sub-type=network.mojom.NetworkService", "network"),
            ("--type=utility --utility-sub-type=storage.mojom.StorageService", "utilities"),
            ("--type=gpu-process", "gpu"),
            ("--type=renderer", "renderers"),
        ] {
            assert_eq!(role(args), kind);
        }
    }

    #[test]
    fn storage_must_contain_only_this_workflows_value() {
        let check =
            |cookies: &str, stored: &str| isolated(&json!({"steps":[{},{"read":cookies},{"read":stored}]}), "soak1x");
        assert!(check("soak1x=soak1x", "soak1x").is_ok());
        assert!(check("soak1x=soak1x; soak2x=soak2x", "soak1x").is_err());
        assert!(check("soak1x=soak1x", "soak1x,soak2x").is_err());
        assert!(isolated(&json!({"steps":[]}), "soak1x").is_err());
    }

    #[test]
    fn rejects_false_pass() {
        assert!(!expected(&json!({"ok":true}), "clipped", "soak1x"));
    }

    #[test]
    fn rejects_leak_even_with_own_value_present() {
        assert!(!expected(&json!({"ok":true,"view":{"text":"Saved soak1x\nsoak10x"}}), "", "soak1x"));
    }

    #[test]
    fn rejects_crossed_budget() {
        let limits = json!({"fds":100});
        assert!(within(&json!({"fds":100}), &limits));
        assert!(!within(&json!({"fds":101}), &limits));
    }
}
