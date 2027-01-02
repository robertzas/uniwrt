//! Security headers on every response (features/security.md): a strict CSP, no framing, no MIME
//! sniffing, no referrers and same-origin isolation. A handler may set its own value first.
//!
//! [`csrf`] guards the API's state-changing requests: they must carry `X-Uniwrt-Csrf: 1` (a
//! custom header, which a cross-site form cannot send and a cross-site script cannot without
//! a CORS preflight that we never grant), and an `Origin`, when sent, must be our own. Session
//! cookies add `SameSite=Strict` on top.

use axum::{
    extract::Request,
    http::{HeaderMap, HeaderName, HeaderValue, Method, header},
    middleware::Next,
    response::Response,
};

use tracing::warn;

use crate::{ApiError, Client};

/// Same-origin everything; `data:` images only for small inlined assets. No inline scripts or
/// styles: the UI sets dynamic geometry through the CSSOM, which CSP allows.
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; img-src 'self' data:; object-src 'none'; \
     base-uri 'none'; frame-ancestors 'none'; form-action 'self'";

const HEADERS: [(HeaderName, &str); 6] = [
    (header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY),
    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    (header::X_FRAME_OPTIONS, "DENY"),
    (header::REFERRER_POLICY, "no-referrer"),
    (
        HeaderName::from_static("cross-origin-opener-policy"),
        "same-origin",
    ),
    (
        HeaderName::from_static("cross-origin-resource-policy"),
        "same-origin",
    ),
];

/// The header state-changing API requests must carry, with the value `1`.
pub const CSRF_HEADER: &str = "x-uniwrt-csrf";

/// Adds the security headers to a response (`middleware::map_response`, which takes an async
/// function).
#[allow(clippy::unused_async)]
pub async fn headers(mut response: Response) -> Response {
    let out = response.headers_mut();
    for (name, value) in HEADERS {
        out.entry(name).or_insert(HeaderValue::from_static(value));
    }
    response
}

/// API responses are never cached.
pub(crate) async fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    response
}

/// Whether requests of `method` change no state. CONNECT opens `WebSocket`s over HTTP/2 (RFC 8441),
/// like the GET upgrade over HTTP/1.1: only the WS hub accepts it, and it checks `Origin` itself.
pub(crate) fn reads(method: &Method) -> bool {
    matches!(
        *method,
        Method::GET | Method::HEAD | Method::OPTIONS | Method::CONNECT
    )
}

/// Refuses state-changing requests without the CSRF header or from another origin.
pub(crate) async fn csrf(request: Request, next: Next) -> Result<Response, ApiError> {
    if reads(request.method()) {
        return Ok(next.run(request).await);
    }
    let headers = request.headers();
    if headers.get(CSRF_HEADER).is_none_or(|value| value != "1") {
        return Err(ApiError::Forbidden(format!(
            "State-changing requests need the header {CSRF_HEADER}: 1"
        )));
    }
    if headers
        .get("sec-fetch-site")
        .is_some_and(|site| site == "cross-site")
    {
        return Err(ApiError::Forbidden(
            "Cross-site requests are refused".to_owned(),
        ));
    }
    check_origin(headers, request.extensions().get::<Client>())?;
    Ok(next.run(request).await)
}

/// A normalized origin: scheme, host and a port that isn't the scheme's default.
type OriginKey = (String, String, Option<u16>);

fn parse_port(text: &str) -> Option<u16> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let port: u16 = text.parse().ok()?;
    (port > 0).then_some(port)
}

fn parse_host(text: &str) -> Option<(String, Option<u16>)> {
    if text.is_empty()
        || text
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '@' | '\\' | ','))
    {
        return None;
    }
    if let Some(rest) = text.strip_prefix('[') {
        let (host, rest) = rest.split_once(']')?;
        if host.is_empty() {
            return None;
        }
        let port = if rest.is_empty() {
            None
        } else {
            Some(parse_port(rest.strip_prefix(':')?)?)
        };
        Some((host.to_ascii_lowercase(), port))
    } else {
        let (host, port) = match text.split_once(':') {
            Some((host, port)) => {
                if host.contains(':') {
                    return None;
                }
                (host, Some(parse_port(port)?))
            }
            None => (text, None),
        };
        if host.is_empty() {
            return None;
        }
        Some((host.to_ascii_lowercase(), port))
    }
}

/// Parses an origin (or this server's expected origin): scheme and host case-insensitively,
/// stripping the scheme's default port.
fn parse_origin(text: &str) -> Option<OriginKey> {
    let (scheme, authority) = text.split_once("://")?;
    if scheme.is_empty()
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }
    let scheme = scheme.to_ascii_lowercase();
    let (host, port) = parse_host(authority)?;
    let port = match (scheme.as_str(), port) {
        ("http", Some(80)) | ("https", Some(443)) => None,
        _ => port,
    };
    Some((scheme, host, port))
}

/// Refuses a request whose `Origin`, when it sends one, is not ours.
pub(crate) fn check_origin(headers: &HeaderMap, client: Option<&Client>) -> Result<(), ApiError> {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return Ok(());
    };
    let ours = client.and_then(Client::origin);
    let expected = ours.as_deref().and_then(parse_origin);
    let presented = origin.to_str().ok().and_then(parse_origin);
    if expected.is_none() || presented.is_none() || presented != expected {
        let shown: String = String::from_utf8_lossy(origin.as_bytes())
            .chars()
            .take(64)
            .collect();
        warn!(
            origin = %shown,
            expected = ?ours,
            client = ?client.map(|client| client.ip),
            "refusing a request whose Origin is not ours"
        );
        return Err(ApiError::Forbidden(format!(
            "Requests from {} are refused",
            String::from_utf8_lossy(origin.as_bytes())
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderMap, HeaderValue, header};

    use super::check_origin;
    use crate::Client;

    fn client(host: Option<&str>, secure: bool) -> Client {
        Client {
            ip: "192.168.1.20".parse().unwrap(),
            secure,
            host: host.map(str::to_owned),
        }
    }

    fn origin(text: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::ORIGIN, HeaderValue::from_str(text).unwrap());
        headers
    }

    #[test]
    fn origin_comparison_ignores_case_and_default_ports() {
        let https = client(Some("uniwrt.lan:8443"), true);
        for ok in [
            "https://uniwrt.lan:8443",
            "HTTPS://UNIWRT.LAN:8443",
            "https://UniWrt.Lan:8443",
        ] {
            assert!(check_origin(&origin(ok), Some(&https)).is_ok(), "{ok}");
        }
        for bad in [
            "http://uniwrt.lan:8443",
            "https://uniwrt.lan",
            "https://uniwrt.lan:8444",
            "https://evil.example:8443",
            "null",
            "https://uniwrt.lan:8443/",
        ] {
            assert!(check_origin(&origin(bad), Some(&https)).is_err(), "{bad}");
        }
        // Default ports are stripped from both sides.
        let secure_host = client(Some("uniwrt.example:443"), true);
        assert!(check_origin(&origin("https://uniwrt.example"), Some(&secure_host)).is_ok());
        assert!(check_origin(&origin("HTTPS://UNIWRT.EXAMPLE:443"), Some(&secure_host)).is_ok());
        let secure_bare = client(Some("uniwrt.example"), true);
        assert!(check_origin(&origin("https://uniwrt.example:443"), Some(&secure_bare)).is_ok());
        let plain_host = client(Some("uniwrt.example:80"), false);
        assert!(check_origin(&origin("http://uniwrt.example"), Some(&plain_host)).is_ok());
        assert!(check_origin(&origin("http://uniwrt.example:80"), Some(&plain_host)).is_ok());
    }

    #[test]
    fn origin_comparison_handles_forwarded_hosts_and_ipv6() {
        // The listener fills `host` from a trusted proxy's X-Forwarded-Host.
        let forwarded = client(Some("Gateway.Example.Com:443"), true);
        assert!(check_origin(&origin("https://gateway.example.com"), Some(&forwarded)).is_ok());
        assert!(check_origin(&origin("https://other.example.com"), Some(&forwarded)).is_err());
        let v6 = client(Some("[2001:DB8::1]:8443"), true);
        assert!(check_origin(&origin("https://[2001:db8::1]:8443"), Some(&v6)).is_ok());
        assert!(check_origin(&origin("https://[2001:db8::2]:8443"), Some(&v6)).is_err());
        // No known host refuses any Origin.
        assert!(
            check_origin(&origin("https://uniwrt.example"), Some(&client(None, true))).is_err()
        );
    }
}
