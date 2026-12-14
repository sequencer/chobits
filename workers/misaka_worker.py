"""Shared pure-stdlib Misakas HTTP worker client, sandbox helpers, and runner loop."""

from __future__ import annotations

import hashlib
import json
import os
import pathlib
import queue
import re
import signal
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from dataclasses import dataclass, field
from typing import Any, Callable, Protocol


DEFAULT_LEASE_SECONDS = 30
DEFAULT_WAIT_MS = 25_000
HTTP_TIMEOUT_SECS = 40
DEFAULT_AUTO_MATERIALIZE_MAX_BYTES = 64 * 1024 * 1024
BLOB_DOWNLOAD_CHUNK_BYTES = 64 * 1024
MISAKA_BLOB_URI_RE = re.compile(
    r"misaka-blob://sha256/([0-9a-fA-F]{64})/[^\s\)\]\}>\"'`,;]+"
)


class LeaseTerminated(Exception):
    """Raised when the server permanently rejects renewal (404 or 409)."""


def is_sensitive_sandbox_env(key: str) -> bool:
    """Return True for env vars that must never leak into sandboxed harness children."""
    upper = key.upper()
    return (
        "SPIFFE" in upper
        or "SPIRE" in upper
        or upper.startswith("BAO_")
        or upper.startswith("VAULT_")
        or upper.startswith("MISAKAS_BAO")
        or upper.startswith("MISAKAS_MCP")
        or upper.startswith("MISAKAS_TLS_")
        or upper.startswith("MISAKAS_DATABASE_")
        or upper in (
            "MISAKAS_CONFIG_FILE",
            "MISAKAS_WORKER_TOKEN",
            "MISAKAS_MEKA_TOKEN",
            "DATABASE_URL",
        )
    )


def scrub_sensitive_env(env: dict[str, str] | None = None) -> dict[str, str]:
    """Return a copy of `env` (default `os.environ`) with sensitive variables removed."""
    source = os.environ if env is None else env
    return {k: v for k, v in source.items() if not is_sensitive_sandbox_env(k)}


def wrap_bwrap(cmd: list[str], bwrap_bin: str | None, mask_paths: list[str]) -> list[str]:
    """Wrap `cmd` in `bubblewrap` overmounting `mask_paths` with empty tmpfs if `bwrap_bin` is set."""
    if not bwrap_bin:
        return list(cmd)
    wrapped = [bwrap_bin, "--bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]
    for mask in mask_paths:
        if os.path.exists(mask):
            wrapped.extend(["--tmpfs", mask])
    wrapped.extend(["--die-with-parent", "--"])
    wrapped.extend(cmd)
    return wrapped


def resolve_conversation_workdir(
    base_workdir: str,
    workspaces_dir: str | None,
    conversation_address: str | None,
) -> str:
    """Resolve an isolated per-conversation workspace directory when `workspaces_dir` is set."""
    if not workspaces_dir or not conversation_address:
        return base_workdir
    safe_chars = []
    for ch in conversation_address:
        if ch.isalnum() or ch in ("-", "_", "."):
            safe_chars.append(ch)
        elif ch == "@":
            safe_chars.append("_at_")
        else:
            safe_chars.append("_")
    slug = "".join(safe_chars) or "conversation"
    target = pathlib.Path(workspaces_dir) / slug
    target.mkdir(parents=True, exist_ok=True)
    return str(target)


def sanitize_attachment_name(raw: str) -> str:
    """Match server-side `sanitize_attachment_name` for `.misakas/inbox/` filenames."""
    parts = [part for part in raw.replace("\\", "/").split("/") if part]
    basename = parts[-1] if parts else ""
    clean = "".join(
        ch if (ch.isascii() and (ch.isalnum() or ch in ("-", "_", "."))) else "_"
        for ch in basename
    )
    clean = clean.lstrip(".").strip("_")
    if not clean or clean in (".", ".."):
        return "attachment.bin"
    return clean[:120]


def load_file_settings() -> dict[str, Any]:
    """Load optional JSON configuration pointed to by `MISAKAS_CONFIG_FILE`."""
    path = os.environ.get("MISAKAS_CONFIG_FILE", "").strip()
    if not path:
        return {}
    with open(path, "r", encoding="utf-8") as fh:
        data = json.load(fh)
    return data if isinstance(data, dict) else {}


def _trimmed_env(name: str) -> str | None:
    val = os.environ.get(name)
    if val is None:
        return None
    stripped = val.strip()
    return stripped if stripped else None


def normalize_agent_permission(raw: Any) -> str | None:
    """Normalize Studio/worker agent permission into read-only | workspace-write | full-access."""
    if not isinstance(raw, str):
        return None
    norm = raw.strip().lower().replace("_", "-")
    if not norm or norm in ("default", "inherit"):
        return None
    if norm in ("read-only", "readonly", "read", "ro"):
        return "read-only"
    if norm in ("workspace-write", "write", "rw"):
        return "workspace-write"
    if norm in ("full-access", "danger-full-access", "full", "admin"):
        return "full-access"
    return None


def codex_sandbox_for_permission(permission: str | None) -> str:
    norm = normalize_agent_permission(permission)
    if norm == "workspace-write":
        return "workspace-write"
    if norm == "full-access":
        return "danger-full-access"
    return "read-only"


def meka_permission_for_permission(permission: str | None) -> str:
    norm = normalize_agent_permission(permission)
    if norm == "workspace-write":
        return "write"
    if norm == "full-access":
        return "full"
    return "read"


def load_mcp_servers(file_cfg: dict[str, Any]) -> list[dict[str, Any]]:
    """Load MCP servers from `MISAKAS_MCP_SERVERS`, file config, or single-URL fallback."""
    worker_cfg = file_cfg.get("worker") or {}
    mcp_cfg = worker_cfg.get("mcp") or {}
    bao_mcp_cfg = (file_cfg.get("openbao") or {}).get("mcp") or {}

    env_servers = _trimmed_env("MISAKAS_MCP_SERVERS")
    raw_entries = json.loads(env_servers) if env_servers is not None else mcp_cfg.get("servers")
    if raw_entries is not None:
        out: list[dict[str, Any]] = []
        for entry in raw_entries:
            name = str(entry.get("name", "")).strip()
            url = str(entry.get("url", "")).strip()
            if not name or not url:
                raise ValueError("Each worker.mcp.servers entry requires a non-empty name and url")
            item: dict[str, Any] = {"name": name, "url": url}
            if entry.get("tool_timeout_secs") is not None:
                item["tool_timeout_secs"] = int(entry["tool_timeout_secs"])
            out.append(item)
        return out

    url = (
        _trimmed_env("MISAKAS_MCP_URL")
        or _trimmed_env("MISAKAS_BAO_MCP_URL")
        or (str(mcp_cfg.get("url", "")).strip() or None)
        or (str(bao_mcp_cfg.get("url", "")).strip() or None)
    )
    if not url:
        return []
    name = _trimmed_env("MISAKAS_MCP_NAME") or str(mcp_cfg.get("name") or "misakas_bao").strip()
    timeout_raw = _trimmed_env("MISAKAS_MCP_TOOL_TIMEOUT_SECS")
    timeout = (
        int(timeout_raw)
        if timeout_raw is not None
        else int(mcp_cfg.get("tool_timeout_secs") or 210)
    )
    return [{"name": name, "url": url, "tool_timeout_secs": timeout}]


@dataclass
class WorkerConfig:
    harness_name: str
    worker_id: str
    server_url: str
    token: str | None
    conversation_address: str | None
    renew_interval_secs: float
    poll_interval_secs: float
    lease_seconds: int
    working_dir: str
    workspaces_dir: str | None
    bwrap_bin: str | None
    sandbox_mask_paths: list[str]
    mcp_servers: list[dict[str, Any]]
    auto_materialize_max_bytes: int = DEFAULT_AUTO_MATERIALIZE_MAX_BYTES
    max_concurrency: int = 4
    default_permission: str | None = None
    file_cfg: dict[str, Any] = field(default_factory=dict)


def load_worker_config(default_harness: str) -> WorkerConfig:
    """Resolve worker configuration from optional JSON config file + environment."""
    file_cfg = load_file_settings()
    wcfg = file_cfg.get("worker") or {}
    scfg = file_cfg.get("sandbox") or {}

    harness_name = os.environ.get("MISAKAS_HARNESS_NAME") or wcfg.get("harness_name") or default_harness
    worker_id = os.environ.get("MISAKAS_WORKER_ID") or wcfg.get("id") or f"misaka-{default_harness}-{os.getpid()}"
    server_url = (
        os.environ.get("MISAKAS_SERVER_URL")
        or wcfg.get("server_url")
        or "http://127.0.0.1:8787"
    ).rstrip("/")
    token = os.environ.get("MISAKAS_WORKER_TOKEN")
    if token is None:
        token = wcfg.get("token")
    conversation_address = _trimmed_env("MISAKAS_CONVERSATION_ADDRESS") or wcfg.get("conversation_address")

    renew_ms = _trimmed_env("MISAKAS_RENEW_INTERVAL_MS")
    renew_secs = (
        int(renew_ms) / 1000.0
        if renew_ms is not None
        else (int(wcfg["renew_interval_ms"]) / 1000.0 if wcfg.get("renew_interval_ms") is not None else 5.0)
    )
    poll_ms = _trimmed_env("MISAKAS_POLL_INTERVAL_MS")
    poll_secs = (
        int(poll_ms) / 1000.0
        if poll_ms is not None
        else (int(wcfg["poll_interval_ms"]) / 1000.0 if wcfg.get("poll_interval_ms") is not None else 0.2)
    )

    bwrap_bin = _trimmed_env("MISAKAS_BWRAP_BIN") or (str(scfg.get("bwrap_bin") or "").strip() or None)
    mask_env = os.environ.get("MISAKAS_SANDBOX_MASK_PATHS")
    if mask_env is not None:
        mask_paths = [p for p in mask_env.split(":") if p]
    elif scfg.get("mask_paths") is not None:
        mask_paths = [str(p) for p in scfg["mask_paths"]]
    elif bwrap_bin:
        mask_paths = ["/run/spire", "/run/openbao"]
    else:
        mask_paths = []

    workspaces_dir = _trimmed_env("MISAKAS_WORKSPACES_DIR")
    max_mat_raw = _trimmed_env("MISAKAS_AUTO_MATERIALIZE_MAX_BYTES")
    if max_mat_raw is not None:
        auto_materialize_max_bytes = max(0, int(max_mat_raw))
    else:
        auto_materialize_max_bytes = int(
            wcfg.get("auto_materialize_max_bytes", DEFAULT_AUTO_MATERIALIZE_MAX_BYTES)
        )
    max_conc_raw = _trimmed_env("MISAKAS_WORKER_MAX_CONCURRENCY")
    if max_conc_raw is not None:
        max_concurrency = max(1, int(max_conc_raw))
    else:
        max_concurrency = max(1, int(wcfg.get("max_concurrency", 4)))
    default_permission = normalize_agent_permission(
        _trimmed_env("MISAKAS_AGENT_PERMISSION") or wcfg.get("permission")
    )
    return WorkerConfig(
        harness_name=str(harness_name),
        worker_id=str(worker_id),
        server_url=server_url,
        token=token,
        conversation_address=conversation_address,
        renew_interval_secs=renew_secs,
        poll_interval_secs=poll_secs,
        lease_seconds=DEFAULT_LEASE_SECONDS,
        working_dir=os.getcwd(),
        workspaces_dir=workspaces_dir,
        bwrap_bin=bwrap_bin,
        sandbox_mask_paths=mask_paths,
        mcp_servers=load_mcp_servers(file_cfg),
        auto_materialize_max_bytes=auto_materialize_max_bytes,
        max_concurrency=max_concurrency,
        default_permission=default_permission,
        file_cfg=file_cfg,
    )


class WorkerClient:
    """Pure stdlib HTTP client speaking `/fed/v1/worker/*` to a Misakas site server."""

    def __init__(self, base_url: str, token: str | None = None, timeout: float = HTTP_TIMEOUT_SECS):
        self.base_url = base_url.rstrip("/")
        self.token = token
        self.timeout = timeout

    def _post_json(
        self,
        path: str,
        payload: dict[str, Any] | None = None,
        *,
        allow_no_content: bool = False,
        classify_lease_error: bool = False,
    ) -> Any:
        url = f"{self.base_url}{path}"
        headers: dict[str, str] = {}
        data: bytes | None = None
        if payload is not None:
            data = json.dumps(payload).encode("utf-8")
            headers["Content-Type"] = "application/json"
        if self.token is not None:
            headers["Authorization"] = f"Bearer {self.token}"
        req = urllib.request.Request(url, data=data, headers=headers, method="POST")
        try:
            with urllib.request.urlopen(req, timeout=self.timeout) as resp:
                if allow_no_content and resp.status == 204:
                    return None
                raw = resp.read().decode("utf-8")
                return json.loads(raw) if raw.strip() else None
        except urllib.error.HTTPError as err:
            body = err.read().decode("utf-8", errors="replace")
            err.close()
            if classify_lease_error and err.code in (404, 409):
                raise LeaseTerminated(f"{path} terminated ({err.code}): {body}") from err
            raise RuntimeError(f"POST {path} failed ({err.code}): {body}") from err

    def claim(self, req: dict[str, Any]) -> dict[str, Any] | None:
        return self._post_json("/fed/v1/worker/claim", req, allow_no_content=True)

    def mark_dispatched(self, attempt_id: str) -> dict[str, Any]:
        return self._post_json(f"/fed/v1/worker/attempts/{attempt_id}/dispatch")

    def renew(self, attempt_id: str, lease_seconds: int) -> dict[str, Any]:
        return self._post_json(
            f"/fed/v1/worker/attempts/{attempt_id}/renew",
            {"lease_seconds": lease_seconds},
            classify_lease_error=True,
        )

    def checkpoint(
        self,
        attempt_id: str,
        kind: str,
        payload: Any,
        harness_binding: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        return self._post_json(
            f"/fed/v1/worker/attempts/{attempt_id}/checkpoint",
            {"kind": kind, "payload": payload, "harness_binding": harness_binding},
        )

    def finish(self, attempt_id: str, req: dict[str, Any]) -> dict[str, Any]:
        return self._post_json(f"/fed/v1/worker/attempts/{attempt_id}/finish", req)

    def download_blob(
        self,
        sha256: str,
        dest_path: pathlib.Path,
        expected_size: int | None = None,
    ) -> int:
        """Stream `/fed/v1/blobs/{sha256}` to `dest_path`, verifying SHA-256 and replacing atomically."""
        sha_lower = sha256.strip().lower()
        if len(sha_lower) != 64 or any(ch not in "0123456789abcdef" for ch in sha_lower):
            raise ValueError(f"Invalid SHA-256 digest: {sha256!r}")

        if dest_path.is_file() and not dest_path.is_symlink():
            cur_size = dest_path.stat().st_size
            if expected_size is None or cur_size == expected_size:
                existing_hash = hashlib.sha256()
                with open(dest_path, "rb") as existing_fh:
                    while True:
                        chunk = existing_fh.read(BLOB_DOWNLOAD_CHUNK_BYTES)
                        if not chunk:
                            break
                        existing_hash.update(chunk)
                if existing_hash.hexdigest() == sha_lower:
                    return cur_size

        dest_path.parent.mkdir(parents=True, exist_ok=True)
        url = f"{self.base_url}/fed/v1/blobs/{sha_lower}"
        headers: dict[str, str] = {}
        if self.token is not None:
            headers["Authorization"] = f"Bearer {self.token}"
        req = urllib.request.Request(url, headers=headers, method="GET")

        tmp_fd, tmp_name = tempfile.mkstemp(
            dir=str(dest_path.parent),
            prefix=f".{dest_path.name}.",
            suffix=".tmp",
        )
        hasher = hashlib.sha256()
        total = 0
        try:
            with os.fdopen(tmp_fd, "wb") as tmp_fh:
                try:
                    with urllib.request.urlopen(req, timeout=self.timeout) as resp:
                        while True:
                            chunk = resp.read(BLOB_DOWNLOAD_CHUNK_BYTES)
                            if not chunk:
                                break
                            hasher.update(chunk)
                            total += len(chunk)
                            tmp_fh.write(chunk)
                except urllib.error.HTTPError as err:
                    body = err.read().decode("utf-8", errors="replace")
                    err.close()
                    raise RuntimeError(
                        f"GET /fed/v1/blobs/{sha_lower} failed ({err.code}): {body}"
                    ) from err
                tmp_fh.flush()

            actual_sha = hasher.hexdigest()
            if actual_sha != sha_lower:
                raise ValueError(
                    f"Blob SHA-256 mismatch for {dest_path.name}: expected {sha_lower}, got {actual_sha}"
                )
            if expected_size is not None and total != expected_size:
                raise ValueError(
                    f"Blob size mismatch for {dest_path.name}: expected {expected_size}, got {total}"
                )
            os.replace(tmp_name, dest_path)
            return total
        except Exception:
            try:
                os.unlink(tmp_name)
            except OSError:
                pass
            raise


def materialize_turn_attachments(
    client: WorkerClient,
    turn: dict[str, Any],
    conv_workdir: str,
    max_bytes: int,
) -> tuple[dict[str, str], list[dict[str, Any]], list[dict[str, Any]]]:
    """Download turn attachments within `max_bytes` into `<conv_workdir>/.misakas/inbox/`."""
    if turn.get("turn_kind") == "compact":
        return {}, [], []

    snap = turn.get("input_snapshot") or {}
    raw_manifests: list[dict[str, Any]] = []
    for att in snap.get("attachments") or []:
        if isinstance(att, dict):
            raw_manifests.append(att)
    for item in snap.get("correspondence") or []:
        if isinstance(item, dict):
            for att in item.get("attachments") or []:
                if isinstance(att, dict):
                    raw_manifests.append(att)

    by_sha: dict[str, str] = {}
    materialized: list[dict[str, Any]] = []
    deferred: list[dict[str, Any]] = []
    seen_sha: set[str] = set()
    workdir_path = pathlib.Path(conv_workdir)

    for att in raw_manifests:
        sha_raw = str(att.get("sha256") or "").strip().lower()
        if len(sha_raw) != 64 or sha_raw in seen_sha:
            continue
        seen_sha.add(sha_raw)
        name = str(att.get("name") or "attachment.bin")
        media_type = str(att.get("media_type") or "application/octet-stream")
        size_bytes = int(att.get("size_bytes") or 0)
        safe_name = sanitize_attachment_name(name)
        rel_path = f".misakas/inbox/{sha_raw[:8]}-{safe_name}"

        if size_bytes <= max_bytes:
            actual_size = client.download_blob(
                sha_raw,
                workdir_path / rel_path,
                expected_size=size_bytes,
            )
            by_sha[sha_raw] = rel_path
            materialized.append(
                {
                    "sha256": sha_raw,
                    "name": safe_name,
                    "media_type": media_type,
                    "size_bytes": actual_size,
                    "rel_path": rel_path,
                }
            )
        else:
            deferred.append(
                {
                    "sha256": sha_raw,
                    "name": safe_name,
                    "media_type": media_type,
                    "size_bytes": size_bytes,
                    "suggested_dest_path": rel_path,
                }
            )

    return by_sha, materialized, deferred


@dataclass
class ControlEvent:
    kind: str  # "steer" or "cancel"
    data: Any


class TurnContext:
    """Turn state, portable prompt synthesis, and fenced checkpoint helper."""

    def __init__(
        self,
        worker_id: str,
        turn: dict[str, Any],
        client: WorkerClient,
        controls: "queue.Queue[ControlEvent]",
        working_dir: str,
        cfg_mcp_servers: list[dict[str, Any]] | None = None,
        materialized_blobs: dict[str, str] | None = None,
        materialized_entries: list[dict[str, Any]] | None = None,
        deferred_entries: list[dict[str, Any]] | None = None,
    ):
        self.worker_id = worker_id
        self.turn = turn
        self.client = client
        self.controls = controls
        self.working_dir = working_dir
        self._cfg_mcp_servers = list(cfg_mcp_servers or [])
        self.materialized_blobs: dict[str, str] = dict(materialized_blobs or {})
        self.materialized_entries: list[dict[str, Any]] = list(materialized_entries or [])
        self.deferred_entries: list[dict[str, Any]] = list(deferred_entries or [])

    def mcp_servers(self) -> list[dict[str, Any]]:
        servers = [dict(s) for s in self._cfg_mcp_servers]
        disabled = os.environ.get("MISAKAS_DISABLE_BUILTIN_MCP", "").strip().lower() in (
            "1",
            "true",
            "yes",
        )
        attempt_id = self.turn.get("attempt_id")
        if not disabled and isinstance(attempt_id, str) and attempt_id:
            if not any(s.get("name") == "misakas" for s in servers):
                servers.append(
                    {
                        "name": "misakas",
                        "url": f"{self.client.base_url}/fed/v1/mcp/{attempt_id}",
                        "tool_timeout_secs": 30,
                    }
                )
        return servers

    def is_compaction_turn(self) -> bool:
        return self.turn.get("turn_kind") == "compact"

    def compaction_instructions(self) -> str | None:
        raw = (self.turn.get("input_snapshot") or {}).get("instructions")
        if isinstance(raw, str):
            stripped = raw.strip()
            return stripped if stripped else None
        return None

    def prompt_text(self) -> str:
        payload = (self.turn.get("input_snapshot") or {}).get("payload") or {}
        text = payload.get("text")
        return text if isinstance(text, str) else ""

    def model_hint(self) -> str | None:
        payload = (self.turn.get("input_snapshot") or {}).get("payload") or {}
        model = payload.get("model")
        return model if isinstance(model, str) and model.strip() else None

    def reasoning_effort_hint(self) -> str | None:
        payload = (self.turn.get("input_snapshot") or {}).get("payload") or {}
        meta = payload.get("metadata")
        if isinstance(meta, dict):
            eff = meta.get("reasoning_effort") or meta.get("effort")
            if isinstance(eff, str) and eff.strip():
                return eff.strip()
        eff = payload.get("reasoning_effort")
        return eff.strip() if isinstance(eff, str) and eff.strip() else None

    def permission_hint(self) -> str | None:
        payload = (self.turn.get("input_snapshot") or {}).get("payload") or {}
        meta = payload.get("metadata")
        if isinstance(meta, dict):
            raw = meta.get("permission") or meta.get("sandbox_mode")
            norm = normalize_agent_permission(raw)
            if norm is not None:
                return norm
        return normalize_agent_permission(
            payload.get("permission") or payload.get("sandbox_mode")
        )

    def needs_portable_handoff(self, current_harness: str) -> bool:
        latest_comp = self.turn.get("latest_compaction")
        history = self.turn.get("canonical_history") or []
        turn_id = self.turn.get("turn_id")
        has_prior_history = latest_comp is not None or any(
            m.get("turn_id") != turn_id for m in history
        )
        if not has_prior_history:
            return False
        if self.turn.get("last_harness") != current_harness:
            return True
        binding = self.turn.get("harness_binding") or {}
        bound_h = binding.get("bound_harness")
        if isinstance(bound_h, str) and bound_h != current_harness:
            return True
        bound_w = binding.get("bound_worker_id")
        if isinstance(bound_w, str) and bound_w != self.worker_id:
            return True
        if latest_comp is not None:
            if binding.get("synced_compaction_id") != latest_comp.get("id"):
                return True
        return False

    def _rewrite_blob_uris(self, text: str, used_hashes: set[str]) -> str:
        if not text or not self.materialized_blobs:
            return text

        def _repl(match: re.Match[str]) -> str:
            full = match.group(0)
            sha = match.group(1).lower()
            suffix = ""
            while len(full) > len("misaka-blob://sha256/") + 65 and full[-1] in ".:?!":
                suffix = full[-1] + suffix
                full = full[:-1]
            local_rel = self.materialized_blobs.get(sha)
            if local_rel is None:
                return match.group(0)
            used_hashes.add(sha)
            return f"{local_rel}{suffix}"

        return MISAKA_BLOB_URI_RE.sub(_repl, text)

    def wake_message_link(self) -> str | None:
        snap = self.turn.get("input_snapshot") or {}
        payload = snap.get("payload") or {}
        meta = payload.get("metadata")
        meta_dict = meta if isinstance(meta, dict) else {}
        site = str(snap.get("origin_site") or "local").strip() or "local"
        base = str(getattr(self.client, "base_url", "") or "").rstrip("/")

        tid = meta_dict.get("studio_thread_id")
        if isinstance(tid, str) and tid.strip():
            tid_clean = tid.strip()
            post_seq = meta_dict.get("studio_post_seq")
            frag = f"#post-{post_seq}" if isinstance(post_seq, int) else ""
            if base:
                return f"{base}/threads/{tid_clean}{frag}"
            wake_link = meta_dict.get("wake_link")
            if isinstance(wake_link, str) and wake_link.strip():
                return wake_link.strip()
            return f"misaka-thread://{site}/{tid_clean}{frag}"

        msg_id = snap.get("origin_message_id")
        if isinstance(msg_id, str) and msg_id.strip():
            return f"misaka-mail://{site}/{msg_id.strip()}"
        return None

    def wake_context_header(self) -> str | None:
        snap = self.turn.get("input_snapshot") or {}
        payload = snap.get("payload") or {}
        meta = payload.get("metadata")
        meta_dict = meta if isinstance(meta, dict) else {}
        site = str(snap.get("origin_site") or "local").strip() or "local"
        base = str(getattr(self.client, "base_url", "") or "").rstrip("/")

        tid = meta_dict.get("studio_thread_id")
        if isinstance(tid, str) and tid.strip():
            tid_clean = tid.strip()
            post_seq = meta_dict.get("studio_post_seq")
            seq_val = post_seq if isinstance(post_seq, int) else None
            frag = f"#post-{seq_val}" if seq_val is not None else ""
            raw_wake_link = meta_dict.get("wake_link")
            canonical_uri = (
                raw_wake_link.strip()
                if isinstance(raw_wake_link, str) and raw_wake_link.strip()
                else f"misaka-thread://{site}/{tid_clean}{frag}"
            )
            web_link = f"{base}/threads/{tid_clean}{frag}" if base else canonical_uri
            api_link = f"{base}/fed/v1/threads/{tid_clean}" if base else canonical_uri

            details = [f"URI: {canonical_uri}"]
            iid = meta_dict.get("studio_thread_iid")
            if isinstance(iid, int):
                raw_title = meta_dict.get("studio_thread_title")
                title_part = (
                    f' "{raw_title.strip()}"'
                    if isinstance(raw_title, str) and raw_title.strip()
                    else ""
                )
                details.append(f"Thread #{iid}{title_part}")
            if seq_val is not None:
                details.append(f"post #{seq_val}")
            sender = meta_dict.get("invoked_by") or snap.get("from")
            if isinstance(sender, str) and sender.strip():
                details.append(f"from {sender.strip()}")
            return (
                "[Wake-up Context]\n"
                f"Original wake-up message: {web_link} ({' · '.join(details)})\n"
                f'Thread context: call MCP tool `misaka_thread_context` with link "{canonical_uri}" '
                f"(or GET {api_link}) to read full thread history."
            )

        msg_id = snap.get("origin_message_id")
        if isinstance(msg_id, str) and msg_id.strip():
            mail_uri = f"misaka-mail://{site}/{msg_id.strip()}"
            raw_sender = snap.get("from")
            sender = raw_sender.strip() if isinstance(raw_sender, str) and raw_sender.strip() else "unknown"
            return (
                "[Wake-up Context]\n"
                f"Original wake-up message: {mail_uri} (from {sender})\n"
                "Thread/mail context: call MCP tool `misaka_mailbox` to inspect full correspondence history."
            )

        return None

    def build_portable_prompt(self, include_history: bool) -> str:
        parts: list[str] = []
        if include_history:
            latest_comp = self.turn.get("latest_compaction")
            cutoff = int(latest_comp["through_seq"]) if latest_comp is not None else 0
            if latest_comp is not None:
                parts.append(
                    f"Compacted conversation summary (through seq {latest_comp['through_seq']}):\n"
                    f"{latest_comp['summary']}"
                )
            turn_id = self.turn.get("turn_id")
            prior = [
                m
                for m in (self.turn.get("canonical_history") or [])
                if m.get("turn_id") != turn_id and int(m.get("seq", 0)) > cutoff
            ]
            if prior:
                lines = ["Prior conversation history (portable handoff):"]
                for msg in prior:
                    h = msg.get("harness")
                    tag = f" [{h}]" if h else ""
                    lines.append(f"- {msg['role']}{tag}: {msg['content']}\n")
                parts.append("Prior conversation history (portable handoff):\n" + "".join(lines[1:]))

        used_hashes: set[str] = set()
        corrs = (self.turn.get("input_snapshot") or {}).get("correspondence") or []
        if corrs:
            lines = ["New mailbox correspondence since last turn:"]
            for item in corrs:
                sender = item.get("from") or "unknown"
                kind = item.get("kind") or "message"
                payload = item.get("payload") or {}
                text = payload.get("text") if isinstance(payload.get("text"), str) else ""
                text = self._rewrite_blob_uris(text, used_hashes)
                lines.append(f"- [{kind}] from {sender}: {text}\n")
            parts.append("New mailbox correspondence since last turn:\n" + "".join(lines[1:]))

        wake_hdr = self.wake_context_header()
        if wake_hdr:
            parts.append(wake_hdr)

        parts.append(self._rewrite_blob_uris(self.prompt_text(), used_hashes))

        non_inline = [
            entry for entry in self.materialized_entries if entry["sha256"] not in used_hashes
        ]
        if non_inline:
            att_lines = ["Attachments available in workspace:"]
            for entry in non_inline:
                att_lines.append(
                    f"- {entry['rel_path']} (name={entry['name']}, "
                    f"size={entry['size_bytes']} bytes, type={entry['media_type']}, "
                    f"sha256={entry['sha256']})"
                )
            parts.append("\n".join(att_lines))

        if self.deferred_entries:
            def_lines = [
                "Large attachments not auto-downloaded (call misaka_fetch_attachment with sha256 and dest_path to download):"
            ]
            for entry in self.deferred_entries:
                def_lines.append(
                    f"- {entry['name']} (size={entry['size_bytes']} bytes, "
                    f"type={entry['media_type']}, sha256={entry['sha256']}, "
                    f"suggested_dest_path={entry['suggested_dest_path']})"
                )
            parts.append("\n".join(def_lines))

        return "\n\n".join(parts)

    def build_compaction_prompt(self) -> str:
        latest_comp = self.turn.get("latest_compaction")
        cutoff = int(latest_comp["through_seq"]) if latest_comp is not None else 0
        through_raw = (self.turn.get("input_snapshot") or {}).get("through_seq")
        through_seq = int(through_raw) if isinstance(through_raw, int) else (1 << 62)

        parts = [
            "Summarize this conversation into a concise, self-contained plaintext handoff summary. "
            "Preserve architectural decisions, file paths, code changes, open tasks, and explicit constraints."
        ]
        instr = self.compaction_instructions()
        if instr:
            parts.append(f"Additional compaction instructions:\n{instr}")
        if latest_comp is not None:
            parts.append(
                f"Prior compacted summary (through seq {latest_comp['through_seq']}):\n"
                f"{latest_comp['summary']}"
            )
        uncompacted = [
            m
            for m in (self.turn.get("canonical_history") or [])
            if cutoff < int(m.get("seq", 0)) <= through_seq
        ]
        if uncompacted:
            body = "".join(
                f"- {m['role']}{(' [' + m['harness'] + ']') if m.get('harness') else ''}: {m['content']}\n"
                for m in uncompacted
            )
            parts.append(f"Uncompacted conversation turns:\n{body}")
        return "\n\n".join(parts)

    def checkpoint(
        self,
        kind: str,
        payload: Any,
        harness_binding: dict[str, Any] | None = None,
    ) -> None:
        self.client.checkpoint(self.turn["attempt_id"], kind, payload, harness_binding)


class HarnessAdapter(Protocol):
    harness_name: str
    supports_steer: bool

    def execute_turn(self, ctx: TurnContext) -> dict[str, Any]:
        ...


def _workspace_key_for_turn(turn: dict[str, Any]) -> str | None:
    payload = (turn.get("input_snapshot") or {}).get("payload") or {}
    meta = payload.get("metadata")
    if isinstance(meta, dict):
        tid = meta.get("studio_thread_id")
        if isinstance(tid, str) and tid.strip():
            return tid.strip()
    conv = turn.get("conversation_address")
    return str(conv) if conv else None


def _execute_claimed_turn(
    cfg: WorkerConfig,
    client: WorkerClient,
    adapter: HarnessAdapter,
    turn: dict[str, Any],
) -> dict[str, Any]:
    attempt_id = turn["attempt_id"]

    # CRITICAL INVARIANT: record pre-invocation dispatch marker BEFORE launching harness!
    client.mark_dispatched(attempt_id)

    ctrl_queue: "queue.Queue[ControlEvent]" = queue.Queue()
    stop_event = threading.Event()

    def renew_loop() -> None:
        cancel_sent = False
        while not stop_event.wait(cfg.renew_interval_secs):
            try:
                resp = client.renew(attempt_id, cfg.lease_seconds)
            except LeaseTerminated as err:
                print(
                    f"[misaka-worker] lease terminated for attempt {attempt_id}: {err}",
                    file=sys.stderr,
                    flush=True,
                )
                return
            except Exception as err:  # noqa: BLE001 - retry transient network/5xx failures
                print(
                    f"[misaka-worker] transient lease renewal error for {attempt_id}: {err}",
                    file=sys.stderr,
                    flush=True,
                )
                continue

            for steer in resp.get("steers") or []:
                ctrl_queue.put(ControlEvent("steer", steer))
            if resp.get("cancel_requested") and not cancel_sent:
                cancel_sent = True
                ctrl_queue.put(ControlEvent("cancel", resp.get("cancel_reason")))

    renew_thread = threading.Thread(target=renew_loop, daemon=True)
    renew_thread.start()

    conv_workdir = resolve_conversation_workdir(
        cfg.working_dir,
        cfg.workspaces_dir,
        _workspace_key_for_turn(turn),
    )

    try:
        mat_map, mat_entries, def_entries = materialize_turn_attachments(
            client,
            turn,
            conv_workdir,
            cfg.auto_materialize_max_bytes,
        )
        ctx = TurnContext(
            worker_id=cfg.worker_id,
            turn=turn,
            client=client,
            controls=ctrl_queue,
            working_dir=conv_workdir,
            cfg_mcp_servers=cfg.mcp_servers,
            materialized_blobs=mat_map,
            materialized_entries=mat_entries,
            deferred_entries=def_entries,
        )
        out = adapter.execute_turn(ctx)
        finish_req = {
            "outcome": out["outcome"],
            "final_text": out.get("final_text", ""),
            "summary": out.get("summary"),
            "harness_binding": out.get("harness_binding"),
            "native_compacted": bool(out.get("native_compacted", False)),
            "declared_artifacts": out.get("declared_artifacts") or [],
        }
    except Exception as err:  # noqa: BLE001
        finish_req = {
            "outcome": "failed",
            "final_text": f"Harness adapter error: {err}",
            "summary": f"Adapter error: {err}",
            "harness_binding": None,
            "native_compacted": False,
            "declared_artifacts": [],
        }
    finally:
        stop_event.set()
        renew_thread.join(timeout=2.0)

    try:
        client.checkpoint(
            attempt_id,
            "adapter_finalizing",
            {"outcome": finish_req["outcome"]},
            finish_req.get("harness_binding"),
        )
    except Exception:  # noqa: BLE001
        pass

    return client.finish(attempt_id, finish_req)


def _claim_turn(
    cfg: WorkerConfig,
    client: WorkerClient,
    adapter: HarnessAdapter,
    *,
    wait_ms: int | None = None,
) -> dict[str, Any] | None:
    claim_req: dict[str, Any] = {
        "worker_id": cfg.worker_id,
        "harness": adapter.harness_name,
        "supports_steer": bool(adapter.supports_steer),
        "lease_seconds": cfg.lease_seconds,
        "conversation_address": cfg.conversation_address,
    }
    if wait_ms is not None:
        claim_req["wait_ms"] = wait_ms
    return client.claim(claim_req)


def run_once(
    cfg: WorkerConfig,
    client: WorkerClient,
    adapter: HarnessAdapter,
    *,
    wait_ms: int | None = None,
) -> dict[str, Any] | None:
    """Claim and execute at most one turn."""
    turn = _claim_turn(cfg, client, adapter, wait_ms=wait_ms)
    if turn is None:
        return None
    return _execute_claimed_turn(cfg, client, adapter, turn)


def run_forever(
    cfg: WorkerConfig,
    client: WorkerClient,
    adapter: HarnessAdapter,
    *,
    wait_ms: int = DEFAULT_WAIT_MS,
) -> None:
    """Long-poll `/claim` indefinitely with bounded concurrent turn execution."""
    running = True

    def _stop(_signum: int, _frame: Any) -> None:
        nonlocal running
        running = False
        raise SystemExit(0)

    signal.signal(signal.SIGTERM, _stop)
    signal.signal(signal.SIGINT, _stop)

    max_conc = max(1, int(cfg.max_concurrency))
    slots = threading.Semaphore(max_conc)

    print(
        f"[misaka-worker] worker_id={cfg.worker_id} harness={adapter.harness_name} "
        f"server={cfg.server_url} max_concurrency={max_conc}",
        file=sys.stderr,
        flush=True,
    )

    def _run_worker(turn_data: dict[str, Any]) -> None:
        try:
            _execute_claimed_turn(cfg, client, adapter, turn_data)
        except Exception as err:  # noqa: BLE001
            print(
                f"[misaka-worker] worker_id={cfg.worker_id} turn execution failed: {err}",
                file=sys.stderr,
                flush=True,
            )
        finally:
            slots.release()

    while running:
        slots.acquire()
        released = False
        try:
            turn = _claim_turn(cfg, client, adapter, wait_ms=wait_ms)
            if turn is None:
                slots.release()
                released = True
                continue
            if max_conc == 1:
                try:
                    _execute_claimed_turn(cfg, client, adapter, turn)
                finally:
                    slots.release()
                    released = True
            else:
                t = threading.Thread(target=_run_worker, args=(turn,), daemon=True)
                t.start()
                released = True
        except Exception as err:  # noqa: BLE001
            if not released:
                slots.release()
            print(
                f"[misaka-worker] worker_id={cfg.worker_id} poll failed: {err}",
                file=sys.stderr,
                flush=True,
            )
            time.sleep(cfg.poll_interval_secs)
