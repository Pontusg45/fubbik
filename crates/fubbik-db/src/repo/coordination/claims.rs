//! Leased task claims: claim, renew, release, claim-next and claimed transitions.

use super::*;

pub async fn list_claims(pool: &PgPool, user_id: &str, plan_id: &str) -> AppResult<Vec<TaskClaim>> {
    own_plan(pool, user_id, plan_id).await?;
    Ok(sqlx::query_as::<_, TaskClaim>(
        "SELECT task_id, plan_id, agent_run_id, claimed_at, lease_expires_at, updated_at, lease_expires_at <= now() AS expired FROM plan_task_claim WHERE plan_id = $1 ORDER BY task_id",
    )
    .bind(plan_id)
    .fetch_all(pool)
    .await?)
}

pub async fn claim_task(
    pool: &PgPool,
    user_id: &str,
    plan_id: &str,
    task_id: &str,
    run_id: &str,
    lease_seconds: i64,
) -> AppResult<TaskClaim> {
    if !(60..=3600).contains(&lease_seconds) {
        return Err(AppError::Validation(
            "leaseSeconds must be between 60 and 3600".into(),
        ));
    }
    let claim_sql = format!(
        r#"INSERT INTO plan_task_claim (task_id, plan_id, agent_run_id, lease_expires_at)
           SELECT t.id, t.plan_id, r.id, now() + make_interval(secs => $5)
           FROM plan_task t
           JOIN agent_run r ON r.id = $4 AND r.plan_id = t.plan_id
           JOIN plan p ON p.id = t.plan_id AND p.user_id = $1
           WHERE t.id = $3 AND t.plan_id = $2
             AND t.status NOT IN ('done', 'skipped', 'review')
             AND {eligible}
             AND NOT EXISTS (SELECT 1 FROM plan_task_dependency d
                             JOIN plan_task dt ON dt.id = d.depends_on_task_id
                             WHERE d.task_id = t.id AND dt.status NOT IN ('done', 'skipped'))
           ON CONFLICT (task_id) DO UPDATE SET
             agent_run_id = EXCLUDED.agent_run_id,
             claimed_at = CASE WHEN plan_task_claim.agent_run_id = EXCLUDED.agent_run_id THEN plan_task_claim.claimed_at ELSE now() END,
             lease_expires_at = EXCLUDED.lease_expires_at,
             updated_at = now()
           WHERE plan_task_claim.agent_run_id = EXCLUDED.agent_run_id
              OR plan_task_claim.lease_expires_at <= now()
           RETURNING task_id, plan_id, agent_run_id, claimed_at, lease_expires_at, updated_at, false AS expired"#,
        eligible = eligible_sql("$4")
    );
    let mut tx = pool.begin().await?;
    // Same per-plan lock as claim_next_task so the overlap guard cannot race.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('fubbik:claim_next:' || $1))")
        .bind(plan_id)
        .execute(&mut *tx)
        .await?;
    let already_mine: Option<String> = sqlx::query_scalar(
        "SELECT agent_run_id FROM plan_task_claim WHERE task_id = $1 AND lease_expires_at > now()",
    )
    .bind(task_id)
    .fetch_optional(&mut *tx)
    .await?;
    let row = sqlx::query_as::<_, TaskClaim>(&claim_sql)
        .bind(user_id)
        .bind(plan_id)
        .bind(task_id)
        .bind(run_id)
        .bind(lease_seconds as f64)
        .fetch_optional(&mut *tx)
        .await?;
    if let Some(claim) = row {
        if already_mine.as_deref() != Some(run_id) {
            let mine: Vec<String> = sqlx::query_scalar("SELECT paths FROM plan_task WHERE id = $1")
                .bind(task_id)
                .fetch_one(&mut *tx)
                .await?;
            let others: Vec<(String, Vec<String>)> = sqlx::query_as(
                r#"SELECT t.title, t.paths FROM plan_task t
                   LEFT JOIN plan_task_claim c ON c.task_id = t.id
                   WHERE t.plan_id = $1 AND t.id <> $2
                     AND ((c.task_id IS NOT NULL AND c.lease_expires_at > now()) OR t.status = 'review')"#,
            )
            .bind(plan_id)
            .bind(task_id)
            .fetch_all(&mut *tx)
            .await?;
            if let Some((title, _)) = others.iter().find(|(_, p)| overlaps(&mine, p)) {
                tx.rollback().await?;
                return Err(AppError::Conflict(format!(
                    "task overlaps paths of task {title} (in progress)"
                )));
            }
        }
        tx.commit().await?;
        touch_run(pool, plan_id, run_id).await;
        board_events::notify(pool, plan_id).await;
        return Ok(claim);
    }
    tx.rollback().await?;
    if find_run(pool, user_id, plan_id, run_id).await?.is_none() {
        return Err(AppError::NotFound("Agent run".into()));
    }
    let task_status: Option<String> = sqlx::query_scalar(
        "SELECT t.status FROM plan_task t JOIN plan p ON p.id=t.plan_id AND p.user_id=$1 WHERE t.id=$2 AND t.plan_id=$3",
    )
    .bind(user_id)
    .bind(task_id)
    .bind(plan_id)
    .fetch_optional(pool)
    .await?;
    let Some(task_status) = task_status else {
        return Err(AppError::NotFound("Plan task".into()));
    };
    if matches!(task_status.as_str(), "done" | "skipped" | "review") {
        return Err(AppError::Conflict(format!("task is {task_status}")));
    }
    let unfinished: Vec<String> = sqlx::query_scalar(
        "SELECT d.depends_on_task_id FROM plan_task_dependency d JOIN plan_task dt ON dt.id = d.depends_on_task_id WHERE d.task_id = $1 AND dt.status NOT IN ('done', 'skipped') ORDER BY d.created_at, d.id",
    )
    .bind(task_id)
    .fetch_all(pool)
    .await?;
    if !unfinished.is_empty() {
        return Err(AppError::Conflict(format!(
            "task depends on unfinished tasks: {}",
            unfinished.join(", ")
        )));
    }
    let assignment_sql = format!(
        "SELECT t.assigned_run_id, t.agent_profile FROM plan_task t WHERE t.id = $1 AND NOT {}",
        eligible_sql("$2")
    );
    let ineligible: Option<(Option<String>, Option<String>)> = sqlx::query_as(&assignment_sql)
        .bind(task_id)
        .bind(run_id)
        .fetch_optional(pool)
        .await?;
    if let Some((assigned_run_id, agent_profile)) = ineligible {
        return Err(AppError::Conflict(
            match (assigned_run_id, agent_profile.clone()) {
                (Some(assignee), _) if assignee != run_id => {
                    // Either held by a live assignee, or (inactive assignee) the
                    // profile requirement is what failed.
                    let abandoned: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM agent_run WHERE id = $1 AND status <> 'active')",
                )
                .bind(&assignee)
                .fetch_one(pool)
                .await?;
                    match (abandoned, agent_profile) {
                        (true, Some(profile)) => format!("task needs agent profile {profile}"),
                        _ => format!("task is assigned to run {assignee}"),
                    }
                }
                (_, Some(profile)) => format!("task needs agent profile {profile}"),
                _ => "task claim changed; retry the request".into(),
            },
        ));
    }
    let held = sqlx::query_as::<_, TaskClaim>(
        "SELECT task_id, plan_id, agent_run_id, claimed_at, lease_expires_at, updated_at, lease_expires_at <= now() AS expired FROM plan_task_claim WHERE task_id=$1 AND plan_id=$2",
    )
    .bind(task_id)
    .bind(plan_id)
    .fetch_optional(pool)
    .await?;
    match held {
        Some(claim) => Err(AppError::Conflict(format!(
            "task is claimed by agent run {} until {}",
            claim.agent_run_id,
            claim.lease_expires_at.to_utc().to_rfc3339()
        ))),
        None => Err(AppError::Conflict(
            "task claim changed; retry the request".into(),
        )),
    }
}

pub async fn release_task(
    pool: &PgPool,
    user_id: &str,
    plan_id: &str,
    task_id: &str,
    run_id: &str,
) -> AppResult<()> {
    own_plan(pool, user_id, plan_id).await?;
    if find_run(pool, user_id, plan_id, run_id).await?.is_none() {
        return Err(AppError::NotFound("Agent run".into()));
    }
    if crate::repo::plan::find_task_by_id(pool, user_id, plan_id, task_id)
        .await?
        .is_none()
    {
        return Err(AppError::NotFound("Plan task".into()));
    }
    let result = sqlx::query(
        "DELETE FROM plan_task_claim c USING agent_run r WHERE c.task_id=$1 AND c.plan_id=$2 AND c.agent_run_id=$3 AND r.id=$3 AND r.plan_id=$2 RETURNING c.task_id",
    )
    .bind(task_id)
    .bind(plan_id)
    .bind(run_id)
    .fetch_optional(pool)
    .await?;
    if result.is_some() {
        board_events::notify(pool, plan_id).await;
        return Ok(());
    }
    let held: Option<String> = sqlx::query_scalar(
        "SELECT agent_run_id FROM plan_task_claim WHERE task_id=$1 AND plan_id=$2",
    )
    .bind(task_id)
    .bind(plan_id)
    .fetch_optional(pool)
    .await?;
    match held {
        Some(_) => Err(AppError::Conflict(
            "task claim is held by another agent run".into(),
        )),
        None => Ok(()),
    }
}

pub async fn renew_task(
    pool: &PgPool,
    user_id: &str,
    plan_id: &str,
    task_id: &str,
    run_id: &str,
    lease_seconds: i64,
) -> AppResult<TaskClaim> {
    if !(60..=3600).contains(&lease_seconds) {
        return Err(AppError::Validation(
            "leaseSeconds must be between 60 and 3600".into(),
        ));
    }
    own_plan(pool, user_id, plan_id).await?;
    if find_run(pool, user_id, plan_id, run_id).await?.is_none() {
        return Err(AppError::NotFound("Agent run".into()));
    }
    if crate::repo::plan::find_task_by_id(pool, user_id, plan_id, task_id)
        .await?
        .is_none()
    {
        return Err(AppError::NotFound("Plan task".into()));
    }
    let claim = sqlx::query_as::<_, TaskClaim>(
        r#"UPDATE plan_task_claim c SET lease_expires_at=now()+make_interval(secs => $5), updated_at=now()
           FROM agent_run r, plan p
           WHERE c.task_id=$3 AND c.plan_id=$2 AND c.agent_run_id=$4
             AND c.lease_expires_at > now()
             AND r.id=$4 AND r.plan_id=$2 AND p.id=$2 AND p.user_id=$1
           RETURNING c.task_id, c.plan_id, c.agent_run_id, c.claimed_at, c.lease_expires_at, c.updated_at, false AS expired"#,
    )
    .bind(user_id)
    .bind(plan_id)
    .bind(task_id)
    .bind(run_id)
    .bind(lease_seconds as f64)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| {
        AppError::Conflict("agent run does not hold an active claim for this task".into())
    })?;
    touch_run(pool, plan_id, run_id).await;
    Ok(claim)
}

pub(super) async fn load_entry_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: &str,
    mutation_id: &str,
) -> AppResult<Option<CoordinationEntry>> {
    let sql = format!(
        "SELECT {ENTRY_COLUMNS} FROM coordination_entry WHERE author_run_id=$1 AND client_mutation_id=$2"
    );
    Ok(sqlx::query_as::<_, CoordinationEntry>(&sql)
        .bind(run_id)
        .bind(mutation_id)
        .fetch_optional(&mut **tx)
        .await?)
}

pub(super) fn same_transition_entry(
    entry: &CoordinationEntry,
    plan_id: &str,
    task_id: &str,
    kind: &str,
    body: &str,
    metadata: &serde_json::Value,
) -> bool {
    entry.plan_id == plan_id
        && entry.task_id.as_deref() == Some(task_id)
        && entry.kind == kind
        && entry.body == body
        && entry.metadata.0 == *metadata
}

#[allow(clippy::too_many_arguments)]
pub async fn transition_claimed_task(
    pool: &PgPool,
    user_id: &str,
    plan_id: &str,
    task_id: &str,
    run_id: &str,
    status: &str,
    note: Option<&str>,
    client_mutation_id: &str,
) -> AppResult<(PlanTask, CoordinationEntry)> {
    if !TASK_STATUSES.contains(&status) || client_mutation_id.trim().is_empty() {
        return Err(AppError::Validation(
            "Valid status and clientMutationId are required".into(),
        ));
    }
    let meaningful_note = note.filter(|n| !n.trim().is_empty());
    let body = meaningful_note
        .map(str::trim)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Task status changed to {status}"));
    let kind = if meaningful_note.is_some() {
        "progress"
    } else {
        "system"
    };
    let metadata =
        serde_json::json!({ "operation": "task_transition", "status": status, "taskId": task_id });

    if find_run(pool, user_id, plan_id, run_id).await?.is_none() {
        return Err(AppError::NotFound("Agent run".into()));
    }
    if crate::repo::plan::find_task_by_id(pool, user_id, plan_id, task_id)
        .await?
        .is_none()
    {
        return Err(AppError::NotFound("Plan task".into()));
    }

    let mut tx = pool.begin().await?;
    if let Some(existing) = load_entry_in_tx(&mut tx, run_id, client_mutation_id).await? {
        if !same_transition_entry(&existing, plan_id, task_id, kind, &body, &metadata) {
            return Err(AppError::Conflict(
                "clientMutationId was reused with a different task transition".into(),
            ));
        }
        let task = find_task_in_tx(&mut tx, user_id, plan_id, task_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Plan task".into()))?;
        tx.commit().await?;
        return Ok((task, existing));
    }

    let claim: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM plan_task_claim c JOIN agent_run r ON r.id=c.agent_run_id AND r.plan_id=c.plan_id JOIN plan p ON p.id=c.plan_id AND p.user_id=$1 WHERE c.task_id=$2 AND c.plan_id=$3 AND c.agent_run_id=$4 AND c.lease_expires_at > now() FOR UPDATE OF c",
    )
    .bind(user_id)
    .bind(task_id)
    .bind(plan_id)
    .bind(run_id)
    .fetch_optional(&mut *tx)
    .await?;

    // A concurrent retry can pass the optimistic check above and then wait on
    // the claim row. Re-check after taking that lock so it observes the first
    // request's committed journal entry instead of reporting a false conflict
    // (or reaching the unique constraint for non-terminal transitions).
    if let Some(existing) = load_entry_in_tx(&mut tx, run_id, client_mutation_id).await? {
        if !same_transition_entry(&existing, plan_id, task_id, kind, &body, &metadata) {
            return Err(AppError::Conflict(
                "clientMutationId was reused with a different task transition".into(),
            ));
        }
        let task = find_task_in_tx(&mut tx, user_id, plan_id, task_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Plan task".into()))?;
        tx.commit().await?;
        return Ok((task, existing));
    }
    if claim.is_none() {
        return Err(AppError::Conflict(
            "agent run does not hold an active claim for this task".into(),
        ));
    }

    // The review gate applies to worker transitions only; the owner via the
    // plans API / web UI may always set done.
    if status == "done" || status == "skipped" {
        let gated: bool = sqlx::query_scalar(
            "SELECT metadata @> '{\"reviewGate\":true}'::jsonb FROM plan WHERE id=$1",
        )
        .bind(plan_id)
        .fetch_one(&mut *tx)
        .await?;
        if gated {
            return Err(AppError::Validation(
                "this plan has a review gate: move the task to review".into(),
            ));
        }
    }

    crate::repo::plan::transition_task_in_tx(&mut tx, user_id, plan_id, task_id, status)
        .await?
        .ok_or_else(|| AppError::NotFound("Plan task".into()))?;
    if status == "review" {
        sqlx::query(
            "UPDATE plan_task SET metadata = metadata || jsonb_build_object('lastWorkerRunId', $3::text) WHERE id=$1 AND plan_id=$2",
        )
        .bind(task_id)
        .bind(plan_id)
        .bind(run_id)
        .execute(&mut *tx)
        .await?;
    }
    let entry_id = crate::new_id();
    let insert = format!(
        "INSERT INTO coordination_entry (id,plan_id,task_id,author_run_id,kind,body,metadata,client_mutation_id) VALUES ($1,$2,$3,$4,$5,$6,$7,$8) RETURNING {ENTRY_COLUMNS}"
    );
    let entry = sqlx::query_as::<_, CoordinationEntry>(&insert)
        .bind(entry_id)
        .bind(plan_id)
        .bind(task_id)
        .bind(run_id)
        .bind(kind)
        .bind(&body)
        .bind(Json(metadata))
        .bind(client_mutation_id)
        .fetch_one(&mut *tx)
        .await?;
    if matches!(status, "done" | "skipped" | "review") {
        sqlx::query("DELETE FROM plan_task_claim WHERE task_id=$1 AND plan_id=$2")
            .bind(task_id)
            .bind(plan_id)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("UPDATE agent_run SET last_heartbeat_at = now() WHERE id = $1 AND plan_id = $2")
        .bind(run_id)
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

/// Atomically claims the lowest-`order` ready task for `run_id`: not done,
/// skipped or blocked, all dependencies finished, and not held by a live
/// lease. Concurrent callers skip rows another caller is claiming
/// (`FOR UPDATE SKIP LOCKED`), so each gets a different task. `None` when no
/// task is ready. With `space_id`, only tasks for that space or with no space
/// are considered. Tasks whose `paths` overlap a task with a live claim or in
/// `review` are skipped (the explicit `claim_task` does not apply this guard).
pub async fn claim_next_task(
    pool: &PgPool,
    user_id: &str,
    plan_id: &str,
    run_id: &str,
    lease_seconds: i64,
    space_id: Option<&str>,
) -> AppResult<Option<(TaskClaim, PlanTask)>> {
    if !(60..=3600).contains(&lease_seconds) {
        return Err(AppError::Validation(
            "leaseSeconds must be between 60 and 3600".into(),
        ));
    }
    own_plan(pool, user_id, plan_id).await?;
    if find_run(pool, user_id, plan_id, run_id).await?.is_none() {
        return Err(AppError::NotFound("Agent run".into()));
    }
    let candidate_sql = format!(
        r#"SELECT t.id, t.paths FROM plan_task t
           LEFT JOIN plan_task_claim c ON c.task_id = t.id
           WHERE t.plan_id = $1
             AND t.status NOT IN ('done', 'skipped', 'blocked', 'review')
             AND ($2::text IS NULL OR t.space_id IS NULL OR t.space_id = $2)
             AND (c.task_id IS NULL OR c.lease_expires_at <= now())
             AND {eligible}
             AND NOT EXISTS (SELECT 1 FROM plan_task_dependency d
                             JOIN plan_task dt ON dt.id = d.depends_on_task_id
                             WHERE d.task_id = t.id AND dt.status NOT IN ('done', 'skipped'))
           ORDER BY (t.assigned_run_id IS NOT NULL AND t.assigned_run_id = $3) DESC, t."order" ASC, t.id ASC"#,
        eligible = eligible_sql("$3")
    );
    let mut tx = pool.begin().await?;
    // Serialise claim_next per plan so the overlap check below cannot race.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('fubbik:claim_next:' || $1))")
        .bind(plan_id)
        .execute(&mut *tx)
        .await?;
    let mut attempts = 0;
    let (task_id, claim) = loop {
        let candidates: Vec<(String, Vec<String>)> = sqlx::query_as(&candidate_sql)
            .bind(plan_id)
            .bind(space_id)
            .bind(run_id)
            .fetch_all(&mut *tx)
            .await?;
        // Paths of tasks being worked on (live claim) or awaiting review: a
        // candidate touching the same files would collide with them.
        let active: Vec<Vec<String>> = sqlx::query_scalar(
            r#"SELECT t.paths FROM plan_task t
               LEFT JOIN plan_task_claim c ON c.task_id = t.id
               WHERE t.plan_id = $1
                 AND ((c.task_id IS NOT NULL AND c.lease_expires_at > now()) OR t.status = 'review')"#,
        )
        .bind(plan_id)
        .fetch_all(&mut *tx)
        .await?;
        let mut candidate: Option<String> = None;
        for (id, paths) in candidates {
            if active.iter().any(|a| overlaps(&paths, a)) {
                continue;
            }
            // Lock the row; skip it when another caller is claiming it.
            let locked: Option<String> =
                sqlx::query_scalar("SELECT id FROM plan_task WHERE id = $1 FOR UPDATE SKIP LOCKED")
                    .bind(&id)
                    .fetch_optional(&mut *tx)
                    .await?;
            if locked.is_some() {
                candidate = Some(id);
                break;
            }
        }
        let Some(task_id) = candidate else {
            tx.commit().await?;
            return Ok(None);
        };
        let upserted = sqlx::query_as::<_, TaskClaim>(
            r#"INSERT INTO plan_task_claim (task_id, plan_id, agent_run_id, lease_expires_at)
               VALUES ($1, $2, $3, now() + make_interval(secs => $4))
               ON CONFLICT (task_id) DO UPDATE SET
                 agent_run_id = EXCLUDED.agent_run_id,
                 claimed_at = now(),
                 lease_expires_at = EXCLUDED.lease_expires_at,
                 updated_at = now()
               WHERE plan_task_claim.lease_expires_at <= now()
               RETURNING task_id, plan_id, agent_run_id, claimed_at, lease_expires_at, updated_at, false AS expired"#,
        )
        .bind(&task_id)
        .bind(plan_id)
        .bind(run_id)
        .bind(lease_seconds as f64)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(claim) = upserted {
            break (task_id, claim);
        }
        // The unclaimed check ran on a snapshot that predates a claim another
        // caller committed before we locked the row. READ COMMITTED gives the
        // next statement a fresh snapshot, so re-select instead of failing.
        attempts += 1;
        if attempts >= 5 {
            return Err(AppError::Conflict(
                "task claim changed; retry the request".into(),
            ));
        }
    };
    sqlx::query("UPDATE agent_run SET last_heartbeat_at = now() WHERE id = $1 AND plan_id = $2")
        .bind(run_id)
        .bind(plan_id)
        .execute(&mut *tx)
        .await?;
    board_events::notify_in_tx(&mut tx, plan_id).await?;
    let task = find_task_in_tx(&mut tx, user_id, plan_id, &task_id)
        .await?
        .ok_or_else(|| AppError::NotFound("Plan task".into()))?;
    tx.commit().await?;
    Ok(Some((claim, task)))
}
