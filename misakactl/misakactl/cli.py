"""Command-line interface for `misakactl`."""

from __future__ import annotations

import getpass
import grp
import http.client
import json
import os
import secrets
import shutil
import socket
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import click

from .render import lego_cert_paths, render_stack
from .schema import (
    atomic_write_text,
    get_dotted,
    load_config,
    save_config,
    set_dotted,
    validate_config,
)

DEFAULT_CONFIG_PATH = Path("/etc/misakas/stack.toml")
DEFAULT_OUTPUT_DIR = Path("/etc/misakas/generated")
SYSTEMD_UNITS = {
    "kanidm": "misakas-kanidm.service",
    "oauth2-proxy": "misakas-oauth2-proxy.service",
    "misakas": "misakas.service",
    "caddy": "misakas-caddy.service",
}


class _UnixHTTPConnection(http.client.HTTPConnection):
    def __init__(self, socket_path: str, timeout: float = 2.0) -> None:
        super().__init__("localhost", timeout=timeout)
        self._socket_path = socket_path

    def connect(self) -> None:
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(self.timeout)
        sock.connect(self._socket_path)
        self.sock = sock


@dataclass
class _Ctx:
    config_path: Path
    output_dir: Path


def _chgrp_best_effort(path: Path, group_name: str) -> None:
    try:
        gid = grp.getgrnam(group_name).gr_gid
        os.chown(path, -1, gid)
    except (KeyError, PermissionError):
        pass


def _parse_host_port(addr: str) -> tuple[str, int]:
    host, port_str = addr.rsplit(":", 1)
    clean_host = host.strip("[]")
    if clean_host in ("", "0.0.0.0"):
        clean_host = "127.0.0.1"
    elif clean_host == "::":
        clean_host = "::1"
    return clean_host, int(port_str)


def _probe_tcp(host: str, port: int, timeout: float = 1.5) -> tuple[bool, str]:
    try:
        with socket.create_connection((host, port), timeout=timeout):
            return True, f"tcp://{host}:{port} reachable"
    except OSError as exc:
        return False, f"tcp://{host}:{port}: {exc}"


def _probe_http(host: str, port: int, path: str, timeout: float = 2.0) -> tuple[bool, str]:
    conn = http.client.HTTPConnection(host, port, timeout=timeout)
    try:
        conn.request("GET", path)
        resp = conn.getresponse()
        resp.read()
        ok = 200 <= resp.status < 300
        return ok, f"http://{host}:{port}{path} -> {resp.status}"
    except OSError as exc:
        return False, f"http://{host}:{port}{path}: {exc}"
    finally:
        conn.close()


def _probe_unix_http(sock_path: str, path: str, timeout: float = 2.0) -> tuple[bool, str]:
    if not Path(sock_path).exists():
        return False, f"socket missing: {sock_path}"
    conn = _UnixHTTPConnection(sock_path, timeout=timeout)
    try:
        conn.request("GET", path)
        resp = conn.getresponse()
        resp.read()
        ok = 200 <= resp.status < 300
        return ok, f"unix://{sock_path}{path} -> {resp.status}"
    except OSError as exc:
        return False, f"unix://{sock_path}{path}: {exc}"
    finally:
        conn.close()


def _systemd_unit_state(unit: str) -> tuple[str, str]:
    if not shutil.which("systemctl"):
        return "unavailable", "no-systemctl"
    proc = subprocess.run(
        ["systemctl", "show", "-p", "ActiveState,SubState", "--value", unit],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        return "unknown", proc.stderr.strip() or "error"
    lines = [line.strip() for line in proc.stdout.splitlines() if line.strip()]
    active = lines[0] if len(lines) > 0 else "unknown"
    sub = lines[1] if len(lines) > 1 else "unknown"
    return active, sub


def _ensure_kanidm_loopback_cert(cfg: dict[str, Any]) -> None:
    chain = Path(cfg["kanidm"]["tls_chain"])
    key = Path(cfg["kanidm"]["tls_key"])
    if chain.exists() and key.exists():
        return
    chain.parent.mkdir(parents=True, exist_ok=True)
    os.chmod(chain.parent, 0o750)
    _chgrp_best_effort(chain.parent, "kanidm")
    subprocess.run(
        [
            "openssl",
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-days",
            "3650",
            "-nodes",
            "-subj",
            f"/CN={cfg['idp_domain']}",
            "-addext",
            "subjectAltName=DNS:localhost,IP:127.0.0.1",
            "-keyout",
            str(key),
            "-out",
            str(chain),
        ],
        check=True,
        capture_output=True,
        text=True,
    )
    os.chmod(chain, 0o644)
    os.chmod(key, 0o640)
    _chgrp_best_effort(key, "kanidm")


def _ensure_oauth2_cookie_secret(secrets_file: Path) -> None:
    secrets_file.parent.mkdir(parents=True, exist_ok=True)
    os.chmod(secrets_file.parent, 0o700)
    existing = ""
    if secrets_file.exists():
        existing = secrets_file.read_text(encoding="utf-8")
    if "OAUTH2_PROXY_COOKIE_SECRET=" in existing:
        return
    secret = secrets.token_urlsafe(32)[:32]
    prefix = existing if (not existing or existing.endswith("\n")) else existing + "\n"
    atomic_write_text(
        secrets_file,
        f"{prefix}OAUTH2_PROXY_COOKIE_SECRET={secret}\n",
        mode=0o600,
    )


def _write_dns_token(token_file: Path, raw_token: str) -> None:
    cleaned = raw_token.strip()
    if not cleaned:
        raise click.ClickException("DNS API token must not be empty.")
    token_file.parent.mkdir(parents=True, exist_ok=True)
    os.chmod(token_file.parent, 0o700)
    atomic_write_text(token_file, cleaned + "\n", mode=0o600)


def _cert_expiry(crt_path: Path) -> str | None:
    if not crt_path.is_file() or not shutil.which("openssl"):
        return None
    proc = subprocess.run(
        ["openssl", "x509", "-in", str(crt_path), "-noout", "-enddate"],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        return None
    return proc.stdout.strip().removeprefix("notAfter=").strip()


def _collect_status(cfg: dict[str, Any]) -> dict[str, Any]:
    caddy_enabled = bool(cfg["caddy"].get("enabled", True))
    components: list[dict[str, Any]] = []

    k_active, k_sub = _systemd_unit_state(SYSTEMD_UNITS["kanidm"])
    k_host, k_port = _parse_host_port(cfg["kanidm"]["bind_address"])
    k_ok, k_detail = _probe_tcp(k_host, k_port)
    components.append(
        {
            "name": "kanidm",
            "unit": SYSTEMD_UNITS["kanidm"],
            "enabled": True,
            "active_state": k_active,
            "sub_state": k_sub,
            "healthy": k_active == "active" and k_ok,
            "detail": k_detail,
        }
    )

    o_active, o_sub = _systemd_unit_state(SYSTEMD_UNITS["oauth2-proxy"])
    o_host, o_port = _parse_host_port(cfg["oauth2_proxy"]["http_address"])
    o_ok, o_detail = _probe_http(o_host, o_port, "/ping")
    components.append(
        {
            "name": "oauth2-proxy",
            "unit": SYSTEMD_UNITS["oauth2-proxy"],
            "enabled": True,
            "active_state": o_active,
            "sub_state": o_sub,
            "healthy": o_active == "active" and o_ok,
            "detail": o_detail,
        }
    )

    m_active, m_sub = _systemd_unit_state(SYSTEMD_UNITS["misakas"])
    m_host, m_port = _parse_host_port(cfg["site"]["listen_addr"])
    m_tcp_ok, m_tcp_detail = _probe_http(m_host, m_port, "/fed/v1/health")
    proxy_sock = f"{cfg['site']['runtime_dir'].rstrip('/')}/proxy/http.sock"
    m_sock_ok, m_sock_detail = _probe_unix_http(proxy_sock, "/fed/v1/health")
    components.append(
        {
            "name": "misakas",
            "unit": SYSTEMD_UNITS["misakas"],
            "enabled": True,
            "active_state": m_active,
            "sub_state": m_sub,
            "healthy": m_active == "active" and m_tcp_ok and m_sock_ok,
            "detail": f"{m_tcp_detail}; {m_sock_detail}",
        }
    )

    c_active, c_sub = _systemd_unit_state(SYSTEMD_UNITS["caddy"])
    if caddy_enabled:
        c_ok, c_detail = _probe_tcp("127.0.0.1", int(cfg["caddy"]["https_port"]))
        app_crt, _ = lego_cert_paths(cfg["acme"]["cert_dir"], cfg["domain"])
        expiry = _cert_expiry(app_crt)
        cert_note = f"cert expires {expiry}" if expiry else f"cert missing: {app_crt}"
        components.append(
            {
                "name": "caddy",
                "unit": SYSTEMD_UNITS["caddy"],
                "enabled": True,
                "active_state": c_active,
                "sub_state": c_sub,
                "healthy": c_active == "active" and c_ok and expiry is not None,
                "detail": f"{c_detail}; {cert_note}",
            }
        )
    else:
        components.append(
            {
                "name": "caddy",
                "unit": SYSTEMD_UNITS["caddy"],
                "enabled": False,
                "active_state": c_active,
                "sub_state": c_sub,
                "healthy": True,
                "detail": "disabled (caddy.enabled = false)",
            }
        )

    all_healthy = all(c["healthy"] for c in components if c["enabled"])
    return {"healthy": all_healthy, "components": components}


@click.group()
@click.option(
    "--config",
    "config_path",
    type=click.Path(path_type=Path),
    default=DEFAULT_CONFIG_PATH,
    envvar="MISAKACTL_CONFIG",
    show_default=True,
    help="Path to canonical stack TOML configuration.",
)
@click.option(
    "--output-dir",
    type=click.Path(path_type=Path),
    default=DEFAULT_OUTPUT_DIR,
    envvar="MISAKACTL_OUTPUT_DIR",
    show_default=True,
    help="Directory where rendered component configs are written.",
)
@click.pass_context
def cli(ctx: click.Context, config_path: Path, output_dir: Path) -> None:
    """Configure and manage the Misakas site stack."""
    ctx.obj = _Ctx(config_path=config_path, output_dir=output_dir)


@cli.command("init")
@click.pass_obj
def cmd_init(obj: _Ctx) -> None:
    """Interactively initialize stack.toml and optionally save the DNS API token."""
    cfg = load_config(obj.config_path)
    prompts = [
        ("domain", "Primary Studio HTTPS domain (e.g. misakas.example.com)"),
        ("idp_domain", "Kanidm IdP HTTPS domain (e.g. id.example.com)"),
        ("acme.email", "ACME contact email"),
        ("acme.provider", "lego DNS-01 provider (e.g. cloudflare)"),
        ("acme.token_env_var", "lego DNS token env var (e.g. CF_DNS_API_TOKEN)"),
        ("site.id", "Misakas site ID"),
    ]
    for key, label in prompts:
        current = str(get_dotted(cfg, key))
        value = click.prompt(label, default=current, show_default=bool(current))
        cfg = set_dotted(cfg, key, value)

    save_config(obj.config_path, cfg)
    click.echo(f"Saved {obj.config_path}")

    token = getpass.getpass("DNS API token (leave empty to skip): ")
    if token.strip():
        token_file = Path(cfg["acme"]["token_file"])
        _write_dns_token(token_file, token)
        click.echo(f"Saved DNS token (mode 0600) to {token_file}")

    errors = validate_config(cfg, strict=True)
    if errors:
        click.echo("Config saved, but strict validation is incomplete:", err=True)
        for err in errors:
            click.echo(f"  - {err}", err=True)
        return

    render_stack(cfg, obj.output_dir)
    click.echo(f"Rendered configs into {obj.output_dir}")


@cli.command("set")
@click.argument("key")
@click.argument("value")
@click.pass_obj
def cmd_set(obj: _Ctx, key: str, value: str) -> None:
    """Set a dotted configuration KEY to VALUE and validate against the schema."""
    cfg = load_config(obj.config_path)
    try:
        updated = set_dotted(cfg, key, value)
    except (KeyError, ValueError) as exc:
        raise click.ClickException(str(exc)) from exc
    save_config(obj.config_path, updated)
    click.echo(f"{key} = {json.dumps(get_dotted(updated, key))}")


@cli.command("get")
@click.argument("key", required=False)
@click.option("--json", "as_json", is_flag=True, help="Print output as JSON.")
@click.pass_obj
def cmd_get(obj: _Ctx, key: str | None, as_json: bool) -> None:
    """Show the entire configuration or a specific dotted KEY."""
    cfg = load_config(obj.config_path)
    try:
        val = cfg if key is None else get_dotted(cfg, key)
    except KeyError as exc:
        raise click.ClickException(str(exc)) from exc
    if as_json or isinstance(val, (dict, list, bool, int)):
        click.echo(json.dumps(val, indent=2))
    else:
        click.echo(val)


@cli.command("validate")
@click.option("--strict", is_flag=True, help="Also require non-empty domains and ACME settings.")
@click.pass_obj
def cmd_validate(obj: _Ctx, strict: bool) -> None:
    """Validate stack.toml against schema/stack.schema.json."""
    cfg = load_config(obj.config_path)
    errors = validate_config(cfg, strict=strict)
    if errors:
        for err in errors:
            click.echo(f"ERROR: {err}", err=True)
        sys.exit(1)
    click.echo("Configuration valid.")


@cli.command("set-dns-token")
@click.option("--provider", default=None, help="Optionally update acme.provider.")
@click.option("--env-var", default=None, help="Optionally update acme.token_env_var.")
@click.option(
    "--token-file",
    type=click.Path(path_type=Path),
    default=None,
    help="Target path for mode-0600 DNS token (overrides acme.token_file).",
)
@click.option("--stdin", "from_stdin", is_flag=True, help="Read token from stdin instead of TTY prompt.")
@click.pass_obj
def cmd_set_dns_token(
    obj: _Ctx,
    provider: str | None,
    env_var: str | None,
    token_file: Path | None,
    from_stdin: bool,
) -> None:
    """Prompt securely (askpass-style) for the DNS API token and save it with mode 0600."""
    cfg = load_config(obj.config_path)
    changed = False
    if provider is not None:
        cfg = set_dotted(cfg, "acme.provider", provider)
        changed = True
    if env_var is not None:
        cfg = set_dotted(cfg, "acme.token_env_var", env_var)
        changed = True
    if token_file is not None:
        cfg = set_dotted(cfg, "acme.token_file", str(token_file))
        changed = True
    if changed:
        save_config(obj.config_path, cfg)

    target = token_file or Path(cfg["acme"]["token_file"])
    raw = sys.stdin.read() if from_stdin else getpass.getpass("DNS API token: ")
    _write_dns_token(target, raw)
    click.echo(f"Wrote DNS token (mode 0600) to {target}")


@cli.command("render")
@click.pass_obj
def cmd_render(obj: _Ctx) -> None:
    """Validate stack.toml strictly and render service configuration files."""
    cfg = load_config(obj.config_path)
    errors = validate_config(cfg, strict=True)
    if errors:
        for err in errors:
            click.echo(f"ERROR: {err}", err=True)
        sys.exit(1)
    written = render_stack(cfg, obj.output_dir)
    for path in written.values():
        click.echo(f"Rendered {path}")


@cli.command("acme-renew")
@click.option("--no-reload", is_flag=True, help="Do not reload Caddy after certificate renewal.")
@click.option(
    "--caddy-unit",
    default=SYSTEMD_UNITS["caddy"],
    show_default=True,
    help="Systemd unit name to reload after certificate renewal.",
)
@click.pass_obj
def cmd_acme_renew(obj: _Ctx, no_reload: bool, caddy_unit: str) -> None:
    """Obtain or renew TLS certificates via lego DNS-01."""
    cfg = load_config(obj.config_path)
    errors = validate_config(cfg, strict=True)
    if errors:
        for err in errors:
            click.echo(f"ERROR: {err}", err=True)
        sys.exit(1)

    acme = cfg["acme"]
    token_file = Path(acme["token_file"])
    if not token_file.is_file():
        raise click.ClickException(
            f"DNS token file not found at {token_file}; run `misakactl set-dns-token` first."
        )
    token = token_file.read_text(encoding="utf-8").strip()
    if not token:
        raise click.ClickException(f"DNS token file {token_file} is empty.")

    cert_dir = Path(acme["cert_dir"])
    cert_dir.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    env[acme["token_env_var"]] = token

    for domain in (cfg["domain"], cfg["idp_domain"]):
        crt_path, key_path = lego_cert_paths(str(cert_dir), domain)
        cmd = [
            "lego",
            "run",
            "--accept-tos",
            "--no-random-sleep",
            "--email",
            acme["email"],
            "--path",
            str(cert_dir),
            "--dns",
            acme["provider"],
        ]
        for resolver in acme.get("resolvers") or []:
            cmd.extend(["--dns.resolvers", resolver])
        custom_server = (acme.get("server") or "").strip()
        if custom_server:
            cmd.extend(["--server", custom_server])
        elif acme.get("staging"):
            cmd.extend(["--server", "https://acme-staging-v02.api.letsencrypt.org/directory"])
        cmd.extend(["--domains", domain])
        if crt_path.exists():
            cmd.extend(["--renew-days", "30"])
        subprocess.run(cmd, env=env, check=True)
        os.chmod(cert_dir, 0o750)
        _chgrp_best_effort(cert_dir, "caddy")
        certs_subdir = cert_dir / "certificates"
        if certs_subdir.is_dir():
            os.chmod(certs_subdir, 0o750)
            _chgrp_best_effort(certs_subdir, "caddy")
        if crt_path.exists():
            os.chmod(crt_path, 0o644)
        if key_path.exists():
            os.chmod(key_path, 0o640)
            _chgrp_best_effort(key_path, "caddy")

    if not no_reload:
        c_active, _ = _systemd_unit_state(caddy_unit)
        if c_active == "active":
            subprocess.run(["systemctl", "reload", caddy_unit], check=True)


def _prepare_runtime_credentials(cfg: dict[str, Any]) -> None:
    _ensure_kanidm_loopback_cert(cfg)
    _ensure_oauth2_cookie_secret(Path(cfg["oauth2_proxy"]["secrets_file"]))


def _enabled_units(cfg: dict[str, Any]) -> list[str]:
    units = [
        SYSTEMD_UNITS["kanidm"],
        SYSTEMD_UNITS["oauth2-proxy"],
        SYSTEMD_UNITS["misakas"],
    ]
    if cfg["caddy"].get("enabled", True):
        units.extend([SYSTEMD_UNITS["caddy"], "misakas-acme.timer"])
    return units


def _missing_tls_certs(cfg: dict[str, Any]) -> list[str]:
    cert_dir = cfg["acme"]["cert_dir"]
    missing: list[str] = []
    for domain in (cfg["domain"], cfg["idp_domain"]):
        crt_path, key_path = lego_cert_paths(cert_dir, domain)
        if not (crt_path.is_file() and key_path.is_file()):
            missing.append(domain)
    return missing


@cli.command("up")
@click.pass_obj
def cmd_up(obj: _Ctx) -> None:
    """Render configs, initialize local secrets, and start stack services."""
    cfg = load_config(obj.config_path)
    errors = validate_config(cfg, strict=True)
    if errors:
        for err in errors:
            click.echo(f"ERROR: {err}", err=True)
        sys.exit(1)

    render_stack(cfg, obj.output_dir)
    _prepare_runtime_credentials(cfg)
    if cfg["caddy"].get("enabled", True):
        missing = _missing_tls_certs(cfg)
        if missing:
            click.echo(f"Issuing missing TLS certificates for: {', '.join(missing)}...")
            res = subprocess.run(["systemctl", "start", "misakas-acme.service"], check=False)
            if res.returncode != 0:
                raise click.ClickException(
                    "misakas-acme.service failed; check 'journalctl -u misakas-acme -n 50'."
                )
    subprocess.run(["systemctl", "start", *_enabled_units(cfg)], check=True)


@cli.command("down")
def cmd_down() -> None:
    """Stop all Misakas stack systemd units."""
    units = [
        "misakas-acme.timer",
        SYSTEMD_UNITS["caddy"],
        SYSTEMD_UNITS["misakas"],
        SYSTEMD_UNITS["oauth2-proxy"],
        SYSTEMD_UNITS["kanidm"],
    ]
    subprocess.run(["systemctl", "stop", *units], check=True)


@cli.command("restart")
@click.pass_obj
def cmd_restart(obj: _Ctx) -> None:
    """Re-render configs and restart enabled stack systemd units."""
    cfg = load_config(obj.config_path)
    errors = validate_config(cfg, strict=True)
    if errors:
        for err in errors:
            click.echo(f"ERROR: {err}", err=True)
        sys.exit(1)

    render_stack(cfg, obj.output_dir)
    _prepare_runtime_credentials(cfg)
    subprocess.run(["systemctl", "restart", *_enabled_units(cfg)], check=True)


@cli.command("status")
@click.option("--json", "as_json", is_flag=True, help="Output status as JSON.")
@click.pass_obj
def cmd_status(obj: _Ctx, as_json: bool) -> None:
    """Report systemd state and live readiness/health for all 4 stack components."""
    cfg = load_config(obj.config_path)
    report = _collect_status(cfg)
    if as_json:
        click.echo(json.dumps(report, indent=2))
    else:
        click.echo(f"{'COMPONENT':<14} {'UNIT':<30} {'STATE':<18} {'HEALTH':<8} DETAIL")
        for comp in report["components"]:
            state = f"{comp['active_state']}({comp['sub_state']})"
            health = "OK" if comp["healthy"] else "FAIL"
            click.echo(
                f"{comp['name']:<14} {comp['unit']:<30} {state:<18} {health:<8} {comp['detail']}"
            )
    if not report["healthy"]:
        sys.exit(1)


@cli.command("doctor")
@click.pass_obj
def cmd_doctor(obj: _Ctx) -> None:
    """Check prerequisites, secret permissions, certificates, and binaries."""
    cfg = load_config(obj.config_path)
    checks: list[tuple[bool, str]] = []

    errors = validate_config(cfg, strict=True)
    checks.append((not errors, "strict schema validation" + (f": {errors[0]}" if errors else "")))

    dns_file = Path(cfg["acme"]["token_file"])
    if dns_file.is_file():
        mode = dns_file.stat().st_mode & 0o777
        checks.append((mode == 0o600, f"dns token {dns_file} (mode {oct(mode)})"))
    else:
        checks.append((False, f"dns token missing at {dns_file}"))

    o2p_file = Path(cfg["oauth2_proxy"]["secrets_file"])
    if o2p_file.is_file():
        text = o2p_file.read_text(encoding="utf-8")
        has_cookie = "OAUTH2_PROXY_COOKIE_SECRET=" in text
        has_client = "OAUTH2_PROXY_CLIENT_SECRET=" in text
        checks.append(
            (
                has_cookie and has_client,
                f"oauth2-proxy secrets {o2p_file} (cookie={has_cookie}, client={has_client})",
            )
        )
    else:
        checks.append((False, f"oauth2-proxy secrets missing at {o2p_file}"))

    k_chain = Path(cfg["kanidm"]["tls_chain"])
    k_key = Path(cfg["kanidm"]["tls_key"])
    checks.append((k_chain.is_file() and k_key.is_file(), f"kanidm loopback cert ({k_chain})"))

    worker_tok = Path(cfg["site"]["state_dir"]) / "credentials" / "worker-token"
    checks.append((worker_tok.is_file(), f"misakas worker-token ({worker_tok})"))

    if cfg["caddy"].get("enabled", True) and cfg["domain"]:
        app_crt, _ = lego_cert_paths(cfg["acme"]["cert_dir"], cfg["domain"])
        checks.append((app_crt.is_file(), f"TLS certificate ({app_crt})"))

    proxy_sock = Path(cfg["site"]["runtime_dir"]) / "proxy" / "http.sock"
    checks.append((proxy_sock.exists(), f"proxy socket ({proxy_sock})"))

    for binary in ("misakas", "caddy", "lego", "kanidmd", "oauth2-proxy", "openssl"):
        checks.append((shutil.which(binary) is not None, f"binary '{binary}' in PATH"))

    for ok, msg in checks:
        prefix = "[OK]  " if ok else "[WARN]"
        click.echo(f"{prefix} {msg}")


def main() -> None:
    cli()


if __name__ == "__main__":
    main()
