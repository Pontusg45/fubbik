# Contributing to Fubbik

## Prerequisites

- Node.js v22+
- pnpm package manager
- Rust (toolchain pinned in `rust-toolchain.toml`) and `just`
- Docker (the test adapter supplies PostgreSQL 18, pgvector, AGE, and ICU)
- `jq` (used by `just test-changed`)
- (Optional) Ollama for AI features

## Setup

1. Clone the repo
2. `pnpm install`
3. Copy `.env.example` to `.env` and fill in values
4. `just rust-test-db-start` — start the canonical database; the Rust server applies migrations
5. `pnpm dev` — starts web (port 3001) + API (port 3000)

## Project Structure

```
fubbik/
├── apps/
│   ├── web/         # Frontend (TanStack Router + React, Vite SPA)
│   ├── vscode/      # VS Code extension
│   ├── desktop/     # GPUI desktop app (own cargo workspace)
│   └── raycast/     # Raycast extension (npm, outside the pnpm workspace)
├── packages/
│   ├── client/      # Generated OpenAPI client and wire contracts
│   ├── db/          # Read-only Drizzle reference schema (Studio)
│   ├── env/         # Web environment validation
│   └── config/      # Shared TypeScript config
├── crates/          # Rust API, database, CLI, MCP and core libraries (what ships)
├── tools/
│   ├── kit/         # `fk` terminal CLI
│   └── review-harness/  # Review linting tool (rules in `review-rules.toml`)
├── agents/          # Authored skills, commands and MCP config for AI agents
├── scripts/
│   ├── test/        # Rust test and test-database scripts
│   └── release/     # Release packaging and smoke tests
└── docs/
```

## Architecture

The active Rust backend follows **repository → service → route** under
`crates/fubbik-db` and `crates/fubbik-api`. SQLx migrations are the sole schema
authority. The old TypeScript backend was removed; `git log --diff-filter=D -- legacy`
finds it, and code comments citing `legacy/…` paths point into that history.

- **Repository** (`crates/fubbik-db/src/repo/`): tenant-scoped PostgreSQL behavior
- **Service** (`crates/fubbik-api/src/*/service.rs`): domain orchestration
- **Route** (`crates/fubbik-api/src/*/routes.rs`): Axum HTTP interface

## Adding a New Feature

### 1. Database schema

Add a forward-only SQLx migration under `crates/fubbik-db/migrations/`.

### 2. Repository

Create `crates/fubbik-db/src/repo/your_feature.rs` and export it from `repo/mod.rs`.

### 3. Service

Create `crates/fubbik-api/src/your_feature/service.rs`.

### 4. Routes

Create `crates/fubbik-api/src/your_feature/routes.rs` and register its router.
Add its handlers and types to `crates/fubbik-api/src/openapi.rs`, then
regenerate `openapi.json` (`cargo run -q -p fubbik -- openapi > openapi.json`)
and the web client types (`pnpm gen:api`).

### 5. Web UI

Create route at `apps/web/src/routes/your-feature.tsx`.

### 6. Verify

Run the focused test, then `just rust-test`. It starts and stops the canonical
PostgreSQL adapter and runs formatting, strict Clippy, migration checks, and the
full Rust workspace suite. Use `just rust-test-fast` for database-free library
and CLI HTTP contract checks while iterating.

To run a database-backed Cargo test directly, use
`./scripts/test/rust-test-db.sh start && DATABASE_URL="$(./scripts/test/rust-test-db.sh url)" cargo test -p fubbik-db --test seed`.

To test only what you touched, run `just test-changed [base]` (base defaults
to `main`; requires `jq` on your `PATH`). It maps files changed since the merge
base, including uncommitted and untracked ones, to workspace crates, adds their
transitive reverse dependencies, and runs `cargo test -p` for that set. It
starts the database adapter only when `fubbik-db`, `fubbik-api` or `fubbik` is
in the set, and runs `pnpm run check-types` plus the web unit tests when
`apps/web` or `packages/` changed. A change to the root `Cargo.toml`,
`Cargo.lock` or `rust-toolchain.toml` falls back to the full
`scripts/test/test-rust.sh`. Add `--dry-run` to print the plan without running
it; with nothing changed it prints `nothing changed since <base>`.

### Shared build cache

`just` recipes export `CARGO_TARGET_DIR` so every worktree builds into the main
checkout's `target/` and shares one cache. Plain `cargo` does not share it
unless you export `CARGO_TARGET_DIR` the same way. Concurrent builds wait on
Cargo's lock. Never `cargo clean` the shared directory while another worktree
is building.

## Common Commands

| Command                | Description             |
| ---------------------- | ----------------------- |
| `pnpm dev`             | Start dev server        |
| `pnpm build`           | Build for production    |
| `pnpm test`            | Run tests               |
| `pnpm run check-types` | Type-check all packages |
| `pnpm ci`              | Full CI pipeline        |
| `pnpm db:studio`       | Open Drizzle Studio     |
| `just rust-test`       | Full Rust verification on PG18 + AGE |
| `just rust-test-fast`  | Database-free Rust library checks |
| `just test-changed`    | Test changed crates + reverse deps |
| `pnpm kill:all`        | Free ports 3000 + 3001  |
| `just service-start`   | Start via launchd (macOS) |
| `pnpm knip`            | Find unused files, exports and deps |

## Code Style

- TypeScript strict mode
- Formatting: `pnpm fmt`
- Linting: `pnpm lint`
- All database PKs use `text` type (UUID as text)
- SQLx migrations are forward-only and schema-qualified
- Axum extractors validate the HTTP interface
