use super::*;
use meter::Sample;
use std::{
    collections::HashMap,
    sync::mpsc::{RecvTimeoutError, channel},
};

fn load_avg() -> Vec<f64> {
    output("sysctl", &["-n", "vm.loadavg"]).split_whitespace().filter_map(|x| x.parse().ok()).collect()
}
fn versions() -> Value {
    let path = browser();
    let version = |pkg: &str| {
        serde_json::from_slice::<Value>(&fs::read(format!("node_modules/{pkg}/package.json")).unwrap()).unwrap()["version"].clone()
    };
    json!({"node":output("node",&["-v"]),"chromium":output(path.to_str().unwrap(),&["--version"]),
        "browser":path.strip_prefix(path.ancestors().nth(4).unwrap()).unwrap(),"rust":output("rustc",&["-V"]),
        "revision":output("git",&["rev-parse","HEAD"]),"agenttabs":env!("CARGO_PKG_VERSION"),
        "playwright":version("playwright"),"agent-browser":version("agent-browser")})
}
fn metrics(records: &[Value], wall: f64, samples: &[Sample], baseline: f64) -> Value {
    let mut result = meter::summary(samples, baseline);
    let passed = records.iter().filter(|r| r["passed"] == true).count();
    let mut times: Vec<_> = records.iter().map(|r| num(&r["ms"])).collect();
    times.sort_by(f64::total_cmp);
    result["verified"] = json!(passed);
    result["failed"] = json!(records.len() - passed);
    result["wall_s"] = json!(wall);
    result["per_min"] = json!(60. * passed as f64 / wall);
    result["cpu_per_verified"] = json!((passed > 0).then(|| num(&result["cpu_s"]) / passed as f64));
    result["p95_ms"] = json!(times[(times.len() * 95).div_ceil(100) - 1]);
    result["p50_ms"] = json!(median(times.into_iter()));
    result
}
fn roots(dir: &Path, pid: u32) -> Vec<u32> {
    let mut roots: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let name = name.to_str()?;
            if !name.starts_with('c') || !name.ends_with(".pid") {
                return None;
            }
            fs::read_to_string(e.path()).ok()?.trim().parse().ok()
        })
        .collect();
    roots.push(pid);
    roots
}
struct Run {
    records: HashMap<String, Value>,
    rows: Vec<Sample>,
    wall: f64,
    phases: HashMap<String, (Instant, usize)>,
}
fn drive(dir: &Path, spec: Value, log: &fs::File) -> Run {
    let mut cmd = driver(dir, spec);
    cmd.stdin(Stdio::piped()).stderr(log.try_clone().unwrap());
    let start = Instant::now();
    let mut child = cmd.spawn().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if tx.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let mut cpu = HashMap::new();
    let pid = child.id();
    let mut read = || meter::snapshot(&roots(dir, pid), &mut cpu);
    let mut rows = vec![];
    let mut phases = HashMap::new();
    let mut records = HashMap::new();
    let mut next = start;
    let mut deadline = start + ms(60000);
    while Instant::now() < deadline {
        if Instant::now() >= next {
            rows.push(read());
            next = Instant::now() + ms(10);
        }
        let line = match rx.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok(l) => l,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(_) => break,
        };
        deadline = Instant::now() + ms(60000);
        let row: Value = serde_json::from_str(&line).unwrap();
        if let Some(name) = row["name"].as_str() {
            records.insert(name.to_owned(), row);
            continue;
        }
        let phase = row["phase"].as_str().unwrap();
        let at = Instant::now();
        rows.push(read());
        phases.insert(phase.to_owned(), (if phase == "warm" { Instant::now() } else { at }, rows.len()));
        writeln!(child.stdin.as_mut().unwrap(), "go").unwrap();
    }
    if !phases.contains_key("shutdown") {
        let _ = child.kill();
    }
    assert!(child.wait().unwrap().success() && phases.contains_key("shutdown"), "driver failed, see race log");
    Run { records, rows, wall: start.elapsed().as_secs_f64(), phases }
}
fn race(m: &Value, mode: &str, root: &Path, names: &[Vec<String>], keep: bool, log: &fs::File) -> Value {
    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    let dir = tmp.path();
    let servers: Vec<_> = names
        .iter()
        .map(|_| {
            let s = Preview::new(root, ms(m["delay_ms"].as_u64().unwrap()));
            s.freeze();
            s
        })
        .collect();
    let clients: Vec<Vec<_>> = names
        .iter()
        .enumerate()
        .map(|(i, jobs)| {
            jobs.iter()
                .map(|name| {
                    let expected = format!("{}{name}", m["prefix"].as_str().unwrap());
                    let path = dir.join(format!("{name}.png"));
                    json!({"client": i, "url": servers[i].url, "name": name, "expected": expected, "path": path})
                })
                .collect()
        })
        .collect();
    let mut run = drive(dir, json!({"clients":clients,"mode":mode,"keep":keep}), log);
    let mut results = vec![];
    for (jobs, server) in clients.iter().zip(servers) {
        let people = server.people();
        for (index, job) in jobs.iter().enumerate() {
            let name = job["name"].as_str().unwrap();
            let mut r = run.records.remove(name).unwrap();
            r["job"] = json!(index);
            r["client"] = job["client"].clone();
            r["saves"] = json!(people.iter().filter(|s| *s == name).count());
            match ink_rows(job["path"].as_str().unwrap()) {
                Ok(n) => r["ink_rows"] = json!(n),
                Err(e) => r["png_error"] = json!(e.to_string()),
            }
            r["passed"] = json!(
                r["text"] == job["expected"]
                    && r["saves"] == 1
                    && r["error"].is_null()
                    && r["ink_rows"].as_u64().unwrap_or(0) >= m["min_ink_rows"].as_u64().unwrap()
            );
            results.push(r);
        }
    }
    let mut result = metrics(&results, run.wall, &run.rows, 0.);
    let warm: Vec<_> = results.iter().filter(|r| r["job"] != 0).cloned().collect();
    let (begin, lo) = run.phases["warm"];
    let (end, hi) = run.phases["done"];
    result["mode"] = json!(mode);
    result["steady"] = json!((!warm.is_empty()).then(|| metrics(
        &warm,
        (end - begin).as_secs_f64(),
        &run.rows[lo..hi],
        run.rows[lo - 1].cpu
    )));
    result["records"] = json!(results);
    result
}
fn tables(runs: &[Value], modes: &[Value]) {
    let group = |mode: &str| runs.iter().filter(|r| r["mode"] == mode).collect::<Vec<_>>();
    let rate = |m: &str| median(group(m).iter().map(|r| num(&r["per_min"])));
    println!(
        "Median whole run                         throughput ratios\nmode                ok/fail  wall  jobs/min  peak MiB  /pooled /server"
    );
    for mode in modes.iter().map(|v| v.as_str().unwrap()) {
        let rows = group(mode);
        if rows.is_empty() {
            continue;
        }
        let sum = |k: &str| rows.iter().map(|r| r[k].as_u64().unwrap()).sum::<u64>();
        let mid = |k: &str| median(rows.iter().map(|r| num(&r[k])));
        let count = format!("{}/{}", sum("verified"), sum("failed"));
        print!("{mode:18} {count:>8} {:5.2} {:9.1} {:9.1}", mid("wall_s"), rate(mode), mid("peak_mib"));
        for b in ["pw-pooled", "pw-server"] {
            if !group(b).is_empty() && rate(b) > 0. {
                print!(" {:7.2}x", rate(mode) / rate(b))
            } else {
                print!("        -")
            }
        }
        println!();
    }
    println!("Median after each client's first job     ms CPU/check  p50   p95  mean MiB  jobs/min");
    let mut seen = std::collections::HashSet::new();
    for mode in runs.iter().map(|r| r["mode"].as_str().unwrap()) {
        let rows = group(mode);
        if !seen.insert(mode) || rows[0]["steady"].is_null() {
            continue;
        }
        let mid = |k: &str| median(rows.iter().map(|r| r["steady"][k].as_f64().unwrap_or_default()));
        println!(
            "{mode:40} {:9.1} {:6.1} {:5.1} {:9.1} {:9.0}",
            1000. * mid("cpu_per_verified"),
            mid("p50_ms"),
            mid("p95_ms"),
            mid("mean_mib"),
            mid("per_min")
        );
    }
}
pub fn run() {
    let m: Value = serde_json::from_str(include_str!("../../../bench/manifest.json")).unwrap();
    let mut defaults = m["defaults"].clone();
    defaults["modes"] = m["modes"].clone();
    defaults["keep"] = json!(false);
    let mut a = args(defaults);
    let keep = a["keep"] == true;
    if keep {
        a["modes"].as_array_mut().unwrap().retain(|v| v == "agenttabs" || v == "pw-pooled" || v == "pw-server")
    }
    let modes: Vec<_> = a["modes"].as_array().unwrap().iter().map(|m| m.as_str().unwrap()).collect();
    let (clients, jobs, trials) = (count(&a["clients"]), count(&a["jobs"]), count(&a["trials"]));
    assert!(
        !modes.is_empty() && (clients <= 12 || !modes.contains(&"agent-browser")),
        "invalid modes or more than 12 browsers"
    );
    let root = Path::new(m["preview"].as_str().unwrap());
    assert_eq!(build_id(root), m["build_id"], "preview differs from frozen manifest");
    let mut rng = Rng::new(a["seed"].as_u64().unwrap());
    let mut report = json!({"versions":versions(),"load_avg":load_avg(),"manifest":m,"options":a,"seed":a["seed"],"runs":[],"bug_checks":[]});
    let stamp = format!("{}-{}", output("date", &["+%Y%m%d-%H%M%S"]), std::process::id());
    let path = format!("results/mac/race-{stamp}.json");
    fs::create_dir_all("results/mac").unwrap();
    println!("{path}");
    let log = fs::File::create(format!("target/race-{stamp}.log")).unwrap();
    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    let broken = tmp.path().join("broken");
    copy_app(&broken);
    fs::OpenOptions::new().append(true).open(broken.join("app.css")).unwrap().write_all(BUG.as_bytes()).unwrap();
    for mode in &modes {
        let mut check = race(&m, mode, &broken, &[vec!["TestGreen".into()]], false, &log);
        let r = &check["records"][0];
        let expected = r["text"] == "Saved TestGreen"
            && r["saves"] == 1
            && check["failed"] == 1
            && r["ink_rows"].as_u64().is_some_and(|n| n <= 6);
        println!("BUG {mode} {} failed, {}", check["failed"], r["ink_rows"]);
        check["expected"] = json!(expected);
        report["bug_checks"].as_array_mut().unwrap().push(check);
    }
    for trial in 1..=trials {
        let names: Vec<Vec<_>> = (0..clients).map(|_| (0..jobs).map(|_| rng.name(12)).collect()).collect();
        for mode in rng.order(modes.clone()) {
            let mut row = race(&m, mode, root, &names, keep, &log);
            row["trial"] = json!(trial);
            row["load_avg"] = json!(load_avg());
            report["runs"].as_array_mut().unwrap().push(row);
            fs::write(&path, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
        }
    }
    let runs = report["runs"].as_array().unwrap();
    tables(runs, m["modes"].as_array().unwrap());
    for r in runs {
        let v = |k: &str| num(&r[k]);
        assert!(
            v("verified") + v("failed") == (clients * jobs) as f64
                && v("peak_mib") >= v("mean_mib")
                && v("mean_mib") > 0.
                && v("cpu_s") > 0.
                && v("cpu_s") <= v("wall_s") * thread::available_parallelism().unwrap().get() as f64
                && v("peak_procs") >= 3.
                && v("p50_ms") > 0.
                && v("p50_ms") <= v("p95_ms")
                && v("p95_ms") <= v("wall_s") * 1000.,
            "implausible run {} trial {}",
            r["mode"],
            r["trial"]
        );
    }
    assert!(
        report["bug_checks"].as_array().unwrap().iter().all(|r| r["expected"] == true)
            && runs.iter().all(|r| r["failed"] == 0),
        "unexpected verification results, see {path}"
    );
}
