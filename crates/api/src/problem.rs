//! API errors as RFC 9457 problem details (`application/problem+json`): [`ApiError`], which
//! handlers return, and the fallbacks for unknown routes and methods.

use std::time::Duration;

use axum::{
    Json,
    body::to_bytes,
    extract::{OriginalUri, rejection::JsonRejection},
    http::{HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use tracing::error;
use uniwrt_model::site::validate::Issue;

#[derive(Debug, Serialize)]
struct Problem {
    #[serde(rename = "type")]
    kind: &'static str,
    title: &'static str,
    status: u16,
    detail: String,
    /// What is wrong with a document, field by field (422).
    #[serde(skip_serializing_if = "Option::is_none")]
    issues: Option<Vec<Issue>>,
}

/// A problem+json response with `about:blank` as its type, so the title is the status's.
pub fn response(status: StatusCode, detail: String) -> Response {
    problem(status, detail, None)
}

fn problem(status: StatusCode, detail: String, issues: Option<Vec<Issue>>) -> Response {
    let problem = Problem {
        kind: "about:blank",
        title: status.canonical_reason().unwrap_or("Error"),
        status: status.as_u16(),
        detail,
        issues,
    };
    let headers = [
        (
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        ),
        (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
    ];
    (status, headers, Json(problem)).into_response()
}

/// An unknown API path: a JSON 404, never the SPA page.
pub fn no_route(path: &str) -> Response {
    response(
        StatusCode::NOT_FOUND,
        format!("No API route matches {path}"),
    )
}

/// Fallback for the API router.
pub(crate) async fn not_found(OriginalUri(uri): OriginalUri) -> Response {
    no_route(uri.path())
}

/// A known API path with an unsupported method. Axum adds the `Allow` header.
pub(crate) async fn method_not_allowed(method: Method, OriginalUri(uri): OriginalUri) -> Response {
    response(
        StatusCode::METHOD_NOT_ALLOWED,
        format!("{method} is not supported on {}", uri.path()),
    )
}

/// What a handler can fail with; each becomes a problem response.
#[derive(Debug)]
pub enum ApiError {
    /// The request is malformed or its content invalid (400).
    BadRequest(String),
    /// No valid session (401); the response also clears the session cookie.
    Unauthorized(String),
    /// Authenticated or not, the request is refused (403).
    Forbidden(String),
    /// What the request names does not exist (404).
    NotFound(String),
    /// The request conflicts with the current state (409).
    Conflict(String),
    /// The request body is larger than allowed (413).
    PayloadTooLarge(String),
    /// Not enough free disk space for the request (507).
    InsufficientStorage(String),
    /// A document has errors (422): the detail sums them up, `issues` lists them by field.
    Invalid(String, Vec<Issue>),
    /// A request body is not the media type the route accepts (415).
    UnsupportedMediaType(String),
    /// A request body is understood but cannot be processed (422).
    UnprocessableEntity(String),
    /// A node the request needs could not be reached or failed (502); the detail says why.
    BadGateway(String),
    /// A part of the controller the request needs is not running (503).
    Unavailable(String),
    /// Too many attempts; retry after this long (429).
    TooManyRequests(Duration),
    /// A failure on our side (500); the detail is logged, never sent.
    Internal(String),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        match self {
            Self::BadRequest(detail) => response(StatusCode::BAD_REQUEST, detail),
            Self::Unauthorized(detail) => {
                let mut response = response(StatusCode::UNAUTHORIZED, detail);
                response
                    .headers_mut()
                    .insert(header::SET_COOKIE, crate::auth::session::clear_cookie());
                response
            }
            Self::Forbidden(detail) => response(StatusCode::FORBIDDEN, detail),
            Self::NotFound(detail) => response(StatusCode::NOT_FOUND, detail),
            Self::Conflict(detail) => response(StatusCode::CONFLICT, detail),
            Self::PayloadTooLarge(detail) => response(StatusCode::PAYLOAD_TOO_LARGE, detail),
            Self::InsufficientStorage(detail) => response(StatusCode::INSUFFICIENT_STORAGE, detail),
            Self::Invalid(detail, issues) => {
                problem(StatusCode::UNPROCESSABLE_ENTITY, detail, Some(issues))
            }
            Self::UnsupportedMediaType(detail) => {
                response(StatusCode::UNSUPPORTED_MEDIA_TYPE, detail)
            }
            Self::UnprocessableEntity(detail) => response(StatusCode::UNPROCESSABLE_ENTITY, detail),
            Self::BadGateway(detail) => response(StatusCode::BAD_GATEWAY, detail),
            Self::Unavailable(detail) => response(StatusCode::SERVICE_UNAVAILABLE, detail),
            Self::TooManyRequests(wait) => {
                let secs = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
                let mut response = response(
                    StatusCode::TOO_MANY_REQUESTS,
                    format!("Too many attempts; try again in {secs} s"),
                );
                response
                    .headers_mut()
                    .insert(header::RETRY_AFTER, HeaderValue::from(secs));
                response
            }
            Self::Internal(detail) => {
                error!("request failed: {detail}");
                response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "The controller failed to handle the request; its log has the details"
                        .to_owned(),
                )
            }
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadRequest(detail)
            | Self::Unauthorized(detail)
            | Self::Forbidden(detail)
            | Self::NotFound(detail)
            | Self::Conflict(detail)
            | Self::PayloadTooLarge(detail)
            | Self::InsufficientStorage(detail)
            | Self::Invalid(detail, _)
            | Self::UnsupportedMediaType(detail)
            | Self::UnprocessableEntity(detail)
            | Self::BadGateway(detail)
            | Self::Unavailable(detail)
            | Self::Internal(detail) => f.write_str(detail),
            Self::TooManyRequests(wait) => write!(f, "too many attempts; retry in {wait:?}"),
        }
    }
}

impl std::error::Error for ApiError {}

impl From<uniwrt_store::Error> for ApiError {
    fn from(err: uniwrt_store::Error) -> Self {
        match err {
            uniwrt_store::Error::NotLatest { base, head } => Self::Conflict(format!(
                "The site changed since revision {base}: revision {head} is the latest. Reload \
                 it and make your changes again"
            )),
            uniwrt_store::Error::LastAdmin { username } => Self::Conflict(format!(
                "{username} is the last admin: make another user an admin first"
            )),
            uniwrt_store::Error::UnknownSecret { name } => Self::BadRequest(format!(
                "The document refers to secret {name}, which the revision it was edited from \
                 does not have"
            )),
            uniwrt_store::Error::NoSpace { .. } => Self::InsufficientStorage(
                "The controller's storage filled before the operation finished. Free some room \
                 there and try again"
                    .to_owned(),
            ),
            err => Self::Internal(format!("{:#}", error_chain(&err))),
        }
    }
}

impl From<JsonRejection> for ApiError {
    fn from(rejection: JsonRejection) -> Self {
        crate::extract::json_rejection(&rejection)
    }
}

/// An error with its sources, `outer: inner: …`.
pub(crate) fn error_chain(err: &dyn std::error::Error) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(err) = source {
        text.push_str(": ");
        text.push_str(&err.to_string());
        source = err.source();
    }
    text
}

pub type ApiResult<T> = Result<T, ApiError>;

/// The API's safety net for extractor rejections that bypass the shared wrappers (such as
/// `Bytes`, body-limit layers or a bare `Path`/`Query`/`Json`): any 4xx/5xx response that is not
/// already `application/problem+json` is turned into one with the same status and headers that
/// matter (for example `Allow`, `Retry-After`, `Set-Cookie`). Successful and non-error responses
/// are untouched.
pub(crate) async fn ensure_problem(incoming: Response) -> Response {
    let status = incoming.status();
    if !(status.is_client_error() || status.is_server_error()) {
        return incoming;
    }
    let is_problem = incoming
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value.split(';').next().is_some_and(|media| {
                media
                    .trim()
                    .eq_ignore_ascii_case("application/problem+json")
            })
        });
    if is_problem {
        return incoming;
    }
    let headers = incoming.headers().clone();
    let detail = to_bytes(incoming.into_body(), 64 * 1024)
        .await
        .ok()
        .and_then(|bytes| String::from_utf8(bytes.to_vec()).ok())
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| {
            status
                .canonical_reason()
                .unwrap_or("Request failed")
                .to_owned()
        });
    let mut out = response(status, detail);
    let out_headers = out.headers_mut();
    for (name, value) in &headers {
        if matches!(
            *name,
            header::CONTENT_TYPE
                | header::CONTENT_LENGTH
                | header::CONTENT_ENCODING
                | header::TRANSFER_ENCODING
                | header::CACHE_CONTROL
        ) {
            continue;
        }
        out_headers.append(name.clone(), value.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use axum::{
        body::Body,
        http::{StatusCode, header},
        response::Response,
    };

    use super::ensure_problem;

    #[tokio::test]
    async fn a_plain_extractor_rejection_becomes_problem_json_with_its_status_and_headers() {
        let response = Response::builder()
            .status(StatusCode::PAYLOAD_TOO_LARGE)
            .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .header(header::RETRY_AFTER, "5")
            .body(Body::from("length limit exceeded"))
            .unwrap();
        let out = ensure_problem(response).await;
        assert_eq!(out.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(
            out.headers()[header::CONTENT_TYPE],
            "application/problem+json"
        );
        assert_eq!(out.headers()[header::RETRY_AFTER], "5");
        let bytes = axum::body::to_bytes(out.into_body(), usize::MAX)
            .await
            .unwrap();
        let problem: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(problem["status"], 413);
        assert_eq!(problem["detail"], "length limit exceeded");
    }
}
