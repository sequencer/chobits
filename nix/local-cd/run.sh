#!/usr/bin/env bash
set -euo pipefail

BRANCH="${MISAKAS_CD_BRANCH:?MISAKAS_CD_BRANCH is required}"
STATE_HOME="${XDG_STATE_HOME:-$HOME/.local/state}"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
CD_ROOT="$STATE_HOME/misakas/$BRANCH"
TOOLS_ROOT="$STATE_HOME/misakas/tools"
CURRENT="$CD_ROOT/current"

USER_NAME="${USER:-$(id -un)}"
PATH="$CURRENT/bin:$TOOLS_ROOT/codex/bin:$TOOLS_ROOT/agy/bin:$TOOLS_ROOT/bubblewrap/bin${PATH:+:$PATH}:/etc/profiles/per-user/$USER_NAME/bin:$HOME/.nix-profile/bin:/run/current-system/sw/bin:/usr/bin:/bin"
export PATH

export MISAKAS_STUDIO_DIST="${MISAKAS_STUDIO_DIST:-$CURRENT/share/misakas/studio}"
if [ -z "${MISAKAS_BWRAP_BIN:-}" ] && [ -x "$TOOLS_ROOT/bubblewrap/bin/bwrap" ]; then
  export MISAKAS_BWRAP_BIN="$TOOLS_ROOT/bubblewrap/bin/bwrap"
fi
if [ -z "${MISAKAS_CODEX_BIN:-}" ] && [ -x "$TOOLS_ROOT/codex/bin/codex" ]; then
  export MISAKAS_CODEX_BIN="$TOOLS_ROOT/codex/bin/codex"
fi
if [ -z "${MISAKAS_AGY_BIN:-}" ] && [ -x "$TOOLS_ROOT/agy/bin/agy" ]; then
  export MISAKAS_AGY_BIN="$TOOLS_ROOT/agy/bin/agy"
fi

if [ ! -x "$CURRENT/bin/misakas" ]; then
  echo "misakas binary not found or not executable at $CURRENT/bin/misakas; run deploy first." >&2
  exit 1
fi

LISTEN="${MISAKAS_LISTEN_ADDR:?MISAKAS_LISTEN_ADDR is required}"
SITE_ID_ARGS=()
if [ -n "${MISAKAS_SITE_ID:-}" ]; then
  SITE_ID_ARGS=(--site-id "$MISAKAS_SITE_ID")
fi

if [ "${MISAKAS_CLEAN_STATE:-0}" = "1" ]; then
  TMP_STATE="$(mktemp -d "${MISAKAS_TMP_BASE:-${TMPDIR:-/tmp}}/misakas-${BRANCH}.XXXXXX")"
  export MISAKAS_WORKSPACES_DIR="$TMP_STATE/workspaces"
  unset MISAKAS_DATABASE_URL

  CHILD_PID=""
  cleanup() {
    trap - EXIT INT TERM
    if [ -n "$CHILD_PID" ] && kill -0 "$CHILD_PID" 2>/dev/null; then
      kill -TERM "$CHILD_PID" 2>/dev/null || true
      wait "$CHILD_PID" 2>/dev/null || true
    fi
    rm -rf "$TMP_STATE"
  }
  trap cleanup EXIT INT TERM

  "$CURRENT/bin/misakas" serve "${SITE_ID_ARGS[@]}" --listen "$LISTEN" --state-dir "$TMP_STATE" &
  CHILD_PID=$!
  wait "$CHILD_PID"
else
  STATE_DIR="${MISAKAS_STATE_DIR:-$DATA_HOME/misakas}"
  exec "$CURRENT/bin/misakas" serve "${SITE_ID_ARGS[@]}" --listen "$LISTEN" --state-dir "$STATE_DIR"
fi
