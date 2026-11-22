//! Extractors that wrap axum's built-ins so that request-parsing failures
//! come back as the same `{"message": ...}` JSON shape as every domain
//! error, instead of axum's default `text/plain` rejection body.
//!
//! Measured before this fix: `?sort=bogus` -> 400 text/plain, malformed
//! JSON body -> 400 text/plain, a missing required field -> 422
//! text/plain, missing content-type -> 415 text/plain. A client doing
//! `res.json()` broke on four of five error classes hitting this API.
//!
//! Status codes are preserved where they were already sensible:
//! `MissingJsonContentType` stays 415 (via `AppError::UnsupportedMediaType`),
//! and both a syntactically malformed body and an unparsable query string
//! stay 400. The one deliberate change is `JsonDataError` (a
//! present-but-invalid body, e.g. a missing required field): axum's
//! default for this is 422, but the service layer's own validation
//! failures (e.g. a blank title) are already 400 via `AppError::Validation`.
//! Routing both through `AppError::Validation` makes "the body I sent was
//! invalid" consistently 400, matching the service layer instead of
//! disagreeing with it.

use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::request::Parts;
use fubbik_core::error::AppError;
use serde::de::DeserializeOwned;

use crate::error::ApiError;

/// Drop-in replacement for `axum::extract::Json` whose rejection is
/// `ApiError` instead of axum's `JsonRejection`.
pub struct Json<T>(pub T);

impl<T, S> FromRequest<S> for Json<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match axum::Json::<T>::from_request(req, state).await {
            Ok(axum::Json(value)) => Ok(Json(value)),
            Err(rejection) => {
                let message = rejection.to_string();
                Err(match rejection {
                    // A wrong or absent content-type header is a distinct
                    // error class from "the body doesn't parse" — keep its
                    // existing, more specific status code.
                    JsonRejection::MissingJsonContentType(_) => {
                        AppError::UnsupportedMediaType(message)
                    }
                    _ => AppError::Validation(message),
                }
                .into())
            }
        }
    }
}

/// Drop-in replacement for `axum::extract::Query` whose rejection is
/// `ApiError` instead of axum's `QueryRejection`.
pub struct Query<T>(pub T);

impl<T, S> FromRequestParts<S> for Query<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match axum::extract::Query::<T>::from_request_parts(parts, state).await {
            Ok(axum::extract::Query(value)) => Ok(Query(value)),
            Err(rejection) => Err(AppError::Validation(rejection.to_string()).into()),
        }
    }
}

/// Who is making this request, from the optional `X-Fubbik-Agent` (free-text
/// label, e.g. `claude-code:fubbik`) and `X-Fubbik-Run` (coordination run id)
/// headers that the MCP server sends. Never rejects: absent, non-UTF-8,
/// blank or over-long (> 100 chars) values are ignored, so a malformed
/// attribution header can't fail a write.
pub struct AgentAttribution(pub fubbik_db::repo::chunk_version::Attribution);

fn header_value(parts: &Parts, name: &str) -> Option<String> {
    let value = parts.headers.get(name)?.to_str().ok()?.trim();
    (!value.is_empty() && value.chars().count() <= 100).then(|| value.to_string())
}

impl<S> FromRequestParts<S> for AgentAttribution
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(AgentAttribution(
            fubbik_db::repo::chunk_version::Attribution {
                agent_label: header_value(parts, "x-fubbik-agent"),
                agent_run_id: header_value(parts, "x-fubbik-run"),
            },
        ))
    }
}

/// Git branch the caller is working on, from the `X-Fubbik-Branch` header
/// the MCP server sends. Never rejects: absent, non-UTF-8, blank or
/// over-long (> 100 chars) values yield `None`. It only has an effect when a
/// feature is explicitly bound to (space, branch).
pub struct RequestBranch(pub Option<String>);

impl<S> FromRequestParts<S> for RequestBranch
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(RequestBranch(header_value(parts, "x-fubbik-branch")))
    }
}

#[cfg(test)]
mod attribution_tests {
    use super::*;
    use axum::http::Request;

    async fn extract(headers: &[(&str, &str)]) -> fubbik_db::repo::chunk_version::Attribution {
        let mut builder = Request::builder();
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let (mut parts, _) = builder.body(()).unwrap().into_parts();
        AgentAttribution::from_request_parts(&mut parts, &())
            .await
            .unwrap()
            .0
    }

    #[tokio::test]
    async fn reads_trimmed_headers_and_ignores_blank_or_overlong_ones() {
        let both = extract(&[("x-fubbik-agent", " codex "), ("x-fubbik-run", "run1")]).await;
        assert_eq!(both.agent_label.as_deref(), Some("codex"));
        assert_eq!(both.agent_run_id.as_deref(), Some("run1"));
        let long = "x".repeat(101);
        let none = extract(&[("x-fubbik-agent", "  "), ("x-fubbik-run", &long)]).await;
        assert_eq!(none.agent_label, None);
        assert_eq!(none.agent_run_id, None);
    }

    #[tokio::test]
    async fn branch_header_is_optional_and_trimmed() {
        let (mut parts, _) = Request::builder()
            .header("x-fubbik-branch", " feat/x ")
            .body(())
            .unwrap()
            .into_parts();
        let got = RequestBranch::from_request_parts(&mut parts, &())
            .await
            .unwrap();
        assert_eq!(got.0.as_deref(), Some("feat/x"));
        let (mut parts, _) = Request::builder().body(()).unwrap().into_parts();
        let none = RequestBranch::from_request_parts(&mut parts, &())
            .await
            .unwrap();
        assert_eq!(none.0, None);
    }
}
