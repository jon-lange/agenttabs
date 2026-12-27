#![forbid(unsafe_code)]
pub mod daemon;
mod engine;
mod private;
pub mod suite;
mod transport;
mod visual;

pub use engine::{Engine, Options, runs_without_an_open_page};
use serde_json::{Value, json};

#[derive(Debug, Clone)]
pub struct Error {
    pub kind: String,
    pub message: String,
    pub detail: Value,
}
pub type Result<T> = std::result::Result<T, Error>;

fn recover<T>(lock: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl<T> From<std::sync::PoisonError<T>> for Error {
    fn from(_: std::sync::PoisonError<T>) -> Self {
        Self::new("poisoned", "a previous operation was interrupted while holding a lock")
    }
}

impl Error {
    pub fn new(kind: &str, message: impl Into<String>) -> Self {
        Self { kind: kind.into(), message: message.into(), detail: json!({}) }
    }
    pub(crate) fn with(mut self, key: &str, value: Value) -> Self {
        self.detail[key] = value;
        self
    }
    pub fn to_json(&self) -> Value {
        let mut v = self.detail.clone();
        v["kind"] = json!(self.kind);
        v["message"] = json!(self.message);
        v
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind, self.message)
    }
}
impl std::error::Error for Error {}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::new("io", e.to_string())
    }
}
