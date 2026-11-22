//! Proves the axum extractor accepts better-auth's HMAC-signed session
//! cookie alongside Rust's own `fubbik_session` — see
//! `fubbik_api::auth::session::CurrentUser` and
//! `fubbik_api::auth::better_auth_cookie::verify`.
//!
//! The session row always holds the RAW token (`WHERE s.token = $1`); the
//! cookie better-auth actually sends carries `${rawToken}.${signature}`.
//! `TOKEN`/`SIG`/`SECRET` below are the exact fixture better-auth's own
//! signer would produce, reused from `better_auth_cookie`'s unit tests.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use fubbik_api::AppState;
use http_body_util::BodyExt;
use sqlx::PgPool;
use tower::ServiceExt;

const SECRET: &str = "test-secret-value-at-least-32-chars-long-000000";
const TOKEN: &str = "AbCdEfGhIjKlMnOpQrStUvWxYz012345";
const SIG: &str = "OyhRBnvMlgxzHjKlrRsQqjXwtDV99cAmrGDWxOTAkzU=";

// SIG contains neither `+` nor `/`, so it decodes identically under STANDARD and
// URL_SAFE base64 - it cannot prove which engine `better_auth_cookie::verify` actually
// uses. This second fixture (a real HMAC-SHA256, standard-base64-encoded, reused from
// `better_auth_cookie`'s unit tests) does: its signature contains both.
const TOKEN2: &str = "OhbVrpoiVgRV5IfLBcbfnoGMbJmTPSIA";
const SIG2: &str = "Pi3J0fsd+AmVxEWC6E0wD4ogSLZbc38P/WBMT/6Fwts=";

async fn seed_user(pool: &PgPool, email: &str) -> String {
    let user = fubbik_db::repo::user::create(pool, email, "Test User", None)
        .await
        .unwrap();
    user.id
}

/// Inserts a session row holding the RAW token directly — bypassing
/// `fubbik_db::repo::session::create`, which generates its own random
/// token and can't be pinned to the fixture value the signed cookie must
/// match.
async fn seed_session(pool: &PgPool, user_id: &str, token: &str) {
    let id = fubbik_db::new_id();
    sqlx::query!(
        r#"INSERT INTO session (id, token, user_id, expires_at, created_at, updated_at)
           VALUES ($1, $2, $3, now() + interval '1 day', now(), now())"#,
        id,
        token,
        user_id,
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn test_app_with_secret(pool: PgPool, secret: &str) -> axum::Router {
    fubbik_api::router(AppState {
        pool,
        implicit_dev_session: false,
        better_auth_secret: secret.to_string(),
        ai: fubbik_ai::OllamaClient::new("http://127.0.0.1:1"),
        rate_limiter: Default::default(),
        features: Default::default(),
        agent_profiles: Default::default(),
        background: Default::default(),
    })
}

async fn get_with_cookie(app: &axum::Router, path: &str, cookie: &str) -> axum::response::Response {
    app.clone()
        .oneshot(
            Request::get(path)
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn post_with_cookie(
    app: &axum::Router,
    path: &str,
    cookie: &str,
) -> axum::response::Response {
    app.clone()
        .oneshot(
            Request::post(path)
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn a_better_auth_cookie_authenticates(pool: PgPool) {
    // Given
    let user_id = seed_user(&pool, "a@b.test").await;
    // The session row holds the RAW token; the cookie carries token.signature.
    seed_session(&pool, &user_id, TOKEN).await;
    let app = test_app_with_secret(pool.clone(), SECRET).await;

    // When
    let res = get_with_cookie(
        &app,
        "/api/chunks",
        &format!("better-auth.session_token={TOKEN}.{SIG}"),
    )
    .await;
    // Then
    assert_eq!(
        res.status(),
        StatusCode::OK,
        "a validly-signed better-auth cookie must authenticate"
    );
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn a_better_auth_cookie_with_reserved_base64_chars_authenticates(pool: PgPool) {
    // Given
    // Regression test for the base64 engine choice at better_auth_cookie.rs:24: unlike
    // SIG above, SIG2's signature contains `+` and `/`, which are outside the URL_SAFE
    // alphabet - only the STANDARD engine decodes it.
    let user_id = seed_user(&pool, "a@b.test").await;
    seed_session(&pool, &user_id, TOKEN2).await;
    let app = test_app_with_secret(pool.clone(), SECRET).await;

    // When
    let res = get_with_cookie(
        &app,
        "/api/chunks",
        &format!("better-auth.session_token={TOKEN2}.{SIG2}"),
    )
    .await;
    // Then
    assert_eq!(
        res.status(),
        StatusCode::OK,
        "a validly-signed better-auth cookie with reserved base64url characters in its \
         signature must authenticate"
    );
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn a_forged_signature_is_rejected_end_to_end(pool: PgPool) {
    // Given
    let user_id = seed_user(&pool, "a@b.test").await;
    seed_session(&pool, &user_id, TOKEN).await;
    let app = test_app_with_secret(pool.clone(), SECRET).await;

    // When
    let res = get_with_cookie(
        &app,
        "/api/chunks",
        &format!("better-auth.session_token={TOKEN}.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
    )
    .await;
    // Then
    assert_eq!(
        res.status(),
        StatusCode::UNAUTHORIZED,
        "an unsigned or forged token must not reach the database"
    );
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn the_secure_prefixed_cookie_name_is_accepted(pool: PgPool) {
    // Given
    let user_id = seed_user(&pool, "a@b.test").await;
    seed_session(&pool, &user_id, TOKEN).await;
    let app = test_app_with_secret(pool.clone(), SECRET).await;

    // When
    let res = get_with_cookie(
        &app,
        "/api/chunks",
        &format!("__Secure-better-auth.session_token={TOKEN}.{SIG}"),
    )
    .await;
    // Then
    assert_eq!(
        res.status(),
        StatusCode::OK,
        "HTTPS deployments get the __Secure- prefix"
    );
}

async fn json_body(response: axum::response::Response) -> serde_json::Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

/// Sanity check on top of the bare 200s above: the resolved user really is
/// the one the session row points at, not e.g. the dev-session fallback
/// masking a broken lookup.
#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn a_better_auth_cookie_resolves_the_owning_user(pool: PgPool) {
    // Given
    let user_id = seed_user(&pool, "owner@b.test").await;
    seed_session(&pool, &user_id, TOKEN).await;
    let app = test_app_with_secret(pool.clone(), SECRET).await;

    // When
    let res = get_with_cookie(
        &app,
        "/api/auth/get-session",
        &format!("better-auth.session_token={TOKEN}.{SIG}"),
    )
    .await;
    // Then
    assert_eq!(res.status(), StatusCode::OK);
    let json = json_body(res).await;
    assert_eq!(json["user"]["email"], "owner@b.test");
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn sign_out_revokes_and_clears_both_better_auth_cookie_variants(pool: PgPool) {
    // Given
    let user_id = seed_user(&pool, "signout@b.test").await;
    seed_session(&pool, &user_id, TOKEN).await;
    seed_session(&pool, &user_id, TOKEN2).await;
    let app = test_app_with_secret(pool, SECRET).await;

    // When
    let ordinary = post_with_cookie(
        &app,
        "/api/auth/sign-out",
        &format!("better-auth.session_token={TOKEN}.{SIG}"),
    )
    .await;
    // Then
    assert_eq!(ordinary.status(), StatusCode::OK);
    let ordinary_headers = ordinary.headers().get_all("set-cookie");
    assert!(ordinary_headers.iter().any(|value| {
        value.to_str().is_ok_and(|value| {
            value.starts_with("better-auth.session_token=") && value.contains("Max-Age=0")
        })
    }));
    assert_eq!(json_body(ordinary).await["success"], true);

    let secure = post_with_cookie(
        &app,
        "/api/auth/sign-out",
        &format!("__Secure-better-auth.session_token={TOKEN2}.{SIG2}"),
    )
    .await;
    assert_eq!(secure.status(), StatusCode::OK);
    let secure_headers = secure.headers().get_all("set-cookie");
    assert!(secure_headers.iter().any(|value| {
        value.to_str().is_ok_and(|value| {
            value.starts_with("__Secure-better-auth.session_token=")
                && value.contains("Max-Age=0")
                && value.contains("Secure")
        })
    }));
    assert_eq!(json_body(secure).await["success"], true);

    for cookie in [
        format!("better-auth.session_token={TOKEN}.{SIG}"),
        format!("__Secure-better-auth.session_token={TOKEN2}.{SIG2}"),
    ] {
        let replay = get_with_cookie(&app, "/api/auth/get-session", &cookie).await;
        assert_eq!(replay.status(), StatusCode::OK);
        assert_eq!(json_body(replay).await, serde_json::Value::Null);
    }
}
