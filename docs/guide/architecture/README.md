---
tags:
    - guide
    - architecture
description: Architecture section index — backend, frontend, and database design patterns
---

# Architecture

Fubbik is one Rust binary (API, CLI, MCP server and background jobs) plus a TanStack Router web app. Rust owns the HTTP routes,
authentication, data access, and PostgreSQL migrations. TypeScript provides the web app, the generated API client and the VS Code
extension. See [ADR 0004](../../adr/0004-single-rust-binary.md).

## Project Structure

```
fubbik/
├── apps/
│   ├── web/         # Frontend (TanStack Router + React, Vite SPA)
│   ├── vscode/      # VS Code extension (HTTP only)
│   ├── desktop/     # GPUI desktop app (own cargo workspace)
│   └── raycast/     # Raycast extension (npm, outside the pnpm workspace)
├── packages/
│   ├── client/      # Client generated from Rust OpenAPI
│   ├── config/      # Shared TypeScript config
│   ├── db/          # Read-only Drizzle reference schema (Studio)
│   └── env/         # Web environment validation
├── crates/
│   ├── fubbik/      # The binary: serve | mcp | CLI commands
│   ├── fubbik-api/  # Axum HTTP routes and domain services
│   ├── fubbik-db/   # SQLx repositories and migrations
│   ├── fubbik-core/ # Shared Rust domain types and errors
│   ├── fubbik-contracts/ # Wire types shared by the API, CLI and MCP
│   ├── fubbik-config/    # fubbik.toml loader (feature switches)
│   ├── fubbik-ai/   # Ollama client
│   ├── fubbik-cli/  # CLI commands (HTTP client of the API)
│   └── fubbik-mcp/  # MCP server (HTTP client of the API)
├── tools/           # Dev tools: kit (`fk`), review-harness
└── docs/            # guide/, adr/, agents/, archive/
```

## In This Section

- [Backend](./backend/) — live Rust repository, service, and route patterns
- [Frontend](./frontend/) — TanStack Router, React, and UI patterns
- [Database](./database/) — PostgreSQL schema and extensions
