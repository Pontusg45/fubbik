# Domain model

Reference for CLAUDE.md. Read when touching chunks, spaces, connections, plans, requirements, matrices, features/overlays, staleness, or health scores (schema, tables, behavior).

## Core Concepts

### Chunks

The central entity — discrete units of knowledge (conventions, architecture decisions, runbooks, etc.). Each chunk has:

- `title`, `content`, `type` (note, document, reference, schema, checklist)
- `tags` (via normalized join table with tag types)
- `scope` (JSONB key-value metadata)
- `appliesTo` (glob patterns linking chunks to file areas, via `chunk_applies_to` table)
- `fileReferences` (explicit bidirectional links to files/symbols, via `chunk_file_ref` table)
- `rationale`, `alternatives`, `consequences` (optional "why" decision context fields)
- `embedding` (768-dim vector for semantic search)
- `embeddingUpdatedAt` (tracks when embedding was last refreshed)
- AI-generated: `summary`, `aliases`, `notAbout`
- Health score (computed on-demand): freshness + completeness + richness + connectivity (0-100)
- Version history (append-only `chunk_version` table)

### Spaces & Workspaces

Chunks can be organized per-space. A space is identified by a `kind` discriminator (`code | wiki | notes | research`) and — for `code`
kind spaces — a git remote URL (normalized) or local paths stored in the `space_code_metadata` side-table. Chunks can belong to multiple
spaces or none (global).

- `space` table with `remoteUrl` (deprecated, now in `space_code_metadata`), `localPaths`, `name`, `kind`
- `space_code_metadata` side-table holding `remoteUrl`, `localPaths`, `defaultBranch` for `kind = 'code'` spaces
- `chunk_space` join table (many-to-many; formerly `chunk_codebase`)
- `workspace` table groups related spaces (e.g., frontend + backend + infra)
- `workspace_space` join table (formerly `workspace_codebase`)
- `feature_space` join table (formerly `feature_codebase`)
- `fubbik space current` detects the space for the current directory via git remote or local path
- Web UI has a space/workspace switcher in the nav

### Connections

Directed edges between chunks: `sourceId → targetId` with a `relation` type (related_to, part_of, depends_on, extends, references, supports,
contradicts, alternative_to). Connections are global (not space-scoped), enabling cross-project knowledge linking.

### Templates

Built-in + user-created chunk templates (Decision Record, API Reference, Meeting Notes, Checklist, Schema). Built-in templates are seeded
by the `core` seed module (`crates/fubbik-db/src/seed/core-catalog.json`) and are read-only. Users can duplicate and customize.

### Plans

The central unit of work. Each plan holds a description, linked requirements, structured analyze fields, and enriched tasks.

- `plan` table: `title`, `description` (markdown), `status` (`draft | analyzing | ready | in_progress | completed | archived` — labels only,
  ungated), `userId`, `spaceId`, optional `workspaceId` (FK, `ON DELETE SET NULL`; a plan spanning several projects), `completedAt`
- `plan_requirement` — many-to-many link to existing `requirement` entities at the plan level
- `plan_analyze_item` — discriminated table holding five kinds: `chunk`, `file`, `risk`, `assumption`, `question`, each with kind-specific
  metadata (severity for risks, verified flag for assumptions, answer for questions, line range for files)
- `plan_task` — enriched tasks with `title`, `description`, `acceptanceCriteria` (JSONB string array), `status`, optional `spaceId` (FK,
  `ON DELETE SET NULL`: the project the task touches). The service 404s a `workspaceId`/`spaceId` the caller does not own; `null` clears
- Plan list: `spaceId` matches plans in that space or in a workspace containing it; `workspaceId` matches only that workspace's plans.
  Task context (`GET /api/context/for-plan?taskId=`, MCP `get_context_for_task`) lists the task's chunks first and keeps only chunks in
  the task's space, else the plan's space, else the workspace's spaces (chunks in no space are always kept; no scope = no filtering)
- `plan_task_chunk` — many-to-many linking tasks to multiple chunks with a relation (`context | created | modified`)
- `plan_task_dependency` — task dependencies; marking a task `done` auto-unblocks dependents in `blocked` state
- Web UI: `/plans` list, `/plans/new` (simple form), `/plans/:id` (sticky header + four sections: description, requirements, analyze, tasks)
- CLI: `fubbik plan create/list/show/status/add-task/task-done/link-requirement`

### Agent Coordination Boards

Plans are also durable coordination boards for root agents and sub-agents:

- `agent_run` stores reconnectable Plan-scoped identities and parent/child relationships
- `plan_task_claim` stores exclusive expiring leases over existing `plan_task` rows
- `coordination_entry` is an append-only journal for notes, questions, progress, decisions, handoffs, and artifacts
- Rust module: `crates/fubbik-api/src/coordination/` with persistence in `crates/fubbik-db/src/repo/coordination.rs`
- MCP tools: `join_board`, `read_board`, `claim_task`, `claim_next_task`, `update_board_task`, `write_board_entry`, `ack_board` (optional `outcome` on finish), `list_active_runs`, `get_board_stats`
- `claim_task` refuses done/skipped tasks and tasks with unfinished dependencies (409); `claim_next_task` (`POST /api/plans/{id}/board/claim-next`) claims the lowest-order ready task with `FOR UPDATE SKIP LOCKED`; an optional `spaceId` only considers tasks for that space or with no space (`BoardTask` carries `spaceId`)
- Board mutations `pg_notify('board_events', plan_id)`; `read_board` with `waitSeconds` (max 50) long-polls on a per-process shared `PgListener` (`repo/board_events.rs`). The board still does not wake agent processes: agents block in `read_board` or re-read
- A background reaper (`coordination/reaper.rs`, only when `coordination` is on) marks `active` runs with no heartbeat for 30 min and no live claim as `abandoned` and writes a `system` entry; claim/renew/entries/transitions/ack/`join_run` refresh `last_heartbeat_at`, and `join_run` on the same `externalKey` revives an abandoned run
- `GET /api/board/active?spaceId=` lists active runs across plans with live claims and unanswered `question` counts
- Protocol for agents: `agents/skills/fubbik-board/SKILL.md`

### Requirements

BDD-style requirements with Given/When/Then steps.

- `requirement` table with `title`, `description`, `steps` (JSONB array of `{keyword, text}`), `status` (passing/failing/untested),
  `priority` (must/should/could/wont)
- `requirement_chunk` join table linking requirements to chunks
- Plans link to requirements through `plan_requirement` for traceability; requirement status is set explicitly (API, CLI `fubbik req
  status`, MCP `update_requirement_status`)

### Behavioral Matrices

Grid-based specs of expected behavior. A `behavior_matrix` (`layer = invariant | contract`) holds `behavior_dimension` columns and
`behavior_rule` rows; their intersection is a `behavior_cell`. Cells carry evidence and code links; cell status is computed on-the-fly.

- `behavior_rule` documents a behavior with `title`, `description`, `category`, plus decision-context fields `rationale`, `alternatives`,
  `consequences`, and an explicit `counterexample` (what violating it looks like).
- `behavior_rule_version` — append-only history; the service snapshots the pre-edit rule on every update (auditable evolution).
- `behavior_cell_requirement` — links a cell to BDD requirements (proof of behavior).
- `behavior_cell_code` — links a cell to concrete code (`kind = file | symbol | test`, `ref`). Powers reverse lookup
  (`GET /api/matrices/behaviors-for-file?path=`) and surfaces "Behaviors governing this file" in the file-context output.
- `behavior_test_result` — recorded `pass`/`fail` outcomes that drive verification status from real runs.
- Cell status (computed in the matrix view): `violated` (a failing requirement or failing test), `verified` (passing test evidence),
  `specified` (has requirements), `unspecified` (gap). The view also returns per-cell `codeCount`/`passingTestCount`/`failingTestCount`.
- Behavior rules are projected into the AGE graph as `behavior_rule` vertices with `governs` edges to `code_file`/`code_symbol`
  (`spawn_behavior_sync` in `crates/fubbik-api/src/graph/sync.rs`, started by `fubbik serve` when `matrices` is enabled); toggled via the
  "Behavior" button in the graph view.
- Surfaces: web `/matrices` + `/matrices/:id` (editable grid, cell panel, rule history dialog), CLI `fubbik matrix …`, and MCP matrix tools.

### Chunk Health Scores

Per-chunk health scores (0-100) computed on-demand from:

- **Freshness** (0-25): days since last update
- **Completeness** (0-25): has rationale/alternatives/consequences
- **Richness** (0-25): content length + AI enrichment
- **Connectivity** (0-25): number of connections Exposed via chunk detail API response and shown as a badge on the detail page.

### Features (Knowledge Overlays)

Named entities that track field-level modifications to chunks. Each feature stores deltas — sparse JSONB objects containing only the changed
fields. Features have a priority (higher wins on same-field conflicts) and can be toggled on/off globally via the nav switcher.

- `feature` table: `name`, `description`, `priority` (unique per user), `status` (inactive/active/merged/archived), `color`, `userId`
- `feature_space` join table (optional space association; formerly `feature_codebase`)
- `chunk_feature_delta` table: one delta per chunk per feature, contains JSONB with changed content fields only (title, content, type,
  rationale, alternatives, consequences, summary)
- `user_active_feature` table: persists which features are active per user
- Resolution: active deltas are folded field-by-field in ascending priority, so the highest priority wins — applied at the service layer
  (e.g. `resolve_feature_overlays` in `crates/fubbik-api/src/context/service.rs`)
- Merge: permanently applies all deltas to base chunks (with version snapshots), sets feature status to `merged`
- Feature switcher in nav bar alongside space switcher
- **Branch overlays** (opt-in, `overlays` switch): `feature.branch` + `feature.bound_space_id` (migration 0012; both set or both null;
  `bound_space_id` is separate from the many-to-many `feature_space`; space delete nulls it) bind a feature to one `(space, git branch)`.
  Partial unique index: one open (inactive/active) overlay per user, space, branch (409 on a second); merged/archived frees the slot.
  Create with `POST /api/features {branch, boundSpaceId}` (MCP: `bind_branch_overlay`); `GET /api/features?branch=` filters; nothing is
  bound automatically. Requests carry the branch in `X-Fubbik-Branch` (MCP detects it from cwd, `--branch`/`FUBBIK_BRANCH` overrides,
  `whoami` reports it; extractor `RequestBranch`, never rejects).
  - Applies to a chunk when the overlay is open and the chunk belongs to `bound_space_id` (an explicit `spaceId` param only affects which
    chunks a query returns, not matching). If several match, highest feature priority.
  - Reads: `GET /api/chunks/{id}` and the context pipeline (`/api/context/*`, `for-file`; `enrich_chunks_on_branch`) apply the branch
    overlay's deltas after the globally active features, so it wins. List/search/export do not apply overlays today and still don't.
  - Writes: `PATCH /api/chunks/{id}` on a bound branch merges title/content/type/rationale/alternatives/consequences/summary into the
    feature's delta; base chunk, version history and re-enrichment are untouched. Other fields (tags, spaceIds, aliases, ...) are 400.
    Response is the overlaid chunk plus `writtenToFeature {id,name,branch}`. The delta read-merge-upsert runs in one transaction under the
    base chunk's row lock, so concurrent branch PATCHes serialize. `chunk_feature_delta.version` (migration 0012, 1 on insert, +1 per
    overlay write) counts overlay writes; on a branch the chunk's **branch version** is `base version + overlay delta version` (delta
    version 0 while no delta exists). `GET /api/chunks/{id}` with the branch header reports it as `version`, and `expectedVersion` on a
    branch PATCH is checked against it (moves on base edits and overlay writes). Agent attribution (`X-Fubbik-Agent`) is not stored for
    overlay writes (the delta has no column for it). Merging a feature re-enriches merged chunks whose title/content changed.
    `POST /api/chunks` stays a base write. Without a matching overlay (or with `overlays` off) behaviour is unchanged.
  - Landing the branch: merge the feature (`POST /api/features/{id}/merge`) to apply the deltas to the base chunks.
- `/features` management page with create, merge, archive, delete actions

### Staleness Detection

Proactive detection of chunks that may need attention:

- `chunk_staleness` table tracks flags with `reason` (file_changed, age, diverged_duplicate), `detail`, and dismiss/suppress state
- `staleness_scan` table tracks per-space last scanned git commit SHA for incremental scans
- Age-based detection: flags chunks not updated in 90+ days (configurable threshold)
- Flags are dismissable (soft-delete with timestamp) or permanently suppressible (for duplicate pairs)
- Surfaced across the UI: dashboard "Attention Needed" widget, nav badge on Dashboard link, amber banners on chunk detail pages

### Scope Schema Registry

Optional registry for chunk scope keys. The `scope_key` table defines expected keys with types (string, number, boolean, enum) and allowed
values. Used for UI autocomplete and optional validation. Scope remains free-form JSONB — the registry is opt-in.

