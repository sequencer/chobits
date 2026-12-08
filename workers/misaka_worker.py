"""Shared pure-stdlib Misakas HTTP worker client, sandbox helpers, and runner loop."""

from __future__ import annotations

import json
import os
import pathlib
import queue
import signal
import sys
import threading
import time
import urllib.error
import urllib.request
from dataclasses import dataclass, field
from typing import Any, Callable, Protocol


DEFAULT_LEASE_SECONDS = 30
DEFAULT_WAIT_MS = 25_000
HTTP_TIMEOUT_SECS = 40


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
    ):
        self.worker_id = worker_id
        self.turn = turn
        self.client = client
        self.controls = controls
        self.working_dir = working_dir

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
        return model if isinstance(model, str) else None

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

        corrs = (self.turn.get("input_snapshot") or {}).get("correspondence") or []
        if corrs:
            lines = ["New mailbox correspondence since last turn:"]
            for item in corrs:
                sender = item.get("from") or "unknown"
                kind = item.get("kind") or "message"
                payload = item.get("payload") or {}
                text = payload.get("text") if isinstance(payload.get("text"), str) else ""
                lines.append(f"- [{kind}] from {sender}: {text}\n")
            parts.append("New mailbox correspondence since last turn:\n" + "".join(lines[1:]))

        parts.append(self.prompt_text())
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


def run_once(
    cfg: WorkerConfig,
    client: WorkerClient,
    adapter: HarnessAdapter,
    *,
    wait_ms: int | None = None,
) -> dict[str, Any] | None:
    """Claim and execute at most one turn."""
    claim_req: dict[str, Any] = {
        "worker_id": cfg.worker_id,
        "harness": adapter.harness_name,
        "supports_steer": bool(adapter.supports_steer),
        "lease_seconds": cfg.lease_seconds,
        "conversation_address": cfg.conversation_address,
    }
    if wait_ms is not None:
        claim_req["wait_ms"] = wait_ms

    turn = client.claim(claim_req)
    if turn is None:
        return None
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
        turn.get("conversation_address"),
    )
    ctx = TurnContext(
        worker_id=cfg.worker_id,
        turn=turn,
        client=client,
        controls=ctrl_queue,
        working_dir=conv_workdir,
    )

    try:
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


def run_forever(
    cfg: WorkerConfig,
    client: WorkerClient,
    adapter: HarnessAdapter,
    *,
    wait_ms: int = DEFAULT_WAIT_MS,
) -> None:
    """Long-poll `/claim` indefinitely until terminated by SIGINT/SIGTERM."""
    running = True

    def _stop(_signum: int, _frame: Any) -> None:
        nonlocal running
        running = False
        raise SystemExit(0)

    signal.signal(signal.SIGTERM, _stop)
    signal.signal(signal.SIGINT, _stop)

    print(
        f"[misaka-worker] worker_id={cfg.worker_id} harness={adapter.harness_name} "
        f"server={cfg.server_url}",
        file=sys.stderr,
        flush=True,
    )
    while running:
        try:
            run_once(cfg, client, adapter, wait_ms=wait_ms)
        except Exception as err:  # noqa: BLE001
            print(
                f"[misaka-worker] worker_id={cfg.worker_id} poll failed: {err}",
                file=sys.stderr,
                flush=True,
            )
            time.sleep(cfg.poll_interval_secs)
