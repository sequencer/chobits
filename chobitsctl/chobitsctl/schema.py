"""Schema loading, TOML persistence, dotted-key lookup/mutation, and validation."""

from __future__ import annotations

import copy
import grp
import importlib.resources
import json
import os
import tempfile
import tomllib
from pathlib import Path
from typing import Any

import jsonschema
import tomli_w


def load_schema() -> dict[str, Any]:
    """Load the canonical stack JSON Schema from package data or repo fallback."""
    try:
        pkg_file = importlib.resources.files("chobitsctl").joinpath("stack.schema.json")
        if pkg_file.is_file():
            return json.loads(pkg_file.read_text(encoding="utf-8"))
    except (FileNotFoundError, ModuleNotFoundError):
        pass

    repo_schema = Path(__file__).resolve().parents[2] / "schema" / "stack.schema.json"
    return json.loads(repo_schema.read_text(encoding="utf-8"))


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


def load_config(path: Path) -> dict[str, Any]:
    """Load `stack.toml` merged onto schema defaults (or defaults if missing)."""
    defaults = default_config()
    if not path.exists():
        return defaults
    raw = tomllib.loads(path.read_text(encoding="utf-8"))
    if not isinstance(raw, dict):
        raise ValueError(f"Expected TOML table at top level of {path}")
    return deep_merge(defaults, raw)


def save_config(path: Path, cfg: dict[str, Any]) -> None:
    """Atomically persist `cfg` as TOML."""
    atomic_write_text(path, tomli_w.dumps(cfg), mode=0o600)


def validate_config(cfg: dict[str, Any], *, strict: bool = False) -> list[str]:
    """Validate `cfg` against `stack.schema.json` and optional deployment-readiness rules."""
    schema = load_schema()
    validator = jsonschema.Draft202012Validator(schema)
    errors: list[str] = []
    for err in sorted(validator.iter_errors(cfg), key=lambda e: list(e.absolute_path)):
        loc = ".".join(str(p) for p in err.absolute_path) or "<root>"
        errors.append(f"{loc}: {err.message}")

    if strict and not errors:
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
