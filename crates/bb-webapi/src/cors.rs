//! The HTTP side of Fetch for script requests: response tainting and the request's origin
//! (§3.2, §4.1 main fetch), redirects (§4.4 HTTP-redirect fetch), CORS-preflight requests
//! and their checks (§4.8), the CORS check (§4.9) and CORS-filtered responses (§2.2.6).
//!
//! `net.rs` keeps a [`RequestState`] per fetch()/XHR request to an HTTP(S) URL. The
//! transport is asked not to follow redirects: each hop comes back here, is checked, and
//! is sent again (after a new preflight when it needs one). A cors-mode request to another
//! origin carries an `Origin` header and its response is exposed, as a "cors" response,
//! only if the server allows it. There is no CORS-preflight cache yet: each such request
//! is preflighted unless the CORS-preflight cache (§4.7) has its method and headers.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use bb_url::Url;

use crate::net::{CacheMode, Credentials, HttpRequest, HttpResponse, RedirectMode};

/// Fetch §2.2.5 response tainting.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tainting {
    Basic,
    Cors,
    Opaque,
}

/// A script request's Fetch state across its redirects.
#[derive(Clone, Debug)]
pub struct RequestState {
    /// The request as it now is (its URL is the current URL).
    pub req: HttpRequest,
    /// The client's serialized origin.
    pub origin: String,
    pub mode: String,
    /// The request's own redirect mode (the transport gets "manual").
    pub redirect: RedirectMode,
    /// Credentials mode "include".
    pub include: bool,
    /// §4.4 step 14: set after a cross-origin hop from another origin; the origin is then
    /// serialized as "null".
    pub tainted_origin: bool,
    pub tainting: Tainting,
    pub redirects: u32,
    /// The next send needs a CORS preflight first.
    pub preflight: bool,
    /// The client's storage partition (the preflight cache's network partition key).
    pub partition: String,
}

/// What a response means for the request.
pub enum Step {
    /// The fetch's response (or network error).
    Done(Box<Result<HttpResponse, String>>),
    /// A redirect was followed: send the state's request again.
    Redirect,
}

fn same_origin(a: &Url, origin: &str) -> bool {
    a.origin().serialize() == origin
}

impl RequestState {
    /// Main fetch for the request's URL; Err for a request its mode refuses.
    pub fn new(
        req: HttpRequest,
        origin: String,
        mode: &str,
        include: bool,
        partition: String,
    ) -> Result<Self, String> {
        let redirect = req.redirect;
        let mut s = RequestState {
            partition,
            req,
            origin,
            mode: mode.to_string(),
            redirect,
            include,
            tainted_origin: false,
            tainting: Tainting::Basic,
            redirects: 0,
            preflight: false,
        };
        s.main_fetch()?;
        Ok(s)
    }

    /// The request's serialized origin as it is sent and checked.
    pub fn serialized_origin(&self) -> String {
        if self.tainted_origin {
            "null".into()
        } else {
            self.origin.clone()
        }
    }

    /// Fetch §4.1 main fetch step 12 (response tainting) for the current URL, and whether
    /// a preflight is due (step 12's "use-CORS-preflight" case and §4.3 step 4.1).
    fn main_fetch(&mut self) -> Result<(), String> {
        let url = &self.req.url;
        if self.mode == "navigate" || (same_origin(url, &self.origin) && self.tainting == Tainting::Basic) {
            self.preflight = false;
            return Ok(());
        }
        match self.mode.as_str() {
            "same-origin" => Err(format!("{} is cross-origin for a same-origin request", url.href())),
            "no-cors" => {
                if self.redirect != RedirectMode::Follow {
                    return Err("a no-cors request to another origin must follow redirects".into());
                }
                self.tainting = Tainting::Opaque;
                Ok(())
            }
            _ => {
                self.tainting = Tainting::Cors;
                self.preflight = needs_preflight(&self.req) && !self.cached();
                Ok(())
            }
        }
    }

    /// The request to hand the transport: with its `Origin` header (§3.2), and redirects
    /// left to [`RequestState::on_response`].
    pub fn outgoing(&self) -> HttpRequest {
        let mut req = self.req.clone();
        let wanted = self.tainting == Tainting::Cors || !matches!(req.method.as_str(), "GET" | "HEAD");
        if wanted && !req.headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("origin")) {
            req.headers.push(("origin".into(), self.serialized_origin()));
        }
        req.redirect = RedirectMode::Manual;
        req
    }

    /// The CORS-preflight request for the current request (§4.8 steps 1–5).
    pub fn preflight_request(&self) -> HttpRequest {
        preflight_request(&self.req, &self.serialized_origin())
    }

    /// Whether the preflight's response allows the current request (§4.8 steps 7–8); if
    /// so, its answer goes into the CORS-preflight cache (steps 9–11).
    pub fn preflight_allows(&self, resp: &HttpResponse) -> Result<(), String> {
        if let Err(e) = preflight_check(resp, &self.req, &self.serialized_origin(), self.include) {
            self.clear_cache();
            return Err(e);
        }
        let max_age = single(resp, "access-control-max-age")
            .and_then(|v| v.parse::<u64>().ok())
            .map_or(Duration::from_secs(5), |s| Duration::from_secs(s.min(MAX_AGE_LIMIT)));
        if max_age.is_zero() {
            return Ok(());
        }
        let mut methods = values(resp, "access-control-allow-methods");
        if methods.is_empty() && !safelisted_method(&self.req.method) {
            methods.push(self.req.method.clone());
        }
        let headers: Vec<String> = values(resp, "access-control-allow-headers")
            .into_iter()
            .map(|h| h.to_ascii_lowercase())
            .collect();
        let expires = Instant::now() + max_age;
        let mut cache = PREFLIGHT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let key = self.cache_key();
        for (kind, items) in [(CacheKind::Method, methods), (CacheKind::Header, headers)] {
            for item in items {
                cache.retain(|e| !(e.key == key && e.kind == kind && e.item == item));
                cache.push(CacheEntry { key: key.clone(), kind, item, expires });
            }
        }
        Ok(())
    }

    fn cache_key(&self) -> CacheKey {
        (self.partition.clone(), self.serialized_origin(), self.req.url.href_without_fragment(), self.include)
    }

    /// §4.7 "method/header-name cache entry match" for everything the request needs.
    fn cached(&self) -> bool {
        let key = self.cache_key();
        let now = Instant::now();
        let mut cache = PREFLIGHT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|e| e.expires > now);
        let has = |kind: CacheKind, item: &str| {
            cache.iter().any(|e| {
                e.key == key
                    && e.kind == kind
                    && (e.item == item || (e.item == "*" && !self.include && item != "authorization"))
            })
        };
        (safelisted_method(&self.req.method) || has(CacheKind::Method, &self.req.method))
            && unsafe_header_names(&self.req.headers).iter().all(|n| has(CacheKind::Header, n))
    }

    /// §4.7 "clear cache entries": a request that failed CORS forgets the URL's entries.
    fn clear_cache(&self) {
        let (partition, origin, url, _) = self.cache_key();
        let mut cache = PREFLIGHT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|e| !(e.key.0 == partition && e.key.1 == origin && e.key.2 == url));
    }

    /// Fetch §4.3 HTTP fetch steps 4.4 and 8: the CORS check on a cors-tainted response,
    /// then a redirect to follow, or the final response (CORS-filtered when cors).
    pub fn on_response(&mut self, mut resp: HttpResponse) -> Step {
        if self.tainting == Tainting::Cors {
            if let Err(e) = cors_check(&resp, &self.serialized_origin(), self.include) {
                self.clear_cache();
                return Step::Done(Box::new(Err(format!("CORS: {e}"))));
            }
        }
        let location = matches!(resp.status, 301 | 302 | 303 | 307 | 308)
            .then(|| {
                resp.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("location")).map(|(_, v)| v.clone())
            })
            .flatten();
        let Some(location) = location else {
            if self.tainting == Tainting::Cors {
                resp.headers = filter_headers(&resp, self.include);
            }
            return Step::Done(Box::new(Ok(resp)));
        };
        match self.redirect {
            RedirectMode::Error => {
                return Step::Done(Box::new(Err("redirect forbidden by redirect mode".into())))
            }
            // The fetch's opaque-redirect response.
            RedirectMode::Manual => return Step::Done(Box::new(Ok(resp))),
            RedirectMode::Follow => {}
        }
        match self.follow(&resp, &location) {
            Ok(()) => Step::Redirect,
            Err(e) => Step::Done(Box::new(Err(e))),
        }
    }

    /// §4.4 HTTP-redirect fetch steps 3–17 for a redirect to `location`.
    fn follow(&mut self, resp: &HttpResponse, location: &str) -> Result<(), String> {
        let mut next = Url::parse_with_base(location, Some(&resp.url))
            .map_err(|_| format!("the redirect location {location} isn't a URL"))?;
        if next.fragment().is_none() {
            next.set_fragment(self.req.url.fragment());
        }
        if !matches!(next.scheme(), "http" | "https") {
            return Err(format!("a redirect to {} isn't an HTTP(S) URL", next.href()));
        }
        if self.redirects >= 20 {
            return Err("too many redirects".into());
        }
        self.redirects += 1;
        let credentials = !next.username().is_empty() || !next.password().is_empty();
        if self.mode == "cors" && credentials && !same_origin(&next, &self.origin) {
            return Err("a CORS redirect to a URL with credentials".into());
        }
        if self.tainting == Tainting::Cors && credentials {
            return Err("a CORS redirect to a URL with credentials".into());
        }
        let method = self.req.method.clone();
        if (matches!(resp.status, 301 | 302) && method == "POST")
            || (resp.status == 303 && !matches!(method.as_str(), "GET" | "HEAD"))
        {
            self.req.method = "GET".into();
            self.req.body = None;
            self.req.headers.retain(|(k, _)| {
                !matches!(
                    k.to_ascii_lowercase().as_str(),
                    "content-encoding" | "content-language" | "content-location" | "content-type"
                )
            });
        }
        let current = self.req.url.origin().serialize();
        let next_origin = next.origin().serialize();
        if current != next_origin {
            // Step 13: CORS non-wildcard request-header names don't cross origins.
            self.req.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
            if current != self.origin {
                self.tainted_origin = true;
            }
        }
        // The Origin header is set again for the next hop by `outgoing`.
        self.req.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("origin"));
        // Main fetch replaced the referrer with what this hop was sent (it can't grow back
        // later), and step 15 takes a Referrer-Policy the redirect response gives.
        let policy = bb_url::referrer::Policy::parse(&self.req.referrer_policy).unwrap_or_default();
        self.req.referrer = self
            .req
            .referrer
            .take()
            .and_then(|source| bb_url::referrer::determine(&source, &self.req.url, policy));
        let given = resp
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("referrer-policy"))
            .flat_map(|(_, v)| v.split(','))
            .map(|t| t.trim_matches([' ', '\t']))
            .rfind(|t| !t.is_empty() && bb_url::referrer::Policy::parse(t).is_some());
        if let Some(token) = given {
            self.req.referrer_policy = token.to_ascii_lowercase();
        }
        self.req.url = next;
        self.main_fetch()
    }
}

/// The longest Access-Control-Max-Age honoured (Fetch §4.8 lets user agents cap it).
const MAX_AGE_LIMIT: u64 = 2 * 60 * 60;

/// (network partition key, serialized origin, URL, credentials) of §4.7 cache entries.
type CacheKey = (String, String, String, bool);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CacheKind {
    Method,
    Header,
}

/// A CORS-preflight cache entry (§4.7): a method or header name a preflight allowed.
struct CacheEntry {
    key: CacheKey,
    kind: CacheKind,
    item: String,
    expires: Instant,
}

/// The user agent's CORS-preflight cache.
static PREFLIGHT_CACHE: Mutex<Vec<CacheEntry>> = Mutex::new(Vec::new());

/// Fetch §2.2.2 CORS-safelisted method.
pub fn safelisted_method(m: &str) -> bool {
    matches!(m, "GET" | "HEAD" | "POST")
}

/// Fetch §2.2.2 "CORS-safelisted request-header" for one header (the 128-byte rule
/// included; the 1024-byte total is checked by [`unsafe_header_names`]).
fn safelisted_header(name: &str, value: &str) -> bool {
    if name == "range" {
        return simple_range(value);
    }
    crate::net::no_cors_safelisted(name, value)
}

/// Fetch §2.2.2 "simple range header value": `bytes=` start `-` optional end.
fn simple_range(v: &str) -> bool {
    let Some(rest) = v.strip_prefix("bytes=") else { return false };
    let Some((start, end)) = rest.split_once('-') else { return false };
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    !start.is_empty()
        && digits(start)
        && digits(end)
        && (end.is_empty() || start.parse::<u64>().ok() <= end.parse::<u64>().ok())
}

/// Fetch §2.2.2 "CORS-unsafe request-header names": sorted, lowercase, without duplicates.
pub fn unsafe_header_names(headers: &[(String, String)]) -> Vec<String> {
    let mut unsafe_names = Vec::new();
    let mut safelisted = Vec::new();
    let mut total = 0usize;
    for (name, value) in headers {
        let name = name.to_ascii_lowercase();
        if safelisted_header(&name, value) {
            total += value.len();
            safelisted.push(name);
        } else {
            unsafe_names.push(name);
        }
    }
    if total > 1024 {
        unsafe_names.extend(safelisted);
    }
    unsafe_names.sort();
    unsafe_names.dedup();
    unsafe_names
}

/// Fetch §4.1 main fetch step 12 (the "use-CORS-preflight flag" set aside): a cors-mode
/// request needs a preflight when its method isn't safelisted or it has CORS-unsafe
/// request headers.
pub fn needs_preflight(req: &HttpRequest) -> bool {
    !safelisted_method(&req.method) || !unsafe_header_names(&req.headers).is_empty()
}

/// Fetch §4.8 step 1–5: the CORS-preflight request for `req`.
pub fn preflight_request(req: &HttpRequest, origin: &str) -> HttpRequest {
    let mut headers = vec![
        ("accept".to_string(), "*/*".to_string()),
        ("origin".to_string(), origin.to_string()),
        ("access-control-request-method".to_string(), req.method.clone()),
    ];
    let names = unsafe_header_names(&req.headers);
    if !names.is_empty() {
        headers.push(("access-control-request-headers".to_string(), names.join(",")));
    }
    HttpRequest {
        method: "OPTIONS".into(),
        url: req.url.clone(),
        headers,
        body: None,
        // §4.8: a preflight never carries credentials.
        credentials: Credentials::Omit,
        allowed_origin: None,
        // A redirected preflight isn't ok (§4.8 step 7): don't follow it.
        redirect: RedirectMode::Manual,
        cache: CacheMode::NoStore,
        referrer: req.referrer.clone(),
        referrer_policy: req.referrer_policy.clone(),
        keepalive: false,
        site_for_cookies: None,
    }
}

/// A response header's values (Fetch "get, decode, and split"), lowercased names.
fn values(resp: &HttpResponse, name: &str) -> Vec<String> {
    resp.headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case(name))
        .flat_map(|(_, v)| v.split(',').map(|s| s.trim_matches([' ', '\t']).to_string()).collect::<Vec<_>>())
        .filter(|s| !s.is_empty())
        .collect()
}

/// The single value of a response header, or None when absent or combined from several.
fn single(resp: &HttpResponse, name: &str) -> Option<String> {
    let all: Vec<&String> =
        resp.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v).collect();
    match all.as_slice() {
        [one] => Some(one.trim_matches([' ', '\t']).to_string()),
        _ => None,
    }
}

/// Fetch §4.9 CORS check.
pub fn cors_check(resp: &HttpResponse, origin: &str, include: bool) -> Result<(), String> {
    let Some(allow) = single(resp, "access-control-allow-origin") else {
        return Err("the response has no (single) Access-Control-Allow-Origin header".into());
    };
    if !include && allow == "*" {
        return Ok(());
    }
    if allow != origin {
        return Err(format!("Access-Control-Allow-Origin {allow} doesn't allow {origin}"));
    }
    if !include {
        return Ok(());
    }
    if single(resp, "access-control-allow-credentials").as_deref() != Some("true") {
        return Err("credentials aren't allowed (Access-Control-Allow-Credentials)".into());
    }
    Ok(())
}

/// Fetch §4.8 steps 7–8: whether the preflight's response allows `req`.
pub fn preflight_check(
    resp: &HttpResponse,
    req: &HttpRequest,
    origin: &str,
    include: bool,
) -> Result<(), String> {
    if !(200..300).contains(&resp.status) {
        return Err(format!("the CORS preflight got HTTP {}", resp.status));
    }
    cors_check(resp, origin, include)?;
    // Step 7.3: the lists must parse (each item an HTTP token).
    let methods = values(resp, "access-control-allow-methods");
    let headers: Vec<String> =
        values(resp, "access-control-allow-headers").into_iter().map(|h| h.to_ascii_lowercase()).collect();
    let token = |s: &String| s.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
    if !methods.iter().all(token) || !headers.iter().all(token) {
        return Err("the CORS preflight's Access-Control-Allow-Methods or -Headers isn't a token list".into());
    }
    let wildcard = |list: &[String]| !include && list.iter().any(|m| m == "*");
    // Step 7.5: methods compare byte-for-byte (safelisted ones are always allowed).
    if !safelisted_method(&req.method) && !methods.contains(&req.method) && !wildcard(&methods) {
        return Err(format!("the method {} isn't allowed by the CORS preflight", req.method));
    }
    // Step 7.6: each CORS-unsafe header name must be allowed; `authorization` needs naming
    // even with the wildcard.
    for name in unsafe_header_names(&req.headers) {
        let listed = headers.contains(&name);
        if !listed && (name == "authorization" || !wildcard(&headers)) {
            return Err(format!("the header {name} isn't allowed by the CORS preflight"));
        }
    }
    Ok(())
}

/// Fetch §2.2.6 CORS-filtered response: the CORS-safelisted response headers and those
/// Access-Control-Expose-Headers names (all, for `*` without credentials).
pub fn filter_headers(resp: &HttpResponse, include: bool) -> Vec<(String, String)> {
    let exposed: Vec<String> =
        values(resp, "access-control-expose-headers").into_iter().map(|h| h.to_ascii_lowercase()).collect();
    let all = !include && exposed.iter().any(|h| h == "*");
    resp.headers
        .iter()
        .filter(|(k, _)| {
            let k = k.to_ascii_lowercase();
            if k == "set-cookie" || k == "set-cookie2" {
                return false;
            }
            all || matches!(
                k.as_str(),
                "cache-control"
                    | "content-language"
                    | "content-length"
                    | "content-type"
                    | "expires"
                    | "last-modified"
                    | "pragma"
            ) || exposed.contains(&k)
        })
        .cloned()
        .collect()
}
