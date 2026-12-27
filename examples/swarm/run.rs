use crate::common::*;
use serde_json::{Value, json};
use std::{
    env, fs,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime},
};

fn client(spec: &Value) {
    let tree = Path::new(spec["tree"].as_str().unwrap());
    let keep = Path::new(spec["keep"].as_str().unwrap());
    let sess = spec["session"].as_str().unwrap();
    let name = spec["name"].as_str().unwrap();
    let url = spec["url"].as_str().unwrap();
    let css = tree.join("app.css");
    let good = fs::read_to_string(&css).unwrap();
    let broken = format!("{good}{BUG}");
    let test = tree.join("saved.test.json");
    let test = test.to_str().unwrap();
    let junit = keep.join(format!("{sess}.xml"));
    let replay = ["test", test, "--junit", junit.to_str().unwrap()];
    let text = format!("Saved {name}");
    let save = ["fill", "label=Name", name, "click", "role=button[Save]", "expect", "#toast", &text];
    let mut log = vec![];
    let mut tool = |args: &[&str], steps: &[&str], want: &str| {
        let start = Instant::now();
        let out = Command::new(binary_built_beside_this_example()).args(args).args(steps).output().unwrap();
        let reply: Value =
            serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
        let got = if out.status.success() { "ok" } else { reply["error"]["kind"].as_str().unwrap() };
        log.push(json!({"want":want,"got":got,"ms":(start.elapsed().as_secs_f64()*1e4).round()/10.,"bytes":out.stdout.len()}));
        assert_eq!(got, want, "{args:?} {reply}");
        reply
    };
    let shot = |kind: &str, path: &Value| {
        let dest = keep.join(format!("{sess}-{kind}.png"));
        fs::copy(path.as_str().unwrap(), &dest).unwrap();
        dest
    };
    let build = build_id(tree);
    let result = tool(&["run", "-s", sess, "--url", url, "--build", &build, "--save", test], &save, "ok");
    let before = shot("good", &result["steps"][2]["shot"]);
    fs::write(&css, &broken).unwrap();
    let bug = tool(&["run", "-s", sess, "--build", &build_id(tree)], &save, "clipped");
    assert_eq!(bug["error"]["observed"], text);
    let after = shot("bug", &bug["error"]["shot"]);
    assert_eq!(tool(&["run", "-s", sess, "read", "#toast"], &[], "ok")["steps"][0]["read"], text);
    fs::write(&css, &good).unwrap();
    tool(&["run", "-s", sess, "--build", &build], &save, "ok");
    tool(&replay, &[], "ok");
    fs::write(&css, broken).unwrap();
    tool(&["test", test], &[], "clipped");
    fs::write(&css, good).unwrap();
    tool(&replay, &[], "ok");
    tool(&["close", "-s", sess], &[], "ok");
    println!("{}", json!({"log":log,"good":before,"bug":after,"why":bug["error"]["message"]}));
}

pub fn main() {
    if env::args().nth(1).as_deref() == Some("--client") {
        return client(&serde_json::from_str(&env::args().nth(2).unwrap()).unwrap());
    }
    if let Err(error) = agenttabs::daemon::find_browser() {
        eprintln!("{error}");
        std::process::exit(3);
    }
    let seed = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().subsec_micros();
    let a = args(1, json!({"clients":10,"keep":"target/slice","seed":seed}));
    let count = a["clients"].as_u64().unwrap();
    assert!(count > 0);
    build_cli();
    let keep = Path::new(a["keep"].as_str().unwrap());
    fs::create_dir_all(keep).unwrap();
    let mut rng = Rng::new(a["seed"].as_u64().unwrap());
    let daemon = Daemon::start(&binary_built_beside_this_example(), None);
    let home = daemon.dir.path();
    let jobs: Vec<_> = (0..count)
        .map(|i| {
            let tree = home.join(format!("tree{i}"));
            copy_app(&tree);
            let name = rng.name(10);
            let server = Preview::new(&tree, Duration::from_secs_f64(0.05 + 0.35 * rng.unit()));
            let spec = json!({"tree":tree,"name":name,"url":server.url,"session":format!("agent-{i}"),"keep":keep});
            (server, spec)
        })
        .collect();
    let start = Instant::now();
    let (outs, mut summary, _) = meter::measure(&[daemon.child.id()], 50, || {
        let clients: Vec<_> = jobs
            .iter()
            .map(|(_, spec)| {
                Command::new(env::current_exe().unwrap())
                    .arg("--client")
                    .arg(spec.to_string())
                    .env("AGENTTABS_DIR", home)
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        clients.into_iter().map(|c| c.wait_with_output().unwrap()).collect::<Vec<_>>()
    });
    let wall = start.elapsed().as_secs_f64();
    let mut results = vec![];
    let mut calls = vec![];
    for ((server, spec), out) in jobs.iter().zip(outs) {
        assert!(out.status.success(), "client failed, seed {}", a["seed"]);
        let mut r: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(server.people(), vec![spec["name"].as_str().unwrap(); 6]);
        let ink = ["good", "bug"].map(|k| ink_rows(r[k].as_str().unwrap()).unwrap());
        assert!(ink[0] >= 9 && ink[1] <= 6, "pixel oracle disagrees {ink:?}");
        r["ink"] = json!(ink);
        calls.extend(r["log"].as_array().unwrap().iter().map(|c| c["ms"].as_f64().unwrap()));
        results.push(r);
    }
    let (server, spec) = &jobs[0];
    server.freeze();
    let tree = Path::new(spec["tree"].as_str().unwrap());
    fs::write(tree.join("app.css"), "body { color: red }").unwrap();
    let stale = Command::new(binary_built_beside_this_example())
        .env("AGENTTABS_DIR", home)
        .args(["run", "-s", "stale", "--url", &server.url, "--build", &build_id(tree)])
        .args(["--deadline", "1500", "read", "h1"])
        .output()
        .unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&stale.stdout).unwrap()["error"]["kind"], "stale_build");
    calls.sort_by(f64::total_cmp);
    for k in ["cpu_s", "peak_mib", "mean_mib"] {
        summary[k] = json!((summary[k].as_f64().unwrap() * 100.).round() / 100.);
    }
    summary.as_object_mut().unwrap().extend(
        json!({"clients":count,"seed":a["seed"],"wall_s":(wall*100.).round()/100.,
        "calls":calls.len(),"call_ms_p50":calls[calls.len()/2],"call_ms_p95":calls[calls.len()*95/100]})
        .as_object()
        .unwrap()
        .clone(),
    );
    println!(
        "{count} clients caught the bug, saw it, fixed it, and saw the saved test pass, fail and pass again.\nexample: {}\n{summary}",
        results[0]["why"].as_str().unwrap()
    );
    fs::write(
        keep.join("results.json"),
        serde_json::to_vec_pretty(&json!({"summary":summary,"clients":results})).unwrap(),
    )
    .unwrap();
    println!("screenshots: {}", keep.display());
}
