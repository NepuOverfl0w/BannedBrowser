//! Integrity-Policy (Subresource Integrity §3.8): a document can refuse scripts and style
//! sheets that say nothing about their integrity (`Integrity-Policy`), or have them reported
//! (`Integrity-Policy-Report-Only`).
use std::rc::Rc;

use bb_js::Vm;
use bb_url::Url;

use crate::host::Host;
use crate::structured::{dictionary, Item, Member, Params};

/// The network error of a request the policy blocks.
pub const BLOCKED: &str = "blocked by Integrity-Policy";

/// §3.8 an integrity policy. (Its only source is "inline", so one without it does nothing
/// and is kept without destinations.)
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Policy {
    script: bool,
    style: bool,
    endpoints: Vec<String>,
}

impl Policy {
    /// §3.8 "processing an integrity policy" of header `name`.
    fn parse(headers: &[(String, String)], name: &str) -> Policy {
        let Some(dict) = dictionary(headers, name) else { return Policy::default() };
        let list = |key: &str| {
            dict.iter().find(|(k, _)| k == key).map(|(_, v)| match v {
                Member::InnerList(items, _) => items.as_slice(),
                Member::Item(..) => &[],
            })
        };
        let has = |items: &[(Item, Params)], token: &str| {
            items.iter().any(|(i, _)| matches!(i, Item::Token(t) if t == token))
        };
        let destinations = list("blocked-destinations")
            .filter(|_| list("sources").is_none_or(|s| has(s, "inline")))
            .unwrap_or_default();
        let endpoints = list("endpoints").unwrap_or_default().iter().filter_map(|(i, _)| match i {
            Item::Token(t) | Item::String(t) => Some(t.clone()),
            _ => None,
        });
        Policy {
            script: has(destinations, "script"),
            style: has(destinations, "style"),
            endpoints: endpoints.collect(),
        }
    }

    fn covers(&self, destination: &str) -> bool {
        match destination {
            "script" => self.script,
            "style" => self.style,
            _ => false,
        }
    }
}

/// A document's integrity policy and report-only integrity policy (parts of its policy
/// container, HTML §7.1.7).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Policies {
    enforced: Policy,
    report_only: Policy,
    /// The Content Security Policies: the response's, and what `<meta>` elements added.
    pub csp: crate::csp::List,
    /// Whether a Content-Security-Policy came with the response, which hides nonces (HTML
    /// §3.2.6.4).
    pub(crate) header_csp: bool,
    /// Its Content-Security-Policy's sandboxing flags (HTML §7.1.5).
    pub sandbox: crate::sandbox::Flags,
}

impl Policies {
    /// §3.8.1 "parse Integrity-Policy headers", and the other policies in the headers of the
    /// response of `url`.
    pub fn from_headers(headers: &[(String, String)], url: &Url) -> Policies {
        Policies {
            csp: crate::csp::List::from_headers(headers, url),
            enforced: Policy::parse(headers, "integrity-policy"),
            report_only: Policy::parse(headers, "integrity-policy-report-only"),
            header_csp: headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-security-policy")),
            sandbox: crate::sandbox::csp_flags(headers),
        }
    }

    /// Whether no policy could be about a request.
    pub fn is_empty(&self) -> bool {
        self.enforced == Policy::default() && self.report_only == Policy::default() && self.csp.is_empty()
    }

    /// Whether a request to `url` is one the policies are about (§3.8.2 steps 2-4): not one
    /// that has integrity metadata its response can be checked against, or that has no
    /// network request to make.
    fn applies(url: &Url, cors: bool, integrity: &str) -> bool {
        !(cors && crate::integrity::has_metadata(integrity))
            && !matches!(url.scheme(), "about" | "blob" | "data")
    }

    /// §3.8.2 "should request be blocked by Integrity Policy", without reporting. `cors`: its
    /// mode is "cors" or "same-origin". For embedders that load style sheets themselves
    /// (their reports are made here all the same).
    pub fn blocks(&self, url: &Url, destination: &str, cors: bool, integrity: &str) -> bool {
        self.enforced.covers(destination) && Policies::applies(url, cors, integrity)
    }
}

/// Those of a response's headers that [`declare`] reads.
pub fn headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    let names = [
        "integrity-policy",
        "integrity-policy-report-only",
        "reporting-endpoints",
        "content-security-policy",
        "content-security-policy-report-only",
        "x-frame-options",
    ];
    headers.iter().filter(|(k, _)| names.iter().any(|n| k.eq_ignore_ascii_case(n))).cloned().collect()
}

/// Give a response's `headers` to the window of its document (or an embedder's page), before
/// the document is parsed.
pub fn declare(h: &Host, headers: &[(String, String)]) {
    let policies = Policies::from_headers(headers, &h.url.borrow());
    crate::sandbox::restrict(h, policies.sandbox);
    set(h, Rc::new(policies));
    let endpoints = crate::reporting::endpoints(headers, &h.url.borrow());
    h.reports.borrow_mut().set_endpoints(endpoints);
}

/// Give a worker its policies (HTML §10.2.4 "run a worker", "initialize worker global scope's
/// policy container"): those of its script's response, or `creator`'s for a script at a local
/// URL (`headers` None).
pub(crate) fn declare_worker(h: &Host, headers: Option<&[(String, String)]>, creator: Policies) {
    let Some(headers) = headers else { return set(h, Rc::new(creator)) };
    set(h, Rc::new(Policies::from_headers(headers, &h.url.borrow())));
    let endpoints = crate::reporting::endpoints(headers, &h.url.borrow());
    h.reports.borrow_mut().set_endpoints(endpoints);
}

pub(crate) fn set(h: &Host, policies: Rc<Policies>) {
    h.embedder.integrity_policies(&h.url.borrow(), &policies);
    *h.integrity_policies.borrow_mut() = policies;
}

/// §3.8.2 "should request be blocked by Integrity Policy": whether it is, once its violations
/// are reported.
pub(crate) fn blocked(
    vm: &mut Vm,
    h: &Host,
    url: &Url,
    destination: &'static str,
    cors: bool,
    integrity: &str,
) -> bool {
    let policies = h.integrity_policies.borrow().clone();
    let (block, report) = (policies.enforced.covers(destination), policies.report_only.covers(destination));
    if !(block || report) || !Policies::applies(url, cors, integrity) {
        return false;
    }
    // §3.8.3 "report violations". The request's URL is its first, before any redirect.
    let document_url = crate::reporting::strip(&h.url.borrow());
    let blocked_url = crate::reporting::strip(url);
    for (policy, report_only, violated) in
        [(&policies.enforced, false, block), (&policies.report_only, true, report)]
    {
        if !violated {
            continue;
        }
        // (The standard makes a report for each endpoint, and so none without one. Observers
        // are told in any case, as WPT's report-only-frame.html expects.)
        let named = policy.endpoints.iter().map(|e| Some(e.as_str()));
        let unnamed = policy.endpoints.is_empty().then_some(None);
        for endpoint in named.chain(unnamed) {
            use crate::reporting::Field;
            let body = vec![
                ("documentURL", Field::Text(document_url.clone())),
                ("blockedURL", Field::Text(blocked_url.clone())),
                ("destination", Field::Text(destination.to_string())),
                ("reportOnly", Field::Flag(report_only)),
            ];
            crate::reporting::queue(vm, h, "integrity-violation", endpoint, body);
        }
    }
    block
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policies(name: &str, value: &str) -> Policies {
        Policies::from_headers(
            &[(name.to_string(), value.to_string())],
            &Url::parse("https://a.test").unwrap(),
        )
    }

    #[test]
    fn what_a_policy_blocks() {
        let url = Url::parse("https://cdn.test/a").unwrap();
        let p = policies("Integrity-Policy", "blocked-destinations=(script), endpoints=(a \"b\")");
        assert_eq!(p.enforced.endpoints, ["a", "b"]);
        assert!(p.blocks(&url, "script", true, ""));
        assert!(!p.blocks(&url, "style", true, ""));
        assert!(!p.blocks(&url, "image", true, ""));
        // Known metadata on a request whose response can be read.
        assert!(!p.blocks(&url, "script", true, "sha256-AAAA"));
        assert!(p.blocks(&url, "script", false, "sha256-AAAA"));
        assert!(p.blocks(&url, "script", true, "sha1-AAAA"));
        for local in ["data:text/css,x", "blob:https://a.test/1", "about:blank"] {
            assert!(!p.blocks(&Url::parse(local).unwrap(), "script", false, ""), "{local}");
        }
        let p = policies("integrity-policy-report-only", "blocked-destinations=(script style)");
        assert!(!p.is_empty());
        assert!(!p.blocks(&url, "script", true, "") && p.report_only.covers("style"));
    }

    #[test]
    fn policies_that_do_nothing() {
        for value in [
            "",
            "blocked-destinations=script",
            "blocked-destinations=(\"script\")",
            "blocked-destinations=(script",
            "blocked-destinations=(image)",
            "blocked-destinations=(script), sources=(telepathy)",
            "blocked-destinations=(script), sources=inline",
        ] {
            assert!(policies("Integrity-Policy", value).is_empty(), "{value}");
        }
        assert!(!policies("Integrity-Policy", "blocked-destinations=(style), sources=(x inline)").is_empty());
    }
}
