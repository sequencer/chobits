"""End-to-end integration tests running real Python workers against a live `chobits` server."""

from __future__ import annotations

from collections.abc import Callable
import json
from pathlib import Path
from typing import Any
import urllib.parse

from conftest import LiveSite, make_fake_cli


def _wait_thread(
    site: LiveSite,
    thread_id: str,
    description: str,
    predicate: Callable[[dict[str, Any]], bool],
) -> dict[str, Any]:
    def _probe() -> dict[str, Any] | None:
        th = site.api("GET", f"/fed/v1/threads/{thread_id}")
        return th if predicate(th) else None

    return site.wait_for(description, _probe)


def _publish_worker_and_spawn_agent(
    site: LiveSite,
    *,
    worker_short_name: str,
    worker_description: str,
    harness: str,
    permission: str,
    agent_name: str,
    agent_display_name: str,
    model: str | None = None,
    reasoning_effort: str | None = None,
) -> str:
    worker_address = f"{worker_short_name}@{site.site_id}"
    site.api(
        "POST",
        "/fed/v1/directory/publish",
        {
            "address": worker_address,
            "kind": "service",
            "description": worker_description,
            "capabilities": {"harness": harness, "permission": permission},
        },
    )
    agent = site.api(
        "POST",
        "/fed/v1/studio/agents",
        {
            "name": agent_name,
            "displayName": agent_display_name,
            "workerAddress": worker_address,
            "model": model,
            "reasoningEffort": reasoning_effort,
            "sandboxMode": permission,
            "initialPolicy": {
                "agent_address": f"{agent_name}@{site.site_id}",
                "access_mode": "local",
                "allow": [site.owner_address],
                "hold": [],
                "approvers": [site.owner_address],
                "sharable": False,
                "unmatched_action": "allow",
            },
        },
    )
    return str(agent["address"])


def test_python_worker_agy_against_live_server(
    tmp_path: Path,
    start_live_site: Callable[[str, str], LiveSite],
) -> None:
    site = start_live_site("py-agy-site", "py-agy-worker-secret")
    agent_addr = _publish_worker_and_spawn_agent(
        site,
        worker_short_name="agy",
        worker_description="Antigravity CLI worker",
        harness="agy",
        permission="full-access",
        agent_name="antigrav",
        agent_display_name="Antigrav",
        model="gemini-test",
        reasoning_effort="medium",
    )

    invocations_log = tmp_path / "agy-invocations.jsonl"
    fake_agy = make_fake_cli(
        tmp_path,
        "fake_agy",
        extra_env={"FAKE_CLI_LOG": str(invocations_log)},
    )
    site.spawn_worker(
        "chobits-worker-agy",
        worker_id="w-agy-e2e",
        harness_name="agy",
        extra_env={"CHOBITS_AGY_BIN": str(fake_agy)},
    )

    # 1. Create thread mentioning @antigrav -> claims turn, promotes report.txt, and posts reply.
    created = site.api(
        "POST",
        "/fed/v1/threads",
        {
            "title": "Python agy worker E2E",
            "prompt": f"@{agent_addr} please run fake agy",
        },
    )
    thread_id = created["thread"]["id"]

    th_after_1 = _wait_thread(
        site,
        thread_id,
        "initial fake-agy reply with promoted report.txt attachment",
        lambda th: any(
            it.get("type") == "post"
            and "Fake agy reply on agy-sid-001" in it.get("body", "")
            and len(it.get("attachments") or []) > 0
            for it in th["items"]
        ),
    )

    # Verify TurnFrames persisted from fake-agy stdout NDJSON.
    encoded_addr = urllib.parse.quote(agent_addr, safe="")
    turns_resp = site.api("GET", f"/fed/v1/conversations/{encoded_addr}/turns")
    assert len(turns_resp["turns"]) == 1
    turn1_id = turns_resp["turns"][0]["turn_id"]
    frames_resp = site.api("GET", f"/fed/v1/turns/{turn1_id}/frames")
    assert len(frames_resp["frames"]) >= 2

    # Verify translated working-status tool event on the completed Studio run.
    assert any(
        it.get("type") == "run"
        and any(
            ev.get("kind") == "tool"
            and ev.get("status") == "done"
            and ev.get("label") == "run_command"
            and ev.get("detail") == "ls -la"
            for ev in it.get("events", [])
        )
        for it in th_after_1["items"]
    )

    # 2. Trigger session_lost -> worker commits session_lost and recovers on agy-sid-002.
    site.api(
        "POST",
        f"/fed/v1/threads/{thread_id}/posts",
        {"body": f"@{agent_addr} TRIGGER_SESSION_LOST"},
    )
    th_after_recovery = _wait_thread(
        site,
        thread_id,
        "agy session_lost recovery on agy-sid-002",
        lambda th: any(
            it.get("type") == "post" and "Fake agy reply on agy-sid-002" in it.get("body", "")
            for it in th["items"]
        ),
    )
    inv_lines = invocations_log.read_text(encoding="utf-8").splitlines()
    assert len(inv_lines) >= 3

    # 3. Configure summaryAgent to recovered agent identity and trigger /btw summary refresh.
    recovered_addr = next(
        (
            p["address"]
            for p in th_after_recovery["participants"]
            if p["address"].startswith("antigrav@py-agy-site~") and p["address"] != agent_addr
        ),
        agent_addr,
    )
    site.api(
        "PUT",
        f"/fed/v1/threads/{thread_id}/summary-agent",
        {"summaryAgent": recovered_addr},
    )
    site.api("POST", f"/fed/v1/threads/{thread_id}/summary/refresh")
    site.wait_for(
        "agy /btw summary refresh",
        lambda: "AGY BTW SUMMARY" in site.api("GET", f"/fed/v1/threads/{thread_id}").get("summary", ""),
    )

    entries = [json.loads(line) for line in invocations_log.read_text(encoding="utf-8").splitlines()]
    assert any(entry.get("is_btw") is True for entry in entries), entries
    assert any("clean_args" in entry for entry in entries), entries


def test_python_worker_codex_against_live_server(
    tmp_path: Path,
    start_live_site: Callable[[str, str], LiveSite],
) -> None:
    site = start_live_site("py-codex-site", "py-codex-worker-secret")
    agent_addr = _publish_worker_and_spawn_agent(
        site,
        worker_short_name="codex",
        worker_description="Codex CLI worker",
        harness="codex",
        permission="workspace-write",
        agent_name="codexer",
        agent_display_name="Codexer",
    )

    fake_codex = make_fake_cli(tmp_path, "fake_codex")
    site.spawn_worker(
        "chobits-worker-codex",
        worker_id="w-codex-e2e",
        harness_name="codex",
        extra_env={"CHOBITS_CODEX_BIN": str(fake_codex)},
    )

    created = site.api(
        "POST",
        "/fed/v1/threads",
        {
            "title": "Python codex worker E2E",
            "prompt": f"@{agent_addr} run turn 1",
        },
    )
    thread_id = created["thread"]["id"]

    site.wait_for(
        "codex turn 1 reply",
        lambda: any(
            it.get("type") == "post" and "Codex reply on codex-th-001" in it.get("body", "")
            for it in site.api("GET", f"/fed/v1/threads/{thread_id}")["items"]
        ),
    )

    # Follow-up post resumes the bound codex-th-001 session.
    site.api(
        "POST",
        f"/fed/v1/threads/{thread_id}/posts",
        {"body": f"@{agent_addr} run turn 2 (resume)"},
    )
    th_after_2 = _wait_thread(
        site,
        thread_id,
        "codex turn 2 reply on resumed session",
        lambda th: sum(
            1
            for it in th["items"]
            if it.get("type") == "post" and "Codex reply on codex-th-001" in it.get("body", "")
        )
        >= 2,
    )

    completed_runs = [
        it
        for it in th_after_2["items"]
        if it.get("type") == "run" and it.get("status") == "completed"
    ]
    assert len(completed_runs) == 2
    assert any(
        ev.get("kind") == "tool"
        and ev.get("status") == "done"
        and ev.get("label") == "shell"
        and ev.get("detail") == "git status"
        and ev.get("durationMs") == 42
        for ev in completed_runs[0].get("events", [])
    )

    # Verify /btw summary refresh forks codex-th-001 ephemerally in read-only sandbox.
    site.api(
        "PUT",
        f"/fed/v1/threads/{thread_id}/summary-agent",
        {"summaryAgent": agent_addr},
    )
    site.api("POST", f"/fed/v1/threads/{thread_id}/summary/refresh")
    site.wait_for(
        "codex /btw ephemeral fork summary",
        lambda: "CODEX BTW SUMMARY on fork-codex-th-001"
        in site.api("GET", f"/fed/v1/threads/{thread_id}").get("summary", ""),
    )


def test_python_worker_omp_against_live_server(
    tmp_path: Path,
    start_live_site: Callable[[str, str], LiveSite],
) -> None:
    site = start_live_site("py-omp-site", "py-omp-worker-secret")
    agent_addr = _publish_worker_and_spawn_agent(
        site,
        worker_short_name="omp",
        worker_description="Oh My Pi worker",
        harness="omp",
        permission="workspace-write",
        agent_name="omper",
        agent_display_name="Omper",
        model="claude-sonnet",
        reasoning_effort="high",
    )

    fake_omp = make_fake_cli(tmp_path, "fake_omp")
    omp_sessions_dir = tmp_path / "omp-sessions"
    site.spawn_worker(
        "chobits-worker-omp",
        worker_id="w-omp-e2e",
        harness_name="omp",
        extra_env={
            "CHOBITS_OMP_BIN": str(fake_omp),
            "CHOBITS_OMP_SESSION_DIR": str(omp_sessions_dir),
        },
    )

    # 1. Initial turn creates omp-report.txt and records translated tool status event.
    created = site.api(
        "POST",
        "/fed/v1/threads",
        {
            "title": "Python omp worker E2E",
            "prompt": f"@{agent_addr} run turn 1",
            "summaryAgent": agent_addr,
        },
    )
    thread_id = created["thread"]["id"]

    th_after_1 = _wait_thread(
        site,
        thread_id,
        "omp turn 1 reply with promoted attachment",
        lambda th: any(
            it.get("type") == "post"
            and "OMP reply on omp-sess-001" in it.get("body", "")
            and len(it.get("attachments") or []) > 0
            for it in th["items"]
        ),
    )
    assert any(
        it.get("type") == "run"
        and any(
            ev.get("kind") == "tool"
            and ev.get("status") == "done"
            and ev.get("label") == "read"
            and ev.get("durationMs") == 25
            for ev in it.get("events", [])
        )
        for it in th_after_1["items"]
    )

    # 2. Refresh summary via native /btw RPC (preserves omp-sess-001).
    site.api("POST", f"/fed/v1/threads/{thread_id}/summary/refresh")
    site.wait_for(
        "omp native /btw summary refresh",
        lambda: "OMP BTW SUMMARY on omp-sess-001"
        in site.api("GET", f"/fed/v1/threads/{thread_id}").get("summary", ""),
    )

    # 3. Follow-up turn still resumes omp-sess-001.
    site.api(
        "POST",
        f"/fed/v1/threads/{thread_id}/posts",
        {"body": f"@{agent_addr} run turn 2"},
    )
    site.wait_for(
        "omp turn 2 reply on resumed omp-sess-001",
        lambda: sum(
            1
            for it in site.api("GET", f"/fed/v1/threads/{thread_id}")["items"]
            if it.get("type") == "post" and "OMP reply on omp-sess-001" in it.get("body", "")
        )
        >= 2,
    )
