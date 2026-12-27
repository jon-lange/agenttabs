use std::process::Command;

#[test]
fn missing_browser_explains_how_to_install_it() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_agenttabs"))
        .args(["run", "-s", "setup", "--url", "http://localhost"])
        .env("AGENTTABS_DIR", dir.path())
        .env("AGENTTABS_BROWSER", dir.path().join("missing"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&output.stderr).contains("scripts/chromium.sh"));
}
