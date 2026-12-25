"""Fake Antigravity (`agy`) CLI used by black-box worker E2E tests."""

from __future__ import annotations

import json
import os
from pathlib import Path
import sys


def _append_log(entry: dict[str, object]) -> None:
    log_path = os.environ.get("FAKE_CLI_LOG")
    if not log_path:
        return
    with Path(log_path).open("a", encoding="utf-8") as fh:
        fh.write(json.dumps(entry) + "\n")


def _saw_prior_session_lost() -> bool:
    log_path = os.environ.get("FAKE_CLI_LOG")
    if not log_path:
        return False
    p = Path(log_path)
    if not p.is_file():
        return False
    for line in p.read_text(encoding="utf-8").splitlines():
        try:
            entry = json.loads(line)
        except Exception:
            continue
        if isinstance(entry, dict) and entry.get("session_lost") is True:
            return True
    return False


def _emit(payload: dict[str, object]) -> None:
    print(json.dumps(payload), flush=True)


def _run_acp_mode(args: list[str]) -> int:
    sid = ""
    turn_idx = 0
    pending_bg_prompt_id: int | str | None = None
    pending_bg_sid = ""

    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        msg = json.loads(line)
        method = msg.get("method")
        req_id = msg.get("id")
        params = msg.get("params") or {}

        if method == "initialize":
            _emit(
                {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "protocolVersion": 1,
                        "agentCapabilities": {
                            "loadSession": True,
                            "sessionCapabilities": {"resume": {}, "load": {}, "close": {}},
                        },
                    },
                }
            )
            continue

        if method == "session/new":
            sid = "agy-sid-002" if _saw_prior_session_lost() else "agy-sid-001"
            _emit(
                {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "sessionId": sid,
                        "models": {
                            "availableModels": [
                                {"modelId": "gemini-test", "name": "Gemini Test"},
                            ],
                            "currentModelId": "gemini-test",
                        },
                        "modes": {
                            "currentModeId": "default",
                            "availableModes": [
                                {"id": "default", "name": "Default"},
                                {"id": "accept-edits", "name": "Accept edits"},
                                {"id": "auto", "name": "Auto"},
                                {"id": "plan", "name": "Plan"},
                            ],
                        },
                    },
                }
            )
            continue

        if method in ("session/resume", "session/load"):
            sid = str(params.get("sessionId") or sid or "agy-sid-001")
            _emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
            continue

        if method in (
            "session/set_mode",
            "session/set_model",
            "session/set_config_option",
            "session/close",
        ):
            _emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
            continue

        if method == "session/cancel":
            if pending_bg_prompt_id is not None:
                _emit(
                    {
                        "jsonrpc": "2.0",
                        "id": pending_bg_prompt_id,
                        "result": {"stopReason": "cancelled"},
                    }
                )
                pending_bg_prompt_id = None
            continue

        if method == "session/prompt":
            prompt_blocks = params.get("prompt") or []
            text = ""
            if isinstance(prompt_blocks, list) and prompt_blocks:
                first = prompt_blocks[0]
                if isinstance(first, dict):
                    text = str(first.get("text") or "")
            active_sid = str(params.get("sessionId") or sid or "agy-sid-001")

            if pending_bg_prompt_id is not None:
                # Mid-turn steer while background task is still running.
                _append_log(
                    {
                        "args": ["acp", *args],
                        "cwd": os.getcwd(),
                        "prompt_len": len(text),
                        "is_btw": False,
                        "transport": "acp",
                        "is_steer": True,
                        "session_id": active_sid,
                    }
                )
                _emit(
                    {
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": pending_bg_sid,
                            "update": {
                                "sessionUpdate": "agent_message_chunk",
                                "messageId": "bg-steer-reply",
                                "content": {"type": "text", "text": f"STEER-ACK:{text.strip()}"},
                            },
                        },
                    }
                )
                _emit(
                    {
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": pending_bg_sid,
                            "update": {
                                "sessionUpdate": "tool_call_update",
                                "toolCallId": "bg-e2e-1",
                                "name": "run_command",
                                "args": {"CommandLine": "sleep 1"},
                                "status": "completed",
                            },
                        },
                    }
                )
                _emit(
                    {
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": pending_bg_sid,
                            "update": {
                                "sessionUpdate": "agent_message_chunk",
                                "messageId": "bg-done",
                                "content": {"type": "text", "text": "\n\nBG-STEER-DONE"},
                            },
                        },
                    }
                )
                _emit(
                    {
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "stopReason": "end_turn",
                            "usage": {
                                "inputTokens": 300,
                                "outputTokens": 20,
                                "cachedReadTokens": 100,
                                "cachedWriteTokens": 0,
                                "thoughtTokens": 5,
                            },
                        },
                    }
                )
                _emit(
                    {
                        "jsonrpc": "2.0",
                        "id": pending_bg_prompt_id,
                        "result": {
                            "stopReason": "end_turn",
                            "usage": {
                                "inputTokens": 900,
                                "outputTokens": 35,
                                "cachedReadTokens": 250,
                                "cachedWriteTokens": 0,
                                "thoughtTokens": 10,
                            },
                        },
                    }
                )
                pending_bg_prompt_id = None
                continue

            if active_sid == "agy-sid-001" and "TRIGGER_SESSION_LOST" in text:
                _append_log(
                    {
                        "args": ["acp", *args],
                        "cwd": os.getcwd(),
                        "prompt_len": len(text),
                        "is_btw": False,
                        "transport": "acp",
                        "session_id": active_sid,
                        "session_lost": True,
                    }
                )
                _emit(
                    {
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": {
                            "code": -32002,
                            "message": f"Session not found: {active_sid}",
                        },
                    }
                )
                continue

            _append_log(
                {
                    "args": ["acp", *args],
                    "cwd": os.getcwd(),
                    "prompt_len": len(text),
                    "is_btw": False,
                    "transport": "acp",
                    "session_id": active_sid,
                }
            )

            if "TRIGGER_BG_STEER" in text:
                pending_bg_prompt_id = req_id
                pending_bg_sid = active_sid
                _emit(
                    {
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": active_sid,
                            "update": {
                                "sessionUpdate": "tool_call",
                                "toolCallId": "bg-e2e-1",
                                "name": "run_command",
                                "args": {"CommandLine": "sleep 1"},
                                "status": "in_progress",
                            },
                        },
                    }
                )
                _emit(
                    {
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": active_sid,
                            "update": {
                                "sessionUpdate": "agent_message_chunk",
                                "messageId": "bg-start",
                                "content": {"type": "text", "text": "bg-started"},
                            },
                        },
                    }
                )
                continue

            turn_idx += 1
            Path("report.txt").write_text("generated by fake agy\n", encoding="utf-8")
            _emit(
                {
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": active_sid,
                        "update": {
                            "sessionUpdate": "agent_thought_chunk",
                            "messageId": f"thought-{turn_idx}",
                            "content": {"type": "text", "text": "Planning tool call"},
                        },
                    },
                }
            )
            _emit(
                {
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": active_sid,
                        "update": {
                            "sessionUpdate": "tool_call",
                            "toolCallId": f"tool-{turn_idx}-1",
                            "name": "run_command",
                            "args": {"CommandLine": "ls -la"},
                            "status": "in_progress",
                        },
                    },
                }
            )
            _emit(
                {
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": active_sid,
                        "update": {
                            "sessionUpdate": "tool_call_update",
                            "toolCallId": f"tool-{turn_idx}-1",
                            "name": "run_command",
                            "args": {"CommandLine": "ls -la"},
                            "status": "completed",
                        },
                    },
                }
            )
            _emit(
                {
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": active_sid,
                        "update": {
                            "sessionUpdate": "usage_update",
                            "used": 1200,
                            "size": 1048576,
                            "_meta": {
                                "antigravity": {
                                    "turnUsage": {
                                        "inputTokens": 1200,
                                        "outputTokens": 45,
                                        "cachedReadTokens": 300,
                                        "cachedWriteTokens": 0,
                                        "thoughtTokens": 15,
                                        "totalTokens": 1560,
                                    }
                                }
                            },
                        },
                    },
                }
            )
            _emit(
                {
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": active_sid,
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "messageId": f"reply-{turn_idx}",
                            "content": {
                                "type": "text",
                                "text": f"Fake agy reply on {active_sid} with chobits-file://report.txt",
                            },
                        },
                    },
                }
            )
            _emit(
                {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "stopReason": "end_turn",
                        "usage": {
                            "inputTokens": 1200,
                            "outputTokens": 45,
                            "cachedReadTokens": 300,
                            "cachedWriteTokens": 0,
                            "thoughtTokens": 15,
                        },
                    },
                }
            )
            continue

    return 0


def main() -> int:
    args = sys.argv[1:]

    if args == ["login", "--status"]:
        print("Logged in", flush=True)
        return 0

    if args[:2] == ["conversations", "clean"]:
        _append_log({"clean_args": args})
        return 0

    if args[:1] == ["acp"]:
        return _run_acp_mode(args[1:])

    prompt = sys.stdin.read()
    is_btw = "<btw_request " in prompt
    _append_log(
        {
            "args": args,
            "cwd": os.getcwd(),
            "prompt_len": len(prompt),
            "is_btw": is_btw,
            "transport": "pipe",
        }
    )

    if is_btw:
        assert "--mode" in args and "plan" in args, args
        assert "--conversation" not in args, args
        assert "--dangerously-skip-permissions" not in args, args
        print(json.dumps({"event": "init", "session_id": "agy-btw-ephem"}), flush=True)
        print(
            json.dumps(
                {
                    "event": "result",
                    "status": "COMPLETED",
                    "session_id": "agy-btw-ephem",
                    "response": "AGY BTW SUMMARY",
                }
            ),
            flush=True,
        )
        return 0

    assert "--input-format" in args and "text" in args, args
    assert "--output-format" in args and "stream-json" in args, args
    assert "--mode" in args and "auto" in args, args
    assert "--dangerously-skip-permissions" in args, args

    conv = args[args.index("--conversation") + 1] if "--conversation" in args else None
    if conv == "agy-sid-001" and "TRIGGER_SESSION_LOST" in prompt:
        sys.stderr.write("Error: conversation agy-sid-001 not found\n")
        sys.stderr.flush()
        return 1

    sid = conv or ("agy-sid-002" if "TRIGGER_SESSION_LOST" in prompt else "agy-sid-001")
    Path("report.txt").write_text("generated by fake agy\n", encoding="utf-8")

    print(json.dumps({"event": "init", "session_id": sid}), flush=True)
    print(
        json.dumps(
            {
                "event": "step_update",
                "step_update": {
                    "step_index": 1,
                    "state": "ACTIVE",
                    "step_type": "tool",
                    "tool_name": "run_command",
                    "tool_info": {"parameters": {"CommandLine": "ls -la"}},
                },
            }
        ),
        flush=True,
    )
    print(
        json.dumps(
            {
                "event": "step_update",
                "step_update": {
                    "step_index": 1,
                    "state": "DONE",
                    "step_type": "tool",
                    "tool_name": "run_command",
                    "duration_seconds": 0.15,
                    "tool_info": {"parameters": {"CommandLine": "ls -la"}},
                },
            }
        ),
        flush=True,
    )
    print(
        json.dumps(
            {
                "event": "step_update",
                "step_type": "text",
                "text_delta": "Fake agy working...",
            }
        ),
        flush=True,
    )
    print(
        json.dumps(
            {
                "event": "result",
                "status": "COMPLETED",
                "session_id": sid,
                "response": f"Fake agy reply on {sid} with chobits-file://report.txt",
            }
        ),
        flush=True,
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
