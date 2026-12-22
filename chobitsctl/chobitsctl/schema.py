"""Schema loading, TOML persistence, dotted-key lookup/mutation, and validation."""

from __future__ import annotations

import copy
import grp
import importlib.resources
import ipaddress
import json
import os
import tempfile
import tomllib
from pathlib import Path
from typing import Any

import jsonschema
import tomli_w

STANDALONE_HINT_KEYS = ("domain", "idp_domain", "acme", "caddy", "kanidm", "oauth2_proxy")


def is_app_mode(cfg: dict[str, Any]) -> bool:
    """Return True when `cfg` targets the minimal application-only profile."""
    return str(cfg.get("mode") or "app").strip() != "standalone"


def infer_legacy_mode(raw: dict[str, Any]) -> str:
    """Infer deployment mode for pre-refactor `stack.toml` files omitting `mode`."""
    if "mode" in raw and isinstance(raw["mode"], str) and raw["mode"].strip():
        return raw["mode"].strip()
    if any(k in raw for k in STANDALONE_HINT_KEYS):
        return "standalone"
    return "app"


def load_schema() -> dict[str, Any]:
    """Load the stack.toml JSON Schema bundled inside the chobitsctl package."""
    pkg_file = importlib.resources.files("chobitsctl").joinpath("stack.schema.json")
    if pkg_file.is_file():
        return json.loads(pkg_file.read_text(encoding="utf-8"))
    local_schema = Path(__file__).resolve().with_name("stack.schema.json")
    return json.loads(local_schema.read_text(encoding="utf-8"))


def _defaults_from_node(node: dict[str, Any]) -> Any:
    if node.get("type") == "object" and "properties" in node:
        result: dict[str, Any] = {}
        for key, prop in node["properties"].items():
            result[key] = _defaults_from_node(prop)
        return result
    if "default" in node:
        return copy.deepcopy(node["default"])
    return None


def default_config() -> dict[str, Any]:
    """Return a deep-copied default stack config derived from the canonical schema."""
    return _defaults_from_node(load_schema())


def deep_merge(base: dict[str, Any], override: dict[str, Any]) -> dict[str, Any]:
    """Recursively merge `override` onto a copy of `base`."""
    out = copy.deepcopy(base)
    for key, value in override.items():
        if isinstance(value, dict) and isinstance(out.get(key), dict):
            out[key] = deep_merge(out[key], value)
        else:
            out[key] = copy.deepcopy(value)
    return out


def chgrp_best_effort(path: Path, group_name: str) -> None:
    """Change group ownership of `path` to `group_name` if present and permitted."""
    try:
        gid = grp.getgrnam(group_name).gr_gid
        os.chown(path, -1, gid)
    except (KeyError, PermissionError):
        pass


def atomic_write_text(path: Path, content: str, mode: int = 0o644) -> None:
    """Atomically write UTF-8 text to `path` with explicit permissions."""
    parent = path.parent
    parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", dir=str(parent))
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(content)
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(tmp_path, mode)
        os.replace(tmp_path, path)
    except BaseException:
        tmp_path.unlink(missing_ok=True)
        raise


def load_config(path: Path, *, mode_override: str | None = None) -> dict[str, Any]:
    """Load `stack.toml` merged onto schema defaults (or defaults if missing)."""
    defaults = default_config()
    if not path.exists():
        if mode_override:
            defaults["mode"] = mode_override
        return defaults
    raw = tomllib.loads(path.read_text(encoding="utf-8"))
    if not isinstance(raw, dict):
        raise ValueError(f"Expected TOML table at top level of {path}")
    inferred_mode = infer_legacy_mode(raw)
    merged = deep_merge(defaults, raw)
    if "mode" not in raw:
        merged["mode"] = inferred_mode
    if mode_override:
        merged["mode"] = mode_override
    return merged


def save_config(path: Path, cfg: dict[str, Any]) -> None:
    """Atomically persist `cfg` as TOML."""
    atomic_write_text(path, tomli_w.dumps(cfg), mode=0o600)


def _parse_ip_port(raw: str) -> tuple[ipaddress.IPv4Address | ipaddress.IPv6Address, int] | None:
    text = raw.strip()
    if not text or ":" not in text:
        return None
    if text.startswith("["):
        if "]:" not in text:
            return None
        host_part, port_part = text[1:].rsplit("]:", 1)
    else:
        if text.count(":") != 1:
            return None
        host_part, port_part = text.rsplit(":", 1)
    try:
        ip_obj = ipaddress.ip_address(host_part)
        port = int(port_part, 10)
    except ValueError:
        return None
    if not (0 <= port <= 65535):
        return None
    if isinstance(ip_obj, ipaddress.IPv6Address) and ip_obj.ipv4_mapped is not None:
        ip_obj = ip_obj.ipv4_mapped
    return ip_obj, port


def _addrs_collide(
    a: tuple[ipaddress.IPv4Address | ipaddress.IPv6Address, int],
    b: tuple[ipaddress.IPv4Address | ipaddress.IPv6Address, int],
) -> bool:
    ip_a, port_a = a
    ip_b, port_b = b
    if port_a == 0 or port_b == 0 or port_a != port_b:
        return False
    return ip_a == ip_b or ip_a.is_unspecified or ip_b.is_unspecified


def validate_config(cfg: dict[str, Any], *, strict: bool = False) -> list[str]:
    """Validate `cfg` against `stack.schema.json` and mode-specific readiness rules."""
    schema = load_schema()
    validator = jsonschema.Draft202012Validator(schema)
    errors: list[str] = []
    for err in sorted(validator.iter_errors(cfg), key=lambda e: list(e.absolute_path)):
        loc = ".".join(str(p) for p in err.absolute_path) or "<root>"
        errors.append(f"{loc}: {err.message}")

    if errors:
        return errors

    site = cfg.get("site") if isinstance(cfg.get("site"), dict) else {}
    listen_raw = str(site.get("listen_addr", "127.0.0.1:8787")).strip()
    listen_parsed = _parse_ip_port(listen_raw)
    if listen_parsed is None:
        errors.append(f"site.listen_addr: expected '<ip>:<port>' or '[<ipv6>]:<port>', got {listen_raw!r}")
    elif not site.get("allow_non_loopback", False) and not listen_parsed[0].is_loopback:
        errors.append(
            f"site.listen_addr: non-loopback address {listen_raw!r} requires site.allow_non_loopback = true"
        )

    proxy_raw = str(site.get("proxy_listen_addr", "")).strip()
    proxy_parsed = None
    if proxy_raw:
        proxy_parsed = _parse_ip_port(proxy_raw)
        if proxy_parsed is None:
            errors.append(
                f"site.proxy_listen_addr: expected '<ip>:<port>' or '[<ipv6>]:<port>', got {proxy_raw!r}"
            )
        elif listen_parsed is not None and _addrs_collide(proxy_parsed, listen_parsed):
            errors.append(
                f"site.proxy_listen_addr: {proxy_raw!r} collides with site.listen_addr {listen_raw!r}"
            )

    for idx, entry in enumerate(site.get("trusted_proxies") or []):
        try:
            ipaddress.ip_network(str(entry).strip(), strict=False)
        except ValueError:
            errors.append(
                f"site.trusted_proxies.{idx}: expected valid IPv4/IPv6 address or CIDR, got {entry!r}"
            )

    if strict and not errors:
        if not proxy_raw and not site.get("enable_proxy_socket", True):
            errors.append(
                "site.proxy_listen_addr: at least one of site.proxy_listen_addr or site.enable_proxy_socket must be enabled"
            )

        if not is_app_mode(cfg):
            for key in ("domain", "idp_domain"):
                if not str(cfg.get(key, "")).strip():
                    errors.append(f"{key}: must be non-empty before rendering or starting")
            if cfg.get("caddy", {}).get("enabled", True):
                acme = cfg.get("acme", {})
                for key in ("email", "provider", "token_env_var"):
                    if not str(acme.get(key, "")).strip():
                        errors.append(
                            f"acme.{key}: must be non-empty when caddy.enabled is true"
                        )
    return errors


def _lookup_schema_node(key: str) -> dict[str, Any]:
    parts = [p for p in key.split(".") if p]
    if not parts:
        raise KeyError("Configuration key must not be empty")
    node: dict[str, Any] = load_schema()
    for idx, part in enumerate(parts):
        props = node.get("properties")
        if isinstance(props, dict) and part in props:
            node = props[part]
            continue
        if node.get("additionalProperties") is True:
            return {"type": "auto"}
        prefix = ".".join(parts[: idx + 1])
        raise KeyError(f"Unknown configuration key '{prefix}'")
    return node


def _coerce_value(raw_value: str, schema_node: dict[str, Any], key: str) -> Any:
    target_type = schema_node.get("type")
    if target_type == "boolean":
        low = raw_value.strip().lower()
        if low in ("true", "1", "yes", "on"):
            return True
        if low in ("false", "0", "no", "off"):
            return False
        raise ValueError(f"{key}: expected boolean (true/false), got {raw_value!r}")
    if target_type == "integer":
        try:
            return int(raw_value.strip(), 10)
        except ValueError as exc:
            raise ValueError(f"{key}: expected integer, got {raw_value!r}") from exc
    if target_type == "array":
        stripped = raw_value.strip()
        if stripped.startswith("["):
            parsed = json.loads(stripped)
            if not isinstance(parsed, list):
                raise ValueError(f"{key}: expected JSON array")
            return parsed
        if not stripped:
            return []
        return [item.strip() for item in stripped.split(",") if item.strip()]
    if target_type == "object":
        parsed = json.loads(raw_value)
        if not isinstance(parsed, dict):
            raise ValueError(f"{key}: expected JSON object")
        return parsed
    if target_type == "auto":
        try:
            return json.loads(raw_value)
        except json.JSONDecodeError:
            return raw_value
    return raw_value


def get_dotted(cfg: dict[str, Any], key: str) -> Any:
    """Resolve a dotted configuration key from `cfg`."""
    parts = [p for p in key.split(".") if p]
    if not parts:
        raise KeyError("Configuration key must not be empty")
    cur: Any = cfg
    for part in parts:
        if not isinstance(cur, dict) or part not in cur:
            raise KeyError(f"Unknown configuration key '{key}'")
        cur = cur[part]
    return cur


def set_dotted(cfg: dict[str, Any], key: str, raw_value: str) -> dict[str, Any]:
    """Set a dotted configuration key, coercing by schema type and validating."""
    schema_node = _lookup_schema_node(key)
    coerced = _coerce_value(raw_value, schema_node, key)

    updated = copy.deepcopy(cfg)
    parts = [p for p in key.split(".") if p]
    cur: dict[str, Any] = updated
    for part in parts[:-1]:
        nxt = cur.get(part)
        if not isinstance(nxt, dict):
            raise KeyError(f"Unknown configuration key '{key}'")
        cur = nxt
    cur[parts[-1]] = coerced

    errors = validate_config(updated, strict=False)
    if errors:
        raise ValueError("; ".join(errors))
    return updated
