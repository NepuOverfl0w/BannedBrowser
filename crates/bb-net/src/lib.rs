//! `bb-net` — BannedBrowser's networking layer.
//!
//! * HTTP/1.1 client with keep-alive connection pooling, chunked transfer
//!   coding, `Content-Length`, and `gzip`/`deflate`/`br` content codings.
//! * HTTPS through `rustls` (ring provider, webpki roots + extra CA files).
//! * HTTP `CONNECT` proxies from `HTTPS_PROXY`/`HTTP_PROXY`/`NO_PROXY`.
//! * Redirects (up to 20), timeouts and cancellation.
//! * `file:`, `data:` and `about:` schemes.
//! * Encoding detection for HTML (BOM → Content-Type → `<meta>` prescan →
//!   fallback), see [`encoding`].

pub mod cache;
pub mod cookies;
pub mod data_url;
pub mod encoding;
mod file;
pub mod h2;
pub mod headers;
mod http;
pub mod mime;
mod proxy;
pub mod psl;
pub mod referrer;
pub mod storage;
mod tls;
pub mod ws;

pub use headers::Headers;
pub use mime::{parse_content_type, ContentType};
pub use tls::CertificateProblem;

use bb_url::Url;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The User-Agent string BannedBrowser sends.
#[cfg(target_os = "windows")]
pub const USER_AGENT: &str =
    concat!("Mozilla/5.0 (Windows NT 10.0; Win64; x64) BannedBrowser/", env!("CARGO_PKG_VERSION"));
/// The User-Agent string BannedBrowser sends.
#[cfg(target_os = "macos")]
pub const USER_AGENT: &str =
    concat!("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) BannedBrowser/", env!("CARGO_PKG_VERSION"));
/// The User-Agent string BannedBrowser sends.
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub const USER_AGENT: &str =
    concat!("Mozilla/5.0 (X11; Linux x86_64) BannedBrowser/", env!("CARGO_PKG_VERSION"));

/// What kind of failure a fetch hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetErrorKind {
    InvalidUrl,
    UnsupportedScheme,
    Dns,
    Connect,
    /// TLS handshake failed because the certificate is not trusted.
    Certificate,
    Tls,
    Timeout,
    Cancelled,
    Protocol,
    TooManyRedirects,
    FileNotFound,
    Io,
    /// Blocked by policy (e.g. tracking protection, HTTPS-only).
    Blocked,
    /// A cache-only request has no usable stored response.
    CacheMiss,
}

/// A fetch error with a human-readable message.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{kind:?}: {message}")]
pub struct NetError {
    pub kind: NetErrorKind,
    pub message: String,
    /// For `NetErrorKind::Certificate`: the certificate that failed and why.
    pub certificate: Option<Box<CertificateProblem>>,
}

impl NetError {
    pub fn new(kind: NetErrorKind, message: impl Into<String>) -> Self {
        NetError { kind, message: message.into(), certificate: None }
    }
}

pub type NetResult<T> = Result<T, NetError>;

/// A cancellation token shared between the requester and the fetch.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }
    /// A token that reads (and sets) a flag the caller shares.
    pub fn from_flag(flag: Arc<AtomicBool>) -> Self {
        CancelToken(flag)
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Progress callback: (bytes received so far, total if known).
pub type ProgressFn = Arc<dyn Fn(u64, Option<u64>) + Send + Sync>;

/// An outgoing request.
#[derive(Clone)]
pub struct Request {
    pub url: Url,
    pub method: String,
    pub headers: Headers,
    pub body: Option<Vec<u8>>,
    /// Follow redirects (up to [`MAX_REDIRECTS`]).
    pub follow_redirects: bool,
    /// Overall deadline for the whole fetch.
    pub timeout: Duration,
    pub cancel: CancelToken,
    pub progress: Option<ProgressFn>,
    /// Send and store cookies (`false` for requests that must not carry them).
    pub credentials: bool,
    /// Restrict credentials to this origin, permanently omitting them after a
    /// cross-origin redirect. None means the boolean alone controls credentials.
    pub credentials_origin: Option<bb_url::Origin>,
    /// Fetch same-origin mode: reject before transport to any other origin,
    /// including intermediate redirects.
    pub allowed_origin: Option<bb_url::Origin>,
    /// Asked about each URL that it is redirected to: false ends the fetch there.
    pub redirects_to: Option<RedirectFilter>,
    /// Who asked for this request, for SameSite cookie rules (and the cache partition).
    pub cookie_context: cookies::CookieContext,
    /// How this request uses the HTTP cache.
    pub cache_mode: cache::CacheMode,
    /// Managed referrer state, recomputed/reduced before each redirect hop.
    pub referrer: Option<referrer::Referrer>,
    /// Stream the final response instead of collecting its body: the sink gets the head
    /// (with an empty body) as soon as it arrives, then the decoded body piece by piece; it
    /// returns false to stop (the fetch then fails as cancelled). The returned response's
    /// body is empty and its `streamed` is set. A redirect the fetch follows is not final.
    pub stream: Option<StreamSink>,
}

/// Decides about the URLs that a request is redirected to (see [`Request::redirects_to`]).
pub type RedirectFilter = Arc<dyn Fn(&Url) -> bool + Send + Sync>;

/// What a streamed response's sink is given (see [`Request::stream`]).
pub enum StreamPart<'a> {
    Head(&'a Response),
    Data(&'a [u8]),
}

/// Receives a streamed response; false stops it.
pub type StreamSink = Arc<dyn Fn(StreamPart<'_>) -> bool + Send + Sync>;

impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Request").field("method", &self.method).field("url", &self.url).finish()
    }
}

impl Request {
    pub fn get(url: Url) -> Self {
        Request {
            url,
            method: "GET".into(),
            headers: Headers::new(),
            body: None,
            follow_redirects: true,
            timeout: Duration::from_secs(60),
            cancel: CancelToken::new(),
            progress: None,
            credentials: true,
            credentials_origin: None,
            allowed_origin: None,
            redirects_to: None,
            cookie_context: cookies::CookieContext::default(),
            cache_mode: cache::CacheMode::Default,
            referrer: None,
            stream: None,
        }
    }

    pub fn post(url: Url, content_type: &str, body: Vec<u8>) -> Self {
        let mut r = Self::get(url);
        r.method = "POST".into();
        r.headers.set("Content-Type", content_type);
        r.body = Some(body);
        r
    }
}

/// A received response (after redirects and content decoding).
#[derive(Debug, Clone)]
pub struct Response {
    /// Final URL after redirects.
    pub url: Url,
    /// Every URL visited, in order (first is the request URL).
    pub url_list: Vec<Url>,
    pub status: u16,
    pub status_text: String,
    pub headers: Headers,
    /// Decoded body (content codings removed).
    pub body: Vec<u8>,
    /// Whether the response came over a TLS connection.
    pub secure: bool,
    /// Whether it came from the network or the HTTP cache.
    pub cache: cache::CacheStatus,
    /// The whole body arrived (false when the connection ended early).
    pub complete: bool,
    /// The protocol it came over: "HTTP/1.1", "HTTP/1.0", "HTTP/2", or "" (not HTTP).
    pub version: &'static str,
    /// Its body went to the request's stream sink (`Request::stream`) as it arrived.
    pub streamed: bool,
    /// When each phase of the exchange happened (Resource Timing); empty when it didn't
    /// come over the network.
    pub timing: Timing,
}

/// When the phases of an HTTP exchange happened (the instants Resource Timing reports). A
/// reused connection has no lookup or connect phases.
#[derive(Debug, Clone, Default)]
pub struct Timing {
    pub domain_lookup_start: Option<std::time::Instant>,
    pub domain_lookup_end: Option<std::time::Instant>,
    pub connect_start: Option<std::time::Instant>,
    /// After the TLS handshake, when there is one.
    pub connect_end: Option<std::time::Instant>,
    pub secure_connection_start: Option<std::time::Instant>,
    pub request_start: Option<std::time::Instant>,
    /// The response head arrived.
    pub response_start: Option<std::time::Instant>,
    pub response_end: Option<std::time::Instant>,
    /// The body's size as it came over the network (before content decoding).
    pub encoded_body_size: u64,
}

impl Response {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// Parsed `Content-Type`, if present.
    pub fn content_type(&self) -> Option<ContentType> {
        self.headers.get("content-type").map(parse_content_type)
    }

    pub(crate) fn synthetic(url: Url, status: u16, content_type: &str, body: Vec<u8>) -> Response {
        let mut headers = Headers::new();
        headers.set("Content-Type", content_type);
        headers.set("Content-Length", &body.len().to_string());
        Response {
            url_list: vec![url.clone()],
            url,
            status,
            status_text: if status == 200 { "OK".into() } else { String::new() },
            headers,
            body,
            secure: false,
            cache: cache::CacheStatus::Network,
            complete: true,
            version: "",
            streamed: false,
            timing: Timing::default(),
        }
    }
}

/// Maximum redirects followed (Fetch §4.4 step 5 uses 20).
pub const MAX_REDIRECTS: usize = 20;

/// Handler for `about:` URLs: given the path (e.g. `"blank"`), returns
/// `(content_type, body)`.
pub type AboutHandler = Arc<dyn Fn(&str) -> Option<(String, Vec<u8>)> + Send + Sync>;

/// Client configuration.
#[derive(Clone, Default)]
pub struct ClientConfig {
    /// Extra PEM CA bundles to trust in addition to the webpki roots.
    pub extra_ca_files: Vec<std::path::PathBuf>,
    /// Ignore proxy environment variables.
    pub no_proxy_env: bool,
    pub about_handler: Option<AboutHandler>,
    /// Send `DNT: 1` and `Sec-GPC: 1`.
    pub do_not_track: bool,
    /// Override the `User-Agent` header (default: [`USER_AGENT`]).
    pub user_agent: Option<String>,
    /// The HTTP cache (none: every request goes to the network).
    pub cache: Option<Arc<cache::HttpCache>>,
    /// Don't offer HTTP/2 (ALPN `h2`); every connection uses HTTP/1.1.
    pub no_http2: bool,
}

impl ClientConfig {
    /// The `User-Agent` this client sends.
    pub fn user_agent(&self) -> &str {
        self.user_agent.as_deref().unwrap_or(USER_AGENT)
    }
}

/// A shareable HTTP client with a keep-alive connection pool. Cloning is cheap: clones
/// share the pool, cookies, cache and TLS state, and (unless made by [`Client::for_tab`]) the
/// session storage.
#[derive(Clone)]
pub struct Client(Arc<ClientInner>, Arc<storage::WebStorage>);

impl std::ops::Deref for Client {
    type Target = ClientInner;
    fn deref(&self) -> &ClientInner {
        &self.0
    }
}

/// A client's shared state.
static NEXT_CLIENT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub struct ClientInner {
    config: ClientConfig,
    tls: tls::TlsContext,
    proxies: proxy::ProxyConfig,
    pool: Mutex<http::Pool>,
    /// Signalled when a connection attempt finishes (requests to the same origin wait for it,
    /// so they can share an HTTP/2 connection).
    pool_changed: std::sync::Condvar,
    /// This client's cookies (one client per browsing profile; private windows have their own).
    cookies: cookies::CookieJar,
    /// Its pages' localStorage, by origin (shared and partitioned like the cookies).
    storage: storage::WebStorage,
    /// Unique in the process: names the client's storage partition for state kept outside
    /// it (service worker registrations).
    id: u64,
}

impl Client {
    pub fn new(config: ClientConfig) -> Self {
        let mut ca_files = config.extra_ca_files.clone();
        // Honour the conventional SSL_CERT_FILE variable (corporate / test CAs).
        if let Some(p) = std::env::var_os("SSL_CERT_FILE") {
            ca_files.push(p.into());
        }
        let tls = tls::TlsContext::new(&ca_files, !config.no_http2);
        let proxies =
            if config.no_proxy_env { proxy::ProxyConfig::default() } else { proxy::ProxyConfig::from_env() };
        let inner = ClientInner {
            config,
            tls,
            proxies,
            pool: Mutex::new(http::Pool::default()),
            pool_changed: std::sync::Condvar::new(),
            cookies: cookies::CookieJar::new(),
            storage: storage::WebStorage::new(),
            id: NEXT_CLIENT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        };
        Client(Arc::new(inner), Arc::new(storage::WebStorage::new()))
    }

    /// The storage partition this client's pages share (one per profile, one per private
    /// window), as a name unique in the process.
    pub fn partition(&self) -> String {
        format!("client-{}", self.0.id)
    }

    /// Trust a certificate that failed verification, for its host only and only that exact
    /// certificate, for the rest of the session (the "Accept the Risk and Continue" button).
    pub fn add_certificate_exception(&self, problem: &CertificateProblem) {
        self.tls.add_exception(&problem.host, &problem.der);
    }

    /// The `User-Agent` this client sends.
    pub fn user_agent(&self) -> &str {
        self.config.user_agent()
    }

    /// This client for a new tab: the same profile with session storage of its own (HTML
    /// §12.2.3: a top-level traversable's), which lasts for all the pages loaded with it.
    pub fn for_tab(&self) -> Client {
        Client(self.0.clone(), Arc::new(storage::WebStorage::new()))
    }

    /// The tab's sessionStorage areas.
    pub fn session_storage(&self) -> &storage::WebStorage {
        &self.1
    }

    /// This client's localStorage areas.
    pub fn storage(&self) -> &storage::WebStorage {
        &self.storage
    }

    /// This client's cookie jar.
    pub fn cookies(&self) -> &cookies::CookieJar {
        &self.cookies
    }

    /// This client's HTTP cache, if it has one.
    pub fn cache(&self) -> Option<&cache::HttpCache> {
        self.config.cache.as_deref()
    }

    /// The value the HTTP layer sends for a request header the request doesn't set itself.
    pub(crate) fn default_request_header(&self, name: &str) -> Option<String> {
        let n = name.to_ascii_lowercase();
        http::DEFAULT_HEADERS
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&n))
            .map(|(_, v)| v.to_string())
            .or_else(|| (n == "user-agent").then(|| self.config.user_agent().to_string()))
    }

    /// One HTTP(S) exchange through the cache (RFC 9111; see `cache.rs`).
    fn http_cached(&self, req: &Request, deadline: std::time::Instant) -> NetResult<Response> {
        use cache::{CacheMode, CacheStatus, Plan};
        let only_if_cached = req.cache_mode == CacheMode::OnlyIfCached;
        let cache_miss =
            || NetError::new(NetErrorKind::CacheMiss, "no response available for cache-only request");
        if only_if_cached && !matches!(req.method.as_str(), "GET" | "HEAD") {
            return Err(cache_miss());
        }
        let Some(c) = self.config.cache.as_deref() else {
            return if only_if_cached { Err(cache_miss()) } else { http::fetch(self, req, deadline) };
        };
        let defaults = |n: &str| self.default_request_header(n);
        if !matches!(req.method.as_str(), "GET" | "HEAD" | "OPTIONS" | "TRACE") {
            // §4.4: a non-error response to an unsafe method invalidates the target URI and the
            // same-origin Location / Content-Location.
            let resp = http::fetch(self, req, deadline)?;
            if resp.status < 400 {
                c.remove(&cache::key(req));
                for h in ["location", "content-location"] {
                    if let Some(u) = resp.headers.get(h).and_then(|v| req.url.join(v.trim()).ok()) {
                        if u.origin().same_origin(&req.url.origin()) {
                            let mut r = req.clone();
                            r.url = u;
                            c.remove(&cache::key(&r));
                        }
                    }
                }
            }
            return Ok(resp);
        }
        let conditional =
            ["if-none-match", "if-modified-since", "if-match", "if-unmodified-since", "if-range"]
                .iter()
                .any(|h| req.headers.contains(h));
        // A streamed response isn't kept (its body never collects), nor answered from the
        // cache.
        if !matches!(req.method.as_str(), "GET" | "HEAD")
            || (conditional && !only_if_cached)
            || req.cache_mode == CacheMode::NoStore
            || req.stream.is_some()
        {
            return http::fetch(self, req, deadline);
        }
        let key = cache::key(req);
        let now = cookies::now();
        match cache::plan(c, &key, req, req.cache_mode, now, &defaults) {
            Plan::Use(meta) => {
                if let Some(body) = c.body(&key) {
                    return Ok(cache::response_from(&meta, body, req, now, CacheStatus::Hit));
                }
            }
            Plan::Validate(cond) => {
                let mut r = req.clone();
                for (k, v) in cond {
                    r.headers.set(k, &v);
                }
                let t0 = cookies::now();
                let resp = http::fetch(self, &r, deadline)?;
                let t1 = cookies::now();
                if resp.status == 304 {
                    if let Some(meta) = c.freshen(&key, &resp.headers, t0, t1) {
                        if let Some(body) = c.body(&key) {
                            let mut out =
                                cache::response_from(&meta, body, req, t1, CacheStatus::Revalidated);
                            // Cookies always come from the network response.
                            for sc in resp.headers.get_all("set-cookie") {
                                out.headers.append("Set-Cookie", sc);
                            }
                            return Ok(out);
                        }
                    }
                    // The entry vanished meanwhile: ask again without conditions.
                } else {
                    self.store_or_forget(c, &key, req, &resp, t0, t1);
                    return Ok(resp);
                }
            }
            Plan::Network => {}
        }
        // Fetch §4.6 HTTP-network-or-cache fetch: a cache-only miss (including
        // a missing/corrupt body after metadata lookup) is a network error,
        // never an opportunity to fall back to a network exchange.
        if only_if_cached {
            return Err(cache_miss());
        }
        let t0 = cookies::now();
        let resp = http::fetch(self, req, deadline)?;
        self.store_or_forget(c, &key, req, &resp, t0, cookies::now());
        Ok(resp)
    }

    fn store_or_forget(
        &self,
        c: &cache::HttpCache,
        key: &str,
        req: &Request,
        resp: &Response,
        t0: i64,
        t1: i64,
    ) {
        if cache::storable(req, resp) {
            c.store(key, req, resp, t0, t1, &|n: &str| self.default_request_header(n));
        } else {
            c.remove(key);
        }
    }

    /// Perform a fetch, following redirects if requested.
    pub fn fetch(&self, req: Request) -> NetResult<Response> {
        let sink = req.stream.clone();
        let mut resp = self.fetch_hops(req)?;
        // A streamed request whose response didn't stream (data:, file:, about:): hand it
        // over whole.
        if let (Some(sink), false) = (sink, resp.streamed) {
            let body = std::mem::take(&mut resp.body);
            resp.streamed = true;
            if !sink(StreamPart::Head(&resp)) || (!body.is_empty() && !sink(StreamPart::Data(&body))) {
                return Err(NetError::new(NetErrorKind::Cancelled, "cancelled"));
            }
        }
        Ok(resp)
    }

    fn fetch_hops(&self, req: Request) -> NetResult<Response> {
        let deadline = std::time::Instant::now() + req.timeout;
        let mut req = req;
        // Fetch §4.6: cache modes also constrain intermediary caches. Preserve
        // author-supplied fields rather than replacing their directives.
        match req.cache_mode {
            cache::CacheMode::NoCache => {
                if !req.headers.contains("cache-control") {
                    req.headers.append("Cache-Control", "max-age=0");
                }
            }
            cache::CacheMode::NoStore | cache::CacheMode::Reload => {
                if !req.headers.contains("pragma") {
                    req.headers.append("Pragma", "no-cache");
                }
                if !req.headers.contains("cache-control") {
                    req.headers.append("Cache-Control", "no-cache");
                }
            }
            _ => {}
        }
        let mut url_list = vec![req.url.clone()];
        let mut credentials_tainted = false;
        for _ in 0..=MAX_REDIRECTS {
            if req.cancel.is_cancelled() {
                return Err(NetError::new(NetErrorKind::Cancelled, "cancelled"));
            }
            // Fetch §4.1 permits an initial data: URL without an origin check;
            // it does not give a cross-origin redirect the same exemption.
            if !(url_list.len() == 1 && req.url.scheme() == "data")
                && req.allowed_origin.as_ref().is_some_and(|origin| !origin.same_origin(&req.url.origin()))
            {
                return Err(NetError::new(NetErrorKind::Blocked, "cross-origin request in same-origin mode"));
            }
            if !req.headers.valid_request() {
                return Err(NetError::new(NetErrorKind::Protocol, "invalid request header bytes"));
            }
            // Fetch §2.9 / §4.1: reject bad ports before any transport, including
            // each redirect hop (a proxy does not bypass this restriction).
            if bb_url::port::is_bad_port(&req.url) {
                return Err(NetError::new(NetErrorKind::Blocked, "request blocked: restricted port"));
            }
            let http = matches!(req.url.scheme(), "http" | "https");
            if let Some(referrer) = &mut req.referrer {
                req.headers.remove("referer");
                if http {
                    if let Some(value) = referrer.for_hop(&req.url) {
                        req.headers.set("Referer", &value);
                    }
                }
            }
            if req.credentials_origin.as_ref().is_some_and(|origin| !origin.same_origin(&req.url.origin())) {
                credentials_tainted = true;
            }
            // Fetch §4.5: same-origin credentials require basic response
            // tainting; returning from a cross-origin hop cannot make it basic.
            let credentials = req.credentials && !credentials_tainted;
            let mut ctx = req.cookie_context.clone();
            ctx.method = req.method.clone();
            if http && credentials {
                // RFC 6265bis §5.8.3: the Cookie header for this hop.
                match self.cookies.cookie_header(&req.url, &ctx) {
                    Some(c) => req.headers.set("Cookie", &c),
                    None => req.headers.remove("cookie"),
                }
            }
            if !credentials {
                // Do not carry a Cookie header selected for a preceding hop.
                req.headers.remove("cookie");
            }
            let mut resp = self.fetch_one(&req, deadline)?;
            if http && credentials {
                // Every response in a redirect chain may set cookies (§5.7).
                for h in resp.headers.get_all("set-cookie") {
                    self.cookies.store(&req.url, h, &ctx);
                }
            }
            let is_redirect = matches!(resp.status, 301 | 302 | 303 | 307 | 308);
            if !(req.follow_redirects && is_redirect) {
                resp.url_list = url_list;
                return Ok(resp);
            }
            let Some(loc) = resp.headers.get("location") else {
                resp.url_list = url_list;
                return Ok(resp);
            };
            if let Some(referrer) = &mut req.referrer {
                referrer.redirect_policy(&resp.headers);
            }
            // Fetch §2.2.6 "location URL": UTF-8 decode the field's bytes before
            // parsing. Headers themselves retain their isomorphic byte strings.
            let location_bytes = headers::encode_value(loc)
                .ok_or_else(|| NetError::new(NetErrorKind::Protocol, "non-byte redirect location"))?;
            let location = String::from_utf8_lossy(&location_bytes);
            let next = req.url.join(location.trim_matches([' ', '\t'])).map_err(|e| {
                NetError::new(NetErrorKind::Protocol, format!("bad redirect location {loc:?}: {e}"))
            })?;
            // Fetch https://fetch.spec.whatwg.org/#http-redirect-fetch:
            // an HTTP redirect cannot switch to a non-HTTP(S) scheme. In
            // particular, a web response must never redirect into local files.
            if !matches!(next.scheme(), "http" | "https") {
                return Err(NetError::new(NetErrorKind::Blocked, "non-HTTP redirect target"));
            }
            if req.redirects_to.as_ref().is_some_and(|allows| !allows(&next)) {
                return Err(NetError::new(NetErrorKind::Blocked, "a policy refuses the redirect"));
            }
            // Fetch §4.4 HTTP-redirect fetch, steps 11–13.
            if (matches!(resp.status, 301 | 302) && req.method == "POST")
                || (resp.status == 303 && req.method != "GET" && req.method != "HEAD")
            {
                req.method = "GET".into();
                req.body = None;
                req.headers.remove("content-type");
                req.headers.remove("content-length");
            }
            if !next.origin().same_origin(&req.url.origin()) {
                req.headers.remove("authorization");
            }
            log::debug!("redirect {} -> {}", req.url, next);
            req.url = next.clone();
            url_list.push(next);
        }
        Err(NetError::new(NetErrorKind::TooManyRedirects, "too many redirects"))
    }

    fn fetch_one(&self, req: &Request, deadline: std::time::Instant) -> NetResult<Response> {
        match req.url.scheme() {
            "http" | "https" => self.http_cached(req, deadline),
            "data" => data_url::fetch(&req.url),
            "file" => file::fetch(&req.url),
            "about" => {
                let path = req.url.pathname();
                if let Some(h) = &self.config.about_handler {
                    if let Some((ct, body)) = h(&path) {
                        return Ok(Response::synthetic(req.url.clone(), 200, &ct, body));
                    }
                }
                if path == "blank" {
                    return Ok(Response::synthetic(
                        req.url.clone(),
                        200,
                        "text/html; charset=utf-8",
                        Vec::new(),
                    ));
                }
                Err(NetError::new(NetErrorKind::FileNotFound, format!("unknown page about:{path}")))
            }
            s => Err(NetError::new(NetErrorKind::UnsupportedScheme, format!("unsupported scheme {s}:"))),
        }
    }
}

/// Convenience: fetch a URL with a fresh default client.
pub fn get(url: &str) -> NetResult<Response> {
    let url = Url::parse(url).map_err(|e| NetError::new(NetErrorKind::InvalidUrl, e.to_string()))?;
    Client::new(ClientConfig::default()).fetch(Request::get(url))
}
