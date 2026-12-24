"""Fake Anthropic Claude Code (`claude`) CLI used by black-box worker E2E tests."""

from __future__ import annotations

import json
import os
from pathlib import Path
import sys


def _claude_dir() -> Path:
    explicit = os.environ.get("CLAUDE_CONFIG_DIR", "").strip()
    if explicit:
        return Path(explicit)
    return Path.home() / ".claude"


def _handle_auth_status() -> int:
    cdir = _claude_dir()
    creds_path = cdir / ".credentials.json"
    settings_path = cdir / "settings.json"

    if creds_path.is_file():
        data = json.loads(creds_path.read_text(encoding="utf-8"))
        oauth = data.get("claudeAiOauth") or {}
        print(
            json.dumps(
                {
                    "loggedIn": True,
                    "authMethod": "claude.ai",
                    "apiProvider": "firstParty",
                    "email": oauth.get("email", "carol@anthropic.example"),
                    "orgId": oauth.get("orgId", "org-claude-e2e"),
                    "subscriptionType": "max",
                    "planTier": "max_20x",
                }
            ),
            flush=True,
        )
        return 0

    if settings_path.is_file():
        sdata = json.loads(settings_path.read_text(encoding="utf-8"))
        api_key = (sdata.get("env") or {}).get("ANTHROPIC_API_KEY", "").strip()
        if api_key:
            print(
                json.dumps(
                    {
                        "loggedIn": True,
                        "authMethod": "api_key",
                        "apiProvider": "firstParty",
                        "apiKeySource": "ANTHROPIC_API_KEY",
                    }
                ),
                flush=True,
            )
            return 0

    print(
        json.dumps(
            {
                "loggedIn": False,
                "authMethod": "none",
                "apiProvider": "firstParty",
            }
        ),
        flush=True,
    )
    return 1


def _handle_auth_login() -> int:
    cdir = _claude_dir()
    cdir.mkdir(parents=True, exist_ok=True)
    url = "https://claude.ai/oauth/authorize?z-FakeClaudeE2EOAuthChallengeToken9876"
    # Emit real OSC 8 terminal hyperlink sequences just like `claude auth login` so
    # `alacritty_terminal` parses the screen cleanly into a sanitized OAuth challenge.
    sys.stdout.write("Opening browser to sign in…\nIf the browser didn't open, visit:\n")
    sys.stdout.write(f"\x1b]8;;{url}\x07{url}\x1b]8;;\x07\n")
    sys.stdout.write("Paste code here if prompted > ")
    sys.stdout.flush()

    pasted = sys.stdin.readline().strip()
    if "#" not in pasted:
        sys.stdout.write(
            "That doesn't look like the full code. Copy all of it, including the # in the middle.\n"
        )
        sys.stdout.write("Paste code here if prompted > ")
        sys.stdout.flush()
        _ = sys.stdin.readline()
        return 1

    (cdir / ".credentials.json").write_text(
        json.dumps(
            {
                "claudeAiOauth": {
                    "accessToken": f"sk-ant-oat01-{pasted}",
                    "refreshToken": f"sk-ant-ort01-{pasted}",
                    "email": os.environ.get("FAKE_CLAUDE_EMAIL", "carol@anthropic.example"),
                    "orgId": os.environ.get("FAKE_CLAUDE_ORG", "org-claude-e2e"),
                    "subscriptionType": "max",
                }
            }
        ),
        encoding="utf-8",
    )
    print("Signing in…", flush=True)
    print("Login successful.", flush=True)
    return 0


def main() -> int:
    args = sys.argv[1:]

    if args[:2] == ["auth", "status"]:
        return _handle_auth_status()
    if args[:2] == ["auth", "login"]:
        return _handle_auth_login()

    prompt = sys.stdin.read()
    is_btw = "[BTW Side Request]" in prompt

    assert "-p" in args, args
    assert "--input-format" in args and "text" in args, args
    assert "--output-format" in args and "stream-json" in args, args
    assert "--verbose" in args, args

    resume_sid = args[args.index("--resume") + 1] if "--resume" in args else None

    if is_btw:
        assert "--permission-mode" in args and "plan" in args, args
        assert "--no-session-persistence" in args, args
        fork_sid = f"fork-{resume_sid}" if ("--fork-session" in args and resume_sid) else "claude-btw-ephem"
        print(json.dumps({"type": "system", "subtype": "init", "session_id": fork_sid}), flush=True)
        print(
            json.dumps(
                {
                    "type": "result",
                    "subtype": "success",
                    "is_error": False,
                    "session_id": fork_sid,
                    "result": f"CLAUDE BTW SUMMARY on {fork_sid}",
                }
            ),
            flush=True,
        )
        return 0

    if resume_sid == "claude-sid-001" and "TRIGGER_SESSION_LOST" in prompt:
        print(
            json.dumps(
                {
                    "type": "result",
                    "subtype": "error_during_execution",
                    "is_error": True,
                    "session_id": "unused-err-uuid",
                    "errors": [f"No conversation found with session ID: {resume_sid}"],
                    "startup_failure_reason": "resume_target_not_found",
                }
            ),
            flush=True,
        )
        return 1

    sid = resume_sid or ("claude-sid-002" if "TRIGGER_SESSION_LOST" in prompt else "claude-sid-001")
    slot_tag = ""
    cdir = _claude_dir()
    if cdir.parent.name == "home":
        slot_tag = f" slot={cdir.parent.parent.name}"

    Path("claude-report.txt").write_text("generated by fake claude\n", encoding="utf-8")

    print(json.dumps({"type": "system", "subtype": "init", "session_id": sid}), flush=True)
    if "REPORT_QUOTA_75" in prompt:
        print(
            json.dumps(
                {
                    "type": "rate_limit_event",
                    "rate_limit_info": {
                        "status": "allowed",
                        "utilization": 0.25,
                        "rateLimitType": "5h",
                        "resetsAt": "2026-12-25T12:00:00Z",
                    },
                }
            ),
            flush=True,
        )
    print(
        json.dumps(
            {
                "type": "assistant",
                "session_id": sid,
                "message": {
                    "role": "assistant",
                    "content": [
                        {"type": "thinking", "thinking": "Checking files"},
                        {
                            "type": "tool_use",
                            "id": "toolu_e2e_1",
                            "name": "Bash",
                            "input": {"command": "git status --short"},
                        },
                    ],
                },
            }
        ),
        flush=True,
    )
    print(
        json.dumps(
            {
                "type": "user",
                "session_id": sid,
                "message": {
                    "role": "user",
                    "content": [
                        {
                            "type": "tool_result",
                            "tool_use_id": "toolu_e2e_1",
                            "content": "clean",
                            "is_error": False,
                        }
                    ],
                },
            }
        ),
        flush=True,
    )
    reply = f"Fake claude reply on {sid}{slot_tag} with chobits-file://claude-report.txt"
    print(
        json.dumps(
            {
                "type": "assistant",
                "session_id": sid,
                "message": {
                    "role": "assistant",
                    "content": [{"type": "text", "text": reply}],
                },
            }
        ),
        flush=True,
    )
    print(
        json.dumps(
            {
                "type": "result",
                "subtype": "success",
                "is_error": False,
                "session_id": sid,
                "result": reply,
            }
        ),
        flush=True,
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
