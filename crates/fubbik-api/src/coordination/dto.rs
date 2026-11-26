use fubbik_db::repo::coordination::{ActiveRun, AgentRun, CoordinationEntry, TaskClaim};

#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct JoinRunBody {
    pub handle: String,
    pub parent_run_id: Option<String>,
    pub external_key: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default = "empty_object")]
    pub metadata: serde_json::Value,
}

fn empty_object() -> serde_json::Value {
    serde_json::json!({})
}

#[derive(Debug, Default, serde::Deserialize, utoipa::IntoParams)]
#[serde(rename_all = "camelCase")]
pub struct BoardQuery {
    pub run_id: Option<String>,
    pub after_sequence: Option<i64>,
    pub limit: Option<i64>,
    /// Long-poll: when nothing is new after `afterSequence`, block up to this
    /// many seconds (max 50) until the board changes.
    pub wait_seconds: Option<i64>,
}

pub const MAX_WAIT_SECONDS: i64 = 50;

#[derive(Debug, Default, serde::Deserialize, utoipa::IntoParams)]
#[serde(rename_all = "camelCase")]
pub struct ActiveBoardQuery {
    pub space_id: Option<String>,
}

#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ActiveRunsResponse {
    pub runs: Vec<ActiveRun>,
}

#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClaimNextBody {
    pub run_id: String,
    pub lease_seconds: Option<i64>,
    /// Only claim tasks for this space or with no space.
    pub space_id: Option<String>,
}

/// `claim` and `task` are both null when no task is ready.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClaimNextResponse {
    pub claim: Option<TaskClaim>,
    pub task: Option<fubbik_db::repo::plan::PlanTask>,
}

#[derive(Debug, Clone, Copy, serde::Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ClaimAction {
    Claim,
    Renew,
    Release,
}

#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClaimBody {
    pub run_id: String,
    pub action: ClaimAction,
    pub lease_seconds: Option<i64>,
}

#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClaimResponse {
    pub action: String,
    pub claim: Option<TaskClaim>,
}

#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TransitionTaskBody {
    pub run_id: String,
    pub status: String,
    pub note: Option<String>,
    pub client_mutation_id: String,
}

/// Body of `POST .../board/tasks/{taskId}/assign`. For `agentProfile` and
/// `assigneeRunId`: absent leaves the field unchanged, `null` clears it.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AssignTaskBody {
    /// The run making the assignment (the orchestrator).
    pub run_id: String,
    #[serde(default, deserialize_with = "crate::plans::dto::deserialize_some")]
    #[schema(value_type = Option<String>)]
    pub agent_profile: Option<Option<String>>,
    #[serde(default, deserialize_with = "crate::plans::dto::deserialize_some")]
    #[schema(value_type = Option<String>)]
    pub assignee_run_id: Option<Option<String>>,
    pub client_mutation_id: String,
}

#[derive(Debug, Clone, Copy, serde::Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Approve,
    ChangesRequested,
}

/// Body of `POST .../board/tasks/{taskId}/review`.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReviewTaskBody {
    /// The reviewing run: needs `review`/`orchestrate` capability or must be
    /// the parent of the worker run that moved the task to review.
    pub run_id: String,
    pub verdict: ReviewVerdict,
    pub note: Option<String>,
    pub client_mutation_id: String,
}

#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TransitionTaskResponse {
    pub task: fubbik_db::repo::plan::PlanTask,
    pub entry: CoordinationEntry,
}

#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[schema(as = CoordinationCreateEntryBody)]
#[serde(rename_all = "camelCase")]
pub struct CreateEntryBody {
    pub run_id: String,
    pub recipient_run_id: Option<String>,
    pub task_id: Option<String>,
    pub reply_to_id: Option<String>,
    pub kind: String,
    pub body: String,
    #[serde(default = "empty_object")]
    pub metadata: serde_json::Value,
    pub client_mutation_id: String,
}

#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AckRunBody {
    pub through_sequence: i64,
    pub status: Option<String>,
    /// Recorded only when `status` is `finished` or `abandoned`.
    pub outcome: Option<fubbik_db::repo::coordination::RunOutcome>,
}

#[derive(Debug, Default, serde::Deserialize, utoipa::IntoParams)]
#[serde(rename_all = "camelCase")]
pub struct BoardStatsQuery {
    /// Only `profile` is supported (the default).
    pub group_by: Option<String>,
}

#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BoardPlan {
    pub id: String,
    pub title: String,
    pub status: String,
}

#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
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
    #[schema(value_type = std::collections::HashMap<String, serde_json::Value>)]
    pub metadata: sqlx::types::Json<serde_json::Value>,
}

#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BoardCursor {
    pub next_sequence: i64,
    pub acknowledged_sequence: Option<i64>,
    pub has_more: bool,
}

#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BoardSnapshot {
    pub plan: BoardPlan,
    pub tasks: Vec<BoardTask>,
    pub runs: Vec<AgentRun>,
    pub claims: Vec<TaskClaim>,
    pub entries: Vec<CoordinationEntry>,
    pub cursor: BoardCursor,
}
