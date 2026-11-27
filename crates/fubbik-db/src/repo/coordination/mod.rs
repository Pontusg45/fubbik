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

mod claims;
mod entries;
mod review;
mod runs;
mod stats;

pub use claims::*;
pub use entries::*;
pub use review::*;
pub use runs::*;
pub use stats::*;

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
