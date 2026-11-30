//! Referrer Policy §§8.1–8.4, applied before every transport hop.
use bb_url::Url;

use crate::Headers;

pub use bb_url::referrer::{determine, Policy};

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

#[cfg(test)]
mod tests {
    use super::*;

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
