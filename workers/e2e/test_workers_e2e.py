"""End-to-end integration tests running real Rust workers (`*-chan`) and v3 contracts against a live `chobits` server."""

from __future__ import annotations

from collections.abc import Callable, Iterator
import hashlib
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
from threading import Thread
from typing import Any
import uuid

import pytest

from conftest import LiveSite, WORKERS_DIR, make_fake_cli, resolve_worker_command

ERZA_V3_COMMANDS = (
    "thread",
    "agent",
    "blob",
    "secret",
)

ERZA_V3_SUBCOMMANDS = {
    "thread": ("log", "show", "status", "reply"),
    "agent": ("harnesses", "spawn"),
    "blob": ("upload", "download", "cat"),
}


def _resolve_erza_bin() -> Path | None:
    bin_dir = os.environ.get("CHOBITS_WORKERS_BIN_DIR")
    if bin_dir:
        candidate = Path(bin_dir) / "erza"
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return candidate
    target_roots: list[Path] = []
    env_target = os.environ.get("CARGO_TARGET_DIR", "").strip()
    if env_target:
        target_roots.append(Path(env_target))
    target_roots.append(WORKERS_DIR / "target")
    for root in target_roots:
        for profile in ("debug", "release"):
            candidate = root / profile / "erza"
            if candidate.is_file() and os.access(candidate, os.X_OK):
                return candidate
    found = shutil.which("erza")
    return Path(found) if found else None


def _wait_thread(
    site: LiveSite,
    thread_id: str,
    description: str,
    predicate: Callable[[dict[str, Any]], bool],
) -> dict[str, Any]:
    def _probe() -> dict[str, Any] | None:
        th = site.get_thread(thread_id)
        return th if predicate(th) else None

    return site.wait_for(description, _probe)


def _publish_worker_and_spawn_agent(
    site: LiveSite,
    *,
    thread_id: str,
    worker_short_name: str,
    worker_description: str,
    harness: str,
    permission: str,
    agent_name: str,
    model: str | None = None,
    reasoning_effort: str | None = None,
) -> str:
    worker_address = f"{worker_short_name}@{site.site_id}"
    site.api(
        "POST",
        "/api/v1/site/resources/publish",
        {
            "address": worker_address,
            "kind": "service",
            "description": worker_description,
            "capabilities": {"harness": harness, "permission": permission},
        },
    )
    site.wait_for(
        f"{worker_address} connected",
        lambda: any(
            row["address"] == worker_address and row["status"] == "online"
            for row in site.api("GET", "/api/v1/studio/workers")
        ),
    )
    payload: dict[str, Any] = {
        "threadId": thread_id,
        "name": agent_name,
        "workerAddress": worker_address,
        "harness": harness,
        "sandboxMode": permission,
    }
    if model is not None:
        payload["model"] = model
    if reasoning_effort is not None:
        payload["reasoningEffort"] = reasoning_effort
    agent = site.api("POST", "/api/v1/studio/agents", payload)
    assert agent["threadId"] == thread_id
    assert agent["homeSite"] == site.site_id
    assert agent["harness"] == harness
    assert agent["workerAddress"] == worker_address
    return str(agent["address"])


@pytest.mark.parametrize("harness", ["codex", "agy", "claude", "omp"])
def test_only_fs_isolate_requires_bubblewrap(tmp_path: Path, harness: str) -> None:
    cmd, base_env = resolve_worker_command(f"{harness}-chan")
    env = {
        "PATH": os.environ["PATH"],
        "HOME": str(tmp_path),
        "CHOBITS_SYSTEM_CONFIG_DIR": str(tmp_path),
        "CHOBITS_WORKER_TOKEN": "test-token",
        "CHOBITS_BWRAP_BIN": str(tmp_path / "missing-bwrap"),
        f"CHOBITS_{harness.upper()}_BIN": str(make_fake_cli(tmp_path, f"fake_{harness}")),
        **base_env,
    }
    check = [*cmd, "connect", "--check"]
    subprocess.run(check, env=env, timeout=10, check=True)
    failed = subprocess.run(
        [*check, "--fs-isolate"], env=env, capture_output=True, text=True, timeout=10
    )
    assert failed.returncode == 78
    assert "--fs-isolate" in failed.stderr and "missing-bwrap" in failed.stderr


def test_connect_requires_authentication_before_idle_worker_appears(
    tmp_path: Path,
    start_live_site: Callable[[str, str], LiveSite],
) -> None:
    site = start_live_site("connect-site", "connect-secret")
    ready = site.worker_api("GET", "/readyz")
    assert ready["ready"] and "workers" not in ready
    token = tmp_path / "worker-token"
    token.write_text("wrong-secret", encoding="utf-8")
    config = tmp_path / "worker.json"
    config.write_text(json.dumps({
        "worker": {"harnesses": {"codex": {"cli_binary": str(make_fake_cli(tmp_path, "fake_codex"))}}}
    }), encoding="utf-8")

    def connect(worker_id: str, *args: str) -> subprocess.Popen[str]:
        return site.spawn_worker(
            "codex-chan",
            worker_id=worker_id,
            harness_name="codex",
            extra_env={"CHOBITS_SERVER_URL": "http://127.0.0.1:1"},
            connect_args=("--config", str(config), "--token-file", str(token), *args),
        )

    def catalog() -> list[dict[str, Any]]:
        return site.api("GET", "/api/v1/studio/workers")

    # Local preflight never contacts the site. An actual connection must use
    # the explicit token file even though the environment has a valid token.
    assert connect("check", "--check").wait(timeout=10) == 0, site.diagnostic_logs()
    assert catalog() == []
    assert connect("rejected").wait(timeout=10) != 0, site.diagnostic_logs()
    assert "401" in (site.state_dir / "rejected.log").read_text(encoding="utf-8")
    assert catalog() == []
    token.write_text(site.worker_token, encoding="utf-8")
    worker = connect("idle")
    entries = site.wait_for("authenticated idle worker", catalog)
    assert [(w["address"], w["status"]) for w in entries] == [("codex@connect-site", "online")]
    assert worker.poll() is None

    # Idle polls create no durable ownership. The existing process must reconnect
    # and re-establish presence without the operator starting a replacement.
    site.restart_server()
    reconnected = site.wait_for("idle worker reconnected", catalog)
    assert [w["address"] for w in reconnected] == ["codex@connect-site"]
    assert worker.poll() is None


def test_v3_worker_claim_and_agent_bridge_contract(
    start_live_site: Callable[[str, str], LiveSite],
) -> None:
    site = start_live_site("v3-contract-site", "v3-contract-secret")

    # Verify retired legacy mail routes do not exist on either human proxy or worker listeners.
    for retired_path in ("/api/v1/messages", "/api/v1/mailbox", "/fed/v1/messages", "/fed/v1/mailbox"):
        st_human, _ = site.raw_api("GET", retired_path)
        assert st_human == 404, f"Expected 404 for retired human route {retired_path}, got {st_human}"
        st_worker, _ = site.worker_raw_api("GET", retired_path)
        assert st_worker == 404, f"Expected 404 for retired worker route {retired_path}, got {st_worker}"

    # Verify erza exposes the v3 top-level command groups and nested subcommands when built.
    agent_bin = _resolve_erza_bin()
    if agent_bin is not None:
        help_out = subprocess.run(
            [str(agent_bin), "--help"],
            check=True,
            capture_output=True,
            text=True,
        ).stdout
        for cmd in ERZA_V3_COMMANDS:
            assert cmd in help_out, f"Missing v3 command '{cmd}' in erza --help:\n{help_out}"
        for group, subcmds in ERZA_V3_SUBCOMMANDS.items():
            group_help = subprocess.run(
                [str(agent_bin), group, "--help"],
                check=True,
                capture_output=True,
                text=True,
            ).stdout
            for sub in subcmds:
                assert sub in group_help, (
                    f"Missing v3 subcommand '{group} {sub}' in erza {group} --help:\n{group_help}"
                )

    created = site.create_thread("v3 claim contract", "Initial context post.")
    thread_id = created["id"]
    assert created["homeSite"] == site.site_id
    assert created["threadId"] == thread_id
    assert created["currentSeq"] == 1

    # A real idle poll makes this manual protocol client available for agent creation.
    worker_instance_id = str(uuid.uuid4())
    claim = {
        "worker_id": "v3-contract-worker",
        "worker_instance_id": worker_instance_id,
        "harness": "codex",
        "supports_steer": True,
        "lease_seconds": 30,
        "wait_ms": 0,
    }
    assert site.worker_raw_api("POST", "/worker/v1/claim", claim) == (204, None)

    agent_addr = _publish_worker_and_spawn_agent(
        site,
        thread_id=thread_id,
        worker_short_name="codex",
        worker_description="v3 contract test worker",
        harness="codex",
        permission="workspace-write",
        agent_name="tester",
        model="gpt-test",
        reasoning_effort="medium",
    )

    # Upload a blob via Babylon (Studio grant -> babylonOrigin) and verify core rejects /api/v1/blobs.
    blob_bytes = b"v3 attachment payload\n"
    blob_sha = hashlib.sha256(blob_bytes).hexdigest()
    st_core_human_post, _ = site.raw_api("POST", "/api/v1/blobs?name=note.txt", {"raw": "rejected"})
    assert st_core_human_post == 404, (
        f"Expected core human listener to reject /api/v1/blobs with 404, got {st_core_human_post}"
    )
    uploaded = site.upload_blob("note.txt", blob_bytes, thread_id=thread_id, media_type="text/plain")
    assert uploaded["sha256"] == blob_sha
    assert uploaded["name"] == "note.txt"
    assert uploaded["media_type"] == "text/plain"
    assert uploaded["size_bytes"] == len(blob_bytes)

    posted = site.create_post(
        thread_id,
        f"@{agent_addr} inspect the attached note",
        attachments=[
            {
                "name": "note.txt",
                "media_type": "text/plain",
                "size_bytes": len(blob_bytes),
                "sha256": blob_sha,
            }
        ],
    )
    assert posted["status"] == "committed"
    trigger_seq = posted["seq"]
    assert len(posted["wakes"]) == 1
    expected_wake_id = posted["wakes"][0]

    claimed = site.worker_api("POST", "/worker/v1/claim", dict(claim, wait_ms=1000))
    assert claimed["conversation_address"] == agent_addr
    assert claimed["thread"] == {"home_site": site.site_id, "thread_id": thread_id}
    assert claimed["wake_id"] == expected_wake_id
    assert uuid.UUID(claimed["turn_id"]).version == 4
    assert uuid.UUID(claimed["attempt_id"]).version == 4
    assert uuid.UUID(claimed["workspace_id"]).version == 4
    assert claimed["agent_token"]
    assert claimed["lease_expires_at"]
    assert claimed["harness_binding"]["harness"] == "codex"

    # Assert exact v3 InputSnapshot schema.
    snap = claimed["input_snapshot"]
    assert isinstance(snap["revision"], int) and snap["revision"] >= 1
    assert snap["from"] == site.owner_address
    assert agent_addr in snap["participants"]
    assert site.owner_address in snap["participants"]
    assert snap["payload"]["text"] == f"@{agent_addr} inspect the attached note"
    assert snap["payload"]["harness"] == "codex"
    meta = snap["payload"]["metadata"]
    assert meta["post_seq"] == trigger_seq
    assert meta["wake_mode"] == "thread_wake"
    assert meta["permission"] == "workspace-write"
    assert meta["thread_title"] == "v3 claim contract"
    assert len(snap["attachments"]) == 1 and snap["attachments"][0]["sha256"] == blob_sha
    assert any(p["seq"] == 1 for p in snap["thread_context"])
    assert isinstance(snap["omitted_thread_context_count"], int)
    assert isinstance(snap["unseen_agreement_seqs"], list)
    assert snap["permission_auth"]["authorized_perm"] == "workspace-write"
    assert snap["session_recovery_count"] == 0

    turn_id = claimed["turn_id"]
    attempt_id = claimed["attempt_id"]
    agent_token = claimed["agent_token"]

    # seq=0 running barrier before sending prompt or calling agent bridge.
    cp0 = site.worker_api(
        "POST",
        f"/worker/v1/attempts/{attempt_id}/checkpoint",
        {
            "state": "running",
            "checkpoint_seq": 0,
            "lease_seconds": 30,
            "acked_steer_seq": 0,
            "session_id": "",
            "raw_frames": [],
        },
    )
    assert cp0["attempt_id"] == attempt_id
    assert cp0["turn_id"] == turn_id
    assert cp0["state"] == "running"
    assert cp0["last_checkpoint_seq"] == 0
    assert cp0["cancel_requested"] is False
    assert isinstance(cp0["steers"], list)

    # Exercise attempt-scoped agent bridge routes backing erza CLI commands.
    agent_thread = site.worker_api("GET", "/agent/v1/thread", token=agent_token)
    assert agent_thread["homeSite"] == site.site_id
    assert agent_thread["threadId"] == thread_id
    assert any(p["seq"] == trigger_seq for p in agent_thread["posts"])

    agent_post = site.worker_api(
        "GET",
        f"/agent/v1/posts/{trigger_seq}?chain=true&replies=true",
        token=agent_token,
    )
    assert agent_post["post"]["seq"] == trigger_seq

    agent_workers = site.worker_api("GET", "/agent/v1/workers", token=agent_token)
    assert isinstance(agent_workers, list)

    # Verify zero artifact bytes are accepted by core's /api/v1/blobs routes on worker or human listeners.
    st_core_worker_post, _ = site.worker_raw_api(
        "POST",
        "/api/v1/blobs?name=direct-core.txt",
        {"raw": "rejected"},
        token=agent_token,
    )
    assert st_core_worker_post == 404, (
        f"Expected core worker listener to reject POST /api/v1/blobs with 404, got {st_core_worker_post}"
    )
    st_core_worker_get, _ = site.worker_raw_api("GET", f"/api/v1/blobs/{blob_sha}", token=agent_token)
    assert st_core_worker_get == 404, (
        f"Expected core worker listener to reject GET /api/v1/blobs/{{sha}} with 404, got {st_core_worker_get}"
    )
    st_core_human_get, _ = site.raw_api("GET", f"/api/v1/blobs/{blob_sha}")
    assert st_core_human_get == 404, (
        f"Expected core human listener to reject GET /api/v1/blobs/{{sha}} with 404, got {st_core_human_get}"
    )

    # Verify Share Server rejects raw attempt agent_token (requires a core-issued transfer grant).
    st_share_bad_tok, _ = site.share_raw_api("GET", f"/api/v1/blobs/{blob_sha}", token=agent_token)
    assert st_share_bad_tok in (401, 403), (
        f"Expected Share Server to reject raw agent_token with 401/403, got {st_share_bad_tok}"
    )

    # Verify agent upload & download succeed via Babylon using core-issued grants.
    grant_check = site.request_agent_grant(
        agent_token,
        "babylon",
        "GET",
        f"/api/v1/blobs/{blob_sha}",
        query={},
    )
    grant_origin = str(grant_check.get("babylonOrigin") or grant_check.get("origin") or "")
    assert grant_origin.rstrip("/") == site.share_origin.rstrip("/")
    assert grant_origin.rstrip("/") != site.worker_url.rstrip("/")

    staged_bytes = b"agent artifact"
    staged_sha = hashlib.sha256(staged_bytes).hexdigest()
    staged = site.upload_blob_agent(agent_token, "reply-note.txt", staged_bytes, media_type="text/plain")
    assert staged["sha256"] == staged_sha
    assert staged["name"] == "reply-note.txt"
    assert staged["media_type"] == "text/plain"
    assert staged["size_bytes"] == len(staged_bytes)

    st_dl, dl_bytes = site.download_blob_agent(agent_token, blob_sha)
    assert st_dl == 200 and dl_bytes == b"v3 attachment payload\n"

    explicit_reply = site.worker_api(
        "POST",
        "/agent/v1/reply",
        {
            "inReplyTo": trigger_seq,
            "body": "Explicit mid-turn reply",
            "attachments": [
                {
                    "name": staged["name"],
                    "media_type": staged["media_type"],
                    "size_bytes": staged["size_bytes"],
                    "sha256": staged["sha256"],
                }
            ],
        },
        token=agent_token,
    )
    assert explicit_reply["status"] == "committed"
    assert explicit_reply["post_seq"] == explicit_reply["seq"]

    status_view = site.worker_api("GET", "/agent/v1/thread/status", token=agent_token)
    assert isinstance(status_view.get("runs"), list)
    assert isinstance(status_view.get("reservations"), list)

    # Progress checkpoint persists opaque frames.
    cp1 = site.worker_api(
        "POST",
        f"/worker/v1/attempts/{attempt_id}/checkpoint",
        {
            "state": "running",
            "checkpoint_seq": 1,
            "lease_seconds": 30,
            "acked_steer_seq": 0,
            "session_id": "v3-contract-sid-001",
            "raw_frames": ['{"type":"init"}', '{"type":"done"}'],
        },
    )
    assert cp1["last_checkpoint_seq"] == 1
    frames_resp = site.api("GET", f"/api/v1/turns/{turn_id}/frames")
    assert len(frames_resp["frames"]) == 2

    # Terminal completed checkpoint.
    cp2 = site.worker_api(
        "POST",
        f"/worker/v1/attempts/{attempt_id}/checkpoint",
        {
            "state": "completed",
            "checkpoint_seq": 2,
            "acked_steer_seq": 0,
            "harness_binding": {
                "session_id": "v3-contract-sid-001",
                "harness": "codex",
                "worker_id": "v3-contract-worker",
                "permission": "workspace-write",
            },
            "raw_frames": [],
            "final_text": "[NO_REPLY]",
            "summary": "v3 contract test completed",
        },
    )
    assert cp2["state"] == "completed"


def test_worker_agy_against_live_server(
    tmp_path: Path,
    start_live_site: Callable[[str, str], LiveSite],
) -> None:
    site = start_live_site("agy-chan-site", "agy-worker-secret", max_permission="full-access")
    created = site.create_thread("agy-chan worker E2E")
    thread_id = created["id"]

    invocations_log = tmp_path / "agy-invocations.jsonl"
    fake_agy = make_fake_cli(
        tmp_path,
        "fake_agy",
        extra_env={"FAKE_CLI_LOG": str(invocations_log)},
    )
    site.spawn_worker(
        "agy-chan",
        worker_id="w-agy-e2e",
        harness_name="agy",
        extra_env={"CHOBITS_AGY_BIN": str(fake_agy)},
    )

    agent_addr = _publish_worker_and_spawn_agent(
        site,
        thread_id=thread_id,
        worker_short_name="agy",
        worker_description="Antigravity CLI worker",
        harness="agy",
        permission="full-access",
        agent_name="antigrav",
        model="gemini-test",
        reasoning_effort="medium",
    )

    # 1. Post mentioning @antigrav -> claims turn, writes report.txt in workspace, and links it without implicit upload.
    site.create_post(thread_id, f"@{agent_addr} please run fake agy")

    th_after_1 = _wait_thread(
        site,
        thread_id,
        "initial fake-agy reply preserving file:///report.txt with zero implicit uploads",
        lambda th: any(
            "Fake agy reply on agy-sid-001" in p.get("body", "")
            and "file:///report.txt" in p.get("body", "")
            and len(p.get("attachments") or []) == 0
            for p in th["posts"]
        ),
    )

    completed_runs = [r for r in th_after_1["runs"] if r.get("status") == "completed"]
    assert len(completed_runs) == 1
    assert completed_runs[0]["agent"] == agent_addr
    assert completed_runs[0]["producedPostSeq"] is not None
    assert (completed_runs[0].get("usage") or {}).get("inputTokens") == 1200
    assert (completed_runs[0].get("usage") or {}).get("cachedInputTokens") == 300
    assert (completed_runs[0].get("usage") or {}).get("outputTokens") == 45
    assert (completed_runs[0].get("usage") or {}).get("reasoningTokens") == 15
    assert (completed_runs[0].get("usage") or {}).get("contextLimitTokens") == 1048576
    if completed_runs[0].get("turnId"):
        frames_resp = site.api("GET", f"/api/v1/turns/{completed_runs[0]['turnId']}/frames")
        assert len(frames_resp["frames"]) >= 2

    # 2. Trigger session_lost -> worker commits session_lost and recovers on agy-sid-002.
    site.create_post(thread_id, f"@{agent_addr} TRIGGER_SESSION_LOST")
    th_after_recovery = _wait_thread(
        site,
        thread_id,
        "agy session_lost recovery on agy-sid-002",
        lambda th: any(
            "Fake agy reply on agy-sid-002" in p.get("body", "")
            for p in th["posts"]
        ),
    )
    inv_lines = invocations_log.read_text(encoding="utf-8").splitlines()
    assert len(inv_lines) >= 3

    # 3. Configure summaryAgent to recovered agent identity and trigger /btw summary refresh.
    recovered_addr = next(
        (
            p["address"]
            for p in th_after_recovery["participants"]
            if p["address"].startswith("antigrav@agy-chan-site~") and p["address"] != agent_addr
        ),
        agent_addr,
    )
    site.api(
        "PUT",
        f"/api/v1/threads/{thread_id}/summary-agent",
        {"summaryAgent": recovered_addr},
    )
    site.api("POST", f"/api/v1/threads/{thread_id}/summary/refresh")
    site.wait_for(
        "agy /btw summary refresh",
        lambda: "AGY BTW SUMMARY" in site.get_thread(thread_id).get("summary", ""),
    )

    # 4. Trigger background task + mid-turn auto-steer over ACP and verify both complete cleanly.
    site.create_post(thread_id, f"@{recovered_addr} TRIGGER_BG_STEER")
    site.wait_for(
        "agy ACP background turn running",
        lambda: next(
            (
                r
                for r in site.get_thread(thread_id)["runs"]
                if r.get("status") == "running"
                and any(
                    ev.get("kind") == "tool" and ev.get("status") == "running"
                    for ev in r.get("events", [])
                )
            ),
            None,
        ),
    )
    site.create_post(thread_id, f"@{recovered_addr} check-status")
    _wait_thread(
        site,
        thread_id,
        "agy ACP background task + steer reply",
        lambda th: any(
            "bg-started" in p.get("body", "")
            and "STEER-ACK:" in p.get("body", "")
            and "check-status" in p.get("body", "")
            and "BG-STEER-DONE" in p.get("body", "")
            for p in th["posts"]
        ),
    )

    # The ephemeral session must be cleaned up without resuming the bound session.
    entries = [json.loads(line) for line in invocations_log.read_text(encoding="utf-8").splitlines()]
    assert any(entry.get("transport") == "acp" for entry in entries), entries
    assert any(entry.get("is_steer") is True for entry in entries), entries
    assert any(
        entry.get("clean_args") == ["conversations", "clean", "--yes", "agy-btw-ephem"]
        for entry in entries
    ), entries


def test_server_restart_during_codex_turn(
    tmp_path: Path,
    start_live_site: Callable[[str, str], LiveSite],
) -> None:
    site = start_live_site("restart-site", "restart-token")
    thread_id = site.create_thread("Independent worker restart recovery")["id"]
    worker = site.spawn_worker(
        "codex-chan",
        worker_id="w-restart",
        harness_name="codex",
        extra_env={"CHOBITS_CODEX_BIN": str(make_fake_cli(tmp_path, "fake_codex")), "RUST_LOG": "off"},
    )
    agent = _publish_worker_and_spawn_agent(
        site,
        thread_id=thread_id,
        worker_short_name="codex",
        worker_description="Codex CLI worker",
        harness="codex",
        permission="workspace-write",
        agent_name="codexer",
    )
    site.create_post(thread_id, f"@{agent} WAIT_FOR_SERVER_RESTART")
    marker = site.wait_for(
        "Codex turn started",
        lambda: next(site.workspaces_dir.rglob("turn-started"), None),
    )
    site.restart_server()
    assert worker.poll() is None
    marker.with_name("resume-turn").touch()
    replies = site.wait_for(
        "original turn completed after server restart",
        lambda: [
            post for post in site.get_thread(thread_id)["posts"]
            if "Codex reply on codex-th-001" in post.get("body", "")
        ],
    )
    assert len(replies) == 1
    assert marker.read_text().splitlines() == ["codex-th-001"]
    assert worker.poll() is None


@pytest.mark.parametrize("isolate", [False, True], ids=["direct", "fs-isolate"])
def test_worker_codex_against_live_server(
    isolate: bool,
    tmp_path: Path,
    start_live_site: Callable[[str, str], LiveSite],
) -> None:
    if isolate and not shutil.which("bwrap"):
        pytest.skip("real --fs-isolate test requires Bubblewrap")
    site = start_live_site("codex-chan-site", "codex-worker-secret")
    created = site.create_thread("codex-chan worker E2E")
    thread_id = created["id"]

    fake_codex = make_fake_cli(
        tmp_path,
        "fake_codex",
        extra_env={
            "FAKE_CODEX_INITIAL_USED_PCT": "86",
            "FAKE_CODEX_INITIAL_SECONDARY_USED_PCT": "25",
        },
    )
    # Keep this disposable home outside the private /tmp mount.
    home = fake_codex.parent / "test-home"
    home.mkdir()
    canary = home / "canary"
    canary.write_text("original")
    env = {
        "HOME": str(home),
        "CHOBITS_CODEX_BIN": str(fake_codex),
        "FAKE_CODEX_ISOLATE": str(int(isolate)),
    }
    if not isolate:
        env["CHOBITS_BWRAP_BIN"] = "/missing/bwrap"
    else:
        env["FAKE_CODEX_NAMESPACES"] = json.dumps({
            ns: os.readlink(f"/proc/self/ns/{ns}") for ns in ("pid", "ipc", "net", "mnt")
        })
    site.spawn_worker(
        "codex-chan",
        worker_id="w-codex-e2e",
        harness_name="codex",
        extra_env=env,
        connect_args=("--fs-isolate",) if isolate else (),
    )

    agent_addr = _publish_worker_and_spawn_agent(
        site,
        thread_id=thread_id,
        worker_short_name="codex",
        worker_description="Codex CLI worker",
        harness="codex",
        permission="workspace-write",
        agent_name="codexer",
    )

    site.create_post(thread_id, f"@{agent_addr} run turn 1")

    site.wait_for(
        "codex turn 1 reply",
        lambda: any(
            "Codex reply on codex-th-001" in p.get("body", "")
            for p in site.get_thread(thread_id)["posts"]
        ),
    )

    assert canary.read_text() == ("original" if isolate else "updated")

    # Follow-up post resumes the bound codex-th-001 session.
    site.create_post(thread_id, f"@{agent_addr} run turn 2 (resume)")
    th_after_2 = _wait_thread(
        site,
        thread_id,
        "codex turn 2 reply on resumed session",
        lambda th: sum(
            1 for p in th["posts"] if "Codex reply on codex-th-001" in p.get("body", "")
        )
        >= 2,
    )

    completed_runs = [r for r in th_after_2["runs"] if r.get("status") == "completed"]
    assert len(completed_runs) == 2

    # Assign summaryAgent explicitly (v3 refresh_thread_summary requires it) and verify /btw fork summary.
    site.api(
        "PUT",
        f"/api/v1/threads/{thread_id}/summary-agent",
        {"summaryAgent": agent_addr},
    )
    site.api("POST", f"/api/v1/threads/{thread_id}/summary/refresh")
    site.wait_for(
        "codex /btw ephemeral fork summary",
        lambda: "CODEX BTW SUMMARY on fork-codex-th-001"
        in site.get_thread(thread_id).get("summary", ""),
    )


def test_worker_omp_against_live_server(
    tmp_path: Path,
    start_live_site: Callable[[str, str], LiveSite],
) -> None:
    site = start_live_site("omp-chan-site", "omp-worker-secret")
    created = site.create_thread("omp-chan worker E2E")
    thread_id = created["id"]

    fake_omp = make_fake_cli(tmp_path, "fake_omp")
    omp_agent_dir = tmp_path / "omp-agent"
    site.spawn_worker(
        "omp-chan",
        worker_id="w-omp-e2e",
        harness_name="omp",
        extra_env={
            "CHOBITS_OMP_BIN": str(fake_omp),
            "OMP_CODING_AGENT_DIR": str(omp_agent_dir),
        },
    )

    agent_addr = _publish_worker_and_spawn_agent(
        site,
        thread_id=thread_id,
        worker_short_name="omp",
        worker_description="Oh My Pi worker",
        harness="omp",
        permission="workspace-write",
        agent_name="omper",
        model="claude-sonnet",
        reasoning_effort="high",
    )
    site.api(
        "PUT",
        f"/api/v1/threads/{thread_id}/summary-agent",
        {"summaryAgent": agent_addr},
    )

    # 1. Initial turn creates omp-report.txt in workspace and links it without implicit upload.
    site.create_post(thread_id, f"@{agent_addr} run turn 1")

    th_after_1 = _wait_thread(
        site,
        thread_id,
        "omp turn 1 reply preserving file:///omp-report.txt with zero implicit uploads",
        lambda th: any(
            "OMP reply on omp-sess-001" in p.get("body", "")
            and "file:///omp-report.txt" in p.get("body", "")
            and len(p.get("attachments") or []) == 0
            for p in th["posts"]
        ),
    )
    assert any(r.get("status") == "completed" for r in th_after_1["runs"])

    # 2. Refresh summary via native /btw RPC (preserves omp-sess-001).
    site.api("POST", f"/api/v1/threads/{thread_id}/summary/refresh")
    site.wait_for(
        "omp native /btw summary refresh",
        lambda: "OMP BTW SUMMARY on omp-sess-001"
        in site.get_thread(thread_id).get("summary", ""),
    )

    # 3. Follow-up turn still resumes omp-sess-001.
    site.create_post(thread_id, f"@{agent_addr} run turn 2")
    site.wait_for(
        "omp turn 2 reply on resumed omp-sess-001",
        lambda: sum(
            1
            for p in site.get_thread(thread_id)["posts"]
            if "OMP reply on omp-sess-001" in p.get("body", "")
        )
        >= 2,
    )


def test_worker_codex_web_pty_login_slot_isolation_and_rate_limit(
    tmp_path: Path,
    start_live_site: Callable[[str, str], LiveSite],
) -> None:
    site = start_live_site("codex-pool-site", "codex-pool-secret")
    worker_address = f"codex@{site.site_id}"
    site.api(
        "POST",
        "/api/v1/site/resources/publish",
        {
            "address": worker_address,
            "kind": "service",
            "description": "Codex pooled worker",
            "capabilities": {"harness": "codex", "permission": "workspace-write"},
        },
    )

    fake_codex = make_fake_cli(
        tmp_path,
        "fake_codex",
        extra_env={
            "FAKE_CODEX_INITIAL_USED_PCT": "86",
            "FAKE_CODEX_INITIAL_SECONDARY_USED_PCT": "25",
        },
    )
    site.spawn_worker(
        "codex-chan",
        worker_id="w-codex-pool",
        harness_name="codex",
        extra_env={
            "CHOBITS_CODEX_BIN": str(fake_codex),
        },
    )

    # 1. Start guided OAuth login session and wait for sanitized device-code challenge from codex-chan.
    session = site.api(
        "POST",
        "/api/v1/studio/worker-accounts/login-sessions",
        {"workerAddress": worker_address, "label": "alice-pro"},
    )
    login_id = session["id"]
    assert session.get("authMethod") == "oauth"
    assert "screen" not in session

    snap_session = site.wait_for(
        "sanitized login challenge with device-auth URL and code",
        lambda: (
            s
            if (
                (s := site.api("GET", f"/api/v1/studio/worker-accounts/login-sessions/{login_id}"))
                and s.get("challenge")
                and s["challenge"].get("deviceCode") == "ABCD-1234"
            )
            else None
        ),
    )
    assert "screen" not in snap_session
    assert snap_session["challenge"]["authUrl"] == "https://auth.openai.com/codex/device"

    # 2. Submit single browser-completion confirmation -> fake_codex writes auth.json -> slot commits!
    site.api(
        "POST",
        f"/api/v1/studio/worker-accounts/login-sessions/{login_id}/submit",
        {"confirm": True},
    )
    completed = site.wait_for(
        "guided OAuth login completion and slot commit",
        lambda: (
            s
            if (
                (s := site.api("GET", f"/api/v1/studio/worker-accounts/login-sessions/{login_id}"))
                and s.get("status") == "completed"
            )
            else None
        ),
    )
    slot_id = completed["committedSlot"]["id"]
    assert completed["committedSlot"]["localPolicy"] == "allow_borrow"
    assert completed["committedSlot"]["health"] in ("loading", "ready")
    ready_slot = site.wait_for(
        "codex slot transitions from loading to ready with measured quota",
        lambda: next(
            (
                acc
                for acc in site.api("GET", "/api/v1/studio/worker-accounts")
                if acc["id"] == slot_id and acc.get("health") == "ready"
            ),
            None,
        ),
    )
    assert abs(ready_slot["remainingPct"] - 14.0) < 0.01
    assert "5h: 14% left" in (ready_slot.get("quotaHint") or "")
    assert ready_slot.get("resetAt") is not None

    # Verify codex-chan discovered real models + reasoningEfforts from fake_codex and fed them to the server!
    site.wait_for(
        "codex-chan live model catalog pushed to server",
        lambda: any(
            w.get("address") == worker_address
            and w.get("defaultModel") == "gpt-6.3-astra"
            and [m.get("id") for m in (w.get("models") or [])]
            == ["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6-luna"]
            and "ultra" in (w["models"][0].get("reasoningEfforts") or [])
            for w in site.api("GET", "/api/v1/studio/workers")
        ),
    )

    # 2b. Verify direct non-PTY API key login seals a second slot with custom initial access policy and never leaks apiKey.
    api_login = site.api(
        "POST",
        "/api/v1/studio/worker-accounts/login-sessions",
        {
            "workerAddress": worker_address,
            "authMethod": "api_key",
            "apiKey": "sk-e2e-direct-secret-9999",
            "label": "alice-api-key",
            "localPolicy": "owner_only",
        },
    )
    assert "sk-e2e-direct-secret-9999" not in json.dumps(api_login)
    api_login_id = api_login["id"]
    api_completed = site.wait_for(
        "direct non-PTY API key login completion",
        lambda: (
            s
            if (
                (s := site.api("GET", f"/api/v1/studio/worker-accounts/login-sessions/{api_login_id}"))
                and s.get("status") == "completed"
            )
            else None
        ),
    )
    assert "sk-e2e-direct-secret-9999" not in json.dumps(api_completed)
    api_slot_id = api_completed["committedSlot"]["id"]
    assert api_slot_id != slot_id
    assert api_completed["committedSlot"]["localPolicy"] == "owner_only"
    site.api("POST", f"/api/v1/studio/worker-accounts/{api_slot_id}/logout")

    # 3. Create thread, spawn bound agent (auto-balances onto slot_id), and execute turn reporting 82% quota left.
    created = site.create_thread("Pooled Codex slot E2E")
    thread_id = created["id"]
    agent = site.api(
        "POST",
        "/api/v1/studio/agents",
        {
            "threadId": thread_id,
            "name": "pooled-codex",
            "workerAddress": worker_address,
            "harness": "codex",
            "sandboxMode": "workspace-write",
        },
    )
    agent_addr = str(agent["address"])

    site.create_post(thread_id, f"@{agent_addr} REPORT_QUOTA_82")
    _wait_thread(
        site,
        thread_id,
        "pooled codex turn 1 reply",
        lambda th: any(f"slot={slot_id}" in p.get("body", "") for p in th["posts"]),
    )
    site.wait_for(
        "worker normalized remainingPct updated to 82% with merged resetAt preserved",
        lambda: any(
            acc["id"] == slot_id
            and abs(acc["remainingPct"] - 82.0) < 0.01
            and acc.get("resetAt") is not None
            for acc in site.api("GET", "/api/v1/studio/worker-accounts")
        ),
    )

    # 4. Trigger rate limit -> turn fails cleanly back to thread (no session_lost) & slot drops to 0% exhausted.
    site.create_post(thread_id, f"@{agent_addr} TRIGGER_RATE_LIMIT")
    _wait_thread(
        site,
        thread_id,
        "rate-limit failed run surfaced in thread without session_lost",
        lambda th: any(
            r.get("status") == "failed" and "usage_limit_reached" in (r.get("summary") or "")
            for r in th["runs"]
        ),
    )
    site.wait_for(
        "slot marked exhausted with 0% remaining",
        lambda: any(
            acc["id"] == slot_id and acc["health"] == "exhausted" and acc["remainingPct"] == 0.0
            for acc in site.api("GET", "/api/v1/studio/worker-accounts")
        ),
    )


@pytest.fixture
def anthropic_usage_url() -> Iterator[str]:
    class UsageHandler(BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            if self.path != "/api/oauth/usage":
                self.send_error(404)
                return
            body = json.dumps({"five_hour": {"utilization": 12.0}}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with HTTPServer(("127.0.0.1", 0), UsageHandler) as server:
        thread = Thread(target=server.serve_forever)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}/api/oauth/usage"
        finally:
            server.shutdown()
            thread.join()


def test_worker_claude_alacritty_pty_login_and_live_server(
    tmp_path: Path,
    anthropic_usage_url: str,
    start_live_site: Callable[[str, str], LiveSite],
) -> None:
    site = start_live_site("claude-chan-site", "claude-worker-secret")
    worker_address = f"claude@{site.site_id}"
    site.api(
        "POST",
        "/api/v1/site/resources/publish",
        {
            "address": worker_address,
            "kind": "service",
            "description": "Claude Code worker",
            "capabilities": {"harness": "claude", "permission": "workspace-write"},
        },
    )

    fake_claude = make_fake_cli(tmp_path, "fake_claude")
    site.spawn_worker(
        "claude-chan",
        worker_id="w-claude-e2e",
        harness_name="claude",
        extra_env={
            "CHOBITS_CLAUDE_BIN": str(fake_claude),
            "CHOBITS_ANTHROPIC_USAGE_URL": anthropic_usage_url,
            "CHOBITS_CLAUDE_MODELS_URL": "disabled",
        },
    )

    # 1. Start guided OAuth login session -> claude-chan drives `claude auth login` in alacritty_terminal PTY
    #    and extracts the sanitized OAuth URL from the OSC 8 hyperlink without exposing raw terminal output.
    session = site.api(
        "POST",
        "/api/v1/studio/worker-accounts/login-sessions",
        {"workerAddress": worker_address, "label": "carol-claude-max"},
    )
    login_id = session["id"]
    assert "screen" not in session

    snap_session = site.wait_for(
        "sanitized Claude OAuth URL from alacritty_terminal PTY",
        lambda: (
            s
            if (
                (s := site.api("GET", f"/api/v1/studio/worker-accounts/login-sessions/{login_id}"))
                and s.get("challenge")
                and s["challenge"].get("phase") == "oauth_code"
                and s["challenge"].get("awaitingCode") is True
                and (s["challenge"].get("authUrl") or "").startswith(
                    "https://claude.ai/oauth/authorize?"
                )
            )
            else None
        ),
    )
    assert "screen" not in snap_session

    # 2. Submit real Claude `code#state` authorization token -> PTY receives code -> slot commits!
    site.api(
        "POST",
        f"/api/v1/studio/worker-accounts/login-sessions/{login_id}/submit",
        {"code": "claudeOAuthCodeE2E#claudeStatePartE2E"},
    )
    completed = site.wait_for(
        "Claude OAuth login completion and slot commit",
        lambda: (
            s
            if (
                (s := site.api("GET", f"/api/v1/studio/worker-accounts/login-sessions/{login_id}"))
                and s.get("status") == "completed"
            )
            else None
        ),
    )
    slot_id = completed["committedSlot"]["id"]
    assert completed["committedSlot"]["health"] in ("loading", "ready")
    ready_slot = site.wait_for(
        "claude slot transitions from loading to ready after prefetch",
        lambda: next(
            (
                acc
                for acc in site.api("GET", "/api/v1/studio/worker-accounts")
                if acc["id"] == slot_id and acc.get("health") == "ready"
            ),
            None,
        ),
    )
    assert ready_slot["remainingPct"] == 88.0

    # Verify claude-chan discovered real models from fake_claude's published-e2e.json catalog.
    site.wait_for(
        "claude-chan live model catalog pushed to server",
        lambda: any(
            w.get("address") == worker_address
            and [m.get("id") for m in (w.get("models") or [])]
            == ["claude-opus-4-6", "claude-sonnet-4-6"]
            for w in site.api("GET", "/api/v1/studio/workers")
        ),
    )

    # 2b. Verify direct non-PTY API key login writes isolated settings.json and never leaks apiKey.
    api_login = site.api(
        "POST",
        "/api/v1/studio/worker-accounts/login-sessions",
        {
            "workerAddress": worker_address,
            "authMethod": "api_key",
            "apiKey": "sk-ant-e2e-direct-secret-7777",
            "label": "carol-anthropic-key",
            "localPolicy": "owner_only",
        },
    )
    assert "sk-ant-e2e-direct-secret-7777" not in json.dumps(api_login)
    api_login_id = api_login["id"]
    api_completed = site.wait_for(
        "Claude direct non-PTY API key login completion",
        lambda: (
            s
            if (
                (s := site.api("GET", f"/api/v1/studio/worker-accounts/login-sessions/{api_login_id}"))
                and s.get("status") == "completed"
            )
            else None
        ),
    )
    assert "sk-ant-e2e-direct-secret-7777" not in json.dumps(api_completed)
    api_slot_id = api_completed["committedSlot"]["id"]
    site.api("POST", f"/api/v1/studio/worker-accounts/{api_slot_id}/logout")

    # 3. Create thread, spawn bound agent on the logged-in Claude OAuth slot, and run initial turn + attachment + quota telemetry.
    created = site.create_thread("claude-chan worker E2E")
    thread_id = created["id"]
    agent = site.api(
        "POST",
        "/api/v1/studio/agents",
        {
            "threadId": thread_id,
            "name": "clauder",
            "workerAddress": worker_address,
            "harness": "claude",
            "model": "claude-opus-4-6",
            "reasoningEffort": "high",
            "sandboxMode": "workspace-write",
        },
    )
    agent_addr = str(agent["address"])

    site.create_post(thread_id, f"@{agent_addr} REPORT_QUOTA_75 please run fake claude")

    _wait_thread(
        site,
        thread_id,
        "initial fake-claude reply with slot tag preserving file:///claude-report.txt with zero implicit uploads",
        lambda th: any(
            f"Fake claude reply on claude-sid-001 slot={slot_id}" in p.get("body", "")
            and "file:///claude-report.txt" in p.get("body", "")
            and len(p.get("attachments") or []) == 0
            for p in th["posts"]
        ),
    )

    site.wait_for(
        "Claude rate_limit_event remainingPct updated to 75%",
        lambda: any(
            acc["id"] == slot_id and abs(acc["remainingPct"] - 75.0) < 0.01
            for acc in site.api("GET", "/api/v1/studio/worker-accounts")
        ),
    )

    # 4. Assign summaryAgent explicitly and verify /btw summary refresh forks claude-sid-001 ephemerally.
    site.api(
        "PUT",
        f"/api/v1/threads/{thread_id}/summary-agent",
        {"summaryAgent": agent_addr},
    )
    site.api("POST", f"/api/v1/threads/{thread_id}/summary/refresh")
    site.wait_for(
        "claude /btw ephemeral fork summary",
        lambda: "CLAUDE BTW SUMMARY on fork-claude-sid-001"
        in site.get_thread(thread_id).get("summary", ""),
    )

    # 5. Trigger session_lost -> claude-chan commits session_lost and recovers on claude-sid-002.
    site.create_post(thread_id, f"@{agent_addr} TRIGGER_SESSION_LOST")
    _wait_thread(
        site,
        thread_id,
        "claude session_lost recovery on claude-sid-002",
        lambda th: any(
            "Fake claude reply on claude-sid-002" in p.get("body", "")
            for p in th["posts"]
        ),
    )


def test_worker_claude_dismisses_onboarding_and_trust_modals_before_session_start(
    tmp_path: Path,
    start_live_site: Callable[[str, str], LiveSite],
) -> None:
    site = start_live_site(
        "claude-onboarding-site",
        "claude-onboarding-secret",
        max_permission="full-access",
    )
    created = site.create_thread("claude onboarding startup modals E2E")
    thread_id = created["id"]

    fake_claude = make_fake_cli(
        tmp_path,
        "fake_claude",
        extra_env={"FAKE_CLAUDE_STARTUP_MODALS": "1"},
    )
    site.spawn_worker(
        "claude-chan",
        worker_id="w-claude-onboarding-e2e",
        harness_name="claude",
        extra_env={"CHOBITS_CLAUDE_BIN": str(fake_claude)},
    )

    agent_addr = _publish_worker_and_spawn_agent(
        site,
        thread_id=thread_id,
        worker_short_name="claude",
        worker_description="Claude CLI worker with onboarding modals",
        harness="claude",
        permission="full-access",
        agent_name="clauder-onboarding",
        model="claude-opus-4-6",
        reasoning_effort="medium",
    )

    site.create_post(thread_id, f"@{agent_addr} please clear onboarding modals")
    _wait_thread(
        site,
        thread_id,
        "fake-claude reply after dismissing onboarding + trust + bypass modals",
        lambda th: any(
            "Fake claude reply on claude-sid-001" in p.get("body", "")
            for p in th["posts"]
        ),
    )
