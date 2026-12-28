# List the recipes.
default:
    @just --list

# Create .env if there is none, and install the web and memory dependencies.
setup:
    [ -f .env ] || cp .env.example .env
    cd web && npm ci --silent
    cd memory && pnpm install --frozen-lockfile --silent

# Build and run everything: web server (with the web app) and memory service. Ctrl-C stops both.
serve:
    #!/usr/bin/env bash
    set -euo pipefail
    (cd web && npm run build --silent)
    (cd memory && pnpm install --frozen-lockfile --silent)
    cargo build -q -p cna-server
    trap 'kill $(jobs -p) 2>/dev/null || true' EXIT
    (cd memory && exec node src/server.ts) &
    cargo run -q -p cna-server &
    wait -n

# Everything to run before a PR. Run `just setup` first in a new worktree.
check: check-rust check-web check-memory

check-rust:
    cargo test -q --workspace
    cargo clippy -q --workspace --all-targets

check-web:
    cd web && npm test --silent
    cd web && npx tsc --noEmit
    cd web && npm run build --silent

check-memory:
    cd memory && pnpm --silent test
    cd memory && pnpm exec tsc --noEmit

# Scenario balance on a fresh binary: the script reuses a stale target/release/cna-bench.
balance *args:
    cargo build -q --release -p cna-bench
    scripts/scenario-balance.sh {{args}}
