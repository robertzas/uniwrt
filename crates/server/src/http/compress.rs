//! Gzip compression for the API's JSON responses. The UI's assets are precompressed in the
//! binary; API JSON is generated per request, so an `Accept-Encoding: gzip` gets it compressed
//! here. Only complete `application/json` and `application/problem+json` responses of a bounded
//! size are compressed: streaming captures, backups, shell scripts, WebSocket upgrades and the
//! precompressed UI are left untouched.

use std::io::Write as _;

use axum::{
    body::{Body, HttpBody as _, to_bytes},
    extract::Request,
    http::{HeaderValue, StatusCode, header},
    middleware::Next,
    response::Response,
};
use flate2::{Compression, write::GzEncoder};

use crate::ui::encoding::{Encoding, negotiate};

/// Responses smaller than this are cheaper to send as they are.
const MIN_BYTES: u64 = 64;
/// The largest JSON response compressed in memory; larger ones (if any) go out uncompressed.
const MAX_BYTES: u64 = 8 << 20;

pub(crate) async fn gzip_json(request: Request, next: Next) -> Response {
    let wants_gzip = negotiate(
        request.headers().get_all(header::ACCEPT_ENCODING),
        false,
        true,
    ) == Encoding::Gzip;
    let response = next.run(request).await;
    if !wants_gzip || !compresses(&response) {
        return response;
    }
    let Some(len) = response.body().size_hint().exact() else {
        // Streaming or unknown length: never buffer it.
        return response;
    };
    if !(MIN_BYTES..=MAX_BYTES).contains(&len) {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = to_bytes(body, usize::try_from(MAX_BYTES).unwrap_or(usize::MAX)).await else {
        // The body failed mid-read: a clean problem replaces the stale headers and empty body.
        return failed();
    };
    let compressed = tokio::task::spawn_blocking(move || {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&bytes)?;
        encoder.finish()
    })
    .await;
    let Ok(Ok(bytes)) = compressed else {
        return failed();
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    parts
        .headers
        .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    let vary = parts
        .headers
        .get(header::VARY)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(',')
                .any(|part| part.trim() == "Accept-Encoding")
        });
    if !vary {
        parts
            .headers
            .append(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    if let Ok(length) = HeaderValue::from_str(&bytes.len().to_string()) {
        parts.headers.insert(header::CONTENT_LENGTH, length);
    }
    Response::from_parts(parts, Body::from(bytes))
}

/// A clean server error, without the compressed attempt's stale length or encoding headers.
fn failed() -> Response {
    uniwrt_api::problem::response(
        StatusCode::INTERNAL_SERVER_ERROR,
        "The controller failed to compress the response; its log has the details".to_owned(),
    )
}

/// Whether `response` is a complete JSON response (API data or a problem) worth considering.
fn compresses(response: &Response) -> bool {
    let status = response.status();
    if status.is_informational()
        || status == StatusCode::NO_CONTENT
        || status == StatusCode::NOT_MODIFIED
        || response.headers().contains_key(header::CONTENT_ENCODING)
    {
        return false;
    }
    response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            let media = value.split(';').next().unwrap_or_default().trim();
            media.eq_ignore_ascii_case("application/json")
                || media.eq_ignore_ascii_case("application/problem+json")
        })
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use axum::{
        Router,
        body::Body,
        http::{Request, StatusCode, header},
        middleware,
        response::Response,
        routing::get,
    };
    use flate2::read::GzDecoder;
    use tower::ServiceExt as _;

    use super::{failed, gzip_json};

    fn app() -> Router {
        Router::new()
            .route(
                "/json",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "application/json")],
                        format!("{{\"padding\":\"{}\"}}", "x".repeat(200)),
                    )
                }),
            )
            .route(
                "/binary",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "application/octet-stream")],
                        vec![b'x'; 500],
                    )
                }),
            )
            .layer(middleware::from_fn(gzip_json))
    }

    async fn send(uri: &str, accept: Option<&str>) -> Response {
        let mut request = Request::builder().uri(uri);
        if let Some(accept) = accept {
            request = request.header(header::ACCEPT_ENCODING, accept);
        }
        app()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn json_is_gzipped_when_asked_for_and_streams_are_left_alone() {
        let res = send("/json", Some("gzip")).await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()[header::CONTENT_ENCODING], "gzip");
        assert_eq!(res.headers()[header::CONTENT_TYPE], "application/json");
        assert_eq!(res.headers()[header::VARY], "Accept-Encoding");
        let compressed = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let mut decoder = GzDecoder::new(&compressed[..]);
        let mut plain = String::new();
        decoder.read_to_string(&mut plain).unwrap();
        assert!(plain.starts_with("{\"padding\":\""), "{plain}");

        let res = send("/json", None).await;
        assert!(!res.headers().contains_key(header::CONTENT_ENCODING));
        let res = send("/json", Some("gzip;q=0")).await;
        assert!(!res.headers().contains_key(header::CONTENT_ENCODING));

        // Non-JSON responses keep their bytes.
        let res = send("/binary", Some("gzip")).await;
        assert!(!res.headers().contains_key(header::CONTENT_ENCODING));
    }

    #[tokio::test]
    async fn a_compression_failure_is_a_clean_problem_without_stale_headers() {
        let res = failed();
        assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            res.headers()[header::CONTENT_TYPE],
            "application/problem+json"
        );
        assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
        assert!(!res.headers().contains_key(header::CONTENT_ENCODING));
        assert!(!res.headers().contains_key(header::CONTENT_LENGTH));
    }
}
