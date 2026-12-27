use super::*;
fn trial(a: &Value, mode: &str, seed: u64) -> Value {
    let n = count(&a["clients"]);
    let daemon = Daemon::start(a["binary"].as_str().unwrap(), Some(if mode == "parked" { "1" } else { "600" }));
    let dir = daemon.dir.path();
    let roots = [daemon.child.id()];
    let mut clients: Vec<_> = (0..n).collect();
    let mut jobs = parallel(&mut clients, |&mut i| {
        let root = dir.join(format!("tree{i}"));
        copy_app(&root);
        let mut c = Client::new(dir, &root);
        let name = format!("{} number {i}", Rng::new(seed * 100 + i as u64).below(1000000));
        let id = format!("b{i}");
        let first = c.save(&id, &name, json!({}));
        (c, id, name, root, first["ok"] == true, i)
    });
    let mut watch = Client::new(dir, APP);
    let mut settle = || {
        let start = Instant::now();
        while mode == "parked"
            && watch.rpc(json!({"op":"status"}))["sessions"].as_array().unwrap().iter().any(|s| s["parked"] != true)
        {
            assert!(start.elapsed() < ms(60000), "parking timed out");
            thread::sleep(ms(50));
        }
        thread::sleep(ms(300));
    };
    settle();
    let idle = meter::snapshot(&roots, &mut Default::default());
    let (mut rows, s, _) = meter::measure(&roots, 20, || {
        parallel(&mut jobs, |(c, id, name, root, first, i)| {
            writeln!(
                fs::OpenOptions::new().append(true).open(root.join("app.css")).unwrap(),
                "\nmain {{ outline: {}px solid transparent }}",
                *i + 1
            )
            .unwrap();
            let now = Instant::now();
            let again = format!("{name} again");
            let r = c.save(id, &again, json!({"build":build_id(root)}));
            let latency = now.elapsed().as_secs_f64() * 1000.;
            let ok = *first && visual(&r) && c.server.people() == [name.as_str(), &again];
            (latency, (!ok).then_some(r))
        })
    });
    let after = meter::snapshot(&roots, &mut Default::default());
    parallel(&mut jobs, |(c, id, ..)| {
        c.rpc(json!({"session":id,"steps":[{"fill":{"label":"Name"},"value":"unsaved draft"}]}))
    });
    settle();
    let mut draft = json!({});
    for outcome in parallel(&mut jobs, |(c, id, ..)| {
        let r = c.rpc(json!({"session":id,"steps":[{"click":{"role":"button","name":"Save"}}]}));
        let now = Instant::now();
        while c.server.people().len() == 2 && now.elapsed() < ms(1000) {
            thread::sleep(ms(10))
        }
        let saved = c.server.people();
        if r["ok"] == true && saved.last().is_some_and(|v| v == "unsaved draft") {
            "kept"
        } else if r["ok"] != true && saved.len() == 2 {
            "refused"
        } else {
            "wrong"
        }
    }) {
        draft[outcome] = json!(draft[outcome].as_u64().unwrap_or(0) + 1)
    }
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    let bad: Vec<_> = rows.iter().filter_map(|r| r.1.as_ref()).collect();
    json!({"mode":mode,"clients":n,"seed":seed,"verified":n-bad.len(),"idle_mib":idle.mib.round_ties_even(),"peak_mib":num(&s["peak_mib"]).round_ties_even(),
        "p50_ms":rows[n/2].0.round_ties_even(),"last_ms":rows[n-1].0.round_ties_even(),"cpu_ms_per_check":round((after.cpu-idle.cpu)*1000./n as f64,10.),"draft":draft,"bad":bad.get(..1).unwrap_or_default()})
}
pub fn burst() {
    let a = args(json!({"clients":10,"trials":5,"seed":1,"binary":binary_built_beside_this_example()}));
    let seed = a["seed"].as_u64().unwrap();
    let mut rng = Rng::new(seed);
    let mut failed = false;
    for i in 0..count(&a["trials"]) {
        for mode in rng.order(vec!["live", "parked"]) {
            let row = trial(&a, mode, seed * 1000 + i as u64);
            println!("{row}");
            if row["verified"] != a["clients"] || !row["draft"]["wrong"].is_null() {
                eprintln!("{row}");
                failed = true;
            }
        }
    }
    assert!(!failed, "burst verification failed");
}
pub fn thinking() {
    let a = args(
        json!({"agents":100,"think":15,"seconds":40,"park":"3","binary":binary_built_beside_this_example(),"seed":1}),
    );
    let daemon = Daemon::start(a["binary"].as_str().unwrap(), a["park"].as_str());
    let dir = daemon.dir.path();
    let seconds = num(&a["seconds"]);
    let end = Instant::now() + Duration::from_secs_f64(seconds);
    let mut states = vec![];
    let mut agents: Vec<_> = (0..count(&a["agents"])).collect();
    let (checks, s, mut rows) = meter::measure(&[daemon.child.id()], 200, || {
        thread::scope(|scope| {
            scope.spawn(|| {
                let mut watch = Client::new(dir, APP);
                while Instant::now() + ms(500) < end {
                    let r = watch.rpc(json!({"op":"status"}));
                    let sessions = r["sessions"].as_array().unwrap();
                    let parked = sessions.iter().filter(|x| x["parked"] == true).count() as f64;
                    states.push([
                        num(&r["active"]),
                        num(&r["queued"]),
                        parked,
                        sessions.len() as f64 - parked - num(&r["active"]),
                    ]);
                    thread::sleep(ms(500));
                }
            });
            parallel(&mut agents, |&mut i| {
                let mut rng = Rng::new(a["seed"].as_u64().unwrap() * 1000 + i as u64);
                let mut c = Client::new(dir, APP);
                let mut checks = vec![];
                for turn in 1.. {
                    let pause = Duration::from_secs_f64(rng.unit() * 2. * num(&a["think"]));
                    if Instant::now() + pause >= end {
                        break;
                    }
                    thread::sleep(pause);
                    let name = format!("agent {i} turn {turn}");
                    let start = Instant::now();
                    let r = c.save(&format!("a{i}"), &name, json!({"ephemeral":true}));
                    let latency = start.elapsed().as_secs_f64() * 1000.;
                    let people = c.server.people();
                    let ok =
                        visual(&r) && r["url"] == c.server.url && people.len() == turn && people.last() == Some(&name);
                    checks.push((latency, (!ok).then_some(r)));
                }
                while Instant::now() < end {
                    thread::sleep(ms(200))
                }
                checks
            })
        })
    });
    let mut lat: Vec<_> = checks.into_iter().flatten().collect();
    lat.sort_by(|a, b| a.0.total_cmp(&b.0));
    let n = lat.len();
    assert!(n > 0, "no checks within window");
    let bad: Vec<_> = lat.iter().filter_map(|r| r.1.as_ref()).collect();
    rows.pop();
    let half = &rows[rows.len() / 2..];
    let avg: Vec<_> = (0..if states.is_empty() { 0 } else { 4 })
        .map(|i| round(states.iter().map(|r| r[i]).sum::<f64>() / states.len() as f64, 10.))
        .collect();
    println!(
        "{}",
        json!({"agents":a["agents"],"think_s":a["think"],"park_s":a["park"],"verified":n-bad.len(),"failed":bad.len(),
        "p50_ms":lat[n/2].0.round_ties_even(),"p95_ms":lat[n*95/100].0.round_ties_even(),"max_ms":lat[n-1].0.round_ties_even(),
        "cpu_ms_per_verified":(num(&s["cpu_s"])*1000./n as f64).round_ties_even(),"cpu_percent_of_one_core":round(num(&s["cpu_s"])*100./seconds,10.),
        "peak_mib":num(&s["peak_mib"]).round_ties_even(),"steady_mean_mib":(half.iter().map(|r|r.mib).sum::<f64>()/half.len()as f64).round_ties_even(),
        "peak_procs":s["peak_procs"],"mean_active_queued_parked_open":avg})
    );
    assert!(bad.is_empty(), "failed check {}", bad[0]);
}
