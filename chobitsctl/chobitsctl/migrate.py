"""Safe, idempotent configuration migration and rendering for NixOS activation and upgrades."""

from __future__ import annotations

import copy
import os
import secrets
import tomllib
from dataclasses import dataclass, field
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

from .render import sync_local_hosts, sync_rendered_stack
from .schema import (
    atomic_write_text,
    deep_merge,
    default_config,
    infer_legacy_mode,
    is_app_mode,
    load_schema,
    save_config,
    validate_config,
)


class MigrationError(Exception):
    """Raised when configuration cannot be safely parsed or fails schema validation."""


@dataclass
class MigrationResult:
    status: str  # "skipped" | "migrated" | "rendered" | "unchanged" | "incomplete"
    config_changed: bool = False
    backup_path: Path | None = None
    changes: list[str] = field(default_factory=list)
    rendered_files: list[Path] = field(default_factory=list)
    hosts_updated: bool = False
    warnings: list[str] = field(default_factory=list)


def _record_added_defaults(
    raw: dict[str, Any],
    merged: dict[str, Any],
    schema_node: dict[str, Any],
    changes: list[str],
    prefix: str = "",
) -> None:
    props = schema_node.get("properties")
    if not isinstance(props, dict):
        return
    for key, sub_schema in props.items():
        dotted = f"{prefix}.{key}" if prefix else key
        if key not in raw:
            changes.append(f"added default '{dotted}'")
            continue
        raw_val = raw[key]
        merged_val = merged.get(key)
        if isinstance(raw_val, dict) and isinstance(merged_val, dict):
            _record_added_defaults(raw_val, merged_val, sub_schema, changes, dotted)


def _strip_unknown_keys(
    node: Any,
    schema_node: dict[str, Any],
    changes: list[str],
    prefix: str = "",
) -> None:
    if schema_node.get("type") != "object" or not isinstance(node, dict):
        return
    props = schema_node.get("properties")
    if not isinstance(props, dict):
        return
    if schema_node.get("additionalProperties") is False:
        for key in list(node.keys()):
            if key not in props:
                dotted = f"{prefix}.{key}" if prefix else key
                del node[key]
                changes.append(f"removed obsolete key '{dotted}'")
    for key, sub_schema in props.items():
        if key in node:
            dotted = f"{prefix}.{key}" if prefix else key
            _strip_unknown_keys(node[key], sub_schema, changes, dotted)


def migrate_config_dict(
    raw_cfg: dict[str, Any],
    *,
    mode_override: str | None = None,
) -> tuple[dict[str, Any], list[str]]:
    """Migrate a parsed `stack.toml` dict onto the current schema safely.

    Returns `(migrated_cfg, changes)`. Raises `MigrationError` if the resulting
    config fails non-strict JSON Schema validation.
    """
    schema = load_schema()
    defaults = default_config()
    inferred_mode = infer_legacy_mode(raw_cfg)
    cfg = deep_merge(defaults, raw_cfg)
    changes: list[str] = []

    if "mode" not in raw_cfg:
        cfg["mode"] = mode_override or inferred_mode

    _record_added_defaults(raw_cfg, cfg, schema, changes)
    _strip_unknown_keys(cfg, schema, changes)

    if mode_override and cfg.get("mode") != mode_override:
        prev_mode = cfg.get("mode")
        cfg["mode"] = mode_override
        changes.append(f"switched mode from '{prev_mode}' to '{mode_override}'")

    # Standalone-only worker token migration:
    # In app mode, secrets are delivered externally (`CHOBITS_WORKER_TOKEN_FILE`, systemd
    # `LoadCredential`, or `EnvironmentFile`), so migration MUST NOT generate or import an
    # inline `site.worker_token` that could shadow or confuse external rotation.
    site = cfg.get("site")
    has_external_env_cred = bool(
        (os.environ.get("CHOBITS_WORKER_TOKEN") or "").strip()
        or (os.environ.get("CHOBITS_WORKER_TOKEN_FILE") or "").strip()
        or (os.environ.get("CREDENTIALS_DIRECTORY") or "").strip()
    )
    if (
        not is_app_mode(cfg)
        and not has_external_env_cred
        and isinstance(site, dict)
        and isinstance(site.get("worker_token"), str)
        and not site["worker_token"].strip()
        and not str(site.get("worker_token_file") or "").strip()
    ):
        state_dir_raw = site.get("state_dir")
        legacy_path = (
            Path(state_dir_raw) / "credentials" / "worker-token"
            if isinstance(state_dir_raw, str) and state_dir_raw.strip()
            else None
        )
        imported = False
        if legacy_path is not None and legacy_path.is_file():
            try:
                legacy_tok = legacy_path.read_text(encoding="utf-8").strip()
            except OSError:
                legacy_tok = ""
            if legacy_tok:
                site["worker_token"] = legacy_tok
                changes.append(f"imported site.worker_token from legacy {legacy_path}")
                imported = True
        if not imported and not validate_config(cfg, strict=True):
            site["worker_token"] = secrets.token_hex(32)
            changes.append("generated missing site.worker_token")

    errors = validate_config(cfg, strict=False)
    if errors:
        raise MigrationError(
            "Configuration failed schema validation:\n"
            + "\n".join(f"  - {err}" for err in errors)
        )

    return cfg, changes


def _is_readonly_target(path: Path) -> bool:
    if str(path).startswith("/nix/store/"):
        return True
    try:
        st_vfs = os.statvfs(path.parent)
        if bool(st_vfs.f_flag & os.ST_RDONLY):
            return True
    except OSError:
        pass
    return not os.access(path, os.W_OK)


def _write_backup(config_path: Path, raw_text: str) -> Path:
    stamp = datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ")
    candidate = config_path.with_name(f"{config_path.name}.bak.{stamp}")
    idx = 1
    while candidate.exists():
        candidate = config_path.with_name(f"{config_path.name}.bak.{stamp}.{idx}")
        idx += 1
    atomic_write_text(candidate, raw_text, mode=0o600)
    return candidate


def migrate_and_render(
    config_path: Path,
    output_dir: Path,
    *,
    mode_override: str | None = None,
    render: bool = True,
    sync_hosts: bool = True,
    hosts_path: Path = Path("/etc/hosts"),
    dry_run: bool = False,
    strict: bool = False,
) -> MigrationResult:
    """Safely migrate `config_path` in place (with backup) and re-render `output_dir`.

    - Missing `config_path`: returns `status="skipped"` without creating files.
    - Corrupt TOML or invalid schema values: raises `MigrationError` without
      modifying `config_path` or `output_dir`.
    - Valid schema but incomplete strict fields (e.g. empty `domain`): persists
      schema migration, skips rendering (preserving existing generated files),
      and returns `status="incomplete"` (or raises `MigrationError` if `strict=True`).
    """
    if not config_path.exists():
        return MigrationResult(status="skipped")

    try:
        raw_text = config_path.read_text(encoding="utf-8")
    except OSError as exc:
        raise MigrationError(f"Failed to read {config_path}: {exc}") from exc

    try:
        raw_cfg = tomllib.loads(raw_text)
    except tomllib.TOMLDecodeError as exc:
        raise MigrationError(f"Invalid TOML in {config_path}: {exc}") from exc

    migrated_cfg, changes = migrate_config_dict(
        copy.deepcopy(raw_cfg),
        mode_override=mode_override,
    )
    strict_errors = validate_config(migrated_cfg, strict=True)
    if strict and strict_errors:
        raise MigrationError(
            "Configuration failed strict validation:\n"
            + "\n".join(f"  - {err}" for err in strict_errors)
        )

    config_changed = migrated_cfg != raw_cfg
    backup_path: Path | None = None

    warnings: list[str] = []
    is_symlink = config_path.is_symlink()
    write_target = config_path.resolve() if is_symlink else config_path
    readonly_symlink = is_symlink and _is_readonly_target(write_target)

    current_mode = write_target.stat().st_mode & 0o777
    mode_needs_tighten = (not readonly_symlink) and current_mode != 0o600
    if mode_needs_tighten and not config_changed:
        changes.append(f"tightened {write_target} mode from {oct(current_mode)} to 0o600")

    if readonly_symlink:
        persisted_config_change = False
        if config_changed:
            warnings.append(
                f"{config_path} symlinks to read-only {write_target}; "
                "applied migration in memory without modifying source file"
            )
    else:
        persisted_config_change = config_changed or mode_needs_tighten
        if not dry_run:
            if config_changed:
                backup_path = _write_backup(write_target, raw_text)
                save_config(write_target, migrated_cfg)
            elif mode_needs_tighten:
                os.chmod(write_target, 0o600)

    if strict_errors:
        return MigrationResult(
            status="incomplete",
            config_changed=persisted_config_change,
            backup_path=backup_path,
            changes=changes,
            warnings=warnings
            + [
                f"Skipped rendering into {output_dir}: {err}" for err in strict_errors
            ],
        )

    rendered_files: list[Path] = []
    hosts_updated = False
    if render:
        _, rendered_files = sync_rendered_stack(migrated_cfg, output_dir, dry_run=dry_run)
    if sync_hosts and not dry_run:
        hosts_updated = sync_local_hosts(migrated_cfg, hosts_path=hosts_path)

    if persisted_config_change:
        status = "migrated"
    elif rendered_files or hosts_updated:
        status = "rendered"
    else:
        status = "unchanged"

    return MigrationResult(
        status=status,
        config_changed=persisted_config_change,
        backup_path=backup_path,
        changes=changes,
        rendered_files=rendered_files,
        hosts_updated=hosts_updated,
        warnings=warnings,
    )
