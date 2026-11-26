use anyhow::{Context, Result, bail};
use reqwest::Method;
use serde_json::{Value, json};

use crate::api::ApiClient;

const NAMES: [&str; 12] = [
    "join_board",
    "read_board",
    "claim_task",
    "update_board_task",
    "write_board_entry",
    "ack_board",
    "claim_next_task",
    "list_active_runs",
    "list_agent_profiles",
    "assign_task",
    "review_task",
    "get_board_stats",
];

pub(crate) fn handles(name: &str) -> bool {
    NAMES.contains(&name)
}

pub(crate) async fn call(api: &ApiClient, name: &str, arguments: &Value) -> Result<Value> {
    match name {
        "join_board" => {
            let plan_id = required(arguments, "planId")?;
            json_result(
                api.send(
                    Method::POST,
                    &format!("/api/plans/{plan_id}/board/runs"),
                    without(arguments, &["planId"]),
                )
                .await?,
            )
        }
        "read_board" => {
            let plan_id = required(arguments, "planId")?;
            let mut query = Vec::new();
            push_string(&mut query, arguments, "runId", "runId");
            let rollup = arguments.get("format").and_then(Value::as_str) == Some("rollup");
            if rollup {
                return Ok(text_result(read_rollup(api, plan_id, arguments).await?));
            }
            push_number(&mut query, arguments, "afterSequence", "afterSequence");
            push_number(&mut query, arguments, "limit", "limit");
            push_number(&mut query, arguments, "waitSeconds", "waitSeconds");
            let board = api
                .get(&format!("/api/plans/{plan_id}/board"), &query)
                .await?;
            Ok(text_result(format_board(
                &board,
                arguments.get("runId").and_then(Value::as_str),
            )))
        }
        "claim_task" => {
            let plan_id = required(arguments, "planId")?;
            let task_id = required(arguments, "taskId")?;
            json_result(
                api.send(
                    Method::POST,
                    &format!("/api/plans/{plan_id}/board/tasks/{task_id}/claim"),
                    without(arguments, &["planId", "taskId"]),
                )
                .await?,
            )
        }
        "update_board_task" => {
            let plan_id = required(arguments, "planId")?;
            let task_id = required(arguments, "taskId")?;
            json_result(
                api.send(
                    Method::POST,
                    &format!("/api/plans/{plan_id}/board/tasks/{task_id}/transition"),
                    without(arguments, &["planId", "taskId"]),
                )
                .await?,
            )
        }
        "write_board_entry" => {
            let plan_id = required(arguments, "planId")?;
            json_result(
                api.send(
                    Method::POST,
                    &format!("/api/plans/{plan_id}/board/entries"),
                    without(arguments, &["planId"]),
                )
                .await?,
            )
        }
        "ack_board" => {
            let plan_id = required(arguments, "planId")?;
            let run_id = required(arguments, "runId")?;
            json_result(
                api.send(
                    Method::POST,
                    &format!("/api/plans/{plan_id}/board/runs/{run_id}/ack"),
                    without(arguments, &["planId", "runId"]),
                )
                .await?,
            )
        }
        "claim_next_task" => {
            let plan_id = required(arguments, "planId")?;
            let result = api
                .send(
                    Method::POST,
                    &format!("/api/plans/{plan_id}/board/claim-next"),
                    without(arguments, &["planId"]),
                )
                .await?;
            if result.get("claim").is_none_or(Value::is_null) {
                return Ok(text_result(
                    "No ready task: every remaining task is done, blocked, claimed, or waiting on unfinished dependencies. Use read_board (waitSeconds) to wait for changes.".into(),
                ));
            }
            json_result(result)
        }
        "list_active_runs" => {
            let mut query = Vec::new();
            push_string(&mut query, arguments, "spaceId", "spaceId");
            let active = api.get("/api/board/active", &query).await?;
            Ok(text_result(format_active_runs(&active)))
        }
        "assign_task" => {
            let plan_id = required(arguments, "planId")?;
            let task_id = required(arguments, "taskId")?;
            json_result(
                api.send(
                    Method::POST,
                    &format!("/api/plans/{plan_id}/board/tasks/{task_id}/assign"),
                    without(arguments, &["planId", "taskId"]),
                )
                .await?,
            )
        }
        "review_task" => {
            let plan_id = required(arguments, "planId")?;
            let task_id = required(arguments, "taskId")?;
            json_result(
                api.send(
                    Method::POST,
                    &format!("/api/plans/{plan_id}/board/tasks/{task_id}/review"),
                    without(arguments, &["planId", "taskId"]),
                )
                .await?,
            )
        }
        "get_board_stats" => {
            let stats = api
                .get("/api/board/stats", &[("groupBy", "profile".to_owned())])
                .await?;
            Ok(text_result(format_board_stats(&stats)))
        }
        "list_agent_profiles" => json_result(api.get("/api/agent-profiles", &[]).await?),
        _ => bail!("unknown coordination tool: {name}"),
    }
}

pub(crate) fn definitions() -> Vec<Value> {
    vec![
        tool(
            "join_board",
            "Join or reconnect to a persistent Plan board",
            object(
                json!({"planId":{"type":"string"},"handle":{"type":"string"},"parentRunId":{"type":"string"},"externalKey":{"type":"string"},"capabilities":{"type":"array","items":{"type":"string"}},"metadata":{"type":"object"}}),
                &["planId", "handle"],
            ),
        ),
        tool(
            "read_board",
            "Read persistent tasks, claims, agents, and journal changes",
            object(
                json!({"planId":{"type":"string"},"runId":{"type":"string"},"afterSequence":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1,"maximum":500},"waitSeconds":{"type":"integer","minimum":0,"maximum":50,"description":"Block until something new arrives (a journal entry, claim change or task transition), up to this many seconds. Use with afterSequence instead of polling in a loop."},"format":{"type":"string","enum":["full","rollup"],"description":"rollup: one line per task (status, profile, assignee and heartbeat age, lease left, branch, open questions) plus ready/in-review/inactive-assignee lists, for an orchestrator. Always reads the whole journal; afterSequence only sets what waitSeconds blocks on (pass the returned `cursor:` line). Ignores limit. Default full."}}),
                &["planId"],
            ),
        ),
        tool(
            "claim_task",
            "Claim, renew, or release a task lease",
            object(
                json!({"planId":{"type":"string"},"taskId":{"type":"string"},"runId":{"type":"string"},"action":{"type":"string","enum":["claim","renew","release"]},"leaseSeconds":{"type":"integer","minimum":60,"maximum":3600}}),
                &["planId", "taskId", "runId", "action"],
            ),
        ),
        tool(
            "update_board_task",
            "Transition a task held by this run",
            object(
                json!({"planId":{"type":"string"},"taskId":{"type":"string"},"runId":{"type":"string"},"status":{"type":"string","enum":["pending","in_progress","review","done","skipped","blocked"]},"note":{"type":"string"},"clientMutationId":{"type":"string"}}),
                &["planId", "taskId", "runId", "status", "clientMutationId"],
            ),
        ),
        tool(
            "write_board_entry",
            "Persist a board note or addressed message",
            object(
                json!({"planId":{"type":"string"},"runId":{"type":"string"},"kind":{"type":"string","enum":["note","question","answer","progress","decision","handoff","artifact","system"]},"body":{"type":"string"},"clientMutationId":{"type":"string"},"taskId":{"type":"string"},"recipientRunId":{"type":"string"},"replyToId":{"type":"string"},"metadata":{"type":"object"}}),
                &["planId", "runId", "kind", "body", "clientMutationId"],
            ),
        ),
        tool(
            "ack_board",
            "Persist this run's journal cursor and heartbeat",
            object(
                json!({"planId":{"type":"string"},"runId":{"type":"string"},"throughSequence":{"type":"integer","minimum":0},"status":{"type":"string","enum":["active","finished","abandoned"]},"outcome":{"type":"object","description":"Recorded only with status finished or abandoned","properties":{"profile":{"type":"string"},"tokensIn":{"type":"integer"},"tokensOut":{"type":"integer"},"durationSec":{"type":"integer"}}}}),
                &["planId", "runId", "throughSequence"],
            ),
        ),
        tool(
            "claim_next_task",
            "Atomically claim the first ready task (lowest order, not done/blocked, dependencies finished, not leased). Returns the claim and task, or a 'no ready task' message",
            object(
                json!({"planId":{"type":"string"},"runId":{"type":"string"},"leaseSeconds":{"type":"integer","minimum":60,"maximum":3600},"spaceId":{"type":"string","description":"Only claim tasks for this space or with no space. Defaults to the server's default space; pass \"*\" for no filter"}}),
                &["planId", "runId"],
            ),
        ),
        tool(
            "list_active_runs",
            "List active agent runs across plans (optionally one space) with their live claims and unanswered question counts",
            object(json!({"spaceId":{"type":"string"}}), &[]),
        ),
        tool(
            "assign_task",
            "Assign a task to an agent profile and/or a specific run (orchestrator). Pass null for agentProfile or assigneeRunId to clear it; omit to leave it unchanged. Assigned tasks can only be claimed by the assignee; profile tasks only by runs whose capabilities include the profile",
            object(
                json!({"planId":{"type":"string"},"taskId":{"type":"string"},"runId":{"type":"string","description":"The assigning (orchestrator) run"},"agentProfile":{"type":["string","null"]},"assigneeRunId":{"type":["string","null"]},"clientMutationId":{"type":"string"}}),
                &["planId", "taskId", "runId", "clientMutationId"],
            ),
        ),
        tool(
            "review_task",
            "Close a task that a worker moved to review (orchestrator, a run with the review capability, or the worker's parent run). verdict approve marks it done and unblocks dependents; changes_requested returns it to pending, assigned to the worker that did the work",
            object(
                json!({"planId":{"type":"string"},"taskId":{"type":"string"},"runId":{"type":"string","description":"The reviewing run"},"verdict":{"type":"string","enum":["approve","changes_requested"]},"note":{"type":"string"},"clientMutationId":{"type":"string"}}),
                &["planId", "taskId", "runId", "verdict", "clientMutationId"],
            ),
        ),
        tool(
            "get_board_stats",
            "Per-agent-profile run stats across plans: runs, finished/abandoned, average tokens, and review verdicts (approved vs changes requested). Use it to choose which profile to assign work to",
            object(json!({}), &[]),
        ),
        tool(
            "list_agent_profiles",
            "List the agent profiles configured in fubbik.toml (name, strengths, cost, max parallel runs) that tasks can be assigned to",
            object(json!({}), &[]),
        ),
    ]
}

fn format_board_stats(stats: &Value) -> String {
    let rows = stats.as_array().map(Vec::as_slice).unwrap_or_default();
    if rows.is_empty() {
        return "No agent run stats yet.".into();
    }
    rows.iter()
        .map(|row| {
            let avg = row
                .get("avgTokens")
                .and_then(Value::as_f64)
                .map_or("n/a".to_owned(), |tokens| format!("{tokens:.0}"));
            format!(
                "{}: {} runs ({} finished, {} abandoned), avg {avg} tokens, reviews {} approved / {} changes requested",
                string(row, "profile"),
                scalar(row, "runs"),
                scalar(row, "finished"),
                scalar(row, "abandoned"),
                scalar(row, "approved"),
                scalar(row, "changesRequested"),
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_active_runs(active: &Value) -> String {
    let runs = array(active, "runs");
    if runs.is_empty() {
        return "No active agent runs.".into();
    }
    let mut lines = vec![format!("{} active agent run(s)", runs.len())];
    for run in runs {
        lines.push(format!(
            "- {} ({}) on plan \"{}\" ({}){}; heartbeat {}; questions asked {}, awaiting answer {}",
            string(run, "handle"),
            string(run, "runId"),
            string(run, "planTitle"),
            string(run, "planId"),
            run.get("spaceId")
                .and_then(Value::as_str)
                .map(|id| format!(", space {id}"))
                .unwrap_or_default(),
            string(run, "lastHeartbeatAt"),
            scalar(run, "questionsAsked"),
            scalar(run, "questionsAwaitingAnswer"),
        ));
        for claim in array(run, "claims") {
            lines.push(format!(
                "    holds {} ({}) until {}",
                string(claim, "taskTitle"),
                string(claim, "taskId"),
                string(claim, "leaseExpiresAt")
            ));
        }
    }
    lines.join("\n")
}

/// One line per task plus footer groups; for an orchestrator tracking a plan.
const ROLLUP_MAX_PAGES: usize = 20;

/// The rollup counts open questions, so it reads the whole journal (paged).
/// With `waitSeconds` it first blocks on the caller's `afterSequence` until
/// something new arrives; the output ends with `cursor: N` to pass back as
/// `afterSequence` on the next call.
async fn read_rollup(api: &ApiClient, plan_id: &str, arguments: &Value) -> Result<String> {
    let mut base = Vec::new();
    push_string(&mut base, arguments, "runId", "runId");
    if arguments.get("waitSeconds").and_then(Value::as_i64) > Some(0) {
        let mut wait = base.clone();
        push_number(&mut wait, arguments, "afterSequence", "afterSequence");
        push_number(&mut wait, arguments, "waitSeconds", "waitSeconds");
        wait.push(("limit", "1".into()));
        api.get(&format!("/api/plans/{plan_id}/board"), &wait)
            .await?;
    }
    let mut after = 0;
    let mut board = Value::Null;
    let mut entries = Vec::new();
    let mut truncated = false;
    for page in 0..ROLLUP_MAX_PAGES {
        let mut query = base.clone();
        query.push(("afterSequence", after.to_string()));
        query.push(("limit", "500".into()));
        let mut current = api
            .get(&format!("/api/plans/{plan_id}/board"), &query)
            .await?;
        entries.extend(array(&current, "entries").iter().cloned());
        let more = current["cursor"]["hasMore"].as_bool() == Some(true);
        let next = current["cursor"]["nextSequence"].as_i64().unwrap_or(after);
        current["entries"] = Value::Array(Vec::new());
        board = current;
        if !more {
            break;
        }
        if page + 1 == ROLLUP_MAX_PAGES || next <= after {
            truncated = true;
            break;
        }
        after = next;
    }
    let latest = board["cursor"]["nextSequence"].as_i64().unwrap_or(after);
    board["entries"] = Value::Array(entries);
    let mut text = format_rollup(&board);
    if truncated {
        text.push_str("\n(journal truncated)");
    }
    text.push_str(&format!("\ncursor: {latest}"));
    Ok(text)
}

fn format_rollup(board: &Value) -> String {
    format_rollup_at(board, chrono::Utc::now())
}

fn format_rollup_at(board: &Value, now: chrono::DateTime<chrono::Utc>) -> String {
    let runs = array(board, "runs");
    let claims = array(board, "claims");
    let entries = array(board, "entries");
    let tasks = array(board, "tasks");
    let at = |value: &Value, key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
            .map(|time| time.to_utc())
    };
    let is_done = |id: &str| {
        tasks
            .iter()
            .any(|task| string(task, "id") == id && string(task, "status") == "done")
    };
    let mut lines = vec![
        format!("# {}", string(&board["plan"], "title")),
        format!(
            "Plan: {} ({})",
            string(&board["plan"], "id"),
            string(&board["plan"], "status")
        ),
        String::new(),
    ];
    let (mut ready, mut review, mut abandoned) = (Vec::new(), Vec::new(), Vec::new());
    for task in tasks {
        let id = string(task, "id");
        let status = string(task, "status");
        let title = string(task, "title");
        let claim = claims.iter().find(|claim| string(claim, "taskId") == id);
        // The run holding the task, else the one assigned, else the last worker.
        let assignee_id = claim
            .map(|claim| string(claim, "agentRunId"))
            .or_else(|| {
                task.get("assignedRunId")
                    .and_then(Value::as_str)
                    .map(String::from)
            })
            .or_else(|| {
                task["metadata"]
                    .get("lastWorkerRunId")
                    .and_then(Value::as_str)
                    .map(String::from)
            });
        let assignee = assignee_id
            .as_deref()
            .and_then(|id| runs.iter().find(|run| string(run, "id") == id));
        let heartbeat = assignee
            .and_then(|run| at(run, "lastHeartbeatAt"))
            .map(|time| age(now - time))
            .unwrap_or_else(|| "-".into());
        let lease = match claim {
            Some(claim) if claim["expired"].as_bool() == Some(true) => "expired".to_string(),
            Some(claim) => at(claim, "leaseExpiresAt")
                .map(|time| {
                    let left = (time - now).num_seconds().max(0);
                    format!("{}:{:02}", left / 60, left % 60)
                })
                .unwrap_or_else(|| "-".into()),
            None => "-".into(),
        };
        let link = &task["metadata"]["fubbikDesktop"];
        let branch = link
            .get("branch")
            .and_then(Value::as_str)
            .map(|branch| {
                if link["merged"].as_bool() == Some(true) {
                    format!("{branch} ✓merged")
                } else {
                    branch.to_string()
                }
            })
            .unwrap_or_else(|| "-".into());
        let open_questions = entries
            .iter()
            .filter(|entry| {
                string(entry, "kind") == "question"
                    && entry.get("taskId").and_then(Value::as_str) == Some(id.as_str())
                    && !entries.iter().any(|answer| {
                        string(answer, "kind") == "answer"
                            && answer.get("replyToId").and_then(Value::as_str)
                                == Some(string(entry, "id").as_str())
                    })
            })
            .count();
        lines.push(format!(
            "{status} · {title} · {} · {} ({heartbeat}) · lease {lease} · {branch} · {open_questions} open questions",
            task.get("agentProfile")
                .and_then(Value::as_str)
                .unwrap_or("-"),
            assignee.map(|run| string(run, "handle")).unwrap_or_else(|| "-".into()),
        ));
        let deps_done = array(task, "dependsOn")
            .iter()
            .all(|dep| dep.as_str().is_some_and(is_done));
        let assigned = task.get("assignedRunId").and_then(Value::as_str).is_some();
        if status == "pending" && !assigned && claim.is_none() && deps_done {
            ready.push(title.clone());
        }
        if status == "review" {
            review.push(title.clone());
        }
        if !matches!(status.as_str(), "done" | "skipped" | "review")
            && assignee.is_some_and(|run| string(run, "status") != "active")
        {
            abandoned.push(title);
        }
    }
    if tasks.is_empty() {
        lines.push("No tasks.".into());
    }
    let footer = [
        ("Ready & unassigned", ready),
        ("In review", review),
        ("Assignee inactive", abandoned),
    ];
    let mut first = true;
    for (label, titles) in footer {
        if titles.is_empty() {
            continue;
        }
        if first {
            lines.push(String::new());
            first = false;
        }
        lines.push(format!("{label}: {}", titles.join(", ")));
    }
    lines.join("\n")
}

fn age(elapsed: chrono::Duration) -> String {
    let seconds = elapsed.num_seconds().max(0);
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m", seconds / 60),
        3600..=86399 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86400),
    }
}

fn format_board(board: &Value, run_id: Option<&str>) -> String {
    let runs = array(board, "runs");
    let claims = array(board, "claims");
    let entries = array(board, "entries");
    let run_handle = |id: &str| {
        runs.iter()
            .find(|run| string(run, "id") == id)
            .map(|run| string(run, "handle"))
            .unwrap_or_else(|| id.to_string())
    };
    let mut lines = vec![
        format!("# {}", string(&board["plan"], "title")),
        format!(
            "Plan: {} ({})",
            string(&board["plan"], "id"),
            string(&board["plan"], "status")
        ),
        String::new(),
        "## Tasks".into(),
    ];
    if array(board, "tasks").is_empty() {
        lines.push("No tasks.".into());
    }
    for task in array(board, "tasks") {
        let claim = claims
            .iter()
            .find(|claim| string(claim, "taskId") == string(task, "id"));
        let lease = claim
            .map(|claim| {
                format!(
                    "{}, {} {}",
                    run_handle(&string(claim, "agentRunId")),
                    if claim["expired"].as_bool() == Some(true) {
                        "expired"
                    } else {
                        "until"
                    },
                    string(claim, "leaseExpiresAt")
                )
            })
            .unwrap_or_else(|| "unclaimed".into());
        lines.push(format!(
            "- [{}] {} ({}) — {lease}",
            string(task, "status"),
            string(task, "title"),
            string(task, "id")
        ));
    }
    lines.extend([String::new(), "## Agents".into()]);
    if runs.is_empty() {
        lines.push("No agent runs.".into());
    }
    for run in runs {
        let parent = run
            .get("parentRunId")
            .and_then(Value::as_str)
            .map(|id| format!(", parent {id}"))
            .unwrap_or_default();
        lines.push(format!(
            "- {} [{}] ({}{parent})",
            string(run, "handle"),
            string(run, "status"),
            string(run, "id")
        ));
    }
    let direct = entries
        .iter()
        .filter(|entry| {
            run_id.is_some_and(|id| entry.get("recipientRunId").and_then(Value::as_str) == Some(id))
        })
        .collect::<Vec<_>>();
    lines.extend([String::new(), "## Direct messages".into()]);
    if direct.is_empty() {
        lines.push("No new direct messages.".into());
    }
    for entry in direct {
        lines.push(format!(
            "- #{} {}: {}",
            scalar(entry, "sequence"),
            run_handle(&string(entry, "authorRunId")),
            string(entry, "body")
        ));
    }
    lines.extend([String::new(), "## Journal".into()]);
    if entries.is_empty() {
        lines.push("No new entries.".into());
    }
    for entry in entries {
        let scope = entry
            .get("taskId")
            .and_then(Value::as_str)
            .map(|id| format!(" task {id}"))
            .unwrap_or_default();
        let recipient = entry
            .get("recipientRunId")
            .and_then(Value::as_str)
            .map(|id| format!(" → {id}"))
            .unwrap_or_default();
        lines.push(format!(
            "- #{} [{}] {}{recipient}{scope}: {}",
            scalar(entry, "sequence"),
            string(entry, "kind"),
            string(entry, "authorRunId"),
            string(entry, "body")
        ));
    }
    lines.extend([
        String::new(),
        format!("Next cursor: {}", scalar(&board["cursor"], "nextSequence")),
    ]);
    if board["cursor"]["hasMore"].as_bool() == Some(true) {
        lines.push("More entries are available; read again from the next cursor.".into());
    }
    lines.join("\n")
}

fn required<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .with_context(|| format!("{key} must be a string"))
}
fn without(v: &Value, keys: &[&str]) -> Value {
    let mut v = v.clone();
    if let Some(o) = v.as_object_mut() {
        for key in keys {
            o.remove(*key);
        }
    }
    v
}
fn push_string(q: &mut Vec<(&'static str, String)>, v: &Value, key: &str, param: &'static str) {
    if let Some(x) = v.get(key).and_then(Value::as_str) {
        q.push((param, x.into()));
    }
}
fn push_number(q: &mut Vec<(&'static str, String)>, v: &Value, key: &str, param: &'static str) {
    if let Some(x) = v.get(key).and_then(Value::as_i64) {
        q.push((param, x.to_string()));
    }
}
fn array<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}
fn string(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .into()
}
fn scalar(v: &Value, key: &str) -> String {
    v.get(key)
        .map(|x| {
            if let Some(s) = x.as_str() {
                s.into()
            } else {
                x.to_string()
            }
        })
        .unwrap_or_default()
}
fn text_result(text: String) -> Value {
    json!({"content":[{"type":"text","text":text}],"isError":false})
}
fn json_result(value: Value) -> Result<Value> {
    Ok(
        json!({"content":[{"type":"text","text":serde_json::to_string_pretty(&value)?}],"structuredContent":value,"isError":false}),
    )
}
fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}
fn tool(name: &str, description: &str, input_schema: Value) -> Value {
    json!({"name":name,"description":description,"inputSchema":input_schema})
}

#[cfg(test)]
mod tests {
    use super::call;
    use crate::api::ApiClient;
    use serde_json::json;

    #[tokio::test]
    async fn read_board_formats_tasks_agents_messages_and_cursor() {
        // Given a persistent board with a claimed task and direct message
        let api = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/api/plans/plan-1/board"))
            .and(wiremock::matchers::query_param("runId", "run-1"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
                "plan":{"id":"plan-1","title":"Migration","status":"in_progress"},
                "tasks":[{"id":"task-1","title":"Port MCP","status":"in_progress"}],
                "runs":[{"id":"run-1","handle":"codex","status":"active","parentRunId":null}],
                "claims":[{"taskId":"task-1","agentRunId":"run-1","expired":false,"leaseExpiresAt":"tomorrow"}],
                "entries":[{"sequence":4,"authorRunId":"run-1","recipientRunId":"run-1","taskId":"task-1","kind":"progress","body":"Halfway"}],
                "cursor":{"nextSequence":5,"hasMore":false}
            })))
            .mount(&api)
            .await;

        // When the board is read through the MCP tool
        let result = call(
            &ApiClient::new(api.uri()),
            "read_board",
            &json!({"planId":"plan-1","runId":"run-1"}),
        )
        .await
        .unwrap();

        // Then the agent receives the compact Markdown board
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("# Migration"));
        assert!(text.contains("codex, until tomorrow"));
        assert!(text.contains("## Direct messages"));
        assert!(text.contains("Next cursor: 5"));
    }

    #[test]
    fn rollup_formats_tasks_and_footer() {
        // Given a board with one task per state, a merged link and an abandoned assignee
        let board = json!({
            "plan":{"id":"plan-1","title":"Migration","status":"in_progress"},
            "tasks":[
                {"id":"t1","title":"Ship API","status":"in_progress","agentProfile":"sonnet","assignedRunId":"r1","dependsOn":[],"metadata":{"fubbikDesktop":{"branch":"task/ship-api"}}},
                {"id":"t2","title":"Write docs","status":"review","agentProfile":null,"assignedRunId":null,"dependsOn":["t1"],"metadata":{"lastWorkerRunId":"r2","fubbikDesktop":{"branch":"task/docs","merged":true}}},
                {"id":"t3","title":"Port CLI","status":"pending","agentProfile":"haiku","assignedRunId":null,"dependsOn":[],"metadata":{}},
                {"id":"t4","title":"Fix tests","status":"in_progress","agentProfile":null,"assignedRunId":"r3","dependsOn":[],"metadata":{}},
                {"id":"t5","title":"Later","status":"pending","agentProfile":null,"assignedRunId":null,"dependsOn":["t1"],"metadata":{}},
                {"id":"t6","title":"Done thing","status":"done","agentProfile":null,"assignedRunId":null,"dependsOn":[],"metadata":{}}
            ],
            "runs":[
                {"id":"r1","handle":"alice","status":"active","lastHeartbeatAt":"2026-11-26T11:57:00.000Z"},
                {"id":"r2","handle":"bob","status":"finished","lastHeartbeatAt":"2026-11-26T10:00:00.000Z"},
                {"id":"r3","handle":"carol","status":"abandoned","lastHeartbeatAt":"2026-11-26T11:00:00.000Z"}
            ],
            "claims":[{"taskId":"t1","agentRunId":"r1","expired":false,"leaseExpiresAt":"2026-11-26T12:12:05.000Z"}],
            "entries":[
                {"id":"e1","sequence":1,"authorRunId":"r1","taskId":"t1","kind":"question","body":"Which db?"},
                {"id":"e2","sequence":2,"authorRunId":"r1","taskId":"t1","kind":"question","body":"Which port?"},
                {"id":"e3","sequence":3,"authorRunId":"r2","replyToId":"e1","taskId":"t1","kind":"answer","body":"pg"},
                {"id":"e4","sequence":4,"authorRunId":"r1","taskId":"t3","kind":"note","body":"n/a"}
            ],
            "cursor":{"nextSequence":5,"hasMore":false}
        });
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-26T12:00:00Z")
            .unwrap()
            .to_utc();

        // When the rollup is formatted
        let text = super::format_rollup_at(&board, now);

        // Then each task is one line and the footer lists the groups
        let expected = [
            "# Migration",
            "Plan: plan-1 (in_progress)",
            "",
            "in_progress · Ship API · sonnet · alice (3m) · lease 12:05 · task/ship-api · 1 open questions",
            "review · Write docs · - · bob (2h) · lease - · task/docs ✓merged · 0 open questions",
            "pending · Port CLI · haiku · - (-) · lease - · - · 0 open questions",
            "in_progress · Fix tests · - · carol (1h) · lease - · - · 0 open questions",
            "pending · Later · - · - (-) · lease - · - · 0 open questions",
            "done · Done thing · - · - (-) · lease - · - · 0 open questions",
            "",
            "Ready & unassigned: Port CLI",
            "In review: Write docs",
            "Assignee inactive: Fix tests",
        ]
        .join("\n");
        assert_eq!(text, expected);
    }

    #[tokio::test]
    async fn read_board_rollup_format_reads_from_the_start() {
        // Given a board endpoint that must be asked for the whole journal
        let api = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/api/plans/plan-1/board"))
            .and(wiremock::matchers::query_param("afterSequence", "0"))
            .and(wiremock::matchers::query_param("limit", "500"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
                "plan":{"id":"plan-1","title":"Migration","status":"in_progress"},
                "tasks":[],"runs":[],"claims":[],"entries":[],
                "cursor":{"nextSequence":1,"hasMore":false}
            })))
            .mount(&api)
            .await;

        // When read with format rollup
        let result = call(
            &ApiClient::new(api.uri()),
            "read_board",
            &json!({"planId":"plan-1","format":"rollup"}),
        )
        .await
        .unwrap();

        // Then the rollup (not the full board) comes back
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.starts_with("# Migration"));
        assert!(!text.contains("## Tasks"));
    }

    #[tokio::test]
    async fn rollup_waits_on_the_callers_cursor_then_pages_the_journal() {
        // Given a board whose journal spans two pages
        let api = wiremock::MockServer::start().await;
        let board = |entries: serde_json::Value, next: i64, more: bool| {
            wiremock::ResponseTemplate::new(200).set_body_json(json!({
                "plan":{"id":"plan-1","title":"Migration","status":"in_progress"},
                "tasks":[],"runs":[],"claims":[],"entries":entries,
                "cursor":{"nextSequence":next,"hasMore":more}
            }))
        };
        use wiremock::matchers::{method, path, query_param};
        // The blocking read uses the caller's cursor and wait
        wiremock::Mock::given(method("GET"))
            .and(path("/api/plans/plan-1/board"))
            .and(query_param("afterSequence", "7"))
            .and(query_param("waitSeconds", "45"))
            .respond_with(board(json!([]), 8, false))
            .expect(1)
            .mount(&api)
            .await;
        wiremock::Mock::given(method("GET"))
            .and(path("/api/plans/plan-1/board"))
            .and(query_param("afterSequence", "0"))
            .and(query_param("limit", "500"))
            .respond_with(board(json!([]), 500, true))
            .expect(1)
            .mount(&api)
            .await;
        wiremock::Mock::given(method("GET"))
            .and(path("/api/plans/plan-1/board"))
            .and(query_param("afterSequence", "500"))
            .respond_with(board(json!([]), 600, false))
            .expect(1)
            .mount(&api)
            .await;

        // When the rollup is read with a wait
        let result = call(
            &ApiClient::new(api.uri()),
            "read_board",
            &json!({"planId":"plan-1","format":"rollup","afterSequence":7,"waitSeconds":45}),
        )
        .await
        .unwrap();

        // Then every page was read and the latest cursor is reported
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.ends_with("\ncursor: 600"), "{text}");
        assert!(!text.contains("truncated"));
    }

    #[tokio::test]
    async fn task_transition_removes_path_identifiers_from_the_body() {
        // Given a transition endpoint expecting only mutation fields
        let api = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path(
                "/api/plans/plan-1/board/tasks/task-1/transition",
            ))
            .and(wiremock::matchers::body_json(
                json!({"runId":"run-1","status":"done","clientMutationId":"mutation-1"}),
            ))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(json!({"task":{"id":"task-1","status":"done"}})),
            )
            .mount(&api)
            .await;

        // When the board task tool transitions the task
        let result = call(&ApiClient::new(api.uri()), "update_board_task", &json!({"planId":"plan-1","taskId":"task-1","runId":"run-1","status":"done","clientMutationId":"mutation-1"})).await.unwrap();

        // Then the structured API response is preserved
        assert_eq!(result["structuredContent"]["task"]["status"], "done");
    }

    #[tokio::test]
    async fn get_board_stats_formats_a_row_per_profile() {
        // Given per-profile stats from the API
        let api = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/api/board/stats"))
            .and(wiremock::matchers::query_param("groupBy", "profile"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!([
                {"profile":"sonnet","runs":3,"finished":2,"abandoned":1,"avgTokens":1500.0,"approved":2,"changesRequested":1},
                {"profile":"opus","runs":1,"finished":1,"abandoned":0,"avgTokens":null,"approved":0,"changesRequested":0}
            ])))
            .mount(&api)
            .await;
        // When the stats tool is called
        let result = call(&ApiClient::new(api.uri()), "get_board_stats", &json!({}))
            .await
            .unwrap();
        // Then each profile is a line with its tallies
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("sonnet: 3 runs (2 finished, 1 abandoned), avg 1500 tokens, reviews 2 approved / 1 changes requested"));
        assert!(text.contains("opus: 1 runs (1 finished, 0 abandoned), avg n/a tokens"));
    }

    #[tokio::test]
    async fn assign_task_removes_path_identifiers_and_keeps_nulls() {
        // Given an assign endpoint expecting the mutation fields only
        let api = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path(
                "/api/plans/plan-1/board/tasks/task-1/assign",
            ))
            .and(wiremock::matchers::body_json(
                json!({"runId":"run-1","agentProfile":null,"assigneeRunId":"run-2","clientMutationId":"m-1"}),
            ))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(json!({"task":{"id":"task-1"},"entry":{"kind":"decision"}})),
            )
            .mount(&api)
            .await;

        // When the assign tool runs
        let result = call(&ApiClient::new(api.uri()), "assign_task", &json!({"planId":"plan-1","taskId":"task-1","runId":"run-1","agentProfile":null,"assigneeRunId":"run-2","clientMutationId":"m-1"})).await.unwrap();

        // Then the API response is preserved
        assert_eq!(result["structuredContent"]["entry"]["kind"], "decision");
    }

    #[tokio::test]
    async fn review_task_posts_verdict_without_path_identifiers() {
        // Given a review endpoint expecting the verdict fields only
        let api = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path(
                "/api/plans/plan-1/board/tasks/task-1/review",
            ))
            .and(wiremock::matchers::body_json(
                json!({"runId":"run-1","verdict":"approve","note":"ok","clientMutationId":"m-1"}),
            ))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(
                json!({"task":{"id":"task-1","status":"done"},"entry":{"kind":"decision"}}),
            ))
            .mount(&api)
            .await;

        // When the review tool runs
        let result = call(&ApiClient::new(api.uri()), "review_task", &json!({"planId":"plan-1","taskId":"task-1","runId":"run-1","verdict":"approve","note":"ok","clientMutationId":"m-1"})).await.unwrap();

        // Then the API response is preserved
        assert_eq!(result["structuredContent"]["task"]["status"], "done");
    }
}
