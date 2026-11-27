//! Agent runs: join/reconnect, heartbeat, acknowledgement cursors, reaping and the active-run view.

use super::*;

pub async fn find_run(
    pool: &PgPool,
    user_id: &str,
    plan_id: &str,
    run_id: &str,
) -> AppResult<Option<AgentRun>> {
    let sql = format!(
        "SELECT {RUN_COLUMNS} FROM agent_run r WHERE r.id = $1 AND r.plan_id = $2 AND EXISTS (SELECT 1 FROM plan p WHERE p.id = r.plan_id AND p.user_id = $3)"
    );
    Ok(sqlx::query_as::<_, AgentRun>(&sql)
        .bind(run_id)
        .bind(plan_id)
        .bind(user_id)
        .fetch_optional(pool)
        .await?)
}

pub async fn join_run(
    pool: &PgPool,
    user_id: &str,
    plan_id: &str,
    input: JoinRun,
) -> AppResult<AgentRun> {
    own_plan(pool, user_id, plan_id).await?;
    let handle = input.handle.trim();
    if handle.is_empty() {
        return Err(AppError::Validation("Agent handle is required".into()));
    }
    if let Some(parent) = &input.parent_run_id
        && find_run(pool, user_id, plan_id, parent).await?.is_none()
    {
        return Err(AppError::NotFound("Parent agent run".into()));
    }

    if let Some(key) = &input.external_key {
        let sql =
            format!("SELECT {RUN_COLUMNS} FROM agent_run WHERE plan_id = $1 AND external_key = $2");
        if let Some(existing) = sqlx::query_as::<_, AgentRun>(&sql)
            .bind(plan_id)
            .bind(key)
            .fetch_optional(pool)
            .await?
        {
            if existing.handle != handle || existing.parent_run_id != input.parent_run_id {
                return Err(AppError::Conflict(
                    "externalKey already belongs to a different agent identity".into(),
                ));
            }
            return revive_run(pool, existing).await;
        }
    }

    let id = crate::new_id();
    let insert = format!(
        "INSERT INTO agent_run (id, plan_id, parent_run_id, handle, external_key, capabilities, metadata) VALUES ($1,$2,$3,$4,$5,$6,$7) ON CONFLICT DO NOTHING RETURNING {RUN_COLUMNS}"
    );
    if let Some(created) = sqlx::query_as::<_, AgentRun>(&insert)
        .bind(&id)
        .bind(plan_id)
        .bind(&input.parent_run_id)
        .bind(handle)
        .bind(&input.external_key)
        .bind(Json(input.capabilities.clone()))
        .bind(Json(input.metadata.clone()))
        .fetch_optional(pool)
        .await?
    {
        return Ok(created);
    }

    let key = input
        .external_key
        .as_ref()
        .ok_or_else(|| AppError::Conflict("agent run could not be created".into()))?;
    let sql =
        format!("SELECT {RUN_COLUMNS} FROM agent_run WHERE plan_id = $1 AND external_key = $2");
    let existing = sqlx::query_as::<_, AgentRun>(&sql)
        .bind(plan_id)
        .bind(key)
        .fetch_one(pool)
        .await?;
    if existing.handle != handle || existing.parent_run_id != input.parent_run_id {
        return Err(AppError::Conflict(
            "externalKey already belongs to a different agent identity".into(),
        ));
    }
    revive_run(pool, existing).await
}

/// A reconnecting agent counts as a heartbeat, and flips a run the reaper
/// marked `abandoned` back to `active`. `finished` runs stay finished.
pub(super) async fn revive_run(pool: &PgPool, run: AgentRun) -> AppResult<AgentRun> {
    let sql = format!(
        "UPDATE agent_run SET last_heartbeat_at = now(), updated_at = now(), status = CASE WHEN status = 'abandoned' THEN 'active' ELSE status END WHERE id = $1 RETURNING {RUN_COLUMNS}"
    );
    let revived = sqlx::query_as::<_, AgentRun>(&sql)
        .bind(&run.id)
        .fetch_one(pool)
        .await?;
    if run.status == "abandoned" {
        board_events::notify(pool, &run.plan_id).await;
    }
    Ok(revived)
}

/// Records that `run_id` is alive (claim, renew, entry writes).
pub(super) async fn touch_run(pool: &PgPool, plan_id: &str, run_id: &str) {
    let _ = sqlx::query(
        "UPDATE agent_run SET last_heartbeat_at = now(),
             status = CASE WHEN status = 'abandoned' THEN 'active' ELSE status END
         WHERE id = $1 AND plan_id = $2",
    )
    .bind(run_id)
    .bind(plan_id)
    .execute(pool)
    .await;
}

pub async fn list_runs(pool: &PgPool, user_id: &str, plan_id: &str) -> AppResult<Vec<AgentRun>> {
    own_plan(pool, user_id, plan_id).await?;
    let sql = format!(
        "SELECT {RUN_COLUMNS} FROM agent_run WHERE plan_id = $1 ORDER BY created_at ASC, id ASC"
    );
    Ok(sqlx::query_as::<_, AgentRun>(&sql)
        .bind(plan_id)
        .fetch_all(pool)
        .await?)
}

/// How a dispatched run went; stored as `agent_run.metadata.outcome` when the
/// run is acked `finished` or `abandoned`.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunOutcome {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens_in: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens_out: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_sec: Option<i64>,
}

pub async fn ack_run(
    pool: &PgPool,
    user_id: &str,
    plan_id: &str,
    run_id: &str,
    through_sequence: i64,
    status: Option<&str>,
    outcome: Option<&RunOutcome>,
) -> AppResult<AgentRun> {
    if through_sequence < 0 || through_sequence > max_sequence(pool, user_id, plan_id).await? {
        return Err(AppError::Validation(
            "throughSequence is outside this board's journal".into(),
        ));
    }
    if let Some(value) = status
        && !RUN_STATUSES.contains(&value)
    {
        return Err(AppError::Validation(format!(
            "Invalid agent run status: {value}"
        )));
    }
    let sql = format!(
        "UPDATE agent_run r SET last_ack_sequence = GREATEST(r.last_ack_sequence, $4), status = CASE WHEN $5 IN ('finished', 'abandoned') AND r.status <> 'active' THEN r.status ELSE COALESCE($5, r.status) END, last_heartbeat_at = now(), updated_at = now(), metadata = CASE WHEN $5 IN ('finished', 'abandoned') AND r.status = 'active' AND $6::jsonb IS NOT NULL THEN jsonb_set(r.metadata, '{{outcome}}', $6::jsonb) ELSE r.metadata END FROM plan p WHERE r.id = $1 AND r.plan_id = $2 AND p.id = r.plan_id AND p.user_id = $3 RETURNING {RUN_COLUMNS_QUALIFIED}"
    );
    let outcome = outcome.map(|o| Json(serde_json::json!(o)));
    sqlx::query_as::<_, AgentRun>(&sql)
        .bind(run_id)
        .bind(plan_id)
        .bind(user_id)
        .bind(through_sequence)
        .bind(status)
        .bind(outcome)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| AppError::NotFound("Agent run".into()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReapedRun {
    pub run_id: String,
    pub plan_id: String,
    pub handle: String,
}

/// Marks `active` runs whose last heartbeat is older than `stale_after` and
/// that hold no live claim as `abandoned`, drops their expired claims, and
/// writes a `system` journal entry per run. Returns the runs it changed.
pub async fn reap_stale_runs(
    pool: &PgPool,
    stale_after: std::time::Duration,
) -> AppResult<Vec<ReapedRun>> {
    let mut tx = pool.begin().await?;
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        r#"UPDATE agent_run r SET status = 'abandoned', updated_at = now()
           WHERE r.status = 'active'
             AND r.last_heartbeat_at < now() - make_interval(secs => $1)
             AND NOT EXISTS (SELECT 1 FROM plan_task_claim c
                             WHERE c.agent_run_id = r.id AND c.lease_expires_at > now())
           RETURNING r.id, r.plan_id, r.handle"#,
    )
    .bind(stale_after.as_secs_f64())
    .fetch_all(&mut *tx)
    .await?;
    let mins = (stale_after.as_secs() / 60).max(1);
    let mut reaped = Vec::with_capacity(rows.len());
    for (run_id, plan_id, handle) in rows {
        sqlx::query(
            "DELETE FROM plan_task_claim WHERE agent_run_id = $1 AND lease_expires_at <= now()",
        )
        .bind(&run_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO coordination_entry (id, plan_id, author_run_id, kind, body, metadata, client_mutation_id) VALUES ($1, $2, $3, 'system', $4, $5, $6)",
        )
        .bind(crate::new_id())
        .bind(&plan_id)
        .bind(&run_id)
        .bind(format!(
            "Run {handle} went silent (no heartbeat for {mins} min); marked abandoned and claims released"
        ))
        .bind(Json(serde_json::json!({ "operation": "reap_stale_run", "runId": run_id })))
        .bind(format!("reaper-{}", crate::new_id()))
        .execute(&mut *tx)
        .await?;
        board_events::notify_in_tx(&mut tx, &plan_id).await?;
        reaped.push(ReapedRun {
            run_id,
            plan_id,
            handle,
        });
    }
    tx.commit().await?;
    Ok(reaped)
}

#[derive(Debug, Clone, serde::Serialize, sqlx::FromRow, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ActiveClaim {
    pub task_id: String,
    pub task_title: String,
    #[schema(value_type = chrono::NaiveDateTime)]
    pub lease_expires_at: UtcTimestamp,
}

#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ActiveRun {
    pub run_id: String,
    pub handle: String,
    pub parent_run_id: Option<String>,
    pub plan_id: String,
    pub plan_title: String,
    pub space_id: Option<String>,
    #[schema(value_type = chrono::NaiveDateTime)]
    pub last_heartbeat_at: UtcTimestamp,
    pub claims: Vec<ActiveClaim>,
    /// `question` entries this run wrote that nobody has replied to yet.
    pub questions_asked: i64,
    /// Unanswered `question` entries addressed to this run.
    pub questions_awaiting_answer: i64,
}

#[derive(sqlx::FromRow)]
pub(super) struct ActiveRunRow {
    run_id: String,
    handle: String,
    parent_run_id: Option<String>,
    plan_id: String,
    plan_title: String,
    space_id: Option<String>,
    last_heartbeat_at: UtcTimestamp,
    questions_asked: i64,
    questions_awaiting_answer: i64,
}

/// Active runs across all of the user's plans (optionally one space), with
/// their live claims and unanswered-question counts.
pub async fn list_active_runs(
    pool: &PgPool,
    user_id: &str,
    space_id: Option<&str>,
) -> AppResult<Vec<ActiveRun>> {
    let rows = sqlx::query_as::<_, ActiveRunRow>(
        r#"SELECT r.id AS run_id, r.handle, r.parent_run_id, r.plan_id, p.title AS plan_title,
                  p.space_id, r.last_heartbeat_at AS "last_heartbeat_at",
                  (SELECT count(*) FROM coordination_entry q
                    WHERE q.author_run_id = r.id AND q.kind = 'question'
                      AND NOT EXISTS (SELECT 1 FROM coordination_entry a WHERE a.reply_to_id = q.id)) AS questions_asked,
                  (SELECT count(*) FROM coordination_entry q
                    WHERE q.recipient_run_id = r.id AND q.kind = 'question'
                      AND NOT EXISTS (SELECT 1 FROM coordination_entry a WHERE a.reply_to_id = q.id)) AS questions_awaiting_answer
           FROM agent_run r
           JOIN plan p ON p.id = r.plan_id
           WHERE r.status = 'active' AND p.user_id = $1
             AND ($2::text IS NULL OR p.space_id = $2)
           ORDER BY r.last_heartbeat_at DESC, r.id ASC"#,
    )
    .bind(user_id)
    .bind(space_id)
    .fetch_all(pool)
    .await?;
    let run_ids: Vec<String> = rows.iter().map(|row| row.run_id.clone()).collect();
    let claims: Vec<(String, String, String, UtcTimestamp)> = sqlx::query_as(
        r#"SELECT c.agent_run_id, c.task_id, t.title, c.lease_expires_at
           FROM plan_task_claim c JOIN plan_task t ON t.id = c.task_id
           WHERE c.agent_run_id = ANY($1) AND c.lease_expires_at > now()
           ORDER BY c.claimed_at ASC, c.task_id ASC"#,
    )
    .bind(&run_ids)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let claims = claims
                .iter()
                .filter(|(run, ..)| *run == row.run_id)
                .map(|(_, task_id, title, lease)| ActiveClaim {
                    task_id: task_id.clone(),
                    task_title: title.clone(),
                    lease_expires_at: *lease,
                })
                .collect();
            ActiveRun {
                run_id: row.run_id,
                handle: row.handle,
                parent_run_id: row.parent_run_id,
                plan_id: row.plan_id,
                plan_title: row.plan_title,
                space_id: row.space_id,
                last_heartbeat_at: row.last_heartbeat_at,
                claims,
                questions_asked: row.questions_asked,
                questions_awaiting_answer: row.questions_awaiting_answer,
            }
        })
        .collect())
}
