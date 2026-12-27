use chobits::config::{Settings, parse_settings_str};
use chobits::federation::gate::resolve_worker_ceiling;
use serde_json::{Value, json};
use std::{fs, process::Command};

#[test]
fn documented_configurations_round_trip() {
    for raw in [
        include_str!("../docs/configuration/examples/site.json"),
        include_str!("../docs/configuration/examples/wuh.json"),
        include_str!("../docs/configuration/examples/managed.json"),
        include_str!("../docs/configuration/examples/worker.json"),
        include_str!("../docs/configuration/examples/directory.json"),
        include_str!("../docs/configuration/examples/federated.json"),
    ] {
        let settings = parse_settings_str(raw, None).unwrap();
        let public = chobits_config::encode(serde_json::to_value(settings).unwrap()).unwrap();
        assert_eq!(public, serde_json::from_str::<Value>(raw).unwrap());
    }
}

#[test]
fn studio_transport_and_permission_defaults() {
    let site = parse_settings_str(r#"{"site":{"id":"dev"}}"#, None)
        .unwrap()
        .site()
        .unwrap();
    assert!(site.enable_proxy_socket && site.enable_admin_socket);
    assert!(site.proxy_listen_addr.is_none());
    assert_eq!(site.listen_addr.to_string(), "127.0.0.1:8787");
    assert!(site.worker_entries.is_empty());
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
        include_str!("../docs/configuration/examples/wuh.json"),
        None,
    )
    .unwrap()
    .site()
    .unwrap();
    assert!(!site.enable_proxy_socket);
    assert_eq!(
        site.proxy_listen_addr.unwrap().to_string(),
        "10.233.2.2:8789"
    );
    assert_eq!(site.trusted_proxies.len(), 1);
    let raw = r#"{"site":{"id":"dev","studio":null,"admin_socket_path":null}}"#;
    let settings = parse_settings_str(raw, None).unwrap();
    let site = settings.site().unwrap();
    assert!(
        !site.enable_admin_socket && !site.enable_proxy_socket && site.proxy_listen_addr.is_none()
    );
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
        r#"{"site":{"id":"x","studio":{"listen_addr":"127.0.0.1:8789"}}}"#,
        r#"{"site":{"id":"x","studio":{"listen_addr":"127.0.0.1:8789","trusted_proxies":["localhost"]}}}"#,
        r#"{"site":{"id":"x","blobs":{"backend":"s3"}}}"#,
        r#"{"site":{"id":"x","federation":{"listen_addr":"127.0.0.1:8788"}}}"#,
        r#"{"site":{"id":"x","workers":{"local_owners":{}}}}"#,
        r#"{"site":{"id":"x","http":{},"worker_api":{"listen_addr":"127.0.0.1:8787"}}}"#,
        r#"{"worker":{"harnesses":{"codex":{},"codex":{}}}}"#,
        r#"{"worker":{"harnesses":{"codex":{"managed":true}}}}"#,
        r#"{"worker":{"harnesses":{"agy":{"mcp_servers":[]}}}}"#,
        r#"{"worker":{"max_concurrency":0}}"#,
        r#"{"worker":{"heartbeat_interval_ms":30000}}"#,
        r#"{"worker":{"api_url":"http://name:password@host"}}"#,
        r#"{"worker":{"token_file":"relative"}}"#,
    ] {
        assert!(parse_settings_str(raw, None).is_err(), "accepted {raw}");
    }
    for key in [
        "CHOBITS_ALLOW_LOOPBACK_PEERS",
        "CHOBITS_WORKER_MAX_CONCURRENCY",
    ] {
        assert!(Settings::load_with(|k| (key == k).then(|| "typo".into())).is_err());
    }
}

#[test]
fn cli_creates_minimal_config_and_keeps_credentials_separate() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.json");
    let command = |args: &[&str]| {
        let result = Command::new(env!("CARGO_BIN_EXE_chobits"))
            .args(args)
            .current_dir(dir.path())
            .env_clear()
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    };
    let output = command(&[
        "configure",
        "--site-id",
        "dev",
        "--non-interactive",
        "--config",
        "config.json",
        "--generate-worker-token",
        "--print",
    ]);
    let path = dir.path().join("worker-token");
    let token = fs::read_to_string(&path).unwrap();
    assert!(!token.trim().is_empty() && !output.contains(token.trim()));
    let read = || serde_json::from_str::<Value>(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        read(),
        json!({"site":{"id":"dev"},"worker":{"token_file":path}})
    );
    for bin in ["/opt/first", "/opt/second"] {
        command(&[
            "harness",
            "set",
            "codex",
            "--config",
            "config.json",
            "--bin",
            bin,
        ]);
        assert_eq!(read()["worker"]["harnesses"]["codex"]["cli_binary"], bin);
    }
    assert_eq!(token, fs::read_to_string(&path).unwrap());
}

#[test]
fn cli_config_subcommands_get_set_unset_describe_validate() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.json");
    let cfg_s = cfg.to_str().unwrap();
    let command = |args: &[&str]| {
        let result = Command::new(env!("CARGO_BIN_EXE_chobits"))
            .args(args)
            .current_dir(dir.path())
            .env_clear()
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "args={args:?} stderr={}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    };

    // Bootstrap via lean configure --set
    command(&[
        "configure",
        "--non-interactive",
        "--config",
        cfg_s,
        "--site-id",
        "solo",
        "--set",
        "site.worker_api.listen_addr=127.0.0.1:18787",
        "--set",
        "paths.state_dir=/tmp/solo-state",
    ]);
    assert_eq!(
        command(&["config", "get", "--config", cfg_s, "site.id"]).trim(),
        "solo"
    );
    assert_eq!(
        command(&["config", "get", "--config", cfg_s, "site.worker_api.listen_addr"]).trim(),
        "127.0.0.1:18787"
    );

    // 2-arg set and multi-expr +list / -list
    command(&["config", "set", "--config", cfg_s, "site.description", "001"]);
    assert_eq!(
        command(&["config", "get", "--config", cfg_s, "--json", "site.description"]).trim(),
        r#""001""#
    );
    command(&[
        "config",
        "set",
        "--config",
        cfg_s,
        "+worker.sandbox.mask_paths=/run/spire",
        "+worker.sandbox.mask_paths=/etc/secret",
    ]);
    command(&[
        "config",
        "set",
        "--config",
        cfg_s,
        "-worker.sandbox.mask_paths=/run/spire",
    ]);
    let masks: Value = serde_json::from_str(&command(&[
        "config",
        "get",
        "--config",
        cfg_s,
        "worker.sandbox.mask_paths",
    ]))
    .unwrap();
    assert_eq!(masks, json!(["/etc/secret"]));

    // Unset prunes empty parents
    command(&[
        "config",
        "unset",
        "--config",
        cfg_s,
        "worker.sandbox.mask_paths",
    ]);
    let full: Value =
        serde_json::from_str(&command(&["config", "get", "--config", cfg_s, "--json"])).unwrap();
    assert!(full.get("worker").is_none(), "expected empty worker pruned: {full}");

    // Validate & describe
    let valid_out = command(&["config", "validate", "--config", cfg_s]);
    assert!(valid_out.contains("valid"));
    let desc_out = command(&["config", "describe", "site.studio"]);
    assert!(desc_out.contains("site.studio") && desc_out.contains("nullable"));

    // config-schema subcommand is removed
    let removed = Command::new(env!("CARGO_BIN_EXE_chobits"))
        .arg("config-schema")
        .output()
        .unwrap();
    assert!(!removed.status.success());
}

#[test]
fn previous_site_config_migrates_without_changing_transports_or_exposing_secrets() {
    let previous = json!({
        "site": {
            "id": "dev",
            "runtime_dir": "/run/chobits",
            "http": {
                "proxy_listen_addr": "127.0.0.1:8789",
                "trusted_proxies": ["127.0.0.1"]
            },
            "workers": {"entries": [{"name":"codex", "permission":"read-only"}]}
        }
    });
    let settings = parse_settings_str(&previous.to_string(), None).unwrap();
    assert!(settings.site().unwrap().enable_proxy_socket);
    let public = chobits_config::encode(serde_json::to_value(settings).unwrap()).unwrap();
    assert_eq!(
        public["site"]["studio"]["socket_path"],
        "/run/chobits/proxy/http.sock"
    );
    assert_eq!(public["worker"]["harnesses"]["codex"]["managed"], true);
    assert_eq!(
        public["site"]["harness_permission_limits"]["codex"],
        "read-only"
    );
    let site = parse_settings_str(&public.to_string(), None)
        .unwrap()
        .site()
        .unwrap();
    assert!(site.enable_proxy_socket && site.proxy_listen_addr.is_some());
    assert_eq!(
        site.worker_entries[0].permission.as_deref(),
        Some("read-only")
    );
    let mut secret = previous;
    secret["worker"]["token"] = "test-secret".into();
    let err = chobits_config::encode(secret).unwrap_err().to_string();
    assert!(err.contains("worker.token_file") && !err.contains("test-secret"));
}
