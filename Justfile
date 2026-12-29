build-services:
    nix develop -c cargo build --locked --workspace --bins

dev:
    nix develop -c bash scripts/dev-site.sh

dev-bootstrap:
    nix develop -c bash scripts/dev-site.sh bootstrap

dev-core:
    nix develop -c bash scripts/dev-site.sh chobits

dev-aigis:
    nix develop -c bash scripts/dev-site.sh aigis

dev-babylon:
    nix develop -c bash scripts/dev-site.sh babylon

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
