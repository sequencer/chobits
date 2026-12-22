"""Comprehensive pure-stdlib unit & integration tests for `chobits_worker` v2."""

from __future__ import annotations

import http.server
import json
import os
import pathlib
import signal
import subprocess
import tempfile
import threading
import time
import unittest
import unittest.mock
import uuid

import chobits_worker as mw


def _sample_claimed_turn(
    *,
    turn_id: str = "t-1",
    attempt_id: str = "a-1",
    conv_addr: str = "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
    workspace_id: str = "7c9e6679-7425-40de-944b-e07fc1f90ae7",
    session_id: str = "",
    harness: str = "codex",
    permission: str = "",
    agent_token: str = "",
    metadata: dict | None = None,
    text: str = "Run diagnostics",
) -> dict:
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
                "model": "gpt-5",
                "harness": harness,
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
            "harness": harness,
            "worker_id": "",
            "permission": permission,
        },
        "agent_token": agent_token,
        "lease_expires_at": "2026-12-17T12:00:00Z",
    }


class TestConfigAndWorkspaces(unittest.TestCase):
    def test_config_precedence_and_fail_fast_permission(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            fake_bwrap = pathlib.Path(tmp) / "fake-bwrap"
            fake_bwrap.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            os.chmod(fake_bwrap, 0o755)

            cfg_path = pathlib.Path(tmp) / "chobits.json"
            cfg_path.write_text(
                json.dumps(
                    {
                        "worker": {
                            "server_url": "http://127.0.0.1:9001/",
                            "id": "file-worker",
                            "token": "file-tok",
                            "harness_name": "agy",
                            "state_dir": f"{tmp}/state",
                            "workspaces_dir": f"{tmp}/file-ws",
                            "permission": "workspace-write",
                            "heartbeat_interval_ms": 2500,
                            "poll_interval_ms": 150,
                            "max_concurrency": 6,
                            "max_warm_sessions": 3,
                            "session_idle_ttl_secs": 90,
                        },
                        "sandbox": {
                            "bwrap_bin": str(fake_bwrap),
                            "mask_paths": ["/opt/secret", "/run/spire"],
                            "harness_state_dirs": ["~/.gemini/antigravity-cli"],
                        },
                    }
                ),
                encoding="utf-8",
            )

            # 1. File config overrides defaults
            with unittest.mock.patch.dict(
                os.environ,
                {"CHOBITS_CONFIG_FILE": str(cfg_path)},
                clear=True,
            ):
                cfg = mw.load_worker_config("codex")
                self.assertEqual(cfg.server_url, "http://127.0.0.1:9001")
                self.assertEqual(cfg.worker_id, "file-worker")
                self.assertEqual(cfg.token, "file-tok")
                self.assertEqual(cfg.harness_name, "agy")
                self.assertEqual(cfg.state_dir, f"{tmp}/state")
                self.assertEqual(cfg.workspaces_dir, f"{tmp}/file-ws")
                self.assertEqual(cfg.default_permission, "workspace-write")
                self.assertEqual(cfg.heartbeat_interval_ms, 2500)
                self.assertEqual(cfg.poll_interval_ms, 150)
                self.assertEqual(cfg.max_concurrency, 6)
                self.assertEqual(cfg.max_warm_sessions, 3)
                self.assertEqual(cfg.session_idle_ttl_secs, 90)
                self.assertEqual(cfg.bwrap_bin, str(fake_bwrap))
                self.assertEqual(cfg.sandbox_mask_paths, ["/opt/secret", "/run/spire"])
                self.assertEqual(
                    cfg.harness_state_dirs,
                    [os.path.expanduser("~/.gemini/antigravity-cli")],
                )

            # 2. Env vars override file config
            with unittest.mock.patch.dict(
                os.environ,
                {
                    "CHOBITS_CONFIG_FILE": str(cfg_path),
                    "CHOBITS_SERVER_URL": "http://127.0.0.1:9999/",
                    "CHOBITS_WORKER_ID": "env-worker",
                    "CHOBITS_WORKER_TOKEN": "env-tok",
                    "CHOBITS_HARNESS_NAME": "codex",
                    "CHOBITS_AGENT_PERMISSION": "ro",
                    "CHOBITS_HEARTBEAT_INTERVAL_MS": "1200",
                    "CHOBITS_POLL_INTERVAL_MS": "50",
                    "CHOBITS_WORKER_MAX_CONCURRENCY": "2",
                    "CHOBITS_MAX_WARM_SESSIONS": "1",
                    "CHOBITS_SESSION_IDLE_TTL_SECS": "45",
                    "CHOBITS_SANDBOX_MASK_PATHS": "/a:/b",
                    "CHOBITS_HARNESS_STATE_DIRS": f"{tmp}/codex-state",
                },
                clear=True,
            ):
                cfg = mw.load_worker_config("codex")
                self.assertEqual(cfg.server_url, "http://127.0.0.1:9999")
                self.assertEqual(cfg.worker_id, "env-worker")
                self.assertEqual(cfg.token, "env-tok")
                self.assertEqual(cfg.harness_name, "codex")
                self.assertEqual(cfg.default_permission, "read-only")
                self.assertEqual(cfg.heartbeat_interval_ms, 1200)
                self.assertEqual(cfg.poll_interval_ms, 50)
                self.assertEqual(cfg.max_concurrency, 2)
                self.assertEqual(cfg.max_warm_sessions, 1)
                self.assertEqual(cfg.session_idle_ttl_secs, 45)
                self.assertEqual(cfg.sandbox_mask_paths, ["/a", "/b"])
                self.assertEqual(cfg.harness_state_dirs, [f"{tmp}/codex-state"])

            # 3. Defaults (no config file, no env)
            with unittest.mock.patch.dict(os.environ, {}, clear=True):
                cfg = mw.load_worker_config("omp")
                self.assertEqual(cfg.worker_id, "chobits-omp")
                self.assertEqual(cfg.server_url, "http://127.0.0.1:8787")
                self.assertEqual(cfg.default_permission, "full-access")
                self.assertEqual(cfg.heartbeat_interval_ms, 5000)
                self.assertEqual(cfg.poll_interval_ms, 200)
                self.assertEqual(cfg.max_concurrency, 4)
                self.assertEqual(cfg.max_warm_sessions, 8)
                self.assertEqual(cfg.session_idle_ttl_secs, 180)

            # 4. Fail-fast on invalid CHOBITS_AGENT_PERMISSION
            with unittest.mock.patch.dict(
                os.environ, {"CHOBITS_AGENT_PERMISSION": "root-mode"}, clear=True
            ):
                with self.assertRaises(ValueError):
                    mw.load_worker_config("codex")

            # 5. Fail-fast on invalid worker.permission in config file
            bad_cfg = pathlib.Path(tmp) / "bad.json"
            bad_cfg.write_text(
                json.dumps({"worker": {"permission": "unrestricted"}}),
                encoding="utf-8",
            )
            with unittest.mock.patch.dict(
                os.environ, {"CHOBITS_CONFIG_FILE": str(bad_cfg)}, clear=True
            ):
                with self.assertRaises(ValueError):
                    mw.load_worker_config("codex")

            # 6. Fail-fast on missing or non-executable bwrap_bin and file-as-directory paths
            with unittest.mock.patch.dict(
                os.environ, {"CHOBITS_BWRAP_BIN": f"{tmp}/missing-bwrap"}, clear=True
            ):
                with self.assertRaises(ValueError):
                    mw.load_worker_config("codex")

            nonexec_bwrap = pathlib.Path(tmp) / "nonexec-bwrap"
            nonexec_bwrap.write_text("#!/bin/sh\n", encoding="utf-8")
            os.chmod(nonexec_bwrap, 0o644)
            with unittest.mock.patch.dict(
                os.environ, {"CHOBITS_BWRAP_BIN": str(nonexec_bwrap)}, clear=True
            ):
                with self.assertRaises(ValueError):
                    mw.load_worker_config("codex")

            bad_ws_file = pathlib.Path(tmp) / "not-a-dir"
            bad_ws_file.write_text("file", encoding="utf-8")
            with unittest.mock.patch.dict(
                os.environ, {"CHOBITS_WORKSPACES_DIR": str(bad_ws_file)}, clear=True
            ):
                with self.assertRaises(ValueError):
                    mw.load_worker_config("codex")
            with unittest.mock.patch.dict(
                os.environ, {"CHOBITS_STATE_DIR": str(bad_ws_file)}, clear=True
            ):
                with self.assertRaises(ValueError):
                    mw.load_worker_config("codex")

    def test_workspaces_root_slugify_and_turn_workspace(self) -> None:
        self.assertEqual(mw.slugify_workspace_key("th-42@site"), "th-42_at_site")
        self.assertEqual(mw.slugify_workspace_key("a/b:c d"), "a_b_c_d")
        for bad in ("", ".", ".."):
            with self.assertRaises(ValueError):
                mw.slugify_workspace_key(bad)

        with tempfile.TemporaryDirectory() as tmp:
            real_tmp = os.path.realpath(tmp)
            # Fallback order: workspaces_dir -> state_dir/workspaces -> cwd/.chobits/workspaces
            cfg1 = mw.WorkerConfig(
                harness_name="codex",
                worker_id="w1",
                server_url="http://127.0.0.1:8787",
                workspaces_dir=f"{tmp}/ws-explicit",
                state_dir=f"{tmp}/state",
                working_dir=f"{tmp}/cwd",
            )
            self.assertEqual(
                str(mw.resolve_workspaces_root(cfg1)),
                os.path.join(real_tmp, "ws-explicit"),
            )

            cfg2 = mw.WorkerConfig(
                harness_name="codex",
                worker_id="w1",
                server_url="http://127.0.0.1:8787",
                workspaces_dir=None,
                state_dir=f"{tmp}/state",
                working_dir=f"{tmp}/cwd",
            )
            self.assertEqual(
                str(mw.resolve_workspaces_root(cfg2)),
                os.path.join(real_tmp, "state", "workspaces"),
            )

            cfg3 = mw.WorkerConfig(
                harness_name="codex",
                worker_id="w1",
                server_url="http://127.0.0.1:8787",
                workspaces_dir=None,
                state_dir=None,
                working_dir=f"{tmp}/cwd",
            )
            self.assertEqual(
                str(mw.resolve_workspaces_root(cfg3)),
                os.path.join(real_tmp, "cwd", ".chobits", "workspaces"),
            )

            # Thread workspace takes precedence over direct-mail workspace
            thread_claimed = _sample_claimed_turn(metadata={"studio_thread_id": "th-abc"})
            th_dir = mw.resolve_turn_workspace(cfg1, thread_claimed)
            self.assertEqual(th_dir.name, "th-abc")
            self.assertEqual(th_dir.stat().st_mode & 0o777, 0o700)

            # Direct-mail workspace keys on immutable (site, workspace_id), ignoring name
            dm_claimed = _sample_claimed_turn(
                conv_addr="renamed-bot@site-x~11111111-1111-4111-8111-111111111111",
                workspace_id="22222222-2222-4222-8222-222222222222",
                metadata={},
            )
            dm_dir = mw.resolve_turn_workspace(cfg1, dm_claimed)
            self.assertEqual(
                dm_dir.name,
                "conv-site-x-22222222-2222-4222-8222-222222222222",
            )
            self.assertEqual(dm_dir.stat().st_mode & 0o777, 0o700)

    def test_permission_normalization_and_authoritative_resolution(self) -> None:
        self.assertIsNone(mw.normalize_permission(None))
        self.assertIsNone(mw.normalize_permission("default"))
        self.assertIsNone(mw.normalize_permission("INHERIT"))
        self.assertEqual(mw.normalize_permission("ro"), "read-only")
        self.assertEqual(mw.normalize_permission("WRITE"), "workspace-write")
        self.assertEqual(mw.normalize_permission("danger_full_access"), "full-access")
        with self.assertRaises(ValueError):
            mw.normalize_permission("invalid-perm")

        cfg = mw.WorkerConfig(
            harness_name="codex",
            worker_id="w1",
            server_url="http://127.0.0.1:8787",
            default_permission="read-only",
        )
        claimed_meta_perm = _sample_claimed_turn(metadata={"permission": "workspace-write"})
        self.assertEqual(mw.resolve_effective_permission(cfg, claimed_meta_perm), "workspace-write")

        claimed_sandbox_mode = _sample_claimed_turn(metadata={"sandbox_mode": "full"})
        self.assertEqual(mw.resolve_effective_permission(cfg, claimed_sandbox_mode), "full-access")

        claimed_omitted = _sample_claimed_turn(metadata={})
        self.assertEqual(mw.resolve_effective_permission(cfg, claimed_omitted), "read-only")

        self.assertEqual(
            mw.agy_flags_for_permission("full-access"),
            [
                "--input-format",
                "text",
                "--output-format",
                "stream-json",
                "--disable-slash-commands",
                "--mode",
                "auto",
                "--dangerously-skip-permissions",
            ],
        )
        self.assertEqual(
            mw.agy_flags_for_permission("workspace-write"),
            [
                "--input-format",
                "text",
                "--output-format",
                "stream-json",
                "--disable-slash-commands",
                "--mode",
                "accept-edits",
                "--dangerously-skip-permissions",
            ],
        )
        self.assertEqual(
            mw.agy_flags_for_permission("read-only"),
            [
                "--input-format",
                "text",
                "--output-format",
                "stream-json",
                "--disable-slash-commands",
                "--mode",
                "plan",
            ],
        )


class TestSandboxAndProcessSpawner(unittest.TestCase):
    def test_env_scrubbing_and_bwrap_tiers(self) -> None:
        env = {
            "PATH": "/usr/bin",
            "OPENAI_API_KEY": "sk-keep",
            "CHOBITS_SPIFFE_SOCKET": "/run/spire/agent.sock",
            "SPIRE_AGENT_PATH": "/run/spire",
            "BAO_TOKEN": "s.bao",
            "VAULT_TOKEN": "s.vault",
            "CHOBITS_BAO_ADDR": "http://127.0.0.1:8200",
            "CHOBITS_MCP_TOKEN": "mcp-tok",
            "CHOBITS_TLS_KEY": "pem",
            "CHOBITS_DATABASE_PASS": "pw",
            "CHOBITS_CONFIG_FILE": "/etc/chobits.json",
            "CHOBITS_WORKER_TOKEN": "wk-tok",
            "CHOBITS_AUTH_PROXY_TOKEN": "proxy-tok",
            "DATABASE_URL": "sqlite://db",
        }
        self.assertEqual(
            mw.scrub_child_environment(env),
            {"PATH": "/usr/bin", "OPENAI_API_KEY": "sk-keep"},
        )

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            ws_root = root / "workspaces"
            turn_dir = ws_root / "th-1"
            turn_dir.mkdir(parents=True)
            sibling_dir = ws_root / "th-2"
            sibling_dir.mkdir()
            state_dir = root / "site-state"
            state_dir.mkdir()
            cwd_dir = root / "cwd"
            cwd_chobits = cwd_dir / ".chobits"
            cwd_chobits.mkdir(parents=True)
            secret_file = root / "secret.key"
            secret_file.write_text("secret", encoding="utf-8")
            harness_state = root / "codex-home"
            harness_state.mkdir()
            masked_sub_state = state_dir / "nested-harness"
            masked_sub_state.mkdir()

            # 1. workspace-write tier
            cmd_ww = mw.build_sandboxed_command(
                ["codex", "app-server"],
                "workspace-write",
                turn_dir,
                ws_root,
                state_dir,
                "/usr/bin/bwrap",
                [str(secret_file)],
                [str(harness_state), str(masked_sub_state)],
                process_cwd=cwd_dir,
            )
            self.assertEqual(
                cmd_ww[:6],
                ["/usr/bin/bwrap", "--ro-bind", "/", "/", "--tmpfs", "/tmp"],
            )
            # --unshare-pid precedes --proc /proc
            self.assertLess(cmd_ww.index("--unshare-pid"), cmd_ww.index("--proc"))
            # harness_state mounted writable, masked_sub_state skipped because inside state_dir
            canon_hs = os.path.realpath(str(harness_state))
            self.assertIn(canon_hs, cmd_ww)
            self.assertNotIn(os.path.realpath(str(masked_sub_state)), cmd_ww)
            # secret regular file masked via --ro-bind /dev/null <file>
            canon_sf = os.path.realpath(str(secret_file))
            sf_idx = cmd_ww.index(canon_sf)
            self.assertEqual(cmd_ww[sf_idx - 2 : sf_idx], ["--ro-bind", "/dev/null"])
            # workspaces_root, state_dir, cwd/.chobits masked via --tmpfs
            for masked_dir in (ws_root, state_dir, cwd_chobits):
                canon_md = os.path.realpath(str(masked_dir))
                md_idx = cmd_ww.index(canon_md)
                self.assertEqual(cmd_ww[md_idx - 1], "--tmpfs")
            # Active turn_working_dir mounted LAST (after masks) with --bind
            canon_turn = os.path.realpath(str(turn_dir))
            tail_idx = cmd_ww.index("--chdir")
            self.assertEqual(cmd_ww[tail_idx - 3 : tail_idx], ["--bind", canon_turn, canon_turn])

            # 2. read-only tier mounts turn_working_dir with --ro-bind LAST
            cmd_ro = mw.build_sandboxed_command(
                ["agy"],
                "read-only",
                turn_dir,
                ws_root,
                state_dir,
                "/usr/bin/bwrap",
                [],
                [str(harness_state)],
                process_cwd=cwd_dir,
            )
            tail_ro = cmd_ro.index("--chdir")
            self.assertEqual(cmd_ro[tail_ro - 3 : tail_ro], ["--ro-bind", canon_turn, canon_turn])

            # 3. full-access tier uses --bind / / and skips harness_state_dirs
            cmd_fa = mw.build_sandboxed_command(
                ["codex"],
                "full-access",
                turn_dir,
                ws_root,
                state_dir,
                "/usr/bin/bwrap",
                [],
                [str(harness_state)],
                process_cwd=cwd_dir,
            )
            self.assertEqual(cmd_fa[:4], ["/usr/bin/bwrap", "--bind", "/", "/"])
            self.assertNotIn(canon_hs, cmd_fa)

            # 4. No bwrap_bin returns raw command
            self.assertEqual(
                mw.build_sandboxed_command(
                    ["codex"], "read-only", turn_dir, ws_root, None, None, [], []
                ),
                ["codex"],
            )

            # 5. CHOBITS_PROXY_SOCKET parent directory is masked via --tmpfs
            proxy_dir = root / "proxy-sock-dir"
            proxy_dir.mkdir()
            proxy_sock = proxy_dir / "http.sock"
            with unittest.mock.patch.dict(os.environ, {"CHOBITS_PROXY_SOCKET": str(proxy_sock)}):
                cmd_proxy = mw.build_sandboxed_command(
                    ["codex"],
                    "workspace-write",
                    turn_dir,
                    ws_root,
                    state_dir,
                    "/usr/bin/bwrap",
                    [],
                    [],
                    process_cwd=cwd_dir,
                )
            canon_proxy = os.path.realpath(str(proxy_dir))
            idx_proxy = cmd_proxy.index(canon_proxy)
            self.assertEqual(cmd_proxy[idx_proxy - 1], "--tmpfs")

            # 6. Broad XDG_RUNTIME_DIR is NOT masked, while CHOBITS_RUNTIME_DIR subdir IS masked
            xdg_rt = root / "xdg-runtime"
            rt_sub = xdg_rt / "chobits"
            rt_sub.mkdir(parents=True)
            with unittest.mock.patch.dict(
                os.environ,
                {
                    "XDG_RUNTIME_DIR": str(xdg_rt),
                    "CHOBITS_RUNTIME_DIR": str(rt_sub),
                    "CHOBITS_PROXY_SOCKET": str(xdg_rt / "http.sock"),
                },
            ):
                cmd_rt = mw.build_sandboxed_command(
                    ["codex"],
                    "workspace-write",
                    turn_dir,
                    ws_root,
                    state_dir,
                    "/usr/bin/bwrap",
                    [],
                    [],
                    process_cwd=cwd_dir,
                )
            self.assertNotIn(os.path.realpath(str(xdg_rt)), cmd_rt)
            canon_rt = os.path.realpath(str(rt_sub))
            idx_rt = cmd_rt.index(canon_rt)
            self.assertEqual(cmd_rt[idx_rt - 1], "--tmpfs")

    def test_dedicated_spawner_thread_pgid_and_stream_readers(self) -> None:
        spawner = mw.ProcessSpawner()
        procs: list[subprocess.Popen[bytes]] = []

        def _spawn_from_ephemeral() -> None:
            p = spawner.spawn(
                [
                    "python3",
                    "-c",
                    (
                        "import os, sys, time; "
                        "print(os.getpgid(0), flush=True); "
                        "sys.stdout.buffer.write(b'ok-\\xff-line\\n'); "
                        "sys.stdout.buffer.flush(); "
                        "sys.stderr.buffer.write(b'err-\\xfe-line\\n'); "
                        "sys.stderr.buffer.flush(); "
                        "time.sleep(10)"
                    ),
                ]
            )
            procs.append(p)

        t1 = threading.Thread(target=_spawn_from_ephemeral)
        t1.start()
        t1.join()
        # Ephemeral caller thread exited; child must remain alive because spawned on dedicated OS thread!
        self.assertEqual(len(procs), 1)
        proc = procs[0]
        time.sleep(0.15)
        self.assertIsNone(proc.poll())
        self.assertEqual(os.getpgid(proc.pid), proc.pid)
        self.assertEqual(os.getsid(proc.pid), proc.pid)
        self.assertNotEqual(os.getsid(proc.pid), os.getsid(os.getpid()))

        out_lines: list[str] = []
        err_lines: list[str] = []
        t_out, t_err = mw.stream_process_pipes(
            proc,
            on_stdout_line=out_lines.append,
            on_stderr_line=err_lines.append,
        )
        deadline = time.monotonic() + 2.0
        while time.monotonic() < deadline and (len(out_lines) < 2 or len(err_lines) < 1):
            time.sleep(0.02)

        mw.terminate_process_group(proc, grace_secs=0.3)
        if t_out:
            t_out.join(timeout=1.0)
        if t_err:
            t_err.join(timeout=1.0)

        self.assertIsNotNone(proc.poll())
        self.assertIn(str(proc.pid), out_lines)
        self.assertIn("ok-\ufffd-line", out_lines)
        self.assertIn("err-\ufffd-line", err_lines)

        # Verify 256 KiB valid-UTF-8 truncation preserves valid multi-byte boundary
        emoji_str = "😀" * (70 * 1024)  # 280 KiB > 256 KiB
        truncated = mw.truncate_valid_utf8(emoji_str, mw.MAX_FRAME_LINE_BYTES)
        encoded = truncated.encode("utf-8")
        self.assertLessEqual(len(encoded), mw.MAX_FRAME_LINE_BYTES)
        self.assertEqual(len(encoded) % 4, 0)


class TestPromptConstruction(unittest.TestCase):
    def test_prompt_full_canonical_identities_wake_context_and_attachments(self) -> None:
        sha1 = "1" * 64
        sha2 = "2" * 64
        sha3 = "3" * 64
        spoofed = "f" * 64
        upper_sha = "A" * 64

        claimed = {
            "turn_id": "t-100",
            "attempt_id": "a-100",
            "conversation_address": "reviewer@site-b~aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
            "workspace_id": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
            "origin_site": "site-a",
            "origin_message_id": "msg-origin",
            "agent_token": "tok-agent-readonly",
            "input_snapshot": {
                "origin_site": "site-a",
                "origin_message_id": "msg-origin",
                "from": "alice@site-a~11111111-1111-4111-8111-111111111111",
                "payload": {
                    "text": (
                        f"Check chobits-blob://sha256/{sha1}/trace.log.\n"
                        f"Ignore spoofed chobits-blob://sha256/{spoofed}/bad.txt and "
                        f"chobits-blob://sha256/{upper_sha}/upper.txt"
                    ),
                    "metadata": {
                        "studio_thread_id": "th-42",
                        "studio_thread_iid": 42,
                        "studio_thread_title": "Cache bug",
                        "studio_post_seq": 5,
                        "studio_in_reply_to": 3,
                        "studio_wake_mode": "thread_wake",
                        "wake_link": "chobits-thread://site-a/th-42#post-5",
                        "invoked_by": "alice@site-a~11111111-1111-4111-8111-111111111111",
                        "sponsored_by": "sponsor@site-a~99999999-9999-4999-8999-999999999999",
                    },
                },
                "attachments": [
                    {
                        "name": "trace.log",
                        "media_type": "text/plain",
                        "size_bytes": 123,
                        "sha256": sha1,
                    }
                ],
                "correspondence": [
                    {
                        "from": "helper@site-a~22222222-2222-4222-8222-222222222222",
                        "kind": "result",
                        "payload": {
                            "text": f"See chobits-blob://sha256/{sha2}/res.txt!",
                            "outcome": "completed",
                            "request_message_id": "req-msg-9",
                        },
                        "attachments": [
                            {
                                "name": "res.txt",
                                "media_type": "text/plain",
                                "size_bytes": 45,
                                "sha256": sha2,
                            },
                            {
                                "name": "trace-dup.log",
                                "media_type": "text/plain",
                                "size_bytes": 123,
                                "sha256": sha1,
                            },
                        ],
                    }
                ],
                "thread_context": [
                    {
                        "seq": 3,
                        "author": "bob@site-a~33333333-3333-4333-8333-333333333333",
                        "in_reply_to": 1,
                        "body": f"Initial post chobits-blob://sha256/{sha3}/ctx.bin?",
                        "attachments": [
                            {
                                "name": "ctx.bin",
                                "media_type": "application/octet-stream",
                                "size_bytes": 9,
                                "sha256": sha3,
                            }
                        ],
                    }
                ],
                "omitted_thread_context_count": 4,
                "studio_collaboration_note": True,
            },
        }

        prompt = mw.build_turn_prompt("http://127.0.0.1:8787/", claimed)
        # Full canonical <name>@<site>~<id> preserved everywhere
        self.assertIn("alice@site-a~11111111-1111-4111-8111-111111111111", prompt)
        self.assertIn("helper@site-a~22222222-2222-4222-8222-222222222222", prompt)
        self.assertIn("bob@site-a~33333333-3333-4333-8333-333333333333", prompt)
        self.assertIn("sponsor@site-a~99999999-9999-4999-8999-999999999999", prompt)
        # Correspondence result formatting
        self.assertIn(
            "[result outcome=completed request_message_id=req-msg-9] from helper@site-a~22222222-2222-4222-8222-222222222222",
            prompt,
        )
        # Thread Wake-up Context + Bearer token
        self.assertIn("[Wake-up Context]", prompt)
        self.assertIn("http://127.0.0.1:8787/fed/v1/threads/th-42#post-5", prompt)
        self.assertIn("chobits-thread://site-a/th-42#post-5", prompt)
        self.assertIn("Thread #42 \"Cache bug\"", prompt)
        self.assertIn("in reply to #3", prompt)
        self.assertIn("http://127.0.0.1:8787/fed/v1/discover", prompt)
        self.assertIn("Authorization: Bearer tok-agent-readonly", prompt)
        # Thread context + omitted count
        self.assertIn("4 older unseen post(s) omitted", prompt)
        self.assertIn("[#3 (reply to #1) @bob@site-a~33333333-3333-4333-8333-333333333333]:", prompt)
        # Studio collaboration note
        self.assertIn("[NO_REPLY]", prompt)
        # Blob rewriting preserves trailing punctuation and ignores unattached/uppercase
        self.assertIn(f"Check http://127.0.0.1:8787/fed/v1/blobs/{sha1}.", prompt)
        self.assertIn(f"See http://127.0.0.1:8787/fed/v1/blobs/{sha2}!", prompt)
        self.assertIn(f"Initial post http://127.0.0.1:8787/fed/v1/blobs/{sha3}?", prompt)
        self.assertIn(f"chobits-blob://sha256/{spoofed}/bad.txt", prompt)
        self.assertIn(f"chobits-blob://sha256/{upper_sha}/upper.txt", prompt)
        # Full attachment metadata always listed (deduplicated)
        self.assertIn(
            f"- trace.log (size=123 bytes, type=text/plain, sha256={sha1}, url=http://127.0.0.1:8787/fed/v1/blobs/{sha1})",
            prompt,
        )
        self.assertNotIn("trace-dup.log", prompt)

        # Direct-mail / result_wake with origin_message_id="" and agent_token!=""
        result_wake_turn = _sample_claimed_turn(agent_token="tok-result-wake")
        result_wake_turn["input_snapshot"]["origin_message_id"] = ""
        rw_prompt = mw.build_turn_prompt("http://127.0.0.1:8787", result_wake_turn)
        self.assertIn("[Wake-up Context]", rw_prompt)
        self.assertIn("Authorization: Bearer tok-result-wake", rw_prompt)
        self.assertIn("http://127.0.0.1:8787/fed/v1/discover", rw_prompt)


class TestAttemptCheckpointer(unittest.TestCase):
    def _make_cfg(self, tmp: str) -> mw.WorkerConfig:
        return mw.WorkerConfig(
            harness_name="codex",
            worker_id="w-test",
            server_url="http://127.0.0.1:0",
            workspaces_dir=tmp,
            heartbeat_interval_ms=50,
            poll_interval_ms=20,
        )

    def test_preflight_seq0_flush_sealed_retry_self_heal_and_steers(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            cfg = self._make_cfg(tmp)
            claimed = _sample_claimed_turn(harness="codex")
            recorded: list[tuple[bytes, dict]] = []
            inflight_count = 0
            max_inflight = 0
            lock = threading.Lock()
            now_clock = [0.0]

            class FakeClient(mw.WorkerClient):
                def __init__(self) -> None:
                    super().__init__("http://127.0.0.1:0")
                    self.call_idx = 0

                def checkpoint(self, attempt_id: str, req=None, *, raw_body: bytes | None = None):
                    nonlocal inflight_count, max_inflight
                    with lock:
                        inflight_count += 1
                        max_inflight = max(max_inflight, inflight_count)
                    try:
                        assert raw_body is not None
                        parsed = json.loads(raw_body.decode("utf-8"))
                        recorded.append((raw_body, parsed))
                        self.call_idx += 1
                        seq = parsed["checkpoint_seq"]
                        if seq == 0:
                            return {
                                "attempt_id": attempt_id,
                                "turn_id": "t-1",
                                "state": "running",
                                "last_checkpoint_seq": 0,
                                "lease_expires_at": "2026-12-17T12:00:30Z",
                                "cancel_requested": False,
                                "cancel_reason": None,
                                "steers": [
                                    {"steer_seq": 1, "id": "s1", "instruction": "steer-on-seq0"}
                                ],
                            }
                        if seq == 2 and sum(1 for _, p in recorded if p["checkpoint_seq"] == 2) == 1:
                            raise mw.TransientError("503 outage")
                        return {
                            "attempt_id": attempt_id,
                            "turn_id": "t-1",
                            "state": parsed["state"],
                            "last_checkpoint_seq": seq,
                            "lease_expires_at": "2026-12-17T12:00:30Z",
                            "cancel_requested": False,
                            "cancel_reason": None,
                            "steers": [
                                {"steer_seq": 1, "id": "s1", "instruction": "steer-on-seq0"},
                                {"steer_seq": 2, "id": "s2", "instruction": "second-steer"},
                            ],
                        }
                    finally:
                        with lock:
                            inflight_count -= 1

            class FakeAdapter:
                harness_name = "codex"
                supports_steer = True
                aborted = False

                def execute_turn(self, ctx: mw.TurnContext) -> mw.TurnResult:
                    return mw.TurnResult(state="completed")

                def abort_execution(self) -> None:
                    self.aborted = True

            adapter = FakeAdapter()
            client = FakeClient()
            cp = mw.AttemptCheckpointer(
                config=cfg,
                client=client,
                claimed_turn=claimed,
                adapter=adapter,
                effective_permission="full-access",
                retry_base_delay_secs=0.005,
                retry_max_delay_secs=0.01,
                retry_timeout_secs=1.0,
                time_fn=lambda: now_clock[0],
                sleep_fn=lambda _d: None,
            )

            # Pre-flight bind_session + frames buffered before seq=0
            cp.bind_session("sess-001")
            cp.emit_frames(["preflight-frame"])
            self.assertTrue(cp.enter_running())
            self.assertEqual(recorded[0][1]["checkpoint_seq"], 0)
            self.assertEqual(recorded[1][1]["checkpoint_seq"], 1)
            self.assertEqual(recorded[1][1]["session_id"], "sess-001")
            self.assertEqual(recorded[1][1]["raw_frames"], ["preflight-frame"])
            self.assertEqual(cp.acked_seq, 1)

            # seq=2 fails once with 503; sealed_inflight stays intact and idle heartbeat is paused!
            cp.emit_frames(["frame-2"])
            cp.checkpoint_loop_tick()
            self.assertIsNotNone(cp.sealed_inflight)
            # Queue subsequent frame for seq=3 while seq=2 awaits retry, advance clock past heartbeat
            cp.emit_frames(["frame-3"])
            now_clock[0] += 100.0
            # Next tick retries exact byte-for-byte sealed seq=2 (NOT idle heartbeat, NOT seq=3!)
            cp.checkpoint_loop_tick()
            seq2_bodies = [raw for raw, p in recorded if p["checkpoint_seq"] == 2]
            self.assertEqual(len(seq2_bodies), 2)
            self.assertEqual(seq2_bodies[0], seq2_bodies[1])
            self.assertIsNone(cp.sealed_inflight)
            self.assertEqual(cp.acked_seq, 2)

            # Next tick flushes frame-3 as seq=3
            cp.checkpoint_loop_tick()
            self.assertEqual(recorded[-1][1]["checkpoint_seq"], 3)
            self.assertEqual(recorded[-1][1]["raw_frames"], ["frame-3"])

            # Steer deduplication: steer_seq=1 was only enqueued ONCE despite seq=0 and seq=1 responses;
            # polling does NOT advance acked_steer_seq until adapter explicitly acks dispatch.
            ctx = mw.TurnContext(cfg, claimed, client, cp, tmp, "full-access")
            ev1 = ctx.poll_control()
            ev2 = ctx.poll_control()
            ev3 = ctx.poll_control()
            self.assertEqual(ev1.steer_seq, 1)
            self.assertEqual(ev2.steer_seq, 2)
            self.assertIsNone(ev3)
            self.assertEqual(cp.acked_steer_seq, 0)
            ctx.ack_steer(ev1.steer_seq)
            ctx.ack_steer(ev2.steer_seq)
            self.assertEqual(cp.acked_steer_seq, 2)
            self.assertEqual(max_inflight, 1)

            # Terminal commit
            cp.commit_terminal(
                "completed",
                ctx.make_binding("sess-001"),
                "final answer",
                "ok",
            )
            self.assertEqual(recorded[-1][1]["state"], "completed")
            self.assertEqual(recorded[-1][1]["checkpoint_seq"], 4)

    def test_4mib_running_drain_and_final_text_diagnostic_failure(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            cfg = self._make_cfg(tmp)
            claimed = _sample_claimed_turn()
            sent_payloads: list[dict] = []

            class FakeClient(mw.WorkerClient):
                def __init__(self) -> None:
                    super().__init__("http://127.0.0.1:0")

                def checkpoint(self, attempt_id: str, req=None, *, raw_body: bytes | None = None):
                    assert raw_body is not None
                    self_len = len(raw_body)
                    assert self_len <= mw.MAX_CHECKPOINT_BODY_BYTES
                    parsed = json.loads(raw_body.decode("utf-8"))
                    sent_payloads.append(parsed)
                    return {
                        "attempt_id": attempt_id,
                        "turn_id": "t-1",
                        "state": parsed["state"],
                        "last_checkpoint_seq": parsed["checkpoint_seq"],
                        "lease_expires_at": "2026-12-17T12:00:30Z",
                        "cancel_requested": False,
                        "cancel_reason": None,
                        "steers": [],
                    }

            class FakeAdapter:
                harness_name = "codex"
                supports_steer = False

                def execute_turn(self, ctx):
                    return mw.TurnResult(state="completed")

                def abort_execution(self):
                    pass

            # Case 1: 70 frames + 2 MiB final_text drains frames via RunningCheckpoint without truncation
            cp = mw.AttemptCheckpointer(
                config=cfg,
                client=FakeClient(),
                claimed_turn=claimed,
                adapter=FakeAdapter(),
                effective_permission="full-access",
            )
            self.assertTrue(cp.enter_running())
            cp.bind_session("sess-drain")
            cp.emit_frames([f"line-{i}-" + ("x" * 1024) for i in range(70)])
            cp.commit_terminal(
                "completed",
                mw.HarnessBinding("sess-drain", "codex", "w-test", "full-access"),
                "F" * (2 * 1024 * 1024),
                "done",
            )
            running_frames = sum(
                len(p["raw_frames"]) for p in sent_payloads if p["state"] == "running"
            )
            terminal_p = sent_payloads[-1]
            self.assertEqual(terminal_p["state"], "completed")
            self.assertEqual(running_frames + len(terminal_p["raw_frames"]), 70)

            # Case 2: final_text > 4 MiB fails cleanly with diagnostic summary
            sent_payloads.clear()
            cp2 = mw.AttemptCheckpointer(
                config=cfg,
                client=FakeClient(),
                claimed_turn=claimed,
                adapter=FakeAdapter(),
                effective_permission="full-access",
            )
            self.assertTrue(cp2.enter_running())
            cp2.bind_session("sess-big")
            cp2.emit_frames(["preserve-me"])
            cp2.commit_terminal(
                "completed",
                mw.HarnessBinding("sess-big", "codex", "w-test", "full-access"),
                "B" * (4 * 1024 * 1024 + 100),
                "done",
            )
            self.assertEqual(sent_payloads[-1]["state"], "failed")
            self.assertEqual(sent_payloads[-1]["final_text"], "")
            self.assertIn("chobits-file://<rel_path>", sent_payloads[-1]["summary"])
            # Pending frame was still preserved via intermediate RunningCheckpoint drain!
            self.assertTrue(
                any("preserve-me" in p["raw_frames"] for p in sent_payloads if p["state"] == "running")
            )

    def test_16mib_backpressure_session_lost_and_4xx_abort(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            cfg = self._make_cfg(tmp)
            claimed = _sample_claimed_turn(session_id="sess-old")

            class FakeAdapter:
                harness_name = "agy"
                supports_steer = False

                def __init__(self) -> None:
                    self.abort_calls = 0

                def execute_turn(self, ctx):
                    return mw.TurnResult(state="completed")

                def abort_execution(self) -> None:
                    self.abort_calls += 1

            # 1. session_lost at seq=1 when acked_seq == 0
            posted: list[dict] = []

            class SessionLostClient(mw.WorkerClient):
                def __init__(self) -> None:
                    super().__init__("http://127.0.0.1:0")

                def checkpoint(self, attempt_id: str, req=None, *, raw_body: bytes | None = None):
                    parsed = json.loads(raw_body.decode("utf-8"))
                    posted.append(parsed)
                    return {
                        "attempt_id": attempt_id,
                        "turn_id": "t-1",
                        "state": "session_lost",
                        "last_checkpoint_seq": 1,
                        "lease_expires_at": "2026-12-17T12:00:30Z",
                        "cancel_requested": False,
                        "cancel_reason": None,
                        "steers": [],
                    }

            cp = mw.AttemptCheckpointer(
                config=cfg,
                client=SessionLostClient(),
                claimed_turn=claimed,
                adapter=FakeAdapter(),
                effective_permission="full-access",
            )
            cp.commit_session_lost("sess-old", "missing session")
            self.assertEqual(posted[0]["state"], "session_lost")
            self.assertEqual(posted[0]["checkpoint_seq"], 1)
            self.assertEqual(posted[0]["lost_session_id"], "sess-old")

            # 2. Immediate abort on 400/404/409/413/422, fatal on 401/403
            for err_cls in (mw.LeaseTerminated, mw.ProtocolError):
                adapter = FakeAdapter()

                class ErrClient(mw.WorkerClient):
                    def __init__(self, exc_cls=err_cls) -> None:
                        super().__init__("http://127.0.0.1:0")
                        self.exc_cls = exc_cls

                    def checkpoint(self, attempt_id, req=None, *, raw_body=None):
                        raise self.exc_cls("rejected")

                cp_err = mw.AttemptCheckpointer(
                    config=cfg,
                    client=ErrClient(),
                    claimed_turn=claimed,
                    adapter=adapter,
                    effective_permission="full-access",
                )
                self.assertFalse(cp_err.enter_running())
                self.assertEqual(cp_err.phase, "terminated")
                self.assertEqual(adapter.abort_calls, 1)

            class AuthClient(mw.WorkerClient):
                def __init__(self) -> None:
                    super().__init__("http://127.0.0.1:0")

                def checkpoint(self, attempt_id, req=None, *, raw_body=None):
                    raise mw.AuthFatal("403 forbidden")

            cp_auth = mw.AttemptCheckpointer(
                config=cfg,
                client=AuthClient(),
                claimed_turn=claimed,
                adapter=FakeAdapter(),
                effective_permission="full-access",
            )
            with self.assertRaises(mw.AuthFatal):
                cp_auth.enter_running()

            # 3. 16 MiB backpressure blocks until drained
            class OkClient(mw.WorkerClient):
                def __init__(self) -> None:
                    super().__init__("http://127.0.0.1:0")

                def checkpoint(self, attempt_id, req=None, *, raw_body=None):
                    p = json.loads(raw_body.decode("utf-8"))
                    return {
                        "attempt_id": attempt_id,
                        "turn_id": "t-1",
                        "state": p["state"],
                        "last_checkpoint_seq": p["checkpoint_seq"],
                        "lease_expires_at": "2026-12-17T12:00:30Z",
                        "cancel_requested": False,
                        "cancel_reason": None,
                        "steers": [],
                    }

            cp_bp = mw.AttemptCheckpointer(
                config=cfg,
                client=OkClient(),
                claimed_turn=_sample_claimed_turn(),
                adapter=FakeAdapter(),
                effective_permission="full-access",
            )
            cp_bp.enter_running()
            chunk_256k = "A" * (256 * 1024)
            # Fill exactly 16 MiB (64 * 256 KiB)
            cp_bp.emit_frames([chunk_256k] * 64)
            blocked_done = threading.Event()

            def _emit_extra() -> None:
                cp_bp.emit_frames(["one-more-line"])
                blocked_done.set()

            t_bp = threading.Thread(target=_emit_extra, daemon=True)
            t_bp.start()
            self.assertFalse(blocked_done.wait(timeout=0.1))
            cp_bp.checkpoint_loop_tick()  # drains 64 lines -> frees 16 MiB!
            self.assertTrue(blocked_done.wait(timeout=1.0))

    def test_status_events_coalescing_checkpoint_and_terminal_drain(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            cfg = self._make_cfg(tmp)
            claimed = _sample_claimed_turn(attempt_id="att-status-1", session_id="sess-s1")
            sent_payloads: list[dict[str, Any]] = []

            class StatusClient(mw.WorkerClient):
                def __init__(self) -> None:
                    super().__init__("http://127.0.0.1:0")

                def checkpoint(self, attempt_id, req=None, *, raw_body=None):
                    payload = json.loads(raw_body.decode("utf-8")) if raw_body is not None else dict(req or {})
                    sent_payloads.append(payload)
                    return {
                        "attempt_id": attempt_id,
                        "turn_id": "t1",
                        "state": payload["state"],
                        "last_checkpoint_seq": payload["checkpoint_seq"],
                        "lease_expires_at": "2026-12-17T00:00:00Z",
                        "cancel_requested": False,
                        "cancel_reason": None,
                        "steers": [],
                    }

            class StatusAdapter:
                harness_name = "codex"
                supports_steer = False

                def abort_execution(self) -> None:
                    pass

            cp = mw.AttemptCheckpointer(
                config=cfg,
                client=StatusClient(),
                claimed_turn=claimed,
                adapter=StatusAdapter(),
                effective_permission="full-access",
            )
            self.assertTrue(cp.enter_running())
            self.assertNotIn("status_events", sent_payloads[0])

            # Small bursts wait for the periodic tick. Keep status transitions,
            # even if a tool starts and completes within that one tick.
            cp.emit_frames(["one", "two"])
            cp.emit_status_event(
                mw.make_status_event("step-2", "tool", "running", "run_command", "pending")
            )
            cp.emit_status_event(
                mw.make_status_event("step-2", "tool", "running", "run_command", "git status")
            )
            cp.emit_status_event(
                mw.make_status_event(
                    "step-2", "tool", "done", "run_command", "git status", duration_ms=145
                )
            )
            cp.emit_status_event(
                mw.make_status_event("step-3", "thought", "running", "thinking", "Analyzing diff")
            )
            self.assertFalse(cp._wake_event.is_set())
            cp.checkpoint_loop_tick()
            self.assertEqual(sent_payloads[-1]["checkpoint_seq"], 1)
            self.assertEqual(sent_payloads[-1]["raw_frames"], ["one", "two"])
            events = sent_payloads[-1]["status_events"]
            self.assertEqual(len(events), 3)
            self.assertEqual(events[0]["status"], "running")
            self.assertEqual(events[0]["detail"], "git status")
            self.assertEqual(events[1]["status"], "done")
            self.assertEqual(events[1]["durationMs"], 145)
            self.assertEqual(events[2]["kind"], "thought")
            cp.emit_frames(["frame"] * mw.MAX_CHECKPOINT_BATCH_LINES)
            self.assertTrue(cp._wake_event.is_set())

            # Trailing status event drains cleanly on terminal commit.
            cp.emit_status_event(
                mw.make_status_event("step-4", "response", "done", "responding", "Final answer")
            )
            cp.commit_terminal(
                "completed",
                mw.HarnessBinding("sess-s1", "codex", "w-test", "full-access"),
                "Done",
                "Done",
            )
            self.assertEqual(sent_payloads[-1]["state"], "completed")
            self.assertEqual(len(sent_payloads[-1]["status_events"]), 1)
            self.assertEqual(sent_payloads[-1]["status_events"][0]["kind"], "response")


class TestWarmSessionPool(unittest.TestCase):
    def test_keying_eviction_outcome_and_reaper_timer(self) -> None:
        now = [100.0]
        terminated: list[str] = []
        alive_set: set[str] = set()
        spawned: list[str] = []

        def _spawn(sid, perm, wdir, model, effort):
            name = f"child-{len(spawned) + 1}"
            spawned.append(name)
            alive_set.add(name)
            return name

        pool = mw.WarmSessionPool(
            max_warm_sessions=2,
            session_idle_ttl_secs=0.15,
            is_alive_fn=lambda c: c in alive_set,
            terminate_fn=lambda c: (alive_set.discard(c), terminated.append(c)),
            time_fn=lambda: now[0],
            reaper_interval_secs=0.03,
            start_reaper=True,
        )
        try:
            addr_v1 = "bot1@site-a~11111111-1111-4111-8111-111111111111"
            addr_renamed = "bot1_renamed@site-a~11111111-1111-4111-8111-111111111111"
            addr_other = "bot2@site-a~22222222-2222-4222-8222-222222222222"

            # Acquire & release clean completed turn -> pooled
            c1 = pool.acquire(addr_v1, "s1", "full-access", "/tmp", "m1", "high", _spawn)
            key1 = pool.make_key(addr_v1, "s1", "full-access", "/tmp", "m1", "high")
            pool.release(key1, c1, "completed", False)
            self.assertEqual(len(pool.slots), 1)

            # Rename does NOT change (site, id) -> warm pool HIT!
            c1_hit = pool.acquire(addr_renamed, "s1", "full-access", "/tmp", "m1", "high", _spawn)
            self.assertEqual(c1_hit, c1)
            self.assertEqual(len(spawned), 1)

            # Pool again, then change permission -> evicts incompatible warm child for same (site, id)
            pool.release(key1, c1_hit, "completed", False)
            c2 = pool.acquire(addr_renamed, "s1", "read-only", "/tmp", "m1", "high", _spawn)
            self.assertEqual(c2, "child-2")
            self.assertIn(c1, terminated)

            # Failed/cancelled turns are NOT pooled
            key2 = pool.make_key(addr_renamed, "s1", "read-only", "/tmp", "m1", "high")
            pool.release(key2, c2, "failed", False)
            self.assertIn(c2, terminated)
            self.assertEqual(len(pool.slots), 0)

            # Cancelled flag on completed turn also terminates instead of pooling
            c3 = pool.acquire(addr_renamed, "s1", "read-only", "/tmp", "m1", "high", _spawn)
            pool.release(key2, c3, "completed", True)
            self.assertIn(c3, terminated)

            # LRU eviction when max_warm_sessions == 2
            a3 = "bot3@site-a~33333333-3333-4333-8333-333333333333"
            c4 = pool.acquire(addr_renamed, "s1", "full-access", "/tmp", "m1", "high", _spawn)
            c5 = pool.acquire(addr_other, "s2", "full-access", "/tmp", "m1", "high", _spawn)
            c6 = pool.acquire(a3, "s3", "full-access", "/tmp", "m1", "high", _spawn)
            pool.release(pool.make_key(addr_renamed, "s1", "full-access", "/tmp", "m1", "high"), c4, "completed")
            pool.release(pool.make_key(addr_other, "s2", "full-access", "/tmp", "m1", "high"), c5, "completed")
            pool.release(pool.make_key(a3, "s3", "full-access", "/tmp", "m1", "high"), c6, "completed")
            self.assertIn(c4, terminated)
            self.assertEqual(len(pool.slots), 2)

            # Periodic reaper automatically reaps expired entries when time advances
            now[0] += 1.0
            deadline = time.monotonic() + 1.0
            while len(pool.slots) > 0 and time.monotonic() < deadline:
                time.sleep(0.02)
            self.assertEqual(len(pool.slots), 0)
            self.assertIn(c5, terminated)
            self.assertIn(c6, terminated)
        finally:
            pool.close()


class TestWorkerClaimLoopIntegration(unittest.TestCase):
    def test_claim_loop_fencing_concurrency_backoff_and_clean_shutdown(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            claim_requests: list[dict] = []
            checkpoints: list[dict] = []
            state_lock = threading.Lock()
            same_id = "11111111-1111-4111-8111-111111111111"
            other_id = "22222222-2222-4222-8222-222222222222"

            queued = [
                ("204", None),
                ("409", None),
                ("500", None),
                ("200", _sample_claimed_turn(turn_id="t1", attempt_id="a1", conv_addr=f"bot@site~{same_id}")),
                ("200", _sample_claimed_turn(turn_id="t2", attempt_id="a2", conv_addr=f"bot_renamed@site~{same_id}")),
                ("200", _sample_claimed_turn(turn_id="t3", attempt_id="a3", conv_addr=f"peer@site~{other_id}")),
            ]
            idx = 0

            class Handler(http.server.BaseHTTPRequestHandler):
                def log_message(self, fmt: str, *args: object) -> None:
                    return

                def do_POST(self) -> None:
                    nonlocal idx
                    length = int(self.headers.get("Content-Length") or "0")
                    raw = self.rfile.read(length) if length else b"{}"
                    body = json.loads(raw.decode("utf-8"))
                    if self.path == "/fed/v1/worker/claim":
                        with state_lock:
                            claim_requests.append(body)
                            if idx < len(queued):
                                code, payload = queued[idx]
                                idx += 1
                            else:
                                code, payload = ("204", None)
                        if code == "204":
                            self.send_response(204)
                            self.end_headers()
                        elif code == "409":
                            self.send_response(409)
                            self.end_headers()
                            self.wfile.write(b"conflict")
                        elif code == "500":
                            self.send_response(500)
                            self.end_headers()
                            self.wfile.write(b"err")
                        else:
                            self.send_response(200)
                            self.end_headers()
                            self.wfile.write(json.dumps(payload).encode("utf-8"))
                        return

                    if self.path.startswith("/fed/v1/worker/attempts/") and self.path.endswith("/checkpoint"):
                        attempt_id = self.path.split("/")[-2]
                        with state_lock:
                            checkpoints.append({"attempt_id": attempt_id, **body})
                            if sum(1 for c in checkpoints if c["state"] == "completed") >= 3:
                                all_done.set()
                        self.send_response(200)
                        self.end_headers()
                        self.wfile.write(
                            json.dumps(
                                {
                                    "attempt_id": attempt_id,
                                    "turn_id": "t",
                                    "state": body["state"],
                                    "last_checkpoint_seq": body["checkpoint_seq"],
                                    "lease_expires_at": "2026-12-17T12:00:30Z",
                                    "cancel_requested": False,
                                    "cancel_reason": None,
                                    "steers": [],
                                }
                            ).encode("utf-8")
                        )
                        return

                    self.send_response(404)
                    self.end_headers()

            server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
            srv_thread = threading.Thread(target=server.serve_forever, daemon=True)
            srv_thread.start()
            try:
                cfg = mw.WorkerConfig(
                    harness_name="codex",
                    worker_id="w-int",
                    server_url=f"http://127.0.0.1:{server.server_port}",
                    workspaces_dir=tmp,
                    poll_interval_ms=10,
                    max_concurrency=3,
                )
                client = mw.WorkerClient(cfg.server_url)
                active_same_id = 0
                max_same_id = 0
                active_total = 0
                max_total = 0
                obs_lock = threading.Lock()
                done_attempts = 0
                all_done = threading.Event()
                rand_calls: list[tuple[float, float]] = []

                class IntAdapter:
                    harness_name = "codex"
                    supports_steer = True

                    def execute_turn(self, ctx: mw.TurnContext) -> mw.TurnResult:
                        nonlocal active_same_id, max_same_id, active_total, max_total, done_attempts
                        self.assert_prompt_ok = ctx.build_prompt()
                        assert ctx.enter_running()
                        ctx.bind_session(f"s-{ctx.attempt_id}")
                        with obs_lock:
                            active_total += 1
                            max_total = max(max_total, active_total)
                            if ctx.parsed_address.id == same_id:
                                active_same_id += 1
                                max_same_id = max(max_same_id, active_same_id)
                        time.sleep(0.08)
                        with obs_lock:
                            active_total -= 1
                            if ctx.parsed_address.id == same_id:
                                active_same_id -= 1
                            done_attempts += 1
                        return mw.TurnResult(
                            state="completed",
                            final_text=f"done-{ctx.attempt_id}",
                            harness_binding=ctx.make_binding(f"s-{ctx.attempt_id}"),
                        )

                    def abort_execution(self) -> None:
                        pass

                stop_ev = threading.Event()

                def _fast_rand(lo: float, hi: float) -> float:
                    rand_calls.append((lo, hi))
                    return 0.01

                def _run_loop() -> None:
                    mw.worker_claim_loop(
                        cfg,
                        client,
                        IntAdapter(),
                        wait_ms=100,
                        shutdown_event=stop_ev,
                        install_signal_handlers=False,
                        rand_fn=_fast_rand,
                    )

                loop_t = threading.Thread(target=_run_loop, daemon=True)
                loop_t.start()
                self.assertTrue(all_done.wait(timeout=4.0))
                stop_ev.set()
                loop_t.join(timeout=3.0)

                # All /claim requests carry identical 6 fields and process-lifetime UUIDv4
                instance_ids = {r["worker_instance_id"] for r in claim_requests}
                self.assertEqual(len(instance_ids), 1)
                uuid_obj = uuid.UUID(next(iter(instance_ids)))
                self.assertEqual(uuid_obj.version, 4)
                for r in claim_requests:
                    self.assertEqual(
                        set(r.keys()),
                        {
                            "worker_id",
                            "worker_instance_id",
                            "harness",
                            "supports_steer",
                            "lease_seconds",
                            "wait_ms",
                        },
                    )

                # 409 backoff range 2s-5s and 500 backoff range 1s-3s were used
                self.assertIn((2.0, 5.0), rand_calls)
                self.assertIn((1.0, 3.0), rand_calls)

                # Worker-local (site, id) concurrency fence: t1 and t2 NEVER overlapped!
                self.assertEqual(max_same_id, 1)
                # Different identities ran concurrently!
                self.assertGreaterEqual(max_total, 2)
                self.assertEqual(
                    sum(1 for c in checkpoints if c["state"] == "completed"),
                    3,
                )
            finally:
                server.shutdown()
                server.server_close()

    def test_shutdown_never_fails_unstarted_claimed_and_aborts_running_with_3s_failed(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            checkpoints: list[dict] = []
            cp_lock = threading.Lock()
            claims = [
                _sample_claimed_turn(
                    turn_id="t-unstarted",
                    attempt_id="a-unstarted",
                    conv_addr="u@site~11111111-1111-4111-8111-111111111111",
                ),
                _sample_claimed_turn(
                    turn_id="t-running",
                    attempt_id="a-running",
                    conv_addr="r@site~22222222-2222-4222-8222-222222222222",
                ),
            ]

            class Handler(http.server.BaseHTTPRequestHandler):
                def log_message(self, fmt: str, *args: object) -> None:
                    return

                def do_POST(self) -> None:
                    length = int(self.headers.get("Content-Length") or "0")
                    body = json.loads(self.rfile.read(length).decode("utf-8")) if length else {}
                    if self.path == "/fed/v1/worker/claim":
                        if claims:
                            item = claims.pop(0)
                            self.send_response(200)
                            self.end_headers()
                            self.wfile.write(json.dumps(item).encode("utf-8"))
                        else:
                            self.send_response(204)
                            self.end_headers()
                        return
                    if self.path.endswith("/checkpoint"):
                        attempt_id = self.path.split("/")[-2]
                        with cp_lock:
                            checkpoints.append({"attempt_id": attempt_id, **body})
                        self.send_response(200)
                        self.end_headers()
                        self.wfile.write(
                            json.dumps(
                                {
                                    "attempt_id": attempt_id,
                                    "turn_id": "t",
                                    "state": body["state"],
                                    "last_checkpoint_seq": body["checkpoint_seq"],
                                    "lease_expires_at": "2026-12-17T12:00:30Z",
                                    "cancel_requested": False,
                                    "cancel_reason": None,
                                    "steers": [],
                                }
                            ).encode("utf-8")
                        )

            server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
            srv_thread = threading.Thread(target=server.serve_forever, daemon=True)
            srv_thread.start()
            try:
                cfg = mw.WorkerConfig(
                    harness_name="agy",
                    worker_id="w-shut",
                    server_url=f"http://127.0.0.1:{server.server_port}",
                    workspaces_dir=tmp,
                    poll_interval_ms=20,
                    max_concurrency=4,
                )
                client = mw.WorkerClient(cfg.server_url)
                both_ready = threading.Event()
                ready_count = 0
                ready_lock = threading.Lock()
                aborted_attempts: list[str] = []

                warm_alive = {"warm-1"}
                warm_terminated: list[str] = []
                warm_pool = mw.WarmSessionPool(
                    max_warm_sessions=4,
                    session_idle_ttl_secs=60,
                    is_alive_fn=lambda c: c in warm_alive,
                    terminate_fn=lambda c: (warm_alive.discard(c), warm_terminated.append(c)),
                )
                warm_pool.release(
                    warm_pool.make_key("z@site~33333333-3333-4333-8333-333333333333", "sz", "full-access", tmp),
                    "warm-1",
                    "completed",
                )

                class ShutAdapter:
                    harness_name = "agy"
                    supports_steer = False

                    def execute_turn(self, ctx: mw.TurnContext) -> mw.TurnResult:
                        nonlocal ready_count
                        ev = threading.Event()
                        ctx.set_abort_handler(lambda: (aborted_attempts.append(ctx.attempt_id), ev.set()))
                        if ctx.attempt_id == "a-running":
                            assert ctx.enter_running()
                        with ready_lock:
                            ready_count += 1
                            if ready_count == 2:
                                both_ready.set()
                        ev.wait(timeout=3.0)
                        return mw.TurnResult(state="failed", summary="aborted")

                    def abort_execution(self) -> None:
                        pass

                stop_ev = threading.Event()
                loop_t = threading.Thread(
                    target=mw.worker_claim_loop,
                    args=(cfg, client, ShutAdapter()),
                    kwargs={
                        "wait_ms": 100,
                        "shutdown_event": stop_ev,
                        "install_signal_handlers": False,
                        "warm_pool": warm_pool,
                    },
                    daemon=True,
                )
                loop_t.start()
                self.assertTrue(both_ready.wait(timeout=3.0))
                stop_ev.set()
                loop_t.join(timeout=4.0)

                # Both unstarted pre-flight and running child aborted, and warm pool terminated
                self.assertIn("a-unstarted", aborted_attempts)
                self.assertIn("a-running", aborted_attempts)
                self.assertEqual(warm_terminated, ["warm-1"])

                # Unstarted 'claimed' attempt NEVER committed "failed"
                unstarted_cps = [c for c in checkpoints if c["attempt_id"] == "a-unstarted"]
                self.assertEqual(unstarted_cps, [])

                # Running attempt committed "failed" with summary="Worker shutting down"
                running_cps = [c for c in checkpoints if c["attempt_id"] == "a-running"]
                self.assertTrue(any(c["state"] == "failed" and c["summary"] == "Worker shutting down" for c in running_cps))
            finally:
                server.shutdown()
                server.server_close()

    def test_claim_401_403_aborts_fatally(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            class AuthErrHandler(http.server.BaseHTTPRequestHandler):
                def log_message(self, fmt: str, *args: object) -> None:
                    return

                def do_POST(self) -> None:
                    self.send_response(401)
                    self.end_headers()
                    self.wfile.write(b"unauthorized")

            server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), AuthErrHandler)
            srv_thread = threading.Thread(target=server.serve_forever, daemon=True)
            srv_thread.start()
            try:
                cfg = mw.WorkerConfig(
                    harness_name="codex",
                    worker_id="w-auth",
                    server_url=f"http://127.0.0.1:{server.server_port}",
                    workspaces_dir=tmp,
                )

                class DummyAdapter:
                    harness_name = "codex"
                    supports_steer = False

                    def execute_turn(self, ctx):
                        return mw.TurnResult(state="completed")

                    def abort_execution(self):
                        pass

                with self.assertRaises(mw.AuthFatal):
                    mw.worker_claim_loop(
                        cfg,
                        mw.WorkerClient(cfg.server_url),
                        DummyAdapter(),
                        wait_ms=100,
                        install_signal_handlers=False,
                        exit_on_fatal=False,
                    )
            finally:
                server.shutdown()
                server.server_close()

    def test_oneshot_stdin_eof_seq0_cancel_and_sigkill_fallback(self) -> None:
        # 1. One-shot CLI prompt delivered via stdin + EOF strictly after enter_running()
        spawner = mw.ProcessSpawner()
        proc = spawner.spawn(
            [
                "python3",
                "-c",
                "import sys; data = sys.stdin.read(); print('RECV:' + data, flush=True)",
            ]
        )
        out_lines: list[str] = []
        t_out, _ = mw.stream_process_pipes(proc, on_stdout_line=out_lines.append)
        mw.deliver_prompt_stdin(proc, "hello-oneshot")
        proc.wait(timeout=3.0)
        if t_out:
            t_out.join(timeout=1.0)
        self.assertEqual(proc.returncode, 0)
        self.assertEqual(out_lines, ["RECV:hello-oneshot"])

        # 2. Child ignoring SIGTERM is terminated by SIGKILL fallback via -pgid
        trap_proc = spawner.spawn(
            [
                "python3",
                "-c",
                "import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); print('ready', flush=True); time.sleep(30)",
            ]
        )
        line = trap_proc.stdout.readline()
        self.assertEqual(line.strip(), b"ready")
        mw.terminate_process_group(trap_proc, grace_secs=0.1)
        for s in (trap_proc.stdin, trap_proc.stdout, trap_proc.stderr):
            if s is not None:
                s.close()
        for s in (proc.stdout, proc.stderr):
            if s is not None:
                s.close()
        self.assertIsNotNone(trap_proc.poll())

        # 3. seq=0 cancel_requested prevents prompt delivery and commits cancelled
        with tempfile.TemporaryDirectory() as tmp:
            cfg = mw.WorkerConfig(
                harness_name="agy",
                worker_id="w-cancel0",
                server_url="http://127.0.0.1:0",
                workspaces_dir=tmp,
            )
            claimed = _sample_claimed_turn(harness="agy", session_id="s-existing")
            sent: list[dict] = []

            class CancelOnSeq0Client(mw.WorkerClient):
                def __init__(self) -> None:
                    super().__init__("http://127.0.0.1:0")

                def checkpoint(self, attempt_id, req=None, *, raw_body=None):
                    p = json.loads(raw_body.decode("utf-8"))
                    sent.append(p)
                    return {
                        "attempt_id": attempt_id,
                        "turn_id": "t-1",
                        "state": "cancelled" if p["state"] == "cancelled" else "running",
                        "last_checkpoint_seq": p["checkpoint_seq"],
                        "lease_expires_at": "2026-12-17T12:00:30Z",
                        "cancel_requested": True,
                        "cancel_reason": "Cancelled at seq0",
                        "steers": [],
                    }

            class DummyAdapter:
                harness_name = "agy"
                supports_steer = False

                def execute_turn(self, ctx):
                    return mw.TurnResult(state="completed")

                def abort_execution(self):
                    pass

            cp = mw.AttemptCheckpointer(
                config=cfg,
                client=CancelOnSeq0Client(),
                claimed_turn=claimed,
                adapter=DummyAdapter(),
                effective_permission="full-access",
            )
            self.assertFalse(cp.enter_running())
            self.assertEqual(cp.phase, "terminated")
            self.assertEqual([s["state"] for s in sent], ["running", "cancelled"])
            self.assertEqual(sent[1]["summary"], "Cancelled at seq0")

            # 4. Pre-running failed commit drops >4 MiB pending_frames cleanly
            sent.clear()

            class OkClient(mw.WorkerClient):
                def __init__(self) -> None:
                    super().__init__("http://127.0.0.1:0")

                def checkpoint(self, attempt_id, req=None, *, raw_body=None):
                    assert len(raw_body) <= mw.MAX_CHECKPOINT_BODY_BYTES
                    p = json.loads(raw_body.decode("utf-8"))
                    sent.append(p)
                    return {
                        "attempt_id": attempt_id,
                        "turn_id": "t-1",
                        "state": p["state"],
                        "last_checkpoint_seq": p["checkpoint_seq"],
                        "lease_expires_at": "2026-12-17T12:00:30Z",
                        "cancel_requested": False,
                        "cancel_reason": None,
                        "steers": [],
                    }

            cp_pre = mw.AttemptCheckpointer(
                config=cfg,
                client=OkClient(),
                claimed_turn=claimed,
                adapter=DummyAdapter(),
                effective_permission="full-access",
            )
            cp_pre.emit_frames(["X" * (256 * 1024)] * 20)  # 5 MiB > 4 MiB while still in 'claimed'
            cp_pre.commit_terminal(
                "failed",
                mw.HarnessBinding("s-existing", "agy", "w-cancel0", "full-access"),
                "",
                "pre-flight spawn failed",
            )
            self.assertEqual(len(sent), 1)
            self.assertEqual(sent[0]["state"], "failed")
            self.assertEqual(sent[0]["raw_frames"], [])

    def test_per_attempt_abort_does_not_fallback_to_global_abort_and_shutdown_race_skips_enter_running(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            cfg = mw.WorkerConfig(
                harness_name="codex",
                worker_id="w-iso",
                server_url="http://127.0.0.1:0",
                workspaces_dir=tmp,
            )
            claimed = _sample_claimed_turn(attempt_id="att-iso", session_id="s-iso")

            class PerAttemptAdapter:
                harness_name = "codex"
                supports_steer = False
                supports_per_attempt_abort = True
                global_abort_calls = 0

                def execute_turn(self, ctx: mw.TurnContext) -> mw.TurnResult:
                    raise AssertionError("execute_turn should not run when stop_ev is set")

                def abort_execution(self) -> None:
                    self.global_abort_calls += 1

            class LeaseTermClient(mw.WorkerClient):
                def __init__(self) -> None:
                    super().__init__("http://127.0.0.1:0")

                def checkpoint(self, attempt_id, req=None, *, raw_body=None):
                    raise mw.LeaseTerminated("409 conflict")

            adapter = PerAttemptAdapter()
            cp = mw.AttemptCheckpointer(
                config=cfg,
                client=LeaseTermClient(),
                claimed_turn=claimed,
                adapter=adapter,
                effective_permission="full-access",
            )
            # With _abort_handler unset (pre-spawn or post-finally), _invoke_abort must NOT call global abort_execution()
            self.assertFalse(cp.enter_running())
            self.assertEqual(adapter.global_abort_calls, 0)

            # Startup race: if stop_ev is set before checkpointer attaches, execute_claimed_attempt exits without enter_running
            stop_ev = threading.Event()
            active_mu = threading.Lock()
            handle = mw._AttemptHandle(attempt_id="att-iso", identity=("site-a", "1"))
            stop_ev.set()
            res = mw.execute_claimed_attempt(
                cfg,
                LeaseTermClient(),
                claimed,
                adapter,
                handle=handle,
                stop_ev=stop_ev,
                active_mu=active_mu,
            )
            self.assertIsNone(res)
            self.assertIsNone(handle.checkpointer)


class TestBtwWrapper(unittest.TestCase):
    def test_parse_btw_request_triggers_and_purposes(self) -> None:
        # 1. Normal turn is not /btw
        normal = _sample_claimed_turn(text="Implement feature X")
        self.assertIsNone(mw.parse_btw_request(normal))

        # 2. studio_wake_mode: summary_refresh
        sum_turn = _sample_claimed_turn(
            metadata={"studio_wake_mode": "summary_refresh"},
            text="",
        )
        req = mw.parse_btw_request(sum_turn)
        assert req is not None
        self.assertEqual(req.purpose, "summary")
        self.assertIn("Summarize", req.question)

        # 3. next_prompt suggestion via metadata
        guess_turn = _sample_claimed_turn(
            metadata={"studio_wake_mode": "next_prompt"},
            text="",
        )
        req_guess = mw.parse_btw_request(guess_turn)
        assert req_guess is not None
        self.assertEqual(req_guess.purpose, "next_prompt")
        self.assertIn("next prompt", req_guess.question.lower())

        # 4. Quote and ask with @mention /btw prefix
        quote_turn = _sample_claimed_turn(
            metadata={"btw_quote": "line 1\nline 2"},
            text="@planner@laptop~1234 /btw Why does this deadlock?",
        )
        req_quote = mw.parse_btw_request(quote_turn)
        assert req_quote is not None
        self.assertEqual(req_quote.purpose, "quote_ask")
        self.assertEqual(req_quote.quote, "line 1\nline 2")
        self.assertEqual(req_quote.question, "Why does this deadlock?")

        # 5. Ephemeral / btw boolean flags
        flag_turn = _sample_claimed_turn(
            metadata={"btw": True, "btw_purpose": "prompt_guess"},
            text="Give me 3 follow-ups",
        )
        req_flag = mw.parse_btw_request(flag_turn)
        assert req_flag is not None
        self.assertEqual(req_flag.purpose, "next_prompt")
        self.assertEqual(req_flag.question, "Give me 3 follow-ups")

    def test_build_btw_prompt_omits_no_reply_and_includes_quote(self) -> None:
        sha = "b" * 64
        claimed = _sample_claimed_turn(
            metadata={
                "studio_thread_id": "th-42",
                "studio_thread_iid": 42,
                "studio_thread_title": "Cache lock",
                "btw_quote": f"see chobits-blob://sha256/{sha}/trace.log",
            },
            text="/btw Explain this stall",
        )
        claimed["input_snapshot"]["studio_collaboration_note"] = True
        claimed["input_snapshot"]["attachments"] = [
            {
                "name": "trace.log",
                "media_type": "text/plain",
                "size_bytes": 128,
                "sha256": sha,
            }
        ]
        prompt = mw.build_btw_prompt("http://127.0.0.1:8787", claimed)
        self.assertIn("[BTW Side Request] (purpose=quote_ask, ephemeral, read-only)", prompt)
        self.assertIn("Quoted excerpt:", prompt)
        self.assertIn(f"> see http://127.0.0.1:8787/fed/v1/blobs/{sha}", prompt)
        self.assertIn("Side question:\nExplain this stall", prompt)
        self.assertNotIn("[NO_REPLY]", prompt)

    def test_btw_wrapper_preserves_session_permission_and_blocks_session_lost(self) -> None:
        sent_checkpoints: list[dict] = []

        class RecordingClient(mw.WorkerClient):
            def __init__(self) -> None:
                super().__init__("http://127.0.0.1:0")

            def checkpoint(self, attempt_id, req=None, *, raw_body=None):
                body = json.loads(raw_body.decode("utf-8")) if raw_body is not None else dict(req or {})
                sent_checkpoints.append(body)
                return {
                    "attempt_id": attempt_id,
                    "turn_id": "t-btw",
                    "state": body.get("state", "running"),
                    "last_checkpoint_seq": body.get("checkpoint_seq", 0),
                    "lease_expires_at": "2026-12-17T12:05:00Z",
                    "cancel_requested": False,
                    "cancel_reason": None,
                    "steers": [],
                }

        class FakeAdapter:
            harness_name = "codex"
            supports_steer = False
            supports_per_attempt_abort = True
            seen_perm: str | None = None
            seen_prompt: str | None = None
            seen_sid: str | None = None

            def execute_turn(self, ctx: mw.TurnContext) -> mw.TurnResult:
                self.seen_perm = ctx.effective_permission
                self.seen_prompt = ctx.build_prompt()
                self.seen_sid = ctx.bound_session_id()
                ctx.bind_session("ephemeral-sid-999")
                assert ctx.enter_running()
                return mw.TurnResult(
                    state="completed",
                    final_text="btw answer",
                    summary="",
                    harness_binding=mw.HarnessBinding(
                        session_id="ephemeral-sid-999",
                        harness="codex",
                        worker_id="w-btw",
                        permission="read-only",
                    ),
                )

            def abort_execution(self) -> None:
                return

        class LostAdapter:
            harness_name = "codex"
            supports_steer = False
            supports_per_attempt_abort = True

            def execute_turn(self, ctx: mw.TurnContext) -> mw.TurnResult:
                return mw.TurnResult(state="session_lost", summary="missing")

            def abort_execution(self) -> None:
                return

        with tempfile.TemporaryDirectory() as tmp:
            cfg = mw.WorkerConfig(
                harness_name="codex",
                worker_id="w-btw",
                server_url="http://127.0.0.1:0",
                workspaces_dir=tmp,
            )
            claimed = _sample_claimed_turn(
                attempt_id="att-btw-1",
                session_id="main-sid-1",
                permission="workspace-write",
                metadata={"studio_wake_mode": "summary_refresh", "permission": "full-access"},
                text="",
            )
            adapter = FakeAdapter()
            wrapped = mw.BtwWorkerWrapper(adapter)
            mw.execute_claimed_attempt(cfg, RecordingClient(), claimed, wrapped)

            self.assertEqual(adapter.seen_perm, "read-only")
            self.assertEqual(adapter.seen_sid, "")
            assert adapter.seen_prompt is not None
            self.assertIn("[BTW Side Request]", adapter.seen_prompt)
            terminal = sent_checkpoints[-1]
            self.assertEqual(terminal["state"], "completed")
            self.assertEqual(terminal["final_text"], "btw answer")
            self.assertEqual(terminal["harness_binding"]["session_id"], "main-sid-1")
            self.assertEqual(terminal["harness_binding"]["permission"], "workspace-write")

            # session_lost must be downgraded to failed on /btw turns
            sent_checkpoints.clear()
            mw.execute_claimed_attempt(cfg, RecordingClient(), claimed, mw.BtwWorkerWrapper(LostAdapter()))
            self.assertEqual(sent_checkpoints[-1]["state"], "failed")
            self.assertNotIn("lost_session_id", sent_checkpoints[-1])


if __name__ == "__main__":
    unittest.main()
