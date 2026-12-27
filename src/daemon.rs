use crate::{Engine, Error, Options, Result};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    os::fd::{AsFd, OwnedFd},
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt},
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const MAX_LINE: u64 = 256 * 1024;
const MAX_WAITING: usize = 32;

pub fn home() -> Result<PathBuf> {
    if let Some(d) = env::var_os("AGENTTABS_DIR") {
        return Ok(d.into());
    }
    let home = env::var_os("HOME").ok_or_else(|| Error::new("setup", "HOME is not set; set AGENTTABS_DIR"))?;
    Ok(Path::new(&home).join(".agenttabs"))
}

pub fn find_browser() -> Result<PathBuf> {
    let missing = || {
        Error::new(
            "setup",
            "no executable Chromium found. On Apple silicon, run these from the AgentTabs checkout:\nscripts/chromium.sh\nexport AGENTTABS_BROWSER=\"$PWD/target/chrome-headless-shell-mac-arm64/chrome-headless-shell\"",
        )
    };
    let executable = |p: &PathBuf| p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    if let Some(p) = env::var_os("AGENTTABS_BROWSER") {
        return fs::canonicalize(p).ok().filter(executable).ok_or_else(missing);
    }
    let mut found = Vec::new();
    if let Some(home) = env::var_os("HOME") {
        for cache in ["Library/Caches/ms-playwright", ".cache/ms-playwright"] {
            for shell in fs::read_dir(Path::new(&home).join(cache)).into_iter().flatten().flatten() {
                if shell.file_name().to_string_lossy().starts_with("chromium_headless_shell-") {
                    found.extend(
                        fs::read_dir(shell.path())
                            .into_iter()
                            .flatten()
                            .flatten()
                            .map(|d| d.path().join("chrome-headless-shell")),
                    );
                }
            }
        }
    }
    found.sort();
    found.reverse();
    found.push("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into());
    for dir in env::split_paths(&env::var_os("PATH").unwrap_or_default()) {
        found.extend(["chrome-headless-shell", "chromium", "google-chrome"].map(|n| dir.join(n)));
    }
    found.into_iter().find(executable).ok_or_else(missing)
}

fn starter() -> Option<fs::File> {
    env::var_os("AGENTTABS_NOTIFY_READY")?;
    std::io::stdout().as_fd().try_clone_to_owned().ok().map(fs::File::from)
}

fn tell_the_starter() -> std::io::Result<()> {
    starter().map_or(Ok(()), |mut s| s.write_all(b"R"))
}

pub fn serve(dir: &Path, idle_exit: Duration, idle_session: Duration) -> Result<()> {
    let release_after = env::var("AGENTTABS_PARK_S").ok().and_then(|n| n.parse().ok()).map(Duration::from_secs);
    let check_every = release_after.map_or(Duration::from_secs(5), |t| t / 4);
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    let startup = fs::File::create(dir.join("startup.lock"))?;
    let waiting = Arc::new(AtomicBool::new(true));
    let still_waiting = waiting.clone();
    thread::spawn(move || {
        let gave_up = starter().is_some_and(|mut s| matches!(s.read(&mut [0]), Ok(0)));
        if gave_up && still_waiting.swap(false, Ordering::Relaxed) {
            std::process::exit(3);
        }
    });
    startup.lock()?;
    let directory_lock = fs::File::create(dir.join("lock"))?;
    let socket = dir.join("run.sock");
    if directory_lock.try_lock().is_err() {
        if greeted(&socket).is_ok() {
            tell_the_starter()?;
            return Err(Error::new("already_running", "another agenttabs daemon owns this directory"));
        }
        directory_lock.lock()?;
    }
    waiting.store(false, Ordering::Relaxed);
    let _ = fs::remove_file(&socket);
    let active = env::var("AGENTTABS_ACTIVE")
        .ok()
        .and_then(|n| n.parse().ok())
        .filter(|n| *n > 0)
        .unwrap_or_else(|| thread::available_parallelism().map_or(4, usize::from));
    let engine = Arc::new(Engine::new(Options { browser: find_browser()?, dir: dir.into(), active }));
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    drop(startup);
    tell_the_starter()?;
    let (clients, stop) = (Arc::new(Mutex::new((0usize, Instant::now()))), Arc::new(AtomicBool::new(false)));
    let watch = {
        let (engine, clients, stop, socket) = (engine.clone(), clients.clone(), stop.clone(), socket.clone());
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                thread::park_timeout(check_every.clamp(Duration::from_millis(500), Duration::from_secs(5)));
                if let Some(idle) = release_after {
                    engine.park(idle);
                }
                engine.sweep(idle_session);
                let (connected, last_used) = &mut *crate::recover(&clients);
                if *connected > 0 || engine.session_count() > 0 {
                    *last_used = Instant::now();
                } else if last_used.elapsed() > idle_exit {
                    stop.store(true, Ordering::Relaxed);
                }
            }
            let _ = UnixStream::connect(socket);
        })
    };
    let (answering, all_answered) = mpsc::channel::<()>();
    let mut open: Vec<Weak<UnixStream>> = Vec::new();
    for conn in listener.incoming() {
        let mut connected = crate::recover(&clients);
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let Ok(conn) = conn else { continue };
        connected.0 += 1;
        drop(connected);
        let (conn, answering) = (Arc::new(conn), answering.clone());
        open.retain(|c| c.strong_count() > 0);
        open.push(Arc::downgrade(&conn));
        let (engine, clients, stop, watch) = (engine.clone(), clients.clone(), stop.clone(), watch.thread().clone());
        thread::Builder::new().stack_size(256 * 1024).spawn(move || {
            let _ = client(&engine, &conn, &stop);
            drop(answering);
            let (connected, last_used) = &mut *crate::recover(&clients);
            (*connected, *last_used) = (*connected - 1, Instant::now());
            if stop.load(Ordering::Relaxed) {
                watch.unpark();
            }
        })?;
    }
    let _ = fs::remove_file(&socket);
    engine.shutdown();
    drop(answering);
    for conn in open.iter().filter_map(Weak::upgrade) {
        let _ = conn.shutdown(std::net::Shutdown::Read);
    }
    let _ = all_answered.recv_timeout(Duration::from_secs(2));
    Ok(())
}

type Running = Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>;

fn send(out: &Mutex<UnixStream>, v: &Value) -> Result<()> {
    let mut stream = out.lock()?;
    writeln!(stream, "{v}")?;
    Ok(())
}

fn send_background(out: &Mutex<UnixStream>, reply: &Value) {
    if let Err(error) = send(out, reply) {
        eprintln!("cannot send daemon reply: {error}");
        if let Err(error) = crate::recover(out).shutdown(std::net::Shutdown::Both) {
            eprintln!("cannot close client connection: {error}");
        }
    }
}

fn client(engine: &Arc<Engine>, conn: &UnixStream, stop: &AtomicBool) -> Result<()> {
    let out = Arc::new(Mutex::new(conn.try_clone()?));
    out.lock()?.set_write_timeout(Some(Duration::from_secs(10)))?;
    thread::scope(|answers| serve_client(answers, engine, conn, out.clone(), stop))?;
    if stop.load(Ordering::Relaxed) {
        let last = Error::new("stopping", "the daemon is stopping; nothing after its last answer was done");
        send(&out, &json!({"ok": false, "error": last.to_json()}))?;
    }
    Ok(())
}

fn serve_client<'a>(
    answers: &'a thread::Scope<'a, '_>,
    engine: &Arc<Engine>,
    conn: &UnixStream,
    out: Arc<Mutex<UnixStream>>,
    stop: &AtomicBool,
) -> Result<()> {
    let mut input = BufReader::with_capacity(4096, conn);
    let running = Running::default();
    let mut owned = HashSet::new();

    loop {
        let mut line = Vec::new();
        match input.by_ref().take(MAX_LINE).read_until(b'\n', &mut line) {
            Ok(n) if n > 0 && line.ends_with(b"\n") => {}
            _ => break,
        }
        let req: Value = match serde_json::from_slice(&line) {
            Ok(v) => v,
            Err(e) => {
                send(&out, &json!({"ok": false, "error": Error::new("bad_request", e.to_string()).to_json()}))?;
                continue;
            }
        };
        let id = req["id"].to_string();
        match req["op"].as_str().unwrap_or("run") {
            "run" => {
                let cancel = Arc::new(AtomicBool::new(false));
                {
                    let mut r = crate::recover(&running);
                    if r.len() >= MAX_WAITING || r.contains_key(&id) {
                        let e = Error::new("busy", "too many requests in flight on this connection, or a repeated id");
                        send(&out, &json!({"id": req["id"], "ok": false, "error": e.to_json()}))?;
                        continue;
                    }
                    r.insert(id.clone(), cancel.clone());
                }
                if req["ephemeral"] == true
                    && let Some(s) = req["session"].as_str()
                    && !owned.contains(s)
                {
                    if !engine.claim(s) {
                        crate::recover(&running).remove(&id);
                        let e = Error::new("session_taken", "another client already uses this session name");
                        send(&out, &json!({"id": req["id"], "ok": false, "error": e.to_json()}))?;
                        continue;
                    }
                    owned.insert(s.to_owned());
                }
                let (engine, out, running) = (engine.clone(), out.clone(), running.clone());
                thread::Builder::new().stack_size(512 * 1024).spawn_scoped(answers, move || {
                    let reply = engine.run(&req, &cancel);
                    crate::recover(&running).remove(&id);
                    send_background(&out, &reply);
                })?;
            }
            "hello" => send(&out, &json!({"id": req["id"], "ok": true}))?,
            "cancel" => {
                let found =
                    crate::recover(&running).get(&req["target"].to_string()).map(|c| c.store(true, Ordering::Relaxed));
                send(&out, &json!({"id": req["id"], "ok": found.is_some()}))?;
            }
            "close" => {
                let (engine, out) = (engine.clone(), out.clone());
                let name = req["session"].as_str().unwrap_or("").to_owned();
                owned.remove(&name);
                thread::Builder::new().stack_size(256 * 1024).spawn_scoped(answers, move || {
                    let ok = engine.close(&name);
                    send_background(&out, &json!({"id": req["id"], "ok": ok}));
                })?;
            }
            "status" => {
                let mut v = engine.status();
                v["id"] = req["id"].clone();
                v["pid"] = json!(std::process::id());
                send(&out, &v)?;
            }
            "stop" => {
                stop.store(true, Ordering::Relaxed);
                send(&out, &json!({"id": req["id"], "ok": true}))?;
                break;
            }
            op => send(
                &out,
                &json!({"id": req["id"], "ok": false, "error": Error::new("bad_request", format!("unknown op {op}")).to_json()}),
            )?,
        }
    }
    for c in crate::recover(&running).values() {
        c.store(true, Ordering::Relaxed);
    }
    for s in owned {
        engine.close(&s);
    }
    Ok(())
}

pub fn greeted(socket: &Path) -> Result<UnixStream> {
    let conn = UnixStream::connect(socket)?;
    ask(&conn, &json!({"op": "hello"}))?;
    Ok(conn)
}

pub fn connect(dir: &Path) -> Result<UnixStream> {
    let socket = dir.join("run.sock");
    let end = Instant::now() + Duration::from_secs(10);
    let mut started = Ok(());
    loop {
        let refused = match greeted(&socket) {
            Ok(c) => return Ok(c),
            Err(e) => started.err().or_else(|| (Instant::now() >= end).then_some(e)),
        };
        if let Some(Error { message, .. }) = refused {
            let log = dir.join("daemon.log");
            return Err(Error::new("daemon", format!("the daemon did not start ({message}); see {}", log.display())));
        }
        find_browser()?;
        started = start(dir, end);
    }
}

fn start(dir: &Path, end: Instant) -> Result<()> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let log = fs::File::create(dir.join("daemon.log"))?;
    let (mut ready, notify) = UnixStream::pair()?;
    let left = end.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
    ready.set_read_timeout(Some(left))?;
    Command::new(env::current_exe()?)
        .arg("daemon")
        .env("AGENTTABS_DIR", dir)
        .stdin(Stdio::null())
        .env("AGENTTABS_NOTIFY_READY", "1")
        .stdout(OwnedFd::from(notify))
        .stderr(log)
        .process_group(0)
        .spawn()?;
    match ready.read(&mut [0])? {
        0 => Err(Error::new("daemon", "it ended before it was ready")),
        _ => Ok(()),
    }
}

pub fn ask(conn: &UnixStream, req: &Value) -> Result<Value> {
    let _ = writeln!(&*conn, "{req}");
    let mut line = String::new();
    BufReader::new(conn).read_line(&mut line)?;
    serde_json::from_str(&line).map_err(|_| {
        Error::new("daemon", "the daemon closed the connection without an answer, so what it did is unknown")
    })
}
