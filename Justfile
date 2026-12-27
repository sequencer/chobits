dev:
    @bash -euo pipefail -c '\
      state_dir="${CHOBITS_STATE_DIR:-$PWD/.chobits}"; \
      runtime_dir="${CHOBITS_RUNTIME_DIR:-$state_dir/run}"; \
      sock="${CHOBITS_AUTH_GATEWAY_SOCKET:-$runtime_dir/proxy/http.sock}"; \
      listen="${CHOBITS_DEV_LISTEN:-$(python3 -c "import socket; s = socket.socket(); res = s.connect_ex((\"127.0.0.1\", 8787)); s.close(); print(\"127.0.0.1:8787\" if res != 0 else \"127.0.0.1:18787\")")}"; \
      export CHOBITS_AUTH_GATEWAY_SOCKET="$sock"; \
      export CHOBITS_WORKER_TOKEN="${CHOBITS_WORKER_TOKEN:-dev-local-worker-token}"; \
      export CHOBITS_SYSTEM_CONFIG_DIR="${CHOBITS_SYSTEM_CONFIG_DIR:-/var/empty}"; \
      if [ ! -f studio/dist/index.html ]; then \
        nix develop -c sh -c "cd studio && npm run build"; \
      fi; \
      python3 scripts/dev-auth-proxy.py & \
      proxy_pid=$!; \
      trap "kill $proxy_pid 2>/dev/null || true" EXIT INT TERM; \
      nix develop -c cargo run --locked --bin chobits -- serve \
        --site-id dev \
        --listen "$listen" \
        --state-dir "$state_dir" \
        --runtime-dir "$runtime_dir" \
        --auth-gateway-socket "$sock" \
    '

dev-ui:
    nix develop -c sh -c 'cd studio && npm run dev'

demo-ui:
    nix develop -c sh -c 'cd studio && npm run dev:demo'

deploy-demo project="chobits-xinpian-tech":
    @bash -euo pipefail -c '\
      out="$(nix build --no-link --print-out-paths .#chobits-studio-demo)"; \
      wrangler_bin="$(nix develop -c which wrangler)"; \
      tmp="$(mktemp -d)"; \
      trap "rm -rf \"$tmp\"" EXIT; \
      cd "$tmp"; \
      "$wrangler_bin" pages deploy "$out" --project-name="{{project}}" \
    '

demo:
    nix run .#federation-demo-interactive
