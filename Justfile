bare_repo := parent_directory(justfile_directory()) / "misakas.git"
config_dir := env("XDG_CONFIG_HOME", env("HOME") / ".config") / "misakas"
state_dir := env("XDG_STATE_HOME", env("HOME") / ".local/state") / "misakas"
systemd_user_dir := env("XDG_CONFIG_HOME", env("HOME") / ".config") / "systemd/user"
system := "x86_64-linux"
master_listen := "127.0.0.1:8797"
stable_listen := "127.0.0.1:8787"
nixpkgs_unstable := "nixpkgs/nixpkgs-unstable"

_install-tools:
    mkdir -p "{{state_dir}}/tools"
    nix build "{{nixpkgs_unstable}}#codex" --out-link "{{state_dir}}/tools/codex"
    NIXPKGS_ALLOW_UNFREE=1 nix build --impure "{{nixpkgs_unstable}}#antigravity-cli" --out-link "{{state_dir}}/tools/agy"
    nix build "{{nixpkgs_unstable}}#bubblewrap" --out-link "{{state_dir}}/tools/bubblewrap"
    nix build "{{nixpkgs_unstable}}#sqlite.bin" --out-link "{{state_dir}}/tools/sqlite"

_install-units:
    install -Dm0755 nix/local-cd/run.sh "{{config_dir}}/local-cd/run.sh"
    install -Dm0755 nix/local-cd/deploy.sh "{{config_dir}}/local-cd/deploy.sh"
    install -Dm0644 nix/local-cd/misakas-cd@.service "{{systemd_user_dir}}/misakas-cd@.service"
    install -Dm0644 nix/local-cd/misakas-cd-deploy@.service "{{systemd_user_dir}}/misakas-cd-deploy@.service"
    mkdir -p "{{systemd_user_dir}}"
    sed "s|%h/wksp/misakas.git|{{bare_repo}}|g" nix/local-cd/misakas-cd-deploy@.path > "{{systemd_user_dir}}/misakas-cd-deploy@.path"
    chmod 0644 "{{systemd_user_dir}}/misakas-cd-deploy@.path"
    @if [ ! -f "{{config_dir}}/local-cd.env" ]; then \
      printf 'MISAKAS_BARE_REPO=%s\nMISAKAS_CD_SYSTEM=%s\n# MISAKAS_DEPLOY_POST_HOOK=%s/hooks/post-deploy\n' \
        "{{bare_repo}}" "{{system}}" "{{config_dir}}" > "{{config_dir}}/local-cd.env"; \
    fi

install-master: _install-tools _install-units
    @if [ ! -f "{{config_dir}}/local-cd-master.env" ]; then \
      tok="$(python3 -c 'import secrets; print(secrets.token_hex(32))')"; \
      printf 'MISAKAS_SITE_ID=misakas-master\nMISAKAS_LISTEN_ADDR=%s\nMISAKAS_PROXY_SOCKET=%s\nMISAKAS_WORKER_TOKEN=%s\nMISAKAS_CLEAN_STATE=1\nMISAKAS_ENABLE_BACKUP=0\nMISAKAS_ENABLE_ROLLBACK=0\n' \
        "{{master_listen}}" "{{state_dir}}/master-proxy.sock" "$tok" > "{{config_dir}}/local-cd-master.env"; \
    fi
    systemctl --user daemon-reload
    systemctl --user enable misakas-cd@master.service
    systemctl --user enable --now misakas-cd-deploy@master.path

install-stable: _install-tools _install-units
    @if [ ! -f "{{config_dir}}/local-cd-stable.env" ]; then \
      tok="$(python3 -c 'import secrets; print(secrets.token_hex(32))')"; \
      printf 'MISAKAS_LISTEN_ADDR=%s\nMISAKAS_PROXY_SOCKET=%s\nMISAKAS_WORKER_TOKEN=%s\nMISAKAS_CLEAN_STATE=0\nMISAKAS_ENABLE_BACKUP=1\nMISAKAS_ENABLE_ROLLBACK=1\n' \
        "{{stable_listen}}" "{{state_dir}}/stable-proxy.sock" "$tok" > "{{config_dir}}/local-cd-stable.env"; \
    fi
    systemctl --user daemon-reload
    systemctl --user enable misakas-cd@stable.service
    systemctl --user enable --now misakas-cd-deploy@stable.path

dev:
    @bash -euo pipefail -c '\
      tok="${MISAKAS_WORKER_TOKEN:-$(python3 -c "import secrets; print(secrets.token_hex(32))")}"; \
      sock="${MISAKAS_PROXY_SOCKET:-.misakas/proxy/http.sock}"; \
      export MISAKAS_WORKER_TOKEN="$tok" MISAKAS_PROXY_SOCKET="$sock"; \
      python3 scripts/dev-auth-proxy.py & \
      proxy_pid=$!; \
      trap "kill $proxy_pid 2>/dev/null || true" EXIT INT TERM; \
      nix develop -c cargo run --locked --bin misakas -- serve --site-id dev --proxy-socket "$sock" \
    '

install: install-master install-stable

deploy-master:
    systemctl --user start --no-block misakas-cd-deploy@master.service

deploy-stable:
    systemctl --user start --no-block misakas-cd-deploy@stable.service
