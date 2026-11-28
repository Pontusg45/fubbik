set dotenv-load := false
set shell := ["bash", "-euo", "pipefail", "-c"]

# Share one cargo target dir across every worktree: the main checkout's target/.
# `--git-common-dir` is <main>/.git from the main checkout and from any worktree.
export CARGO_TARGET_DIR := env("CARGO_TARGET_DIR", parent_directory(shell('git rev-parse --path-format=absolute --git-common-dir 2>/dev/null || echo "$1"', justfile_directory() / ".git")) / "target")

# Show grouped commands.
default:
    @just --groups

# Install workspace dependencies.
[group('Development')]
install:
    pnpm install

# Free the dev ports, then start the API (3000) and web (3001) in parallel (Ctrl+C stops all).
[group('Development')]
dev: kill-dev
    #!/usr/bin/env bash
    trap 'kill 0' EXIT
    just start-api &
    just start-web &
    wait

# Stop processes on the default dev ports. Stops instead if the desktop app holds :3000 (its built-in server).
[group('Development')]
kill-dev:
    #!/usr/bin/env bash
    set -euo pipefail
    holder="$( (lsof -nP -iTCP:3000 -sTCP:LISTEN -Fc 2>/dev/null || true) | sed -n 's/^c//p' | head -1)"
    if [[ "$holder" == fubbik-desktop* ]]; then
        echo "The fubbik desktop app serves :3000 (its built-in server). Quit it first, or use its server as is." >&2
        exit 1
    fi
    cargo run -q -p kit -- port kill 3000 3001

# Builds, then `exec`s the binary so this terminal's foreground process is the
# server itself: Ctrl+C reaches it directly (no leftover just/cargo wrapper that
# can die and orphan the server on :3000).
#
# Start the Rust API server on 3000, with .env loaded.
[group('Development')]
start-api:
    #!/usr/bin/env bash
    set -euo pipefail
    echo "🚀 Starting the fubbik API..."
    set -a
    source .env
    set +a
    cargo build -p fubbik
    exec "$CARGO_TARGET_DIR/debug/fubbik" serve --port 3000

# Start the web app on 3001 (waits for the API health check first).
[group('Development')]
start-web:
    #!/usr/bin/env bash
    set -euo pipefail
    echo "Waiting for API at http://127.0.0.1:3000/api/health ..."
    for i in {1..120}; do
      if curl -sf http://127.0.0.1:3000/api/health >/dev/null; then
        echo "API ready."
        break
      fi
      if (( i == 120 )); then
        echo "API did not become ready in time." >&2
        exit 1
      fi
      sleep 0.5
    done
    echo "🌐 Starting the web app..."
    exec pnpm run dev:web

alias dev-server := start-api
alias dev-rust := start-api
alias dev-web := start-web

# Its embedded terminal (libghostty-vt 0.2.2) builds with Zig 0.15.2: `brew install zig@0.15`.
#
# Start the GPUI desktop app (its own cargo workspace in apps/desktop).
[group('Development')]
start-desktop:
    PATH="/opt/homebrew/opt/zig@0.15/bin:$PATH" SQLX_OFFLINE=true cargo run --manifest-path apps/desktop/Cargo.toml

alias desktop := start-desktop

# Build the desktop app as ~/Applications/fubbik.app and pin it to the Dock.
[group('Development')]
desktop-install:
    ./apps/desktop/scripts/install-app.sh

# Build all applications and packages.
[group('Build')]
build:
    pnpm run build

# Type-check all applications and packages.
[group('Build')]
check-types:
    pnpm run check-types

# Run the test suite (starts the Rust test database first; `@fubbik/db` tests need it).
[group('Test')]
test: rust-test-db-start
    pnpm run test

# Start the canonical PostgreSQL 18 + vector + AGE Rust test adapter.
[group('Test')]
rust-test-db-start:
    ./scripts/test/rust-test-db.sh start

# Stop and remove the canonical Rust test database.
[group('Test')]
rust-test-db-stop:
    ./scripts/test/rust-test-db.sh stop

# Run the complete Rust suite against the canonical database adapter.
[group('Test')]
rust-test:
    ./scripts/test/test-rust.sh

alias test-rust := rust-test

# Run database-free Rust libraries and CLI HTTP contract tests.
[group('Test')]
rust-test-fast:
    cargo fmt --all --check
    CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 SQLX_OFFLINE=true cargo test -p fubbik-contracts -p fubbik-cli -p fubbik-mcp -p review-harness -p kit

alias test-rust-fast := rust-test-fast

# Test only crates changed since a base (default main) plus reverse deps. Flags: --dry-run.
[group('Test')]
test-changed *args:
    ./scripts/test/test-changed.sh {{args}}

# Lint the workspace.
[group('Build')]
lint:
    pnpm run lint

# Format the workspace.
[group('Build')]
format:
    pnpm run fmt

# Check workspace formatting.
[group('Build')]
format-check:
    pnpm run fmt:check

# Run the full CI pipeline locally (starts the Rust test database first).
[group('Build')]
ci: rust-test-db-start
    pnpm run ci

# Start the development database (compose `db` service).
[group('Database')]
db-start:
    docker compose up db -d

# Run the development database in the foreground.
[group('Database')]
db-watch:
    docker compose up db

# Stop the development database.
[group('Database')]
db-stop:
    docker compose stop db

# Stop and remove the development database container.
[group('Database')]
db-down:
    docker compose down db

# Open Drizzle Studio on the read-only reference schema.
[group('Database')]
db-studio:
    pnpm --filter @fubbik/db db:studio

# Seed the database.
[group('Database')]
seed:
    pnpm run seed

selfhost := "docker compose -f docker-compose.selfhost.yml"

# Start the self-hosted Docker stack (`seed=true` loads sample data on first run).
[group('Docker')]
docker-up seed="false":
    SEED_DATABASE={{seed}} {{selfhost}} up -d

# Stop the self-hosted Docker stack.
[group('Docker')]
docker-down:
    {{selfhost}} down

# Stop the self-hosted stack and delete its volumes.
[group('Docker')]
docker-clean:
    {{selfhost}} down -v

# Follow logs from the self-hosted Docker stack (optionally one service).
[group('Docker')]
docker-logs service="":
    {{selfhost}} logs -f {{service}}

# Build the server image.
[group('Docker')]
docker-build:
    docker build -t pontusg45/fubbik-server:latest -f docker/build/server.Dockerfile .

# Push the server image (public registry: confirm before running).
[group('Docker')]
docker-push:
    docker push pontusg45/fubbik-server:latest

launch_plist := home_directory() / "Library/LaunchAgents/com.fubbik.server.plist"
service_logs := home_directory() / ".fubbik/logs"

# Start the launchd-managed server.
[group('Service')]
[macos]
service-start:
    launchctl load {{launch_plist}} && launchctl start com.fubbik.server && echo 'Fubbik started'

# Stop the launchd-managed server.
[group('Service')]
[macos]
service-stop:
    launchctl stop com.fubbik.server && launchctl unload {{launch_plist}} && echo 'Fubbik stopped'

# Restart the launchd-managed server.
[group('Service')]
[macos]
service-restart:
    -just service-stop
    just service-start

# Show launchd server status and recent logs.
[group('Service')]
[macos]
service-status:
    launchctl list com.fubbik.server 2>/dev/null && echo '--- Logs (last 10 lines) ---' && tail -10 {{service_logs}}/server.log || echo 'Not running'

# Follow the launchd server log (`err=true` for stderr).
[group('Service')]
[macos]
service-logs err="false":
    tail -f {{service_logs}}/{{ if err == "true" { "server.err" } else { "server.log" } }}
