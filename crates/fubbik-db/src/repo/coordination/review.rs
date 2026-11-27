//! Orchestrator assignment and the review gate.

use super::*;

pub(super) fn assignment_metadata(task_id: &str, assignment: &Assignment) -> serde_json::Value {
    let mut fields = serde_json::Map::new();
    if let Some(profile) = &assignment.agent_profile {
        fields.insert("agentProfile".into(), serde_json::json!(profile));
    }
    if let Some(run) = &assignment.assignee_run_id {
        fields.insert("assigneeRunId".into(), serde_json::json!(run));
    }
    serde_json::json!({ "operation": "task_assignment", "taskId": task_id, "assignment": fields })
}

pub(super) fn assignment_body(assignment: &Assignment) -> String {
    let mut parts = Vec::new();
    match &assignment.agent_profile {
        Some(Some(profile)) => parts.push(profile.clone()),
        Some(None) => parts.push("profile cleared".to_owned()),
        None => {}
    }
    match &assignment.assignee_run_id {
        Some(Some(run)) => parts.push(format!("run {run}")),
        Some(None) => parts.push("assignee cleared".to_owned()),
        None => {}
    }
    format!("assigned to {}", parts.join(" / "))
}

/// Sets or clears a task's agent profile and/or assignee run and journals a
/// `decision` entry authored by `assigner_run_id`. Retry-safe through
/// `client_mutation_id`. The repo does not validate the profile against
/// config; the service does.
pub async fn assign_task(
    pool: &PgPool,
    user_id: &str,
    plan_id: &str,
    task_id: &str,
    assigner_run_id: &str,
    assignment: Assignment,
    client_mutation_id: &str,
) -> AppResult<(PlanTask, CoordinationEntry)> {
    if client_mutation_id.trim().is_empty() {
        return Err(AppError::Validation("clientMutationId is required".into()));
    }
    if assignment.agent_profile.is_none() && assignment.assignee_run_id.is_none() {
        return Err(AppError::Validation(
            "agentProfile or assigneeRunId is required".into(),
        ));
    }
    if let Some(Some(profile)) = &assignment.agent_profile
        && profile.trim().is_empty()
    {
        return Err(AppError::Validation(
            "agentProfile must not be empty".into(),
        ));
    }
    if find_run(pool, user_id, plan_id, assigner_run_id)
        .await?
        .is_none()
    {
        return Err(AppError::NotFound("Agent run".into()));
    }
    if let Some(Some(assignee)) = &assignment.assignee_run_id
        && find_run(pool, user_id, plan_id, assignee).await?.is_none()
    {
        return Err(AppError::NotFound("Assignee run".into()));
    }
    let body = assignment_body(&assignment);
    let metadata = assignment_metadata(task_id, &assignment);

    let mut tx = pool.begin().await?;
    // Serialise concurrent assigns (and retries) of one task.
    let locked: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM plan_task t JOIN plan p ON p.id=t.plan_id AND p.user_id=$1 WHERE t.id=$2 AND t.plan_id=$3 FOR UPDATE OF t",
    )
    .bind(user_id)
    .bind(task_id)
    .bind(plan_id)
    .fetch_optional(&mut *tx)
    .await?;
    if locked.is_none() {
        return Err(AppError::NotFound("Plan task".into()));
    }
    if let Some(existing) = load_entry_in_tx(&mut tx, assigner_run_id, client_mutation_id).await? {
        if !same_transition_entry(&existing, plan_id, task_id, "decision", &body, &metadata) {
            return Err(AppError::Conflict(
                "clientMutationId was reused with a different task assignment".into(),
            ));
        }
        let task = find_task_in_tx(&mut tx, user_id, plan_id, task_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Plan task".into()))?;
        tx.commit().await?;
        return Ok((task, existing));
    }

    sqlx::query(
        r#"UPDATE plan_task SET
             agent_profile = CASE WHEN $3 THEN $4 ELSE agent_profile END,
             assigned_run_id = CASE WHEN $5 THEN $6 ELSE assigned_run_id END,
             updated_at = now()
           WHERE id = $1 AND plan_id = $2"#,
    )
    .bind(task_id)
    .bind(plan_id)
    .bind(assignment.agent_profile.is_some())
    .bind(assignment.agent_profile.clone().flatten())
    .bind(assignment.assignee_run_id.is_some())
    .bind(assignment.assignee_run_id.clone().flatten())
    .execute(&mut *tx)
    .await?;
    let insert = format!(
        "INSERT INTO coordination_entry (id,plan_id,task_id,author_run_id,kind,body,metadata,client_mutation_id) VALUES ($1,$2,$3,$4,'decision',$5,$6,$7) RETURNING {ENTRY_COLUMNS}"
    );
    let entry = sqlx::query_as::<_, CoordinationEntry>(&insert)
        .bind(crate::new_id())
        .bind(plan_id)
        .bind(task_id)
        .bind(assigner_run_id)
        .bind(&body)
        .bind(Json(metadata))
        .bind(client_mutation_id)
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query("UPDATE agent_run SET last_heartbeat_at = now() WHERE id = $1 AND plan_id = $2")
        .bind(assigner_run_id)
        .bind(plan_id)
        .execute(&mut *tx)
        .await?;
    board_events::notify_in_tx(&mut tx, plan_id).await?;
    let task = find_task_in_tx(&mut tx, user_id, plan_id, task_id)
        .await?
        .ok_or_else(|| AppError::NotFound("Plan task".into()))?;
    tx.commit().await?;
    Ok((task, entry))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Approve,
    ChangesRequested,
}

impl Verdict {
    fn as_str(self) -> &'static str {
        match self {
            Verdict::Approve => "approved",
            Verdict::ChangesRequested => "changes_requested",
        }
    }
}

/// Closes a task in `review`. Allowed for runs whose capabilities include
/// `review` or `orchestrate`, or the parent of the worker run that moved the
/// task to review. Approve marks the task `done` (unblocking dependents);
/// changes-requested returns it to `pending`, assigned to the last worker.
/// Journals a `decision` entry with `metadata.{verdict, workerRunId, profile}`.
/// Works whether or not the plan's review gate is currently on.
#[allow(clippy::too_many_arguments)]
pub async fn review_task(
    pool: &PgPool,
    user_id: &str,
    plan_id: &str,
    task_id: &str,
    reviewer_run_id: &str,
    verdict: Verdict,
    note: Option<&str>,
    client_mutation_id: &str,
) -> AppResult<(PlanTask, CoordinationEntry)> {
    if client_mutation_id.trim().is_empty() {
        return Err(AppError::Validation("clientMutationId is required".into()));
    }
    let Some(reviewer) = find_run(pool, user_id, plan_id, reviewer_run_id).await? else {
        return Err(AppError::NotFound("Agent run".into()));
    };
    let body = note
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| match verdict {
            Verdict::Approve => "Approved".to_owned(),
            Verdict::ChangesRequested => "Changes requested".to_owned(),
        });

    let mut tx = pool.begin().await?;
    let locked: Option<(Json<serde_json::Value>, Option<String>)> = sqlx::query_as(
        "SELECT t.metadata, t.agent_profile FROM plan_task t JOIN plan p ON p.id=t.plan_id AND p.user_id=$1 WHERE t.id=$2 AND t.plan_id=$3 FOR UPDATE OF t",
    )
    .bind(user_id)
    .bind(task_id)
    .bind(plan_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((Json(task_metadata), task_profile)) = locked else {
        return Err(AppError::NotFound("Plan task".into()));
    };
    let claimed_worker_id = task_metadata
        .get("lastWorkerRunId")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let worker = match &claimed_worker_id {
        Some(id) => find_run(pool, user_id, plan_id, id).await?,
        None => None,
    };
    // Only a run that exists in this plan counts as the worker.
    let worker_run_id = worker.as_ref().map(|w| w.id.clone());
    let profile = task_profile.or_else(|| {
        worker
            .as_ref()
            .and_then(|w| w.capabilities.0.first().cloned())
    });
    let metadata = serde_json::json!({
        "operation": "task_review",
        "taskId": task_id,
        "verdict": verdict.as_str(),
        "workerRunId": worker_run_id,
        "profile": profile,
    });

    if let Some(existing) = load_entry_in_tx(&mut tx, reviewer_run_id, client_mutation_id).await? {
        if !same_transition_entry(&existing, plan_id, task_id, "decision", &body, &metadata) {
            return Err(AppError::Conflict(
                "clientMutationId was reused with a different task review".into(),
            ));
        }
        let task = find_task_in_tx(&mut tx, user_id, plan_id, task_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Plan task".into()))?;
        tx.commit().await?;
        return Ok((task, existing));
    }

    let orchestrates = reviewer.capabilities.0.iter().any(|c| c == "orchestrate");
    if worker_run_id.as_deref() == Some(reviewer_run_id) && !orchestrates {
        return Err(AppError::Conflict(format!(
            "run {reviewer_run_id} may not review its own work"
        )));
    }
    let is_reviewer = reviewer
        .capabilities
        .0
        .iter()
        .any(|c| c == "review" || c == "orchestrate")
        || worker
            .as_ref()
            .is_some_and(|w| w.parent_run_id.as_deref() == Some(reviewer_run_id));
    if !is_reviewer {
        return Err(AppError::Conflict(format!(
            "run {reviewer_run_id} may not review this task"
        )));
    }
    let status: String = sqlx::query_scalar("SELECT status FROM plan_task WHERE id=$1")
        .bind(task_id)
        .fetch_one(&mut *tx)
        .await?;
    if status != "review" {
        return Err(AppError::Conflict(format!(
            "task is {status}, not in review"
        )));
    }

    match verdict {
        Verdict::Approve => {
            crate::repo::plan::transition_task_in_tx(&mut tx, user_id, plan_id, task_id, "done")
                .await?
                .ok_or_else(|| AppError::NotFound("Plan task".into()))?;
        }
        Verdict::ChangesRequested => {
            sqlx::query(
                "UPDATE plan_task SET status='pending', assigned_run_id=$3, updated_at=now() WHERE id=$1 AND plan_id=$2",
            )
            .bind(task_id)
            .bind(plan_id)
            .bind(&worker_run_id)
            .execute(&mut *tx)
            .await?;
        }
    }
    let insert = format!(
        "INSERT INTO coordination_entry (id,plan_id,task_id,author_run_id,kind,body,metadata,client_mutation_id) VALUES ($1,$2,$3,$4,'decision',$5,$6,$7) RETURNING {ENTRY_COLUMNS}"
    );
    let entry = sqlx::query_as::<_, CoordinationEntry>(&insert)
        .bind(crate::new_id())
        .bind(plan_id)
        .bind(task_id)
        .bind(reviewer_run_id)
        .bind(&body)
        .bind(Json(metadata))
        .bind(client_mutation_id)
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query("UPDATE agent_run SET last_heartbeat_at = now() WHERE id = $1 AND plan_id = $2")
        .bind(reviewer_run_id)
        .bind(plan_id)
        .execute(&mut *tx)
        .await?;
    board_events::notify_in_tx(&mut tx, plan_id).await?;
    let task = find_task_in_tx(&mut tx, user_id, plan_id, task_id)
        .await?
        .ok_or_else(|| AppError::NotFound("Plan task".into()))?;
    tx.commit().await?;
    Ok((task, entry))
}

pub(super) async fn find_task_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    user_id: &str,
    plan_id: &str,
    task_id: &str,
) -> AppResult<Option<PlanTask>> {
    Ok(sqlx::query_as::<_, PlanTask>(
        r#"SELECT id, plan_id, title, description, acceptance_criteria, status, "order", space_id, created_at, updated_at, metadata, agent_profile, assigned_run_id, paths
           FROM plan_task WHERE id=$1 AND plan_id=$2 AND EXISTS (SELECT 1 FROM plan p WHERE p.id=$2 AND p.user_id=$3)"#,
    )
    .bind(task_id)
    .bind(plan_id)
    .bind(user_id)
    .fetch_optional(&mut **tx)
    .await?)
}
