"""Private worker control channel. Never return a CLI transcript, token or stderr."""
from __future__ import annotations

import os
import re
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import uuid

import misaka_worker as mw


# All argv are fixed here, never supplied by Studio.
COMMANDS = {
    "codex": {"login": ["login", "--device-auth"], "logout": ["logout"]},
    "agy": {"login": ["login", "--no-browser"], "logout": ["logout"]},
    "claude": {"login": ["auth", "login", "--claudeai"],
               "console": ["auth", "login", "--console"], "logout": ["auth", "logout"]},
}
HOSTS = {
    "codex": {"auth.openai.com", "chatgpt.com"},
    "agy": {"accounts.google.com"},
    "claude": {"claude.ai", "platform.claude.com", "console.anthropic.com", "auth.claude.com"},
}


def meka_choices(key):
    """Only names explicitly delegated by the operator may be used by agent creators."""
    values = os.getenv("MISAKAS_MEKA_AGENT_" + key.upper(), "").split(",")
    return sorted({v.strip() for v in values if re.fullmatch(r"[a-zA-Z0-9_][a-zA-Z0-9_.-]{0,127}", v.strip())})[:32]


def challenge(kind, output):
    clean = re.sub(r"\x1b\[[0-9;]*[a-zA-Z]", "", output)
    for link in re.findall(r"https://[^\s\x1b]+(?=\s)", clean):
        url = urllib.parse.urlsplit(link)
        if url.netloc not in HOSTS[kind]:
            continue
        if kind == "codex":
            if url.path.rstrip("/") not in ("/codex/device", "/device"):
                continue
            code = re.search(r"(?m)^[ \t]*([A-Z0-9-]{6,24})[ \t]*\r?\n", clean)
            if code:
                return {"url": link, "deviceCode": code[1]}
        elif url.path in ("/o/oauth2/auth", "/o/oauth2/v2/auth", "/oauth/authorize"):
            return {"url": link}
    return {}


class NativeLogin:
    """A single short-lived CLI login, owned by this worker process only."""

    def __init__(self, binary, kind, command):
        self.kind = kind
        self.id = command["id"]
        self.op = command["op"]
        self.started = time.monotonic()
        self.sent = False
        self.prompt = {}
        self.directory = tempfile.TemporaryDirectory(prefix="misaka-login-")
        env = mw.scrub_child_environment()
        env.update(NO_COLOR="1", BROWSER="false")
        try:
            self.proc = mw.get_default_spawner().spawn(
                [binary, *COMMANDS[kind][self.op]], cwd=self.directory.name,
                env=env, stderr=subprocess.STDOUT,
            )
        except Exception:
            self.directory.cleanup()
            raise
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()

    def _read(self):
        buf = b""
        try:
            while block := os.read(self.proc.stdout.fileno(), 4096):
                if self.prompt or self.sent:
                    continue
                buf = (buf + block)[-16384:]
                prompt = challenge(self.kind, buf.decode(errors="replace"))
                if prompt:
                    self.prompt = prompt
                    buf = b""
        except (OSError, ValueError):
            return

    def step(self, code):
        if self.proc.poll() is not None:
            return "done" if self.proc.returncode == 0 else "failed"
        if time.monotonic() - self.started > 300:
            return "expired"
        if code and not self.sent and self.prompt and self.kind != "codex":
            if not re.fullmatch(r"[!-~]{1,2048}", code):
                return "failed"
            self.sent = True
            self.prompt = {}
            self.proc.stdin.write((code + "\n").encode())
            self.proc.stdin.flush()
        if self.sent:
            return "submitted"
        return "waiting" if self.prompt else "starting"

    def close(self):
        if self.proc.poll() is None:
            mw.terminate_process_group(self.proc, 0.5)
        self.reader.join(timeout=1)
        self.proc.stdout.close()
        self.proc.stdin.close()
        self.directory.cleanup()
        self.prompt = {}


class Control:
    """Called solely by the claim loop. Drain attempts before switching credentials."""

    def __init__(self, cfg, adapter, kind, binary):
        self.cfg, self.adapter, self.kind = cfg, adapter, kind
        self.binary = os.path.abspath(binary) if binary and os.sep in binary else binary
        self.client = mw.WorkerClient(cfg.server_url, cfg.token, timeout=5)
        self.instance = str(uuid.uuid4())
        self.defaults = (cfg.max_concurrency, cfg.max_warm_sessions, cfg.session_idle_ttl_secs)
        self.profile = getattr(adapter, "profile", None)
        self.bearer = getattr(adapter, "bearer_token", None)
        prefix = "MISAKAS_MEKA_CREDENTIAL_"
        self.credentials = {k[len(prefix):]: v for k, v in os.environ.items()
                            if k.startswith(prefix) and v and re.fullmatch("[A-Za-z0-9_]{1,64}", k[len(prefix):])} if kind == "meka" else {}
        self.alias = None
        self.applied = None
        self.auth = "error"
        self.paused = False
        self.process = None
        self.progress = None
        self.next_poll = 0
        self.next_probe = 0
        self.accept = False
        self.disconnected = False

    def close(self):
        if self.process:
            self.process.close()
            self.process = None
        self.progress = None

    def probe(self):
        self.next_probe = time.monotonic() + 60
        if self.kind == "meka":
            if self.alias and self.alias not in self.credentials:
                return "missingCredential"
            return "environment" if self.adapter.bearer_token else "anonymous"
        try:
            self.adapter.check_launch_preflight()
        except mw.LoginRequired:
            return "signedOut"
        except mw.WorkerPreflightError:
            return "error"
        keys = {"codex": ("OPENAI_API_KEY", "CODEX_ACCESS_TOKEN", "OPENAI_FEDERATION_RULE_ID"),
                "agy": ("AGY_ADC_AUTH", "GEMINI_API_KEY"),
                "claude": ("ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN",
                           "CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX", "CLAUDE_CODE_USE_FOUNDRY")}
        return "environment" if any(os.getenv(k) for k in keys[self.kind]) else "ready"

    def apply(self, revision, settings, pool):
        conc, warm, idle = self.defaults
        self.cfg.max_concurrency = settings.get("concurrency") or conc
        self.cfg.max_warm_sessions = warm if settings.get("warmSessions") is None else settings["warmSessions"]
        self.cfg.session_idle_ttl_secs = settings.get("idleSeconds") or idle
        pool.reconfigure(self.cfg.max_warm_sessions, self.cfg.session_idle_ttl_secs)
        self.cfg.harness_settings = settings
        self.paused = settings.get("paused", False)
        if self.kind == "meka":
            self.adapter.profile = settings.get("profile") or self.profile
            self.alias = settings.get("credential")
            self.adapter.bearer_token = self.credentials.get(self.alias) if self.alias else self.bearer
        self.applied = revision
        self.auth = self.probe()

    def handle(self, command, pool):
        job_id = command["id"]
        if not self.progress or self.progress["id"] != job_id:
            self.close()
            self.progress = {"id": job_id, "phase": "starting"}
            if command["op"] == "refresh":
                self.auth = self.probe()
                self.progress["phase"] = "done"
                return
            pool.reconfigure(self.cfg.max_warm_sessions, self.cfg.session_idle_ttl_secs)
            try:
                self.process = NativeLogin(self.binary, self.kind, command)
            except (OSError, TypeError, KeyError):
                self.progress["phase"] = "failed"
                return
        if not self.process:
            return
        try:
            phase = self.process.step(command.get("code"))
        except OSError:
            phase = "failed"
        prompt = {}
        if phase in ("done", "failed", "expired"):
            self.close()
            self.auth = self.probe()
            if phase == "done" and command["op"] != "logout" and self.auth not in ("ready", "environment"):
                phase = "failed"
        elif phase == "waiting":
            prompt = self.process.prompt
        self.progress = {"id": job_id, "phase": phase, **prompt}

    def tick(self, active, pool):
        if time.monotonic() < self.next_poll:
            return self.accept
        self.accept = False
        self.next_poll = time.monotonic() + 1
        concurrency, warm, idle = self.defaults
        req = {"defaults": {"concurrency": concurrency, "warmSessions": warm, "idleSeconds": idle},
               "instance": self.instance, "worker": self.cfg.worker_id, "harness": self.cfg.harness_name,
               "kind": self.kind, "active": active, "applied": self.applied, "auth": self.auth,
               "progress": self.progress, "aliases": sorted(self.credentials)}
        if self.kind == "meka":
            for key in ("profiles", "projects"):
                if names := meka_choices(key):
                    req[key] = names
        try:
            status, response = self.client._post_raw("/fed/v1/worker/harness", mw.encode_checkpoint_json(req))
            if (status != 200 or not isinstance(response, dict)
                    or type(response.get("revision")) is not int
                    or not isinstance(response.get("settings"), dict)):
                raise mw.ProtocolError("Missing harness control configuration")
            command = response.get("command")
            if command is not None and (not isinstance(command, dict)
                    or not isinstance(command.get("id"), str)
                    or command.get("op") not in ("login", "logout", "console", "refresh")):
                raise mw.ProtocolError("Invalid harness command")
        except (mw.TransientError, mw.LeaseTerminated, mw.ProtocolError):
            if not self.disconnected:
                print("[misaka-worker] Control unavailable or duplicate harness. Claims suspended.",
                      file=sys.stderr, flush=True)
                self.disconnected = True
            # Never continue an orphaned challenge or accept work under a stale configuration.
            if self.process:
                failed_id = self.process.id
                self.close()
                self.progress = {"id": failed_id, "phase": "failed"}
                self.next_probe = 0
            self.next_poll = time.monotonic() + 2
            return False
        self.disconnected = False
        changed = self.applied != response["revision"]
        if active and (command or changed):
            return False
        if changed:
            self.apply(response["revision"], response["settings"], pool)
        if command:
            self.handle(command, pool)
            self.next_poll = time.monotonic() + 0.4
            return False
        if self.progress:
            if self.process:  # cancellation or server restart
                self.next_probe = 0
            self.close()
        if not active and time.monotonic() >= self.next_probe:
            self.auth = self.probe()
        self.accept = not self.paused and self.auth in ("ready", "environment", "anonymous")
        return self.accept


def run(cfg, client, adapter, kind, binary=None):
    if os.getenv("MISAKAS_HARNESS_CONTROL", "1") == "0":
        mw.run_launch_preflight(adapter, harness_name=cfg.harness_name)
        return mw.worker_claim_loop(cfg, client, adapter)
    url = urllib.parse.urlsplit(cfg.server_url)
    if url.scheme != "https" and url.hostname not in ("localhost", "127.0.0.1", "::1"):
        raise mw.WorkerPreflightError("Harness control requires loopback or HTTPS")
    control = Control(cfg, adapter, kind, binary)
    mw.worker_claim_loop(cfg, client, adapter, control=control, wait_ms=1800)

def setting_lines(value: str) -> list[str]:
    return [line.strip() for line in value.splitlines() if line.strip()]


def native_settings(settings: dict, allowed: list[str], lists: tuple[str, ...] = ()) -> dict:
    """Build nested CLI settings only from fixed paths, never from caller-provided keys."""
    result = {}
    for key in allowed:
        if key not in settings:
            continue
        target = result
        *path, leaf = key.split(".")
        for part in path:
            target = target.setdefault(part, {})
        value = settings[key]
        target[leaf] = setting_lines(value) if key in lists else value
    return result
