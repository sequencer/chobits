"""Fake `codex app-server --listen stdio://` JSON-RPC CLI for Python worker E2E tests."""

from __future__ import annotations

import json
import sys


def _emit(payload: dict[str, object]) -> None:
    print(json.dumps(payload), flush=True)


def main() -> int:
    if sys.argv[1:3] == ["login", "status"]:
        print("Logged in", flush=True)
        return 0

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
            _emit({"jsonrpc": "2.0", "id": req_id, "result": {"userAgent": "fake-codex/1.0"}})
        elif method == "initialized":
            continue
        elif method == "thread/start":
            active_tid = "codex-th-001"
            _emit({"jsonrpc": "2.0", "id": req_id, "result": {"thread": {"id": active_tid}}})
        elif method == "thread/fork":
            active_tid = f"fork-{params.get('threadId') or 'codex-th-001'}"
            assert params.get("ephemeral") is True, params
            assert params.get("sandbox") == "read-only", params
            _emit({"jsonrpc": "2.0", "id": req_id, "result": {"thread": {"id": active_tid}}})
        elif method == "thread/resume":
            active_tid = params.get("threadId") or "codex-th-001"
            _emit({"jsonrpc": "2.0", "id": req_id, "result": {"thread": {"id": active_tid}}})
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
            if "[BTW Side Request]" in text:
                _emit(
                    {
                        "jsonrpc": "2.0",
                        "method": "item/agentMessage/delta",
                        "params": {"threadId": tid, "delta": f"CODEX BTW SUMMARY on {tid}"},
                    }
                )
            else:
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
                        "params": {"threadId": tid, "delta": f"Codex reply on {tid}"},
                    }
                )
            _emit(
                {
                    "jsonrpc": "2.0",
                    "method": "turn/completed",
                    "params": {"threadId": tid, "turn": {"id": "t-1", "status": "completed"}},
                }
            )

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
