"""Unit tests for chobitsctl schema, renderer, token writer, and status checks."""

from __future__ import annotations

import http.server
import json
import os
import pty
import select
import socket
import socketserver
import subprocess
import sys
import tempfile
import threading
import tomllib
import unittest
from pathlib import Path
from unittest import mock

import click
from click.testing import CliRunner

from chobitsctl.cli import _KanidmClient, cli
from chobitsctl.migrate import MigrationError, migrate_and_render
from chobitsctl.render import HOSTS_BEGIN, HOSTS_END, render_stack, sync_local_hosts
from chobitsctl.schema import (
    default_config,
    get_dotted,
    load_config,
    save_config,
    set_dotted,
    validate_config,
)


def _populated_config(root: Path) -> dict:
    cfg = default_config()
    cfg["mode"] = "standalone"
    cfg["domain"] = "chobits.example.com"
    cfg["idp_domain"] = "id.example.com"
    cfg["site"]["id"] = "site-a"
    cfg["site"]["state_dir"] = str(root / "state")
    cfg["site"]["runtime_dir"] = str(root / "run")
    cfg["site"]["workspaces_dir"] = str(root / "workspaces")
    cfg["site"]["worker_token"] = "a" * 64
    cfg["site"]["admins"] = ["oidc:https://id.example.com/oauth2/openid/chobits|uuid-1"]
    cfg["acme"]["email"] = "admin@example.com"
    cfg["acme"]["provider"] = "cloudflare"
    cfg["acme"]["token_env_var"] = "CF_DNS_API_TOKEN"
    cfg["acme"]["token_file"] = str(root / "creds" / "dns-token")
    cfg["acme"]["cert_dir"] = str(root / "acme")
    cfg["oauth2_proxy"]["secrets_file"] = str(root / "creds" / "oauth2-proxy.env")
    return cfg


class _OkHandler(http.server.BaseHTTPRequestHandler):
    def do_GET(self) -> None:  # noqa: N802
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b"ok")

    def log_message(self, format: str, *args: object) -> None:
        return


class _UnixServer(socketserver.UnixStreamServer):
    allow_reuse_address = True


class ChobitsctlTests(unittest.TestCase):
    def test_defaults_validate_non_strict_and_fail_strict(self) -> None:
        cfg = default_config()
        self.assertEqual(cfg["mode"], "app")
        self.assertEqual(validate_config(cfg, strict=False), [])
        # Default app-only config passes strict validation without domain/Kanidm/ACME!
        self.assertEqual(validate_config(cfg, strict=True), [])

        standalone_cfg = default_config()
        standalone_cfg["mode"] = "standalone"
        strict_errors = validate_config(standalone_cfg, strict=True)
        self.assertTrue(any("domain" in err for err in strict_errors))
        self.assertTrue(any("acme.provider" in err for err in strict_errors))

    def test_dotted_set_get_coercion_and_rejection(self) -> None:
        cfg = default_config()
        cfg = set_dotted(cfg, "caddy.https_port", "8443")
        cfg = set_dotted(cfg, "caddy.enabled", "false")
        cfg = set_dotted(cfg, "acme.resolvers", "1.1.1.1, 9.9.9.9")
        cfg = set_dotted(cfg, "site.admins", '["oidc:a|b"]')
        cfg = set_dotted(cfg, "site.extra_config", '{"logging":{"filter":"debug"}}')

        self.assertEqual(get_dotted(cfg, "caddy.https_port"), 8443)
        self.assertIs(get_dotted(cfg, "caddy.enabled"), False)
        self.assertEqual(get_dotted(cfg, "acme.resolvers"), ["1.1.1.1", "9.9.9.9"])
        self.assertEqual(get_dotted(cfg, "site.admins"), ["oidc:a|b"])
        self.assertEqual(get_dotted(cfg, "site.extra_config"), {"logging": {"filter": "debug"}})

        with self.assertRaises(KeyError):
            set_dotted(cfg, "caddy.unknown_key", "1")
        with self.assertRaises(ValueError):
            set_dotted(cfg, "caddy.https_port", "70000")

    def test_removed_subcommands_are_absent(self) -> None:
        for removed in ("init", "render", "set-dns-token", "validate", "doctor"):
            self.assertNotIn(removed, cli.commands)
        for present in ("configure", "set", "get", "migrate", "status", "up", "down", "restart", "acme-renew", "bootstrap-kanidm", "user"):
            self.assertIn(present, cli.commands)

    def test_render_outputs_valid_configs_and_security_headers(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg = _populated_config(root)
            out_dir = root / "generated"
            written = render_stack(cfg, out_dir)
            self.assertEqual(
                set(written.keys()),
                {
                    "chobits.json",
                    "kanidm.toml",
                    "kanidm-provision.json",
                    "oauth2-proxy.cfg",
                    "Caddyfile",
                    "acme.env",
                },
            )

            prov_doc = json.loads(written["kanidm-provision.json"].read_text(encoding="utf-8"))
            self.assertFalse(prov_doc["groups"]["chobits_users"]["overwriteMembers"])
            self.assertTrue(prov_doc["groups"]["chobits_users"]["present"])
            self.assertEqual(
                prov_doc["systems"]["oauth2"]["chobits"]["basicSecretFile"],
                str(root / "creds" / "oauth2-client-secret"),
            )
            self.assertEqual(
                prov_doc["systems"]["oauth2"]["chobits"]["originUrl"],
                "https://chobits.example.com/oauth2/callback",
            )

            chobits_doc = json.loads(written["chobits.json"].read_text(encoding="utf-8"))
            self.assertEqual(chobits_doc["site"]["id"], "site-a")
            self.assertEqual(chobits_doc["worker"]["token"], "a" * 64)
            self.assertEqual(written["chobits.json"].stat().st_mode & 0o777, 0o640)
            self.assertEqual(
                chobits_doc["site"]["http"]["proxy_socket"],
                str(root / "run" / "proxy" / "http.sock"),
            )
            self.assertFalse(chobits_doc["site"]["workers"]["managed"])

            kanidm_doc = tomllib.loads(written["kanidm.toml"].read_text(encoding="utf-8"))
            self.assertEqual(kanidm_doc["domain"], "id.example.com")
            self.assertEqual(kanidm_doc["origin"], "https://id.example.com")

            o2p_text = written["oauth2-proxy.cfg"].read_text(encoding="utf-8")
            self.assertIn('code_challenge_method = "S256"', o2p_text)
            self.assertIn("cookie_secure = true", o2p_text)

            caddy_text = written["Caddyfile"].read_text(encoding="utf-8")
            self.assertIn("request_header -x-chobits-*", caddy_text)
            self.assertIn("request_header -x-auth-*", caddy_text)
            self.assertIn("flush_interval -1", caddy_text)
            self.assertIn(f"reverse_proxy unix/{root / 'run' / 'proxy' / 'http.sock'}", caddy_text)
            self.assertIn(f"tls {root / 'acme' / 'certificates' / 'chobits.example.com.crt'}", caddy_text)

            cfg["caddy"]["enabled"] = False
            written_disabled = render_stack(cfg, out_dir)
            self.assertIn("Caddy disabled", written_disabled["Caddyfile"].read_text(encoding="utf-8"))

    def test_status_json_probes_tcp_http_and_unix_socket(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg = _populated_config(root)
            cfg["caddy"]["enabled"] = False

            tcp_srv = http.server.HTTPServer(("127.0.0.1", 0), _OkHandler)
            o2p_srv = http.server.HTTPServer(("127.0.0.1", 0), _OkHandler)
            kan_sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            kan_sock.bind(("127.0.0.1", 0))
            kan_sock.listen(5)

            sock_dir = root / "run" / "proxy"
            sock_dir.mkdir(parents=True, exist_ok=True)
            unix_path = sock_dir / "http.sock"
            unix_srv = _UnixServer(str(unix_path), _OkHandler)

            threads = [
                threading.Thread(target=tcp_srv.serve_forever, daemon=True),
                threading.Thread(target=o2p_srv.serve_forever, daemon=True),
                threading.Thread(target=unix_srv.serve_forever, daemon=True),
            ]
            for thread in threads:
                thread.start()

            def _accept_loop() -> None:
                while True:
                    try:
                        conn, _ = kan_sock.accept()
                        conn.close()
                    except OSError:
                        break

            threading.Thread(target=_accept_loop, daemon=True).start()

            try:
                cfg["site"]["listen_addr"] = f"127.0.0.1:{tcp_srv.server_port}"
                cfg["oauth2_proxy"]["http_address"] = f"127.0.0.1:{o2p_srv.server_port}"
                cfg["kanidm"]["bind_address"] = f"127.0.0.1:{kan_sock.getsockname()[1]}"
                cfg_path = root / "stack.toml"
                save_config(cfg_path, cfg)

                runner = CliRunner()
                with (
                    mock.patch("chobitsctl.cli._systemd_unit_state", return_value=("active", "running")),
                    mock.patch("chobitsctl.cli._check_udp53_interception", return_value=(False, "ok")),
                ):
                    res = runner.invoke(cli, ["--config", str(cfg_path), "status", "--json"])
                    text_res = runner.invoke(cli, ["--config", str(cfg_path), "status"])

                self.assertEqual(res.exit_code, 0, res.output)
                report = json.loads(res.output)
                self.assertTrue(report["healthy"])
                self.assertIn("checks", report)
                self.assertTrue(
                    any(c["message"] == "site.worker_token configured" and c["ok"] for c in report["checks"])
                )
                by_name = {c["name"]: c for c in report["components"]}
                self.assertTrue(by_name["kanidm"]["healthy"])
                self.assertTrue(by_name["oauth2-proxy"]["healthy"])
                self.assertTrue(by_name["chobits"]["healthy"])
                self.assertFalse(by_name["caddy"]["enabled"])

                self.assertEqual(text_res.exit_code, 0, text_res.output)
                self.assertIn("[OK]   site.worker_token configured", text_res.output)
                self.assertLess(
                    text_res.output.index("[OK]   strict schema validation"),
                    text_res.output.index("COMPONENT"),
                )
            finally:
                tcp_srv.shutdown()
                tcp_srv.server_close()
                o2p_srv.shutdown()
                o2p_srv.server_close()
                unix_srv.shutdown()
                unix_srv.server_close()
                kan_sock.close()

    def test_up_starts_acme_service_when_certs_missing(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg = _populated_config(root)
            cfg_path = root / "stack.toml"
            out_dir = root / "generated"
            save_config(cfg_path, cfg)

            runner = CliRunner()
            with (
                mock.patch("chobitsctl.cli.sync_local_hosts", return_value=False),
                mock.patch("chobitsctl.cli._prepare_runtime_credentials"),
                mock.patch("chobitsctl.cli._bootstrap_kanidm") as boot_mock,
                mock.patch("chobitsctl.cli.socket.getaddrinfo", return_value=[]),
                mock.patch(
                    "chobitsctl.cli.subprocess.run",
                    return_value=mock.Mock(returncode=0),
                ) as run_mock,
            ):
                res = runner.invoke(
                    cli,
                    ["--config", str(cfg_path), "--output-dir", str(out_dir), "up"],
                )

            self.assertEqual(res.exit_code, 0, res.output)
            boot_mock.assert_called_once()
            self.assertEqual(
                [call.args[0] for call in run_mock.call_args_list],
                [
                    ["systemctl", "start", "chobits-acme.service"],
                    [
                        "systemctl",
                        "start",
                        "chobits-kanidm.service",
                        "chobits-caddy.service",
                        "chobits-acme.timer",
                    ],
                    [
                        "systemctl",
                        "start",
                        "chobits-oauth2-proxy.service",
                        "chobits.service",
                    ],
                ],
            )

            with (
                mock.patch("chobitsctl.cli.sync_local_hosts", return_value=False),
                mock.patch("chobitsctl.cli._prepare_runtime_credentials"),
                mock.patch("chobitsctl.cli._bootstrap_kanidm"),
                mock.patch(
                    "chobitsctl.cli.subprocess.run",
                    return_value=mock.Mock(returncode=1),
                ) as fail_mock,
            ):
                fail_res = runner.invoke(
                    cli,
                    ["--config", str(cfg_path), "--output-dir", str(out_dir), "up"],
                )

            self.assertNotEqual(fail_res.exit_code, 0)
            self.assertIn("journalctl -u chobits-acme", fail_res.output)
            self.assertEqual(
                [call.args[0] for call in fail_mock.call_args_list],
                [["systemctl", "start", "chobits-acme.service"]],
            )

    def test_up_skips_acme_service_when_certs_present(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg = _populated_config(root)
            cfg_path = root / "stack.toml"
            out_dir = root / "generated"
            save_config(cfg_path, cfg)

            certs_dir = root / "acme" / "certificates"
            certs_dir.mkdir(parents=True, exist_ok=True)
            for host in ("chobits.example.com", "id.example.com"):
                (certs_dir / f"{host}.crt").write_text("crt", encoding="utf-8")
                (certs_dir / f"{host}.key").write_text("key", encoding="utf-8")

            secrets_file = Path(cfg["oauth2_proxy"]["secrets_file"])
            secrets_file.parent.mkdir(parents=True, exist_ok=True)
            secrets_file.write_text(
                "OAUTH2_PROXY_COOKIE_SECRET=cookie\nOAUTH2_PROXY_CLIENT_SECRET=existing\n",
                encoding="utf-8",
            )

            runner = CliRunner()
            with (
                mock.patch("chobitsctl.cli.sync_local_hosts", return_value=False),
                mock.patch("chobitsctl.cli._prepare_runtime_credentials"),
                mock.patch("chobitsctl.cli._bootstrap_kanidm") as boot_mock,
                mock.patch("chobitsctl.cli.socket.getaddrinfo", return_value=[]),
                mock.patch(
                    "chobitsctl.cli.subprocess.run",
                    return_value=mock.Mock(returncode=0),
                ) as run_mock,
            ):
                res = runner.invoke(
                    cli,
                    ["--config", str(cfg_path), "--output-dir", str(out_dir), "up"],
                )

            self.assertEqual(res.exit_code, 0, res.output)
            boot_mock.assert_not_called()
            self.assertEqual(
                [call.args[0] for call in run_mock.call_args_list],
                [
                    [
                        "systemctl",
                        "start",
                        "chobits-kanidm.service",
                        "chobits-caddy.service",
                        "chobits-acme.timer",
                    ],
                    [
                        "systemctl",
                        "start",
                        "chobits-oauth2-proxy.service",
                        "chobits.service",
                    ],
                ],
            )

    def test_sync_local_hosts_add_update_and_remove(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg = _populated_config(root)
            hosts = root / "hosts"
            hosts.write_text("127.0.0.1 localhost\n", encoding="utf-8")

            self.assertFalse(sync_local_hosts(cfg, hosts_path=hosts))
            self.assertEqual(hosts.read_text(encoding="utf-8"), "127.0.0.1 localhost\n")

            cfg["local_hosts"] = True
            self.assertTrue(sync_local_hosts(cfg, hosts_path=hosts))
            text = hosts.read_text(encoding="utf-8")
            self.assertIn(HOSTS_BEGIN, text)
            self.assertIn("127.0.0.1 chobits.example.com id.example.com", text)
            self.assertIn(HOSTS_END, text)

            # Replacing an existing symlink replaces it atomically with a regular file.
            link_hosts = root / "hosts-link"
            link_hosts.symlink_to(root / "nonexistent-target")
            self.assertTrue(sync_local_hosts(cfg, hosts_path=link_hosts))
            self.assertFalse(link_hosts.is_symlink())
            self.assertIn("127.0.0.1 chobits.example.com id.example.com", link_hosts.read_text(encoding="utf-8"))

            cfg["local_hosts"] = False
            self.assertTrue(sync_local_hosts(cfg, hosts_path=hosts))
            cleaned = hosts.read_text(encoding="utf-8")
            self.assertNotIn(HOSTS_BEGIN, cleaned)
            self.assertEqual(cleaned, "127.0.0.1 localhost\n")

    def test_acme_renew_forwards_propagation_wait(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg = _populated_config(root)
            cfg["acme"]["propagation_wait"] = "30s"
            cfg_path = root / "stack.toml"
            save_config(cfg_path, cfg)

            token_path = Path(cfg["acme"]["token_file"])
            token_path.parent.mkdir(parents=True, exist_ok=True)
            token_path.write_text("dns-secret\n", encoding="utf-8")

            runner = CliRunner()
            with mock.patch("chobitsctl.cli.subprocess.run", return_value=mock.Mock(returncode=0)) as run_mock:
                res = runner.invoke(
                    cli,
                    ["--config", str(cfg_path), "acme-renew", "--no-reload"],
                )

            self.assertEqual(res.exit_code, 0, res.output)
            self.assertEqual(len(run_mock.call_args_list), 2)
            for call in run_mock.call_args_list:
                self.assertEqual(call.kwargs["env"]["LEGO_DNS_PROPAGATION_WAIT"], "30s")

    def test_bootstrap_kanidm_reuses_secret_and_calls_provision(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg = _populated_config(root)
            cfg_path = root / "stack.toml"
            out_dir = root / "generated"
            save_config(cfg_path, cfg)
            render_stack(cfg, out_dir)

            def fake_run(cmd, **kwargs):
                if cmd[0] == "runuser":
                    return mock.Mock(returncode=0, stdout='{"output": "recovered-pw"}\n', stderr="")
                if cmd[0] == "kanidm-provision":
                    self.assertEqual(kwargs["env"]["KANIDM_PROVISION_IDM_ADMIN_TOKEN"], "recovered-pw")
                    return mock.Mock(returncode=0, stdout="", stderr="")
                raise AssertionError(f"Unexpected command: {cmd}")

            runner = CliRunner()
            with (
                mock.patch("chobitsctl.cli._wait_for_tcp", return_value=True),
                mock.patch("chobitsctl.cli.subprocess.run", side_effect=fake_run) as run_mock,
            ):
                res1 = runner.invoke(
                    cli,
                    ["--config", str(cfg_path), "--output-dir", str(out_dir), "bootstrap-kanidm"],
                )
                self.assertEqual(res1.exit_code, 0, res1.output)

                client_file = root / "creds" / "oauth2-client-secret"
                secrets_file = Path(cfg["oauth2_proxy"]["secrets_file"])
                self.assertEqual(client_file.stat().st_mode & 0o777, 0o600)
                self.assertEqual(secrets_file.stat().st_mode & 0o777, 0o600)
                secret1 = client_file.read_text(encoding="utf-8").strip()
                self.assertTrue(secret1)
                env_text = secrets_file.read_text(encoding="utf-8")
                self.assertIn("OAUTH2_PROXY_COOKIE_SECRET=", env_text)
                self.assertIn(f"OAUTH2_PROXY_CLIENT_SECRET={secret1}", env_text)

                res2 = runner.invoke(
                    cli,
                    ["--config", str(cfg_path), "--output-dir", str(out_dir), "bootstrap-kanidm"],
                )
                self.assertEqual(res2.exit_code, 0, res2.output)
                self.assertEqual(client_file.read_text(encoding="utf-8").strip(), secret1)
                self.assertEqual(len(run_mock.call_args_list), 4)

    def test_configure_first_run_and_rerun_flow(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg_path = root / "stack.toml"
            out_dir = root / "generated"
            token_path = root / "creds" / "dns-token"

            defaults = default_config()
            defaults["acme"]["token_file"] = str(token_path)
            defaults["acme"]["cert_dir"] = str(root / "acme")
            defaults["oauth2_proxy"]["secrets_file"] = str(root / "creds" / "oauth2-proxy.env")
            defaults["kanidm"]["tls_chain"] = str(root / "kanidm" / "loopback.crt")
            defaults["kanidm"]["tls_key"] = str(root / "kanidm" / "loopback.key")

            runner = CliRunner()
            first_stdin = "\n".join(
                [
                    "chobits.example.com",
                    "id.example.com",
                    "admin@example.com",
                    "cloudflare",
                    "CF_DNS_API_TOKEN",
                    "laptop",
                    "y",  # local_hosts
                    "y",  # acme.propagation_wait = 30s
                    "  super-secret-dns-token ",  # DNS API token
                    "y",  # render confirmation
                ]
            ) + "\n"
            with (
                mock.patch("chobitsctl.schema.default_config", return_value=defaults),
                mock.patch("chobitsctl.cli._check_udp53_interception", return_value=(True, "intercepted")),
                mock.patch("chobitsctl.cli.sync_local_hosts", return_value=True) as hosts_mock,
                mock.patch("chobitsctl.cli._prepare_runtime_credentials") as prep_mock,
                mock.patch("chobitsctl.cli._probe_tcp", return_value=(True, "ok")),
                mock.patch("chobitsctl.cli._bootstrap_kanidm") as boot_mock,
                mock.patch("chobitsctl.cli._acme_renew") as acme_mock,
            ):
                res = runner.invoke(
                    cli,
                    ["--mode", "standalone", "--config", str(cfg_path), "--output-dir", str(out_dir), "configure"],
                    input=first_stdin,
                )

            self.assertEqual(res.exit_code, 0, res.output)
            self.assertNotIn("super-secret-dns-token", res.output)
            self.assertEqual(token_path.read_text(encoding="utf-8"), "super-secret-dns-token\n")
            self.assertEqual(token_path.parent.stat().st_mode & 0o777, 0o700)
            self.assertEqual(token_path.stat().st_mode & 0o777, 0o600)
            self.assertEqual(cfg_path.stat().st_mode & 0o777, 0o600)
            hosts_mock.assert_called_once()
            prep_mock.assert_called_once()
            boot_mock.assert_called_once()
            acme_mock.assert_called_once()

            saved = load_config(cfg_path)
            self.assertTrue(saved["local_hosts"])
            self.assertEqual(saved["acme"]["propagation_wait"], "30s")
            worker_tok = saved["site"]["worker_token"]
            self.assertEqual(len(worker_tok), 64)
            self.assertTrue(all(c in "0123456789abcdef" for c in worker_tok))

            chobits_doc = json.loads((out_dir / "chobits.json").read_text(encoding="utf-8"))
            self.assertEqual(chobits_doc["worker"]["token"], worker_tok)

            # Rerun configure: pressing Enter keeps all previous values & tokens, skips
            # bootstrap-kanidm, and runs acme-renew once.
            rerun_stdin = "\n" * 9  # 6 prompts + local_hosts + empty DNS token + render confirm default Y
            with (
                mock.patch("chobitsctl.cli.sync_local_hosts", return_value=True) as hosts_mock2,
                mock.patch("chobitsctl.cli._prepare_runtime_credentials") as prep_mock2,
                mock.patch("chobitsctl.cli._bootstrap_kanidm") as boot_mock2,
                mock.patch("chobitsctl.cli._acme_renew") as acme_mock2,
            ):
                res2 = runner.invoke(
                    cli,
                    ["--config", str(cfg_path), "--output-dir", str(out_dir), "configure"],
                    input=rerun_stdin,
                )

            self.assertEqual(res2.exit_code, 0, res2.output)
            hosts_mock2.assert_called_once()
            prep_mock2.assert_called_once()
            boot_mock2.assert_not_called()
            acme_mock2.assert_called_once()

            saved2 = load_config(cfg_path)
            self.assertEqual(saved2["domain"], "chobits.example.com")
            self.assertEqual(saved2["site"]["id"], "laptop")
            self.assertEqual(saved2["site"]["worker_token"], worker_tok)
            self.assertEqual(token_path.read_text(encoding="utf-8"), "super-secret-dns-token\n")

    def test_configure_declining_render_skips_render_bootstrap_and_acme(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg_path = root / "stack.toml"
            out_dir = root / "generated"
            runner = CliRunner()
            stdin_data = "\n".join(
                [
                    "chobits.example.com",
                    "id.example.com",
                    "admin@example.com",
                    "cloudflare",
                    "CF_DNS_API_TOKEN",
                    "laptop",
                    "n",  # local_hosts
                    "",   # skip DNS token
                    "n",  # decline render
                ]
            ) + "\n"
            with (
                mock.patch("chobitsctl.cli._check_udp53_interception", return_value=(False, "ok")),
                mock.patch("chobitsctl.cli._bootstrap_kanidm") as boot_mock,
                mock.patch("chobitsctl.cli._acme_renew") as acme_mock,
            ):
                res = runner.invoke(
                    cli,
                    ["--mode", "standalone", "--config", str(cfg_path), "--output-dir", str(out_dir), "configure"],
                    input=stdin_data,
                )

            self.assertEqual(res.exit_code, 0, res.output)
            self.assertTrue(cfg_path.is_file())
            self.assertFalse(out_dir.exists())
            boot_mock.assert_not_called()
            acme_mock.assert_not_called()

    def test_set_acme_related_setting_triggers_acme_renew_once(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg = _populated_config(root)
            cfg_path = root / "stack.toml"
            out_dir = root / "generated"
            save_config(cfg_path, cfg)

            token_path = Path(cfg["acme"]["token_file"])
            token_path.parent.mkdir(parents=True, exist_ok=True)
            token_path.write_text("dns-secret\n", encoding="utf-8")

            runner = CliRunner()
            with mock.patch("chobitsctl.cli._acme_renew") as acme_mock:
                # Changing ACME setting triggers acme-renew once and re-renders.
                r1 = runner.invoke(
                    cli,
                    ["--config", str(cfg_path), "--output-dir", str(out_dir), "set", "acme.staging", "true"],
                )
                self.assertEqual(r1.exit_code, 0, r1.output)
                self.assertEqual(acme_mock.call_count, 1)
                self.assertTrue((out_dir / "acme.env").is_file())

                # Re-setting same value does not trigger acme-renew.
                r2 = runner.invoke(
                    cli,
                    ["--config", str(cfg_path), "--output-dir", str(out_dir), "set", "acme.staging", "true"],
                )
                self.assertEqual(r2.exit_code, 0, r2.output)
                self.assertEqual(acme_mock.call_count, 1)

                # Changing non-ACME setting does not trigger acme-renew.
                r3 = runner.invoke(
                    cli,
                    ["--config", str(cfg_path), "--output-dir", str(out_dir), "set", "site.id", "site-b"],
                )
                self.assertEqual(r3.exit_code, 0, r3.output)
                self.assertEqual(acme_mock.call_count, 1)

                # Changing domain triggers acme-renew once.
                r4 = runner.invoke(
                    cli,
                    ["--config", str(cfg_path), "--output-dir", str(out_dir), "set", "domain", "new.example.com"],
                )
                self.assertEqual(r4.exit_code, 0, r4.output)
                self.assertEqual(acme_mock.call_count, 2)

    def test_prompt_secret_masked_tty_echoes_dots_and_handles_backspace(self) -> None:
        master_fd, slave_fd = pty.openpty()
        env = os.environ.copy()
        repo_pkg = str(Path(__file__).resolve().parents[1])
        env["PYTHONPATH"] = (
            f"{repo_pkg}{os.pathsep}{env['PYTHONPATH']}" if env.get("PYTHONPATH") else repo_pkg
        )
        proc = subprocess.Popen(
            [
                sys.executable,
                "-c",
                (
                    "import json; from chobitsctl.cli import _prompt_secret_masked; "
                    "val = _prompt_secret_masked('Token: '); "
                    "print('RESULT=' + json.dumps(val))"
                ),
            ],
            stdin=slave_fd,
            stdout=slave_fd,
            stderr=slave_fd,
            env=env,
            close_fds=True,
        )
        os.close(slave_fd)

        chunks: list[bytes] = []
        sent = False
        try:
            while True:
                ready, _, _ = select.select([master_fd], [], [], 2.0)
                if ready:
                    try:
                        data = os.read(master_fd, 4096)
                    except OSError:
                        break
                    if not data:
                        break
                    chunks.append(data)
                    joined = b"".join(chunks)
                    if not sent and b"Token: " in joined:
                        os.write(master_fd, b"abc\x7fde\r")
                        sent = True
                    if b"RESULT=" in joined:
                        break
                elif proc.poll() is not None:
                    break
            proc.wait(timeout=5)
        finally:
            os.close(master_fd)

        transcript = b"".join(chunks).decode("utf-8", errors="replace")
        self.assertEqual(proc.returncode, 0, transcript)
        before_result, _, after_result = transcript.partition("RESULT=")
        self.assertIn("•", before_result)
        self.assertIn("\b \b", before_result)
        self.assertNotIn("abc", before_result)
        self.assertNotIn("abde", before_result)
        self.assertEqual(json.loads(after_result.strip()), "abde")

    def test_kanidm_client_auth_flow(self) -> None:
        recorded: list[tuple[str, str, dict, dict]] = []

        class _FakeConn:
            def __init__(self, host, port, timeout=10.0, context=None):
                self._step = len(recorded)
                self._responses = [
                    (
                        200,
                        [("X-Kanidm-Auth-Session-Id", "sess-jwt-123")],
                        json.dumps({"sessionid": "ignored", "state": {"choose": ["password"]}}),
                    ),
                    (
                        200,
                        [],
                        json.dumps({"sessionid": "ignored", "state": {"continue": ["password"]}}),
                    ),
                    (
                        200,
                        [],
                        json.dumps({"sessionid": "ignored", "state": {"success": "bearer-tok-999"}}),
                    ),
                    (
                        200,
                        [("X-Kanidm-Auth-Session-Id", "sess-jwt-456")],
                        json.dumps({"sessionid": "ignored", "state": {"choose": ["password"]}}),
                    ),
                    (
                        200,
                        [],
                        json.dumps({"sessionid": "ignored", "state": {"continue": ["password"]}}),
                    ),
                    (
                        200,
                        [],
                        json.dumps({"sessionid": "ignored", "state": {"denied": "bad credential"}}),
                    ),
                ]

            def request(self, method, path, body=None, headers=None):
                recorded.append((method, path, json.loads(body), dict(headers or {})))
                self._resp = self._responses[len(recorded) - 1]

            def getresponse(self):
                status, hdrs, raw = self._resp
                resp = mock.Mock()
                resp.status = status
                resp.getheaders.return_value = hdrs
                resp.read.return_value = raw.encode("utf-8")
                return resp

            def close(self):
                pass

        with mock.patch("chobitsctl.cli.http.client.HTTPSConnection", _FakeConn):
            client = _KanidmClient("127.0.0.1", 8443)
            tok = client.authenticate_password("idm_admin", "secret-pass")
            self.assertEqual(tok, "bearer-tok-999")
            self.assertEqual(client.token, "bearer-tok-999")

            with self.assertRaises(click.ClickException) as ctx:
                _KanidmClient("127.0.0.1", 8443).authenticate_password("idm_admin", "super-secret-leak-check")
            self.assertIn("denied", str(ctx.exception))
            self.assertNotIn("super-secret-leak-check", str(ctx.exception))

        self.assertEqual(
            recorded[0][2],
            {"step": {"init2": {"username": "idm_admin", "issue": "token", "privileged": True}}},
        )
        self.assertEqual(recorded[1][2], {"step": {"begin": "password"}})
        self.assertEqual(recorded[1][3]["x-kanidm-auth-session-id"], "sess-jwt-123")
        self.assertEqual(recorded[2][2], {"step": {"cred": {"password": "secret-pass"}}})
        self.assertEqual(recorded[2][3]["x-kanidm-auth-session-id"], "sess-jwt-123")

    def test_user_create_and_idempotency(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg = _populated_config(root)
            cfg["site"]["admins"] = []
            cfg_path = root / "stack.toml"
            out_dir = root / "generated"
            save_config(cfg_path, cfg)

            state = {"exists": False, "members": [], "calls": []}

            class _FakeClient:
                def request(self, method, path, body=None, headers=None):
                    state["calls"].append((method, path, body))
                    if method == "GET" and path == "/v1/person/alice":
                        if not state["exists"]:
                            return 404, {}, "Entry not found"
                        return (
                            200,
                            {},
                            {
                                "attrs": {
                                    "name": ["alice"],
                                    "spn": ["alice@id.example.com"],
                                    "uuid": ["11111111-2222-3333-4444-555555555555"],
                                }
                            },
                        )
                    if method == "POST" and path == "/v1/person":
                        state["exists"] = True
                        return 200, {}, {}
                    if method == "PUT" and path.startswith("/v1/person/alice/_attr/"):
                        return 200, {}, {}
                    if method == "GET" and path == "/v1/group/chobits_users":
                        attrs = {"name": ["chobits_users"]}
                        if state["members"]:
                            attrs["member"] = list(state["members"])
                        return 200, {}, {"attrs": attrs}
                    if method == "POST" and path == "/v1/group/chobits_users/_attr/member":
                        state["members"].extend(body)
                        return 200, {}, {}
                    if method == "GET" and path == "/v1/person/alice/_credential/_update_intent/3600":
                        return 200, {}, {"token": "reset-tok-123", "expiry_time": "2026-12-19T01:00:00Z"}
                    raise AssertionError(f"Unexpected call: {method} {path}")

            runner = CliRunner()
            with (
                mock.patch("chobitsctl.cli._open_kanidm_client", return_value=_FakeClient()),
                mock.patch("chobitsctl.cli.shutil.which", return_value="/bin/systemctl"),
                mock.patch("chobitsctl.cli._systemd_unit_state", return_value=("active", "running")),
                mock.patch("chobitsctl.cli.subprocess.run", return_value=mock.Mock(returncode=0)) as sub_mock,
            ):
                res1 = runner.invoke(
                    cli,
                    [
                        "--config",
                        str(cfg_path),
                        "--output-dir",
                        str(out_dir),
                        "user",
                        "create",
                        "alice",
                        "--display-name",
                        "Alice",
                        "--email",
                        "alice@example.com",
                        "--admin",
                    ],
                )
                self.assertEqual(res1.exit_code, 0, res1.output)
                self.assertIn("Created user 'alice'.", res1.output)
                self.assertIn(
                    "Granted admin role: oidc:https://id.example.com/oauth2/openid/chobits|11111111-2222-3333-4444-555555555555",
                    res1.output,
                )
                self.assertIn("https://id.example.com/ui/reset?token=reset-tok-123", res1.output)
                sub_mock.assert_called_once_with(["systemctl", "restart", "chobits.service"], check=True)

                saved = load_config(cfg_path)
                self.assertEqual(
                    saved["site"]["admins"],
                    ["oidc:https://id.example.com/oauth2/openid/chobits|11111111-2222-3333-4444-555555555555"],
                )
                chobits_json = json.loads((out_dir / "chobits.json").read_text(encoding="utf-8"))
                self.assertEqual(chobits_json["site"]["admins"], saved["site"]["admins"])

                state["calls"].clear()
                res2 = runner.invoke(
                    cli,
                    [
                        "--config",
                        str(cfg_path),
                        "--output-dir",
                        str(out_dir),
                        "user",
                        "create",
                        "alice",
                        "--display-name",
                        "Alice",
                        "--email",
                        "alice@example.com",
                        "--admin",
                    ],
                )
                self.assertEqual(res2.exit_code, 0, res2.output)
                self.assertIn("User 'alice' already exists.", res2.output)
                self.assertIn("https://id.example.com/ui/reset?token=reset-tok-123", res2.output)
                sub_mock.assert_called_once()
                call_pairs = [(m, p) for m, p, _ in state["calls"]]
                self.assertNotIn(("POST", "/v1/person"), call_pairs)
                self.assertNotIn(("POST", "/v1/group/chobits_users/_attr/member"), call_pairs)

    def test_user_reset_existing_and_missing(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg = _populated_config(root)
            cfg_path = root / "stack.toml"
            out_dir = root / "generated"
            save_config(cfg_path, cfg)

            class _FakeClient:
                def request(self, method, path, body=None, headers=None):
                    if method == "GET" and path == "/v1/person/alice":
                        return 200, {}, {"attrs": {"name": ["alice"]}}
                    if method == "GET" and path == "/v1/person/ghost":
                        return 404, {}, "Entry not found"
                    if method == "GET" and path == "/v1/person/alice/_credential/_update_intent/600":
                        return 200, {}, {"token": "fresh-tok-456", "expiry_time": "2026-12-19T01:00:00Z"}
                    raise AssertionError(f"Unexpected call: {method} {path}")

            runner = CliRunner()
            with mock.patch("chobitsctl.cli._open_kanidm_client", return_value=_FakeClient()):
                ok_res = runner.invoke(
                    cli,
                    ["--config", str(cfg_path), "--output-dir", str(out_dir), "user", "reset", "alice", "--ttl", "600"],
                )
                self.assertEqual(ok_res.exit_code, 0, ok_res.output)
                self.assertIn("https://id.example.com/ui/reset?token=fresh-tok-456", ok_res.output)

                err_res = runner.invoke(
                    cli,
                    ["--config", str(cfg_path), "--output-dir", str(out_dir), "user", "reset", "ghost"],
                )
                self.assertNotEqual(err_res.exit_code, 0)
                self.assertIn("not found", err_res.output)

    def test_migrate_missing_config_is_noop(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg_path = root / "stack.toml"
            out_dir = root / "generated"

            runner = CliRunner()
            res = runner.invoke(
                cli,
                ["--config", str(cfg_path), "--output-dir", str(out_dir), "migrate"],
            )
            self.assertEqual(res.exit_code, 0, res.output)
            self.assertIn("skipping migration", res.output)
            self.assertFalse(cfg_path.exists())
            self.assertFalse(out_dir.exists())

    def test_migrate_imports_legacy_worker_token_strips_obsolete_keys_and_is_idempotent(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg_path = root / "stack.toml"
            out_dir = root / "generated"
            hosts_path = root / "hosts"
            hosts_path.write_text("127.0.0.1 localhost\n", encoding="utf-8")

            state_dir = root / "state"
            legacy_tok_file = state_dir / "credentials" / "worker-token"
            legacy_tok_file.parent.mkdir(parents=True, exist_ok=True)
            legacy_tok = "b" * 64
            legacy_tok_file.write_text(legacy_tok + "\n", encoding="utf-8")

            # Simulate an older pre-worker_token / pre-propagation_wait stack.toml with
            # loose permissions (0644), an obsolete top-level + section key, and custom extra_config.
            old_toml = f"""\
domain = "chobits.example.com"
idp_domain = "id.example.com"
legacy_top_key = "drop-me"

[site]
id = "site-a"
state_dir = "{state_dir}"
runtime_dir = "{root / 'run'}"
workspaces_dir = "{root / 'workspaces'}"
old_site_flag = true

[site.extra_config]
custom_nested = "keep-me"

[acme]
email = "admin@example.com"
provider = "cloudflare"
token_env_var = "CF_DNS_API_TOKEN"
token_file = "{root / 'creds' / 'dns-token'}"
cert_dir = "{root / 'acme'}"

[oauth2_proxy]
secrets_file = "{root / 'creds' / 'oauth2-proxy.env'}"
"""
            cfg_path.write_text(old_toml, encoding="utf-8")
            os.chmod(cfg_path, 0o644)

            res = migrate_and_render(cfg_path, out_dir, hosts_path=hosts_path)
            self.assertEqual(res.status, "migrated")
            self.assertTrue(res.config_changed)
            self.assertIsNotNone(res.backup_path)
            assert res.backup_path is not None
            self.assertTrue(res.backup_path.is_file())
            self.assertEqual(res.backup_path.stat().st_mode & 0o777, 0o600)
            self.assertEqual(res.backup_path.read_text(encoding="utf-8"), old_toml)
            self.assertEqual(cfg_path.stat().st_mode & 0o777, 0o600)

            # Secret token must never appear in migration change messages.
            for msg in res.changes:
                self.assertNotIn(legacy_tok, msg)
            self.assertTrue(any("removed obsolete key 'legacy_top_key'" in m for m in res.changes))
            self.assertTrue(any("removed obsolete key 'site.old_site_flag'" in m for m in res.changes))
            self.assertTrue(any("imported site.worker_token" in m for m in res.changes))

            # Legacy worker-token file must remain untouched for rollback safety.
            self.assertEqual(legacy_tok_file.read_text(encoding="utf-8").strip(), legacy_tok)

            migrated = load_config(cfg_path)
            self.assertEqual(migrated["site"]["worker_token"], legacy_tok)
            self.assertEqual(migrated["site"]["extra_config"], {"custom_nested": "keep-me"})
            self.assertEqual(validate_config(migrated, strict=True), [])

            chobits_json_path = out_dir / "chobits.json"
            self.assertEqual(chobits_json_path.stat().st_mode & 0o777, 0o640)
            chobits_doc = json.loads(chobits_json_path.read_text(encoding="utf-8"))
            self.assertEqual(chobits_doc["worker"]["token"], legacy_tok)
            self.assertEqual(len(res.rendered_files), 6)

            # Second run must be completely idempotent: zero writes, zero new backups.
            inode_before = chobits_json_path.stat().st_ino
            cfg_inode_before = cfg_path.stat().st_ino
            backups_before = sorted(root.glob("stack.toml.bak.*"))

            res2 = migrate_and_render(cfg_path, out_dir, hosts_path=hosts_path)
            self.assertEqual(res2.status, "unchanged")
            self.assertFalse(res2.config_changed)
            self.assertIsNone(res2.backup_path)
            self.assertEqual(res2.rendered_files, [])
            self.assertFalse(res2.hosts_updated)
            self.assertEqual(chobits_json_path.stat().st_ino, inode_before)
            self.assertEqual(cfg_path.stat().st_ino, cfg_inode_before)
            self.assertEqual(sorted(root.glob("stack.toml.bak.*")), backups_before)

    def test_migrate_generates_worker_token_when_strict_and_no_legacy_file(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg = _populated_config(root)
            cfg["site"]["worker_token"] = ""
            cfg["local_hosts"] = True
            cfg_path = root / "stack.toml"
            out_dir = root / "generated"
            hosts_path = root / "hosts"
            hosts_path.write_text("127.0.0.1 localhost\n", encoding="utf-8")
            save_config(cfg_path, cfg)

            res = migrate_and_render(cfg_path, out_dir, hosts_path=hosts_path)
            self.assertEqual(res.status, "migrated")
            self.assertTrue(res.hosts_updated)
            self.assertIn("generated missing site.worker_token", res.changes)

            migrated = load_config(cfg_path)
            tok = migrated["site"]["worker_token"]
            self.assertEqual(len(tok), 64)
            self.assertTrue(all(c in "0123456789abcdef" for c in tok))
            self.assertIn("127.0.0.1 chobits.example.com id.example.com", hosts_path.read_text(encoding="utf-8"))

            # Idempotent hosts sync on second call.
            res2 = migrate_and_render(cfg_path, out_dir, hosts_path=hosts_path)
            self.assertEqual(res2.status, "unchanged")
            self.assertFalse(res2.hosts_updated)

    def test_migrate_incomplete_config_preserves_existing_generated_files(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg_path = root / "stack.toml"
            out_dir = root / "generated"
            out_dir.mkdir(parents=True)
            sentinel = out_dir / "chobits.json"
            sentinel.write_text('{"keep":"me"}\n', encoding="utf-8")

            cfg_path.write_text('domain = ""\nidp_domain = ""\n', encoding="utf-8")

            runner = CliRunner()
            res = runner.invoke(
                cli,
                ["--config", str(cfg_path), "--output-dir", str(out_dir), "migrate", "--no-sync-hosts"],
            )
            self.assertEqual(res.exit_code, 0, res.output)
            self.assertIn("Skipped rendering", res.output)
            self.assertEqual(sentinel.read_text(encoding="utf-8"), '{"keep":"me"}\n')
            # Worker token must not be prematurely generated on an unconfigured stub.
            self.assertEqual(load_config(cfg_path)["site"]["worker_token"], "")

            strict_res = runner.invoke(
                cli,
                ["--config", str(cfg_path), "--output-dir", str(out_dir), "migrate", "--strict"],
            )
            self.assertNotEqual(strict_res.exit_code, 0)

    def test_migrate_corrupt_or_invalid_config_aborts_without_modifying_files(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg_path = root / "stack.toml"
            out_dir = root / "generated"
            out_dir.mkdir(parents=True)
            sentinel = out_dir / "Caddyfile"
            sentinel.write_text("# existing valid caddyfile\n", encoding="utf-8")

            # 1. Corrupt TOML
            bad_toml = "domain = [unclosed\n"
            cfg_path.write_text(bad_toml, encoding="utf-8")
            with self.assertRaises(MigrationError):
                migrate_and_render(cfg_path, out_dir, sync_hosts=False)
            self.assertEqual(cfg_path.read_text(encoding="utf-8"), bad_toml)
            self.assertEqual(sentinel.read_text(encoding="utf-8"), "# existing valid caddyfile\n")
            self.assertEqual(list(root.glob("stack.toml.bak.*")), [])

            # 2. Schema-invalid port
            bad_port = '[caddy]\nhttps_port = 99999\n'
            cfg_path.write_text(bad_port, encoding="utf-8")
            runner = CliRunner()
            res = runner.invoke(
                cli,
                ["--config", str(cfg_path), "--output-dir", str(out_dir), "migrate", "--no-sync-hosts"],
            )
            self.assertNotEqual(res.exit_code, 0)
            self.assertEqual(cfg_path.read_text(encoding="utf-8"), bad_port)
            self.assertEqual(sentinel.read_text(encoding="utf-8"), "# existing valid caddyfile\n")
            self.assertEqual(list(root.glob("stack.toml.bak.*")), [])

    def test_migrate_dry_run_and_no_render_flags(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg = _populated_config(root)
            cfg["site"]["worker_token"] = ""
            cfg_path = root / "stack.toml"
            out_dir = root / "generated"
            save_config(cfg_path, cfg)
            before = cfg_path.read_text(encoding="utf-8")

            runner = CliRunner()
            dry_res = runner.invoke(
                cli,
                ["--config", str(cfg_path), "--output-dir", str(out_dir), "migrate", "--dry-run", "--no-sync-hosts"],
            )
            self.assertEqual(dry_res.exit_code, 0, dry_res.output)
            self.assertIn("[dry-run]", dry_res.output)
            self.assertEqual(cfg_path.read_text(encoding="utf-8"), before)
            self.assertFalse(out_dir.exists())
            self.assertEqual(list(root.glob("stack.toml.bak.*")), [])

            no_render_res = runner.invoke(
                cli,
                ["--config", str(cfg_path), "--output-dir", str(out_dir), "migrate", "--no-render", "--no-sync-hosts"],
            )
            self.assertEqual(no_render_res.exit_code, 0, no_render_res.output)
            self.assertTrue(len(load_config(cfg_path)["site"]["worker_token"]) == 64)
            self.assertFalse(out_dir.exists())

    def test_migrate_handles_writable_and_readonly_symlinks(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)

            # 1. Writable symlink (impermanence-style)
            persist_dir = root / "persist"
            etc_dir = root / "etc"
            out_dir = root / "generated"
            persist_dir.mkdir()
            etc_dir.mkdir()
            cfg = _populated_config(root)
            cfg_target = persist_dir / "stack.toml"
            save_config(cfg_target, cfg)
            cfg_target.write_text(
                'obsolete_key = "drop-me"\n' + cfg_target.read_text(encoding="utf-8"),
                encoding="utf-8",
            )
            os.chmod(cfg_target, 0o644)
            cfg_link = etc_dir / "stack.toml"
            cfg_link.symlink_to(cfg_target)

            res = migrate_and_render(cfg_link, out_dir, sync_hosts=False)
            self.assertEqual(res.status, "migrated")
            self.assertTrue(res.config_changed)
            self.assertTrue(cfg_link.is_symlink())
            self.assertEqual(cfg_link.resolve(), cfg_target.resolve())
            self.assertEqual(cfg_target.stat().st_mode & 0o777, 0o600)
            self.assertNotIn("obsolete_key", cfg_target.read_text(encoding="utf-8"))
            self.assertNotIn("obsolete_key", load_config(cfg_target))
            self.assertEqual(len(list(persist_dir.glob("stack.toml.bak.*"))), 1)
            self.assertTrue((out_dir / "chobits.json").is_file())

            # 2. Read-only symlink (declarative /nix/store-style)
            store_dir = root / "store"
            etc_ro_dir = root / "etc_ro"
            out_dir_ro = root / "generated_ro"
            store_dir.mkdir()
            etc_ro_dir.mkdir()
            ro_target = store_dir / "stack.toml"
            save_config(ro_target, _populated_config(root))
            ro_text = 'obsolete_ro_key = "drop-in-memory"\n' + ro_target.read_text(encoding="utf-8")
            ro_target.write_text(ro_text, encoding="utf-8")
            os.chmod(ro_target, 0o444)
            ro_link = etc_ro_dir / "stack.toml"
            ro_link.symlink_to(ro_target)

            ro_res = migrate_and_render(ro_link, out_dir_ro, sync_hosts=False)
            self.assertEqual(ro_res.status, "rendered")
            self.assertFalse(ro_res.config_changed)
            self.assertIsNone(ro_res.backup_path)
            self.assertTrue(any("read-only" in w for w in ro_res.warnings), ro_res.warnings)
            self.assertTrue(ro_link.is_symlink())
            self.assertEqual(ro_target.read_text(encoding="utf-8"), ro_text)
            self.assertTrue((out_dir_ro / "chobits.json").is_file())

            ro_res2 = migrate_and_render(ro_link, out_dir_ro, sync_hosts=False)
            self.assertEqual(ro_res2.status, "unchanged")
            self.assertEqual(ro_res2.rendered_files, [])

    def test_remote_kanidm_mode_renders_probes_and_skips_local_kanidm(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg = _populated_config(root)
            out_dir = root / "generated"

            # First render in local Kanidm mode so kanidm.toml & kanidm-provision.json exist on disk
            local_written = render_stack(cfg, out_dir)
            self.assertIn("kanidm.toml", local_written)
            self.assertTrue((out_dir / "kanidm.toml").is_file())
            self.assertTrue((out_dir / "kanidm-provision.json").is_file())

            # Switch to kanidm.use_remote = True (Canary / Fleet node sharing Prod Kanidm)
            cfg = set_dotted(cfg, "kanidm.use_remote", "true")
            cfg = set_dotted(cfg, "kanidm.oauth2_client_id", "chobits-canary")
            cfg["domain"] = "canary.chobits.example.com"
            cfg["local_hosts"] = True

            remote_written = render_stack(cfg, out_dir)
            self.assertEqual(
                set(remote_written.keys()),
                {"chobits.json", "oauth2-proxy.cfg", "Caddyfile", "acme.env"},
            )
            # Stale local Kanidm files are removed so ConditionPathExists keeps chobits-kanidm inactive
            self.assertFalse((out_dir / "kanidm.toml").exists())
            self.assertFalse((out_dir / "kanidm-provision.json").exists())

            caddy_text = (out_dir / "Caddyfile").read_text(encoding="utf-8")
            self.assertIn("https://canary.chobits.example.com {", caddy_text)
            self.assertNotIn("https://id.example.com {", caddy_text)
            self.assertIn(
                'header_up X-Auth-Issuer "https://id.example.com/oauth2/openid/chobits-canary"',
                caddy_text,
            )

            acme_text = (out_dir / "acme.env").read_text(encoding="utf-8")
            self.assertIn("CHOBITS_ACME_DOMAINS=canary.chobits.example.com", acme_text)
            self.assertNotIn("id.example.com", acme_text)

            hosts_file = root / "hosts"
            self.assertTrue(sync_local_hosts(cfg, hosts_path=hosts_file))
            hosts_text = hosts_file.read_text(encoding="utf-8")
            self.assertIn("127.0.0.1 canary.chobits.example.com", hosts_text)
            self.assertNotIn("id.example.com", hosts_text)

            # Verify `chobitsctl up` fails clearly if OAUTH2_PROXY_CLIENT_SECRET is missing,
            # and succeeds without touching chobits-kanidm.service once secret is provided.
            cfg_path = root / "stack.toml"
            save_config(cfg_path, cfg)
            runner = CliRunner()

            # Cert present for domain ONLY (idp_domain cert is NOT required when use_remote=True)
            certs_dir = Path(cfg["acme"]["cert_dir"]) / "certificates"
            certs_dir.mkdir(parents=True, exist_ok=True)
            (certs_dir / "canary.chobits.example.com.crt").write_text("crt", encoding="utf-8")
            (certs_dir / "canary.chobits.example.com.key").write_text("key", encoding="utf-8")

            with (
                mock.patch("chobitsctl.cli.sync_local_hosts", return_value=False),
                mock.patch("chobitsctl.cli.socket.getaddrinfo", return_value=[]),
                mock.patch("chobitsctl.cli.subprocess.run", return_value=mock.Mock(returncode=0)) as run_mock,
            ):
                missing_sec = runner.invoke(
                    cli, ["--config", str(cfg_path), "--output-dir", str(out_dir), "up"]
                )
            self.assertNotEqual(missing_sec.exit_code, 0)
            self.assertIn("OAUTH2_PROXY_CLIENT_SECRET is missing", missing_sec.output)

            secrets_path = Path(cfg["oauth2_proxy"]["secrets_file"])
            secrets_path.parent.mkdir(parents=True, exist_ok=True)
            secrets_path.write_text(
                "OAUTH2_PROXY_COOKIE_SECRET=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n"
                "OAUTH2_PROXY_CLIENT_SECRET=remote-prod-kanidm-secret\n",
                encoding="utf-8",
            )
            os.chmod(secrets_path, 0o600)

            with (
                mock.patch("chobitsctl.cli.sync_local_hosts", return_value=False),
                mock.patch("chobitsctl.cli.socket.getaddrinfo", return_value=[]),
                mock.patch("chobitsctl.cli._bootstrap_kanidm") as boot_mock,
                mock.patch("chobitsctl.cli.subprocess.run", return_value=mock.Mock(returncode=0)) as run_mock,
            ):
                up_res = runner.invoke(
                    cli, ["--config", str(cfg_path), "--output-dir", str(out_dir), "up"]
                )
            self.assertEqual(up_res.exit_code, 0, up_res.output)
            boot_mock.assert_not_called()
            self.assertEqual(
                [call.args[0] for call in run_mock.call_args_list],
                [
                    ["systemctl", "start", "chobits-caddy.service", "chobits-acme.timer"],
                    ["systemctl", "start", "chobits-oauth2-proxy.service", "chobits.service"],
                ],
            )
            # Loopback Kanidm cert was never created
            self.assertFalse(Path(cfg["kanidm"]["tls_chain"]).exists())

            # Verify `chobitsctl status --json` probes remote OIDC discovery endpoint
            oidc_srv = http.server.HTTPServer(("127.0.0.1", 0), _OkHandler)
            tcp_srv = http.server.HTTPServer(("127.0.0.1", 0), _OkHandler)
            o2p_srv = http.server.HTTPServer(("127.0.0.1", 0), _OkHandler)
            sock_dir = root / "run" / "proxy"
            sock_dir.mkdir(parents=True, exist_ok=True)
            unix_srv = _UnixServer(str(sock_dir / "http.sock"), _OkHandler)
            for srv in (oidc_srv, tcp_srv, o2p_srv, unix_srv):
                threading.Thread(target=srv.serve_forever, daemon=True).start()
            try:
                cfg["caddy"]["enabled"] = False
                cfg["kanidm"]["origin"] = f"http://127.0.0.1:{oidc_srv.server_port}"
                cfg["site"]["listen_addr"] = f"127.0.0.1:{tcp_srv.server_port}"
                cfg["oauth2_proxy"]["http_address"] = f"127.0.0.1:{o2p_srv.server_port}"
                save_config(cfg_path, cfg)

                with (
                    mock.patch("chobitsctl.cli._systemd_unit_state", return_value=("active", "running")),
                    mock.patch("chobitsctl.cli._check_udp53_interception", return_value=(False, "ok")),
                ):
                    st_res = runner.invoke(cli, ["--config", str(cfg_path), "status", "--json"])
                self.assertEqual(st_res.exit_code, 0, st_res.output)
                report = json.loads(st_res.output)
                self.assertTrue(report["healthy"])
                by_name = {c["name"]: c for c in report["components"]}
                self.assertEqual(by_name["kanidm"]["unit"], "remote")
                self.assertTrue(by_name["kanidm"]["healthy"])
                self.assertIn("/.well-known/openid-configuration -> 200", by_name["kanidm"]["detail"])
            finally:
                for srv in (oidc_srv, tcp_srv, o2p_srv, unix_srv):
                    srv.shutdown()
                    srv.server_close()

    def test_stack_preparation_replaces_old_trust_and_rejects_invalid_config(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            stack = root / "stack.toml"
            out = root / "generated"
            cfg = default_config()
            site = cfg["site"]
            site.update(proxy_listen_addr="127.0.0.1:8789", trusted_proxies=["127.0.0.1"])
            save_config(stack, cfg)
            runner = CliRunner()
            args = ["--mode", "app", "--config", str(stack), "--output-dir", str(out), "runtime-config", "--prepare"]
            generated = out / "chobits.json"

            def trust():
                return json.loads(generated.read_text())["site"]["http"]["trusted_proxies"]

            self.assertEqual(runner.invoke(cli, args).exit_code, 0)
            self.assertEqual(trust(), ["127.0.0.1"])
            site["trusted_proxies"] = []
            site["extra_config"] = {"http": {"trusted_proxies": ["127.0.0.1"]}}
            save_config(stack, cfg)
            self.assertEqual(runner.invoke(cli, args).exit_code, 0)
            self.assertEqual(trust(), [])
            site.update(proxy_listen_addr="", enable_proxy_socket=False)
            save_config(stack, cfg)
            self.assertNotEqual(runner.invoke(cli, args).exit_code, 0)

    def test_service_and_status_use_same_config_and_skip_inactive_stack(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            stack = root / "stack.toml"
            stack.write_text("invalid [")
            native = root / "config.toml"
            native.write_text('[site.http]\nlisten_addr = "127.0.0.1:18800"\nenable_proxy_socket = false\n')
            explicit = root / "other.json"
            explicit.write_text(json.dumps({"site": {"http": {
                "listen_addr": "127.0.0.1:18801", "enable_proxy_socket": False,
            }}}))
            runner = CliRunner()
            args = ["--mode", "app", "--config", str(stack), "--output-dir", str(root / "gen")]
            with (
                mock.patch("chobitsctl.cli._systemd_unit_state", return_value=("active", "running")),
                mock.patch("chobitsctl.cli._probe_http_ready_or_health", return_value=(True, "ok")) as probe,
            ):
                for source, port in [(native, 18800), (explicit, 18801)]:
                    env = {"CHOBITS_CONFIG_FILE": str(source) if source == explicit else ""}
                    res = runner.invoke(cli, args + ["runtime-config", "--prepare"], env=env)
                    self.assertEqual(res.exit_code, 0, res.output)
                    self.assertEqual(res.output.strip(), str(source))
                    res = runner.invoke(cli, args + ["status", "--json"], env=env)
                    self.assertEqual(res.exit_code, 0, res.output)
                    probe.assert_called_with("127.0.0.1", port)
                (root / "chobits.env").write_text(
                    f'CHOBITS_CONFIG_FILE="{explicit}"\nCHOBITS_LISTEN_ADDR=127.0.0.1:18802\n'
                )
                res = runner.invoke(cli, args + ["status", "--json"], env={"CHOBITS_CONFIG_FILE": None})
                self.assertEqual(res.exit_code, 0, res.output)
                probe.assert_called_with("127.0.0.1", 18802)
                explicit.write_text("{invalid")
                res = runner.invoke(cli, args + ["status"], env={"CHOBITS_CONFIG_FILE": str(explicit)})
                self.assertNotEqual(res.exit_code, 0)
                self.assertIn("Cannot load Chobits configuration", res.output)
            self.assertEqual(stack.read_text(), "invalid [")
            self.assertFalse((root / "gen").exists())

    def test_app_only_config_validation_migration_status_and_lifecycle(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg_path = root / "stack.toml"
            out_dir = root / "generated"
            state_dir = root / "state"
            state_dir.mkdir(parents=True)

            # 1. Default `chobitsctl configure` runs in app-only mode without domain/ACME/Kanidm prompts.
            runner = CliRunner()
            app_stdin = "\n".join(
                [
                    "example-site",
                    "127.0.0.1:8787",
                    "0.0.0.0:8789",
                    "10.233.1.1/32, 127.0.0.1",
                    "n",  # disable unix proxy socket
                    "y",  # render chobits.json
                ]
            ) + "\n"
            conf_res = runner.invoke(
                cli,
                ["--config", str(cfg_path), "--output-dir", str(out_dir), "configure"],
                input=app_stdin,
            )
            self.assertEqual(conf_res.exit_code, 0, conf_res.output)
            saved = load_config(cfg_path)
            self.assertEqual(saved["mode"], "app")
            self.assertEqual(saved["site"]["id"], "example-site")
            self.assertEqual(saved["site"]["proxy_listen_addr"], "0.0.0.0:8789")
            self.assertEqual(saved["site"]["trusted_proxies"], ["10.233.1.1/32", "127.0.0.1"])
            self.assertFalse(saved["site"]["enable_proxy_socket"])
            self.assertEqual(len(saved["site"]["worker_token"]), 64)

            # Only chobits.json is rendered in app-only mode (no Caddyfile, kanidm.toml, oauth2-proxy.cfg, acme.env).
            self.assertEqual([p.name for p in out_dir.iterdir()], ["chobits.json"])
            rendered = json.loads((out_dir / "chobits.json").read_text(encoding="utf-8"))
            self.assertEqual(rendered["site"]["http"]["proxy_listen_addr"], "0.0.0.0:8789")
            self.assertEqual(rendered["site"]["http"]["trusted_proxies"], ["10.233.1.1/32", "127.0.0.1"])
            self.assertFalse(rendered["site"]["http"]["enable_proxy_socket"])

            # An empty allowlist denies all peers. Collisions and invalid CIDRs are errors.
            bad_collide = load_config(cfg_path)
            bad_collide["site"]["proxy_listen_addr"] = "0.0.0.0:8787"
            self.assertTrue(any("collides" in e for e in validate_config(bad_collide, strict=True)))

            deny_all = load_config(cfg_path)
            deny_all["site"]["trusted_proxies"] = []
            self.assertEqual(validate_config(deny_all, strict=True), [])

            bad_cidr = load_config(cfg_path)
            bad_cidr["site"]["trusted_proxies"] = ["10.233.1.1/99"]
            self.assertTrue(any("trusted_proxies" in e for e in validate_config(bad_cidr, strict=False)))

            # 2. Safe migration from a legacy standalone bundled container into app-only mode (`--mode app`):
            #    preserves site settings & worker_token, backs up stack.toml, and deletes stale bundled files.
            legacy_out = root / "legacy-generated"
            legacy_cfg = _populated_config(root)
            legacy_path = root / "legacy-stack.toml"
            save_config(legacy_path, legacy_cfg)
            render_stack(legacy_cfg, legacy_out)
            self.assertTrue((legacy_out / "Caddyfile").is_file())
            self.assertTrue((legacy_out / "kanidm.toml").is_file())
            self.assertTrue((legacy_out / "oauth2-proxy.cfg").is_file())

            mig_res = runner.invoke(
                cli,
                ["--mode", "app", "--config", str(legacy_path), "--output-dir", str(legacy_out), "migrate"],
            )
            self.assertEqual(mig_res.exit_code, 0, mig_res.output)
            self.assertEqual([p.name for p in legacy_out.iterdir()], ["chobits.json"])
            self.assertEqual(len(list(root.glob("legacy-stack.toml.bak.*"))), 1)
            self.assertEqual(load_config(legacy_path)["mode"], "app")

            # 3. App-only `status` succeeds with ONLY `chobits` binary + chobits.service (even when
            #    configured purely via native `config.toml` + `worker_token_file` without `stack.toml`).
            wk_srv = http.server.HTTPServer(("127.0.0.1", 0), _OkHandler)
            px_srv = http.server.HTTPServer(("127.0.0.1", 0), _OkHandler)
            for srv in (wk_srv, px_srv):
                threading.Thread(target=srv.serve_forever, daemon=True).start()
            try:
                native_dir = root / "etc-chobits"
                native_dir.mkdir(parents=True)
                tok_file = native_dir / "worker-token"
                tok_file.write_text("c" * 64 + "\n", encoding="utf-8")
                (native_dir / "config.toml").write_text(
                    f"""\
[site]
id = "native-app"
state_dir = "{state_dir}"
runtime_dir = "{root / 'run'}"

[site.http]
listen_addr = "127.0.0.1:{wk_srv.server_port}"
proxy_listen_addr = "127.0.0.1:{px_srv.server_port}"
trusted_proxies = ["127.0.0.1"]
enable_proxy_socket = false

[worker]
token_file = "{tok_file}"
""",
                    encoding="utf-8",
                )

                def only_chobits_which(name: str) -> str | None:
                    return "/run/current-system/sw/bin/chobits" if name == "chobits" else None

                with (
                    mock.patch("chobitsctl.cli._systemd_unit_state", return_value=("active", "running")),
                    mock.patch("chobitsctl.cli.shutil.which", side_effect=only_chobits_which),
                ):
                    st = runner.invoke(
                        cli,
                        ["--config", str(native_dir / "stack.toml"), "status", "--json"],
                    )
                self.assertEqual(st.exit_code, 0, st.output)
                report = json.loads(st.output)
                self.assertEqual(report["mode"], "app")
                self.assertTrue(report["healthy"])
                self.assertEqual([c["name"] for c in report["components"]], ["chobits"])
                self.assertTrue(all(chk["ok"] for chk in report["checks"]), report["checks"])

                # Lifecycle commands in app-only mode touch only `chobits.service`, and standalone-only
                # commands fail with a clear explanation.
                with mock.patch("chobitsctl.cli.subprocess.run", return_value=mock.Mock(returncode=0)) as sub_mock:
                    self.assertEqual(
                        runner.invoke(cli, ["--config", str(cfg_path), "--output-dir", str(out_dir), "up"]).exit_code,
                        0,
                    )
                    self.assertEqual(
                        runner.invoke(cli, ["--config", str(cfg_path), "--output-dir", str(out_dir), "restart"]).exit_code,
                        0,
                    )
                    self.assertEqual(
                        runner.invoke(cli, ["--config", str(cfg_path), "--output-dir", str(out_dir), "down"]).exit_code,
                        0,
                    )
                self.assertEqual(
                    [c.args[0] for c in sub_mock.call_args_list],
                    [
                        ["systemctl", "start", "chobits.service"],
                        ["systemctl", "restart", "chobits.service"],
                        ["systemctl", "stop", "chobits.service"],
                    ],
                )
                acme_err = runner.invoke(cli, ["--config", str(cfg_path), "acme-renew"])
                self.assertNotEqual(acme_err.exit_code, 0)
                self.assertIn("standalone mode", acme_err.output)
            finally:
                for srv in (wk_srv, px_srv):
                    srv.shutdown()
                    srv.server_close()

    def test_app_mode_external_credential_precedence_and_no_token_generation(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            state_dir = root / "state"
            state_dir.mkdir(parents=True)
            # Plant a legacy state_dir worker-token as well to verify app-mode migrate neither
            # imports it nor generates an inline token!
            legacy_cred = state_dir / "credentials" / "worker-token"
            legacy_cred.parent.mkdir(parents=True)
            legacy_cred.write_text("dummy-legacy-state-token\n", encoding="utf-8")

            ext_tok_file = root / "external-worker-token"
            ext_tok_file.write_text("dummy-external-file-token\n", encoding="utf-8")

            stack_dir = root / "stack-mode"
            stack_dir.mkdir()
            stack_toml = stack_dir / "stack.toml"
            out_dir = stack_dir / "generated"
            stack_toml.write_text(
                f"""\
[site]
id = "app-ext"
state_dir = "{state_dir}"
runtime_dir = "{root / 'run'}"
enable_proxy_socket = false
proxy_listen_addr = "127.0.0.1:18789"
trusted_proxies = ["127.0.0.1"]
""",
                encoding="utf-8",
            )

            runner = CliRunner()
            # 1. App-mode `chobitsctl migrate` with CHOBITS_WORKER_TOKEN_FILE MUST NOT generate
            #    or import an inline `worker_token` into stack.toml or chobits.json, and MUST NOT
            #    print any dummy secret.
            mig = runner.invoke(
                cli,
                ["--config", str(stack_toml), "--output-dir", str(out_dir), "migrate"],
                env={"CHOBITS_WORKER_TOKEN_FILE": str(ext_tok_file)},
            )
            self.assertEqual(mig.exit_code, 0, mig.output)
            self.assertNotIn("dummy-external-file-token", mig.output)
            self.assertNotIn("dummy-legacy-state-token", mig.output)
            migrated_cfg = load_config(stack_toml)
            self.assertEqual(migrated_cfg["mode"], "app")
            self.assertEqual(migrated_cfg["site"]["worker_token"], "")
            rendered_doc = json.loads((out_dir / "chobits.json").read_text(encoding="utf-8"))
            self.assertNotIn("worker", rendered_doc)

            # 2. Verify `status` agrees identically on precedence across BOTH `stack.toml` mode
            #    AND native `config.toml` mode, even when a stale inline token exists in config!
            wk_srv = http.server.HTTPServer(("127.0.0.1", 0), _OkHandler)
            px_srv = http.server.HTTPServer(("127.0.0.1", 0), _OkHandler)
            for srv in (wk_srv, px_srv):
                threading.Thread(target=srv.serve_forever, daemon=True).start()
            try:
                stale_inline = "dummy-stale-inline-secret"
                stack_with_stale = load_config(stack_toml)
                stack_with_stale["site"]["listen_addr"] = f"127.0.0.1:{wk_srv.server_port}"
                stack_with_stale["site"]["proxy_listen_addr"] = f"127.0.0.1:{px_srv.server_port}"
                stack_with_stale["site"]["worker_token"] = stale_inline
                save_config(stack_toml, stack_with_stale)

                native_dir = root / "native-mode"
                native_dir.mkdir()
                (native_dir / "config.toml").write_text(
                    f"""\
[site]
id = "app-ext"
state_dir = "{state_dir}"
runtime_dir = "{root / 'run'}"

[site.http]
listen_addr = "127.0.0.1:{wk_srv.server_port}"
proxy_listen_addr = "127.0.0.1:{px_srv.server_port}"
trusted_proxies = ["127.0.0.1"]
enable_proxy_socket = false

[worker]
token = "{stale_inline}"
""",
                    encoding="utf-8",
                )

                def only_chobits_which(name: str) -> str | None:
                    return "/run/current-system/sw/bin/chobits" if name == "chobits" else None

                missing_file = root / "missing-rotated-token"
                with (
                    mock.patch("chobitsctl.cli._systemd_unit_state", return_value=("active", "running")),
                    mock.patch("chobitsctl.cli.shutil.which", side_effect=only_chobits_which),
                ):
                    for mode_label, cfg_arg in (
                        ("stack", stack_toml),
                        ("native", native_dir / "stack.toml"),
                    ):
                        # Valid CHOBITS_WORKER_TOKEN_FILE -> token check passes, zero secrets printed
                        ok_st = runner.invoke(
                            cli,
                            ["--config", str(cfg_arg), "status", "--json"],
                            env={"CHOBITS_WORKER_TOKEN_FILE": str(ext_tok_file)},
                        )
                        self.assertEqual(ok_st.exit_code, 0, f"{mode_label}: {ok_st.output}")
                        self.assertNotIn("dummy-external-file-token", ok_st.output)
                        self.assertNotIn(stale_inline, ok_st.output)
                        ok_rep = json.loads(ok_st.output)
                        self.assertTrue(
                            all(c["ok"] for c in ok_rep["checks"]),
                            f"{mode_label}: {ok_rep['checks']}",
                        )

                        # Missing CHOBITS_WORKER_TOKEN_FILE MUST NOT fall back to stale inline token!
                        bad_st = runner.invoke(
                            cli,
                            ["--config", str(cfg_arg), "status", "--json"],
                            env={"CHOBITS_WORKER_TOKEN_FILE": str(missing_file)},
                        )
                        self.assertEqual(bad_st.exit_code, 0, f"{mode_label}: {bad_st.output}")
                        self.assertNotIn(stale_inline, bad_st.output)
                        bad_rep = json.loads(bad_st.output)
                        tok_checks = [
                            c for c in bad_rep["checks"] if "CHOBITS_WORKER_TOKEN_FILE" in c["message"]
                        ]
                        self.assertEqual(len(tok_checks), 1, f"{mode_label}: {bad_rep['checks']}")
                        self.assertFalse(tok_checks[0]["ok"])

                # Setting `site.worker_token` redacts the secret on stdout.
                set_res = runner.invoke(
                    cli,
                    ["--config", str(stack_toml), "set", "site.worker_token", "dummy-set-secret"],
                )
                self.assertEqual(set_res.exit_code, 0, set_res.output)
                self.assertNotIn("dummy-set-secret", set_res.output)
                self.assertIn("<redacted>", set_res.output)
            finally:
                for srv in (wk_srv, px_srv):
                    srv.shutdown()
                    srv.server_close()


if __name__ == "__main__":
    unittest.main()
