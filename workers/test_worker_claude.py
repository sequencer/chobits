"""Exercise the interactive worker with the real spawner, PTY, socket and checkpoints."""

import http.server
import importlib.machinery
import importlib.util
import json
import os
import shutil
import sys
import tempfile
import threading
import unittest
import uuid
from pathlib import Path
from unittest.mock import Mock, patch

import misaka_worker as mw
from test_misaka_worker import _sample_claimed_turn


loader = importlib.machinery.SourceFileLoader("claude", str(Path(__file__).with_name("misaka-worker-claude")))
claude = importlib.util.module_from_spec(importlib.util.spec_from_loader("claude", loader))
loader.exec_module(claude)


# A stand-in for the CLI and Mod. No Claude installation or credentials in CI.
FAKE_CLI = r'''
import http.client, json, os, socket, sys, time, uuid
from pathlib import Path

if sys.argv[1:] == ["auth", "status", "--json"]:
    print(json.dumps({"loggedIn": True}))
    sys.exit(0)
assert all(os.isatty(fd) for fd in (0, 1, 2))
assert os.tcgetpgrp(0) == os.getpgrp()
assert "MISAKAS_WORKER_TOKEN" not in os.environ
assert "-p" not in sys.argv and "--print" not in sys.argv
assert "prompt-secret" not in str(sys.argv)
assert "--permission-mode" in sys.argv and "dontAsk" in sys.argv
assert "--restricted" in sys.argv and "Read,Glob,Grep" in sys.argv
assert "--model=sonnet" in sys.argv and "--effort=high" in sys.argv
root = Path(os.environ["TEST_ROOT"])
case = os.environ["TEST_CASE"]
path = os.environ["MISAKAS_PTY_SOCKET"]
(root / "socket").write_text(path)
session = sys.argv[sys.argv.index("--resume")+1] if "--resume" in sys.argv else str(uuid.uuid4())
if case == "missing":
    sys.exit("No conversation found with session ID: " + session)
if case == "error":
    sys.exit("private diagnostic")
if case == "wrong-session":
    session = str(uuid.uuid4())
if case == "dialog":
    time.sleep(10)

def post(kind, **kwargs):
    conn = http.client.HTTPConnection("localhost", timeout=2)
    conn.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    conn.sock.connect(path)
    conn.request("POST", "/bridge", json.dumps(dict(kind=kind, session=session, **kwargs)))
    response = conn.getresponse()
    assert response.status in (200, 204)
    return json.loads(response.read() or "null")

def poll(**kwargs):
    while True:
        cmd = post("poll", **kwargs)
        if cmd:
            assert cmd["session"] == session
            return cmd
        time.sleep(.01)

post("hello", interactive=case != "noninteractive")
while True:
    cmd = poll(ready=True, state="idle")
    assert cmd["kind"] == "run" and "prompt-secret" in cmd["prompt"]
    print("screen-secret" * 10000, flush=True)
    tag = dict(ticket=cmd["ticket"], turn=str(uuid.uuid4()))
    if case == "cancel":
        (root / "delivered").touch()
        while not (root / "cancelled").exists():
            time.sleep(.01)
        time.sleep(.1)
    post("start", **tag, sessionUsage={"context": {"tokens": 1000, "window": 200000, "percent": 1}, "costUsd": 0.05})
    if case == "rich":
        post("step_start", **tag, step=0, model="claude-sonnet-4-6", effort="high", messageCount=2)
        post("step_block", **tag, step=0, block=0, blockKind="thinking", status="running", text="Checking repo")
        post("step_block", **tag, step=0, block=0, blockKind="thinking", status="done", text="Checking repo status", durationMs=210)
        post("step_block", **tag, step=0, block=1, blockKind="text", status="done", text="I will inspect the file.", durationMs=90)
        post("tool", **tag, id="tool-bash", name="Bash", status="running", args={"command": "cargo test --lib"})
        post("tool", **tag, id="tool-bash", name="Bash", status="error", args={"command": "cargo test --lib"}, durationMs=420, error="exit code 101\nassertion failed", output="exit code 101\nassertion failed")
        post("tool", **tag, id="tool-read", name="Read", status="done", args={"file_path": "/repo/src/lib.rs", "offset": 42}, durationMs=15, output="fn main() {}")
        post("subagent", **tag, id="sub-1", status="running", subagentType="Explore", description="Scan tests")
        post("subagent", **tag, id="sub-1", status="done", subagentType="Explore", text="Found 3 files")
        post("compact", **tag, status="running", trigger="auto")
        post("compact", **tag, status="done", trigger="auto", skipped=False, durationMs=310)
        post("step_end", **tag, step=0, model="claude-sonnet-4-6", effort="high", stopReason="tool_use", durationMs=800,
             usage={"input_tokens": 500, "cache_creation_input_tokens": 200, "cache_read_input_tokens": 3000, "output_tokens": 120},
             sessionUsage={"context": {"tokens": 4200, "window": 200000, "percent": 2}, "costUsd": 0.08})
    elif case == "refusal":
        post("end", **tag, reason="refusal", answer="", durationMs=150,
             refusal={"category": "policy", "explanation": "Cannot comply with request"})
        continue
    else:
        post("tool", **tag, id="tool-id", name="Read", status="done", args={"file_path": "/tmp/ws/README.md"}, durationMs=12)
    if case == "cancel":
        control = poll(state="busy", **tag)
        assert control["kind"] == "cancel" and control["turn"] == tag["turn"]
        (root / "targeted").touch()
        post("end", **tag, reason="aborted")
    elif case == "steer":
        for seq in (1, 2):
            control = poll(state="busy", **tag)
            assert control["kind"] == "steer" and control["seq"] == seq
            assert control["text"] == "extra-" + str(seq)
            post("ack", **tag, seq=seq)
    if case == "stale":
        tag["turn"] = "unrelated"
    post("end", **tag, reason="answer", answer="structured answer", durationMs=1000,
         usage={"input_tokens": 500, "cache_creation_input_tokens": 200, "cache_read_input_tokens": 3000, "output_tokens": 200} if case == "rich" else None,
         sessionUsage={"context": {"tokens": 4500, "window": 200000, "percent": 2}, "costUsd": 0.11} if case == "rich" else None)
'''


class TestClaudeWorker(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        cli = self.root / "claude"
        cli.write_text(f"#!{sys.executable}\n" + FAKE_CLI)
        cli.chmod(0o700)
        self.adapter = claude.ClaudeWorkerAdapter(str(cli))
        self.cfg = mw.WorkerConfig(
            "claude-code", "worker", "http://127.0.0.1:0", workspaces_dir=tmp.name,
            default_permission="read-only", heartbeat_interval_ms=50,
        )
        self.pool = mw.WarmSessionPool(2)
        self.addCleanup(self.pool.close)
        self.enterContext(patch.object(claude, "START_TIMEOUT", 3))
        self.enterContext(patch.object(claude, "POLL_TIMEOUT", 3))

    def checkpoint(self, attempt_id, req=None, *, raw_body=None):
        payload = json.loads(raw_body) if raw_body else req
        self.sent.append(payload)
        seq = payload["checkpoint_seq"]
        cancel = self.case == "pre-cancel" or (self.root / "delivered").exists()
        if cancel:
            (self.root / "cancelled").touch()
        steers = []
        if self.case == "steer" and seq == 0:
            steers = [dict(steer_seq=i, instruction=f"extra-{i}") for i in (2, 1)]
        return dict(state=payload["state"], last_checkpoint_seq=seq, cancel_requested=cancel, steers=steers)

    def attempt(self, case="normal", session=""):
        self.sent = []
        self.case = case
        claim = _sample_claimed_turn(
            harness="claude-code", session_id=session, permission="read-only",
            text="prompt-secret", metadata={"reasoning_effort": "high"},
        )
        if hasattr(self, "advanced"):
            claim["harness_config"] = {"kind":"claude","advanced":self.advanced}
        claim["input_snapshot"]["payload"]["model"] = "sonnet"
        with patch.dict(os.environ, TEST_ROOT=str(self.root), TEST_CASE=case, MISAKAS_WORKER_TOKEN="secret"):
            mw.execute_claimed_attempt(self.cfg, self, claim, self.adapter, warm_pool=self.pool)
        self.assertEqual(self.sent[0]["checkpoint_seq"], 0)
        self.assertNotIn("screen-secret", str(self.sent))
        self.assertNotIn("prompt-secret", str(self.sent))
        return self.sent[-1]

    def test_preflight_rejects_missing_binary(self):
        adapter = claude.ClaudeWorkerAdapter(str(self.root / "missing"))
        with self.assertRaises(mw.WorkerPreflightError):
            adapter.check_launch_preflight()

    def test_permission_tool_sets(self):
        ctx = Mock()
        ctx.agent_config = {}
        ctx.bound_session_id.return_value = ""
        ctx.model_hint.return_value = ctx.reasoning_effort_hint.return_value = None
        for permission, sandbox, edit, shell in [
            ("read-only", True, False, False),
            ("workspace-write", False, True, False),
            ("workspace-write", True, True, True),
            ("full-access", False, True, True),
        ]:
            with self.subTest(permission=permission, sandbox=sandbox):
                ctx.config.bwrap_bin = "bwrap" if sandbox else None
                ctx.effective_permission = permission
                prefix = ["bwrap", "--chdir", str(self.root), "--"] if sandbox else []
                ctx.build_sandboxed_command.side_effect = lambda cmd: prefix + cmd
                cmd = claude.claude_command(ctx, "claude", self.root)
                tools = cmd[cmd.index("--tools") + 1]
                self.assertEqual(tools, cmd[cmd.index("--allowedTools") + 1])
                self.assertEqual("Edit" in tools, edit)
                self.assertEqual("Bash" in tools, shell)
                if sandbox:
                    self.assertLess(cmd.index("--ro-bind"), cmd.index("--chdir"))

    def test_agent_tools_are_subtractive(self):
        ctx = Mock()
        ctx.config.bwrap_bin = None
        ctx.effective_permission = "full-access"
        ctx.bound_session_id.return_value = ""
        ctx.model_hint.return_value = ctx.reasoning_effort_hint.return_value = None
        ctx.build_sandboxed_command.side_effect = lambda cmd: cmd
        ctx.agent_config = {"kind": "claude", "disableSkills": True, "disabledTools": ["Bash", "Edit"]}
        cmd = claude.claude_command(ctx, "claude", self.root)
        self.assertIn("--disable-slash-commands", cmd)
        for switch in ("--tools", "--allowedTools"):
            self.assertEqual(cmd[cmd.index(switch)+1], "Read,Glob,Grep,Write,NotebookEdit")
        ctx.effective_permission = "read-only"
        ctx.agent_config = {"kind": "claude", "disabledTools": ["Read", "Glob", "Grep"]}
        cmd = claude.claude_command(ctx, "claude", self.root)
        self.assertEqual(cmd[cmd.index("--tools")+1], "")
        self.assertNotIn("--allowedTools", cmd)

    def test_private_prompt_and_scoped_settings(self):
        ctx = Mock()
        ctx.config.bwrap_bin = None
        ctx.effective_permission = "read-only"
        ctx.bound_session_id.return_value = ""
        ctx.model_hint.return_value = ctx.reasoning_effort_hint.return_value = None
        ctx.build_sandboxed_command.side_effect = lambda cmd: cmd
        ctx.agent_config = {"kind":"claude", "advanced":{
            "systemPrompt":"--test-only\n第二行", "appendSystemPrompt":"append here",
            "autocompact":120000,"excludeDynamicSystemPromptSections":True,
            "language":"Chinese","fallbackModel":"opus\nsonnet", "autoMemoryEnabled":False,
            "permissions.deny":"Read(.env)","skillBudgetPercent":5, "hooks":{"x":"bad"},
        }}
        cmd = claude.claude_command(ctx, "claude", self.root)
        self.assertNotIn("--test-only", str(cmd))
        self.assertIn("--system-prompt-snapshot=off", cmd)
        self.assertIn("--autocompact=120000", cmd)
        self.assertEqual((self.root / "systemPrompt.txt").read_text(), "--test-only\n第二行")
        self.assertEqual(json.loads((self.root / "settings.json").read_text()), {
            "language":"Chinese", "autoMemoryEnabled":False, "fallbackModel":["opus","sonnet"],
            "permissions":{"deny":["Read(.env)"]}, "skillListingBudgetFraction":0.05,
        })

    def test_interactive_steers_and_warm_reuse(self):
        self.adapter.check_launch_preflight()
        result = self.attempt("steer")
        self.assertEqual(result["state"], "completed", result)
        self.assertEqual(result["acked_steer_seq"], 2)
        self.assertEqual(result["final_text"], "structured answer")
        events = [e for req in self.sent for e in req.get("status_events", [])]
        self.assertTrue(any(e["label"] == "Read" and e["status"] == "done" for e in events))
        sid = result["harness_binding"]["session_id"]
        self.assertTrue(sid)
        child = next(iter(self.pool.slots.values())).child
        self.assertEqual(self.attempt("steer", sid)["state"], "completed")
        self.assertIs(next(iter(self.pool.slots.values())).child, child)
        self.pool.close()
        self.assertFalse(child.is_alive())
        self.assertFalse(Path((self.root / "socket").read_text()).exists())

    def test_cancel_at_seq_zero_does_not_spawn(self):
        self.assertEqual(self.attempt("pre-cancel")["state"], "cancelled")
        self.assertFalse((self.root / "socket").exists())

    def test_cancel_after_delivery_before_turn_start(self):
        result = self.attempt("cancel")
        self.assertEqual(result["state"], "cancelled", result)
        self.assertTrue((self.root / "targeted").exists())
        self.assertFalse(self.pool.slots)

    def test_reject_unrelated_turn_and_noninteractive_session(self):
        for case in ("stale", "noninteractive"):
            with self.subTest(case=case):
                result = self.attempt(case)
                self.assertEqual(result["state"], "failed")
                self.assertFalse(result["final_text"])
                self.assertFalse(self.pool.slots)

    def test_rich_debug_events_frames_usage_and_refusal(self):
        result = self.attempt("rich")
        self.assertEqual(result["state"], "completed", result)
        events = [e for req in self.sent for e in req.get("status_events", [])]
        by_id = {e["id"]: e for e in events if e.get("id")}
        self.assertEqual(by_id["claude-step-0-think-0"]["kind"], "thought")
        self.assertEqual(by_id["claude-step-0-think-0"]["detail"], "Checking repo status")
        self.assertEqual(by_id["claude-step-0-think-0"]["durationMs"], 210)
        self.assertEqual(by_id["claude-step-0-text-1"]["kind"], "response")
        self.assertEqual(by_id["claude-step-0-text-1"]["detail"], "I will inspect the file.")
        self.assertEqual(by_id["tool-bash"]["status"], "error")
        self.assertIn("cargo test --lib", by_id["tool-bash"]["detail"])
        self.assertIn("exit code 101", by_id["tool-bash"]["detail"])
        self.assertEqual(by_id["tool-bash"]["durationMs"], 420)
        self.assertEqual(by_id["tool-read"]["detail"], "src/lib.rs:L42")
        self.assertEqual(by_id["sub-1"]["label"], "subagent:Explore")
        self.assertEqual(by_id["claude-compact-1"]["label"], "compact")

        frames = [json.loads(line) for req in self.sent for line in req.get("raw_frames", [])]
        frame_types = [f["type"] for f in frames]
        for expected in (
            "claude/turn.start",
            "claude/step.start",
            "claude/thinking",
            "claude/text",
            "claude/tool.start",
            "claude/tool.end",
            "claude/subagent",
            "claude/compact",
            "claude/step.stop",
            "claude/turn.complete",
        ):
            self.assertIn(expected, frame_types, frame_types)

        usage = result.get("usage")
        self.assertIsNotNone(usage)
        self.assertEqual(usage["inputTokens"], 700)
        self.assertEqual(usage["cachedInputTokens"], 3000)
        self.assertEqual(usage["outputTokens"], 200)
        self.assertEqual(usage["contextUsedTokens"], 4500)
        self.assertEqual(usage["contextLimitTokens"], 200000)
        # Cost is turn-scoped delta (0.11 - 0.05 = 0.06), not cumulative session cost.
        self.assertAlmostEqual(usage["costUsd"], 0.06, places=4)

        refusal = self.attempt("refusal")
        self.assertEqual(refusal["state"], "failed")
        self.assertIn("reason=refusal", refusal["summary"])
        self.assertIn("Cannot comply with request", refusal["summary"])

    def test_only_explicit_missing_session_resets_binding(self):
        sid = str(uuid.uuid4())
        for case in ("wrong-session", "error", "dialog", "missing"):
            with self.subTest(case=case), patch.object(claude, "START_TIMEOUT", 0.5 if case == "dialog" else 3):
                result = self.attempt(case, sid)
                self.assertEqual(result["state"], "session_lost" if case == "missing" else "failed", result)
                self.assertNotIn("private diagnostic", str(self.sent))
                self.assertEqual(result["checkpoint_seq"], 1)
                self.assertFalse(self.pool.slots)

    @unittest.skipUnless(os.environ.get("MISAKAS_TEST_CLAUDE_BIN"), "requires an explicit Claude Code binary")
    def test_real_mod_with_loopback_model(self):
        """Exercise the bundled JS in Claude Code using a throwaway profile and fixed SSE reply."""
        binary = os.environ["MISAKAS_TEST_CLAUDE_BIN"]
        requests = []
        systems = []

        test_root = self.root

        class Model(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_POST(self):
                if self.path.split("?")[0] != "/v1/messages":
                    return self.send_error(404)
                payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                requests.append(payload["messages"])
                systems.append(payload.get("system"))
                has_tool_result = any(
                    isinstance(m.get("content"), list)
                    and any(isinstance(b, dict) and b.get("type") == "tool_result" for b in m["content"])
                    for m in payload["messages"]
                )
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()

                def emit(kind, **values):
                    data = json.dumps(dict(type=kind, **values))
                    self.wfile.write(f"event: {kind}\ndata: {data}\n\n".encode())

                emit("message_start", message=dict(
                    id="msg_" + uuid.uuid4().hex, role="assistant", type="message", content=[],
                    model=payload["model"], stop_reason=None, stop_sequence=None,
                    usage=dict(input_tokens=20, output_tokens=1),
                ))
                if not has_tool_result and len(requests) == 1:
                    ws_dir = next(p for p in test_root.glob("conv-*") if p.is_dir())
                    sample_file = ws_dir / "probe.txt"
                    sample_file.write_text("hello-from-probe\n", encoding="utf-8")
                    emit("content_block_start", index=0, content_block=dict(type="thinking", thinking=""))
                    emit("content_block_delta", index=0, delta=dict(type="thinking_delta", thinking="Inspecting probe file"))
                    emit("content_block_stop", index=0)
                    emit("content_block_start", index=1, content_block=dict(
                        type="tool_use", id="toolu_probe_read", name="Read", input={},
                    ))
                    emit("content_block_delta", index=1, delta=dict(
                        type="input_json_delta",
                        partial_json=json.dumps({"file_path": str(sample_file)}),
                    ))
                    emit("content_block_stop", index=1)
                    emit("message_delta", delta=dict(stop_reason="tool_use", stop_sequence=None),
                         usage=dict(output_tokens=12))
                else:
                    emit("content_block_start", index=0, content_block=dict(type="text", text=""))
                    emit("content_block_delta", index=0, delta=dict(type="text_delta", text="loopback reply"))
                    emit("content_block_stop", index=0)
                    emit("message_delta", delta=dict(stop_reason="end_turn", stop_sequence=None),
                         usage=dict(output_tokens=4))
                emit("message_stop")

        server = self.enterContext(http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model))
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.shutdown)
        profile = self.root / "profile"
        profile.mkdir()
        (profile / ".claude.json").write_text(json.dumps({
            "hasCompletedOnboarding": True, "theme": "dark", "lastOnboardingVersion": "2.1.353",
            "projects": {str(self.root): {"hasTrustDialogAccepted": True}},
            "customApiKeyResponses": {"approved": ["test-only"], "rejected": []},
        }))
        env = dict(
            PATH=os.environ["PATH"], HOME=str(self.root), CLAUDE_CONFIG_DIR=str(profile),
            ANTHROPIC_API_KEY="test-only", ANTHROPIC_BASE_URL=f"http://127.0.0.1:{server.server_port}",
            CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1", FORCE_AUTOUPDATE_PLUGINS="0", LANG="C.UTF-8",
        )
        self.enterContext(patch.dict(os.environ, env, clear=True))
        self.enterContext(patch.object(claude, "START_TIMEOUT", 20))
        # Some CLI releases generate editor files inside writable plugin folders.
        mod = shutil.copytree(claude.MOD, self.root / "mod")
        self.enterContext(patch.object(claude, "MOD", mod))
        self.adapter = claude.ClaudeWorkerAdapter(binary)
        self.adapter.check_launch_preflight()
        self.advanced = {"systemPrompt":"Custom initial instructions", "appendSystemPrompt":"Append this note",
                         "language":"Chinese", "autoMemoryEnabled":False,"promptPrefix":"Turn preamble"}
        first = self.attempt()
        self.assertEqual(first["final_text"], "loopback reply", first)
        first_events = [e for req in self.sent for e in req.get("status_events", [])]
        read_evs = [e for e in first_events if e.get("label") == "Read" and e.get("status") == "done"]
        self.assertTrue(read_evs, first_events)
        self.assertIn("probe.txt", read_evs[-1]["detail"])
        self.assertIsNotNone(read_evs[-1].get("durationMs"))
        think_evs = [e for e in first_events if e.get("kind") == "thought"]
        self.assertTrue(any("Inspecting probe file" in e.get("detail", "") for e in think_evs), first_events)
        first_frames = [json.loads(line) for req in self.sent for line in req.get("raw_frames", [])]
        first_types = {f.get("type") for f in first_frames}
        self.assertTrue(
            {"claude/turn.start", "claude/step.start", "claude/step.stop", "claude/tool.start", "claude/tool.end", "claude/turn.complete"}.issubset(first_types),
            first_types,
        )
        self.assertIsNotNone(first.get("usage"), first)
        self.assertGreater(first["usage"]["outputTokens"], 0)
        self.assertIn("Custom initial instructions", str(systems))
        self.assertIn("Append this note", str(systems))
        self.assertIn("Turn preamble", str(requests))
        self.assertNotIn("Custom initial instructions", str(requests))
        sid = first["harness_binding"]["session_id"]
        self.assertTrue(sid)
        next(iter(self.pool.slots.values())).child.close()
        requests.clear()
        systems.clear()
        self.advanced = {"appendSystemPrompt":"Revised instructions"}
        resumed = self.attempt(session=sid)
        self.assertEqual(resumed["final_text"], "loopback reply", resumed)
        self.assertEqual(resumed["harness_binding"]["session_id"], sid)
        self.assertIn("loopback reply", str(requests))
        self.assertIn("Revised instructions", str(systems))
        self.assertNotIn("Custom initial instructions", str(systems))
