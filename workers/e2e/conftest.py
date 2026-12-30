"""Pytest fixtures for black-box worker E2E tests against a live `chobits` server."""

from __future__ import annotations

from collections.abc import Callable, Iterator
from dataclasses import dataclass, field
import hashlib
import http.client
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from typing import Any
import urllib.parse
import urllib.request

import pytest

E2E_DIR = Path(__file__).resolve().parent
WORKERS_DIR = E2E_DIR.parent
REPO_ROOT = WORKERS_DIR.parent
FAKES_DIR = E2E_DIR / "fakes"

DEFAULT_ISSUER = "https://idp.example"
DEFAULT_SUBJECT = "sub-owner"


def _allocate_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def resolve_chobits_bin() -> Path:
    explicit = os.environ.get("CHOBITS_BIN")
    if explicit:
        path = Path(explicit)
        if not path.is_file():
            raise FileNotFoundError(f"CHOBITS_BIN does not exist: {path}")
        return path

    target_roots: list[Path] = []
    env_target = os.environ.get("CARGO_TARGET_DIR", "").strip()
    if env_target:
        target_roots.append(Path(env_target))
    target_roots.append(REPO_ROOT / "target")
    for target_root in target_roots:
        for profile in ("debug", "release"):
            candidate = target_root / profile / "chobits"
            if candidate.is_file() and os.access(candidate, os.X_OK):
                return candidate

    found = shutil.which("chobits")
    if found:
        return Path(found)

    raise RuntimeError(
        "Could not locate `chobits` binary via CHOBITS_BIN, CARGO_TARGET_DIR, target/{debug,release}/chobits, or PATH"
    )


def resolve_service_bin(
    bin_name: str,
    env_var: str,
    chobits_bin: Path | None = None,
) -> Path:
    explicit = os.environ.get(env_var)
    if explicit:
        path = Path(explicit)
        if not path.is_file():
            raise FileNotFoundError(f"{env_var} does not exist: {path}")
        return path

    if chobits_bin is not None:
        sibling = chobits_bin.parent / bin_name
        if sibling.is_file() and os.access(sibling, os.X_OK):
            return sibling

    target_roots: list[Path] = []
    env_target = os.environ.get("CARGO_TARGET_DIR", "").strip()
    if env_target:
        target_roots.append(Path(env_target))
    target_roots.append(REPO_ROOT / "target")
    for target_root in target_roots:
        for profile in ("debug", "release"):
            candidate = target_root / profile / bin_name
            if candidate.is_file() and os.access(candidate, os.X_OK):
                return candidate

    found = shutil.which(bin_name)
    if found:
        return Path(found)

    raise RuntimeError(
        f"Could not locate `{bin_name}` binary via {env_var}, beside `chobits`, CARGO_TARGET_DIR, target/{{debug,release}}/{bin_name}, or PATH"
    )


def _http_origin_request(
    origin: str,
    method: str,
    path: str,
    body: bytes | None = None,
    headers: dict[str, str] | None = None,
    *,
    timeout: float = 10.0,
) -> tuple[int, bytes, http.client.HTTPMessage]:
    parsed = urllib.parse.urlparse(origin)
    host = parsed.hostname or "127.0.0.1"
    if parsed.scheme == "https":
        conn: http.client.HTTPConnection = http.client.HTTPSConnection(
            host,
            parsed.port or 443,
            timeout=timeout,
        )
    else:
        conn = http.client.HTTPConnection(
            host,
            parsed.port or 80,
            timeout=timeout,
        )
    try:
        conn.request(method, path, body=body, headers=headers or {})
        resp = conn.getresponse()
        raw = resp.read()
        return resp.status, raw, resp.headers
    finally:
        conn.close()


def resolve_worker_command(worker_bin_name: str) -> tuple[list[str], dict[str, str]]:
    bin_dir = os.environ.get("CHOBITS_WORKERS_BIN_DIR")
    if bin_dir:
        candidate = Path(bin_dir) / worker_bin_name
        if not candidate.is_file():
            raise FileNotFoundError(f"Worker binary missing in CHOBITS_WORKERS_BIN_DIR: {candidate}")
        return [str(candidate)], {}

    target_roots: list[Path] = []
    env_target = os.environ.get("CARGO_TARGET_DIR", "").strip()
    if env_target:
        target_roots.append(Path(env_target))
    target_roots.append(WORKERS_DIR / "target")
    for target_root in target_roots:
        for profile in ("debug", "release"):
            candidate = target_root / profile / worker_bin_name
            if candidate.is_file() and os.access(candidate, os.X_OK):
                return [str(candidate)], {}

    found = shutil.which(worker_bin_name)
    if found:
        return [found], {}

    raise RuntimeError(
        f"Could not locate {worker_bin_name} via CHOBITS_WORKERS_BIN_DIR, CARGO_TARGET_DIR, {WORKERS_DIR}/target/{{debug,release}}, or PATH"
    )


_BWRAP_SAFE_FAKE_DIRS: list[Path] = []


@pytest.fixture(autouse=True)
def _cleanup_bwrap_safe_fakes() -> Iterator[None]:
    try:
        yield
    finally:
        while _BWRAP_SAFE_FAKE_DIRS:
            d = _BWRAP_SAFE_FAKE_DIRS.pop()
            shutil.rmtree(d, ignore_errors=True)


def make_fake_cli(
    tmp_path: Path,
    script_stem: str,
    extra_env: dict[str, str] | None = None,
) -> Path:
    script_path = FAKES_DIR / f"{script_stem}.py"
    if not script_path.is_file():
        raise FileNotFoundError(f"Fake CLI script not found: {script_path}")

    wrapper_dir = tmp_path
    # `bwrap --ro-bind / / --tmpfs /tmp` masks `/tmp`, so when pytest's `tmp_path` lives under
    # `/tmp` we place the read-only fake CLI wrapper outside `/tmp` under `workers/target/`.
    if str(tmp_path.resolve()).startswith("/tmp/") and (WORKERS_DIR / "target").is_dir():
        fakes_root = WORKERS_DIR / "target" / ".pytest-fakes"
        fakes_root.mkdir(parents=True, exist_ok=True)
        wrapper_dir = Path(tempfile.mkdtemp(prefix=f"{script_stem}-", dir=fakes_root))
        _BWRAP_SAFE_FAKE_DIRS.append(wrapper_dir)

    wrapper = wrapper_dir / script_stem
    lines = [
        f"#!{sys.executable}",
        "import os, runpy",
    ]
    for key, val in (extra_env or {}).items():
        lines.append(f"os.environ[{key!r}] = {val!r}")
    lines.append(f"runpy.run_path({str(script_path)!r}, run_name='__main__')")
    wrapper.write_text("\n".join(lines) + "\n", encoding="utf-8")
    wrapper.chmod(0o755)
    return wrapper


class _UnixHTTPConnection(http.client.HTTPConnection):
    def __init__(self, socket_path: Path, timeout: float = 10.0) -> None:
        super().__init__("localhost", timeout=timeout)
        self._socket_path = str(socket_path)

    def connect(self) -> None:
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(self.timeout)
        sock.connect(self._socket_path)
        self.sock = sock


def wait_until(
    predicate: Callable[[], Any],
    *,
    timeout: float = 15.0,
    interval: float = 0.05,
    description: str = "condition",
    on_timeout: Callable[[], str] | None = None,
) -> Any:
    deadline = time.monotonic() + timeout
    last_err: Exception | None = None
    while time.monotonic() < deadline:
        try:
            result = predicate()
            if result:
                return result
        except Exception as err:  # noqa: BLE001
            last_err = err
        time.sleep(interval)

    details = f"Timed out after {timeout:.1f}s waiting for {description}"
    if last_err is not None:
        details += f" (last error: {last_err})"
    if on_timeout is not None:
        extra = on_timeout()
        if extra:
            details += f"\n{extra}"
    raise AssertionError(details)


def _start_server(args: list[str], env: dict[str, str], log: Path) -> subprocess.Popen[str]:
    with log.open("a", encoding="utf-8") as output:
        return subprocess.Popen(
            args,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=output,
            stderr=subprocess.STDOUT,
            text=True,
        )


@dataclass
class LiveSite:
    site_id: str
    worker_token: str
    worker_url: str
    share_origin: str
    workspace_origin: str
    proxy_socket: Path
    state_dir: Path
    workspaces_dir: Path
    owner_address: str
    server_proc: subprocess.Popen[str]
    server_log: Path
    server_env: dict[str, str]
    share_proc: subprocess.Popen[str] | None = None
    share_log: Path | None = None
    workspace_proc: subprocess.Popen[str] | None = None
    workspace_log: Path | None = None
    _worker_procs: list[tuple[str, subprocess.Popen[str], Path]] = field(default_factory=list)

    def restart_server(self) -> None:
        self.server_proc.terminate()
        self.server_proc.wait(timeout=5)
        self.server_proc = _start_server(self.server_proc.args, self.server_env, self.server_log)
        self.wait_for_startup()
        self.wait_for_services_ready()

    def wait_for_startup(self) -> None:
        def _ready() -> bool:
            if self.server_proc.poll() is not None:
                raise RuntimeError(f"chobits exited early ({self.server_proc.returncode})")
            if not self.proxy_socket.exists():
                return False
            with urllib.request.urlopen(f"{self.worker_url}/fed/v1/health", timeout=2) as resp:
                if resp.status != 200:
                    return False
            health = self.api("GET", "/fed/v1/health")
            return bool(health)

        self.wait_for(f"{self.site_id} server startup", _ready, timeout=15.0)

    def wait_for_services_ready(self) -> None:
        def _services_ready() -> bool:
            if self.server_proc.poll() is not None:
                raise RuntimeError(f"chobits exited early ({self.server_proc.returncode})")
            if self.share_proc is not None and self.share_proc.poll() is not None:
                raise RuntimeError(f"babylon exited early ({self.share_proc.returncode})")
            if self.workspace_proc is not None and self.workspace_proc.poll() is not None:
                raise RuntimeError(f"aigis exited early ({self.workspace_proc.returncode})")
            status, payload = self.worker_raw_api("GET", "/readyz")
            return (
                status == 200
                and isinstance(payload, dict)
                and bool(payload.get("ready"))
                and payload.get("babylon") == "ok"
                and payload.get("aigis") in ("ok", "disabled")
            )

        self.wait_for(f"{self.site_id} separated services ready", _services_ready, timeout=15.0)

    def raw_api(
        self,
        method: str,
        path: str,
        body: Any = None,
        *,
        issuer: str = DEFAULT_ISSUER,
        subject: str = DEFAULT_SUBJECT,
        extra_headers: dict[str, str] | None = None,
    ) -> tuple[int, Any]:
        headers = {
            "Accept": "application/json",
            "x-auth-issuer": issuer,
            "x-auth-subject": subject,
        }
        if extra_headers:
            headers.update(extra_headers)
        payload: bytes | None = None
        if body is not None:
            payload = json.dumps(body).encode("utf-8")
            headers["Content-Type"] = "application/json"

        conn = _UnixHTTPConnection(self.proxy_socket)
        try:
            conn.request(method, path, body=payload, headers=headers)
            resp = conn.getresponse()
            raw = resp.read().decode("utf-8")
        finally:
            conn.close()

        parsed = json.loads(raw) if raw.strip() else None
        return resp.status, parsed

    def api(
        self,
        method: str,
        path: str,
        body: Any = None,
        *,
        issuer: str = DEFAULT_ISSUER,
        subject: str = DEFAULT_SUBJECT,
        extra_headers: dict[str, str] | None = None,
    ) -> Any:
        status, parsed = self.raw_api(
            method,
            path,
            body,
            issuer=issuer,
            subject=subject,
            extra_headers=extra_headers,
        )
        if not (200 <= status < 300):
            raise RuntimeError(f"{method} {path} failed with HTTP {status}: {json.dumps(parsed)}")
        return parsed

    def worker_raw_api(
        self,
        method: str,
        path: str,
        body: Any = None,
        *,
        token: str | None = None,
        extra_headers: dict[str, str] | None = None,
    ) -> tuple[int, Any]:
        parsed_url = urllib.parse.urlparse(self.worker_url)
        conn = http.client.HTTPConnection(
            parsed_url.hostname or "127.0.0.1",
            parsed_url.port or 8787,
            timeout=10.0,
        )
        headers = {
            "Accept": "application/json",
            "Authorization": f"Bearer {token if token is not None else self.worker_token}",
        }
        if extra_headers:
            headers.update(extra_headers)
        payload: bytes | None = None
        if body is not None:
            payload = json.dumps(body).encode("utf-8")
            headers["Content-Type"] = "application/json"
        try:
            conn.request(method, path, body=payload, headers=headers)
            resp = conn.getresponse()
            raw = resp.read().decode("utf-8")
        finally:
            conn.close()
        if not raw.strip():
            return resp.status, None
        ctype = resp.headers.get("Content-Type", "")
        if "json" in ctype or raw.lstrip().startswith(("{", "[")):
            try:
                return resp.status, json.loads(raw)
            except json.JSONDecodeError:
                return resp.status, raw
        return resp.status, raw

    def worker_api(
        self,
        method: str,
        path: str,
        body: Any = None,
        *,
        token: str | None = None,
        extra_headers: dict[str, str] | None = None,
    ) -> Any:
        status, parsed = self.worker_raw_api(
            method,
            path,
            body,
            token=token,
            extra_headers=extra_headers,
        )
        if not (200 <= status < 300):
            raise RuntimeError(f"{method} {path} failed with HTTP {status}: {parsed}")
        return parsed

    def request_studio_grant(
        self,
        service: str,
        method: str,
        path: str,
        *,
        query: dict[str, str] | None = None,
        thread_id: str | None = None,
        intent: dict[str, Any] | None = None,
        issuer: str = DEFAULT_ISSUER,
        subject: str = DEFAULT_SUBJECT,
    ) -> dict[str, Any]:
        payload: dict[str, Any] = {
            "service": service,
            "method": method,
            "path": path,
            "query": query if query is not None else {},
            "threadId": thread_id,
        }
        if intent is not None:
            payload["intent"] = intent
        return dict(
            self.api(
                "POST",
                "/fed/v1/studio/grants",
                payload,
                issuer=issuer,
                subject=subject,
            )
        )

    def request_agent_grant(
        self,
        agent_token: str,
        service: str,
        method: str,
        path: str,
        *,
        query: dict[str, str] | None = None,
        intent: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        payload: dict[str, Any] = {
            "service": service,
            "method": method,
            "path": path,
            "query": query if query is not None else {},
        }
        if intent is not None:
            payload["intent"] = intent
        return dict(
            self.worker_api(
                "POST",
                "/fed/v1/agent/grants",
                payload,
                token=agent_token,
            )
        )

    def share_raw_api(
        self,
        method: str,
        path: str,
        body: bytes | None = None,
        *,
        token: str | None = None,
        extra_headers: dict[str, str] | None = None,
        origin: str | None = None,
    ) -> tuple[int, bytes]:
        headers: dict[str, str] = {"Accept": "application/json"}
        if token is not None:
            headers["Authorization"] = f"Bearer {token}"
        if extra_headers:
            headers.update(extra_headers)
        status, raw, _resp_headers = _http_origin_request(
            origin or self.share_origin,
            method,
            path,
            body=body,
            headers=headers,
        )
        return status, raw

    def upload_blob(
        self,
        name: str,
        data: bytes,
        *,
        thread_id: str | None = None,
        media_type: str = "application/octet-stream",
        issuer: str = DEFAULT_ISSUER,
        subject: str = DEFAULT_SUBJECT,
    ) -> dict[str, Any]:
        sha256 = hashlib.sha256(data).hexdigest()
        grant_resp = self.request_studio_grant(
            "babylon",
            "POST",
            "/fed/v1/blobs",
            query={"name": name},
            thread_id=thread_id,
            intent={
                "media_type": media_type,
                "size_bytes": len(data),
                "sha256": sha256,
            },
            issuer=issuer,
            subject=subject,
        )
        grant = str(grant_resp["grant"])
        origin = str(
            grant_resp.get("babylonOrigin")
            or grant_resp.get("origin")
            or self.share_origin
        )
        encoded_name = urllib.parse.quote(name, safe="")
        status, raw = self.share_raw_api(
            "POST",
            f"/fed/v1/blobs?name={encoded_name}",
            body=data,
            token=grant,
            extra_headers={"Content-Type": media_type},
            origin=origin,
        )
        if not (200 <= status < 300):
            raise RuntimeError(
                f"POST {origin}/fed/v1/blobs failed with HTTP {status}: {raw.decode('utf-8', errors='replace')}"
            )
        return dict(json.loads(raw.decode("utf-8")))

    def upload_blob_agent(
        self,
        agent_token: str,
        name: str,
        data: bytes,
        *,
        media_type: str = "application/octet-stream",
    ) -> dict[str, Any]:
        sha256 = hashlib.sha256(data).hexdigest()
        grant_resp = self.request_agent_grant(
            agent_token,
            "babylon",
            "POST",
            "/fed/v1/blobs",
            query={"name": name},
            intent={
                "media_type": media_type,
                "size_bytes": len(data),
                "sha256": sha256,
            },
        )
        grant = str(grant_resp["grant"])
        origin = str(grant_resp.get("babylonOrigin") or grant_resp.get("origin"))
        encoded_name = urllib.parse.quote(name, safe="")
        status, raw = self.share_raw_api(
            "POST",
            f"/fed/v1/blobs?name={encoded_name}",
            body=data,
            token=grant,
            extra_headers={"Content-Type": media_type},
            origin=origin,
        )
        if not (200 <= status < 300):
            raise RuntimeError(
                f"POST {origin}/fed/v1/blobs (agent) failed with HTTP {status}: {raw.decode('utf-8', errors='replace')}"
            )
        return dict(json.loads(raw.decode("utf-8")))

    def download_blob_agent(
        self,
        agent_token: str,
        sha256: str,
    ) -> tuple[int, bytes]:
        grant_resp = self.request_agent_grant(
            agent_token,
            "babylon",
            "GET",
            f"/fed/v1/blobs/{sha256}",
            query={},
        )
        grant = str(grant_resp["grant"])
        origin = str(grant_resp.get("babylonOrigin") or grant_resp.get("origin"))
        return self.share_raw_api(
            "GET",
            f"/fed/v1/blobs/{sha256}",
            token=grant,
            origin=origin,
        )

    def create_thread(
        self,
        title: str,
        prompt: str = "",
        *,
        project_id: str | None = None,
        summary_agent: str | None = None,
        issuer: str = DEFAULT_ISSUER,
        subject: str = DEFAULT_SUBJECT,
    ) -> dict[str, Any]:
        payload: dict[str, Any] = {"title": title}
        if prompt:
            payload["prompt"] = prompt
        if project_id is not None:
            payload["projectId"] = project_id
        if summary_agent is not None:
            payload["summaryAgent"] = summary_agent
        return dict(self.api("POST", "/fed/v1/threads", payload, issuer=issuer, subject=subject))

    def get_thread(
        self,
        thread_id: str,
        *,
        include_folded: bool = False,
        issuer: str = DEFAULT_ISSUER,
        subject: str = DEFAULT_SUBJECT,
    ) -> dict[str, Any]:
        qs = "?include_folded=true" if include_folded else ""
        return dict(self.api("GET", f"/fed/v1/threads/{thread_id}{qs}", issuer=issuer, subject=subject))

    def create_post(
        self,
        thread_id: str,
        body: str,
        *,
        in_reply_to: int | None = None,
        attachments: list[dict[str, Any]] | None = None,
        issuer: str = DEFAULT_ISSUER,
        subject: str = DEFAULT_SUBJECT,
    ) -> dict[str, Any]:
        payload: dict[str, Any] = {"body": body}
        if in_reply_to is not None:
            payload["inReplyTo"] = in_reply_to
        if attachments:
            payload["attachments"] = attachments
        return dict(
            self.api(
                "POST",
                f"/fed/v1/threads/{thread_id}/posts",
                payload,
                issuer=issuer,
                subject=subject,
            )
        )

    def invite(
        self,
        thread_id: str,
        invitee: str,
        *,
        role: str = "talk",
        issuer: str = DEFAULT_ISSUER,
        subject: str = DEFAULT_SUBJECT,
    ) -> dict[str, Any]:
        return dict(
            self.api(
                "POST",
                f"/fed/v1/threads/{thread_id}/invitations",
                {"invitee": invitee, "role": role},
                issuer=issuer,
                subject=subject,
            )
        )

    def decide_invitation(
        self,
        invitation_id: str,
        decision: str,
        *,
        issuer: str = DEFAULT_ISSUER,
        subject: str = DEFAULT_SUBJECT,
    ) -> dict[str, Any]:
        return dict(
            self.api(
                "POST",
                f"/fed/v1/invitations/{invitation_id}/decide",
                {"decision": decision},
                issuer=issuer,
                subject=subject,
            )
        )

    def spawn_worker(
        self,
        worker_bin_name: str,
        *,
        worker_id: str,
        harness_name: str,
        extra_env: dict[str, str],
        connect_args: tuple[str, ...] = (),
    ) -> subprocess.Popen[str]:
        cmd, base_env = resolve_worker_command(worker_bin_name)
        worker_state = self.state_dir / f"{worker_id}-state"
        worker_home = self.state_dir / f"{worker_id}-home"
        worker_home.mkdir(parents=True, exist_ok=True)
        worker_log = self.state_dir / f"{worker_id}.log"

        env = os.environ.copy()
        for scrubbed in (
            "CHOBITS_BWRAP_BIN",
            "CHOBITS_CONFIG_FILE",
            "CHOBITS_SANDBOX_MASK_PATHS",
            "CHOBITS_AUTH_GATEWAY_SOCKET",
            "CHOBITS_WORKER_TOKEN_FILE",
            "CREDENTIALS_DIRECTORY",
        ):
            env.pop(scrubbed, None)
        env.update(base_env)
        env.update(
            {
                "HOME": str(worker_home),
                "CHOBITS_WORKER_TOKEN": self.worker_token,
                "CHOBITS_WORKER_ID": worker_id,
                "CHOBITS_HARNESS_NAME": harness_name,
                "CHOBITS_STATE_DIR": str(worker_state),
                "CHOBITS_WORKSPACES_DIR": str(self.workspaces_dir),
                "CHOBITS_SYSTEM_CONFIG_DIR": str(worker_state / "etc-chobits"),
                "XDG_CONFIG_HOME": str(worker_state / "xdg-config"),
                "XDG_DATA_HOME": str(worker_state / "xdg-data"),
                "XDG_STATE_HOME": str(worker_state / "xdg-state"),
                "XDG_CACHE_HOME": str(worker_state / "xdg-cache"),
                "CHOBITS_POLL_INTERVAL_MS": "50",
                "CHOBITS_HEARTBEAT_INTERVAL_MS": "500",
            }
        )
        env.update(extra_env)

        log_fh = worker_log.open("w", encoding="utf-8")
        proc = subprocess.Popen(
            [*cmd, "connect", self.worker_url, *connect_args],
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=log_fh,
            stderr=subprocess.STDOUT,
            text=True,
        )
        log_fh.close()
        self._worker_procs.append((worker_id, proc, worker_log))
        return proc

    def diagnostic_logs(self) -> str:
        sections: list[str] = []
        if self.server_log.is_file():
            sections.append(f"--- chobits ({self.site_id}) log ---\n{self.server_log.read_text(encoding='utf-8', errors='replace')[-4000:]}")
        if self.share_log is not None and self.share_log.is_file():
            sections.append(f"--- babylon ({self.site_id}) log ---\n{self.share_log.read_text(encoding='utf-8', errors='replace')[-4000:]}")
        if self.workspace_log is not None and self.workspace_log.is_file():
            sections.append(f"--- aigis ({self.site_id}) log ---\n{self.workspace_log.read_text(encoding='utf-8', errors='replace')[-4000:]}")
        for wid, _proc, wlog in self._worker_procs:
            if wlog.is_file():
                sections.append(f"--- worker ({wid}) log ---\n{wlog.read_text(encoding='utf-8', errors='replace')[-4000:]}")
        return "\n".join(sections)

    def wait_for(self, description: str, predicate: Callable[[], Any], timeout: float = 15.0) -> Any:
        return wait_until(
            predicate,
            timeout=timeout,
            description=description,
            on_timeout=self.diagnostic_logs,
        )

    def close(self) -> None:
        for _wid, proc, _wlog in reversed(self._worker_procs):
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=5)
        for proc in (self.server_proc, self.share_proc, self.workspace_proc):
            if proc is not None and proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=5)


@pytest.fixture
def start_live_site(tmp_path: Path) -> Iterator[Callable[[str, str], LiveSite]]:
    active_sites: list[LiveSite] = []
    sock_tmpdirs: list[tempfile.TemporaryDirectory[str]] = []

    def _factory(site_id: str, worker_token: str, *, max_permission: str | None = None) -> LiveSite:
        # Keep Unix domain socket path well below Linux's 108-byte sun_path limit.
        sock_dir = tempfile.TemporaryDirectory(prefix="chobits-sock-")
        sock_tmpdirs.append(sock_dir)
        proxy_socket = Path(sock_dir.name) / "http.sock"

        site_root = tmp_path / site_id
        state_dir = site_root / "state"
        state_dir.mkdir(parents=True, exist_ok=True)
        config_file = site_root / "config.json"

        port = _allocate_free_port()
        core_internal_port = _allocate_free_port()
        share_internal_port = _allocate_free_port()
        share_ingress_port = _allocate_free_port()
        workspace_internal_port = _allocate_free_port()
        workspace_ingress_port = _allocate_free_port()

        worker_url = f"http://127.0.0.1:{port}"
        share_origin = f"http://127.0.0.1:{share_ingress_port}"
        workspace_origin = f"http://127.0.0.1:{workspace_ingress_port}"

        site_settings: dict[str, Any] = {
            "id": site_id,
            "internal": {
                "core_listen_addr": f"127.0.0.1:{core_internal_port}",
            },
            "babylon": {
                "internal_listen_addr": f"127.0.0.1:{share_internal_port}",
                "listen_addr": f"127.0.0.1:{share_ingress_port}",
                "public_origin": share_origin,
            },
            "aigis": {
                "enabled": True,
                "internal_listen_addr": f"127.0.0.1:{workspace_internal_port}",
                "listen_addr": f"127.0.0.1:{workspace_ingress_port}",
                "public_origin": workspace_origin,
            },
        }
        if max_permission is not None:
            site_settings["max_worker_permission"] = max_permission
        config_doc = {
            "site": site_settings,
            "paths": {
                "state_dir": str(state_dir),
                "runtime_dir": str(proxy_socket.parent),
                "workspaces_dir": str(state_dir / "workspaces"),
            },
        }
        config_file.write_text(json.dumps(config_doc, indent=2), encoding="utf-8")

        server_log = site_root / "server.log"
        share_log = site_root / "share.log"
        workspace_log = site_root / "workspace.log"

        chobits_bin = resolve_chobits_bin()
        share_bin = resolve_service_bin("babylon", "BABYLON_BIN", chobits_bin)
        workspace_bin = resolve_service_bin("aigis", "AIGIS_BIN", chobits_bin)

        env = os.environ.copy()
        for key in list(env):
            if key.startswith("CHOBITS_"):
                env.pop(key, None)
        env["CHOBITS_CONFIG_FILE"] = str(config_file)
        service_env = env.copy()
        env["CHOBITS_WORKER_TOKEN"] = worker_token

        admin_socket = proxy_socket.parent / "admin.sock"
        server_args = [
            str(chobits_bin),
            "serve",
            "--config",
            str(config_file),
            "--domain",
            site_id,
            "--listen",
            f"127.0.0.1:{port}",
            "--state-dir",
            str(state_dir),
            "--auth-gateway-socket",
            str(proxy_socket),
            "--admin-socket",
            str(admin_socket),
        ]
        server_proc = _start_server(server_args, env, server_log)

        site = LiveSite(
            site_id=site_id,
            worker_token=worker_token,
            worker_url=worker_url,
            share_origin=share_origin,
            workspace_origin=workspace_origin,
            proxy_socket=proxy_socket,
            state_dir=state_dir,
            workspaces_dir=state_dir / "workspaces",
            owner_address="",
            server_proc=server_proc,
            server_log=server_log,
            server_env=env,
            share_log=share_log,
            workspace_log=workspace_log,
        )
        active_sites.append(site)

        # Wait for core first so state_dir & local internal mTLS credentials are initialized.
        site.wait_for_startup()

        site.share_proc = _start_server(
            [str(share_bin), "--config", str(config_file)],
            service_env,
            share_log,
        )
        site.workspace_proc = _start_server(
            [str(workspace_bin), "--config", str(config_file)],
            service_env,
            workspace_log,
        )
        site.wait_for_services_ready()
        mapped = site.api(
            "POST",
            "/fed/v1/users/map",
            {"name": "owner", "displayName": "Owner"},
        )
        site.owner_address = mapped["address"]
        subprocess.run(
            [
                str(chobits_bin),
                "person",
                "admin",
                "owner",
                "--admin-socket",
                str(admin_socket),
                "--non-interactive",
            ],
            env=env,
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            text=True,
        )
        return site

    try:
        yield _factory
    finally:
        for site in reversed(active_sites):
            site.close()
        for sock_dir in reversed(sock_tmpdirs):
            sock_dir.cleanup()
