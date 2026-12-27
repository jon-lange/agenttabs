#[cfg(target_os = "macos")]
#[path = "../common/mod.rs"]
mod common;
#[cfg(target_os = "macos")]
mod run;
#[cfg(target_os = "macos")]
fn main() {
    run::main()
}
#[cfg(not(target_os = "macos"))]
fn main() {
    panic!("process metering requires macOS")
}
