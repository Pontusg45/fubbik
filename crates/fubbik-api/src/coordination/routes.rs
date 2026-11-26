use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use fubbik_db::repo::coordination::{AgentRun, CoordinationEntry, Escalation, ProfileStats};

use super::dto::{
    AckRunBody, ActiveBoardQuery, ActiveRunsResponse, AssignTaskBody, BoardQuery, BoardSnapshot,
    BoardStatsQuery, ClaimBody, ClaimNextBody, ClaimNextResponse, ClaimResponse, CreateEntryBody,
    JoinRunBody, ReviewTaskBody, TransitionTaskBody, TransitionTaskResponse,
};
use super::service;
use crate::AppState;
use crate::auth::CurrentUser;
use crate::error::ApiResult;
use crate::extract::{Json as ReqJson, Query};

#[utoipa::path(post, path = "/api/plans/{planId}/board/runs", request_body = JoinRunBody,
    params(("planId" = String, Path,)), responses((status = 200, body = AgentRun), (status = 404), (status = 409)))]
pub async fn join_board(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(plan_id): Path<String>,
    ReqJson(body): ReqJson<JoinRunBody>,
) -> ApiResult<Json<AgentRun>> {
    Ok(Json(
        service::join(&state.pool, &user.id, &plan_id, body).await?,
    ))
}

#[utoipa::path(get, path = "/api/plans/{planId}/board", params(("planId" = String, Path,), BoardQuery),
    responses((status = 200, body = BoardSnapshot), (status = 400), (status = 404)))]
pub async fn read_board(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(plan_id): Path<String>,
    Query(query): Query<BoardQuery>,
) -> ApiResult<Json<BoardSnapshot>> {
    Ok(Json(
        service::board(&state.pool, &user.id, &plan_id, query).await?,
    ))
}

#[utoipa::path(post, path = "/api/plans/{planId}/board/tasks/{taskId}/claim", request_body = ClaimBody,
    params(("planId" = String, Path,), ("taskId" = String, Path,)), responses((status = 200, body = ClaimResponse), (status = 400), (status = 404), (status = 409)))]
pub async fn claim_task(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path((plan_id, task_id)): Path<(String, String)>,
    ReqJson(body): ReqJson<ClaimBody>,
) -> ApiResult<Json<ClaimResponse>> {
    Ok(Json(
        service::mutate_claim(&state.pool, &user.id, &plan_id, &task_id, body).await?,
    ))
}

#[utoipa::path(post, path = "/api/plans/{planId}/board/tasks/{taskId}/transition", request_body = TransitionTaskBody,
    params(("planId" = String, Path,), ("taskId" = String, Path,)), responses((status = 200, body = TransitionTaskResponse), (status = 400), (status = 404), (status = 409)))]
pub async fn transition_task(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path((plan_id, task_id)): Path<(String, String)>,
    ReqJson(body): ReqJson<TransitionTaskBody>,
) -> ApiResult<Json<TransitionTaskResponse>> {
    Ok(Json(
        service::transition(&state.pool, &user.id, &plan_id, &task_id, body).await?,
    ))
}

#[utoipa::path(post, path = "/api/plans/{planId}/board/tasks/{taskId}/assign", request_body = AssignTaskBody,
    params(("planId" = String, Path,), ("taskId" = String, Path,)), responses((status = 200, body = TransitionTaskResponse), (status = 400), (status = 404), (status = 409)))]
pub async fn assign_task(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path((plan_id, task_id)): Path<(String, String)>,
    ReqJson(body): ReqJson<AssignTaskBody>,
) -> ApiResult<Json<TransitionTaskResponse>> {
    Ok(Json(
        service::assign(
            &state.pool,
            &state.agent_profiles,
            &user.id,
            &plan_id,
            &task_id,
            body,
        )
        .await?,
    ))
}

#[utoipa::path(post, path = "/api/plans/{planId}/board/tasks/{taskId}/review", request_body = ReviewTaskBody,
    params(("planId" = String, Path,), ("taskId" = String, Path,)), responses((status = 200, body = TransitionTaskResponse), (status = 400), (status = 404), (status = 409)))]
pub async fn review_task(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path((plan_id, task_id)): Path<(String, String)>,
    ReqJson(body): ReqJson<ReviewTaskBody>,
) -> ApiResult<Json<TransitionTaskResponse>> {
    Ok(Json(
        service::review(&state.pool, &user.id, &plan_id, &task_id, body).await?,
    ))
}

#[utoipa::path(post, path = "/api/plans/{planId}/board/entries", request_body = CreateEntryBody,
    params(("planId" = String, Path,)), responses((status = 200, body = CoordinationEntry), (status = 400), (status = 404), (status = 409)))]
pub async fn write_entry(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(plan_id): Path<String>,
    ReqJson(body): ReqJson<CreateEntryBody>,
) -> ApiResult<Json<CoordinationEntry>> {
    Ok(Json(
        service::write_entry(&state.pool, &user.id, &plan_id, body).await?,
    ))
}

#[utoipa::path(post, path = "/api/plans/{planId}/board/runs/{runId}/ack", request_body = AckRunBody,
    params(("planId" = String, Path,), ("runId" = String, Path,)), responses((status = 200, body = AgentRun), (status = 400), (status = 404)))]
pub async fn ack_board(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path((plan_id, run_id)): Path<(String, String)>,
    ReqJson(body): ReqJson<AckRunBody>,
) -> ApiResult<Json<AgentRun>> {
    Ok(Json(
        service::ack(&state.pool, &user.id, &plan_id, &run_id, body).await?,
    ))
}

#[utoipa::path(post, path = "/api/plans/{planId}/board/claim-next", request_body = ClaimNextBody,
    params(("planId" = String, Path,)), responses((status = 200, body = ClaimNextResponse), (status = 400), (status = 404), (status = 409)))]
pub async fn claim_next(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(plan_id): Path<String>,
    ReqJson(body): ReqJson<ClaimNextBody>,
) -> ApiResult<Json<ClaimNextResponse>> {
    Ok(Json(
        service::claim_next(&state.pool, &user.id, &plan_id, body).await?,
    ))
}

#[utoipa::path(get, path = "/api/board/active", params(ActiveBoardQuery),
    responses((status = 200, body = ActiveRunsResponse)))]
pub async fn active_runs(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Query(query): Query<ActiveBoardQuery>,
) -> ApiResult<Json<ActiveRunsResponse>> {
    Ok(Json(
        service::active_runs(&state.pool, &user.id, query.space_id.as_deref()).await?,
    ))
}

#[utoipa::path(get, path = "/api/board/escalations",
    responses((status = 200, body = Vec<Escalation>)))]
pub async fn escalations(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<Vec<Escalation>>> {
    Ok(Json(service::escalations(&state.pool, &user.id).await?))
}

#[utoipa::path(get, path = "/api/board/stats", params(BoardStatsQuery),
    responses((status = 200, body = Vec<ProfileStats>), (status = 400)))]
pub async fn board_stats(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Query(query): Query<BoardStatsQuery>,
) -> ApiResult<Json<Vec<ProfileStats>>> {
    Ok(Json(
        service::stats(&state.pool, &user.id, query.group_by.as_deref()).await?,
    ))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/plans/{planId}/board", get(read_board))
        .route("/api/board/active", get(active_runs))
        .route("/api/board/escalations", get(escalations))
        .route("/api/board/stats", get(board_stats))
        .route("/api/plans/{planId}/board/claim-next", post(claim_next))
        .route("/api/plans/{planId}/board/runs", post(join_board))
        .route(
            "/api/plans/{planId}/board/tasks/{taskId}/claim",
            post(claim_task),
        )
        .route(
            "/api/plans/{planId}/board/tasks/{taskId}/transition",
            post(transition_task),
        )
        .route(
            "/api/plans/{planId}/board/tasks/{taskId}/assign",
            post(assign_task),
        )
        .route(
            "/api/plans/{planId}/board/tasks/{taskId}/review",
            post(review_task),
        )
        .route("/api/plans/{planId}/board/entries", post(write_entry))
        .route(
            "/api/plans/{planId}/board/runs/{runId}/ack",
            post(ack_board),
        )
}
