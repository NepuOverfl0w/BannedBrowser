//! Referrer Policy §§8.1–8.4: the policies and "determine request's referrer", shared by the
//! network layer (bb-net, which sends Referer headers) and the Fetch layer (bb-webapi,
//! which reduces a request's referrer on each redirect hop).
use crate::Url;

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

// Secure Contexts §3.2 "Is origin potentially trustworthy?". Local schemes are
// rejected before this HTTP(S) referrer algorithm; loopback HTTP is trustworthy.
fn trustworthy(url: &Url) -> bool {
    matches!(url.scheme(), "https" | "wss")
        || url.host().is_some_and(|host| {
            host.is_loopback()
                || matches!(host, crate::Host::Domain(name)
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
}
