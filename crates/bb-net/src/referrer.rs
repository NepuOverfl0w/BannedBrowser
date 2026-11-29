//! Referrer Policy §§8.1–8.4, applied before every transport hop.
use bb_url::Url;

use crate::Headers;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Policy {
    NoReferrer,
    NoReferrerWhenDowngrade,
    SameOrigin,
    Origin,
    StrictOrigin,
    OriginWhenCrossOrigin,
    #[default]
    StrictOriginWhenCrossOrigin,
    UnsafeUrl,
}

impl Policy {
    /// A ReferrerPolicy enum value, excluding the empty/default sentinel.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "no-referrer" => Self::NoReferrer,
            "no-referrer-when-downgrade" => Self::NoReferrerWhenDowngrade,
            "same-origin" => Self::SameOrigin,
            "origin" => Self::Origin,
            "strict-origin" => Self::StrictOrigin,
            "origin-when-cross-origin" => Self::OriginWhenCrossOrigin,
            "strict-origin-when-cross-origin" => Self::StrictOriginWhenCrossOrigin,
            "unsafe-url" => Self::UnsafeUrl,
            _ => return None,
        })
    }
}

/// Native clients opt in to managed Referer headers. A null source explicitly
/// suppresses the header rather than retaining an earlier hop's value.
#[derive(Clone, Debug)]
pub struct Referrer {
    pub source: Option<Url>,
    pub policy: Policy,
}

impl Referrer {
    /// Referrer Policy §8.3; Fetch §4.1: replace the request's referrer with
    /// the reduced result. Redirects cannot restore stripped information.
    pub fn for_hop(&mut self, target: &Url) -> Option<String> {
        self.source = self.source.as_ref().and_then(|source| determine(source, target, self.policy));
        self.source.as_ref().map(Url::href)
    }

    /// Referrer Policy §§8.1–8.2: last recognized, non-empty header token wins.
    pub fn redirect_policy(&mut self, headers: &Headers) {
        for value in headers.get_all("referrer-policy") {
            for token in value.split(',') {
                if let Some(policy) = Policy::parse(token.trim_matches([' ', '\t'])) {
                    self.policy = policy;
                }
            }
        }
    }
}

// Secure Contexts §3.2 "Is origin potentially trustworthy?". Local schemes are
// rejected before this HTTP(S) referrer algorithm; loopback HTTP is trustworthy.
fn trustworthy(url: &Url) -> bool {
    matches!(url.scheme(), "https" | "wss")
        || url.host().is_some_and(|host| {
            host.is_loopback()
                || matches!(host, bb_url::Host::Domain(name)
                    if name.trim_end_matches('.') == "localhost"
                    || name.trim_end_matches('.').ends_with(".localhost"))
        })
}

/// Referrer Policy §§8.3–8.4: sanitize, cap long URLs to their origin, then
/// apply same-origin/downgrade policy. Only HTTP(S) source URLs are sent.
pub fn determine(source: &Url, target: &Url, policy: Policy) -> Option<Url> {
    if !matches!(source.scheme(), "http" | "https") || policy == Policy::NoReferrer {
        return None;
    }
    let mut full = source.clone();
    full.set_username("");
    full.set_password("");
    full.set_hash("");
    let mut origin = full.clone();
    origin.set_pathname("/");
    origin.set_search("");
    if full.href().len() > 4096 {
        full = origin.clone();
    }
    let same = full.origin().same_origin(&target.origin());
    let downgrade = trustworthy(&full) && !trustworthy(target);
    match policy {
        Policy::NoReferrer => None,
        Policy::UnsafeUrl => Some(full),
        Policy::Origin => Some(origin),
        Policy::SameOrigin => same.then_some(full),
        Policy::NoReferrerWhenDowngrade => (!downgrade).then_some(full),
        Policy::StrictOrigin => (!downgrade).then_some(origin),
        Policy::OriginWhenCrossOrigin => Some(if same { full } else { origin }),
        Policy::StrictOriginWhenCrossOrigin if same => Some(full),
        Policy::StrictOriginWhenCrossOrigin => (!downgrade).then_some(origin),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_matrix_distinguishes_same_cross_origin_and_downgrade() {
        let source = Url::parse("https://user:secret@source.test/private?q=1#fragment").unwrap();
        for (policy, same, cross, downgrade) in [
            (Policy::NoReferrer, None, None, None),
            (Policy::NoReferrerWhenDowngrade, Some("full"), Some("full"), None),
            (Policy::SameOrigin, Some("full"), None, None),
            (Policy::Origin, Some("origin"), Some("origin"), Some("origin")),
            (Policy::StrictOrigin, Some("origin"), Some("origin"), None),
            (Policy::OriginWhenCrossOrigin, Some("full"), Some("origin"), Some("origin")),
            (Policy::StrictOriginWhenCrossOrigin, Some("full"), Some("origin"), None),
            (Policy::UnsafeUrl, Some("full"), Some("full"), Some("full")),
        ] {
            for (target, expected) in [
                ("https://source.test/target", same),
                ("https://other.test/target", cross),
                ("http://other.test/target", downgrade),
            ] {
                let expected = expected.map(|kind| {
                    if kind == "full" {
                        "https://source.test/private?q=1"
                    } else {
                        "https://source.test/"
                    }
                });
                let actual = determine(&source, &Url::parse(target).unwrap(), policy).map(|url| url.href());
                assert_eq!(actual.as_deref(), expected, "{policy:?}: {target}");
            }
        }
    }

    #[test]
    fn loopback_is_not_a_security_downgrade_and_long_urls_are_reduced() {
        let source = Url::parse("https://source.test/private").unwrap();
        for target in ["http://127.5.4.3/", "http://[::1]/", "http://localhost/", "http://test.localhost./"] {
            assert!(
                determine(&source, &Url::parse(target).unwrap(), Policy::StrictOrigin).is_some(),
                "{target}"
            );
        }
        let long = Url::parse(&format!("https://source.test/{}", "x".repeat(4096))).unwrap();
        assert_eq!(determine(&long, &source, Policy::UnsafeUrl).unwrap().href(), "https://source.test/");
        for local in ["about:blank", "data:text/plain,text", "file:///private/file"] {
            assert!(determine(&Url::parse(local).unwrap(), &source, Policy::UnsafeUrl).is_none());
        }
    }

    #[test]
    fn redirect_header_parsing_cannot_restore_a_reduced_or_suppressed_referrer() {
        let mut state = Referrer {
            source: Some(Url::parse("https://source.test/private?secret=1").unwrap()),
            policy: Policy::Origin,
        };
        let target = Url::parse("https://other.test/").unwrap();
        assert_eq!(state.for_hop(&target).as_deref(), Some("https://source.test/"));
        let mut headers = Headers::new();
        headers.append("Referrer-Policy", "invalid, no-referrer");
        headers.append("Referrer-Policy", "unsafe-url, unknown");
        state.redirect_policy(&headers);
        assert_eq!(state.policy, Policy::UnsafeUrl);
        assert_eq!(state.for_hop(&target).as_deref(), Some("https://source.test/"));
        state.policy = Policy::NoReferrer;
        assert_eq!(state.for_hop(&target), None);
        state.policy = Policy::UnsafeUrl;
        assert_eq!(state.for_hop(&target), None);
    }

    #[test]
    fn randomized_header_tokens_and_urls_never_panic_or_emit_credentials_or_fragments() {
        let mut seed = 91u64;
        let target = Url::parse("http://other.test/").unwrap();
        for _ in 0..2000 {
            let mut text = String::new();
            for _ in 0..32 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                text.push(char::from_u32((seed % 0x110000) as u32).unwrap_or('\u{fffd}'));
            }
            let source = Url::parse(&format!("https://user:secret@source.test/{text}")).unwrap();
            let mut state = Referrer { source: Some(source), policy: Policy::UnsafeUrl };
            let mut headers = Headers::new();
            headers.append("Referrer-Policy", &text);
            state.redirect_policy(&headers);
            let result = state.for_hop(&target).unwrap();
            let url = Url::parse(&result).unwrap();
            assert!(url.username().is_empty() && url.password().is_empty() && url.hash().is_empty());
        }
    }
}
