---
tags:
    - guide
    - overview
description: Top-level index for the fubbik user guide
---

# Fubbik User Guide

Complete documentation for using the fubbik knowledge framework.

## Sections

### [Development](./development/)

- [Forking](./development/forking.md) — checklist for making a fork your own
- [Extending](./development/extending.md) — stable extension points

### [Getting Started](./getting-started/)

- Installation, configuration, and quick start
- Environment variables, database setup, and Ollama

### [Core Concepts](./core-concepts/)

- **Chunks** — types, tags, file references, health scores, and AI enrichment
- **Connections** — relation types, creation methods, and best practices
- **Organization** — codebases, workspaces, and scoping rules
- **Requirements** — BDD specifications, vocabulary, and traceability
- **Scope Registry** — optional metadata schema validation

### [Features](./features/)

- **Search** — full-text, semantic, and federated
- **Graph** — layouts, filtering, path finding
- **AI** — enrichment, context export, duplicate detection
- **Views** — kanban, browse, timeline, compare, compose, density, coverage
- **Overlays** — feature branches for knowledge modifications
- **Navigation** — keyboard shortcuts, command palette, favorites, focus mode
- **Review** — review queue, status management, archives
- **Plans** — implementation tracking and sessions
- **Templates** — standardized chunk creation
- **Health** — staleness detection, maintenance workflows
- **Activity** — audit log, vocabulary, collections, settings, learning paths

### [Operations](./operations/)

- **CLI** — chunk, context, plan, codebase, and document commands
- **Import/Export** — JSON, markdown, and structured documents
- **Integrations** — MCP server, VS Code extension, REST API
- **PostgreSQL** — upgrade procedures

### [Architecture](./architecture/)

- **Backend** — repository/service/route pattern, error handling
- **Frontend** — routing, data fetching, component patterns
- **Database** — schema overview, pgvector, pg_trgm
