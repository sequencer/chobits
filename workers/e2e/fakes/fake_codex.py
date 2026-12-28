"""Fake `codex app-server --listen stdio://` JSON-RPC CLI for worker E2E tests."""

from __future__ import annotations

import base64
import errno
import json
import os
from pathlib import Path
import sys
import time


def _emit(payload: dict[str, object]) -> None:
    print(json.dumps(payload), flush=True)


def _b64url(data: dict[str, object]) -> str:
    raw = json.dumps(data, separators=(",", ":")).encode("utf-8")
    return base64.urlsafe_b64encode(raw).decode("ascii").rstrip("=")


def _handle_interactive_login() -> int:
    codex_home = Path(os.environ.get("CODEX_HOME") or (Path.home() / ".codex"))
    codex_home.mkdir(parents=True, exist_ok=True)
    print(
        "Open https://auth.openai.com/codex/device and enter code ABCD-1234",
        flush=True,
    )
    print("Press Enter after completing browser authentication:", flush=True)
    _ = sys.stdin.readline()
    header = _b64url({"alg": "none", "typ": "JWT"})
    claims = _b64url(
        {
            "sub": os.environ.get("FAKE_CODEX_SUB", "user-e2e-slot-1"),
            "email": os.environ.get("FAKE_CODEX_EMAIL", "alice@example.com"),
        }
    )
    fake_jwt = f"{header}.{claims}.sig"
    (codex_home / "auth.json").write_text(
        json.dumps({"tokens": {"id_token": fake_jwt, "access_token": "tok-e2e"}}),
        encoding="utf-8",
    )
    print("Successfully logged in!", flush=True)
    return 0


def _handle_api_key_login() -> int:
    codex_home = Path(os.environ.get("CODEX_HOME") or (Path.home() / ".codex"))
    codex_home.mkdir(parents=True, exist_ok=True)
    api_key = sys.stdin.read().strip()
    if not api_key:
        print("Missing API key on stdin", file=sys.stderr, flush=True)
        return 1
    (codex_home / "auth.json").write_text(
        json.dumps({"OPENAI_API_KEY": api_key}),
        encoding="utf-8",
    )
    print("Successfully logged in with API key!", flush=True)
    return 0


def _check_filesystem() -> None:
    if "FAKE_CODEX_ISOLATE" in os.environ:
        isolated = os.environ["FAKE_CODEX_ISOLATE"] == "1"
        Path("workspace-probe").write_text("ok")
        canary = Path.home() / "canary"
        if isolated:
            for ns, host in json.loads(os.environ["FAKE_CODEX_NAMESPACES"]).items():
                assert (os.readlink(f"/proc/self/ns/{ns}") == host) == (ns != "mnt"), ns
            assert canary.read_text() == "original"
            try:
                canary.write_text("updated")
            except OSError as err:
                assert err.errno == errno.EROFS, err
            else:
                raise AssertionError("host home is writable")
        else:
            canary.write_text("updated")


def main() -> int:
    if sys.argv[1:3] == ["login", "status"]:
        print("Logged in", flush=True)
        return 0
    if sys.argv[1:] == ["login", "--with-api-key"]:
        return _handle_api_key_login()
    if sys.argv[1:2] == ["login"]:
        return _handle_interactive_login()

    assert sys.argv[1:] == ["app-server", "--listen", "stdio://"], sys.argv[1:]
    active_tid = "codex-th-001"
    used_primary_pct = float(os.environ.get("FAKE_CODEX_INITIAL_USED_PCT", "0.0"))
    used_secondary_pct = float(os.environ.get("FAKE_CODEX_INITIAL_SECONDARY_USED_PCT", "0.0"))

    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        msg = json.loads(line)
        method = msg.get("method")
        req_id = msg.get("id")
        params = msg.get("params") or {}

        if method in ("thread/start", "thread/resume", "thread/fork"):
            assert Path.cwd() == Path(params["cwd"])
            _check_filesystem()
            assert params.get("sandbox") == "danger-full-access", params
            assert params.get("approvalPolicy") == "never", params

        if method == "initialize":
            _emit({"jsonrpc": "2.0", "id": req_id, "result": {"userAgent": "fake-codex/1.0"}})
        elif method == "initialized":
            continue
        elif method == "thread/start":
            active_tid = "codex-th-001"
            _emit({"jsonrpc": "2.0", "id": req_id, "result": {"thread": {"id": active_tid}}})
        elif method == "thread/fork":
            active_tid = f"fork-{params.get('threadId') or 'codex-th-001'}"
            assert params.get("ephemeral") is True, params
            _emit({"jsonrpc": "2.0", "id": req_id, "result": {"thread": {"id": active_tid}}})
        elif method == "thread/resume":
            active_tid = params.get("threadId") or "codex-th-001"
            _emit({"jsonrpc": "2.0", "id": req_id, "result": {"thread": {"id": active_tid}}})
        elif method == "account/rateLimits/read":
            _emit(
                {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "ordinaryUsageAllowed": used_primary_pct < 100.0,
                        "rateLimits": {
                            "limitId": "codex",
                            "primary": {
                                "usedPercent": used_primary_pct,
                                "windowDurationMins": 300,
                                "resetsAt": 1798321866,
                            },
                            "secondary": {
                                "usedPercent": used_secondary_pct,
                                "windowDurationMins": 10080,
                                "resetsAt": 1798500000,
                            },
                        },
                    },
                }
            )
        elif method == "model/list":
            _emit(
                {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "data": [
                            {
                                "id": "gpt-6.3-astra",
                                "model": "gpt-6.3-astra",
                                "displayName": "GPT-6.3-Astra",
                                "hidden": False,
                                "isDefault": True,
                                "defaultReasoningEffort": "medium",
                                "supportedReasoningEfforts": [
                                    {"reasoningEffort": "low", "description": "Fast"},
                                    {"reasoningEffort": "medium", "description": "Balanced"},
                                    {"reasoningEffort": "high", "description": "Deep"},
                                    {"reasoningEffort": "xhigh", "description": "Extra high"},
                                    {"reasoningEffort": "max", "description": "Max"},
                                    {"reasoningEffort": "ultra", "description": "Ultra"},
                                    {"reasoningEffort": "persistent", "description": "Persistent"},
                                ],
                            },
                            {
                                "id": "gpt-6.2-sol",
                                "model": "gpt-6.2-sol",
                                "displayName": "GPT-6.2-Sol",
                                "hidden": False,
                                "isDefault": False,
                                "defaultReasoningEffort": "low",
                                "supportedReasoningEfforts": [
                                    {"reasoningEffort": "low", "description": "Fast"},
                                    {"reasoningEffort": "medium", "description": "Balanced"},
                                    {"reasoningEffort": "high", "description": "Deep"},
                                    {"reasoningEffort": "xhigh", "description": "Extra high"},
                                    {"reasoningEffort": "max", "description": "Max"},
                                    {"reasoningEffort": "ultra", "description": "Ultra"},
                                ],
                            },
                            {
                                "id": "gpt-6-luna",
                                "model": "gpt-6-luna",
                                "displayName": "GPT-6-Luna",
                                "hidden": False,
                                "isDefault": False,
                                "defaultReasoningEffort": "medium",
                                "supportedReasoningEfforts": [
                                    {"reasoningEffort": "low", "description": "Fast"},
                                    {"reasoningEffort": "medium", "description": "Balanced"},
                                    {"reasoningEffort": "high", "description": "Deep"},
                                    {"reasoningEffort": "xhigh", "description": "Extra high"},
                                    {"reasoningEffort": "max", "description": "Max"},
                                ],
                            },
                        ],
                        "nextCursor": None,
                    },
                }
            )
        elif method == "turn/start":
            tid = params.get("threadId") or active_tid
            text = ((params.get("input") or [{}])[0]).get("text") or ""
            _emit({"jsonrpc": "2.0", "id": req_id, "result": {"turn": {"id": "t-1"}}})
            _emit(
                {
                    "jsonrpc": "2.0",
                    "method": "turn/started",
                    "params": {"threadId": tid, "turn": {"id": "t-1"}},
                }
            )
            if "WAIT_FOR_SERVER_RESTART" in text:
                with Path("turn-started").open("a") as starts:
                    starts.write(f"{tid}\n")
                deadline = time.monotonic() + 20
                while not Path("resume-turn").exists():
                    if time.monotonic() > deadline:
                        raise TimeoutError("server did not restart")
                    time.sleep(0.05)
            if "TRIGGER_RATE_LIMIT" in text:
                _emit(
                    {
                        "jsonrpc": "2.0",
                        "method": "turn/completed",
                        "params": {
                            "threadId": tid,
                            "turn": {
                                "id": "t-1",
                                "status": "failed",
                                "error": {
                                    "message": "429 usage_limit_reached: rate limit exceeded"
                                },
                            },
                        },
                    }
                )
                continue

            if "REPORT_QUOTA_82" in text:
                used_primary_pct = 18.0
                used_secondary_pct = 8.0
                _emit(
                    {
                        "jsonrpc": "2.0",
                        "method": "account/rateLimits/updated",
                        "params": {
                            "rateLimits": {
                                "primary": {"usedPercent": 18.0, "windowDurationMins": 300},
                                "secondary": {"usedPercent": 8.0, "windowDurationMins": 10080},
                            }
                        },
                    }
                )

            if "<btw_request " in text:
                _emit(
                    {
                        "jsonrpc": "2.0",
                        "method": "item/agentMessage/delta",
                        "params": {"threadId": tid, "delta": f"CODEX BTW SUMMARY on {tid}"},
                    }
                )
            else:
                codex_home_raw = os.environ.get("CODEX_HOME", "")
                slot_tag = ""
                if codex_home_raw:
                    ch_path = Path(codex_home_raw)
                    if ch_path.name == "home":
                        slot_tag = f" slot={ch_path.parent.name}"
                _emit(
                    {
                        "jsonrpc": "2.0",
                        "method": "item/started",
                        "params": {
                            "threadId": tid,
                            "item": {
                                "id": "cmd-e2e-1",
                                "type": "commandExecution",
                                "command": ["git", "status"],
                            },
                        },
                    }
                )
                _emit(
                    {
                        "jsonrpc": "2.0",
                        "method": "item/completed",
                        "params": {
                            "threadId": tid,
                            "item": {
                                "id": "cmd-e2e-1",
                                "type": "commandExecution",
                                "command": ["git", "status"],
                                "exitCode": 0,
                                "durationMs": 42,
                            },
                        },
                    }
                )
                _emit(
                    {
                        "jsonrpc": "2.0",
                        "method": "item/agentMessage/delta",
                        "params": {
                            "threadId": tid,
                            "delta": f"Codex reply on {tid}{slot_tag}",
                        },
                    }
                )
            _emit(
                {
                    "jsonrpc": "2.0",
                    "method": "turn/completed",
                    "params": {"threadId": tid, "turn": {"id": "t-1", "status": "completed"}},
                }
            )
        elif req_id is not None:
            _emit(
                {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {"code": -32601, "message": f"Unsupported method: {method}"},
                }
            )

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
