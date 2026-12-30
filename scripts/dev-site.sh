#!/usr/bin/env bash
# Run the three site binaries together, or just one for iterative development.
set -euo pipefail
export CHOBITS_SITE_ID="${CHOBITS_SITE_ID:-dev}"
export CHOBITS_STATE_DIR="${CHOBITS_STATE_DIR:-$PWD/.chobits}"
export CHOBITS_RUNTIME_DIR="${CHOBITS_RUNTIME_DIR:-$CHOBITS_STATE_DIR/run}"
# Keep an existing workstation configuration out of the disposable site.
export XDG_CONFIG_HOME="$CHOBITS_STATE_DIR/config"
export CHOBITS_SYSTEM_CONFIG_DIR="${CHOBITS_SYSTEM_CONFIG_DIR:-/var/empty}"
export CHOBITS_AUTH_GATEWAY_SOCKET="${CHOBITS_AUTH_GATEWAY_SOCKET:-$CHOBITS_RUNTIME_DIR/proxy/http.sock}"
export CHOBITS_STUDIO_STATIC_SOCKET="${CHOBITS_STUDIO_STATIC_SOCKET:-$CHOBITS_RUNTIME_DIR/studio/http.sock}"
export CHOBITS_STUDIO_ORIGIN="${CHOBITS_STUDIO_ORIGIN:-http://${CHOBITS_DEV_PROXY_LISTEN:-127.0.0.1:8080}}"
if [[ ${CHOBITS_DEV_DISABLE_AIGIS:-0} == 1 ]]; then
    export CHOBITS_AIGIS_ENABLED=false
fi
listen="${CHOBITS_DEV_LISTEN:-127.0.0.1:8787}"
if [[ -z ${CHOBITS_DEV_LISTEN:-} ]] && (echo > /dev/tcp/127.0.0.1/8787) 2>/dev/null; then
    listen=127.0.0.1:18787
fi
if [[ -n ${CHOBITS_WORKER_TOKEN_FILE:-} && -z ${CHOBITS_WORKER_TOKEN:-} ]]; then
    credential="CHOBITS_WORKER_TOKEN_FILE=$CHOBITS_WORKER_TOKEN_FILE"
else
    credential="CHOBITS_WORKER_TOKEN=${CHOBITS_WORKER_TOKEN:-dev-local-worker-token}"
fi
unset CHOBITS_WORKER_TOKEN CHOBITS_WORKER_TOKEN_FILE
run_core() {
    export "$credential"
    exec "$@" serve --worker-listen "$listen"
}
case "${1:-all}" in
    bootstrap) exec cargo run --locked --bin chobits -- person bootstrap \
        --issuer "${CHOBITS_DEV_ISSUER:-https://dev.local}" --subject "${CHOBITS_DEV_SUBJECT:-dev-user}" --name dev ;;
    chobits) run_core cargo run --locked --bin chobits -- ;;
    aigis|babylon) exec cargo run --locked -p "$1" --bin "$1" ;;
    all) ;;
    *) echo "Expected all, bootstrap, chobits, aigis or babylon" >&2; exit 2 ;;
esac

if [[ ! -f studio/dist/index.html ]]; then (cd studio && npm run build); fi
cargo build --locked --workspace --bins
bin="${CARGO_TARGET_DIR:-target}/debug"
pids=()
stop_site() {
    for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null || true; done
    wait || true
}
trap stop_site EXIT
trap 'exit 130' INT TERM
run_core "$bin/chobits" &
pids+=("$!")
# Let core initialize the single-user development certificates before the
# other processes load them. Production units use independent credentials.
for attempt in {1..150}; do
    kill -0 "${pids[0]}"
    if curl -fsS -o /dev/null "http://$listen/healthz" 2>/dev/null; then break; fi
    if [[ $attempt == 150 ]]; then echo 'Core startup timed out' >&2; exit 1; fi
    sleep 0.1
done
"$bin/babylon" &
pids+=("$!")
if [[ ${CHOBITS_AIGIS_ENABLED:-true} != false ]]; then
    "$bin/aigis" &
    pids+=("$!")
fi
python3 scripts/dev-auth-proxy.py &
pids+=("$!")
wait -n
