//! Subresource Integrity §3.3: strongest understood metadata verifies bytes.

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Algorithm {
    Sha256,
    Sha384,
    Sha512,
}

/// A hash-with-options token (SRI §3.5): its algorithm and base64 value. One that doesn't
/// match the grammar (an unknown algorithm, no value, or characters base64 and base64url
/// don't have) is ignored.
fn expression(token: &str) -> Option<(Algorithm, &str)> {
    let expression = token.split_once('?').map_or(token, |(expression, _)| expression);
    let (algorithm, digest) = expression.split_once('-')?;
    let algorithm = match algorithm {
        "sha256" => Algorithm::Sha256,
        "sha384" => Algorithm::Sha384,
        "sha512" => Algorithm::Sha512,
        _ => return None,
    };
    let value = digest.trim_end_matches('=');
    // (More padding than base64 has is a value that matches nothing, as in browsers: WPT
    // preload/subresource-integrity-font.html.)
    let valid = !value.is_empty()
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'-' | b'_'));
    valid.then_some((algorithm, digest))
}

fn tokens(metadata: &str) -> impl Iterator<Item = &str> {
    // Infra's ASCII whitespace, not Unicode whitespace.
    metadata.split(['\t', '\n', '\u{c}', '\r', ' '])
}

/// SRI §§3.3.2–3.3.4: ignore unknown algorithms, choose the strongest understood
/// algorithm, and accept any matching digest at that strength. An invalid
/// stronger digest must not fall back to a weaker matching one.
pub fn matches(bytes: &[u8], metadata: &str) -> bool {
    let Some(strongest) = tokens(metadata).filter_map(expression).map(|(algorithm, _)| algorithm).max()
    else {
        return true;
    };
    let actual = match strongest {
        Algorithm::Sha256 => bb_crypto::sha256(bytes).to_vec(),
        Algorithm::Sha384 => bb_crypto::sha384(bytes).to_vec(),
        Algorithm::Sha512 => bb_crypto::sha512(bytes).to_vec(),
    };
    tokens(metadata).filter_map(expression).any(|(algorithm, encoded)| {
        if algorithm != strongest || encoded.len() > 88 {
            return false;
        }
        // SRI hash expressions accept base64url and omitted padding too.
        // Split at the algorithm's first '-' only: '-' is a digest character.
        let encoded = encoded.replace('-', "+").replace('_', "/");
        let Some(expected) = crate::window::base64_decode(&encoded) else { return false };
        expected.len() == actual.len()
            && expected.iter().zip(&actual).fold(0u8, |diff, (a, b)| diff | (a ^ b)) == 0
    })
}

/// The network error of a response that isn't what its request's integrity metadata says.
pub const FAILED: &str = "integrity check failed";

/// Fetch §4.1 main fetch step 22 for a request with integrity `metadata`: whether its
/// response may be used. An opaque response has no body to check, so it can't be with any
/// metadata.
pub fn allows(metadata: &str, body: &[u8], opaque: bool) -> bool {
    metadata.is_empty() || (!opaque && matches(body, metadata))
}

/// Whether `metadata` has any that can be checked.
pub(crate) fn has_metadata(metadata: &str) -> bool {
    tokens(metadata).any(|t| expression(t).is_some()) || !keys(metadata).is_empty()
}

/// The Ed25519 public keys `metadata` names (Signature-based Integrity §2.1.2), each once: the
/// response must have a signature made with one of them.
pub(crate) fn keys(metadata: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for token in tokens(metadata) {
        let token = token.split_once('?').map_or(token, |(expression, _)| expression);
        let Some((algorithm, key)) = token.split_once('-') else { continue };
        let value = key.trim_end_matches('=');
        let valid = !value.is_empty()
            && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'-' | b'_'));
        if algorithm.eq_ignore_ascii_case("ed25519") && valid && !out.contains(&key) {
            out.push(key);
        }
    }
    out
}

/// The Accept-Signature header of a request with integrity `metadata`, if it names keys.
pub fn accept_signature(metadata: &str) -> Option<String> {
    crate::message_signatures::accept_signature(&keys(metadata))
}

/// Whether a response with `headers` has anything for [`signed`] to check.
pub fn needs_check(headers: &[(String, String)], metadata: &str) -> bool {
    crate::message_signatures::makes_assertions(headers) || !keys(metadata).is_empty()
}

/// Signature-based Integrity §2.2.1, for the (unfiltered) response to a `method` request for
/// `url` with integrity `metadata`: whether it is what its own Unencoded-Digest and signatures
/// say, and has a signature of a key the metadata names. (Its hashes are [`allows`]'s.)
pub fn signed(method: &str, url: &bb_url::Url, r: &crate::net::HttpResponse, metadata: &str) -> bool {
    !needs_check(&r.headers, metadata)
        || crate::message_signatures::verify(
            &crate::message_signatures::Request { method, url },
            r,
            &keys(metadata),
        )
}

/// HTML §4.6.8.20 "match integrity metadata": whether a request with `consumer` metadata may
/// take the response of a preload with `preload` metadata: it asks for none, or the same.
pub fn consumer_matches(consumer: &str, preload: &str) -> bool {
    let parse = |metadata| {
        let mut list: Vec<_> = tokens(metadata).filter_map(expression).collect();
        list.sort();
        list.dedup();
        let mut keys = keys(metadata);
        keys.sort();
        (list, keys)
    };
    let wanted = parse(consumer);
    (wanted.0.is_empty() && wanted.1.is_empty()) || wanted == parse(preload)
}

/// Whether a document of origin `page` may use style sheet response `r`, fetched through
/// `urls` (its URL list), and whether script may read it (CSSOM §6.1 origin-clean). For
/// embedders that load style sheets themselves (`Embedder::preloads_stylesheets`). `cors`:
/// the link's crossorigin state, as whether credentials are included; `integrity`: its
/// integrity metadata.
pub fn sheet_allowed(
    page: &bb_url::Url,
    urls: &[&bb_url::Url],
    r: &crate::net::HttpResponse,
    cors: Option<bool>,
    integrity: &str,
) -> Result<bool, String> {
    let cross = |url: &bb_url::Url| cross_origin(page, url);
    let tainted = urls.iter().any(|u| cross(u));
    if tainted {
        if let Some(include) = cors {
            // Fetch §4.4 HTTP-redirect fetch step 9: a redirect from one other origin to
            // another makes the request's origin opaque.
            let hop = |w: &[&bb_url::Url]| cross(w[0]) && w[0].origin() != w[1].origin();
            let origin =
                if urls.windows(2).any(hop) { "null".to_string() } else { page.origin().serialize() };
            crate::cors::cors_check(r, &origin, include)?;
        }
    }
    let opaque = tainted && cors.is_none();
    if !allows(integrity, &r.body, opaque) || !signed("GET", &r.url, r, integrity) {
        return Err(FAILED.to_string());
    }
    Ok(!opaque)
}

/// Whether `url` is cross-origin to the document at `page`. (Files are one origin here, and
/// data: and blob: URLs are the document's own.)
pub fn cross_origin(page: &bb_url::Url, url: &bb_url::Url) -> bool {
    match url.scheme() {
        "data" | "blob" => false,
        "file" => page.scheme() != "file",
        _ => page.origin() != url.origin(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata() -> [String; 3] {
        [
            format!("sha256-{}", crate::window::base64_encode(&bb_crypto::sha256(b"abc"))),
            format!("sha384-{}", crate::window::base64_encode(&bb_crypto::sha384(b"abc"))),
            format!("sha512-{}", crate::window::base64_encode(&bb_crypto::sha512(b"abc"))),
        ]
    }

    #[test]
    fn strongest_supported_algorithm_controls_matching() {
        let [weak, middle, strong] = metadata();
        for expression in [&weak, &middle, &strong] {
            assert!(matches(b"abc", expression));
            assert!(!matches(b"changed", expression));
        }
        assert!(matches(b"abc", &format!("sha256-invalid {middle}")));
        assert!(!matches(b"abc", &format!("{weak} sha512-invalid")));
        assert!(matches(b"abc", &format!("sha512-invalid {strong}")));
        // A malformed expression is ignored (WPT subresource-integrity.html).
        assert!(matches(b"abc", &format!("{weak} sha512")));
        assert!(matches(b"abc", "unknown-anything unsupported sha999-value"));
    }

    #[test]
    fn url_alphabet_padding_options_and_ascii_whitespace_are_supported() {
        for expression in metadata() {
            let (name, digest) = expression.split_once('-').unwrap();
            let url = digest.replace('+', "-").replace('/', "_");
            assert!(matches(b"abc", &format!("{name}-{url}")));
            assert!(matches(b"abc", &format!("{name}-{}", url.trim_end_matches('='))));
            assert!(matches(b"abc", &format!("\t\n{expression}?unrecognized?option\r\u{c}")));
        }
        // (U+00A0 doesn't separate tokens, so this has no good one.)
        assert!(!matches(b"abc", &format!("{}\u{a0}ignored sha256-YWJj", metadata()[0])));
        for malformed in ["sha512-$$$$", "sha512-", "sha512", "sha256-...", "-", "?-="] {
            assert!(matches(b"abc", malformed), "{malformed}");
        }
        assert!(!matches(b"abc", "sha512-YWJj"));
        assert!(!matches(b"abc", "sha512-YWJj===="));
    }

    #[test]
    fn opaque_responses_and_preloads() {
        let [weak, _, strong] = metadata();
        assert!(allows("", b"abc", true));
        assert!(allows(&weak, b"abc", false));
        assert!(!allows(&weak, b"abc", true), "an opaque response has no body to check");
        assert!(consumer_matches("", &weak));
        assert!(consumer_matches("unknown-x", &weak));
        assert!(consumer_matches(&format!("{strong} {weak}"), &format!("{weak} {strong}")));
        assert!(!consumer_matches(&weak, ""));
        assert!(!consumer_matches(&weak, &strong));
    }

    #[test]
    fn style_sheets_need_cors_for_integrity_across_origins() {
        let url = |u: &str| bb_url::Url::parse(u).unwrap();
        let page = url("https://a.test/p");
        let (own, cdn, other) = (url("https://a.test/s"), url("https://cdn.test/s"), url("https://b.test/s"));
        let response = |allow: Option<&str>| crate::net::HttpResponse {
            url: own.clone(),
            status: 200,
            status_text: String::new(),
            headers: allow
                .map(|a| ("access-control-allow-origin".to_string(), a.to_string()))
                .into_iter()
                .collect(),
            body: b"abc".to_vec(),
            body_error: None,
            timing: None,
        };
        let [good, ..] = metadata();
        let bad = "sha256-deadbeef";
        let check = |urls: &[&bb_url::Url], allow, cors, integrity: &str| {
            sheet_allowed(&page, urls, &response(allow), cors, integrity)
        };
        assert_eq!(check(&[&own], None, None, &good), Ok(true));
        assert!(check(&[&own], None, None, bad).is_err());
        // Without CORS another origin's sheet applies, unread; with integrity it can't.
        assert_eq!(check(&[&cdn], None, None, ""), Ok(false));
        assert!(check(&[&cdn], Some("*"), None, &good).is_err());
        assert!(check(&[&own, &cdn], Some("*"), None, &good).is_err());
        assert_eq!(check(&[&cdn], Some("*"), Some(false), &good), Ok(true));
        assert_eq!(check(&[&cdn], Some("https://a.test"), Some(false), &good), Ok(true));
        assert!(check(&[&cdn], Some("*"), Some(false), bad).is_err());
        assert!(check(&[&cdn], None, Some(false), "").is_err(), "a failed CORS check");
        assert!(check(&[&cdn], Some("*"), Some(true), "").is_err(), "credentials need the origin named");
        assert!(check(&[&cdn, &other], Some("https://a.test"), Some(false), "").is_err());
        assert_eq!(check(&[&cdn, &other], Some("null"), Some(false), ""), Ok(true));
    }

    #[test]
    fn randomized_metadata_never_panics() {
        let mut seed = 719u64;
        for _ in 0..3000 {
            let mut text = "sha512-".to_string();
            for _ in 0..64 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                text.push(char::from_u32((seed % 0x110000) as u32).unwrap_or('\u{fffd}'));
            }
            let _ = matches(b"untrusted bytes", &text);
        }
    }
}
