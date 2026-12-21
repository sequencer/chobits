"""Unit and integration tests for `workers/chobits-worker-omp` (Oh My Pi `--mode rpc`)."""

from __future__ import annotations

import http.server
import importlib.machinery
import importlib.util
import json
import os
import pathlib
import sys
import tempfile
import threading
import time
import unittest
import unittest.mock
from typing import Any

import chobits_worker as mw


WORKERS_DIR = pathlib.Path(__file__).resolve().parent


def _load_omp_module():
    path = WORKERS_DIR / "chobits-worker-omp"
    loader = importlib.machinery.SourceFileLoader("chobits_worker_omp", str(path))
    spec = importlib.util.spec_from_loader("chobits_worker_omp", loader)
    assert spec is not None
    mod = importlib.util.module_from_spec(spec)
    sys.modules["chobits_worker_omp"] = mod
    loader.exec_module(mod)
    return mod


omp_mod = _load_omp_module()


def _sample_claimed_turn(
    *,
    turn_id: str = "t-omp-1",
    attempt_id: str = "a-omp-1",
    conv_addr: str = "pi@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
    workspace_id: str = "7c9e6679-7425-40de-944b-e07fc1f90ae7",
    session_id: str = "",
    permission: str = "",
    model: str | None = "claude-sonnet-4-5",
    metadata: dict[str, Any] | None = None,
    text: str = "Inspect repo",
) -> dict[str, Any]:
    return {
        "turn_id": turn_id,
        "attempt_id": attempt_id,
        "conversation_address": conv_addr,
        "workspace_id": workspace_id,
        "origin_site": "laptop",
        "origin_message_id": "msg-1",
        "input_snapshot": {
            "request_id": "req-1",
            "origin_site": "laptop",
            "origin_message_id": "msg-1",
            "from": "alice@laptop~11111111-2222-4333-8444-555555555555",
            "target_address": conv_addr,
            "conversation_address": conv_addr,
            "revision": 1,
            "content_hash": "a" * 64,
            "payload": {
                "text": text,
                "model": model,
                "harness": "omp",
                "outcome": None,
                "turn_id": None,
                "request_message_id": None,
                "metadata": metadata or {},
            },
            "attachments": [],
            "correspondence": [],
            "thread_context": [],
            "omitted_thread_context_count": 0,
            "studio_collaboration_note": False,
        },
        "harness_binding": {
            "session_id": session_id,
            "harness": "omp",
            "worker_id": "",
            "permission": permission,
        },
        "agent_token": "",
        "lease_expires_at": "2026-12-17T12:00:00Z",
    }


class _RecordingSiteServer:
    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.checkpoints: list[dict[str, Any]] = []
        self.next_steers: list[dict[str, Any]] = []
        self.cancel_on_seq: int | None = None
        self._server: http.server.ThreadingHTTPServer | None = None
        self._thread: threading.Thread | None = None
        self.base_url = ""

    def start(self) -> "_RecordingSiteServer":
        parent = self

        class _Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, fmt: str, *args: Any) -> None:  # noqa: ARG002
                return

            def do_POST(self) -> None:  # noqa: N802
                length = int(self.headers.get("Content-Length", "0"))
                raw = self.rfile.read(length) if length > 0 else b""
                body = json.loads(raw.decode("utf-8")) if raw else {}
                if self.path.endswith("/checkpoint"):
                    seq = int(body.get("checkpoint_seq", 0))
                    with parent.lock:
                        parent.checkpoints.append(body)
                        steers = list(parent.next_steers)
                        parent.next_steers.clear()
                        cancel_req = (
                            parent.cancel_on_seq is not None and seq >= parent.cancel_on_seq
                        )
                    resp = {
                        "attempt_id": self.path.split("/")[-2],
                        "turn_id": "t-omp-1",
                        "state": body.get("state", "running"),
                        "last_checkpoint_seq": seq,
                        "lease_expires_at": "2026-12-17T12:05:00Z",
                        "cancel_requested": cancel_req,
                        "cancel_reason": "User cancelled" if cancel_req else None,
                        "steers": steers,
                    }
                    payload = json.dumps(resp).encode("utf-8")
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(payload)))
                    self.end_headers()
                    self.wfile.write(payload)
                    return
                self.send_response(404)
                self.end_headers()

        self._server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
        port = self._server.server_address[1]
        self.base_url = f"http://127.0.0.1:{port}"
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)
        self._thread.start()
        return self

    def stop(self) -> None:
        if self._server is not None:
            self._server.shutdown()
            self._server.server_close()


FAKE_OMP_SCRIPT = r"""
import json
import os
import pathlib
import sys
import time

args = sys.argv[1:]
if args == ["--version"]:
    print("fake-omp 1.0.0", flush=True)
    sys.exit(0)

mode = os.environ.get("FAKE_OMP_MODE", "normal")
log_path = os.environ.get("FAKE_OMP_LOG", "")
fork_file = os.environ.get("FAKE_OMP_FORK_FILE", "")
pid = os.getpid()
active_sid = f"omp-sid-{pid}"

def record(ev):
    if not log_path:
        return
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps({"pid": pid, "args": args, **ev}) + "\n")

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    cmd = msg.get("type")
    req_id = msg.get("id")
    record({"cmd": cmd, "msg": msg, "env_proxy_tok": os.environ.get("CHOBITS_AUTH_PROXY_TOKEN")})

    if cmd == "extension_ui_response":
        continue
    if cmd == "get_state":
        send({"id": req_id, "type": "response", "command": "get_state", "success": True, "data": {"sessionId": active_sid}})
    elif cmd == "new_session":
        active_sid = f"omp-sid-new-{pid}"
        send({"id": req_id, "type": "response", "command": "new_session", "success": True, "data": {"sessionId": active_sid}})
    elif cmd == "switch_session":
        target = msg.get("sessionId") or msg.get("sessionPath") or ""
        if mode == "missing_session":
            send({"id": req_id, "type": "response", "command": "switch_session", "success": False, "error": f"Session not found: {target}"})
        else:
            active_sid = target
            send({"id": req_id, "type": "response", "command": "switch_session", "success": True, "data": {"sessionId": active_sid, "sessionFile": f"/tmp/parent-{active_sid}.jsonl"}})
    elif cmd == "fork":
        if fork_file:
            pathlib.Path(fork_file).write_text("{}\n", encoding="utf-8")
        send({"id": req_id, "type": "response", "command": "fork", "success": True, "data": {"sessionId": "omp-fork-1", "sessionFile": fork_file}})
    elif cmd == "btw":
        if mode == "btw_unsupported":
            send({"id": req_id, "type": "response", "command": "btw", "success": False, "error": "Unknown command: btw"})
        else:
            send({"id": req_id, "type": "response", "command": "btw", "success": True, "data": {}})
            send({"type": "btw_delta", "delta": "Native "})
            send({"type": "btw_end", "answer": f"Native BTW on {active_sid}"})
    elif cmd == "prompt":
        if mode == "ui_request":
            send({"type": "extension_ui_request", "id": "ui-1", "method": "confirm", "title": "Proceed?"})
        if mode == "wait_for_steer":
            send({"id": req_id, "type": "response", "command": "prompt", "success": True, "data": {"disposition": "started"}})
            steers = []
            for sline in sys.stdin:
                sline = sline.strip()
                if not sline:
                    continue
                smsg = json.loads(sline)
                record({"cmd": smsg.get("type"), "msg": smsg})
                if smsg.get("type") == "steer":
                    steers.append(smsg.get("message", ""))
                    if len(steers) >= 2:
                        break
            send({"type": "agent_end", "messages": [{"role": "assistant", "content": [{"type": "text", "text": "steered:" + "|".join(steers)}]}]})
        elif mode == "wait_for_cancel":
            send({"id": req_id, "type": "response", "command": "prompt", "success": True, "data": {"disposition": "started"}})
            for sline in sys.stdin:
                sline = sline.strip()
                if not sline:
                    continue
                smsg = json.loads(sline)
                record({"cmd": smsg.get("type"), "msg": smsg})
                if smsg.get("type") == "abort":
                    send({"id": smsg.get("id"), "type": "response", "command": "abort", "success": True, "data": {}})
                    send({"type": "agent_end", "status": "aborted", "messages": []})
                    break
        else:
            send({"id": req_id, "type": "response", "command": "prompt", "success": True, "data": {"disposition": "started"}})
            send({"type": "tool_execution_start", "toolCallId": "tc-1", "toolName": "read", "args": {"path": "README.md"}})
            send({"type": "tool_execution_end", "toolCallId": "tc-1", "toolName": "read", "isError": False, "durationMs": 17})
            send({"type": "message_update", "assistantMessageEvent": {"type": "thinking_delta", "delta": "Checking files"}})
            send({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "OMP "}})
            send({"type": "message_end", "message": {"role": "assistant", "content": [{"type": "text", "text": f"OMP reply on {active_sid}"}]}})
            send({"type": "agent_end", "messages": [{"role": "assistant", "content": [{"type": "text", "text": f"OMP reply on {active_sid}"}]}]})
"""


class TestOmpAdapter(unittest.TestCase):
    def _make_fake_omp(self, tmp_dir: pathlib.Path) -> pathlib.Path:
        script = tmp_dir / "fake-omp"
        script.write_text(f"#!{sys.executable}\n{FAKE_OMP_SCRIPT}", encoding="utf-8")
        os.chmod(script, 0o755)
        return script

    def _read_log(self, log_path: pathlib.Path) -> list[dict[str, Any]]:
        if not log_path.exists():
            return []
        return [
            json.loads(line)
            for line in log_path.read_text(encoding="utf-8").splitlines()
            if line.strip()
        ]

    def test_config_flags_and_preflight(self) -> None:
        self.assertEqual(mw.omp_flags_for_permission("full-access"), ["--mode", "rpc"])
        self.assertEqual(mw.omp_flags_for_permission("workspace-write"), ["--mode", "rpc"])
        self.assertEqual(
            mw.omp_flags_for_permission("read-only"),
            ["--mode", "rpc", "--tools", "read,grep,find,ls"],
        )
        with tempfile.TemporaryDirectory() as tmp:
            fake_bin = self._make_fake_omp(pathlib.Path(tmp))
            with unittest.mock.patch.dict(os.environ, {}, clear=True):
                cfg = mw.load_worker_config("omp")
                self.assertEqual(cfg.harness_name, "omp")
                self.assertEqual(cfg.worker_id, "chobits-omp")
                self.assertEqual(cfg.harness_state_dirs, [os.path.expanduser("~/.omp")])
            adapter = omp_mod.OmpWorkerAdapter(cfg, str(fake_bin), session_dir=f"{tmp}/sess")
            self.assertTrue(adapter.supports_steer)
            adapter.check_launch_preflight()

            missing = omp_mod.OmpWorkerAdapter(cfg, f"{tmp}/missing-omp")
            with self.assertRaises(mw.WorkerPreflightError):
                missing.check_launch_preflight()

    def test_normal_turn_resume_status_ui_request_and_session_lost(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = pathlib.Path(tmp)
            fake_bin = self._make_fake_omp(tmp_path)
            log_path = tmp_path / "omp-events.jsonl"
            server = _RecordingSiteServer().start()
            pool = mw.WarmSessionPool(max_warm_sessions=4, start_reaper=False)
            try:
                cfg = mw.WorkerConfig(
                    harness_name="omp",
                    worker_id="w-omp",
                    server_url=server.base_url,
                    workspaces_dir=f"{tmp}/ws",
                    heartbeat_interval_ms=200,
                )
                client = mw.WorkerClient(server.base_url)
                adapter = omp_mod.OmpWorkerAdapter(cfg, str(fake_bin), session_dir=f"{tmp}/sess")

                # 1. Fresh turn with extension_ui_request auto-cancel and tool status ABI
                with unittest.mock.patch.dict(
                    os.environ,
                    {
                        "FAKE_OMP_LOG": str(log_path),
                        "FAKE_OMP_MODE": "ui_request",
                        "CHOBITS_AUTH_PROXY_TOKEN": "secret-tok",
                    },
                ):
                    mw.execute_claimed_attempt(
                        cfg,
                        client,
                        _sample_claimed_turn(
                            attempt_id="a-omp-1",
                            metadata={"permission": "workspace-write", "reasoning_effort": "high"},
                        ),
                        adapter,
                        warm_pool=pool,
                        tick_interval_secs=0.02,
                    )

                self.assertEqual(server.checkpoints[0]["checkpoint_seq"], 0)
                self.assertEqual(server.checkpoints[0]["state"], "running")
                terminal = server.checkpoints[-1]
                self.assertEqual(terminal["state"], "completed")
                sid = terminal["harness_binding"]["session_id"]
                self.assertTrue(sid.startswith("omp-sid-"))
                self.assertIn(f"OMP reply on {sid}", terminal["final_text"])
                all_status = [
                    ev for cp in server.checkpoints for ev in (cp.get("status_events") or [])
                ]
                self.assertTrue(
                    any(ev.get("label") == "read" and ev.get("status") == "done" and ev.get("durationMs") == 17 for ev in all_status)
                )
                evs = self._read_log(log_path)
                self.assertTrue(any(e["cmd"] == "extension_ui_response" and e["msg"]["cancelled"] is True for e in evs))
                prompt_ev = next(e for e in evs if e["cmd"] == "prompt")
                self.assertIsNone(prompt_ev["env_proxy_tok"])
                self.assertIn("--thinking", prompt_ev["args"])
                self.assertIn("high", prompt_ev["args"])
                self.assertEqual(len(pool.slots), 1)

                # 2. Resume missing session -> commits session_lost at seq=1, not pooled
                server.checkpoints.clear()
                log_path.unlink(missing_ok=True)
                with unittest.mock.patch.dict(
                    os.environ,
                    {"FAKE_OMP_LOG": str(log_path), "FAKE_OMP_MODE": "missing_session"},
                ):
                    mw.execute_claimed_attempt(
                        cfg,
                        client,
                        _sample_claimed_turn(attempt_id="a-omp-lost", session_id="omp-gone"),
                        adapter,
                        warm_pool=pool,
                    )
                self.assertEqual(len(server.checkpoints), 1)
                self.assertEqual(server.checkpoints[0]["state"], "session_lost")
                self.assertEqual(server.checkpoints[0]["lost_session_id"], "omp-gone")
            finally:
                pool.close()
                server.stop()

    def test_steer_and_cancel(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = pathlib.Path(tmp)
            fake_bin = self._make_fake_omp(tmp_path)
            server = _RecordingSiteServer().start()
            try:
                cfg = mw.WorkerConfig(
                    harness_name="omp",
                    worker_id="w-omp",
                    server_url=server.base_url,
                    workspaces_dir=f"{tmp}/ws",
                    heartbeat_interval_ms=80,
                )
                client = mw.WorkerClient(server.base_url)
                adapter = omp_mod.OmpWorkerAdapter(cfg, str(fake_bin), session_dir=f"{tmp}/sess")

                # Steer
                server.next_steers = [
                    {"steer_seq": 1, "id": "s1", "instruction": "first", "requested_by": "a", "created_at": "x"},
                    {"steer_seq": 2, "id": "s2", "instruction": "second", "requested_by": "a", "created_at": "x"},
                ]
                with unittest.mock.patch.dict(os.environ, {"FAKE_OMP_MODE": "wait_for_steer"}):
                    mw.execute_claimed_attempt(
                        cfg,
                        client,
                        _sample_claimed_turn(attempt_id="a-omp-steer"),
                        adapter,
                        tick_interval_secs=0.02,
                    )
                self.assertEqual(server.checkpoints[-1]["state"], "completed")
                self.assertEqual(server.checkpoints[-1]["final_text"], "steered:first|second")
                self.assertEqual(server.checkpoints[-1]["acked_steer_seq"], 2)

                # Cancel mid-turn
                server.checkpoints.clear()
                server.cancel_on_seq = None

                def _trigger_cancel() -> None:
                    time.sleep(0.15)
                    with server.lock:
                        server.cancel_on_seq = 0

                t = threading.Thread(target=_trigger_cancel, daemon=True)
                t.start()
                with unittest.mock.patch.dict(os.environ, {"FAKE_OMP_MODE": "wait_for_cancel"}):
                    mw.execute_claimed_attempt(
                        cfg,
                        client,
                        _sample_claimed_turn(attempt_id="a-omp-cancel"),
                        adapter,
                        tick_interval_secs=0.02,
                    )
                t.join(timeout=2.0)
                self.assertEqual(server.checkpoints[-1]["state"], "cancelled")
            finally:
                server.stop()

    def test_btw_native_fork_fallback_and_no_session_fallback(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = pathlib.Path(tmp)
            fake_bin = self._make_fake_omp(tmp_path)
            log_path = tmp_path / "omp-btw.jsonl"
            fork_path = tmp_path / "temp-fork.jsonl"
            server = _RecordingSiteServer().start()
            pool = mw.WarmSessionPool(max_warm_sessions=4, start_reaper=False)
            try:
                cfg = mw.WorkerConfig(
                    harness_name="omp",
                    worker_id="w-omp",
                    server_url=server.base_url,
                    workspaces_dir=f"{tmp}/ws",
                )
                client = mw.WorkerClient(server.base_url)
                adapter = mw.BtwWorkerWrapper(
                    omp_mod.OmpWorkerAdapter(cfg, str(fake_bin), session_dir=f"{tmp}/sess")
                )

                # 1. Native `btw` command on loaded bound_sid (preserves session, read-only tools, warm pool untouched)
                with unittest.mock.patch.dict(
                    os.environ,
                    {"FAKE_OMP_LOG": str(log_path), "FAKE_OMP_MODE": "normal"},
                ):
                    mw.execute_claimed_attempt(
                        cfg,
                        client,
                        _sample_claimed_turn(
                            attempt_id="a-btw-native",
                            session_id="main-omp-1",
                            permission="full-access",
                            metadata={"studio_wake_mode": "summary_refresh"},
                            text="",
                        ),
                        adapter,
                        warm_pool=pool,
                    )
                terminal = server.checkpoints[-1]
                self.assertEqual(terminal["state"], "completed")
                self.assertEqual(terminal["final_text"], "Native BTW on main-omp-1")
                self.assertEqual(terminal["harness_binding"]["session_id"], "main-omp-1")
                self.assertEqual(terminal["harness_binding"]["permission"], "full-access")
                self.assertEqual(len(pool.slots), 0)
                evs = self._read_log(log_path)
                btw_ev = next(e for e in evs if e["cmd"] == "btw")
                self.assertIn("--tools", btw_ev["args"])
                self.assertIn("read,grep,find,ls", btw_ev["args"])

                # 2. Unsupported `btw` falls back to `fork` + temp file cleanup
                server.checkpoints.clear()
                log_path.unlink(missing_ok=True)
                with unittest.mock.patch.dict(
                    os.environ,
                    {
                        "FAKE_OMP_LOG": str(log_path),
                        "FAKE_OMP_MODE": "btw_unsupported",
                        "FAKE_OMP_FORK_FILE": str(fork_path),
                    },
                ):
                    mw.execute_claimed_attempt(
                        cfg,
                        client,
                        _sample_claimed_turn(
                            attempt_id="a-btw-fork",
                            session_id="main-omp-1",
                            metadata={"btw_quote": "quoted text"},
                            text="/btw explain",
                        ),
                        adapter,
                        warm_pool=pool,
                    )
                self.assertEqual(server.checkpoints[-1]["state"], "completed")
                self.assertEqual(server.checkpoints[-1]["harness_binding"]["session_id"], "main-omp-1")
                self.assertFalse(fork_path.exists())

                # 3. Missing session on /btw falls back to --no-session (never session_lost)
                server.checkpoints.clear()
                log_path.unlink(missing_ok=True)
                with unittest.mock.patch.dict(
                    os.environ,
                    {"FAKE_OMP_LOG": str(log_path), "FAKE_OMP_MODE": "missing_session"},
                ):
                    mw.execute_claimed_attempt(
                        cfg,
                        client,
                        _sample_claimed_turn(
                            attempt_id="a-btw-nosess",
                            session_id="main-omp-gone",
                            metadata={"studio_wake_mode": "next_prompt"},
                            text="",
                        ),
                        adapter,
                        warm_pool=pool,
                    )
                self.assertEqual(server.checkpoints[-1]["state"], "completed")
                self.assertEqual(server.checkpoints[-1]["harness_binding"]["session_id"], "main-omp-gone")
                evs3 = self._read_log(log_path)
                self.assertTrue(any("--no-session" in e["args"] for e in evs3))
            finally:
                pool.close()
                server.stop()


if __name__ == "__main__":
    unittest.main()
