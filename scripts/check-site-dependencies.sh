#!/usr/bin/env bash
# Integration tests may assemble all three services. Shipped binaries must
# reach one another exclusively through the shared protocol.
set -euo pipefail

check_site_package() {
    local package=$1 forbidden=$2 tree
    tree=$(cargo tree --locked --offline -p "$package" --edges normal,build --prefix none)
    if grep -E "^($forbidden) v" <<<"$tree" >&2; then
        echo "Unexpected production dependency in $package" >&2
        exit 1
    fi
}

check_site_package chobits 'aigis|babylon|opendal'
check_site_package aigis 'chobits|babylon|opendal|sqlx|sqlx-sqlite'
check_site_package babylon 'chobits|aigis|sqlx|sqlx-sqlite'
check_site_package chobits-protocol 'chobits|aigis|babylon|opendal|sqlx|sqlx-sqlite'
