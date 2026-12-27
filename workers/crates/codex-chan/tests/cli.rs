use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

fn codex() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codex-chan"));
    command.env_clear();
    command
}

#[test]
fn requires_an_explicit_command() {
    let output = codex().output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("connect"));
}

#[test]
fn check_runs_harness_preflight_with_scrubbed_environment_without_polling() {
    let tmp = tempfile::tempdir().unwrap();
    let binary = tmp.path().join("codex");
    fs::write(&binary, r#"#!/bin/sh
[ "$*" = "login status" ] && [ -z "$CHOBITS_WORKER_TOKEN$CHOBITS_WORKER_TOKEN_FILE$CHOBITS_CONFIG_FILE" ] && echo checked > "$HOME/result"
"#).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    let file = tmp.path().join("config.json");
    fs::write(
        &file,
        serde_json::json!({"worker":{"harnesses":{"codex":{"cli_binary":binary}}}}).to_string(),
    )
    .unwrap();
    let mut command = codex();
    command
        .env("HOME", tmp.path())
        .env("CHOBITS_CONFIG_FILE", &file)
        .env("CHOBITS_WORKER_TOKEN", "secret-token")
        .env("CHOBITS_WORKER_TOKEN_FILE", "unused")
        .args(["connect", "http://127.0.0.1:1/", "--check"]);
    let output = command.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty());
    assert_eq!(
        fs::read_to_string(tmp.path().join("result")).unwrap(),
        "checked\n"
    );
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(log.contains("http://127.0.0.1:1"));
    assert!(!log.contains("secret-token"));

    fs::remove_file(&binary).unwrap();
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(78));
    assert!(String::from_utf8_lossy(&output.stderr).contains("binary not found"));

    let output = command.env("RUST_LOG", "chobits=bogus").output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("RUST_LOG"));
}
