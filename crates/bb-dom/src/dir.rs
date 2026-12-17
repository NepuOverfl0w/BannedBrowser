//! Directionality (HTML §3.2.6.4): what `:dir()` matches.

use crate::{Document, InputType, NodeData, NodeId};

/// The direction of a character's bidirectional class, if it is a strong one (L, R or AL).
fn strong(c: char) -> Option<bool> {
    use unicode_bidi::{bidi_class, BidiClass};
    match bidi_class(c) {
        BidiClass::L => Some(false),
        BidiClass::R | BidiClass::AL => Some(true),
        _ => None,
    }
}

/// HTML §3.2.6.4 "text node directionality": its first strong character's.
fn text_direction(s: &str) -> Option<bool> {
    s.chars().find_map(strong)
}

impl Document {
    fn dir_state(&self, el: NodeId) -> Option<String> {
        self.attr(el, "dir")
            .map(str::to_ascii_lowercase)
            .filter(|v| matches!(v.as_str(), "ltr" | "rtl" | "auto"))
    }

    /// HTML §3.2.6.4 an element's directionality: true for rtl.
    pub fn is_rtl(&self, el: NodeId) -> bool {
        let mut cur = el;
        // Each step either answers or moves to the parent (or the shadow host).
        loop {
            match self.dir_state(cur).as_deref() {
                Some("ltr") => return false,
                Some("rtl") => return true,
                Some(_) => return self.auto_directionality(cur).unwrap_or(false),
                // A bdi without a valid dir is auto.
                None if self.is_html(cur, "bdi") => return self.auto_directionality(cur).unwrap_or(false),
                None => {}
            }
            if self.document_element() == Some(cur) {
                return false;
            }
            let Some(parent) = self.parent(cur) else { return false };
            cur = match &self.node(parent).data {
                NodeData::Element(_) => parent,
                _ => match self.shadow_host(parent) {
                    Some(host) => host,
                    None => return false,
                },
            };
        }
    }

    /// HTML §3.2.6.4 "auto directionality".
    fn auto_directionality(&self, el: NodeId) -> Option<bool> {
        // An auto-directionality form-associated element: its value.
        let value_based = self.is_html(el, "textarea")
            || (self.is_html(el, "input")
                && matches!(
                    self.input_type(el),
                    InputType::Text | InputType::Search | InputType::Tel | InputType::Url | InputType::Email
                ));
        if value_based {
            let v = self.control_value(el);
            if let Some(d) = text_direction(&v) {
                return Some(d);
            }
            return if v.is_empty() { None } else { Some(false) };
        }
        // A slot in a shadow tree: its assigned nodes.
        if self.is_slot(el) && self.containing_shadow_root(el).is_some() {
            let assigned = self.find_slottables(el);
            if !assigned.is_empty() {
                for n in assigned {
                    let d = match &self.node(n).data {
                        NodeData::Text(t) => text_direction(t),
                        NodeData::Element(_) => self.contained_text_direction(n, false),
                        _ => None,
                    };
                    if d.is_some() {
                        return d;
                    }
                }
                return None;
            }
        }
        self.contained_text_direction(el, true)
    }

    /// HTML §3.2.6.4 "contained text auto directionality": the first strong character of the
    /// element's text, skipping bdi, script, style and textarea elements and elements with a
    /// valid dir attribute; a slot in a shadow tree gives its host's directionality.
    fn contained_text_direction(&self, el: NodeId, can_exclude_root: bool) -> Option<bool> {
        let mut stack: Vec<NodeId> = self.children(el).collect();
        stack.reverse();
        if !can_exclude_root {
            // The element itself is excluded like its descendants would be.
            if self.excluded_from_auto(el) {
                return None;
            }
        }
        while let Some(n) = stack.pop() {
            match &self.node(n).data {
                NodeData::Text(t) => {
                    if let Some(d) = text_direction(t) {
                        return Some(d);
                    }
                }
                NodeData::Element(_) => {
                    if self.excluded_from_auto(n) {
                        continue;
                    }
                    // A slot in a shadow tree gives its shadow host's directionality.
                    if let Some(root) = self.containing_shadow_root(n).filter(|_| self.is_slot(n)) {
                        if let Some(host) = self.shadow_host(root) {
                            return Some(self.is_rtl(host));
                        }
                    }
                    let mut kids: Vec<NodeId> = self.children(n).collect();
                    kids.reverse();
                    stack.extend(kids);
                }
                _ => {}
            }
        }
        None
    }

    fn excluded_from_auto(&self, n: NodeId) -> bool {
        ["bdi", "script", "style", "textarea"].iter().any(|t| self.is_html(n, t))
            || self.dir_state(n).is_some()
    }
}

#[cfg(test)]
mod tests {
    use crate::{Document, Namespace, NodeId, ShadowRootInfo};

    fn el(d: &mut Document, parent: NodeId, name: &str, dir: Option<&str>) -> NodeId {
        let n = d.create_element(Namespace::Html, name, Vec::new());
        if let Some(v) = dir {
            d.set_attr(n, "dir", v);
        }
        d.append_child(parent, n);
        n
    }

    #[test]
    fn directionality() {
        let mut d = Document::new();
        let html = el(&mut d, Document::ROOT, "html", None);
        let rtl = el(&mut d, html, "div", Some("RTL"));
        let inherits = el(&mut d, rtl, "span", None);
        assert!(d.is_rtl(rtl) && d.is_rtl(inherits) && !d.is_rtl(html));
        // dir=auto: the first strong character, skipping elements with their own dir.
        let auto = el(&mut d, html, "p", Some("auto"));
        let skipped = el(&mut d, auto, "b", Some("ltr"));
        let t = d.create_text("abc");
        d.append_child(skipped, t);
        let hebrew = d.create_text("123 \u{05D0}");
        d.append_child(auto, hebrew);
        assert!(d.is_rtl(auto));
        // A bdi with no strong character is ltr, whatever its parent.
        let bdi = el(&mut d, rtl, "bdi", None);
        let digits = d.create_text("42");
        d.append_child(bdi, digits);
        assert!(!d.is_rtl(bdi));
        // In a shadow tree, a dir=auto element reaching a slot takes the host's direction.
        let host = el(&mut d, rtl, "div", None);
        let sr = d.attach_shadow(host, ShadowRootInfo { open: true, ..Default::default() });
        let inner = el(&mut d, sr, "div", Some("auto"));
        el(&mut d, inner, "slot", None);
        assert!(d.is_rtl(inner));
    }
}
