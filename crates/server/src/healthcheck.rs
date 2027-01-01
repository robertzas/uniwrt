//! `uniwrt healthcheck`: `GET /api/v1/health` on the local server; success means a 200 that is
//! ready (`ready` not false and `status` `ok`). Plain 200 answers without JSON still pass, for
//! compatibility with older servers and test fixtures.
//!
//! Docker's HEALTHCHECK runs this because scratch images have no curl. It uses a blocking socket
//! with timeouts and starts no async runtime, so each probe stays cheap.

use std::{
    io::{Read as _, Write as _},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    time::Duration,
};

use anyhow::{Context as _, bail};

use crate::cli::HealthcheckArgs;

pub(crate) fn run(args: &HealthcheckArgs) -> anyhow::Result<()> {
    let addr = probe_addr(args.http_listen);
    check(addr, Duration::from_secs(args.timeout))
        .with_context(|| format!("health check of {addr} failed"))
}

/// Where to probe: a server bound to an unspecified IP (0.0.0.0 or ::) answers on loopback.
pub(crate) fn probe_addr(listen: SocketAddr) -> SocketAddr {
    let ip = match listen.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    SocketAddr::new(ip, listen.port())
}

pub(crate) fn check(addr: SocketAddr, timeout: Duration) -> anyhow::Result<()> {
    let mut stream = TcpStream::connect_timeout(&addr, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    write!(
        stream,
        "GET /api/v1/health HTTP/1.1\r\nHost: {addr}\r\nUser-Agent: uniwrt-healthcheck\r\nConnection: close\r\n\r\n"
    )?;
    let mut raw = Vec::new();
    stream.take(64 * 1024).read_to_end(&mut raw)?;
    let (code, body) = parse_response(&raw).context("malformed HTTP response")?;
    match code {
        Some(200) => check_ready(&body),
        Some(code) => bail!("the server answered {code}"),
        None => {
            let first = String::from_utf8_lossy(&raw);
            let first = first.lines().next().unwrap_or("").trim_end();
            bail!("not an HTTP response: {first:?}");
        }
    }
}

/// The status code and body of one response, decoding a chunked body when present; malformed
/// or truncated responses are errors rather than an empty body.
fn parse_response(raw: &[u8]) -> anyhow::Result<(Option<u16>, Vec<u8>)> {
    let Some(separator) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        let text = String::from_utf8_lossy(raw);
        let first = text.lines().next().unwrap_or("");
        if status_code(first).is_none() {
            return Ok((None, Vec::new()));
        }
        bail!("the response headers are not terminated");
    };
    let head = String::from_utf8_lossy(&raw[..separator]);
    let body = &raw[separator + 4..];
    let mut lines = head.lines();
    let code = lines.next().and_then(status_code);
    let chunked = lines.any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.starts_with("transfer-encoding:") && lower.contains("chunked")
    });
    let body = if chunked {
        decode_chunked(body)?
    } else {
        body.to_vec()
    };
    Ok((code, body))
}

fn decode_chunked(mut data: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let Some(line_end) = data.windows(2).position(|w| w == b"\r\n") else {
            bail!("truncated chunk header");
        };
        let line = String::from_utf8_lossy(&data[..line_end]);
        let size = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size, 16)
            .with_context(|| format!("invalid chunk size {size:?}"))?;
        data = &data[line_end + 2..];
        if size == 0 {
            // The last chunk is followed by the trailer section, ending CRLF CRLF (empty when
            // there are no trailers).
            if !(data.starts_with(b"\r\n") || data.ends_with(b"\r\n\r\n")) {
                bail!("missing the chunked terminator");
            }
            return Ok(out);
        }
        let Some(end) = size.checked_add(2) else {
            bail!("chunk size {size} is too large");
        };
        if data.len() < end {
            bail!("truncated chunk body");
        }
        if &data[size..end] != b"\r\n" {
            bail!("invalid chunk terminator");
        }
        out.extend_from_slice(&data[..size]);
        data = &data[end..];
    }
}

/// Fails when the health body is JSON saying the controller is degraded or not ready.
fn check_ready(body: &[u8]) -> anyhow::Result<()> {
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(body) else {
        return Ok(());
    };
    if json.get("ready").and_then(serde_json::Value::as_bool) == Some(false) {
        let failed: Vec<&str> = json
            .get("checks")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter(|check| check.get("ok").and_then(serde_json::Value::as_bool) == Some(false))
            .filter_map(|check| check.get("name").and_then(serde_json::Value::as_str))
            .collect();
        if failed.is_empty() {
            bail!("the controller is not ready");
        }
        bail!("the controller is not ready ({})", failed.join(", "));
    }
    if let Some(status) = json.get("status").and_then(serde_json::Value::as_str)
        && status != "ok"
    {
        bail!("the controller reports status {status}");
    }
    Ok(())
}

/// The code from a status line such as `HTTP/1.1 200 OK`.
fn status_code(line: &str) -> Option<u16> {
    let mut parts = line.split_ascii_whitespace();
    let version = parts.next()?;
    let code = parts.next()?;
    if !version.starts_with("HTTP/1.") || code.len() != 3 {
        return None;
    }
    code.parse().ok()
}

#[cfg(test)]
mod tests {
    use std::{net::SocketAddr, time::Duration};

    use axum::Router;
    use tokio::net::TcpListener;

    use super::{check, parse_response, probe_addr, status_code};
    use crate::{http, ui::EMBEDDED};

    #[test]
    fn unspecified_addresses_are_probed_on_loopback() {
        let probe = |listen: &str| probe_addr(listen.parse().unwrap()).to_string();
        assert_eq!(probe("0.0.0.0:8080"), "127.0.0.1:8080");
        assert_eq!(probe("[::]:8080"), "[::1]:8080");
        assert_eq!(probe("192.168.1.10:9000"), "192.168.1.10:9000");
    }

    #[test]
    fn parses_status_lines() {
        assert_eq!(status_code("HTTP/1.1 200 OK\r\n"), Some(200));
        assert_eq!(
            status_code("HTTP/1.0 503 Service Unavailable\r\n"),
            Some(503)
        );
        for bad in [
            "",
            "SSH-2.0-OpenSSH_9.9\r\n",
            "HTTP/1.1 20 OK",
            "HTTP/1.1 abc",
        ] {
            assert_eq!(status_code(bad), None, "{bad:?}");
        }
    }

    async fn spawn(app: Router) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        addr
    }

    async fn probe(addr: SocketAddr) -> anyhow::Result<()> {
        tokio::task::spawn_blocking(move || check(addr, Duration::from_secs(2)))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn passes_against_a_healthy_server() {
        let (_dir, api) = http::test_api().await;
        probe(spawn(http::router(&EMBEDDED, api)).await)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn fails_when_the_controller_is_not_ready() {
        use axum::{Json, routing::get};

        let app = Router::new().route(
            "/api/v1/health",
            get(|| async {
                Json(serde_json::json!({
                    "status": "degraded",
                    "ready": false,
                    "checks": [{"name": "storage", "ok": false}]
                }))
            }),
        );
        let err = probe(spawn(app).await).await.unwrap_err();
        assert!(err.to_string().contains("not ready (storage)"), "{err:#}");

        let app = Router::new().route(
            "/api/v1/health",
            get(|| async { Json(serde_json::json!({"status": "degraded"})) }),
        );
        let err = probe(spawn(app).await).await.unwrap_err();
        assert!(err.to_string().contains("status degraded"), "{err:#}");
    }

    #[test]
    fn parses_json_bodies_including_chunked_ones() {
        let (code, body) =
            parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}").unwrap();
        assert_eq!(code, Some(200));
        assert_eq!(body, b"{}");
        let (code, body) = parse_response(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nd\r\n{\"ready\":true\r\n1\r\n}\r\n0\r\n\r\n",
        )
        .unwrap();
        assert_eq!(code, Some(200));
        assert_eq!(body, b"{\"ready\":true}");
    }

    #[test]
    fn rejects_malformed_and_truncated_chunked_bodies() {
        for bad in [
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nd\r\n{\"ready\":fal"[..],
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n{}",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nabXX0\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n",
        ] {
            assert!(
                parse_response(bad).is_err(),
                "{:?}",
                String::from_utf8_lossy(bad)
            );
        }
        // Headers without their terminating CRLF are malformed too, not an empty 200 body.
        assert!(parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 2").is_err());
    }

    #[tokio::test]
    async fn fails_on_a_truncated_chunked_health_body() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 1024];
            let _ = stream.read(&mut buffer).await;
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nd\r\n{\"ready\":false",
                )
                .await
                .unwrap();
        });
        let err = probe(addr).await.unwrap_err();
        assert!(
            format!("{err:#}").contains("malformed HTTP response"),
            "{err:#}"
        );
    }

    #[tokio::test]
    async fn fails_on_other_statuses_and_closed_ports() {
        let err = probe(spawn(Router::new()).await).await.unwrap_err();
        assert_eq!(err.to_string(), "the server answered 404");

        let closed = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap();
        assert!(probe(closed).await.is_err());
    }
}
