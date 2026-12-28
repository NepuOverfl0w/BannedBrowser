//! Enforcing Content Security Policies (CSP3 §4) in a window or worker, and what they have to say
//! about it (§5): `securitypolicyviolation` events, `csp-violation` reports, and posts to
//! `report-uri` addresses.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use bb_dom::{Document, NodeId};
use bb_js::vm::heap::NativeCall;
use bb_js::{JsResult, Value, Vm};
use bb_url::Url;

use crate::class::C;
use crate::csp::{Inline, List, Policy, Request};
use crate::host::{host, js, with_doc, with_doc_mut, wrap, Host, NodeRef, Task};
use crate::idl::callee_slots;
use crate::loader::Options;
use crate::reporting::{strip, Field};

/// The network error of a request a policy blocks.
pub const BLOCKED: &str = "blocked by Content Security Policy";

/// How much code a sample shows (§5.3), in characters.
const SAMPLE: usize = 40;

/// §2.4 a violation: what broke directive `directive` of `policy`.
struct Violation {
    policy: Arc<Policy>,
    directive: String,
    /// The code, if it is about some.
    code: u64,
    /// "inline", "eval", or a request's URL as reports show it.
    blocked: String,
    sample: String,
    /// The element whose code it is.
    element: Option<NodeRef>,
}

/// The policies of `h`'s window or worker.
pub fn policies(h: &Host) -> List {
    h.integrity_policies.borrow().csp.clone()
}

/// The policies about what is in document `doc`: a document without a window has none.
fn policies_of(h: &Host, doc: u32) -> List {
    if doc == h.main() {
        policies(h)
    } else {
        List::default()
    }
}

/// §4.1.2 and §4.1.3: report that a request violates `h`'s policies, and say whether one of them
/// blocks it. `first`: the request's URL before any redirect, which reports name.
pub fn blocks_request(vm: &mut Vm, h: &Host, first: &Url, r: &Request) -> bool {
    // A request for a frame names the origin it is to, if that is another one: the page may not
    // know where in it its frames are.
    let mut blocked_url = strip(first);
    if matches!(r.destination, "frame" | "iframe") {
        blocked_url = strip(r.url);
        let origin = crate::frames::FrameOrigin::of_url(r.url);
        if matches!(r.url.scheme(), "http" | "https") && !origin.same(&crate::frames::origin(h)) {
            blocked_url = origin.serialize();
        }
    }
    let list = policies(h);
    let mut blocked = false;
    for (policy, directive) in list.violated_by(r) {
        blocked |= !policy.report_only;
        report(vm, h, policy, directive, blocked_url.clone(), Code::default(), None);
    }
    blocked
}

/// A violation of a policy by a request.
pub struct Refusal {
    policy: Arc<Policy>,
    pub directive: &'static str,
    /// The request's URL, for reports.
    pub url: String,
}

/// The same, on another thread than the window or worker that has the policies `list`, which gets
/// the violations through `tell`, for `refused`.
pub fn refuses(list: &List, first: &Url, r: &Request, tell: &dyn Fn(Refusal)) -> bool {
    let mut blocked = false;
    for (policy, directive) in list.violated_by(r) {
        blocked |= !policy.report_only;
        tell(Refusal { policy, directive, url: strip(first) });
    }
    blocked
}

/// Whether the policies of `source` refuse to have a form of its submitted to `url` (CSP3 §6.4.1.1
/// form-action's pre-navigation check).
pub fn blocks_form(vm: &mut Vm, source: &Host, url: &Url) -> bool {
    blocks_url(vm, source, &policies(source), "form-action", url, url, false)
}

/// Report what `refuses` told an embedder about window `h`'s policies.
pub fn queue(h: &Host, r: Refusal) {
    h.tasks.borrow_mut().push_back(Task::Refused(Box::new(r)));
}

/// Report what `refuses` told, in a task of its own.
pub fn refused(vm: &mut Vm, h: &Host, r: Refusal) {
    let event = violated(vm, h, r.policy, r.directive, r.url, Code::default(), None);
    if let Err(e) = vm.call(&event, Value::Undefined, Vec::new()) {
        crate::events::report_exception(vm, e);
    }
}

/// Whether `n` is in a `<template>`'s contents: their document has no window, and so no policies
/// to violate. (What the page's refuse stays refused if it gets out.)
fn in_template(vm: &mut Vm, h: &Host, n: NodeRef) -> bool {
    with_doc(vm, h, n.doc, |d| {
        let root = d.tree_root(n.id);
        root != Document::ROOT && (0..d.len()).any(|i| d.template_of(NodeId(i as u32)) == Some(root))
    })
    .unwrap_or(false)
}

/// §4.2.3 "should element's inline behavior be blocked by CSP": code `source` in `element`, or
/// that navigates its frame. A violation is reported.
pub fn blocks_inline(vm: &mut Vm, h: &Host, element: NodeRef, kind: Inline, source: &str) -> bool {
    let list = policies_of(h, element.doc);
    if list.is_empty() {
        return false;
    }
    let nonce = nonce(vm, h, element);
    inline(vm, h, &list, Some(element), kind, source, (nonce.as_deref(), true))
}

/// The same for the text `source` of script `element`, which the parser may have made.
pub fn blocks_script(vm: &mut Vm, h: &Host, element: NodeRef, source: &str, parser_inserted: bool) -> bool {
    let list = policies_of(h, element.doc);
    if list.is_empty() {
        return false;
    }
    let nonce = nonce(vm, h, element);
    inline(vm, h, &list, Some(element), Inline::Script, source, (nonce.as_deref(), parser_inserted))
}

/// §4.2.4 the pre-navigation check of `javascript:` URL `url` in the window that navigates.
pub fn blocks_script_url(vm: &mut Vm, h: &Host, element: Option<NodeRef>, list: &List, url: &Url) -> bool {
    inline(vm, h, list, element, Inline::Navigation, &url.href(), (None, true))
}

fn inline(
    vm: &mut Vm,
    h: &Host,
    list: &List,
    element: Option<NodeRef>,
    kind: Inline,
    source: &str,
    (nonce, parser_inserted): (Option<&str>, bool),
) -> bool {
    let mut blocked = false;
    for policy in &list.0 {
        if policy.refuses_inline(kind, source, nonce, parser_inserted) {
            blocked |= !policy.report_only;
            if element.is_some_and(|n| in_template(vm, h, n)) {
                continue;
            }
            let sample = sample(policy, kind.directive(), source);
            report(vm, h, policy.clone(), kind.directive(), "inline".into(), sample, element);
        }
    }
    blocked
}

/// §6.7.3.1 "is element nonceable": its nonce, unless markup was injected before it that made
/// its attributes out of another element's.
pub fn nonce(vm: &mut Vm, h: &Host, n: NodeRef) -> Option<String> {
    let nonce = crate::nonce::of(vm, h, n).ok().filter(|v| !v.is_empty())?;
    let nonceable = with_doc(vm, h, n.doc, |d| {
        let Some(e) = d.element(n.id) else { return false };
        let injected = |s: &str| {
            let s = s.to_ascii_lowercase();
            ["<script", "<style", "<link"].iter().any(|t| s.contains(t))
        };
        e.name != "script" || !e.attrs.iter().any(|a| injected(&a.name) || injected(&a.value))
    });
    nonceable.unwrap_or(false).then_some(nonce)
}

/// The end of §4.4 "EnsureCSPDoesNotBlockStringCompilation": whether `source` can't be compiled.
/// (`trusted_types.rs` has its start.)
pub fn blocks_eval(vm: &mut Vm, source: &str) -> bool {
    let Ok(h) = host(vm) else { return false };
    let mut blocked = false;
    let list = policies(&h).0;
    let trusted = list.iter().any(|p| !p.report_only && p.requires_trusted_types());
    for policy in list {
        if policy.refuses_eval(trusted) {
            blocked |= !policy.report_only;
            let sample = sample(&policy, "script-src", source);
            report(vm, &h, policy, "script-src", "eval".into(), sample, None);
        }
    }
    blocked
}

/// Whether directive `name` of `list`, one that is no fetch directive (base-uri, form-action),
/// refuses `url`. Its violations are `h`'s, and name `first`.
pub fn blocks_url(
    vm: &mut Vm,
    h: &Host,
    list: &List,
    name: &str,
    url: &Url,
    first: &Url,
    redirected: bool,
) -> bool {
    let mut blocked = false;
    for policy in &list.0 {
        if policy.refuses(name, url, redirected) {
            blocked |= !policy.report_only;
            report(vm, h, policy.clone(), name, strip(first), Code::default(), None);
        }
    }
    blocked
}

/// Trusted Types §4.2.3 "should sink type mismatch violation be blocked": report that `sink` was
/// given the string `source`, and say whether a policy keeps it out.
pub fn blocks_sink(vm: &mut Vm, h: &Host, sink: &str, source: &str) -> bool {
    let list = policies(h).0;
    let named = format!("{sink}|{}", clip(source));
    trusted(vm, h, list, "require-trusted-types-for", "trusted-types-sink", &named, |p| {
        p.requires_trusted_types()
    })
}

/// Trusted Types §4.2.4 "should Trusted Type policy creation be blocked", for a policy `name`
/// when there is one already or not.
pub fn blocks_policy(vm: &mut Vm, h: &Host, name: &str, exists: bool) -> bool {
    let list = policies(h).0;
    trusted(vm, h, list, "trusted-types", "trusted-types-policy", clip(name), |p| {
        p.refuses_policy(name, exists)
    })
}

/// Report what the policies of `list` that `refuses` picks have against `sample`, and say whether
/// one of them is enforced.
fn trusted(
    vm: &mut Vm,
    h: &Host,
    list: Vec<Arc<Policy>>,
    directive: &str,
    resource: &str,
    sample: &str,
    refuses: impl Fn(&Policy) -> bool,
) -> bool {
    let mut blocked = false;
    for policy in list {
        if refuses(&policy) {
            blocked |= !policy.report_only;
            let code = Code { sample: sample.to_string(), hash: hash(&sample) };
            report(vm, h, policy, directive, resource.into(), code, None);
        }
    }
    blocked
}

/// The sample of `source` that a report has: its first 40 characters (code units; the half of a
/// surrogate pair brings the other one).
fn clip(source: &str) -> &str {
    let mut units = 0;
    let end = source.char_indices().find(|(_, c)| {
        let full = units >= SAMPLE;
        units += c.len_utf16();
        full
    });
    end.map_or(source, |(i, _)| &source[..i])
}

/// The code that a violation is about.
#[derive(Default)]
struct Code {
    sample: String,
    hash: u64,
}

fn sample(policy: &Policy, directive: &str, source: &str) -> Code {
    let sample = match policy.wants_sample(directive) {
        true => clip(source).to_string(),
        false => String::new(),
    };
    Code { sample, hash: hash(&source) }
}

/// What a window's policies looked at already, and how its scripts were fetched.
#[derive(Default)]
pub struct State {
    /// The CSSOM is changing a style attribute.
    pub cssom_writes: bool,
    /// Attributes and `<style>` elements that were checked, with a hash of what they said: nodes
    /// that a script made are seen again with those the parser made.
    checked: HashMap<(u64, String), u64>,
    /// A worker's creator, while its module graph is being loaded.
    pub creator: Option<crate::worker::Creator>,
    /// The violations posted to `report-uri` addresses, by hash: the same one isn't posted twice.
    posted: std::collections::HashSet<u64>,
    /// The fetch options of the module script whose graph is being loaded.
    pub importing: Option<Options>,
    /// The fetch options of scripts, by URL (an inline script's is its document's).
    scripts: HashMap<String, Options>,
}

impl State {
    /// The script at `key` was fetched with `options`.
    pub fn ran(&mut self, key: &str, options: Options) {
        if !options.nonce.is_empty() {
            self.scripts.insert(key.to_string(), options);
        }
    }

    /// The fetch options of a module that the script at `referrer` imports (HTML §8.1.4.1
    /// "descendant script fetch options"): no parser had a part in it, unless it is in the graph
    /// of a script of the parser's.
    pub fn imports_of(&self, referrer: Option<&str>, integrity: String) -> Options {
        if let Some(options) = &self.importing {
            return Options { integrity, ..options.clone() };
        }
        let nonce = referrer.and_then(|r| self.scripts.get(r)).map(|o| o.nonce.clone());
        Options { nonce: nonce.unwrap_or_default(), parser_inserted: false, integrity }
    }

    /// Whether `what` of node `n` was checked as it is now, `source`; it is now.
    fn check(&mut self, n: NodeRef, what: &str, source: &str) -> bool {
        let hash = hash(&source);
        self.checked.insert((n.pack(), what.to_string()), hash) == Some(hash)
    }
}

fn hash(what: &impl std::hash::Hash) -> u64 {
    use std::hash::{DefaultHasher, Hasher};
    let mut hasher = DefaultHasher::new();
    what.hash(&mut hasher);
    hasher.finish()
}

/// Whether the `on…` attribute `name` of `n` with `source` is refused, as it is set.
pub fn blocks_handler(vm: &mut Vm, h: &Host, n: NodeRef, name: &str, source: &str) -> bool {
    h.csp.borrow_mut().check(n, name, source);
    blocks_inline(vm, h, n, Inline::ScriptAttribute, source)
}

/// Whether the `on…` attribute `name` of `n` was looked at already, when it was set.
pub fn handler_seen(vm: &mut Vm, h: &Host, n: NodeRef, name: &str) -> JsResult<bool> {
    let source = with_doc(vm, h, n.doc, |d| d.attr(n.id, name).map(str::to_string))?;
    Ok(source.is_some_and(|s| h.csp.borrow_mut().check(n, name, &s)))
}

/// Attribute `local` of `n` changed: a policy may refuse a style attribute, or a `<base>`.
pub fn attribute_changed(vm: &mut Vm, h: &Host, n: NodeRef, local: &str) -> JsResult<()> {
    match local {
        "style" => {
            let cssom = h.csp.borrow().cssom_writes;
            style_attribute(vm, h, n, cssom)
        }
        "href" => base(vm, h, n),
        _ => Ok(()),
    }
}

/// Check the style attribute of `n`, unless the CSSOM wrote it (`allowed`).
fn style_attribute(vm: &mut Vm, h: &Host, n: NodeRef, allowed: bool) -> JsResult<()> {
    let source = with_doc(vm, h, n.doc, |d| d.attr(n.id, "style").map(str::to_string))?;
    let refused = !allowed
        && source.as_deref().is_some_and(|s| {
            h.csp.borrow_mut().check(n, "style", s);
            blocks_inline(vm, h, n, Inline::StyleAttribute, s)
        });
    with_doc_mut(vm, h, n.doc, |d| d.set_style_attribute_refused(n.id, refused))
}

/// Check `n` if it is a connected `<style>` element whose text wasn't checked yet (HTML §4.2.6
/// "update a style block" step 6).
fn style_element(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    let source = with_doc(vm, h, n.doc, |d| {
        let css = d.attr(n.id, "type").is_none_or(|t| t.is_empty() || t.eq_ignore_ascii_case("text/css"));
        (css && d.is_html(n.id, "style") && d.is_connected(n.id)).then(|| d.sheet_source(n.id))
    })?;
    let Some(source) = source.filter(|s| !s.is_empty()) else { return Ok(()) };
    if h.csp.borrow_mut().check(n, "", &source) {
        return Ok(());
    }
    if blocks_inline(vm, h, n, Inline::Style, &source) {
        with_doc_mut(vm, h, n.doc, |d| d.refuse_sheet(n.id, source))?;
        let target = wrap(vm, h, n)?;
        h.tasks.borrow_mut().push_back(Task::Event(target, "error".into(), false, false));
    }
    Ok(())
}

/// The text of `n`'s parent `<style>` element changed.
pub fn text_changed(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    if n.doc != h.main() {
        return Ok(());
    }
    match with_doc(vm, h, n.doc, |d| d.parent(n.id))? {
        Some(p) => style_element(vm, h, n.with(p)),
        None => Ok(()),
    }
}

/// HTML §4.2.3 "set the frozen base URL" of `n`, if it is a connected `<base>` element: base-uri
/// (§6.3.1) may refuse it.
fn base(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    let list = policies_of(h, n.doc);
    if list.is_empty() {
        return Ok(());
    }
    let href = with_doc(vm, h, n.doc, |d| {
        let is_base = d.is_html(n.id, "base") && d.is_connected(n.id);
        d.attr(n.id, "href").filter(|_| is_base).map(str::to_string)
    })?;
    let Some(href) = href else { return Ok(()) };
    let fallback = crate::host::fallback_base_url(h, n.doc);
    let Ok(url) = Url::parse_with_base(&href, Some(&fallback)) else { return Ok(()) };
    if blocks_url(vm, h, &list, "base-uri", &url, &url, false) {
        with_doc_mut(vm, h, n.doc, |d| d.refuse_base(n.id, href))?;
    }
    Ok(())
}

/// The parser made `nodes` of document `doc`, in this order: policies that `<meta>` elements
/// declare are about what comes after them. Their `on…` attributes become event handlers.
pub fn parsed(vm: &mut Vm, h: &Host, doc: u32, nodes: &[NodeId]) -> JsResult<()> {
    #[derive(Clone, Copy)]
    enum What {
        Meta,
        Style,
        Base,
        Attributes { style: bool, on: bool },
    }
    let found: Vec<(NodeId, What)> = with_doc(vm, h, doc, |d| {
        let mut out = Vec::new();
        for &n in nodes {
            let Some(e) = d.element(n) else { continue };
            let on = e.attrs.iter().any(|a| a.name.starts_with("on"));
            let style = e.attr("style").is_some();
            if on || style {
                out.push((n, What::Attributes { style, on }));
            }
            match e.name.as_str() {
                "meta" => out.push((n, What::Meta)),
                "style" => out.push((n, What::Style)),
                "base" => out.push((n, What::Base)),
                _ => {}
            }
        }
        out
    })?;
    for (id, what) in found {
        let n = NodeRef { doc, id };
        match what {
            What::Meta => declared(vm, h, n)?,
            What::Style => style_element(vm, h, n)?,
            What::Base => base(vm, h, n)?,
            What::Attributes { style, on } => {
                let source = with_doc(vm, h, doc, |d| d.attr(id, "style").map(str::to_string))?;
                let seen = source.is_some_and(|s| h.csp.borrow_mut().check(n, "style", &s));
                if style && !seen {
                    style_attribute(vm, h, n, false)?;
                }
                if on {
                    crate::events::parsed_attributes(vm, h, n)?;
                }
            }
        }
    }
    Ok(())
}

/// Markup was parsed into a fragment (nodes `before` on): its elements' attributes are checked
/// now, before anything is done with them.
pub fn fragment_parsed(vm: &mut Vm, h: &Host, doc: u32, before: usize) -> JsResult<()> {
    if policies_of(h, doc).is_empty() {
        return Ok(());
    }
    let end = with_doc(vm, h, doc, |d| d.len())?;
    let nodes: Vec<NodeId> = (before..end).map(|i| NodeId(i as u32)).collect();
    parsed(vm, h, doc, &nodes)
}

/// Nodes were inserted into `parent` in the window's document: policies, style sheets and base
/// URLs that come with them.
pub fn inserted(vm: &mut Vm, h: &Host, parent: NodeRef, roots: &[NodeId]) -> JsResult<()> {
    let found = with_doc(vm, h, parent.doc, |d| {
        if !d.is_connected(parent.id) {
            return Vec::new();
        }
        let wanted = |n: &NodeId| ["meta", "style", "base"].iter().any(|t| d.is_html(*n, t));
        let below = roots.iter().flat_map(|&n| d.shadow_including_descendants(n));
        std::iter::once(parent.id).chain(below).filter(wanted).collect::<Vec<_>>()
    })?;
    for id in found {
        let n = parent.with(id);
        declared(vm, h, n)?;
        style_element(vm, h, n)?;
        base(vm, h, n)?;
    }
    Ok(())
}

/// The adopting steps: the style attributes of `nodes`, now in document `doc`, are checked if it
/// has policies that their old one, which has no window, didn't.
pub fn adopted(vm: &mut Vm, h: &Host, nodes: &[NodeRef], old: u32) -> JsResult<()> {
    let Some(doc) = nodes.first().map(|n| n.doc) else { return Ok(()) };
    if old == h.main() || policies_of(h, doc).is_empty() {
        return Ok(());
    }
    let styled: Vec<NodeRef> = with_doc(vm, h, doc, |d| {
        nodes.iter().copied().filter(|n| d.attr(n.id, "style").is_some()).collect()
    })?;
    for n in styled {
        style_attribute(vm, h, n, false)?;
    }
    Ok(())
}

/// The cloning steps: a refused style attribute stays refused in the copy, which has no other
/// way to get it.
pub fn cloned(vm: &mut Vm, h: &Host, pairs: &[(NodeRef, NodeRef)]) -> JsResult<()> {
    for (from, to) in pairs {
        if with_doc(vm, h, from.doc, |d| d.style_attribute_refused(from.id))? {
            with_doc_mut(vm, h, to.doc, |d| d.set_style_attribute_refused(to.id, true))?;
        }
    }
    Ok(())
}

/// Add the policy that `n` declares, if it is a connected
/// `<meta http-equiv=content-security-policy>` (HTML §4.2.5.3), once for what it says.
fn declared(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    if n.doc != h.main() {
        return Ok(());
    }
    let Some(content) = with_doc(vm, h, n.doc, |d| meta(d, n.id))? else { return Ok(()) };
    if !h.csp.borrow_mut().check(n, "", &content) {
        add(h, &content);
    }
    Ok(())
}

/// The policy that `n` declares, if it is such a `<meta>` in the document's head.
fn meta(d: &Document, n: NodeId) -> Option<String> {
    let declares = d.is_html(n, "meta")
        && d.attr(n, "http-equiv").is_some_and(|v| v.eq_ignore_ascii_case("content-security-policy"))
        && d.ancestors(n).any(|a| d.is_html(a, "head"))
        && d.is_connected(n);
    declares.then(|| d.attr(n, "content").filter(|c| !c.is_empty()).map(str::to_string)).flatten()
}

/// Add the policy a `<meta>` declares to `h`'s.
fn add(h: &Host, content: &str) {
    let mut policies = (**h.integrity_policies.borrow()).clone();
    if policies.csp.add_meta(content, crate::frames::self_origin(h)) {
        crate::integrity_policy::set(h, Rc::new(policies));
    }
}

/// Hold a document that no window has (its scripts are off) to its policies `list`, which its
/// `<meta>` elements add to: they refuse style sheets, style attributes and base URLs in it.
pub fn hold(list: &mut List, d: &mut Document, url: &Url) {
    let nodes: Vec<NodeId> = d.shadow_including_descendants(Document::ROOT);
    for n in nodes {
        if let Some(content) = meta(d, n) {
            list.add_meta(&content, crate::csp::self_origin(url));
        }
        if list.is_empty() || d.element(n).is_none() {
            continue;
        }
        let refuses = |kind, source: &str, nonce: Option<&str>| {
            list.0.iter().any(|p| !p.report_only && p.refuses_inline(kind, source, nonce, true))
        };
        if d.is_html(n, "style") {
            let source = d.sheet_source(n);
            if refuses(Inline::Style, &source, d.attr(n, "nonce")) {
                d.refuse_sheet(n, source);
            }
        }
        if d.attr(n, "style").is_some_and(|s| refuses(Inline::StyleAttribute, s, None)) {
            d.set_style_attribute_refused(n, true);
        }
        let href = d.attr(n, "href").filter(|_| d.is_html(n, "base")).map(str::to_string);
        if let Some(href) = href {
            let to = Url::parse_with_base(href.trim(), Some(url));
            let refused =
                |to: &Url| list.0.iter().any(|p| !p.report_only && p.refuses("base-uri", to, false));
            if to.is_ok_and(|to| refused(&to)) {
                d.refuse_base(n, href);
            }
        }
    }
}

/// §5.5 "report a violation": the event and the reports, in a task.
fn report(
    vm: &mut Vm,
    h: &Host,
    policy: Arc<Policy>,
    directive: &str,
    blocked: String,
    code: Code,
    element: Option<NodeRef>,
) {
    let event = violated(vm, h, policy, directive, blocked, code, element);
    h.tasks.borrow_mut().push_back(Task::Call(event, Value::Undefined, Vec::new()));
}

/// Report a violation, but for its event, which the function that this returns fires.
fn violated(
    vm: &mut Vm,
    h: &Host,
    policy: Arc<Policy>,
    directive: &str,
    blocked: String,
    code: Code,
    element: Option<NodeRef>,
) -> Value {
    let Code { sample, hash: code } = code;
    let source =
        vm.current_referrer().and_then(|key| Url::parse(key.split('\0').next()?).ok()).map(|u| strip(&u));
    let v = Violation { policy, directive: directive.to_string(), code, blocked, sample, element };
    let console = format!(
        "Content Security Policy{}: {} blocked by \"{}\"",
        if v.policy.report_only { " (report only)" } else { "" },
        v.blocked,
        v.directive
    );
    h.console.borrow_mut().push(console);
    // The event's members, as the task's function keeps them.
    let target = v.element.and_then(|n| wrap(vm, h, n).ok()).unwrap_or(Value::Null);
    let url = h.url.borrow().clone();
    let status = h.perf.borrow().nav.fetch.as_ref().map_or(0, |f| f.status);
    let referrer = Url::parse(&h.misc_str("document.referrer")).map(|u| strip(&u)).unwrap_or_default();
    let fields = vec![
        target,
        js(&strip(&url)),
        js(&referrer),
        js(&v.blocked),
        js(&v.directive),
        js(&v.policy.text),
        js(source.as_deref().unwrap_or("")),
        js(&v.sample),
        js(if v.policy.report_only { "report" } else { "enforce" }),
        Value::Number(f64::from(status)),
    ];
    let f = bb_js::vm::realm::native_with(vm, "", 0, fire, false, fields);
    let details = Details { url, status, referrer, source };
    send(vm, h, &v, &details);
    Value::Object(f)
}

/// The members of SecurityPolicyViolationEvent that a violation gives, in the order of its slots
/// (after the target).
const MEMBERS: [&str; 9] = [
    "documentURI",
    "referrer",
    "blockedURI",
    "effectiveDirective",
    "originalPolicy",
    "sourceFile",
    "sample",
    "disposition",
    "statusCode",
];

/// §5.5 step 3: the event goes to the element, if it is (still) in the window's document, or else
/// to the document; in a worker, to its global.
fn fire(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
    let h = host(vm)?;
    let mut slots = callee_slots(vm, c.callee).into_iter();
    let element = slots.next().unwrap_or(Value::Null);
    let node = crate::host::node_of(vm, &element);
    let connected = match node {
        Some(n) if n.doc == h.main() => with_doc(vm, &h, n.doc, |d| d.is_connected(n.id))?,
        _ => false,
    };
    let global = h.window.get().map_or(Value::Undefined, Value::Object);
    let target = if connected {
        element
    } else if h.docs.borrow().is_empty() {
        global
    } else {
        wrap(vm, &h, NodeRef { doc: h.main(), id: Document::ROOT })?
    };
    let e = crate::events::trusted_event(
        vm,
        &h,
        C::SecurityPolicyViolationEvent,
        "securitypolicyviolation",
        true,
        false,
    );
    for (name, value) in MEMBERS.iter().zip(slots) {
        if *name == "effectiveDirective" {
            crate::events::set_field(vm, e, "violatedDirective", value.clone());
        }
        crate::events::set_field(vm, e, name, value);
    }
    crate::events::dispatch(vm, &h, e, target)?;
    Ok(Value::Undefined)
}

/// Report that the response of `url` may not be in a frame here (§6.4.2.2 frame-ancestors): it
/// makes no document that events could go to.
pub fn report_framing(vm: &mut Vm, h: &Host, policy: Arc<Policy>, r: &crate::net::HttpResponse) {
    let (url, status) = (&r.url, r.status);
    let v = Violation {
        policy,
        directive: "frame-ancestors".into(),
        code: 0,
        blocked: strip(url),
        sample: String::new(),
        element: None,
    };
    let details = Details { url: url.clone(), status, referrer: String::new(), source: None };
    match v.policy.directive("report-to") {
        None => post(vm, h, &v, &details),
        Some(to) => {
            let endpoint = to.first().map(String::as_str);
            let endpoints = crate::reporting::endpoints(&r.headers, url);
            let body = report_body(&v, &details);
            crate::reporting::send_for(vm, h, "csp-violation", url, &endpoints, endpoint, body);
        }
    }
}

/// What a report says about the document that isn't in the violation.
struct Details {
    url: Url,
    status: u16,
    referrer: String,
    source: Option<String>,
}

/// §5.5 steps 3.4–3.5: the reports of a violation: to the addresses of `report-uri`, unless there
/// is a `report-to`; and to that endpoint and ReportingObservers.
fn send(vm: &mut Vm, h: &Host, v: &Violation, d: &Details) {
    let endpoint = v.policy.directive("report-to").map(|t| t.first().cloned().unwrap_or_default());
    if endpoint.is_none() {
        post(vm, h, v, d);
    }
    let body = report_body(v, d);
    crate::reporting::queue(vm, h, "csp-violation", endpoint.as_deref(), body);
}

/// §5.4 CSPViolationReportBody.
fn report_body(v: &Violation, d: &Details) -> Vec<(&'static str, Field)> {
    let number = |known: bool| if known { Field::Number(0) } else { Field::Null };
    vec![
        ("documentURL", Field::Text(strip(&d.url))),
        ("referrer", Field::Text(d.referrer.clone())),
        ("blockedURL", Field::Text(v.blocked.clone())),
        ("effectiveDirective", Field::Text(v.directive.clone())),
        ("originalPolicy", Field::Text(v.policy.text.clone())),
        ("sourceFile", d.source.clone().map_or(Field::Null, Field::Text)),
        ("sample", Field::Text(v.sample.clone())),
        ("disposition", Field::Text(disposition(v).into())),
        ("statusCode", Field::Number(d.status.into())),
        ("lineNumber", number(d.source.is_some())),
        ("columnNumber", number(d.source.is_some())),
    ]
}

/// Post a violation to the addresses of its policy's `report-uri`.
fn post(vm: &mut Vm, h: &Host, v: &Violation, d: &Details) {
    let same = hash(&(&v.policy.text, &v.directive, &v.blocked, v.code, d.url.href()));
    if !h.csp.borrow_mut().posted.insert(same) {
        return;
    }
    for address in v.policy.directive("report-uri").unwrap_or_default() {
        // (A document at a local URL has nothing there to resolve it with.)
        let to = Url::parse_with_base(address, Some(&d.url));
        if let Ok(to) = to.or_else(|_| Url::parse_with_base(address, v.policy.origin.as_ref())) {
            crate::net::start_policy_report(vm, h, to, legacy_report(v, d).into_bytes());
        }
    }
}

fn disposition(v: &Violation) -> &'static str {
    if v.policy.report_only {
        "report"
    } else {
        "enforce"
    }
}

/// §5.3 "obtain the deprecated serialization of violation".
fn legacy_report(v: &Violation, d: &Details) -> String {
    use crate::reporting::json_string;
    let mut members = vec![
        ("document-uri", json_string(&strip(&d.url))),
        ("referrer", json_string(&d.referrer)),
        ("blocked-uri", json_string(&v.blocked)),
        ("effective-directive", json_string(&v.directive)),
        ("violated-directive", json_string(&v.directive)),
        ("original-policy", json_string(&v.policy.text)),
        ("disposition", json_string(disposition(v))),
        ("status-code", d.status.to_string()),
        ("script-sample", json_string(&v.sample)),
    ];
    if let Some(source) = &d.source {
        members.push(("source-file", json_string(source)));
        members.push(("line-number", "0".into()));
        members.push(("column-number", "0".into()));
    }
    let members: Vec<String> = members.iter().map(|(k, v)| format!("\"{k}\":{v}")).collect();
    format!("{{\"csp-report\":{{{}}}}}", members.join(","))
}
