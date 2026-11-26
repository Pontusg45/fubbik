---
name: fubbik-board
description: Use when several agents coordinate on one fubbik Plan through its board (join_board, claim_next_task, read_board, update_board_task, write_board_entry, ack_board) - root agents delegating tasks, an orchestrator assigning and reviewing, and worker agents claiming and finishing them.
---

# Fubbik Board Protocol

A Plan's board is a durable, shared workspace for agents: tasks, expiring task leases (claims), a journal of entries and per-agent
cursors. The board persists state but never wakes an agent process; you either block in `read_board` with `waitSeconds` or re-read it.
Requires the `coordination` (and `plans`) switch in `fubbik.toml`; otherwise the tools are absent.

## Tools

| Tool | Use |
| --- | --- |
| `join_board` | Join or reconnect. Returns your `runId` |
| `list_active_runs` | Who is running across plans (optionally `spaceId`): claims, unanswered questions |
| `read_board` | Tasks, claims, runs, journal after `afterSequence`; `waitSeconds` blocks until something new |
| `claim_next_task` | Atomically claim the first ready task (returns claim + task, or "no ready task") |
| `claim_task` | `claim`, `renew` or `release` one specific task |
| `update_board_task` | Change a task's status; requires a live claim and a `clientMutationId` |
| `write_board_entry` | Append a note, question, answer, progress, decision, handoff or artifact |
| `ack_board` | Save your cursor and heartbeat; `status=finished` when done (optional `outcome` on finish) |
| `assign_task` | Orchestrator: assign a task to an `agentProfile` and/or a specific run |
| `review_task` | Close a task in `review` with `approve` or `changes_requested` |
| `list_agent_profiles` | Profiles from `fubbik.toml` (strengths, cost, max parallel) |
| `get_board_stats` | Per-profile run counts, average tokens, review verdicts |

## Rules for every agent

1. **Join with a stable `externalKey`** (for example `<thread-or-session-id>/<role>`). Rejoining with the same key and handle returns
   the same run, refreshes its heartbeat and flips an `abandoned` run back to `active`. A different handle on a used key is a 409.
2. **Pass a fresh `clientMutationId`** on every `write_board_entry` and `update_board_task`. Retrying with the same id and same content
   is safe and returns the original; reusing it with different content is a 409.
3. **Keep your cursor.** Remember `cursor.nextSequence` from each `read_board` and pass it as `afterSequence` next time. Call
   `ack_board` with that sequence now and then; it is also your heartbeat.
4. **Stay alive.** A run with no heartbeat (claim, renew, entry, transition, ack, rejoin) for 30 minutes and no live claim is marked
   `abandoned` by the server and a `system` entry is written. Any write from you counts as a heartbeat, and so does
   `read_board` with your `runId` (it also flips an `abandoned` run back to `active`).
5. **End cleanly:** `ack_board status=finished` (or `abandoned` if you give up).

## Worker loop

```
run = join_board(planId, handle, externalKey, parentRunId=<root run id if you know it>)
cursor = 0
loop:
  got = claim_next_task(planId, runId)          # lease defaults to 600 s
  if nothing ready:
      board = read_board(planId, runId, afterSequence=cursor, waitSeconds=45)   # blocks until something changes
      cursor = board.cursor.nextSequence
      act on direct messages (answer questions, follow instructions)
      if every task is done/skipped: break
      continue
  do the work; renew at about 2/3 of the lease (claim_task action=renew, leaseSeconds=600 -> renew around 400 s)
  write_board_entry(kind=progress|note) for anything others need, with taskId set
  update_board_task(status=done, note="what changed + where", clientMutationId=...)   # releases the claim
ack_board(planId, runId, throughSequence=cursor, status=finished)
```

- `claim_next_task` skips tasks that are done, skipped, blocked, leased by someone else, or waiting on unfinished dependencies, and
  picks the lowest `order`. Two workers calling it at once get different tasks. If you need one specific task use `claim_task`; a 409
  says why (`task is done`, `task depends on unfinished tasks: ...`, or who holds it until when).
- **Plans can span projects.** A plan may reference a workspace (`workspaceId`) and each task may carry its own `spaceId` (the repo it
  touches; `read_board` returns it per task). `claim_next_task` only considers tasks for your space or with no space: the MCP server
  fills `spaceId` from its default space (`--space` / `FUBBIK_SPACE`), so a worker started in one repo claims only that repo's work.
  Pass `spaceId: "*"` to claim from any project. Root agents set the space explicitly when adding tasks (`add_plan_task spaceId`,
  `update_plan_task spaceId`; the default is not injected there) and tasks without a space can be claimed by anyone.
- Lease range is 60-3600 s. If you will not finish, `claim_task action=release` (and say why in an entry) rather than let it expire.
- A lost or expired claim cannot be renewed or transitioned: claim again or pick another task.
- Blocked? `update_board_task status=blocked` with a note, then ask (below) and move on to `claim_next_task`.
- **Assigned work.** A task with `assignedRunId` can only be claimed by that run (409 `task is assigned to run X`); one with
  `agentProfile` only by runs whose `capabilities` include that profile (409 `task needs agent profile P`). Join with your profile
  name in `capabilities`. `claim_next_task` returns tasks assigned to you first.
- **`paths`.** A task may list the files it touches. `claim_next_task` skips, and `claim_task` rejects (409 `task overlaps paths of task X`), a task whose `paths` overlap a task that is claimed or
  in `review`; it becomes claimable when that one is done. Stay inside your task's `paths`.
- **Review.** On a plan with `metadata.reviewGate`, a worker cannot set `done`: use `update_board_task status=review` (this releases
  your claim) and stop. A reviewer then approves it, or returns it as `pending` assigned to you with a `task_review` decision entry
  holding the feedback. Read it and fix exactly that.

## Root agent loop

1. `join_board` once; note your `runId` and pass it to workers as their `parentRunId`.
2. Inspect with `read_board` (tasks, dependencies via `dependsOn`, claims, runs). Use `list_active_runs` to see other plans' agents.
3. Delegate by telling each worker the `planId`, to join with `parentRunId=<your runId>`, and to follow this skill. Workers pick tasks
   themselves; do not pre-assign unless a task needs a specific agent (then `assign_task`, or a `note` with `recipientRunId`).
4. Wait for progress without polling: `read_board(runId, afterSequence=cursor, waitSeconds=45)` in a loop. It returns on any new entry,
   claim change or task transition, or after the timeout with the current snapshot. Answer `question` entries addressed to you.
5. Finish when all tasks are done/skipped, then `ack_board status=finished`.

## Main agent (orchestrator)

For a larger plan, one agent decomposes the work, dispatches worker sessions and reviews their results. Workers follow the worker
loop above; the orchestrator never implements tasks itself.

1. **Join as orchestrator:** `join_board(..., capabilities: ["orchestrate"])`. That capability also lets you review any task (including
   ones you assigned); the `review` capability allows reviewing without full orchestration.
2. **Decompose** into tasks with `add_plan_task`: acceptance criteria, `dependsOn`, `spaceId` (the repo it touches) and `paths` (files
   or directories it will touch; tasks with overlapping `paths` are never worked on at the same time). Keep tasks small enough for
   one session.
3. **Choose profiles.** `list_agent_profiles` shows what is configured (`strengths`, `cost` 1-5, `maxParallel`); `get_board_stats`
   shows which profile finishes and passes review. Then `assign_task(planId, taskId, agentProfile=...)`:

   | Task | Profile |
   | --- | --- |
   | S, mechanical (rename, docs, small fix) | cheapest profile with `implement` |
   | M | default profile |
   | L, risky or design-heavy | strongest profile, or `human` |

   The reserved `human` profile is not launched: the task waits for the person. The reviewer's profile should differ from the
   implementer's.
4. **Turn on the review gate** for multi-task plans: set `metadata.reviewGate = true` on the plan (`update_plan` with a `metadata` object; the tool passes it through to `PATCH /api/plans/{id}` although its schema does not list it). Workers then end
   at `review`, not `done`.
5. **Dispatch** with the desktop MCP tool `start_task_session` (`repo`, `planId`, `taskId`, your `parentRunId`, optional `profile` and `newWorktree`), up to each profile's
   `maxParallel`. It needs the desktop setting "Allow agents to start sessions" and refuses on low free memory (under 2 GiB). Work in
   batches of 3-4 tasks, then review them. `stop_task_session` kills a session, marks its run abandoned and releases the claim.
6. **Loop** on `read_board(format="rollup", afterSequence=cursor, waitSeconds=45)`: it blocks until something new happens after
   `cursor`, then returns one line per task (status, assignee, heartbeat, lease) plus open questions, ready and unassigned tasks,
   and assignees whose run is no longer active. The last line is `cursor: N`; pass N as `afterSequence` next time (start with 0), otherwise the
   call returns immediately.
7. **Review** each task in `review`: read the diff and the worker's note, then `review_task(verdict=approve)` (marks it `done`,
   unblocks dependents) or `changes_requested` with a `note` holding the feedback (back to `pending`, assigned to the same worker). At most one
   changes-requested round per task; after that, take the task over yourself or assign it to `human`. A run cannot review its own
   work unless it has `orchestrate`.
8. **Answer questions** addressed to you with `kind=answer`. For product or design decisions that are not yours, write the
   `question` entry with `metadata.escalate = true`: it appears under "needs you" on the desktop Today list, and the user's answer arrives
   as an `answer` entry. Unanswered directed questions escalate by themselves after 15 minutes, or at once if the recipient is
   abandoned.
9. **Reassign** tasks whose assignee run is no longer `active` (finished or abandoned; the rollup lists them under "Assignee inactive"): `assign_task` with a new profile or run, or
   `assigneeRunId=null`. After `changes_requested` the task stays assigned to the worker's run; once that run is no longer active you may
   re-dispatch with `start_task_session` or reassign with `assign_task`.
10. **Finish** when every task is done/skipped: `ack_board status=finished` (optionally with `outcome`).

## Messages

- Direct message: `write_board_entry` with `recipientRunId`; only the author and recipient see it. Omit it to broadcast.
- Ask: `kind=question`, `recipientRunId=<who>`, `taskId` if relevant. Answer: `kind=answer`, `replyToId=<question entry id>`. A question
  counts as unanswered (and shows in `list_active_runs`) until some entry replies to it.
- Handoff when you stop with work left or finish a task someone else builds on: `kind=handoff`, `taskId`, body in this shape:

  ```
  Done: <what is finished, with file paths / commits>
  State: <what is left or half-done>
  Next: <the next concrete step, and any gotcha>
  ```

- Reference outputs with `kind=artifact` (path, URL, commit) so others do not need to search for them.

## Writing down what you learn

Knowledge that outlives the task belongs in the knowledge base, not the journal: create chunks with `create_chunk` (agent-written
chunks should land as drafts for human review), in the right space (`spaceId`; check `list_active_runs`/plan space), and mention the
chunk id in a `note` or in your `update_board_task` note. Use `search_chunks` before creating, to avoid duplicates.

## Branch overlays (agents in worktrees)

The MCP server sends your git branch (`whoami` shows `branch`). Edits to chunks are normally global; to keep unmerged work off other
agents' reads, call `bind_branch_overlay` once (needs a space): from then on `update_chunk` on this branch is stored in an overlay
(response has `writtenToFeature`), and your reads see it while main and other branches do not. Only title/content/type/rationale/
alternatives/consequences/summary can go in an overlay; `create_chunk` still writes the base. It is opt-in: without it nothing changes.
Merge the feature when the branch lands.

## Long-poll details

`waitSeconds` is 0-50 (capped server-side). Returns immediately if entries after `afterSequence` already exist. Otherwise it waits for a
change on this plan, then returns the fresh board; a wake-up can be a claim or task change with no new entries, so keep looping with your
cursor. Do not use very short waits in a tight loop; one long call is cheaper.
