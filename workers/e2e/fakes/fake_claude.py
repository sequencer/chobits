"""Fake Anthropic Claude Code (`claude`) CLI used by black-box worker E2E tests."""

from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys
import termios
import time
import tty
import urllib.request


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
    catalog_dir = cdir / "cache" / "model-catalog"
    catalog_dir.mkdir(parents=True, exist_ok=True)
    (catalog_dir / "published-e2e.json").write_text(
        json.dumps(
            {
                "surfaces": {
                    "cc": {
                        "model_selector_state": [{"id": "cc", "model": "claude-opus-4-6"}],
                        "model_selector_config": [
                            {
                                "id": "cc",
                                "models": [
                                    {
                                        "id": "claude-opus-4-6",
                                        "name": "Claude Opus 4.6",
                                        "runtime": {
                                            "effort_levels": ["low", "medium", "high"],
                                            "default_effort": "high",
                                        },
                                    },
                                    {
                                        "id": "claude-sonnet-4-6",
                                        "name": "Claude Sonnet 4.6",
                                        "runtime": {
                                            "effort_levels": ["low", "medium", "high"],
                                            "default_effort": "medium",
                                        },
                                    },
                                ],
                            }
                        ],
                    }
                }
            }
        ),
        encoding="utf-8",
    )
    print("Signing in…", flush=True)
    print("Login successful.", flush=True)
    return 0


def _parse_hooks_settings(raw_settings: str | None) -> tuple[dict[str, list[str]], dict[str, list[str]]]:
    cmd_hooks: dict[str, list[str]] = {}
    http_hooks: dict[str, list[str]] = {}
    if not raw_settings:
        return cmd_hooks, http_hooks
    text = raw_settings.strip()
    if text.startswith("{"):
        data = json.loads(text)
    else:
        p = Path(text)
        if not p.is_file():
            return cmd_hooks, http_hooks
        data = json.loads(p.read_text(encoding="utf-8"))
    hooks_root = data.get("hooks") or {}
    for event_name, entries in hooks_root.items():
        if not isinstance(entries, list):
            continue
        for entry in entries:
            if not isinstance(entry, dict):
                continue
            for hook in entry.get("hooks") or []:
                if not isinstance(hook, dict):
                    continue
                htype = hook.get("type")
                if htype == "command" and hook.get("command"):
                    cmd_hooks.setdefault(event_name, []).append(str(hook["command"]))
                elif htype == "http" and hook.get("url"):
                    http_hooks.setdefault(event_name, []).append(str(hook["url"]))
    return cmd_hooks, http_hooks


def _fire_hook(
    event_name: str,
    payload: dict,
    cmd_hooks: dict[str, list[str]],
    http_hooks: dict[str, list[str]],
) -> dict:
    body_obj = dict(payload)
    body_obj.setdefault("hook_event_name", event_name)
    raw = json.dumps(body_obj).encode("utf-8")
    last_resp: dict = {}

    for cmd in cmd_hooks.get(event_name) or []:
        try:
            res = subprocess.run(
                cmd,
                shell=True,
                input=raw,
                env=os.environ.copy(),
                capture_output=True,
                timeout=10,
                check=False,
            )
            out = (res.stdout or b"").decode("utf-8", errors="replace").strip()
            if out.startswith("{"):
                parsed = json.loads(out)
                if isinstance(parsed, dict):
                    last_resp = parsed
        except Exception:
            pass

    for url in http_hooks.get(event_name) or []:
        try:
            req = urllib.request.Request(
                url,
                data=raw,
                headers={"Content-Type": "application/json"},
                method="POST",
            )
            with urllib.request.urlopen(req, timeout=10) as resp:
                out = resp.read().decode("utf-8", errors="replace").strip()
                if out.startswith("{"):
                    parsed = json.loads(out)
                    if isinstance(parsed, dict):
                        last_resp = parsed
        except Exception:
            pass

    return last_resp


def _append_jsonl(path: Path, record: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a", encoding="utf-8") as fh:
        fh.write(json.dumps(record) + "\n")
        fh.flush()


def _read_pty_prompt() -> str | None:
    fd = sys.stdin.fileno()
    buf = bytearray()
    in_paste = False
    while True:
        try:
            chunk = os.read(fd, 4096)
        except OSError:
            return None
        if not chunk:
            return None if not buf else buf.decode("utf-8", errors="replace")
        if chunk == b"\x04" and not buf:
            return None
        buf.extend(chunk)
        if b"\x1b[200~" in buf:
            in_paste = True
        if in_paste:
            end_idx = buf.find(b"\x1b[201~")
            if end_idx != -1:
                after = buf[end_idx + len(b"\x1b[201~") :]
                if b"\r" in after or b"\n" in after:
                    raw = buf[:end_idx].replace(b"\x1b[200~", b"")
                    return raw.decode("utf-8", errors="replace")
        else:
            if b"\r" in buf or b"\n" in buf:
                raw = buf.split(b"\r", 1)[0].split(b"\n", 1)[0]
                return raw.decode("utf-8", errors="replace")


def _run_interactive_pty(args: list[str]) -> int:
    raw_settings = args[args.index("--settings") + 1] if "--settings" in args else None
    resume_sid = args[args.index("--resume") + 1] if "--resume" in args else None
    cmd_hooks, http_hooks = _parse_hooks_settings(raw_settings)

    if resume_sid == "missing-session-uuid":
        sys.stdout.write(f"No conversation found with session ID: {resume_sid}\n")
        sys.stdout.flush()
        return 1

    cdir = _claude_dir()
    slot_tag = ""
    if cdir.parent.name == "home":
        slot_tag = f" slot={cdir.parent.parent.name}"

    transcript_dir = cdir / "fake-transcripts"
    try:
        transcript_dir.mkdir(parents=True, exist_ok=True)
    except OSError:
        transcript_dir = Path.cwd() / ".fake-claude-transcripts"
        transcript_dir.mkdir(parents=True, exist_ok=True)

    if resume_sid:
        sid = resume_sid
    elif os.environ.get("FAKE_CLAUDE_SID", "").strip():
        sid = os.environ.get("FAKE_CLAUDE_SID", "").strip()
    elif (transcript_dir / "claude-sid-001.jsonl").exists():
        sid = "claude-sid-002"
    else:
        sid = "claude-sid-001"
    transcript_path = transcript_dir / f"{sid}.jsonl"

    old_termios = None
    if sys.stdin.isatty():
        try:
            old_termios = termios.tcgetattr(sys.stdin.fileno())
            tty.setraw(sys.stdin.fileno())
        except termios.error:
            old_termios = None

    try:
        if not resume_sid and os.environ.get("FAKE_CLAUDE_STARTUP_MODALS") == "1":
            fd = sys.stdin.fileno()

            def _read_enter_only() -> None:
                buf = bytearray()
                while b"\r" not in buf and b"\n" not in buf:
                    chunk = os.read(fd, 64)
                    if not chunk:
                        raise RuntimeError("EOF during fake Claude onboarding modal")
                    buf.extend(chunk)
                if b"\x1b[B" in buf:
                    raise RuntimeError(f"Expected Enter without Down for modal, got {bytes(buf)!r}")

            def _run_yes_no_modal(title: str, accept_label: str, bounce_once: bool) -> None:
                selected = 0
                bounced = False

                def _draw() -> None:
                    sys.stdout.write(f"\x1b[2J\x1b[H{title}\r\n")
                    if selected == 0:
                        sys.stdout.write(f"❯ No, exit\r\n  {accept_label}\r\n")
                    else:
                        sys.stdout.write(f"  No, exit\r\n❯ {accept_label}\r\n")
                    sys.stdout.flush()

                _draw()
                buf = bytearray()
                while True:
                    chunk = os.read(fd, 64)
                    if not chunk:
                        raise RuntimeError(f"EOF during modal {title!r}")
                    buf.extend(chunk)
                    while buf:
                        if buf.startswith(b"\x1b[B"):
                            del buf[:3]
                            selected = 1
                            _draw()
                            if bounce_once and not bounced:
                                bounced = True
                                time.sleep(0.05)
                                selected = 0
                                _draw()
                        elif buf[0] in (13, 10):
                            del buf[:1]
                            if selected != 1:
                                sys.stdout.write(
                                    "\r\nClaude Code didn't start because this folder isn't trusted.\r\n"
                                    "Run claude again and choose Yes, or run it in another folder.\r\n"
                                )
                                sys.stdout.flush()
                                sys.exit(1)
                            return
                        else:
                            del buf[:1]

            sys.stdout.write(
                "Welcome to Claude Code v2.1.358\r\n"
                "Choose the text style that looks best with your terminal\r\n"
                "To change this later, run /theme\r\n"
                "❯ ✔ Auto (match terminal)\r\n"
                "  Dark mode\r\n"
            )
            sys.stdout.flush()
            _read_enter_only()

            sys.stdout.write(
                "\x1b[2J\x1b[H"
                "Security notes:\r\n"
                " 1. Claude can make mistakes.\r\n"
                " 2. Due to prompt injection risks, only use it with code you trust.\r\n"
                "Press Enter to continue\r\n"
            )
            sys.stdout.flush()
            _read_enter_only()

            _run_yes_no_modal("Trust this folder?", "Yes, I trust this folder", bounce_once=True)
            _run_yes_no_modal("Bypass Permissions mode", "Yes, I accept", bounce_once=True)
            sys.stdout.write("\x1b[2J\x1b[H")
            sys.stdout.flush()

        _fire_hook(
            "SessionStart",
            {
                "session_id": sid,
                "transcript_path": str(transcript_path),
                "source": "resume" if resume_sid else "startup",
            },
            cmd_hooks,
            http_hooks,
        )
        sys.stdout.write("❯ ")
        sys.stdout.flush()

        turn_num = 0
        while True:
            prompt = _read_pty_prompt()
            if prompt is None:
                _fire_hook(
                    "SessionEnd",
                    {
                        "session_id": sid,
                        "transcript_path": str(transcript_path),
                    },
                    cmd_hooks,
                    http_hooks,
                )
                return 0

            prompt = prompt.replace("\x1b[200~", "").replace("\x1b[201~", "")
            if not prompt.strip():
                sys.stdout.write("❯ ")
                sys.stdout.flush()
                continue

            if sid == "claude-sid-001" and "TRIGGER_SESSION_LOST" in prompt:
                sys.stdout.write(f"\r\nNo conversation found with session ID: {sid}\r\n")
                sys.stdout.flush()
                return 1

            turn_num += 1
            _fire_hook(
                "UserPromptSubmit",
                {
                    "session_id": sid,
                    "transcript_path": str(transcript_path),
                    "prompt": prompt,
                },
                cmd_hooks,
                http_hooks,
            )
            _fire_hook(
                "PreToolUse",
                {
                    "session_id": sid,
                    "transcript_path": str(transcript_path),
                    "tool_use_id": f"toolu_e2e_{turn_num}",
                    "tool_name": "Bash",
                    "tool_input": {"command": "git status --short"},
                },
                cmd_hooks,
                http_hooks,
            )
            _fire_hook(
                "PostToolUse",
                {
                    "session_id": sid,
                    "transcript_path": str(transcript_path),
                    "tool_use_id": f"toolu_e2e_{turn_num}",
                    "tool_name": "Bash",
                    "tool_input": {"command": "git status --short"},
                    "tool_response": "clean",
                    "duration_ms": 42,
                },
                cmd_hooks,
                http_hooks,
            )

            Path("claude-report.txt").write_text("generated by fake claude\n", encoding="utf-8")

            _append_jsonl(
                transcript_path,
                {
                    "type": "assistant",
                    "session_id": sid,
                    "message": {
                        "role": "assistant",
                        "content": [{"type": "thinking", "thinking": "Checking files"}],
                    },
                },
            )
            if "REPORT_QUOTA_75" in prompt:
                _append_jsonl(
                    transcript_path,
                    {
                        "type": "rate_limit_event",
                        "rate_limit_info": {
                            "status": "allowed",
                            "utilization": 0.25,
                            "rateLimitType": "5h",
                            "resetsAt": "2026-12-25T12:00:00Z",
                        },
                    },
                )
            reply = f"Fake claude reply on {sid}{slot_tag} with file:///claude-report.txt"
            _append_jsonl(
                transcript_path,
                {
                    "type": "assistant",
                    "session_id": sid,
                    "message": {
                        "role": "assistant",
                        "content": [{"type": "text", "text": reply}],
                    },
                },
            )

            stop_hook_active = False
            while True:
                resp = _fire_hook(
                    "Stop",
                    {
                        "session_id": sid,
                        "transcript_path": str(transcript_path),
                        "last_assistant_message": reply,
                        "stop_hook_active": stop_hook_active,
                    },
                    cmd_hooks,
                    http_hooks,
                )
                if isinstance(resp, dict) and resp.get("decision") == "block":
                    reason = str(resp.get("reason") or "")
                    reply = f"{reply} [steered: {reason}]"
                    stop_hook_active = True
                    _append_jsonl(
                        transcript_path,
                        {
                            "type": "assistant",
                            "session_id": sid,
                            "message": {
                                "role": "assistant",
                                "content": [{"type": "text", "text": reply}],
                            },
                        },
                    )
                    continue
                break

            sys.stdout.write(f"\r\n{reply}\r\n❯ ")
            sys.stdout.flush()
    finally:
        if old_termios is not None:
            try:
                termios.tcsetattr(sys.stdin.fileno(), termios.TCSADRAIN, old_termios)
            except termios.error:
                pass


def main() -> int:
    args = sys.argv[1:]

    if args[:2] == ["auth", "status"]:
        return _handle_auth_status()
    if args[:2] == ["auth", "login"]:
        return _handle_auth_login()

    assert "--permission-mode" in args and "bypassPermissions" in args, args
    assert "--dangerously-skip-permissions" in args, args
    if "-p" not in args:
        return _run_interactive_pty(args)

    prompt = sys.stdin.read()
    is_btw = "<btw_request " in prompt

    assert "-p" in args, args
    assert "--input-format" in args and "text" in args, args
    assert "--output-format" in args and "stream-json" in args, args
    assert "--verbose" in args, args

    resume_sid = args[args.index("--resume") + 1] if "--resume" in args else None

    if is_btw:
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
    reply = f"Fake claude reply on {sid}{slot_tag} with file:///claude-report.txt"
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
