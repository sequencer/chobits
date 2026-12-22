"""No accounts, network or vendor binaries needed."""
import json
import os
import sys
import tempfile
import time
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import harness_control as hc
import misaka_worker as mw


class HarnessControlTests(unittest.TestCase):
    def setUp(self):
        self.cfg = mw.WorkerConfig("test", "worker", "http://localhost")
        self.pool = mw.WarmSessionPool(start_reaper=False)
        self.addCleanup(self.pool.close)

    def test_prompts_are_structured(self):
        output = ("Ignored\n  \033[34mhttps://auth.openai.com/codex/device\033[0m\n"
                  "2. Enter this one-time code (expires in 15 minutes)\n"
                  "   \033[34mFAKE-1234\033[0m\n")
        self.assertEqual(hc.challenge("codex", output),
                         {"url": "https://auth.openai.com/codex/device", "deviceCode": "FAKE-1234"})
        self.assertEqual(hc.challenge("agy", "https://accounts.google.com.example.org/o/oauth2/auth\n"), {})
        self.assertEqual(hc.challenge("claude", "https://claude.ai/oauth/authorize?partial"), {})
        self.assertEqual(hc.challenge("agy", "https://accounts.google.com/o/oauth2/auth?state=test\n"),
                         {"url": "https://accounts.google.com/o/oauth2/auth?state=test"})

    def test_cli_round_trip_and_cancel(self):
        with tempfile.TemporaryDirectory() as td:
            cli = Path(td) / "claude"
            cli.write_text(f"#!{sys.executable}\n" + r"""
import os, sys
assert sys.argv[1:] == ['auth', 'login', '--claudeai']
assert 'MISAKAS_WORKER_TOKEN' not in os.environ
assert 'MISAKAS_MEKA_CREDENTIAL_TEAM' not in os.environ
print("Ignored diagnostics ...", file=sys.stderr)
print("https://claude.ai/oauth/authorize?state=demo", flush=True)
assert input() == 'one-time#state'
""")
            cli.chmod(0o700)
            for cancel in (False, True):
                with patch.dict(os.environ, {"MISAKAS_WORKER_TOKEN": "fake",
                                             "MISAKAS_MEKA_CREDENTIAL_TEAM": "dummy"}):
                    login = hc.NativeLogin(str(cli), "claude", {"id": "1", "op": "login"})
                try:
                    deadline = time.monotonic() + 3
                    while login.step(None) == "starting" and time.monotonic() < deadline:
                        time.sleep(.01)
                    self.assertEqual(login.step(None), "waiting")
                    self.assertEqual(login.prompt, {"url": "https://claude.ai/oauth/authorize?state=demo"})
                    if not cancel:
                        self.assertEqual(login.step("one-time#state"), "submitted")
                        login.proc.wait(timeout=3)
                        self.assertEqual(login.step(None), "done")
                finally:
                    login.close()
                self.assertIsNotNone(login.proc.poll())
                self.assertFalse(login.prompt)

    def test_drain_pause_reset_and_missing_credential(self):
        adapter = SimpleNamespace(profile="default", bearer_token="base")
        with patch.dict(os.environ, {"MISAKAS_MEKA_CREDENTIAL_TEAM": "dummy-secret"}, clear=True):
            ctl = hc.Control(self.cfg, adapter, "meka", None)
        reports = []
        response = {"revision": 1, "settings": {"concurrency": 2, "paused": True,
                    "credential": "TEAM", "profile": "work"}, "command": None}

        def tick(active):
            ctl.next_poll = 0
            return ctl.tick(active, self.pool)

        def pulse(_, raw):
            reports.append(json.loads(raw))
            return 200, response

        ctl.client._post_raw = pulse
        self.assertFalse(tick(1))
        self.assertEqual(adapter.bearer_token, "base")
        self.assertFalse(tick(0))
        self.assertEqual(adapter.bearer_token, "dummy-secret")
        self.assertEqual(adapter.profile, "work")
        self.assertEqual(self.cfg.max_concurrency, 2)
        response.update(revision=2, settings={"credential": "MISSING"})
        self.assertFalse(tick(0))
        self.assertEqual(ctl.auth, "missingCredential")
        self.assertIsNone(adapter.bearer_token)
        response.update(revision=3, settings={})
        self.assertTrue(tick(0))
        self.assertEqual(adapter.profile, "default")
        self.assertEqual(adapter.bearer_token, "base")
        self.assertEqual(self.cfg.max_concurrency, mw.DEFAULT_MAX_CONCURRENCY)
        self.assertEqual(reports[0]["aliases"], ["TEAM"])
        self.assertNotIn("dummy-secret", json.dumps(reports))

    def test_defaults_do_not_override_explicit_hints_or_raise_permissions(self):
        cfg = self.cfg
        cfg.harness_settings = {"model": "fallback", "effort": "low", "permissionCap": "workspace-write"}
        payload = {"metadata": {"permission": "full-access"}}
        claimed = {"input_snapshot": {"payload": payload}}
        ctx = SimpleNamespace(config=cfg, claimed=claimed)
        self.assertEqual(mw.TurnContext.model_hint(ctx), "fallback")
        self.assertEqual(mw.TurnContext.reasoning_effort_hint(ctx), "low")
        self.assertEqual(mw.resolve_effective_permission(cfg, claimed), "workspace-write")
        payload.update(model="explicit", reasoning_effort="high", metadata={"permission": "read-only"})
        self.assertEqual(mw.TurnContext.model_hint(ctx), "explicit")
        self.assertEqual(mw.TurnContext.reasoning_effort_hint(ctx), "high")
        self.assertEqual(mw.resolve_effective_permission(cfg, claimed), "read-only")

    def test_worker_rejects_redirected_responses_and_does_not_forward_token(self):
        client = mw.WorkerClient("http://localhost", token="fake")
        with patch("urllib.request.urlopen") as open_url:
            open_url.return_value.__enter__.return_value.geturl.return_value = "https://example.invalid/"
            with self.assertRaises(mw.ProtocolError):
                client._post_raw("/fed/v1/worker/harness", b"{}")
            request = open_url.call_args.args[0]
            self.assertEqual(request.get_header("Authorization"), "Bearer fake")
            self.assertNotIn("Authorization", request.headers)

    def test_missing_control_response_suspends_claims_until_reconnect(self):
        ctl = hc.Control(self.cfg, SimpleNamespace(bearer_token=None), "meka", None)
        ok = (200, {"revision": 0, "settings": {}, "command": None})
        with patch.object(ctl.client, "_post_raw", side_effect=[ok, (204, None), ok]):
            self.assertTrue(ctl.tick(0, self.pool))
            ctl.next_poll = 0
            self.assertFalse(ctl.tick(0, self.pool))
            self.assertFalse(ctl.tick(0, self.pool))
            ctl.next_poll = 0
            self.assertTrue(ctl.tick(0, self.pool))
