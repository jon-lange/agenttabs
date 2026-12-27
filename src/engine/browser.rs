use crate::{Error, Result, transport::Transport};
use serde_json::json;
use std::{
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, atomic::AtomicU64},
    thread,
    time::{Duration, Instant},
};
pub struct Options {
    pub browser: PathBuf,
    pub dir: PathBuf,
    pub active: usize,
}

pub(super) struct Browser {
    pub(super) context_requests: AtomicU64,
    pub(super) wire: Arc<Transport>,
    pub(super) child: Mutex<Child>,
    _profile: tempfile::TempDir,
}

impl Browser {
    pub(super) fn launch(opt: &Options) -> Result<Arc<Self>> {
        let root = opt.dir.join("profiles");
        let profile = crate::private::tempdir(&root, "browser-")?;
        let mut cmd = Command::new(&opt.browser);
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).args([
            "--headless",
            "--remote-debugging-pipe",
            "--no-startup-window",
            "--disable-dev-shm-usage",
            "--disable-background-networking",
            "--disable-component-update",
            "--disable-sync",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-extensions",
            "--enable-automation",
            "--mute-audio",
            "--hide-scrollbars",
            "--use-mock-keychain",
            "--password-store=basic",
            "--force-color-profile=srgb",
            "--force-device-scale-factor=1",
            "--window-size=1280,720",
        ]);
        cmd.args(std::env::var("AGENTTABS_BROWSER_ARGS").unwrap_or_default().split_whitespace());
        cmd.arg(format!("--user-data-dir={}", profile.path().display()));
        let (wire, child) = Transport::spawn(cmd).map_err(|e| Error::new("browser_start", e))?;
        let b =
            Arc::new(Self { context_requests: AtomicU64::new(1), wire, child: Mutex::new(child), _profile: profile });
        b.wire
            .post(None, "Browser.getVersion", json!({}))
            .and_then(|p| p.wait(Duration::from_secs(12)))
            .map_err(|e| Error::new("browser_start", e))?;
        Ok(b)
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.wire.post(None, "Browser.close", json!({})).map(|p| p.wait(Duration::from_secs(1)));
        let timeout = Duration::from_secs(2);
        let end = Instant::now() + timeout;
        self.wire.wait_for_disconnect(timeout);
        if let Err(e) = reap_with_deadline(&mut crate::recover(&self.child), end) {
            eprintln!("cannot reap browser: {e}");
        }
    }
}

fn reap_with_deadline(child: &mut Child, end: Instant) -> std::io::Result<()> {
    while child.try_wait()?.is_none() {
        let Some(left) = end.checked_duration_since(Instant::now()) else {
            child.kill()?;
            child.wait()?;
            break;
        };
        thread::park_timeout(left.min(Duration::from_millis(10)));
    }
    Ok(())
}
