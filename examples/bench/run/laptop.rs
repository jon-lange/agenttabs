use super::*;
use cpu_time::ThreadTime;
use std::sync::atomic::{AtomicBool, Ordering};

const MODES: [&str; 4] = ["pw-stay", "agenttabs-stay", "pw-reload", "agenttabs-reload"];

pub fn typist() {
    static STOP: AtomicBool = AtomicBool::new(false);
    thread::spawn(|| {
        std::io::stdin().read_line(&mut String::new()).unwrap();
        STOP.store(true, Ordering::Relaxed);
    });
    let mut due = Instant::now();
    let mut late = vec![];
    while !STOP.load(Ordering::Relaxed) {
        due += ms(40);
        thread::sleep(due.saturating_duration_since(Instant::now()));
        let cpu = ThreadTime::now();
        while cpu.elapsed() < ms(2) {
            std::hint::spin_loop()
        }
        late.push(due.elapsed().as_secs_f64() * 1000.);
    }
    late.sort_by(f64::total_cmp);
    println!("{}", json!(late));
}
fn swap() -> f64 {
    let usage = output("sysctl", &["vm.swapusage"]);
    let (_, used) = usage.split_once("used =").unwrap();
    used.trim().split_once('M').unwrap().0.parse().unwrap()
}
fn builds(copy: &Path, until: Instant) -> Vec<f64> {
    let mut took = vec![];
    while Instant::now() < until {
        fs::File::open(copy.join("src/lib.rs")).unwrap().set_modified(std::time::SystemTime::now()).unwrap();
        let start = Instant::now();
        assert!(
            Command::new("cargo")
                .current_dir(copy)
                .env("CARGO_TARGET_DIR", copy.join("target"))
                .args(["test", "--no-run", "-q", "--offline"])
                .status()
                .unwrap()
                .success()
        );
        took.push(start.elapsed().as_secs_f64());
    }
    took
}
struct Foreground {
    build_s: f64,
    builds: usize,
    keys: Vec<f64>,
}
fn foreground(copy: &Path, seconds: f64) -> Foreground {
    let until = Instant::now() + Duration::from_secs_f64(seconds);
    let mut keys = Command::new(env::current_exe().unwrap())
        .arg("typist")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let took = builds(copy, until);
    drop(keys.stdin.take());
    let keys: Vec<f64> = serde_json::from_slice(&keys.wait_with_output().unwrap().stdout).unwrap();
    Foreground { build_s: median(took.iter().copied()), builds: took.len(), keys }
}
impl Foreground {
    fn key_p95(&self) -> f64 {
        self.keys[self.keys.len() * 95 / 100]
    }
}
fn trial(copy: &Path, mode: &str, seed: u64, a: &Value) -> Value {
    let mut rng = Rng::new(seed);
    let servers: Vec<_> = (0..count(&a["agents"]) + a["idle"].as_u64().unwrap() as usize)
        .map(|_| {
            let s = Preview::new(APP, Duration::ZERO);
            s.freeze();
            s
        })
        .collect();
    let urls: Vec<_> = servers.iter().map(|s| &s.url).collect();
    let pauses: Vec<Vec<_>> = urls
        .iter()
        .enumerate()
        .map(|(i, _)| {
            let turns = if i < count(&a["agents"]) { 400 } else { 0 };
            (0..turns).map(|_| rng.unit() * 2000. * num(&a["think"])).collect()
        })
        .collect();
    let window = num(&a["window"]);
    let quiet = num(&a["quiet"]);
    let before = foreground(copy, quiet);
    let daemon = mode.starts_with("agenttabs").then(|| Daemon::start(&binary_built_beside_this_example(), None));
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let dir = daemon.as_ref().map_or(temp.path(), |d| d.dir.path());
    let mut roots: Vec<_> = daemon.iter().map(|d| d.child.id()).collect();
    let (mut node, mut lines) = {
        let spec = json!({"mode":mode,"keep":true,"urls":urls,"pauses":pauses,"window_ms":window*1000.});
        let mut p = driver(dir, spec).spawn().unwrap();
        roots.push(p.id());
        let mut lines = BufReader::new(p.stdout.take().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "started");
        (p, lines)
    };
    let opening = meter::snapshot(&roots, &mut Default::default()).cpu;
    let swap_before = swap();
    let (during, s, _) = meter::measure(&roots, 200, || foreground(copy, window));
    let swarm: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    let growth = swap() - swap_before;
    assert!(node.wait().unwrap().success());
    drop(daemon);
    let after = foreground(copy, quiet);
    let phases = [&before, &during, &after];
    let mut result = json!({"mode":mode,"seed":seed,"active":a["agents"],"idle":a["idle"],"builds":(phases.map(|p| p.builds)),
        "build_s":(phases.map(|p| round(p.build_s, 1000.))),
        "key_p95_ms":(phases.map(|p| round(p.key_p95(), 100.))),
        "build_slowdown":round(2. * during.build_s / (before.build_s + after.build_s) - 1., 1000.),
        "quiet_drift":round(after.build_s / before.build_s - 1., 1000.),
        "keystroke_p95_added_ms":round(during.key_p95() - (before.key_p95() + after.key_p95()) / 2., 100.),
        "swap_growth_mib":round(growth, 10.),"swarm_cpu_s":round(num(&s["cpu_s"]), 1000.),
        "cpu_ms_per_check":round(num(&s["cpu_s"]) * 1000. / num(&swarm["verified"]), 100.),
        "open_cpu_ms_per_page":round(opening * 1000. / urls.len() as f64, 10.),
        "swarm_mean_mib":round(num(&s["mean_mib"]), 1.),"swarm_peak_mib":round(num(&s["peak_mib"]), 1.)});
    result.as_object_mut().unwrap().extend(swarm.as_object().unwrap().clone());
    result
}
pub fn run() {
    let plan: Value = serde_json::from_str(include_str!("../../../bench/laptop.json")).unwrap();
    let a = args(
        json!({"agents":plan["swarm"]["agents"],"idle":0,"think":plan["swarm"]["mean_think_s"],"trials":5,"window":plan["swarm"]["window_s"],"quiet":plan["foreground"]["quiet_s"],"seed":1}),
    );
    let copy = tempfile::tempdir_in("/private/var/tmp").unwrap();
    assert!(
        Command::new("cp")
            .args(["-R", "src", "tests", "Cargo.toml", "Cargo.lock", "clippy.toml"])
            .arg(copy.path())
            .status()
            .unwrap()
            .success()
    );
    builds(copy.path(), Instant::now() + ms(1000));
    let seed = a["seed"].as_u64().unwrap();
    let mut rng = Rng::new(seed);
    let mut rows = vec![];
    for i in 0..count(&a["trials"]) {
        for mode in rng.order(MODES.to_vec()) {
            let row = trial(copy.path(), mode, seed * 1000 + i as u64, &a);
            println!("{row}");
            rows.push(row);
        }
    }
    let limits = &plan["limits"];
    for mode in MODES {
        let by = |key: &str| rows.iter().filter(|r| r["mode"] == mode).map(|r| num(&r[key])).collect::<Vec<_>>();
        let slow = median(by("build_slowdown").into_iter());
        let added = median(by("keystroke_p95_added_ms").into_iter());
        let ok = slow <= num(&limits["build_median_slowdown"])
            && added <= num(&limits["keystroke_p95_added_ms"])
            && by("swap_growth_mib").iter().all(|&v| v <= num(&limits["swap_growth_mib"]));
        println!(
            "{}",
            json!({"mode":mode,"build_slowdown":round(slow,1000.),"keystroke_p95_added_ms":round(added,100.),"within_limits":ok})
        );
    }
    assert!(rows.iter().all(|r| r["failed"] == 0 && r["verified"] != 0), "a swarm failed checks or made none");
}
