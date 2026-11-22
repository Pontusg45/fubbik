//! Branch-bound knowledge overlays: a feature bound to (space, branch) is read
//! and written through when a request carries `X-Fubbik-Branch`.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

fn state(pool: sqlx::PgPool) -> fubbik_api::AppState {
    fubbik_api::AppState {
        pool,
        implicit_dev_session: false,
        better_auth_secret: "test-secret".into(),
        ai: fubbik_ai::OllamaClient::new("http://127.0.0.1:1"),
        rate_limiter: Default::default(),
        features: Default::default(),
        agent_profiles: Default::default(),
        background: Default::default(),
    }
}

async fn signup(app: axum::Router) -> String {
    let res = app
        .oneshot(
            Request::post("/api/auth/sign-up/email")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"email":"a@b.test","password":"hunter22","name":"Alice"}"#,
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

async fn call(
    app: &axum::Router,
    cookie: &str,
    method: &str,
    path: &str,
    branch: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header("cookie", cookie)
        .header("content-type", "application/json");
    if let Some(b) = branch {
        req = req.header("x-fubbik-branch", b);
    }
    let res = app
        .clone()
        .oneshot(
            req.body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

struct Fixture {
    app: axum::Router,
    cookie: String,
    chunk: String,
    feature: String,
}

/// A chunk in space S and a feature bound to (S, "feat/x").
async fn fixture(app: axum::Router) -> Fixture {
    let cookie = signup(app.clone()).await;
    let (s, space) = call(
        &app,
        &cookie,
        "POST",
        "/api/spaces",
        None,
        Some(json!({"name":"repo"})),
    )
    .await;
    assert!(s.is_success(), "{space}");
    let space_id = space["id"].as_str().unwrap().to_string();
    let (s, chunk) = call(
        &app,
        &cookie,
        "POST",
        "/api/chunks",
        None,
        Some(json!({"title":"Base","content":"base content","spaceIds":[space_id]})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{chunk}");
    let (s, feature) = call(
        &app,
        &cookie,
        "POST",
        "/api/features",
        None,
        Some(json!({"name":"branch: feat/x","branch":"feat/x","boundSpaceId":space_id})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{feature}");
    assert_eq!(feature["branch"], "feat/x");
    Fixture {
        chunk: chunk["id"].as_str().unwrap().into(),
        feature: feature["id"].as_str().unwrap().into(),
        app,
        cookie,
    }
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn branch_patch_writes_a_delta_and_leaves_the_base_chunk(pool: sqlx::PgPool) {
    let f = fixture(fubbik_api::router(state(pool.clone()))).await;
    let path = format!("/api/chunks/{}", f.chunk);

    let (s, body) = call(
        &f.app,
        &f.cookie,
        "PATCH",
        &path,
        Some("feat/x"),
        Some(json!({"content":"branch content","expectedVersion":1})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(body["content"], "branch content");
    assert_eq!(body["writtenToFeature"]["id"], f.feature);

    // A second branch write merges into the same delta.
    call(
        &f.app,
        &f.cookie,
        "PATCH",
        &path,
        Some("feat/x"),
        Some(json!({"title":"Branch title"})),
    )
    .await;

    let (_, base) = call(&f.app, &f.cookie, "GET", &path, None, None).await;
    assert_eq!(base["chunk"]["content"], "base content");
    assert_eq!(base["chunk"]["title"], "Base");
    assert_eq!(base["version"], 1, "base chunk got no new version");

    let (_, on_branch) = call(&f.app, &f.cookie, "GET", &path, Some("feat/x"), None).await;
    assert_eq!(on_branch["chunk"]["content"], "branch content");
    assert_eq!(on_branch["chunk"]["title"], "Branch title");
    assert_eq!(on_branch["_appliedFeatures"], json!([f.feature]));

    let (_, other) = call(&f.app, &f.cookie, "GET", &path, Some("other"), None).await;
    assert_eq!(other["chunk"]["content"], "base content");
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn branch_context_applies_the_overlay_and_without_header_is_unchanged(pool: sqlx::PgPool) {
    let f = fixture(fubbik_api::router(state(pool))).await;
    call(
        &f.app,
        &f.cookie,
        "PATCH",
        &format!("/api/chunks/{}", f.chunk),
        Some("feat/x"),
        Some(json!({"content":"branch content"})),
    )
    .await;
    let (_, base) = call(
        &f.app,
        &f.cookie,
        "GET",
        "/api/context/about?q=Base",
        None,
        None,
    )
    .await;
    let (_, branch) = call(
        &f.app,
        &f.cookie,
        "GET",
        "/api/context/about?q=Base",
        Some("feat/x"),
        None,
    )
    .await;
    assert!(base.to_string().contains("base content"), "{base}");
    assert!(!base.to_string().contains("branch content"));
    assert!(branch.to_string().contains("branch content"), "{branch}");
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn no_header_or_unbound_branch_writes_the_base_chunk(pool: sqlx::PgPool) {
    let f = fixture(fubbik_api::router(state(pool))).await;
    let path = format!("/api/chunks/{}", f.chunk);
    let (s, body) = call(
        &f.app,
        &f.cookie,
        "PATCH",
        &path,
        None,
        Some(json!({"content":"v2"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.get("writtenToFeature").is_none());
    let (_, body) = call(
        &f.app,
        &f.cookie,
        "PATCH",
        &path,
        Some("unbound"),
        Some(json!({"content":"v3"})),
    )
    .await;
    assert!(body.get("writtenToFeature").is_none());
    let (_, got) = call(&f.app, &f.cookie, "GET", &path, None, None).await;
    assert_eq!(got["chunk"]["content"], "v3");
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn branch_write_validates_fields_and_expected_version(pool: sqlx::PgPool) {
    let f = fixture(fubbik_api::router(state(pool))).await;
    let path = format!("/api/chunks/{}", f.chunk);
    let (s, _) = call(
        &f.app,
        &f.cookie,
        "PATCH",
        &path,
        Some("feat/x"),
        Some(json!({"tags":["a"]})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = call(
        &f.app,
        &f.cookie,
        "PATCH",
        &path,
        Some("feat/x"),
        Some(json!({"content":"x","expectedVersion":9})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn duplicate_binding_conflicts_and_list_filters_by_branch(pool: sqlx::PgPool) {
    let f = fixture(fubbik_api::router(state(pool))).await;
    let (_, detail) = call(
        &f.app,
        &f.cookie,
        "GET",
        &format!("/api/features/{}", f.feature),
        None,
        None,
    )
    .await;
    let space_id = detail["feature"]["boundSpaceId"]
        .as_str()
        .unwrap()
        .to_string();
    let (s, _) = call(
        &f.app,
        &f.cookie,
        "POST",
        "/api/features",
        None,
        Some(json!({"name":"dup","branch":"feat/x","boundSpaceId":space_id})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = call(
        &f.app,
        &f.cookie,
        "POST",
        "/api/features",
        None,
        Some(json!({"name":"half","branch":"feat/y"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (_, list) = call(
        &f.app,
        &f.cookie,
        "GET",
        "/api/features?branch=feat/x",
        None,
        None,
    )
    .await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    let (_, none) = call(
        &f.app,
        &f.cookie,
        "GET",
        "/api/features?branch=nope",
        None,
        None,
    )
    .await;
    assert_eq!(none.as_array().unwrap().len(), 0);
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn overlays_switch_off_ignores_the_branch_header(pool: sqlx::PgPool) {
    let f = fixture(fubbik_api::router(state(pool.clone()))).await;
    let features = fubbik_config::Config::from_toml_str("[features]\noverlays = false\n")
        .unwrap()
        .features;
    let off = fubbik_api::router(fubbik_api::AppState {
        features,
        agent_profiles: Default::default(),
        ..state(pool)
    });
    let path = format!("/api/chunks/{}", f.chunk);
    let (s, body) = call(
        &off,
        &f.cookie,
        "PATCH",
        &path,
        Some("feat/x"),
        Some(json!({"content":"direct"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.get("writtenToFeature").is_none());
    let (_, got) = call(&off, &f.cookie, "GET", &path, Some("feat/x"), None).await;
    assert_eq!(got["chunk"]["content"], "direct");
}

/// Concurrent branch PATCHes on different fields must both survive (the delta
/// read-merge-upsert is serialized), and each write bumps the branch version.
#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn concurrent_branch_patches_keep_every_field(pool: sqlx::PgPool) {
    // Given a bound overlay
    let f = fixture(fubbik_api::router(state(pool))).await;
    let path = format!("/api/chunks/{}", f.chunk);
    // When many concurrent writes each set a different field
    let fields = [
        json!({"title":"T"}),
        json!({"content":"C"}),
        json!({"rationale":"R"}),
        json!({"consequences":"Q"}),
        json!({"type":"guide"}),
        json!({"summary":"S"}),
    ];
    let mut set = tokio::task::JoinSet::new();
    for body in fields.iter().cloned() {
        let (app, cookie, path) = (f.app.clone(), f.cookie.clone(), path.clone());
        set.spawn(
            async move { call(&app, &cookie, "PATCH", &path, Some("feat/x"), Some(body)).await },
        );
    }
    let mut results = Vec::new();
    while let Some(r) = set.join_next().await {
        results.push(r.unwrap());
    }
    for (s, body) in &results {
        assert_eq!(*s, StatusCode::OK, "{body}");
    }
    // Then no field was lost, and the branch version counted every write
    let (_, got) = call(&f.app, &f.cookie, "GET", &path, Some("feat/x"), None).await;
    assert_eq!(got["chunk"]["title"], "T");
    assert_eq!(got["chunk"]["content"], "C");
    assert_eq!(got["chunk"]["rationale"], "R");
    assert_eq!(got["chunk"]["consequences"], "Q");
    assert_eq!(got["chunk"]["type"], "guide");
    assert_eq!(got["chunk"]["summary"], "S");
    assert_eq!(got["version"], 1 + fields.len() as i64);
}

/// `expectedVersion` on a branch is checked against the branch version that
/// `GET` reports, which moves on every overlay write.
#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn branch_expected_version_tracks_overlay_writes(pool: sqlx::PgPool) {
    // Given a first branch write that read version 1
    let f = fixture(fubbik_api::router(state(pool))).await;
    let path = format!("/api/chunks/{}", f.chunk);
    let (s, _) = call(
        &f.app,
        &f.cookie,
        "PATCH",
        &path,
        Some("feat/x"),
        Some(json!({"title":"one","expectedVersion":1})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    // When a second writer still holds version 1
    let (stale, _) = call(
        &f.app,
        &f.cookie,
        "PATCH",
        &path,
        Some("feat/x"),
        Some(json!({"title":"two","expectedVersion":1})),
    )
    .await;
    // Then it conflicts, and the version GET reports is accepted
    assert_eq!(stale, StatusCode::CONFLICT);
    let (_, got) = call(&f.app, &f.cookie, "GET", &path, Some("feat/x"), None).await;
    assert_eq!(got["version"], 2);
    let (s, _) = call(
        &f.app,
        &f.cookie,
        "PATCH",
        &path,
        Some("feat/x"),
        Some(json!({"title":"two","expectedVersion":2})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
}

/// A PATCH that changes status and binding together is atomic: when the
/// binding conflicts, the status change is rolled back too.
#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn feature_update_with_conflicting_binding_leaves_status_unchanged(pool: sqlx::PgPool) {
    // Given an open overlay on (space, feat/x) and a second, unbound feature
    let f = fixture(fubbik_api::router(state(pool))).await;
    let (_, detail) = call(
        &f.app,
        &f.cookie,
        "GET",
        &format!("/api/features/{}", f.feature),
        None,
        None,
    )
    .await;
    let space_id = detail["feature"]["boundSpaceId"]
        .as_str()
        .unwrap()
        .to_string();
    let (s, other) = call(
        &f.app,
        &f.cookie,
        "POST",
        "/api/features",
        None,
        Some(json!({"name":"other"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{other}");
    let other_id = other["id"].as_str().unwrap().to_string();
    // When it is activated and bound to the taken (space, branch) in one PATCH
    let (s, _) = call(
        &f.app,
        &f.cookie,
        "PATCH",
        &format!("/api/features/{other_id}"),
        None,
        Some(json!({"status":"active","branch":"feat/x","boundSpaceId":space_id})),
    )
    .await;
    // Then it conflicts and the status stays as it was
    assert_eq!(s, StatusCode::CONFLICT);
    let (_, after) = call(
        &f.app,
        &f.cookie,
        "GET",
        &format!("/api/features/{other_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(after["feature"]["status"], other["status"]);
}
