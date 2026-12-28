//! Networking from scripts: Fetch (Fetch Standard §5: Headers, Request, Response, fetch()),
//! XMLHttpRequest (XHR Standard), AbortController/AbortSignal (DOM §3), ProgressEvent, and
//! TextEncoder/TextDecoder (Encoding Standard §7).
//!
//! Requests go to the embedder: asynchronously when it supports that (`start_fetch`, then
//! `poll_fetches` from the event loop), otherwise through `fetch_sync` in a queued task.
//! Completions settle promises or advance XMLHttpRequests as tasks.

use std::rc::Rc;

use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::typed::TaKind;
use bb_js::vm::{realm, PropKey};
use bb_js::{JsResult, Value, Vm};
use bb_url::Url;

use crate::class::C;
use crate::exception::{make as dom_exception, throw};
use crate::host::*;
use crate::idl::{attr, attr_with, callee_slots, constant, op};

type R = JsResult<Value>;

/// Cookie/authentication policy for the embedder's transport. SameOrigin carries
/// the initiating origin, not the initial request URL's origin, across redirects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Credentials {
    Omit,
    SameOrigin(bb_url::Origin),
    Include,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedirectMode {
    Follow,
    Error,
    Manual,
}

fn redirect_mode(mode: &str) -> RedirectMode {
    match mode {
        "error" => RedirectMode::Error,
        "manual" => RedirectMode::Manual,
        _ => RedirectMode::Follow,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CacheMode {
    #[default]
    Default,
    NoStore,
    Reload,
    NoCache,
    ForceCache,
    OnlyIfCached,
}

fn cache_mode(mode: &str) -> CacheMode {
    match mode {
        "no-store" => CacheMode::NoStore,
        "reload" => CacheMode::Reload,
        "no-cache" => CacheMode::NoCache,
        "force-cache" => CacheMode::ForceCache,
        "only-if-cached" => CacheMode::OnlyIfCached,
        _ => CacheMode::Default,
    }
}

/// What a request's Fetch Metadata headers (Fetch Metadata §2) are made from: its mode,
/// destination, client origin, and the least related site of its URL list so far.
#[derive(Clone)]
pub struct FetchMeta {
    pub mode: String,
    pub destination: String,
    pub client: crate::frames::FrameOrigin,
    pub site: &'static str,
    /// The request's integrity metadata (Fetch §2.2.5), as it was when the fetch started.
    pub integrity: String,
    /// Its first URL, cryptographic nonce, and whether it is parser-inserted, for Content
    /// Security Policies.
    pub first: Url,
    pub nonce: String,
    pub parser_inserted: bool,
    /// It is a resource hint's.
    pub prefetch: bool,
}

impl FetchMeta {
    /// The request, now to `url`, as policies see it.
    fn policy_request<'a>(&'a self, url: &'a Url, redirected: bool) -> crate::csp::Request<'a> {
        crate::csp::Request {
            url,
            destination: if self.prefetch { crate::csp::PREFETCH } else { &self.destination },
            nonce: &self.nonce,
            integrity: &self.integrity,
            parser_inserted: self.parser_inserted,
            redirected,
        }
    }
}

/// An HTTP request scripts make.
#[derive(Clone, Debug)]
pub struct HttpRequest {
    pub method: String,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub credentials: Credentials,
    /// The transport must reject an initial or redirected URL outside this origin.
    pub allowed_origin: Option<bb_url::Origin>,
    pub redirect: RedirectMode,
    pub cache: CacheMode,
    pub referrer: Option<Url>,
    pub referrer_policy: String,
    pub keepalive: bool,
    /// The site for cookies of the request's client: its top-level document's URL (HTML
    /// §7.1.1 / RFC 6265bis §5.2, and the CHIPS partition key). None lets the embedder use
    /// its own page's.
    pub site_for_cookies: Option<Url>,
}

/// Its response (after redirects when following is enabled).
#[derive(Clone, Debug)]
pub struct HttpResponse {
    pub url: Url,
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// The body failed after the head arrived (Fetch: the response's body stream errors
    /// once `body`, what arrived, is read).
    pub body_error: Option<String>,
    /// How the response came over the network (Fetch's timing info, for Resource
    /// Timing); None when the transport doesn't say.
    pub timing: Option<NetTiming>,
}

/// A response's network timing (Fetch §2.2.4 "fetch timing info"): each phase as
/// milliseconds after the transport took the request. A phase that didn't happen (a
/// reused connection's lookup and connect, or TLS for http:) is None.
#[derive(Clone, Debug, Default)]
pub struct NetTiming {
    pub domain_lookup_start: Option<f64>,
    pub domain_lookup_end: Option<f64>,
    pub connect_start: Option<f64>,
    pub connect_end: Option<f64>,
    pub secure_connection_start: Option<f64>,
    pub request_start: Option<f64>,
    pub response_start: Option<f64>,
    pub response_end: Option<f64>,
    /// The body's size as received (before content decoding).
    pub encoded_body_size: u64,
    pub cache: CacheState,
    /// The ALPN protocol ID: "http/1.1", "h2", or "" when unknown.
    pub protocol: String,
}

/// What the HTTP cache had to do with a response (Fetch §2.2.6 "cache state").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CacheState {
    /// It came over the network.
    #[default]
    Network,
    /// It came from the cache without a request.
    Local,
    /// It came from the cache after the server confirmed it (304 Not Modified).
    Validated,
}

impl CacheState {
    /// PerformanceResourceTiming's deliveryType (Resource Timing §4.3).
    pub(crate) fn delivery_type(self) -> &'static str {
        match self {
            Self::Network => "",
            Self::Local | Self::Validated => "cache",
        }
    }

    /// PerformanceResourceTiming's transferSize for a body of `encoded` bytes: 300 bytes
    /// stand for the headers, which are all that a 304 response has.
    pub(crate) fn transfer_size(self, encoded: f64) -> f64 {
        match self {
            Self::Network => encoded + 300.0,
            Self::Local => 0.0,
            Self::Validated => 300.0,
        }
    }
}

/// A response handed over as it arrives (`WorkerNet::fetch_streaming`): first its head,
/// with an empty body, then its body piece by piece.
pub enum StreamEvent<'a> {
    Head(Box<HttpResponse>),
    Data(&'a [u8]),
}

/// A request in flight, and what its completion settles.
pub enum Pending {
    /// fetch(): its promise's resolve and reject functions, and its abort signal.
    Fetch {
        resolve: Value,
        reject: Value,
        signal: Value,
        mode: String,
        url: Box<Url>,
        origin: crate::frames::FrameOrigin,
        head: bool,
        redirect: RedirectMode,
        integrity: String,
    },
    /// An XMLHttpRequest object.
    Xhr(ObjRef),
    /// An img element's image request (HTML §4.8.4.3), for one run of "update the image
    /// data"; true for a CORS request (the element has a crossorigin attribute).
    Image(NodeRef, u64, bool),
    /// An async external classic script's fetch (HTML §4.12.1.1); true for a CORS request
    /// (the element has a crossorigin attribute).
    Script(NodeRef, bool),
    /// One `src` URL of a FontFace (CSS Font Loading §2.2).
    Font(Box<crate::fonts::FontRequest>),
    /// A `<link rel=stylesheet>`'s style sheet, for run `.1` of its fetch; `.2`: a CORS
    /// request (HTML §4.6.7); `.3`: one of its `@import`s (CSS Cascade §2.1, initiator type
    /// "css").
    Style(NodeRef, u64, bool, bool),
    /// A preload, prefetch or modulepreload link's fetch, for run `.1`: (link, run, link
    /// type (`preload::PRELOAD` and the like), a CORS request, destination, initiator type).
    Preload(NodeRef, u64, u8, bool, &'static str, &'static str),
    /// A `<track>` element's WebVTT file, for run `.1` of its loading; `.2`: a CORS request
    /// (its media element has a crossorigin attribute) (HTML §4.8.11.11.2).
    Track(NodeRef, u64, bool),
    /// Reports sent to the endpoint at this URL (Reporting §3.5.2).
    Report(Box<Url>, bool),
}

fn slot(vm: &Vm, o: ObjRef, i: usize) -> Value {
    vm.host_obj(o).and_then(|h| h.slots.get(i).cloned()).unwrap_or_default()
}

fn set_slot(vm: &mut Vm, o: ObjRef, i: usize, v: Value) {
    if let Some(h) = vm.host_obj_mut(o) {
        if h.slots.len() <= i {
            h.slots.resize(i + 1, Value::Undefined);
        }
        h.slots[i] = v;
    }
}

fn obj_of(vm: &mut Vm, v: &Value, iface: C) -> JsResult<ObjRef> {
    // WebIDL §3.7.6: interface branding is independent of realm. These objects
    // carry all their state in traced object slots; no realm-local payload id
    // is interpreted using the caller's Host. Other interfaces still need the
    // owning host (notably AbortSignal's listeners).
    if matches!(iface, C::Headers | C::Request | C::Response) {
        return match slot_object(vm, v, iface) {
            Some(object) => Ok(object),
            None => vm.type_error(&format!("Illegal invocation: not a {}", crate::class::name(iface))),
        };
    }
    this_of(vm, v, iface)?;
    match v {
        Value::Object(o) => Ok(*o),
        _ => vm.type_error("Illegal invocation"),
    }
}

fn slot_object(vm: &Vm, value: &Value, iface: C) -> Option<ObjRef> {
    let Value::Object(object) = value else { return None };
    vm.host_obj(*object).filter(|host| crate::class::implements(host.class, iface)).map(|_| *object)
}

fn in_receiver_realm(vm: &mut Vm, object: ObjRef, operation: impl FnOnce(&mut Vm) -> R) -> R {
    let Some(realm) = vm.host_realm(object) else { return vm.type_error("not a platform object") };
    match vm.try_in_realm(realm, operation) {
        Some(result) => result,
        None => vm.type_error("the receiver's realm is gone"),
    }
}

fn new_obj(vm: &mut Vm, h: &Host, c: C, proto: Option<ObjRef>, slots: Vec<Value>) -> ObjRef {
    let o = vm.new_host_object(Some(proto.unwrap_or_else(|| h.proto(c))), c as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = slots;
    }
    o
}

fn proto_from(vm: &mut Vm, nt: ObjRef) -> JsResult<Option<ObjRef>> {
    Ok(match vm.get(nt, &PropKey::lit("prototype"))? {
        Value::Object(p) => Some(p),
        _ => None,
    })
}

/// A Uint8Array over a copy of `bytes`.
pub fn uint8_array(vm: &mut Vm, bytes: Vec<u8>) -> R {
    let buf = vm.new_array_buffer(bytes);
    let ctor = vm.realm.ta_ctors[TaKind::Uint8.index()];
    vm.construct(ctor, vec![Value::Object(buf)], None)
}

// ---- Headers (Fetch §5.2) ----

/// Header names (Fetch §2.2.2 "header name": a token).
/// Fetch §4.1 main fetch step 12 "should response to request be blocked due to its MIME
/// type?" for a script-like destination: a response whose MIME type is audio, image or
/// video, or text/csv, is a network error (it is never a script).
pub fn blocked_as_script(headers: &[(String, String)]) -> bool {
    let Some((_, v)) = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-type")) else {
        return false;
    };
    let essence = v.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    ["audio/", "image/", "video/"].iter().any(|p| essence.starts_with(p)) || essence == "text/csv"
}

/// A script's response, or a network error when its MIME type blocks it.
fn script_response(result: Result<HttpResponse, String>) -> Result<HttpResponse, String> {
    match result {
        Ok(r) if blocked_as_script(&r.headers) => Err("the response's MIME type isn't a script's".into()),
        r => r,
    }
}

/// Fetch §2.2.1 a method: a token.
pub(crate) fn is_method(m: &str) -> bool {
    valid_name(m)
}

/// Fetch §2.2.1 a forbidden method: CONNECT, TRACE or TRACK, ASCII case-insensitively.
pub(crate) fn is_forbidden_method(m: &str) -> bool {
    ["CONNECT", "TRACE", "TRACK"].iter().any(|f| m.eq_ignore_ascii_case(f))
}

/// Fetch §2.2.1 normalize a method: the standard methods byte-uppercased.
pub(crate) fn normalize_method(m: &str) -> String {
    let up = m.to_ascii_uppercase();
    if matches!(up.as_str(), "DELETE" | "GET" | "HEAD" | "OPTIONS" | "POST" | "PUT") {
        up
    } else {
        m.to_string()
    }
}

fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// Fetch §2.2.2 "normalize" a header value: strip leading and trailing HTTP whitespace.
fn normalize(v: &str) -> String {
    v.trim_matches(|c| matches!(c, ' ' | '\t' | '\n' | '\r')).to_string()
}

fn valid_value(v: &str) -> bool {
    v.chars().all(|c| (c as u32) <= 0xff && !matches!(c, '\0' | '\n' | '\r'))
}

/// Fetch §2.2.2 "no-CORS-safelisted request-header" and "CORS-unsafe request-header byte".
fn no_cors_header(name: &str, value: &str) -> bool {
    if value.chars().count() > 128 {
        return false;
    }
    let unsafe_byte = |byte| matches!(byte, 0..=8 | 10..=31 | 127 | b'"' | b'(' | b')' | b':' | b'<' | b'>' | b'?' | b'@' | b'[' | b'\\' | b']' | b'{' | b'}');
    match name {
        "accept" => !value.bytes().any(unsafe_byte),
        "accept-language" | "content-language" => {
            value.bytes().all(|byte| byte.is_ascii_alphanumeric() || b" *,-.;=".contains(&byte))
        }
        "content-type" => {
            if value.bytes().any(unsafe_byte) {
                return false;
            }
            let essence =
                value.split(';').next().unwrap_or("").trim_matches([' ', '\t']).to_ascii_lowercase();
            matches!(
                essence.as_str(),
                "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain"
            )
        }
        _ => false,
    }
}

/// [`no_cors_header`] for the CORS rules (`cors.rs`).
pub(crate) fn no_cors_safelisted(name: &str, value: &str) -> bool {
    no_cors_header(name, value)
}

/// Fetch §2.2.2 forbidden request-header names (their changes are ignored).
fn forbidden(n: &str, value: &str) -> bool {
    matches!(
        n,
        "accept-charset"
            | "accept-encoding"
            | "access-control-request-headers"
            | "access-control-request-method"
            | "connection"
            | "content-length"
            | "cookie"
            | "cookie2"
            | "date"
            | "dnt"
            | "expect"
            | "host"
            | "keep-alive"
            | "origin"
            | "referer"
            | "set-cookie"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "via"
    ) || n.starts_with("proxy-")
        || n.starts_with("sec-")
        || (matches!(n, "x-http-method" | "x-http-method-override" | "x-method-override")
            && has_forbidden_method(value))
}

/// Fetch §2.2.2 "getting, decoding, and splitting": commas in quoted strings
/// are not list separators. An override header is forbidden if any list item
/// is a forbidden method, ASCII case-insensitively.
fn has_forbidden_method(value: &str) -> bool {
    let forbidden = |part: &str| {
        let part = part.trim_matches([' ', '\t', '\r', '\n']);
        ["CONNECT", "TRACE", "TRACK"].iter().any(|method| part.eq_ignore_ascii_case(method))
    };
    let (mut start, mut quoted, mut escaped) = (0, false, false);
    for (index, ch) in value.char_indices() {
        if escaped {
            escaped = false;
        } else if quoted && ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            quoted = !quoted;
        } else if ch == ',' && !quoted {
            if forbidden(&value[start..index]) {
                return true;
            }
            start = index + 1;
        }
    }
    forbidden(&value[start..])
}

/// A Headers object's list: (lowercased name, value) in insertion order.
fn header_list(vm: &mut Vm, o: ObjRef) -> JsResult<Vec<(String, String)>> {
    let Value::Object(a) = slot(vm, o, 0) else { return Ok(Vec::new()) };
    let items = vm.list_from_array_like(&Value::Object(a))?;
    let mut out = Vec::with_capacity(items.len() / 2);
    for pair in items.chunks(2) {
        if let [k, v] = pair {
            out.push((rstr(vm, k)?, rstr(vm, v)?));
        }
    }
    Ok(out)
}

fn store_headers(vm: &mut Vm, o: ObjRef, l: &[(String, String)]) {
    let flat: Vec<Value> = l.iter().flat_map(|(k, v)| [js(k), js(v)]).collect();
    let a = vm.new_array(flat);
    set_slot(vm, o, 0, Value::Object(a));
}

/// "sort and combine" (Fetch §2.2.2): sorted names, values of equal names joined by ", "
/// (set-cookie stays separate).
fn sort_and_combine(l: &[(String, String)]) -> Vec<(String, String)> {
    let mut names: Vec<&String> = l.iter().map(|x| &x.0).collect();
    names.sort();
    names.dedup();
    let mut out = Vec::new();
    for n in names {
        if n == "set-cookie" {
            for (_, v) in l.iter().filter(|x| &x.0 == n) {
                out.push((n.clone(), v.clone()));
            }
        } else {
            let vals: Vec<&str> = l.iter().filter(|x| &x.0 == n).map(|x| x.1.as_str()).collect();
            out.push((n.clone(), vals.join(", ")));
        }
    }
    out
}

/// New Headers with `guard` ("none", "request", "request-no-cors", "response", "immutable").
pub fn new_headers(vm: &mut Vm, h: &Host, l: &[(String, String)], guard: &str) -> ObjRef {
    let o = new_obj(vm, h, C::Headers, None, vec![Value::Undefined, js(guard)]);
    store_headers(vm, o, l);
    o
}

fn guard_of(vm: &mut Vm, o: ObjRef) -> JsResult<String> {
    let g = slot(vm, o, 1);
    rstr(vm, &g)
}

/// Fetch §5.2 "append" a header to a Headers object.
fn headers_append(vm: &mut Vm, o: ObjRef, name: &str, value: &str) -> JsResult<()> {
    let value = normalize(value);
    if !valid_name(name) || !valid_value(&value) {
        return vm.type_error(&format!("invalid header {name}: {value}"));
    }
    let n = name.to_ascii_lowercase();
    let guard = guard_of(vm, o)?;
    match guard.as_str() {
        "immutable" => return vm.type_error("these headers can't be changed"),
        "request" if forbidden(&n, &value) => return Ok(()),
        "response" if n == "set-cookie" || n == "set-cookie2" => return Ok(()),
        _ => {}
    }
    let mut l = header_list(vm, o)?;
    if guard == "request-no-cors" {
        let existing: Vec<&str> =
            l.iter().filter(|(name, _)| *name == n).map(|(_, value)| value.as_str()).collect();
        let temporary =
            if existing.is_empty() { value.clone() } else { format!("{}, {value}", existing.join(", ")) };
        if !no_cors_header(&n, &temporary) {
            return Ok(());
        }
        // Fetch §5.1: remove privileged no-CORS request-headers.
        l.retain(|(name, _)| name != "range");
    }
    l.push((n, value));
    store_headers(vm, o, &l);
    Ok(())
}

/// Fill Headers from a HeadersInit (sequence of pairs, record, or Headers).
fn fill_headers(vm: &mut Vm, o: ObjRef, init: &Value) -> JsResult<()> {
    let entries = convert_headers_init(vm, init)?;
    fill_header_entries(vm, o, entries)
}

fn convert_headers_init(vm: &mut Vm, init: &Value) -> JsResult<Vec<Vec<String>>> {
    let Value::Object(io) = init else {
        if init.is_undefined() {
            return Ok(Vec::new());
        }
        return vm.type_error("headers must be an object");
    };
    let it_key = PropKey::Sym(vm.realm.sym_iterator.clone());
    let iter = vm.get(*io, &it_key)?;
    // WebIDL §3.2.12 / §3.2.15: convert HeadersInit completely before Fetch's
    // header validation. A Headers instance can override its own @@iterator.
    let mut entries = Vec::new();
    if !iter.is_nullish() {
        let iterator = vm.get_iterator_from_method(init, &iter)?;
        while let Some(pair) = vm.iter_step(iterator)? {
            let converted = (|| {
                if !matches!(pair, Value::Object(_)) {
                    return vm.type_error("a header pair must be an iterable object");
                }
                let pair_iterator = vm.get_iterator(&pair)?;
                let mut items = Vec::new();
                while let Some(value) = vm.iter_step(pair_iterator)? {
                    match byte_string(vm, &value) {
                        Ok(value) => items.push(value),
                        Err(error) => {
                            let _ = vm.iterator_close(pair_iterator);
                            return Err(error);
                        }
                    }
                }
                Ok(items)
            })();
            match converted {
                Ok(items) => entries.push(items),
                Err(error) => {
                    let _ = vm.iterator_close(iterator);
                    return Err(error);
                }
            }
        }
    } else {
        for k in vm.own_property_keys(*io)? {
            if vm.get_own_property(*io, &k)?.is_none_or(|d| d.enumerable != Some(true)) {
                continue;
            }
            let key = match &k {
                PropKey::Sym(symbol) => Value::Symbol(symbol.clone()),
                _ => js(&k.display()),
            };
            // ByteString conversion of the key precedes Get of its value.
            let name = byte_string(vm, &key)?;
            let v = vm.get(*io, &k)?;
            entries.push(vec![name, byte_string(vm, &v)?]);
        }
    }
    Ok(entries)
}

fn fill_header_entries(vm: &mut Vm, o: ObjRef, entries: Vec<Vec<String>>) -> JsResult<()> {
    for entry in entries {
        let [name, value] = entry.as_slice() else {
            return vm.type_error("each header must be a [name, value] pair");
        };
        headers_append(vm, o, name, value)?;
    }
    Ok(())
}

struct ResponseInit {
    headers: Vec<Vec<String>>,
    status: u16,
    status_text: String,
}

/// WebIDL ResponseInit conversion: dictionary members are read/converted in
/// lexicographic order before the Fetch initialization algorithm runs.
fn response_init(vm: &mut Vm, value: &Value) -> JsResult<ResponseInit> {
    if !value.is_nullish() && !matches!(value, Value::Object(_)) {
        return vm.type_error("ResponseInit must be a dictionary");
    }
    let headers = dict_get(vm, value, "headers")?;
    let headers = convert_headers_init(vm, &headers)?;
    let status = match dict_get(vm, value, "status")? {
        Value::Undefined => 200,
        status => vm.to_uint32(&status)? as u16,
    };
    let status_text = match dict_get(vm, value, "statusText")? {
        Value::Undefined => String::new(),
        text => byte_string(vm, &text)?,
    };
    Ok(ResponseInit { headers, status, status_text })
}

/// Fetch §5.5 "initialize a response", shared by the constructor and json().
fn initialize_response(
    vm: &mut Vm,
    h: &Host,
    proto: Option<ObjRef>,
    init: ResponseInit,
    body: Value,
    content_type: Option<&str>,
) -> R {
    if !(200..=599).contains(&init.status) {
        return vm.range_error("the status must be in 200–599");
    }
    // RFC 9112 §4: reason-phrase = *( HTAB / SP / VCHAR / obs-text ).
    if init
        .status_text
        .chars()
        .any(|ch| ch != '\t' && !((' '..='\u{7e}').contains(&ch) || ('\u{80}'..='\u{ff}').contains(&ch)))
    {
        return vm.type_error("invalid response status text");
    }
    let headers = new_headers(vm, h, &[], "response");
    fill_header_entries(vm, headers, init.headers)?;
    if !body.is_nullish() && matches!(init.status, 101 | 103 | 204 | 205 | 304) {
        return vm.type_error("this status can't have a body");
    }
    if let Some(content_type) = content_type {
        if !header_list(vm, headers)?.iter().any(|(name, _)| name == "content-type") {
            headers_append(vm, headers, "content-type", content_type)?;
        }
    }
    Ok(Value::Object(new_obj(
        vm,
        h,
        C::Response,
        proto,
        vec![
            Value::Number(init.status as f64),
            js(&init.status_text),
            Value::Object(headers),
            js(""),
            body,
            Value::Bool(false),
            js("default"),
            Value::Bool(false),
        ],
    )))
}

/// WebIDL §3.2.5 ByteString (header syntax validation happens later).
pub(crate) fn byte_string(vm: &mut Vm, value: &Value) -> JsResult<String> {
    let value = rstr(vm, value)?;
    if value.chars().any(|ch| ch as u32 > 255) {
        return vm.type_error("a header ByteString must contain only byte code units");
    }
    Ok(value)
}

pub fn headers_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("Headers requires 'new'") };
    let h = host(vm)?;
    let proto = proto_from(vm, nt)?;
    let o = new_obj(vm, &h, C::Headers, proto, vec![Value::Undefined, js("none")]);
    store_headers(vm, o, &[]);
    fill_headers(vm, o, &c.arg(0))?;
    Ok(Value::Object(o))
}

fn name_arg(vm: &mut Vm, v: &Value) -> JsResult<String> {
    let n = rstr(vm, v)?;
    if !valid_name(&n) {
        return vm.type_error(&format!("'{n}' is not a valid header name"));
    }
    Ok(n.to_ascii_lowercase())
}

pub fn setup_headers(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "append", 2, |vm, c| {
        let (n, v) = (rstr(vm, &c.arg(0))?, rstr(vm, &c.arg(1))?);
        let o = obj_of(vm, &c.this, C::Headers)?;
        headers_append(vm, o, &n, &v)?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "delete", 1, |vm, c| {
        let n = name_arg(vm, &c.arg(0))?;
        let o = obj_of(vm, &c.this, C::Headers)?;
        match guard_of(vm, o)?.as_str() {
            "immutable" => return vm.type_error("these headers can't be changed"),
            "request" if forbidden(&n, "") => return Ok(Value::Undefined),
            "request-no-cors"
                if !matches!(
                    n.as_str(),
                    "accept" | "accept-language" | "content-language" | "content-type" | "range"
                ) =>
            {
                return Ok(Value::Undefined)
            }
            "response" if matches!(n.as_str(), "set-cookie" | "set-cookie2") => return Ok(Value::Undefined),
            _ => {}
        }
        let mut l = header_list(vm, o)?;
        l.retain(|x| x.0 != n);
        if guard_of(vm, o)? == "request-no-cors" {
            l.retain(|(name, _)| name != "range");
        }
        store_headers(vm, o, &l);
        Ok(Value::Undefined)
    });
    op(vm, proto, "get", 1, |vm, c| {
        let n = name_arg(vm, &c.arg(0))?;
        let o = obj_of(vm, &c.this, C::Headers)?;
        let l = header_list(vm, o)?;
        let vals: Vec<&str> = l.iter().filter(|x| x.0 == n).map(|x| x.1.as_str()).collect();
        Ok(if vals.is_empty() { Value::Null } else { js(&vals.join(", ")) })
    });
    op(vm, proto, "getSetCookie", 0, |vm, c| {
        let o = obj_of(vm, &c.this, C::Headers)?;
        let l = header_list(vm, o)?;
        let vals = l.iter().filter(|x| x.0 == "set-cookie").map(|x| js(&x.1)).collect();
        Ok(Value::Object(vm.new_array(vals)))
    });
    op(vm, proto, "has", 1, |vm, c| {
        let n = name_arg(vm, &c.arg(0))?;
        let o = obj_of(vm, &c.this, C::Headers)?;
        let l = header_list(vm, o)?;
        Ok(Value::Bool(l.iter().any(|x| x.0 == n)))
    });
    op(vm, proto, "set", 2, |vm, c| {
        let n = name_arg(vm, &c.arg(0))?;
        let v = normalize(&rstr(vm, &c.arg(1))?);
        if !valid_value(&v) {
            return vm.type_error("invalid header value");
        }
        let o = obj_of(vm, &c.this, C::Headers)?;
        match guard_of(vm, o)?.as_str() {
            "immutable" => return vm.type_error("these headers can't be changed"),
            "request" if forbidden(&n, &v) => return Ok(Value::Undefined),
            "request-no-cors" if !no_cors_header(&n, &v) => return Ok(Value::Undefined),
            "response" if matches!(n.as_str(), "set-cookie" | "set-cookie2") => return Ok(Value::Undefined),
            _ => {}
        }
        let mut l = header_list(vm, o)?;
        match l.iter().position(|x| x.0 == n) {
            Some(i) => {
                l[i].1 = v;
                let mut k = i + 1;
                while k < l.len() {
                    if l[k].0 == n {
                        l.remove(k);
                    } else {
                        k += 1;
                    }
                }
            }
            None => l.push((n, v)),
        }
        if guard_of(vm, o)? == "request-no-cors" {
            l.retain(|(name, _)| name != "range");
        }
        store_headers(vm, o, &l);
        Ok(Value::Undefined)
    });
    op(vm, proto, "forEach", 1, |vm, c| {
        let f = c.arg(0);
        if !vm.is_callable(&f) {
            return vm.type_error("forEach needs a function");
        }
        let o = obj_of(vm, &c.this, C::Headers)?;
        let mut index = 0;
        loop {
            // WebIDL §3.6.10: value pairs are recomputed after each callback.
            let values = sort_and_combine(&header_list(vm, o)?);
            let Some((k, v)) = values.get(index) else { break };
            vm.call(&f, c.arg(1), vec![js(v), js(k), c.this.clone()])?;
            index += 1;
        }
        Ok(Value::Undefined)
    });
    let iterator_proto = vm.new_object_with_proto(Some(vm.realm.iterator_proto));
    op(vm, iterator_proto, "next", 0, headers_iterator_next);
    let tag = PropKey::Sym(vm.realm.sym_to_string_tag.clone());
    vm.heap
        .obj_mut(iterator_proto)
        .props
        .insert(tag, bb_js::vm::heap::Prop::data(js("Headers Iterator"), false, false, true));
    for (name, kind) in [("entries", 0.0), ("keys", 1.0), ("values", 2.0)] {
        let f = realm::native_with(
            vm,
            name,
            0,
            headers_iter,
            false,
            vec![Value::Number(kind), Value::Object(iterator_proto)],
        );
        vm.heap.obj_mut(proto).props.insert(
            PropKey::named(name),
            bb_js::vm::heap::Prop {
                slot: bb_js::vm::heap::Slot::Data(Value::Object(f)),
                writable: true,
                enumerable: true,
                configurable: true,
            },
        );
        if name == "entries" {
            let k = PropKey::Sym(vm.realm.sym_iterator.clone());
            vm.heap.obj_mut(proto).props.insert(k, bb_js::vm::heap::Prop::method(Value::Object(f)));
        }
    }
}

fn headers_iter(vm: &mut Vm, c: NativeCall) -> R {
    let data = callee_slots(vm, c.callee);
    let kind = data.first().cloned().unwrap_or(Value::Number(0.0));
    let proto = match data.get(1) {
        Some(Value::Object(proto)) => *proto,
        _ => return vm.type_error("missing Headers iterator prototype"),
    };
    let o = obj_of(vm, &c.this, C::Headers)?;
    let iterator = vm.new_host_object(Some(proto), HEADERS_ITERATOR, 0, false);
    if let Some(host) = vm.host_obj_mut(iterator) {
        host.slots = vec![Value::Object(o), Value::Number(0.0), kind];
    }
    Ok(Value::Object(iterator))
}

/// Internal WebIDL iterator brand; not a global interface or constructor.
const HEADERS_ITERATOR: u32 = 0xffff_0005;

/// WebIDL §3.6.10 / Fetch §5.1: traverse the live sorted-and-combined list by index.
fn headers_iterator_next(vm: &mut Vm, call: NativeCall) -> R {
    let Value::Object(iterator) = call.this else { return vm.type_error("not a Headers iterator") };
    if !vm.host_obj(iterator).is_some_and(|host| host.class == HEADERS_ITERATOR) {
        return vm.type_error("not a Headers iterator");
    }
    let Value::Object(headers) = slot(vm, iterator, 0) else {
        return Ok(vm.iter_result(Value::Undefined, true));
    };
    let index = match slot(vm, iterator, 1) {
        Value::Number(index) => index as usize,
        _ => 0,
    };
    let values = sort_and_combine(&header_list(vm, headers)?);
    let Some((name, value)) = values.get(index) else {
        // Once exhausted an iterator stays done, even if more headers are added.
        set_slot(vm, iterator, 0, Value::Undefined);
        return Ok(vm.iter_result(Value::Undefined, true));
    };
    set_slot(vm, iterator, 1, Value::Number((index + 1) as f64));
    let value = match slot(vm, iterator, 2) {
        Value::Number(1.0) => js(name),
        Value::Number(2.0) => js(value),
        _ => Value::Object(vm.new_array(vec![js(name), js(value)])),
    };
    Ok(vm.iter_result(value, false))
}

// ---- bodies ----

/// Extract a body (Fetch §5.1 BodyInit): bytes and its default Content-Type.
/// The interface of a platform object, whatever its realm (WebIDL interface types don't
/// depend on the realm; `host_data` only sees objects this realm may unwrap).
fn platform_class(vm: &Vm, v: &Value) -> Option<u32> {
    match v {
        Value::Object(o) => vm.host_obj(*o).map(|h| h.class),
        _ => None,
    }
}

fn extract_body(vm: &mut Vm, v: &Value) -> JsResult<Option<(Vec<u8>, Option<String>)>> {
    match v {
        Value::Undefined | Value::Null => Ok(None),
        Value::Object(_) => {
            if let Some(b) = vm.buffer_source_bytes(v) {
                return Ok(Some((b, None)));
            }
            if let Some((b, ty, _)) = crate::blob::blob_data(vm, v) {
                return Ok(Some((b, (!ty.is_empty()).then_some(ty))));
            }
            if let (Some(c), Value::Object(o)) = (platform_class(vm, v), v) {
                if c == C::FormData as u32 {
                    let (b, ty) = crate::blob::multipart_body(vm, *o);
                    return Ok(Some((b, Some(ty))));
                }
            }
            if platform_class(vm, v).is_some_and(|c| c == C::URLSearchParams as u32) {
                let s = rstr(vm, v)?;
                return Ok(Some((
                    s.into_bytes(),
                    Some("application/x-www-form-urlencoded;charset=UTF-8".into()),
                )));
            }
            let s = rstr(vm, v)?;
            Ok(Some((s.into_bytes(), Some("text/plain;charset=UTF-8".into()))))
        }
        v => {
            let s = rstr(vm, v)?;
            Ok(Some((s.into_bytes(), Some("text/plain;charset=UTF-8".into()))))
        }
    }
}

// Response slots.
const R_STATUS: usize = 0;
const R_STATUS_TEXT: usize = 1;
const R_HEADERS: usize = 2;
const R_URL: usize = 3;
const R_BODY: usize = 4;
const R_USED: usize = 5;
const R_TYPE: usize = 6;
const R_REDIRECTED: usize = 7;
/// An opaque response's internal body (Fetch §2.2.6): hidden from script, but what an img
/// decodes and the Cache API stores (Null otherwise).
const R_INTERNAL_BODY: usize = 8;
/// An opaque or opaque-redirect response's internal header list (a Headers object) and
/// status: hidden from script, but a navigation follows an opaque-redirect's Location.
const R_INTERNAL_HEADERS: usize = 9;
const R_INTERNAL_STATUS: usize = 10;

fn new_response(
    vm: &mut Vm,
    h: &Host,
    proto: Option<ObjRef>,
    resp: &HttpResponse,
    ty: &str,
    redirected: bool,
) -> ObjRef {
    // Fetch §2.2.6 "filtered response": opaque/opaque-redirect responses hide
    // status, headers and body; only opaque also hides the URL list. Basic
    // responses hide cookie headers.
    let opaque = matches!(ty, "opaque" | "opaqueredirect");
    let list = if opaque {
        vec![]
    } else {
        resp.headers
            .iter()
            .filter(|(name, _)| {
                !name.eq_ignore_ascii_case("set-cookie") && !name.eq_ignore_ascii_case("set-cookie2")
            })
            .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
            .collect()
    };
    let headers = new_headers(vm, h, &list, "immutable");
    let body = if opaque || matches!(resp.status, 101 | 103 | 204 | 205 | 304) {
        Value::Null
    } else {
        Value::Object(vm.new_array_buffer(resp.body.clone()))
    };
    // A body that failed after the head: a stream of what arrived that then errors.
    let body = match &resp.body_error {
        Some(e) if !opaque && !body.is_nullish() => {
            crate::streams::erroring(vm, resp.body.clone(), e).unwrap_or(body)
        }
        _ => body,
    };
    let url = if ty == "opaque" { String::new() } else { resp.url.href_without_fragment() };
    let internal = if opaque { Value::Object(vm.new_array_buffer(resp.body.clone())) } else { Value::Null };
    let internal_headers =
        if opaque { Value::Object(new_headers(vm, h, &resp.headers, "immutable")) } else { Value::Null };
    new_obj(
        vm,
        h,
        C::Response,
        proto,
        vec![
            Value::Number(if opaque { 0.0 } else { resp.status as f64 }),
            js(if opaque { "" } else { &resp.status_text }),
            Value::Object(headers),
            js(&url),
            body,
            Value::Bool(false),
            js(ty),
            Value::Bool(!opaque && redirected),
            internal,
            internal_headers,
            Value::Number(resp.status as f64),
        ],
    )
}

pub fn response_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("Response requires 'new'") };
    // A ReadableStream body stays a stream (Fetch §5.2 "extract a body" step 3).
    let stream_body = if crate::streams::is_stream(vm, &c.arg(0))? { Some(c.arg(0)) } else { None };
    let body = if stream_body.is_some() { None } else { extract_body(vm, &c.arg(0))? };
    let init = response_init(vm, &c.arg(1))?;
    if stream_body.is_some() && crate::streams::unusable(vm, &c.arg(0))? {
        return vm.type_error("the body stream is locked or disturbed");
    }
    let h = host(vm)?;
    let proto = proto_from(vm, nt)?;
    let (bytes, ct) = match body {
        Some((b, ct)) => (Value::Object(vm.new_array_buffer(b)), ct),
        None => (stream_body.unwrap_or(Value::Null), None),
    };
    initialize_response(vm, &h, proto, init, bytes, ct.as_deref())
}

/// Consume a body (Fetch §5.1 "consume body"): its bytes, or TypeError if already used.
fn consume(vm: &mut Vm, o: ObjRef, body_slot: usize, used_slot: usize) -> JsResult<Vec<u8>> {
    if matches!(slot(vm, o, used_slot), Value::Bool(true)) {
        return vm.type_error("the body has already been read");
    }
    let b = slot(vm, o, body_slot);
    if !b.is_nullish() {
        set_slot(vm, o, used_slot, Value::Bool(true));
    }
    Ok(match b {
        Value::Object(buf) => match vm.buffer_bytes(buf).cloned() {
            Some(bytes) => bytes,
            None => return vm.type_error("the body is not readable in this realm"),
        },
        _ => Vec::new(),
    })
}

/// A Body method (Fetch §5.1 "consume body"): `kind` is text, json, arrayBuffer, blob,
/// formData or bytes. A body that is a stream is read to its end first.
fn body_method(vm: &mut Vm, c: NativeCall, kind: u8) -> R {
    let s = callee_slots(vm, c.callee);
    let n = |i: usize| match s.get(i) {
        Some(Value::Number(n)) => *n as usize,
        _ => 0,
    };
    let iface = crate::class::from_u32(n(0) as u32).unwrap_or(C::Response);
    let (bs, us) = (n(1), n(2));
    let o = match obj_of(vm, &c.this, iface) {
        Ok(o) => o,
        Err(e) => return settled(vm, |_| Err(e)),
    };
    let body = slot(vm, o, bs);
    let is_stream = in_receiver_realm(vm, o, |vm| crate::streams::is_stream(vm, &body).map(Value::Bool))?;
    if matches!(is_stream, Value::Bool(true)) {
        let unusable = in_receiver_realm(vm, o, |vm| crate::streams::unusable(vm, &body).map(Value::Bool))?;
        if matches!(slot(vm, o, us), Value::Bool(true)) || matches!(unusable, Value::Bool(true)) {
            return settled(vm, |vm| vm.type_error("the body has already been read"));
        }
        set_slot(vm, o, us, Value::Bool(true));
        let all = in_receiver_realm(vm, o, |vm| crate::streams::read_all(vm, &body))?;
        // The promise belongs to the method's realm; explicit byte-result
        // allocations below belong to the receiver's realm (Fetch §5.3).
        let promise = vm.new_promise(None);
        let (resolve, reject) = vm.create_resolving_functions(promise);
        let k = realm::native_with(
            vm,
            "",
            1,
            |vm, c| {
                let s = callee_slots(vm, c.callee);
                let kind = match s.first() {
                    Some(Value::Number(n)) => *n as u8,
                    _ => 0,
                };
                let Some(Value::Object(o)) = s.get(1).cloned() else { return vm.type_error("no body") };
                let bytes = typed_bytes(vm, &c.arg(0));
                let (callback, value) = match convert_body(vm, kind, o, bytes) {
                    Ok(value) => (s.get(2).cloned().unwrap_or_default(), value),
                    Err(error) => (s.get(3).cloned().unwrap_or_default(), error),
                };
                vm.call(&callback, Value::Undefined, vec![value])
            },
            false,
            vec![Value::Number(kind as f64), Value::Object(o), resolve, reject.clone()],
        );
        let Value::Object(p) = all else { return vm.type_error("reading the body failed") };
        let then = vm.get(p, &PropKey::lit("then"))?;
        vm.call(&then, all, vec![Value::Object(k), reject])?;
        return Ok(Value::Object(promise));
    }
    settled(vm, |vm| {
        let bytes = consume(vm, o, bs, us)?;
        convert_body(vm, kind, o, bytes)
    })
}

/// The bytes a Uint8Array views.
fn typed_bytes(vm: &Vm, v: &Value) -> Vec<u8> {
    let Value::Object(o) = v else { return Vec::new() };
    let Some((_, buf, off, len)) = vm.ta_view(*o) else { return Vec::new() };
    vm.buffer_bytes(buf).and_then(|b| b.get(off..off + len)).map(<[u8]>::to_vec).unwrap_or_default()
}

fn convert_body(vm: &mut Vm, kind: u8, o: ObjRef, bytes: Vec<u8>) -> R {
    match kind {
        0 => Ok(js(&body_text(&bytes))),
        1 => json_parse(vm, &body_text(&bytes)),
        // Fetch §5.3: ArrayBuffer/Uint8Array results use the receiver's relevant
        // realm, not the realm of a borrowed Body method.
        2 => in_receiver_realm(vm, o, |vm| Ok(Value::Object(vm.new_array_buffer(bytes)))),
        3 => {
            let ty = content_type(vm, o)?.map(|t| t.to_ascii_lowercase()).unwrap_or_default();
            let h = host(vm)?;
            Ok(Value::Object(crate::blob::new_blob(vm, &h, bytes, &ty, None, None)))
        }
        4 => {
            let ty = content_type(vm, o)?.unwrap_or_default();
            let h = host(vm)?;
            crate::blob::parse_form_body(vm, &h, &bytes, &ty)
        }
        _ => in_receiver_realm(vm, o, |vm| uint8_array(vm, bytes)),
    }
}

/// A promise already settled with the result of `f`.
pub(crate) fn settled<F: FnOnce(&mut Vm) -> R>(vm: &mut Vm, f: F) -> R {
    let p = vm.new_promise(None);
    let (res, rej) = vm.create_resolving_functions(p);
    match f(vm) {
        Ok(v) => vm.call(&res, Value::Undefined, vec![v])?,
        Err(e) => vm.call(&rej, Value::Undefined, vec![e])?,
    };
    Ok(Value::Object(p))
}

/// Fetch §5.3 / Infra "UTF-8 decode": only a leading UTF-8 BOM is removed.
/// Unlike general encoding decode, this must never switch to UTF-16 on a BOM.
fn body_text(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    let (t, _) = encoding_rs::UTF_8.decode_without_bom_handling(bytes);
    t.into_owned()
}

/// XHR §3.6.9 "text response": the body decoded (Encoding "decode", so a BOM wins) with
/// the final charset, from overrideMimeType() or else the response's Content-Type, UTF-8
/// without one. (XML responses' own encoding declarations aren't sniffed here.)
fn xhr_text(bytes: &[u8], mime_override: Option<&str>, headers: &[(String, String)]) -> String {
    let charset_of = |mime: &str| {
        mime.split(';').skip(1).find_map(|p| {
            let (k, v) = p.split_once('=')?;
            k.trim().eq_ignore_ascii_case("charset").then(|| v.trim().trim_matches('"').to_string())
        })
    };
    let charset = mime_override.and_then(charset_of).or_else(|| {
        headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-type")).and_then(|(_, v)| charset_of(v))
    });
    let enc =
        charset.and_then(|c| encoding_rs::Encoding::for_label(c.as_bytes())).unwrap_or(encoding_rs::UTF_8);
    let (text, _, _) = enc.decode(bytes);
    text.into_owned()
}

fn json_parse(vm: &mut Vm, text: &str) -> R {
    let g = vm.realm.global;
    let json = vm.get(g, &PropKey::lit("JSON"))?;
    let Value::Object(j) = json else { return vm.type_error("no JSON") };
    let parse = vm.get(j, &PropKey::lit("parse"))?;
    vm.call(&parse, json, vec![js(text)])
}

/// The Content-Type of a Request or Response (both keep their Headers in slot 2).
fn content_type(vm: &mut Vm, o: ObjRef) -> JsResult<Option<String>> {
    const HEADERS_SLOT: usize = 2;
    let Value::Object(hd) = slot(vm, o, HEADERS_SLOT) else { return Ok(None) };
    Ok(header_list(vm, hd)?.into_iter().find(|(k, _)| k == "content-type").map(|(_, v)| v))
}

/// Do a request now, blocking: blob URLs from the blob URL store, others by the embedder.
/// The site for cookies of a window's requests: its top-level window's URL (HTML §7.1.1
/// "site for cookies" of its document; a worker's is its own URL here).
pub(crate) fn site_for_cookies(h: &Host) -> Option<Url> {
    if let Some(t) = h.worker_top_site.borrow().clone() {
        return Some(t);
    }
    let mut top = crate::frames::parent_of(h).map(|(p, _)| p);
    while let Some(next) = top.as_ref().and_then(|t| crate::frames::parent_of(t).map(|(p, _)| p)) {
        top = Some(next);
    }
    let url = match &top {
        Some(t) => t.url.borrow().clone(),
        None => h.url.borrow().clone(),
    };
    matches!(url.scheme(), "http" | "https").then_some(url)
}

pub fn fetch_now(vm: &Vm, h: &Host, mut req: HttpRequest) -> Result<HttpResponse, String> {
    if req.site_for_cookies.is_none() {
        req.site_for_cookies = site_for_cookies(h);
    }
    if bb_url::port::is_bad_port(&req.url) {
        return Err("request blocked: restricted port".into());
    }
    match crate::blob::blob_fetch(vm, h, &req) {
        Some(r) => r,
        None => h.embedder.fetch_sync(req),
    }
}

/// The Body mixin's methods on an interface whose body and bodyUsed are in `slots`.
fn setup_body(vm: &mut Vm, proto: ObjRef, iface: C, body_slot: usize, used_slot: usize) {
    let data = vec![
        Value::Number(iface as u32 as f64),
        Value::Number(body_slot as f64),
        Value::Number(used_slot as f64),
    ];
    fn info(vm: &mut Vm, c: &NativeCall) -> JsResult<(ObjRef, usize, usize)> {
        let s = callee_slots(vm, c.callee);
        let n = |i: usize| match s.get(i) {
            Some(Value::Number(n)) => *n as usize,
            _ => 0,
        };
        let iface = crate::class::from_u32(n(0) as u32).unwrap_or(C::Response);
        let o = obj_of(vm, &c.this, iface)?;
        Ok((o, n(1), n(2)))
    }
    let def = |vm: &mut Vm, name: &str, f: bb_js::vm::heap::NativeFn| {
        let m = realm::native_with(vm, name, 0, f, false, data.clone());
        vm.heap.obj_mut(proto).props.insert(
            PropKey::named(name),
            bb_js::vm::heap::Prop {
                slot: bb_js::vm::heap::Slot::Data(Value::Object(m)),
                writable: true,
                enumerable: true,
                configurable: true,
            },
        );
    };
    def(vm, "text", |vm, c| body_method(vm, c, 0));
    def(vm, "json", |vm, c| body_method(vm, c, 1));
    def(vm, "arrayBuffer", |vm, c| body_method(vm, c, 2));
    def(vm, "blob", |vm, c| body_method(vm, c, 3));
    def(vm, "formData", |vm, c| body_method(vm, c, 4));
    def(vm, "bytes", |vm, c| body_method(vm, c, 5));
    // Fetch §5 Body textStream(): the body decoded as UTF-8 while it is read. A null body
    // gives a new empty stream (and stays unused); an unusable one throws.
    def(vm, "textStream", |vm, c| {
        let (o, b, u) = info(vm, &c)?;
        in_receiver_realm(vm, o, |vm| {
            let body = slot(vm, o, b);
            if body.is_nullish() {
                return crate::streams::from_chunks(vm, Vec::new());
            }
            let stream = if crate::streams::is_stream(vm, &body)? {
                if crate::streams::unusable(vm, &body)? {
                    return vm.type_error("the body has already been read");
                }
                body
            } else {
                if matches!(slot(vm, o, u), Value::Bool(true)) {
                    return vm.type_error("the body has already been read");
                }
                let Value::Object(buf) = body else { return vm.type_error("no body") };
                let bytes = vm.buffer_bytes(buf).cloned().unwrap_or_default();
                let stream =
                    crate::streams::from_chunks(vm, if bytes.is_empty() { Vec::new() } else { vec![bytes] })?;
                set_slot(vm, o, b, stream.clone());
                stream
            };
            set_slot(vm, o, u, Value::Bool(true));
            let f = crate::streams::helper(vm, "textStreamOf")?;
            vm.call(&f, Value::Undefined, vec![stream])
        })
    });
    attr_with(
        vm,
        proto,
        "bodyUsed",
        |vm, c| {
            let (o, b, u) = info(vm, &c)?;
            if matches!(slot(vm, o, u), Value::Bool(true)) {
                return Ok(Value::Bool(true));
            }
            // A body that is a stream is used once it was read from (Fetch §5.1 bodyUsed).
            let body = slot(vm, o, b);
            in_receiver_realm(vm, o, |vm| {
                Ok(Value::Bool(
                    crate::streams::is_stream(vm, &body)? && crate::streams::disturbed(vm, &body)?,
                ))
            })
        },
        None,
        data.clone(),
    );
    attr_with(
        vm,
        proto,
        "body",
        |vm, c| {
            // Fetch §5.1 body: the body's stream; a body held as bytes becomes one now.
            let (o, b, u) = info(vm, &c)?;
            in_receiver_realm(vm, o, |vm| {
                let body = slot(vm, o, b);
                if body.is_nullish() || crate::streams::is_stream(vm, &body)? {
                    return Ok(body);
                }
                let Value::Object(buf) = body else { return Ok(Value::Null) };
                if matches!(slot(vm, o, u), Value::Bool(true)) {
                    // Consumed: its stream was read to the end, and stays locked.
                    let f = crate::streams::helper(vm, "consumedStream")?;
                    let stream = vm.call(&f, Value::Undefined, Vec::new())?;
                    set_slot(vm, o, b, stream.clone());
                    return Ok(stream);
                }
                let bytes = vm.buffer_bytes(buf).cloned().unwrap_or_default();
                let stream =
                    crate::streams::from_chunks(vm, if bytes.is_empty() { Vec::new() } else { vec![bytes] })?;
                set_slot(vm, o, b, stream.clone());
                Ok(stream)
            })
        },
        None,
        data,
    );
}

pub fn setup_response(vm: &mut Vm, proto: ObjRef, ctor: ObjRef) {
    setup_body(vm, proto, C::Response, R_BODY, R_USED);
    for (name, i) in [
        ("status", R_STATUS),
        ("statusText", R_STATUS_TEXT),
        ("headers", R_HEADERS),
        ("url", R_URL),
        ("type", R_TYPE),
        ("redirected", R_REDIRECTED),
    ] {
        attr_with(
            vm,
            proto,
            name,
            |vm, c| {
                let o = obj_of(vm, &c.this, C::Response)?;
                let i = match callee_slots(vm, c.callee).first() {
                    Some(Value::Number(n)) => *n as usize,
                    _ => 0,
                };
                Ok(slot(vm, o, i))
            },
            None,
            vec![Value::Number(i as f64)],
        );
    }
    attr(
        vm,
        proto,
        "ok",
        |vm, c| {
            let o = obj_of(vm, &c.this, C::Response)?;
            let s = vm.to_number(&slot(vm, o, R_STATUS))?;
            Ok(Value::Bool((200.0..=299.0).contains(&s)))
        },
        None,
    );
    op(vm, proto, "clone", 0, |vm, c| {
        let o = obj_of(vm, &c.this, C::Response)?;
        if matches!(slot(vm, o, R_USED), Value::Bool(true)) {
            return vm.type_error("the body has already been read");
        }
        in_receiver_realm(vm, o, |vm| {
            let h = host(vm)?;
            let mut slots: Vec<Value> = (0..=R_INTERNAL_STATUS).map(|i| slot(vm, o, i)).collect();
            if let Value::Object(hd) = slots[R_HEADERS].clone() {
                let l = header_list(vm, hd)?;
                let g = guard_of(vm, hd)?;
                slots[R_HEADERS] = Value::Object(new_headers(vm, &h, &l, &g));
            }
            if let Value::Object(b) = slots[R_INTERNAL_BODY].clone() {
                let bytes = vm.buffer_bytes(b).cloned().unwrap_or_default();
                slots[R_INTERNAL_BODY] = Value::Object(vm.new_array_buffer(bytes));
            }
            let body = slots[R_BODY].clone();
            if crate::streams::is_stream(vm, &body)? {
                if crate::streams::unusable(vm, &body)? {
                    return vm.type_error("the body stream is locked or disturbed");
                }
                let (mine, theirs) = crate::streams::tee_body(vm, &body)?;
                set_slot(vm, o, R_BODY, mine);
                slots[R_BODY] = theirs;
            } else if let Value::Object(b) = body {
                let bytes = vm.buffer_bytes(b).cloned().unwrap_or_default();
                slots[R_BODY] = Value::Object(vm.new_array_buffer(bytes));
            }
            Ok(Value::Object(new_obj(vm, &h, C::Response, None, slots)))
        })
    });
    op(vm, ctor, "error", 0, |vm, _| {
        let h = host(vm)?;
        let headers = new_headers(vm, &h, &[], "immutable");
        Ok(Value::Object(new_obj(
            vm,
            &h,
            C::Response,
            None,
            vec![
                Value::Number(0.0),
                js(""),
                Value::Object(headers),
                js(""),
                Value::Null,
                Value::Bool(false),
                js("error"),
                Value::Bool(false),
            ],
        )))
    });
    op(vm, ctor, "json", 1, |vm, c| {
        let init = response_init(vm, &c.arg(1))?;
        let g = vm.realm.global;
        let json = vm.get(g, &PropKey::lit("JSON"))?;
        let Value::Object(j) = json else { return vm.type_error("no JSON") };
        let stringify = vm.get(j, &PropKey::lit("stringify"))?;
        let s = vm.call(&stringify, json, vec![c.arg(0)])?;
        if s.is_undefined() {
            return vm.type_error("the data can't be serialized as JSON");
        }
        let s = rstr(vm, &s)?;
        let h = host(vm)?;
        let body = Value::Object(vm.new_array_buffer(s.into_bytes()));
        initialize_response(vm, &h, None, init, body, Some("application/json"))
    });
    op(vm, ctor, "redirect", 1, |vm, c| {
        let u = rstr(vm, &c.arg(0))?;
        let h = host(vm)?;
        let base = base_url(&h, h.main());
        let Ok(url) = Url::parse_with_base(&u, Some(&base)) else { return vm.type_error("invalid URL") };
        let status = match c.arg(1) {
            Value::Undefined => 302.0,
            v => vm.to_uint32(&v)? as f64,
        };
        if ![301.0, 302.0, 303.0, 307.0, 308.0].contains(&status) {
            return vm.range_error("not a redirect status");
        }
        let headers = new_headers(vm, &h, &[("location".into(), url.href())], "immutable");
        Ok(Value::Object(new_obj(
            vm,
            &h,
            C::Response,
            None,
            vec![
                Value::Number(status),
                js(""),
                Value::Object(headers),
                js(""),
                Value::Null,
                Value::Bool(false),
                js("default"),
                Value::Bool(false),
            ],
        )))
    });
}

// ---- Request (Fetch §5.4) ----

const Q_METHOD: usize = 0;
const Q_URL: usize = 1;
const Q_HEADERS: usize = 2;
const Q_BODY: usize = 3;
const Q_USED: usize = 4;
const Q_SIGNAL: usize = 5;
const Q_MODE: usize = 6;
/// The URL record's resolved blob URL entry, kept alive through traced slots.
const Q_BLOB: usize = 7;
const Q_CREDENTIALS: usize = 8;
const Q_REDIRECT: usize = 9;
const Q_CACHE: usize = 10;
/// Fetch body's source is null for an author-supplied ReadableStream, but not
/// for byte-backed bodies whose stream was exposed or proxied later.
const Q_SOURCELESS: usize = 11;
const Q_REFERRER: usize = 12;
const Q_REFERRER_POLICY: usize = 13;
const Q_INTEGRITY: usize = 14;
const Q_KEEPALIVE: usize = 15;
/// Fetch §2.2.5 destination: "" for script-made requests (the Request constructor's new
/// request doesn't copy it); a FetchEvent's request carries the fetch's.
const Q_DESTINATION: usize = 16;
/// Fetch §2.2.5 the reload-navigation and history-navigation flags (unset slots read as
/// false: script-made requests never have them).
const Q_RELOAD_NAVIGATION: usize = 17;
const Q_HISTORY_NAVIGATION: usize = 18;

pub(crate) fn credentials_for(h: &Host, mode: &str) -> Credentials {
    match mode {
        "include" => Credentials::Include,
        "same-origin" => match crate::frames::origin(h) {
            crate::frames::FrameOrigin::Tuple(origin) => Credentials::SameOrigin(origin),
            crate::frames::FrameOrigin::Opaque(_) => Credentials::Omit,
        },
        _ => Credentials::Omit,
    }
}

fn allowed_origin_for(h: &Host, mode: &str) -> Option<bb_url::Origin> {
    if mode == "same-origin" {
        if let crate::frames::FrameOrigin::Tuple(origin) = crate::frames::origin(h) {
            return Some(origin);
        }
    }
    None
}

/// Start img `n`'s image request (HTML §4.8.4.3 step 23ff: a potential-CORS request with
/// destination "image"; without crossorigin, no-cors with credentials), for run
/// `generation` of "update the image data". `cors` is the crossorigin attribute's
/// credentials mode (HTML §2.5.4 "create a potential-CORS request").
pub fn start_image(
    vm: &mut Vm,
    h: &Host,
    url: Url,
    referrer_policy: String,
    cors: Option<&str>,
    n: NodeRef,
    generation: u64,
) {
    let req = HttpRequest {
        method: "GET".into(),
        url,
        // Fetch §4.1 main fetch step 12 (the image destination's Accept).
        headers: vec![("accept".into(), "image/png,image/svg+xml,image/*;q=0.8,*/*;q=0.5".into())],
        body: None,
        credentials: cors.map_or(Credentials::Include, |c| credentials_for(h, c)),
        allowed_origin: None,
        redirect: RedirectMode::Follow,
        cache: CacheMode::Default,
        referrer: client_referrer(h),
        referrer_policy,
        keepalive: false,
        site_for_cookies: None,
    };
    start(vm, h, req, Pending::Image(n, generation, cors.is_some()), Value::Undefined);
}

/// A service worker's navigation preload fetch (Service Workers §4.5 Handle Fetch step 22):
/// the navigation's request, settling `resolve`/`reject` with its Response.
pub fn start_navigation_preload(
    vm: &mut Vm,
    h: &Host,
    mut req: HttpRequest,
    destination: &str,
    resolve: Value,
    reject: Value,
) {
    // A navigation request's redirect mode is "manual": a redirect is an opaque-redirect
    // response, which the navigation follows.
    req.redirect = RedirectMode::Manual;
    let pending = Pending::Fetch {
        resolve,
        reject,
        signal: Value::Undefined,
        mode: "navigate".into(),
        url: Box::new(req.url.clone()),
        origin: crate::frames::origin(h),
        head: req.method == "HEAD",
        redirect: req.redirect,
        integrity: String::new(),
    };
    let id = start(vm, h, req, pending, Value::Undefined);
    // The preload is the navigation's own request: its destination is the navigation's.
    if let Some(m) = h.fetch_meta.borrow_mut().get_mut(&id) {
        m.destination = destination.to_string();
    }
}

/// Fetch a font (CSS Fonts §4.8.2 "font fetching requirements"): a CORS request with
/// destination "font" and same-origin credentials.
pub fn start_font(vm: &mut Vm, h: &Host, url: Url, request: crate::fonts::FontRequest) -> u64 {
    let credentials = match crate::frames::origin(h) {
        crate::frames::FrameOrigin::Tuple(o) => Credentials::SameOrigin(o),
        _ => Credentials::Omit,
    };
    let req = HttpRequest {
        method: "GET".into(),
        url,
        headers: vec![(
            "accept".into(),
            "application/font-woff2;q=1.0,application/font-woff;q=0.9,*/*;q=0.8".into(),
        )],
        body: None,
        credentials,
        allowed_origin: None,
        redirect: RedirectMode::Follow,
        cache: CacheMode::Default,
        referrer: client_referrer(h),
        referrer_policy: String::new(),
        keepalive: false,
        site_for_cookies: None,
    };
    start(vm, h, req, Pending::Font(Box::new(request)), Value::Undefined)
}

/// The type of a list of reports (Reporting §2.4). Unlike it, a policy's report goes to other
/// origins without asking them.
const REPORTS: &str = "application/reports+json";

/// Reporting §3.5.2 "attempt to deliver reports to endpoint" `url`: `body`, the JSON list, in
/// a request of its own (it isn't the page's: it has no referrer nor timing entry).
pub(crate) fn start_report(vm: &mut Vm, h: &Host, url: Url, body: Vec<u8>) {
    report_to(vm, h, url, REPORTS, body);
}

/// CSP3 §5.5: post a violation's `report` to a `report-uri` address.
pub(crate) fn start_policy_report(vm: &mut Vm, h: &Host, url: Url, body: Vec<u8>) {
    report_to(vm, h, url, "application/csp-report", body);
}

fn report_to(vm: &mut Vm, h: &Host, url: Url, ty: &str, body: Vec<u8>) {
    let req = HttpRequest {
        method: "POST".into(),
        url: url.clone(),
        headers: vec![("content-type".into(), ty.into())],
        body: Some(body),
        credentials: credentials_for(h, "same-origin"),
        allowed_origin: None,
        redirect: RedirectMode::Follow,
        cache: CacheMode::Default,
        referrer: None,
        referrer_policy: "no-referrer".into(),
        keepalive: false,
        site_for_cookies: None,
    };
    let id = start(vm, h, req, Pending::Report(Box::new(url), ty == REPORTS), Value::Undefined);
    crate::perf::discard_resource(h, id);
}

pub(crate) fn client_referrer(h: &Host) -> Option<Url> {
    if matches!(crate::frames::origin(h), crate::frames::FrameOrigin::Opaque(_)) {
        return None;
    }
    let url = h.url.borrow().clone();
    // Referrer Policy §8.3: srcdoc uses its containing document's URL.
    if url.scheme() == "about" && url.pathname() == "srcdoc" {
        return crate::frames::parent_of(h).and_then(|(parent, _)| client_referrer(&parent));
    }
    matches!(url.scheme(), "http" | "https").then_some(url)
}

fn request_referrer(h: &Host, value: &str) -> Option<Url> {
    match value {
        "" => None,
        "about:client" => client_referrer(h),
        value => Url::parse(value).ok(),
    }
}

#[derive(Default)]
struct RequestInit {
    body: Value,
    cache: Option<String>,
    credentials: Option<String>,
    duplex: Option<String>,
    headers: Option<Vec<Vec<String>>>,
    integrity: Option<Value>,
    keepalive: Option<bool>,
    method: Option<String>,
    mode: Option<String>,
    redirect: Option<String>,
    referrer: Option<String>,
    referrer_policy: Option<String>,
    signal: Value,
    window: Value,
    nonempty: bool,
}

/// WebIDL §3.2.17: convert implemented RequestInit members in lexicographic
/// order, before Fetch validates their combinations or extracts body bytes.
/// Keepalive byte reservations are enforced in the request start path.
fn request_init(vm: &mut Vm, value: &Value) -> JsResult<RequestInit> {
    if !value.is_nullish() && !matches!(value, Value::Object(_)) {
        return vm.type_error("RequestInit must be a dictionary");
    }
    let mut init = RequestInit::default();
    let mut member = |vm: &mut Vm, name: &'static str| -> R {
        let result = dict_get(vm, value, name)?;
        init.nonempty |= !result.is_undefined();
        Ok(result)
    };
    let body = member(vm, "body")?;
    let buffer_source = matches!(&body, Value::Object(object) if matches!(
        &vm.heap.obj(*object).kind,
        bb_js::vm::heap::Kind::ArrayBuffer(_) | bb_js::vm::heap::Kind::TypedArray(_)
            | bb_js::vm::heap::Kind::DataView(_)
    ));
    init.body = if body.is_nullish()
        || buffer_source
        // WebIDL §3.2.25: interface types match platform objects of any realm.
        || platform_class(vm, &body).is_some_and(|class| {
            crate::class::implements(class, C::Blob)
                || class == C::FormData as u32
                || class == C::URLSearchParams as u32
        })
        || crate::streams::is_stream(vm, &body)?
    {
        body
    } else {
        // BodyInit's USVString arm converts now, not during body extraction.
        js(&rstr(vm, &body)?)
    };
    let cache = member(vm, "cache")?;
    init.cache = request_enum(
        vm,
        cache,
        &["default", "no-store", "reload", "no-cache", "force-cache", "only-if-cached"],
    )?;
    let credentials = member(vm, "credentials")?;
    init.credentials = request_enum(vm, credentials, &["omit", "same-origin", "include"])?;
    let duplex = member(vm, "duplex")?;
    init.duplex = request_enum(vm, duplex, &["half"])?;
    let headers = member(vm, "headers")?;
    init.headers = if headers.is_undefined() { None } else { Some(convert_headers_init(vm, &headers)?) };
    let integrity = member(vm, "integrity")?;
    // This member is DOMString, unlike the USVString body/referrer arms:
    // retain lone UTF-16 surrogates in the Request's observable metadata.
    init.integrity =
        if integrity.is_undefined() { None } else { Some(Value::String(vm.to_string(&integrity)?)) };
    let keepalive = member(vm, "keepalive")?;
    init.keepalive = if keepalive.is_undefined() { None } else { Some(vm.to_boolean(&keepalive)) };
    let method = member(vm, "method")?;
    init.method = if method.is_undefined() { None } else { Some(byte_string(vm, &method)?) };
    let mode = member(vm, "mode")?;
    init.mode = request_enum(vm, mode, &["navigate", "same-origin", "no-cors", "cors"])?;
    // Priority is a scheduling hint; invalid enum values still fail conversion.
    let priority = member(vm, "priority")?;
    let _priority = request_enum(vm, priority, &["high", "low", "auto"])?;
    let redirect = member(vm, "redirect")?;
    init.redirect = request_enum(vm, redirect, &["follow", "error", "manual"])?;
    let referrer = member(vm, "referrer")?;
    init.referrer = request_string(vm, referrer)?;
    let policy = member(vm, "referrerPolicy")?;
    init.referrer_policy = request_enum(
        vm,
        policy,
        &[
            "",
            "no-referrer",
            "no-referrer-when-downgrade",
            "same-origin",
            "origin",
            "strict-origin",
            "origin-when-cross-origin",
            "strict-origin-when-cross-origin",
            "unsafe-url",
        ],
    )?;
    init.signal = member(vm, "signal")?;
    if !init.signal.is_nullish() && slot_object(vm, &init.signal, C::AbortSignal).is_none() {
        return vm.type_error("RequestInit.signal must be an AbortSignal or null");
    }
    init.window = member(vm, "window")?;
    Ok(init)
}

fn request_string(vm: &mut Vm, value: Value) -> JsResult<Option<String>> {
    if value.is_undefined() {
        Ok(None)
    } else {
        rstr(vm, &value).map(Some)
    }
}

fn request_enum(vm: &mut Vm, value: Value, choices: &[&str]) -> JsResult<Option<String>> {
    let Some(value) = request_string(vm, value)? else { return Ok(None) };
    if !choices.contains(&value.as_str()) {
        return vm.type_error(&format!("'{value}' is not a valid RequestInit enum value"));
    }
    Ok(Some(value))
}

pub fn request_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("Request requires 'new'") };
    let h = host(vm)?;
    let input_request = slot_object(vm, &c.arg(0), C::Request);
    let (
        method,
        url,
        headers0,
        body0,
        signal0,
        mode0,
        blob,
        credentials0,
        redirect0,
        cache0,
        sourceless0,
        referrer0,
        referrer_policy0,
        integrity0,
        keepalive0,
    ) = match input_request {
        Some(r) => {
            let m = rstr(vm, &slot(vm, r, Q_METHOD))?;
            let u = rstr(vm, &slot(vm, r, Q_URL))?;
            (
                m,
                u,
                Vec::new(),
                slot(vm, r, Q_BODY),
                slot(vm, r, Q_SIGNAL),
                slot(vm, r, Q_MODE),
                slot(vm, r, Q_BLOB),
                slot(vm, r, Q_CREDENTIALS),
                slot(vm, r, Q_REDIRECT),
                slot(vm, r, Q_CACHE),
                slot(vm, r, Q_SOURCELESS),
                slot(vm, r, Q_REFERRER),
                slot(vm, r, Q_REFERRER_POLICY),
                slot(vm, r, Q_INTEGRITY),
                slot(vm, r, Q_KEEPALIVE),
            )
        }
        _ => {
            let s = rstr(vm, &c.arg(0))?;
            let base = base_url(&h, h.main());
            let Ok(u) = Url::parse_with_base(&s, Some(&base)) else {
                return vm.type_error(&format!("'{s}' is not a valid URL"));
            };
            if !u.username().is_empty() || !u.password().is_empty() {
                return vm.type_error("a request URL can't include credentials");
            }
            let blob = crate::blob::resolve_url(&h, &u);
            (
                "GET".to_string(),
                u.href(),
                Vec::new(),
                Value::Null,
                Value::Undefined,
                js("cors"),
                blob,
                js("same-origin"),
                js("follow"),
                js("default"),
                Value::Bool(false),
                js("about:client"),
                js(""),
                js(""),
                Value::Bool(false),
            )
        }
    };
    let init = request_init(vm, &c.arg(1))?;
    // WebIDL conversion can run script which mutates the input's live headers
    // or exposes its body stream. Fetch copies that state after conversion.
    let (headers0, body0) = if let Some(input) = input_request {
        let headers = match slot(vm, input, Q_HEADERS) {
            Value::Object(headers) => header_list(vm, headers)?,
            _ => Vec::new(),
        };
        (headers, slot(vm, input, Q_BODY))
    } else {
        (headers0, body0)
    };
    if !init.window.is_nullish() {
        return vm.type_error("RequestInit.window can only be null");
    }
    let cache = init.cache.unwrap_or(rstr(vm, &cache0)?);
    let credentials = init.credentials.unwrap_or(rstr(vm, &credentials0)?);
    let integrity = init.integrity.unwrap_or(integrity0);
    let keepalive = init.keepalive.unwrap_or(matches!(keepalive0, Value::Bool(true)));
    // Fetch §5.4 step 23: only RequestInit can't ask for navigate mode. A navigation
    // request (a FetchEvent's) keeps it when copied as is, and becomes same-origin
    // with any init member (step 13).
    if init.mode.as_deref() == Some("navigate") {
        return vm.type_error("a Request constructor cannot use navigate mode");
    }
    let mut mode = init.mode.clone().unwrap_or(rstr(vm, &mode0)?);
    if mode == "navigate" && init.nonempty {
        mode = "same-origin".into();
    }
    // Fetch §5.4 Request constructor: cache-only access is restricted to
    // same-origin requests, including when inherited from another Request.
    if cache == "only-if-cached" && mode != "same-origin" {
        return vm.type_error("only-if-cached requires same-origin mode");
    }
    let redirect = init.redirect.unwrap_or(rstr(vm, &redirect0)?);
    let mut method = method;
    if let Some(m) = init.method {
        if !valid_name(&m) {
            return vm.type_error(&format!("'{m}' is not a valid method"));
        }
        let up = m.to_ascii_uppercase();
        if matches!(up.as_str(), "CONNECT" | "TRACE" | "TRACK") {
            return vm.type_error(&format!("the {up} method is forbidden"));
        }
        method = if matches!(up.as_str(), "DELETE" | "GET" | "HEAD" | "OPTIONS" | "POST" | "PUT") {
            up
        } else {
            m
        };
    }
    if mode == "no-cors" && !matches!(method.as_str(), "GET" | "HEAD" | "POST") {
        return vm.type_error("no-cors requests require a CORS-safelisted method");
    }
    let guard = if mode == "no-cors" { "request-no-cors" } else { "request" };
    let headers = new_headers(vm, &h, &[], guard);
    if let Some(entries) = init.headers {
        fill_header_entries(vm, headers, entries)?;
    } else {
        for (name, value) in headers0 {
            headers_append(vm, headers, &name, &value)?;
        }
    }
    let mut body = body0;
    let mut sourceless = matches!(sourceless0, Value::Bool(true));
    let bi = init.body;
    // Fetch §5.4 Request constructor: an inherited input body counts too. A
    // null init.body does not erase it, and failure must leave it undisturbed.
    if matches!(method.as_str(), "GET" | "HEAD") && (!body.is_nullish() || !bi.is_nullish()) {
        return vm.type_error("a GET or HEAD request can't have a body");
    }
    // Fetch §5.4 Request constructor steps 36–37: a ReadableStream body stays a stream, and
    // needs `duplex: "half"`.
    let duplex = init.duplex;
    if crate::streams::is_stream(vm, &body)? && bi.is_nullish() && crate::streams::unusable(vm, &body)? {
        return vm.type_error("the request's body stream is locked or disturbed");
    }
    if crate::streams::is_stream(vm, &bi)? {
        // Fetch §5.2 "extract a body": a stream has unknown length and cannot
        // reserve the bounded keepalive budget, even with duplex: half.
        if keepalive {
            return vm.type_error("a keepalive request cannot extract a ReadableStream body");
        }
        if crate::streams::unusable(vm, &bi)? {
            return vm.type_error("the body stream is locked or disturbed");
        }
        if duplex.is_none() {
            return vm.type_error("a request with a stream body needs duplex: 'half'");
        }
        body = bi.clone();
        sourceless = true;
    } else if !bi.is_undefined() {
        if let Some((b, ct)) = extract_body(vm, &bi)? {
            body = Value::Object(vm.new_array_buffer(b));
            sourceless = false;
            if let Some(ct) = ct {
                if !header_list(vm, headers)?.iter().any(|x| x.0 == "content-type") {
                    headers_append(vm, headers, "content-type", &ct)?;
                }
            }
        }
    }
    if mode == "no-cors" && sourceless {
        return vm.type_error("a stream body requires cors or same-origin mode");
    }
    let signal = match init.signal {
        Value::Undefined => signal0,
        s => s,
    };
    let referrer_init = init.referrer;
    let policy_init = init.referrer_policy;
    let mut referrer = if init.nonempty { "about:client".to_string() } else { rstr(vm, &referrer0)? };
    let referrer_policy =
        policy_init.unwrap_or(if init.nonempty { String::new() } else { rstr(vm, &referrer_policy0)? });
    // Fetch §5.4: explicit foreign referrers become "client", not permission
    // to forge another origin's Referer. The transport strips URL credentials.
    if let Some(value) = referrer_init {
        if value.is_empty() {
            referrer.clear();
        } else {
            let parsed = Url::parse_with_base(&value, Some(&base_url(&h, h.main())))
                .map_err(|_| vm.error(bb_js::vm::ErrorKind::Type, "invalid request referrer"))?;
            if let crate::frames::FrameOrigin::Tuple(origin) = crate::frames::origin(&h) {
                if origin.same_origin(&parsed.origin()) {
                    referrer = parsed.href();
                }
            }
        }
    }
    let proto = proto_from(vm, nt)?;
    if bi.is_nullish() && !body.is_nullish() {
        if let Some(input) = input_request {
            if matches!(slot(vm, input, Q_USED), Value::Bool(true)) {
                return vm.type_error("the input request body has already been consumed");
            }
            let source = if crate::streams::is_stream(vm, &body)? {
                body
            } else {
                let Value::Object(buffer) = body else { return vm.type_error("invalid input body") };
                let bytes = vm.buffer_bytes(buffer).cloned().unwrap_or_default();
                in_receiver_realm(vm, input, |vm| {
                    crate::streams::from_chunks(vm, if bytes.is_empty() { vec![] } else { vec![bytes] })
                })?
            };
            body = crate::streams::proxy_body(vm, &source)?;
            set_slot(vm, input, Q_BODY, source);
        }
    }
    let o = new_obj(
        vm,
        &h,
        C::Request,
        proto,
        vec![
            js(&method),
            js(&url),
            Value::Object(headers),
            body,
            Value::Bool(false),
            signal,
            js(&mode),
            blob,
            js(&credentials),
            js(&redirect),
            js(&cache),
            Value::Bool(sourceless),
            js(&referrer),
            js(&referrer_policy),
            integrity,
            Value::Bool(keepalive),
        ],
    );
    Ok(Value::Object(o))
}

pub fn setup_request(vm: &mut Vm, proto: ObjRef) {
    setup_body(vm, proto, C::Request, Q_BODY, Q_USED);
    for (name, i) in [
        ("method", Q_METHOD),
        ("url", Q_URL),
        ("headers", Q_HEADERS),
        ("mode", Q_MODE),
        ("credentials", Q_CREDENTIALS),
        ("redirect", Q_REDIRECT),
        ("cache", Q_CACHE),
        ("referrer", Q_REFERRER),
        ("referrerPolicy", Q_REFERRER_POLICY),
        ("integrity", Q_INTEGRITY),
        ("keepalive", Q_KEEPALIVE),
    ] {
        attr_with(
            vm,
            proto,
            name,
            |vm, c| {
                let o = obj_of(vm, &c.this, C::Request)?;
                let i = match callee_slots(vm, c.callee).first() {
                    Some(Value::Number(n)) => *n as usize,
                    _ => 0,
                };
                Ok(slot(vm, o, i))
            },
            None,
            vec![Value::Number(i as f64)],
        );
    }
    // Fetch §5.4 isReloadNavigation and isHistoryNavigation.
    for (name, i) in
        [("isReloadNavigation", Q_RELOAD_NAVIGATION), ("isHistoryNavigation", Q_HISTORY_NAVIGATION)]
    {
        attr_with(
            vm,
            proto,
            name,
            |vm, c| {
                let o = obj_of(vm, &c.this, C::Request)?;
                let i = match callee_slots(vm, c.callee).first() {
                    Some(Value::Number(n)) => *n as usize,
                    _ => 0,
                };
                Ok(Value::Bool(matches!(slot(vm, o, i), Value::Bool(true))))
            },
            None,
            vec![Value::Number(i as f64)],
        );
    }
    attr(
        vm,
        proto,
        "signal",
        |vm, c| {
            let o = obj_of(vm, &c.this, C::Request)?;
            match slot(vm, o, Q_SIGNAL) {
                s @ Value::Object(_) => Ok(s),
                _ => {
                    let h = host(vm)?;
                    let s = new_signal(vm, &h);
                    set_slot(vm, o, Q_SIGNAL, Value::Object(s));
                    Ok(Value::Object(s))
                }
            }
        },
        None,
    );
    attr(
        vm,
        proto,
        "destination",
        |vm, c| {
            let o = obj_of(vm, &c.this, C::Request)?;
            Ok(match slot(vm, o, Q_DESTINATION) {
                v @ Value::String(_) => v,
                _ => js(""),
            })
        },
        None,
    );
    attr_with(
        vm,
        proto,
        "duplex",
        |vm, c| {
            obj_of(vm, &c.this, C::Request)?;
            Ok(callee_slots(vm, c.callee).first().cloned().unwrap_or_default())
        },
        None,
        vec![js("half")],
    );
    op(vm, proto, "clone", 0, |vm, c| {
        let o = obj_of(vm, &c.this, C::Request)?;
        if matches!(slot(vm, o, Q_USED), Value::Bool(true)) {
            return vm.type_error("the body has already been read");
        }
        in_receiver_realm(vm, o, |vm| {
            let h = host(vm)?;
            let mut slots: Vec<Value> = (0..=Q_DESTINATION).map(|i| slot(vm, o, i)).collect();
            if let Value::Object(hd) = slots[Q_HEADERS].clone() {
                let l = header_list(vm, hd)?;
                let guard = guard_of(vm, hd)?;
                slots[Q_HEADERS] = Value::Object(new_headers(vm, &h, &l, &guard));
            }
            let body = slots[Q_BODY].clone();
            if crate::streams::is_stream(vm, &body)? {
                if crate::streams::unusable(vm, &body)? {
                    return vm.type_error("the body stream is locked or disturbed");
                }
                let (mine, theirs) = crate::streams::tee_body(vm, &body)?;
                set_slot(vm, o, Q_BODY, mine);
                slots[Q_BODY] = theirs;
            }
            Ok(Value::Object(new_obj(vm, &h, C::Request, None, slots)))
        })
    });
}

// ---- fetch() (Fetch §5.6) ----

/// Start a request; its completion is handled by `complete`.
/// A document's referrer policy from its `<meta name=referrer>` elements (HTML §4.2.5.3:
/// the last one with a valid value wins, legacy keywords included); None without one.
/// (The `Referrer-Policy` response header of the document isn't kept yet.)
pub(crate) fn document_referrer_policy(h: &Host) -> Option<String> {
    // The policy container's: a `<meta name=referrer>` (which updates it) wins over the
    // response's Referrer-Policy header (a worker has only the latter).
    let header = h.header_referrer_policy.borrow().clone();
    let Some(docs) = h.docs.try_borrow().ok() else { return header };
    let Some(d) = docs.get(h.main() as usize) else { return header };
    let mut policy = None;
    for n in d.shadow_including_descendants(bb_dom::Document::ROOT) {
        if !d.is_html(n, "meta") || d.tree_root(n) != bb_dom::Document::ROOT {
            continue;
        }
        if !d.attr(n, "name").is_some_and(|v| v.eq_ignore_ascii_case("referrer")) {
            continue;
        }
        let Some(content) = d.attr(n, "content") else { continue };
        let value = match content.trim().to_ascii_lowercase().as_str() {
            "never" => "no-referrer".to_string(),
            "default" => "strict-origin-when-cross-origin".to_string(),
            "always" => "unsafe-url".to_string(),
            "origin-when-crossorigin" => "origin-when-cross-origin".to_string(),
            v => v.to_string(),
        };
        if bb_url::referrer::Policy::parse(&value).is_some() {
            policy = Some(value);
        }
    }
    policy.or(header)
}

fn start(vm: &mut Vm, h: &Host, mut req: HttpRequest, pending: Pending, blob: Value) -> u64 {
    // Fetch §4.1 main fetch step 8: an empty referrer policy is the client's (its
    // document's policy container's).
    if req.referrer_policy.is_empty() {
        if let Some(p) = document_referrer_policy(h) {
            req.referrer_policy = p;
        }
    }
    // Fetch §4.1 "main fetch": an empty destination's default Accept is */*,
    // not the transport's navigation-oriented default. This is a network-list
    // default only: do not mutate the author's Request.headers or replace an
    // explicitly supplied (including empty) Accept value.
    if matches!(&pending, Pending::Fetch { .. })
        && !req.headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("accept"))
    {
        req.headers.push(("accept".into(), "*/*".into()));
    }
    let id = h.next_fetch.get();
    h.next_fetch.set(id + 1);
    if req.keepalive && matches!(req.url.scheme(), "http" | "https") {
        let bytes = req.body.as_ref().map_or(0, Vec::len);
        let used: usize = h.keepalive_bytes.borrow().values().sum();
        // Fetch §4.6: reserve bytes across all unfinished keepalive requests in
        // this fetch group. Count encoded bytes, not string code units.
        if bytes > 65_536usize.saturating_sub(used) {
            if let Pending::Fetch { reject, .. } = pending {
                let error = vm.error(bb_js::vm::ErrorKind::Type, "keepalive request quota exceeded");
                let _ = vm.call(&reject, Value::Undefined, vec![error]);
            }
            return id;
        }
        h.keepalive_bytes.borrow_mut().insert(id, bytes);
    }
    let (mode, redirect, client) = match &pending {
        Pending::Fetch { mode, redirect, origin, .. } => (mode.clone(), *redirect, origin.clone()),
        // XHR requests are CORS requests that follow redirects.
        Pending::Xhr(_) => ("cors".to_string(), RedirectMode::Follow, crate::frames::origin(h)),
        // An img without crossorigin makes a no-cors request (HTML §4.8.4.3), and so does a
        // classic script without crossorigin (§4.12.1.1 "fetch a classic script").
        Pending::Image(_, _, true) | Pending::Script(_, true) => {
            ("cors".to_string(), RedirectMode::Follow, crate::frames::origin(h))
        }
        Pending::Image(..) | Pending::Script(..) | Pending::Report(_, false) => {
            ("no-cors".to_string(), RedirectMode::Follow, crate::frames::origin(h))
        }
        Pending::Font(_) | Pending::Report(_, true) => {
            ("cors".to_string(), RedirectMode::Follow, crate::frames::origin(h))
        }
        Pending::Preload(_, _, _, cors, _, _) => (
            if *cors { "cors" } else { "no-cors" }.to_string(),
            RedirectMode::Follow,
            crate::frames::origin(h),
        ),
        Pending::Style(_, _, cors, _) | Pending::Track(_, _, cors) => (
            if *cors { "cors" } else { "no-cors" }.to_string(),
            RedirectMode::Follow,
            crate::frames::origin(h),
        ),
    };
    let destination = match pending {
        Pending::Image(..) => "image",
        Pending::Script(..) => "script",
        Pending::Font(_) => "font",
        Pending::Style(..) => "style",
        Pending::Track(..) => "track",
        Pending::Report(..) => "report",
        Pending::Preload(_, _, _, _, destination, _) => destination,
        _ => "",
    };
    let integrity = request_integrity(vm, h, &pending, &req.url);
    // Fetch Metadata §2: what Sec-Fetch-Mode and Sec-Fetch-Dest say when it is sent.
    let meta = FetchMeta {
        mode: mode.clone(),
        destination: destination.to_string(),
        client: client.clone(),
        site: "same-origin",
        integrity: integrity.clone(),
        first: req.url.clone(),
        nonce: request_nonce(vm, h, &pending),
        parser_inserted: matches!(&pending, Pending::Script(s, _)
            if crate::loader::script_options(h, *s).parser_inserted),
        prefetch: matches!(&pending, Pending::Preload(_, _, crate::preload::PREFETCH, ..)),
    };
    h.fetch_meta.borrow_mut().insert(id, meta.clone());
    // Resource Timing: the fetch's start, for its entry.
    let initiator = match &pending {
        Pending::Fetch { .. } => "fetch",
        Pending::Xhr(_) => "xmlhttprequest",
        Pending::Image(..) => "img",
        Pending::Script(..) => "script",
        Pending::Font(_) => "css",
        Pending::Style(_, _, _, true) => "css",
        Pending::Style(..) => "link",
        Pending::Track(..) => "track",
        Pending::Report(..) => "other",
        Pending::Preload(_, _, _, _, _, initiator) => initiator,
    };
    crate::perf::begin_resource(h, id, &req.url, initiator, client.serialize());
    if let Pending::Script(s, _) = &pending {
        if crate::loader::render_blocking(vm, h, *s) {
            crate::perf::set_render_blocking(h, id);
        }
    }
    // Fetch §4.1 main fetch: "should request be blocked by Content Security Policy", and by
    // Integrity Policy.
    if crate::violation::blocks_request(vm, h, &req.url, &meta.policy_request(&req.url, false)) {
        h.pending.borrow_mut().insert(id, pending);
        let error = Err(crate::violation::BLOCKED.to_string());
        h.tasks.borrow_mut().push_back(Task::FetchResult(id, Box::new(error)));
        return id;
    }
    if crate::integrity_policy::blocked(vm, h, &req.url, destination, mode != "no-cors", &integrity) {
        h.pending.borrow_mut().insert(id, pending);
        let error = Err(crate::integrity_policy::BLOCKED.to_string());
        h.tasks.borrow_mut().push_back(Task::FetchResult(id, Box::new(error)));
        return id;
    }
    if matches!(req.url.scheme(), "http" | "https") {
        let include = matches!(req.credentials, Credentials::Include);
        let partition = h.embedder.storage_partition();
        match crate::cors::RequestState::new(req.clone(), client.serialize(), &mode, include, partition) {
            Ok(state) => {
                h.requests.borrow_mut().insert(id, state);
            }
            Err(e) => {
                // A network error (e.g. a cross-origin no-cors request that doesn't follow
                // redirects, Fetch §4.1 main fetch step 12): the request still settles.
                h.pending.borrow_mut().insert(id, pending);
                h.tasks.borrow_mut().push_back(Task::FetchResult(id, Box::new(Err(e))));
                return id;
            }
        }
    }
    // HTML §4.6.7: a preload's response goes into the map of preloaded resources; another
    // request with its preload key consumes it instead of fetching (no entry of its own).
    let credentials = match req.credentials {
        Credentials::Include => "include",
        Credentials::SameOrigin(_) => "same-origin",
        Credentials::Omit => "omit",
    };
    let key = crate::preload::key(&req.url, destination, &mode, credentials);
    if matches!(pending, Pending::Preload(_, _, crate::preload::PRELOAD, ..)) {
        crate::preload::register(h, id, key, integrity);
    } else if req.method == "GET" && crate::preload::consume(h, id, &key, &integrity) {
        crate::perf::discard_resource(h, id);
        h.pending.borrow_mut().insert(id, pending);
        return id;
    }
    h.pending.borrow_mut().insert(id, pending);
    // Capture the already-resolved entry before returning to script; revocation
    // must not invalidate a Request/XHR URL record that already owns the Blob.
    if req.url.scheme() == "blob" {
        let result = crate::blob::blob_response(vm, &req, &blob);
        h.tasks.borrow_mut().push_back(Task::FetchResult(id, Box::new(result)));
    } else if !matches!(req.url.scheme(), "http" | "https" | "data" | "file") {
        // Fetch §4.2 "scheme fetch": about: URLs (about:blank is navigation's) and other
        // schemes are network errors.
        let e = format!("{}: URLs can't be fetched", req.url.scheme());
        h.tasks.borrow_mut().push_back(Task::FetchResult(id, Box::new(Err(e))));
    } else if bb_url::port::is_bad_port(&req.url) {
        h.tasks.borrow_mut().push_back(Task::Fetch(id, Box::new(req)));
    } else if destination == "report"
        || !crate::service_worker::intercept(h, id, &req, &mode, redirect, destination)
    {
        // Fetch §4.3 HTTP fetch step 5: Handle Fetch comes first (the bad port check is
        // main fetch's, before it); without a service worker the request goes out.
        network(h, id, req);
    }
    id
}

/// Send request `id` to the network (also when a service worker let it through): with its
/// `Origin` header, after its CORS preflight if it needs one (Fetch §4.4, §4.8).
pub fn network(h: &Host, id: u64, req: HttpRequest) {
    let state = h.requests.borrow().get(&id).cloned();
    let Some(state) = state else {
        send(h, id, req);
        return;
    };
    if state.preflight {
        if let Some(s) = h.requests.borrow_mut().get_mut(&id) {
            s.preflight = false;
        }
        let pid = h.next_fetch.get();
        h.next_fetch.set(pid + 1);
        h.preflights.borrow_mut().insert(pid, (id, state.req.clone()));
        send(h, pid, state.preflight_request());
        return;
    }
    send(h, id, state.outgoing());
}

fn send(h: &Host, id: u64, mut req: HttpRequest) {
    if req.site_for_cookies.is_none() {
        req.site_for_cookies = site_for_cookies(h);
    }
    // Fetch Metadata §2 (set in HTTP-network-or-cache fetch, after the CORS steps: the
    // headers are forbidden request headers, not author ones): Sec-Fetch-Site from the
    // client's origin, Sec-Fetch-Mode and Sec-Fetch-Dest, for potentially trustworthy URLs.
    // The site is the least related of every URL in the request's URL list so far, so a
    // redirect through another site keeps the request cross-site.
    let meta = h.fetch_meta.borrow().get(&id).cloned();
    if let Some(FetchMeta { mode, destination, client, site: seen, .. }) = meta {
        let rank = |s: &str| ["same-origin", "same-site", "cross-site"].iter().position(|x| *x == s);
        let here = crate::frames::fetch_site(h, &client, &req.url);
        let site = if rank(here) > rank(seen) { here } else { seen };
        if let Some(m) = h.fetch_meta.borrow_mut().get_mut(&id) {
            m.site = site;
        }
        req.headers.retain(|(k, _)| !k.to_ascii_lowercase().starts_with("sec-fetch-"));
        if crate::service_worker::potentially_trustworthy(&req.url) {
            req.headers.push(("Sec-Fetch-Site".into(), site.into()));
            req.headers.push(("Sec-Fetch-Mode".into(), mode));
            let dest = if destination.is_empty() { "empty".to_string() } else { destination };
            req.headers.push(("Sec-Fetch-Dest".into(), dest));
        }
    }
    // Signature-based Integrity §2.2.2: what signatures the request takes.
    let accept =
        h.fetch_meta.borrow().get(&id).and_then(|m| crate::integrity::accept_signature(&m.integrity));
    if let Some(v) = accept {
        if !req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("accept-signature")) {
            req.headers.push(("Accept-Signature".into(), v));
        }
    }
    if !h.embedder.start_fetch(id, req.clone()) {
        h.tasks.borrow_mut().push_back(Task::Fetch(id, Box::new(req)));
    }
}

/// A synchronous request (synchronous XHR) with the CORS steps of [`network`] and
/// [`complete`]: the Origin header, a preflight, the CORS check and a CORS-filtered
/// response.
pub(crate) fn fetch_now_cors(vm: &mut Vm, h: &Host, req: HttpRequest) -> Result<HttpResponse, String> {
    let first = req.url.clone();
    if crate::violation::blocks_request(vm, h, &first, &crate::csp::Request::plain(&first, "", false)) {
        return Err(crate::violation::BLOCKED.into());
    }
    if !matches!(req.url.scheme(), "http" | "https") {
        return fetch_now(vm, h, req);
    }
    let include = matches!(req.credentials, Credentials::Include);
    let origin = crate::frames::origin(h).serialize();
    let mut state =
        crate::cors::RequestState::new(req, origin, "cors", include, h.embedder.storage_partition())?;
    loop {
        if state.preflight {
            state.preflight = false;
            let p = fetch_now(vm, h, state.preflight_request())?;
            state.preflight_allows(&p).map_err(|e| format!("CORS preflight: {e}"))?;
        }
        let resp = fetch_now(vm, h, state.outgoing())?;
        let signed = crate::integrity::signed(&state.req.method, &state.req.url, &resp, "");
        match state.on_response(resp) {
            crate::cors::Step::Done(_) if !signed => return Err(crate::integrity::FAILED.into()),
            crate::cors::Step::Done(r) => return *r,
            crate::cors::Step::Redirect => {
                let request = crate::csp::Request::plain(&state.req.url, "", true);
                if crate::violation::blocks_request(vm, h, &first, &request) {
                    return Err(crate::violation::BLOCKED.into());
                }
            }
        }
    }
}

/// A navigation's fetch (Fetch §4.1 with mode "navigate", for a frame's or an auxiliary
/// window's document): redirects are followed here, each hop with the redirect steps of
/// [`crate::cors::RequestState`] (method rewriting, the referrer policy, the 20-hop limit),
/// so the embedder's transport never follows them itself.
/// `refused` decides whether a policy refuses a URL that it is redirected to.
pub(crate) fn fetch_now_navigate(
    vm: &mut Vm,
    h: &Host,
    req: HttpRequest,
    refused: &mut dyn FnMut(&mut Vm, &Url, bool) -> bool,
) -> Result<HttpResponse, String> {
    if !matches!(req.url.scheme(), "http" | "https") {
        let r = fetch_now(vm, h, req);
        crate::perf::end_frame_navigation(vm, h, r.as_ref().ok());
        return r;
    }
    let include = matches!(req.credentials, Credentials::Include);
    let origin = crate::frames::origin(h).serialize();
    let mut state =
        crate::cors::RequestState::new(req, origin, "navigate", include, h.embedder.storage_partition())?;
    // Navigation Timing: when it started, each hop's URL, and when the last hop started.
    let start = crate::perf::epoch_now(h);
    let mut hop_start = start;
    let mut urls: Vec<Url> = Vec::new();
    // The redirect responses' header lists, for their timing allow checks.
    let mut redirects: Vec<(Url, Vec<(String, String)>)> = Vec::new();
    loop {
        let outgoing = state.outgoing();
        urls.push(outgoing.url.clone());
        let resp = fetch_now(vm, h, outgoing)?;
        let hop = (resp.url.clone(), resp.headers.clone());
        match state.on_response(resp) {
            crate::cors::Step::Done(r) => {
                if let Ok(resp) = &*r {
                    record_navigation(h, resp, start, hop_start, &urls, &redirects);
                }
                crate::perf::end_frame_navigation(vm, h, r.as_ref().as_ref().ok());
                return *r;
            }
            crate::cors::Step::Redirect => {
                let next = state.outgoing().url;
                crate::perf::frame_navigation_redirect(h, &hop.1, &next);
                if refused(vm, &next, true) {
                    crate::perf::end_frame_navigation(vm, h, None);
                    return Err(crate::violation::BLOCKED.into());
                }
                redirects.push(hop);
                hop_start = crate::perf::epoch_now(h);
            }
        }
    }
}

/// Hand the navigation's fetch to Navigation Timing (`perf::NavFetch`).
fn record_navigation(
    h: &Host,
    resp: &HttpResponse,
    start: f64,
    hop_start: f64,
    urls: &[Url],
    redirects: &[(Url, Vec<(String, String)>)],
) {
    let header = |name: &str| {
        resp.headers.iter().rfind(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_string())
    };
    let final_origin = resp.url.origin();
    let content_type =
        header("content-type").map(|v| crate::perf::minimize_mime_type(&v)).unwrap_or_default();
    crate::perf::record_navigation_fetch(
        h,
        crate::perf::NavFetch {
            start,
            hop_start,
            end: crate::perf::epoch_now(h),
            redirects: urls.len().saturating_sub(1) as u32,
            same_origin: urls.iter().all(|u| u.origin() == final_origin),
            redirects_allowed: redirects.iter().all(|(u, headers)| {
                crate::perf::timing_allowed(headers, &final_origin.serialize(), u.origin() == final_origin)
            }),
            timing: resp.timing.clone(),
            status: resp.status,
            content_type,
            content_encoding: header("content-encoding").unwrap_or_default(),
            // Server Timing §5: the document's metrics, when it passes the timing allow
            // check (it's same origin with itself; its redirects don't count).
            server_timing: crate::perf::header_values(&resp.headers, "server-timing"),
            decoded: resp.body.len() as u64,
            https: resp.url.scheme() == "https",
        },
    );
}

/// Fetch §2.4 "fetch group terminate" for window `h`'s document (window.stop()): each
/// fetch in flight that isn't keepalive ends as a network error (fetch() rejects, an image or
/// script fails; an XHR is aborted, as its abort() does), and what the network answers later
/// is dropped (its id is no longer pending).
pub fn terminate_fetch_group(vm: &mut Vm, h: &Rc<Host>) {
    let ids: Vec<u64> = {
        let keepalive = h.keepalive_bytes.borrow();
        let mut ids: Vec<u64> =
            h.pending.borrow().keys().filter(|id| !keepalive.contains_key(id)).copied().collect();
        ids.sort_unstable();
        ids
    };
    for id in ids {
        h.preflights.borrow_mut().retain(|_, (actual, _)| *actual != id);
        let xhr = match h.pending.borrow().get(&id) {
            Some(Pending::Xhr(o)) => Some(*o),
            _ => None,
        };
        let r = match xhr {
            Some(o) => xhr_abort(vm, h, o),
            None => complete(vm, h, id, Err("the document's fetches were stopped".into())),
        };
        if let Err(e) = r {
            crate::events::report_exception(vm, e);
        }
    }
}

/// A Request object for `req` (Service Workers §"Handle Fetch": the FetchEvent's
/// `request`, a new Request for the fetch's request, its headers guarded immutable).
pub fn request_object(
    vm: &mut Vm,
    h: &Host,
    req: &HttpRequest,
    mode: &str,
    destination: &str,
    integrity: &str,
) -> ObjRef {
    let headers = new_headers(vm, h, &req.headers, "immutable");
    let body = match &req.body {
        Some(b) => Value::Object(vm.new_array_buffer(b.clone())),
        None => Value::Null,
    };
    let credentials = match req.credentials {
        Credentials::Omit => "omit",
        Credentials::SameOrigin(_) => "same-origin",
        Credentials::Include => "include",
    };
    let redirect = match req.redirect {
        RedirectMode::Follow => "follow",
        RedirectMode::Error => "error",
        RedirectMode::Manual => "manual",
    };
    let cache = match req.cache {
        CacheMode::Default => "default",
        CacheMode::NoStore => "no-store",
        CacheMode::Reload => "reload",
        CacheMode::NoCache => "no-cache",
        CacheMode::ForceCache => "force-cache",
        CacheMode::OnlyIfCached => "only-if-cached",
    };
    let referrer = req.referrer.as_ref().map(Url::href).unwrap_or_default();
    new_obj(
        vm,
        h,
        C::Request,
        None,
        vec![
            js(&req.method),
            js(&req.url.href()),
            Value::Object(headers),
            body,
            Value::Bool(false),
            Value::Undefined,
            js(mode),
            Value::Undefined,
            js(credentials),
            js(redirect),
            js(cache),
            Value::Bool(false),
            js(&referrer),
            js(&req.referrer_policy),
            js(integrity),
            Value::Bool(req.keepalive),
            js(destination),
        ],
    )
}

/// What a fetch gets from a FetchEvent's respondWith() (Service Workers §4.5.3 step
/// "upon fulfillment", then Fetch §4.3 HTTP fetch step 5.5's checks): the response, and
/// its type when it is opaque ("opaque" or "opaqueredirect").
pub struct Responded {
    pub response: HttpResponse,
    /// The response's type when it is a filtered response ("basic", "cors", "opaque" or
    /// "opaqueredirect"): the client keeps it (Handle Fetch gives it as it is).
    pub opaque: Option<String>,
}

pub enum RespondedBody {
    Ready(Responded),
    /// The head, and a promise of the body's bytes (a Uint8Array).
    Reading(Responded, Value),
}

pub fn take_response(
    vm: &mut Vm,
    v: &Value,
    request_url: &Url,
    mode: &str,
    redirect: RedirectMode,
) -> JsResult<Result<RespondedBody, String>> {
    let Some(o) = v
        .as_object()
        .filter(|o| vm.host_data(&Value::Object(*o)).is_some_and(|(k, _)| k == C::Response as u32))
    else {
        return Ok(Err("respondWith() needs a Response".into()));
    };
    let ty = rstr(vm, &slot(vm, o, R_TYPE))?;
    let redirected = matches!(slot(vm, o, R_REDIRECTED), Value::Bool(true));
    let err = match ty.as_str() {
        "error" => Some("respondWith() gave a network error"),
        "cors" if mode == "same-origin" => Some("a CORS response for a same-origin request"),
        "opaque" if mode != "no-cors" => Some("an opaque response for a request that isn't no-cors"),
        "opaqueredirect" if redirect != RedirectMode::Manual => {
            Some("an opaque-redirect response for a request that doesn't redirect manually")
        }
        // A navigation's redirect mode is "manual", yet a worker's redirected response to
        // it makes a document at the final URL (as browsers and WPT's navigation-redirect
        // tests do), so only other requests refuse one.
        _ if redirect != RedirectMode::Follow && redirected && mode != "navigate" => {
            Some("a redirected response for a request that doesn't follow redirects")
        }
        _ => None,
    };
    if let Some(e) = err {
        return Ok(Err(e.into()));
    }
    let body = match slot(vm, o, R_INTERNAL_BODY) {
        internal @ Value::Object(_) => internal,
        _ => slot(vm, o, R_BODY),
    };
    let used = matches!(slot(vm, o, R_USED), Value::Bool(true));
    let is_stream = crate::streams::is_stream(vm, &body)?;
    if used || (is_stream && crate::streams::unusable(vm, &body)?) {
        return Ok(Err("the response body was already used".into()));
    }
    // An opaque (or opaque-redirect) response goes on with its internal response.
    let headers = match (slot(vm, o, R_INTERNAL_HEADERS), slot(vm, o, R_HEADERS)) {
        (Value::Object(hd), _) | (_, Value::Object(hd)) => header_list(vm, hd)?,
        _ => Vec::new(),
    };
    let url = rstr(vm, &slot(vm, o, R_URL))?;
    let status =
        match (slot(vm, o, R_INTERNAL_HEADERS), slot(vm, o, R_INTERNAL_STATUS), slot(vm, o, R_STATUS)) {
            (Value::Object(_), Value::Number(n), _) | (_, _, Value::Number(n)) => n as u16,
            _ => 200,
        };
    let head = Responded {
        response: HttpResponse {
            // Fetch §4.1 main fetch: an empty URL list becomes the request's.
            url: Url::parse(&url).unwrap_or_else(|_| request_url.clone()),
            status,
            status_text: rstr(vm, &slot(vm, o, R_STATUS_TEXT))?,
            headers,
            body: Vec::new(),
            body_error: None,
            timing: None,
        },
        // Fetch §4.1 main fetch step 14: a response that isn't filtered ("default", made by
        // script) takes the request's response tainting; filtered ones keep their type.
        opaque: (ty != "default").then_some(ty),
    };
    if body.is_nullish() {
        return Ok(Ok(RespondedBody::Ready(head)));
    }
    set_slot(vm, o, R_USED, Value::Bool(true));
    if is_stream {
        let all = crate::streams::read_all(vm, &body)?;
        return Ok(Ok(RespondedBody::Reading(head, all)));
    }
    let mut head = head;
    if let Value::Object(buf) = body {
        head.response.body = vm.buffer_bytes(buf).cloned().unwrap_or_default();
    }
    Ok(Ok(RespondedBody::Ready(head)))
}

/// A Response's state as the Cache API stores it (Service Workers §5.4: a request
/// response list keeps responses whole).
#[derive(Clone, Debug)]
pub struct ResponseSnapshot {
    pub url: String,
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    /// None: a null body.
    pub body: Option<Vec<u8>>,
    pub ty: String,
    pub redirected: bool,
}

pub enum Snapshot {
    Ready(ResponseSnapshot),
    /// The rest, and a promise of the stream body's bytes (a Uint8Array).
    Reading(ResponseSnapshot, Value),
}

/// `v` as a Response object.
pub fn as_response(vm: &Vm, v: &Value) -> Option<ObjRef> {
    v.as_object().filter(|o| vm.host_data(&Value::Object(*o)).is_some_and(|(k, _)| k == C::Response as u32))
}

/// `v` as a Request object.
pub fn as_request(vm: &Vm, v: &Value) -> Option<ObjRef> {
    v.as_object().filter(|o| vm.host_data(&Value::Object(*o)).is_some_and(|(k, _)| k == C::Request as u32))
}

/// Take Response `o`'s state, reading its body (which disturbs it): `Err` if `check`
/// refuses its head, or the body was already used or its stream is locked (then it isn't
/// read).
pub fn snapshot_response(
    vm: &mut Vm,
    o: ObjRef,
    check: impl Fn(&ResponseSnapshot) -> Result<(), String>,
) -> JsResult<Result<Snapshot, String>> {
    let body = match slot(vm, o, R_INTERNAL_BODY) {
        internal @ Value::Object(_) => internal,
        _ => slot(vm, o, R_BODY),
    };
    let is_stream = crate::streams::is_stream(vm, &body)?;
    if matches!(slot(vm, o, R_USED), Value::Bool(true)) || (is_stream && crate::streams::unusable(vm, &body)?)
    {
        return Ok(Err("the response body was already used".into()));
    }
    let headers = match slot(vm, o, R_HEADERS) {
        Value::Object(hd) => header_list(vm, hd)?,
        _ => Vec::new(),
    };
    let mut snap = ResponseSnapshot {
        url: rstr(vm, &slot(vm, o, R_URL))?,
        status: match slot(vm, o, R_STATUS) {
            Value::Number(n) => n as u16,
            _ => 200,
        },
        status_text: rstr(vm, &slot(vm, o, R_STATUS_TEXT))?,
        headers,
        body: None,
        ty: rstr(vm, &slot(vm, o, R_TYPE))?,
        redirected: matches!(slot(vm, o, R_REDIRECTED), Value::Bool(true)),
    };
    if let Err(e) = check(&snap) {
        return Ok(Err(e));
    }
    // An opaque or opaque-redirect response is stored with its internal response (Cache
    // API: what is stored is the response, not the filtered view the checks above see).
    if let Value::Object(hd) = slot(vm, o, R_INTERNAL_HEADERS) {
        snap.headers = header_list(vm, hd)?;
        if let Value::Number(n) = slot(vm, o, R_INTERNAL_STATUS) {
            snap.status = n as u16;
        }
    }
    if body.is_nullish() {
        return Ok(Ok(Snapshot::Ready(snap)));
    }
    set_slot(vm, o, R_USED, Value::Bool(true));
    if is_stream {
        let all = crate::streams::read_all(vm, &body)?;
        return Ok(Ok(Snapshot::Reading(snap, all)));
    }
    if let Value::Object(buf) = body {
        snap.body = Some(vm.buffer_bytes(buf).cloned().unwrap_or_default());
    }
    Ok(Ok(Snapshot::Ready(snap)))
}

/// A new Response object with a stored response's state.
pub fn response_from_snapshot(vm: &mut Vm, h: &Host, s: &ResponseSnapshot) -> ObjRef {
    let resp = HttpResponse {
        url: Url::parse(&s.url).unwrap_or_else(|_| Url::parse("about:blank").expect("about:blank parses")),
        status: s.status,
        status_text: s.status_text.clone(),
        headers: s.headers.clone(),
        body: s.body.clone().unwrap_or_default(),
        body_error: None,
        timing: None,
    };
    let r = new_response(vm, h, None, &resp, &s.ty, s.redirected);
    if s.ty == "opaque" && s.body.is_none() {
        set_slot(vm, r, R_INTERNAL_BODY, Value::Null);
    }
    if s.url.is_empty() {
        set_slot(vm, r, R_URL, js(""));
    }
    if s.body.is_none() {
        set_slot(vm, r, R_BODY, Value::Null);
    }
    r
}

/// A Request's URL, method, headers and mode.
pub fn request_parts(vm: &mut Vm, o: ObjRef) -> JsResult<(String, String, Vec<(String, String)>, String)> {
    let url = rstr(vm, &slot(vm, o, Q_URL))?;
    let method = rstr(vm, &slot(vm, o, Q_METHOD))?;
    let headers = match slot(vm, o, Q_HEADERS) {
        Value::Object(hd) => header_list(vm, hd)?,
        _ => Vec::new(),
    };
    let mode = rstr(vm, &slot(vm, o, Q_MODE))?;
    Ok((url, method, headers, mode))
}

/// The bytes of a stream body that [`take_response`] read (its promise's Uint8Array).
pub fn responded_body(vm: &Vm, bytes: &Value) -> Vec<u8> {
    typed_bytes(vm, bytes)
}

/// Whether `r`, which came for fetch `id`, has the integrity its own headers assert, and a
/// signature by a key the request names (`integrity::signed`).
fn signed(h: &Host, id: u64, r: &HttpResponse) -> bool {
    let meta = h.fetch_meta.borrow();
    let metadata = meta.get(&id).map_or("", |m| m.integrity.as_str());
    match h.requests.borrow().get(&id) {
        Some(s) => crate::integrity::signed(&s.req.method, &s.req.url, r, metadata),
        None => crate::integrity::signed("GET", &r.url, r, metadata),
    }
}

/// Finish fetch `id` with a service worker's response of type `ty`: the response keeps its
/// type (Fetch §4.3 HTTP fetch step 5).
pub fn complete_opaque(vm: &mut Vm, h: &Rc<Host>, id: u64, resp: HttpResponse, ty: &str) -> JsResult<()> {
    if !signed(h, id, &resp) {
        return complete(vm, h, id, Err(crate::integrity::FAILED.to_string()));
    }
    let opaque = matches!(ty, "opaque" | "opaqueredirect");
    if !opaque {
        // Anything but an opaque response: everything but the fetch() response's type is as
        // for a network response.
        // An image's CORS state is the worker's response type, not the request's own
        // (a no-cors request answered with a basic or cors response is not tainted).
        let own_type =
            matches!(h.pending.borrow().get(&id), Some(Pending::Fetch { .. } | Pending::Image(..)));
        if !own_type {
            return complete(vm, h, id, Ok(resp));
        }
    }
    h.requests.borrow_mut().remove(&id);
    let integrity = h.fetch_meta.borrow_mut().remove(&id).map(|m| m.integrity).unwrap_or_default();
    h.keepalive_bytes.borrow_mut().remove(&id);
    crate::perf::finish_resource(
        vm,
        h,
        id,
        crate::perf::ResourceEnd { response: Some(&resp), headers: None, cors_same_origin: !opaque },
    );
    let Some(p) = h.pending.borrow_mut().remove(&id) else { return Ok(()) };
    match p {
        Pending::Fetch { resolve, reject, signal, integrity, url, redirect, .. } => {
            if let Value::Object(s) = signal {
                if signal_aborted(vm, s) {
                    return Ok(());
                }
            }
            // Fetch §4.3 HTTP fetch step 6.2 "error": a redirect status rejects.
            if !opaque
                && matches!(resp.status, 301 | 302 | 303 | 307 | 308)
                && redirect == RedirectMode::Error
            {
                let error = vm.error(bb_js::vm::ErrorKind::Type, "redirect forbidden by redirect mode");
                vm.call(&reject, Value::Undefined, vec![error])?;
                return Ok(());
            }
            if !opaque {
                if !integrity.is_empty() && !crate::integrity::matches(&resp.body, &integrity) {
                    let error =
                        vm.error(bb_js::vm::ErrorKind::Type, "response integrity verification failed");
                    vm.call(&reject, Value::Undefined, vec![error])?;
                    return Ok(());
                }
                let redirected = url.href_without_fragment() != resp.url.href_without_fragment();
                let r = new_response(vm, h, None, &resp, ty, redirected);
                return vm.call(&resolve, Value::Undefined, vec![Value::Object(r)]).map(|_| ());
            }
            // Opaque responses can't satisfy an integrity requirement (Fetch §4.1).
            if !integrity.is_empty() {
                let error = vm.error(bb_js::vm::ErrorKind::Type, "response integrity verification failed");
                vm.call(&reject, Value::Undefined, vec![error])?;
                return Ok(());
            }
            let r = new_response(vm, h, None, &resp, ty, false);
            vm.call(&resolve, Value::Undefined, vec![Value::Object(r)]).map(|_| ())
        }
        // XHR requests are CORS requests: an opaque response is a network error.
        Pending::Xhr(x) => xhr_complete(vm, h, x, Err("opaque response".into())),
        // An image decodes from the response a service worker gave. An opaque one (to a
        // no-cors request) makes it CORS-cross-origin (HTML §2.5.4); for a CORS request an
        // opaque response is a network error (Fetch §4.3 HTTP fetch step 5.3). A failed
        // body is a network error for an element.
        Pending::Image(n, generation, cors) => {
            let result = match resp.body_error.clone() {
                Some(e) => Err(e),
                None if cors && opaque => Err("opaque response".to_string()),
                None => Ok(resp),
            };
            crate::image::fetched(vm, h, n, generation, result, opaque)
        }
        // A CORS request's opaque response is a network error.
        Pending::Script(s, cors) => {
            let result = if !crate::integrity::allows(&integrity, &resp.body, opaque) {
                Err(crate::integrity::FAILED.to_string())
            } else if cors && opaque {
                Err("opaque response".to_string())
            } else {
                Ok(resp)
            };
            crate::loader::script_fetched(vm, h, s, script_response(result));
            Ok(())
        }
        // A font is a CORS request: an opaque response is a network error.
        Pending::Font(r) => crate::fonts::fetched(vm, h, id, *r, Err("opaque response".into())),
        Pending::Style(n, generation, cors, import) => {
            let result = match resp.body_error.clone() {
                Some(e) => Err(e),
                None if cors && opaque => Err("opaque response".to_string()),
                None if !crate::integrity::allows(&integrity, &resp.body, opaque) => {
                    Err(crate::integrity::FAILED.to_string())
                }
                None => Ok(resp),
            };
            crate::stylesheet::fetched(vm, h, n, generation, import, result, opaque)
        }
        Pending::Report(..) => Ok(()),
        // A CORS request's opaque response is a network error, and a no-cors one can't be
        // read: either fails the track (HTML §4.8.11.11.2).
        Pending::Track(n, generation, _) => {
            crate::text_track::fetched(vm, h, n, generation, Err("opaque response".to_string()))
        }
        Pending::Preload(n, generation, rel, cors, _, _) => {
            let result = match resp.body_error.clone() {
                Some(e) => Err(e),
                None if cors && opaque => Err("opaque response".to_string()),
                None if !crate::integrity::allows(&integrity, &resp.body, opaque) => {
                    Err(crate::integrity::FAILED.to_string())
                }
                None => Ok(resp),
            };
            crate::preload::fetched(vm, h, n, generation, rel, result)
        }
    }
}

pub fn fetch(vm: &mut Vm, c: NativeCall) -> R {
    let h = host(vm)?;
    let p = vm.new_promise(None);
    let (resolve, reject) = vm.create_resolving_functions(p);
    let ctor = Value::Object(h.ctor(C::Request));
    let req = match vm.construct(h.ctor(C::Request), vec![c.arg(0), c.arg(1)], None) {
        Ok(r) => r,
        Err(e) => {
            vm.call(&reject, Value::Undefined, vec![e])?;
            return Ok(Value::Object(p));
        }
    };
    let _ = ctor;
    let Value::Object(r) = req else { return Ok(Value::Object(p)) };
    let signal = slot(vm, r, Q_SIGNAL);
    if let Value::Object(s) = signal {
        if signal_aborted(vm, s) {
            let reason = slot(vm, s, 1);
            vm.call(&reject, Value::Undefined, vec![reason])?;
            return Ok(Value::Object(p));
        }
    }
    let method = rstr(vm, &slot(vm, r, Q_METHOD))?;
    let url_s = rstr(vm, &slot(vm, r, Q_URL))?;
    let Ok(url) = Url::parse(&url_s) else {
        let e = vm.error(bb_js::vm::ErrorKind::Type, "Failed to fetch");
        vm.call(&reject, Value::Undefined, vec![e])?;
        return Ok(Value::Object(p));
    };
    if bb_url::port::is_bad_port(&url) {
        let error = vm.error(bb_js::vm::ErrorKind::Type, "request blocked: restricted port");
        vm.call(&reject, Value::Undefined, vec![error])?;
        return Ok(Value::Object(p));
    }
    let headers = match slot(vm, r, Q_HEADERS) {
        Value::Object(ho) => header_list(vm, ho)?,
        _ => Vec::new(),
    };
    let mode = rstr(vm, &slot(vm, r, Q_MODE))?;
    let origin = crate::frames::origin(&h);
    if mode == "same-origin"
        && url.scheme() != "data"
        && !origin.same(&crate::frames::FrameOrigin::of_url(&url))
    {
        let error = vm.error(bb_js::vm::ErrorKind::Type, "cross-origin request in same-origin mode");
        vm.call(&reject, Value::Undefined, vec![error])?;
        return Ok(Value::Object(p));
    }
    let body_v = slot(vm, r, Q_BODY);
    if crate::streams::is_stream(vm, &body_v)? {
        // A stream body is read to its end, then the request is sent with those bytes (it
        // isn't uploaded while it is being read).
        if crate::streams::unusable(vm, &body_v)? {
            let e = vm.error(bb_js::vm::ErrorKind::Type, "the request's body stream is locked or disturbed");
            vm.call(&reject, Value::Undefined, vec![e])?;
            return Ok(Value::Object(p));
        }
        let all = crate::streams::read_all(vm, &body_v)?;
        let headers_v = slot(vm, r, Q_HEADERS);
        let state = vec![
            js(&method),
            js(&url_s),
            headers_v,
            resolve.clone(),
            reject.clone(),
            signal,
            js(&mode),
            slot(vm, r, Q_BLOB),
            slot(vm, r, Q_CREDENTIALS),
            slot(vm, r, Q_REDIRECT),
            slot(vm, r, Q_CACHE),
            slot(vm, r, Q_REFERRER),
            slot(vm, r, Q_REFERRER_POLICY),
            slot(vm, r, Q_INTEGRITY),
            slot(vm, r, Q_KEEPALIVE),
        ];
        let on_ok = realm::native_with(vm, "", 1, stream_body_read, false, state);
        let on_err = reject;
        if let Value::Object(all) = all {
            let then = vm.get(all, &PropKey::lit("then"))?;
            vm.call(&then, Value::Object(all), vec![Value::Object(on_ok), on_err])?;
        }
        return Ok(Value::Object(p));
    }
    let body = match body_v {
        Value::Object(b) => vm.buffer_bytes(b).cloned(),
        _ => None,
    };
    let redirect = redirect_mode(&rstr(vm, &slot(vm, r, Q_REDIRECT))?);
    let cache = cache_mode(&rstr(vm, &slot(vm, r, Q_CACHE))?);
    let referrer = request_referrer(&h, &rstr(vm, &slot(vm, r, Q_REFERRER))?);
    let referrer_policy = rstr(vm, &slot(vm, r, Q_REFERRER_POLICY))?;
    let pending = Pending::Fetch {
        resolve,
        reject,
        signal,
        mode,
        url: Box::new(url.clone()),
        origin,
        head: method == "HEAD",
        redirect,
        integrity: rstr(vm, &slot(vm, r, Q_INTEGRITY))?,
    };
    let credentials = credentials_for(&h, &rstr(vm, &slot(vm, r, Q_CREDENTIALS))?);
    let allowed_origin = allowed_origin_for(&h, &rstr(vm, &slot(vm, r, Q_MODE))?);
    start(
        vm,
        &h,
        HttpRequest {
            method,
            url,
            headers,
            body,
            credentials,
            allowed_origin,
            redirect,
            cache,
            referrer,
            referrer_policy,
            keepalive: matches!(slot(vm, r, Q_KEEPALIVE), Value::Bool(true)),
            site_for_cookies: None,
        },
        pending,
        slot(vm, r, Q_BLOB),
    );
    Ok(Value::Object(p))
}

/// A fetch's stream body was read: send the request (its slots hold method, URL, headers,
/// the promise's resolving functions and the signal).
fn stream_body_read(vm: &mut Vm, c: NativeCall) -> R {
    let st = callee_slots(vm, c.callee);
    let get = |i: usize| st.get(i).cloned().unwrap_or_default();
    let h = host(vm)?;
    let (resolve, reject, signal) = (get(3), get(4), get(5));
    if let Value::Object(s) = signal {
        if signal_aborted(vm, s) {
            let reason = slot(vm, s, 1);
            vm.call(&reject, Value::Undefined, vec![reason])?;
            return Ok(Value::Undefined);
        }
    }
    let method = rstr(vm, &get(0))?;
    let Ok(url) = Url::parse(&rstr(vm, &get(1))?) else { return Ok(Value::Undefined) };
    let headers = match get(2) {
        Value::Object(ho) => header_list(vm, ho)?,
        _ => Vec::new(),
    };
    let body = Some(typed_bytes(vm, &c.arg(0)));
    let redirect = redirect_mode(&rstr(vm, &get(9))?);
    let cache = cache_mode(&rstr(vm, &get(10))?);
    let referrer = request_referrer(&h, &rstr(vm, &get(11))?);
    let referrer_policy = rstr(vm, &get(12))?;
    let pending = Pending::Fetch {
        resolve,
        reject,
        signal,
        mode: rstr(vm, &get(6))?,
        url: Box::new(url.clone()),
        origin: crate::frames::origin(&h),
        head: method == "HEAD",
        redirect,
        integrity: rstr(vm, &get(13))?,
    };
    let credentials = credentials_for(&h, &rstr(vm, &get(8))?);
    let allowed_origin = allowed_origin_for(&h, &rstr(vm, &get(6))?);
    start(
        vm,
        &h,
        HttpRequest {
            method,
            url,
            headers,
            body,
            credentials,
            allowed_origin,
            redirect,
            cache,
            referrer,
            referrer_policy,
            keepalive: matches!(get(14), Value::Bool(true)),
            site_for_cookies: None,
        },
        pending,
        get(7),
    );
    Ok(Value::Undefined)
}

/// A request finished (as a task): settle its promise or advance its XMLHttpRequest.
pub fn complete(vm: &mut Vm, h: &Rc<Host>, id: u64, result: Result<HttpResponse, String>) -> JsResult<()> {
    // A CORS preflight's answer: send the request it was for, or fail that request.
    let preflight = h.preflights.borrow_mut().remove(&id);
    if let Some((actual, req)) = preflight {
        let state = h.requests.borrow().get(&actual).cloned();
        let verdict = match (&result, &state) {
            (Ok(r), Some(s)) => s.preflight_allows(r),
            (Err(e), _) => Err(e.clone()),
            (Ok(_), None) => Err("the request's state is gone".into()),
        };
        return match verdict {
            Ok(()) => {
                network(h, actual, req);
                Ok(())
            }
            Err(e) => complete(vm, h, actual, Err(format!("CORS preflight: {e}"))),
        };
    }
    // A preload's final response (before CORS filtering), for the map of preloaded
    // resources.
    let mut preloaded = crate::preload::is_preload_fetch(h, id).then(|| result.clone());
    // Whether the response is what it says it is itself, which only its unfiltered headers
    // tell (a redirect to follow isn't asked).
    let signed = result.as_ref().map_or(true, |r| signed(h, id, r));
    // Fetch §4.3 HTTP fetch: the CORS check, then a redirect to follow (sent again from
    // here) or the final response, CORS-filtered for a cors-tainted request.
    let state = h.requests.borrow_mut().remove(&id);
    let mut tainting = None;
    let mut redirected_flag = None;
    // The final response's header list before CORS filtering (Resource Timing's timing
    // allow check reads Timing-Allow-Origin, which the filter removes).
    let mut unfiltered = None;
    let integrity;
    let result = match (result, state) {
        (Ok(resp), Some(mut s)) => {
            let headers = resp.headers.clone();
            let step = s.on_response(resp);
            match (step, headers) {
                (crate::cors::Step::Redirect, headers) => {
                    crate::perf::resource_redirect(h, id, &headers, &s.req.url);
                    let req = s.req.clone();
                    // (Main fetch again, for the URL it is redirected to.)
                    let meta = h.fetch_meta.borrow().get(&id).cloned();
                    if meta.is_some_and(|m| {
                        crate::violation::blocks_request(vm, h, &m.first, &m.policy_request(&req.url, true))
                    }) {
                        // (After the event of the violation.)
                        let error = Err(crate::violation::BLOCKED.to_string());
                        h.tasks.borrow_mut().push_back(Task::FetchResult(id, Box::new(error)));
                        return Ok(());
                    }
                    h.requests.borrow_mut().insert(id, s);
                    network(h, id, req);
                    return Ok(());
                }
                (crate::cors::Step::Done(r), headers) => {
                    unfiltered = Some(headers);
                    integrity = h.fetch_meta.borrow_mut().remove(&id).map(|m| m.integrity);
                    tainting = Some(s.tainting);
                    redirected_flag = Some(s.redirects > 0);
                    *r
                }
            }
        }
        (r, _) => {
            integrity = h.fetch_meta.borrow_mut().remove(&id).map(|m| m.integrity);
            r
        }
    };
    h.keepalive_bytes.borrow_mut().remove(&id);
    let result = if signed { result } else { result.and(Err(crate::integrity::FAILED.to_string())) };
    if !signed {
        preloaded = preloaded.map(|_| Err(crate::integrity::FAILED.to_string()));
    }
    // Fetch §4.1 main fetch step 22: a response that doesn't match the request's integrity
    // metadata is a network error, for the preload map too. (fetch()'s own check, below, is
    // after its redirect modes'.)
    let integrity = integrity.unwrap_or_default();
    let opaque = tainting == Some(crate::cors::Tainting::Opaque);
    let checked = |r: Result<HttpResponse, String>| match r {
        Ok(r) if !crate::integrity::allows(&integrity, &r.body, opaque) => {
            Err(crate::integrity::FAILED.to_string())
        }
        r => r,
    };
    if let Some(r) = preloaded {
        crate::preload::arrived(h, id, checked(r));
    }
    let Some(p) = h.pending.borrow_mut().remove(&id) else { return Ok(()) };
    let result = if matches!(p, Pending::Fetch { .. }) { result } else { checked(result) };
    // Only fetch() exposes a body that fails after the head; for XHR, elements and fonts
    // the response is a network error.
    let result = match result {
        Ok(r) if r.body_error.is_some() && !matches!(p, Pending::Fetch { .. }) => {
            Err(r.body_error.unwrap_or_default())
        }
        r => r,
    };
    // Resource Timing §4.6: the fetch's entry, before its result reaches the page.
    crate::perf::finish_resource(
        vm,
        h,
        id,
        crate::perf::ResourceEnd {
            response: result.as_ref().ok(),
            headers: unfiltered.as_deref(),
            cors_same_origin: tainting != Some(crate::cors::Tainting::Opaque),
        },
    );
    match p {
        Pending::Fetch { resolve, reject, signal, mode, url, origin, head, redirect, integrity } => {
            if let Value::Object(s) = signal {
                if signal_aborted(vm, s) {
                    return Ok(());
                }
            }
            match result {
                Ok(resp) => {
                    // Fetch https://fetch.spec.whatwg.org/#http-fetch:
                    // error/manual stop before following and do not expose the
                    // internal redirect status/headers/body in manual mode.
                    let is_redirect = matches!(resp.status, 301 | 302 | 303 | 307 | 308);
                    if is_redirect && redirect == RedirectMode::Error {
                        let error =
                            vm.error(bb_js::vm::ErrorKind::Type, "redirect forbidden by redirect mode");
                        vm.call(&reject, Value::Undefined, vec![error])?;
                        return Ok(());
                    }
                    let cross_origin = |url: &Url| {
                        url.scheme() != "data" && !origin.same(&crate::frames::FrameOrigin::of_url(url))
                    };
                    let cross = cross_origin(&url) || cross_origin(&resp.url);
                    if mode == "same-origin" && cross {
                        let error =
                            vm.error(bb_js::vm::ErrorKind::Type, "cross-origin response in same-origin mode");
                        vm.call(&reject, Value::Undefined, vec![error])?;
                        return Ok(());
                    }
                    let opaque = match tainting {
                        Some(t) => t == crate::cors::Tainting::Opaque,
                        None => mode == "no-cors" && cross && url.scheme() != "data",
                    };
                    // Fetch §4.1: verify fully read internal bytes before the
                    // response is exposed. Opaque/opaque-redirect responses
                    // cannot satisfy a non-empty integrity requirement.
                    let body = if head || matches!(resp.status, 101 | 103 | 204 | 205 | 304) {
                        &[][..]
                    } else {
                        resp.body.as_slice()
                    };
                    if !integrity.is_empty()
                        && (opaque
                            || (is_redirect && redirect == RedirectMode::Manual)
                            || !crate::integrity::matches(body, &integrity))
                    {
                        let error =
                            vm.error(bb_js::vm::ErrorKind::Type, "response integrity verification failed");
                        vm.call(&reject, Value::Undefined, vec![error])?;
                        return Ok(());
                    }
                    if is_redirect && redirect == RedirectMode::Manual {
                        let response = new_response(vm, h, None, &resp, "opaqueredirect", false);
                        vm.call(&resolve, Value::Undefined, vec![Value::Object(response)])?;
                        return Ok(());
                    }
                    // TODO(Fetch §4.5): the embedder currently supplies only the
                    // final URL. Preserve taint through intermediate redirects
                    // when redirect processing moves into the Fetch layer.
                    let redirected = url.href_without_fragment() != resp.url.href_without_fragment();
                    let ty = match tainting {
                        Some(crate::cors::Tainting::Opaque) => "opaque",
                        Some(crate::cors::Tainting::Cors) => "cors",
                        Some(crate::cors::Tainting::Basic) => "basic",
                        None if opaque => "opaque",
                        None => "basic",
                    };
                    let r = new_response(vm, h, None, &resp, ty, redirected_flag.unwrap_or(redirected));
                    if head {
                        set_slot(vm, r, R_BODY, Value::Null);
                    }
                    vm.call(&resolve, Value::Undefined, vec![Value::Object(r)])?;
                }
                Err(msg) => {
                    log::debug!("fetch failed: {msg}");
                    let e = vm.error(bb_js::vm::ErrorKind::Type, "Failed to fetch");
                    vm.call(&reject, Value::Undefined, vec![e])?;
                }
            }
        }
        Pending::Xhr(x) => xhr_complete(vm, h, x, result)?,
        // An opaque-tainted response makes the image CORS-cross-origin (HTML §2.5.4).
        Pending::Image(n, generation, _) => {
            let cross = tainting == Some(crate::cors::Tainting::Opaque);
            crate::image::fetched(vm, h, n, generation, result, cross)?
        }
        Pending::Script(s, _) => crate::loader::script_fetched(vm, h, s, script_response(result)),
        Pending::Font(r) => crate::fonts::fetched(vm, h, id, *r, result)?,
        Pending::Report(url, _) => {
            if result.is_ok_and(|r| r.status == 410) {
                h.reports.borrow_mut().remove_endpoint(&url);
            }
        }
        Pending::Style(n, generation, _, import) => {
            let opaque = tainting == Some(crate::cors::Tainting::Opaque);
            crate::stylesheet::fetched(vm, h, n, generation, import, result, opaque)?
        }
        Pending::Preload(n, generation, rel, ..) => {
            crate::preload::fetched(vm, h, n, generation, rel, result)?
        }
        Pending::Track(n, generation, _) => {
            let opaque = tainting == Some(crate::cors::Tainting::Opaque);
            let result = if opaque { Err("opaque response".to_string()) } else { result };
            crate::text_track::fetched(vm, h, n, generation, result)?
        }
    }
    Ok(())
}

/// Start a stylesheet link's fetch (HTML §4.6.7: destination "style", initiator type
/// "link"; a potential-CORS request per its crossorigin attribute, HTML §2.5.4).
#[allow(clippy::too_many_arguments)]
pub fn start_style(
    vm: &mut Vm,
    h: &Host,
    url: Url,
    referrer_policy: String,
    cors: Option<&str>,
    n: NodeRef,
    generation: u64,
    render_blocking: bool,
    import: bool,
) -> u64 {
    let req = HttpRequest {
        method: "GET".into(),
        url,
        // Fetch §4.1 main fetch step 12 (the style destination's Accept).
        headers: vec![("accept".into(), STYLE_ACCEPT.into())],
        body: None,
        credentials: cors.map_or(Credentials::Include, |c| credentials_for(h, c)),
        allowed_origin: None,
        redirect: RedirectMode::Follow,
        cache: CacheMode::Default,
        referrer: client_referrer(h),
        referrer_policy,
        keepalive: false,
        site_for_cookies: None,
    };
    let id = start(vm, h, req, Pending::Style(n, generation, cors.is_some(), import), Value::Undefined);
    if render_blocking {
        crate::perf::set_render_blocking(h, id);
    }
    id
}

/// Start a `<track>` element's fetch (HTML §4.8.11.11.2 "start the track processing
/// model"): `cors` is the media element's crossorigin state.
pub fn start_track(vm: &mut Vm, h: &Host, url: Url, cors: Option<&str>, n: NodeRef, generation: u64) -> u64 {
    let req = HttpRequest {
        method: "GET".into(),
        url,
        headers: Vec::new(),
        body: None,
        credentials: cors.map_or(Credentials::Include, |c| credentials_for(h, c)),
        allowed_origin: None,
        redirect: RedirectMode::Follow,
        cache: CacheMode::Default,
        referrer: client_referrer(h),
        referrer_policy: String::new(),
        keepalive: false,
        site_for_cookies: None,
    };
    start(vm, h, req, Pending::Track(n, generation, cors.is_some()), Value::Undefined)
}

/// The `Accept` header of requests for style sheets (Fetch §4.1).
const STYLE_ACCEPT: &str = "text/css,*/*;q=0.1";

/// Start a preload, prefetch or modulepreload link's fetch (HTML §4.6.7).
pub fn start_preload(
    vm: &mut Vm,
    h: &Host,
    url: Url,
    referrer_policy: String,
    n: NodeRef,
    generation: u64,
    kind: crate::preload::Kind,
) {
    // (Fetch §4.1: what a destination accepts.)
    let accept = if kind.destination == "style" { STYLE_ACCEPT } else { "*/*" };
    let req = HttpRequest {
        method: "GET".into(),
        url,
        headers: vec![("accept".into(), accept.into())],
        body: None,
        credentials: kind.cors.map_or(Credentials::Include, |c| credentials_for(h, c)),
        allowed_origin: None,
        redirect: RedirectMode::Follow,
        cache: CacheMode::Default,
        referrer: client_referrer(h),
        referrer_policy,
        keepalive: false,
        site_for_cookies: None,
    };
    let pending =
        Pending::Preload(n, generation, kind.rel, kind.cors.is_some(), kind.destination, kind.initiator);
    start(vm, h, req, pending, Value::Undefined);
}

/// The integrity metadata of the request for `pending` to `url`, as it starts: fetch()'s
/// option, a prepared script's, a link's attribute, or (for a module the element says nothing
/// about) the import map's.
fn request_integrity(vm: &mut Vm, h: &Host, pending: &Pending, url: &Url) -> String {
    let (n, module) = match pending {
        Pending::Fetch { integrity, .. } => return integrity.clone(),
        Pending::Script(s, _) => return crate::loader::script_integrity(h, *s),
        // (A style sheet's integrity metadata isn't its @imports'.)
        Pending::Style(n, _, _, false) => (*n, false),
        Pending::Preload(n, _, rel, ..) => (*n, *rel == crate::preload::MODULEPRELOAD),
        _ => return String::new(),
    };
    match crate::host::with_doc(vm, h, n.doc, |d| d.attr(n.id, "integrity").map(str::to_string)) {
        Ok(Some(attribute)) => attribute,
        _ if module => h.import_map.borrow().integrity(url),
        _ => String::new(),
    }
}

/// The cryptographic nonce of the request for `pending`: its script's or link's.
fn request_nonce(vm: &mut Vm, h: &Host, pending: &Pending) -> String {
    match pending {
        Pending::Script(s, _) => crate::loader::script_options(h, *s).nonce,
        Pending::Style(n, _, _, false) | Pending::Preload(n, ..) => {
            crate::violation::nonce(vm, h, *n).unwrap_or_default()
        }
        _ => String::new(),
    }
}

/// Start an async external classic script's fetch (HTML §4.12.1.1 "fetch a classic
/// script": a potential-CORS request per the element's crossorigin attribute (HTML §2.5.4;
/// without it no-cors, credentials included), destination "script").
pub fn start_script(vm: &mut Vm, h: &Host, url: Url, s: NodeRef, cors: Option<&str>) {
    let req = HttpRequest {
        method: "GET".into(),
        url,
        headers: vec![("accept".into(), "*/*".into())],
        body: None,
        credentials: cors.map_or(Credentials::Include, |c| credentials_for(h, c)),
        allowed_origin: None,
        redirect: RedirectMode::Follow,
        cache: CacheMode::Default,
        referrer: client_referrer(h),
        referrer_policy: String::new(),
        keepalive: false,
        site_for_cookies: None,
    };
    start(vm, h, req, Pending::Script(s, cors.is_some()), Value::Undefined);
}

// ---- AbortController / AbortSignal (DOM §3.1–3.2) ----

pub(crate) fn new_signal(vm: &mut Vm, h: &Host) -> ObjRef {
    new_obj(vm, h, C::AbortSignal, None, vec![Value::Bool(false), Value::Undefined])
}

pub fn signal_aborted(vm: &Vm, s: ObjRef) -> bool {
    matches!(slot(vm, s, 0), Value::Bool(true))
}

/// DOM §3.2 "signal abort": mark it, drop listeners added with this signal, reject its
/// fetches, and fire `abort`.
pub fn signal_abort(vm: &mut Vm, s: ObjRef, reason: Value) -> JsResult<()> {
    if signal_aborted(vm, s) {
        return Ok(());
    }
    let reason = if reason.is_undefined() {
        dom_exception(vm, "AbortError", "signal is aborted without reason")
    } else {
        reason
    };
    set_slot(vm, s, 0, Value::Bool(true));
    set_slot(vm, s, 1, reason.clone());
    let h = host(vm)?;
    // The abort algorithms: a CloseWatcher given the signal is destroyed (HTML §6.9).
    crate::close_watcher::signal_aborted(&h, s);
    for list in h.listeners.borrow_mut().values_mut() {
        list.retain(|l| {
            let hit = l.signal == Some(s);
            if hit {
                l.removed.set(true);
            }
            !hit
        });
    }
    let fetches: Vec<u64> = h
        .pending
        .borrow()
        .iter()
        .filter(|(_, p)| matches!(p, Pending::Fetch { signal: Value::Object(x), .. } if *x == s))
        .map(|(id, _)| *id)
        .collect();
    for id in fetches {
        if let Some(Pending::Fetch { reject, .. }) = h.pending.borrow_mut().remove(&id) {
            h.tasks.borrow_mut().push_back(Task::Call(reject, Value::Undefined, vec![reason.clone()]));
        }
    }
    crate::events::fire(vm, &h, Value::Object(s), "abort", false, false)?;
    Ok(())
}

pub fn abort_controller_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("AbortController requires 'new'") };
    let h = host(vm)?;
    let s = new_signal(vm, &h);
    let proto = proto_from(vm, nt)?;
    Ok(Value::Object(new_obj(vm, &h, C::AbortController, proto, vec![Value::Object(s)])))
}

pub fn setup_abort_controller(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "signal",
        |vm, c| {
            let o = obj_of(vm, &c.this, C::AbortController)?;
            Ok(slot(vm, o, 0))
        },
        None,
    );
    op(vm, proto, "abort", 0, |vm, c| {
        let o = obj_of(vm, &c.this, C::AbortController)?;
        if let Value::Object(s) = slot(vm, o, 0) {
            signal_abort(vm, s, c.arg(0))?;
        }
        Ok(Value::Undefined)
    });
}

pub fn setup_abort_signal(vm: &mut Vm, proto: ObjRef, ctor: ObjRef) {
    attr(
        vm,
        proto,
        "aborted",
        |vm, c| {
            let o = obj_of(vm, &c.this, C::AbortSignal)?;
            Ok(Value::Bool(signal_aborted(vm, o)))
        },
        None,
    );
    attr(
        vm,
        proto,
        "reason",
        |vm, c| {
            let o = obj_of(vm, &c.this, C::AbortSignal)?;
            Ok(slot(vm, o, 1))
        },
        None,
    );
    op(vm, proto, "throwIfAborted", 0, |vm, c| {
        let o = obj_of(vm, &c.this, C::AbortSignal)?;
        if signal_aborted(vm, o) {
            return Err(slot(vm, o, 1));
        }
        Ok(Value::Undefined)
    });
    crate::events::setup_named_handlers(vm, proto, &["onabort"]);
    op(vm, ctor, "abort", 0, |vm, c| {
        let h = host(vm)?;
        let s = new_signal(vm, &h);
        let reason = if c.arg(0).is_undefined() {
            dom_exception(vm, "AbortError", "signal is aborted without reason")
        } else {
            c.arg(0)
        };
        set_slot(vm, s, 0, Value::Bool(true));
        set_slot(vm, s, 1, reason);
        Ok(Value::Object(s))
    });
    op(vm, ctor, "timeout", 1, |vm, c| {
        let ms = vm.to_number(&c.arg(0))?;
        let h = host(vm)?;
        let s = new_signal(vm, &h);
        // A timer that aborts it with a TimeoutError.
        let f = realm::native_with(
            vm,
            "",
            0,
            |vm, c| {
                let s = callee_slots(vm, c.callee).first().cloned().unwrap_or_default();
                if let Value::Object(s) = s {
                    let e = dom_exception(vm, "TimeoutError", "signal timed out");
                    signal_abort(vm, s, e)?;
                }
                Ok(Value::Undefined)
            },
            false,
            vec![Value::Object(s)],
        );
        let id = h.next_timer.get();
        h.next_timer.set(id + 1);
        let seq = h.timer_seq.get();
        h.timer_seq.set(seq + 1);
        let due = h.embedder.now_ms() + ms.max(0.0);
        h.timers.borrow_mut().push(Timer {
            id,
            due,
            interval: None,
            callback: Value::Object(f),
            args: Vec::new(),
            seq,
            nesting: 0,
        });
        Ok(Value::Object(s))
    });
    op(vm, ctor, "any", 1, |vm, c| {
        let signals = vm.list_from_array_like(&c.arg(0))?;
        let h = host(vm)?;
        let s = new_signal(vm, &h);
        for x in &signals {
            if let Value::Object(xo) = x {
                if signal_aborted(vm, *xo) {
                    let r = slot(vm, *xo, 1);
                    set_slot(vm, s, 0, Value::Bool(true));
                    set_slot(vm, s, 1, r);
                    return Ok(Value::Object(s));
                }
            }
        }
        // Follow each source: abort when any does.
        for x in signals {
            if let Value::Object(xo) = x {
                let f = realm::native_with(
                    vm,
                    "",
                    1,
                    |vm, c| {
                        let slots = callee_slots(vm, c.callee);
                        if let (Some(Value::Object(dep)), Some(Value::Object(src))) =
                            (slots.first(), slots.get(1))
                        {
                            let r = slot(vm, *src, 1);
                            signal_abort(vm, *dep, r)?;
                        }
                        Ok(Value::Undefined)
                    },
                    false,
                    vec![Value::Object(s), Value::Object(xo)],
                );
                h.listeners.borrow_mut().entry(xo).or_default().push(Listener {
                    ty: "abort".into(),
                    callback: Value::Object(f),
                    capture: false,
                    once: true,
                    passive: false,
                    removed: Rc::new(std::cell::Cell::new(false)),
                    handler: false,
                    signal: None,
                    realm: vm.host_realm(xo).unwrap_or(vm.cur_realm),
                });
            }
        }
        Ok(Value::Object(s))
    });
}

// ---- XMLHttpRequest (XHR Standard) ----

// Slot 0 is the upload EventTarget; slot 1 keeps the parsed URL's Blob alive.
const X_BLOB: usize = 1;

/// The state of one XMLHttpRequest (by its object's payload).
#[derive(Default)]
pub struct XhrState {
    pub method: String,
    pub url: Option<Url>,
    pub is_async: bool,
    pub headers: Vec<(String, String)>,
    pub state: u8,
    pub send_flag: bool,
    pub response: Option<HttpResponse>,
    pub error: bool,
    pub response_type: String,
    pub timeout: u32,
    pub with_credentials: bool,
    /// Bumped by open()/abort(), so a stale completion is ignored.
    pub generation: u64,
    pub mime_override: Option<String>,
    /// The document response, once made: (generation it is for, document index or None).
    pub doc: Option<(u64, Option<u32>)>,
}

/// XMLHttpRequest's "document response": the response parsed as HTML (for responseType
/// "document" only) or XML, made once per request; null for other types or an XML error.
fn document_response(vm: &mut Vm, h: &Host, id: usize) -> R {
    let (cached, gen, ty, done, response, mime_override) = {
        let xs = h.xhrs.borrow();
        let Some(x) = xs.get(id) else { return Ok(Value::Null) };
        (
            x.doc,
            x.generation,
            x.response_type.clone(),
            x.state == 4 && !x.error,
            x.response.clone(),
            x.mime_override.clone(),
        )
    };
    if !done {
        return Ok(Value::Null);
    }
    if let Some((g, d)) = cached {
        if g == gen {
            return match d {
                Some(d) => wrap(vm, h, NodeRef { doc: d, id: bb_dom::Document::ROOT }),
                None => Ok(Value::Null),
            };
        }
    }
    let Some(r) = response else { return Ok(Value::Null) };
    // The final MIME type: the override, else Content-Type, else text/xml.
    let mime = mime_override
        .or_else(|| {
            r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-type")).map(|(_, v)| v.clone())
        })
        .unwrap_or_else(|| "text/xml".to_string());
    let essence = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let charset = mime.split(';').skip(1).find_map(|p| {
        let (k, v) = p.split_once('=')?;
        k.trim().eq_ignore_ascii_case("charset").then(|| v.trim().trim_matches('"').to_string())
    });
    let is_html = essence == "text/html";
    let is_xml = essence == "text/xml" || essence == "application/xml" || essence.ends_with("+xml");
    let doc = if is_html && ty == "document" {
        let enc = charset
            .as_deref()
            .and_then(|c| encoding_rs::Encoding::for_label(c.as_bytes()))
            .unwrap_or(encoding_rs::UTF_8);
        let (text, _, _) = enc.decode(&r.body);
        let idx = crate::dom::new_document(h, "text/html");
        let mut d = bb_html::parse_document(&text);
        d.url = r.url.href();
        h.docs.borrow_mut()[idx as usize] = d;
        Some(idx)
    } else if is_xml {
        let label = charset.or_else(|| bb_xml::sniff_encoding(&r.body));
        let enc = label
            .as_deref()
            .and_then(|c| encoding_rs::Encoding::for_label(c.as_bytes()))
            .unwrap_or(encoding_rs::UTF_8);
        let (text, _, _) = enc.decode(&r.body);
        match bb_xml::parse(&text) {
            Ok(mut d) => {
                d.url = r.url.href();
                let idx = crate::dom::new_document(h, &essence);
                h.docs.borrow_mut()[idx as usize] = d;
                Some(idx)
            }
            Err(_) => None,
        }
    } else {
        None
    };
    if let Some(d) = doc {
        crate::xml::mark_scripts_started(h, d);
    }
    if let Some(x) = h.xhrs.borrow_mut().get_mut(id) {
        x.doc = Some((gen, doc));
    }
    match doc {
        Some(d) => wrap(vm, h, NodeRef { doc: d, id: bb_dom::Document::ROOT }),
        None => Ok(Value::Null),
    }
}

fn xhr_of(vm: &mut Vm, c: &NativeCall) -> JsResult<(Rc<Host>, ObjRef, usize)> {
    let (_, id) = this_of(vm, &c.this, C::XMLHttpRequest)?;
    let Value::Object(o) = c.this else { return vm.type_error("Illegal invocation") };
    Ok((host(vm)?, o, id as usize))
}

pub fn xhr_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("XMLHttpRequest requires 'new'") };
    let h = host(vm)?;
    let id = {
        let mut x = h.xhrs.borrow_mut();
        x.push(XhrState { is_async: true, ..Default::default() });
        x.len() as u64 - 1
    };
    let proto = proto_from(vm, nt)?.unwrap_or_else(|| h.proto(C::XMLHttpRequest));
    let o = vm.new_host_object(Some(proto), C::XMLHttpRequest as u32, id, false);
    let up =
        vm.new_host_object(Some(h.proto(C::XMLHttpRequestUpload)), C::XMLHttpRequestUpload as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![Value::Object(up)];
    }
    Ok(Value::Object(o))
}

fn fire_xhr(vm: &mut Vm, h: &Host, o: ObjRef, ty: &str) -> JsResult<()> {
    crate::events::fire(vm, h, Value::Object(o), ty, false, false)?;
    Ok(())
}

fn fire_progress(
    vm: &mut Vm,
    h: &Host,
    target: Value,
    ty: &str,
    loaded: usize,
    total: Option<usize>,
) -> JsResult<()> {
    let e = crate::events::trusted_event(vm, h, C::ProgressEvent, ty, false, false);
    crate::events::set_field(vm, e, "lengthComputable", Value::Bool(total.is_some()));
    crate::events::set_field(vm, e, "loaded", Value::Number(loaded as f64));
    crate::events::set_field(vm, e, "total", Value::Number(total.unwrap_or(0) as f64));
    crate::events::dispatch(vm, h, e, target)?;
    Ok(())
}

fn set_ready_state(vm: &mut Vm, h: &Host, o: ObjRef, id: usize, s: u8) -> JsResult<()> {
    if let Some(x) = h.xhrs.borrow_mut().get_mut(id) {
        x.state = s;
    }
    fire_xhr(vm, h, o, "readystatechange")
}

fn xhr_complete(vm: &mut Vm, h: &Rc<Host>, o: ObjRef, result: Result<HttpResponse, String>) -> JsResult<()> {
    let id = match vm.host_data(&Value::Object(o)) {
        Some((_, id)) => id as usize,
        None => return Ok(()),
    };
    match result {
        Ok(resp) => {
            let len = resp.body.len();
            if let Some(x) = h.xhrs.borrow_mut().get_mut(id) {
                x.response = Some(resp);
                x.send_flag = false;
            }
            set_ready_state(vm, h, o, id, 2)?;
            set_ready_state(vm, h, o, id, 3)?;
            fire_progress(vm, h, Value::Object(o), "progress", len, Some(len))?;
            set_ready_state(vm, h, o, id, 4)?;
            fire_progress(vm, h, Value::Object(o), "load", len, Some(len))?;
            fire_progress(vm, h, Value::Object(o), "loadend", len, Some(len))?;
        }
        Err(msg) => {
            log::debug!("XMLHttpRequest failed: {msg}");
            let mut is_async = true;
            if let Some(x) = h.xhrs.borrow_mut().get_mut(id) {
                x.error = true;
                x.send_flag = false;
                x.response = None;
                x.state = 4;
                is_async = x.is_async;
            }
            // XHR §3.5 "request error steps": synchronous failures throw before
            // dispatching readystatechange/error/loadend.
            if !is_async {
                return throw(vm, "NetworkError", "the synchronous request failed");
            }
            set_ready_state(vm, h, o, id, 4)?;
            fire_progress(vm, h, Value::Object(o), "error", 0, None)?;
            fire_progress(vm, h, Value::Object(o), "loadend", 0, None)?;
        }
    }
    Ok(())
}

/// XHR §3.5.7 abort(): the request, if one was sent, ends with `abort` and `loadend`.
fn xhr_abort(vm: &mut Vm, h: &Rc<Host>, o: ObjRef) -> JsResult<()> {
    let id = match vm.host_data(&Value::Object(o)) {
        Some((_, id)) => id as usize,
        None => return Ok(()),
    };
    h.pending.borrow_mut().retain(|_, p| !matches!(p, Pending::Xhr(x) if *x == o));
    let sent = match h.xhrs.borrow_mut().get_mut(id) {
        Some(x) => {
            x.generation += 1;
            x.response = None;
            std::mem::take(&mut x.send_flag)
        }
        None => false,
    };
    if sent {
        set_ready_state(vm, h, o, id, 4)?;
        fire_progress(vm, h, Value::Object(o), "abort", 0, None)?;
        fire_progress(vm, h, Value::Object(o), "loadend", 0, None)?;
    }
    Ok(())
}

/// XHR §3.6.6 "the response MIME type"'s charset-free essence, from Content-Type.
fn response_type_is_json(x: &XhrState) -> bool {
    x.response_type == "json"
}

pub fn setup_xhr(vm: &mut Vm, proto: ObjRef, ctor: ObjRef) {
    for (n, v) in
        [("UNSENT", 0.0), ("OPENED", 1.0), ("HEADERS_RECEIVED", 2.0), ("LOADING", 3.0), ("DONE", 4.0)]
    {
        constant(vm, ctor, n, Value::Number(v));
        constant(vm, proto, n, Value::Number(v));
    }
    crate::events::setup_named_handlers(vm, proto, &["onreadystatechange"]);
    attr(
        vm,
        proto,
        "readyState",
        |vm, c| {
            let (h, _, id) = xhr_of(vm, &c)?;
            let s = h.xhrs.borrow().get(id).map_or(0, |x| x.state);
            Ok(Value::Number(s as f64))
        },
        None,
    );
    op(vm, proto, "open", 2, |vm, c| {
        let method = rstr(vm, &c.arg(0))?;
        let url = rstr(vm, &c.arg(1))?;
        let is_async = if c.args.len() > 2 { vm.to_boolean(&c.arg(2)) } else { true };
        let (h, o, id) = xhr_of(vm, &c)?;
        if !valid_name(&method) {
            return throw(vm, "SyntaxError", "invalid method");
        }
        let up = method.to_ascii_uppercase();
        if matches!(up.as_str(), "CONNECT" | "TRACE" | "TRACK") {
            return throw(vm, "SecurityError", "forbidden method");
        }
        let method = if matches!(up.as_str(), "DELETE" | "GET" | "HEAD" | "OPTIONS" | "POST" | "PUT") {
            up
        } else {
            method
        };
        let Some(u) = crate::host::encoding_parse_url(&h, h.main(), &url) else {
            return throw(vm, "SyntaxError", &format!("'{url}' is not a valid URL"));
        };
        // XHR §3.5.1 open(): parsing captures the URL's blob URL entry.
        set_slot(vm, o, X_BLOB, crate::blob::resolve_url(&h, &u));
        if let Some(x) = h.xhrs.borrow_mut().get_mut(id) {
            x.method = method;
            x.url = Some(u);
            x.is_async = is_async;
            x.headers.clear();
            x.response = None;
            x.error = false;
            x.send_flag = false;
            x.generation += 1;
        }
        set_ready_state(vm, &h, o, id, 1)?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "setRequestHeader", 2, |vm, c| {
        let n = rstr(vm, &c.arg(0))?;
        let v = normalize(&rstr(vm, &c.arg(1))?);
        let (h, _, id) = xhr_of(vm, &c)?;
        let (state, sent) = h.xhrs.borrow().get(id).map_or((0, false), |x| (x.state, x.send_flag));
        if state != 1 || sent {
            return throw(vm, "InvalidStateError", "open() first, and before send()");
        }
        if !valid_name(&n) || !valid_value(&v) {
            return throw(vm, "SyntaxError", "invalid header");
        }
        let n = n.to_ascii_lowercase();
        if forbidden(&n, &v) {
            return Ok(Value::Undefined);
        }
        if let Some(x) = h.xhrs.borrow_mut().get_mut(id) {
            match x.headers.iter_mut().find(|h| h.0 == n) {
                Some(e) => e.1 = format!("{}, {v}", e.1),
                None => x.headers.push((n, v)),
            }
        }
        Ok(Value::Undefined)
    });
    op(vm, proto, "send", 0, |vm, c| {
        let body = extract_body(vm, &c.arg(0))?;
        let (h, o, id) = xhr_of(vm, &c)?;
        let (state, sent) = h.xhrs.borrow().get(id).map_or((0, false), |x| (x.state, x.send_flag));
        if state != 1 || sent {
            return throw(vm, "InvalidStateError", "open() first");
        }
        let req = {
            let mut xs = h.xhrs.borrow_mut();
            let Some(x) = xs.get_mut(id) else { return Ok(Value::Undefined) };
            x.send_flag = true;
            let mut headers = x.headers.clone();
            let body = if matches!(x.method.as_str(), "GET" | "HEAD") { None } else { body };
            if let Some((_, Some(ct))) = &body {
                if !headers.iter().any(|h| h.0 == "content-type") {
                    headers.push(("content-type".into(), ct.clone()));
                }
            }
            let Some(url) = x.url.clone() else { return Ok(Value::Undefined) };
            let credentials = credentials_for(&h, if x.with_credentials { "include" } else { "same-origin" });
            (
                HttpRequest {
                    method: x.method.clone(),
                    url,
                    headers,
                    body: body.map(|b| b.0),
                    credentials,
                    allowed_origin: None,
                    redirect: RedirectMode::Follow,
                    cache: CacheMode::Default,
                    referrer: client_referrer(&h),
                    referrer_policy: String::new(),
                    keepalive: false,
                    site_for_cookies: None,
                },
                x.is_async,
            )
        };
        let (req, is_async) = req;
        if !is_async {
            let r = if req.url.scheme() == "blob" {
                crate::blob::blob_response(vm, &req, &slot(vm, o, X_BLOB))
            } else {
                fetch_now_cors(vm, &h, req)
            };
            xhr_complete(vm, &h, o, r)?;
            return Ok(Value::Undefined);
        }
        fire_progress(vm, &h, Value::Object(o), "loadstart", 0, Some(0))?;
        start(vm, &h, req, Pending::Xhr(o), slot(vm, o, X_BLOB));
        Ok(Value::Undefined)
    });
    op(vm, proto, "abort", 0, |vm, c| {
        let (h, o, id) = xhr_of(vm, &c)?;
        xhr_abort(vm, &h, o)?;
        if let Some(x) = h.xhrs.borrow_mut().get_mut(id) {
            x.state = 0;
        }
        Ok(Value::Undefined)
    });
    attr(
        vm,
        proto,
        "status",
        |vm, c| {
            let (h, _, id) = xhr_of(vm, &c)?;
            let s = h.xhrs.borrow().get(id).and_then(|x| x.response.as_ref().map(|r| r.status)).unwrap_or(0);
            Ok(Value::Number(s as f64))
        },
        None,
    );
    attr(
        vm,
        proto,
        "statusText",
        |vm, c| {
            let (h, _, id) = xhr_of(vm, &c)?;
            let s = h
                .xhrs
                .borrow()
                .get(id)
                .and_then(|x| x.response.as_ref().map(|r| r.status_text.clone()))
                .unwrap_or_default();
            Ok(js(&s))
        },
        None,
    );
    attr(
        vm,
        proto,
        "responseURL",
        |vm, c| {
            let (h, _, id) = xhr_of(vm, &c)?;
            let s = h
                .xhrs
                .borrow()
                .get(id)
                .and_then(|x| x.response.as_ref().map(|r| r.url.href()))
                .unwrap_or_default();
            Ok(js(&s))
        },
        None,
    );
    op(vm, proto, "getResponseHeader", 1, |vm, c| {
        let n = rstr(vm, &c.arg(0))?.to_ascii_lowercase();
        let (h, _, id) = xhr_of(vm, &c)?;
        let vals: Vec<String> = h
            .xhrs
            .borrow()
            .get(id)
            .and_then(|x| x.response.as_ref())
            .map(|r| {
                r.headers
                    .iter()
                    .filter(|x| x.0.eq_ignore_ascii_case(&n) && n != "set-cookie")
                    .map(|x| x.1.clone())
                    .collect()
            })
            .unwrap_or_default();
        Ok(if vals.is_empty() { Value::Null } else { js(&vals.join(", ")) })
    });
    op(vm, proto, "getAllResponseHeaders", 0, |vm, c| {
        let (h, _, id) = xhr_of(vm, &c)?;
        let l: Vec<(String, String)> = h
            .xhrs
            .borrow()
            .get(id)
            .and_then(|x| x.response.as_ref())
            .map(|r| {
                r.headers
                    .iter()
                    .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
                    .filter(|x| x.0 != "set-cookie")
                    .collect()
            })
            .unwrap_or_default();
        let s: String = sort_and_combine(&l).iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
        Ok(js(&s))
    });
    op(vm, proto, "overrideMimeType", 1, |vm, c| {
        let m = rstr(vm, &c.arg(0))?;
        let (h, _, id) = xhr_of(vm, &c)?;
        if let Some(x) = h.xhrs.borrow_mut().get_mut(id) {
            x.mime_override = Some(m);
        }
        Ok(Value::Undefined)
    });
    attr(
        vm,
        proto,
        "responseType",
        |vm, c| {
            let (h, _, id) = xhr_of(vm, &c)?;
            let t = h.xhrs.borrow().get(id).map(|x| x.response_type.clone()).unwrap_or_default();
            Ok(js(&t))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, _, id) = xhr_of(vm, &c)?;
            if matches!(v.as_str(), "" | "text" | "json" | "arraybuffer" | "blob" | "document") {
                if h.xhrs.borrow().get(id).is_some_and(|x| x.state >= 3) {
                    return throw(vm, "InvalidStateError", "too late to set responseType");
                }
                if let Some(x) = h.xhrs.borrow_mut().get_mut(id) {
                    x.response_type = v;
                }
            }
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "responseText",
        |vm, c| {
            let (h, _, id) = xhr_of(vm, &c)?;
            let (ty, text) = {
                let xs = h.xhrs.borrow();
                let x = xs.get(id);
                (
                    x.map(|x| x.response_type.clone()).unwrap_or_default(),
                    x.and_then(|x| {
                        x.response.as_ref().map(|r| xhr_text(&r.body, x.mime_override.as_deref(), &r.headers))
                    }),
                )
            };
            if !(ty.is_empty() || ty == "text") {
                return throw(vm, "InvalidStateError", "responseText is only for text responses");
            }
            Ok(js(&text.unwrap_or_default()))
        },
        None,
    );
    attr(
        vm,
        proto,
        "response",
        |vm, c| {
            let (h, _, id) = xhr_of(vm, &c)?;
            let (ty, body, done, text) = {
                let xs = h.xhrs.borrow();
                let x = xs.get(id);
                let ty = x.map(|x| x.response_type.clone()).unwrap_or_default();
                let text = (ty.is_empty() || ty == "text").then(|| {
                    x.and_then(|x| {
                        x.response.as_ref().map(|r| xhr_text(&r.body, x.mime_override.as_deref(), &r.headers))
                    })
                });
                (
                    ty,
                    x.and_then(|x| x.response.as_ref()).map(|r| r.body.clone()),
                    x.is_some_and(|x| x.state == 4 && !x.error),
                    text.flatten(),
                )
            };
            match ty.as_str() {
                "" | "text" => Ok(js(&text.unwrap_or_default())),
                _ if !done => Ok(Value::Null),
                "json" => {
                    let text = body_text(&body.unwrap_or_default());
                    Ok(json_parse(vm, &text).unwrap_or(Value::Null))
                }
                "arraybuffer" => Ok(Value::Object(vm.new_array_buffer(body.unwrap_or_default()))),
                "document" => document_response(vm, &h, id),
                "blob" => {
                    let ty = {
                        let xs = h.xhrs.borrow();
                        let x = xs.get(id);
                        x.and_then(|x| x.mime_override.clone()).or_else(|| {
                            x.and_then(|x| x.response.as_ref()).and_then(|r| {
                                r.headers
                                    .iter()
                                    .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                                    .map(|(_, v)| v.clone())
                            })
                        })
                    };
                    let ty = ty.map(|t| t.to_ascii_lowercase()).unwrap_or_default();
                    Ok(Value::Object(crate::blob::new_blob(
                        vm,
                        &h,
                        body.unwrap_or_default(),
                        &ty,
                        None,
                        None,
                    )))
                }
                _ => Ok(Value::Null),
            }
        },
        None,
    );
    attr(
        vm,
        proto,
        "responseXML",
        |vm, c| {
            let (h, _, id) = xhr_of(vm, &c)?;
            let ty = h.xhrs.borrow().get(id).map(|x| x.response_type.clone()).unwrap_or_default();
            if !(ty.is_empty() || ty == "document") {
                return throw(vm, "InvalidStateError", "responseXML is only for document responses");
            }
            document_response(vm, &h, id)
        },
        None,
    );
    attr(
        vm,
        proto,
        "timeout",
        |vm, c| {
            let (h, _, id) = xhr_of(vm, &c)?;
            let t = h.xhrs.borrow().get(id).map_or(0, |x| x.timeout);
            Ok(Value::Number(t as f64))
        },
        Some(|vm, c| {
            let v = vm.to_uint32(&c.arg(0))?;
            let (h, _, id) = xhr_of(vm, &c)?;
            if let Some(x) = h.xhrs.borrow_mut().get_mut(id) {
                x.timeout = v;
            }
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "withCredentials",
        |vm, c| {
            let (h, _, id) = xhr_of(vm, &c)?;
            let w = h.xhrs.borrow().get(id).is_some_and(|x| x.with_credentials);
            Ok(Value::Bool(w))
        },
        Some(|vm, c| {
            let v = vm.to_boolean(&c.arg(0));
            let (h, _, id) = xhr_of(vm, &c)?;
            if let Some(x) = h.xhrs.borrow_mut().get_mut(id) {
                x.with_credentials = v;
            }
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "upload",
        |vm, c| {
            let (_, o, _) = xhr_of(vm, &c)?;
            Ok(slot(vm, o, 0))
        },
        None,
    );
    let _ = response_type_is_json;
}

pub fn setup_xhr_target(vm: &mut Vm, proto: ObjRef) {
    crate::events::setup_named_handlers(
        vm,
        proto,
        &["onloadstart", "onprogress", "onabort", "onerror", "onload", "ontimeout", "onloadend"],
    );
}

pub fn setup_progress_event(vm: &mut Vm, proto: ObjRef) {
    for (n, d) in [
        ("lengthComputable", Value::Bool(false)),
        ("loaded", Value::Number(0.0)),
        ("total", Value::Number(0.0)),
    ] {
        attr_with(vm, proto, n, crate::events::field_getter, None, vec![js(n), d]);
    }
}

// ---- TextEncoder / TextDecoder (Encoding §7.1–7.2) ----

pub fn text_encoder_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("TextEncoder requires 'new'") };
    let h = host(vm)?;
    let proto = proto_from(vm, nt)?;
    Ok(Value::Object(new_obj(vm, &h, C::TextEncoder, proto, Vec::new())))
}

pub fn setup_text_encoder(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "encoding",
        |vm, c| {
            obj_of(vm, &c.this, C::TextEncoder)?;
            Ok(js("utf-8"))
        },
        None,
    );
    op(vm, proto, "encode", 0, |vm, c| {
        obj_of(vm, &c.this, C::TextEncoder)?;
        let s = match c.arg(0) {
            Value::Undefined => String::new(),
            v => rstr(vm, &v)?,
        };
        uint8_array(vm, s.into_bytes())
    });
    op(vm, proto, "encodeInto", 2, |vm, c| {
        obj_of(vm, &c.this, C::TextEncoder)?;
        let s = rstr(vm, &c.arg(0))?;
        let Value::Object(dest) = c.arg(1) else {
            return vm.type_error("the destination must be a Uint8Array");
        };
        // Encoding §7.4 encodeInto / WebIDL Uint8Array: check the concrete brand.
        // Detached/out-of-bounds Uint8Array views have zero capacity, not a different
        // brand. Shared memory is permitted.
        let (buf, off) = match &vm.heap.obj(dest).kind {
            bb_js::vm::heap::Kind::TypedArray(view) if view.kind == TaKind::Uint8 => {
                (view.buffer, view.offset)
            }
            _ => return vm.type_error("the destination must be a Uint8Array"),
        };
        let cap = vm.ta_length(dest).unwrap_or(0);
        if vm.is_immutable(buf) {
            return vm.type_error("the destination must be writable");
        }
        let (mut read, mut written) = (0usize, 0usize);
        let mut out = Vec::new();
        for ch in s.chars() {
            let n = ch.len_utf8();
            if written + n > cap {
                break;
            }
            let mut b = [0u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut b).as_bytes());
            written += n;
            read += ch.len_utf16();
        }
        if !out.is_empty() && !vm.buffer_write(buf, off, &out) {
            return vm.type_error("the destination is no longer writable");
        }
        let r = vm.new_object();
        realm::value(vm, r, "read", Value::Number(read as f64));
        realm::value(vm, r, "written", Value::Number(written as f64));
        Ok(Value::Object(r))
    });
}

/// Encoding §7.2: the decoder and its BOM/state-machine state survive calls whose
/// `stream` option is true, and start afresh after a call with stream=false.
struct TextDecoderState {
    decoder: encoding_rs::Decoder,
    streaming: bool,
}

fn decoder_for(enc: &'static encoding_rs::Encoding, ignore_bom: bool) -> encoding_rs::Decoder {
    if ignore_bom {
        enc.new_decoder_without_bom_handling()
    } else {
        enc.new_decoder_with_bom_removal()
    }
}

pub fn text_decoder_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("TextDecoder requires 'new'") };
    let label = match c.arg(0) {
        Value::Undefined => "utf-8".to_string(),
        v => rstr(vm, &v)?,
    };
    let fatal = dict_get(vm, &c.arg(1), "fatal")?;
    let fatal = vm.to_boolean(&fatal);
    let ignore_bom = dict_get(vm, &c.arg(1), "ignoreBOM")?;
    let ignore_bom = vm.to_boolean(&ignore_bom);
    // Encoding §4.2 "get an encoding": only ASCII whitespace is stripped.
    // for_label implements that algorithm; Rust's str::trim would also accept
    // invalid labels surrounded by NBSP, vertical tabs and other Unicode spaces.
    let Some(enc) = encoding_rs::Encoding::for_label(label.as_bytes()) else {
        return vm.range_error(&format!("'{label}' is not a supported encoding"));
    };
    if enc == encoding_rs::REPLACEMENT {
        return vm.range_error(&format!("'{label}' is not a supported encoding"));
    }
    let h = host(vm)?;
    let proto = proto_from(vm, nt)?;
    let name = enc.name().to_ascii_lowercase();
    let o =
        new_obj(vm, &h, C::TextDecoder, proto, vec![js(&name), Value::Bool(fatal), Value::Bool(ignore_bom)]);
    if let Some(object) = vm.host_obj_mut(o) {
        object.native =
            Some(Box::new(TextDecoderState { decoder: decoder_for(enc, ignore_bom), streaming: false }));
    }
    Ok(Value::Object(o))
}

pub fn setup_text_decoder(vm: &mut Vm, proto: ObjRef) {
    for (n, i) in [("encoding", 0.0), ("fatal", 1.0), ("ignoreBOM", 2.0)] {
        attr_with(
            vm,
            proto,
            n,
            |vm, c| {
                let o = obj_of(vm, &c.this, C::TextDecoder)?;
                let i = match callee_slots(vm, c.callee).first() {
                    Some(Value::Number(n)) => *n as usize,
                    _ => 0,
                };
                Ok(slot(vm, o, i))
            },
            None,
            vec![Value::Number(i)],
        );
    }
    op(vm, proto, "decode", 0, |vm, c| {
        let o = obj_of(vm, &c.this, C::TextDecoder)?;
        let bytes = match c.arg(0) {
            Value::Undefined => Vec::new(),
            v => match vm.buffer_source_bytes(&v) {
                Some(b) => b,
                None => return vm.type_error("decode needs a BufferSource"),
            },
        };
        let stream = dict_get(vm, &c.arg(1), "stream")?;
        let stream = vm.to_boolean(&stream);
        let name = rstr(vm, &slot(vm, o, 0))?;
        let fatal = matches!(slot(vm, o, 1), Value::Bool(true));
        let ignore_bom = matches!(slot(vm, o, 2), Value::Bool(true));
        let enc = encoding_rs::Encoding::for_label(name.as_bytes()).unwrap_or(encoding_rs::UTF_8);
        let Some(state) = vm
            .host_obj_mut(o)
            .and_then(|object| object.native.as_mut())
            .and_then(|state| state.downcast_mut::<TextDecoderState>())
        else {
            return vm.type_error("Illegal TextDecoder invocation");
        };
        if !state.streaming {
            state.decoder = decoder_for(enc, ignore_bom);
        }
        state.streaming = stream;
        let Some(cap) = state.decoder.max_utf8_buffer_length(bytes.len()) else {
            return vm.range_error("the decoded string is too large");
        };
        let mut out = String::with_capacity(cap);
        if fatal {
            let (r, _) = state.decoder.decode_to_string_without_replacement(&bytes, &mut out, !stream);
            if let encoding_rs::DecoderResult::Malformed(..) = r {
                // Encoding §7.2 decode: a fatal error discards the rest of the input
                // and resets do-not-flush, including BOM state, for the next call.
                state.streaming = false;
                return vm.type_error("the data is not valid");
            }
        } else {
            // max_utf8_buffer_length reserves enough for this entire chunk, including
            // replacement characters and any bytes buffered by the previous call.
            let _ = state.decoder.decode_to_string(&bytes, &mut out, !stream);
        }
        Ok(js(&out))
    });
}

#[cfg(test)]
mod header_tests {
    use super::{has_forbidden_method, no_cors_header, normalize, valid_value};

    #[test]
    fn header_list_scanning_survives_random_unicode_and_unbalanced_quotes() {
        let mut seed = 0x7a51_934fu64;
        for _ in 0..4000 {
            let mut value = String::new();
            for _ in 0..(seed as usize % 128) {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let ch = match seed % 7 {
                    0 => ',',
                    1 => '"',
                    2 => '\\',
                    3 => '\t',
                    _ => char::from_u32((seed >> 32) as u32 % 0x110000).unwrap_or('\u{fffd}'),
                };
                value.push(ch);
            }
            let _ = has_forbidden_method(&value);
            let _ = valid_value(&normalize(&value));
            for name in ["accept", "accept-language", "content-language", "content-type"] {
                let _ = no_cors_header(name, &value);
            }
            let quoted = format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""));
            assert!(!has_forbidden_method(&quoted));
            seed = seed.wrapping_add(1);
        }
    }
}
