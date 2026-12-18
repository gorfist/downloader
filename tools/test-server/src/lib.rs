//! A local HTTP server for testing and benchmarking the download engine.
//!
//! File content is generated from a seed, so files of any size cost no disk
//! and tests can compute the expected SHA-256 (`/sha/{name}?size=N`).
//!
//! `GET /f/{name}` query options:
//!
//! | option | effect |
//! |---|---|
//! | `size=N` | file size in bytes (default 1 MiB) |
//! | `rate=BPS` | throttle *each connection* to BPS bytes/s |
//! | `noranges=1` | ignore `Range`, never send `Accept-Ranges` |
//! | `max_conn=K` | answer 503 (or `limit_status`) when K responses for this file are in flight |
//! | `limit_status=429` | status to use for `max_conn` |
//! | `retry_after=S` | add `Retry-After: S` to limit responses |
//! | `drop_every=N` | abort every response after N body bytes |
//! | `stall_at=N&stall_ms=T` | pause T ms once per response after N bytes |
//! | `auth=basic` / `auth=digest` | require user `user`, password `pass` |
//! | `cd=NAME` | send `Content-Disposition: attachment; filename*=UTF-8''NAME` |
//! | `chunked=1` | no length, no ranges (chunked transfer encoding) |
//! | `token=T` | 403 once `T` is forbidden via `POST /admin/forbid/T` |
//! | `ctype=TYPE` | Content-Type |
//! | `max_range=N` | answer 416 to ranges longer than N bytes |
//!
//! `POST /admin/bump/{name}` changes the file's content and ETag.

use axum::{
    Router,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::Engine as _;
use bytes::Bytes;
use md5::{Digest as _, Md5};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};

// ---------------------------------------------------------------------------
// Deterministic content
// ---------------------------------------------------------------------------

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Fill `buf` with the file content starting at `offset`.
pub fn fill(seed: u64, offset: u64, buf: &mut [u8]) {
    let mut p = offset;
    let mut i = 0;
    while i < buf.len() {
        let word = splitmix64(seed ^ (p >> 3).wrapping_mul(0xD6E8_FEB8_6659_FD93)).to_le_bytes();
        let in_word = (p & 7) as usize;
        let n = (8 - in_word).min(buf.len() - i);
        buf[i..i + n].copy_from_slice(&word[in_word..in_word + n]);
        i += n;
        p += n as u64;
    }
}

pub fn content(seed: u64, offset: u64, len: usize) -> Vec<u8> {
    let mut v = vec![0; len];
    fill(seed, offset, &mut v);
    v
}

pub fn sha256_of(seed: u64, size: u64) -> String {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut off = 0;
    while off < size {
        let n = (size - off).min(buf.len() as u64) as usize;
        fill(seed, off, &mut buf[..n]);
        h.update(&buf[..n]);
        off += n as u64;
    }
    hex::encode(h.finalize())
}

fn name_seed(name: &str, version: u64) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
    }
    splitmix64(h ^ version.wrapping_mul(0x9E37_79B9))
}

// ---------------------------------------------------------------------------
// Server state
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct ServerState {
    versions: Mutex<HashMap<String, u64>>,
    forbidden: Mutex<HashSet<String>>,
    active_by_name: Mutex<HashMap<String, usize>>,
    max_by_name: Mutex<HashMap<String, usize>>,
    active_total: AtomicUsize,
    max_total: AtomicUsize,
    requests: AtomicUsize,
    limited: AtomicUsize,
    max_range_len: AtomicU64,
    bytes_sent: AtomicU64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Stats {
    pub requests: usize,
    /// Most body responses in flight at once, over all files.
    pub max_concurrent: usize,
    pub max_concurrent_by_name: HashMap<String, usize>,
    /// Requests refused by `max_conn`.
    pub limited: usize,
    /// Longest range requested.
    pub max_range_len: u64,
    /// Body bytes sent, all files.
    pub bytes_sent: u64,
}

impl ServerState {
    fn version(&self, name: &str) -> u64 {
        *self.versions.lock().unwrap().get(name).unwrap_or(&1)
    }

    pub fn seed(&self, name: &str) -> u64 {
        name_seed(name, self.version(name))
    }

    pub fn etag(&self, name: &str) -> String {
        format!("\"{name}-v{}\"", self.version(name))
    }

    pub fn bump(&self, name: &str) {
        *self.versions.lock().unwrap().entry(name.into()).or_insert(1) += 1;
    }

    pub fn forbid(&self, token: &str) {
        self.forbidden.lock().unwrap().insert(token.into());
    }

    pub fn stats(&self) -> Stats {
        Stats {
            requests: self.requests.load(Ordering::SeqCst),
            max_concurrent: self.max_total.load(Ordering::SeqCst),
            max_concurrent_by_name: self.max_by_name.lock().unwrap().clone(),
            limited: self.limited.load(Ordering::SeqCst),
            max_range_len: self.max_range_len.load(Ordering::SeqCst),
            bytes_sent: self.bytes_sent.load(Ordering::SeqCst),
        }
    }

    pub fn reset_stats(&self) {
        self.requests.store(0, Ordering::SeqCst);
        self.max_total
            .store(self.active_total.load(Ordering::SeqCst), Ordering::SeqCst);
        self.max_by_name.lock().unwrap().clear();
        self.limited.store(0, Ordering::SeqCst);
        self.max_range_len.store(0, Ordering::SeqCst);
        self.bytes_sent.store(0, Ordering::SeqCst);
    }

    pub fn sha256(&self, name: &str, size: u64) -> String {
        sha256_of(self.seed(name), size)
    }

    fn active_for(&self, name: &str) -> usize {
        *self.active_by_name.lock().unwrap().get(name).unwrap_or(&0)
    }
}

/// Counts a response body in flight; decrements on drop.
struct ConnGuard {
    state: Arc<ServerState>,
    name: String,
}

impl ConnGuard {
    fn new(state: Arc<ServerState>, name: &str) -> Self {
        let total = state.active_total.fetch_add(1, Ordering::SeqCst) + 1;
        state.max_total.fetch_max(total, Ordering::SeqCst);
        {
            let mut a = state.active_by_name.lock().unwrap();
            let n = a.entry(name.into()).or_insert(0);
            *n += 1;
            let n = *n;
            let mut m = state.max_by_name.lock().unwrap();
            let e = m.entry(name.into()).or_insert(0);
            *e = (*e).max(n);
        }
        Self {
            state,
            name: name.into(),
        }
    }
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.state.active_total.fetch_sub(1, Ordering::SeqCst);
        if let Some(n) = self.state.active_by_name.lock().unwrap().get_mut(&self.name) {
            *n = n.saturating_sub(1);
        }
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FileParams {
    size: Option<u64>,
    rate: Option<u64>,
    noranges: Option<u8>,
    max_conn: Option<usize>,
    limit_status: Option<u16>,
    retry_after: Option<u64>,
    drop_every: Option<u64>,
    stall_at: Option<u64>,
    stall_ms: Option<u64>,
    auth: Option<String>,
    cd: Option<String>,
    chunked: Option<u8>,
    token: Option<String>,
    ctype: Option<String>,
    max_range: Option<u64>,
}

const LAST_MODIFIED: &str = "Wed, 01 Jan 2025 00:00:00 GMT";
const USER: &str = "user";
const PASS: &str = "pass";
const REALM: &str = "test";
const NONCE: &str = "dcd98b7102dd2f0e8b11d0f600bfb0c093";

fn unauthorized(kind: &str) -> Response {
    let challenge = if kind == "digest" {
        format!(r#"Digest realm="{REALM}", qop="auth", nonce="{NONCE}", algorithm=MD5"#)
    } else {
        format!(r#"Basic realm="{REALM}""#)
    };
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, challenge)],
        "unauthorized",
    )
        .into_response()
}

fn parse_auth_params(s: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut rest = s.trim();
    while !rest.is_empty() {
        let Some(eq) = rest.find('=') else { break };
        let key = rest[..eq].trim().trim_start_matches(',').trim().to_ascii_lowercase();
        rest = rest[eq + 1..].trim_start();
        let value;
        if let Some(r) = rest.strip_prefix('"') {
            let end = r.find('"').unwrap_or(r.len());
            value = r[..end].to_string();
            rest = r.get(end + 1..).unwrap_or("");
        } else {
            let end = rest.find(',').unwrap_or(rest.len());
            value = rest[..end].trim().to_string();
            rest = &rest[end..];
        }
        rest = rest.trim_start().trim_start_matches(',').trim_start();
        out.insert(key, value);
    }
    out
}

fn md5_hex(s: &str) -> String {
    hex::encode(Md5::digest(s.as_bytes()))
}

fn check_auth(kind: &str, headers: &HeaderMap, method: &str) -> bool {
    let Some(value) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    if kind == "digest" {
        let Some(params) = value.strip_prefix("Digest ") else {
            return false;
        };
        let p = parse_auth_params(params);
        let get = |k: &str| p.get(k).cloned().unwrap_or_default();
        if get("username") != USER || get("nonce") != NONCE {
            return false;
        }
        let ha1 = md5_hex(&format!("{USER}:{REALM}:{PASS}"));
        let ha2 = md5_hex(&format!("{method}:{}", get("uri")));
        let expected = md5_hex(&format!(
            "{ha1}:{NONCE}:{}:{}:{}:{ha2}",
            get("nc"),
            get("cnonce"),
            get("qop")
        ));
        get("response") == expected
    } else {
        let Some(b64) = value.strip_prefix("Basic ") else {
            return false;
        };
        let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(b64.trim()) else {
            return false;
        };
        decoded == format!("{USER}:{PASS}").as_bytes()
    }
}

/// Parse `bytes=a-b` / `bytes=a-` / `bytes=-n`. Returns inclusive (start, end).
fn parse_range(value: &str, size: u64) -> Option<Result<(u64, u64), ()>> {
    let spec = value.strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None; // multi-range: ignore, send the whole file
    }
    let (a, b) = spec.split_once('-')?;
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() {
        let n: u64 = b.parse().ok()?;
        if n == 0 || size == 0 {
            return Some(Err(()));
        }
        return Some(Ok((size.saturating_sub(n), size - 1)));
    }
    let start: u64 = a.parse().ok()?;
    let end: u64 = if b.is_empty() {
        size.saturating_sub(1)
    } else {
        b.parse::<u64>().ok()?.min(size.saturating_sub(1))
    };
    if start >= size || start > end {
        return Some(Err(()));
    }
    Some(Ok((start, end)))
}

struct BodyState {
    seed: u64,
    pos: u64,
    end: u64, // exclusive
    sent: u64,
    rate: Option<u64>,
    started: Instant,
    drop_every: Option<u64>,
    stall_at: Option<u64>,
    stall_ms: u64,
    stalled: bool,
    done: bool,
    _guard: Option<ConnGuard>,
}

fn body_stream(st: BodyState) -> Body {
    let stream = futures_util::stream::unfold(st, |mut st| async move {
        if st.done || st.pos >= st.end {
            return None;
        }
        if let Some(limit) = st.drop_every {
            if st.sent >= limit {
                st.done = true;
                return Some((
                    Err(std::io::Error::other("injected connection drop")),
                    st,
                ));
            }
        }
        if let (Some(at), false) = (st.stall_at, st.stalled) {
            if st.sent >= at {
                st.stalled = true;
                tokio::time::sleep(Duration::from_millis(st.stall_ms)).await;
            }
        }
        let mut n = (st.end - st.pos).min(16 * 1024);
        if let Some(limit) = st.drop_every {
            n = n.min(limit - st.sent);
        }
        if let Some(at) = st.stall_at.filter(|_| !st.stalled) {
            if at > st.sent {
                n = n.min(at - st.sent);
            }
        }
        if let Some(rate) = st.rate {
            let due = st.started + Duration::from_secs_f64(st.sent as f64 / rate as f64);
            tokio::time::sleep_until(due.into()).await;
        }
        let data = content(st.seed, st.pos, n as usize);
        if let Some(g) = &st._guard {
            g.state.bytes_sent.fetch_add(n, Ordering::SeqCst);
        }
        st.pos += n;
        st.sent += n;
        Some((Ok::<_, std::io::Error>(Bytes::from(data)), st))
    });
    Body::from_stream(stream)
}

async fn file_handler(
    State(state): State<Arc<ServerState>>,
    Path(name): Path<String>,
    Query(q): Query<FileParams>,
    method: axum::http::Method,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    state.requests.fetch_add(1, Ordering::SeqCst);

    if let Some(kind) = q.auth.as_deref() {
        let _ = uri;
        if !check_auth(kind, &headers, method.as_str()) {
            return unauthorized(kind);
        }
    }
    if let Some(token) = &q.token {
        if state.forbidden.lock().unwrap().contains(token) {
            return (StatusCode::FORBIDDEN, "link expired").into_response();
        }
    }

    let size = q.size.unwrap_or(1 << 20);
    let seed = state.seed(&name);
    let etag = state.etag(&name);
    let chunked = q.chunked == Some(1);
    let ranges = q.noranges != Some(1) && !chunked;

    if let Some(max) = q.max_conn {
        if state.active_for(&name) >= max {
            state.limited.fetch_add(1, Ordering::SeqCst);
            let status =
                StatusCode::from_u16(q.limit_status.unwrap_or(503)).unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
            let mut resp = (status, "too many connections").into_response();
            if let Some(s) = q.retry_after {
                resp.headers_mut()
                    .insert(header::RETRY_AFTER, HeaderValue::from(s));
            }
            return resp;
        }
    }

    let mut range: Option<(u64, u64)> = None;
    if ranges {
        if let Some(value) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
            let if_range_ok = match headers.get(header::IF_RANGE).and_then(|v| v.to_str().ok()) {
                None => true,
                Some(v) => v == etag || v == LAST_MODIFIED,
            };
            if if_range_ok {
                match parse_range(value, size) {
                    Some(Ok(r)) => {
                        let len = r.1 - r.0 + 1;
                        state.max_range_len.fetch_max(len, Ordering::SeqCst);
                        if q.max_range.is_some_and(|m| len > m) {
                            return (StatusCode::RANGE_NOT_SATISFIABLE, "range too long")
                                .into_response();
                        }
                        range = Some(r);
                    }
                    Some(Err(())) => {
                        return (
                            StatusCode::RANGE_NOT_SATISFIABLE,
                            [(header::CONTENT_RANGE, format!("bytes */{size}"))],
                        )
                            .into_response();
                    }
                    None => {}
                }
            }
        }
    }

    let (start, end_excl, status) = match range {
        Some((a, b)) => (a, b + 1, StatusCode::PARTIAL_CONTENT),
        None => (0, size, StatusCode::OK),
    };

    let body = if method == axum::http::Method::HEAD {
        Body::empty()
    } else {
        body_stream(BodyState {
            seed,
            pos: start,
            end: end_excl,
            sent: 0,
            rate: q.rate,
            started: Instant::now(),
            drop_every: q.drop_every,
            stall_at: q.stall_at,
            stall_ms: q.stall_ms.unwrap_or(0),
            stalled: false,
            done: false,
            _guard: Some(ConnGuard::new(state.clone(), &name)),
        })
    };

    let mut resp = Response::builder().status(status);
    let h = resp.headers_mut().unwrap();
    if !chunked {
        h.insert(header::CONTENT_LENGTH, HeaderValue::from(end_excl - start));
        h.insert(header::ETAG, HeaderValue::from_str(&etag).unwrap());
        h.insert(header::LAST_MODIFIED, HeaderValue::from_static(LAST_MODIFIED));
    }
    if ranges {
        h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    }
    if status == StatusCode::PARTIAL_CONTENT {
        h.insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {start}-{}/{size}", end_excl - 1)).unwrap(),
        );
    }
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(q.ctype.as_deref().unwrap_or("application/octet-stream"))
            .unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    if let Some(cd) = &q.cd {
        let encoded: String = cd
            .bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b".-_".contains(&b) {
                    (b as char).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect();
        h.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_str(&format!(
                "attachment; filename=\"fallback.bin\"; filename*=UTF-8''{encoded}"
            ))
            .unwrap(),
        );
    }
    resp.body(body).unwrap()
}

#[derive(Deserialize)]
struct ShaParams {
    size: Option<u64>,
}

async fn sha_handler(
    State(state): State<Arc<ServerState>>,
    Path(name): Path<String>,
    Query(q): Query<ShaParams>,
) -> String {
    state.sha256(&name, q.size.unwrap_or(1 << 20))
}

async fn redirect_handler(Path(name): Path<String>, uri: axum::http::Uri) -> Response {
    let query = uri.query().map(|q| format!("?{q}")).unwrap_or_default();
    (
        StatusCode::FOUND,
        [(header::LOCATION, format!("/f/{name}{query}"))],
    )
        .into_response()
}

async fn page_handler() -> Response {
    (
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        "<!doctype html><title>A page</title><p>Not a file.</p>",
    )
        .into_response()
}

pub fn router(state: Arc<ServerState>) -> Router {
    Router::new()
        .route("/f/{name}", get(file_handler))
        .route("/sha/{name}", get(sha_handler))
        .route("/redirect/{name}", get(redirect_handler))
        .route("/page", get(page_handler))
        .route(
            "/admin/bump/{name}",
            post(|State(s): State<Arc<ServerState>>, Path(n): Path<String>| async move {
                s.bump(&n);
                "ok"
            }),
        )
        .route(
            "/admin/forbid/{token}",
            post(|State(s): State<Arc<ServerState>>, Path(t): Path<String>| async move {
                s.forbid(&t);
                "ok"
            }),
        )
        .route(
            "/admin/stats",
            get(|State(s): State<Arc<ServerState>>| async move { axum::Json(s.stats()) }),
        )
        .route(
            "/admin/reset",
            post(|State(s): State<Arc<ServerState>>| async move {
                s.reset_stats();
                "ok"
            }),
        )
        .with_state(state)
}

pub struct TestServer {
    pub addr: SocketAddr,
    pub state: Arc<ServerState>,
    handle: JoinHandle<()>,
}

impl TestServer {
    /// Start on an ephemeral port on 127.0.0.1.
    pub async fn start() -> Self {
        Self::start_on("127.0.0.1:0").await
    }

    pub async fn start_on(bind: &str) -> Self {
        let listener = TcpListener::bind(bind).await.expect("bind test server");
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(ServerState::default());
        let app = router(state.clone());
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            addr,
            state,
            handle,
        }
    }

    /// Full URL for a path such as `/f/a.bin?size=100`.
    pub fn url(&self, path_and_query: &str) -> String {
        format!("http://{}{}", self.addr, path_and_query)
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

// ---------------------------------------------------------------------------
// SOCKS5 proxy for proxy tests
// ---------------------------------------------------------------------------

/// A minimal SOCKS5 proxy (no auth, CONNECT only). Every CONNECT, whatever
/// host it names, is sent to `target`. Tests use a host name that doesn't
/// resolve, so a request that skipped the proxy fails.
pub struct Socks5Proxy {
    pub addr: SocketAddr,
    pub connections: Arc<AtomicUsize>,
    pub requested_hosts: Arc<Mutex<Vec<String>>>,
    handle: JoinHandle<()>,
}

impl Socks5Proxy {
    pub async fn start(target: SocketAddr) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let hosts = Arc::new(Mutex::new(Vec::new()));
        let (c2, h2) = (connections.clone(), hosts.clone());
        let handle = tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    return;
                };
                let (c, h) = (c2.clone(), h2.clone());
                tokio::spawn(async move {
                    let _ = socks5_session(sock, target, c, h).await;
                });
            }
        });
        Self {
            addr,
            connections,
            requested_hosts: hosts,
            handle,
        }
    }
}

impl Drop for Socks5Proxy {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn socks5_session(
    mut sock: TcpStream,
    target: SocketAddr,
    connections: Arc<AtomicUsize>,
    hosts: Arc<Mutex<Vec<String>>>,
) -> std::io::Result<()> {
    let mut hdr = [0u8; 2];
    sock.read_exact(&mut hdr).await?;
    let mut methods = vec![0u8; hdr[1] as usize];
    sock.read_exact(&mut methods).await?;
    sock.write_all(&[5, 0]).await?;
    let mut req = [0u8; 4];
    sock.read_exact(&mut req).await?;
    let host = match req[3] {
        1 => {
            let mut a = [0u8; 4];
            sock.read_exact(&mut a).await?;
            std::net::Ipv4Addr::from(a).to_string()
        }
        3 => {
            let mut len = [0u8; 1];
            sock.read_exact(&mut len).await?;
            let mut name = vec![0u8; len[0] as usize];
            sock.read_exact(&mut name).await?;
            String::from_utf8_lossy(&name).into_owned()
        }
        4 => {
            let mut a = [0u8; 16];
            sock.read_exact(&mut a).await?;
            std::net::Ipv6Addr::from(a).to_string()
        }
        _ => return Ok(()),
    };
    let mut port = [0u8; 2];
    sock.read_exact(&mut port).await?;
    hosts.lock().unwrap().push(host);
    let mut upstream = TcpStream::connect(target).await?;
    connections.fetch_add(1, Ordering::SeqCst);
    sock.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
    let _ = tokio::io::copy_bidirectional(&mut sock, &mut upstream).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_is_offset_consistent() {
        let whole = content(42, 0, 1000);
        for off in [0usize, 1, 7, 8, 9, 333, 999] {
            assert_eq!(content(42, off as u64, 1000 - off), whole[off..]);
        }
    }

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-0", 10), Some(Ok((0, 0))));
        assert_eq!(parse_range("bytes=5-", 10), Some(Ok((5, 9))));
        assert_eq!(parse_range("bytes=-3", 10), Some(Ok((7, 9))));
        assert_eq!(parse_range("bytes=10-", 10), Some(Err(())));
        assert_eq!(parse_range("bytes=2-100", 10), Some(Ok((2, 9))));
    }
}
