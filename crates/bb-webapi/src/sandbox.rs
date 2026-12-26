//! Sandboxing (HTML §7.1.5): the flags a document's active sandboxing flag set can have, from
//! its frame's `sandbox` attribute, its ancestors, its opener and its Content-Security-Policy.

use std::rc::Rc;

use bb_dom::NodeId;
use bb_js::{JsResult, Value, Vm};

use crate::frames::{self, FrameOrigin, Nav};
use crate::host::Host;

/// A sandboxing flag set. (The flags for pointer lock, orientation lock, the Presentation
/// API and custom protocols aren't here, as none of those are.)
pub type Flags = u32;

/// The sandboxed navigation browsing context flag.
pub const NAVIGATION: Flags = 1;
/// The sandboxed auxiliary navigation browsing context flag.
pub const POPUPS: Flags = 1 << 1;
/// The sandboxed top-level navigation without user activation browsing context flag.
pub const TOP_NAVIGATION: Flags = 1 << 2;
/// The sandboxed top-level navigation with user activation browsing context flag.
pub const TOP_NAVIGATION_ACTIVATED: Flags = 1 << 3;
/// The sandboxed origin browsing context flag.
pub const ORIGIN: Flags = 1 << 4;
/// The sandboxed forms browsing context flag.
pub const FORMS: Flags = 1 << 5;
/// The sandboxed scripts browsing context flag.
pub const SCRIPTS: Flags = 1 << 6;
/// The sandboxed automatic features browsing context flag.
pub const AUTOMATIC_FEATURES: Flags = 1 << 7;
/// The sandboxed document.domain browsing context flag.
pub const DOCUMENT_DOMAIN: Flags = 1 << 8;
/// The sandbox propagates to auxiliary browsing contexts flag.
pub const PROPAGATES: Flags = 1 << 9;
/// The sandboxed modals flag.
pub const MODALS: Flags = 1 << 10;
/// The sandboxed downloads browsing context flag.
pub const DOWNLOADS: Flags = 1 << 11;

/// The keywords of a sandboxing directive that do something here, with the flags each lifts.
const KEYWORDS: &[(&str, Flags)] = &[
    ("allow-popups", POPUPS),
    ("allow-top-navigation", TOP_NAVIGATION | TOP_NAVIGATION_ACTIVATED),
    ("allow-top-navigation-by-user-activation", TOP_NAVIGATION_ACTIVATED),
    ("allow-same-origin", ORIGIN),
    ("allow-forms", FORMS),
    ("allow-scripts", SCRIPTS | AUTOMATIC_FEATURES),
    ("allow-popups-to-escape-sandbox", PROPAGATES),
    ("allow-modals", MODALS),
    ("allow-downloads", DOWNLOADS),
];

/// The other keywords of the `sandbox` attribute (HTML §4.8.5). Their features aren't here,
/// so a sandboxed document can't use them, with the keyword or without.
const OTHER_KEYWORDS: &[&str] = &[
    "allow-orientation-lock",
    "allow-pointer-lock",
    "allow-presentation",
    "allow-top-navigation-to-custom-protocols",
];

/// HTML §7.1.5 "parse a sandboxing directive".
pub fn parse(input: &str) -> Flags {
    input
        .split_ascii_whitespace()
        .filter_map(|t| KEYWORDS.iter().find(|(k, _)| t.eq_ignore_ascii_case(k)))
        .fold((DOWNLOADS << 1) - 1, |flags, (_, lifted)| flags & !lifted)
}

/// Whether `token` is a supported token of the `sandbox` attribute (HTML §4.8.5; for
/// DOMTokenList's supports(), which has it in ASCII lowercase).
pub fn supports(token: &str) -> bool {
    KEYWORDS.iter().any(|(k, _)| *k == token) || OTHER_KEYWORDS.contains(&token)
}

/// HTML §7.1.5 "CSP-derived sandboxing flags" of a response's headers: the last enforced
/// policy with a `sandbox` directive decides.
pub fn csp_flags(headers: &[(String, String)]) -> Flags {
    let mut flags = 0;
    for (_, value) in headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("content-security-policy")) {
        for policy in value.split(',') {
            // CSP §2.2.1 "parse a serialized CSP": the first directive of a name counts.
            let sandbox = policy.split(';').find_map(|directive| {
                let directive = directive.trim_matches(|c: char| c.is_ascii_whitespace());
                let end = directive.find(|c: char| c.is_ascii_whitespace()).unwrap_or(directive.len());
                directive[..end].eq_ignore_ascii_case("sandbox").then(|| &directive[end..])
            });
            if let Some(tokens) = sandbox {
                flags = parse(tokens);
            }
        }
    }
    flags
}

/// HTML §7.1.5 "determine the creation sandboxing flags" for the frame of `container` in
/// window `parent`'s document: its `sandbox` attribute's, and the document's own.
pub fn creation_flags(parent: &Host, container: NodeId) -> Flags {
    let own = parent.docs.try_borrow().ok().and_then(|docs| {
        let d = &docs[parent.main() as usize];
        d.is_html(container, "iframe").then(|| d.attr(container, "sandbox").map(parse)).flatten()
    });
    own.unwrap_or(0) | flags(parent)
}

/// The active sandboxing flag set of window `h`'s document.
pub fn flags(h: &Host) -> Flags {
    h.frames.borrow().sandbox
}

/// Whether window `h`'s document has any of `flags` in its active sandboxing flag set.
pub fn has(h: &Host, flags: Flags) -> bool {
    h.frames.borrow().sandbox & flags != 0
}

/// The popup sandboxing flag set of a window that window `h` opens (HTML §7.3.1.7 step 8.7):
/// its own flags, unless its sandbox lets popups escape.
pub fn popup_flags(h: &Host) -> Flags {
    let flags = flags(h);
    if flags & PROPAGATES != 0 {
        flags
    } else {
        0
    }
}

/// Whether scripting is enabled for window `h`'s document (HTML §8.1.3.4), which the sandbox
/// can turn off.
pub fn scripting(h: &Host) -> bool {
    !has(h, SCRIPTS)
}

/// Add the flags a response's policies give the document of a window that is there already
/// (an embedder's page), before it is parsed.
pub fn restrict(h: &Host, flags: Flags) {
    let mut f = h.frames.borrow_mut();
    f.sandbox |= flags;
    if flags & ORIGIN != 0 && matches!(f.origin, FrameOrigin::Tuple(_)) {
        f.origin = FrameOrigin::opaque();
    }
}

/// Who asks for a navigation (HTML §7.4.2.1 "source snapshot params", as far as sandboxing
/// goes), taken when it's asked.
#[derive(Clone)]
pub struct Source {
    nav: Rc<Nav>,
    flags: Flags,
    activated: bool,
}

impl Source {
    pub fn of(h: &Host) -> Source {
        let (nav, flags) = {
            let f = h.frames.borrow();
            (f.nav.clone(), f.sandbox)
        };
        Source { nav, flags, activated: crate::auxiliary::has_transient(h) }
    }

    /// HTML §7.4.2.4 "allowed by sandboxing to navigate" the navigable of window `target`.
    pub fn may_navigate(&self, target: &Host) -> bool {
        // Nothing to check without flags, the common case.
        if self.flags & (NAVIGATION | TOP_NAVIGATION | TOP_NAVIGATION_ACTIVATED) == 0 {
            return true;
        }
        let target_nav = target.frames.borrow().nav.clone();
        if Rc::ptr_eq(&self.nav, &target_nav) {
            return true;
        }
        let mut up = frames::parent_of(target);
        let top_level = up.is_none();
        while let Some((p, _)) = up {
            if Rc::ptr_eq(&p.frames.borrow().nav, &self.nav) {
                return true;
            }
            up = frames::parent_of(&p);
        }
        if top_level {
            let source_top = self.nav.host().map(|h| frames::top_of(&h));
            if source_top.is_some_and(|t| Rc::ptr_eq(&t.frames.borrow().nav, &target_nav)) {
                let flag = if self.activated { TOP_NAVIGATION_ACTIVATED } else { TOP_NAVIGATION };
                return self.flags & flag == 0;
            }
            if target_nav.permitted_navigator.borrow().ptr_eq(&Rc::downgrade(&self.nav)) {
                return true;
            }
        }
        self.flags & NAVIGATION == 0
    }
}

/// The error of an API whose navigation the sandbox doesn't allow (HTML §7.4.2.2 step 3 with
/// exceptionsEnabled).
pub(crate) fn refuse_navigation(vm: &mut Vm) -> JsResult<Value> {
    crate::exception::throw(vm, "SecurityError", "the document's sandbox doesn't allow this navigation")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directives() {
        let all = parse("");
        assert_eq!(all.count_ones(), 12);
        assert_eq!(parse("allow-nothing"), all);
        assert_eq!(parse(" ALLOW-Scripts\tallow-forms "), all & !(SCRIPTS | AUTOMATIC_FEATURES | FORMS));
        assert_eq!(parse("allow-top-navigation-by-user-activation") & TOP_NAVIGATION, TOP_NAVIGATION);
        assert_eq!(
            parse("allow-top-navigation allow-top-navigation-by-user-activation"),
            all & !(TOP_NAVIGATION | TOP_NAVIGATION_ACTIVATED)
        );
        // Only ASCII case-insensitive.
        assert_eq!(parse("allow-\u{17f}cripts"), all);
        assert!(supports("allow-pointer-lock") && supports("allow-scripts") && !supports("allow-Scripts"));
    }

    #[test]
    fn policies() {
        let csp = |values: &[&str]| {
            let headers: Vec<_> =
                values.iter().map(|v| ("Content-Security-Policy".to_string(), v.to_string())).collect();
            csp_flags(&headers)
        };
        assert_eq!(csp(&[]), 0);
        assert_eq!(csp(&["default-src 'self'"]), 0);
        assert_eq!(csp(&["img-src *; Sandbox"]), parse(""));
        assert_eq!(csp(&["sandbox allow-scripts; sandbox"]), parse("allow-scripts"));
        assert_eq!(csp(&["sandbox, img-src *; sandbox allow-forms", "img-src *"]), parse("allow-forms"));
        assert_eq!(csp(&["sandboxed allow-forms"]), 0);
        assert_eq!(csp_flags(&[("content-security-policy-report-only".into(), "sandbox".into())]), 0);
    }
}
