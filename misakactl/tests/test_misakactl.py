"""Unit tests for misakactl schema, renderer, token writer, and status checks."""

from __future__ import annotations

import http.server
import json
import os
import socket
import socketserver
import tempfile
import threading
import tomllib
import unittest
from pathlib import Path
from unittest import mock

from click.testing import CliRunner

from misakactl.cli import cli
from misakactl.render import render_stack
from misakactl.schema import (
    default_config,
    get_dotted,
    load_config,
    save_config,
    set_dotted,
    validate_config,
)


def _populated_config(root: Path) -> dict:
    cfg = default_config()
    cfg["domain"] = "misakas.example.com"
    cfg["idp_domain"] = "id.example.com"
    cfg["site"]["id"] = "site-a"
    cfg["site"]["state_dir"] = str(root / "state")
    cfg["site"]["runtime_dir"] = str(root / "run")
    cfg["site"]["workspaces_dir"] = str(root / "workspaces")
    cfg["site"]["admins"] = ["oidc:https://id.example.com/oauth2/openid/misakas|uuid-1"]
    cfg["acme"]["email"] = "admin@example.com"
    cfg["acme"]["provider"] = "cloudflare"
    cfg["acme"]["token_env_var"] = "CF_DNS_API_TOKEN"
    cfg["acme"]["token_file"] = str(root / "creds" / "dns-token")
    cfg["acme"]["cert_dir"] = str(root / "acme")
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


class MisakactlTests(unittest.TestCase):
    def test_defaults_validate_non_strict_and_fail_strict(self) -> None:
        cfg = default_config()
        self.assertEqual(validate_config(cfg, strict=False), [])
        strict_errors = validate_config(cfg, strict=True)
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

    def test_set_dns_token_stdin_sets_0700_dir_and_0600_file_without_echo(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg_path = root / "stack.toml"
            token_path = root / "creds" / "dns-token"
            runner = CliRunner()
            res = runner.invoke(
                cli,
                [
                    "--config",
                    str(cfg_path),
                    "set-dns-token",
                    "--provider",
                    "cloudflare",
                    "--env-var",
                    "CF_DNS_API_TOKEN",
                    "--token-file",
                    str(token_path),
                    "--stdin",
                ],
                input="  super-secret-dns-token \n",
            )
            self.assertEqual(res.exit_code, 0, res.output)
            self.assertNotIn("super-secret-dns-token", res.output)
            self.assertEqual(token_path.read_text(encoding="utf-8"), "super-secret-dns-token\n")
            self.assertEqual(token_path.parent.stat().st_mode & 0o777, 0o700)
            self.assertEqual(token_path.stat().st_mode & 0o777, 0o600)
            loaded = load_config(cfg_path)
            self.assertEqual(loaded["acme"]["provider"], "cloudflare")
            self.assertEqual(loaded["acme"]["token_env_var"], "CF_DNS_API_TOKEN")

    def test_render_outputs_valid_configs_and_security_headers(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg = _populated_config(root)
            out_dir = root / "generated"
            written = render_stack(cfg, out_dir)
            self.assertEqual(
                set(written.keys()),
                {"misakas.json", "kanidm.toml", "oauth2-proxy.cfg", "Caddyfile", "acme.env"},
            )

            misakas_doc = json.loads(written["misakas.json"].read_text(encoding="utf-8"))
            self.assertEqual(misakas_doc["site"]["id"], "site-a")
            self.assertEqual(
                misakas_doc["site"]["http"]["proxy_socket"],
                str(root / "run" / "proxy" / "http.sock"),
            )
            self.assertFalse(misakas_doc["site"]["workers"]["managed"])

            kanidm_doc = tomllib.loads(written["kanidm.toml"].read_text(encoding="utf-8"))
            self.assertEqual(kanidm_doc["domain"], "id.example.com")
            self.assertEqual(kanidm_doc["origin"], "https://id.example.com")

            o2p_text = written["oauth2-proxy.cfg"].read_text(encoding="utf-8")
            self.assertIn('code_challenge_method = "S256"', o2p_text)
            self.assertIn("cookie_secure = true", o2p_text)

            caddy_text = written["Caddyfile"].read_text(encoding="utf-8")
            self.assertIn("request_header -x-misakas-*", caddy_text)
            self.assertIn("request_header -x-auth-*", caddy_text)
            self.assertIn("flush_interval -1", caddy_text)
            self.assertIn(f"reverse_proxy unix/{root / 'run' / 'proxy' / 'http.sock'}", caddy_text)
            self.assertIn(f"tls {root / 'acme' / 'certificates' / 'misakas.example.com.crt'}", caddy_text)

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
                    mock.patch("misakactl.cli._systemd_unit_state", return_value=("active", "running")),
                ):
                    res = runner.invoke(cli, ["--config", str(cfg_path), "status", "--json"])

                self.assertEqual(res.exit_code, 0, res.output)
                report = json.loads(res.output)
                self.assertTrue(report["healthy"])
                by_name = {c["name"]: c for c in report["components"]}
                self.assertTrue(by_name["kanidm"]["healthy"])
                self.assertTrue(by_name["oauth2-proxy"]["healthy"])
                self.assertTrue(by_name["misakas"]["healthy"])
                self.assertFalse(by_name["caddy"]["enabled"])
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
                mock.patch("misakactl.cli._prepare_runtime_credentials"),
                mock.patch(
                    "misakactl.cli.subprocess.run",
                    return_value=mock.Mock(returncode=0),
                ) as run_mock,
            ):
                res = runner.invoke(
                    cli,
                    ["--config", str(cfg_path), "--output-dir", str(out_dir), "up"],
                )

            self.assertEqual(res.exit_code, 0, res.output)
            self.assertEqual(
                [call.args[0] for call in run_mock.call_args_list],
                [
                    ["systemctl", "start", "misakas-acme.service"],
                    [
                        "systemctl",
                        "start",
                        "misakas-kanidm.service",
                        "misakas-oauth2-proxy.service",
                        "misakas.service",
                        "misakas-caddy.service",
                        "misakas-acme.timer",
                    ],
                ],
            )

            with (
                mock.patch("misakactl.cli._prepare_runtime_credentials"),
                mock.patch(
                    "misakactl.cli.subprocess.run",
                    return_value=mock.Mock(returncode=1),
                ) as fail_mock,
            ):
                fail_res = runner.invoke(
                    cli,
                    ["--config", str(cfg_path), "--output-dir", str(out_dir), "up"],
                )

            self.assertNotEqual(fail_res.exit_code, 0)
            self.assertIn("journalctl -u misakas-acme", fail_res.output)
            self.assertEqual(
                [call.args[0] for call in fail_mock.call_args_list],
                [["systemctl", "start", "misakas-acme.service"]],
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
            for host in ("misakas.example.com", "id.example.com"):
                (certs_dir / f"{host}.crt").write_text("crt", encoding="utf-8")
                (certs_dir / f"{host}.key").write_text("key", encoding="utf-8")

            runner = CliRunner()
            with (
                mock.patch("misakactl.cli._prepare_runtime_credentials"),
                mock.patch(
                    "misakactl.cli.subprocess.run",
                    return_value=mock.Mock(returncode=0),
                ) as run_mock,
            ):
                res = runner.invoke(
                    cli,
                    ["--config", str(cfg_path), "--output-dir", str(out_dir), "up"],
                )

            self.assertEqual(res.exit_code, 0, res.output)
            self.assertEqual(
                [call.args[0] for call in run_mock.call_args_list],
                [
                    [
                        "systemctl",
                        "start",
                        "misakas-kanidm.service",
                        "misakas-oauth2-proxy.service",
                        "misakas.service",
                        "misakas-caddy.service",
                        "misakas-acme.timer",
                    ],
                ],
            )


if __name__ == "__main__":
    unittest.main()
