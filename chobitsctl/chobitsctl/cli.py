"""Command-line interface for `chobitsctl`."""

from __future__ import annotations

import codecs
import http.client
import ipaddress
import json
import os
import secrets
import select
import shutil
import socket
import ssl
import struct
import subprocess
import sys
import termios
import time
import tomllib
import tty
import urllib.parse
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import click

from .migrate import MigrationError, migrate_and_render
from .render import (
    chobits_config,
    is_remote_kanidm,
    kanidm_issuer_url,
    lego_cert_paths,
    oauth2_client_secret_path,
    render_stack,
    sync_local_hosts,
)
from .schema import (
    atomic_write_text,
    chgrp_best_effort,
    default_config,
    get_dotted,
    is_app_mode,
    load_config,
    save_config,
    set_dotted,
    validate_config,
)

DEFAULT_CONFIG_PATH = Path("/etc/chobits/stack.toml")
DEFAULT_OUTPUT_DIR = Path("/etc/chobits/generated")
SYSTEMD_UNITS = {
    "kanidm": "chobits-kanidm.service",
    "oauth2-proxy": "chobits-oauth2-proxy.service",
    "chobits": "chobits.service",
    "caddy": "chobits-caddy.service",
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
    mode_override: str | None = None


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


def _probe_http_status(host: str, port: int, path: str, timeout: float = 2.0) -> tuple[int | None, str]:
    conn = http.client.HTTPConnection(host, port, timeout=timeout)
    try:
        conn.request("GET", path)
        resp = conn.getresponse()
        resp.read()
        return resp.status, f"http://{host}:{port}{path} -> {resp.status}"
    except OSError as exc:
        return None, f"http://{host}:{port}{path}: {exc}"
    finally:
        conn.close()


def _probe_http(host: str, port: int, path: str, timeout: float = 2.0) -> tuple[bool, str]:
    status, detail = _probe_http_status(host, port, path, timeout=timeout)
    return (status is not None and 200 <= status < 300), detail


def _probe_http_ready_or_health(host: str, port: int, timeout: float = 2.0) -> tuple[bool, str]:
    status, detail = _probe_http_status(host, port, "/fed/v1/ready", timeout=timeout)
    if status == 404:
        return _probe_http(host, port, "/fed/v1/health", timeout=timeout)
    return (status is not None and 200 <= status < 300), detail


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


def _probe_unix_ready_or_health(sock_path: str, timeout: float = 2.0) -> tuple[bool, str]:
    if not Path(sock_path).exists():
        return False, f"socket missing: {sock_path}"
    conn = _UnixHTTPConnection(sock_path, timeout=timeout)
    try:
        conn.request("GET", "/fed/v1/ready")
        resp = conn.getresponse()
        resp.read()
        if resp.status == 404:
            conn.close()
            return _probe_unix_http(sock_path, "/fed/v1/health", timeout=timeout)
        ok = 200 <= resp.status < 300
        return ok, f"unix://{sock_path}/fed/v1/ready -> {resp.status}"
    except OSError as exc:
        return False, f"unix://{sock_path}/fed/v1/ready: {exc}"
    finally:
        conn.close()


def _probe_remote_oidc(cfg: dict[str, Any], timeout: float = 3.0) -> tuple[bool, str]:
    url = f"{kanidm_issuer_url(cfg)}/.well-known/openid-configuration"
    parsed = urllib.parse.urlparse(url)
    host = parsed.hostname or ""
    if not host:
        return False, f"invalid OIDC discovery URL: {url}"
    is_https = parsed.scheme == "https"
    port = parsed.port or (443 if is_https else 80)
    path = parsed.path or "/"
    if parsed.query:
        path = f"{path}?{parsed.query}"
    conn: http.client.HTTPConnection
    if is_https:
        conn = http.client.HTTPSConnection(
            host,
            port,
            timeout=timeout,
            context=ssl.create_default_context(),
        )
    else:
        conn = http.client.HTTPConnection(host, port, timeout=timeout)
    try:
        conn.request("GET", path, headers={"Accept": "application/json"})
        resp = conn.getresponse()
        resp.read()
        ok = 200 <= resp.status < 300
        return ok, f"{url} -> {resp.status}"
    except OSError as exc:
        return False, f"{url}: {exc}"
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
    chgrp_best_effort(chain.parent, "kanidm")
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
    chgrp_best_effort(key, "kanidm")


def _get_env_var(path: Path, key: str) -> str | None:
    if not path.is_file():
        return None
    prefix = f"{key}="
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.startswith(prefix):
            val = line[len(prefix) :].strip()
            return val or None
    return None


def _set_env_var(path: Path, key: str, value: str, mode: int = 0o600) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    os.chmod(path.parent, 0o700)
    prefix = f"{key}="
    lines: list[str] = []
    if path.exists():
        lines = path.read_text(encoding="utf-8").splitlines()
    replaced = False
    updated: list[str] = []
    for line in lines:
        if line.startswith(prefix):
            updated.append(f"{prefix}{value}")
            replaced = True
        else:
            updated.append(line)
    if not replaced:
        updated.append(f"{prefix}{value}")
    atomic_write_text(path, "\n".join(updated) + "\n", mode=mode)


def _ensure_oauth2_cookie_secret(secrets_file: Path) -> None:
    if _get_env_var(secrets_file, "OAUTH2_PROXY_COOKIE_SECRET"):
        return
    secret = secrets.token_urlsafe(32)[:32]
    _set_env_var(secrets_file, "OAUTH2_PROXY_COOKIE_SECRET", secret, mode=0o600)


def _ensure_oauth2_client_secret(cfg: dict[str, Any]) -> Path:
    secrets_file = Path(cfg["oauth2_proxy"]["secrets_file"])
    client_secret_file = oauth2_client_secret_path(cfg)
    _ensure_oauth2_cookie_secret(secrets_file)

    secret = ""
    if client_secret_file.is_file():
        secret = client_secret_file.read_text(encoding="utf-8").strip()
    if not secret:
        secret = _get_env_var(secrets_file, "OAUTH2_PROXY_CLIENT_SECRET") or ""
    if not secret:
        secret = secrets.token_urlsafe(36)

    client_secret_file.parent.mkdir(parents=True, exist_ok=True)
    os.chmod(client_secret_file.parent, 0o700)
    if not client_secret_file.is_file() or client_secret_file.read_text(encoding="utf-8").strip() != secret:
        atomic_write_text(client_secret_file, secret + "\n", mode=0o600)
    if _get_env_var(secrets_file, "OAUTH2_PROXY_CLIENT_SECRET") != secret:
        _set_env_var(secrets_file, "OAUTH2_PROXY_CLIENT_SECRET", secret, mode=0o600)
    return client_secret_file


def _wait_for_tcp(host: str, port: int, timeout: float = 30.0) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        ok, _ = _probe_tcp(host, port, timeout=1.0)
        if ok:
            return True
        time.sleep(0.5)
    return False


def _parse_recovered_password(stdout_text: str) -> str | None:
    for line in reversed(stdout_text.splitlines()):
        stripped = line.strip()
        if not stripped.startswith("{"):
            continue
        try:
            data = json.loads(stripped)
        except json.JSONDecodeError:
            continue
        if isinstance(data, dict):
            pw = data.get("output") or data.get("password")
            if isinstance(pw, str) and pw.strip():
                return pw.strip()
    return None


def _recover_idm_admin_password(k_cfg: Path) -> str:
    if not k_cfg.is_file():
        raise click.ClickException(
            f"Kanidm config not found at {k_cfg}; run `chobitsctl configure` or pass --kanidm-config."
        )
    recover_proc = subprocess.run(
        ["runuser", "-u", "kanidm", "--", "kanidmd", "scripting", "recover-account", "-c", str(k_cfg), "idm_admin"],
        capture_output=True,
        text=True,
        check=False,
    )
    if recover_proc.returncode != 0:
        detail = recover_proc.stderr.strip() or f"exit status {recover_proc.returncode}"
        raise click.ClickException(f"Failed to recover Kanidm idm_admin account: {detail}")

    idm_pw = _parse_recovered_password(recover_proc.stdout)
    if not idm_pw:
        raise click.ClickException("Could not parse idm_admin password from `kanidmd scripting recover-account`.")
    return idm_pw


def _resolve_idm_admin_password(k_cfg: Path, password_file: Path | None) -> str:
    if password_file is not None:
        if not password_file.is_file():
            raise click.ClickException(f"idm_admin password file not found: {password_file}")
        pw = password_file.read_text(encoding="utf-8").strip()
        if not pw:
            raise click.ClickException(f"idm_admin password file is empty: {password_file}")
        return pw
    return _recover_idm_admin_password(k_cfg)


class _KanidmClient:
    """Minimal loopback HTTPS client for Kanidm's JSON REST API."""

    def __init__(self, host: str, port: int, timeout: float = 10.0) -> None:
        self.host = host
        self.port = port
        self.timeout = timeout
        self.token: str | None = None
        self._ssl_ctx = ssl._create_unverified_context()

    def request(
        self,
        method: str,
        path: str,
        body: Any = None,
        headers: dict[str, str] | None = None,
    ) -> tuple[int, dict[str, str], Any]:
        req_headers = {"Accept": "application/json"}
        if self.token:
            req_headers["Authorization"] = f"Bearer {self.token}"
        payload: str | None = None
        if body is not None:
            req_headers["Content-Type"] = "application/json"
            payload = json.dumps(body)
        if headers:
            req_headers.update(headers)

        conn = http.client.HTTPSConnection(
            self.host,
            self.port,
            timeout=self.timeout,
            context=self._ssl_ctx,
        )
        try:
            conn.request(method, path, body=payload, headers=req_headers)
            resp = conn.getresponse()
            raw = resp.read().decode("utf-8", errors="replace")
            resp_headers = {k.lower(): v for k, v in resp.getheaders()}
        except OSError as exc:
            raise click.ClickException(
                f"Kanidm API request {method} {path} failed: {exc}"
            ) from exc
        finally:
            conn.close()

        parsed: Any = None
        if raw.strip():
            try:
                parsed = json.loads(raw)
            except json.JSONDecodeError:
                parsed = raw
        return resp.status, resp_headers, parsed

    def authenticate_password(self, username: str, password: str) -> str:
        status, hdrs, data = self.request(
            "POST",
            "/v1/auth",
            {"step": {"init2": {"username": username, "issue": "token", "privileged": True}}},
        )
        sess_hdr = hdrs.get("x-kanidm-auth-session-id")
        if status != 200 or not sess_hdr:
            raise click.ClickException(f"Kanidm auth init failed ({status}): {data}")

        auth_hdr = {"x-kanidm-auth-session-id": sess_hdr}
        status, _, data = self.request(
            "POST",
            "/v1/auth",
            {"step": {"begin": "password"}},
            headers=auth_hdr,
        )
        if status != 200:
            raise click.ClickException(f"Kanidm auth begin failed ({status}): {data}")

        status, _, data = self.request(
            "POST",
            "/v1/auth",
            {"step": {"cred": {"password": password}}},
            headers=auth_hdr,
        )
        state = data.get("state") if isinstance(data, dict) else None
        if isinstance(state, dict) and "denied" in state:
            raise click.ClickException(
                f"Kanidm authentication denied for {username}: {state['denied']}"
            )
        if status != 200 or not isinstance(state, dict) or not isinstance(state.get("success"), str):
            raise click.ClickException(f"Kanidm auth credential step failed ({status}).")

        self.token = state["success"]
        return self.token


def _open_kanidm_client(
    cfg: dict[str, Any],
    output_dir: Path,
    kanidm_config: Path | None = None,
    idm_admin_password_file: Path | None = None,
    kanidm_url: str | None = None,
) -> _KanidmClient:
    if kanidm_url:
        parsed = urllib.parse.urlparse(kanidm_url)
        k_host = parsed.hostname or "127.0.0.1"
        k_port = parsed.port or (443 if parsed.scheme == "https" else 80)
    else:
        k_host, k_port = _parse_host_port(cfg["kanidm"]["bind_address"])

    if not _wait_for_tcp(k_host, k_port, timeout=15.0):
        raise click.ClickException(
            f"Kanidm is not reachable on {k_host}:{k_port}; ensure `chobits-kanidm` is running."
        )

    k_cfg = kanidm_config or (output_dir / "kanidm.toml")
    pw = _resolve_idm_admin_password(k_cfg, idm_admin_password_file)
    client = _KanidmClient(k_host, k_port)
    client.authenticate_password("idm_admin", pw)
    return client


def _create_reset_url(client: _KanidmClient, cfg: dict[str, Any], username: str, ttl: int) -> str:
    encoded = urllib.parse.quote(username, safe="")
    status, _, data = client.request("GET", f"/v1/person/{encoded}/_credential/_update_intent/{ttl}")
    if status != 200 or not isinstance(data, dict) or not isinstance(data.get("token"), str):
        raise click.ClickException(
            f"Failed to create credential reset token for '{username}' ({status}): {data}"
        )
    origin = (cfg["kanidm"].get("origin") or "").strip() or f"https://{cfg['idp_domain']}"
    return f"{origin.rstrip('/')}/ui/reset?token={data['token']}"


def _bootstrap_kanidm(
    cfg: dict[str, Any],
    output_dir: Path,
    kanidm_config: Path | None = None,
    kanidm_url: str | None = None,
) -> None:
    k_host, k_port = _parse_host_port(cfg["kanidm"]["bind_address"])
    if not _wait_for_tcp(k_host, k_port, timeout=30.0):
        raise click.ClickException(
            f"Kanidm did not start listening on {k_host}:{k_port} within 30s."
        )

    provision_path = output_dir / "kanidm-provision.json"
    if not provision_path.is_file():
        render_stack(cfg, output_dir)

    k_cfg = kanidm_config or (output_dir / "kanidm.toml")
    _ensure_oauth2_client_secret(cfg)
    idm_pw = _recover_idm_admin_password(k_cfg)

    if kanidm_url:
        url = kanidm_url
    else:
        url_host = f"[{k_host}]" if ":" in k_host else k_host
        url = f"https://{url_host}:{k_port}"

    prov_env = os.environ.copy()
    prov_env["KANIDM_PROVISION_IDM_ADMIN_TOKEN"] = idm_pw
    prov_proc = subprocess.run(
        [
            "kanidm-provision",
            "--no-auto-remove",
            "--accept-invalid-certs",
            "--url",
            url,
            "--state",
            str(provision_path),
        ],
        env=prov_env,
        capture_output=True,
        text=True,
        check=False,
    )
    if prov_proc.returncode != 0:
        detail = (prov_proc.stderr or prov_proc.stdout).strip() or f"exit status {prov_proc.returncode}"
        raise click.ClickException(f"kanidm-provision failed: {detail}")


def _dns_skip_name(pkt: bytes, off: int) -> int:
    while off < len(pkt):
        length = pkt[off]
        if length == 0:
            return off + 1
        if (length & 0xC0) == 0xC0:
            return off + 2
        off += 1 + length
    return len(pkt)


def _dns_read_name(pkt: bytes, off: int) -> tuple[str, int]:
    labels: list[str] = []
    next_off = off
    jumped = False
    cur = off
    for _ in range(16):
        if cur >= len(pkt):
            break
        length = pkt[cur]
        if length == 0:
            if not jumped:
                next_off = cur + 1
            break
        if (length & 0xC0) == 0xC0:
            if cur + 1 >= len(pkt):
                break
            ptr = ((length & 0x3F) << 8) | pkt[cur + 1]
            if not jumped:
                next_off = cur + 2
                jumped = True
            cur = ptr
            continue
        cur += 1
        labels.append(pkt[cur : cur + length].decode("ascii", errors="replace"))
        cur += length
    return ".".join(labels), next_off


def _udp_dns_query(server: str, name: str, qtype: int, timeout: float = 2.0) -> dict[str, Any] | None:
    host = server.strip()
    port = 53
    if host.startswith("[") and "]:" in host:
        host, port_s = host[1:].rsplit("]:", 1)
        port = int(port_s)
    elif host.count(":") == 1:
        host, port_s = host.rsplit(":", 1)
        port = int(port_s)

    try:
        addr_infos = socket.getaddrinfo(host, port, type=socket.SOCK_DGRAM)
    except OSError:
        return None
    if not addr_infos:
        return None
    family, socktype, proto, _, sockaddr = addr_infos[0]

    qname = b"".join(bytes([len(p)]) + p.encode("ascii") for p in name.strip(".").split(".") if p) + b"\x00"
    pkt = struct.pack("!HHHHHH", 0x4D53, 0x0100, 1, 0, 0, 0) + qname + struct.pack("!HH", qtype, 1)

    sock = socket.socket(family, socktype, proto)
    sock.settimeout(timeout)
    try:
        sock.sendto(pkt, sockaddr)
        data, _ = sock.recvfrom(4096)
    except OSError:
        return None
    finally:
        sock.close()

    if len(data) < 12:
        return None
    _tid, flags, qdcount, ancount, nscount, _arcount = struct.unpack("!HHHHHH", data[:12])
    off = 12
    for _ in range(qdcount):
        off = _dns_skip_name(data, off) + 4

    ns_hosts: list[str] = []
    for _ in range(ancount):
        off = _dns_skip_name(data, off)
        if off + 10 > len(data):
            break
        rtype, _rclass, _ttl, rdlen = struct.unpack("!HHIH", data[off : off + 10])
        rdata_off = off + 10
        if rtype == 2:
            ns_name, _ = _dns_read_name(data, rdata_off)
            if ns_name:
                ns_hosts.append(ns_name)
        off = rdata_off + rdlen

    soa_ttl: int | None = None
    for _ in range(nscount):
        off = _dns_skip_name(data, off)
        if off + 10 > len(data):
            break
        rtype, _rclass, ttl, rdlen = struct.unpack("!HHIH", data[off : off + 10])
        if rtype == 6 and soa_ttl is None:
            soa_ttl = ttl
        off += 10 + rdlen

    return {
        "flags": flags,
        "aa": bool(flags & 0x0400),
        "ancount": ancount,
        "nscount": nscount,
        "ns_hosts": ns_hosts,
        "soa_ttl": soa_ttl,
    }


def _check_udp53_interception(cfg: dict[str, Any]) -> tuple[bool, str]:
    """Detect blocked or transparently intercepted UDP/53 resolvers."""
    domain = (cfg.get("domain") or "").strip() or "example.com"
    resolvers = [str(r).strip() for r in (cfg.get("acme", {}).get("resolvers") or []) if str(r).strip()]
    if not resolvers:
        resolvers = ["1.1.1.1", "8.8.8.8"]
    probe_name = f"_acme-challenge.{domain}"

    try:
        resolver_results: list[tuple[str, dict[str, Any]]] = []
        for srv in resolvers[:2]:
            res = _udp_dns_query(srv, probe_name, 16)
            if res is not None:
                resolver_results.append((srv, res))

        if not resolver_results:
            return True, "UDP/53 queries to configured resolvers timed out"

        first_srv = resolver_results[0][0]
        labels = [p for p in domain.split(".") if p]
        ns_hosts: list[str] = []
        for idx in range(len(labels) - 1):
            zone = ".".join(labels[idx:])
            ns_res = _udp_dns_query(first_srv, zone, 2)
            if ns_res and ns_res["ns_hosts"]:
                ns_hosts = ns_res["ns_hosts"]
                break

        if ns_hosts:
            auth_res = _udp_dns_query(ns_hosts[0], probe_name, 16)
            if auth_res is not None and not auth_res["aa"]:
                return (
                    True,
                    f"authoritative NS {ns_hosts[0]} responded non-authoritatively (UDP/53 appears intercepted)",
                )

        if len(resolver_results) >= 2:
            r0, res0 = resolver_results[0]
            r1, res1 = resolver_results[1]
            if (
                not res0["aa"]
                and not res1["aa"]
                and res0["soa_ttl"] is not None
                and res0["soa_ttl"] == res1["soa_ttl"]
            ):
                return (
                    True,
                    f"resolvers {r0} and {r1} returned identical non-authoritative SOA TTL {res0['soa_ttl']} (UDP/53 appears intercepted)",
                )
    except Exception as exc:  # noqa: BLE001
        return False, f"UDP/53 probe skipped ({exc})"

    return False, "UDP/53 resolvers look reachable and un-intercepted"


def _write_dns_token(token_file: Path, raw_token: str) -> None:
    cleaned = raw_token.strip()
    if not cleaned:
        raise click.ClickException("DNS API token must not be empty.")
    token_file.parent.mkdir(parents=True, exist_ok=True)
    os.chmod(token_file.parent, 0o700)
    atomic_write_text(token_file, cleaned + "\n", mode=0o600)


def _prompt_secret_masked(prompt: str, mask_char: str = "•") -> str:
    """Read a secret string, echoing `mask_char` dots on interactive TTYs."""
    if not sys.stdin.isatty():
        line = sys.stdin.readline()
        return line.rstrip("\r\n")

    out = sys.stdout
    dot = mask_char
    try:
        dot.encode(out.encoding or "utf-8")
    except (LookupError, UnicodeEncodeError):
        dot = "*"

    out.write(prompt)
    out.flush()

    fd = sys.stdin.fileno()
    old_attrs = termios.tcgetattr(fd)
    decoder = codecs.getincrementaldecoder("utf-8")("ignore")
    chars: list[str] = []
    try:
        tty.setraw(fd)
        while True:
            raw = os.read(fd, 1)
            if not raw:
                out.write("\r\n")
                out.flush()
                break
            b0 = raw[0]
            if b0 == 0x04:  # Ctrl-D / EOF
                out.write("\r\n")
                out.flush()
                break
            if b0 in (0x0D, 0x0A):  # Enter
                out.write("\r\n")
                out.flush()
                break
            if b0 == 0x03:  # Ctrl-C
                out.write("\r\n")
                out.flush()
                raise click.Abort()
            if b0 in (0x7F, 0x08):  # Backspace / Ctrl-H
                decoder.reset()
                if chars:
                    chars.pop()
                    out.write("\b \b")
                    out.flush()
                continue
            if b0 == 0x15:  # Ctrl-U (clear line)
                decoder.reset()
                if chars:
                    out.write("\b \b" * len(chars))
                    out.flush()
                    chars.clear()
                continue
            if b0 == 0x1B:  # Escape or ANSI sequence (e.g. arrow keys)
                decoder.reset()
                if select.select([fd], [], [], 0.02)[0]:
                    nxt = os.read(fd, 1)
                    if nxt == b"[":
                        while select.select([fd], [], [], 0.02)[0]:
                            seq = os.read(fd, 1)
                            if not seq or (0x40 <= seq[0] <= 0x7E):
                                break
                continue
            if b0 < 0x20:
                decoder.reset()
                continue

            ch = decoder.decode(raw)
            if ch:
                for c in ch:
                    chars.append(c)
                    out.write(dot)
                out.flush()
    finally:
        termios.tcsetattr(fd, termios.TCSADRAIN, old_attrs)
    return "".join(chars)


def _is_acme_related_key(key: str) -> bool:
    parts = [p for p in key.split(".") if p]
    if not parts:
        return False
    return parts[0] in ("acme", "domain", "idp_domain") or key == "kanidm.use_remote"


def _managed_acme_domains(cfg: dict[str, Any]) -> list[str]:
    candidates = [cfg["domain"]] if is_remote_kanidm(cfg) else [cfg["domain"], cfg["idp_domain"]]
    return [d for d in dict.fromkeys(candidates) if d]


def _acme_renew(
    cfg: dict[str, Any],
    *,
    no_reload: bool = False,
    caddy_unit: str = SYSTEMD_UNITS["caddy"],
) -> None:
    acme = cfg["acme"]
    token_file = Path(acme["token_file"])
    if not token_file.is_file():
        raise click.ClickException(
            f"DNS token file not found at {token_file}; run `chobitsctl configure` first."
        )
    token = token_file.read_text(encoding="utf-8").strip()
    if not token:
        raise click.ClickException(f"DNS token file {token_file} is empty.")

    cert_dir = Path(acme["cert_dir"])
    cert_dir.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    env[acme["token_env_var"]] = token
    prop_wait = (acme.get("propagation_wait") or "").strip()
    if prop_wait and "LEGO_DNS_PROPAGATION_WAIT" not in env:
        env["LEGO_DNS_PROPAGATION_WAIT"] = prop_wait

    for domain in _managed_acme_domains(cfg):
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
        chgrp_best_effort(cert_dir, "caddy")
        certs_subdir = cert_dir / "certificates"
        if certs_subdir.is_dir():
            os.chmod(certs_subdir, 0o750)
            chgrp_best_effort(certs_subdir, "caddy")
        if crt_path.exists():
            os.chmod(crt_path, 0o644)
        if key_path.exists():
            os.chmod(key_path, 0o640)
            chgrp_best_effort(key_path, "caddy")

    if not no_reload:
        c_active, _ = _systemd_unit_state(caddy_unit)
        if c_active == "active":
            subprocess.run(["systemctl", "reload", caddy_unit], check=True)


def _ip_in_trusted_proxies(host: str, trusted_proxies: list[str]) -> bool:
    try:
        target_ip = ipaddress.ip_address(host)
    except ValueError:
        return False
    if isinstance(target_ip, ipaddress.IPv6Address) and target_ip.ipv4_mapped is not None:
        target_ip = target_ip.ipv4_mapped
    for raw in trusted_proxies:
        try:
            net = ipaddress.ip_network(raw.strip(), strict=False)
        except ValueError:
            continue
        if target_ip.version == net.version and target_ip in net:
            return True
    return False


def _runtime_env(obj: _Ctx) -> dict[str, str]:
    """Read simple KEY=value overrides for CLI commands outside the service."""
    path = obj.config_path.parent / "chobits.env"
    values = {}
    try:
        for line in path.read_text(encoding="utf-8").splitlines():
            key, sep, value = line.strip().partition("=")
            if sep and key.startswith("CHOBITS_"):
                values[key] = value.strip().strip("\"'")
    except (FileNotFoundError, PermissionError):
        pass
    values.update({k: v for k, v in os.environ.items() if k.startswith("CHOBITS_")})
    return values


def _resolve_worker_credential(cfg: dict[str, Any], env: dict[str, str]) -> tuple[bool, str]:
    """Follow the server's credential precedence without displaying token contents."""
    def file_check(path: Path, label: str) -> tuple[bool, str]:
        try:
            valid = bool(path.read_text(encoding="utf-8").strip())
        except PermissionError:
            return False, f"Cannot verify {label} as this user"
        except (OSError, UnicodeError):
            valid = False
        return valid, "site.worker_token configured" if valid else f"{label} missing or empty ({path})"

    if "CHOBITS_WORKER_TOKEN" in env:
        ok = bool(env["CHOBITS_WORKER_TOKEN"].strip())
        return ok, "site.worker_token configured" if ok else "CHOBITS_WORKER_TOKEN is empty"
    if env.get("CHOBITS_WORKER_TOKEN_FILE"):
        return file_check(Path(env["CHOBITS_WORKER_TOKEN_FILE"]), "CHOBITS_WORKER_TOKEN_FILE")

    cred_dir = os.environ.get("CREDENTIALS_DIRECTORY")
    if cred_dir:
        for name in ("worker-token", "chobits_worker-token"):
            path = Path(cred_dir) / name
            if path.is_file():
                return file_check(path, "systemd credential")
    if is_app_mode(cfg):
        for directory in ("/etc/credstore", "/run/credstore", "/usr/lib/credstore"):
            path = Path(directory) / "chobits-worker-token"
            if path.is_file():
                return file_check(path, "systemd credential")

    site = cfg["site"]
    if site.get("worker_token_file"):
        return file_check(Path(site["worker_token_file"]), "site.worker_token_file")
    if (site.get("worker_token") or "").strip():
        return True, "site.worker_token configured"
    return False, "No worker token found in configuration or credential store"


def _runtime_source(obj: _Ctx, override: str = "") -> Path | None:
    """Select one source before parsing anything, including a legacy stack."""
    if override.strip():
        return Path(override.strip())
    for name in ("config.toml", "config.json", "chobits.toml", "chobits.json"):
        candidate = obj.config_path.parent / name
        if candidate.is_file():
            return candidate
    if obj.config_path.is_file():
        return obj.config_path
    generated = obj.output_dir / "chobits.json"
    return generated if generated.is_file() else None


def _load_status_config(obj: _Ctx, env: dict[str, str]) -> dict[str, Any]:
    source = _runtime_source(obj, env.get("CHOBITS_CONFIG_FILE", ""))
    try:
        if source is None or source == obj.config_path:
            cfg = load_config(obj.config_path, mode_override=obj.mode_override)
            if not is_app_mode(cfg):
                return cfg
            doc = chobits_config(cfg)
        else:
            raw = source.read_text(encoding="utf-8")
            doc = tomllib.loads(raw) if source.suffix.lower() == ".toml" else json.loads(raw)
            cfg = default_config()
    except (OSError, ValueError) as exc:
        raise click.ClickException(f"Cannot load Chobits configuration from {source}") from exc

    if not isinstance(doc, dict):
        raise click.ClickException(f"Expected a configuration object in {source}")
    site = doc.get("site", {})
    worker = doc.get("worker", {})
    if not isinstance(site, dict) or not isinstance(worker, dict) or not isinstance(site.get("http", {}), dict):
        raise click.ClickException(f"Invalid Chobits configuration in {source}")
    http = site.get("http", {})
    target = cfg["site"]
    for key in ("id", "state_dir", "runtime_dir", "admins"):
        if key in site:
            target[key] = site[key]
    for key in ("listen_addr", "allow_non_loopback", "proxy_listen_addr", "trusted_proxies", "enable_proxy_socket"):
        if key in http:
            target[key] = http[key]
    target["worker_token"] = worker.get("token") or ""
    target["worker_token_file"] = worker.get("token_file") or ""

    # systemd supplies these overrides to the server after configuration parsing.
    for name, key in (
        ("CHOBITS_LISTEN_ADDR", "listen_addr"),
        ("CHOBITS_PROXY_LISTEN_ADDR", "proxy_listen_addr"),
        ("CHOBITS_STATE_DIR", "state_dir"),
        ("CHOBITS_RUNTIME_DIR", "runtime_dir"),
        ("CHOBITS_ENABLE_PROXY_SOCKET", "enable_proxy_socket"),
        ("CHOBITS_FEDERATION_ALLOW_NON_LOOPBACK", "allow_non_loopback"),
        ("CHOBITS_TRUSTED_PROXIES", "trusted_proxies"),
    ):
        value = env.get(name)
        if value is None:
            continue
        if key in ("enable_proxy_socket", "allow_non_loopback"):
            target[key] = value.lower() in ("true", "1")
        elif key == "trusted_proxies":
            target[key] = [s.strip() for s in value.split(",") if s.strip()]
        else:
            target[key] = value
    cfg["_proxy_socket"] = env.get("CHOBITS_PROXY_SOCKET") or http.get("proxy_socket")
    return cfg


def _collect_doctor_checks(cfg: dict[str, Any], env: dict[str, str]) -> list[dict[str, Any]]:
    checks: list[tuple[bool, str]] = []

    clean_cfg = {k: v for k, v in cfg.items() if not k.startswith("_")}
    errors = validate_config(clean_cfg, strict=True)
    checks.append((not errors, "strict schema validation" + (f": {errors[0]}" if errors else "")))

    checks.append(_resolve_worker_credential(cfg, env))
    if is_app_mode(cfg):
        state_dir = Path(cfg["site"]["state_dir"])
        checks.append((state_dir.is_dir(), f"state directory ({state_dir})"))
        if cfg["site"].get("enable_proxy_socket", True):
            proxy_sock = Path(cfg.get("_proxy_socket") or Path(cfg["site"]["runtime_dir"]) / "proxy" / "http.sock")
            checks.append((proxy_sock.exists(), f"proxy socket ({proxy_sock})"))
        checks.append((shutil.which("chobits") is not None, "binary 'chobits' in PATH"))
        return [{"ok": ok, "message": msg} for ok, msg in checks]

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

    remote_kanidm = is_remote_kanidm(cfg)
    if not remote_kanidm:
        k_chain = Path(cfg["kanidm"]["tls_chain"])
        k_key = Path(cfg["kanidm"]["tls_key"])
        checks.append((k_chain.is_file() and k_key.is_file(), f"kanidm loopback cert ({k_chain})"))

    if cfg["caddy"].get("enabled", True) and cfg["domain"]:
        app_crt, _ = lego_cert_paths(cfg["acme"]["cert_dir"], cfg["domain"])
        checks.append((app_crt.is_file(), f"TLS certificate ({app_crt})"))

    if cfg["site"].get("enable_proxy_socket", True):
        proxy_sock = Path(cfg.get("_proxy_socket") or Path(cfg["site"]["runtime_dir"]) / "proxy" / "http.sock")
        checks.append((proxy_sock.exists(), f"proxy socket ({proxy_sock})"))

    for host_key in ("domain", "idp_domain"):
        host_val = (cfg.get(host_key) or "").strip()
        if host_val:
            try:
                socket.getaddrinfo(host_val, None)
                checks.append((True, f"DNS resolution for {host_val}"))
            except OSError as exc:
                checks.append((False, f"DNS resolution for {host_val}: {exc}"))

    prop_wait = (cfg.get("acme", {}).get("propagation_wait") or "").strip()
    if prop_wait:
        checks.append((True, f"acme.propagation_wait configured ({prop_wait})"))
    else:
        intercepted, reason = _check_udp53_interception(cfg)
        suffix = " (consider: chobitsctl set acme.propagation_wait 30s)" if intercepted else ""
        checks.append((not intercepted, f"DNS UDP/53 check: {reason}{suffix}"))

    required_binaries = ["chobits", "caddy", "lego", "oauth2-proxy", "openssl"]
    if not remote_kanidm:
        required_binaries.extend(["kanidmd", "kanidm-provision"])
    for binary in required_binaries:
        checks.append((shutil.which(binary) is not None, f"binary '{binary}' in PATH"))

    return [{"ok": ok, "message": msg} for ok, msg in checks]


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


def _probe_chobits_component(cfg: dict[str, Any]) -> dict[str, Any]:
    site = cfg["site"]
    m_active, m_sub = _systemd_unit_state(SYSTEMD_UNITS["chobits"])
    m_host, m_port = _parse_host_port(site["listen_addr"])
    m_tcp_ok, m_tcp_detail = _probe_http_ready_or_health(m_host, m_port)
    details = [m_tcp_detail]
    all_probes_ok = m_tcp_ok

    if site.get("enable_proxy_socket", True):
        proxy_sock = cfg.get("_proxy_socket") or f"{site['runtime_dir'].rstrip('/')}/proxy/http.sock"
        m_sock_ok, m_sock_detail = _probe_unix_ready_or_health(proxy_sock)
        details.append(m_sock_detail)
        all_probes_ok = all_probes_ok and m_sock_ok

    proxy_listen_raw = (site.get("proxy_listen_addr") or "").strip()
    if proxy_listen_raw:
        p_host, p_port = _parse_host_port(proxy_listen_raw)
        trusted = list(site.get("trusted_proxies") or [])
        if _ip_in_trusted_proxies(p_host, trusted):
            p_ok, p_detail = _probe_http_ready_or_health(p_host, p_port)
        else:
            p_status, p_detail = _probe_http_status(p_host, p_port, "/fed/v1/ready")
            p_ok = p_status in (200, 403)
            if p_status == 403:
                p_detail = f"{p_detail} (trusted-peer gate active)"
        details.append(p_detail)
        all_probes_ok = all_probes_ok and p_ok

    return {
        "name": "chobits",
        "unit": SYSTEMD_UNITS["chobits"],
        "enabled": True,
        "active_state": m_active,
        "sub_state": m_sub,
        "healthy": m_active == "active" and all_probes_ok,
        "detail": "; ".join(details),
    }


def _collect_status(cfg: dict[str, Any]) -> dict[str, Any]:
    if is_app_mode(cfg):
        chobits_comp = _probe_chobits_component(cfg)
        return {
            "mode": "app",
            "healthy": chobits_comp["healthy"],
            "components": [chobits_comp],
        }

    caddy_enabled = bool(cfg["caddy"].get("enabled", True))
    remote_kanidm = is_remote_kanidm(cfg)
    components: list[dict[str, Any]] = []

    if remote_kanidm:
        r_ok, r_detail = _probe_remote_oidc(cfg)
        components.append(
            {
                "name": "kanidm",
                "unit": "remote",
                "enabled": True,
                "active_state": "remote",
                "sub_state": "oidc",
                "healthy": r_ok,
                "detail": r_detail,
            }
        )
    else:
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

    components.append(_probe_chobits_component(cfg))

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
    return {"mode": "standalone", "healthy": all_healthy, "components": components}


@click.group()
@click.option(
    "--config",
    "config_path",
    # The unprivileged service only selects the root-rendered JSON. Commands
    # that actually parse the private stack check access when opening it.
    type=click.Path(path_type=Path, readable=False),
    default=DEFAULT_CONFIG_PATH,
    envvar="CHOBITSCTL_CONFIG",
    show_default=True,
    help="Path to canonical stack TOML configuration.",
)
@click.option(
    "--output-dir",
    type=click.Path(path_type=Path),
    default=DEFAULT_OUTPUT_DIR,
    envvar="CHOBITSCTL_OUTPUT_DIR",
    show_default=True,
    help="Directory where rendered component configs are written.",
)
@click.option(
    "--mode",
    "mode_override",
    type=click.Choice(["app", "standalone"]),
    default=None,
    envvar="CHOBITSCTL_MODE",
    help="Override deployment mode ('app' minimal application-only or 'standalone' legacy bundled stack).",
)
@click.pass_context
def cli(ctx: click.Context, config_path: Path, output_dir: Path, mode_override: str | None) -> None:
    """Configure and manage the Chobits site application or standalone stack."""
    ctx.obj = _Ctx(config_path=config_path, output_dir=output_dir, mode_override=mode_override)


@cli.command("runtime-config", hidden=True)
@click.option("--prepare", is_flag=True)
@click.pass_obj
def cmd_runtime_config(obj: _Ctx, prepare: bool) -> None:
    """Resolve the native config for systemd, which already loaded chobits.env."""
    source = _runtime_source(obj, os.environ.get("CHOBITS_CONFIG_FILE", ""))
    if source == obj.config_path:
        if prepare:
            try:
                result = migrate_and_render(
                    obj.config_path, obj.output_dir, mode_override=obj.mode_override, strict=True,
                )
            except MigrationError as exc:
                raise click.ClickException(str(exc)) from exc
            if result.status == "skipped":
                raise click.ClickException("Active stack disappeared during preparation")
        source = obj.output_dir / "chobits.json"
    if source is not None:
        click.echo(str(source))


@cli.command("configure")
@click.option(
    "--app-only/--standalone",
    "app_only_flag",
    default=None,
    help="Select minimal application-only mode (default) or legacy standalone stack mode.",
)
@click.option(
    "--remote-kanidm/--local-kanidm",
    "remote_kanidm",
    default=None,
    help="Configure standalone stack to use an existing remote Kanidm IdP or local kanidmd.",
)
@click.pass_obj
def cmd_configure(obj: _Ctx, app_only_flag: bool | None, remote_kanidm: bool | None) -> None:
    """Interactively configure stack.toml and render service configs."""
    is_first_configure = not obj.config_path.exists()
    effective_override = (
        ("app" if app_only_flag else "standalone")
        if app_only_flag is not None
        else obj.mode_override
    )
    cfg = load_config(obj.config_path, mode_override=effective_override)
    if remote_kanidm is not None:
        cfg["kanidm"]["use_remote"] = remote_kanidm

    if is_app_mode(cfg):
        app_prompts = [
            ("site.id", "Chobits site ID"),
            ("site.listen_addr", "Worker/agent HTTP listen address (IP:port)"),
            (
                "site.proxy_listen_addr",
                "Dedicated human/Studio HTTP proxy listen address (IP:port, empty for Unix-socket-only)",
            ),
        ]
        for key, label in app_prompts:
            current = str(get_dotted(cfg, key))
            value = click.prompt(label, default=current, show_default=bool(current))
            cfg = set_dotted(cfg, key, value)

        if cfg["site"]["proxy_listen_addr"].strip():
            current_trusted = ", ".join(cfg["site"].get("trusted_proxies") or [])
            trusted_val = click.prompt(
                "Trusted reverse-proxy socket peer IPs/CIDRs (comma-separated)",
                default=current_trusted,
                show_default=bool(current_trusted),
            )
            cfg = set_dotted(cfg, "site.trusted_proxies", trusted_val)

        cfg["site"]["enable_proxy_socket"] = click.confirm(
            "Enable local reverse-proxy Unix domain socket?",
            default=bool(cfg["site"].get("enable_proxy_socket", True)),
        )

        generated_worker_token = False
        has_external_cred, _ = _resolve_worker_credential(cfg, _runtime_env(obj))
        if not has_external_cred:
            cfg["site"]["worker_token"] = secrets.token_hex(32)
            generated_worker_token = True

        save_config(obj.config_path, cfg)
        click.echo(f"Saved {obj.config_path}")
        if generated_worker_token:
            click.echo("Generated new Chobits worker token (view with: chobitsctl get site.worker_token)")

        errors = validate_config(cfg, strict=True)
        if errors:
            click.echo("Config saved, but strict validation is incomplete:", err=True)
            for err in errors:
                click.echo(f"  - {err}", err=True)
            return

        if not click.confirm(f"Render application config into {obj.output_dir}?", default=True):
            return

        written = render_stack(cfg, obj.output_dir)
        for path in written.values():
            click.echo(f"Rendered {path}")
        return

    prompts = [
        ("domain", "Primary Studio HTTPS domain (e.g. chobits.example.com)"),
        ("idp_domain", "Kanidm IdP HTTPS domain (e.g. id.example.com)"),
        ("acme.email", "ACME contact email"),
        ("acme.provider", "lego DNS-01 provider (e.g. cloudflare)"),
        ("acme.token_env_var", "lego DNS token env var (e.g. CF_DNS_API_TOKEN)"),
        ("site.id", "Chobits site ID"),
    ]
    for key, label in prompts:
        current = str(get_dotted(cfg, key))
        value = click.prompt(label, default=current, show_default=bool(current))
        cfg = set_dotted(cfg, key, value)

    cfg["local_hosts"] = click.confirm(
        f"Add 127.0.0.1 entry for {cfg['domain']} / {cfg['idp_domain']} to /etc/hosts?",
        default=bool(cfg.get("local_hosts", False)),
    )

    if cfg["acme"].get("provider") and not (cfg["acme"].get("propagation_wait") or "").strip():
        intercepted, reason = _check_udp53_interception(cfg)
        if intercepted:
            click.echo(f"Note: {reason}. lego's local DNS-01 propagation check may fail.")
            if click.confirm("Set acme.propagation_wait = 30s to skip local UDP/53 polling?", default=True):
                cfg["acme"]["propagation_wait"] = "30s"

    generated_worker_token = False
    if not (cfg["site"].get("worker_token") or "").strip():
        cfg["site"]["worker_token"] = secrets.token_hex(32)
        generated_worker_token = True

    save_config(obj.config_path, cfg)
    click.echo(f"Saved {obj.config_path}")
    if generated_worker_token:
        click.echo("Generated new Chobits worker token (view with: chobitsctl get site.worker_token)")

    token_file = Path(cfg["acme"]["token_file"])
    has_existing_token = token_file.is_file() and bool(token_file.read_text(encoding="utf-8").strip())
    token_prompt = (
        "DNS API token (leave empty to keep existing): "
        if has_existing_token
        else "DNS API token (leave empty to skip): "
    )
    token = _prompt_secret_masked(token_prompt)
    if token.strip():
        _write_dns_token(token_file, token)
        click.echo(f"Saved DNS token (mode 0600) to {token_file}")

    errors = validate_config(cfg, strict=True)
    if errors:
        click.echo("Config saved, but strict validation is incomplete:", err=True)
        for err in errors:
            click.echo(f"  - {err}", err=True)
        return

    if not click.confirm(f"Render service configs into {obj.output_dir}?", default=True):
        return

    written = render_stack(cfg, obj.output_dir)
    for path in written.values():
        click.echo(f"Rendered {path}")
    if sync_local_hosts(cfg):
        click.echo("Updated /etc/hosts")

    _prepare_runtime_credentials(cfg)

    if is_first_configure and not is_remote_kanidm(cfg):
        k_host, k_port = _parse_host_port(cfg["kanidm"]["bind_address"])
        k_reachable, _ = _probe_tcp(k_host, k_port, timeout=1.0)
        if not k_reachable and shutil.which("systemctl"):
            k_active, _ = _systemd_unit_state(SYSTEMD_UNITS["kanidm"])
            if k_active != "active":
                subprocess.run(["systemctl", "start", SYSTEMD_UNITS["kanidm"]], check=True)
        click.echo("Bootstrapping Kanidm OAuth2 client...")
        _bootstrap_kanidm(cfg, obj.output_dir)
        click.echo("Provisioned Kanidm OAuth2 client and synced oauth2-proxy secrets.")

    if cfg["caddy"].get("enabled", True):
        if token_file.is_file():
            click.echo("Running ACME certificate issuance/renewal...")
            _acme_renew(cfg)
        else:
            click.echo(
                f"Note: skipping ACME certificate renewal because DNS token file is missing at {token_file}.",
                err=True,
            )


@cli.command("set")
@click.argument("key")
@click.argument("value")
@click.pass_obj
def cmd_set(obj: _Ctx, key: str, value: str) -> None:
    """Set a dotted configuration KEY to VALUE and validate against the schema."""
    cfg = load_config(obj.config_path, mode_override=obj.mode_override)
    try:
        prev_val = get_dotted(cfg, key)
    except KeyError:
        prev_val = None
    try:
        updated = set_dotted(cfg, key, value)
    except (KeyError, ValueError) as exc:
        raise click.ClickException(str(exc)) from exc
    save_config(obj.config_path, updated)
    new_val = get_dotted(updated, key)
    display_val: Any = "<redacted>" if key == "site.worker_token" and new_val else new_val
    click.echo(f"{key} = {json.dumps(display_val)}")

    if (
        not is_app_mode(updated)
        and _is_acme_related_key(key)
        and new_val != prev_val
        and updated["caddy"].get("enabled", True)
        and not validate_config(updated, strict=True)
        and Path(updated["acme"]["token_file"]).is_file()
    ):
        render_stack(updated, obj.output_dir)
        click.echo("ACME-related setting changed; running certificate renewal...")
        _acme_renew(updated)


@cli.command("get")
@click.argument("key", required=False)
@click.option("--json", "as_json", is_flag=True, help="Print output as JSON.")
@click.pass_obj
def cmd_get(obj: _Ctx, key: str | None, as_json: bool) -> None:
    """Show the entire configuration or a specific dotted KEY."""
    cfg = load_config(obj.config_path, mode_override=obj.mode_override)
    try:
        val = cfg if key is None else get_dotted(cfg, key)
    except KeyError as exc:
        raise click.ClickException(str(exc)) from exc
    if as_json or isinstance(val, (dict, list, bool, int)):
        click.echo(json.dumps(val, indent=2))
    else:
        click.echo(val)


@cli.command("migrate")
@click.option("--no-render", is_flag=True, help="Migrate stack.toml without rendering service configs.")
@click.option("--no-sync-hosts", is_flag=True, help="Do not update /etc/hosts from local_hosts.")
@click.option("--dry-run", is_flag=True, help="Report planned migration/render changes without writing files.")
@click.option("--strict", is_flag=True, help="Exit non-zero if strict deployment fields are incomplete.")
@click.pass_obj
def cmd_migrate(
    obj: _Ctx,
    no_render: bool,
    no_sync_hosts: bool,
    dry_run: bool,
    strict: bool,
) -> None:
    """Safely migrate stack.toml to the current schema and atomically re-render service configs."""
    try:
        res = migrate_and_render(
            obj.config_path,
            obj.output_dir,
            mode_override=obj.mode_override,
            render=not no_render,
            sync_hosts=not no_sync_hosts,
            dry_run=dry_run,
            strict=strict,
        )
    except MigrationError as exc:
        raise click.ClickException(str(exc)) from exc

    prefix = "[dry-run] " if dry_run else ""
    if res.status == "skipped":
        click.echo(f"{prefix}No config file at {obj.config_path}; skipping migration.")
        return

    if res.backup_path is not None:
        click.echo(f"{prefix}Backed up {obj.config_path} to {res.backup_path}")
    for change in res.changes:
        click.echo(f"{prefix}Migrated: {change}")
    for warning in res.warnings:
        click.echo(f"{prefix}Warning: {warning}", err=True)
    for path in res.rendered_files:
        click.echo(f"{prefix}Rendered {path}")
    if res.hosts_updated:
        click.echo(f"{prefix}Updated /etc/hosts")
    if res.status == "unchanged":
        click.echo(f"{prefix}Config and rendered files are already up to date.")


def _require_standalone_mode(cfg: dict[str, Any], command_name: str) -> None:
    if is_app_mode(cfg):
        raise click.ClickException(
            f"`chobitsctl {command_name}` is only supported in standalone mode (`mode = 'standalone'` or `--mode standalone`); "
            "in application-only mode TLS/ACME, ingress, and Kanidm/OIDC are managed externally."
        )


@cli.command("bootstrap-kanidm")
@click.option(
    "--kanidm-config",
    type=click.Path(path_type=Path),
    default=None,
    help="Path to kanidm.toml (defaults to <output-dir>/kanidm.toml).",
)
@click.option("--kanidm-url", default=None, help="Override Kanidm HTTPS URL (defaults to bind_address).")
@click.pass_obj
def cmd_bootstrap_kanidm(obj: _Ctx, kanidm_config: Path | None, kanidm_url: str | None) -> None:
    """Declaratively provision the Chobits OAuth2 client in Kanidm and sync oauth2-proxy secrets."""
    cfg = load_config(obj.config_path, mode_override=obj.mode_override)
    _require_standalone_mode(cfg, "bootstrap-kanidm")
    errors = validate_config(cfg, strict=True)
    if errors:
        for err in errors:
            click.echo(f"ERROR: {err}", err=True)
        sys.exit(1)
    if is_remote_kanidm(cfg) and not kanidm_url:
        raise click.ClickException(
            "kanidm.use_remote is true; provision the OAuth2 client on the remote Kanidm host "
            "(or pass --kanidm-url with --kanidm-config to target a reachable admin endpoint)."
        )
    _bootstrap_kanidm(cfg, obj.output_dir, kanidm_config=kanidm_config, kanidm_url=kanidm_url)
    click.echo("Provisioned Kanidm OAuth2 client and synced oauth2-proxy secrets.")


@cli.group("user")
def user_group() -> None:
    """Create Kanidm users and generate passkey enrollment/reset links."""


@user_group.command("create")
@click.argument("username")
@click.option("--display-name", default=None, help="Display name (defaults to USERNAME).")
@click.option("--email", default=None, help="Email address attached to the Kanidm person.")
@click.option("--admin", "is_admin", is_flag=True, help="Grant Chobits site admin role to this user.")
@click.option("--ttl", default=3600, show_default=True, type=int, help="Reset token lifetime in seconds.")
@click.option(
    "--kanidm-config",
    type=click.Path(path_type=Path),
    default=None,
    help="Path to kanidm.toml (defaults to <output-dir>/kanidm.toml).",
)
@click.option(
    "--idm-admin-password-file",
    type=click.Path(path_type=Path),
    default=None,
    help="Read idm_admin password from file instead of running `kanidmd scripting recover-account`.",
)
@click.option("--kanidm-url", default=None, help="Override Kanidm HTTPS URL (defaults to bind_address).")
@click.pass_obj
def cmd_user_create(
    obj: _Ctx,
    username: str,
    display_name: str | None,
    email: str | None,
    is_admin: bool,
    ttl: int,
    kanidm_config: Path | None,
    idm_admin_password_file: Path | None,
    kanidm_url: str | None,
) -> None:
    """Create or update a Kanidm user, add to `chobits_users`, and print a passkey enrollment URL."""
    cfg = load_config(obj.config_path, mode_override=obj.mode_override)
    _require_standalone_mode(cfg, "user create")
    errors = validate_config(cfg, strict=True)
    if errors:
        for err in errors:
            click.echo(f"ERROR: {err}", err=True)
        sys.exit(1)

    client = _open_kanidm_client(
        cfg,
        obj.output_dir,
        kanidm_config=kanidm_config,
        idm_admin_password_file=idm_admin_password_file,
        kanidm_url=kanidm_url,
    )
    encoded = urllib.parse.quote(username, safe="")
    status, _, existing = client.request("GET", f"/v1/person/{encoded}")
    if status == 404 or (status == 200 and existing is None):
        c_status, _, c_data = client.request(
            "POST",
            "/v1/person",
            {"attrs": {"name": [username], "displayname": [display_name or username]}},
        )
        if c_status != 200:
            raise click.ClickException(f"Failed to create user '{username}' ({c_status}): {c_data}")
        click.echo(f"Created user '{username}'.")
    elif status == 200:
        if display_name is not None:
            u_status, _, u_data = client.request(
                "PUT", f"/v1/person/{encoded}/_attr/displayname", [display_name]
            )
            if u_status != 200:
                raise click.ClickException(
                    f"Failed to update display name for '{username}' ({u_status}): {u_data}"
                )
        click.echo(f"User '{username}' already exists.")
    else:
        raise click.ClickException(f"Failed to look up user '{username}' ({status}): {existing}")

    if email is not None and email.strip():
        m_status, _, m_data = client.request(
            "PUT", f"/v1/person/{encoded}/_attr/mail", [email.strip()]
        )
        if m_status != 200:
            raise click.ClickException(
                f"Failed to set email for '{username}' ({m_status}): {m_data}"
            )

    p_status, _, person = client.request("GET", f"/v1/person/{encoded}")
    if p_status != 200 or not isinstance(person, dict) or not isinstance(person.get("attrs"), dict):
        raise click.ClickException(f"Failed to read user '{username}' attributes ({p_status}): {person}")
    attrs = person["attrs"]
    uuids = attrs.get("uuid") or []
    if not uuids:
        raise click.ClickException(f"User '{username}' has no uuid attribute in Kanidm.")
    uuid = uuids[0]
    spns = attrs.get("spn") or [username]
    spn = spns[0]

    g_status, _, group_obj = client.request("GET", "/v1/group/chobits_users")
    if g_status == 404 or (g_status == 200 and group_obj is None):
        raise click.ClickException(
            "Group 'chobits_users' not found in Kanidm; run `chobitsctl bootstrap-kanidm` or `chobitsctl up` first."
        )
    if g_status != 200 or not isinstance(group_obj, dict):
        raise click.ClickException(f"Failed to inspect group 'chobits_users' ({g_status}): {group_obj}")

    raw_members = (group_obj.get("attrs") or {}).get("member") or []
    member_list = raw_members if isinstance(raw_members, list) else []
    already_member = any(
        m == username or m == spn or (isinstance(m, str) and m.startswith(f"{username}@"))
        for m in member_list
    )
    if not already_member:
        a_status, _, a_data = client.request(
            "POST", "/v1/group/chobits_users/_attr/member", [username]
        )
        if a_status != 200:
            raise click.ClickException(
                f"Failed to add '{username}' to chobits_users ({a_status}): {a_data}"
            )

    if is_admin:
        identity = f"oidc:{kanidm_issuer_url(cfg)}|{uuid}"
        if identity not in cfg["site"]["admins"]:
            cfg["site"]["admins"].append(identity)
            save_config(obj.config_path, cfg)
            render_stack(cfg, obj.output_dir)
            if shutil.which("systemctl") and _systemd_unit_state(SYSTEMD_UNITS["chobits"])[0] == "active":
                subprocess.run(["systemctl", "restart", SYSTEMD_UNITS["chobits"]], check=True)
        click.echo(f"Granted admin role: {identity}")

    url = _create_reset_url(client, cfg, username, ttl)
    click.echo(f"Passkey enrollment URL (valid {ttl}s):")
    click.echo(url)


@user_group.command("reset")
@click.argument("username")
@click.option("--ttl", default=3600, show_default=True, type=int, help="Reset token lifetime in seconds.")
@click.option(
    "--kanidm-config",
    type=click.Path(path_type=Path),
    default=None,
    help="Path to kanidm.toml (defaults to <output-dir>/kanidm.toml).",
)
@click.option(
    "--idm-admin-password-file",
    type=click.Path(path_type=Path),
    default=None,
    help="Read idm_admin password from file instead of running `kanidmd scripting recover-account`.",
)
@click.option("--kanidm-url", default=None, help="Override Kanidm HTTPS URL (defaults to bind_address).")
@click.pass_obj
def cmd_user_reset(
    obj: _Ctx,
    username: str,
    ttl: int,
    kanidm_config: Path | None,
    idm_admin_password_file: Path | None,
    kanidm_url: str | None,
) -> None:
    """Generate a new passkey enrollment/reset URL for an existing Kanidm user."""
    cfg = load_config(obj.config_path, mode_override=obj.mode_override)
    _require_standalone_mode(cfg, "user reset")
    errors = validate_config(cfg, strict=True)
    if errors:
        for err in errors:
            click.echo(f"ERROR: {err}", err=True)
        sys.exit(1)

    client = _open_kanidm_client(
        cfg,
        obj.output_dir,
        kanidm_config=kanidm_config,
        idm_admin_password_file=idm_admin_password_file,
        kanidm_url=kanidm_url,
    )
    encoded = urllib.parse.quote(username, safe="")
    status, _, person = client.request("GET", f"/v1/person/{encoded}")
    if status == 404 or (status == 200 and person is None):
        raise click.ClickException(f"User '{username}' not found.")
    if status != 200:
        raise click.ClickException(f"Failed to look up user '{username}' ({status}): {person}")

    url = _create_reset_url(client, cfg, username, ttl)
    click.echo(f"Passkey reset URL (valid {ttl}s):")
    click.echo(url)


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
    cfg = load_config(obj.config_path, mode_override=obj.mode_override)
    _require_standalone_mode(cfg, "acme-renew")
    errors = validate_config(cfg, strict=True)
    if errors:
        for err in errors:
            click.echo(f"ERROR: {err}", err=True)
        sys.exit(1)

    _acme_renew(cfg, no_reload=no_reload, caddy_unit=caddy_unit)


def _prepare_runtime_credentials(cfg: dict[str, Any]) -> None:
    if not is_remote_kanidm(cfg):
        _ensure_kanidm_loopback_cert(cfg)
    _ensure_oauth2_cookie_secret(Path(cfg["oauth2_proxy"]["secrets_file"]))


def _enabled_units(cfg: dict[str, Any]) -> list[str]:
    if is_app_mode(cfg):
        return [SYSTEMD_UNITS["chobits"]]
    units: list[str] = []
    if not is_remote_kanidm(cfg):
        units.append(SYSTEMD_UNITS["kanidm"])
    units.extend(
        [
            SYSTEMD_UNITS["oauth2-proxy"],
            SYSTEMD_UNITS["chobits"],
        ]
    )
    if cfg["caddy"].get("enabled", True):
        units.extend([SYSTEMD_UNITS["caddy"], "chobits-acme.timer"])
    return units


def _missing_tls_certs(cfg: dict[str, Any]) -> list[str]:
    cert_dir = cfg["acme"]["cert_dir"]
    missing: list[str] = []
    for domain in _managed_acme_domains(cfg):
        crt_path, key_path = lego_cert_paths(cert_dir, domain)
        if not (crt_path.is_file() and key_path.is_file()):
            missing.append(domain)
    return missing


@cli.command("up")
@click.pass_obj
def cmd_up(obj: _Ctx) -> None:
    """Render configs, initialize local secrets, and start configured service(s)."""
    source = _runtime_source(obj, _runtime_env(obj).get("CHOBITS_CONFIG_FILE", ""))
    if source is not None and source != obj.config_path:
        subprocess.run(["systemctl", "start", SYSTEMD_UNITS["chobits"]], check=True)
        return
    cfg = load_config(obj.config_path, mode_override=obj.mode_override)
    errors = validate_config(cfg, strict=True)
    if errors:
        for err in errors:
            click.echo(f"ERROR: {err}", err=True)
        sys.exit(1)

    if is_app_mode(cfg):
        if obj.config_path.exists():
            render_stack(cfg, obj.output_dir)
        subprocess.run(["systemctl", "start", SYSTEMD_UNITS["chobits"]], check=True)
        return

    render_stack(cfg, obj.output_dir)
    sync_local_hosts(cfg)
    _prepare_runtime_credentials(cfg)
    caddy_enabled = bool(cfg["caddy"].get("enabled", True))
    if caddy_enabled:
        missing = _missing_tls_certs(cfg)
        if missing:
            click.echo(f"Issuing missing TLS certificates for: {', '.join(missing)}...")
            res = subprocess.run(["systemctl", "start", "chobits-acme.service"], check=False)
            if res.returncode != 0:
                raise click.ClickException(
                    "chobits-acme.service failed; check 'journalctl -u chobits-acme -n 50'."
                )

    remote_kanidm = is_remote_kanidm(cfg)
    phase1: list[str] = []
    if not remote_kanidm:
        phase1.append(SYSTEMD_UNITS["kanidm"])
    if caddy_enabled:
        phase1.extend([SYSTEMD_UNITS["caddy"], "chobits-acme.timer"])
    if phase1:
        subprocess.run(["systemctl", "start", *phase1], check=True)

    secrets_file = Path(cfg["oauth2_proxy"]["secrets_file"])
    if not _get_env_var(secrets_file, "OAUTH2_PROXY_CLIENT_SECRET"):
        if remote_kanidm:
            raise click.ClickException(
                f"kanidm.use_remote is true, but OAUTH2_PROXY_CLIENT_SECRET is missing in {secrets_file}; "
                f"register OAuth2 client '{cfg['kanidm']['oauth2_client_id']}' on the remote Kanidm IdP "
                f"and place its client secret in {secrets_file}."
            )
        click.echo("Bootstrapping Kanidm OAuth2 client...")
        _bootstrap_kanidm(cfg, obj.output_dir)

    idp_domain = (cfg.get("idp_domain") or "").strip()
    if idp_domain:
        try:
            socket.getaddrinfo(idp_domain, None)
        except OSError:
            click.echo(
                f"Warning: {idp_domain} does not resolve yet; oauth2-proxy will retry until DNS or local_hosts is configured.",
                err=True,
            )

    subprocess.run(
        ["systemctl", "start", SYSTEMD_UNITS["oauth2-proxy"], SYSTEMD_UNITS["chobits"]],
        check=True,
    )


@cli.command("down")
@click.pass_obj
def cmd_down(obj: _Ctx) -> None:
    """Stop active Chobits systemd unit(s)."""
    source = _runtime_source(obj, _runtime_env(obj).get("CHOBITS_CONFIG_FILE", ""))
    if source != obj.config_path or is_app_mode(load_config(obj.config_path, mode_override=obj.mode_override)):
        subprocess.run(["systemctl", "stop", SYSTEMD_UNITS["chobits"]], check=True)
        return
    units = [
        "chobits-acme.timer",
        SYSTEMD_UNITS["caddy"],
        SYSTEMD_UNITS["chobits"],
        SYSTEMD_UNITS["oauth2-proxy"],
        SYSTEMD_UNITS["kanidm"],
    ]
    subprocess.run(["systemctl", "stop", *units], check=True)


@cli.command("restart")
@click.pass_obj
def cmd_restart(obj: _Ctx) -> None:
    """Re-render configs and restart enabled systemd unit(s)."""
    source = _runtime_source(obj, _runtime_env(obj).get("CHOBITS_CONFIG_FILE", ""))
    if source is not None and source != obj.config_path:
        subprocess.run(["systemctl", "restart", SYSTEMD_UNITS["chobits"]], check=True)
        return
    cfg = load_config(obj.config_path, mode_override=obj.mode_override)
    errors = validate_config(cfg, strict=True)
    if errors:
        for err in errors:
            click.echo(f"ERROR: {err}", err=True)
        sys.exit(1)

    if is_app_mode(cfg):
        if obj.config_path.exists():
            render_stack(cfg, obj.output_dir)
        subprocess.run(["systemctl", "restart", SYSTEMD_UNITS["chobits"]], check=True)
        return

    render_stack(cfg, obj.output_dir)
    _prepare_runtime_credentials(cfg)
    subprocess.run(["systemctl", "restart", *_enabled_units(cfg)], check=True)


@cli.command("status")
@click.option("--json", "as_json", is_flag=True, help="Output status as JSON.")
@click.pass_obj
def cmd_status(obj: _Ctx, as_json: bool) -> None:
    """Run diagnostic checks and report systemd state and live health."""
    env = _runtime_env(obj)
    cfg = _load_status_config(obj, env)
    checks = _collect_doctor_checks(cfg, env)
    report = _collect_status(cfg)
    if as_json:
        payload = {
            "mode": report["mode"],
            "healthy": report["healthy"],
            "checks": checks,
            "components": report["components"],
        }
        click.echo(json.dumps(payload, indent=2))
    else:
        for chk in checks:
            prefix = "[OK]  " if chk["ok"] else "[WARN]"
            click.echo(f"{prefix} {chk['message']}")
        click.echo("")
        click.echo(f"{'COMPONENT':<14} {'UNIT':<30} {'STATE':<18} {'HEALTH':<8} DETAIL")
        for comp in report["components"]:
            state = f"{comp['active_state']}({comp['sub_state']})"
            health = "OK" if comp["healthy"] else "FAIL"
            click.echo(
                f"{comp['name']:<14} {comp['unit']:<30} {state:<18} {health:<8} {comp['detail']}"
            )
    if not report["healthy"]:
        sys.exit(1)


def main() -> None:
    cli()


if __name__ == "__main__":
    main()
