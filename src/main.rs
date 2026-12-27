#![forbid(unsafe_code)]
use agenttabs::{Error, Result, daemon, suite};
use serde_json::{Value, json};
use std::{env, io, path::Path, process::ExitCode, thread, time::Duration};

const USAGE: &str = "\
agenttabs run -s SESSION [options] STEP...   open, act and verify in one call
  --url URL          open this page first
  --build ID         require <meta name=build content=ID> on screen before acting
  --changed FILE     wait until the open page has loaded this edited script or style; only expect and read
  --deadline MS      for the whole call, queue included (default 10000)
  --shot region|view|failure|none   evidence for each expect (default region)
  --view             also return controls, text and references
  --save FILE        keep the passing steps as a test
 steps:  fill LOCATOR TEXT | click LOCATOR | press KEY | read LOCATOR
         expect LOCATOR [TEXT] | contains LOCATOR TEXT | gone LOCATOR
agenttabs see -s SESSION [--url URL] [--shot view]   what is on screen now
agenttabs test FILE|DIR... [--url URL] [--build ID] [--jobs N] [--seed N] [--junit FILE]
agenttabs close -s SESSION | status | stop | daemon
agenttabs rpc                         JSON lines on stdin and stdout, for long-lived clients

 locators: 'role=button[Save]'  'label=Name'  'text=Saved'  'ref=ab12c-3'  '#any .css'
 AGENTTABS_PARK_S=N   put a page away after N idle seconds to save memory; it must then be opened again
 exit codes: 0 passed, 1 failed, 2 wrong usage, 3 browser, daemon or save error";

fn usage(m: impl Into<String>) -> Error {
    Error::new("usage", m)
}

fn locator(s: &str) -> Value {
    match s.split_once('=') {
        Some(("role", r)) => match r.strip_suffix(']').and_then(|r| r.split_once('[')) {
            Some((role, name)) => json!({"role": role, "name": name}),
            None => json!({"role": r}),
        },
        Some((k @ ("label" | "text" | "ref" | "css"), v)) => json!({k: v}),
        _ => json!({"css": s}),
    }
}

const VERBS: [&str; 7] = ["fill", "click", "press", "read", "expect", "contains", "gone"];

fn steps(words: &[String]) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    let mut it = words.iter().peekable();
    while let Some(verb) = it.next() {
        let mut arg = |what: &str| it.next().cloned().ok_or_else(|| usage(format!("{verb} needs {what}")));
        out.push(match verb.as_str() {
            "fill" => json!({"fill": locator(&arg("a locator")?), "value": arg("text")?}),
            "click" | "read" => json!({verb: locator(&arg("a locator")?)}),
            "press" => json!({"press": arg("a key")?}),
            "contains" => json!({"expect": locator(&arg("a locator")?), "text": arg("text")?, "contains": true}),
            "gone" => json!({"expect": locator(&arg("a locator")?), "gone": true}),
            "expect" => {
                let mut s = json!({"expect": locator(&arg("a locator")?)});
                if let Some(t) = it.next_if(|w| !VERBS.contains(&w.as_str())) {
                    s["text"] = json!(t);
                }
                s
            }
            _ => return Err(usage(format!("unknown step {verb}"))),
        });
    }
    Ok(out)
}

fn request(args: &[String]) -> Result<(Value, Option<String>)> {
    let mut req = json!({"id": 1});
    let (mut save, mut words) = (None, Vec::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().cloned().ok_or_else(|| usage(format!("missing value for {a}")));
        match a.as_str() {
            "-s" | "--session" => req["session"] = json!(value()?),
            "--url" => req["url"] = json!(value()?),
            "--build" => req["build"] = json!(value()?),
            "--changed" => {
                let path = Path::new(&value()?).canonicalize().map_err(|e| usage(format!("--changed: {e}")))?;
                let file = path
                    .strip_prefix(env::current_dir()?)
                    .map_err(|_| usage("--changed must be inside the working directory"))?;
                let ns = agenttabs::change::stamp(&path)?;
                req["changed"] = json!({"path":path,"file":file,"mtime_ns":ns});
            }
            "--shot" => req["shot"] = json!(value()?),
            "--deadline" => {
                req["deadline_ms"] = json!(value()?.parse::<u64>().map_err(|_| usage("--deadline takes milliseconds"))?)
            }
            "--view" => req["view"] = json!(true),
            "--save" => save = Some(value()?),
            w if w.starts_with("--") => return Err(usage(format!("unknown option {w}"))),
            _ => words.push(a.clone()),
        }
    }
    if !words.is_empty() {
        req["steps"] = json!(steps(&words)?);
    }
    Ok((req, save))
}

fn show(reply: &Value) -> bool {
    println!("{reply}");
    reply["ok"] == true
}

fn main_inner() -> Result<bool> {
    let args: Vec<String> = env::args().skip(1).collect();
    let (cmd, rest) = args.split_first().ok_or_else(|| usage("a command is required"))?;
    let dir = daemon::home()?;
    match cmd.as_str() {
        "daemon" => daemon::serve(&dir, Duration::from_secs(300), Duration::from_secs(1800)).map(|()| true),
        "run" | "see" => {
            let (mut req, save) = request(rest)?;
            if cmd == "see" {
                req["view"] = json!(true);
            }
            let mut reply = daemon::ask(&daemon::connect(&dir)?, &req)?;
            if reply["ok"] == true
                && let Some(path) = save
                && let Err(e) = suite::save_with_evidence(&req, &reply, Path::new(&path))
            {
                reply["save_error"] = json!(e.message);
                show(&reply);
                return Err(e);
            }
            Ok(show(&reply))
        }
        "test" => suite::run(&dir, rest),
        "close" | "status" | "stop" => {
            let mut req = request(rest)?.0;
            req["op"] = json!(cmd);
            let Ok(conn) = std::os::unix::net::UnixStream::connect(dir.join("run.sock")) else {
                println!("{}", json!({"ok": true, "running": false}));
                return Ok(true);
            };
            Ok(show(&daemon::ask(&conn, &req)?))
        }
        "rpc" => {
            let conn = daemon::connect(&dir)?;
            let mut to = conn.try_clone()?;
            thread::spawn(move || {
                let _ = io::copy(&mut io::stdin().lock(), &mut to);
                let _ = to.shutdown(std::net::Shutdown::Write);
            });
            io::copy(&mut &conn, &mut io::stdout())?;
            Ok(true)
        }
        "help" | "--help" | "-h" => {
            println!("{USAGE}");
            Ok(true)
        }
        _ => Err(usage(format!("unknown command {cmd}\n{USAGE}"))),
    }
}

fn main() -> ExitCode {
    match main_inner() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("agenttabs: {}", e.message);
            ExitCode::from(match e.kind.as_str() {
                "usage" | "bad_test" => 2,
                _ => 3,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_read_like_a_sentence() {
        let w: Vec<String> =
            ["fill", "label=Name", "Ada", "click", "role=button[Save it]", "expect", "#r", "saved", "gone", "text=x=y"]
                .map(Into::into)
                .into();
        assert_eq!(
            json!(steps(&w).unwrap()),
            json!([
            {"fill": {"label": "Name"}, "value": "Ada"}, {"click": {"role": "button", "name": "Save it"}},
            {"expect": {"css": "#r"}, "text": "saved"}, {"expect": {"text": "x=y"}, "gone": true}])
        );
        assert!(steps(&["fill".into(), "x".into()]).is_err());
    }
}
