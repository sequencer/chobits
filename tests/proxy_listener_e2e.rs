//! Integration tests for the dedicated Studio auth gateway listener, socket-peer trust
//! enforcement, single-header identity validation, listener isolation, operator health/readiness/version
//! endpoints, HTTP upgrade handling, CLI `serve`/admin-socket behavior, and clean-cut v3 refusal of
//! legacy SQLite databases.

#[path="common/services.rs"]
mod services;
use axum::{Router, routing::get};
use chobits::config::parse_gateway_net;
use chobits::federation::{FederationEngine, SiteConfig};
use ipnet::IpNet;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket};

const ISSUER: &str = "https://id.example.test/oauth2/openid/chobits";
const WORKER_TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct SplitListeners {
    engine: FederationEngine,
    proxy_addr: SocketAddr,
    studio_static_addr: SocketAddr,
    worker_addr: SocketAddr,
    peer_addr: SocketAddr,
    _handles: Vec<tokio::task::JoinHandle<()>>,
}

async fn spawn_split_site(
    state_dir: &Path,
    trusted_specs: &[&str],
    studio_dist: Option<&Path>,
) -> SplitListeners {
    let trusted: Vec<IpNet> = trusted_specs
        .iter()
        .map(|raw| parse_gateway_net(raw).unwrap())
        .collect();

    let worker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let worker_addr = worker_listener.local_addr().unwrap();

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();

    let static_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let studio_static_addr = static_listener.local_addr().unwrap();

    let peer_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let peer_addr = peer_listener.local_addr().unwrap();

    let cfg = SiteConfig::builder()
        .site_id("site-proxy-test")
        .endpoint(format!("https://{peer_addr}"))
        .database_url(state_dir.join("site.db").to_string_lossy().into_owned())
        .state_dir(Some(state_dir.to_path_buf()))
        .key_path(Some(state_dir.join("credentials").join("site-ml-dsa-44.key")))
        .worker_token(Some(WORKER_TOKEN.to_owned()))
        .require_spiffe_peers(false)
        .build();
    let engine = services::open(cfg).await.unwrap();

    let proxy_app = chobits::federation::http::auth_gateway_routes(engine.clone());
    let proxy_tcp_app = chobits::federation::http::restrict_gateway_peers(proxy_app, trusted);
    let static_app = chobits::federation::http::studio_static_routes(
        studio_dist.map(|d| (d.to_path_buf(), d.join("index.html"))),
        Some("Lab East".into()),
    );
    let worker_app = chobits::federation::http::worker_agent_routes(engine.clone());
    let peer_app = chobits::federation::http::peer_routes(engine.clone());

    let h_proxy = tokio::spawn(async move {
        let svc = proxy_tcp_app.into_make_service_with_connect_info::<SocketAddr>();
        let _ = axum::serve(proxy_listener, svc).await;
    });
    let h_static = tokio::spawn(async move {
        let _ = axum::serve(static_listener, static_app).await;
    });
    let h_worker = tokio::spawn(async move {
        let _ = axum::serve(worker_listener, worker_app).await;
    });
    let h_peer = tokio::spawn(async move {
        let _ = axum::serve(peer_listener, peer_app).await;
    });

    SplitListeners {
        engine,
        proxy_addr,
        studio_static_addr,
        worker_addr,
        peer_addr,
        _handles: vec![h_proxy, h_static, h_worker, h_peer],
    }
}

fn try_decode_chunked(raw_body: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    loop {
        let rel_crlf = raw_body.get(pos..)?.windows(2).position(|w| w == b"\r\n")?;
        let size_str = std::str::from_utf8(&raw_body[pos..pos + rel_crlf])
            .ok()?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let chunk_len = usize::from_str_radix(size_str, 16).ok()?;
        pos += rel_crlf + 2;
        if chunk_len == 0 {
            let tail = raw_body.get(pos..)?;
            if tail.windows(2).any(|w| w == b"\r\n") {
                return Some(out);
            }
            return None;
        }
        if pos + chunk_len + 2 > raw_body.len() {
            return None;
        }
        out.extend_from_slice(&raw_body[pos..pos + chunk_len]);
        pos += chunk_len + 2;
    }
}

/// Send a raw HTTP/1.1 request bound to a specific local loopback source IP (e.g. `127.0.0.1` vs
/// `127.0.0.2`) and parse the response via Content-Length / chunked framing.
async fn raw_http_from_ip(
    source_ip: &str,
    target: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, Vec<(String, String)>, String) {
    let sock = TcpSocket::new_v4().unwrap();
    let bind_addr: SocketAddr = format!("{source_ip}:0").parse().unwrap();
    sock.bind(bind_addr).unwrap();
    let mut stream = sock.connect(target).await.unwrap();

    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\n");
    if !body.is_empty() {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);

    stream.write_all(req.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();

    let read_fut = async {
        let mut buf = Vec::with_capacity(4096);
        let mut chunk = [0u8; 4096];
        let header_end = loop {
            let n = stream.read(&mut chunk).await.unwrap();
            if n == 0 {
                return (0u16, Vec::new(), String::new());
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(idx) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break idx;
            }
        };

        let head_str = String::from_utf8_lossy(&buf[..header_end]);
        let mut lines = head_str.lines();
        let status_line = lines.next().unwrap_or("");
        let code: u16 = status_line
            .split_whitespace()
            .nth(1)
            .unwrap_or("0")
            .parse()
            .unwrap_or(0);
        let resp_headers: Vec<(String, String)> = lines
            .filter_map(|line| {
                line.split_once(':')
                    .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
            })
            .collect();

        let body_start = header_end + 4;
        if method.eq_ignore_ascii_case("HEAD")
            || code == 204
            || code == 304
            || (100..200).contains(&code)
        {
            return (code, resp_headers, String::new());
        }

        let content_len = resp_headers
            .iter()
            .find(|(k, _)| k == "content-length")
            .and_then(|(_, v)| v.parse::<usize>().ok());
        let is_chunked = resp_headers
            .iter()
            .any(|(k, v)| k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked"));

        if let Some(expected_len) = content_len {
            while buf.len() < body_start + expected_len {
                let n = stream.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            let end = (body_start + expected_len).min(buf.len());
            let decoded = String::from_utf8_lossy(&buf[body_start..end]).into_owned();
            return (code, resp_headers, decoded);
        }

        if is_chunked {
            loop {
                if let Some(decoded_bytes) = try_decode_chunked(&buf[body_start..]) {
                    let decoded = String::from_utf8_lossy(&decoded_bytes).into_owned();
                    return (code, resp_headers, decoded);
                }
                let n = stream.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
        } else {
            while let Ok(n) = stream.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
        }
        let decoded = String::from_utf8_lossy(&buf[body_start..]).into_owned();
        (code, resp_headers, decoded)
    };

    tokio::time::timeout(Duration::from_secs(5), read_fut)
        .await
        .expect("timed out reading HTTP response")
}

#[tokio::test]
async fn default_deny_and_socket_peer_trust_ignore_x_forwarded_headers() {
    let tmp = tempfile::tempdir().unwrap();
    let studio_dir = tmp.path().join("studio-dist");
    std::fs::create_dir_all(&studio_dir).unwrap();
    std::fs::write(
        studio_dir.join("index.html"),
        "<!doctype html><title>Studio Bundle</title>",
    )
    .unwrap();

    // 1. Empty `trusted_proxies` enforces strict default-deny even from 127.0.0.1.
    let deny_site = spawn_split_site(&tmp.path().join("deny-state"), &[], Some(&studio_dir)).await;
    for path in [
        "/",
        "/api/v1/health",
        "/api/v1/ready",
        "/api/v1/version",
        "/api/v1/site",
        "/api/v1/studio/bootstrap",
    ] {
        let (code, _, body) = raw_http_from_ip(
            "127.0.0.1",
            deny_site.proxy_addr,
            "GET",
            path,
            &[
                ("X-Forwarded-For", "127.0.0.1"),
                ("X-Real-IP", "127.0.0.1"),
                ("X-Auth-Issuer", ISSUER),
                ("X-Auth-Subject", "admin-sub"),
            ],
            "",
        )
        .await;
        assert_eq!(code, 403, "expected default-deny 403 on {path}, got {body}");
        assert!(!body.contains("Studio Bundle"));
        assert!(!body.contains("trusted"));
    }

    // 2. Allow only 127.0.0.1/32 and 127.0.10.0/24: untrusted peer 127.0.0.2 is rejected even when
    //    spoofing X-Forwarded-For / X-Real-IP / Forwarded, while trusted peers succeed even when
    //    forwarding end-user X-Forwarded-For headers.
    let site = spawn_split_site(
        &tmp.path().join("allow-state"),
        &["127.0.0.1/32", "127.0.10.0/24"],
        Some(&studio_dir),
    )
    .await;

    let (untrusted_code, _, untrusted_body) = raw_http_from_ip(
        "127.0.0.2",
        site.proxy_addr,
        "POST",
        "/api/v1/users/map",
        &[
            ("X-Forwarded-For", "127.0.0.1"),
            ("X-Real-IP", "127.0.0.1"),
            ("Forwarded", "for=127.0.0.1;proto=https"),
            ("X-Auth-Issuer", ISSUER),
            ("X-Auth-Subject", "attacker-sub"),
        ],
        r#"{"name":"attacker","displayName":"Attacker"}"#,
    )
    .await;
    assert_eq!(untrusted_code, 403, "{untrusted_body}");
    assert!(!untrusted_body.contains("127.0.10.0"));

    // Untrusted peer cannot read operator health or any route on the proxy listener either.
    let (untrusted_root, _, _) =
        raw_http_from_ip("127.0.0.2", site.proxy_addr, "GET", "/", &[], "").await;
    assert_eq!(untrusted_root, 403);
    let (untrusted_subnet, _, _) =
        raw_http_from_ip("127.0.11.5", site.proxy_addr, "GET", "/api/v1/health", &[], "").await;
    assert_eq!(untrusted_subnet, 403);

    // Trusted subnet peer 127.0.10.42 succeeds even when carrying browser X-Forwarded-For.
    let (trusted_code, _, trusted_body) = raw_http_from_ip(
        "127.0.10.42",
        site.proxy_addr,
        "POST",
        "/api/v1/users/map",
        &[
            ("X-Forwarded-For", "203.0.113.77"),
            ("X-Forwarded-Proto", "https"),
            ("X-Auth-Issuer", ISSUER),
            ("X-Auth-Subject", "alice-sub"),
        ],
        r#"{"name":"alice","displayName":"Alice"}"#,
    )
    .await;
    assert_eq!(trusted_code, 200, "{trusted_body}");
    let mapped: Value = serde_json::from_str(&trusted_body).unwrap();
    assert!(
        mapped["address"]
            .as_str()
            .unwrap()
            .starts_with("alice@site-proxy-test~")
    );
}

#[tokio::test]
async fn single_header_identity_validation_local_mapping_and_rbac_authorization() {
    let tmp = tempfile::tempdir().unwrap();
    let site = spawn_split_site(&tmp.path().join("id-state"), &["127.0.0.1"], None).await;

    // Missing both headers -> 401
    let (c_none, _, _) = raw_http_from_ip(
        "127.0.0.1",
        site.proxy_addr,
        "GET",
        "/api/v1/studio/bootstrap",
        &[],
        "",
    )
    .await;
    assert_eq!(c_none, 401);

    // Missing subject, missing issuer, empty/whitespace, X-Chobits-Actor, duplicate issuer,
    // or duplicate subject -> 400 Bad Request.
    let negative_cases: Vec<Vec<(&str, &str)>> = vec![
        vec![("X-Auth-Issuer", ISSUER)],
        vec![("X-Auth-Subject", "alice-sub")],
        vec![("X-Auth-Issuer", "   "), ("X-Auth-Subject", "alice-sub")],
        vec![("X-Auth-Issuer", ISSUER), ("X-Auth-Subject", "   ")],
        vec![
            ("X-Chobits-Actor", "admin@site-proxy-test"),
            ("X-Auth-Issuer", ISSUER),
            ("X-Auth-Subject", "admin-sub"),
        ],
        vec![
            ("X-Auth-Issuer", ISSUER),
            ("X-Auth-Issuer", "https://evil.example/oidc"),
            ("X-Auth-Subject", "admin-sub"),
        ],
        vec![
            ("X-Auth-Issuer", ISSUER),
            ("X-Auth-Subject", "alice-sub"),
            ("X-Auth-Subject", "admin-sub"),
        ],
    ];
    for hdrs in &negative_cases {
        let (code, _, body) = raw_http_from_ip(
            "127.0.0.1",
            site.proxy_addr,
            "GET",
            "/api/v1/studio/bootstrap",
            hdrs,
            "",
        )
        .await;
        assert_eq!(
            code, 400,
            "headers {hdrs:?} should fail with 400, got {code}: {body}"
        );
    }

    // Duplicate headers on /api/v1/users/map must also be rejected with 400.
    let (dup_map_code, _, _) = raw_http_from_ip(
        "127.0.0.1",
        site.proxy_addr,
        "POST",
        "/api/v1/users/map",
        &[
            ("X-Auth-Issuer", ISSUER),
            ("X-Auth-Subject", "alice-sub"),
            ("X-Auth-Subject", "admin-sub"),
        ],
        r#"{"name":"alice","displayName":"Alice"}"#,
    )
    .await;
    assert_eq!(dup_map_code, 400);

    // Unmapped valid single headers -> 401 with details.code == "unmapped_user"
    let (unmapped_code, _, unmapped_body) = raw_http_from_ip(
        "127.0.0.1",
        site.proxy_addr,
        "GET",
        "/api/v1/studio/bootstrap",
        &[("X-Auth-Issuer", ISSUER), ("X-Auth-Subject", "bob-sub")],
        "",
    )
    .await;
    assert_eq!(unmapped_code, 401, "{unmapped_body}");
    let unmapped_json: Value = serde_json::from_str(&unmapped_body).unwrap();
    assert_eq!(unmapped_json["details"]["code"], "unmapped_user");

    // Map admin-sub and bob-sub, then verify RBAC and archived-user rejection (403).
    let (c_admin_map, _, admin_map_body) = raw_http_from_ip(
        "127.0.0.1",
        site.proxy_addr,
        "POST",
        "/api/v1/users/map",
        &[("X-Auth-Issuer", ISSUER), ("X-Auth-Subject", "admin-sub")],
        r#"{"name":"ops","displayName":"Operator"}"#,
    )
    .await;
    assert_eq!(c_admin_map, 200, "{admin_map_body}");
    let admin_addr = serde_json::from_str::<Value>(&admin_map_body).unwrap()["address"]
        .as_str()
        .unwrap()
        .to_owned();
    site.engine.grant_console_admin(&admin_addr).await.unwrap();

    let (c_bob_map, _, bob_map_body) = raw_http_from_ip(
        "127.0.0.1",
        site.proxy_addr,
        "POST",
        "/api/v1/users/map",
        &[("X-Auth-Issuer", ISSUER), ("X-Auth-Subject", "bob-sub")],
        r#"{"name":"bob","displayName":"Bob"}"#,
    )
    .await;
    assert_eq!(c_bob_map, 200, "{bob_map_body}");
    let bob_addr = serde_json::from_str::<Value>(&bob_map_body).unwrap()["address"]
        .as_str()
        .unwrap()
        .to_owned();

    // Admin creates a private thread; non-admin Bob cannot read, post, or close it (403).
    let (th_code, _, th_body) = raw_http_from_ip(
        "127.0.0.1",
        site.proxy_addr,
        "POST",
        "/api/v1/threads",
        &[("X-Auth-Issuer", ISSUER), ("X-Auth-Subject", "admin-sub")],
        r#"{"title":"Ops private thread","body":"Restricted"}"#,
    )
    .await;
    assert_eq!(th_code, 200, "{th_body}");
    let thread_id = serde_json::from_str::<Value>(&th_body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let (bob_read_code, _, _) = raw_http_from_ip(
        "127.0.0.1",
        site.proxy_addr,
        "GET",
        &format!("/api/v1/threads/{thread_id}"),
        &[("X-Auth-Issuer", ISSUER), ("X-Auth-Subject", "bob-sub")],
        "",
    )
    .await;
    assert_eq!(bob_read_code, 403);

    let (bob_patch_code, _, _) = raw_http_from_ip(
        "127.0.0.1",
        site.proxy_addr,
        "PATCH",
        &format!("/api/v1/threads/{thread_id}"),
        &[("X-Auth-Issuer", ISSUER), ("X-Auth-Subject", "bob-sub")],
        r#"{"status":"closed"}"#,
    )
    .await;
    assert_eq!(bob_patch_code, 403);

    // Archived user fails subsequent proxy authentication with 403 Forbidden.
    sqlx::query("UPDATE users SET archived = 1 WHERE site_id = $1 AND address = $2")
        .bind(site.engine.site_id())
        .bind(&bob_addr)
        .execute(site.engine.db.pool())
        .await
        .unwrap();

    let (bob_after_code, _, bob_after_body) = raw_http_from_ip(
        "127.0.0.1",
        site.proxy_addr,
        "GET",
        "/api/v1/studio/bootstrap",
        &[("X-Auth-Issuer", ISSUER), ("X-Auth-Subject", "bob-sub")],
        "",
    )
    .await;
    assert_eq!(bob_after_code, 403, "{bob_after_body}");
}

#[tokio::test]
async fn listener_isolation_keeps_proxy_worker_and_peer_surfaces_separate() {
    let tmp = tempfile::tempdir().unwrap();
    let studio_dir = tmp.path().join("studio");
    std::fs::create_dir_all(&studio_dir).unwrap();
    std::fs::write(studio_dir.join("index.html"), "<html>Studio</html>").unwrap();

    let site = spawn_split_site(
        &tmp.path().join("iso-state"),
        &["127.0.0.1"],
        Some(&studio_dir),
    )
    .await;

    // 1. Proxy listener NEVER exposes static Studio files, root probes, worker, peer, or retired routes (404 JSON).
    for (method, path, body) in [
        ("GET", "/", ""),
        ("GET", "/index.html", ""),
        ("GET", "/healthz", ""),
        ("GET", "/readyz", ""),
        ("GET", "/version", ""),
        ("GET", "/fed/v1/studio/bootstrap", ""),
        (
            "POST",
            "/worker/v1/claim",
            r#"{"worker_id":"w1","harness":"codex"}"#,
        ),
        ("POST", "/api/v1/messages", "{}"),
        ("GET", "/api/v1/mailbox", ""),
        ("POST", "/api/v1/inbox", "{}"),
        ("GET", "/api/v1/inbox", ""),
        ("POST", "/peer/v1/pair", "{}"),
        ("GET", "/api/v1/does-not-exist", ""),
    ] {
        let (code, hdrs, resp_body) = raw_http_from_ip(
            "127.0.0.1",
            site.proxy_addr,
            method,
            path,
            &[
                ("Authorization", &format!("Bearer {WORKER_TOKEN}")),
                ("X-Auth-Issuer", ISSUER),
                ("X-Auth-Subject", "admin-sub"),
            ],
            body,
        )
        .await;
        assert_eq!(
            code, 404,
            "proxy listener must 404 on {method} {path}: {resp_body}"
        );
        assert!(
            hdrs.iter()
                .any(|(k, v)| k == "content-type" && v.contains("application/json")),
            "expected JSON 404 envelope on {path}, got {hdrs:?}"
        );
    }

    // 2. Worker listener accepts valid worker bearer token on /worker/v1/claim, rejects bad token,
    //    rejects x-auth-* headers on worker/agent routes, and 404s on human/peer/legacy routes.
    let claim_payload = json!({
        "worker_id": "w1",
        "worker_instance_id": "11111111-1111-4111-8111-111111111111",
        "harness": "codex",
        "supports_steer": true,
        "lease_seconds": 60,
        "wait_ms": 0,
    });
    let client = reqwest::Client::new();
    let wk_unauth = client
        .post(format!("http://{}/worker/v1/claim", site.worker_addr))
        .json(&claim_payload)
        .send()
        .await
        .unwrap();
    assert_eq!(wk_unauth.status().as_u16(), 401);

    let wk_proxy_hdr = client
        .post(format!("http://{}/worker/v1/claim", site.worker_addr))
        .header("Authorization", format!("Bearer {WORKER_TOKEN}"))
        .header("X-Auth-Issuer", ISSUER)
        .header("X-Auth-Subject", "admin-sub")
        .json(&claim_payload)
        .send()
        .await
        .unwrap();
    assert_eq!(wk_proxy_hdr.status().as_u16(), 400);

    let wk_ok = client
        .post(format!("http://{}/worker/v1/claim", site.worker_addr))
        .header("Authorization", format!("Bearer {WORKER_TOKEN}"))
        .json(&claim_payload)
        .send()
        .await
        .unwrap();
    assert_eq!(wk_ok.status().as_u16(), 204);

    let wk_spoof = client
        .get(format!("http://{}/agent/v1/discover", site.worker_addr))
        .header("X-Auth-Issuer", ISSUER)
        .header("X-Auth-Subject", "admin-sub")
        .send()
        .await
        .unwrap();
    assert_eq!(wk_spoof.status().as_u16(), 401);

    for (method, path) in [
        ("POST", "/api/v1/users/map"),
        ("GET", "/api/v1/studio/bootstrap"),
        ("GET", "/api/v1/projects"),
        ("POST", "/api/v1/messages"),
        ("GET", "/api/v1/mailbox"),
        ("POST", "/api/v1/inbox"),
        ("POST", "/peer/v1/pair"),
        ("POST", "/fed/v1/worker/claim"),
    ] {
        let req = match method {
            "POST" => client
                .post(format!("http://{}{path}", site.worker_addr))
                .json(&json!({})),
            _ => client.get(format!("http://{}{path}", site.worker_addr)),
        };
        let resp = req
            .header("X-Auth-Issuer", ISSUER)
            .header("X-Auth-Subject", "admin-sub")
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status().as_u16(),
            404,
            "worker listener must 404 on {method} {path}"
        );
    }

    // 3. Peer listener 404s on human/Studio, worker, and retired legacy routes even with headers/tokens.
    for (method, path) in [
        ("POST", "/api/v1/users/map"),
        ("GET", "/api/v1/studio/bootstrap"),
        ("POST", "/worker/v1/claim"),
        ("POST", "/api/v1/messages"),
        ("GET", "/api/v1/mailbox"),
        ("POST", "/api/v1/inbox"),
        ("POST", "/fed/v1/peer/pair"),
    ] {
        let req = match method {
            "POST" => client
                .post(format!("http://{}{path}", site.peer_addr))
                .json(&json!({})),
            _ => client.get(format!("http://{}{path}", site.peer_addr)),
        };
        let resp = req
            .header("Authorization", format!("Bearer {WORKER_TOKEN}"))
            .header("X-Auth-Issuer", ISSUER)
            .header("X-Auth-Subject", "admin-sub")
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status().as_u16(),
            404,
            "peer listener must 404 on {method} {path}"
        );
    }
}

#[tokio::test]
async fn operator_health_readiness_and_version_report_status_without_leaking_internals() {
    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join("secret-internal-state-path");
    let site = spawn_split_site(&state_dir, &["127.0.0.1"], None).await;
    let client = reqwest::Client::new();

    for (base, health_paths, ver_paths, ready_paths) in [
        (
            site.proxy_addr,
            vec!["/api/v1/health"],
            vec!["/api/v1/version"],
            vec!["/api/v1/ready"],
        ),
        (
            site.worker_addr,
            vec!["/worker/v1/health", "/healthz"],
            vec!["/worker/v1/version", "/version"],
            vec!["/worker/v1/ready", "/readyz"],
        ),
        (
            site.peer_addr,
            vec!["/peer/v1/health", "/healthz"],
            vec!["/peer/v1/version", "/version"],
            vec!["/peer/v1/ready", "/readyz"],
        ),
    ] {
        for health_path in health_paths {
            let resp = client
                .get(format!("http://{base}{health_path}"))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status().as_u16(), 200);
            let text = resp.text().await.unwrap();
            assert!(!text.contains("secret-internal-state-path"), "{text}");
            assert!(!text.contains(WORKER_TOKEN), "{text}");
            assert!(!text.contains("endpoint"), "health must not leak endpoint: {text}");
            let val: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(val["ok"], true);
            assert_eq!(val["site_id"], "site-proxy-test");
            assert_eq!(val["protocol_version"], 3);
        }

        for ver_path in ver_paths {
            let ver_resp = client
                .get(format!("http://{base}{ver_path}"))
                .send()
                .await
                .unwrap();
            assert_eq!(ver_resp.status().as_u16(), 200);
            let ver_json: Value = ver_resp.json().await.unwrap();
            assert_eq!(ver_json["version"], env!("CARGO_PKG_VERSION"));
            assert_eq!(ver_json["protocol_version"], 3);
            assert_eq!(ver_json["api_version"], "v1");
        }

        for ready_path in ready_paths {
            let ready_resp = client
                .get(format!("http://{base}{ready_path}"))
                .send()
                .await
                .unwrap();
            assert_eq!(ready_resp.status().as_u16(), 200);
            let ready_text = ready_resp.text().await.unwrap();
            assert!(!ready_text.contains("secret-internal-state-path"));
            assert!(!ready_text.contains("site.db"));
            let ready_json: Value = serde_json::from_str(&ready_text).unwrap();
            assert_eq!(ready_json["ready"], true);
            assert_eq!(ready_json["status"], "ready");
            assert_eq!(ready_json["database"], "ok");
            assert_eq!(ready_json["babylon"], "ok");
            assert_eq!(ready_json["aigis"], "ok");
        }
    }

    // Break blob storage directory -> /api/v1/ready must stay HTTP 200 ready:true, status:"degraded"
    // with database:"ok", babylon:"unavailable" without taking core down or leaking paths (`server-spec.md` §8.4).
    std::fs::remove_dir_all(state_dir.join("blobs")).unwrap();
    site.engine.run_coalesced_readiness_probe().await;
    let degraded_resp = client
        .get(format!("http://{}/api/v1/ready", site.proxy_addr))
        .send()
        .await
        .unwrap();
    assert_eq!(degraded_resp.status().as_u16(), 200);
    let degraded_text = degraded_resp.text().await.unwrap();
    assert!(!degraded_text.contains("secret-internal-state-path"), "{degraded_text}");
    let degraded_json: Value = serde_json::from_str(&degraded_text).unwrap();
    assert_eq!(degraded_json["ready"], true);
    assert_eq!(degraded_json["status"], "degraded");
    assert_eq!(degraded_json["database"], "ok");
    assert_eq!(degraded_json["babylon"], "unavailable");
    assert_eq!(degraded_json["aigis"], "ok");

    // Mark shutting down -> /api/v1/ready returns 503 shutting_down.
    site.engine.mark_shutting_down();
    let sd_ready = client
        .get(format!("http://{}/api/v1/ready", site.proxy_addr))
        .send()
        .await
        .unwrap();
    assert_eq!(sd_ready.status().as_u16(), 503);
    let sd_json: Value = sd_ready.json().await.unwrap();
    assert_eq!(sd_json["status"], "shutting_down");
}

#[tokio::test]
async fn studio_static_listener_serves_spa_and_rejects_api_prefixes_with_404() {
    let tmp = tempfile::tempdir().unwrap();
    let studio_dir = tmp.path().join("studio-dist");
    std::fs::create_dir_all(&studio_dir).unwrap();
    std::fs::write(
        studio_dir.join("index.html"),
        "<!doctype html><div id=\"root\">Studio SPA</div>",
    )
    .unwrap();
    std::fs::write(studio_dir.join("app.js"), "console.log('ok');").unwrap();

    // Both generations have the same timestamp in the Nix store.
    std::fs::File::open(studio_dir.join("index.html"))
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
        .unwrap();
    let assets = studio_dir.join("assets");
    std::fs::create_dir(&assets).unwrap();
    std::fs::write(assets.join("app-Ab_1-234.js"), "export {};").unwrap();
    std::fs::write(assets.join("plain.js"), "export {};").unwrap();

    let mounted = spawn_split_site(
        &tmp.path().join("mounted-state"),
        &["127.0.0.1"],
        Some(&studio_dir),
    )
    .await;
    let client = reqwest::Client::new();

    // Mounted static listener serves index.html on / and SPA fallback on client routes, plus static assets.
    for path in ["/", "/index.html", "/threads/123", "/settings/accounts"] {
        let resp = client
            .get(format!("http://{}{path}", mounted.studio_static_addr))
            .header("If-Modified-Since", "Thu, 01 Jan 1970 00:00:01 GMT")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200, "path={path}");
        assert_eq!(resp.headers()["cache-control"], "no-store");
        assert!(!resp.headers().contains_key("last-modified"));
        let body = resp.text().await.unwrap();
        assert!(body.contains("Studio SPA"), "path={path} body={body}");
    }
    for (file, status) in [
        ("app-Ab_1-234.js", 200),
        ("plain.js", 200),
        ("old-Ab_1-234.js", 404),
    ] {
        let resp = client
            .get(format!(
                "http://{}/assets/{file}",
                mounted.studio_static_addr
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), status, "{file}");
        if file == "app-Ab_1-234.js" {
            assert_eq!(
                resp.headers()["cache-control"],
                "public, max-age=31536000, immutable"
            );
        } else {
            assert!(!resp.headers().contains_key("cache-control"));
        }
        assert!(!resp.text().await.unwrap().contains("Studio SPA"));
    }

    let banner = client
        .get(format!("http://{}/studio-banner.json", mounted.studio_static_addr))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(banner, serde_json::json!({"studioBanner": "Lab East"}));

    let js_resp = client
        .get(format!("http://{}/app.js", mounted.studio_static_addr))
        .send()
        .await
        .unwrap();
    assert_eq!(js_resp.status().as_u16(), 200);
    assert!(js_resp.text().await.unwrap().contains("console.log('ok')"));

    // All API/protocol prefixes MUST return plain 404 (never SPA index.html).
    for reserved in [
        "/api",
        "/api/v1/studio/bootstrap",
        "/oauth2",
        "/oauth2/start",
        "/worker",
        "/worker/v1/claim",
        "/agent",
        "/agent/v1/thread",
        "/peer",
        "/peer/v1/pair",
        "/admin",
        "/admin/v1/persons",
        "/internal",
        "/internal/v1/ready",
    ] {
        let resp = client
            .get(format!("http://{}{reserved}", mounted.studio_static_addr))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 404, "reserved={reserved}");
        let body = resp.text().await.unwrap();
        assert!(
            !body.contains("Studio SPA"),
            "reserved prefix {reserved} must not fall back to index.html: {body}"
        );
    }

    // Unmounted static listener serves placeholder HTML on / and 404 on reserved prefixes.
    let unmounted = spawn_split_site(&tmp.path().join("unmounted-state"), &["127.0.0.1"], None).await;
    let placeholder = client
        .get(format!("http://{}/", unmounted.studio_static_addr))
        .send()
        .await
        .unwrap();
    assert_eq!(placeholder.status().as_u16(), 200);
    assert!(
        placeholder
            .text()
            .await
            .unwrap()
            .contains("Chobits Studio bundle not mounted")
    );
    let api_404 = client
        .get(format!(
            "http://{}/api/v1/ready",
            unmounted.studio_static_addr
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(api_404.status().as_u16(), 404);
}

#[tokio::test]
async fn refuses_legacy_sqlite_state_and_handles_http_upgrade_on_v3_state() {
    let tmp = tempfile::tempdir().unwrap();

    // 1. Incompatible legacy v1/v2 SQLite DB MUST be refused clearly without modifying it.
    let legacy_dir = tmp.path().join("legacy-state");
    std::fs::create_dir_all(&legacy_dir).unwrap();
    let legacy_db = legacy_dir.join("site.db");
    {
        let pool = chobits::federation::db::open_sqlite_pool(&legacy_db.to_string_lossy())
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE fed_envelopes (id TEXT PRIMARY KEY);
             CREATE TABLE fed_mailbox_deliveries (seq INTEGER PRIMARY KEY);
             INSERT INTO fed_envelopes (id) VALUES ('preserve-me-v2');",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
    }
    let legacy_cfg = SiteConfig::builder()
        .site_id("site-proxy-test")
        .endpoint("http://127.0.0.1:0")
        .database_url(legacy_db.to_string_lossy().into_owned())
        .state_dir(Some(legacy_dir.clone()))
        .key_path(Some(legacy_dir.join("credentials").join("site-ml-dsa-44.key")))
        .worker_token(Some(WORKER_TOKEN.to_owned()))
        .build();
    let refuse_err = match services::open(legacy_cfg).await {
        Ok(_) => panic!("v3 server must refuse legacy SQLite database"),
        Err(e) => format!("{e:#}"),
    };
    assert!(
        refuse_err.contains("legacy") && refuse_err.contains("fed_envelopes"),
        "unexpected refusal error: {refuse_err}"
    );
    // Verify legacy DB row remained untouched.
    {
        let pool = chobits::federation::db::open_sqlite_pool(&legacy_db.to_string_lossy())
            .await
            .unwrap();
        let preserved: String = sqlx::query_scalar("SELECT id FROM fed_envelopes")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(preserved, "preserve-me-v2");
        pool.close().await;
    }

    // 2. Fresh v3 state survives reopen behind dedicated trusted-peer TCP proxy listener.
    let state_dir = tmp.path().join("v3-state");
    {
        let cfg = SiteConfig::builder()
            .site_id("site-proxy-test")
            .endpoint("http://127.0.0.1:0")
            .database_url(state_dir.join("site.db").to_string_lossy().into_owned())
            .state_dir(Some(state_dir.clone()))
            .key_path(Some(state_dir.join("credentials").join("site-ml-dsa-44.key")))
            .worker_token(Some(WORKER_TOKEN.to_owned()))
            .build();
        let eng = services::open(cfg).await.unwrap();
        let pubkey_before = eng.public_key_b64();
        let unix_like_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let unix_like_addr = unix_like_listener.local_addr().unwrap();
        let app = chobits::federation::http::auth_gateway_routes(eng.clone());
        let srv = tokio::spawn(async move {
            let _ = axum::serve(unix_like_listener, app).await;
        });

        let client = reqwest::Client::new();
        let mapped: Value = client
            .post(format!("http://{unix_like_addr}/api/v1/users/map"))
            .header("X-Auth-Issuer", ISSUER)
            .header("X-Auth-Subject", "admin-sub")
            .json(&json!({"name": "alice", "displayName": "Alice Admin"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let alice_addr = mapped["address"].as_str().unwrap().to_owned();
        eng.grant_console_admin(&alice_addr).await.unwrap();

        let proj_resp = client
            .post(format!("http://{unix_like_addr}/api/v1/projects"))
            .header("X-Auth-Issuer", ISSUER)
            .header("X-Auth-Subject", "admin-sub")
            .json(&json!({"name": "V3 Project", "description": "Created on v3"}))
            .send()
            .await
            .unwrap();
        assert!(proj_resp.status().is_success());
        srv.abort();

        let reopened = spawn_split_site(&state_dir, &["127.0.0.1"], None).await;
        assert_eq!(reopened.engine.public_key_b64(), pubkey_before);

        let (boot_code, _, boot_body) = raw_http_from_ip(
            "127.0.0.1",
            reopened.proxy_addr,
            "GET",
            "/api/v1/studio/bootstrap",
            &[("X-Auth-Issuer", ISSUER), ("X-Auth-Subject", "admin-sub")],
            "",
        )
        .await;
        assert_eq!(boot_code, 200, "{boot_body}");
        let boot_json: Value = serde_json::from_str(&boot_body).unwrap();
        assert_eq!(boot_json["me"]["address"], alice_addr);
        assert_eq!(boot_json["me"]["isAdmin"], true);
        assert!(
            boot_json["projects"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["name"] == "V3 Project")
        );

        // Negative HTTP Upgrade tests:
        for proto in ["websocket", "h2c"] {
            let (code, hdrs, _) = raw_http_from_ip(
                "127.0.0.2",
                reopened.proxy_addr,
                "GET",
                "/api/v1/studio/events",
                &[
                    ("Connection", "Upgrade"),
                    ("Upgrade", proto),
                    ("Sec-WebSocket-Version", "13"),
                    ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
                    ("X-Auth-Issuer", ISSUER),
                    ("X-Auth-Subject", "admin-sub"),
                ],
                "",
            )
            .await;
            assert_eq!(code, 403);
            assert!(!hdrs.iter().any(|(k, _)| k == "upgrade"));
        }

        let (ws_unauth, ws_hdrs, _) = raw_http_from_ip(
            "127.0.0.1",
            reopened.proxy_addr,
            "GET",
            "/api/v1/studio/events",
            &[
                ("Connection", "Upgrade"),
                ("Upgrade", "websocket"),
                ("Sec-WebSocket-Version", "13"),
                ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
            ],
            "",
        )
        .await;
        assert_eq!(ws_unauth, 401);
        assert!(!ws_hdrs.iter().any(|(k, _)| k == "upgrade"));

        let (ws_dup, _, _) = raw_http_from_ip(
            "127.0.0.1",
            reopened.proxy_addr,
            "GET",
            "/api/v1/studio/bootstrap",
            &[
                ("Connection", "Upgrade"),
                ("Upgrade", "websocket"),
                ("X-Auth-Issuer", ISSUER),
                ("X-Auth-Subject", "admin-sub"),
                ("X-Auth-Subject", "other-sub"),
            ],
            "",
        )
        .await;
        assert_eq!(ws_dup, 400);

        let (ws_unknown, _, _) = raw_http_from_ip(
            "127.0.0.1",
            reopened.proxy_addr,
            "GET",
            "/api/v1/ws",
            &[
                ("Connection", "Upgrade"),
                ("Upgrade", "websocket"),
                ("X-Auth-Issuer", ISSUER),
                ("X-Auth-Subject", "admin-sub"),
            ],
            "",
        )
        .await;
        assert_eq!(ws_unknown, 404);

        let (h2c_code, h2c_hdrs, _) = raw_http_from_ip(
            "127.0.0.1",
            reopened.proxy_addr,
            "GET",
            "/api/v1/studio/bootstrap",
            &[
                ("Connection", "Upgrade, HTTP2-Settings"),
                ("Upgrade", "h2c"),
                ("HTTP2-Settings", "AAMAAABkAAQCAAAAAAIAAAAA"),
                ("X-Auth-Issuer", ISSUER),
                ("X-Auth-Subject", "admin-sub"),
            ],
            "",
        )
        .await;
        assert_eq!(h2c_code, 200);
        assert!(!h2c_hdrs.iter().any(|(k, _)| k == "upgrade"));

        let mut sse_resp = client
            .get(format!("http://{}/api/v1/studio/events", reopened.proxy_addr))
            .header("X-Auth-Issuer", ISSUER)
            .header("X-Auth-Subject", "admin-sub")
            .send()
            .await
            .unwrap();
        assert_eq!(sse_resp.status().as_u16(), 200);
        let first_chunk = tokio::time::timeout(Duration::from_secs(3), sse_resp.chunk())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let chunk_str = String::from_utf8_lossy(&first_chunk);
        assert!(chunk_str.contains("event: hello"), "{chunk_str}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn cli_serve_selects_one_auth_gateway_and_supports_credential_rotation() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = env!("CARGO_BIN_EXE_chobits");

    let pick_port = || {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let wk_port1 = pick_port();
    let sock1 = tmp.path().join("gateway.sock");
    let state1 = tmp.path().join("state1");
    let tok_file = tmp.path().join("worker-token");
    std::fs::write(&tok_file, format!("{WORKER_TOKEN}\n")).unwrap();

    // 1. The Unix socket serves Studio without a TCP gateway listener.
    let mut child1 = tokio::process::Command::new(bin)
        .args([
            "serve",
            "--site-id",
            "unix-site",
            "--listen",
            &format!("127.0.0.1:{wk_port1}"),
            "--auth-gateway-socket",
            &sock1.to_string_lossy(),
            "--state-dir",
            &state1.to_string_lossy(),
        ])
        .env("CHOBITS_INTERNAL_CORE_LISTEN_ADDR", "127.0.0.1:0")
        .env("CHOBITS_WORKER_TOKEN_FILE", &tok_file)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    for _ in 0..60 {
        if sock1.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let mut unix_stream = tokio::net::UnixStream::connect(&sock1).await.unwrap();
    unix_stream
        .write_all(b"GET /api/v1/ready HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut unix_buf = Vec::new();
    unix_stream.read_to_end(&mut unix_buf).await.unwrap();
    let unix_resp = String::from_utf8_lossy(&unix_buf);
    assert!(unix_resp.starts_with("HTTP/1.1 200"), "{unix_resp}");

    let _ = child1.kill().await;
    let _ = child1.wait().await;

    // 2. TCP mode replaces a Unix socket provided by the environment.
    let wk_port2 = pick_port();
    let px_port2 = pick_port();
    let sock2 = tmp.path().join("disabled.sock");
    let state2 = tmp.path().join("state2");
    let mut child2 = tokio::process::Command::new(bin)
        .args([
            "serve",
            "--site-id",
            "tcp-only-site",
            "--listen",
            &format!("127.0.0.1:{wk_port2}"),
            "--auth-gateway-listen",
            &format!("127.0.0.1:{px_port2}"),
            "--trusted-auth-gateway",
            "127.0.0.1",
            "--state-dir",
            &state2.to_string_lossy(),
        ])
        .env("CHOBITS_AUTH_GATEWAY_SOCKET", &sock2)
        .env("CHOBITS_INTERNAL_CORE_LISTEN_ADDR", "127.0.0.1:0")
        .env("CHOBITS_WORKER_TOKEN_FILE", &tok_file)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    let px_addr2: SocketAddr = format!("127.0.0.1:{px_port2}").parse().unwrap();
    let mut ready2 = false;
    for _ in 0..60 {
        if tokio::net::TcpStream::connect(px_addr2).await.is_ok() {
            ready2 = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        ready2,
        "chobits serve failed to bind TCP-only proxy listener"
    );
    assert!(!sock2.exists(), "Unix socket should not exist in TCP mode");
    let (ok_tcp2, _, _) =
        raw_http_from_ip("127.0.0.1", px_addr2, "GET", "/api/v1/ready", &[], "").await;
    assert_eq!(ok_tcp2, 200);
    let (deny_tcp, _, _) =
        raw_http_from_ip("127.0.0.2", px_addr2, "GET", "/api/v1/ready", &[], "").await;
    assert_eq!(deny_tcp, 403);

    let _ = child2.kill().await;
    let _ = child2.wait().await;

    // 3. Runtime CHOBITS_WORKER_TOKEN_FILE overrides stale inline `worker.token` in chobits.json,
    //    and supports credential rotation across restarts.
    let wk_port3 = pick_port();
    let px_port3 = pick_port();
    let state3 = tmp.path().join("state3");
    let stale_cfg = tmp.path().join("stale-inline.json");
    std::fs::write(
        &stale_cfg,
        serde_json::to_string_pretty(&json!({
            "site": {
                "id": "rot-site",
                "state_dir": state3,
                "http": {
                    "listen_addr": format!("127.0.0.1:{wk_port3}"),
                    "proxy_listen_addr": format!("127.0.0.1:{px_port3}"),
                    "trusted_proxies": ["127.0.0.1"],
                    "enable_proxy_socket": false,
                }
            },
            "worker": {
                "token": "dummy-stale-inline-token"
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let rot_tok_file = tmp.path().join("rotated-worker-token");
    let claim_body = json!({
        "worker_id": "w1",
        "worker_instance_id": "11111111-1111-4111-8111-111111111111",
        "harness": "codex",
        "supports_steer": true,
        "lease_seconds": 60,
        "wait_ms": 0,
    });
    let client = reqwest::Client::new();

    for expected_tok in ["dummy-rotated-token-v1", "dummy-rotated-token-v2"] {
        std::fs::write(&rot_tok_file, format!("{expected_tok}\n")).unwrap();
        let mut child3 = tokio::process::Command::new(bin)
            .args(["serve", "--config", &stale_cfg.to_string_lossy()])
            .env("CHOBITS_INTERNAL_CORE_LISTEN_ADDR", "127.0.0.1:0")
            .env("CHOBITS_WORKER_TOKEN_FILE", &rot_tok_file)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();

        let wk_addr3: SocketAddr = format!("127.0.0.1:{wk_port3}").parse().unwrap();
        for _ in 0..60 {
            if tokio::net::TcpStream::connect(wk_addr3).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let stale_res = client
            .post(format!("http://{wk_addr3}/worker/v1/claim"))
            .header("Authorization", "Bearer dummy-stale-inline-token")
            .json(&claim_body)
            .send()
            .await
            .unwrap();
        assert_eq!(stale_res.status().as_u16(), 401);

        let valid_res = client
            .post(format!("http://{wk_addr3}/worker/v1/claim"))
            .header("Authorization", format!("Bearer {expected_tok}"))
            .json(&claim_body)
            .send()
            .await
            .unwrap();
        assert_eq!(valid_res.status().as_u16(), 204);

        let ver_json: Value = client
            .get(format!("http://127.0.0.1:{px_port3}/api/v1/version"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ver_json["protocol_version"], 3);
        assert_eq!(ver_json["version"], env!("CARGO_PKG_VERSION"));

        let _ = child3.kill().await;
        let _ = child3.wait().await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn console_admin_grant_admin_socket_0600_domain_guard_and_web_peering_unmounted() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let bin = env!("CARGO_BIN_EXE_chobits");

    // 1. Database domain-mismatch guard rejects reopening an initialized DB under a different domain.
    let db_guard_dir = tmp.path().join("guard-state");
    let db_path = db_guard_dir.join("site.db").to_string_lossy().into_owned();
    {
        let cfg_a = SiteConfig::builder()
            .site_id("alpha.example.com")
            .endpoint("http://127.0.0.1:0")
            .database_url(&db_path)
            .state_dir(Some(db_guard_dir.clone()))
            .key_path(Some(db_guard_dir.join("credentials").join("site-ml-dsa-44.key")))
            .worker_token(Some(WORKER_TOKEN.to_owned()))
            .build();
        let _eng_a = services::open(cfg_a).await.unwrap();
    }
    let cfg_b = SiteConfig::builder()
        .site_id("beta.example.com")
        .endpoint("http://127.0.0.1:0")
        .database_url(&db_path)
        .state_dir(Some(db_guard_dir.clone()))
        .key_path(Some(db_guard_dir.join("credentials").join("site-ml-dsa-44.key")))
        .worker_token(Some(WORKER_TOKEN.to_owned()))
        .build();
    let mismatch_err = match services::open(cfg_b).await {
        Ok(_) => panic!("expected domain mismatch error when reopening alpha DB as beta"),
        Err(e) => format!("{e:#}"),
    };
    assert!(
        mismatch_err.contains("alpha.example.com") && mismatch_err.contains("beta.example.com"),
        "unexpected error: {mismatch_err}"
    );

    // 2. Live `chobits serve` starts with 0 admins, binds 0600 `admin.sock`, unmounts web `/api/v1/peers/*`,
    //    serves `chobits peer list` over `admin.sock`, and honors live `chobits person admin` / `chobits person login`.
    let wk_port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let px_port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let state_dir = tmp.path().join("live-state");
    let admin_sock = tmp.path().join("admin.sock");
    let tok_file = tmp.path().join("wk.tok");
    std::fs::write(&tok_file, format!("{WORKER_TOKEN}\n")).unwrap();

    let mut srv = tokio::process::Command::new(bin)
        .args([
            "serve",
            "--domain",
            "console.example.com",
            "--listen",
            &format!("127.0.0.1:{wk_port}"),
            "--auth-gateway-listen",
            &format!("127.0.0.1:{px_port}"),
            "--trusted-auth-gateway",
            "127.0.0.1/32",
            "--admin-socket",
            &admin_sock.to_string_lossy(),
            "--state-dir",
            &state_dir.to_string_lossy(),
        ])
        .env("CHOBITS_INTERNAL_CORE_LISTEN_ADDR", "127.0.0.1:0")
        .env("CHOBITS_WORKER_TOKEN_FILE", &tok_file)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    let px_addr: SocketAddr = format!("127.0.0.1:{px_port}").parse().unwrap();
    let mut ready = false;
    for _ in 0..60 {
        if admin_sock.exists() && tokio::net::TcpStream::connect(px_addr).await.is_ok() {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready, "chobits serve did not become ready with admin.sock");

    let mode = std::fs::metadata(&admin_sock).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o600,
        "admin.sock must have strict 0600 permissions (got {mode:o})"
    );

    let peer_list_out = tokio::process::Command::new(bin)
        .args([
            "peer",
            "list",
            "--admin-socket",
            &admin_sock.to_string_lossy(),
        ])
        .output()
        .await
        .unwrap();
    assert!(
        peer_list_out.status.success(),
        "chobits peer list failed: {}",
        String::from_utf8_lossy(&peer_list_out.stderr)
    );
    let peer_list_json: Value = serde_json::from_slice(&peer_list_out.stdout).unwrap();
    assert_eq!(peer_list_json, json!([]));

    let client = reqwest::Client::new();
    let mapped: Value = client
        .post(format!("http://{px_addr}/api/v1/users/map"))
        .header("X-Auth-Issuer", ISSUER)
        .header("X-Auth-Subject", "alice-sub")
        .json(&json!({ "name": "alice", "displayName": "Alice Console" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alice_addr = mapped["address"].as_str().unwrap().to_owned();

    let boot_before: Value = client
        .get(format!("http://{px_addr}/api/v1/studio/bootstrap"))
        .header("X-Auth-Issuer", ISSUER)
        .header("X-Auth-Subject", "alice-sub")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(boot_before["me"]["address"], alice_addr);
    assert_eq!(boot_before["me"]["isAdmin"], false);

    let grant_out = tokio::process::Command::new(bin)
        .args([
            "person",
            "admin",
            "alice",
            "--admin-socket",
            &admin_sock.to_string_lossy(),
            "--non-interactive",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        grant_out.status.success(),
        "chobits person admin failed: {}",
        String::from_utf8_lossy(&grant_out.stderr)
    );

    let boot_after: Value = client
        .get(format!("http://{px_addr}/api/v1/studio/bootstrap"))
        .header("X-Auth-Issuer", ISSUER)
        .header("X-Auth-Subject", "alice-sub")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(boot_after["me"]["isAdmin"], true);

    // Pre-provisioning a human login via `chobits person login` allows immediate proxy access without /api/v1/users/map.
    let login_out = tokio::process::Command::new(bin)
        .args([
            "person",
            "login",
            "--admin-socket",
            &admin_sock.to_string_lossy(),
            "--issuer",
            ISSUER,
            "--subject",
            "carol-sub",
            "--name",
            "carol",
            "--display-name",
            "Carol Preprovisioned",
            "--non-interactive",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        login_out.status.success(),
        "chobits person login failed: {}",
        String::from_utf8_lossy(&login_out.stderr)
    );
    let carol_boot_res = client
        .get(format!("http://{px_addr}/api/v1/studio/bootstrap"))
        .header("X-Auth-Issuer", ISSUER)
        .header("X-Auth-Subject", "carol-sub")
        .send()
        .await
        .unwrap();
    assert_eq!(carol_boot_res.status().as_u16(), 200);
    let carol_boot: Value = carol_boot_res.json().await.unwrap();
    assert!(
        carol_boot["me"]["address"]
            .as_str()
            .unwrap()
            .starts_with("carol@console.example.com~")
    );
    assert_eq!(carol_boot["me"]["isAdmin"], false);

    // Manual peering endpoints remain unmounted (404) on the human web proxy even for site admins.
    let web_peer_res = client
        .post(format!("http://{px_addr}/api/v1/peers/pair"))
        .header("X-Auth-Issuer", ISSUER)
        .header("X-Auth-Subject", "alice-sub")
        .json(&json!({ "peerEndpoint": "https://other.example.com:8788" }))
        .send()
        .await
        .unwrap();
    assert_eq!(web_peer_res.status().as_u16(), 404);
    for port in [px_port, wk_port] {
        let res = client
            .post(format!("http://127.0.0.1:{port}/admin/v1/persons"))
            .header("X-Auth-Issuer", ISSUER)
            .header("X-Auth-Subject", "alice-sub")
            .bearer_auth(WORKER_TOKEN)
            .json(&json!({ "action": "archive", "user": "alice" }))
            .send()
            .await
            .unwrap();
        assert!(!res.status().is_success(), "person admin route exposed on {port}");
    }

    let _ = srv.kill().await;
    let _ = srv.wait().await;
}

#[cfg(unix)]
#[tokio::test]
async fn headless_site_keeps_worker_and_admin_interfaces_without_studio() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    let gateway = runtime.join("proxy/http.sock");
    let admin = runtime.join("admin.sock");
    let worker = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let config = dir.path().join("config.json");
    std::fs::write(
        &config,
        json!({
            "paths": { "state_dir": dir.path(), "runtime_dir": runtime },
            "site": {
                "id": "headless",
                "worker_api": { "listen_addr": worker.to_string() },
                "auth_gateway": { "socket_path": gateway }
            }
        })
        .to_string(),
    )
    .unwrap();

    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_chobits"))
        .args(["serve", "--no-auth-gateway", "--config"])
        .arg(&config)
        .env_clear()
        .env("CHOBITS_WORKER_TOKEN", WORKER_TOKEN)
        .env("CHOBITS_INTERNAL_CORE_LISTEN_ADDR", "127.0.0.1:0")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    for _ in 0..100 {
        if admin.exists() && tokio::net::TcpStream::connect(worker).await.is_ok() {
            break;
        }
        assert!(child.try_wait().unwrap().is_none());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(tokio::net::UnixStream::connect(&admin).await.is_ok());
    assert!(!gateway.exists());
    assert!(!runtime.join("studio/http.sock").exists());
    let (status, _, body) = raw_http_from_ip("127.0.0.1", worker, "GET", "/readyz", &[], "").await;
    assert_eq!(status, 200);
    let ready: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(ready["babylon"], "unavailable");
    assert_eq!(ready["aigis"], "unavailable");
    assert!(!dir.path().join("blobs").exists());
    assert!(!dir.path().join("workspaces").exists());
    let (status, _, _) = raw_http_from_ip(
        "127.0.0.1",
        worker,
        "GET",
        "/api/v1/studio/bootstrap",
        &[],
        "",
    )
    .await;
    assert_eq!(status, 404);

    let report = tokio::process::Command::new(env!("CARGO_BIN_EXE_chobits"))
        .args(["status", "--json", "--config"])
        .arg(config)
        .env_clear()
        .env("CHOBITS_NO_AUTH_GATEWAY", "true")
        .output()
        .await
        .unwrap();
    let payload: Value = serde_json::from_slice(&report.stdout).unwrap();
    assert_eq!(payload["healthy"], true);
    assert_eq!(payload.get("auth_gateway"), Some(&Value::Null));
    assert_eq!(payload.get("studio_static"), Some(&Value::Null));
    child.kill().await.unwrap();
}

#[tokio::test]
async fn tcp_gateway_denies_requests_if_the_service_omits_peer_metadata() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = chobits::federation::http::restrict_gateway_peers(
        Router::new().route("/", get(|| async { "ok" })),
        vec![parse_gateway_net("127.0.0.1").unwrap()],
    );
    // Deliberately omit into_make_service_with_connect_info.
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let (status, _, _) = raw_http_from_ip("127.0.0.1", addr, "GET", "/", &[], "").await;
    server.abort();
    assert_eq!(status, 403);
}
