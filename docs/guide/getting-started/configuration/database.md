---
tags:
    - guide
    - configuration
    - database
description: PostgreSQL setup and required extensions
---

# Database Setup

Fubbik uses PostgreSQL with two extensions:

- **pgvector** (0.8.2) — 768-dimensional vector embeddings for semantic search
- **pg_trgm** — trigram-based fuzzy text search

## Docker (Recommended)

The included `docker-compose.yml` sets up PostgreSQL with both extensions pre-installed:

```bash
docker compose up -d db
```

## Schema Management

The schema is owned by forward-only sqlx migrations in `crates/fubbik-db/migrations/`. The server and `fubbik seed` apply pending
migrations when they connect; there is no separate push step. To change the schema, add a new migration file (never edit an applied
one).

`packages/db/src/schema/` holds a read-only Drizzle reference schema, checked against the migrations by `pnpm --filter @fubbik/db test`.
Open it in Drizzle Studio for inspection:

```bash
pnpm db:studio
```

## Seed Data

Populate with sample data for development:

```bash
pnpm seed
```

This creates: 1 dev user, 24 chunks, 36 connections, 5 tag types, 40 tags, 1 codebase, 2 use cases, 3 requirements, 1 plan, and more.
