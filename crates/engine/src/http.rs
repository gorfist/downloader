//! HTTP clients, request decoration (headers, Basic/Digest auth) and the probe.

use crate::error::user_err;
use crate::filename;
use reqwest::{
    Client, RequestBuilder, Response, StatusCode,
    header::{self, HeaderMap, HeaderName, HeaderValue},
};
use shared::{Credentials, ErrorCode, ProxyMode, Settings, UserError};
use std::{sync::Mutex, time::Duration};
use url::Url;

pub(crate) struct Clients {
    /// For probes: may use HTTP/2.
    pub probe: Client,
    /// For segments: HTTP/1.1 only, so every range gets its own TCP connection (ENG-13).
    pub segment: Client,
}

pub(crate) fn build_clients(
    settings: &Settings,
    proxy_password: Option<String>,
) -> Result<Clients, String> {
    let make = |http1_only: bool| -> Result<Client, String> {
        let mut b = Client::builder()
            .user_agent(settings.user_agent.clone())
            .connect_timeout(Duration::from_secs(settings.connect_timeout_secs.max(1) as u64))
            .redirect(reqwest::redirect::Policy::limited(10))
            .tcp_nodelay(true)
            .pool_idle_timeout(Duration::from_secs(30));
        if http1_only {
            b = b.http1_only();
        }
        match settings.proxy.mode {
            ProxyMode::System => {}
            ProxyMode::None => b = b.no_proxy(),
            ProxyMode::Manual => {
                if let Some(url) = settings.proxy.url() {
                    let mut p = reqwest::Proxy::all(&url).map_err(|e| format!("proxy: {e}"))?;
                    if !settings.proxy.username.is_empty() {
                        p = p.basic_auth(
                            &settings.proxy.username,
                            proxy_password.as_deref().unwrap_or(""),
                        );
                    }
                    if !settings.proxy.bypass.trim().is_empty() {
                        p = p.no_proxy(reqwest::NoProxy::from_string(&settings.proxy.bypass));
                    }
                    b = b.no_proxy().proxy(p);
                }
            }
        }
        b.build().map_err(|e| format!("HTTP client: {e}"))
    };
    Ok(Clients {
        probe: make(false)?,
        segment: make(true)?,
    })
}

/// Headers and login for one download. Shared by all its connections.
pub(crate) struct RequestCtx {
    headers: HeaderMap,
    creds: Option<Credentials>,
    digest: Mutex<Option<digest_auth::WwwAuthenticateHeader>>,
}

impl RequestCtx {
    pub fn new(headers: &[(String, String)], creds: Option<Credentials>) -> Self {
        let mut map = HeaderMap::new();
        for (k, v) in headers {
            if let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(k.trim().as_bytes()),
                HeaderValue::from_str(v.trim()),
            ) {
                map.insert(name, value);
            }
        }
        Self {
            headers: map,
            creds: creds.filter(|c| !c.username.is_empty()),
            digest: Mutex::new(None),
        }
    }

    pub fn has_credentials(&self) -> bool {
        self.creds.is_some()
    }

    pub fn apply(&self, mut rb: RequestBuilder, url: &Url) -> RequestBuilder {
        rb = rb.headers(self.headers.clone());
        if let Some(c) = &self.creds {
            let mut digest = self.digest.lock().unwrap();
            if let Some(challenge) = digest.as_mut() {
                let uri = match url.query() {
                    Some(q) => format!("{}?{q}", url.path()),
                    None => url.path().to_string(),
                };
                let ctx = digest_auth::AuthContext::new(
                    c.username.as_str(),
                    c.password.as_str(),
                    uri,
                );
                if let Ok(h) = challenge.respond(&ctx) {
                    rb = rb.header(header::AUTHORIZATION, h.to_header_string());
                }
            } else {
                rb = rb.basic_auth(&c.username, Some(&c.password));
            }
        }
        rb
    }

    /// Learn from a 401. Returns true when a retry can succeed (new Digest
    /// challenge, or a stale nonce).
    pub fn on_unauthorized(&self, resp: &Response) -> bool {
        if self.creds.is_none() {
            return false;
        }
        for v in resp.headers().get_all(header::WWW_AUTHENTICATE) {
            let Ok(s) = v.to_str() else { continue };
            if s.trim_start().to_ascii_lowercase().starts_with("digest") {
                if let Ok(parsed) = digest_auth::parse(s) {
                    let stale = parsed.stale;
                    let mut d = self.digest.lock().unwrap();
                    let fresh = d.is_none();
                    *d = Some(parsed);
                    return fresh || stale;
                }
            }
        }
        false
    }
}

/// What the server told us about a URL.
#[derive(Debug, Clone)]
pub(crate) struct ProbeInfo {
    pub final_url: Url,
    pub total: Option<u64>,
    pub resumable: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub content_type: Option<String>,
    pub file_name: String,
}

impl ProbeInfo {
    pub fn looks_like_page(&self) -> bool {
        self.content_type
            .as_deref()
            .is_some_and(|c| c.to_ascii_lowercase().starts_with("text/html"))
    }

    /// Value for `If-Range`: a strong ETag, else Last-Modified.
    pub fn validator(&self) -> Option<String> {
        validator(self.etag.as_deref(), self.last_modified.as_deref())
    }
}

pub(crate) fn validator(etag: Option<&str>, last_modified: Option<&str>) -> Option<String> {
    match etag {
        Some(e) if !e.starts_with("W/") => Some(e.to_string()),
        _ => last_modified.map(String::from),
    }
}

fn header_str(h: &HeaderMap, name: header::HeaderName) -> Option<String> {
    h.get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// `bytes 0-0/1234` -> (start, end_incl, Some(1234)); `*/1234` for 416.
pub(crate) fn parse_content_range(v: &str) -> Option<(Option<(u64, u64)>, Option<u64>)> {
    let rest = v.trim().strip_prefix("bytes")?.trim();
    let (range, total) = rest.split_once('/')?;
    let total = match total.trim() {
        "*" => None,
        t => Some(t.parse().ok()?),
    };
    let range = match range.trim() {
        "*" => None,
        r => {
            let (a, b) = r.split_once('-')?;
            Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
        }
    };
    Some((range, total))
}

/// Map an HTTP error status to a user-facing failure, or `None` when it is transient.
pub(crate) fn status_error(status: StatusCode) -> Option<UserError> {
    let code = status.as_u16();
    Some(match code {
        401 => user_err(
            ErrorCode::AuthRequired,
            "The server needs a username and password (401).",
        ),
        403 => user_err(
            ErrorCode::Forbidden,
            "The server refused access (403). The link may have expired: use Refresh address.",
        ),
        404 | 410 => user_err(
            ErrorCode::NotFound,
            format!("The file is no longer on the server ({code})."),
        ),
        408 | 425 | 429 | 500..=599 => return None,
        _ => user_err(
            ErrorCode::Protocol,
            format!("The server answered with an unexpected status ({status})."),
        ),
    })
}

pub(crate) fn is_limit_status(status: StatusCode) -> bool {
    matches!(status.as_u16(), 429 | 503)
}

pub(crate) fn retry_after(resp: &Response) -> Option<Duration> {
    let v = header_str(resp.headers(), header::RETRY_AFTER)?;
    v.parse::<u64>().ok().map(Duration::from_secs)
}

pub(crate) fn describe_reqwest(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "timed out".into()
    } else if e.is_connect() {
        format!("could not connect ({})", root_cause(e))
    } else if e.is_body() || e.is_decode() {
        format!("connection broke ({})", root_cause(e))
    } else if e.is_redirect() {
        "too many redirects".into()
    } else {
        root_cause(e)
    }
}

fn root_cause(e: &(dyn std::error::Error + 'static)) -> String {
    let mut cur = e;
    while let Some(src) = cur.source() {
        cur = src;
    }
    cur.to_string()
}

/// Ask the server about a URL with `Range: bytes=0-0` (ENG-1..4).
pub(crate) async fn probe(
    client: &Client,
    url: &str,
    ctx: &RequestCtx,
    timeout: Duration,
) -> Result<ProbeInfo, UserError> {
    let url = Url::parse(url.trim())
        .map_err(|e| user_err(ErrorCode::Other, format!("That isn't a valid URL: {e}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(user_err(
            ErrorCode::Other,
            "Only http and https links are supported.",
        ));
    }
    let mut attempts = 0;
    let resp = loop {
        attempts += 1;
        let rb = ctx.apply(client.get(url.clone()), &url).header(header::RANGE, "bytes=0-0");
        let resp = tokio::time::timeout(timeout, rb.send())
            .await
            .map_err(|_| user_err(ErrorCode::Network, "The server didn't answer in time."))?
            .map_err(|e| {
                user_err(
                    ErrorCode::Network,
                    format!("Couldn't reach the server: {}", describe_reqwest(&e)),
                )
            })?;
        if resp.status() == StatusCode::UNAUTHORIZED && attempts < 3 && ctx.on_unauthorized(&resp)
        {
            continue;
        }
        break resp;
    };

    let status = resp.status();
    let headers = resp.headers().clone();
    let final_url = resp.url().clone();
    drop(resp); // never read the body of a probe

    let etag = header_str(&headers, header::ETAG);
    let last_modified = header_str(&headers, header::LAST_MODIFIED);
    let content_type = header_str(&headers, header::CONTENT_TYPE);
    let disposition = header_str(&headers, header::CONTENT_DISPOSITION);
    let content_length: Option<u64> =
        header_str(&headers, header::CONTENT_LENGTH).and_then(|v| v.parse().ok());

    let (total, resumable) = match status.as_u16() {
        206 => {
            let cr = header_str(&headers, header::CONTENT_RANGE)
                .and_then(|v| parse_content_range(&v));
            match cr {
                Some((Some((0, _)), Some(total))) => (Some(total), true),
                _ => (None, false),
            }
        }
        200..=299 => (content_length, false),
        416 => {
            // Empty file: "bytes */0".
            let total = header_str(&headers, header::CONTENT_RANGE)
                .and_then(|v| parse_content_range(&v))
                .and_then(|(_, t)| t);
            match total {
                Some(t) => (Some(t), false),
                None => {
                    return Err(user_err(
                        ErrorCode::Protocol,
                        "The server rejected the request (416).",
                    ));
                }
            }
        }
        _ => {
            return Err(status_error(status).unwrap_or_else(|| {
                user_err(
                    ErrorCode::Network,
                    format!("The server is having problems ({status}). Try again later."),
                )
            }));
        }
    };

    let file_name = filename::detect(disposition.as_deref(), &final_url, content_type.as_deref());
    Ok(ProbeInfo {
        final_url,
        total,
        resumable,
        etag,
        last_modified,
        content_type,
        file_name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_range() {
        assert_eq!(
            parse_content_range("bytes 0-0/1234"),
            Some((Some((0, 0)), Some(1234)))
        );
        assert_eq!(parse_content_range("bytes */0"), Some((None, Some(0))));
        assert_eq!(
            parse_content_range("bytes 5-9/*"),
            Some((Some((5, 9)), None))
        );
        assert_eq!(parse_content_range("items 0-1/2"), None);
    }

    #[test]
    fn validators() {
        assert_eq!(validator(Some("\"a\""), Some("x")).as_deref(), Some("\"a\""));
        assert_eq!(validator(Some("W/\"a\""), Some("x")).as_deref(), Some("x"));
        assert_eq!(validator(None, None), None);
    }
}
