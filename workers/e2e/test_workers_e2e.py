"""End-to-end integration tests running real Rust workers (`*-chan`) against a live `chobits` server."""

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


def test_worker_agy_against_live_server(
    tmp_path: Path,
    start_live_site: Callable[[str, str], LiveSite],
) -> None:
    site = start_live_site("agy-chan-site", "agy-worker-secret")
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
        "agy-chan",
        worker_id="w-agy-e2e",
        harness_name="agy",
        extra_env={"CHOBITS_AGY_BIN": str(fake_agy)},
    )

    # 1. Create thread mentioning @antigrav -> claims turn, promotes report.txt, and posts reply.
    created = site.api(
        "POST",
        "/fed/v1/threads",
        {
            "title": "agy-chan worker E2E",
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

    # Verify translated working-status tool event and real ACP usage on the completed Studio run.
    assert any(
        it.get("type") == "run"
        and any(
            ev.get("kind") == "tool"
            and ev.get("status") == "done"
            and ev.get("label") == "run_command"
            and ev.get("detail") == "ls -la"
            for ev in it.get("events", [])
        )
        and (it.get("usage") or {}).get("inputTokens") == 1200
        and (it.get("usage") or {}).get("cachedInputTokens") == 300
        and (it.get("usage") or {}).get("outputTokens") == 45
        and (it.get("usage") or {}).get("reasoningTokens") == 15
        and (it.get("usage") or {}).get("contextLimitTokens") == 1048576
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
            if p["address"].startswith("antigrav@agy-chan-site~") and p["address"] != agent_addr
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

    # 4. Trigger background task + mid-turn steer over ACP and verify both complete cleanly.
    site.api(
        "POST",
        f"/fed/v1/threads/{thread_id}/posts",
        {"body": f"@{recovered_addr} TRIGGER_BG_STEER"},
    )
    running_run = site.wait_for(
        "agy ACP background turn running",
        lambda: next(
            (
                it
                for it in site.api("GET", f"/fed/v1/threads/{thread_id}")["items"]
                if it.get("type") == "run"
                and it.get("status") == "running"
                and any(
                    ev.get("kind") == "tool" and ev.get("status") == "running"
                    for ev in it.get("events", [])
                )
            ),
            None,
        ),
    )
    site.api(
        "POST",
        f"/fed/v1/threads/{thread_id}/runs/{running_run['id']}/steer",
        {"instruction": "check-status"},
    )
    _wait_thread(
        site,
        thread_id,
        "agy ACP background task + steer reply",
        lambda th: any(
            it.get("type") == "post"
            and "bg-started" in it.get("body", "")
            and "STEER-ACK:check-status" in it.get("body", "")
            and "BG-STEER-DONE" in it.get("body", "")
            for it in th["items"]
        ),
    )

    entries = [json.loads(line) for line in invocations_log.read_text(encoding="utf-8").splitlines()]
    assert any(entry.get("transport") == "acp" for entry in entries), entries
    assert any(entry.get("is_steer") is True for entry in entries), entries
    assert any(entry.get("is_btw") is True for entry in entries), entries
    assert any("clean_args" in entry for entry in entries), entries


def test_worker_codex_against_live_server(
    tmp_path: Path,
    start_live_site: Callable[[str, str], LiveSite],
) -> None:
    site = start_live_site("codex-chan-site", "codex-worker-secret")
    agent_addr = _publish_worker_and_spawn_agent(
        site,
        worker_short_name="codex",
        worker_description="Codex CLI worker",
        harness="codex",
        permission="workspace-write",
        agent_name="codexer",
        agent_display_name="Codexer",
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
        worker_id="w-codex-e2e",
        harness_name="codex",
        extra_env={"CHOBITS_CODEX_BIN": str(fake_codex)},
    )

    created = site.api(
        "POST",
        "/fed/v1/threads",
        {
            "title": "codex-chan worker E2E",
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

    # Verify zero-config /btw summary refresh (without manually setting summaryAgent)
    # automatically forks the active session `codex-th-001` ephemerally in read-only sandbox.
    assert th_after_2.get("summaryAgent") is None
    site.api("POST", f"/fed/v1/threads/{thread_id}/summary/refresh")
    site.wait_for(
        "codex zero-config /btw ephemeral fork summary",
        lambda: "CODEX BTW SUMMARY on fork-codex-th-001"
        in site.api("GET", f"/fed/v1/threads/{thread_id}").get("summary", ""),
    )


def test_worker_omp_against_live_server(
    tmp_path: Path,
    start_live_site: Callable[[str, str], LiveSite],
) -> None:
    site = start_live_site("omp-chan-site", "omp-worker-secret")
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

    # 1. Initial turn creates omp-report.txt and records translated tool status event.
    created = site.api(
        "POST",
        "/fed/v1/threads",
        {
            "title": "omp-chan worker E2E",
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


def test_worker_codex_web_pty_login_slot_isolation_and_rate_limit(
    tmp_path: Path,
    start_live_site: Callable[[str, str], LiveSite],
) -> None:
    site = start_live_site("codex-pool-site", "codex-pool-secret")
    worker_address = f"codex@{site.site_id}"
    site.api(
        "POST",
        "/fed/v1/directory/publish",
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
            "CHOBITS_BWRAP_BIN": "auto",
        },
    )

    # 1. Start guided OAuth login session and wait for sanitized device-code challenge from codex-chan.
    session = site.api(
        "POST",
        "/fed/v1/studio/worker-accounts/login-sessions",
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
                (s := site.api("GET", f"/fed/v1/studio/worker-accounts/login-sessions/{login_id}"))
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
        f"/fed/v1/studio/worker-accounts/login-sessions/{login_id}/submit",
        {"confirm": True},
    )
    completed = site.wait_for(
        "guided OAuth login completion and slot commit",
        lambda: (
            s
            if (
                (s := site.api("GET", f"/fed/v1/studio/worker-accounts/login-sessions/{login_id}"))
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
                for acc in site.api("GET", "/fed/v1/studio/worker-accounts")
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
            for w in site.api("GET", "/fed/v1/studio/workers")
        ),
    )

    # 2b. Verify direct non-PTY API key login seals a second slot with custom initial access policy and never leaks apiKey.
    api_login = site.api(
        "POST",
        "/fed/v1/studio/worker-accounts/login-sessions",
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
                (s := site.api("GET", f"/fed/v1/studio/worker-accounts/login-sessions/{api_login_id}"))
                and s.get("status") == "completed"
            )
            else None
        ),
    )
    assert "sk-e2e-direct-secret-9999" not in json.dumps(api_completed)
    api_slot_id = api_completed["committedSlot"]["id"]
    assert api_slot_id != slot_id
    assert api_completed["committedSlot"]["localPolicy"] == "owner_only"
    # Log out the secondary API-key slot so step 3 auto-balances deterministically onto slot_id.
    site.api("POST", f"/fed/v1/studio/worker-accounts/{api_slot_id}/logout")

    # 3. Spawn agent (auto-balances onto the newly logged-in slot) and execute a turn reporting 82% quota left.
    agent = site.api(
        "POST",
        "/fed/v1/studio/agents",
        {
            "name": "pooled-codex",
            "displayName": "Pooled Codex",
            "workerAddress": worker_address,
        },
    )
    assert agent["accountSlotId"] == slot_id
    agent_addr = agent["address"]

    created = site.api(
        "POST",
        "/fed/v1/threads",
        {
            "title": "Pooled Codex slot E2E",
            "prompt": f"@{agent_addr} REPORT_QUOTA_82",
        },
    )
    thread_id = created["thread"]["id"]
    _wait_thread(
        site,
        thread_id,
        "pooled codex turn 1 reply",
        lambda th: any(
            it.get("type") == "post" and f"slot={slot_id}" in it.get("body", "")
            for it in th["items"]
        ),
    )
    site.wait_for(
        "worker normalized remainingPct updated to 82% with merged resetAt preserved",
        lambda: any(
            acc["id"] == slot_id
            and abs(acc["remainingPct"] - 82.0) < 0.01
            and acc.get("resetAt") is not None
            for acc in site.api("GET", "/fed/v1/studio/worker-accounts")
        ),
    )

    # 4. Trigger rate limit -> turn fails cleanly back to thread (no session_lost) & slot drops to 0% exhausted.
    site.api(
        "POST",
        f"/fed/v1/threads/{thread_id}/posts",
        {"body": f"@{agent_addr} TRIGGER_RATE_LIMIT"},
    )
    _wait_thread(
        site,
        thread_id,
        "rate-limit failed run surfaced in thread without session_lost",
        lambda th: any(
            it.get("type") == "run"
            and it.get("status") == "failed"
            and "usage_limit_reached" in (it.get("summary") or "")
            for it in th["items"]
        ),
    )
    site.wait_for(
        "slot marked exhausted with 0% remaining",
        lambda: any(
            acc["id"] == slot_id and acc["health"] == "exhausted" and acc["remainingPct"] == 0.0
            for acc in site.api("GET", "/fed/v1/studio/worker-accounts")
        ),
    )


def test_worker_claude_alacritty_pty_login_and_live_server(
    tmp_path: Path,
    start_live_site: Callable[[str, str], LiveSite],
) -> None:
    site = start_live_site("claude-chan-site", "claude-worker-secret")
    worker_address = f"claude@{site.site_id}"
    site.api(
        "POST",
        "/fed/v1/directory/publish",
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
            "CHOBITS_BWRAP_BIN": "auto",
            "CHOBITS_ANTHROPIC_USAGE_URL": "disabled",
            "CHOBITS_CLAUDE_MODELS_URL": "disabled",
        },
    )

    # 1. Start guided OAuth login session -> claude-chan drives `claude auth login` in alacritty_terminal PTY
    #    and extracts the sanitized OAuth URL from the OSC 8 hyperlink without exposing raw terminal output.
    session = site.api(
        "POST",
        "/fed/v1/studio/worker-accounts/login-sessions",
        {"workerAddress": worker_address, "label": "carol-claude-max"},
    )
    login_id = session["id"]
    assert "screen" not in session

    snap_session = site.wait_for(
        "sanitized Claude OAuth URL from alacritty_terminal PTY",
        lambda: (
            s
            if (
                (s := site.api("GET", f"/fed/v1/studio/worker-accounts/login-sessions/{login_id}"))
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
        f"/fed/v1/studio/worker-accounts/login-sessions/{login_id}/submit",
        {"code": "claudeOAuthCodeE2E#claudeStatePartE2E"},
    )
    completed = site.wait_for(
        "Claude OAuth login completion and slot commit",
        lambda: (
            s
            if (
                (s := site.api("GET", f"/fed/v1/studio/worker-accounts/login-sessions/{login_id}"))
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
                for acc in site.api("GET", "/fed/v1/studio/worker-accounts")
                if acc["id"] == slot_id and acc.get("health") == "ready"
            ),
            None,
        ),
    )
    assert ready_slot["remainingPct"] == 100.0

    # Verify claude-chan discovered real models from fake_claude's published-e2e.json catalog.
    site.wait_for(
        "claude-chan live model catalog pushed to server",
        lambda: any(
            w.get("address") == worker_address
            and [m.get("id") for m in (w.get("models") or [])]
            == ["claude-opus-4-6", "claude-sonnet-4-6"]
            for w in site.api("GET", "/fed/v1/studio/workers")
        ),
    )

    # 2b. Verify direct non-PTY API key login writes isolated settings.json and never leaks apiKey.
    api_login = site.api(
        "POST",
        "/fed/v1/studio/worker-accounts/login-sessions",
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
                (s := site.api("GET", f"/fed/v1/studio/worker-accounts/login-sessions/{api_login_id}"))
                and s.get("status") == "completed"
            )
            else None
        ),
    )
    assert "sk-ant-e2e-direct-secret-7777" not in json.dumps(api_completed)
    api_slot_id = api_completed["committedSlot"]["id"]
    site.api("POST", f"/fed/v1/studio/worker-accounts/{api_slot_id}/logout")

    # 3. Spawn agent on the logged-in Claude OAuth slot and run initial turn + attachment + quota telemetry.
    agent = site.api(
        "POST",
        "/fed/v1/studio/agents",
        {
            "name": "clauder",
            "displayName": "Clauder",
            "workerAddress": worker_address,
            "model": "claude-opus-4-6",
            "reasoningEffort": "high",
            "sandboxMode": "workspace-write",
            "initialPolicy": {
                "agent_address": f"clauder@{site.site_id}",
                "access_mode": "local",
                "allow": [site.owner_address],
                "hold": [],
                "approvers": [site.owner_address],
                "sharable": False,
                "unmatched_action": "allow",
            },
        },
    )
    assert agent["accountSlotId"] == slot_id
    agent_addr = str(agent["address"])

    created = site.api(
        "POST",
        "/fed/v1/threads",
        {
            "title": "claude-chan worker E2E",
            "prompt": f"@{agent_addr} REPORT_QUOTA_75 please run fake claude",
        },
    )
    thread_id = created["thread"]["id"]

    th_after_1 = _wait_thread(
        site,
        thread_id,
        "initial fake-claude reply with slot tag and promoted claude-report.txt",
        lambda th: any(
            it.get("type") == "post"
            and f"Fake claude reply on claude-sid-001 slot={slot_id}" in it.get("body", "")
            and len(it.get("attachments") or []) > 0
            for it in th["items"]
        ),
    )

    assert any(
        it.get("type") == "run"
        and any(
            ev.get("kind") == "tool"
            and ev.get("status") == "done"
            and ev.get("label") == "Bash"
            and ev.get("detail") == "git status --short"
            for ev in it.get("events", [])
        )
        for it in th_after_1["items"]
    )
    site.wait_for(
        "Claude rate_limit_event remainingPct updated to 75%",
        lambda: any(
            acc["id"] == slot_id and abs(acc["remainingPct"] - 75.0) < 0.01
            for acc in site.api("GET", "/fed/v1/studio/worker-accounts")
        ),
    )

    # 4. Zero-config /btw summary refresh forks claude-sid-001 ephemerally without mutating bound session.
    site.api("POST", f"/fed/v1/threads/{thread_id}/summary/refresh")
    site.wait_for(
        "claude zero-config /btw ephemeral fork summary",
        lambda: "CLAUDE BTW SUMMARY on fork-claude-sid-001"
        in site.api("GET", f"/fed/v1/threads/{thread_id}").get("summary", ""),
    )

    # 5. Trigger session_lost -> claude-chan commits session_lost and recovers on claude-sid-002.
    site.api(
        "POST",
        f"/fed/v1/threads/{thread_id}/posts",
        {"body": f"@{agent_addr} TRIGGER_SESSION_LOST"},
    )
    _wait_thread(
        site,
        thread_id,
        "claude session_lost recovery on claude-sid-002",
        lambda th: any(
            it.get("type") == "post"
            and "Fake claude reply on claude-sid-002" in it.get("body", "")
            for it in th["items"]
        ),
    )


