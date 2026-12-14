"""Pure stdlib unit tests for `misaka_worker`."""

from __future__ import annotations

import hashlib
import http.server
import json
import os
import pathlib
import queue
import tempfile
import threading
import time
import unittest
import unittest.mock

import misaka_worker as mw


class TestMisakaWorker(unittest.TestCase):
    def test_sensitive_env_scrubber_and_bwrap(self) -> None:
        env = {
            "PATH": "/usr/bin",
            "HOME": "/home/alice",
            "MISAKAS_SPIFFE_SOCKET": "/run/spire/agent/public/api.sock",
            "MISAKAS_BAO_MCP_URL": "http://127.0.0.1:8792/mcp",
            "MISAKAS_WORKER_TOKEN": "secret",
            "BAO_TOKEN": "bao-secret",
            "DATABASE_URL": "sqlite://foo.db",
        }
        scrubbed = mw.scrub_sensitive_env(env)
        self.assertEqual(scrubbed, {"PATH": "/usr/bin", "HOME": "/home/alice"})

        with tempfile.TemporaryDirectory() as tmp:
            wrapped = mw.wrap_bwrap(
                ["codex", "app-server"],
                "/usr/bin/bwrap",
                [tmp, "/nonexistent-path-12345"],
            )
            self.assertEqual(
                wrapped,
                [
                    "/usr/bin/bwrap",
                    "--bind",
                    "/",
                    "/",
                    "--dev",
                    "/dev",
                    "--proc",
                    "/proc",
                    "--tmpfs",
                    tmp,
                    "--die-with-parent",
                    "--",
                    "codex",
                    "app-server",
                ],
            )

    def test_resolve_conversation_workdir_isolates_per_address(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = mw.resolve_conversation_workdir("/fallback", tmp, "work@site-a")
            self.assertTrue(os.path.isdir(path))
            self.assertEqual(os.path.dirname(path), tmp)
            self.assertEqual(os.path.basename(path), "work_at_site-a")
            self.assertEqual(mw.resolve_conversation_workdir("/fallback", None, "work@site-a"), "/fallback")

    def test_portable_handoff_and_prompts(self) -> None:
        turn = {
            "turn_id": "t-2",
            "attempt_id": "a-2",
            "last_harness": "codex",
            "harness_binding": {
                "bound_harness": "codex",
                "bound_worker_id": "w-1",
                "synced_compaction_id": "c-1",
            },
            "latest_compaction": {
                "id": "c-1",
                "through_seq": 2,
                "summary": "Discussed architecture.",
            },
            "canonical_history": [
                {"seq": 1, "turn_id": "t-1", "role": "user", "content": "Hi"},
                {"seq": 2, "turn_id": "t-1", "role": "assistant", "harness": "codex", "content": "Hello"},
                {"seq": 3, "turn_id": "t-2", "role": "user", "content": "Next step"},
            ],
            "input_snapshot": {
                "payload": {"text": "Next step"},
                "correspondence": [
                    {"from": "review-1@site-b", "kind": "result", "payload": {"text": "LGTM"}}
                ],
            },
        }
        ctx = mw.TurnContext("w-1", turn, mw.WorkerClient("http://127.0.0.1:0"), queue.Queue(), "/tmp")
        self.assertFalse(ctx.needs_portable_handoff("codex"))
        self.assertTrue(ctx.needs_portable_handoff("meka"))
        other_worker = mw.TurnContext("w-2", turn, mw.WorkerClient("http://127.0.0.1:0"), queue.Queue(), "/tmp")
        self.assertTrue(other_worker.needs_portable_handoff("codex"))

        prompt = ctx.build_portable_prompt(True)
        self.assertIn("Compacted conversation summary (through seq 2):\nDiscussed architecture.", prompt)
        self.assertIn("New mailbox correspondence since last turn:\n- [result] from review-1@site-b: LGTM", prompt)
        self.assertTrue(prompt.endswith("Next step"))

        compact_prompt = ctx.build_compaction_prompt()
        self.assertIn("Prior compacted summary (through seq 2):\nDiscussed architecture.", compact_prompt)
        self.assertIn("- user: Next step", compact_prompt)

    def test_renew_retries_transient_error_then_stops_on_conflict(self) -> None:
        renew_calls = []

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: object) -> None:  # noqa: A002
                pass

            def do_POST(self) -> None:  # noqa: N802
                length = int(self.headers.get("Content-Length") or "0")
                _ = self.rfile.read(length) if length else b""
                if self.path == "/fed/v1/worker/claim":
                    body = json.dumps(
                        {
                            "turn_id": "t-1",
                            "attempt_id": "a-1",
                            "conversation_address": "work@site-a",
                            "input_snapshot": {"payload": {"text": "run"}},
                            "canonical_history": [],
                            "harness_binding": {},
                        }
                    ).encode()
                    self.send_response(200)
                    self.end_headers()
                    self.wfile.write(body)
                elif self.path == "/fed/v1/worker/attempts/a-1/dispatch":
                    self.send_response(200)
                    self.end_headers()
                    self.wfile.write(b"{}")
                elif self.path == "/fed/v1/worker/attempts/a-1/renew":
                    renew_calls.append(len(renew_calls) + 1)
                    if len(renew_calls) == 1:
                        self.send_response(503)
                        self.end_headers()
                        self.wfile.write(b"temporary outage")
                    elif len(renew_calls) == 2:
                        self.send_response(200)
                        self.end_headers()
                        self.wfile.write(
                            json.dumps(
                                {
                                    "attempt_id": "a-1",
                                    "lease_expires_at": "2026-01-01T00:00:00Z",
                                    "cancel_requested": False,
                                    "steers": [
                                        {
                                            "id": "s-1",
                                            "turn_id": "t-1",
                                            "attempt_id": "a-1",
                                            "instruction": "steer-after-503",
                                            "requested_by": "alice@site-a",
                                            "created_at": "2026-01-01T00:00:00Z",
                                        }
                                    ],
                                }
                            ).encode()
                        )
                    else:
                        self.send_response(409)
                        self.end_headers()
                        self.wfile.write(b"fenced")
                elif self.path == "/fed/v1/worker/attempts/a-1/checkpoint":
                    self.send_response(200)
                    self.end_headers()
                    self.wfile.write(b"{}")
                elif self.path == "/fed/v1/worker/attempts/a-1/finish":
                    self.send_response(200)
                    self.end_headers()
                    self.wfile.write(b'{"outcome": "completed"}')
                else:
                    self.send_response(404)
                    self.end_headers()

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        t = threading.Thread(target=server.serve_forever, daemon=True)
        t.start()
        try:
            port = server.server_address[1]
            cfg = mw.WorkerConfig(
                harness_name="codex",
                worker_id="w-test",
                server_url=f"http://127.0.0.1:{port}",
                token=None,
                conversation_address=None,
                renew_interval_secs=0.05,
                poll_interval_secs=0.05,
                lease_seconds=30,
                working_dir="/tmp",
                workspaces_dir=None,
                bwrap_bin=None,
                sandbox_mask_paths=[],
                mcp_servers=[],
            )

            seen_steers: list[str] = []

            class Adapter:
                harness_name = "codex"
                supports_steer = True

                def execute_turn(self, ctx: mw.TurnContext) -> dict[str, object]:
                    deadline = time.monotonic() + 2.0
                    while time.monotonic() < deadline:
                        try:
                            ctrl = ctx.controls.get(timeout=0.05)
                            if ctrl.kind == "steer":
                                seen_steers.append(ctrl.data["instruction"])
                                break
                        except queue.Empty:
                            pass
                    time.sleep(0.15)  # allow 3rd renew call (409) to terminate renew loop cleanly
                    return {"outcome": "completed", "final_text": "done"}

            res = mw.run_once(cfg, mw.WorkerClient(cfg.server_url), Adapter())
            self.assertEqual(res, {"outcome": "completed"})
            self.assertEqual(seen_steers, ["steer-after-503"])
            self.assertGreaterEqual(len(renew_calls), 3)
        finally:
            server.shutdown()
            server.server_close()

    def test_turn_context_injects_builtin_misakas_mcp_server(self) -> None:
        turn = {"turn_id": "t-9", "attempt_id": "att-999", "input_snapshot": {"payload": {"text": "hi"}}}
        client = mw.WorkerClient("http://127.0.0.1:8787")
        bao = [{"name": "misakas_bao", "url": "http://127.0.0.1:8792/mcp", "tool_timeout_secs": 210}]
        ctx = mw.TurnContext("w-1", turn, client, queue.Queue(), "/tmp", cfg_mcp_servers=bao)
        old = os.environ.pop("MISAKAS_DISABLE_BUILTIN_MCP", None)
        try:
            servers = ctx.mcp_servers()
            self.assertEqual([s["name"] for s in servers], ["misakas_bao", "misakas"])
            self.assertEqual(servers[1]["url"], "http://127.0.0.1:8787/fed/v1/mcp/att-999")

            os.environ["MISAKAS_DISABLE_BUILTIN_MCP"] = "1"
            self.assertEqual(ctx.mcp_servers(), bao)
        finally:
            if old is None:
                os.environ.pop("MISAKAS_DISABLE_BUILTIN_MCP", None)
            else:
                os.environ["MISAKAS_DISABLE_BUILTIN_MCP"] = old

    def test_auto_materialize_rewrite_oversized_and_corruption(self) -> None:
        small_bytes = b"design spec content\n" * 4
        small_sha = hashlib.sha256(small_bytes).hexdigest()
        explicit_bytes = b"binary-header-\x00\x01\x02"
        explicit_sha = hashlib.sha256(explicit_bytes).hexdigest()
        large_bytes = b"Z" * 1024
        large_sha = hashlib.sha256(large_bytes).hexdigest()
        spoofed_sha = "b" * 64
        corrupt_sha = "c" * 64

        blobs = {
            small_sha: small_bytes,
            explicit_sha: explicit_bytes,
            large_sha: large_bytes,
            corrupt_sha: b"tampered-payload",
        }
        downloaded_paths: list[str] = []

        class BlobHandler(http.server.BaseHTTPRequestHandler):
            def log_message(self, fmt: str, *args: object) -> None:
                return

            def do_GET(self) -> None:
                sha = self.path.rsplit("/", 1)[-1]
                payload = blobs.get(sha)
                if payload is None:
                    self.send_response(404)
                    self.end_headers()
                    return
                downloaded_paths.append(sha)
                self.send_response(200)
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), BlobHandler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            client = mw.WorkerClient(f"http://127.0.0.1:{server.server_port}")
            with tempfile.TemporaryDirectory() as tmp_dir:
                turn = {
                    "turn_id": "t-att",
                    "attempt_id": "att-1",
                    "turn_kind": "normal",
                    "input_snapshot": {
                        "payload": {
                            "text": (
                                f"Read misaka-blob://sha256/{small_sha}/../dir/spec%20v1.md.\n"
                                f"Ignore spoofed misaka-blob://sha256/{spoofed_sha}/evil.txt\n"
                                f"Oversized ref: misaka-blob://sha256/{large_sha}/weights.bin"
                            )
                        },
                        "attachments": [
                            {
                                "name": "spec v1.md",
                                "media_type": "text/markdown",
                                "size_bytes": len(small_bytes),
                                "sha256": small_sha,
                            },
                            {
                                "name": "weights.bin",
                                "media_type": "application/octet-stream",
                                "size_bytes": len(large_bytes),
                                "sha256": large_sha,
                            },
                        ],
                        "correspondence": [
                            {
                                "from": "alice@site-a",
                                "kind": "message",
                                "payload": {"text": "Explicit attachment included"},
                                "attachments": [
                                    {
                                        "name": "header.bin",
                                        "media_type": "application/octet-stream",
                                        "size_bytes": len(explicit_bytes),
                                        "sha256": explicit_sha,
                                    }
                                ],
                            }
                        ],
                    },
                }

                mat_map, mat_entries, def_entries = mw.materialize_turn_attachments(
                    client, turn, tmp_dir, max_bytes=256
                )
                expected_small_rel = f".misakas/inbox/{small_sha[:8]}-spec_v1.md"
                expected_exp_rel = f".misakas/inbox/{explicit_sha[:8]}-header.bin"
                self.assertEqual(
                    mat_map,
                    {small_sha: expected_small_rel, explicit_sha: expected_exp_rel},
                )
                self.assertEqual(len(mat_entries), 2)
                self.assertEqual(len(def_entries), 1)
                self.assertEqual(def_entries[0]["sha256"], large_sha)
                # Large blob was never downloaded automatically.
                self.assertEqual(sorted(downloaded_paths), sorted([small_sha, explicit_sha]))

                self.assertEqual(
                    (pathlib.Path(tmp_dir) / expected_small_rel).read_bytes(),
                    small_bytes,
                )
                self.assertEqual(
                    (pathlib.Path(tmp_dir) / expected_exp_rel).read_bytes(),
                    explicit_bytes,
                )

                # Re-running materialization hits local hash cache with zero HTTP downloads.
                downloaded_paths.clear()
                mw.materialize_turn_attachments(client, turn, tmp_dir, max_bytes=256)
                self.assertEqual(downloaded_paths, [])

                ctx = mw.TurnContext(
                    "w-1",
                    turn,
                    client,
                    queue.Queue(),
                    tmp_dir,
                    materialized_blobs=mat_map,
                    materialized_entries=mat_entries,
                    deferred_entries=def_entries,
                )
                prompt = ctx.build_portable_prompt(include_history=False)
                # Inline URI rewritten + sentence period preserved.
                self.assertIn(f"Read {expected_small_rel}.", prompt)
                self.assertNotIn(f"misaka-blob://sha256/{small_sha}", prompt)
                # Spoofed/unlisted URI and oversized URI remain unrewritten.
                self.assertIn(f"misaka-blob://sha256/{spoofed_sha}/evil.txt", prompt)
                self.assertIn(f"misaka-blob://sha256/{large_sha}/weights.bin", prompt)
                # Non-inline explicit attachment listed; inline small attachment omitted from listing.
                self.assertIn("Attachments available in workspace:", prompt)
                self.assertIn(expected_exp_rel, prompt)
                self.assertNotIn(f"- {expected_small_rel} (", prompt)
                # Large attachment fallback note emitted.
                self.assertIn("misaka_fetch_attachment", prompt)
                self.assertIn(large_sha, prompt)

                # Corrupted blob fails SHA-256 verification and leaves no partial file.
                bad_dest = pathlib.Path(tmp_dir) / ".misakas/inbox/bad.bin"
                with self.assertRaises(ValueError):
                    client.download_blob(corrupt_sha, bad_dest)
                self.assertFalse(bad_dest.exists())
        finally:
            server.shutdown()
            server.server_close()

    def test_wake_message_link_attached_for_studio_thread_and_direct_mail(self) -> None:
        client = mw.WorkerClient("http://127.0.0.1:8787")

        # 1. Studio thread wake attaches both web URL and canonical misaka-thread:// URI + MCP hint
        studio_turn = {
            "turn_id": "t-10",
            "attempt_id": "att-10",
            "input_snapshot": {
                "origin_site": "laptop",
                "origin_message_id": "m-10",
                "from": "alice~1111@laptop",
                "payload": {
                    "text": "@reviewer check PR",
                    "metadata": {
                        "studio_thread_id": "th-42",
                        "studio_thread_iid": 42,
                        "studio_thread_title": "Carry bug",
                        "studio_post_seq": 6,
                        "wake_link": "misaka-thread://laptop/th-42#post-6",
                        "invoked_by": "alice~1111@laptop",
                    },
                },
            },
        }
        studio_ctx = mw.TurnContext("w-1", studio_turn, client, queue.Queue(), "/tmp")
        self.assertEqual(
            studio_ctx.wake_message_link(),
            "http://127.0.0.1:8787/threads/th-42#post-6",
        )
        studio_prompt = studio_ctx.build_portable_prompt(include_history=False)
        self.assertIn("[Wake-up Context]", studio_prompt)
        self.assertIn("http://127.0.0.1:8787/threads/th-42#post-6", studio_prompt)
        self.assertIn("misaka-thread://laptop/th-42#post-6", studio_prompt)
        self.assertIn("misaka_thread_context", studio_prompt)
        self.assertTrue(studio_prompt.endswith("@reviewer check PR"))

        # 2. Direct federation mail wake attaches misaka-mail:// link + misaka_mailbox hint
        mail_turn = {
            "turn_id": "t-11",
            "attempt_id": "att-11",
            "input_snapshot": {
                "origin_site": "site-a",
                "origin_message_id": "m-123",
                "from": "alice@site-a",
                "payload": {"text": "Run timing sweep"},
            },
        }
        mail_ctx = mw.TurnContext("w-1", mail_turn, client, queue.Queue(), "/tmp")
        self.assertEqual(mail_ctx.wake_message_link(), "misaka-mail://site-a/m-123")
        mail_prompt = mail_ctx.build_portable_prompt(include_history=False)
        self.assertIn("[Wake-up Context]", mail_prompt)
        self.assertIn("misaka-mail://site-a/m-123", mail_prompt)
        self.assertIn("misaka_mailbox", mail_prompt)
        self.assertTrue(mail_prompt.endswith("Run timing sweep"))

    def test_worker_and_turn_agent_permission_mapping(self) -> None:
        self.assertEqual(mw.normalize_agent_permission("read-only"), "read-only")
        self.assertEqual(mw.normalize_agent_permission("WRITE"), "workspace-write")
        self.assertEqual(mw.normalize_agent_permission("danger-full-access"), "full-access")
        self.assertEqual(mw.codex_sandbox_for_permission(None), "read-only")
        self.assertEqual(mw.codex_sandbox_for_permission("workspace-write"), "workspace-write")
        self.assertEqual(mw.codex_sandbox_for_permission("full-access"), "danger-full-access")
        self.assertEqual(mw.meka_permission_for_permission(None), "read")
        self.assertEqual(mw.meka_permission_for_permission("workspace-write"), "write")
        self.assertEqual(mw.meka_permission_for_permission("full-access"), "full")

        client = mw.WorkerClient("http://127.0.0.1:8787")
        turn_with_perm = {
            "turn_id": "t-perm-1",
            "attempt_id": "att-perm-1",
            "input_snapshot": {
                "payload": {
                    "text": "Apply patch",
                    "metadata": {"permission": "workspace-write"},
                },
            },
        }
        ctx = mw.TurnContext("w-1", turn_with_perm, client, queue.Queue(), "/tmp")
        self.assertEqual(ctx.permission_hint(), "workspace-write")

        with unittest.mock.patch.dict(os.environ, {"MISAKAS_AGENT_PERMISSION": "workspace-write"}):
            cfg = mw.load_worker_config("codex")
            self.assertEqual(cfg.default_permission, "workspace-write")
            self.assertEqual(mw.codex_sandbox_for_permission(cfg.default_permission), "workspace-write")


if __name__ == "__main__":
    unittest.main()
