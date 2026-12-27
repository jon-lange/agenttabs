use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

struct Daemon(Child, tempfile::TempDir);

impl Daemon {
    fn start() -> Self {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_agenttabs"))
            .arg("daemon")
            .env("AGENTTABS_ACTIVE", "2")
            .env("AGENTTABS_DIR", dir.path())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Self(child, dir)
    }
    fn client(&self) -> Client {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            match UnixStream::connect(self.1.path().join("run.sock")) {
                Ok(s) => return Client(BufReader::new(s)),
                Err(e) if Instant::now() > end => panic!("{e}"),
                Err(_) => std::thread::yield_now(),
            }
        }
    }
}
impl Drop for Daemon {
    fn drop(&mut self) {
        if self.0.try_wait().unwrap().is_none() {
            self.client().ask(json!({"op": "stop"}));
        }
        self.0.wait().unwrap();
    }
}

struct Client(BufReader<UnixStream>);

impl Client {
    fn send(&mut self, v: Value) {
        writeln!(self.0.get_mut(), "{v}").unwrap();
    }
    fn reply(&mut self) -> Value {
        let mut line = String::new();
        self.0.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
    fn ask(&mut self, v: Value) -> Value {
        self.send(v);
        self.reply()
    }
}

fn page(body: &'static str) -> String {
    signaling_page(body).0
}

fn sees(session: &str, url: &str) -> Value {
    json!({"id": 1, "session": session, "url": url, "steps": [{"expect": {"css": "p"}, "text": "here"}]})
}

#[test]
fn a_client_cannot_claim_or_close_a_session_another_client_uses() {
    let (d, url) = (Daemon::start(), page("<p>here"));
    let (mut a, mut b) = (d.client(), d.client());
    assert_eq!(a.ask(sees("app", &url))["ok"], true);
    let mut taken = sees("app", &url);
    taken["ephemeral"] = json!(true);
    assert_eq!(b.ask(taken)["error"]["kind"], "session_taken");
    drop(b);
    d.client().ask(json!({"op": "status"}));
    let read = json!({"id": 2, "session": "app", "steps": [{"read": {"css": "p"}}]});
    assert_eq!(a.ask(read)["steps"][0]["read"], "here");
}

#[test]
fn closing_a_session_stops_its_run_and_leaves_a_new_one_of_that_name_alone() {
    let (d, url) = (Daemon::start(), page("<p>here"));
    let mut a = d.client();
    a.ask(sees("app", &url));
    a.send(json!({"id": 2, "session": "app", "deadline_ms": 60000, "steps": [{"expect": {"css": "#never"}}]}));
    while d.client().ask(json!({"op": "status"}))["active"] != 1 {}
    let start = Instant::now();
    a.send(json!({"id": 3, "op": "close", "session": "app"}));
    let replies = [a.reply(), a.reply()];
    assert!(start.elapsed() < Duration::from_secs(5), "{replies:?}");
    assert!(replies.iter().any(|r| r["id"] == 2 && r["error"]["kind"] == "cancelled"), "{replies:?}");
    let again = a.ask(sees("app", &url));
    assert!(Path::new(again["steps"][0]["shot"].as_str().unwrap()).exists(), "{again}");
}

#[test]
fn a_relative_golden_path_is_refused() {
    let d = Daemon::start();
    let step = json!({"expect": {"css": "p"}, "golden": "nav.png"});
    let r = d.client().ask(json!({"session": "g", "url": "http://127.0.0.1:1/", "steps": [step]}));
    assert_eq!(r["error"]["kind"], "bad_request");
}

impl Daemon {
    fn cli(&self, args: &[&str]) -> Command {
        drop(self.client());
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_agenttabs"));
        cmd.current_dir(self.1.path()).env("AGENTTABS_DIR", self.1.path()).args(args).stdout(Stdio::piped());
        cmd
    }

    fn replay(&self, args: &[&str], success: bool) -> Vec<Value> {
        let out = self.cli(&["test"]).args(args).output().unwrap();
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert_eq!(
            out.status.code(),
            Some(if success { 0 } else { 1 }),
            "{stdout} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        stdout.lines().map(|s| serde_json::from_str(s).unwrap()).collect()
    }

    fn fixture(&self, name: &str, url: &str, steps: Value) {
        std::fs::write(
            self.1.path().join(name),
            json!({"version":1,"url":url,"steps":steps,"deadline_ms":3000}).to_string(),
        )
        .unwrap();
    }
}

#[test]
fn replay_read_only_is_unverified() {
    let d = Daemon::start();
    d.fixture("read.json", &page("<p>here"), json!([{"read":{"css":"p"}}]));
    let rows = d.replay(&["read.json"], false);
    assert_eq!(rows[0]["outcome"], "unverified");
    assert_eq!(rows[0]["ok"], false);
}

#[test]
fn replay_runs_on_a_newer_build_and_refuses_a_stale_one_when_asked() {
    let d = Daemon::start();
    let url = page("<meta name=build content=first><p>here");
    let saved = d
        .cli(&["run", "-s", "save", "--url", &url, "--build", "first", "--save", "saved.json", "expect", "p", "here"])
        .output()
        .unwrap();
    assert!(saved.status.success());
    let newer = page("<meta name=build content=second><p>here");
    d.replay(&["saved.json", "--url", &newer], true);
    d.replay(&["saved.json", "--url", &newer, "--build", "second"], true);
    let short =
        std::fs::read_to_string(d.1.path().join("saved.json")).unwrap().replacen('{', "{\"deadline_ms\":3000,", 1);
    std::fs::write(d.1.path().join("saved.json"), short).unwrap();
    let rows = d.replay(&["saved.json", "--url", &url, "--build", "second"], false);
    assert_eq!(rows[0]["outcome"], "unverified");
    assert_eq!(rows[0]["error"]["kind"], "stale_build");
}

#[test]
fn replay_pass_names_the_checks_nobody_saw() {
    let d = Daemon::start();
    let steps = json!([{"expect":{"css":"input"},"text":"hello"},{"expect":{"css":"p"},"text":"here"}]);
    d.fixture("mixed", &page("<input value=hello><p>here"), steps);
    let rows = d.replay(&["mixed"], true);
    assert_eq!(rows[0]["checks"], json!({"visual":1,"semantic":1}));
}

#[test]
fn replay_retains_evidence_even_after_the_session_closes() {
    let d = Daemon::start();
    let url = page("<p>here");
    assert!(
        d.cli(&["run", "-s", "save", "--url", &url, "--save", "saved.json", "expect", "p", "here"])
            .output()
            .unwrap()
            .status
            .success()
    );
    d.client().ask(json!({"op":"close","session":"save"}));
    d.replay(&["saved.json", "--url", &page("<p style='margin:40px;color:blue'>here")], true);
    let rows = d.replay(
        &["saved.json", "--url", &page("<p style='height:4px;overflow:hidden'>here"), "--junit", "ci.xml"],
        false,
    );
    assert_eq!(rows[0]["outcome"], "failed");
    assert_eq!(rows[0]["error"]["kind"], "clipped");
    use std::os::unix::fs::PermissionsExt;
    let root = d.1.path();
    let mut paths = ["", "run.sock", "profiles", "saved.json", "saved.json.0.png", "ci.xml", "agenttabs-results"]
        .map(|name| root.join(name))
        .to_vec();
    paths.extend(std::fs::read_dir(root.join("profiles")).unwrap().map(|entry| entry.unwrap().path()));
    let saved = std::fs::read(root.join("saved.json.0.png")).unwrap();
    for key in ["shot", "saved", "diff"] {
        let p = rows[0]["error"][key].as_str().unwrap();
        paths.push(root.join(p));
        paths.push(root.join(p).parent().unwrap().to_owned());
        let bytes = std::fs::read(root.join(p)).unwrap();
        assert!(bytes.starts_with(b"\x89PNG"));
        assert_eq!(&bytes[16..24], &saved[16..24], "{key} should frame the same text region");
        if key == "saved" {
            assert_eq!(bytes, saved);
        }
        assert!(std::fs::read_to_string(d.1.path().join("ci.xml")).unwrap().contains(p));
    }
    let exposed: Vec<_> = paths.iter().filter(|p| p.metadata().unwrap().permissions().mode() & 0o077 != 0).collect();
    assert!(exposed.is_empty(), "{exposed:?}");
}

#[test]
fn replay_seed_orders_files_and_nested_folders_and_escapes_junit() {
    let d = Daemon::start();
    std::fs::create_dir_all(d.1.path().join("cases/sub")).unwrap();
    for name in ["cases/a.json", "cases/sub/b.json", "cases/c.json", "<&>\"'.json"] {
        std::fs::write(d.1.path().join(name), "broken").unwrap();
    }
    let run = |seed: &str| d.replay(&["cases", "<&>\"'.json", "--seed", seed, "--junit", "ci.xml"], false);
    let first = run("123");
    assert_eq!(first.len(), 4);
    assert_eq!(first, run("123"));
    assert_ne!(first, run("456"));
    assert!(first.iter().all(|r| r["outcome"] == "could-not-run"));
    let xml = std::fs::read_to_string(d.1.path().join("ci.xml")).unwrap();
    assert!(xml.contains("&lt;&amp;&gt;&quot;&apos;.json"));
    assert_eq!(xml.matches("<error ").count(), 4);
}

fn signaling_page(body: &'static str) -> (String, std::sync::mpsc::Receiver<std::net::TcpStream>) {
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", server.local_addr().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for mut c in server.incoming().flatten() {
            let mut lines = BufReader::new(&c).lines();
            let Some(Ok(line)) = lines.next() else { continue };
            while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
            if line.starts_with("GET /signal ") {
                if tx.send(c).is_err() {
                    break;
                }
            } else {
                let _ = write!(
                    c,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            }
        }
    });
    (url, rx)
}

#[test]
fn replay_parallel_pages_keep_private_cookies() {
    let d = Daemon::start();
    let (url, signals) = signaling_page(
        "<p></p><script>document.cookie='name='+location.hash.slice(1);fetch('/signal').then(()=>document.querySelector('p').textContent=document.cookie)</script>",
    );
    for name in ["alpha", "bravo", "charlie"] {
        d.fixture(name, &format!("{url}#{name}"), json!([{"expect":{"css":"p"},"text":format!("name={name}")}]));
    }
    let child = d.cli(&["test", "alpha", "bravo", "charlie"]).spawn().unwrap();
    let receive = || signals.recv_timeout(Duration::from_secs(6)).unwrap();
    let pair = [receive(), receive()];
    let status = d.client().ask(json!({"op":"status"}));
    assert_eq!(status["active"], 2);
    assert_eq!(status["queued"], 0);
    for mut signal in pair {
        signal.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").unwrap();
    }
    receive().write_all(b"HTTP/1.1 204 No Content\r\n\r\n").unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success(), "{stdout}");
    assert_eq!(stdout.matches("\"passed\"").count(), 3);
}

#[test]
fn replay_daemon_loss_after_click_leaves_no_pass_or_retry() {
    let mut d = Daemon::start();
    let (url, signals) = signaling_page("<button onclick=\"fetch('/signal')\">Go</button>");
    for name in ["one", "two"] {
        d.fixture(name, &url, json!([{"click":{"css":"button"}},{"expect":{"css":"#never"}}]));
    }
    let child = d.cli(&["test", "one", "two", "--jobs", "1", "--junit", "ci.xml"]).spawn().unwrap();
    let _signal = signals.recv_timeout(Duration::from_secs(6)).unwrap();
    d.client().ask(json!({"op":"stop"}));
    d.0.wait().unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(stdout.matches("unverified").count(), 1, "{stdout}");
    assert_eq!(stdout.matches("could-not-run").count(), 1, "{stdout}");
    assert!(signals.try_recv().is_err());
    assert_eq!(std::fs::read_to_string(d.1.path().join("ci.xml")).unwrap().matches("<error ").count(), 2);
}

#[test]
fn replay_semantic_checks_cannot_turn_green() {
    let d = Daemon::start();
    d.fixture("field", &page("<input value=hello>"), json!([{"expect":{"css":"input"},"text":"hello"}]));
    let rows = d.replay(&["field"], false);
    assert_eq!(rows[0]["outcome"], "unverified");
}

#[test]
fn replay_missing_target_gets_a_view_without_a_saved_picture() {
    let d = Daemon::start();
    d.fixture("missing", &page("<p>here"), json!([{"expect":{"css":"#missing"}}]));
    let rows = d.replay(&["missing"], false);
    assert_eq!(rows[0]["outcome"], "failed");
    let error = &rows[0]["error"];
    assert!(error["saved"].is_null());
    assert!(d.1.path().join(error["shot"].as_str().unwrap()).is_file());
}

#[test]
fn replay_resaving_without_pictures_does_not_reuse_old_evidence() {
    let d = Daemon::start();
    let url = page("<p>here");
    for mode in ["region", "none"] {
        let out = d
            .cli(&["run", "-s", "save", "--url", &url, "--shot", mode, "--save", "saved.json", "expect", "p", "here"])
            .output()
            .unwrap();
        assert!(out.status.success());
    }
    let rows = d.replay(&["saved.json", "--url", &page("<p style='height:4px;overflow:hidden'>here")], false);
    assert_eq!(rows[0]["outcome"], "failed");
    assert!(rows[0]["error"]["saved"].is_null());
}

#[test]
fn saving_more_than_twenty_pictures_keeps_them_all() {
    let d = Daemon::start();
    let mut cmd = d.cli(&["run", "-s", "many", "--url", &page("<p>here"), "--save", "many.json"]);
    for _ in 0..21 {
        cmd.args(["expect", "p", "here", "read", "p"]);
    }
    let out = cmd.output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    for i in 0..21 {
        assert!(std::fs::read(d.1.path().join(format!("many.json.{}.png", 2 * i))).unwrap().starts_with(b"\x89PNG"));
    }
}

#[test]
fn a_failed_save_is_in_the_reply() {
    let d = Daemon::start();
    let out = d
        .cli(&["run", "-s", "save", "--url", &page("<p>here"), "--save", "missing/test.json", "read", "p"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(reply["ok"], true);
    assert_eq!(reply["steps"][0]["read"], "here");
    assert!(reply["save_error"].is_string(), "{reply}");
}

#[test]
fn replay_failure_says_what_was_seen() {
    let d = Daemon::start();
    d.fixture("wrong", &page("<p>left &amp; right"), json!([{"expect":{"css":"p"},"text":"<wrong>"}]));
    let row = &d.replay(&["wrong", "--junit", "ci.xml"], false)[0];
    let error = &row["error"];
    assert_eq!(error["observed"], "left & right");
    assert_eq!(error["expected"], "<wrong>");
    assert_eq!(error["step"], 0);
    assert!(error.get("action").is_none() && row.get("view").is_none());
    assert!(row.to_string().len() < 4096);
    let xml = std::fs::read_to_string(d.1.path().join("ci.xml")).unwrap();
    assert!(xml.contains("left &amp; right") && xml.contains("&lt;wrong&gt;"));
}

fn private_fill_failure(target: &str, later: Option<Value>) {
    let d = Daemon::start();
    let url = page("<input><p>here");
    let secret = "planted-fill-marker";
    let mut steps = vec![json!({"fill":{"css":target},"value":secret})];
    steps.extend(later);
    let reply = d.client().ask(json!({"session":"private","url":url,"steps":steps,"deadline_ms":3000}));
    d.fixture("private", &url, json!(steps));
    let row = &d.replay(&["private", "--junit", "ci.xml"], false)[0];
    let xml = std::fs::read_to_string(d.1.path().join("ci.xml")).unwrap();
    for result in [&reply, row] {
        assert_eq!(result["error"]["step"], steps.len() - 1);
        assert!(!result.to_string().contains(secret));
    }
    assert!(row["error"].get("action").is_none());
    assert!(!xml.contains(secret));
}

#[test]
fn private_at_fill() {
    private_fill_failure("p", None);
}

#[test]
fn private_at_click() {
    private_fill_failure("input", Some(json!({"click":{"css":"#missing"}})));
}

#[test]
fn private_at_expect() {
    private_fill_failure("input", Some(json!({"expect":{"css":"p"},"text":"wrong"})));
}
