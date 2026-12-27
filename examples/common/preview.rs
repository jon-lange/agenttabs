use super::*;
use sha2::{Digest, Sha256};
use std::{
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

const FILES: [&str; 3] = ["index.html", "app.css", "app.js"];
struct Build {
    files: [String; 3],
    id: String,
}
fn load(root: &Path) -> Build {
    let files = FILES.map(|f| fs::read_to_string(root.join(f)).unwrap());
    let id = format!("{:x}", Sha256::digest(files.concat()))[..12].into();
    Build { files, id }
}
pub fn build_id(root: &Path) -> String {
    load(root).id
}
pub fn copy_app(root: &Path) {
    fs::create_dir(root).unwrap();
    for f in FILES {
        fs::copy(Path::new(APP).join(f), root.join(f)).unwrap();
    }
}
struct State {
    root: PathBuf,
    delay: Duration,
    people: Mutex<Vec<String>>,
    frozen: std::sync::OnceLock<Build>,
    stopped: AtomicBool,
}
pub struct Preview {
    pub url: String,
    state: Arc<State>,
}
impl Preview {
    pub fn new(root: impl Into<PathBuf>, delay: Duration) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let state = Arc::new(State {
            root: root.into(),
            delay,
            people: Mutex::default(),
            frozen: Default::default(),
            stopped: false.into(),
        });
        let server = state.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if server.stopped.load(Ordering::Relaxed) {
                    break;
                }
                let s = server.clone();
                thread::spawn(move || {
                    let _ = s.handle(stream);
                });
            }
        });
        Self { url, state }
    }
    pub fn freeze(&self) {
        self.state.frozen.get_or_init(|| load(&self.state.root));
    }
    pub fn people(&self) -> Vec<String> {
        self.state.people.lock().unwrap().clone()
    }
}
impl Drop for Preview {
    fn drop(&mut self) {
        self.state.stopped.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.url[7..].trim_end_matches('/'));
    }
}
impl State {
    fn handle(&self, mut stream: TcpStream) -> std::io::Result<()> {
        let mut input = BufReader::new(&stream);
        let mut request = String::new();
        input.read_line(&mut request)?;
        let mut size = 0;
        for line in input.by_ref().lines() {
            let line = line?;
            if line.is_empty() {
                break;
            }
            if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                size = n.trim().parse().unwrap_or(0);
            }
        }
        let path = request.split_whitespace().nth(1).unwrap_or("").split('?').next().unwrap();
        let (body, mime) = if request.starts_with("POST ") {
            let mut name = String::new();
            input.take(size).read_to_string(&mut name)?;
            thread::sleep(self.delay);
            self.people.lock().unwrap().push(name);
            ("{}".into(), "application/json")
        } else if path == "/api/people" {
            (json!(*self.people.lock().unwrap()).to_string(), "application/json")
        } else if path == "/events" {
            let mut seen = build_id(&self.root);
            stream.write_all(b"HTTP/1.0 200 OK\r\nContent-Type: text/event-stream\r\n\r\n")?;
            loop {
                thread::sleep(ms(50));
                if self.stopped.load(Ordering::Relaxed) {
                    return Ok(());
                }
                if self.frozen.get().is_none() {
                    let now = build_id(&self.root);
                    if now != seen {
                        seen = now;
                        stream.write_all(b"data: changed\n\n")?;
                    }
                }
            }
        } else {
            let file = if path == "/" { "index.html" } else { path.trim_start_matches('/') };
            let Some(i) = FILES.iter().position(|&f| f == file) else {
                return stream.write_all(b"HTTP/1.0 404 Not Found\r\n\r\n");
            };
            let current;
            let build = match self.frozen.get() {
                Some(b) => b,
                None => {
                    current = load(&self.root);
                    &current
                }
            };
            (build.files[i].replace("__BUILD__", &build.id), ["text/html", "text/css", "text/javascript"][i])
        };
        write!(
            stream,
            "HTTP/1.0 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\r\n{body}",
            body.len()
        )
    }
}
