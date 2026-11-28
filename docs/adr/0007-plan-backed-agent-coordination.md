# ADR 0007: Agents coordinate through a Plan-backed board

- Status: Accepted
- Date: 2026-09-04

## Context

A root agent and its sub-agents need to share work: reconnect after restarts, claim tasks without races, leave notes for each other, and
catch up on what changed while they were away.

## Decision

Coordination extends the existing Plan model instead of adding a separate task system. A board is the coordination view of one Plan and
adds three persisted concepts: agent runs (reconnectable identities keyed by `(plan_id, external_key)`), leased claims (at most one
unexpired claim per task, acquired atomically), and an append-only, sequenced journal of entries with forward-only read cursors. The
server owns all invariants; the MCP tools are thin HTTP adapters. Delivery is pull-based: agents read the board, optionally long-polling
(`waitSeconds`) on `pg_notify`. The server never starts or wakes agent processes; the desktop app does that.

## Consequences

- Plans, tasks and their human UI work unchanged; human Plan endpoints remain an administrative override of claims.
- Writes are retry-safe through client mutation ids.
- A run id identifies authorship but is not a security capability between agents of the same user.
- Plan: `docs/archive/superpowers/plans/2026-09-04-agent-coordination-board.md`.
