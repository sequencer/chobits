dev:
    @bash -euo pipefail -c '\
      sock="${CHOBITS_PROXY_SOCKET:-.chobits/run/proxy/http.sock}"; \
      export CHOBITS_PROXY_SOCKET="$sock"; \
      export CHOBITS_WORKER_TOKEN="${CHOBITS_WORKER_TOKEN:-dev-local-worker-token}"; \
      python3 scripts/dev-auth-proxy.py & \
      proxy_pid=$!; \
      trap "kill $proxy_pid 2>/dev/null || true" EXIT INT TERM; \
      nix develop -c cargo run --locked --bin chobits -- serve --site-id dev --proxy-socket "$sock" \
    '

demo:
    nix run .#federation-demo-interactive
