use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    process::Command,
    thread,
};

#[test]
fn only_a_finished_request_after_the_edit_proves_the_open_page() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_agenttabs"))
            .current_dir(dir.path())
            .env("AGENTTABS_DIR", dir.path())
            .args(args)
            .output()
            .unwrap()
    };
    std::fs::create_dir(dir.path().join("src")).unwrap();
    for name in ["app.js", "bad.js", "bare.js", "image.png"] {
        std::fs::write(dir.path().join("src").join(name), "").unwrap();
    }
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.local_addr().unwrap());
    let file = dir.path().join("src/app.js");
    thread::spawn(move || {
        for mut conn in server.incoming().flatten() {
            let mut input = BufReader::new(&conn);
            let mut line = String::new();
            input.read_line(&mut line).unwrap();
            let (status, mime, body) = if line.starts_with("GET / ") {
                (
                    "200 OK",
                    "text/html",
                    "<p>Saved Ada</p><script src='/src/app.js?t=1'></script><script src='/src/bad.js'></script><script src='/bare.js'></script><img src='/src/image.png'>
                    <button onclick=\"const r=new XMLHttpRequest();r.open('GET','/edit',false);r.send()\">Edit</button>
                    <a href='/'>Reload</a>",
                )
            } else if line.starts_with("GET /edit ") {
                std::fs::write(&file, "again").unwrap();
                ("200 OK", "text/plain", "")
            } else if line.contains("bad.js") {
                ("500 Broken", "text/javascript", "")
            } else {
                ("200 OK", "text/javascript", "void 0")
            };
            let _ = write!(
                conn,
                "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
        }
    });
    let open = cli(&["run", "-s", "team", "--url", &url, "expect", "p", "Saved Ada"]);
    let check = |name| cli(&["run", "-s", "team", "--deadline", "400", "--changed", name, "expect", "p", "Saved Ada"]);
    let fresh = check("src/app.js");
    let broken = check("src/bad.js");
    let bare = check("src/bare.js");
    let image = check("src/image.png");
    let race = cli(&["run", "-s", "team", "--changed", "src/app.js", "click", "button", "expect", "p"]);
    std::fs::write(dir.path().join("src/app.js"), "new").unwrap();
    let stale = check("src/app.js");
    let missing = check("src/missing.js");
    cli(&["run", "-s", "team", "click", "a", "expect", "p"]);
    let reload = check("src/app.js");
    cli(&["stop"]);
    assert!(open.status.success(), "{open:?}");
    assert!(fresh.status.success(), "{fresh:?}");
    let reply = |o: std::process::Output| serde_json::from_slice::<Value>(&o.stdout).unwrap();
    assert_eq!(reply(fresh)["changed"]["url"], format!("{url}/src/app.js"));
    let failure = reply(broken);
    assert_eq!(failure["error"]["status"], 500, "{failure}");
    assert!(failure["view"].is_object());
    for o in [bare, image, stale] {
        assert_eq!(reply(o)["error"]["kind"], "change_unseen");
    }
    assert_eq!(missing.status.code(), Some(2));
    assert_eq!(reply(race)["error"]["kind"], "changed_again");
    let lost = reply(reload);
    assert_eq!(lost["reloaded"], true, "{lost}");
    assert_eq!(lost["ok"], false);
}
