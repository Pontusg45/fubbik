//! `GET /api/agent-profiles` — the `[agents.*]` profiles from `fubbik.toml`.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

fn app(pool: sqlx::PgPool, toml: &str) -> axum::Router {
    let config = fubbik_config::Config::from_toml_str(toml).unwrap();
    fubbik_api::router(fubbik_api::AppState {
        pool,
        implicit_dev_session: false,
        better_auth_secret: "test-secret".into(),
        ai: fubbik_ai::OllamaClient::new("http://127.0.0.1:1"),
        rate_limiter: Default::default(),
        features: config.features,
        agent_profiles: config.agents,
        background: Default::default(),
    })
}

async fn signup(app: axum::Router) -> String {
    let res = app
        .oneshot(
            Request::post("/api/auth/sign-up/email")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"email":"a@example.com","password":"hunter22","name":"A"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    res.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

const PROFILES: &str = "[agents.sonnet]\ncommand = \"claude {prompt_file}\"\nstrengths = [\"implement\"]\ncost = 2\nmax_parallel = 3\n\n[agents.human]\ndescription = \"the user\"\n";

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn lists_configured_profiles(pool: sqlx::PgPool) {
    let app = app(pool, PROFILES);
    let cookie = signup(app.clone()).await;

    let res = app
        .oneshot(
            Request::get("/api/agent-profiles")
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(res.status(), StatusCode::OK);
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let names: Vec<&str> = json["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["human", "sonnet"]);
    assert_eq!(json["profiles"][1]["maxParallel"], 3);
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn coordination_off_hides_route(pool: sqlx::PgPool) {
    let app = app(
        pool,
        &format!("[features]\ncoordination = false\n{PROFILES}"),
    );

    let res = app
        .oneshot(
            Request::get("/api/agent-profiles")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}
