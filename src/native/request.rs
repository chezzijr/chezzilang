//! `std._request` — the native half of `std.request`: a blocking HTTP/HTTPS client backed by `ureq` 3
//! (rustls TLS, no async runtime). [`MEMBERS`] has two functions: `send` holds both bodies in memory
//! and `start` ([`super::exchange`]) streams them. The verbs, the shared settings and the response type
//! are Chezzi code (`std/request.chz`).
//!
//! A status is never an error here; only transport/DNS/TLS failures are. Header names are lowercased by
//! the `http` crate; each value is read as raw bytes and decoded latin-1, byte -> code point, which
//! never fails (a UTF-8 `café` reads back `cafÃ©`, as CPython's `urllib` does, W14-30b). A header sent
//! more than once keeps all its values.
//!
//! `timeout_ms > 0` is one deadline over the whole call, the read of the body included; else the
//! agent's default caps hold.
//!
//! Redirects are followed by `send`, one hop at a time, with Go's rules (see `send`): up to ten,
//! and the eleventh redirect response is `Err("... too many redirects")`. Measured wire/message changes the ureq 2 -> 3 move
//! brought: custom REQUEST header names go out lowercased (the `http` crate normalizes every
//! `HeaderName`; RFC 9110 field names are case-insensitive); the `HTTP_PROXY`/`HTTPS_PROXY`/
//! `ALL_PROXY` family and the lowercase twins are HONOURED, with Go's loopback exemption (`127.0.0.0/8`,
//! `::1`, `localhost` go direct; W14-30d); and the parser REJECTS a control
//! byte or NUL in a header value, with a message naming the line as Go does (ureq 2 accepted it
//! with the header dropped). An `HTTP/1.2` status line and an obs-fold continuation are accepted,
//! the folded value joined with one space, as Go does (W14-30c; see `request_head`).
//!
//! A hop that fails on a reused pooled connection before any response byte is sent once more on
//! fresh connections when Go would retry that hop (`Request.isReplayable` on the hop's own method
//! and headers; see `send_hop`). Only the failed hop is re-sent (TICKET-212, TICKET-221).

use super::request_head::{LenientHeadConnector, is_closed_idle};
use super::{Host, HostError, Kind, NativeFn, NativeRet, exchange, expect_args};
use std::io::Read;
use std::time::{Duration, Instant};
use ureq::http::{Request, Response};
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{Connector, DefaultConnector};
use ureq::{Agent, AsSendBody, Body, SendBody};

/// Cap on one response body that is held in memory. Mirrors
/// `io::read_bytes`' `MAX_READ_FILE_BYTES`; a hostile/huge download must not OOM the engine.
// ponytail: 64MB cap mirrors io.read_bytes; make configurable only if a real download needs more.
const MAX_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;

thread_local! {
    /// A process-lifetime agent with connect/send/response-head timeouts. The language is
    /// single-threaded with no way to abort a stuck call, so a hung peer would otherwise block the
    /// engine forever; these caps guarantee `get`/`post` eventually return (an `Err` on timeout).
    /// Four settings are NOT ureq 3's defaults and are load-bearing:
    /// - `http_status_as_error(false)`: ureq 3 otherwise turns a `>= 400` into `Error::StatusCode`
    ///   and drops the response, but a `>= 400` is a normal `ClientResponse` here.
    /// - `allow_non_standard_methods(true)`: `request("FOO", ...)` is refused otherwise.
    /// - `proxy(None)`: the agent default stays `None`; `send` sets the proxy PER REQUEST from the
    ///   env (`proxy_for`) so a loopback target goes direct, as in Go (W14-30d). An agent-level
    ///   proxy would be decided by whichever request built the process-lifetime agent first.
    /// - `max_redirects(0)`: ureq returns every redirect response and `send` follows it, one hop at
    ///   a time, so each hop decides its own retry (TICKET-221).
    ///
    /// The connector chain ends in `LenientHeadConnector`, which rewrites each response head so an
    /// `HTTP/1.2` status line and an obs-fold continuation parse (W14-30c).
    ///
    /// The body-phase timeouts stay UNSET: ureq 2's read/write timeouts reset on every socket op, but
    /// ureq 3's are whole-phase deadlines that would kill a slow 64MB download.
    static AGENT: Agent = new_agent();
}

/// An agent with the settings that [`AGENT`] documents, and its own connections.
pub(super) fn new_agent() -> Agent {
    let config = Agent::config_builder()
        .http_status_as_error(false)
        .allow_non_standard_methods(true)
        .proxy(None)
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_send_request(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .build();
    let connector = DefaultConnector::new().chain(LenientHeadConnector);
    Agent::with_parts(config, connector, DefaultResolver::default())
}

/// Whether `url`'s host is loopback, which Go's `useProxy` exempts from the proxy env.
fn is_loopback_host(url: &str) -> bool {
    let Ok(uri) = url.parse::<ureq::http::Uri>() else {
        return false;
    };
    let Some(host) = uri.host() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => false,
    }
}

/// The proxy for one request: the env's, unless the target is loopback (Go's rule).
fn proxy_for(url: &str) -> Option<ureq::Proxy> {
    if is_loopback_host(url) {
        None
    } else {
        ureq::Proxy::try_from_env()
    }
}

/// Decode header-value bytes latin-1 (byte -> code point). RFC 9110 makes a field value opaque
/// bytes; this never fails, unlike a UTF-8 decode, so no header is ever dropped.
fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

/// Whether Go's `Request.isReplayable` holds: the method is GET/HEAD/OPTIONS/TRACE, or the request
/// carries an `Idempotency-Key` or `X-Idempotency-Key` header. A held body always rewinds, which is
/// Go's other condition; a streamed one never comes here.
fn is_replayable(method: &str, headers: &[(String, String)]) -> bool {
    matches!(method, "GET" | "HEAD" | "OPTIONS" | "TRACE")
        || headers.iter().any(|(k, _)| {
            k.eq_ignore_ascii_case("idempotency-key") || k.eq_ignore_ascii_case("x-idempotency-key")
        })
}

/// Redirects followed before the next redirect response is `Err(TooManyRedirects)`: ureq 3's
/// default, kept when `send` took the loop over (DEC-153; CPython and Go both stop near ten).
const MAX_REDIRECTS: usize = 10;

/// Headers Go drops on every hop after one that leaves the first URL's domain (`makeHeadersCopier`).
const SENSITIVE_HEADERS: [&str; 6] = [
    "authorization",
    "www-authenticate",
    "cookie",
    "cookie2",
    "proxy-authorization",
    "proxy-authenticate",
];

/// Headers Go drops on every hop after one that drops the body (`makeHeadersCopier`).
const BODY_HEADERS: [&str; 4] = [
    "content-encoding",
    "content-language",
    "content-location",
    "content-type",
];

/// Go's `redirectBehavior`: the next hop's method and whether it carries the body, or `None` when
/// `status` is not a followed redirect.
fn redirect_behavior(status: u16, method: &str) -> Option<(&str, bool)> {
    match status {
        301..=303 if matches!(method, "GET" | "HEAD") => Some((method, false)),
        301..=303 => Some(("GET", false)),
        307 | 308 => Some((method, true)),
        _ => None,
    }
}

/// Go's `isDomainOrSubdomain`: `sub` is `parent` or ends in `.parent`; an IPv6 `sub` only equals.
fn is_domain_or_subdomain(sub: &str, parent: &str) -> bool {
    sub == parent
        || (!sub.contains([':', '%']) && sub.strip_suffix(parent).is_some_and(|p| p.ends_with('.')))
}

/// The headers of the hop after `prev`: the caller's `headers`, minus [`SENSITIVE_HEADERS`] unless
/// `keep_sensitive` and minus [`BODY_HEADERS`] unless `keep_body`, plus Go's `Referer`
/// (`refererForURL`): `prev` without credentials, never from https to http, never over a caller's.
fn hop_headers(
    headers: &[(String, String)],
    prev: &url::Url,
    next: &url::Url,
    keep_sensitive: bool,
    keep_body: bool,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = headers
        .iter()
        .filter(|(k, _)| {
            let k = k.to_ascii_lowercase();
            (keep_sensitive || !SENSITIVE_HEADERS.contains(&k.as_str()))
                && (keep_body || !BODY_HEADERS.contains(&k.as_str()))
        })
        .cloned()
        .collect();
    let explicit = headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("referer"));
    if !explicit && !(prev.scheme() == "https" && next.scheme() == "http") {
        let mut referer = prev.clone();
        let _ = referer.set_username("");
        let _ = referer.set_password(None);
        out.push(("Referer".to_string(), referer.to_string()));
    }
    out
}

/// Read up to 2 KiB of a followed redirect's body, then drop it: a small body leaves its connection
/// reusable for the next hop, as Go's `maxBodySlurpSize` does.
fn discard_redirect_body(resp: Response<Body>) {
    let _ = resp
        .into_body()
        .into_reader()
        .take(2048)
        .read_to_end(&mut Vec::new());
}

/// Send one hop, and send it once more on fresh connections iff Go would
/// (`Transport.shouldRetryRequest`): it failed on a REUSED pooled connection before any response
/// byte (the server closed it while idle), and the hop's OWN method and headers are replayable
/// ([`is_replayable`]). A fresh connection's failure, or one after a response byte, is never
/// retried. Both attempts share `deadline`. This is the one place a retry is decided.
fn send_hop(
    agent: &Agent,
    method: &str,
    url: &str,
    headers: &[(String, String)],
    deadline: Option<Instant>,
    body: Option<&[u8]>,
) -> Result<Response<Body>, ureq::Error> {
    let attempt = |fresh: bool| {
        let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
        match body {
            Some(b) => send_on(agent, method, url, headers, left, fresh, b),
            None => send_on(agent, method, url, headers, left, fresh, ()),
        }
    };
    match attempt(false) {
        Err(e) if is_closed_idle(&e) && is_replayable(method, headers) => attempt(true),
        r => r,
    }
}

/// One request, but for its body.
pub(super) struct Req {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub timeout: Option<Duration>,
    /// Follow a redirect, or give it as the response?
    pub follow: bool,
}

impl Req {
    /// The request of a call whose arguments start `method, url`, with the headers, `timeout_ms` and
    /// `follow` at the given indexes.
    pub(super) fn from_args(
        h: &mut dyn Host,
        [headers, timeout_ms, follow]: [usize; 3],
    ) -> Result<Req, HostError> {
        let ms = h.arg_int(timeout_ms)?;
        let mut headers = h.arg_str_map(headers)?;
        // The framing follows the body that is sent, as in Go. A length that is not the body's would
        // make ureq wait for the rest without end.
        headers.retain(|(k, _)| {
            !k.eq_ignore_ascii_case("content-length")
                && !k.eq_ignore_ascii_case("transfer-encoding")
        });
        Ok(Req {
            method: h.arg_str(0)?,
            url: h.arg_str(1)?,
            headers,
            timeout: (ms > 0).then(|| Duration::from_millis(ms as u64)),
            follow: h.arg_bool(follow)?,
        })
    }

    /// The held `body`, or none at all when it is empty and the verb takes none.
    pub(super) fn held<'a>(&self, body: &'a [u8]) -> ReqBody<'a> {
        if !body.is_empty() || takes_body(&self.method) {
            ReqBody::Held(body)
        } else {
            ReqBody::None
        }
    }
}

/// The body of a request.
pub(super) enum ReqBody<'a> {
    /// No body and no framing.
    None,
    Held(&'a [u8]),
    /// Read once, while it is sent. With a length it has a `content-length`, without one it goes
    /// `chunked`.
    Stream(Box<dyn Read>, Option<u64>),
}

/// Run one request and follow its redirects one hop at a time, by Go's `Client.do`:
/// 1. A 301/302/303 makes the next hop a bodiless GET (a HEAD stays HEAD); a 307/308 keeps the
///    method and the body ([`redirect_behavior`]). Once a hop drops the body, no later hop has it.
/// 2. Each hop's headers come from [`hop_headers`]; the sensitive ones stay dropped once a hop has
///    left the first URL's domain and its subdomains.
/// 3. A redirect status without `Location` is the response. After [`MAX_REDIRECTS`] redirects, the
///    next redirect response is `Err(TooManyRedirects)`.
///
/// Each hop decides its own retry with its own method and headers ([`send_hop`]), so only the
/// failed hop is re-sent. The timeout is one deadline over every hop and every retry.
///
/// A [`ReqBody::Stream`] is read once, so by Go's rules (a request without `GetBody`) it is never
/// sent again: no retry, and a 307 or 308 is the response. So `agent` must hold no pooled connection,
/// which the server may have closed.
pub(super) fn send(agent: &Agent, req: &Req, body: ReqBody) -> Result<Response<Body>, ureq::Error> {
    let (method, url, headers) = (req.method.as_str(), req.url.as_str(), &req.headers[..]);
    let deadline = req.timeout.map(|t| Instant::now() + t);
    let (body, mut stream) = match body {
        ReqBody::None => (None, None),
        ReqBody::Held(b) => (Some(b), None),
        ReqBody::Stream(r, length) => (None, Some((r, length))),
    };
    let (mut hop_method, mut hop_url, mut hop_hdrs, mut hop_body) =
        (method.to_string(), url.to_string(), headers.to_vec(), body);
    let (mut keep_sensitive, mut keep_body) = (true, true);
    let mut redirects = 0;
    loop {
        let streamed = stream.is_some();
        let resp = match stream.take() {
            Some((r, length)) => {
                let mut headers = headers.to_vec();
                headers.extend(length.map(|n| ("content-length".to_string(), n.to_string())));
                let body = SendBody::from_owned_reader(r);
                send_on(agent, method, url, &headers, req.timeout, false, body)?
            }
            None => send_hop(agent, &hop_method, &hop_url, &hop_hdrs, deadline, hop_body)?,
        };
        if !req.follow {
            return Ok(resp);
        }
        let Some((next_method, with_body)) = redirect_behavior(resp.status().as_u16(), &hop_method)
        else {
            return Ok(resp);
        };
        if streamed && with_body {
            return Ok(resp);
        }
        let Some(location) = resp.headers().get(ureq::http::header::LOCATION) else {
            return Ok(resp);
        };
        let bad = |e: &dyn std::fmt::Display| {
            ureq::Error::BadUri(format!("failed to parse Location header {location:?}: {e}"))
        };
        let prev = url::Url::parse(&hop_url).map_err(|e| bad(&e))?;
        let loc = location.to_str().map_err(|e| bad(&e))?;
        let next = prev.join(loc).map_err(|e| bad(&e))?;
        if redirects == MAX_REDIRECTS {
            return Err(ureq::Error::TooManyRedirects);
        }
        discard_redirect_body(resp);
        let first = url::Url::parse(url).ok();
        keep_sensitive &= match (next.host_str(), first.as_ref().and_then(|f| f.host_str())) {
            (Some(n), Some(f)) => is_domain_or_subdomain(n, f),
            _ => false,
        };
        keep_body &= with_body;
        hop_hdrs = hop_headers(headers, &prev, &next, keep_sensitive, keep_body);
        hop_method = next_method.to_string();
        hop_body = if keep_body { body } else { None };
        hop_url = next.to_string();
        redirects += 1;
    }
}

/// Build and run one request on `agent`. `fresh` makes every hop skip the pool: a request-level
/// `max_idle_age` of zero refuses every pooled connection (ureq `pool.rs` `get`).
fn send_on<T: AsSendBody>(
    agent: &Agent,
    method: &str,
    url: &str,
    headers: &[(String, String)],
    timeout: Option<Duration>,
    fresh: bool,
    body: T,
) -> Result<Response<Body>, ureq::Error> {
    let mut builder = Request::builder().method(method).uri(url);
    for (k, v) in headers {
        builder = builder.header(k.as_str(), v.as_str());
    }
    let req = builder.body(body).map_err(ureq::Error::Http)?;
    let proxy = proxy_for(url);
    let req = if timeout.is_some() || proxy.is_some() || fresh {
        let cfg = agent
            .configure_request(req)
            .timeout_global(timeout)
            .proxy(proxy);
        if fresh {
            cfg.max_idle_age(Duration::ZERO).build()
        } else {
            cfg.build()
        }
    } else {
        req
    };
    agent.run(req)
}

/// ureq 3's `Display` drops the URL that ureq 2 printed, so put the `"<url>: "` prefix back.
pub(super) fn transport_msg(url: &str, e: &ureq::Error) -> String {
    format!("{url}: {e}")
}

/// The headers of `resp`: each value on its own, those of one name in the order they came.
pub(super) fn header_pairs(resp: &Response<Body>) -> Vec<(String, String)> {
    resp.headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), latin1(v.as_bytes())))
        .collect()
}

/// Read the whole response: `(status, headers, body)`. A body that ends short of its framing is an
/// `Err`, never a short body that looks whole. Ceiling: a `Connection: close`-delimited body has no
/// promised length, so there a premature close looks like the end (no HTTP client can tell).
fn lower_response(resp: Response<Body>) -> NativeRet {
    let status = resp.status().as_u16() as i64;
    let headers = header_pairs(&resp);
    let mut buf = Vec::new();
    match resp
        .into_body()
        .into_reader()
        .take(MAX_DOWNLOAD_BYTES + 1)
        .read_to_end(&mut buf)
    {
        Ok(_) if buf.len() as u64 > MAX_DOWNLOAD_BYTES => NativeRet::Err(format!(
            "failed to read response body: response exceeds the {MAX_DOWNLOAD_BYTES}-byte limit"
        )),
        Ok(_) => NativeRet::Ok(Box::new(NativeRet::Tuple(vec![
            NativeRet::Int(status),
            NativeRet::List(
                headers
                    .into_iter()
                    .map(|(k, v)| NativeRet::Tuple(vec![NativeRet::Str(k), NativeRet::Str(v)]))
                    .collect(),
            ),
            NativeRet::Bytes(buf),
        ]))),
        Err(e) => NativeRet::Err(format!("failed to read response body: {e}")),
    }
}

/// Whether ureq 3 frames an empty body on this verb. A `()` body on these puts
/// `transfer-encoding: chunked` on the wire where ureq 2 sent nothing, so they take `""` instead.
fn takes_body(method: &str) -> bool {
    ["POST", "PUT", "PATCH"]
        .iter()
        .any(|m| method.eq_ignore_ascii_case(m))
}

/// Run `req` with a held `body` and read the whole response.
fn run(req: &Req, body: &[u8]) -> NativeRet {
    match AGENT.with(|agent| send(agent, req, req.held(body))) {
        Ok(resp) => lower_response(resp),
        Err(e) => NativeRet::Err(transport_msg(&req.url, &e)),
    }
}

/// `send(method, url, body, headers, timeout_ms, follow)`.
fn send_held(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "send", 6)?;
    let req = Req::from_args(h, [3, 4, 5])?;
    let body = h.arg_bytes(2)?;
    Ok(run(&req, &body))
}

/// Callable members. `(name, fn, kind)`.
pub const MEMBERS: &[(&str, NativeFn, Kind)] = &[
    ("send", send_held, Kind::Blocking),
    ("start", exchange::start, Kind::Blocking),
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    /// `status`, `headers` or `body` of a lowered response.
    fn field<'a>(ret: &'a NativeRet, key: &str) -> &'a NativeRet {
        let NativeRet::Ok(inner) = ret else {
            panic!("expected a response, got {ret:?}");
        };
        let NativeRet::Tuple(parts) = inner.as_ref() else {
            panic!("expected Tuple, got {inner:?}");
        };
        let at = ["status", "headers", "body"].iter().position(|k| *k == key);
        &parts[at.expect("a part of the response")]
    }

    fn do_request(
        method: &str,
        url: &str,
        body: &str,
        headers: &[(String, String)],
        timeout: Option<Duration>,
    ) -> NativeRet {
        let req = Req {
            method: method.into(),
            url: url.into(),
            headers: headers.to_vec(),
            timeout,
            follow: true,
        };
        run(&req, body.as_bytes())
    }

    fn do_get(url: &str, timeout: Option<Duration>) -> NativeRet {
        do_request("GET", url, "", &[], timeout)
    }

    /// Serve one canned HTTP/1.1 response on a fresh loopback port; returns the bound URL and the
    /// server thread's join handle. Deterministic and network-free.
    fn serve_once(body: &'static str) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf); // drain the request line/headers
            let resp = format!(
                "HTTP/1.1 200 OK\r\nX-Test: hi\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
        });
        (format!("http://{addr}/"), handle)
    }

    #[test]
    fn get_with_timeout_arg_threads_through() {
        // A generous per-call timeout is plumbed to the ureq Request (Some) and a normal 200 still
        // comes back — proves the optional Duration is threaded without breaking the happy path.
        let (url, handle) = serve_once("hello");
        let ret = do_get(&url, Some(Duration::from_secs(5)));
        handle.join().unwrap();
        assert_eq!(field(&ret, "status"), &NativeRet::Int(200));
        assert_eq!(field(&ret, "body"), &NativeRet::Bytes(b"hello".to_vec()));
    }

    #[test]
    fn get_against_local_server_parses_status_body_headers() {
        let (url, handle) = serve_once("hello");
        let ret = do_get(&url, None);
        handle.join().unwrap();

        assert_eq!(field(&ret, "status"), &NativeRet::Int(200));
        assert_eq!(field(&ret, "body"), &NativeRet::Bytes(b"hello".to_vec()));
        // ureq lowercases header names.
        assert!(
            header_pairs(&ret).contains(&("x-test".into(), "hi".into())),
            "x-test header missing: {ret:?}"
        );
    }

    #[test]
    fn truncated_body_is_err_not_fake_empty_ok() {
        // A body-read failure (here: Content-Length lies, the server closes early) must surface as
        // Err, not a lying empty 200. `into_string` returns an I/O error on the short read.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            // Promise 100 bytes, send 5, then drop the connection.
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nshort")
                .unwrap();
        });
        let ret = do_get(&format!("http://{addr}/"), None);
        handle.join().unwrap();
        assert!(
            matches!(ret, NativeRet::Err(_)),
            "expected Err for truncated body, got {ret:?}"
        );
    }

    #[test]
    fn transport_error_is_err() {
        // Nothing is listening on this port → a transport failure → chezzi Err.
        let ret = do_get("http://127.0.0.1:1/", None);
        assert!(
            matches!(ret, NativeRet::Err(_)),
            "expected Err, got {ret:?}"
        );
    }

    use std::sync::{Arc, Mutex};

    /// Like [`serve_once`], but RECORDS the raw bytes the server received (request line + headers)
    /// into a shared buffer so a test can assert on the method/headers the client actually sent.
    /// Returns the bound URL, the server thread handle, and the recording buffer.
    fn serve_once_recording(
        body: &'static str,
    ) -> (String, thread::JoinHandle<()>, Arc<Mutex<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let recorded = Arc::new(Mutex::new(String::new()));
        let rec = Arc::clone(&recorded);
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            *rec.lock().unwrap() = String::from_utf8_lossy(&buf[..n]).into_owned();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nX-Test: hi\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
        });
        (format!("http://{addr}/"), handle, recorded)
    }

    #[test]
    fn put_reaches_server_with_put_request_line() {
        let (url, handle, recorded) = serve_once_recording("ok");
        let ret = do_request("PUT", &url, "payload", &[], None);
        handle.join().unwrap();
        let req = recorded.lock().unwrap().clone();
        assert!(
            req.starts_with("PUT "),
            "expected PUT request line, got: {req:?}"
        );
        // The 7-byte body is announced via Content-Length (the body bytes themselves may arrive in a
        // later TCP segment than the headers, so assert on the header rather than the captured body).
        // Lowercase: the `http` crate lowercases every `HeaderName` and RFC 9110 makes field names
        // case-insensitive, so ureq 3 sends `content-length`, not ureq 2's `Content-Length`.
        assert!(
            req.contains("content-length: 7"),
            "PUT body should be sent: {req:?}"
        );
        assert_eq!(field(&ret, "status"), &NativeRet::Int(200));
    }

    #[test]
    fn delete_reaches_server_with_delete_request_line_and_no_body() {
        let (url, handle, recorded) = serve_once_recording("ok");
        let ret = do_request("DELETE", &url, "", &[], None);
        handle.join().unwrap();
        let req = recorded.lock().unwrap().clone();
        assert!(
            req.starts_with("DELETE "),
            "expected DELETE request line, got: {req:?}"
        );
        assert_eq!(field(&ret, "status"), &NativeRet::Int(200));
    }

    /// Byte-slice twin of [`serve_once`]: serves a raw (possibly non-UTF-8) body with an exact
    /// Content-Length, so a test can assert a byte-for-byte binary round-trip.
    fn serve_once_bytes(body: &'static [u8]) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
        });
        (format!("http://{addr}/"), handle)
    }

    // A non-UTF-8 payload (0xff/0xfe/0x00 + a PNG-ish tail) — `from_utf8_lossy` mangles it.
    const BINARY_PAYLOAD: &[u8] = b"\xff\xfe\x00PNG\x89";

    #[test]
    fn a_binary_response_body_is_byte_exact() {
        let (url, handle) = serve_once_bytes(BINARY_PAYLOAD);
        let resp = do_get(&url, None);
        handle.join().unwrap();
        assert_eq!(
            field(&resp, "body"),
            &NativeRet::Bytes(BINARY_PAYLOAD.to_vec())
        );
    }

    #[test]
    fn custom_header_is_sent_via_request_helper() {
        let (url, handle, recorded) = serve_once_recording("ok");
        let headers = vec![("X-Custom".to_string(), "value".to_string())];
        let ret = do_request("POST", &url, "", &headers, None);
        handle.join().unwrap();
        let req = recorded.lock().unwrap().clone();
        // Lowercased on the wire: the `http` crate normalizes every `HeaderName` (RFC 9110 field
        // names are case-insensitive); ureq 3 has no knob that carries the original case.
        assert!(
            req.contains("x-custom: value"),
            "custom header missing: {req:?}"
        );
        assert_eq!(field(&ret, "status"), &NativeRet::Int(200));
    }

    /// Serve the caller's exact bytes as the whole response (no framing added), so a test can send a
    /// malformed or non-ASCII head. Returns the bound URL and the server thread's join handle.
    fn serve_raw(raw: &'static [u8]) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(raw);
        });
        (format!("http://{addr}/"), handle)
    }

    /// The `(name, value)` pairs of a lowered response, in order.
    fn header_pairs(ret: &NativeRet) -> Vec<(String, String)> {
        let NativeRet::List(entries) = field(ret, "headers") else {
            panic!("expected a List of headers");
        };
        entries
            .iter()
            .map(|pair| match pair {
                NativeRet::Tuple(kv) => match &kv[..] {
                    [NativeRet::Str(k), NativeRet::Str(v)] => (k.clone(), v.clone()),
                    other => panic!("expected a Str pair, got {other:?}"),
                },
                other => panic!("expected a pair, got {other:?}"),
            })
            .collect()
    }

    #[test]
    fn a_latin1_header_value_reads_back_as_its_code_points() {
        // `X-Cafe: caf` + the single byte 0xe9: ureq 2 dropped the key, ureq 3 keeps the raw byte
        // and the latin-1 decode turns 0xe9 into U+00E9.
        let (url, handle) = serve_raw(
            b"HTTP/1.1 200 OK\r\nX-Cafe: caf\xe9\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        );
        let ret = do_get(&url, None);
        handle.join().unwrap();
        assert!(
            header_pairs(&ret).contains(&("x-cafe".into(), "café".into())),
            "x-cafe missing or misdecoded: {:?}",
            header_pairs(&ret)
        );
    }

    #[test]
    fn a_utf8_header_value_reads_back_latin1_decoded() {
        // UTF-8 `café` is the bytes 63 61 66 c3 a9; latin-1 reads c3 a9 as `Ã©`, as CPython does.
        let (url, handle) = serve_raw(
            "HTTP/1.1 200 OK\r\nX-Cafe: café\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
                .as_bytes(),
        );
        let ret = do_get(&url, None);
        handle.join().unwrap();
        assert!(
            header_pairs(&ret).contains(&("x-cafe".into(), "cafÃ©".into())),
            "x-cafe missing or misdecoded: {:?}",
            header_pairs(&ret)
        );
    }

    #[test]
    fn a_control_byte_header_value_is_an_error_not_a_silent_drop() {
        // ureq 2 answered Ok with the header dropped; ureq 3 refuses the response and the head
        // wrapper names the offending line, as Go does (W14-30c).
        let (url, handle) = serve_raw(
            b"HTTP/1.1 200 OK\r\nX-Bad: a\x01b\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        );
        let ret = do_get(&url, None);
        handle.join().unwrap();
        match ret {
            NativeRet::Err(m) => assert!(
                m.contains("malformed MIME header line") && m.contains("X-Bad"),
                "message: {m}"
            ),
            other => panic!("expected Err, got {other:?}"),
        }
    }

    #[test]
    fn an_http_2_0_status_line_is_still_an_error() {
        // The relaxation covers only a single-digit `HTTP/1.x` minor, not any other major.
        let (url, handle) =
            serve_raw(b"HTTP/2.0 200 OK\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
        let ret = do_get(&url, None);
        handle.join().unwrap();
        match ret {
            NativeRet::Err(m) => assert!(m.contains("invalid HTTP version"), "message: {m}"),
            other => panic!("expected Err, got {other:?}"),
        }
    }

    #[test]
    fn an_http_1_2_status_line_is_accepted_like_cpython_and_go() {
        let (url, handle) =
            serve_raw(b"HTTP/1.2 200 OK\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
        let ret = do_get(&url, None);
        handle.join().unwrap();
        assert_eq!(field(&ret, "status"), &NativeRet::Int(200));
    }

    #[test]
    fn an_obs_fold_header_continuation_is_accepted_like_cpython_and_go() {
        let (url, handle) = serve_raw(
            b"HTTP/1.1 200 OK\r\nX-Fold: a\r\n b\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        );
        let ret = do_get(&url, None);
        handle.join().unwrap();
        assert_eq!(field(&ret, "status"), &NativeRet::Int(200));
    }

    #[test]
    fn a_control_byte_header_error_names_the_offending_line() {
        let (url, handle) = serve_raw(
            b"HTTP/1.1 200 OK\r\nX-Bad: a\x01b\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        );
        let ret = do_get(&url, None);
        handle.join().unwrap();
        match ret {
            NativeRet::Err(m) => assert!(m.contains("X-Bad"), "message: {m}"),
            other => panic!("expected Err, got {other:?}"),
        }
    }

    #[test]
    fn an_obs_fold_continuation_joins_with_one_space_like_go() {
        // Go yields `X-Fold="a b"`; CPython keeps the raw CRLF, which a `map[str, str]` cannot hold.
        let (url, handle) = serve_raw(
            b"HTTP/1.1 200 OK\r\nX-Fold: a\r\n b\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        );
        let ret = do_get(&url, None);
        handle.join().unwrap();
        assert!(
            header_pairs(&ret).contains(&("x-fold".into(), "a b".into())),
            "x-fold missing or misjoined: {:?}",
            header_pairs(&ret)
        );
    }

    #[test]
    fn is_loopback_host_matches_gos_useproxy_rule() {
        for url in [
            "http://127.0.0.1:8080/",
            "http://localhost/",
            "http://[::1]:9/",
            "http://127.255.255.254/",
        ] {
            assert!(is_loopback_host(url), "{url} must be loopback");
        }
        for url in ["http://example.com/", "https://1.2.3.4/", "not a url"] {
            assert!(!is_loopback_host(url), "{url} must not be loopback");
        }
    }

    #[test]
    fn an_empty_post_body_is_framed_content_length_zero_not_chunked() {
        let (url, handle, recorded) = serve_once_recording("ok");
        let ret = do_request("POST", &url, "", &[], None);
        handle.join().unwrap();
        let req = recorded.lock().unwrap().clone().to_ascii_lowercase();
        assert!(req.contains("content-length: 0"), "wire: {req:?}");
        assert!(!req.contains("chunked"), "wire: {req:?}");
        assert_eq!(field(&ret, "status"), &NativeRet::Int(200));
    }

    #[test]
    fn an_empty_delete_body_sends_no_framing() {
        let (url, handle, recorded) = serve_once_recording("ok");
        let ret = do_request("DELETE", &url, "", &[], None);
        handle.join().unwrap();
        let req = recorded.lock().unwrap().clone().to_ascii_lowercase();
        assert!(!req.contains("content-length"), "wire: {req:?}");
        assert!(!req.contains("transfer-encoding"), "wire: {req:?}");
        assert_eq!(field(&ret, "status"), &NativeRet::Int(200));
    }

    #[test]
    fn a_non_standard_method_still_reaches_the_wire() {
        let (url, handle, recorded) = serve_once_recording("ok");
        let ret = do_request("FOO", &url, "", &[], None);
        handle.join().unwrap();
        let req = recorded.lock().unwrap().clone();
        assert!(req.starts_with("FOO "), "wire: {req:?}");
        assert_eq!(field(&ret, "status"), &NativeRet::Int(200));
    }

    #[test]
    fn a_400_status_is_a_normal_response_not_an_error() {
        let (url, handle) = serve_raw(
            b"HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 2\r\n\r\nno",
        );
        let ret = do_get(&url, None);
        handle.join().unwrap();
        assert_eq!(field(&ret, "status"), &NativeRet::Int(404));
        assert_eq!(field(&ret, "body"), &NativeRet::Bytes(b"no".to_vec()));
    }

    /// Serve a redirect chain: the first `hops` accepted sockets get a `302` to `/hop<i>`, the next
    /// one a `200` with body `done`. Non-blocking accept so the thread still ends when the client
    /// gives up early (over-cap test): it leaves after `hops + 1` sockets, 500 ms with no new socket
    /// once the first arrived, or a 5 s deadline.
    fn serve_redirect_chain(hops: usize) -> (String, thread::JoinHandle<()>) {
        use std::time::Instant;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut served = 0usize;
            let mut last = None::<Instant>;
            while served <= hops && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        let mut buf = [0u8; 1024];
                        let _ = stream.read(&mut buf);
                        let resp = if served < hops {
                            format!(
                                "HTTP/1.1 302 Found\r\nLocation: /hop{served}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            )
                        } else {
                            "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndone"
                                .to_string()
                        };
                        let _ = stream.write_all(resp.as_bytes());
                        served += 1;
                        last = Some(Instant::now());
                    }
                    Err(_) => {
                        if last.is_some_and(|t| t.elapsed() > Duration::from_millis(500)) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(5));
                    }
                }
            }
        });
        (format!("http://{addr}/"), handle)
    }

    #[test]
    fn a_seven_hop_redirect_chain_is_followed_like_cpython_and_go() {
        let (url, handle) = serve_redirect_chain(7);
        let ret = do_get(&url, None);
        handle.join().unwrap();
        assert_eq!(field(&ret, "status"), &NativeRet::Int(200));
        assert_eq!(field(&ret, "body"), &NativeRet::Bytes(b"done".to_vec()));
    }

    /// Reads one request; returns its request line, `None` on EOF.
    fn read_request(s: &mut std::net::TcpStream) -> Option<String> {
        let (head, _) = read_request_head_body(s)?;
        Some(head.lines().next().unwrap_or("").to_string())
    }

    /// Reads one request (head, then a `content-length` body); returns its head and body, `None` on EOF.
    fn read_request_head_body(s: &mut std::net::TcpStream) -> Option<(String, String)> {
        let mut data = Vec::new();
        let mut byte = [0u8; 1];
        while !data.ends_with(b"\r\n\r\n") {
            if s.read(&mut byte).ok()? == 0 {
                return None;
            }
            data.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&data).into_owned();
        let len = head
            .lines()
            .find_map(|l| {
                let l = l.to_ascii_lowercase();
                let v = l.strip_prefix("content-length:")?;
                Some(v.trim().parse::<usize>().unwrap_or(0))
            })
            .unwrap_or(0);
        let mut body = vec![0u8; len];
        s.read_exact(&mut body).ok()?;
        Some((head, String::from_utf8_lossy(&body).into_owned()))
    }

    /// Per connection: answer request 1, keep the socket open, then read request 2 and drop the socket
    /// without answering — a server closing an idle keep-alive connection as the request goes out.
    /// Each log push precedes the answer or the drop the client waits on, so the client's return
    /// orders the log without a sleep (same for `serve_drop_first_request`).
    fn serve_drop_second_request(
        respond: fn(&str) -> &'static [u8],
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let lg = Arc::clone(&log);
        thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                let lg = Arc::clone(&lg);
                thread::spawn(move || {
                    let Some(line) = read_request(&mut stream) else {
                        return;
                    };
                    lg.lock().unwrap().push(line.clone());
                    let _ = stream.write_all(respond(&line));
                    if let Some(line2) = read_request(&mut stream) {
                        lg.lock().unwrap().push(line2);
                    }
                    drop(stream);
                });
            }
        });
        (format!("http://{addr}/"), log)
    }

    fn ok_empty(_: &str) -> &'static [u8] {
        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"
    }

    #[test]
    fn a_request_dropped_on_a_reused_connection_is_retried_iff_go_would_retry_it() {
        // (method, body, headers, retried) — Go's `Request.isReplayable`.
        #[allow(clippy::type_complexity)]
        let cases: &[(&str, &str, &[(&str, &str)], bool)] = &[
            ("GET", "", &[], true),
            ("HEAD", "", &[], true),
            ("OPTIONS", "", &[], true),
            ("TRACE", "", &[], true),
            ("PUT", "x", &[], false),
            ("DELETE", "", &[], false),
            ("POST", "x", &[], false),
            ("POST", "", &[], false),
            ("PATCH", "x", &[], false),
            ("POST", "x", &[("Idempotency-Key", "k")], true),
            ("DELETE", "", &[("X-Idempotency-Key", "k")], true),
        ];
        let mut wrong = Vec::new();
        for (method, body, hdrs, retried) in cases {
            let (url, log) = serve_drop_second_request(ok_empty);
            // Setup: one request opens the pooled connection.
            let _ = do_get(&url, None);
            let headers: Vec<(String, String)> = hdrs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            let ret = do_request(method, &url, body, &headers, None);
            let got = (!matches!(ret, NativeRet::Err(_)), log.lock().unwrap().len());
            let want = if *retried { (true, 3) } else { (false, 2) };
            if got != want {
                wrong.push(format!(
                    "{method} body={body:?} headers={hdrs:?}: (ok, requests) = {got:?}, want {want:?}, ret {ret:?}"
                ));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("; "));
    }

    /// The request lines a fixture logged, cut to `METHOD /path`.
    fn logged(log: &Mutex<Vec<String>>) -> Vec<String> {
        log.lock()
            .unwrap()
            .iter()
            .map(|l| {
                l.rsplit_once(' ')
                    .map_or(l.as_str(), |(a, _)| a)
                    .to_string()
            })
            .collect()
    }

    fn redirect_root_to_a(line: &str) -> &'static [u8] {
        if line.starts_with("GET / ") {
            b"HTTP/1.1 302 Found\r\nLocation: /a\r\nContent-Length: 0\r\n\r\n"
        } else {
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok"
        }
    }

    #[test]
    fn a_redirect_hop_dropped_on_a_reused_connection_is_retried_alone() {
        let (url, log) = serve_drop_second_request(redirect_root_to_a);
        let ret = do_get(&url, None);
        assert!(matches!(ret, NativeRet::Ok(_)), "got {ret:?}");
        assert_eq!(field(&ret, "body"), &NativeRet::Bytes(b"ok".to_vec()));
        assert_eq!(logged(&log), ["GET /", "GET /a", "GET /a"]);
    }

    fn see_other_r_to_a(line: &str) -> &'static [u8] {
        if line.starts_with("POST /r ") {
            b"HTTP/1.1 303 See Other\r\nLocation: /a\r\nContent-Length: 0\r\n\r\n"
        } else {
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok"
        }
    }

    #[test]
    fn a_get_hop_after_a_post_303_dropped_on_a_reused_connection_is_retried_alone() {
        let (url, log) = serve_drop_second_request(see_other_r_to_a);
        let ret = do_request("POST", &format!("{url}r"), "x", &[], None);
        assert!(matches!(ret, NativeRet::Ok(_)), "got {ret:?}");
        assert_eq!(logged(&log), ["POST /r", "GET /a", "GET /a"]);
    }

    fn redirect_to_root(_: &str) -> &'static [u8] {
        b"HTTP/1.1 302 Found\r\nLocation: /\r\nContent-Length: 0\r\n\r\n"
    }

    #[test]
    fn a_redirect_loop_dropped_on_a_reused_connection_still_stops_at_too_many_redirects() {
        let (url, _log) = serve_drop_second_request(redirect_to_root);
        match do_get(&url, None) {
            NativeRet::Err(m) => assert!(m.contains("too many redirects"), "message: {m}"),
            other => panic!("expected Err, got {other:?}"),
        }
    }

    /// Per connection: read request 1, log it, drop the socket without answering.
    fn serve_drop_first_request() -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let lg = Arc::clone(&log);
        thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                if let Some(line) = read_request(&mut stream) {
                    lg.lock().unwrap().push(line);
                }
            }
        });
        (format!("http://{addr}/"), log)
    }

    #[test]
    fn a_request_dropped_on_a_fresh_connection_is_err_and_not_retried() {
        let (url, log) = serve_drop_first_request();
        let ret = do_get(&url, None);
        match ret {
            NativeRet::Err(m) => assert!(m.contains("io: Peer disconnected"), "message: {m}"),
            other => panic!("expected Err, got {other:?}"),
        }
        assert_eq!(logged(&log), ["GET /"]);
    }

    #[test]
    fn a_twelve_hop_redirect_chain_stops_with_too_many_redirects() {
        let (url, handle) = serve_redirect_chain(12);
        let ret = do_get(&url, None);
        handle.join().unwrap();
        match ret {
            NativeRet::Err(m) => assert!(m.contains("too many redirects"), "message: {m}"),
            other => panic!("expected Err, got {other:?}"),
        }
    }

    /// Per connection, keep-alive: log `METHOD /path[ body]` for each request, and drop the request to
    /// `drop_path` once, unanswered, when it is a connection's second or later request. `/r` answers
    /// `status` with `Location: /a` (`200` when `status` is 0); every other path answers `200`. Every
    /// response has `Content-Length: 0`, so each connection goes back to the pool.
    fn serve_redirect_grid(
        status: u16,
        drop_path: &'static str,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        use std::sync::atomic::{AtomicBool, Ordering};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let dropped = Arc::new(AtomicBool::new(false));
        let lg = Arc::clone(&log);
        thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                let (lg, dropped) = (Arc::clone(&lg), Arc::clone(&dropped));
                thread::spawn(move || {
                    for n in 0.. {
                        let Some((head, body)) = read_request_head_body(&mut stream) else {
                            return;
                        };
                        let line: Vec<&str> = head.split(' ').take(2).collect();
                        let mut entry = line.join(" ");
                        if !body.is_empty() {
                            entry = format!("{entry} {body}");
                        }
                        lg.lock().unwrap().push(entry);
                        if line[1] == drop_path && n >= 1 && !dropped.swap(true, Ordering::SeqCst) {
                            return;
                        }
                        let resp = if line[1] == "/r" && status != 0 {
                            format!(
                                "HTTP/1.1 {status} X\r\nLocation: /a\r\nContent-Length: 0\r\n\r\n"
                            )
                        } else {
                            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_string()
                        };
                        let _ = stream.write_all(resp.as_bytes());
                    }
                });
            }
        });
        (format!("http://{addr}/"), log)
    }

    #[test]
    fn a_dropped_redirect_hop_is_retried_iff_go_would_retry_that_hop() {
        // (original method, redirect status (0 = none), dropped hop, ok, request log). Measured with
        // Go 1.27.0 `net/http` against this fixture rebuilt in Go (TICKET-221). "first" drops the
        // request to `/r`, "redirected" the hop to `/a`; `POST+key` carries `Idempotency-Key`.
        let cases: &[(&str, u16, &str, bool, &str)] = &[
            ("GET", 0, "first", true, "GET /r, GET /r"),
            ("GET", 301, "first", true, "GET /r, GET /r, GET /a"),
            ("GET", 301, "redirected", true, "GET /r, GET /a, GET /a"),
            ("GET", 302, "first", true, "GET /r, GET /r, GET /a"),
            ("GET", 302, "redirected", true, "GET /r, GET /a, GET /a"),
            ("GET", 303, "first", true, "GET /r, GET /r, GET /a"),
            ("GET", 303, "redirected", true, "GET /r, GET /a, GET /a"),
            ("GET", 307, "first", true, "GET /r, GET /r, GET /a"),
            ("GET", 307, "redirected", true, "GET /r, GET /a, GET /a"),
            ("GET", 308, "first", true, "GET /r, GET /r, GET /a"),
            ("GET", 308, "redirected", true, "GET /r, GET /a, GET /a"),
            ("HEAD", 0, "first", true, "HEAD /r, HEAD /r"),
            ("HEAD", 301, "first", true, "HEAD /r, HEAD /r, HEAD /a"),
            ("HEAD", 301, "redirected", true, "HEAD /r, HEAD /a, HEAD /a"),
            ("HEAD", 302, "first", true, "HEAD /r, HEAD /r, HEAD /a"),
            ("HEAD", 302, "redirected", true, "HEAD /r, HEAD /a, HEAD /a"),
            ("HEAD", 303, "first", true, "HEAD /r, HEAD /r, HEAD /a"),
            ("HEAD", 303, "redirected", true, "HEAD /r, HEAD /a, HEAD /a"),
            ("HEAD", 307, "first", true, "HEAD /r, HEAD /r, HEAD /a"),
            ("HEAD", 307, "redirected", true, "HEAD /r, HEAD /a, HEAD /a"),
            ("HEAD", 308, "first", true, "HEAD /r, HEAD /r, HEAD /a"),
            ("HEAD", 308, "redirected", true, "HEAD /r, HEAD /a, HEAD /a"),
            ("POST", 0, "first", false, "POST /r x"),
            ("POST", 301, "first", false, "POST /r x"),
            ("POST", 301, "redirected", true, "POST /r x, GET /a, GET /a"),
            ("POST", 302, "first", false, "POST /r x"),
            ("POST", 302, "redirected", true, "POST /r x, GET /a, GET /a"),
            ("POST", 303, "first", false, "POST /r x"),
            ("POST", 303, "redirected", true, "POST /r x, GET /a, GET /a"),
            ("POST", 307, "first", false, "POST /r x"),
            ("POST", 307, "redirected", false, "POST /r x, POST /a x"),
            ("POST", 308, "first", false, "POST /r x"),
            ("POST", 308, "redirected", false, "POST /r x, POST /a x"),
            ("PUT", 0, "first", false, "PUT /r x"),
            ("PUT", 301, "first", false, "PUT /r x"),
            ("PUT", 301, "redirected", true, "PUT /r x, GET /a, GET /a"),
            ("PUT", 302, "first", false, "PUT /r x"),
            ("PUT", 302, "redirected", true, "PUT /r x, GET /a, GET /a"),
            ("PUT", 303, "first", false, "PUT /r x"),
            ("PUT", 303, "redirected", true, "PUT /r x, GET /a, GET /a"),
            ("PUT", 307, "first", false, "PUT /r x"),
            ("PUT", 307, "redirected", false, "PUT /r x, PUT /a x"),
            ("PUT", 308, "first", false, "PUT /r x"),
            ("PUT", 308, "redirected", false, "PUT /r x, PUT /a x"),
            ("DELETE", 0, "first", false, "DELETE /r"),
            ("DELETE", 301, "first", false, "DELETE /r"),
            (
                "DELETE",
                301,
                "redirected",
                true,
                "DELETE /r, GET /a, GET /a",
            ),
            ("DELETE", 302, "first", false, "DELETE /r"),
            (
                "DELETE",
                302,
                "redirected",
                true,
                "DELETE /r, GET /a, GET /a",
            ),
            ("DELETE", 303, "first", false, "DELETE /r"),
            (
                "DELETE",
                303,
                "redirected",
                true,
                "DELETE /r, GET /a, GET /a",
            ),
            ("DELETE", 307, "first", false, "DELETE /r"),
            ("DELETE", 307, "redirected", false, "DELETE /r, DELETE /a"),
            ("DELETE", 308, "first", false, "DELETE /r"),
            ("DELETE", 308, "redirected", false, "DELETE /r, DELETE /a"),
            ("POST+key", 0, "first", true, "POST /r x, POST /r x"),
            (
                "POST+key",
                301,
                "first",
                true,
                "POST /r x, POST /r x, GET /a",
            ),
            (
                "POST+key",
                301,
                "redirected",
                true,
                "POST /r x, GET /a, GET /a",
            ),
            (
                "POST+key",
                302,
                "first",
                true,
                "POST /r x, POST /r x, GET /a",
            ),
            (
                "POST+key",
                302,
                "redirected",
                true,
                "POST /r x, GET /a, GET /a",
            ),
            (
                "POST+key",
                303,
                "first",
                true,
                "POST /r x, POST /r x, GET /a",
            ),
            (
                "POST+key",
                303,
                "redirected",
                true,
                "POST /r x, GET /a, GET /a",
            ),
            (
                "POST+key",
                307,
                "first",
                true,
                "POST /r x, POST /r x, POST /a x",
            ),
            (
                "POST+key",
                307,
                "redirected",
                true,
                "POST /r x, POST /a x, POST /a x",
            ),
            (
                "POST+key",
                308,
                "first",
                true,
                "POST /r x, POST /r x, POST /a x",
            ),
            (
                "POST+key",
                308,
                "redirected",
                true,
                "POST /r x, POST /a x, POST /a x",
            ),
        ];
        let mut wrong = Vec::new();
        for &(m, status, drop, ok, want) in cases {
            let (url, log) = serve_redirect_grid(status, if drop == "first" { "/r" } else { "/a" });
            if drop == "first" {
                // Setup: one request opens the pooled connection the dropped `/r` then reuses.
                let _ = do_get(&format!("{url}setup"), None);
            }
            let (method, headers) = match m {
                "POST+key" => (
                    "POST",
                    vec![("Idempotency-Key".to_string(), "k".to_string())],
                ),
                _ => (m, vec![]),
            };
            let body = if matches!(method, "POST" | "PUT") {
                "x"
            } else {
                ""
            };
            let ret = do_request(method, &format!("{url}r"), body, &headers, None);
            let mut sent = log.lock().unwrap().clone();
            if drop == "first" {
                sent.remove(0);
            }
            let got = (!matches!(ret, NativeRet::Err(_)), sent.join(", "));
            if got != (ok, want.to_string()) {
                wrong.push(format!(
                    "{m} {status} drop={drop}: got {got:?}, want ({ok}, {want:?})"
                ));
            }
        }
        assert!(
            wrong.is_empty(),
            "{} of {} cells wrong: {}",
            wrong.len(),
            cases.len(),
            wrong.join("; ")
        );
    }

    /// Serve `ln`, one request per connection: log `METHOD /path[ body]` and the request's
    /// `authorization`, `content-type`, `cookie`, `referer` and `x-custom` headers as sorted
    /// `name=value`, then answer the `(path, status, location)` route for the path, or `200`.
    fn serve_header_log(
        ln: TcpListener,
        routes: Vec<(&'static str, u16, String)>,
        log: Arc<Mutex<Vec<String>>>,
    ) {
        thread::spawn(move || {
            while let Ok((mut s, _)) = ln.accept() {
                let Some((head, body)) = read_request_head_body(&mut s) else {
                    continue;
                };
                let mut lines = head.lines();
                let line: Vec<&str> = lines.next().unwrap_or("").split(' ').take(2).collect();
                let mut entry = line.join(" ");
                if !body.is_empty() {
                    entry = format!("{entry} {body}");
                }
                let mut hs: Vec<String> = lines
                    .filter_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        let k = k.trim().to_ascii_lowercase();
                        [
                            "authorization",
                            "content-type",
                            "cookie",
                            "referer",
                            "x-custom",
                        ]
                        .contains(&k.as_str())
                        .then(|| format!("{k}={}", v.trim()))
                    })
                    .collect();
                hs.sort();
                for h in hs {
                    entry = format!("{entry} {h}");
                }
                log.lock().unwrap().push(entry);
                let resp = match routes.iter().find(|(p, _, _)| Some(p) == line.get(1)) {
                    Some((_, status, loc)) => format!(
                        "HTTP/1.1 {status} X\r\nLocation: {loc}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    ),
                    None => "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string(),
                };
                let _ = s.write_all(resp.as_bytes());
            }
        });
    }

    #[cfg(target_os = "linux")] // 127.0.0.2 is a second loopback host on Linux only.
    #[test]
    fn redirect_hops_carry_gos_headers_and_drop_credentials_after_a_host_change() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let la = TcpListener::bind("127.0.0.1:0").unwrap();
        let lb = TcpListener::bind("127.0.0.1:0").unwrap();
        let lc = TcpListener::bind("127.0.0.2:0").unwrap();
        let [a, b, c] = [&la, &lb, &lc].map(|l| format!("http://{}", l.local_addr().unwrap()));
        serve_header_log(la, vec![("/r", 307, format!("{b}/s"))], Arc::clone(&log));
        serve_header_log(lb, vec![("/s", 303, format!("{c}/t"))], Arc::clone(&log));
        serve_header_log(lc, vec![("/t", 302, format!("{a}/u"))], Arc::clone(&log));
        let headers: Vec<(String, String)> = [
            ("Authorization", "Bearer t"),
            ("Cookie", "c=1"),
            ("Content-Type", "text/plain"),
            ("X-Custom", "v"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let ret = do_request("POST", &format!("{a}/r"), "x", &headers, None);
        assert_eq!(field(&ret, "status"), &NativeRet::Int(200));
        // Measured with Go 1.27.0 `net/http` on the same chain (TICKET-221): a 307 keeps the method,
        // body and every header; a 303 drops the body and `content-type`; leaving the first host's
        // domain drops `authorization` and `cookie` for every later hop; each hop's `referer` is the
        // previous hop's URL.
        assert_eq!(
            *log.lock().unwrap(),
            [
                "POST /r x authorization=Bearer t content-type=text/plain cookie=c=1 x-custom=v"
                    .to_string(),
                format!(
                    "POST /s x authorization=Bearer t content-type=text/plain cookie=c=1 referer={a}/r x-custom=v"
                ),
                format!("GET /t referer={b}/s x-custom=v"),
                format!("GET /u referer={c}/t x-custom=v"),
            ]
        );
    }

    #[test]
    fn ten_redirects_are_followed_and_an_eleventh_is_too_many_redirects() {
        let (url, handle) = serve_redirect_chain(10);
        let ret = do_get(&url, None);
        handle.join().unwrap();
        assert_eq!(field(&ret, "body"), &NativeRet::Bytes(b"done".to_vec()));
        let (url, handle) = serve_redirect_chain(11);
        let ret = do_get(&url, None);
        handle.join().unwrap();
        match ret {
            NativeRet::Err(m) => assert!(m.contains("too many redirects"), "message: {m}"),
            other => panic!("expected Err, got {other:?}"),
        }
    }

    #[test]
    fn a_redirect_status_without_a_location_is_the_response_like_go() {
        let (url, handle) =
            serve_raw(b"HTTP/1.1 302 Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\nno");
        let ret = do_get(&url, None);
        handle.join().unwrap();
        assert_eq!(field(&ret, "status"), &NativeRet::Int(302));
        assert_eq!(field(&ret, "body"), &NativeRet::Bytes(b"no".to_vec()));
    }

    #[test]
    fn a_redirect_to_an_unparsable_location_is_err_naming_the_location_like_go() {
        let (url, handle) = serve_raw(
            b"HTTP/1.1 302 Found\r\nLocation: http://[x/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        let ret = do_get(&url, None);
        handle.join().unwrap();
        match ret {
            NativeRet::Err(m) => assert!(
                m.contains("failed to parse Location header"),
                "message: {m}"
            ),
            other => panic!("expected Err, got {other:?}"),
        }
    }
}
