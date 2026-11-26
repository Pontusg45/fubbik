//! Durable coordination for agents working against an existing Plan.
//!
//! The module owns reconnect identity, journal visibility/idempotency, and
//! leased task claims. Callers never assemble ownership checks or lease SQL.

use fubbik_core::error::{AppError, AppResult};
use fubbik_core::paths::overlaps;
use sqlx::types::Json;
use sqlx::{PgPool, Postgres, Transaction};

use crate::repo::board_events;
use crate::repo::plan::PlanTask;
use crate::timestamp::UtcTimestamp;

pub const ENTRY_KINDS: [&str; 8] = [
    "note", "question", "answer", "progress", "decision", "handoff", "artifact", "system",
];
pub const RUN_STATUSES: [&str; 3] = ["active", "finished", "abandoned"];
pub const TASK_STATUSES: [&str; 6] = [
    "pending",
    "in_progress",
    "review",
    "done",
    "skipped",
    "blocked",
];

/// Whether run `{caller}` may claim task `t`: it is the assignee, or the task
/// is unassigned (or assigned to a run that is no longer active) and the task's profile, if
/// any, is among the caller's capabilities. Config is deliberately not
/// consulted: a profile removed from `fubbik.toml` stays claimable by runs
/// that carry it. `{caller}` is replaced with a bind placeholder.
const ELIGIBLE_SQL: &str = r#"((t.assigned_run_id IS NOT NULL AND t.assigned_run_id = {caller})
    OR ((t.assigned_run_id IS NULL
         OR EXISTS (SELECT 1 FROM agent_run ar WHERE ar.id = t.assigned_run_id AND ar.status <> 'active'))
        AND (t.agent_profile IS NULL
             OR EXISTS (SELECT 1 FROM agent_run cr WHERE cr.id = {caller} AND jsonb_exists(cr.capabilities, t.agent_profile)))))"#;

fn eligible_sql(caller: &str) -> String {
    ELIGIBLE_SQL.replace("{caller}", caller)
}

/// Partial assignment: `None` leaves a field unchanged, `Some(None)` clears it.
#[derive(Debug, Clone, Default)]
pub struct Assignment {
    pub agent_profile: Option<Option<String>>,
    pub assignee_run_id: Option<Option<String>>,
}

#[derive(Debug, Clone, serde::Serialize, sqlx::FromRow, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentRun {
    pub id: String,
    pub plan_id: String,
    pub parent_run_id: Option<String>,
    pub handle: String,
    pub external_key: Option<String>,
    pub status: String,
    #[schema(value_type = Vec<String>)]
    pub capabilities: Json<Vec<String>>,
    #[schema(value_type = std::collections::HashMap<String, serde_json::Value>)]
    pub metadata: Json<serde_json::Value>,
    pub last_ack_sequence: i64,
    #[schema(value_type = chrono::NaiveDateTime)]
    pub last_heartbeat_at: UtcTimestamp,
    #[schema(value_type = chrono::NaiveDateTime)]
    pub created_at: UtcTimestamp,
    #[schema(value_type = chrono::NaiveDateTime)]
    pub updated_at: UtcTimestamp,
}

#[derive(Debug, Clone)]
pub struct JoinRun {
    pub handle: String,
    pub parent_run_id: Option<String>,
    pub external_key: Option<String>,
    pub capabilities: Vec<String>,
    pub metadata: serde_json::Value,
}

#[derive(Debug, Clone, serde::Serialize, sqlx::FromRow, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CoordinationEntry {
    pub id: String,
    pub sequence: i64,
    pub plan_id: String,
    pub task_id: Option<String>,
    pub author_run_id: String,
    pub recipient_run_id: Option<String>,
    pub reply_to_id: Option<String>,
    pub kind: String,
    pub body: String,
    #[schema(value_type = std::collections::HashMap<String, serde_json::Value>)]
    pub metadata: Json<serde_json::Value>,
    pub client_mutation_id: String,
    #[schema(value_type = chrono::NaiveDateTime)]
    pub created_at: UtcTimestamp,
}

#[derive(Debug, Clone)]
pub struct NewEntry {
    pub task_id: Option<String>,
    pub author_run_id: String,
    pub recipient_run_id: Option<String>,
    pub reply_to_id: Option<String>,
    pub kind: String,
    pub body: String,
    pub metadata: serde_json::Value,
    pub client_mutation_id: String,
}

#[derive(Debug, Clone, serde::Serialize, sqlx::FromRow, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TaskClaim {
    pub task_id: String,
    pub plan_id: String,
    pub agent_run_id: String,
    #[schema(value_type = chrono::NaiveDateTime)]
    pub claimed_at: UtcTimestamp,
    #[schema(value_type = chrono::NaiveDateTime)]
    pub lease_expires_at: UtcTimestamp,
    #[schema(value_type = chrono::NaiveDateTime)]
    pub updated_at: UtcTimestamp,
    pub expired: bool,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct BoardPlan {
    pub id: String,
    pub title: String,
    pub status: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct BoardTask {
    pub id: String,
    pub title: String,
    pub description: Option<String>,
    pub status: String,
    pub order: i32,
    pub space_id: Option<String>,
    pub depends_on: Vec<String>,
    pub agent_profile: Option<String>,
    pub assigned_run_id: Option<String>,
    pub paths: Vec<String>,
    pub metadata: Json<serde_json::Value>,
}

#[derive(Debug, Clone)]
pub struct BoardSnapshot {
    pub plan: BoardPlan,
    pub tasks: Vec<BoardTask>,
    pub runs: Vec<AgentRun>,
    pub claims: Vec<TaskClaim>,
    pub entries: Vec<CoordinationEntry>,
    pub next_sequence: i64,
    pub acknowledged_sequence: Option<i64>,
    pub has_more: bool,
}

const RUN_COLUMNS: &str = "id, plan_id, parent_run_id, handle, external_key, status, capabilities, metadata, last_ack_sequence, last_heartbeat_at, created_at, updated_at";
const RUN_COLUMNS_QUALIFIED: &str = "r.id, r.plan_id, r.parent_run_id, r.handle, r.external_key, r.status, r.capabilities, r.metadata, r.last_ack_sequence, r.last_heartbeat_at, r.created_at, r.updated_at";
const ENTRY_COLUMNS: &str = "id, sequence, plan_id, task_id, author_run_id, recipient_run_id, reply_to_id, kind, body, metadata, client_mutation_id, created_at";

async fn own_plan(pool: &PgPool, user_id: &str, plan_id: &str) -> AppResult<()> {
    let found: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM plan WHERE id = $1 AND user_id = $2")
            .bind(plan_id)
            .bind(user_id)
            .fetch_optional(pool)
            .await?;
    found
        .map(|_| ())
        .ok_or_else(|| AppError::NotFound("Plan".into()))
}

/// Reads the complete visible board from one repeatable-read transaction.
/// Ownership, direct-message visibility, task enrichment, and cursor
/// semantics stay behind this interface so callers cannot assemble a board
/// from different database moments.
pub async fn read_board(
    pool: &PgPool,
    user_id: &str,
    plan_id: &str,
    run_id: Option<&str>,
    after_sequence: i64,
    limit: i64,
) -> AppResult<BoardSnapshot> {
    if after_sequence < 0 {
        return Err(AppError::Validation(
            "afterSequence cannot be negative".into(),
        ));
    }
    if limit <= 0 {
        return Err(AppError::Validation("limit must be positive".into()));
    }
    let limit = limit.min(500);

    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let plan = sqlx::query_as::<_, BoardPlan>(
        "SELECT id, title, status FROM plan WHERE id = $1 AND user_id = $2",
    )
    .bind(plan_id)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::NotFound("Plan".into()))?;

    let run = match run_id {
        Some(id) => {
            let sql = format!("SELECT {RUN_COLUMNS} FROM agent_run WHERE id = $1 AND plan_id = $2");
            Some(
                sqlx::query_as::<_, AgentRun>(&sql)
                    .bind(id)
                    .bind(plan_id)
                    .fetch_optional(&mut *tx)
                    .await?
                    .ok_or_else(|| AppError::NotFound("Agent run".into()))?,
            )
        }
        None => None,
    };
    let tasks = sqlx::query_as::<_, BoardTask>(
        r#"SELECT t.id, t.title, t.description, t.status, t."order", t.space_id,
                  t.agent_profile, t.assigned_run_id, t.paths, t.metadata,
                  COALESCE(
                    array_agg(d.depends_on_task_id ORDER BY d.created_at, d.id)
                      FILTER (WHERE d.depends_on_task_id IS NOT NULL),
                    ARRAY[]::text[]
                  ) AS depends_on
           FROM plan_task t
           LEFT JOIN plan_task_dependency d ON d.task_id = t.id
           WHERE t.plan_id = $1
           GROUP BY t.id, t.title, t.description, t.status, t."order", t.space_id,
                    t.agent_profile, t.assigned_run_id, t.paths, t.metadata
           ORDER BY t."order" ASC, t.id ASC"#,
    )
    .bind(plan_id)
    .fetch_all(&mut *tx)
    .await?;
    let runs_sql = format!(
        "SELECT {RUN_COLUMNS} FROM agent_run WHERE plan_id = $1 ORDER BY created_at ASC, id ASC"
    );
    let runs = sqlx::query_as::<_, AgentRun>(&runs_sql)
        .bind(plan_id)
        .fetch_all(&mut *tx)
        .await?;
    let claims = sqlx::query_as::<_, TaskClaim>(
        "SELECT task_id, plan_id, agent_run_id, claimed_at, lease_expires_at, updated_at, lease_expires_at <= now() AS expired FROM plan_task_claim WHERE plan_id = $1 ORDER BY task_id",
    )
    .bind(plan_id)
    .fetch_all(&mut *tx)
    .await?;
    let entries_sql = format!(
        "SELECT {ENTRY_COLUMNS} FROM coordination_entry WHERE plan_id = $1 AND sequence > $2 AND ($3::text IS NULL OR recipient_run_id IS NULL OR author_run_id = $3 OR recipient_run_id = $3) ORDER BY sequence ASC LIMIT $4"
    );
    let mut entries = sqlx::query_as::<_, CoordinationEntry>(&entries_sql)
        .bind(plan_id)
        .bind(after_sequence)
        .bind(run_id)
        .bind(limit + 1)
        .fetch_all(&mut *tx)
        .await?;
    let has_more = entries.len() > limit as usize;
    if has_more {
        entries.truncate(limit as usize);
    }
    let global_max = sqlx::query_scalar::<_, i64>(
        "SELECT COALESCE(MAX(sequence), 0) FROM coordination_entry WHERE plan_id = $1",
    )
    .bind(plan_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;

    let next_sequence = if has_more {
        entries
            .last()
            .map(|entry| entry.sequence)
            .unwrap_or(after_sequence)
    } else {
        global_max.max(after_sequence)
    };
    Ok(BoardSnapshot {
        plan,
        tasks,
        runs,
        claims,
        entries,
        next_sequence,
        acknowledged_sequence: run.map(|value| value.last_ack_sequence),
        has_more,
    })
}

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
async fn revive_run(pool: &PgPool, run: AgentRun) -> AppResult<AgentRun> {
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
async fn touch_run(pool: &PgPool, plan_id: &str, run_id: &str) {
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

fn same_entry(existing: &CoordinationEntry, input: &NewEntry) -> bool {
    existing.task_id == input.task_id
        && existing.author_run_id == input.author_run_id
        && existing.recipient_run_id == input.recipient_run_id
        && existing.reply_to_id == input.reply_to_id
        && existing.kind == input.kind
        && existing.body == input.body.trim()
        && existing.metadata.0 == input.metadata
}

pub async fn append_entry(
    pool: &PgPool,
    user_id: &str,
    plan_id: &str,
    input: NewEntry,
) -> AppResult<CoordinationEntry> {
    if !ENTRY_KINDS.contains(&input.kind.as_str()) {
        return Err(AppError::Validation(format!(
            "Invalid coordination entry kind: {}",
            input.kind
        )));
    }
    if input.body.trim().is_empty() || input.client_mutation_id.trim().is_empty() {
        return Err(AppError::Validation(
            "Entry body and clientMutationId are required".into(),
        ));
    }
    if find_run(pool, user_id, plan_id, &input.author_run_id)
        .await?
        .is_none()
    {
        return Err(AppError::NotFound("Agent run".into()));
    }

    let existing_sql = format!(
        "SELECT {ENTRY_COLUMNS} FROM coordination_entry WHERE author_run_id = $1 AND client_mutation_id = $2"
    );
    if let Some(existing) = sqlx::query_as::<_, CoordinationEntry>(&existing_sql)
        .bind(&input.author_run_id)
        .bind(&input.client_mutation_id)
        .fetch_optional(pool)
        .await?
    {
        return if same_entry(&existing, &input) {
            Ok(existing)
        } else {
            Err(AppError::Conflict(
                "clientMutationId was reused with different entry content".into(),
            ))
        };
    }

    let id = crate::new_id();
    let insert = format!(
        "INSERT INTO coordination_entry (id, plan_id, task_id, author_run_id, recipient_run_id, reply_to_id, kind, body, metadata, client_mutation_id) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) RETURNING {ENTRY_COLUMNS}"
    );
    match sqlx::query_as::<_, CoordinationEntry>(&insert)
        .bind(id)
        .bind(plan_id)
        .bind(&input.task_id)
        .bind(&input.author_run_id)
        .bind(&input.recipient_run_id)
        .bind(&input.reply_to_id)
        .bind(&input.kind)
        .bind(input.body.trim())
        .bind(Json(input.metadata.clone()))
        .bind(&input.client_mutation_id)
        .fetch_one(pool)
        .await
    {
        Ok(row) => {
            touch_run(pool, plan_id, &input.author_run_id).await;
            board_events::notify(pool, plan_id).await;
            Ok(row)
        }
        Err(sqlx::Error::Database(e)) if e.is_foreign_key_violation() => {
            Err(AppError::NotFound("Coordination entry reference".into()))
        }
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            let existing = sqlx::query_as::<_, CoordinationEntry>(&existing_sql)
                .bind(&input.author_run_id)
                .bind(&input.client_mutation_id)
                .fetch_one(pool)
                .await?;
            if same_entry(&existing, &input) {
                Ok(existing)
            } else {
                Err(AppError::Conflict(
                    "clientMutationId was reused with different entry content".into(),
                ))
            }
        }
        Err(e) => Err(e.into()),
    }
}

pub async fn list_entries_after(
    pool: &PgPool,
    user_id: &str,
    plan_id: &str,
    run_id: Option<&str>,
    after_sequence: i64,
    limit: i64,
) -> AppResult<Vec<CoordinationEntry>> {
    own_plan(pool, user_id, plan_id).await?;
    if after_sequence < 0 {
        return Err(AppError::Validation(
            "afterSequence cannot be negative".into(),
        ));
    }
    if let Some(run) = run_id
        && find_run(pool, user_id, plan_id, run).await?.is_none()
    {
        return Err(AppError::NotFound("Agent run".into()));
    }
    let sql = format!(
        "SELECT {ENTRY_COLUMNS} FROM coordination_entry WHERE plan_id = $1 AND sequence > $2 AND ($3::text IS NULL OR recipient_run_id IS NULL OR author_run_id = $3 OR recipient_run_id = $3) ORDER BY sequence ASC LIMIT $4"
    );
    Ok(sqlx::query_as::<_, CoordinationEntry>(&sql)
        .bind(plan_id)
        .bind(after_sequence)
        .bind(run_id)
        .bind(limit)
        .fetch_all(pool)
        .await?)
}

pub async fn max_sequence(pool: &PgPool, user_id: &str, plan_id: &str) -> AppResult<i64> {
    own_plan(pool, user_id, plan_id).await?;
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT COALESCE(MAX(sequence), 0) FROM coordination_entry WHERE plan_id = $1",
    )
    .bind(plan_id)
    .fetch_one(pool)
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

#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ProfileStats {
    pub profile: String,
    pub runs: i64,
    pub finished: i64,
    pub abandoned: i64,
    pub avg_tokens: Option<f64>,
    pub approved: i64,
    pub changes_requested: i64,
}

/// Per-profile run counts, mean tokens (in + out, over runs that reported
/// them) and review verdicts across the user's plans. A run's profile is its
/// recorded outcome profile, else its first capability.
pub async fn profile_stats(pool: &PgPool, user_id: &str) -> AppResult<Vec<ProfileStats>> {
    Ok(sqlx::query_as::<_, ProfileStats>(
        r#"WITH run_stats AS (
               SELECT COALESCE(r.metadata->'outcome'->>'profile', r.capabilities->>0) AS profile,
                      count(*) AS runs,
                      count(*) FILTER (WHERE r.status = 'finished') AS finished,
                      count(*) FILTER (WHERE r.status = 'abandoned') AS abandoned,
                      (avg(COALESCE((r.metadata->'outcome'->>'tokensIn')::bigint, 0)
                          + COALESCE((r.metadata->'outcome'->>'tokensOut')::bigint, 0))
                          FILTER (WHERE jsonb_typeof(r.metadata->'outcome'->'tokensIn') = 'number' OR jsonb_typeof(r.metadata->'outcome'->'tokensOut') = 'number'))::float8 AS avg_tokens
               FROM agent_run r JOIN plan p ON p.id = r.plan_id
               WHERE p.user_id = $1
                 AND COALESCE(r.metadata->'outcome'->>'profile', r.capabilities->>0) NOT IN ('orchestrate', 'review')
               GROUP BY 1
           ), verdicts AS (
               SELECT e.metadata->>'profile' AS profile,
                      count(*) FILTER (WHERE e.metadata->>'verdict' = 'approved') AS approved,
                      count(*) FILTER (WHERE e.metadata->>'verdict' = 'changes_requested') AS changes_requested
               FROM coordination_entry e JOIN plan p ON p.id = e.plan_id
               WHERE p.user_id = $1 AND e.kind = 'decision'
                 AND e.metadata->>'operation' = 'task_review'
               GROUP BY 1
           )
           SELECT COALESCE(rs.profile, v.profile) AS profile,
                  COALESCE(rs.runs, 0) AS runs,
                  COALESCE(rs.finished, 0) AS finished,
                  COALESCE(rs.abandoned, 0) AS abandoned,
                  rs.avg_tokens,
                  COALESCE(v.approved, 0) AS approved,
                  COALESCE(v.changes_requested, 0) AS changes_requested
           FROM run_stats rs FULL OUTER JOIN verdicts v ON v.profile = rs.profile
           WHERE COALESCE(rs.profile, v.profile) IS NOT NULL
           ORDER BY 1"#,
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?)
}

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

async fn load_entry_in_tx(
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

fn same_transition_entry(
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

fn assignment_metadata(task_id: &str, assignment: &Assignment) -> serde_json::Value {
    let mut fields = serde_json::Map::new();
    if let Some(profile) = &assignment.agent_profile {
        fields.insert("agentProfile".into(), serde_json::json!(profile));
    }
    if let Some(run) = &assignment.assignee_run_id {
        fields.insert("assigneeRunId".into(), serde_json::json!(run));
    }
    serde_json::json!({ "operation": "task_assignment", "taskId": task_id, "assignment": fields })
}

fn assignment_body(assignment: &Assignment) -> String {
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

async fn find_task_in_tx(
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

/// Like [`read_board`], but when the caller has nothing new it blocks (up to
/// `wait`) until the board changes: a journal entry, a claim change, a task
/// transition, or a run status change. Returns the fresh snapshot on a wake-up
/// and the current one on timeout.
pub async fn read_board_waiting(
    pool: &PgPool,
    user_id: &str,
    plan_id: &str,
    run_id: Option<&str>,
    after_sequence: i64,
    limit: i64,
    wait: std::time::Duration,
) -> AppResult<BoardSnapshot> {
    // Reading the board with a run id counts as a heartbeat (and revives an
    // abandoned run), so a run that only polls is not reaped.
    if let Some(run_id) = run_id {
        own_plan(pool, user_id, plan_id).await?;
        touch_run(pool, plan_id, run_id).await;
    }
    if wait.is_zero() {
        return read_board(pool, user_id, plan_id, run_id, after_sequence, limit).await;
    }
    own_plan(pool, user_id, plan_id).await?;
    // Subscribe before reading so a change landing between the two is seen.
    let mut subscription = board_events::subscribe(pool);
    let snapshot = read_board(pool, user_id, plan_id, run_id, after_sequence, limit).await?;
    if !snapshot.entries.is_empty() {
        return Ok(snapshot);
    }
    let deadline = tokio::time::Instant::now() + wait;
    if !subscription.wait(plan_id, deadline).await {
        return Ok(snapshot);
    }
    read_board(pool, user_id, plan_id, run_id, after_sequence, limit).await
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
struct ActiveRunRow {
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

/// A directed question with no answer escalates to the human after this long.
pub const ESCALATE_AFTER_SECONDS: i64 = 15 * 60;

#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Escalation {
    pub plan_id: String,
    pub plan_title: String,
    pub entry: CoordinationEntry,
    pub age_seconds: i64,
}

#[derive(sqlx::FromRow)]
struct EscalationRow {
    plan_title: String,
    age_seconds: i64,
    #[sqlx(flatten)]
    entry: CoordinationEntry,
}

/// Unanswered `question` entries across the user's plans that need a human:
/// flagged with `metadata.escalate`, addressed to an abandoned run, or
/// addressed to a run and older than [`ESCALATE_AFTER_SECONDS`]. Oldest first.
pub async fn list_escalations(pool: &PgPool, user_id: &str) -> AppResult<Vec<Escalation>> {
    let rows = sqlx::query_as::<_, EscalationRow>(
        r#"SELECT p.title AS plan_title,
                  EXTRACT(EPOCH FROM (now() - q.created_at))::bigint AS age_seconds,
                  q.id, q.sequence, q.plan_id, q.task_id, q.author_run_id, q.recipient_run_id,
                  q.reply_to_id, q.kind, q.body, q.metadata, q.client_mutation_id, q.created_at
           FROM coordination_entry q
           JOIN plan p ON p.id = q.plan_id
           LEFT JOIN agent_run rr ON rr.id = q.recipient_run_id
           WHERE p.user_id = $1 AND q.kind = 'question'
             AND p.status NOT IN ('completed', 'archived')
             AND NOT EXISTS (SELECT 1 FROM coordination_entry a
                              WHERE a.reply_to_id = q.id AND a.kind = 'answer')
             AND (q.metadata->>'escalate' = 'true'
                  OR rr.status = 'abandoned'
                  OR (q.recipient_run_id IS NOT NULL
                      AND q.created_at < now() - make_interval(secs => $2::double precision)))
           ORDER BY q.created_at ASC, q.sequence ASC"#,
    )
    .bind(user_id)
    .bind(ESCALATE_AFTER_SECONDS as f64)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| Escalation {
            plan_id: row.entry.plan_id.clone(),
            plan_title: row.plan_title,
            entry: row.entry,
            age_seconds: row.age_seconds.max(0),
        })
        .collect())
}
