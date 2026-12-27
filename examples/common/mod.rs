pub mod meter;
mod preview;
pub use preview::*;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub const BUG: &str = "\n#toast { height: 6px; padding-block: 0; overflow: hidden; }\n";
pub fn binary_built_beside_this_example() -> String {
    let example = std::env::current_exe().unwrap();
    example.parent().unwrap().with_file_name("agenttabs").to_str().unwrap().into()
}
pub const APP: &str = "demo/app";
pub fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}
pub fn output(program: &str, args: &[&str]) -> String {
    let out = Command::new(program).args(args).output().unwrap();
    assert!(out.status.success(), "{program} failed");
    String::from_utf8(out.stdout).unwrap().trim().into()
}
pub fn ink_rows(path: &str) -> Result<usize, Box<dyn std::error::Error>> {
    let mut reader = png::Decoder::new(BufReader::new(fs::File::open(path)?)).read_info()?;
    let mut pixels = vec![0; reader.output_buffer_size().ok_or("oversized PNG")?];
    let frame = reader.next_frame(&mut pixels)?;
    let channels = match frame.color_type {
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        _ => return Err("expected RGB or RGBA".into()),
    };
    Ok(pixels[..frame.buffer_size()]
        .chunks_exact(frame.line_size)
        .filter(|row| row.chunks_exact(channels).any(|p| p[0] < 90 && p[1] > p[0] + 25))
        .count())
}
pub struct Rng(pub rand_mt::Mt);
impl Rng {
    pub fn new(seed: u64) -> Self {
        let key = [seed as u32, (seed >> 32) as u32];
        Self(rand_mt::Mt::new_with_key(key.into_iter().take(if key[1] == 0 { 1 } else { 2 })))
    }
    pub fn unit(&mut self) -> f64 {
        let a = self.0.next_u32() >> 5;
        let b = self.0.next_u32() >> 6;
        (a as f64 * 67108864. + b as f64) / 9007199254740992.
    }
    pub fn name(&mut self, len: usize) -> String {
        let letters = b"ABDEGHKLMNRSTUVabdeghknopqrstuvy";
        (0..len).map(|_| letters[(self.unit() * letters.len() as f64) as usize] as char).collect()
    }
}
pub fn build_cli() {
    assert!(Command::new("cargo").args(["build", "--release", "--locked", "--quiet"]).status().unwrap().success());
}

pub struct Daemon {
    pub dir: tempfile::TempDir,
    pub child: Child,
    bin: String,
}
impl Daemon {
    pub fn start(bin: &str, park: Option<&str>) -> Self {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let mut cmd = Command::new(bin);
        if let Some(browser) = env::var_os("AGENTTABS_BROWSER") {
            cmd.env("AGENTTABS_BROWSER", fs::canonicalize(browser).unwrap());
        }
        if let Some(p) = park {
            cmd.env("AGENTTABS_PARK_S", p);
        }
        let child =
            cmd.process_group(0).arg("daemon").env("AGENTTABS_DIR", dir.path()).stderr(Stdio::null()).spawn().unwrap();
        let mut daemon = Self { dir, child, bin: bin.into() };
        let start = Instant::now();
        while !daemon.dir.path().join("run.sock").exists() {
            assert!(
                daemon.child.try_wait().unwrap().is_none() && start.elapsed() < ms(10000),
                "daemon failed to start"
            );
            thread::sleep(ms(10));
        }
        daemon
    }
}
impl Drop for Daemon {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            self.stop();
        }
    }
}
impl Daemon {
    pub fn stop(&mut self) -> bool {
        let _ = Command::new(&self.bin).env("AGENTTABS_DIR", self.dir.path()).arg("stop").output();
        let start = Instant::now();
        while let Ok(None) = self.child.try_wait() {
            if start.elapsed() > ms(40000) {
                let _ = self.child.kill();
                let _ = self.child.wait();
                return false;
            }
            thread::sleep(ms(10));
        }
        self.child.wait().is_ok_and(|status| status.success())
    }
}
pub fn args(skip: usize, mut defaults: Value) -> Value {
    let mut iter = env::args()
        .skip(skip)
        .flat_map(|arg| match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => vec![flag.to_owned(), value.to_owned()],
            _ => vec![arg],
        })
        .peekable();
    while let Some(flag) = iter.next() {
        if flag == "--help" || flag == "-h" {
            println!("Options and defaults {defaults}");
            std::process::exit(0)
        }
        let key = flag.strip_prefix("--").unwrap();
        let slot = defaults.get_mut(key).unwrap_or_else(|| panic!("unknown option {flag}"));
        *slot = match slot {
            Value::Bool(_) => json!(true),
            Value::Array(modes) => {
                let mut selected = vec![];
                while iter.peek().is_some_and(|v| !v.starts_with("--")) {
                    let mode = json!(iter.next().unwrap());
                    assert!(modes.contains(&mode));
                    selected.push(mode);
                }
                assert!(!selected.is_empty());
                json!(selected)
            }
            Value::String(_) => json!(iter.next().unwrap()),
            _ if matches!(key, "think" | "seconds" | "window") => json!(iter.next().unwrap().parse::<f64>().unwrap()),
            _ => json!(iter.next().unwrap().parse::<u64>().unwrap()),
        };
    }
    defaults
}
