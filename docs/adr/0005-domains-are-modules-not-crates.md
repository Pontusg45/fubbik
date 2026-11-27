# ADR 0005: API domains are modules in one crate

- Status: Accepted
- Date: 2026-07-28

## Context

`fubbik-api` holds every route domain (chunks, plans, coordination, requirements, matrices, ...) and is by far the largest crate. Splitting
it into a crate per domain, or per optional feature group, comes up regularly as a way to shrink it.

## Decision

Route domains stay modules inside `fubbik-api` (`crates/fubbik-api/src/<domain>/`, each with `routes`, `service` and `dto`), and their
repositories stay modules inside `fubbik-db` (`src/repo/`). Domains are not split into separate crates.

## Consequences

- The rewrite design judged that per-domain crates would degrade compile times without buying isolation: the domains share one
  database, one `AppError` and one OpenAPI document, so most of them would depend on each other anyway.
- Isolation between domains is enforced by the repository -> service -> route layering and by review, not by the crate graph.
- Very large single files are still split into submodules within the domain.
- Spec: `docs/archive/superpowers/specs/2026-07-28-rust-backend-cli-rewrite-design.md` (Crate layout).
- Revisit if incremental build times of `fubbik-api` become the main development bottleneck.
