# Orchestrator Agent Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let one main AI (the orchestrator) own a plan's tasks: pick which AI profile does each task, assign it, launch that worker from the desktop app, review the result, and only involve the human for escalations.

**Architecture:** Extend the existing plan/board model (no new tables, no new pages). Agent profiles are read from `fubbik.toml` `[agents.*]` and served read-only. `plan_task` gains assignment and path fields; the board's claim rules honour them. The desktop app gains MCP tools that start/stop worker sessions using `agent_task::start`. A per-plan review gate adds a `review` task status that only the orchestrator or a reviewer run can close.

**Tech Stack:** Rust (axum + utoipa, sqlx/Postgres, `fubbik-config` toml), fubbik MCP server (`crates/fubbik-mcp`, HTTP client of the API), GPUI desktop app (`apps/desktop`, own cargo workspace), React web app (`apps/web`, only a status badge).

**Spec:** `~/.claude/suggestions/fubbik/2026-11-22-orchestrator-agent.md` (items 1–10), with the decisions recorded 2026-11-22: profiles live in `fubbik.toml`; data model as in Global Constraints.

## Global Constraints

- Repo rules in `CLAUDE.md` apply: repo → service → route layering; `fubbik-mcp`/`fubbik-cli` never depend on `fubbik-db`/`fubbik-api`; errors are `AppError`; never hand-edit `openapi.json` or `packages/client/src/api-types.ts` (regenerate: `cargo run -q -p fubbik -- openapi > /tmp/openapi.json && mv /tmp/openapi.json openapi.json`, then `pnpm gen:api`); web uses base-ui `render`, not `asChild`.
- Every new route, MCP tool and desktop tool is gated on the `coordination` feature switch (`docs/agents/feature-switches.md`; MCP mapping in `crates/fubbik-mcp/src/features.rs`).
- One migration for the whole plan: `crates/fubbik-db/migrations/0013_task_assignment.sql` (renumber at merge time if main has moved). Columns on `plan_task`: `agent_profile text NULL`, `assigned_run_id text NULL REFERENCES agent_run(id) ON DELETE SET NULL`, `paths text[] NOT NULL DEFAULT '{}'`. Index on `assigned_run_id` where not null.
- Task statuses become `pending | in_progress | review | done | skipped | blocked` — update **both** `TASK_STATUSES` (`crates/fubbik-db/src/repo/coordination.rs:18`) and `VALID_TASK_STATUSES` (`crates/fubbik-api/src/plans/service.rs:566`).
- Review gate flag: `plan.metadata.reviewGate: bool` (absent = false). No schema change.
- Run capabilities vocabulary (stored in existing `agent_run.capabilities`): profile names, plus the reserved words `orchestrate` and `review`.
- Profile name `human` is reserved: it can be assigned but never launched.
- Prefer runtime `sqlx::query`/`query_as` (as the neighbouring new code does). If a compile-time macro changes: `cargo sqlx prepare --workspace -- --all-targets` (never without `--all-targets`), then `SQLX_OFFLINE=true cargo check --workspace --tests`.
- Format only touched files; `cargo fmt --all --check` must pass. Desktop: `cd apps/desktop && cargo clippy --all-targets -- -D warnings` must pass before its commits.
- Test DB: `just rust-test-db-start`; single tests run as `DATABASE_URL="$(./scripts/test/rust-test-db.sh url)" cargo test -p <crate> --test <file> <name>` (written `$DBT` below). Never push.

## Review Focus

1. **A profile is removed from `fubbik.toml` while tasks still reference it.** Expected: `assign_task` rejects unknown profiles, but existing tasks stay claimable by runs that carry that capability. Test: Task 3 `claim_next_honours_profile_not_in_config`.
2. **The assigned run is abandoned (crashed worker).** Expected: the task doesn't stay stuck; `claim_next_task` treats a task assigned to an `abandoned` run as unassigned (profile still applies). Test: Task 3 `task_assigned_to_abandoned_run_is_claimable_again`.
3. **Launch fails after the run joined and claimed (bad command, tmux missing).** Expected: `start_task_session` releases the claim, acks the run `abandoned` and returns the error. Test: Task 5 `failed_launch_releases_claim_and_abandons_run`.
4. **Review gate toggled mid-flight.** Expected: with the gate on, a worker's `done` returns 400 with "this plan has a review gate: move the task to review"; with the gate off, tasks already in `review` can still be approved through the review endpoint and workers may go straight to `done`. Tests: Task 6 `worker_done_rejected_when_gate_on`, `review_endpoint_works_with_gate_off`.
5. **Tasks with no paths, or paths written as `./src/x` vs `src/x`.** Expected: empty path lists never overlap anything; a leading `./` is ignored. Tests: Task 8 `empty_paths_never_overlap`, `dot_slash_prefix_is_ignored`.

---

## Batch A — profiles and assignment (slice part 1)

### Task 1: Agent profiles in `fubbik.toml`, API and MCP (item 3)

**Files:**
- Modify: `crates/fubbik-config/src/lib.rs` (`Config`, `RawConfig`, `from_toml_str`, tests module)
- Create: `crates/fubbik-api/src/agent_profiles.rs` (route)
- Modify: `crates/fubbik-api/src/lib.rs` (`AppState`, router mount under the coordination switch), `crates/fubbik-api/src/openapi.rs`, `crates/fubbik/src/main.rs:153` (pass profiles into `AppState`)
- Modify: every `fubbik_api::AppState { … }` literal in `crates/fubbik-api/tests/*.rs` and `crates/fubbik/` (≈100; mechanical: add `agent_profiles: Default::default(),` after the `features:` line)
- Modify: `crates/fubbik-mcp/src/lib.rs` (tool `list_agent_profiles`, tool-count assertion), `crates/fubbik-mcp/src/features.rs`
- Test: `crates/fubbik-config/src/lib.rs` tests, `crates/fubbik-api/tests/agent_profiles.rs` (new)

**Interfaces:**
- Produces (`fubbik_config`):
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
  pub struct AgentProfile { pub name: String, pub command: String, pub description: Option<String>,
                            pub strengths: Vec<String>, pub cost: u8, pub max_parallel: u32 }
  #[derive(Debug, Clone, Default, PartialEq, Eq)]
  pub struct AgentProfiles(pub BTreeMap<String, AgentProfile>);
  impl AgentProfiles { pub fn get(&self, name: &str) -> Option<&AgentProfile>; pub fn names(&self) -> Vec<&str>; pub fn with_builtin_default(self) -> Self; }
  // Config gains: pub agents: AgentProfiles
  // ConfigError gains: InvalidAgent { name: String, reason: &'static str }
  ```
- Produces (API): `GET /api/agent-profiles` → `AgentProfilesResponse { profiles: Vec<AgentProfile> }` (authenticated via `CurrentUser`); `AppState.agent_profiles: fubbik_config::AgentProfiles`.
- Produces (MCP): tool `list_agent_profiles` (no args) → JSON list.

- [ ] **Step 1: Write the failing config tests** in the `fubbik-config` tests module:
  - `agents_section_parses`: `[agents.sonnet]\ncommand = "claude --model sonnet --session-id {session_id} \"$(cat '{prompt_file}')\""\nstrengths = ["implement","review"]\ncost = 1\nmax_parallel = 3` → `config.agents.get("sonnet").unwrap().max_parallel == 3`, `cost == 1`, `strengths == ["implement","review"]`.
  - `agent_defaults`: `[agents.x]\ncommand = "x {prompt_file}"` → `cost == 1`, `max_parallel == 1`, `strengths.is_empty()`.
  - `agent_command_must_use_prompt_file`: `command = "claude"` → `Err(ConfigError::InvalidAgent { reason: "command must contain {prompt_file}", .. })`.
  - `agent_name_charset`: `[agents."Bad Name"]` → `InvalidAgent { reason: "name must match [a-z0-9_-]+", .. }`.
  - `human_profile_needs_no_command`: `[agents.human]\ndescription = "the user"` parses (command may be empty only for `human`).
  - `builtin_default_when_no_agents`: `Config::from_toml_str("")` then `.agents.with_builtin_default()` has exactly one profile `claude` whose command is `claude --session-id {session_id} "$(cat '{prompt_file}')"`, `cost == 2`, `max_parallel == 3`, `strengths == ["implement"]`.
- [ ] **Step 2:** `cargo test -p fubbik-config` → the six tests FAIL (unknown section `agents` / missing type).
- [ ] **Step 3: Implement** `AgentProfile`/`AgentProfiles`, add `agents: BTreeMap<String, RawAgent>` to `RawConfig` (with `#[serde(default)]`), validate in `from_toml_str`; `cost` must be 1..=5 (`InvalidAgent { reason: "cost must be 1-5" }`), `max_parallel >= 1`. `with_builtin_default` adds `claude` only when the map is empty. `main.rs` stores `config.agents.with_builtin_default()` in `AppState`.
- [ ] **Step 4:** `cargo test -p fubbik-config` → PASS.
- [ ] **Step 5: API test** `crates/fubbik-api/tests/agent_profiles.rs::lists_configured_profiles`: state with profiles `{sonnet, human}` → `GET /api/agent-profiles` returns 200 and `profiles[*].name == ["human","sonnet"]` (BTreeMap order); `coordination_off_hides_route`: with `[features]\ncoordination = false` → 404. Implement the route; run `$DBT -p fubbik-api --test agent_profiles` → PASS.
- [ ] **Step 6: MCP tool** `list_agent_profiles` → GET `/api/agent-profiles`; unit test `list_agent_profiles_calls_the_api` in the existing MCP test style (records the request path); bump the tool-count assertion by 1; gate in `features.rs` under `coordination`. `cargo test -p fubbik-mcp` → PASS.
- [ ] **Step 7:** Regenerate OpenAPI + client; commit `feat(coordination): agent profiles from fubbik.toml`.

### Task 2: Task assignment fields (migration + repo + DTOs) (items 4, 8 data)

**Files:**
- Create: `crates/fubbik-db/migrations/0013_task_assignment.sql`
- Modify: `crates/fubbik-db/src/repo/plan/task.rs` (`PlanTask`, `create_task`, `update_task`, column lists), `crates/fubbik-db/src/repo/coordination.rs` (`BoardTask` + board query)
- Modify: `crates/fubbik-api/src/plans/dto.rs`, `crates/fubbik-api/src/plans/service.rs`, `crates/fubbik-api/src/coordination/dto.rs` (`BoardTask`)
- Modify: `crates/fubbik-mcp/src/tools/plan.rs` (`add_plan_task`/`update_plan_task` schemas gain `agentProfile`, `paths`)
- Test: `crates/fubbik-db/tests/plan.rs`, `crates/fubbik-api/tests/plans.rs` (or the existing plan-task API test file)

**Interfaces:**
- Produces: `PlanTask { …, agent_profile: Option<String>, assigned_run_id: Option<String>, paths: Vec<String> }`; `BoardTask` (db + API) gains the same three fields; create/update task bodies accept `agentProfile: Option<String>` and `paths: Option<Vec<String>>` (`assignedRunId` is **not** settable here — only via Task 3's endpoint).
- Paths are stored normalized: trimmed, leading `./` removed, empty strings dropped (`fn normalize_paths(Vec<String>) -> Vec<String>` in `plan/task.rs`).

- [ ] **Step 1: Failing repo test** `task_assignment_fields_round_trip`: create a task with `agent_profile = Some("sonnet")`, `paths = ["./crates/a/**", " ", "web/src"]` → read back `agent_profile == Some("sonnet")`, `paths == ["crates/a/**", "web/src"]`, `assigned_run_id == None`. Also `deleting_run_clears_assignment`: set `assigned_run_id` via SQL to a run, delete the run → `None`.
- [ ] **Step 2:** `$DBT -p fubbik-db --test plan task_assignment` → FAIL.
- [ ] **Step 3:** Write the migration (Global Constraints), extend the repo structs/queries and `normalize_paths`.
- [ ] **Step 4:** Repo tests PASS. **Step 5:** API test `create_task_with_profile_and_paths` (POST task with both → GET plan returns them; `agentProfile` not in configured profiles → 400 "unknown agent profile: x"; `human` allowed). Implement validation in the plans service using `AppState.agent_profiles`. PASS.
- [ ] **Step 6:** MCP schemas updated; `cargo test -p fubbik-mcp` PASS. Regenerate OpenAPI + client; `pnpm run check-types` PASS. Commit `feat(plans): task agent profile, assignee and paths`.

### Task 3: `assign_task` and claim rules (item 4)

**Files:**
- Modify: `crates/fubbik-db/src/repo/coordination.rs` (new `assign_task`; `claim_task` ~573; `claim_next_task` ~967)
- Modify: `crates/fubbik-api/src/coordination/{dto,service,routes}.rs`, `crates/fubbik-api/src/openapi.rs`
- Modify: `crates/fubbik-mcp/src/tools/coordination.rs` (tool `assign_task`), tool-count assertion
- Test: `crates/fubbik-db/tests/coordination.rs`, `crates/fubbik-api/tests/coordination.rs`

**Interfaces:**
- Consumes: Task 2 fields; `AppState.agent_profiles`.
- Produces (repo):
  ```rust
  pub struct Assignment { pub agent_profile: Option<Option<String>>, pub assignee_run_id: Option<Option<String>> } // None = unchanged, Some(None) = clear
  pub async fn assign_task(pool: &PgPool, user_id: &str, plan_id: &str, task_id: &str, assigner_run_id: &str,
                           assignment: Assignment, client_mutation_id: &str) -> AppResult<(PlanTask, CoordinationEntry)>
  ```
  Writes a `decision` entry (body e.g. `assigned to sonnet / run <id>`, metadata `{ "assignment": { "agentProfile", "assigneeRunId" } }`) and `board_events::notify_in_tx`.
- Produces (API): `POST /api/plans/{planId}/board/tasks/{taskId}/assign`, body `AssignTaskBody { runId, agentProfile?: string|null, assigneeRunId?: string|null, clientMutationId }` → `TransitionTaskResponse`-shaped `{ task, entry }`. Unknown profile → 400; assignee not a run of this plan → 404.
- Claim rules (SQL predicate used by both claim paths):
  - eligible(task, caller) = `assigned_run_id = caller` OR ((`assigned_run_id IS NULL` OR assignee run `status = 'abandoned'`) AND (`agent_profile IS NULL` OR `agent_profile = ANY(caller.capabilities)`)).
  - `claim_task` on an ineligible task → 409 `task is assigned to run <id>` or `task needs agent profile <p>`.
  - `claim_next_task` orders `assigned_run_id = caller` first, then `"order"`.

- [ ] **Step 1: Failing repo tests** (one assertion focus each):
  - `assigned_task_only_claimable_by_assignee` (other run → Conflict containing "assigned to run").
  - `profile_task_needs_matching_capability` (run capabilities `["haiku"]`, task profile `sonnet` → `claim_next_task` returns `None`; run with `["sonnet"]` gets it).
  - `claim_next_prefers_tasks_assigned_to_caller` (task order 2 assigned to caller beats unassigned order 1).
  - `task_assigned_to_abandoned_run_is_claimable_again` (Review Focus 2).
  - `claim_next_honours_profile_not_in_config` (Review Focus 1: repo layer doesn't consult config; task profile `retired` claimable by run with capability `retired`).
  - `assign_writes_decision_entry` (entry kind `decision`, metadata.assignment.agentProfile == "sonnet").
- [ ] **Step 2:** `$DBT -p fubbik-db --test coordination assign` and `… claim` → new tests FAIL.
- [ ] **Step 3:** Implement `assign_task` and the shared eligibility predicate (one `const ELIGIBLE_SQL: &str` used in both queries; caller capabilities come from a join on `agent_run`).
- [ ] **Step 4:** Repo tests PASS, and the existing 17+ coordination tests still PASS.
- [ ] **Step 5:** API test `assign_endpoint_validates_profile_and_assignee` (400 unknown profile, 404 foreign run, 200 happy path with `task.agentProfile == "sonnet"`). MCP `assign_task` + unit test + count bump. PASS.
- [ ] **Step 6:** Regenerate OpenAPI + client. Commit `feat(coordination): assign tasks to profiles and runs`.

**Batch A review checkpoint** (one Sonnet reviewer over Tasks 1–3).

---

## Batch B — dispatch from the orchestrator (slice part 2)

### Task 4: Dispatched-worker prompt and parent run (item 1)

**Files:**
- Modify: `apps/desktop/src/agent_task.rs` (`Assignment`, `build_prompt`, `start`, tests), `apps/desktop/src/fubbik.rs:779` (`join_run`), `apps/desktop/src/ui/actions.rs:125` (caller)

**Interfaces:**
- Produces:
  ```rust
  pub enum Mode { Interactive, Dispatched { parent_run_id: String } }
  pub struct StartOptions { pub new_worktree: bool, pub mode: Mode, pub profile: Option<AgentProfileView> }
  pub struct AgentProfileView { pub name: String, pub command: String } // from GET /api/agent-profiles
  pub fn start(client: &FubbikClient, repo: &Path, plan: &PlanDetail, task: &Task, opts: &StartOptions) -> Result<Started, String>
  // Started gains: pub session_id: String, pub run_id: Option<String>
  // FubbikClient::join_run gains params: parent_run_id: Option<&str>, capabilities: &[String]
  ```
- Command: `profile.command` with `{session_id}` and `{prompt_file}` replaced; `None` → today's `claude --session-id {session_id} "$(cat '{prompt_file}')"`. The run joins with `capabilities = [profile.name]` when a profile is given.

- [ ] **Step 1: Failing tests** in `agent_task.rs` tests:
  - `dispatched_prompt_reports_to_parent`: prompt contains `recipientRunId=parent-1`, contains `handoff`, and does **not** contain `propose a short plan`.
  - `interactive_prompt_unchanged`: still ends with `Start by reading the relevant code, then propose a short plan before changing anything.`
  - `profile_command_substitutes_placeholders`: `command_for(&AgentProfileView{name:"sonnet",command:"claude --model sonnet --session-id {session_id} \"$(cat '{prompt_file}')\""}, "s-1", Path::new("/tmp/p.md")) == "claude --model sonnet --session-id s-1 \"$(cat '/tmp/p.md')\""` (extract `pub fn command_for(profile: &AgentProfileView, session_id: &str, prompt_file: &Path) -> String`).
- [ ] **Step 2:** `cd apps/desktop && cargo test agent_task` → FAIL.
- [ ] **Step 3:** Implement. Dispatched prompt text (exact):
  `Work until every acceptance criterion holds; do not wait for approval. Ask questions with write_board_entry(kind=question, recipientRunId={parent}) and keep working on something else while you wait (read_board with waitSeconds). When finished, write a handoff entry (what changed, where, how you verified it) and move the task to done with update_board_task.` (Task 6 changes the last clause.)
  The UI caller passes `Mode::Interactive`, `profile: None` (unchanged behaviour).
- [ ] **Step 4:** Tests PASS; clippy clean. Commit `feat(desktop): dispatched worker prompt with parent run`.

### Task 5: Desktop `start_task_session` / `stop_task_session` (item 5)

**Files:**
- Modify: `apps/desktop/src/config.rs` (`AppConfig.allow_agent_sessions: bool`, `#[serde(default, skip_serializing_if = "std::ops::Not::not")]`)
- Modify: `apps/desktop/src/mcp.rs` (tool definitions in `tools()` ~89, handlers next to `start_process` ~308, `run_at` reuse), `apps/desktop/src/fubbik.rs` (`plan_detail(plan_id) -> Result<PlanDetail, String>`, `agent_profiles() -> Result<Vec<AgentProfileView>, String>`, `release_task`, `ack_run`)
- Modify: the Settings tab (`apps/desktop/src/ui/` file that renders `env_check`; add a toggle "Allow agents to start sessions")
- Test: `apps/desktop/src/mcp.rs` tests

**Interfaces:**
- Consumes: Task 4 `start`, `StartOptions`, `command_for`; Task 1 `GET /api/agent-profiles`.
- Produces: MCP tools
  - `start_task_session { repo, planId, taskId, parentRunId, profile?, newWorktree? = true }` → `{ sessionId, runId, tmuxSession, attach, cwd }`. tmux session name `agent-{profile}-{sessionId[..8]}`.
  - `stop_task_session { sessionId }` → kills `agent-*-{sessionId[..8]}`, acks the run `abandoned`, releases its claims.
- Refusals (exact messages): setting off → `starting agent sessions is off: turn on Settings → Allow agents to start sessions`; profile `human` → `profile "human" is the user; it cannot be launched`; unknown profile → `unknown agent profile: {p}`; `max_parallel` reached (count tmux sessions with prefix `agent-{profile}-`) → `profile {p} already runs {n} of {max} sessions`; free memory below 2 GiB (from `system.rs` stats) → `only {x} GiB memory free; not starting another agent`.

- [ ] **Step 1: Failing tests** (handlers take an injectable launcher/client so tests don't need tmux or the API — follow how existing `mcp.rs` tests stub published state):
  - `start_refused_when_setting_off`, `start_refused_for_human_profile`, `start_refused_at_max_parallel` (exact messages above).
  - `failed_launch_releases_claim_and_abandons_run` (Review Focus 3: launcher returns `Err("tmux: not found")` → stub client recorded `release_task` and `ack_run(status = "abandoned")`, error returned).
  - `start_returns_session_and_run` (happy path: response has `sessionId`, `runId`, `tmuxSession` starting with `agent-sonnet-`).
- [ ] **Step 2:** `cd apps/desktop && cargo test mcp::` → FAIL.
- [ ] **Step 3:** Implement tools, the config flag, the Settings toggle, client methods.
- [ ] **Step 4:** Tests PASS; clippy clean. Commit `feat(desktop): orchestrator can start and stop task sessions`.
- [ ] **Step 5: Slice check against the running app** (delegate any screenshots to a subagent): build/launch the desktop test copy per memory note `reference_desktop_test_copy`; with the setting on and `[agents.sonnet]` configured, from a Claude Code session with the desktop MCP: `join_board` (capabilities `["orchestrate"]`) → `assign_task(profile=sonnet)` → `start_task_session(parentRunId=…)` → the worker session appears in `list_sessions`, joined as a child run (`read_board` shows `parentRunId`), task `in_progress`. Record the result in the PR description notes.

**Batch B review checkpoint** (Tasks 4–5).

---

## Batch C — control: review, escalation, overlap

### Task 6: Review gate (item 6)

**Files:**
- Modify: `crates/fubbik-db/src/repo/coordination.rs` (`TASK_STATUSES`, `transition_claimed_task` ~786, new `review_task`), `crates/fubbik-api/src/plans/service.rs:566`
- Modify: `crates/fubbik-api/src/coordination/{dto,service,routes}.rs`, `crates/fubbik-mcp/src/tools/coordination.rs` (tool `review_task`)
- Modify: `apps/web/src/features/plans/plan-task-card.tsx` (status badge for `review`), plan create/update to accept `reviewGate` in metadata if the plan DTO doesn't already pass metadata through
- Modify: `apps/desktop/src/agent_task.rs` (dispatched prompt last clause), `apps/desktop/src/ui/tasks.rs:335,464` (merged-branch auto-close sets `review` when the plan's gate is on)
- Test: `crates/fubbik-db/tests/coordination.rs`, `crates/fubbik-api/tests/coordination.rs`

**Interfaces:**
- Produces (repo): `pub async fn review_task(pool, user_id, plan_id, task_id, reviewer_run_id: &str, verdict: Verdict, note: Option<&str>, client_mutation_id: &str) -> AppResult<(PlanTask, CoordinationEntry)>`, `pub enum Verdict { Approve, ChangesRequested }`.
- Rules:
  - Worker transition to `review` releases its claim and sets task `metadata.lastWorkerRunId`.
  - Gate on + worker transition to `done` → 400 `this plan has a review gate: move the task to review`.
  - `review_task` allowed when the reviewer run's capabilities contain `review` or `orchestrate`, or it is the parent of `lastWorkerRunId`; otherwise 403-style `AppError::Forbidden` (use the existing variant; check `fubbik_core::error`).
  - Approve → `done` via `mark_task_done_and_unblock` (dependents unblock only now). ChangesRequested → `pending`, `assigned_run_id = lastWorkerRunId`.
  - Entry: kind `decision`, metadata `{ "verdict": "approved"|"changes_requested", "workerRunId", "profile": <worker run capabilities[0] or null> }` (Task 10 reads this).
- API: `POST /api/plans/{planId}/board/tasks/{taskId}/review` body `{ runId, verdict: "approve"|"changes_requested", note?, clientMutationId }`.
- Dispatched prompt last clause becomes: `… and move the task to review (or done if the plan has no review gate) with update_board_task.`

- [ ] **Step 1: Failing tests:** `worker_review_releases_claim`, `worker_done_rejected_when_gate_on` (exact message), `review_endpoint_works_with_gate_off` (Review Focus 4), `approve_unblocks_dependents`, `changes_requested_reassigns_last_worker`, `review_requires_reviewer_capability`.
- [ ] **Step 2:** Run → FAIL. **Step 3:** Implement. **Step 4:** PASS (plus existing coordination/plan tests).
- [ ] **Step 5:** MCP `review_task` + test + count bump; web badge; `pnpm run check-types` PASS; desktop tests + clippy PASS.
- [ ] **Step 6:** Regenerate OpenAPI + client. Commit `feat(coordination): per-plan review gate`.

### Task 7: Escalations to the human (item 7)

**Files:**
- Modify: `crates/fubbik-db/src/repo/coordination.rs` (new `list_escalations`), `crates/fubbik-api/src/coordination/{dto,service,routes}.rs`
- Modify: `apps/desktop/src/fubbik.rs` (`escalations()`, `answer(plan_id, entry_id, body)`), desktop Today list (`get_today` source and its UI section "needs you"), desktop MCP `get_today` output
- Test: `crates/fubbik-db/tests/coordination.rs`, desktop tests for the Today grouping

**Interfaces:**
- Produces: `GET /api/board/escalations` → `Vec<Escalation { plan_id, plan_title, entry: CoordinationEntry, age_seconds: i64 }>`; an escalation is a `question` entry with no `answer` entry whose `reply_to_id` points at it, and either `metadata.escalate == true` or (`recipient_run_id` set and older than `ESCALATE_AFTER = 15 min`). Questions to a run with status `abandoned` escalate immediately.
- Desktop answers as a per-user human run: `join_run(plan, handle = "human", external_key = "human")`, then `write_entry(kind = "answer", reply_to_id = <question id>)`.

- [ ] **Step 1: Failing repo tests:** `flagged_question_escalates`, `old_directed_question_escalates`, `answered_question_does_not_escalate`, `question_to_abandoned_run_escalates`.
- [ ] **Step 2–4:** FAIL → implement → PASS.
- [ ] **Step 5:** Desktop: Today shows escalations under "needs you" with an answer action; test that `get_today` JSON contains an `escalations` array. Clippy clean.
- [ ] **Step 6:** Regenerate OpenAPI + client. Commit `feat(coordination): escalate unanswered agent questions to the user`.

### Task 8: File-overlap guard (item 8)

**Files:**
- Create: `crates/fubbik-core/src/paths.rs` (pure function + unit tests), export from `crates/fubbik-core/src/lib.rs`
- Modify: `crates/fubbik-db/src/repo/coordination.rs` (`claim_next_task`: skip overlapping candidates)
- Test: `crates/fubbik-core/src/paths.rs` tests, `crates/fubbik-db/tests/coordination.rs`

**Interfaces:**
- Produces: `pub fn overlaps(a: &[String], b: &[String]) -> bool` — two lists overlap when some pair's literal prefixes (text before the first `*`, `?`, `[` or `{`, with a leading `./` removed) are equal or one is a path-prefix of the other at a `/` boundary (`src/a` vs `src/ab` do **not** overlap; `src/a` vs `src/a/b.rs` do; `src/**` vs `src/x` do). Empty lists never overlap.
- `claim_next_task`: after the eligibility filter, load `paths` of tasks with a live claim or in `review`; take the first candidate (in order) where `!overlaps(candidate, any active)`. Keep the existing retry loop. `claim_task` (explicit) does **not** apply the guard.

- [ ] **Step 1: Failing unit tests:** `empty_paths_never_overlap`, `dot_slash_prefix_is_ignored`, `sibling_prefix_is_not_overlap` (`src/a` vs `src/ab`), `glob_covers_file` (`src/**` vs `src/x.rs`), `same_file_overlaps`.
- [ ] **Step 2:** `cargo test -p fubbik-core paths` → FAIL. **Step 3:** Implement. **Step 4:** PASS.
- [ ] **Step 5: Failing repo test** `claim_next_skips_task_overlapping_live_claim` (task A `["crates/x/**"]` claimed by run 1; run 2's `claim_next_task` skips task B `["crates/x/src/lib.rs"]` and gets task C `["web/**"]`). Implement; PASS.
- [ ] **Step 6:** Commit `feat(coordination): claim-next avoids tasks touching the same files`.

**Batch C review checkpoint** (Tasks 6–8).

---

## Batch D — visibility, learning, playbook

### Task 9: Plan rollup for the orchestrator (item 9)

**Files:**
- Modify: `crates/fubbik-db/src/repo/coordination.rs` (`BoardTask` gains `metadata: Json<Value>`), `crates/fubbik-api/src/coordination/dto.rs`
- Modify: `crates/fubbik-mcp/src/tools/coordination.rs` (`read_board` arg `format: "full"|"rollup"`, new `fn format_rollup(board: &Value) -> String` next to `format_board` ~222)
- Modify: `apps/desktop/src/ui/tasks.rs:335,464` (when `task_merged` turns true, set `metadata.fubbikDesktop.merged = true` via `set_task_link`)
- Test: MCP unit tests

**Interfaces:**
- Rollup line per task (exact shape): `{status} · {title} · {agentProfile|-} · {assignee handle|-} ({heartbeat age, e.g. 3m}) · lease {mm:ss left|-} · {branch|-}{" ✓merged" if merged} · {n} open questions`
- Footer lines: `Ready & unassigned: …`, `In review: …`, `Assignee abandoned: …` (task titles, comma-separated; omitted when empty).

- [ ] **Step 1: Failing MCP test** `rollup_formats_tasks_and_footer` with a fixture board JSON (one task per state incl. merged link and abandoned assignee) asserting the exact lines.
- [ ] **Step 2–4:** FAIL → implement → PASS. Desktop merged flag + test that `set_task_link` payload includes `merged: true`.
- [ ] **Step 5:** Regenerate OpenAPI + client (BoardTask changed). Commit `feat(coordination): rollup view of a plan for the orchestrator`.

### Task 10: Run outcomes and profile stats (item 10)

**Files:**
- Modify: `crates/fubbik-db/src/repo/coordination.rs` (`ack_run` stores outcome; new `profile_stats`), `crates/fubbik-api/src/coordination/{dto,service,routes}.rs`, MCP tool `get_board_stats`
- Modify: `apps/desktop/src/` poll loop where sessions end (find via `run_for_session`, `apps/desktop/src/fubbik.rs:228`): when a dispatched session ends, ack its run `finished` with `outcome` from the session's token counts (`apps/desktop/src/sessions.rs`)
- Test: `crates/fubbik-db/tests/coordination.rs`

**Interfaces:**
- `AckRunBody` gains `outcome: Option<RunOutcome { profile: Option<String>, tokens_in: Option<i64>, tokens_out: Option<i64>, duration_sec: Option<i64> }>`; stored as `agent_run.metadata.outcome` only when status is `finished` or `abandoned`.
- `GET /api/board/stats?groupBy=profile` → `Vec<ProfileStats { profile: String, runs: i64, finished: i64, abandoned: i64, avg_tokens: Option<f64>, approved: i64, changes_requested: i64 }>`; verdict counts come from Task 6 `decision` entries' `metadata.profile`.

- [ ] **Step 1: Failing repo tests:** `ack_stores_outcome_on_finish`, `outcome_ignored_while_active`, `stats_group_runs_and_verdicts_by_profile`.
- [ ] **Step 2–4:** FAIL → implement → PASS; MCP tool + test + count bump; desktop ack-on-end + test.
- [ ] **Step 5:** Regenerate OpenAPI + client. Commit `feat(coordination): record run outcomes and per-profile stats`.

### Task 11: Orchestrator playbook and docs (item 2)

**Files:**
- Modify: `agents/skills/fubbik-board/SKILL.md` (new "Main agent (orchestrator)" section; worker loop mentions `review`, `paths`, assignment), `docs/agents/domain-model.md` (Plans + Agent Coordination Boards: new fields, statuses, review gate, profiles), `docs/agents/feature-switches.md` (new routes/tools under `coordination`), `docs/agents/api-and-web.md` (new endpoints), `apps/desktop/README.md` (MCP tools + setting), `agents/README.md`
- Test: none (docs); verification is a read-through against the shipped tool names.

- [ ] **Step 1:** Write the orchestrator section: join with `capabilities: ["orchestrate"]`; decompose (acceptance criteria, dependencies, `spaceId`, `paths`); choose profiles with `list_agent_profiles` + `get_board_stats` (routing table: S/mechanical → cheapest profile with `implement`; M → default; L/risky/design → strongest or `human`; reviewer ≠ implementer's profile); turn on `reviewGate` for multi-task plans; dispatch with `start_task_session` up to each profile's `max_parallel` (batches of 3–4, then review; at most one changes-requested round per task); loop on `read_board format=rollup waitSeconds=45`; answer questions, set `metadata.escalate` for product/design decisions; reassign tasks under "Assignee abandoned"; finish with `ack_board status=finished`.
- [ ] **Step 2:** `rg -o '`[a-z_]+`' agents/skills/fubbik-board/SKILL.md` names all exist in `cargo run -q -p fubbik -- mcp-tools` output or the desktop `tools()` list (check by eye; list any mismatch and fix).
- [ ] **Step 3:** Commit `docs(agents): orchestrator playbook and coordination reference`.

**Batch D review checkpoint** (Tasks 9–11), then **final branch review** and full verification: `just ci` and `just rust-test`; desktop `cargo test` + clippy in `apps/desktop`.
