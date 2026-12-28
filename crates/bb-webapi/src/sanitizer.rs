//! The HTML Sanitizer (HTML §8.6): sanitizer configurations, their algorithms (§8.6.3,
//! §8.6.4), the built-in configurations (§8.6.5), and sanitizing a parsed tree.
//!
//! The standard sanitizes inside tree construction (HTML §13.2.6: "create an element for
//! the token" drops disallowed attributes, and elements the configuration removes or
//! replaces with their children stay on the stack of open elements without being
//! inserted). The parser here builds the whole tree first and this module then walks it:
//! the elements the parser kept on its stack are the ones in the tree, so removing them, or
//! moving their children up, gives the same tree, and text that removal brings together is
//! merged into one Text node as the parser would have. Sanitizing runs on the parser's own
//! document, before the nodes reach a page, so removed elements never run custom element
//! constructors, load anything, or queue mutation records.

use bb_dom::{Document, Namespace, NodeData, NodeId};

pub const HTML: &str = "http://www.w3.org/1999/xhtml";
pub const SVG: &str = "http://www.w3.org/2000/svg";
pub const MATHML: &str = "http://www.w3.org/1998/Math/MathML";
pub const XLINK: &str = "http://www.w3.org/1999/xlink";

/// A canonical SanitizerElementNamespace or SanitizerAttributeNamespace: a name and a
/// namespace (None is null).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Name {
    pub name: String,
    pub ns: Option<String>,
}

impl Name {
    pub fn new(name: &str, ns: Option<&str>) -> Name {
        Name { name: name.to_string(), ns: ns.map(str::to_string) }
    }

    fn html(name: &str) -> Name {
        Name::new(name, Some(HTML))
    }

    fn attr(name: &str) -> Name {
        Name::new(name, None)
    }

    /// HTML §2.3.? "custom data attribute": `data-` and more, no namespace, no ASCII upper
    /// alpha.
    fn is_custom_data(&self) -> bool {
        self.ns.is_none()
            && self.name.len() > 5
            && self.name.starts_with("data-")
            && !self.name.bytes().any(|b| b.is_ascii_uppercase())
    }
}

/// A canonical SanitizerElementNamespaceWithAttributes.
#[derive(Clone, PartialEq, Debug)]
pub struct Elem {
    pub name: Name,
    pub attributes: Option<Vec<Name>>,
    pub remove_attributes: Option<Vec<Name>>,
}

impl Elem {
    #[cfg(test)]
    fn plain(name: Name) -> Elem {
        Elem { name, attributes: None, remove_attributes: Some(Vec::new()) }
    }
}

/// A SanitizerConfig (absent members are None). Items in it are canonical: names come from
/// the conversion with their default namespaces filled in.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Config {
    pub elements: Option<Vec<Elem>>,
    pub remove_elements: Option<Vec<Name>>,
    pub replace_with_children: Option<Vec<Name>>,
    pub processing_instructions: Option<Vec<String>>,
    pub remove_processing_instructions: Option<Vec<String>>,
    pub attributes: Option<Vec<Name>>,
    pub remove_attributes: Option<Vec<Name>>,
    pub comments: Option<bool>,
    pub data_attributes: Option<bool>,
    pub javascript_urls: Option<bool>,
}

/// A sanitizer action for an element (§8.6.4).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Keep,
    Remove,
    ReplaceWithChildren,
}

fn has_duplicates<T: PartialEq>(v: &[T]) -> bool {
    v.iter().enumerate().any(|(i, a)| v[..i].contains(a))
}

/// Remove `item` from an optional list; whether it was there.
fn remove_from<T: PartialEq>(list: &mut Option<Vec<T>>, item: &T) -> bool {
    match list {
        Some(l) => {
            let before = l.len();
            l.retain(|x| x != item);
            l.len() != before
        }
        None => false,
    }
}

fn elems_contain(elems: &[Elem], name: &Name) -> bool {
    elems.iter().any(|e| &e.name == name)
}

fn intersects(a: &[Name], b: &[Name]) -> bool {
    a.iter().any(|x| b.contains(x))
}

impl Config {
    /// §8.6.2 "canonicalize the configuration" (the items are canonical already).
    pub fn canonicalize(&mut self, permissive: bool) {
        if self.elements.is_none() && self.remove_elements.is_none() {
            self.remove_elements = Some(Vec::new());
        }
        if self.attributes.is_none() && self.remove_attributes.is_none() {
            self.remove_attributes = Some(Vec::new());
        }
        if self.processing_instructions.is_none() && self.remove_processing_instructions.is_none() {
            if permissive {
                self.remove_processing_instructions = Some(Vec::new());
            } else {
                self.processing_instructions = Some(Vec::new());
            }
        }
        if self.comments.is_none() {
            self.comments = Some(permissive);
        }
        if self.attributes.is_some() && self.data_attributes.is_none() {
            self.data_attributes = Some(permissive);
        }
        if self.javascript_urls.is_none() {
            self.javascript_urls = Some(permissive);
        }
    }

    /// §8.6.4 "determine whether a canonical SanitizerConfig is valid".
    pub fn is_valid(&self) -> bool {
        if self.elements.is_some() && self.remove_elements.is_some() {
            return false;
        }
        if self.processing_instructions.is_some() && self.remove_processing_instructions.is_some() {
            return false;
        }
        if self.attributes.is_some() && self.remove_attributes.is_some() {
            return false;
        }
        if let Some(e) = &self.elements {
            let names: Vec<&Name> = e.iter().map(|e| &e.name).collect();
            if has_duplicates(&names) {
                return false;
            }
        } else if self.remove_elements.as_deref().is_some_and(has_duplicates) {
            return false;
        }
        if self.replace_with_children.as_deref().is_some_and(has_duplicates) {
            return false;
        }
        if let Some(p) = &self.processing_instructions {
            if has_duplicates(p) {
                return false;
            }
        } else if self.remove_processing_instructions.as_deref().is_some_and(has_duplicates) {
            return false;
        }
        if let Some(a) = &self.attributes {
            if has_duplicates(a) {
                return false;
            }
        } else if self.remove_attributes.as_deref().is_some_and(has_duplicates) {
            return false;
        }
        if let Some(r) = &self.replace_with_children {
            if r.iter().any(|n| non_replaceable().contains(n)) {
                return false;
            }
            match &self.elements {
                Some(e) => {
                    if r.iter().any(|n| elems_contain(e, n)) {
                        return false;
                    }
                }
                None => {
                    if intersects(self.remove_elements.as_deref().unwrap_or(&[]), r) {
                        return false;
                    }
                }
            }
        }
        if let Some(attrs) = &self.attributes {
            let data = self.data_attributes == Some(true);
            for e in self.elements.iter().flatten() {
                if e.attributes.as_deref().is_some_and(has_duplicates)
                    || e.remove_attributes.as_deref().is_some_and(has_duplicates)
                {
                    return false;
                }
                if intersects(attrs, e.attributes.as_deref().unwrap_or(&[])) {
                    return false;
                }
                if !e.remove_attributes.as_deref().unwrap_or(&[]).iter().all(|a| attrs.contains(a)) {
                    return false;
                }
                if data && e.attributes.as_deref().unwrap_or(&[]).iter().any(Name::is_custom_data) {
                    return false;
                }
            }
            if data && attrs.iter().any(Name::is_custom_data) {
                return false;
            }
        } else {
            let removed = self.remove_attributes.as_deref().unwrap_or(&[]);
            for e in self.elements.iter().flatten() {
                if e.attributes.is_some() && e.remove_attributes.is_some() {
                    return false;
                }
                if e.attributes.as_deref().is_some_and(has_duplicates)
                    || e.remove_attributes.as_deref().is_some_and(has_duplicates)
                {
                    return false;
                }
                if intersects(removed, e.attributes.as_deref().unwrap_or(&[]))
                    || intersects(removed, e.remove_attributes.as_deref().unwrap_or(&[]))
                {
                    return false;
                }
            }
            if self.data_attributes.is_some() {
                return false;
            }
        }
        true
    }

    /// §8.6.4 "remove an element" from the configuration.
    pub fn remove_element(&mut self, element: &Name) -> bool {
        let modified = remove_from(&mut self.replace_with_children, element);
        if let Some(e) = &mut self.elements {
            if elems_contain(e, element) {
                e.retain(|x| &x.name != element);
                return true;
            }
            return modified;
        }
        let list = self.remove_elements.get_or_insert_with(Vec::new);
        if list.contains(element) {
            return modified;
        }
        list.push(element.clone());
        true
    }

    /// §8.6.4 "remove an attribute" from the configuration.
    pub fn remove_attribute(&mut self, attribute: &Name) -> bool {
        if self.attributes.is_some() {
            let mut modified = remove_from(&mut self.attributes, attribute);
            for e in self.elements.iter_mut().flatten() {
                if remove_from(&mut e.attributes, attribute) {
                    modified = true;
                }
                if remove_from(&mut e.remove_attributes, attribute) {
                    modified = true;
                }
            }
            return modified;
        }
        if self.remove_attributes.as_ref().is_some_and(|r| r.contains(attribute)) {
            return false;
        }
        for e in self.elements.iter_mut().flatten() {
            remove_from(&mut e.attributes, attribute);
            remove_from(&mut e.remove_attributes, attribute);
        }
        self.remove_attributes.get_or_insert_with(Vec::new).push(attribute.clone());
        true
    }

    /// §8.6.4 "remove unsafe": the baseline's elements, event handler content attributes
    /// and javascript: URLs.
    pub fn remove_unsafe(&mut self) -> bool {
        let mut result = false;
        for e in baseline_remove_elements() {
            if self.remove_element(&e) {
                result = true;
            }
        }
        for name in event_handler_attributes() {
            if self.remove_attribute(&Name::attr(name)) {
                result = true;
            }
        }
        if self.javascript_urls == Some(true) {
            result = true;
            self.javascript_urls = Some(false);
        }
        result
    }

    /// The allowElement() method steps (§8.6.2), on a canonical `element`.
    pub fn allow_element(&mut self, mut element: Elem) -> bool {
        if self.elements.is_some() {
            let modified = remove_from(&mut self.replace_with_children, &element.name);
            if let Some(attrs) = &self.attributes {
                if let Some(a) = &mut element.attributes {
                    dedupe(a);
                    a.retain(|x| !attrs.contains(x));
                    if self.data_attributes == Some(true) {
                        a.retain(|x| !x.is_custom_data());
                    }
                }
                if let Some(r) = &mut element.remove_attributes {
                    dedupe(r);
                    r.retain(|x| attrs.contains(x));
                }
            } else {
                let removed = self.remove_attributes.clone().unwrap_or_default();
                if let Some(a) = &mut element.attributes {
                    dedupe(a);
                    let local_removed = element.remove_attributes.take().unwrap_or_default();
                    a.retain(|x| !local_removed.contains(x));
                    a.retain(|x| !removed.contains(x));
                }
                if let Some(r) = &mut element.remove_attributes {
                    dedupe(r);
                    r.retain(|x| !removed.contains(x));
                }
            }
            let elements = self.elements.get_or_insert_with(Vec::new);
            match elements.iter().position(|e| e.name == element.name) {
                None => {
                    elements.push(element);
                    true
                }
                Some(i) if elements[i] == element => modified,
                Some(i) => {
                    elements.remove(i);
                    elements.push(element);
                    true
                }
            }
        } else {
            if element.attributes.is_some()
                || element.remove_attributes.as_ref().is_some_and(|r| !r.is_empty())
            {
                return false;
            }
            let modified = remove_from(&mut self.replace_with_children, &element.name);
            if !self.remove_elements.as_ref().is_some_and(|r| r.contains(&element.name)) {
                return modified;
            }
            remove_from(&mut self.remove_elements, &element.name);
            true
        }
    }

    /// The replaceElementWithChildren() method steps.
    pub fn replace_element_with_children(&mut self, element: &Name) -> bool {
        if non_replaceable().contains(element) {
            return false;
        }
        let mut modified = false;
        if let Some(e) = &mut self.elements {
            let before = e.len();
            e.retain(|x| &x.name != element);
            modified = e.len() != before;
        }
        if remove_from(&mut self.remove_elements, element) {
            modified = true;
        }
        let list = self.replace_with_children.get_or_insert_with(Vec::new);
        if !list.contains(element) {
            list.push(element.clone());
            return true;
        }
        modified
    }

    /// The allowAttribute() method steps.
    pub fn allow_attribute(&mut self, attribute: &Name) -> bool {
        if let Some(attrs) = &self.attributes {
            if self.data_attributes == Some(true) && attribute.is_custom_data() {
                return false;
            }
            if attrs.contains(attribute) {
                return false;
            }
            for e in self.elements.iter_mut().flatten() {
                remove_from(&mut e.attributes, attribute);
            }
            self.attributes.get_or_insert_with(Vec::new).push(attribute.clone());
            return true;
        }
        remove_from(&mut self.remove_attributes, attribute)
    }

    /// The allowProcessingInstruction() method steps.
    pub fn allow_processing_instruction(&mut self, target: &str) -> bool {
        if let Some(p) = &mut self.processing_instructions {
            if p.iter().any(|x| x == target) {
                return false;
            }
            p.push(target.to_string());
            return true;
        }
        remove_from(&mut self.remove_processing_instructions, &target.to_string())
    }

    /// The removeProcessingInstruction() method steps.
    pub fn remove_processing_instruction(&mut self, target: &str) -> bool {
        if self.processing_instructions.is_some() {
            return remove_from(&mut self.processing_instructions, &target.to_string());
        }
        let list = self.remove_processing_instructions.get_or_insert_with(Vec::new);
        if list.iter().any(|x| x == target) {
            return false;
        }
        list.push(target.to_string());
        true
    }

    /// The setComments() method steps.
    pub fn set_comments(&mut self, allow: bool) -> bool {
        if self.comments == Some(allow) {
            return false;
        }
        self.comments = Some(allow);
        true
    }

    /// The setDataAttributes() method steps.
    pub fn set_data_attributes(&mut self, allow: bool) -> bool {
        if self.attributes.is_none() || self.data_attributes == Some(allow) {
            return false;
        }
        if allow {
            for e in self.elements.iter_mut().flatten() {
                if let Some(a) = &mut e.attributes {
                    a.retain(|x| !x.is_custom_data());
                }
            }
            if let Some(a) = &mut self.attributes {
                a.retain(|x| !x.is_custom_data());
            }
        }
        self.data_attributes = Some(allow);
        true
    }

    /// The setJavascriptURLs() method steps.
    pub fn set_javascript_urls(&mut self, allow: bool) -> bool {
        if self.javascript_urls == Some(allow) {
            return false;
        }
        self.javascript_urls = Some(allow);
        true
    }

    /// The get() method's sorting (§8.6.2): a copy with every list in a fixed order.
    pub fn sorted(&self) -> Config {
        let mut c = self.clone();
        let sort = |v: &mut Vec<Name>| v.sort_by(compare);
        if let Some(e) = &mut c.elements {
            for x in e.iter_mut() {
                if let Some(a) = &mut x.attributes {
                    sort(a);
                }
                if let Some(a) = &mut x.remove_attributes {
                    sort(a);
                }
            }
            e.sort_by(|a, b| compare(&a.name, &b.name));
        } else if let Some(r) = &mut c.remove_elements {
            sort(r);
        }
        if let Some(r) = &mut c.replace_with_children {
            sort(r);
        }
        if let Some(p) = &mut c.processing_instructions {
            p.sort_by(|a, b| utf16_cmp(a, b));
        } else if let Some(p) = &mut c.remove_processing_instructions {
            p.sort_by(|a, b| utf16_cmp(a, b));
        }
        if let Some(a) = &mut c.attributes {
            sort(a);
        } else if let Some(a) = &mut c.remove_attributes {
            sort(a);
        }
        c
    }

    /// §8.6.4 "get the sanitizer action for an element name".
    pub fn action(&self, local: &str, ns: Option<&str>) -> Action {
        let is = |n: &Name| n.name == local && n.ns.as_deref() == ns;
        if self.replace_with_children.as_ref().is_some_and(|r| r.iter().any(is)) {
            return Action::ReplaceWithChildren;
        }
        if let Some(e) = &self.elements {
            if !e.iter().any(|e| is(&e.name)) {
                return Action::Remove;
            }
        } else if self.remove_elements.as_ref().is_some_and(|r| r.iter().any(is)) {
            return Action::Remove;
        }
        Action::Keep
    }

    /// §8.6.4 "check if a sanitizer config allows an attribute".
    pub fn allows_attribute(
        &self,
        local: &str,
        ns: Option<&str>,
        value: &str,
        element_local: &str,
        element_ns: Option<&str>,
    ) -> bool {
        let attr = Name::new(local, ns);
        let local_entry = self.elements.as_ref().and_then(|e| {
            e.iter().find(|e| e.name.name == element_local && e.name.ns.as_deref() == element_ns)
        });
        if local_entry.and_then(|e| e.remove_attributes.as_ref()).is_some_and(|r| r.contains(&attr)) {
            return false;
        }
        if let Some(attrs) = &self.attributes {
            let local_allowed =
                local_entry.and_then(|e| e.attributes.as_ref()).is_some_and(|a| a.contains(&attr));
            let data = local.starts_with("data-") && ns.is_none() && self.data_attributes == Some(true);
            if !attrs.contains(&attr) && !local_allowed && !data {
                return false;
            }
        } else if local_entry.and_then(|e| e.attributes.as_ref()).is_some_and(|a| !a.contains(&attr))
            || self.remove_attributes.as_ref().is_some_and(|r| r.contains(&attr))
        {
            return false;
        }
        if self.javascript_urls == Some(true) {
            return true;
        }
        let element = (element_local, element_ns);
        if navigating_url_attribute(element, (local, ns)) && contains_javascript_url(value) {
            return false;
        }
        if element_ns == Some(MATHML)
            && local == "href"
            && (ns.is_none() || ns == Some(XLINK))
            && contains_javascript_url(value)
        {
            return false;
        }
        if ns.is_none()
            && local == "attributeName"
            && animating(element)
            && matches!(value, "href" | "xlink:href")
        {
            return false;
        }
        true
    }

    /// §8.6.4 "check if a sanitizer config allows processing instruction target".
    pub fn allows_processing_instruction(&self, target: &str) -> bool {
        if let Some(p) = &self.processing_instructions {
            return p.iter().any(|x| x == target);
        }
        !self.remove_processing_instructions.as_ref().is_some_and(|r| r.iter().any(|x| x == target))
    }
}

/// An ordered set from a list (duplicates after the first removed).
fn dedupe(v: &mut Vec<Name>) {
    let mut out: Vec<Name> = Vec::with_capacity(v.len());
    for x in v.drain(..) {
        if !out.contains(&x) {
            out.push(x);
        }
    }
    *v = out;
}

fn utf16_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// §8.6.4 "compare sanitizer items": null namespaces first, then namespaces, then names,
/// in code unit order.
fn compare(a: &Name, b: &Name) -> std::cmp::Ordering {
    match (&a.ns, &b.ns) {
        (None, Some(_)) => std::cmp::Ordering::Less,
        (Some(_), None) => std::cmp::Ordering::Greater,
        (x, y) => {
            let ns = utf16_cmp(x.as_deref().unwrap_or(""), y.as_deref().unwrap_or(""));
            ns.then_with(|| utf16_cmp(&a.name, &b.name))
        }
    }
}

/// §8.6.4 "determine whether a string value contains a javascript: URL".
fn contains_javascript_url(value: &str) -> bool {
    bb_url::Url::parse(value).is_ok_and(|u| u.scheme() == "javascript")
}

/// §8.6.5 the built-in navigating URL attributes list: the HTML elements' (a and area href,
/// form action, button and input formaction) and SVG a's href, plain or XLink.
fn navigating_url_attribute(
    (element, ns): (&str, Option<&str>),
    (attr, attr_ns): (&str, Option<&str>),
) -> bool {
    match ns {
        Some(HTML) => {
            attr_ns.is_none()
                && matches!(
                    (element, attr),
                    ("a", "href")
                        | ("area", "href")
                        | ("form", "action")
                        | ("button" | "input", "formaction")
                )
        }
        Some(SVG) => element == "a" && attr == "href" && (attr_ns.is_none() || attr_ns == Some(XLINK)),
        _ => false,
    }
}

/// §8.6.5 the built-in animating URL attributes list: SVG animate, animateTransform and
/// set's attributeName.
fn animating((element, ns): (&str, Option<&str>)) -> bool {
    ns == Some(SVG) && matches!(element, "animate" | "animateTransform" | "set")
}

/// §8.6.5 the built-in non-replaceable elements list.
fn non_replaceable() -> [Name; 3] {
    [Name::html("html"), Name::new("svg", Some(SVG)), Name::new("math", Some(MATHML))]
}

/// §8.6.5 the built-in safe baseline configuration's removeElements: the HTML elements
/// categorized Unsafe (base, iframe, embed, object, script), the obsolete frame, and SVG
/// script and use.
pub fn baseline_remove_elements() -> Vec<Name> {
    let mut v: Vec<Name> =
        ["base", "embed", "frame", "iframe", "object", "script"].iter().map(|n| Name::html(n)).collect();
    v.push(Name::new("script", Some(SVG)));
    v.push(Name::new("use", Some(SVG)));
    v
}

/// The event handler content attributes (HTML §8.1.8.2): those of HTML elements, Document
/// and Window objects, and the Fullscreen API's.
pub(crate) fn event_handler_attributes() -> impl Iterator<Item = &'static str> {
    crate::events::HANDLERS
        .iter()
        .chain(crate::events::WINDOW_HANDLERS)
        .chain(crate::events::BODY_TO_WINDOW)
        .chain(&["onfullscreenchange", "onfullscreenerror"])
        .copied()
}

/// §8.6.5 the built-in safe default configuration.
pub fn builtin_default() -> Config {
    const GLOBAL: &[&str] = &[
        "dir",
        "lang",
        "title",
        "alignment-baseline",
        "baseline-shift",
        "clip-path",
        "clip-rule",
        "color",
        "color-interpolation",
        "cursor",
        "direction",
        "display",
        "displaystyle",
        "dominant-baseline",
        "fill",
        "fill-opacity",
        "fill-rule",
        "font-family",
        "font-size",
        "font-size-adjust",
        "font-stretch",
        "font-style",
        "font-variant",
        "font-weight",
        "letter-spacing",
        "marker-end",
        "marker-mid",
        "marker-start",
        "mathbackground",
        "mathcolor",
        "mathsize",
        "opacity",
        "paint-order",
        "pointer-events",
        "scriptlevel",
        "shape-rendering",
        "stop-color",
        "stop-opacity",
        "stroke",
        "stroke-dasharray",
        "stroke-dashoffset",
        "stroke-linecap",
        "stroke-linejoin",
        "stroke-miterlimit",
        "stroke-opacity",
        "stroke-width",
        "text-anchor",
        "text-decoration",
        "text-overflow",
        "text-rendering",
        "transform",
        "transform-origin",
        "unicode-bidi",
        "vector-effect",
        "visibility",
        "white-space",
        "word-spacing",
        "writing-mode",
    ];
    // The HTML elements categorized Default, with the attributes their definitions list.
    const HTML_DEFAULT: &[(&str, &[&str])] = &[
        ("html", &[]),
        ("head", &[]),
        ("title", &[]),
        ("body", &[]),
        ("article", &[]),
        ("section", &[]),
        ("nav", &[]),
        ("aside", &[]),
        ("h1", &[]),
        ("h2", &[]),
        ("h3", &[]),
        ("h4", &[]),
        ("h5", &[]),
        ("h6", &[]),
        ("hgroup", &[]),
        ("header", &[]),
        ("footer", &[]),
        ("address", &[]),
        ("p", &[]),
        ("hr", &[]),
        ("pre", &[]),
        ("blockquote", &["cite"]),
        ("ol", &["reversed", "start", "type"]),
        ("ul", &[]),
        ("menu", &[]),
        ("li", &["value"]),
        ("dl", &[]),
        ("dt", &[]),
        ("dd", &[]),
        ("figure", &[]),
        ("figcaption", &[]),
        ("main", &[]),
        ("search", &[]),
        ("div", &[]),
        ("a", &["href", "hreflang", "type"]),
        ("em", &[]),
        ("strong", &[]),
        ("small", &[]),
        ("s", &[]),
        ("cite", &[]),
        ("q", &[]),
        ("dfn", &[]),
        ("abbr", &[]),
        ("ruby", &[]),
        ("rt", &[]),
        ("rp", &[]),
        ("data", &["value"]),
        ("time", &["datetime"]),
        ("code", &[]),
        ("var", &[]),
        ("samp", &[]),
        ("kbd", &[]),
        ("sub", &[]),
        ("sup", &[]),
        ("i", &[]),
        ("b", &[]),
        ("u", &[]),
        ("mark", &[]),
        ("bdi", &[]),
        ("bdo", &[]),
        ("span", &[]),
        ("br", &[]),
        ("wbr", &[]),
        ("ins", &["cite", "datetime"]),
        ("del", &["cite", "datetime"]),
        ("table", &[]),
        ("caption", &[]),
        ("colgroup", &["span"]),
        ("col", &["span"]),
        ("tbody", &[]),
        ("thead", &[]),
        ("tfoot", &[]),
        ("tr", &[]),
        ("td", &["colspan", "headers", "rowspan"]),
        ("th", &["abbr", "colspan", "headers", "rowspan", "scope"]),
    ];
    // The MathML and SVG elements of §8.6.5's table.
    const FOREIGN: &[(&str, &str, &[&str])] = &[
        ("a", MATHML, &["href", "hreflang", "type"]),
        ("math", MATHML, &[]),
        ("merror", MATHML, &[]),
        ("mfrac", MATHML, &[]),
        ("mi", MATHML, &[]),
        ("mmultiscripts", MATHML, &[]),
        ("mn", MATHML, &[]),
        (
            "mo",
            MATHML,
            &[
                "fence",
                "form",
                "largeop",
                "lspace",
                "maxsize",
                "minsize",
                "movablelimits",
                "rspace",
                "separator",
                "stretchy",
                "symmetric",
            ],
        ),
        ("mover", MATHML, &["accent"]),
        ("mpadded", MATHML, &["depth", "height", "lspace", "voffset", "width"]),
        ("mphantom", MATHML, &[]),
        ("mprescripts", MATHML, &[]),
        ("mroot", MATHML, &[]),
        ("mrow", MATHML, &[]),
        ("ms", MATHML, &[]),
        ("mspace", MATHML, &["depth", "height", "width"]),
        ("msqrt", MATHML, &[]),
        ("mstyle", MATHML, &[]),
        ("msub", MATHML, &[]),
        ("msubsup", MATHML, &[]),
        ("msup", MATHML, &[]),
        ("mtable", MATHML, &[]),
        ("mtd", MATHML, &["columnspan", "rowspan"]),
        ("mtext", MATHML, &[]),
        ("mtr", MATHML, &[]),
        ("munder", MATHML, &["accentunder"]),
        ("munderover", MATHML, &["accent", "accentunder"]),
        ("semantics", MATHML, &[]),
        ("a", SVG, &["href", "hreflang", "type"]),
        ("circle", SVG, &["cx", "cy", "pathLength", "r"]),
        ("defs", SVG, &[]),
        ("desc", SVG, &[]),
        ("ellipse", SVG, &["cx", "cy", "pathLength", "rx", "ry"]),
        ("foreignObject", SVG, &["height", "width", "x", "y"]),
        ("g", SVG, &[]),
        ("line", SVG, &["pathLength", "x1", "x2", "y1", "y2"]),
        (
            "marker",
            SVG,
            &[
                "markerHeight",
                "markerUnits",
                "markerWidth",
                "orient",
                "preserveAspectRatio",
                "refX",
                "refY",
                "viewBox",
            ],
        ),
        ("metadata", SVG, &[]),
        ("path", SVG, &["d", "pathLength"]),
        ("polygon", SVG, &["pathLength", "points"]),
        ("polyline", SVG, &["pathLength", "points"]),
        ("rect", SVG, &["height", "pathLength", "rx", "ry", "width", "x", "y"]),
        ("svg", SVG, &["height", "preserveAspectRatio", "viewBox", "width", "x", "y"]),
        ("text", SVG, &["dx", "dy", "lengthAdjust", "rotate", "textLength", "x", "y"]),
        (
            "textPath",
            SVG,
            &["lengthAdjust", "method", "path", "side", "spacing", "startOffset", "textLength"],
        ),
        ("title", SVG, &[]),
        ("tspan", SVG, &["dx", "dy", "lengthAdjust", "rotate", "textLength", "x", "y"]),
    ];
    let elem = |name: &str, ns: &str, attrs: &[&str]| Elem {
        name: Name::new(name, Some(ns)),
        attributes: Some(attrs.iter().map(|a| Name::attr(a)).collect()),
        remove_attributes: None,
    };
    let mut elements: Vec<Elem> = HTML_DEFAULT.iter().map(|(n, a)| elem(n, HTML, a)).collect();
    elements.extend(FOREIGN.iter().map(|(n, ns, a)| elem(n, ns, a)));
    Config {
        elements: Some(elements),
        processing_instructions: Some(Vec::new()),
        attributes: Some(GLOBAL.iter().map(|a| Name::attr(a)).collect()),
        comments: Some(false),
        data_attributes: Some(false),
        javascript_urls: Some(false),
        ..Config::default()
    }
}

/// The namespace URL of a bb-dom namespace (None for no namespace).
fn ns_url(ns: Namespace) -> Option<&'static str> {
    match ns {
        Namespace::None => None,
        n => Some(n.url()),
    }
}

/// Sanitize the children of `root` in `doc` (a parsed fragment or document) with `config`,
/// including template contents and declarative shadow roots, as the parser would have
/// (see the module comment).
pub fn sanitize(doc: &mut Document, root: NodeId, config: &Config) {
    sanitize_children(doc, root, config);
}

fn sanitize_children(doc: &mut Document, parent: NodeId, config: &Config) {
    let kids: Vec<NodeId> = doc.children(parent).collect();
    for k in kids {
        let action = match &doc.node(k).data {
            NodeData::Comment(_) => {
                if config.comments == Some(true) {
                    Action::Keep
                } else {
                    Action::Remove
                }
            }
            NodeData::ProcessingInstruction { target, .. } => {
                if config.allows_processing_instruction(target) {
                    Action::Keep
                } else {
                    Action::Remove
                }
            }
            NodeData::Element(e) => config.action(&e.name, ns_url(e.ns)),
            _ => continue,
        };
        match action {
            Action::Remove => remove_merging(doc, parent, k),
            Action::Keep => {
                if doc.element(k).is_some() {
                    sanitize_element(doc, k, config);
                }
            }
            Action::ReplaceWithChildren => {
                // HTML §13.2.6.4.4: a template's parsed children are in its contents, so
                // replacing it with its children removes it.
                if doc.template_of(k).is_none() {
                    sanitize_children(doc, k, config);
                    while let Some(c) = doc.first_child(k) {
                        doc.insert_before(parent, c, Some(k));
                    }
                }
                remove_merging(doc, parent, k);
            }
        }
    }
}

/// Keep element `k`: drop its disallowed attributes, then sanitize what it holds.
fn sanitize_element(doc: &mut Document, k: NodeId, config: &Config) {
    drop_attributes(doc, k, config);
    if let Some(t) = doc.template_of(k) {
        sanitize_children(doc, t, config);
    }
    if let Some(root) = doc.shadow_root(k) {
        sanitize_children(doc, root, config);
    }
    sanitize_children(doc, k, config);
}

/// Drop the attributes of element `k` that `config` doesn't allow.
fn drop_attributes(doc: &mut Document, k: NodeId, config: &Config) {
    let Some(e) = doc.element(k) else { return };
    let (local, ns) = (e.name.clone(), ns_url(e.ns));
    let dropped: Vec<(Namespace, String)> = e
        .attrs
        .iter()
        .filter(|a| !config.allows_attribute(&a.name, ns_url(a.ns), &a.value, &local, ns))
        .map(|a| (a.ns, a.name.clone()))
        .collect();
    if !dropped.is_empty() {
        if let Some(e) = doc.element_mut(k) {
            e.attrs.retain(|a| !dropped.iter().any(|(n, l)| *n == a.ns && *l == a.name));
        }
        // An `is` attribute the sanitizer removes makes no customized built-in element.
        if dropped.iter().any(|(n, l)| *n == Namespace::None && l == "is") {
            doc.clear_is_value(k);
        }
    }
}

/// A parser sanitizer configuration (HTML §13.2.4.5) for a parser that sanitizes as it
/// inserts (the streaming methods): elements' attributes are sanitized when they are
/// created, and each element, comment and processing instruction is kept, removed or
/// replaced with its children as it would be inserted.
pub struct ParserFilter(pub Config);

impl bb_html::tree_builder::InsertFilter for ParserFilter {
    fn element(&self, doc: &mut Document, el: NodeId) -> bb_html::tree_builder::FilterAction {
        use bb_html::tree_builder::FilterAction as F;
        drop_attributes(doc, el, &self.0);
        let Some(e) = doc.element(el) else { return F::Keep };
        match self.0.action(&e.name, ns_url(e.ns)) {
            Action::Keep => F::Keep,
            Action::Remove => F::Remove,
            Action::ReplaceWithChildren => F::ReplaceWithChildren,
        }
    }

    fn keep(&self, doc: &Document, node: NodeId) -> bool {
        match &doc.node(node).data {
            NodeData::Comment(_) => self.0.comments == Some(true),
            NodeData::ProcessingInstruction { target, .. } => self.0.allows_processing_instruction(target),
            _ => true,
        }
    }

    fn keep_attribute(&self, element: &str, name: &str, value: &str) -> bool {
        self.0.allows_attribute(name, None, value, element, Some(Namespace::Html.url()))
    }
}

/// Remove `node` from `parent`; text on its two sides becomes one Text node, as the parser
/// inserts text into the Text node before it (HTML §13.2.6.1 "insert a character").
fn remove_merging(doc: &mut Document, parent: NodeId, node: NodeId) {
    let prev = doc.prev_sibling(node);
    let next = doc.next_sibling(node);
    doc.detach(node);
    if let (Some(p), Some(n)) = (prev, next) {
        let texts = match (&doc.node(p).data, &doc.node(n).data) {
            (NodeData::Text(a), NodeData::Text(b)) => Some(format!("{a}{b}")),
            _ => None,
        };
        if let Some(t) = texts {
            doc.set_text(p, &t);
            doc.detach(n);
        }
    }
    let _ = parent;
}

// ---- the Sanitizer interface and its WebIDL conversions (§8.6.2, §8.6.3) ----

use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::host::{dict_get, host, js, rstr};
use crate::idl::op;

type R = JsResult<Value>;

/// A SanitizerElement, SanitizerElementWithAttributes or SanitizerAttribute: a string, or
/// a dictionary whose `name` is required and whose `namespace` defaults to `default_ns`
/// (WebIDL union conversion: null and undefined convert to the dictionary).
fn convert_name(vm: &mut Vm, v: &Value, default_ns: Option<&str>) -> JsResult<Name> {
    if !matches!(v, Value::Object(_) | Value::Null | Value::Undefined) {
        return Ok(Name::new(&rstr(vm, v)?, default_ns));
    }
    let name = dict_get(vm, v, "name")?;
    if name.is_undefined() {
        return vm.type_error("a sanitizer name needs a 'name'");
    }
    let name = rstr(vm, &name)?;
    let ns = match dict_get(vm, v, "namespace")? {
        Value::Undefined => default_ns.map(str::to_string),
        Value::Null => None,
        x => Some(rstr(vm, &x)?).filter(|s| !s.is_empty()),
    };
    Ok(Name { name, ns })
}

/// A sequence of names (WebIDL sequence conversion: an iterable object).
fn convert_names(vm: &mut Vm, v: &Value, default_ns: Option<&str>) -> JsResult<Vec<Name>> {
    if !matches!(v, Value::Object(_)) {
        return vm.type_error("expected a sequence");
    }
    let items = vm.iterate_to_vec(v)?;
    let mut out = Vec::with_capacity(items.len());
    for x in items {
        out.push(convert_name(vm, &x, default_ns)?);
    }
    Ok(out)
}

/// A SanitizerElementWithAttributes, canonicalized (§8.6.4 "canonicalize a
/// SanitizerElementWithAttributes").
fn convert_element_with_attributes(vm: &mut Vm, v: &Value) -> JsResult<Elem> {
    let name = convert_name(vm, v, Some(HTML))?;
    let mut e = Elem { name, attributes: None, remove_attributes: None };
    if matches!(v, Value::Object(_) | Value::Null | Value::Undefined) {
        let a = dict_get(vm, v, "attributes")?;
        if !a.is_undefined() {
            e.attributes = Some(convert_names(vm, &a, None)?);
        }
        let r = dict_get(vm, v, "removeAttributes")?;
        if !r.is_undefined() {
            e.remove_attributes = Some(convert_names(vm, &r, None)?);
        }
    }
    if e.attributes.is_none() && e.remove_attributes.is_none() {
        e.remove_attributes = Some(Vec::new());
    }
    Ok(e)
}

/// A SanitizerPI: a string or a dictionary with a required `target`.
fn convert_pi(vm: &mut Vm, v: &Value) -> JsResult<String> {
    if !matches!(v, Value::Object(_) | Value::Null | Value::Undefined) {
        return rstr(vm, v);
    }
    let t = dict_get(vm, v, "target")?;
    if t.is_undefined() {
        return vm.type_error("a processing instruction needs a 'target'");
    }
    rstr(vm, &t)
}

fn convert_pis(vm: &mut Vm, v: &Value) -> JsResult<Vec<String>> {
    if !matches!(v, Value::Object(_)) {
        return vm.type_error("expected a sequence");
    }
    let items = vm.iterate_to_vec(v)?;
    let mut out = Vec::with_capacity(items.len());
    for x in items {
        out.push(convert_pi(vm, &x)?);
    }
    Ok(out)
}

/// A SanitizerConfig dictionary (members in WebIDL order), its names canonical.
pub fn convert_config(vm: &mut Vm, v: &Value) -> JsResult<Config> {
    if !matches!(v, Value::Object(_) | Value::Null | Value::Undefined) {
        return vm.type_error("a sanitizer configuration must be a dictionary");
    }
    let mut c = Config::default();
    let present = |x: &Value| !x.is_undefined();
    let x = dict_get(vm, v, "attributes")?;
    if present(&x) {
        c.attributes = Some(convert_names(vm, &x, None)?);
    }
    let x = dict_get(vm, v, "comments")?;
    if present(&x) {
        c.comments = Some(vm.to_boolean(&x));
    }
    let x = dict_get(vm, v, "dataAttributes")?;
    if present(&x) {
        c.data_attributes = Some(vm.to_boolean(&x));
    }
    let x = dict_get(vm, v, "elements")?;
    if present(&x) {
        if !matches!(x, Value::Object(_)) {
            return vm.type_error("elements must be a sequence");
        }
        let items = vm.iterate_to_vec(&x)?;
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            out.push(convert_element_with_attributes(vm, &item)?);
        }
        c.elements = Some(out);
    }
    let x = dict_get(vm, v, "javascriptURLs")?;
    if present(&x) {
        c.javascript_urls = Some(vm.to_boolean(&x));
    }
    let x = dict_get(vm, v, "processingInstructions")?;
    if present(&x) {
        c.processing_instructions = Some(convert_pis(vm, &x)?);
    }
    let x = dict_get(vm, v, "removeAttributes")?;
    if present(&x) {
        c.remove_attributes = Some(convert_names(vm, &x, None)?);
    }
    let x = dict_get(vm, v, "removeElements")?;
    if present(&x) {
        c.remove_elements = Some(convert_names(vm, &x, Some(HTML))?);
    }
    let x = dict_get(vm, v, "removeProcessingInstructions")?;
    if present(&x) {
        c.remove_processing_instructions = Some(convert_pis(vm, &x)?);
    }
    let x = dict_get(vm, v, "replaceWithChildrenElements")?;
    if present(&x) {
        c.replace_with_children = Some(convert_names(vm, &x, Some(HTML))?);
    }
    Ok(c)
}

fn put(vm: &mut Vm, o: ObjRef, k: &str, v: Value) -> JsResult<()> {
    crate::idl::json_field(vm, o, k, v)
}

fn name_to_js(vm: &mut Vm, n: &Name) -> R {
    let o = vm.new_object();
    put(vm, o, "name", js(&n.name))?;
    put(vm, o, "namespace", n.ns.as_deref().map_or(Value::Null, js))?;
    Ok(Value::Object(o))
}

fn names_to_js(vm: &mut Vm, v: &[Name]) -> R {
    let mut items = Vec::with_capacity(v.len());
    for n in v {
        items.push(name_to_js(vm, n)?);
    }
    Ok(Value::Object(vm.new_array(items)))
}

fn pis_to_js(vm: &mut Vm, v: &[String]) -> R {
    let mut items = Vec::with_capacity(v.len());
    for t in v {
        let o = vm.new_object();
        put(vm, o, "target", js(t))?;
        items.push(Value::Object(o));
    }
    Ok(Value::Object(vm.new_array(items)))
}

/// A SanitizerConfig as a JavaScript dictionary (members in WebIDL order).
fn config_to_js(vm: &mut Vm, c: &Config) -> R {
    let o = vm.new_object();
    if let Some(a) = &c.attributes {
        let v = names_to_js(vm, a)?;
        put(vm, o, "attributes", v)?;
    }
    if let Some(b) = c.comments {
        put(vm, o, "comments", Value::Bool(b))?;
    }
    if let Some(b) = c.data_attributes {
        put(vm, o, "dataAttributes", Value::Bool(b))?;
    }
    if let Some(e) = &c.elements {
        let mut items = Vec::with_capacity(e.len());
        for x in e {
            let item = name_to_js(vm, &x.name)?;
            let Value::Object(io) = item else { continue };
            if let Some(a) = &x.attributes {
                let v = names_to_js(vm, a)?;
                put(vm, io, "attributes", v)?;
            }
            if let Some(r) = &x.remove_attributes {
                let v = names_to_js(vm, r)?;
                put(vm, io, "removeAttributes", v)?;
            }
            items.push(item);
        }
        let arr = vm.new_array(items);
        put(vm, o, "elements", Value::Object(arr))?;
    }
    if let Some(b) = c.javascript_urls {
        put(vm, o, "javascriptURLs", Value::Bool(b))?;
    }
    if let Some(p) = &c.processing_instructions {
        let v = pis_to_js(vm, p)?;
        put(vm, o, "processingInstructions", v)?;
    }
    if let Some(a) = &c.remove_attributes {
        let v = names_to_js(vm, a)?;
        put(vm, o, "removeAttributes", v)?;
    }
    if let Some(a) = &c.remove_elements {
        let v = names_to_js(vm, a)?;
        put(vm, o, "removeElements", v)?;
    }
    if let Some(p) = &c.remove_processing_instructions {
        let v = pis_to_js(vm, p)?;
        put(vm, o, "removeProcessingInstructions", v)?;
    }
    if let Some(a) = &c.replace_with_children {
        let v = names_to_js(vm, a)?;
        put(vm, o, "replaceWithChildrenElements", v)?;
    }
    Ok(Value::Object(o))
}

/// What a `sanitizer` member or a Sanitizer constructor argument converted to.
#[derive(Clone, Debug)]
pub enum SanitizerInput {
    /// The "default" preset.
    Default,
    /// A Sanitizer object's configuration.
    Sanitizer(Config),
    /// A SanitizerConfig dictionary.
    Dict(Config),
}

/// A Sanitizer platform object's configuration.
fn sanitizer_config(vm: &Vm, v: &Value) -> Option<Config> {
    let Value::Object(o) = v else { return None };
    let (class, _) = vm.host_data(v)?;
    if class != C::Sanitizer as u32 {
        return None;
    }
    vm.host_obj(*o)?.native.as_ref()?.downcast_ref::<Config>().cloned()
}

/// WebIDL conversion of (Sanitizer or SanitizerConfig or SanitizerPresets), or with
/// `allow_object` false of (SanitizerConfig or SanitizerPresets).
pub fn convert_input(vm: &mut Vm, v: &Value, allow_object: bool) -> JsResult<SanitizerInput> {
    if allow_object {
        if let Some(c) = sanitizer_config(vm, v) {
            return Ok(SanitizerInput::Sanitizer(c));
        }
    }
    if matches!(v, Value::Object(_) | Value::Null | Value::Undefined) {
        return Ok(SanitizerInput::Dict(convert_config(vm, v)?));
    }
    let s = rstr(vm, v)?;
    if s != "default" {
        return vm.type_error(&format!("'{s}' is not a SanitizerPresets value"));
    }
    Ok(SanitizerInput::Default)
}

/// §8.6.2 "configure a Sanitizer": the configuration canonicalized, or a TypeError if it
/// isn't valid.
fn configure(vm: &mut Vm, mut c: Config, permissive: bool) -> JsResult<Config> {
    c.canonicalize(permissive);
    if !c.is_valid() {
        return vm.type_error("the sanitizer configuration is not valid");
    }
    Ok(c)
}

/// The canonical configuration of a sanitizer that was given to an Unsafe method (Trusted Types
/// §3.5 "get a sanitizer from dictionary").
pub(crate) fn resolve(vm: &mut Vm, input: &SanitizerInput) -> JsResult<Config> {
    let config = match input {
        SanitizerInput::Default => builtin_default(),
        SanitizerInput::Sanitizer(c) | SanitizerInput::Dict(c) => c.clone(),
    };
    configure(vm, config, true)
}

/// A Sanitizer object with this configuration.
pub(crate) fn new_object(vm: &mut Vm, proto: ObjRef, config: Config) -> Value {
    let o = vm.new_host_object(Some(proto), C::Sanitizer as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.native = Some(Box::new(config));
    }
    Value::Object(o)
}

/// §8.6.4 "get a sanitizer config from options", given the converted `sanitizer` member
/// (None when absent): None for no sanitizing.
pub fn config_from_options(
    vm: &mut Vm,
    input: Option<&SanitizerInput>,
    safe: bool,
) -> JsResult<Option<Config>> {
    let input = match input {
        Some(i) => i.clone(),
        None if !safe => return Ok(None),
        None => SanitizerInput::Default,
    };
    let dict = match input {
        SanitizerInput::Default => builtin_default(),
        SanitizerInput::Sanitizer(c) | SanitizerInput::Dict(c) => c,
    };
    let mut c = configure(vm, dict, !safe)?;
    if safe {
        c.remove_unsafe();
    }
    Ok(Some(c))
}

/// `new Sanitizer(configuration = "default")`.
pub fn sanitizer_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("Sanitizer requires 'new'") };
    let input =
        if c.args.is_empty() { SanitizerInput::Default } else { convert_input(vm, &c.arg(0), false)? };
    let config = resolve(vm, &input)?;
    let h = host(vm)?;
    let proto = match vm.get(nt, &PropKey::lit("prototype"))? {
        Value::Object(p) => p,
        _ => h.proto(C::Sanitizer),
    };
    Ok(new_object(vm, proto, config))
}

/// Run `f` on `this` Sanitizer's configuration.
fn with_this<T>(vm: &mut Vm, this: &Value, f: impl FnOnce(&mut Config) -> T) -> JsResult<T> {
    crate::host::this_of(vm, this, C::Sanitizer)?;
    let Value::Object(o) = this else { return vm.type_error("Illegal invocation") };
    match vm.host_obj_mut(*o).and_then(|h| h.native.as_mut()).and_then(|n| n.downcast_mut::<Config>()) {
        Some(c) => Ok(f(c)),
        None => vm.type_error("Illegal invocation: not a Sanitizer"),
    }
}

pub fn setup_sanitizer(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "get", 0, |vm, c| {
        let config = with_this(vm, &c.this, |c| c.sorted())?;
        config_to_js(vm, &config)
    });
    op(vm, proto, "allowElement", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let e = convert_element_with_attributes(vm, &c.arg(0))?;
        Ok(Value::Bool(with_this(vm, &c.this, |c| c.allow_element(e))?))
    });
    op(vm, proto, "removeElement", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let e = convert_name(vm, &c.arg(0), Some(HTML))?;
        Ok(Value::Bool(with_this(vm, &c.this, |c| c.remove_element(&e))?))
    });
    op(vm, proto, "replaceElementWithChildren", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let e = convert_name(vm, &c.arg(0), Some(HTML))?;
        Ok(Value::Bool(with_this(vm, &c.this, |c| c.replace_element_with_children(&e))?))
    });
    op(vm, proto, "allowProcessingInstruction", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let t = convert_pi(vm, &c.arg(0))?;
        Ok(Value::Bool(with_this(vm, &c.this, |c| c.allow_processing_instruction(&t))?))
    });
    op(vm, proto, "removeProcessingInstruction", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let t = convert_pi(vm, &c.arg(0))?;
        Ok(Value::Bool(with_this(vm, &c.this, |c| c.remove_processing_instruction(&t))?))
    });
    op(vm, proto, "allowAttribute", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let a = convert_name(vm, &c.arg(0), None)?;
        Ok(Value::Bool(with_this(vm, &c.this, |c| c.allow_attribute(&a))?))
    });
    op(vm, proto, "removeAttribute", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let a = convert_name(vm, &c.arg(0), None)?;
        Ok(Value::Bool(with_this(vm, &c.this, |c| c.remove_attribute(&a))?))
    });
    op(vm, proto, "setComments", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let b = vm.to_boolean(&c.arg(0));
        Ok(Value::Bool(with_this(vm, &c.this, |c| c.set_comments(b))?))
    });
    op(vm, proto, "setDataAttributes", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let b = vm.to_boolean(&c.arg(0));
        Ok(Value::Bool(with_this(vm, &c.this, |c| c.set_data_attributes(b))?))
    });
    op(vm, proto, "setJavascriptURLs", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let b = vm.to_boolean(&c.arg(0));
        Ok(Value::Bool(with_this(vm, &c.this, |c| c.set_javascript_urls(b))?))
    });
    op(vm, proto, "removeUnsafe", 0, |vm, c| Ok(Value::Bool(with_this(vm, &c.this, |c| c.remove_unsafe())?)));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sanitized(html: &str, config: &Config) -> String {
        let (mut doc, root) =
            bb_html::tree_builder::TreeBuilder::parse_fragment_with(html, Namespace::Html, "body", true);
        sanitize(&mut doc, root, config);
        bb_dom::serialize_children_html(&doc, root, &bb_dom::Shadows::NONE)
    }

    fn safe_default() -> Config {
        let mut c = builtin_default();
        c.canonicalize(false);
        c.remove_unsafe();
        c
    }

    #[test]
    fn the_default_keeps_safe_markup_and_drops_the_rest() {
        let c = safe_default();
        assert!(c.is_valid());
        assert_eq!(
            sanitized("<p title=t onclick=x class=c>a<script>s</script>b<!--c--></p><img src=x>", &c),
            "<p title=\"t\">ab</p>"
        );
        assert_eq!(sanitized("<a href='javascript:x' hreflang=en>l</a>", &c), "<a hreflang=\"en\">l</a>");
    }

    #[test]
    fn replace_with_children_moves_children_up_and_merges_text() {
        let mut c = Config { replace_with_children: Some(vec![Name::html("b")]), ..Config::default() };
        c.canonicalize(true);
        assert!(c.is_valid());
        assert_eq!(sanitized("x<b>y<i>z</i></b>w", &c), "xy<i>z</i>w");
        assert_eq!(sanitized("a<b>b</b>c", &c), "abc");
    }

    #[test]
    fn validity_and_the_modifying_methods() {
        let mut c = Config {
            elements: Some(vec![Elem::plain(Name::html("div"))]),
            remove_elements: Some(vec![Name::html("p")]),
            ..Config::default()
        };
        c.canonicalize(true);
        assert!(!c.is_valid());
        let mut c = Config::default();
        c.canonicalize(true);
        assert!(c.remove_element(&Name::html("p")));
        assert!(!c.remove_element(&Name::html("p")));
        assert!(c.allow_element(Elem::plain(Name::html("p"))));
        assert!(c.replace_element_with_children(&Name::html("b")));
        assert!(!c.replace_element_with_children(&Name::html("html")));
        assert!(c.remove_unsafe());
        assert_eq!(c.action("script", Some(HTML)), Action::Remove);
        assert_eq!(c.action("b", Some(HTML)), Action::ReplaceWithChildren);
    }
}
