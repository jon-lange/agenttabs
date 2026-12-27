use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

mod common;
use common::{PATIENCE, until};

struct Daemon(Child, tempfile::TempDir);

impl Daemon {
    fn start() -> Self {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        Self(launch(dir.path()), dir)
    }
    fn client(&self) -> Client {
        connected(self.1.path())
    }
    fn left(&mut self) {
        until("the end of the daemon", || self.0.try_wait().unwrap().is_some());
    }
}

fn launch(dir: &Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_agenttabs"))
        .arg("daemon")
        .env("AGENTTABS_ACTIVE", "2")
        .env("AGENTTABS_DIR", dir)
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn connected(dir: &Path) -> Client {
    let mut conn = None;
    until("a connection to the daemon", || {
        conn = UnixStream::connect(dir.join("run.sock")).ok();
        conn.is_some()
    });
    let conn = conn.unwrap();
    conn.set_read_timeout(Some(PATIENCE)).unwrap();
    Client(BufReader::new(conn))
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = self.0.kill();
            let _ = self.0.wait();
            return;
        }
        if self.0.try_wait().unwrap().is_none() {
            self.client().ask(json!({"op": "stop"}));
        }
        self.left();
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
    until("the start of the check", || d.client().ask(json!({"op": "status"}))["active"] == 1);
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
            lines.by_ref().map_while(Result::ok).take_while(|l| !l.is_empty()).for_each(drop);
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
    d.left();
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
    }
    assert!(!row.to_string().contains(secret));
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

const HOLDS_A_REQUEST: &str = "<p>here<script>fetch('/signal')</script>";

fn once(id: u64, url: &str, steps: Value) -> Value {
    json!({"id": id, "url": url, "steps": steps, "deadline_ms": 60000})
}

fn soon(mut request: Value) -> Value {
    request["deadline_ms"] = json!(1500);
    request
}

fn never() -> Value {
    json!([{"expect": {"css": "#never"}}])
}

type Signals = std::sync::mpsc::Receiver<std::net::TcpStream>;

fn opened(signals: &Signals) -> std::net::TcpStream {
    let page = signals.recv_timeout(Duration::from_secs(10)).unwrap();
    page.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    page
}

fn given_back(mut page: std::net::TcpStream) {
    use std::io::{ErrorKind, Read};
    match page.read(&mut [0]) {
        Ok(0) => {}
        Err(e) if e.kind() == ErrorKind::ConnectionReset => {}
        other => panic!("the page still holds its request: {other:?}"),
    }
}

impl Daemon {
    fn is_empty(&self) {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let status = self.client().ask(json!({"op": "status"}));
            assert_eq!(status["sessions"], json!([]));
            if status["active"] == 0 && status["queued"] == 0 {
                return;
            }
            assert!(Instant::now() < end, "{status}");
        }
    }
}

#[test]
fn a_check_without_a_session_gives_its_page_back_and_keeps_its_picture() {
    use std::os::unix::fs::PermissionsExt;
    let d = Daemon::start();
    let (url, signals) = signaling_page(HOLDS_A_REQUEST);
    let out = d.cli(&["run", "--url", &url, "--save", "once.json", "expect", "p", "here"]).output().unwrap();
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(out.status.success(), "{reply}");
    given_back(opened(&signals));
    d.is_empty();
    assert!(reply["page"].as_str().unwrap().contains("given back"), "{reply}");
    let shot = Path::new(reply["steps"][0]["shot"].as_str().unwrap());
    assert_eq!(std::fs::read(shot).unwrap(), std::fs::read(d.1.path().join("once.json.0.png")).unwrap());
    for private in [shot, shot.parent().unwrap(), shot.parent().unwrap().parent().unwrap()] {
        assert_eq!(private.metadata().unwrap().permissions().mode() & 0o077, 0, "{private:?}");
    }
    d.replay(&["once.json"], true);
}

#[test]
fn a_check_without_a_session_gives_its_page_back_on_every_way_out() {
    let d = Daemon::start();
    let (url, signals) = signaling_page(HOLDS_A_REQUEST);
    let mut a = d.client();

    let failed = a.ask(soon(once(1, &url, json!([{"expect": {"css": "p"}, "text": "gone"}]))));
    given_back(opened(&signals));
    assert_eq!(failed["error"]["kind"], "text_mismatch", "{failed}");
    let advice = failed["error"]["look_again"].as_str().unwrap();
    assert!(advice.contains("see -s NAME") && !advice.contains("repeat the call"), "{failed}");
    let shot = failed["error"]["shot"].as_str().or(failed["shot"].as_str());
    assert!(shot.is_some_and(|s| Path::new(s).is_file()), "{failed}");

    assert_eq!(a.ask(soon(once(2, &url, never())))["ok"], false);
    given_back(opened(&signals));

    a.send(once(3, &url, never()));
    let cancelled = opened(&signals);
    let during = d.client().ask(json!({"op": "status"}));
    assert_eq!((&during["active"], &during["sessions"]), (&json!(1), &json!([])));
    a.send(json!({"id": 4, "op": "cancel", "target": 3}));
    let replies = [a.reply(), a.reply()];
    assert!(replies.iter().any(|r| r["error"]["kind"] == "cancelled"), "{replies:?}");
    given_back(cancelled);

    let mut leaver = d.client();
    leaver.send(once(5, &url, never()));
    let left = opened(&signals);
    drop(leaver);
    given_back(left);
    d.is_empty();

    a.send(once(6, &url, never()));
    let crashed = opened(&signals);
    let pid = d.client().ask(json!({"op": "status"}))["browser_pid"].to_string();
    assert!(Command::new("kill").args(["-9", &pid]).status().unwrap().success());
    assert_eq!(a.reply()["error"]["kind"], "browser_crashed");
    given_back(crashed);

    assert_eq!(a.ask(once(7, &url, json!([{"read": {"css": "p"}}])))["ok"], true);
    given_back(opened(&signals));
    d.is_empty();
}

#[test]
fn a_stopped_daemon_takes_the_unnamed_pages_with_it() {
    let mut d = Daemon::start();
    let (url, signals) = signaling_page(HOLDS_A_REQUEST);
    let mut a = d.client();
    a.send(once(1, &url, never()));
    let held = opened(&signals);
    d.client().ask(json!({"op": "stop"}));
    d.left();
    given_back(held);
    assert_eq!(std::fs::read_dir(d.1.path().join("profiles")).unwrap().count(), 0);
}

#[test]
fn a_check_without_a_session_and_url_opens_nothing_and_says_what_to_pass() {
    let d = Daemon::start();
    for command in ["run", "see"] {
        let out = d.cli(&[command]).stderr(Stdio::piped()).output().unwrap();
        let said = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(2), "{said}");
        assert!(said.contains("--url") && said.contains("-s"), "{said}");
    }
    let mut a = d.client();
    assert_eq!(a.ask(json!({"steps": never()}))["error"]["kind"], "usage");
    let by_reference = a.ask(once(1, "http://127.0.0.1:1/", json!([{"click": {"ref": "abcde-1"}}])));
    assert_eq!(by_reference["error"]["kind"], "usage", "{by_reference}");
    assert!(by_reference["error"]["message"].as_str().unwrap().contains("-s SESSION without --url"), "{by_reference}");
    for session in [json!(null), json!(""), json!(7), json!("once 1")] {
        let reply = a.ask(json!({"session": session, "url": "http://127.0.0.1:1/"}));
        assert_eq!(reply["error"]["kind"], "bad_request", "{reply}");
    }
    assert!(a.ask(json!({"op": "status"}))["browser_pid"].is_null());
}

#[test]
fn checks_without_a_session_share_nothing_with_each_other_or_a_named_one() {
    let d = Daemon::start();
    let url = page(
        "<p></p><script>(async()=>{const seen=[document.cookie,localStorage.length,(await caches.keys()).length];
        document.cookie='mark=1;max-age=999';localStorage.mark=1;await caches.open('mark');
        document.querySelector('p').textContent='seen:'+seen})()</script>",
    );
    let mut a = d.client();
    let clean = json!([{"expect": {"css": "p"}, "text": "seen:,0,0"}]);
    let mut named = once(1, &url, clean.clone());
    named["session"] = json!("app");
    assert_eq!(a.ask(named.clone())["ok"], true);
    for id in 2..4 {
        let reply = a.ask(once(id, &url, clean.clone()));
        assert_eq!(reply["ok"], true, "{reply}");
    }
    named["steps"] = json!([{"expect": {"css": "p"}, "text": "seen:mark=1,1,1"}]);
    let kept = a.ask(named);
    assert_eq!(kept["ok"], true, "{kept}");
    assert!(kept.get("page").is_none(), "{kept}");
}

#[test]
fn a_view_without_a_session_hands_out_no_references() {
    let d = Daemon::start();
    let url = page("<button>Save</button><p>here");
    let mut a = d.client();
    let mut request = json!({"url": url, "view": true});
    let seen = a.ask(request.clone());
    assert_eq!(seen["view"]["controls"], json!([{"role": "button", "name": "Save"}]), "{seen}");
    let failed = a.ask(soon(once(1, &url, json!([{"expect": {"css": "p"}, "text": "gone"}]))));
    assert_eq!(failed["view"]["controls"], json!([{"role": "button", "name": "Save"}]), "{failed}");
    request["session"] = json!("app");
    assert!(a.ask(request)["view"]["controls"][0]["ref"].is_string());
    let help = String::from_utf8(d.cli(&["help"]).output().unwrap().stdout).unwrap();
    assert!(help.contains("controls and text, and with -s references"), "{help}");
}

#[test]
fn a_page_that_never_opened_has_nothing_to_look_at_again() {
    let d = Daemon::start();
    let refused = d.client().ask(once(1, "http://127.0.0.1:1/", never()));
    assert_eq!(refused["error"]["kind"], "navigation", "{refused}");
    assert!(refused["error"].get("look_again").is_none(), "{refused}");
}

#[test]
fn a_restarted_daemon_keeps_the_pictures_already_answered() {
    let first = Daemon::start();
    let url = page("<p>here");
    let mut a = first.client();
    let shot = |r: Value| std::path::PathBuf::from(r["steps"][0]["shot"].as_str().unwrap());
    let unnamed = shot(a.ask(once(1, &url, json!([{"expect": {"css": "p"}}]))));
    assert_eq!(a.ask(json!({"op": "stop"}))["ok"], true);
    let mut d = first;
    d.left();
    let before = std::fs::read(&unnamed).unwrap();
    d.0 = launch(d.1.path());
    let next = shot(d.client().ask(once(1, &url, json!([{"expect": {"css": "p"}}]))));
    assert_ne!(next, unnamed);
    assert_eq!(std::fs::read(&unnamed).unwrap(), before);
}

#[test]
fn a_daemon_waits_its_whole_idle_time_after_the_last_check() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let idle = Duration::from_secs(4);
    let (tx, stopped) = std::sync::mpsc::channel();
    let home = dir.path().to_owned();
    let daemon = std::thread::spawn(move || {
        agenttabs::daemon::serve(&home, idle, idle).unwrap();
        tx.send(()).unwrap();
    });
    let mut a = connected(dir.path());
    let mut check = once(1, &page("<p>here"), never());
    check["deadline_ms"] = json!(2000);
    assert_eq!(a.ask(check)["ok"], false);
    let answered = Instant::now();
    drop(a);
    assert!(stopped.recv_timeout(idle - answered.elapsed()).is_err(), "stopped {:?} after a check", answered.elapsed());
    connected(dir.path()).ask(json!({"op": "stop"}));
    daemon.join().unwrap();
}

#[test]
fn a_stalled_browser_does_not_hold_back_the_answer_of_an_unnamed_check() {
    let d = Daemon::start();
    let (url, signals) = signaling_page(HOLDS_A_REQUEST);
    let mut a = d.client();
    a.send(soon(once(1, &url, never())));
    let held = opened(&signals);
    let pid = d.client().ask(json!({"op": "status"}))["browser_pid"].to_string();
    let signal = |name: &str| assert!(Command::new("kill").args([name, &pid]).status().unwrap().success());
    signal("-STOP");
    let stalled = Instant::now();
    let reply = a.reply();
    let waited = stalled.elapsed();
    signal("-CONT");
    let kind = reply["error"]["kind"].as_str().unwrap();
    assert!(["deadline", "still_loading"].contains(&kind), "{reply}");
    assert!(waited < Duration::from_secs(10), "{waited:?}");
    given_back(held);
}

fn signal(name: &str, pid: &Value) -> bool {
    Command::new("kill").args([name, &pid.to_string()]).stderr(Stdio::null()).status().unwrap().success()
}

fn command(dir: &Path, args: &[&str]) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_agenttabs"));
    let out = cmd.env("AGENTTABS_DIR", dir).args(args).output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{args:?} was not answered: {said}"))
}

fn meets_a_leaving_daemon(idle: Duration, leave: impl FnOnce(&Path)) {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let home = dir.path().to_owned();
    let old = std::thread::spawn(move || agenttabs::daemon::serve(&home, idle, Duration::from_secs(60)).unwrap());
    let url = page("<p>here");
    let check = ["run", "--url", &url, "expect", "p", "here"];
    let mut a = connected(dir.path());
    assert_eq!(a.ask(once(1, &url, json!([{"read": {"css": "p"}}])))["ok"], true);
    let browser = a.ask(json!({"op": "status"}))["browser_pid"].clone();
    drop(a);
    assert!(signal("-STOP", &browser));
    leave(dir.path());
    until("the end of the old socket", || !dir.path().join("run.sock").exists());
    assert_eq!(command(dir.path(), &["status"])["running"], false);
    assert!(signal("-0", &browser), "the old browser was gone before the next command");
    let reply = command(dir.path(), &check);
    let only_one = !signal("-0", &browser);
    let next = command(dir.path(), &["status"]);
    command(dir.path(), &["stop"]);
    old.join().unwrap();
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(only_one, "two browsers shared a directory");
    assert_ne!(next["browser_pid"], browser, "{next}");
}

#[test]
fn a_command_that_meets_a_stopping_daemon_is_answered_by_the_next_one() {
    meets_a_leaving_daemon(Duration::from_secs(60), |dir| {
        assert_eq!(connected(dir).ask(json!({"op": "stop"}))["ok"], true);
    });
}

#[test]
fn a_command_that_meets_a_daemon_leaving_after_its_idle_time_is_answered_by_the_next_one() {
    meets_a_leaving_daemon(Duration::from_millis(10), |_| {});
}

#[test]
fn a_command_right_after_a_stop_works_every_time() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let url = page("<p>here");
    for _ in 0..4 {
        let reply = command(dir.path(), &["run", "--url", &url, "expect", "p", "here"]);
        assert_eq!(reply["ok"], true, "{reply}");
        assert_eq!(command(dir.path(), &["stop"])["ok"], true);
    }
}

#[test]
fn a_daemon_that_hangs_up_was_never_given_the_steps() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let leaving = std::os::unix::net::UnixListener::bind(dir.path().join("run.sock")).unwrap();
    let seen = std::thread::spawn(move || {
        let mut line = String::new();
        BufReader::new(leaving.accept().unwrap().0).read_line(&mut line).unwrap();
        line
    });
    let url = page("<p>here");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_agenttabs"));
    let out =
        cmd.env("AGENTTABS_DIR", dir.path()).args(["run", "--url", &url, "expect", "p", "here"]).output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    let sent = seen.join().unwrap();
    command(dir.path(), &["stop"]);
    assert!(!sent.contains("steps"), "a daemon that never answered got the steps: {sent}");
    assert!(out.status.success(), "{said}");
}

#[test]
fn a_stopping_daemon_starts_no_new_work() {
    let mut d = Daemon::start();
    let url = page("<p>here");
    let mut a = d.client();
    assert_eq!(a.ask(once(1, &url, json!([{"read": {"css": "p"}}])))["ok"], true);
    let browser = a.ask(json!({"op": "status"}))["browser_pid"].clone();
    assert!(signal("-STOP", &browser));
    d.client().ask(json!({"op": "stop"}));
    until("the end of the old socket", || !d.1.path().join("run.sock").exists());
    let refused = a.ask(once(2, &url, json!([{"read": {"css": "p"}}])));
    d.left();
    assert_eq!(refused["error"]["kind"], "stopping", "{refused}");
    assert!(refused["error"]["message"].as_str().unwrap().contains("nothing was done"), "{refused}");
}

#[test]
fn a_command_refused_by_a_stopping_daemon_goes_to_the_next_one() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let leaving = std::os::unix::net::UnixListener::bind(dir.path().join("run.sock")).unwrap();
    let old = std::thread::spawn(move || {
        let mut conn = Client(BufReader::new(leaving.accept().unwrap().0));
        assert_eq!(conn.reply()["op"], "hello");
        conn.send(json!({"ok": true}));
        assert!(conn.reply()["steps"].is_array());
        drop(leaving);
        conn.send(json!({"ok": false, "error": {"kind": "stopping", "message": "nothing was done"}}));
    });
    let reply = command(dir.path(), &["run", "--url", &page("<p>here"), "expect", "p", "here"]);
    command(dir.path(), &["stop"]);
    old.join().unwrap();
    assert_eq!(reply["ok"], true, "{reply}");
}

#[test]
fn a_large_step_on_a_stalled_browser_holds_nobody_back_and_costs_no_session() {
    let (d, url) = (Daemon::start(), page("<p>here"));
    let (mut a, mut b) = (d.client(), d.client());
    assert_eq!(a.ask(sees("large", &url))["ok"], true);
    assert_eq!(b.ask(sees("small", &url))["ok"], true);
    let browser = b.ask(json!({"op": "status"}))["browser_pid"].clone();
    let expects = |session: &str, text: &str| json!({"session": session, "deadline_ms": 600, "shot": "none", "steps": [{"expect": {"css": "p"}, "text": text}]});
    assert!(signal("-STOP", &browser));
    let start = Instant::now();
    a.send(expects("large", &"x".repeat(20_000)));
    until("the start of the large step", || b.ask(json!({"op": "status"}))["active"] == 1);
    b.send(expects("small", "here"));
    let kinds = [b.reply(), a.reply()].map(|r| r["error"]["kind"].clone());
    let took = start.elapsed();
    signal("-CONT", &browser);
    let after = [("small", b), ("large", a)].map(|(name, mut c)| c.ask(expects(name, "here"))["ok"].clone());
    assert!(took < Duration::from_secs(6), "answered after {took:?}: {kinds:?}");
    assert_eq!(kinds, ["deadline", "deadline"]);
    assert_eq!(after, [true, true], "a session was lost");
}

#[test]
fn a_run_that_reaches_a_daemon_without_a_browser_as_it_stops_is_answered() {
    let url = page("<p>here");
    for round in 0..12 {
        let mut d = Daemon::start();
        let (mut a, mut b) = (d.client(), d.client());
        assert_eq!(a.ask(json!({"op": "hello"}))["ok"], true);
        assert_eq!(b.ask(json!({"op": "hello"}))["ok"], true);
        b.send(json!({"op": "stop"}));
        let _ = writeln!(a.0.get_mut(), "{}", once(1, &url, json!([{"read": {"css": "p"}}])));
        let mut said = String::new();
        let _ = a.0.read_line(&mut said);
        d.left();
        let reply: Value = serde_json::from_str(&said).unwrap_or_else(|_| panic!("round {round}: no answer, {said:?}"));
        assert!(
            ["stopping", "cancelled"].iter().any(|k| reply["error"]["kind"] == *k) || reply["ok"] == true,
            "{reply}"
        );
    }
}

#[test]
fn a_command_starts_another_daemon_when_the_one_it_found_was_stopped_too() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let owned = std::fs::File::create(dir.path().join("lock")).unwrap();
    owned.lock().unwrap();
    let leaving = std::os::unix::net::UnixListener::bind(dir.path().join("run.sock")).unwrap();
    let old = std::thread::spawn(move || {
        for answers in [false, true, false] {
            let mut conn = Client(BufReader::new(leaving.accept().unwrap().0));
            assert_eq!(conn.reply()["op"], "hello");
            if answers {
                conn.send(json!({"ok": true}));
            }
        }
        drop((leaving, owned));
    });
    let reply = command(dir.path(), &["run", "--url", &page("<p>here"), "expect", "p", "here"]);
    command(dir.path(), &["stop"]);
    old.join().unwrap();
    assert_eq!(reply["ok"], true, "{reply}");
}

#[test]
fn a_daemon_that_waits_for_its_turn_leaves_with_the_command_that_started_it() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let owned = std::fs::File::create(dir.path().join("lock")).unwrap();
    owned.lock().unwrap();
    let startup = std::fs::File::create(dir.path().join("startup.lock")).unwrap();
    let waits = |expected: bool| {
        until(&format!("a daemon that waits: {expected}"), || {
            let waits = startup.try_lock().is_err();
            let _ = startup.unlock();
            waits == expected
        });
    };
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_agenttabs"));
    let mut gives_up =
        cmd.env("AGENTTABS_DIR", dir.path()).args(["run", "--url", "http://127.0.0.1:1/"]).spawn().unwrap();
    waits(true);
    gives_up.kill().unwrap();
    gives_up.wait().unwrap();
    waits(false);
}
