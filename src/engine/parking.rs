use super::state::Run;
use super::state::{Parked, ms};
use crate::{Error, Result};
use serde_json::{Value, json};
use std::time::Instant;
impl Run<'_> {
    pub(super) fn park(&mut self) {
        let Ok(mut kept) = self.ask(|_| "__at.park()".into()) else { return };
        let Some(url) = kept["url"].as_str().filter(|u| u.starts_with("http")).map(str::to_owned) else { return };
        let problems =
            self.tabs.page.as_ref().map(|p| std::mem::take(&mut p.state.lock().problems)).unwrap_or_default();
        self.tabs.discard_page();
        self.tabs.parked =
            Some(Parked { url, digest: kept["digest"].take(), storage: kept["storage"].take(), problems });
    }

    pub(super) fn resume(&mut self, req: &Value, reply: &mut Value) -> Result<()> {
        let Some(parked) = self.tabs.parked.take() else { return Ok(()) };
        let t = Instant::now();
        self.open_tab()?;
        self.page()?.state.lock().problems = parked.problems;
        let script = if parked.storage.as_object().is_some_and(|s| !s.is_empty()) {
            let source = format!(
                "if (location.origin === new URL({}).origin) for (const [k, v] of Object.entries({})) sessionStorage.setItem(k, v)",
                json!(parked.url),
                parked.storage
            );
            Some(self.command("Page.addScriptToEvaluateOnNewDocument", json!({"source": source}))?)
        } else {
            None
        };
        let fresh = req["url"].as_str();
        self.goto(fresh.unwrap_or(&parked.url))?;
        if let Some(s) = script {
            self.command("Page.removeScriptToEvaluateOnNewDocument", s)?;
        }
        if fresh.is_some() {
            return Ok(());
        }
        let same = self.ask(|ms| format!("__at.resume({},{})", parked.digest, ms.min(2000)))?["same"] == true;
        reply["resumed"] = json!(if same { "same" } else { "changed" });
        reply["timing"]["resume_ms"] = json!(ms(t));
        let acts = req["steps"].as_array().is_some_and(|s| s.iter().any(|s| s.get("read").is_none()));
        if acts && !same {
            return Err(Error::new(
                "needs_observation",
                "the page was put away while idle and came back different; nothing was done. Look at the view, then act",
            ));
        }
        Ok(())
    }
}
