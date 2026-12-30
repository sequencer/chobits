use chobits::config::{AuthGateway, Settings, parse_settings_str};
use chobits::federation::gate::resolve_worker_ceiling;
use serde_json::{Value, json};
use std::{fs, process::Command};

#[test]
fn documented_configurations_round_trip() {
    for raw in [
        include_str!("../docs/configuration/examples/site.json"),
        include_str!("../docs/configuration/examples/tcp-gateway.json"),
        include_str!("../docs/configuration/examples/shared.json"),
        include_str!("../docs/configuration/examples/worker.json"),
        include_str!("../docs/configuration/examples/federated.json"),
    ] {
        let settings = parse_settings_str(raw, None).unwrap();
        let public = chobits_config::encode(serde_json::to_value(settings).unwrap()).unwrap();
        assert_eq!(public, serde_json::from_str::<Value>(raw).unwrap());
    }
}

#[test]
fn studio_banner_trims_custom_text_and_ignores_blank_values() {
    for (value, expected) in [("  Lab East  ", Some("Lab East")), ("   ", None)] {
        let raw = json!({"site":{"id":"dev","studio_banner":value}});
        let settings = parse_settings_str(&raw.to_string(), None).unwrap();
        assert_eq!(settings.site().unwrap().studio_banner.as_deref(), expected);
        assert_eq!(
            chobits_config::encode(serde_json::to_value(settings).unwrap()).unwrap(),
            raw
        );
    }
}

#[test]
fn studio_transport_and_permission_defaults() {
    let site = parse_settings_str(r#"{"site":{"id":"dev"}}"#, None)
        .unwrap()
        .site()
        .unwrap();
    assert!(matches!(site.auth_gateway, AuthGateway::Unix { .. }));
    assert!(site.enable_admin_socket);
    assert_eq!(site.listen_addr.to_string(), "127.0.0.1:8787");
    assert!(site.harness_permission_limits.is_empty());
    assert!(site.validate_worker_token().is_err());
    assert_eq!(
        resolve_worker_ceiling(None, site.default_worker_permission.as_deref()),
        "workspace-write"
    );
    assert_eq!(
        resolve_worker_ceiling(Some("full-access"), None),
        "workspace-write"
    );
    assert_eq!(
        resolve_worker_ceiling(Some("read-only"), Some("full-access")),
        "read-only"
    );
    assert_eq!(
        resolve_worker_ceiling(None, Some("full-access")),
        "full-access"
    );
    let site = parse_settings_str(
        include_str!("../docs/configuration/examples/tcp-gateway.json"),
        None,
    )
    .unwrap()
    .site()
    .unwrap();
    let AuthGateway::Tcp {
        listen_addr,
        trusted_ips,
    } = site.auth_gateway
    else {
        panic!("expected TCP gateway");
    };
    assert_eq!(listen_addr.to_string(), "10.233.2.2:8789");
    assert_eq!(trusted_ips.len(), 1);
    let raw = r#"{"site":{"id":"dev","auth_gateway":null,"admin_socket_path":null}}"#;
    let settings = parse_settings_str(raw, None).unwrap();
    let site = settings.site().unwrap();
    assert!(!site.enable_admin_socket && site.auth_gateway == AuthGateway::Disabled);
    assert_eq!(
        chobits_config::encode(serde_json::to_value(settings).unwrap()).unwrap(),
        serde_json::from_str::<Value>(raw).unwrap()
    );
}

#[test]
fn reject_invalid_or_ambiguous_configurations() {
    for raw in [
        r#"{}"#,
        r#"{"site":{}}"#,
        r#"{"site":{"id":"x","worker_api":{"listen_addr":"0.0.0.0:9000"}}}"#,
        r#"{"site":{"id":"x","auth_gateway":{"listen_addr":"127.0.0.1:8789"}}}"#,
        r#"{"site":{"id":"x","auth_gateway":{"listen_addr":"127.0.0.1:8789","trusted_ips":["localhost"]}}}"#,
        r#"{"site":{"id":"x","blobs":{"backend":"s3"}}}"#,
        r#"{"site":{"id":"x","federation":{"listen_addr":"127.0.0.1:8788"}}}"#,
        r#"{"site":{"id":"x","federation":{"directory_url":"https://dir.example"}}}"#,
        r#"{"directory":{"listen_addr":"127.0.0.1:8700"}}"#,
        r#"{"site":{"id":"x","workers":{"local_owners":{}}}}"#,
        r#"{"site":{"id":"x","workers":{"entries":[]}}}"#,
        r#"{"site":{"id":"x","worker_api":{"token_file":"relative"}}}"#,
        r#"{"site":{"id":"x","http":{},"worker_api":{"listen_addr":"127.0.0.1:8787"}}}"#,
        r#"{"worker":{"harnesses":{"codex":{},"codex":{}}}}"#,
        r#"{"worker":{"harnesses":{"codex":{"managed":true}}}}"#,
        r#"{"site":{"id":"x"},"worker":{"harnesses":{"codex":{"adapter_binary":"codex-chan"}}}}"#,
        r#"{"worker":{"harnesses":{"codex":{"adapter_env":{}}}}}"#,
        r#"{"worker":{"harnesses":{"codex":{"label":"codex"}}}}"#,
        r#"{"worker":{"harnesses":{"codex":{"default_agent_policy":{}}}}}"#,
        r#"{"worker":{"harnesses":{"agy":{"mcp_servers":[]}}}}"#,
        r#"{"worker":{"max_concurrency":0}}"#,
        r#"{"worker":{"heartbeat_interval_ms":30000}}"#,
        r#"{"worker":{"api_url":"http://name:password@host"}}"#,
        r#"{"worker":{"token_file":"relative"}}"#,
    ] {
        assert!(parse_settings_str(raw, None).is_err(), "accepted {raw}");
    }
    assert!(
        Settings::load_with(|k| (k == "CHOBITS_ALLOW_LOOPBACK_PEERS").then(|| "typo".into()))
            .is_err()
    );
}

fn cli(dir: &std::path::Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chobits"));
    cmd.args(args)
        .current_dir(dir)
        .env_clear()
        .env("CHOBITS_CONFIG_FILE", dir.join("config.json"));
    cmd
}

fn run(dir: &std::path::Path, args: &[&str]) -> String {
    let result = cli(dir, args).output().unwrap();
    assert!(
        result.status.success(),
        "args={args:?} stderr={}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn config_target_is_shared_and_the_wizard_requires_init() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let help = cli(dir, &["config"]).output().unwrap();
    assert!(!help.status.success());
    let usage = String::from_utf8_lossy(&help.stderr);
    assert!(usage.contains("init") && usage.contains("set"));
    assert!(!usage.contains("--system"));
    run(
        dir,
        &[
            "config",
            "--config",
            "selected.json",
            "set",
            "site.id",
            "dev",
        ],
    );
    assert_eq!(
        run(
            dir,
            &["config", "get", "site.id", "--config", "selected.json"]
        )
        .trim(),
        "dev"
    );
    assert!(!dir.join("config.json").exists());
}

#[test]
fn interactive_config_init_keeps_credentials_separate_and_preserves_worker_settings() {
    use std::io::Write;
    use std::process::Stdio;
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    run(
        dir,
        &[
            "config",
            "set",
            "worker.harnesses.codex.cli_binary",
            "/opt/codex",
        ],
    );
    let mut child = cli(
        dir,
        &[
            "config",
            "init",
            "--site-id",
            "dev",
            "--generate-worker-token",
            "--print",
        ],
    )
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .spawn()
    .unwrap();
    child.stdin.take().unwrap().write_all(&[b'\n'; 32]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let path = dir.join("worker-token");
    let token = fs::read_to_string(&path).unwrap();
    let instructions = String::from_utf8_lossy(&output.stdout);
    assert!(!token.trim().is_empty() && !instructions.contains(token.trim()));
    for command in ["chobits serve", "aigis", "babylon"] {
        assert!(instructions.contains(&format!("{command} --config ")));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let doc: Value = serde_json::from_str(&run(dir, &["config", "get"])).unwrap();
    assert_eq!(doc["site"]["id"], "dev");
    assert_eq!(doc["worker"]["token_file"], json!(path));
    assert_eq!(
        doc["worker"]["harnesses"]["codex"]["cli_binary"],
        "/opt/codex"
    );
    run(dir, &["serve", "--check"]);
    assert_eq!(token, fs::read_to_string(&path).unwrap());
}

#[test]
fn config_edits_partial_documents_without_applying_runtime_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let file = dir.join("config.json");
    run(
        dir,
        &["config", "set", "paths.state_dir", "/tmp/solo-state"],
    );
    run(
        dir,
        &[
            "config",
            "set",
            "site.auth_gateway.listen_addr=127.0.0.1:18789",
        ],
    );
    let partial: Value = serde_json::from_str(&run(dir, &["config", "get"])).unwrap();
    assert_eq!(
        partial["site"],
        json!({"auth_gateway":{"listen_addr":"127.0.0.1:18789"}})
    );
    assert!(
        !cli(dir, &["serve", "--check"])
            .output()
            .unwrap()
            .status
            .success()
    );

    run(
        dir,
        &[
            "config",
            "set",
            "site.id=solo",
            "site.blobs.backend=s3",
            "--config",
            "config.json",
        ],
    );
    run(
        dir,
        &[
            "config",
            "append",
            "site.auth_gateway.trusted_ips",
            "127.0.0.1",
        ],
    );
    run(dir, &["config", "set", "site.blobs.bucket", "my-bucket"]);
    run(dir, &["config", "set", "site.description", "001=a=b"]);
    assert_eq!(
        run(dir, &["config", "get", "--json", "site.description"]).trim(),
        r#""001=a=b""#
    );
    run(dir, &["config", "unset", "site.id"]);
    assert!(chobits_config::parse(&fs::read_to_string(&file).unwrap()).is_err());
    run(dir, &["config", "set", "site.id", "solo"]);
    chobits_config::parse(&fs::read_to_string(&file).unwrap()).unwrap();

    for path in ["/run/spire", "/etc/a,b"] {
        run(
            dir,
            &["config", "append", "worker.sandbox.mask_paths", path],
        );
    }
    run(
        dir,
        &[
            "config",
            "remove",
            "worker.sandbox.mask_paths",
            "/run/spire",
        ],
    );
    let masks: Value =
        serde_json::from_str(&run(dir, &["config", "get", "worker.sandbox.mask_paths"])).unwrap();
    assert_eq!(masks, json!(["/etc/a,b"]));
    run(dir, &["config", "unset", "worker.sandbox.mask_paths"]);
    let full: Value = serde_json::from_str(&run(dir, &["config", "get", "--json"])).unwrap();
    assert!(full.get("worker").is_none());
    let docs = run(dir, &["config", "describe", "site.auth_gateway"]);
    assert!(docs.contains("site.auth_gateway") && docs.contains("nullable"));
    run(dir, &["config", "unset", "site", "paths"]);
    assert_eq!(run(dir, &["config", "get"]).trim(), "{}");
}

#[test]
fn invalid_config_mutations_never_write_and_removed_commands_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let path = dir.join("config.json");
    let original = r#"{"site":{"id":"solo"}}"#;
    fs::write(&path, original).unwrap();
    for args in [
        &["config", "validate"][..],
        &["serve-share", "--help"],
        &["serve-workspace", "--help"],
        &["harness", "set", "codex"],
        &["configure"],
        &["config", "init", "--set", "site.id=other"],
        &["config", "init", "--non-interactive"],
        &["config", "init", "--system"],
        &["config", "set", "site.id=other", "--system"],
        &["config", "set", "+worker.sandbox.mask_paths=/run/spire"],
        &["config", "set", "-worker.sandbox.mask_paths=/run/spire"],
        &["config", "set", "site.id=other", "site.unknown=value"],
        &["config", "set", "site.max_worker_permission", "unsupported"],
        &["config", "set", "site.max_request_bytes", "wrong"],
        &[
            "config",
            "set",
            "site.worker_api",
            r#"{"allow_non_loopback":"true"}"#,
        ],
        &[
            "config",
            "set",
            "site.worker_api",
            r#"{"listen_addr":"x","listen_addr":"y"}"#,
        ],
        &[
            "config",
            "append",
            "worker.harnesses.codex.mcp_servers",
            r#"{"name":"x","url":"a","url":"b"}"#,
        ],
        &["config", "unset", "worker.harnesses.codex.managed"],
        &["config", "unset", "site.typo"],
    ] {
        assert!(
            !cli(dir, args).output().unwrap().status.success(),
            "accepted {args:?}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
    }
    let duplicate = r#"{"site":{"id":"x","id":"y"}}"#;
    fs::write(&path, duplicate).unwrap();
    assert!(
        !cli(dir, &["config", "set", "site.id=dev"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), duplicate);
}

#[test]
fn site_token_and_permission_map_are_independent_of_worker_settings() {
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    fs::write(&token, "server-token").unwrap();
    let public = json!({
        "site": {
            "id":"dev",
            "worker_api":{"token_file":token},
            "harness_permission_limits":{"codex":"read-only", "custom":"full-access"}
        },
        "worker":{"token_file":dir.path().join("unavailable")}
    });
    let settings = parse_settings_str(&public.to_string(), None).unwrap();
    let site = settings.site().unwrap();
    assert_eq!(site.worker_token.as_deref(), Some("server-token"));
    assert_eq!(site.harness_permission_limits["codex"], "read-only");
    assert_eq!(site.harness_permission_limits["custom"], "full-access");
    assert_eq!(
        chobits_config::encode(serde_json::to_value(settings).unwrap()).unwrap(),
        public
    );
}

#[test]
fn serve_check_uses_server_credentials_and_logging_without_starting_the_site() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let state = dir.join("state");
    let token = dir.join("server-token");
    let config = json!({
        "site": {"id": "dev", "worker_api": {"token_file": token}},
        "paths": {"state_dir": state},
        "worker": {"token_file": dir.join("missing"), "max_concurrency": 0}
    });
    fs::write(dir.join("config.json"), config.to_string()).unwrap();
    let check = || cli(dir, &["serve", "--check"]);
    fs::write(&token, "invalid\nsecret").unwrap();
    let error = check().output().unwrap();
    assert!(!error.status.success());
    assert!(!String::from_utf8_lossy(&error.stderr).contains("secret"));
    assert!(
        check()
            .env("CHOBITS_WORKER_TOKEN", "override")
            .output()
            .unwrap()
            .status
            .success()
    );
    fs::write(&token, "server-token\n").unwrap();
    assert!(
        check()
            .env("RUST_LOG", "off")
            .output()
            .unwrap()
            .status
            .success()
    );
    let error = check()
        .env("RUST_LOG", "foo=unknown_level")
        .output()
        .unwrap();
    assert!(!error.status.success());
    assert!(String::from_utf8_lossy(&error.stderr).contains("RUST_LOG"));
    assert!(!state.exists());
}

#[test]
fn previous_site_config_migrates_without_changing_transports_or_exposing_secrets() {
    let mut previous = json!({
        "site": {
            "id": "dev",
            "runtime_dir": "/run/chobits",
            "http": {
                "proxy_listen_addr": "127.0.0.1:8789",
                "trusted_proxies": ["127.0.0.1"]
            }
        }
    });
    assert!(parse_settings_str(&previous.to_string(), None).is_err());
    previous["site"]["http"]["enable_proxy_socket"] = false.into();
    let settings = parse_settings_str(&previous.to_string(), None).unwrap();
    let public = chobits_config::encode(serde_json::to_value(settings).unwrap()).unwrap();
    assert_eq!(
        public["site"]["auth_gateway"],
        json!({
            "listen_addr": "127.0.0.1:8789", "trusted_ips": ["127.0.0.1"]
        })
    );
    let site = parse_settings_str(&public.to_string(), None)
        .unwrap()
        .site()
        .unwrap();
    assert!(matches!(site.auth_gateway, AuthGateway::Tcp { .. }));
    let mut secret = previous;
    secret["worker"]["token"] = "test-secret".into();
    let err = chobits_config::encode(secret).unwrap_err().to_string();
    assert!(err.contains("worker.token_file") && !err.contains("test-secret"));
}

#[test]
fn auth_gateway_overrides_validate_the_effective_transport() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let file = dir.join("config.json");
    let write = |gateway: Value| {
        fs::write(
            &file,
            json!({"site":{"id":"dev","auth_gateway": gateway}}).to_string(),
        )
        .unwrap();
    };
    let check = |args: &[&str], env: &[(&str, &str)], expected: bool| {
        let result = cli(dir, &["serve", "--check"])
            .env("CHOBITS_WORKER_TOKEN", "dev-token")
            .args(args)
            .envs(env.iter().copied())
            .output()
            .unwrap();
        assert_eq!(
            result.status.success(),
            expected,
            "{args:?} {env:?} {result:?}"
        );
    };
    let socket = "--auth-gateway-socket=/run/chobits/test.sock";
    let listen = "--auth-gateway-listen=127.0.0.1:8789";
    let trust = "--trusted-auth-gateway=127.0.0.1,10.0.0.0/24";
    let off = "--no-auth-gateway";
    write(Value::Null);
    for args in [
        &[socket, listen, trust][..],
        &[socket, trust],
        &[off, socket],
        &[off, listen, trust],
        &[off, trust],
        &[listen],
        &[trust],
        &["--auth-gateway-socket=relative.sock"],
        &[listen, "--trusted-auth-gateway=localhost"],
        &["--auth-gateway-listen=127.0.0.1:8787", trust],
        &["--proxy-socket=/tmp/old.sock"],
        &["--studio-listen=127.0.0.1:8789"],
    ] {
        check(args, &[], false);
    }
    check(&[listen, trust], &[], true);
    check(&[socket], &[], true);
    check(
        &[],
        &[("CHOBITS_AUTH_GATEWAY_LISTEN", "127.0.0.1:8789")],
        false,
    );
    check(
        &[],
        &[
            ("CHOBITS_NO_AUTH_GATEWAY", "1"),
            ("CHOBITS_AUTH_GATEWAY_SOCKET", "/tmp/conflict"),
        ],
        false,
    );
    check(
        &[],
        &[
            ("CHOBITS_AUTH_GATEWAY_LISTEN", "127.0.0.1:8789"),
            ("CHOBITS_AUTH_GATEWAY_SOCKET", "/tmp/conflict"),
        ],
        false,
    );

    write(json!({"listen_addr":"127.0.0.1:8789"}));
    check(&[], &[], false);
    check(&[trust], &[], true);
    check(&[], &[("CHOBITS_TRUSTED_AUTH_GATEWAYS", "127.0.0.1")], true);
    check(&[socket], &[], true);
    check(&[off], &[], true);

    write(json!({"listen_addr":"127.0.0.1:8789","trusted_ips":["127.0.0.1"]}));
    // Changing mode drops prior TCP trust, even when a later source switches back.
    check(&[listen], &[("CHOBITS_NO_AUTH_GATEWAY", "true")], false);
    check(
        &[listen, trust],
        &[("CHOBITS_NO_AUTH_GATEWAY", "true")],
        true,
    );
    check(
        &[listen],
        &[("CHOBITS_AUTH_GATEWAY_SOCKET", "/tmp/override.sock")],
        false,
    );
    check(
        &[socket],
        &[("CHOBITS_ADMIN_SOCKET", "/run/chobits/test.sock")],
        false,
    );
    check(&[], &[("CHOBITS_TRUSTED_AUTH_GATEWAYS", "")], false);

    write(
        json!({"socket_path":"/tmp/gw","listen_addr":"127.0.0.1:8789","trusted_ips":["127.0.0.1"]}),
    );
    check(&[], &[], false);
    write(json!({"socket_path":"/tmp/gw","trusted_ips":[]}));
    check(&[], &[], false);
    write(json!({"listen_addr":"127.0.0.1:8789","trusted_ips":[]}));
    check(&[], &[], false);
}

#[test]
fn former_studio_config_is_canonicalized_on_edit_without_changing_access() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let file = dir.join("config.json");
    for (legacy, current) in [
        (Value::Null, Value::Null),
        (
            json!({"socket_path":"/tmp/gateway.sock"}),
            json!({"socket_path":"/tmp/gateway.sock"}),
        ),
        (
            json!({"listen_addr":"127.0.0.1:8789","trusted_proxies":["10.0.0.1"]}),
            json!({"listen_addr":"127.0.0.1:8789","trusted_ips":["10.0.0.1"]}),
        ),
    ] {
        fs::write(
            &file,
            json!({"site":{"id":"dev","studio":legacy}}).to_string(),
        )
        .unwrap();
        run(dir, &["config", "set", "site.description", "edited"]);
        let doc: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(doc["site"].get("auth_gateway"), Some(&current));
        assert!(doc["site"].get("studio").is_none());
    }
    assert!(
        parse_settings_str(
            r#"{"site":{"id":"x","studio":null,"auth_gateway":null}}"#,
            None
        )
        .is_err()
    );
}

#[test]
fn studio_static_config_defaults_validation_and_collisions() {
    use chobits::config::{Settings, StudioStatic};
    use chobits_config::{ConfigOp, apply_mutation, describe_keys, parse_document};

    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();

    // 1. Default when auth_gateway is enabled -> Unix <runtime_dir>/studio/http.sock
    let default_cfg = dir.join("default.json");
    fs::write(
        &default_cfg,
        json!({
            "paths": { "state_dir": dir, "runtime_dir": dir.join("run") },
            "site": { "id": "dev" }
        })
        .to_string(),
    )
    .unwrap();
    let site = Settings::load_with_override(Some(&default_cfg), |_| None)
        .unwrap()
        .site()
        .unwrap();
    assert_eq!(
        site.studio_static,
        StudioStatic::Unix {
            socket_path: dir.join("run/studio/http.sock"),
        }
    );

    // 2. Default when auth_gateway is disabled -> Disabled
    let headless_cfg = dir.join("headless.json");
    fs::write(
        &headless_cfg,
        json!({
            "paths": { "state_dir": dir, "runtime_dir": dir.join("run") },
            "site": { "id": "dev", "auth_gateway": null }
        })
        .to_string(),
    )
    .unwrap();
    let headless = Settings::load_with_override(Some(&headless_cfg), |_| None)
        .unwrap()
        .site()
        .unwrap();
    assert_eq!(headless.studio_static, StudioStatic::Disabled);

    // 3. Explicit null disables studio_static even when auth_gateway is enabled
    let null_cfg = dir.join("null.json");
    fs::write(
        &null_cfg,
        json!({
            "paths": { "state_dir": dir, "runtime_dir": dir.join("run") },
            "site": { "id": "dev", "studio_static": null }
        })
        .to_string(),
    )
    .unwrap();
    let disabled = Settings::load_with_override(Some(&null_cfg), |_| None)
        .unwrap()
        .site()
        .unwrap();
    assert_eq!(disabled.studio_static, StudioStatic::Disabled);

    // 4. TCP loopback allowed; non-loopback rejected without allow_non_loopback; accepted with true
    assert!(
        parse_document(
            r#"{"site":{"id":"dev","studio_static":{"listen_addr":"127.0.0.1:8795"}}}"#
        )
        .is_ok()
    );
    assert!(
        parse_document(
            r#"{"site":{"id":"dev","studio_static":{"listen_addr":"10.233.2.2:8795"}}}"#
        )
        .is_err()
    );
    assert!(
        parse_document(
            r#"{"site":{"id":"dev","studio_static":{"listen_addr":"10.233.2.2:8795","allow_non_loopback":true}}}"#
        )
        .is_ok()
    );
    // Mixing socket_path and listen_addr rejected
    assert!(
        parse_document(
            r#"{"site":{"id":"dev","studio_static":{"socket_path":"/tmp/s.sock","listen_addr":"127.0.0.1:8795"}}}"#
        )
        .is_err()
    );

    // 5. Port collision with auth_gateway / worker_api / internal.core_listen_addr rejected
    for colliding in [
        json!({"site":{"id":"dev","worker_api":{"listen_addr":"127.0.0.1:8787"},"studio_static":{"listen_addr":"127.0.0.1:8787"}}}),
        json!({"site":{"id":"dev","auth_gateway":{"listen_addr":"127.0.0.1:8789","trusted_ips":["127.0.0.1"]},"studio_static":{"listen_addr":"127.0.0.1:8789"}}}),
        json!({"site":{"id":"dev","internal":{"core_listen_addr":"127.0.0.1:8790"},"studio_static":{"listen_addr":"127.0.0.1:8790"}}}),
        json!({"site":{"id":"dev","auth_gateway":{"socket_path":"/tmp/same.sock"},"studio_static":{"socket_path":"/tmp/same.sock"}}}),
        json!({"site":{"id":"dev","admin_socket_path":"/tmp/admin.sock","studio_static":{"socket_path":"/tmp/admin.sock"}}}),
    ] {
        let p = dir.join("collide.json");
        fs::write(&p, colliding.to_string()).unwrap();
        assert!(
            Settings::load_with_override(Some(&p), |_| None)
                .unwrap()
                .site()
                .is_err(),
            "expected collision error for {colliding}"
        );
    }

    // 6. Schema nullability and ConfigOp mutations
    let keys = describe_keys(Some("site.studio_static"));
    let root_key = keys.iter().find(|k| k.key == "site.studio_static").unwrap();
    assert!(root_key.nullable, "site.studio_static must be nullable");
    let doc = parse_document(r#"{"site":{"id":"dev"}}"#).unwrap();
    let doc = apply_mutation(
        &doc,
        ConfigOp::Set {
            key: "site.studio_static".into(),
            value: "null".into(),
        },
    )
    .unwrap();
    assert_eq!(doc.site.as_ref().unwrap().studio_static, Some(None));
    let doc = apply_mutation(
        &doc,
        ConfigOp::Unset {
            key: "site.studio_static".into(),
        },
    )
    .unwrap();
    assert_eq!(doc.site.as_ref().unwrap().studio_static, None);
}
