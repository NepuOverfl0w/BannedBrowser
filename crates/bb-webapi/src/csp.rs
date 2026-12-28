//! Content Security Policy Level 3 (https://w3c.github.io/webappsec-csp/): what policies say, and
//! what they say of a request or of code written into a document. This is only the reading of
//! them; `violation` puts a window's policies to use and
//! reports what breaks them.

use std::sync::Arc;

use bb_url::Url;

/// §2.2 a policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    /// As it was written, for reports.
    pub text: String,
    /// Its directives: names in lowercase, and values.
    pub directives: Vec<(String, Vec<String>)>,
    /// Its disposition is "report", not "enforce".
    pub report_only: bool,
    /// Its self-origin: that of a URL, or none (`'self'` matches nothing).
    pub origin: Option<Url>,
}

/// A CSP list. (Policies are shared with the documents that inherit them, and with workers.)
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct List(pub Vec<Arc<Policy>>);

/// What of a request policies look at.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    /// Its current URL.
    pub url: &'a Url,
    pub destination: &'a str,
    pub nonce: &'a str,
    pub integrity: &'a str,
    /// Its parser metadata is "parser-inserted".
    pub parser_inserted: bool,
    /// It was redirected, so the paths of source expressions don't count (§7.6).
    pub redirected: bool,
}

/// What kind of code in a document it is that runs, or styles (§4.2.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inline {
    Script,
    ScriptAttribute,
    /// A `javascript:` URL.
    Navigation,
    Style,
    StyleAttribute,
}

impl Inline {
    /// §6.8.2 "get the effective directive for inline checks".
    pub fn directive(self) -> &'static str {
        match self {
            Inline::Script | Inline::Navigation => "script-src-elem",
            Inline::ScriptAttribute => "script-src-attr",
            Inline::Style => "style-src-elem",
            Inline::StyleAttribute => "style-src-attr",
        }
    }
}

impl<'a> Request<'a> {
    /// A request without a nonce or integrity metadata, that isn't a parser's.
    pub fn plain(url: &'a Url, destination: &'a str, redirected: bool) -> Request<'a> {
        Request { url, destination, nonce: "", integrity: "", parser_inserted: false, redirected }
    }
}

/// §6.8.1 "get the effective directive for request", by its destination. (A report has none.)
pub fn effective_directive(destination: &str) -> Option<&'static str> {
    Some(match destination {
        "report" | "document" => return None,
        "manifest" => "manifest-src",
        "object" | "embed" => "object-src",
        "frame" | "iframe" => "frame-src",
        "audio" | "track" | "video" => "media-src",
        "font" => "font-src",
        "image" => "img-src",
        "style" => "style-src-elem",
        "script" | "xslt" | "audioworklet" | "paintworklet" => "script-src-elem",
        "serviceworker" | "sharedworker" | "worker" => "worker-src",
        _ => "connect-src",
    })
}

/// §6.8.3 "get fetch directive fallback list".
fn fallbacks(directive: &str) -> &'static [&'static str] {
    match directive {
        "script-src-elem" => &["script-src-elem", "script-src", "default-src"],
        "script-src-attr" => &["script-src-attr", "script-src", "default-src"],
        "style-src-elem" => &["style-src-elem", "style-src", "default-src"],
        "style-src-attr" => &["style-src-attr", "style-src", "default-src"],
        "worker-src" => &["worker-src", "child-src", "script-src", "default-src"],
        "frame-src" => &["frame-src", "child-src", "default-src"],
        "connect-src" => &["connect-src", "default-src"],
        "manifest-src" => &["manifest-src", "default-src"],
        "object-src" => &["object-src", "default-src"],
        "img-src" => &["img-src", "default-src"],
        "media-src" => &["media-src", "default-src"],
        "font-src" => &["font-src", "default-src"],
        "script-src" => &["script-src", "default-src"],
        _ => &[],
    }
}

/// The destination that a prefetch, which has none, has here.
pub const PREFETCH: &str = "prefetch";

/// §6.1 the fetch directives.
const FETCHES: [&str; 14] = [
    "child-src",
    "connect-src",
    "default-src",
    "font-src",
    "frame-src",
    "img-src",
    "manifest-src",
    "media-src",
    "object-src",
    "script-src",
    "script-src-elem",
    "style-src",
    "style-src-elem",
    "worker-src",
];

fn is(expression: &str, keyword: &str) -> bool {
    expression.eq_ignore_ascii_case(keyword)
}

fn has(list: &[String], keyword: &str) -> bool {
    list.iter().any(|e| is(e, keyword))
}

const SPACE: [char; 5] = ['\t', '\n', '\u{c}', '\r', ' '];

/// The part between the quotes of `'<prefix>…'`.
fn quoted<'a>(expression: &'a str, prefix: &str) -> Option<&'a str> {
    let inner = expression.strip_prefix('\'')?.strip_suffix('\'')?;
    let head = inner.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &inner[prefix.len()..])
}

/// §2.3.1 base64-value.
fn is_base64(s: &str) -> bool {
    let value = s.strip_suffix("==").or_else(|| s.strip_suffix('=')).unwrap_or(s);
    !value.is_empty()
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'-' | b'_'))
}

/// The value of a nonce-source.
fn nonce_source(expression: &str) -> Option<&str> {
    quoted(expression, "nonce-").filter(|n| is_base64(n))
}

/// The algorithm and value of a hash-source.
fn hash_source(expression: &str) -> Option<(&'static str, &str)> {
    ["sha256", "sha384", "sha512"].into_iter().find_map(|algorithm| {
        let value = quoted(expression, algorithm)?.strip_prefix('-')?;
        is_base64(value).then_some((algorithm, value))
    })
}

fn hash(algorithm: &str, bytes: &[u8]) -> String {
    crate::window::base64_encode(&match algorithm {
        "sha256" => bb_crypto::sha256(bytes).to_vec(),
        "sha384" => bb_crypto::sha384(bytes).to_vec(),
        _ => bb_crypto::sha512(bytes).to_vec(),
    })
}

/// (Both alphabets of base64 mean the same.)
fn standard(base64: &str) -> String {
    base64.replace('-', "+").replace('_', "/")
}

/// §6.7.2.9 "scheme-part matches".
fn scheme_matches(pattern: &str, scheme: &str) -> bool {
    pattern.eq_ignore_ascii_case(scheme)
        || match pattern.to_ascii_lowercase().as_str() {
            "http" => scheme == "https",
            "ws" => matches!(scheme, "wss" | "http" | "https"),
            "wss" => scheme == "https",
            _ => false,
        }
}

/// §6.7.2.10 "host-part matches". (IP addresses match themselves, as in browsers.)
fn host_matches(pattern: &str, host: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    match pattern.strip_prefix('*') {
        Some(rest) => {
            host.len() > rest.len() && host.to_ascii_lowercase().ends_with(&rest.to_ascii_lowercase())
        }
        None => pattern.eq_ignore_ascii_case(host),
    }
}

/// §6.7.2.11 "port-part matches". (A port of 80 is 443 too once the scheme is the secure one, as
/// in browsers.)
fn port_matches(pattern: Option<&str>, url: &Url) -> bool {
    let port = url.port_or_default();
    match pattern {
        None => url.port().is_none(),
        Some("*") => true,
        Some(p) => {
            let wanted = p.parse::<u32>().ok();
            wanted == port.map(u32::from)
                || wanted == Some(80) && port == Some(443) && matches!(url.scheme(), "https" | "wss")
        }
    }
}

/// §6.7.2.12 "path-part matches".
fn path_matches(pattern: &str, path: &str) -> bool {
    if pattern.is_empty() || pattern == "/" && path.is_empty() {
        return true;
    }
    let decode = |s: &str| bb_url::percent::percent_decode(s.as_bytes());
    let mut a: Vec<&str> = pattern.split('/').collect();
    let b: Vec<&str> = path.split('/').collect();
    if a.len() > b.len() || !pattern.ends_with('/') && a.len() != b.len() {
        return false;
    }
    if pattern.ends_with('/') {
        a.pop();
    }
    a.iter().zip(&b).all(|(x, y)| decode(x) == decode(y))
}

fn is_scheme(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphabetic())
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

/// §2.3.1 host-source: its scheme, host, port and path.
fn host_source(expression: &str) -> Option<(Option<&str>, &str, Option<&str>, &str)> {
    let (scheme, rest) = match expression.split_once("://") {
        Some((s, rest)) if is_scheme(s) => (Some(s), rest),
        _ => (None, expression),
    };
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (host, port) = match authority.rfind(':').filter(|i| !authority[*i..].contains(']')) {
        Some(i) => (&authority[..i], Some(&authority[i + 1..])),
        None => (authority, None),
    };
    let port_ok = |p: &str| p == "*" || !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    let labels = host.strip_prefix("*.").unwrap_or(host);
    let label =
        |l: &str| !l.is_empty() && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    let host_ok = host == "*"
        || host.starts_with('[') && host.ends_with(']')
        || labels.strip_suffix('.').unwrap_or(labels).split('.').all(label);
    let path_ok = !path.contains(['?', '#']);
    (host_ok && port.is_none_or(port_ok) && path_ok).then_some((scheme, host, port, path))
}

/// §6.7.2.8 "does url match expression in origin with redirect count".
fn expression_matches(expression: &str, url: &Url, origin: Option<&Url>, redirected: bool) -> bool {
    let scheme = url.scheme();
    if expression == "*" {
        return matches!(scheme, "http" | "https" | "ws" | "wss" | "ftp")
            || origin.is_some_and(|o| scheme_matches(o.scheme(), scheme));
    }
    if is(expression, "'self'") {
        // (blob: URLs have their maker's origin, but aren't "self" to other browsers either.)
        let Some(o) = origin.filter(|_| scheme != "blob") else { return false };
        let default = |u: &Url| u.port_or_default() == bb_url::default_port(u.scheme());
        return url.origin().same_origin(&o.origin())
            || o.host().is_some()
                && o.hostname() == url.hostname()
                && (o.port_or_default() == url.port_or_default() || default(o) && default(url))
                && (matches!(scheme, "https" | "wss") || o.scheme() == "http" && scheme == "ws");
    }
    if let Some(s) = expression.strip_suffix(':').filter(|s| is_scheme(s)) {
        return scheme_matches(s, scheme);
    }
    let Some((pattern, host, port, path)) = host_source(expression) else { return false };
    let scheme_ok = match pattern {
        Some(s) => scheme_matches(s, scheme),
        None => origin.is_some_and(|o| scheme_matches(o.scheme(), scheme)),
    };
    scheme_ok
        && url.host().is_some()
        && host_matches(host, &url.hostname())
        && port_matches(port, url)
        && (redirected || path_matches(path, &url.pathname()))
}

/// §6.7.2.7 "does url match source list in origin with redirect count".
fn list_matches(list: &[String], url: &Url, origin: Option<&Url>, redirected: bool) -> bool {
    // (`'none'` with others is no expression, and matches nothing by itself.)
    list.iter().any(|e| expression_matches(e, url, origin, redirected))
}

/// §6.7.2.4 "does nonce match source list".
fn nonce_matches(list: &[String], nonce: &str) -> bool {
    // (Other browsers don't mind space around it.)
    let nonce = nonce.trim_matches(SPACE);
    !nonce.is_empty() && list.iter().any(|e| nonce_source(e) == Some(nonce))
}

/// The key of a source like `'ed25519-…'` (Signature-based Integrity §2.3).
fn key_source(expression: &str) -> Option<&str> {
    let (algorithm, key) = expression.strip_prefix('\'')?.strip_suffix('\'')?.split_once('-')?;
    algorithm.eq_ignore_ascii_case("ed25519").then_some(key)
}

/// §6.7.2.5 "does integrity metadata match source list": all that it takes is in the list, the
/// keys of signatures too.
fn integrity_matches(list: &[String], metadata: &str) -> bool {
    let sources: Vec<(&str, String)> =
        list.iter().filter_map(|e| hash_source(e)).map(|(a, v)| (a, standard(v))).collect();
    let signers: Vec<String> = list.iter().filter_map(|e| key_source(e)).map(standard).collect();
    let keys = crate::integrity::keys(metadata);
    let mut tokens = metadata
        .split(SPACE)
        .map(|t| t.split_once('?').map_or(t, |(t, _)| t))
        .filter_map(|t| t.split_once('-'))
        .filter(|(a, _)| matches!(*a, "sha256" | "sha384" | "sha512"))
        .peekable();
    (tokens.peek().is_some() || !keys.is_empty())
        && keys.iter().all(|key| signers.contains(&standard(key)))
        && tokens.all(|(a, v)| sources.iter().any(|(b, w)| a == *b && standard(v) == *w))
}

/// §6.7.3.2 "does a source list allow all inline behavior for type".
fn allows_all_inline(list: &[String], kind: Inline) -> bool {
    let script = !matches!(kind, Inline::Style | Inline::StyleAttribute);
    has(list, "'unsafe-inline'")
        && !list.iter().any(|e| {
            nonce_source(e).is_some() || hash_source(e).is_some() || script && is(e, "'strict-dynamic'")
        })
}

impl Policy {
    /// §2.2.1 "parse a serialized CSP". None: it has no directives.
    pub fn parse(text: &str, report_only: bool, origin: Option<Url>) -> Option<Policy> {
        let mut directives: Vec<(String, Vec<String>)> = Vec::new();
        for token in text.split(';') {
            let token = token.trim_matches(SPACE);
            // (Step 2.2; other browsers drop one with control characters too.)
            let odd = |c: char| !c.is_ascii() || c.is_ascii_control() && !SPACE.contains(&c);
            if token.is_empty() || token.contains(odd) {
                continue;
            }
            let mut words = token.split(SPACE).filter(|w| !w.is_empty()).map(str::to_string);
            let name = words.next().unwrap_or_default().to_ascii_lowercase();
            if !directives.iter().any(|(n, _)| *n == name) {
                directives.push((name, words.collect()));
            }
        }
        let text = text.trim_matches(SPACE).to_string();
        (!directives.is_empty()).then_some(Policy { text, directives, report_only, origin })
    }

    /// The value of directive `name`.
    pub fn directive(&self, name: &str) -> Option<&[String]> {
        self.directives.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_slice())
    }

    /// The source list that decides for fetch directive `name` (§6.8.4 "should fetch directive
    /// execute").
    fn sources(&self, name: &str) -> Option<&[String]> {
        fallbacks(name).iter().find_map(|n| self.directive(n))
    }

    /// §6.7.2.1 "does request violate policy": the directive that it is about.
    pub fn violated_by(&self, r: &Request) -> Option<&'static str> {
        if r.destination == PREFETCH {
            // §6.7.2.2 "does resource hint request violate policy": what any directive allows
            // may be used, and so prefetched.
            self.directive("default-src")?;
            let mut lists = self.directives.iter().filter(|(name, _)| FETCHES.contains(&name.as_str()));
            let allowed = lists.any(|(_, l)| list_matches(l, r.url, self.origin.as_ref(), r.redirected));
            return (!allowed).then_some("default-src");
        }
        let name = effective_directive(r.destination)?;
        let list = self.sources(name)?;
        let matches = || list_matches(list, r.url, self.origin.as_ref(), r.redirected);
        let worker_as_script = name == "worker-src"
            && self.directive("worker-src").is_none()
            && self.directive("child-src").is_none();
        let allowed = match name {
            // §6.7.1.1 "script directives pre-request check".
            _ if name == "script-src-elem" || worker_as_script => {
                nonce_matches(list, r.nonce)
                    || integrity_matches(list, r.integrity)
                    || if has(list, "'strict-dynamic'") { !r.parser_inserted } else { matches() }
            }
            "style-src-elem" => nonce_matches(list, r.nonce) || matches(),
            _ => matches(),
        };
        (!allowed).then_some(name)
    }

    /// §4.2.3's inline check of `source`, by an element with this nonce (which the parser made,
    /// if it is a script). True: it is a violation.
    pub fn refuses_inline(
        &self,
        kind: Inline,
        source: &str,
        nonce: Option<&str>,
        parser_inserted: bool,
    ) -> bool {
        let Some(list) = self.sources(kind.directive()) else { return false };
        // §6.7.3.3 "does element match source list for type and source".
        if allows_all_inline(list, kind) {
            return false;
        }
        let element = matches!(kind, Inline::Script | Inline::Style);
        if element && nonce.is_some_and(|n| nonce_matches(list, n)) {
            return false;
        }
        if kind == Inline::Script && !parser_inserted && has(list, "'strict-dynamic'") {
            return false;
        }
        if !element && !has(list, "'unsafe-hashes'") {
            return true;
        }
        !list
            .iter()
            .filter_map(|e| hash_source(e))
            .any(|(algorithm, value)| hash(algorithm, source.as_bytes()) == standard(value))
    }

    /// §4.4 whether text can't be compiled as JavaScript. `trusted`: the page enforces Trusted
    /// Types for it.
    pub fn refuses_eval(&self, trusted: bool) -> bool {
        let allows = |l| has(l, "'unsafe-eval'") || trusted && has(l, "'trusted-types-eval'");
        self.sources("script-src").is_some_and(|l| !allows(l))
    }

    /// Whether `require-trusted-types-for` names the injection sinks for scripts (Trusted Types
    /// §4.2.1).
    pub fn requires_trusted_types(&self) -> bool {
        self.directive("require-trusted-types-for").is_some_and(|l| has(l, "'script'"))
    }

    /// Trusted Types §4.2.4 "should Trusted Type policy creation be blocked", for one policy:
    /// whether `trusted-types` is against a policy named `name`, given that there is one already
    /// or not.
    pub fn refuses_policy(&self, name: &str, exists: bool) -> bool {
        let Some(list) = self.directive("trusted-types") else { return false };
        // The tt-policy-name production.
        let is_name = |c: char| c.is_ascii_alphanumeric() || "-#=_/@.%".contains(c);
        let named = !name.is_empty() && name.chars().all(is_name) && list.iter().any(|e| e == name);
        exists && !has(list, "'allow-duplicates'") || !named && !list.iter().any(|e| e == "*")
    }

    /// Whether `url` isn't among the sources of directive `name` itself (base-uri §6.3.1,
    /// form-action §6.4.1, frame-ancestors §6.4.2).
    pub fn refuses(&self, name: &str, url: &Url, redirected: bool) -> bool {
        self.directive(name).is_some_and(|l| !list_matches(l, url, self.origin.as_ref(), redirected))
    }

    /// Whether the directive that decides for `name` wants samples of code in reports.
    pub fn wants_sample(&self, name: &str) -> bool {
        self.sources(name).is_some_and(|l| has(l, "'report-sample'"))
    }
}

/// The self-origin that a policy with the origin of `url` has, as a URL.
pub fn self_origin(url: &Url) -> Option<Url> {
    match url.origin() {
        o @ bb_url::Origin::Tuple(..) => Url::parse(&o.serialize()).ok(),
        bb_url::Origin::Opaque => None,
    }
}

impl List {
    /// §2.2.2 "parse a response's Content Security Policies".
    pub fn from_headers(headers: &[(String, String)], url: &Url) -> List {
        let origin = self_origin(url);
        let of = |name: &'static str, report_only: bool| {
            let origin = origin.clone();
            headers
                .iter()
                .filter(move |(k, _)| k.eq_ignore_ascii_case(name))
                .flat_map(|(_, v)| v.split(','))
                .filter_map(move |v| Policy::parse(v, report_only, origin.clone()))
                .map(Arc::new)
        };
        List(
            of("content-security-policy", false)
                .chain(of("content-security-policy-report-only", true))
                .collect(),
        )
    }

    /// Add the policy that a `<meta>` element declares (HTML §4.2.5.3), without the directives
    /// that only a header can have. Whether it had one.
    pub fn add_meta(&mut self, content: &str, origin: Option<Url>) -> bool {
        let Some(mut policy) = Policy::parse(content, false, origin) else { return false };
        policy
            .directives
            .retain(|(name, _)| !matches!(name.as_str(), "report-uri" | "frame-ancestors" | "sandbox"));
        self.0.push(Arc::new(policy));
        true
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The policies that a request violates, with the directive it is about: those that only
    /// report first (Fetch §4.1 main fetch steps 7 and 8).
    pub fn violated_by(&self, r: &Request) -> Vec<(Arc<Policy>, &'static str)> {
        let of = |report_only: bool| {
            self.0
                .iter()
                .filter(move |p| p.report_only == report_only)
                .filter_map(|p| p.violated_by(r).map(|d| (p.clone(), d)))
        };
        of(true).chain(of(false)).collect()
    }

    /// Whether a request is blocked. (Its reports are made elsewhere.)
    pub fn blocks(&self, r: &Request) -> bool {
        self.0.iter().any(|p| !p.report_only && p.violated_by(r).is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn policy(text: &str) -> Policy {
        Policy::parse(text, false, Some(url("https://site.test/dir/page"))).unwrap()
    }

    fn request<'a>(url: &'a Url, destination: &'a str) -> Request<'a> {
        Request { url, destination, nonce: "", integrity: "", parser_inserted: true, redirected: false }
    }

    fn allows(sources: &str, to: &str) -> bool {
        policy(&format!("img-src {sources}")).violated_by(&request(&url(to), "image")).is_none()
    }

    #[test]
    fn policies_are_parsed() {
        let p = policy(" Img-Src a.test  'none';;\tscript-src\n*; img-src b.test; é x; sandbox ");
        let names: Vec<&str> = p.directives.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["img-src", "script-src", "sandbox"]);
        assert_eq!(p.directive("img-src").unwrap(), ["a.test", "'none'"]);
        assert!(p.directive("sandbox").unwrap().is_empty());
        assert_eq!(Policy::parse(" ; ", false, None), None);
        let headers = [
            ("Content-Security-Policy-Report-Only".to_string(), "img-src x".to_string()),
            ("content-security-policy".to_string(), "img-src a, , font-src b".to_string()),
        ];
        let list = List::from_headers(&headers, &url("https://site.test/"));
        let texts: Vec<(&str, bool)> = list.0.iter().map(|p| (p.text.as_str(), p.report_only)).collect();
        assert_eq!(texts, [("img-src a", false), ("font-src b", false), ("img-src x", true)]);
    }

    #[test]
    fn sources_match_urls() {
        for (sources, to, expected) in [
            ("'none'", "https://site.test/", false),
            ("", "https://site.test/", false),
            ("'self'", "https://site.test/x", true),
            ("'SELF'", "wss://site.test/x", true),
            ("'self'", "http://site.test/x", false),
            ("'self'", "https://site.test:8443/x", false),
            ("'self'", "https://a.site.test/x", false),
            ("'self'", "blob:https://site.test/1", false),
            ("'self'", "data:,x", false),
            ("*", "https://a.test/", true),
            ("*", "http://a.test/", true),
            ("*", "data:,x", false),
            ("*", "blob:https://site.test/1", false),
            ("data:", "data:,x", true),
            ("http:", "https://a.test/", true),
            ("https:", "http://a.test/", false),
            ("blob:", "blob:https://site.test/1", true),
            ("a.test", "https://a.test/x", true),
            ("A.test", "https://a.test/x", true),
            ("a.test", "http://a.test/x", false),
            ("http://a.test", "https://a.test/x", true),
            ("a.test", "https://b.a.test/", false),
            ("*.a.test", "https://b.a.test/", true),
            ("*.a.test", "https://c.b.a.test/", true),
            ("*.a.test", "https://a.test/", false),
            ("a.test", "https://a.test:8443/", false),
            ("a.test:8443", "https://a.test:8443/", true),
            ("a.test:*", "https://a.test:8443/", true),
            ("a.test:443", "https://a.test/", true),
            ("http://a.test:80", "https://a.test/", true),
            ("a.test/p", "https://a.test/p", true),
            ("a.test/p", "https://a.test/p/q", false),
            ("a.test/p/", "https://a.test/p/q", true),
            ("a.test/p/", "https://a.test/p", false),
            ("a.test/%70", "https://a.test/p", true),
            ("a.test/", "https://a.test/p", true),
            ("127.0.0.1:81", "https://127.0.0.1:81/", true),
            ("a.test?x", "https://a.test/?x", false),
            ("a..test", "https://a.test/", false),
        ] {
            assert_eq!(allows(sources, to), expected, "{sources} {to}");
        }
        // The path of what a request was redirected to is nobody's business (§7.6).
        let to = url("https://a.test/secret");
        let r = Request { redirected: true, ..request(&to, "image") };
        assert_eq!(policy("img-src a.test/x").violated_by(&r), None);
        // A policy without an origin has no "self", nor a scheme for hosts.
        let p = Policy::parse("img-src 'self' a.test https://b.test", false, None).unwrap();
        for (to, ok) in [("https://a.test/", false), ("https://b.test/", true)] {
            assert_eq!(p.violated_by(&request(&url(to), "image")).is_none(), ok);
        }
    }

    #[test]
    fn directives_fall_back() {
        let to = url("https://a.test/");
        let violated = |p: &str, destination| policy(p).violated_by(&request(&to, destination));
        assert_eq!(violated("default-src 'none'", "image"), Some("img-src"));
        assert_eq!(violated("default-src 'none'; img-src *", "image"), None);
        assert_eq!(violated("default-src *; script-src 'none'", "script"), Some("script-src-elem"));
        assert_eq!(violated("script-src 'none'; script-src-elem *", "script"), None);
        assert_eq!(violated("script-src 'none'", "worker"), Some("worker-src"));
        assert_eq!(violated("script-src 'none'; child-src *", "worker"), None);
        assert_eq!(violated("child-src 'none'", "iframe"), Some("frame-src"));
        assert_eq!(violated("connect-src 'none'", ""), Some("connect-src"));
        assert_eq!(violated("default-src 'none'", "report"), None);
        assert_eq!(violated("default-src 'none'", "document"), None);
        assert_eq!(violated("img-src 'none'", "script"), None);
        assert_eq!(violated("img-src 'none'", PREFETCH), None);
        assert_eq!(violated("default-src 'none'; img-src b.test", PREFETCH), Some("default-src"));
        assert_eq!(violated("default-src 'none'; img-src a.test", PREFETCH), None);
    }

    #[test]
    fn scripts_by_nonce_hash_and_trust() {
        let to = url("https://a.test/");
        let r = request(&to, "script");
        let p = policy("script-src 'nonce-abc' 'sha256-eA_b'");
        assert!(p.violated_by(&r).is_some());
        assert!(p.violated_by(&Request { nonce: "abc", ..r }).is_none());
        assert!(p.violated_by(&Request { nonce: "ABC", ..r }).is_some());
        assert!(p.violated_by(&Request { integrity: "sha256-eA/b", ..r }).is_none());
        assert!(p.violated_by(&Request { integrity: "sha256-eA/b sha256-other", ..r }).is_some());
        assert!(p.violated_by(&Request { integrity: "sha1-x", ..r }).is_some());
        let p = policy("script-src 'ed25519-a+b/'");
        assert!(p.violated_by(&Request { integrity: "ed25519-a+b/", ..r }).is_none());
        assert!(p.violated_by(&Request { integrity: "ed25519-a+b/ ed25519-c", ..r }).is_some());
        assert!(p.violated_by(&Request { integrity: "ed25519-a+b/ sha256-x", ..r }).is_some());
        assert!(p.violated_by(&Request { integrity: "ed25519-???", ..r }).is_some());
        let p = policy("script-src 'strict-dynamic' 'nonce-abc' https:");
        assert!(p.violated_by(&r).is_some());
        assert!(p.violated_by(&Request { parser_inserted: false, ..r }).is_none());
    }

    #[test]
    fn code_in_the_document() {
        use Inline::*;
        let refuses =
            |p: &str, kind, source: &str, nonce| policy(p).refuses_inline(kind, source, nonce, true);
        assert!(refuses("script-src 'self'", Script, "x", None));
        assert!(!refuses("img-src 'self'", Script, "x", None));
        assert!(!refuses("script-src 'unsafe-inline'", ScriptAttribute, "x", None));
        assert!(refuses("script-src 'unsafe-inline' 'nonce-a'", Script, "x", None));
        assert!(!refuses("script-src 'unsafe-inline' 'nonce-a'", Script, "x", Some("a")));
        assert!(refuses("script-src 'nonce-a'", ScriptAttribute, "x", Some("a")));
        assert!(refuses("script-src 'unsafe-inline' 'strict-dynamic'", Navigation, "x", None));
        assert!(!refuses("style-src 'unsafe-inline' 'strict-dynamic'", Style, "x", None));
        assert!(refuses("script-src 'strict-dynamic'", Script, "x", None));
        assert!(!policy("script-src 'strict-dynamic'").refuses_inline(Script, "x", None, false));
        let hash = "'sha256-LXEWQrcmsEQBYnyp+6wy9chTD7GQPMTbAiWHF5IaSIE='"; // of "x"
        assert!(!refuses(&format!("default-src {hash}"), Script, "x", None));
        assert!(refuses(&format!("default-src {hash}"), Script, "y", None));
        assert!(refuses(&format!("default-src {hash}"), StyleAttribute, "x", None));
        assert!(!refuses(&format!("default-src {hash} 'unsafe-hashes'"), StyleAttribute, "x", None));
        assert!(policy("script-src 'self'").refuses_eval(true));
        assert!(!policy("script-src 'unsafe-eval'").refuses_eval(false));
        assert!(policy("script-src 'wasm-unsafe-eval'").refuses_eval(false));
        assert!(!policy("img-src 'none'").refuses_eval(false));
        assert!(!policy("script-src 'trusted-types-eval'").refuses_eval(true));
        assert!(policy("script-src 'trusted-types-eval'").refuses_eval(false));
    }

    #[test]
    fn trusted_types_directives() {
        assert!(policy("require-trusted-types-for 'script'").requires_trusted_types());
        assert!(!policy("require-trusted-types-for script").requires_trusted_types());
        assert!(!policy("require-trusted-types-for").requires_trusted_types());
        assert!(!policy("trusted-types a").requires_trusted_types());
        let refuses = |text: &str, name, exists| policy(text).refuses_policy(name, exists);
        assert!(!refuses("img-src *", "a", true));
        assert!(refuses("trusted-types", "a", false));
        assert!(refuses("trusted-types 'none'", "a", false));
        assert!(refuses("trusted-types 'none'", "'none'", false));
        assert!(!refuses("trusted-types 'none' a", "a", false));
        assert!(refuses("trusted-types a", "A", false));
        assert!(refuses("trusted-types a", "a", true));
        assert!(!refuses("trusted-types a 'allow-duplicates'", "a", true));
        assert!(!refuses("trusted-types *", "any name", false));
        assert!(refuses("trusted-types *", "any name", true));
        assert!(refuses("trusted-types *-x", "a-x", false));
        assert!(refuses("trusted-types a+b", "a+b", false));
    }
}
