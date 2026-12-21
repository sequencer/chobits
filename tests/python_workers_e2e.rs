//! End-to-end integration tests exercising real Python worker processes
//! (`workers/chobits-worker-agy`, `workers/chobits-worker-codex`, and `workers/chobits-worker-omp`)
//! against a live local `chobits` HTTP server with fake CLI scripts in tempdirs.

use chobits::federation::studio_store::{CreateThreadReq, SpawnAgentReq, SubmitPostReq};
use chobits::federation::types::{Address, AgentPolicyRule, CorrespondentKind};
use chobits::federation::worker_api::TurnFramesResponse;
use chobits::federation::{FederationEngine, SiteConfig};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use tokio::net::TcpListener;

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn repo_workers_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("workers")
}

fn write_executable(path: &Path, content: &str) {
    fs::write(path, content).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

async fn spawn_live_server(
    dir: &Path,
    site_id: &str,
    worker_token: &str,
) -> (FederationEngine, String, Vec<tokio::task::JoinHandle<()>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let endpoint = format!("http://{addr}");
    let state_dir = dir.join(format!("{site_id}-state"));
    let cfg = SiteConfig::builder()
        .site_id(site_id)
        .endpoint(endpoint.clone())
        .database_url(dir.join(format!("{site_id}.db")).to_string_lossy().into_owned())
        .state_dir(Some(state_dir.clone()))
        .workspaces_dir(Some(state_dir.join("workspaces")))
        .key_path(Some(state_dir.join("site-ml-dsa-44.key")))
        .worker_token(Some(worker_token.to_owned()))
        .build();
    let engine = FederationEngine::open(cfg).await.unwrap();
    let mut handles = engine.spawn_background_tasks();
    let router = chobits::federation::http::routes(engine.clone());
    handles.push(tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    }));
    (engine, endpoint, handles)
}

async fn wait_until<F, Fut>(timeout: Duration, mut pred: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if pred().await {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for Python worker E2E condition"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn e2e_python_worker_agy_against_live_server() {
    let tmp = tempfile::tempdir().unwrap();
    let worker_token = "py-agy-worker-secret";
    let (engine, base_url, handles) = spawn_live_server(tmp.path(), "py-agy-site", worker_token).await;

    let owner = engine
        .ensure_human_user("https://idp.example", "sub-owner", "owner", "Owner")
        .await
        .unwrap();
    let worker_addr = Address::new("agy", "py-agy-site").unwrap();
    engine
        .register_correspondent(
            &worker_addr,
            CorrespondentKind::Service,
            "Antigravity CLI worker",
            json!({ "harness": "agy", "permission": "full-access" }),
            false,
            false,
        )
        .await
        .unwrap();

    let agent_dto = engine
        .spawn_studio_agent(
            &owner,
            SpawnAgentReq {
                name: Some("antigrav".into()),
                display_name: Some("Antigrav".into()),
                worker_address: worker_addr.as_canonical(),
                model: Some("gemini-test".into()),
                reasoning_effort: Some("medium".into()),
                sandbox_mode: Some("full-access".into()),
                origin_thread_id: None,
                initial_policy: Some(AgentPolicyRule {
                    agent_address: "antigrav@py-agy-site".into(),
                    access_mode: "local".into(),
                    allow: vec![owner.address.as_canonical()],
                    hold: vec![],
                    approvers: vec![owner.address.as_canonical()],
                    sharable: false,
                    unmatched_action: "allow".into(),
                }),
            },
            None,
        )
        .await
        .unwrap();
    let agent_addr = agent_dto.address.clone();

    // Fake `agy` CLI script in tempdir:
    // - Verifies `--input-format text --output-format stream-json --mode auto --dangerously-skip-permissions`
    // - Creates `report.txt` in cwd and returns `chobits-file://report.txt`
    // - On resume with `--conversation agy-sid-001` when prompt contains `TRIGGER_SESSION_LOST`,
    //   exits non-zero with `"conversation agy-sid-001 not found"` so `chobits-worker-agy`
    //   commits `session_lost` and recovers on a fresh `agy-sid-002` session!
    let fake_agy = tmp.path().join("fake-agy");
    let log_file = tmp.path().join("agy-invocations.jsonl");
    write_executable(
        &fake_agy,
        &format!(
            r#"#!/usr/bin/env python3
import json, os, sys
args = sys.argv[1:]
if args == ["login", "--status"]:
    print("Logged in", flush=True)
    sys.exit(0)
if args[:2] == ["conversations", "clean"]:
    with open({log_path:?}, "a", encoding="utf-8") as fh:
        fh.write(json.dumps({{"clean_args": args}}) + "\n")
    sys.exit(0)
prompt = sys.stdin.read()
with open({log_path:?}, "a", encoding="utf-8") as fh:
    fh.write(json.dumps({{"args": args, "cwd": os.getcwd(), "prompt_len": len(prompt), "is_btw": "[BTW Side Request]" in prompt}}) + "\n")

if "[BTW Side Request]" in prompt:
    assert "--mode" in args and "plan" in args, args
    assert "--conversation" not in args, args
    assert "--dangerously-skip-permissions" not in args, args
    print(json.dumps({{"event": "init", "session_id": "agy-btw-ephem"}}), flush=True)
    print(json.dumps({{"event": "result", "status": "COMPLETED", "session_id": "agy-btw-ephem", "response": "AGY BTW SUMMARY"}}), flush=True)
    sys.exit(0)

assert "--input-format" in args and "text" in args, args
assert "--output-format" in args and "stream-json" in args, args
assert "--mode" in args and "auto" in args, args
assert "--dangerously-skip-permissions" in args, args

conv = None
if "--conversation" in args:
    conv = args[args.index("--conversation") + 1]

if conv == "agy-sid-001" and "TRIGGER_SESSION_LOST" in prompt:
    sys.stderr.write("Error: conversation agy-sid-001 not found\n")
    sys.stderr.flush()
    sys.exit(1)

sid = conv if conv else ("agy-sid-002" if "TRIGGER_SESSION_LOST" in prompt else "agy-sid-001")
with open("report.txt", "w", encoding="utf-8") as rf:
    rf.write("generated by fake agy\n")

print(json.dumps({{"event": "init", "session_id": sid}}), flush=True)
print(json.dumps({{
    "event": "step_update",
    "step_update": {{
        "step_index": 1,
        "state": "ACTIVE",
        "step_type": "tool",
        "tool_name": "run_command",
        "tool_info": {{"parameters": {{"CommandLine": "ls -la"}}}}
    }}
}}), flush=True)
print(json.dumps({{
    "event": "step_update",
    "step_update": {{
        "step_index": 1,
        "state": "DONE",
        "step_type": "tool",
        "tool_name": "run_command",
        "duration_seconds": 0.15,
        "tool_info": {{"parameters": {{"CommandLine": "ls -la"}}}}
    }}
}}), flush=True)
print(json.dumps({{"event": "step_update", "step_type": "text", "text_delta": "Fake agy working..."}}), flush=True)
print(json.dumps({{
    "event": "result",
    "status": "COMPLETED",
    "session_id": sid,
    "response": f"Fake agy reply on {{sid}} with chobits-file://report.txt"
}}), flush=True)
"#,
            log_path = log_file.to_string_lossy()
        ),
    );

    let worker_script = repo_workers_dir().join("chobits-worker-agy");
    let worker_state = tmp.path().join("worker-agy-state");
    let child = Command::new("python3")
        .arg(&worker_script)
        .env_remove("CHOBITS_BWRAP_BIN")
        .env_remove("CHOBITS_SANDBOX_MASK_PATHS")
        .env_remove("CHOBITS_PROXY_SOCKET")
        .env("PYTHONPATH", repo_workers_dir())
        .env("CHOBITS_SERVER_URL", &base_url)
        .env("CHOBITS_WORKER_TOKEN", worker_token)
        .env("CHOBITS_WORKER_ID", "w-agy-e2e")
        .env("CHOBITS_HARNESS_NAME", "agy")
        .env("CHOBITS_AGY_BIN", &fake_agy)
        .env("CHOBITS_STATE_DIR", &worker_state)
        .env(
            "CHOBITS_WORKSPACES_DIR",
            engine.config.effective_workspaces_dir(),
        )
        .env("CHOBITS_POLL_INTERVAL_MS", "50")
        .env("CHOBITS_HEARTBEAT_INTERVAL_MS", "500")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _worker_guard = ChildGuard(child);

    // 1. Create Thread mentioning @antigrav -> real `chobits-worker-agy` claims, spawns `fake-agy`,
    //    promotes `chobits-file://report.txt`, and publishes ThreadPost!
    let th = engine
        .create_studio_thread(
            &owner,
            CreateThreadReq {
                title: "Python agy worker E2E".into(),
                prompt: format!("@{} please run fake agy", agent_addr),
                project_id: None,
                summary_agent: None,
                labels: vec![],
                spawn_agent: None,
            },
        )
        .await
        .unwrap();

    wait_until(Duration::from_secs(15), || async {
        let dto = engine.get_studio_thread(&owner, &th.id).await.unwrap();
        dto.items.iter().any(|it| match it {
            chobits::federation::studio_store::ThreadTimelineItemDto::Post(p) => {
                p.body.contains("Fake agy reply on agy-sid-001") && !p.attachments.is_empty()
            }
            _ => false,
        })
    })
    .await;

    // Verify TurnFrames persisted from fake-agy stdout NDJSON!
    let turns = engine
        .list_conversation_turns(&owner, &agent_addr.parse().unwrap())
        .await
        .unwrap();
    assert_eq!(turns.len(), 1);
    let turn1_id: uuid::Uuid = turns[0]["turn_id"].as_str().unwrap().parse().unwrap();
    let frames: TurnFramesResponse = engine.get_turn_frames(&owner, turn1_id, None, 0).await.unwrap();
    assert!(frames.frames.len() >= 2);

    // Verify translated v1 working-status event persisted on the completed Studio run.
    let th_after_1 = engine.get_studio_thread(&owner, &th.id).await.unwrap();
    assert!(th_after_1.items.iter().any(|it| match it {
        chobits::federation::studio_store::ThreadTimelineItemDto::Run(r) => {
            r.events.iter().any(|ev| {
                ev.kind == "tool"
                    && ev.status.as_deref() == Some("done")
                    && ev.label == "run_command"
                    && ev.detail == "ls -la"
            })
        }
        _ => false,
    }));

    // 2. Post `TRIGGER_SESSION_LOST` -> `chobits-worker-agy` detects unknown conversation,
    //    commits `session_lost`, server inherits new UUID, and worker completes on `agy-sid-002`!
    engine
        .submit_studio_post(
            &owner,
            &th.id,
            SubmitPostReq {
                body: format!("@{} TRIGGER_SESSION_LOST", agent_addr),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    wait_until(Duration::from_secs(15), || async {
        let dto = engine.get_studio_thread(&owner, &th.id).await.unwrap();
        dto.items.iter().any(|it| match it {
            chobits::federation::studio_store::ThreadTimelineItemDto::Post(p) => {
                p.body.contains("Fake agy reply on agy-sid-002")
            }
            _ => false,
        })
    })
    .await;

    let inv_log = fs::read_to_string(&log_file).unwrap();
    assert!(inv_log.lines().count() >= 3);

    // 3. Configure summary_agent (using the post-recovery active agent address) and trigger
    //    refresh_studio_summary -> runs via /btw in plan mode without --conversation and
    //    preserves bound session_id `agy-sid-002`!
    let recovered_addr = engine
        .get_studio_thread(&owner, &th.id)
        .await
        .unwrap()
        .participants
        .iter()
        .find(|p| p.address.starts_with("antigrav@py-agy-site~") && p.address != agent_addr)
        .map(|p| p.address.clone())
        .unwrap_or_else(|| agent_addr.clone());
    engine
        .set_studio_summary_agent(
            &owner,
            &th.id,
            chobits::federation::studio_store::SetSummaryAgentReq {
                summary_agent: Some(recovered_addr),
            },
        )
        .await
        .unwrap();
    engine.refresh_studio_summary(&owner, &th.id).await.unwrap();
    wait_until(Duration::from_secs(15), || async {
        let dto = engine.get_studio_thread(&owner, &th.id).await.unwrap();
        dto.summary.contains("AGY BTW SUMMARY")
    })
    .await;
    let inv_after_btw = fs::read_to_string(&log_file).unwrap();
    assert!(inv_after_btw.contains("\"is_btw\": true"), "{inv_after_btw}");
    assert!(inv_after_btw.contains("\"clean_args\""), "{inv_after_btw}");

    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_python_worker_codex_against_live_server() {
    let tmp = tempfile::tempdir().unwrap();
    let worker_token = "py-codex-worker-secret";
    let (engine, base_url, handles) =
        spawn_live_server(tmp.path(), "py-codex-site", worker_token).await;

    let owner = engine
        .ensure_human_user("https://idp.example", "sub-owner", "owner", "Owner")
        .await
        .unwrap();
    let worker_addr = Address::new("codex", "py-codex-site").unwrap();
    engine
        .register_correspondent(
            &worker_addr,
            CorrespondentKind::Service,
            "Codex CLI worker",
            json!({ "harness": "codex", "permission": "workspace-write" }),
            false,
            false,
        )
        .await
        .unwrap();

    let agent_dto = engine
        .spawn_studio_agent(
            &owner,
            SpawnAgentReq {
                name: Some("codexer".into()),
                display_name: Some("Codexer".into()),
                worker_address: worker_addr.as_canonical(),
                model: None,
                reasoning_effort: None,
                sandbox_mode: Some("workspace-write".into()),
                origin_thread_id: None,
                initial_policy: Some(AgentPolicyRule {
                    agent_address: "codexer@py-codex-site".into(),
                    access_mode: "local".into(),
                    allow: vec![owner.address.as_canonical()],
                    hold: vec![],
                    approvers: vec![owner.address.as_canonical()],
                    sharable: false,
                    unmatched_action: "allow".into(),
                }),
            },
            None,
        )
        .await
        .unwrap();
    let agent_addr = agent_dto.address.clone();

    // Fake `codex app-server --listen stdio://` JSON-RPC script in tempdir.
    let fake_codex = tmp.path().join("fake-codex");
    write_executable(
        &fake_codex,
        r#"#!/usr/bin/env python3
import json, sys

if sys.argv[1:3] == ["login", "status"]:
    print("Logged in", flush=True)
    sys.exit(0)

assert sys.argv[1:] == ["app-server", "--listen", "stdio://"], sys.argv[1:]
active_tid = "codex-th-001"
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        print(json.dumps({"jsonrpc": "2.0", "id": req_id, "result": {"userAgent": "fake-codex/1.0"}}), flush=True)
    elif method == "initialized":
        pass
    elif method == "thread/start":
        active_tid = "codex-th-001"
        print(json.dumps({"jsonrpc": "2.0", "id": req_id, "result": {"thread": {"id": active_tid}}}), flush=True)
    elif method == "thread/fork":
        active_tid = f"fork-{params.get('threadId') or 'codex-th-001'}"
        assert params.get("ephemeral") is True, params
        assert params.get("sandbox") == "read-only", params
        print(json.dumps({"jsonrpc": "2.0", "id": req_id, "result": {"thread": {"id": active_tid}}}), flush=True)
    elif method == "thread/resume":
        active_tid = params.get("threadId") or "codex-th-001"
        print(json.dumps({"jsonrpc": "2.0", "id": req_id, "result": {"thread": {"id": active_tid}}}), flush=True)
    elif method == "turn/start":
        tid = params.get("threadId") or active_tid
        text = ((params.get("input") or [{}])[0]).get("text") or ""
        print(json.dumps({"jsonrpc": "2.0", "id": req_id, "result": {"turn": {"id": "t-1"}}}), flush=True)
        print(json.dumps({"jsonrpc": "2.0", "method": "turn/started", "params": {"threadId": tid, "turn": {"id": "t-1"}}}), flush=True)
        if "[BTW Side Request]" in text:
            print(json.dumps({"jsonrpc": "2.0", "method": "item/agentMessage/delta", "params": {"threadId": tid, "delta": f"CODEX BTW SUMMARY on {tid}"}}), flush=True)
            print(json.dumps({"jsonrpc": "2.0", "method": "turn/completed", "params": {"threadId": tid, "turn": {"id": "t-1", "status": "completed"}}}), flush=True)
        else:
            print(json.dumps({"jsonrpc": "2.0", "method": "item/started", "params": {"threadId": tid, "item": {"id": "cmd-e2e-1", "type": "commandExecution", "command": ["git", "status"]}}}), flush=True)
            print(json.dumps({"jsonrpc": "2.0", "method": "item/completed", "params": {"threadId": tid, "item": {"id": "cmd-e2e-1", "type": "commandExecution", "command": ["git", "status"], "exitCode": 0, "durationMs": 42}}}), flush=True)
            print(json.dumps({"jsonrpc": "2.0", "method": "item/agentMessage/delta", "params": {"threadId": tid, "delta": f"Codex reply on {tid}"}}), flush=True)
            print(json.dumps({"jsonrpc": "2.0", "method": "turn/completed", "params": {"threadId": tid, "turn": {"id": "t-1", "status": "completed"}}}), flush=True)
"#,
    );

    let worker_script = repo_workers_dir().join("chobits-worker-codex");
    let worker_state = tmp.path().join("worker-codex-state");
    let child = Command::new("python3")
        .arg(&worker_script)
        .env_remove("CHOBITS_BWRAP_BIN")
        .env_remove("CHOBITS_SANDBOX_MASK_PATHS")
        .env_remove("CHOBITS_PROXY_SOCKET")
        .env("PYTHONPATH", repo_workers_dir())
        .env("CHOBITS_SERVER_URL", &base_url)
        .env("CHOBITS_WORKER_TOKEN", worker_token)
        .env("CHOBITS_WORKER_ID", "w-codex-e2e")
        .env("CHOBITS_HARNESS_NAME", "codex")
        .env("CHOBITS_CODEX_BIN", &fake_codex)
        .env("CHOBITS_STATE_DIR", &worker_state)
        .env(
            "CHOBITS_WORKSPACES_DIR",
            engine.config.effective_workspaces_dir(),
        )
        .env("CHOBITS_POLL_INTERVAL_MS", "50")
        .env("CHOBITS_HEARTBEAT_INTERVAL_MS", "500")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _worker_guard = ChildGuard(child);

    let th = engine
        .create_studio_thread(
            &owner,
            CreateThreadReq {
                title: "Python codex worker E2E".into(),
                prompt: format!("@{} run turn 1", agent_addr),
                project_id: None,
                summary_agent: None,
                labels: vec![],
                spawn_agent: None,
            },
        )
        .await
        .unwrap();

    wait_until(Duration::from_secs(15), || async {
        let dto = engine.get_studio_thread(&owner, &th.id).await.unwrap();
        dto.items.iter().any(|it| match it {
            chobits::federation::studio_store::ThreadTimelineItemDto::Post(p) => {
                p.body.contains("Codex reply on codex-th-001")
            }
            _ => false,
        })
    })
    .await;

    // Follow-up post resumes the bound `codex-th-001` session!
    engine
        .submit_studio_post(
            &owner,
            &th.id,
            SubmitPostReq {
                body: format!("@{} run turn 2 (resume)", agent_addr),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    wait_until(Duration::from_secs(15), || async {
        let dto = engine.get_studio_thread(&owner, &th.id).await.unwrap();
        let count = dto
            .items
            .iter()
            .filter(|it| match it {
                chobits::federation::studio_store::ThreadTimelineItemDto::Post(p) => {
                    p.body.contains("Codex reply on codex-th-001")
                }
                _ => false,
            })
            .count();
        count >= 2
    })
    .await;

    let http = reqwest::Client::new();
    let th_json: Value = http
        .get(format!("{base_url}/fed/v1/threads/{}", th.id))
        .header("x-auth-issuer", "https://idp.example")
        .header("x-auth-subject", "sub-owner")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let runs: Vec<_> = th_json["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|it| it["type"] == "run" && it["status"] == "completed")
        .collect();
    assert_eq!(runs.len(), 2);
    let run0_events = runs[0]["events"].as_array().unwrap();
    assert!(run0_events.iter().any(|ev| {
        ev["kind"] == "tool"
            && ev["status"] == "done"
            && ev["label"] == "shell"
            && ev["detail"] == "git status"
            && ev["durationMs"] == 42
    }));

    // Verify /btw summary refresh forks `codex-th-001` ephemerally without overwriting bound session.
    engine
        .set_studio_summary_agent(
            &owner,
            &th.id,
            chobits::federation::studio_store::SetSummaryAgentReq {
                summary_agent: Some(agent_addr.clone()),
            },
        )
        .await
        .unwrap();
    engine.refresh_studio_summary(&owner, &th.id).await.unwrap();
    wait_until(Duration::from_secs(15), || async {
        let dto = engine.get_studio_thread(&owner, &th.id).await.unwrap();
        dto.summary.contains("CODEX BTW SUMMARY on fork-codex-th-001")
    })
    .await;

    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_python_worker_omp_against_live_server() {
    let tmp = tempfile::tempdir().unwrap();
    let worker_token = "py-omp-worker-secret";
    let (engine, base_url, handles) =
        spawn_live_server(tmp.path(), "py-omp-site", worker_token).await;

    let owner = engine
        .ensure_human_user("https://idp.example", "sub-owner", "owner", "Owner")
        .await
        .unwrap();
    let worker_addr = Address::new("omp", "py-omp-site").unwrap();
    engine
        .register_correspondent(
            &worker_addr,
            CorrespondentKind::Service,
            "Oh My Pi worker",
            json!({ "harness": "omp", "permission": "workspace-write" }),
            false,
            false,
        )
        .await
        .unwrap();

    let agent_dto = engine
        .spawn_studio_agent(
            &owner,
            SpawnAgentReq {
                name: Some("omper".into()),
                display_name: Some("Omper".into()),
                worker_address: worker_addr.as_canonical(),
                model: Some("claude-sonnet".into()),
                reasoning_effort: Some("high".into()),
                sandbox_mode: Some("workspace-write".into()),
                origin_thread_id: None,
                initial_policy: Some(AgentPolicyRule {
                    agent_address: "omper@py-omp-site".into(),
                    access_mode: "local".into(),
                    allow: vec![owner.address.as_canonical()],
                    hold: vec![],
                    approvers: vec![owner.address.as_canonical()],
                    sharable: false,
                    unmatched_action: "allow".into(),
                }),
            },
            None,
        )
        .await
        .unwrap();
    let agent_addr = agent_dto.address.clone();

    let fake_omp = tmp.path().join("fake-omp");
    let omp_sessions_dir = tmp.path().join("omp-sessions");
    write_executable(
        &fake_omp,
        r#"#!/usr/bin/env python3
import json, sys

args = sys.argv[1:]
if args == ["--version"]:
    print("fake-omp 1.0.0", flush=True)
    sys.exit(0)

assert "--mode" in args and "rpc" in args, args
active_sid = "omp-sess-001"

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    cmd = msg.get("type")
    req_id = msg.get("id")
    if cmd == "get_state":
        send({"id": req_id, "type": "response", "command": "get_state", "success": True, "data": {"sessionId": active_sid}})
    elif cmd == "new_session":
        active_sid = "omp-sess-002"
        send({"id": req_id, "type": "response", "command": "new_session", "success": True, "data": {"sessionId": active_sid}})
    elif cmd == "switch_session":
        target = msg.get("sessionId") or msg.get("sessionPath") or ""
        active_sid = target
        send({"id": req_id, "type": "response", "command": "switch_session", "success": True, "data": {"sessionId": active_sid}})
    elif cmd == "btw":
        assert "--tools" in args and "read,grep,find,ls" in args, args
        send({"id": req_id, "type": "response", "command": "btw", "success": True, "data": {}})
        send({"type": "btw_end", "answer": f"OMP BTW SUMMARY on {active_sid}"})
    elif cmd == "prompt":
        text = msg.get("message") or ""
        send({"id": req_id, "type": "response", "command": "prompt", "success": True, "data": {"disposition": "started"}})
        if "[BTW Side Request]" in text:
            assert "--tools" in args and "read,grep,find,ls" in args, args
            reply = f"OMP BTW FALLBACK on {active_sid}"
        else:
            with open("omp-report.txt", "w", encoding="utf-8") as rf:
                rf.write("generated by fake omp\n")
            send({"type": "tool_execution_start", "toolCallId": "omp-tc-1", "toolName": "read", "args": {"path": "Cargo.toml"}})
            send({"type": "tool_execution_end", "toolCallId": "omp-tc-1", "toolName": "read", "isError": False, "durationMs": 25})
            reply = f"OMP reply on {active_sid} with chobits-file://omp-report.txt"
        send({"type": "message_end", "message": {"role": "assistant", "content": [{"type": "text", "text": reply}]}})
        send({"type": "agent_end", "messages": [{"role": "assistant", "content": [{"type": "text", "text": reply}]}]})
"#,
    );

    let worker_script = repo_workers_dir().join("chobits-worker-omp");
    let worker_state = tmp.path().join("worker-omp-state");
    let child = Command::new("python3")
        .arg(&worker_script)
        .env_remove("CHOBITS_BWRAP_BIN")
        .env_remove("CHOBITS_SANDBOX_MASK_PATHS")
        .env_remove("CHOBITS_PROXY_SOCKET")
        .env("PYTHONPATH", repo_workers_dir())
        .env("CHOBITS_SERVER_URL", &base_url)
        .env("CHOBITS_WORKER_TOKEN", worker_token)
        .env("CHOBITS_WORKER_ID", "w-omp-e2e")
        .env("CHOBITS_HARNESS_NAME", "omp")
        .env("CHOBITS_OMP_BIN", &fake_omp)
        .env("CHOBITS_OMP_SESSION_DIR", &omp_sessions_dir)
        .env("CHOBITS_STATE_DIR", &worker_state)
        .env(
            "CHOBITS_WORKSPACES_DIR",
            engine.config.effective_workspaces_dir(),
        )
        .env("CHOBITS_POLL_INTERVAL_MS", "50")
        .env("CHOBITS_HEARTBEAT_INTERVAL_MS", "500")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _worker_guard = ChildGuard(child);

    // 1. Initial turn creates omp-report.txt and records tool status event.
    let th = engine
        .create_studio_thread(
            &owner,
            CreateThreadReq {
                title: "Python omp worker E2E".into(),
                prompt: format!("@{} run turn 1", agent_addr),
                project_id: None,
                summary_agent: Some(agent_addr.clone()),
                labels: vec![],
                spawn_agent: None,
            },
        )
        .await
        .unwrap();

    wait_until(Duration::from_secs(15), || async {
        let dto = engine.get_studio_thread(&owner, &th.id).await.unwrap();
        dto.items.iter().any(|it| match it {
            chobits::federation::studio_store::ThreadTimelineItemDto::Post(p) => {
                p.body.contains("OMP reply on omp-sess-001") && !p.attachments.is_empty()
            }
            _ => false,
        })
    })
    .await;

    let th_after_1 = engine.get_studio_thread(&owner, &th.id).await.unwrap();
    assert!(th_after_1.items.iter().any(|it| match it {
        chobits::federation::studio_store::ThreadTimelineItemDto::Run(r) => {
            r.events.iter().any(|ev| {
                ev.kind == "tool"
                    && ev.status.as_deref() == Some("done")
                    && ev.label == "read"
                    && ev.duration_ms == Some(25)
            })
        }
        _ => false,
    }));

    // 2. Refresh summary via native /btw RPC (preserves omp-sess-001).
    engine.refresh_studio_summary(&owner, &th.id).await.unwrap();
    wait_until(Duration::from_secs(15), || async {
        let dto = engine.get_studio_thread(&owner, &th.id).await.unwrap();
        dto.summary.contains("OMP BTW SUMMARY on omp-sess-001")
    })
    .await;

    // 3. Follow-up turn still resumes `omp-sess-001`.
    engine
        .submit_studio_post(
            &owner,
            &th.id,
            SubmitPostReq {
                body: format!("@{} run turn 2", agent_addr),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    wait_until(Duration::from_secs(15), || async {
        let dto = engine.get_studio_thread(&owner, &th.id).await.unwrap();
        let count = dto
            .items
            .iter()
            .filter(|it| match it {
                chobits::federation::studio_store::ThreadTimelineItemDto::Post(p) => {
                    p.body.contains("OMP reply on omp-sess-001")
                }
                _ => false,
            })
            .count();
        count >= 2
    })
    .await;

    for h in handles {
        h.abort();
    }
}
