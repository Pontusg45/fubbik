//! `GET /api/agent-profiles` — read-only view of the `fubbik.toml`
//! `[agents.*]` profiles. Mounted under the `coordination` feature.

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};

use crate::AppState;
use crate::auth::CurrentUser;

#[derive(serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentProfile {
    pub name: String,
    pub command: String,
    pub description: Option<String>,
    pub strengths: Vec<String>,
    pub cost: u8,
    pub max_parallel: u32,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct AgentProfilesResponse {
    pub profiles: Vec<AgentProfile>,
}

#[utoipa::path(get, path = "/api/agent-profiles",
    responses((status = 200, body = AgentProfilesResponse)))]
pub async fn list_agent_profiles(
    State(state): State<AppState>,
    CurrentUser(_user): CurrentUser,
) -> Json<AgentProfilesResponse> {
    let profiles = state
        .agent_profiles
        .0
        .values()
        .map(|p| AgentProfile {
            name: p.name.clone(),
            command: p.command.clone(),
            description: p.description.clone(),
            strengths: p.strengths.clone(),
            cost: p.cost,
            max_parallel: p.max_parallel,
        })
        .collect();
    Json(AgentProfilesResponse { profiles })
}

pub fn router() -> Router<AppState> {
    Router::new().route("/api/agent-profiles", get(list_agent_profiles))
}
