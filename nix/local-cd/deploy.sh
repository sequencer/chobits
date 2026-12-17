#!/usr/bin/env bash
set -euo pipefail

BRANCH="${MISAKAS_CD_BRANCH:?MISAKAS_CD_BRANCH is required}"
STATE_HOME="${XDG_STATE_HOME:-$HOME/.local/state}"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
CD_ROOT="$STATE_HOME/misakas/$BRANCH"
TOOLS_ROOT="$STATE_HOME/misakas/tools"
BARE_REPO="${MISAKAS_BARE_REPO:-$HOME/wksp/misakas.git}"
SYSTEM="${MISAKAS_CD_SYSTEM:-x86_64-linux}"
LISTEN="${MISAKAS_LISTEN_ADDR:?MISAKAS_LISTEN_ADDR is required}"

USER_NAME="${USER:-$(id -un)}"
PATH="$TOOLS_ROOT/sqlite-bin/bin:$TOOLS_ROOT/sqlite/bin${PATH:+:$PATH}:/etc/profiles/per-user/$USER_NAME/bin:$HOME/.nix-profile/bin:/run/current-system/sw/bin:/usr/bin:/bin"
export PATH

mkdir -p "$CD_ROOT/logs"
if [ "${MISAKAS_ENABLE_BACKUP:-0}" = "1" ]; then
  mkdir -p "$CD_ROOT/backups"
fi

exec 9>"$CD_ROOT/deploy.lock"
flock -w 600 9

STATUS_FILE="$CD_ROOT/last-deploy.json"
START_TS="$(date +%s)"
LOG_FILE="$CD_ROOT/logs/deploy-$(date -u +%Y%m%dT%H%M%SZ)-$$.log"

STATUS="running"
STAGE="init"
REV=""
PREV_REV=""
SUBJECT=""
OUT_PATH=""
HOOK_EMITTED=0

emit_status_and_hook() {
  if [ "$HOOK_EMITTED" = "1" ] || [ "$STATUS" = "skipped" ]; then
    return 0
  fi
  HOOK_EMITTED=1

  local end_ts duration timestamp tmp_status post_hook hook_timeout
  end_ts="$(date +%s)"
  duration=$((end_ts - START_TS))
  timestamp="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  tmp_status="$(mktemp "$CD_ROOT/last-deploy.json.XXXXXX")"

  jq -n \
    --arg branch "$BRANCH" \
    --arg status "$STATUS" \
    --arg stage "$STAGE" \
    --arg rev "$REV" \
    --arg prev_rev "$PREV_REV" \
    --arg subject "$SUBJECT" \
    --arg out_path "$OUT_PATH" \
    --arg listen_addr "$LISTEN" \
    --argjson duration_secs "$duration" \
    --arg timestamp "$timestamp" \
    --arg log_file "$LOG_FILE" \
    '{
      branch: $branch,
      status: $status,
      stage: $stage,
      rev: $rev,
      prev_rev: $prev_rev,
      subject: $subject,
      out_path: $out_path,
      listen_addr: $listen_addr,
      duration_secs: $duration_secs,
      timestamp: $timestamp,
      log_file: $log_file
    }' > "$tmp_status"
  mv -f "$tmp_status" "$STATUS_FILE"

  post_hook="${MISAKAS_DEPLOY_POST_HOOK:-$HOME/.config/misakas/hooks/post-deploy}"
  hook_timeout="${MISAKAS_DEPLOY_HOOK_TIMEOUT:-30}"
  if [ -n "$post_hook" ] && [ -x "$post_hook" ]; then
    (
      export MISAKAS_DEPLOY_BRANCH="$BRANCH"
      export MISAKAS_DEPLOY_STATUS="$STATUS"
      export MISAKAS_DEPLOY_STAGE="$STAGE"
      export MISAKAS_DEPLOY_REV="$REV"
      export MISAKAS_DEPLOY_PREV_REV="$PREV_REV"
      export MISAKAS_DEPLOY_SUBJECT="$SUBJECT"
      export MISAKAS_DEPLOY_OUT_PATH="$OUT_PATH"
      export MISAKAS_DEPLOY_LISTEN_ADDR="$LISTEN"
      export MISAKAS_DEPLOY_DURATION_SECS="$duration"
      export MISAKAS_DEPLOY_TIMESTAMP="$timestamp"
      export MISAKAS_DEPLOY_LOG_FILE="$LOG_FILE"
      export MISAKAS_DEPLOY_STATUS_FILE="$STATUS_FILE"
      timeout "$hook_timeout" "$post_hook" "$STATUS_FILE"
    ) >>"$LOG_FILE" 2>&1 || true
  fi
}

on_exit() {
  local rc=$?
  if [ "$HOOK_EMITTED" = "0" ]; then
    if [ "$rc" -ne 0 ] && [ "$STATUS" = "running" ]; then
      STATUS="failed"
    fi
    emit_status_and_hook
  fi
  exit "$rc"
}
trap on_exit EXIT

atomic_symlink() {
  local target="$1"
  local link_path="$2"
  local tmp_link="${link_path}.tmp.$$"
  ln -sfn "$target" "$tmp_link"
  mv -Tf "$tmp_link" "$link_path"
}

REV="$(git -C "$BARE_REPO" rev-parse --verify "refs/heads/$BRANCH")"
if [ -f "$STATUS_FILE" ]; then
  PREV_REV="$(jq -r '.rev // ""' "$STATUS_FILE" 2>/dev/null || true)"
fi

if [ "$REV" = "$PREV_REV" ] && [ -x "$CD_ROOT/current/bin/misakas" ] && [ "${MISAKAS_DEPLOY_FORCE:-0}" != "1" ]; then
  STATUS="skipped"
  exit 0
fi

SUBJECT="$(git -C "$BARE_REPO" log -1 --format=%s "$REV")"

STAGE="build"
if ! nix build "git+file://${BARE_REPO}?ref=${BRANCH}#hydraJobs.localContinuousDeployment.${SYSTEM}" \
  --out-link "$CD_ROOT/next" >"$LOG_FILE" 2>&1; then
  STATUS="build_failed"
  exit 1
fi
OUT_PATH="$(readlink -f "$CD_ROOT/next")"

DB_PATH="${MISAKAS_STATE_DIR:-$DATA_HOME/misakas}/site.db"
BACKUP_FILE=""
if [ "${MISAKAS_ENABLE_BACKUP:-0}" = "1" ]; then
  STAGE="backup"
  if [ -f "$DB_PATH" ]; then
    SHORT_REV="${REV:0:12}"
    TS="$(date -u +%Y%m%dT%H%M%SZ)"
    BACKUP_FILE="$CD_ROOT/backups/site-${TS}-${SHORT_REV}.db"
    sqlite3 "$DB_PATH" ".backup '$BACKUP_FILE'"
    shopt -s nullglob
    backups=( "$CD_ROOT/backups"/site-*.db )
    shopt -u nullglob
    if [ "${#backups[@]}" -gt 10 ]; then
      ls -1t "${backups[@]}" | tail -n +11 | xargs -r rm -f
    fi
  fi
fi

STAGE="switch"
PREV_OUT=""
if [ "${MISAKAS_ENABLE_ROLLBACK:-0}" = "1" ] && [ -L "$CD_ROOT/current" ]; then
  PREV_OUT="$(readlink -f "$CD_ROOT/current" || true)"
  if [ -n "$PREV_OUT" ]; then
    atomic_symlink "$PREV_OUT" "$CD_ROOT/previous"
  fi
fi
atomic_symlink "$OUT_PATH" "$CD_ROOT/current"
rm -f "$CD_ROOT/next"

STAGE="restart"
systemctl --user restart "misakas-cd@${BRANCH}.service"

STAGE="healthcheck"
HEALTHY=0
for _ in $(seq 1 30); do
  if curl -sf --max-time 2 "http://${LISTEN}/fed/v1/health" >/dev/null 2>&1; then
    HEALTHY=1
    break
  fi
  sleep 1
done

if [ "$HEALTHY" = "1" ]; then
  STATUS="deployed"
  STAGE="done"
  emit_status_and_hook
  LATEST="$(git -C "$BARE_REPO" rev-parse --verify "refs/heads/$BRANCH")"
  if [ "$LATEST" != "$REV" ]; then
    exec 9>&-
    exec "$0"
  fi
  exit 0
fi

if [ "${MISAKAS_ENABLE_ROLLBACK:-0}" = "1" ] && [ -n "$PREV_OUT" ]; then
  STAGE="rollback"
  atomic_symlink "$PREV_OUT" "$CD_ROOT/current"
  if [ -n "$BACKUP_FILE" ] && [ -f "$BACKUP_FILE" ]; then
    rm -f "${DB_PATH}-wal" "${DB_PATH}-shm"
    cp -f "$BACKUP_FILE" "$DB_PATH"
  fi
  systemctl --user restart "misakas-cd@${BRANCH}.service" || true
  STATUS="rolled_back"
  exit 1
fi

STATUS="healthcheck_failed"
exit 1
