# ADR 0004: One Rust binary replaces the TypeScript backend

- Status: Accepted
- Date: 2026-07-28 (cutover completed 2026-09-25)

## Context

The backend was an Elysia/Effect TypeScript service layer (`packages/api`, `packages/db`, `apps/server`), with a Commander.js CLI and a
TypeScript MCP server. Shipping it needed a Node or Bun runtime, graph sync and context assembly were slow and memory-hungry, and error
handling relied on convention rather than the compiler.

## Decision

The API, CLI, MCP server, background jobs and the built web assets ship as one Rust binary, `fubbik` (`crates/fubbik`), backed only by
PostgreSQL. The web app stays TypeScript at build time and is served by that binary as a client-rendered SPA. The CLI and MCP server are
HTTP clients of the API, never direct database users. The database schema is owned by sqlx migrations in `crates/fubbik-db/migrations/`.

## Consequences

- Production and seed images contain no Node or Bun runtime; Node/pnpm are build-time tools only.
- `packages/db` survives only as a read-only Drizzle reference schema for Drizzle Studio, kept honest by a parity test against the
  migrations.
- Older docs and comments that cite Node files (`packages/db/src/repository/...`, `legacy/api/...`) describe the behavior the Rust port
  matched; those files no longer exist.
- Spec: `docs/archive/superpowers/specs/2026-07-28-rust-backend-cli-rewrite-design.md`.
