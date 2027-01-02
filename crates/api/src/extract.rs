//! Shared extractor wrappers that turn axum's own extraction failures into [`ApiError`]s: every
//! malformed path, query or JSON body is then answered as `application/problem+json`, the same
//! shape as a handler's own errors, instead of axum's plain-text rejection.
//!
//! - **Convention:** new handlers take [`ApiPath<T>`], [`ApiQuery<T>`] and [`ApiJson<T>`], which
//!   mirror axum's `Path`, `Query` and `Json` and reject with `ApiError::BadRequest` (or the
//!   JSON rejection's status mapping: 413/415/422 otherwise 400) directly.
//! - **Existing handlers:** many older routes still take axum's
//!   `Result<Path<T>, PathRejection>`, `Result<Query<T>, QueryRejection>` or
//!   `Result<Json<T>, JsonRejection>`. `From<JsonRejection> for ApiError` maps a JSON rejection
//!   through [`json_rejection`] (used by `?`), while path/query rejections are mapped with
//!   [`path_rejection`] / [`query_rejection`] or a handler-specific 400 detail.
//!   `Result<Option<Json<T>>, JsonRejection>` is used where an absent body is meaningful (site
//!   import). Those forms stay valid; migrating them is mechanical, not a contract change.

use std::ops::{Deref, DerefMut};

use axum::{
    Json,
    extract::{
        FromRequest, FromRequestParts, Path, Query, Request,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
    http::{StatusCode, request::Parts},
};
use serde::de::DeserializeOwned;

use crate::ApiError;

/// `Path<T>`, with rejections mapped to [`ApiError::BadRequest`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct ApiPath<T>(pub(crate) T);

impl<T> Deref for ApiPath<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> DerefMut for ApiPath<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<S, T> FromRequestParts<S> for ApiPath<T>
where
    S: Send + Sync,
    T: DeserializeOwned + Send,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match Path::<T>::from_request_parts(parts, state).await {
            Ok(Path(value)) => Ok(ApiPath(value)),
            Err(rejection) => Err(path_rejection(&rejection)),
        }
    }
}

/// `Query<T>`, with rejections mapped to [`ApiError::BadRequest`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct ApiQuery<T>(pub(crate) T);

impl<T> Deref for ApiQuery<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> DerefMut for ApiQuery<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<S, T> FromRequestParts<S> for ApiQuery<T>
where
    S: Send + Sync,
    T: DeserializeOwned + Send,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(value)) => Ok(ApiQuery(value)),
            Err(rejection) => Err(query_rejection(&rejection)),
        }
    }
}

/// `Json<T>`, with rejections mapped to [`ApiError`] (`json_rejection`: 413, 415 or 422, else
/// 400).
#[derive(Debug, Clone, Copy)]
pub(crate) struct ApiJson<T>(pub(crate) T);

impl<T> Deref for ApiJson<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> DerefMut for ApiJson<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<S, T> FromRequest<S> for ApiJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(request, state).await {
            Ok(Json(value)) => Ok(ApiJson(value)),
            Err(rejection) => Err(json_rejection(&rejection)),
        }
    }
}

pub(crate) fn path_rejection(rejection: &PathRejection) -> ApiError {
    ApiError::BadRequest(format!("Bad path parameter: {}", rejection.body_text()))
}

pub(crate) fn query_rejection(rejection: &QueryRejection) -> ApiError {
    ApiError::BadRequest(format!("Bad query parameters: {}", rejection.body_text()))
}

pub(crate) fn json_rejection(rejection: &JsonRejection) -> ApiError {
    let detail = rejection.body_text();
    match rejection.status() {
        StatusCode::PAYLOAD_TOO_LARGE => ApiError::PayloadTooLarge(detail),
        StatusCode::UNSUPPORTED_MEDIA_TYPE => ApiError::UnsupportedMediaType(detail),
        StatusCode::UNPROCESSABLE_ENTITY => ApiError::UnprocessableEntity(detail),
        _ => ApiError::BadRequest(detail),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use axum::{
        Json, Router,
        body::Body,
        http::{Method, Request, StatusCode, header},
        routing::{get, post},
    };
    use serde::Deserialize;
    use tower::ServiceExt as _;

    use super::{ApiJson, ApiPath, ApiQuery};

    #[derive(Deserialize)]
    struct Query {
        limit: usize,
    }

    #[derive(Deserialize)]
    struct Payload {
        n: u8,
    }

    async fn path(ApiPath(id): ApiPath<i64>) -> Json<i64> {
        Json(id)
    }

    async fn query(ApiQuery(query): ApiQuery<Query>) -> Json<usize> {
        Json(query.limit)
    }

    async fn json(ApiJson(body): ApiJson<Payload>) -> Json<u8> {
        Json(body.n)
    }

    async fn any_query(ApiQuery(query): ApiQuery<HashMap<String, String>>) -> String {
        format!("{query:?}")
    }

    fn app() -> Router {
        Router::new()
            .route("/p/{id}", get(path))
            .route("/q", get(query))
            .route("/any", get(any_query))
            .route("/j", post(json))
    }

    async fn send(method: Method, uri: &str, body: &str) -> axum::response::Response {
        send_with_type(method, uri, body, Some("application/json")).await
    }

    async fn send_with_type(
        method: Method,
        uri: &str,
        body: &str,
        content_type: Option<&str>,
    ) -> axum::response::Response {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(content_type) = content_type {
            request = request.header(header::CONTENT_TYPE, content_type);
        }
        app()
            .oneshot(request.body(Body::from(body.to_owned())).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn malformed_path_query_and_body_are_problem_json() {
        for (method, uri, body, status) in [
            (Method::GET, "/p/nope", "", StatusCode::BAD_REQUEST),
            (Method::GET, "/q?limit=abc", "", StatusCode::BAD_REQUEST),
            (Method::POST, "/j", r#"{"n":"#, StatusCode::BAD_REQUEST),
            (
                Method::POST,
                "/j",
                r#"{"n":"not a number"}"#,
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
        ] {
            let res = send(method.clone(), uri, body).await;
            assert_eq!(res.status(), status, "{method} {uri}");
            assert_eq!(
                res.headers()[header::CONTENT_TYPE],
                "application/problem+json",
                "{method} {uri}"
            );
            let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
                .await
                .unwrap();
            let problem: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(problem["status"], status.as_u16());
            assert!(problem["detail"].is_string());
        }
        // A missing or wrong media type stays 415, as axum's own rejection does.
        for content_type in [None, Some("text/plain")] {
            let res = send_with_type(Method::POST, "/j", r#"{"n":7}"#, content_type).await;
            assert_eq!(res.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
            assert_eq!(
                res.headers()[header::CONTENT_TYPE],
                "application/problem+json"
            );
            let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
                .await
                .unwrap();
            let problem: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(problem["status"], 415);
        }
        assert_eq!(send(Method::GET, "/p/7", "").await.status(), StatusCode::OK);
        assert_eq!(
            send(Method::GET, "/q?limit=7", "").await.status(),
            StatusCode::OK
        );
        assert_eq!(
            send(Method::POST, "/j", r#"{"n":7}"#).await.status(),
            StatusCode::OK
        );
        assert_eq!(
            send(Method::GET, "/any?x=y", "").await.status(),
            StatusCode::OK
        );
    }
}
