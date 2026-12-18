dev:
    @bash -euo pipefail -c '\
      sock="${MISAKAS_PROXY_SOCKET:-.misakas/run/proxy/http.sock}"; \
      export MISAKAS_PROXY_SOCKET="$sock"; \
      python3 scripts/dev-auth-proxy.py & \
      proxy_pid=$!; \
      trap "kill $proxy_pid 2>/dev/null || true" EXIT INT TERM; \
      nix develop -c cargo run --locked --bin misakas -- serve --site-id dev --proxy-socket "$sock" \
    '
