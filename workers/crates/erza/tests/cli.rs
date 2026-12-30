use std::process::Command;

fn agent(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_erza"))
        .args(args)
        .env_clear()
        .output()
        .unwrap()
}

#[test]
fn json_usage_errors_use_stderr_even_when_parse_fails_before_json() {
    for args in [
        &["agent", "spawn", "--json"][..],
        &["thread", "show", "invalid", "--json"],
        &["thread", "log", "--json", "--unknown"],
        &["blob", "upload", "--json"],
        &["git", "clone", "--json"],
        &["git", "clone", "app", "--shallow", "--full", "--json"],
    ] {
        let output = agent(args);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["code"], "usage_error");
        assert!(!error["message"].as_str().unwrap().is_empty());
    }
    let literal = agent(&["thread", "show", "invalid", "--", "--json"]);
    assert!(literal.stderr.starts_with(b"error: "));
}

#[test]
fn help_and_version_print_once_without_a_bridge() {
    for args in [
        &[][..],
        &["--help"],
        &["thread", "--help"],
        &["agent", "--help"],
        &["blob", "--help"],
        &["git", "--help"],
        &["git", "push", "--help"],
        &["help", "agent", "spawn"],
        &["agent", "spawn", "--json", "--help"],
        &["--version"],
    ] {
        let output = agent(args);
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        let text = String::from_utf8(output.stdout).unwrap();
        let marker = if args == ["--version"] {
            "erza"
        } else {
            "Usage:"
        };
        assert_eq!(text.matches(marker).count(), 1, "{text}");
    }
}
