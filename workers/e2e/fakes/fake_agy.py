"""Fake Antigravity (`agy`) CLI used by black-box worker E2E tests."""

from __future__ import annotations

import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import termios


def _append_log(entry: dict[str, object]) -> None:
    log_path = os.environ.get("FAKE_CLI_LOG")
    if not log_path:
        return
    with Path(log_path).open("a", encoding="utf-8") as fh:
        fh.write(json.dumps(entry) + "\n")


def _load_bridge_hooks() -> tuple[dict[str, object], Path | None]:
    home = os.environ.get("HOME", "")
    if not home:
        return {}, None
    hooks_dir = Path(home) / ".gemini" / "config" / "plugins" / "chobits-bridge"
    hooks_path = hooks_dir / "hooks.json"
    if not hooks_path.is_file():
        return {}, None
    try:
        data = json.loads(hooks_path.read_text(encoding="utf-8"))
        if isinstance(data, dict):
            return data, hooks_dir
    except Exception:
        pass
    return {}, None


def _matcher_matches(matcher: str, tool_name: str) -> bool:
    if not matcher or matcher == "*":
        return True
    try:
        return bool(re.search(matcher, tool_name))
    except re.error:
        return matcher == tool_name


def _run_hooks(
    hooks_root: dict[str, object],
    hooks_dir: Path | None,
    event_name: str,
    payload: dict[str, object],
) -> list[dict[str, object]]:
    full_payload = dict(payload)
    full_payload["hookEventName"] = event_name
    raw_in = json.dumps(full_payload).encode("utf-8")
    tool_name = ""
    tc = payload.get("toolCall")
    if isinstance(tc, dict):
        tool_name = str(tc.get("name", ""))

    commands: list[tuple[str, int]] = []
    for _hook_name, spec in hooks_root.items():
        if not isinstance(spec, dict) or spec.get("enabled") is False:
            continue
        entries = spec.get(event_name)
        if not isinstance(entries, list):
            continue
        if event_name in ("PreToolUse", "PostToolUse"):
            for grp in entries:
                if not isinstance(grp, dict):
                    continue
                if not _matcher_matches(str(grp.get("matcher", "*")), tool_name):
                    continue
                sub_hooks = grp.get("hooks")
                if not isinstance(sub_hooks, list):
                    continue
                for h in sub_hooks:
                    if isinstance(h, dict) and h.get("command"):
                        commands.append((str(h["command"]), int(h.get("timeout", 10) or 10)))
        else:
            for h in entries:
                if isinstance(h, dict) and h.get("command"):
                    commands.append((str(h["command"]), int(h.get("timeout", 10) or 10)))

    responses: list[dict[str, object]] = []
    for cmd, timeout in commands:
        try:
            proc = subprocess.run(
                cmd,
                shell=True,
                input=raw_in,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                timeout=timeout,
                cwd=str(hooks_dir) if hooks_dir is not None else None,
            )
            out = proc.stdout.decode("utf-8", errors="replace").strip()
            if out:
                parsed = json.loads(out)
                if isinstance(parsed, dict):
                    responses.append(parsed)
        except Exception:
            pass
    return responses


def _append_transcript(path: Path, records: list[dict[str, object]]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a", encoding="utf-8") as fh:
        for rec in records:
            fh.write(json.dumps(rec) + "\n")
        fh.flush()


def _resolve_transcript_path(sid: str) -> Path:
    home = os.environ.get("HOME", "")
    if home:
        candidate = (
            Path(home)
            / ".gemini"
            / "antigravity-cli"
            / "brain"
            / sid
            / ".system_generated"
            / "logs"
            / "transcript_full.jsonl"
        )
        try:
            candidate.parent.mkdir(parents=True, exist_ok=True)
            return candidate
        except OSError:
            pass
    return Path(tempfile.mkdtemp(prefix="fake-agy-")) / "transcript_full.jsonl"


def _read_pty_prompt(fd: int, buf: bytearray) -> str | None:
    paste_start = b"\x1b[200~"
    paste_end = b"\x1b[201~"
    while True:
        # Check for EOF (Ctrl-D) before any paste sequence
        if buf and buf[0] == 4:
            return None

        if paste_start in buf:
            s_idx = buf.index(paste_start)
            e_idx = buf.find(paste_end, s_idx + len(paste_start))
            if e_idx != -1:
                after_end = e_idx + len(paste_end)
                # Wait until Enter (\r or \n) follows the bracketed paste
                nl_pos = -1
                for i in range(after_end, len(buf)):
                    if buf[i] in (10, 13):
                        nl_pos = i
                        break
                if nl_pos != -1:
                    raw = bytes(buf[s_idx + len(paste_start) : e_idx])
                    del buf[: nl_pos + 1]
                    return raw.decode("utf-8", errors="replace")
        else:
            # Handle plain newline-terminated lines if not using bracketed paste
            for i, b in enumerate(buf):
                if b == 4 and i == 0:
                    return None
                if b in (10, 13) and b"\x1b[" not in buf[:i]:
                    raw = bytes(buf[:i])
                    del buf[: i + 1]
                    text = raw.decode("utf-8", errors="replace")
                    if text:
                        return text

        chunk = os.read(fd, 4096)
        if not chunk:
            return None
        buf.extend(chunk)


def _run_pty_mode(args: list[str]) -> int:
    conv = args[args.index("--conversation") + 1] if "--conversation" in args else None
    hooks_root, hooks_dir = _load_bridge_hooks()

    fd = sys.stdin.fileno()
    old_attrs = None
    if os.isatty(fd):
        old_attrs = termios.tcgetattr(fd)
        new_attrs = termios.tcgetattr(fd)
        new_attrs[3] &= ~(termios.ICANON | termios.ECHO)
        new_attrs[6][termios.VMIN] = 1
        new_attrs[6][termios.VTIME] = 0
        termios.tcsetattr(fd, termios.TCSADRAIN, new_attrs)

    try:
        print("> \n? for shortcuts", flush=True)
        buf = bytearray()
        sid = conv or ""
        first_turn = True
        turn_idx = 0
        transcript_path: Path | None = None

        while True:
            prompt = _read_pty_prompt(fd, buf)
            if prompt is None:
                return 0

            _append_log(
                {
                    "args": args,
                    "cwd": os.getcwd(),
                    "prompt_len": len(prompt),
                    "is_btw": False,
                }
            )

            if (conv == "agy-sid-001" or sid == "agy-sid-001") and "TRIGGER_SESSION_LOST" in prompt:
                print("Error: conversation agy-sid-001 not found", flush=True)
                return 1

            if not sid:
                sid = "agy-sid-002" if "TRIGGER_SESSION_LOST" in prompt else "agy-sid-001"
            if transcript_path is None:
                transcript_path = _resolve_transcript_path(sid)

            turn_idx += 1
            Path("report.txt").write_text("generated by fake agy\n", encoding="utf-8")
            common = {
                "conversationId": sid,
                "workspacePaths": [os.getcwd()],
                "transcriptPath": str(transcript_path),
                "cwd": os.getcwd(),
                "lastUserInput": prompt,
            }

            _append_transcript(
                transcript_path,
                [
                    {"type": "USER_INPUT", "content": prompt},
                    {
                        "type": "PLANNER_RESPONSE",
                        "thinking": "Planning tool call",
                        "content": "",
                        "tool_calls": [
                            {
                                "id": f"tool-{turn_idx}-1",
                                "name": "run_command",
                                "args": {"CommandLine": "ls -la"},
                            }
                        ],
                    },
                    {"type": "GENERIC", "content": "report.txt"},
                    {
                        "type": "PLANNER_RESPONSE",
                        "content": f"Fake agy reply on {sid} with chobits-file://report.txt",
                    },
                ],
            )

            if first_turn:
                first_turn = False
                _run_hooks(hooks_root, hooks_dir, "SessionStart", common)

            injected_notes: list[str] = []
            for resp in _run_hooks(hooks_root, hooks_dir, "PreInvocation", {**common, "invocationNum": 0}):
                for step in resp.get("injectSteps", []) or []:
                    if isinstance(step, dict) and step.get("userMessage"):
                        injected_notes.append(str(step["userMessage"]))

            _run_hooks(
                hooks_root,
                hooks_dir,
                "PreToolUse",
                {
                    **common,
                    "stepIdx": 1,
                    "toolCall": {
                        "id": f"tool-{turn_idx}-1",
                        "name": "run_command",
                        "args": {"CommandLine": "ls -la"},
                    },
                },
            )
            # Intentionally omit PostToolUse to match empirical agy 1.5.29 behavior.
            for resp in _run_hooks(hooks_root, hooks_dir, "PostInvocation", {**common, "invocationNum": 0}):
                for step in resp.get("injectSteps", []) or []:
                    if isinstance(step, dict) and step.get("userMessage"):
                        injected_notes.append(str(step["userMessage"]))

            for resp in _run_hooks(hooks_root, hooks_dir, "PreInvocation", {**common, "invocationNum": 1}):
                for step in resp.get("injectSteps", []) or []:
                    if isinstance(step, dict) and step.get("userMessage"):
                        injected_notes.append(str(step["userMessage"]))

            for resp in _run_hooks(hooks_root, hooks_dir, "PostInvocation", {**common, "invocationNum": 1}):
                for step in resp.get("injectSteps", []) or []:
                    if isinstance(step, dict) and step.get("userMessage"):
                        injected_notes.append(str(step["userMessage"]))

            if injected_notes:
                note_text = " | ".join(injected_notes)
                _append_transcript(
                    transcript_path,
                    [
                        {
                            "type": "PLANNER_RESPONSE",
                            "content": f"Fake agy reply on {sid} with chobits-file://report.txt [steer: {note_text}]",
                        }
                    ],
                )

            exec_num = 0
            cont_active = False
            for _ in range(5):
                stop_resps = _run_hooks(
                    hooks_root,
                    hooks_dir,
                    "Stop",
                    {
                        **common,
                        "executionNum": exec_num,
                        "terminationReason": "NO_TOOL_CALL",
                        "error": "",
                        "fullyIdle": True,
                        "continuationActive": cont_active,
                    },
                )
                cont_reason = ""
                for resp in stop_resps:
                    if resp.get("decision") == "continue":
                        cont_reason = str(resp.get("reason", ""))
                        break
                if not cont_reason:
                    break
                exec_num += 1
                cont_active = True
                _append_transcript(
                    transcript_path,
                    [
                        {"type": "USER_INPUT", "content": cont_reason},
                        {
                            "type": "PLANNER_RESPONSE",
                            "content": f"Fake agy reply on {sid} with chobits-file://report.txt [continued: {cont_reason}]",
                        },
                    ],
                )
                _run_hooks(hooks_root, hooks_dir, "PreInvocation", {**common, "invocationNum": exec_num + 1})
                _run_hooks(hooks_root, hooks_dir, "PostInvocation", {**common, "invocationNum": exec_num + 1})

            print("\n> \n? for shortcuts", flush=True)
    finally:
        if old_attrs is not None:
            termios.tcsetattr(fd, termios.TCSADRAIN, old_attrs)


def main() -> int:
    args = sys.argv[1:]

    if args == ["login", "--status"]:
        print("Logged in", flush=True)
        return 0

    if args[:2] == ["conversations", "clean"]:
        _append_log({"clean_args": args})
        return 0

    if "--input-format" not in args:
        return _run_pty_mode(args)

    prompt = sys.stdin.read()
    is_btw = "<btw_request " in prompt
    _append_log(
        {
            "args": args,
            "cwd": os.getcwd(),
            "prompt_len": len(prompt),
            "is_btw": is_btw,
        }
    )

    if is_btw:
        assert "--mode" in args and "plan" in args, args
        assert "--conversation" not in args, args
        assert "--dangerously-skip-permissions" not in args, args
        print(json.dumps({"event": "init", "session_id": "agy-btw-ephem"}), flush=True)
        print(
            json.dumps({"event": "btw_marker", "is_btw": True, "mode": "plan"}),
            flush=True,
        )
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
