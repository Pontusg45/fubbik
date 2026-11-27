# ADR 0006: Optional feature groups are runtime switches

- Status: Accepted
- Date: 2026-10-29

## Context

Forks want to turn off whole areas (plans, requirements, matrices, coordination, learning paths, overlays, AI) without editing code.

## Decision

Feature groups are switched at server start by the optional, committed `fubbik.toml` `[features]` table (loader: `crates/fubbik-config`),
not by Cargo features. A disabled group's routes are not mounted and its background jobs do not start; `GET /api/capabilities` reports the
enabled groups and the web app hides disabled ones. The database schema is always complete: migrations are linear and never depend on the
switches. Personal machine settings stay in the gitignored `.env`.

## Consequences

- A fork changes behavior without recompiling, and there is one build to test rather than a feature matrix.
- New gated routes and jobs must check the switch explicitly (see `docs/agents/feature-switches.md`); the compiler does not enforce it.
- Disabled features still have their tables, so turning a feature back on needs no migration.
- Plan: `docs/archive/superpowers/plans/2026-10-29-fork-modularity.md`.
