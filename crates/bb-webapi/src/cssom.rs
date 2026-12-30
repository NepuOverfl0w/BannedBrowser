//! CSSOM §6: style sheets and CSS rules as script sees them: `document.styleSheets`,
//! CSSStyleSheet (constructable sheets too), CSSRuleList, the CSSRule interfaces and
//! MediaList.
//!
//! A `<style>` or `<link>` element's sheet is made from its source when script first asks
//! for it, and made again once that source changes (HTML §4.2.6 "update a style block",
//! §4.2.4 the link's "process the linked resource"). Script's changes to a sheet reach the
//! cascade as replacement text the embedders read from the document
//! (`Document::sheet_override`), and disabling one as `Document::sheet_disabled`.

use std::collections::HashMap;

use bb_css::cssom::{self as model, CssomRule, Within};
use bb_dom::{Document, NodeId};
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::collections::collection;
use crate::exception::throw;
use crate::host::*;
use crate::idl::{attr, constant, op};

type R = JsResult<Value>;

struct Sheet {
    owner: Option<NodeRef>,
    /// The @import rule an imported sheet belongs to.
    owner_rule: Option<u64>,
    /// What the sheet was made from (`Document::sheet_source`), and the owner's children then.
    source: String,
    nodes: Vec<NodeId>,
    /// A `<link>` whose resource didn't load has no sheet.
    loaded: bool,
    rules: Vec<u64>,
    href: Option<String>,
    title: String,
    media: String,
    disabled: bool,
    constructed: bool,
    origin_clean: bool,
}

struct Rule {
    /// The rule; a grouping rule's own child list stays empty (`children` has them).
    data: CssomRule,
    children: Vec<u64>,
    parent_rule: Option<u64>,
    sheet: Option<u64>,
}

/// What a list object (StyleSheetList, CSSRuleList, MediaList) lists.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum List {
    /// A document's or shadow root's style sheets.
    Sheets(NodeRef),
    SheetRules(u64),
    RuleRules(u64),
    SheetMedia(u64),
    RuleMedia(u64),
}

/// The style sheets and rules of a page's documents.
#[derive(Default)]
pub struct Store {
    sheets: Vec<Sheet>,
    rules: Vec<Rule>,
    by_owner: HashMap<NodeRef, u64>,
    /// The sheets @import rules imported, by rule.
    imported: HashMap<u64, Option<u64>>,
    /// Link resources `stylesheet.rs` loaded, by element: (the href they're for, text,
    /// origin-clean).
    loaded_links: HashMap<NodeRef, (String, String, bool)>,
    lists: Vec<List>,
    list_ids: HashMap<List, u64>,
    /// Wrappers: (0, sheet), (1, rule); also (3, rule): its `nameList`.
    wrappers: HashMap<(u8, u64), ObjRef>,
    /// Constructed sheets' constructor documents (CSSOM §6.1.2).
    constructor_doc: HashMap<u64, u32>,
    /// Each document's or shadow root's adopted style sheets (CSSOM §6.2.2).
    adopted: HashMap<NodeRef, Vec<u64>>,
    /// The document generation each window's document was last checked for style blocks at.
    style_scan: HashMap<u32, u64>,
    /// Each connected `<style>`'s source when its sheet was last made, for its load event.
    style_sources: HashMap<NodeRef, String>,
    /// `<style>` elements whose load event is due, and whether a task will fire them.
    style_pending: Vec<NodeRef>,
    style_task: bool,
    /// Each root's `adoptedStyleSheets` ObservableArray: (proxy, backing list, assign).
    arrays: HashMap<NodeRef, (ObjRef, ObjRef, ObjRef)>,
}

impl Store {
    /// The objects the store holds, for the collector.
    pub(crate) fn trace(&self, out: &mut Vec<ObjRef>) {
        out.extend(self.wrappers.values().copied());
        out.extend(self.arrays.values().flat_map(|&(a, b, c)| [a, b, c]));
    }

    fn add_rule(&mut self, mut data: CssomRule, sheet: Option<u64>, parent: Option<u64>) -> u64 {
        let kids = data.children_mut().map(std::mem::take).unwrap_or_default();
        let id = self.rules.len() as u64;
        self.rules.push(Rule { data, children: Vec::new(), parent_rule: parent, sheet });
        let children = kids.into_iter().map(|k| self.add_rule(k, sheet, Some(id))).collect();
        self.rules[id as usize].children = children;
        id
    }

    fn rebuild(&self, id: u64) -> CssomRule {
        let r = &self.rules[id as usize];
        let mut data = r.data.clone();
        if let Some(kids) = data.children_mut() {
            *kids = r.children.iter().map(|&c| self.rebuild(c)).collect();
        }
        data
    }

    /// The namespaces sheet `id`'s @namespace rules declare.
    fn sheet_namespaces(&self, id: u64) -> bb_css::selectors::Namespaces {
        let rules: Vec<CssomRule> =
            self.sheets[id as usize].rules.iter().map(|&r| self.rules[r as usize].data.clone()).collect();
        model::namespaces_of(&rules)
    }

    fn sheet_text(&self, id: u64) -> String {
        let rules: Vec<CssomRule> = self.sheets[id as usize].rules.iter().map(|&r| self.rebuild(r)).collect();
        model::serialize_sheet(&rules)
    }

    /// CSSOM §6.4 "remove a CSS rule": the rule (and the rules inside it) leave their sheet.
    fn detach_rule(&mut self, id: u64, top: bool) {
        let kids = self.rules[id as usize].children.clone();
        let r = &mut self.rules[id as usize];
        r.sheet = None;
        if top {
            r.parent_rule = None;
        }
        for k in kids {
            self.detach_rule(k, false);
        }
    }

    fn new_sheet(&mut self, s: Sheet, rules: Vec<CssomRule>) -> u64 {
        let id = self.sheets.len() as u64;
        self.sheets.push(s);
        let ids = rules.into_iter().map(|r| self.add_rule(r, Some(id), None)).collect();
        self.sheets[id as usize].rules = ids;
        id
    }

    fn list_id(&mut self, l: List) -> u64 {
        if let Some(&id) = self.list_ids.get(&l) {
            return id;
        }
        let id = self.lists.len() as u64;
        self.lists.push(l);
        self.list_ids.insert(l, id);
        id
    }

    fn rule_list(&self, l: List) -> Vec<u64> {
        match l {
            List::SheetRules(s) => self.sheets[s as usize].rules.clone(),
            List::RuleRules(r) => self.rules[r as usize].children.clone(),
            _ => Vec::new(),
        }
    }

    fn media_text(&self, l: List) -> String {
        match l {
            List::SheetMedia(s) => self.sheets[s as usize].media.clone(),
            List::RuleMedia(r) => match &self.rules[r as usize].data {
                CssomRule::Media { media, .. } | CssomRule::Import { media, .. } => media.clone(),
                _ => String::new(),
            },
            _ => String::new(),
        }
    }

    /// The sheet a list's rules or media belong to.
    fn list_sheet(&self, l: List) -> Option<u64> {
        match l {
            List::SheetRules(s) | List::SheetMedia(s) => Some(s),
            List::RuleRules(r) | List::RuleMedia(r) => self.rules[r as usize].sheet,
            List::Sheets(_) => None,
        }
    }
}

/// HTML §4.2.6 and §4.2.4: whether owner element `n` has a style sheet now, and its source.
fn owner_source(d: &Document, n: NodeId) -> Option<String> {
    if !d.is_connected(n) || d.sheet_refused(n) {
        return None;
    }
    if d.is_html(n, "style") {
        let ty = d.attr(n, "type").unwrap_or("");
        if !ty.is_empty() && !ty.eq_ignore_ascii_case("text/css") {
            return None;
        }
        return Some(d.sheet_source(n));
    }
    if d.is_html(n, "link") {
        let rel = d.attr(n, "rel").unwrap_or("").to_ascii_lowercase();
        if !rel.split_ascii_whitespace().any(|r| r == "stylesheet") {
            return None;
        }
        let href = d.sheet_source(n);
        return (!href.trim().is_empty()).then_some(href);
    }
    None
}

/// `stylesheet.rs` loaded link `n`'s style sheet resource for href `source`.
pub(crate) fn link_loaded(h: &Host, n: NodeRef, source: String, body: &[u8], clean: bool) {
    let body = body.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(body);
    let text = String::from_utf8_lossy(body).into_owned();
    h.cssom.borrow_mut().loaded_links.insert(n, (source, text, clean));
}

/// The style sheet of owner element `n`, made (or made again) as its source requires.
fn ensure(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<Option<u64>> {
    let (src, nodes) =
        with_doc(vm, h, n.doc, |d| (owner_source(d, n.id), d.children(n.id).collect::<Vec<_>>()))?;
    let existing = h.cssom.borrow().by_owner.get(&n).copied();
    if let Some(id) = existing {
        let st = h.cssom.borrow();
        let s = &st.sheets[id as usize];
        if src.as_deref() == Some(s.source.as_str()) && s.nodes == nodes {
            return Ok(s.loaded.then_some(id));
        }
    }
    if let Some(id) = existing {
        {
            let mut st = h.cssom.borrow_mut();
            st.by_owner.remove(&n);
            st.sheets[id as usize].owner = None;
        }
        with_doc_mut(vm, h, n.doc, |d| {
            d.set_sheet_override(n.id, None);
            d.set_sheet_disabled(n.id, false);
        })?;
        h.mark_doc_dirty(n.doc);
    }
    let Some(src) = src else { return Ok(None) };
    let (is_link, title, media, doc_url) = with_doc(vm, h, n.doc, |d| {
        // The title of a sheet whose owner is in a shadow tree is "".
        let title = if d.tree_root(n.id) == Document::ROOT {
            d.attr(n.id, "title").unwrap_or("").to_string()
        } else {
            String::new()
        };
        (d.is_html(n.id, "link"), title, d.attr(n.id, "media").unwrap_or("").to_string(), d.url.clone())
    })?;
    let mut sheet = Sheet {
        owner: Some(n),
        owner_rule: None,
        source: src.clone(),
        nodes,
        loaded: true,
        rules: Vec::new(),
        href: None,
        title,
        media: model::serialize_media(&media),
        disabled: false,
        constructed: false,
        origin_clean: true,
    };
    let text = if is_link {
        // HTML §4.6.7: a link has its sheet once the resource has loaded. Embedders that
        // load style sheets themselves have them already, so a fetch finds them in the cache.
        let loaded = h.cssom.borrow().loaded_links.get(&n).filter(|l| l.0 == src).cloned();
        if let Some((_, text, clean)) = loaded {
            // CSSOM §6.1: the location is the first request's URL.
            let url = bb_url::Url::parse_with_base(src.trim(), Some(&base_url(h, n.doc)));
            sheet.href = url.ok().map(|u| u.href().to_string());
            sheet.origin_clean = clean;
            text
        } else if h.embedder.preloads_stylesheets() {
            let base = base_url(h, n.doc);
            let url = bb_url::Url::parse_with_base(src.trim(), Some(&base)).ok();
            let page = bb_url::Url::parse(&doc_url).ok();
            let (cors, integrity) = with_doc(vm, h, n.doc, |d| {
                let include = |v: &str| v.eq_ignore_ascii_case("use-credentials");
                let integrity = d.attr(n.id, "integrity").unwrap_or("").to_string();
                (d.attr(n.id, "crossorigin").map(include), integrity)
            })?;
            let sheet_of = |u| fetch_sheet(h, u, page.as_ref(), cors, &integrity).map(|f| (u, f));
            match url.as_ref().and_then(sheet_of) {
                Some((u, (text, clean))) => {
                    sheet.href = Some(u.href().to_string());
                    sheet.origin_clean = clean;
                    text
                }
                None => return Ok(None),
            }
        } else {
            return Ok(None);
        }
    } else {
        src
    };
    let rules = model::parse_sheet(&text);
    let mut st = h.cssom.borrow_mut();
    let loaded = sheet.loaded;
    let id = st.new_sheet(sheet, rules);
    st.by_owner.insert(n, id);
    Ok(loaded.then_some(id))
}

/// Fetch a style sheet: its text, and whether it's same-origin with `page` (CSSOM §6.1
/// origin-clean: a cross-origin resource's rules are hidden from script, unless it is shared
/// by CORS). `cors` and `integrity` are a link's (`integrity::sheet_allowed`).
fn fetch_sheet(
    h: &Host,
    url: &bb_url::Url,
    page: Option<&bb_url::Url>,
    cors: Option<bool>,
    integrity: &str,
) -> Option<(String, bool)> {
    // (`stylesheet` reports the violation when the link asks for its sheet.)
    if h.integrity_policies.borrow().blocks(url, "style", cors.is_some(), integrity) {
        return None;
    }
    let mut headers = vec![("Accept".into(), "text/css,*/*;q=0.1".into())];
    let mut credentials = crate::net::Credentials::Include;
    if let (Some(p), Some(include)) = (page, cors) {
        if crate::integrity::cross_origin(p, url) {
            headers.push(("Origin".into(), p.origin().serialize()));
        }
        if !include {
            credentials = crate::net::Credentials::SameOrigin(p.origin());
        }
    }
    headers.extend(crate::integrity::accept_signature(integrity).map(|v| ("Accept-Signature".into(), v)));
    let req = crate::net::HttpRequest {
        method: "GET".into(),
        url: url.clone(),
        headers,
        body: None,
        credentials,
        allowed_origin: None,
        redirect: crate::net::RedirectMode::Follow,
        cache: crate::net::CacheMode::Default,
        referrer: page.cloned(),
        referrer_policy: String::new(),
        keepalive: false,
        site_for_cookies: None,
    };
    let r = h.embedder.fetch_sync(req).ok().filter(|r| (200..300).contains(&r.status))?;
    let clean = match page {
        Some(p) => crate::integrity::sheet_allowed(p, &[url, &r.url], &r, cors, integrity).ok()?,
        None => false,
    };
    let body = r.body.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&r.body);
    Some((String::from_utf8_lossy(body).into_owned(), clean))
}

/// CSSImportRule.styleSheet: the sheet @import rule `id` imports, fetched the first time
/// (relative to its sheet's URL, or its document's base URL).
fn imported_sheet(vm: &mut Vm, h: &Host, id: u64) -> JsResult<Option<u64>> {
    if let Some(&s) = h.cssom.borrow().imported.get(&id) {
        return Ok(s);
    }
    let (href, media, parent) = {
        let st = h.cssom.borrow();
        let r = &st.rules[id as usize];
        let CssomRule::Import { href, media, supports, .. } = &r.data else { return Ok(None) };
        // CSS Cascade 5 §6.4.1: a false supports() condition imports nothing.
        if supports.as_deref().is_some_and(|c| !bb_css::supports::supports_condition(c)) {
            return Ok(None);
        }
        (href.clone(), media.clone(), r.sheet)
    };
    let Some(parent) = parent else { return Ok(None) };
    let (base, owner) = {
        let st = h.cssom.borrow();
        let s = &st.sheets[parent as usize];
        (s.href.clone(), s.owner)
    };
    let doc = owner.map_or(h.main(), |n| n.doc);
    let doc_base = base_url(h, doc);
    let base = base.and_then(|b| bb_url::Url::parse(&b).ok()).unwrap_or(doc_base);
    let page = with_doc(vm, h, doc, |d| bb_url::Url::parse(&d.url).ok())?;
    let made = match bb_url::Url::parse_with_base(&href, Some(&base)) {
        Ok(url) => fetch_sheet(h, &url, page.as_ref(), None, "").map(|(text, clean)| {
            let sheet = Sheet {
                owner: None,
                owner_rule: Some(id),
                source: String::new(),
                nodes: Vec::new(),
                loaded: true,
                rules: Vec::new(),
                href: Some(url.href().to_string()),
                title: String::new(),
                media,
                disabled: false,
                constructed: false,
                origin_clean: clean,
            };
            h.cssom.borrow_mut().new_sheet(sheet, model::parse_sheet(&text))
        }),
        Err(_) => None,
    };
    h.cssom.borrow_mut().imported.insert(id, made);
    Ok(made)
}

/// HTML §4.2.6 "update a style block": a `<style>` whose sheet was made (it was connected,
/// or its text or type changed) fires `load` in a task once the sheet is processed (it has
/// no critical subresources here). Checked after each task in which the window's document
/// changed.
pub(crate) fn note_style_blocks(vm: &mut Vm, h: &Host) -> JsResult<()> {
    let main = h.main();
    let Ok(generation) = with_doc(vm, h, main, |d| d.generation) else { return Ok(()) };
    if h.cssom.borrow().style_scan.get(&main) == Some(&generation) {
        return Ok(());
    }
    let found: Vec<(NodeId, String)> = with_doc(vm, h, main, |d| {
        d.shadow_including_descendants(Document::ROOT)
            .into_iter()
            .filter(|&n| d.is_html(n, "style"))
            .filter_map(|n| owner_source(d, n).map(|s| (n, s)))
            .collect()
    })?;
    let queue = {
        let mut st = h.cssom.borrow_mut();
        st.style_scan.insert(main, generation);
        let mut sources = HashMap::new();
        for (id, src) in found {
            let n = NodeRef { doc: main, id };
            if st.style_sources.get(&n) != Some(&src) && !st.style_pending.contains(&n) {
                st.style_pending.push(n);
            }
            sources.insert(n, src);
        }
        st.style_sources.retain(|n, _| n.doc != main);
        st.style_sources.extend(sources);
        let queue = !st.style_pending.is_empty() && !st.style_task;
        st.style_task |= queue;
        queue
    };
    if queue {
        let f = bb_js::vm::realm::native(vm, "", 0, |vm, _| {
            let h = host(vm)?;
            h.cssom.borrow_mut().style_task = false;
            fire_style_loads(vm, &h)?;
            Ok(Value::Undefined)
        });
        h.tasks.borrow_mut().push_back(Task::Call(Value::Object(f), Value::Undefined, Vec::new()));
    }
    Ok(())
}

/// The `<style>` elements with `@import`s among `parsed`, which the parser made: those are
/// fetched now, and the parser's scripts wait for them as for a link's sheet (HTML §4.2.6 "a
/// style sheet that is blocking scripts").
pub(crate) fn parsed_styles(vm: &mut Vm, h: &Host, parsed: &[NodeId]) -> JsResult<()> {
    let made: Vec<NodeId> = {
        let made = h.loading.parser_made.borrow();
        parsed.iter().copied().filter(|n| made.contains(n)).collect()
    };
    import_styles(vm, h, &made, true)
}

/// The `<style>` elements with `@import`s at or below `roots`, which a script inserted while
/// the document loads: their fetches start with the insertion (HTML §4.2.6 "update a style
/// block"), before the parser can add a body, after which they couldn't block rendering.
pub(crate) fn inserted_styles(vm: &mut Vm, h: &Host, roots: &[NodeId]) -> JsResult<()> {
    if h.embedder.preloads_stylesheets() || !h.loading.busy() {
        return Ok(());
    }
    let nodes = with_doc(vm, h, h.main(), |d| {
        roots.iter().flat_map(|&n| std::iter::once(n).chain(d.descendants(n))).collect::<Vec<_>>()
    })?;
    import_styles(vm, h, &nodes, false)
}

fn import_styles(vm: &mut Vm, h: &Host, nodes: &[NodeId], by_parser: bool) -> JsResult<()> {
    if h.embedder.preloads_stylesheets() || !h.loading.busy() {
        return Ok(());
    }
    let found: Vec<NodeId> = with_doc(vm, h, h.main(), |d| {
        nodes
            .iter()
            .copied()
            .filter(|&n| d.is_html(n, "style") && owner_source(d, n).is_some_and(|s| s.contains("@import")))
            .collect()
    })?;
    if found.is_empty() {
        return Ok(());
    }
    note_style_blocks(vm, h)?;
    for id in found {
        let n = NodeRef { doc: h.main(), id };
        let due = h.cssom.borrow().style_pending.contains(&n);
        if due && crate::stylesheet::style_imports(vm, h, n, by_parser)? {
            h.cssom.borrow_mut().style_pending.retain(|x| *x != n);
        }
    }
    Ok(())
}

/// Fire the due `<style>` load events (also before the window's load event, which they
/// delay).
pub(crate) fn fire_style_loads(vm: &mut Vm, h: &Host) -> JsResult<()> {
    note_style_blocks(vm, h)?;
    let due = std::mem::take(&mut h.cssom.borrow_mut().style_pending);
    for n in due {
        // A style element that left the document since doesn't fire.
        if !with_doc(vm, h, n.doc, |d| d.is_connected(n.id))? {
            continue;
        }
        // A sheet with @imports fires once they've loaded.
        if crate::stylesheet::style_imports(vm, h, n, false)? {
            continue;
        }
        let target = wrap(vm, h, n)?;
        crate::events::fire(vm, h, target, "load", false, false)?;
    }
    Ok(())
}

/// DocumentOrShadowRoot's style sheets (CSSOM §6.2.2): its tree's owner elements' sheets,
/// in tree order.
fn sheets_of(vm: &mut Vm, h: &Host, root: NodeRef) -> JsResult<Vec<u64>> {
    let owners = with_doc(vm, h, root.doc, |d| {
        d.descendants(root.id).filter(|&n| d.is_html(n, "style") || d.is_html(n, "link")).collect::<Vec<_>>()
    })?;
    let mut out = Vec::new();
    for id in owners {
        if let Some(s) = ensure(vm, h, NodeRef { doc: root.doc, id })? {
            out.push(s);
        }
    }
    Ok(out)
}

/// Check sheet `id` is still its owner's (HTML §4.2.6: removing the owner, or changing its
/// source, removes the sheet, and its owner becomes null).
fn refresh(vm: &mut Vm, h: &Host, id: u64) -> JsResult<()> {
    let owner = h.cssom.borrow().sheets[id as usize].owner;
    if let Some(n) = owner {
        ensure(vm, h, n)?;
    }
    Ok(())
}

/// Hand the cascade sheet `id`'s rules (and whether it's disabled).
fn commit(vm: &mut Vm, h: &Host, id: u64) -> JsResult<()> {
    if sheet_field(h, id, |s| s.constructed) {
        let roots: Vec<NodeRef> =
            h.cssom.borrow().adopted.iter().filter(|(_, ids)| ids.contains(&id)).map(|(r, _)| *r).collect();
        for r in roots {
            push_adopted(vm, h, r)?;
        }
        return Ok(());
    }
    refresh(vm, h, id)?;
    let (owner, source, text, disabled) = {
        let st = h.cssom.borrow();
        let s = &st.sheets[id as usize];
        let Some(owner) = s.owner else { return Ok(()) };
        (owner, s.source.clone(), st.sheet_text(id), s.disabled)
    };
    with_doc_mut(vm, h, owner.doc, |d| {
        d.set_sheet_override(owner.id, Some((source, text)));
        d.set_sheet_disabled(owner.id, disabled);
    })?;
    h.mark_doc_dirty(owner.doc);
    Ok(())
}

fn commit_opt(vm: &mut Vm, h: &Host, id: Option<u64>) -> JsResult<()> {
    match id {
        Some(id) => commit(vm, h, id),
        None => Ok(()),
    }
}

// ---- wrappers ----

fn sheet_value(vm: &mut Vm, h: &Host, id: u64) -> Value {
    if let Some(&o) = h.cssom.borrow().wrappers.get(&(0, id)) {
        return Value::Object(o);
    }
    let o = vm.new_host_object(Some(h.proto(C::CSSStyleSheet)), C::CSSStyleSheet as u32, id, false);
    h.cssom.borrow_mut().wrappers.insert((0, id), o);
    Value::Object(o)
}

fn rule_class(r: &CssomRule) -> C {
    match r {
        CssomRule::Style { .. } => C::CSSStyleRule,
        CssomRule::NestedDeclarations { .. } => C::CSSNestedDeclarations,
        CssomRule::Media { .. } => C::CSSMediaRule,
        CssomRule::Supports { .. } => C::CSSSupportsRule,
        CssomRule::Import { .. } => C::CSSImportRule,
        CssomRule::FontFace { .. } => C::CSSFontFaceRule,
        CssomRule::Namespace { .. } => C::CSSNamespaceRule,
        CssomRule::Keyframes { .. } => C::CSSKeyframesRule,
        CssomRule::Page { .. } => C::CSSPageRule,
        CssomRule::Keyframe { .. } => C::CSSKeyframeRule,
        CssomRule::Group { name, .. } => match name.as_str() {
            "layer" => C::CSSLayerBlockRule,
            "container" => C::CSSContainerRule,
            "scope" => C::CSSScopeRule,
            _ => C::CSSStartingStyleRule,
        },
        CssomRule::Other { name, .. } => match name.as_str() {
            "page" => C::CSSPageRule,
            "keyframes" => C::CSSKeyframesRule,
            "namespace" => C::CSSNamespaceRule,
            "layer" => C::CSSLayerStatementRule,
            "counter-style" => C::CSSCounterStyleRule,
            "property" => C::CSSPropertyRule,
            "font-feature-values" => C::CSSFontFeatureValuesRule,
            _ => C::CSSRule,
        },
    }
}

fn rule_value(vm: &mut Vm, h: &Host, id: u64) -> Value {
    if let Some(&o) = h.cssom.borrow().wrappers.get(&(1, id)) {
        return Value::Object(o);
    }
    let class = rule_class(&h.cssom.borrow().rules[id as usize].data);
    // CSSKeyframesRule has an indexed getter (CSS Animations §6.2).
    let exotic = class == C::CSSKeyframesRule;
    let o = vm.new_host_object(Some(h.proto(class)), class as u32, id, exotic);
    h.cssom.borrow_mut().wrappers.insert((1, id), o);
    Value::Object(o)
}

fn list_value(vm: &mut Vm, h: &Host, l: List) -> Value {
    let id = h.cssom.borrow_mut().list_id(l);
    if let Some(&o) = h.cssom.borrow().wrappers.get(&(2, id)) {
        return Value::Object(o);
    }
    let class = match l {
        List::Sheets(_) => C::StyleSheetList,
        List::SheetRules(_) | List::RuleRules(_) => C::CSSRuleList,
        List::SheetMedia(_) | List::RuleMedia(_) => C::MediaList,
    };
    let o = vm.new_host_object(Some(h.proto(class)), class as u32, id, true);
    h.cssom.borrow_mut().wrappers.insert((2, id), o);
    Value::Object(o)
}

/// Whether objects of `class` are CSSOM lists (with indexed properties).
pub(crate) fn is_list(class: u32) -> bool {
    class == C::StyleSheetList as u32
        || class == C::CSSRuleList as u32
        || class == C::MediaList as u32
        || class == C::CSSKeyframesRule as u32
        || class == C::TextTrackList as u32
        || class == C::TextTrackCueList as u32
}

/// The items of list object `id` of `class` (a CSSKeyframesRule's are its keyframes).
fn class_items(vm: &mut Vm, h: &Host, class: u32, id: u64) -> JsResult<Vec<Value>> {
    // The text track lists share these hooks (HTML §4.8.11.11.5).
    if class == C::TextTrackList as u32 {
        return crate::text_track::list_items(vm, id);
    }
    if class == C::TextTrackCueList as u32 {
        return crate::text_track::cue_list_items(vm, id);
    }
    if class == C::CSSKeyframesRule as u32 {
        let ids = h.cssom.borrow().rule_list(List::RuleRules(id));
        return Ok(ids.into_iter().map(|r| rule_value(vm, h, r)).collect());
    }
    list_items(vm, h, id)
}

fn list_of(h: &Host, id: u64) -> Option<List> {
    h.cssom.borrow().lists.get(id as usize).copied()
}

/// The items of list object `id`, as values.
fn list_items(vm: &mut Vm, h: &Host, id: u64) -> JsResult<Vec<Value>> {
    let Some(l) = list_of(h, id) else { return Ok(Vec::new()) };
    Ok(match l {
        List::Sheets(root) => {
            let ids = sheets_of(vm, h, root)?;
            ids.into_iter().map(|s| sheet_value(vm, h, s)).collect()
        }
        List::SheetRules(_) | List::RuleRules(_) => {
            let ids = h.cssom.borrow().rule_list(l);
            ids.into_iter().map(|r| rule_value(vm, h, r)).collect()
        }
        List::SheetMedia(_) | List::RuleMedia(_) => {
            let text = h.cssom.borrow().media_text(l);
            model::media_queries(&text).iter().map(|m| js(m)).collect()
        }
    })
}

pub(crate) fn list_len(vm: &mut Vm, class: u32, id: u64) -> JsResult<usize> {
    let h = host(vm)?;
    Ok(class_items(vm, &h, class, id)?.len())
}

pub(crate) fn list_get(vm: &mut Vm, class: u32, id: u64, i: u32) -> JsResult<Option<Value>> {
    let h = host(vm)?;
    Ok(class_items(vm, &h, class, id)?.into_iter().nth(i as usize))
}

fn this_sheet(vm: &mut Vm, c: &NativeCall) -> JsResult<(std::rc::Rc<Host>, u64)> {
    let (_, id) = this_of(vm, &c.this, C::StyleSheet)?;
    Ok((host(vm)?, id))
}

fn this_rule(vm: &mut Vm, c: &NativeCall, iface: C) -> JsResult<(std::rc::Rc<Host>, u64)> {
    let (_, id) = this_of(vm, &c.this, iface)?;
    Ok((host(vm)?, id))
}

fn this_list(vm: &mut Vm, c: &NativeCall, iface: C) -> JsResult<(std::rc::Rc<Host>, u64, List)> {
    let (_, id) = this_of(vm, &c.this, iface)?;
    let h = host(vm)?;
    match list_of(&h, id) {
        Some(l) => Ok((h, id, l)),
        None => vm.type_error("Illegal invocation"),
    }
}

// ---- media lists (CSSOM §4) ----

fn set_media_text(vm: &mut Vm, h: &Host, l: List, text: &str) -> JsResult<()> {
    let text = model::serialize_media(text);
    let sheet = {
        let mut st = h.cssom.borrow_mut();
        match l {
            List::SheetMedia(s) => st.sheets[s as usize].media = text,
            List::RuleMedia(r) => match &mut st.rules[r as usize].data {
                CssomRule::Media { media, .. } | CssomRule::Import { media, .. } => *media = text,
                _ => {}
            },
            _ => {}
        }
        st.list_sheet(l)
    };
    // A sheet's own media comes from its owner's media attribute in the cascade.
    // A sheet's own media comes from its owner's media attribute in the cascade, but a
    // constructed sheet's from here.
    let constructed = sheet.is_some_and(|s| sheet_field(h, s, |s| s.constructed));
    if matches!(l, List::RuleMedia(_)) || constructed {
        commit_opt(vm, h, sheet)?;
    }
    Ok(())
}

fn setup_media_list(vm: &mut Vm, proto: ObjRef) {
    crate::collections::array_iterable(vm, proto, false);
    fn media_text(vm: &mut Vm, c: NativeCall) -> R {
        let (h, _, l) = this_list(vm, &c, C::MediaList)?;
        let t = h.cssom.borrow().media_text(l);
        Ok(js(&t))
    }
    attr(
        vm,
        proto,
        "mediaText",
        media_text,
        Some(|vm, c| {
            let v = rstr_null_empty(vm, &c.arg(0))?;
            let (h, _, l) = this_list(vm, &c, C::MediaList)?;
            set_media_text(vm, &h, l, &v)?;
            Ok(Value::Undefined)
        }),
    );
    op(vm, proto, "toString", 0, media_text);
    attr(
        vm,
        proto,
        "length",
        |vm, c| {
            let (h, _, l) = this_list(vm, &c, C::MediaList)?;
            let t = h.cssom.borrow().media_text(l);
            Ok(Value::Number(model::media_queries(&t).len() as f64))
        },
        None,
    );
    op(vm, proto, "item", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let i = to_ulong(vm, &c.arg(0))?;
        let (h, _, l) = this_list(vm, &c, C::MediaList)?;
        let t = h.cssom.borrow().media_text(l);
        Ok(model::media_queries(&t).get(i as usize).map_or(Value::Null, |m| js(m)))
    });
    // CSSOM §4.2 appendMedium / deleteMedium.
    op(vm, proto, "appendMedium", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let raw = rstr(vm, &c.arg(0))?;
        // A list of several queries isn't one medium.
        if model::media_queries(&raw).len() != 1 {
            return Ok(Value::Undefined);
        }
        let m = model::serialize_query(&raw);
        let (h, _, l) = this_list(vm, &c, C::MediaList)?;
        let mut items = model::media_queries(&h.cssom.borrow().media_text(l));
        if items.contains(&m) {
            return Ok(Value::Undefined);
        }
        items.push(m);
        set_media_text(vm, &h, l, &items.join(", "))?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "deleteMedium", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let m = model::serialize_query(&rstr(vm, &c.arg(0))?);
        let (h, _, l) = this_list(vm, &c, C::MediaList)?;
        let mut items = model::media_queries(&h.cssom.borrow().media_text(l));
        let before = items.len();
        items.retain(|x| *x != m);
        if items.len() == before {
            return throw(vm, "NotFoundError", "the medium isn't in the list");
        }
        set_media_text(vm, &h, l, &items.join(", "))?;
        Ok(Value::Undefined)
    });
}

// ---- inserting and removing rules (CSSOM §6.1) ----

fn is_import(st: &Store, id: u64) -> bool {
    matches!(st.rules[id as usize].data, CssomRule::Import { .. })
}

fn is_namespace(st: &Store, id: u64) -> bool {
    st.rules[id as usize].data.name() == "namespace"
}

fn is_layer_statement(st: &Store, id: u64) -> bool {
    matches!(&st.rules[id as usize].data, CssomRule::Other { name, .. } if name == "layer")
}

/// What the rules in rule `parent` are in.
fn within(st: &Store, mut parent: Option<u64>) -> Within {
    let mut around = Vec::new();
    while let Some(id) = parent {
        let r = &st.rules[id as usize];
        around.push(&r.data);
        parent = r.parent_rule;
    }
    around.into_iter().rev().fold(Within::Nothing, Within::and)
}

/// CSSOM §6.1 "insert a CSS rule" into the rule list of `parent`: a sheet (`Ok`) or a
/// grouping rule (`Err`).
fn insert_rule(vm: &mut Vm, h: &Host, parent: Result<u64, u64>, text: &str, index: u32) -> JsResult<u32> {
    let len = {
        let st = h.cssom.borrow();
        match parent {
            Ok(s) => st.sheets[s as usize].rules.len(),
            Err(r) => st.rules[r as usize].children.len(),
        }
    };
    let index = index as usize;
    if index > len {
        return throw(vm, "IndexSizeError", "the index is past the end of the rule list");
    }
    // Selectors use the namespaces the sheet's @namespace rules declare.
    let ns = {
        let st = h.cssom.borrow();
        let sheet = match parent {
            Ok(s) => Some(s),
            Err(r) => st.rules[r as usize].sheet,
        };
        sheet.map(|s| st.sheet_namespaces(s)).unwrap_or_default()
    };
    let within = parent.map_or_else(|r| within(&h.cssom.borrow(), Some(r)), |_| Within::Nothing);
    let rule = model::parse_rule_in(text, within, &ns).or_else(|| {
        // CSS Nesting §4.3: declarations, where they may be.
        let some = |d: &Vec<_>| within != Within::Nothing && !d.is_empty();
        Some(crate::css::supported_declarations(text))
            .filter(some)
            .map(|declarations| CssomRule::NestedDeclarations { declarations })
    });
    let Some(rule) = rule else {
        return throw(vm, "SyntaxError", "the rule doesn't parse");
    };
    let mut st = h.cssom.borrow_mut();
    let list = match parent {
        Ok(s) => st.sheets[s as usize].rules.clone(),
        Err(r) => st.rules[r as usize].children.clone(),
    };
    let new_import = matches!(rule, CssomRule::Import { .. });
    let new_namespace = rule.name() == "namespace";
    if parent.is_err() && (new_import || new_namespace || !model::may_be_in(&rule, within)) {
        drop(st);
        return throw(vm, "HierarchyRequestError", "the rule can't be in a grouping rule");
    }
    if let Ok(s) = parent {
        if new_import && st.sheets[s as usize].constructed {
            drop(st);
            return throw(vm, "SyntaxError", "constructed style sheets can't have @import rules");
        }
        // CSS Syntax / Cascade: @import rules come first (after @layer statements), then
        // @namespace rules, then the rest.
        let before = &list[..index];
        let after = &list[index..];
        let ok = if new_import {
            before.iter().all(|&r| is_import(&st, r) || is_layer_statement(&st, r))
        } else if new_namespace {
            before.iter().all(|&r| is_import(&st, r) || is_namespace(&st, r) || is_layer_statement(&st, r))
                && !after.iter().any(|&r| is_import(&st, r))
        } else {
            // (An @layer statement can be before them, with only others like it before that.)
            !after.iter().any(|&r| is_import(&st, r) || is_namespace(&st, r))
                || (matches!(rule, CssomRule::Other { ref name, .. } if name == "layer")
                    && before.iter().all(|&r| is_layer_statement(&st, r)))
        };
        if !ok {
            drop(st);
            return throw(vm, "HierarchyRequestError", "the rule can't be at that index");
        }
        if new_namespace && list.iter().any(|&r| !is_import(&st, r) && !is_namespace(&st, r)) {
            drop(st);
            return throw(
                vm,
                "InvalidStateError",
                "@namespace rules can't be added once other rules are there",
            );
        }
    }
    let sheet = match parent {
        Ok(s) => Some(s),
        Err(r) => st.rules[r as usize].sheet,
    };
    let id = st.add_rule(rule, sheet, parent.err());
    match parent {
        Ok(s) => st.sheets[s as usize].rules.insert(index, id),
        Err(r) => st.rules[r as usize].children.insert(index, id),
    }
    drop(st);
    commit_opt(vm, h, sheet)?;
    Ok(index as u32)
}

/// CSSOM §6.1 "remove a CSS rule" from the rule list of `parent`.
fn delete_rule(vm: &mut Vm, h: &Host, parent: Result<u64, u64>, index: u32) -> JsResult<()> {
    let mut st = h.cssom.borrow_mut();
    let list = match parent {
        Ok(s) => st.sheets[s as usize].rules.clone(),
        Err(r) => st.rules[r as usize].children.clone(),
    };
    let Some(&old) = list.get(index as usize) else {
        drop(st);
        return throw(vm, "IndexSizeError", "there's no rule at that index");
    };
    if is_namespace(&st, old) && list.iter().any(|&r| !is_import(&st, r) && !is_namespace(&st, r)) {
        drop(st);
        return throw(
            vm,
            "InvalidStateError",
            "@namespace rules can't be removed while other rules are there",
        );
    }
    let sheet = st.rules[old as usize].sheet;
    match parent {
        Ok(s) => {
            st.sheets[s as usize].rules.remove(index as usize);
        }
        Err(r) => {
            st.rules[r as usize].children.remove(index as usize);
        }
    }
    st.detach_rule(old, true);
    drop(st);
    commit_opt(vm, h, sheet)
}

/// The `index` argument of insertRule, 0 when missing.
fn index_arg(vm: &mut Vm, v: &Value) -> JsResult<u32> {
    if v.is_undefined() {
        Ok(0)
    } else {
        to_ulong(vm, v)
    }
}

// ---- StyleSheet and CSSStyleSheet ----

fn sheet_field<T>(h: &Host, id: u64, f: impl FnOnce(&Sheet) -> T) -> T {
    f(&h.cssom.borrow().sheets[id as usize])
}

fn rules_readable(vm: &mut Vm, h: &Host, id: u64) -> JsResult<()> {
    if sheet_field(h, id, |s| s.origin_clean) {
        Ok(())
    } else {
        throw(vm, "SecurityError", "the style sheet's rules are cross-origin")
    }
}

/// CSSStyleSheet() (CSSOM §6.1.2 "create a constructed CSSStyleSheet").
pub fn sheet_ctor(vm: &mut Vm, c: NativeCall) -> R {
    if c.new_target.is_none() {
        return vm.type_error("CSSStyleSheet requires 'new'");
    }
    let h = host(vm)?;
    let opts = c.arg(0);
    let mut media = String::new();
    let mut disabled = false;
    let mut href = base_url(&h, h.main()).href().to_string();
    if let Value::Object(o) = opts {
        let b = vm.get(o, &bb_js::vm::PropKey::lit("baseURL"))?;
        if !b.is_undefined() {
            let s = rstr(vm, &b)?;
            match bb_url::Url::parse_with_base(&s, Some(&base_url(&h, h.main()))) {
                Ok(u) => href = u.href().to_string(),
                Err(_) => return throw(vm, "NotAllowedError", "the base URL doesn't parse"),
            }
        }
        let m = vm.get(o, &bb_js::vm::PropKey::lit("media"))?;
        if let Some((cls, id)) = vm.host_data(&m) {
            if cls == C::MediaList as u32 {
                if let Some(l) = list_of(&h, id) {
                    media = h.cssom.borrow().media_text(l);
                }
            }
        } else if !m.is_undefined() {
            media = model::serialize_media(&rstr(vm, &m)?);
        }
        let d = vm.get(o, &bb_js::vm::PropKey::lit("disabled"))?;
        disabled = vm.to_boolean(&d);
    } else if !opts.is_nullish() {
        return vm.type_error("CSSStyleSheetInit must be an object");
    }
    let sheet = Sheet {
        owner: None,
        owner_rule: None,
        source: String::new(),
        nodes: Vec::new(),
        loaded: true,
        rules: Vec::new(),
        href: Some(href),
        title: String::new(),
        media,
        disabled,
        constructed: true,
        origin_clean: true,
    };
    let id = h.cssom.borrow_mut().new_sheet(sheet, Vec::new());
    h.cssom.borrow_mut().constructor_doc.insert(id, h.main());
    let v = sheet_value(vm, &h, id);
    // A subclass's prototype, when constructed through one.
    if let (Some(nt), Value::Object(o)) = (c.new_target, &v) {
        let p = vm.get(nt, &bb_js::vm::PropKey::lit("prototype"))?;
        if let Value::Object(p) = p {
            vm.heap.obj_mut(*o).proto = Some(p);
        }
    }
    Ok(v)
}

/// replaceSync / replace (CSSOM §6.1.2): a constructed sheet's rules from text, without
/// @import rules.
fn replace_rules(vm: &mut Vm, h: &Host, id: u64, text: &str) -> JsResult<()> {
    if !sheet_field(h, id, |s| s.constructed) {
        return throw(vm, "NotAllowedError", "only constructed style sheets can be replaced");
    }
    let rules: Vec<CssomRule> =
        model::parse_sheet(text).into_iter().filter(|r| !matches!(r, CssomRule::Import { .. })).collect();
    let mut st = h.cssom.borrow_mut();
    let old = std::mem::take(&mut st.sheets[id as usize].rules);
    for r in old {
        st.detach_rule(r, true);
    }
    let ids: Vec<u64> = rules.into_iter().map(|r| st.add_rule(r, Some(id), None)).collect();
    st.sheets[id as usize].rules = ids;
    drop(st);
    commit(vm, h, id)
}

fn setup_style_sheet(vm: &mut Vm, proto: ObjRef) {
    attr(vm, proto, "type", |_, _| Ok(js("text/css")), None);
    attr(
        vm,
        proto,
        "href",
        |vm, c| {
            let (h, id) = this_sheet(vm, &c)?;
            Ok(sheet_field(&h, id, |s| s.href.clone()).map_or(Value::Null, |s| js(&s)))
        },
        None,
    );
    attr(
        vm,
        proto,
        "ownerNode",
        |vm, c| {
            let (h, id) = this_sheet(vm, &c)?;
            refresh(vm, &h, id)?;
            let owner = sheet_field(&h, id, |s| s.owner);
            wrap_opt(vm, &h, owner)
        },
        None,
    );
    attr(
        vm,
        proto,
        "parentStyleSheet",
        |vm, c| {
            let (h, id) = this_sheet(vm, &c)?;
            let parent = {
                let st = h.cssom.borrow();
                st.sheets[id as usize].owner_rule.and_then(|r| st.rules[r as usize].sheet)
            };
            Ok(parent.map_or(Value::Null, |p| sheet_value(vm, &h, p)))
        },
        None,
    );
    attr(
        vm,
        proto,
        "title",
        |vm, c| {
            let (h, id) = this_sheet(vm, &c)?;
            let t = sheet_field(&h, id, |s| s.title.clone());
            Ok(if t.is_empty() { Value::Null } else { js(&t) })
        },
        None,
    );
    attr(
        vm,
        proto,
        "media",
        |vm, c| {
            let (h, id) = this_sheet(vm, &c)?;
            Ok(list_value(vm, &h, List::SheetMedia(id)))
        },
        // [PutForwards=mediaText]
        Some(|vm, c| {
            let v = rstr_null_empty(vm, &c.arg(0))?;
            let (h, id) = this_sheet(vm, &c)?;
            set_media_text(vm, &h, List::SheetMedia(id), &v)?;
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "disabled",
        |vm, c| {
            let (h, id) = this_sheet(vm, &c)?;
            Ok(Value::Bool(sheet_field(&h, id, |s| s.disabled)))
        },
        Some(|vm, c| {
            let v = vm.to_boolean(&c.arg(0));
            let (h, id) = this_sheet(vm, &c)?;
            set_disabled(vm, &h, id, v)?;
            Ok(Value::Undefined)
        }),
    );
}

fn set_disabled(vm: &mut Vm, h: &Host, id: u64, v: bool) -> JsResult<()> {
    h.cssom.borrow_mut().sheets[id as usize].disabled = v;
    let owner = sheet_field(h, id, |s| s.owner);
    if let Some(n) = owner {
        with_doc_mut(vm, h, n.doc, |d| d.set_sheet_disabled(n.id, v))?;
        h.mark_doc_dirty(n.doc);
    }
    if sheet_field(h, id, |s| s.constructed) {
        commit(vm, h, id)?;
    }
    Ok(())
}

fn setup_css_style_sheet(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "ownerRule",
        |vm, c| {
            let (h, id) = this_sheet(vm, &c)?;
            let r = sheet_field(&h, id, |s| s.owner_rule);
            Ok(r.map_or(Value::Null, |r| rule_value(vm, &h, r)))
        },
        None,
    );
    fn css_rules(vm: &mut Vm, c: NativeCall) -> R {
        let (h, id) = this_sheet(vm, &c)?;
        rules_readable(vm, &h, id)?;
        Ok(list_value(vm, &h, List::SheetRules(id)))
    }
    attr(vm, proto, "cssRules", css_rules, None);
    attr(vm, proto, "rules", css_rules, None);
    op(vm, proto, "insertRule", 1, |vm, c| {
        let text = rstr(vm, &c.arg(0))?;
        let index = index_arg(vm, &c.arg(1))?;
        let (h, id) = this_sheet(vm, &c)?;
        rules_readable(vm, &h, id)?;
        Ok(Value::Number(insert_rule(vm, &h, Ok(id), &text, index)? as f64))
    });
    op(vm, proto, "deleteRule", 1, |vm, c| {
        let index = to_ulong(vm, &c.arg(0))?;
        let (h, id) = this_sheet(vm, &c)?;
        rules_readable(vm, &h, id)?;
        delete_rule(vm, &h, Ok(id), index)?;
        Ok(Value::Undefined)
    });
    // CSSOM §6.1.3 the legacy addRule and removeRule.
    op(vm, proto, "addRule", 0, |vm, c| {
        let selector = match c.arg(0) {
            Value::Undefined => "undefined".to_string(),
            v => rstr(vm, &v)?,
        };
        let block = match c.arg(1) {
            Value::Undefined => "undefined".to_string(),
            v => rstr(vm, &v)?,
        };
        let (h, id) = this_sheet(vm, &c)?;
        rules_readable(vm, &h, id)?;
        let index = match c.arg(2) {
            Value::Undefined => sheet_field(&h, id, |s| s.rules.len()) as u32,
            v => to_ulong(vm, &v)?,
        };
        let text =
            if block.is_empty() { format!("{selector} {{ }}") } else { format!("{selector} {{ {block} }}") };
        insert_rule(vm, &h, Ok(id), &text, index)?;
        Ok(Value::Number(-1.0))
    });
    op(vm, proto, "removeRule", 0, |vm, c| {
        let index = index_arg(vm, &c.arg(0))?;
        let (h, id) = this_sheet(vm, &c)?;
        rules_readable(vm, &h, id)?;
        delete_rule(vm, &h, Ok(id), index)?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "replaceSync", 1, |vm, c| {
        let text = rstr(vm, &c.arg(0))?;
        let (h, id) = this_sheet(vm, &c)?;
        replace_rules(vm, &h, id, &text)?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "replace", 1, |vm, c| {
        let p = vm.new_promise(None);
        let (resolve, reject) = vm.create_resolving_functions(p);
        let outcome = (|| -> R {
            let text = rstr(vm, &c.arg(0))?;
            let (h, id) = this_sheet(vm, &c)?;
            replace_rules(vm, &h, id, &text)?;
            Ok(c.this.clone())
        })();
        match outcome {
            Ok(v) => vm.call(&resolve, Value::Undefined, vec![v])?,
            Err(e) => vm.call(&reject, Value::Undefined, vec![e])?,
        };
        Ok(Value::Object(p))
    });
}

fn setup_sheet_list(vm: &mut Vm, proto: ObjRef) {
    crate::collections::array_iterable(vm, proto, false);
    attr(
        vm,
        proto,
        "length",
        |vm, c| {
            let (h, id, _) = this_list(vm, &c, C::StyleSheetList)?;
            Ok(Value::Number(list_items(vm, &h, id)?.len() as f64))
        },
        None,
    );
    op(vm, proto, "item", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let i = to_ulong(vm, &c.arg(0))?;
        let (h, id, _) = this_list(vm, &c, C::StyleSheetList)?;
        Ok(list_items(vm, &h, id)?.into_iter().nth(i as usize).unwrap_or(Value::Null))
    });
}

fn setup_rule_list(vm: &mut Vm, proto: ObjRef) {
    crate::collections::array_iterable(vm, proto, false);
    attr(
        vm,
        proto,
        "length",
        |vm, c| {
            let (h, _, l) = this_list(vm, &c, C::CSSRuleList)?;
            let n = h.cssom.borrow().rule_list(l).len();
            Ok(Value::Number(n as f64))
        },
        None,
    );
    op(vm, proto, "item", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let i = to_ulong(vm, &c.arg(0))?;
        let (h, _, l) = this_list(vm, &c, C::CSSRuleList)?;
        let r = h.cssom.borrow().rule_list(l).get(i as usize).copied();
        Ok(r.map_or(Value::Null, |r| rule_value(vm, &h, r)))
    });
}

// ---- CSSRule and its interfaces (CSSOM §6.4) ----

fn rule_data<T>(h: &Host, id: u64, f: impl FnOnce(&Rule) -> T) -> T {
    f(&h.cssom.borrow().rules[id as usize])
}

const RULE_TYPES: &[(&str, f64)] = &[
    ("STYLE_RULE", 1.0),
    ("CHARSET_RULE", 2.0),
    ("IMPORT_RULE", 3.0),
    ("MEDIA_RULE", 4.0),
    ("FONT_FACE_RULE", 5.0),
    ("PAGE_RULE", 6.0),
    ("KEYFRAMES_RULE", 7.0),
    ("KEYFRAME_RULE", 8.0),
    ("MARGIN_RULE", 9.0),
    ("NAMESPACE_RULE", 10.0),
    ("COUNTER_STYLE_RULE", 11.0),
    ("SUPPORTS_RULE", 12.0),
    ("FONT_FEATURE_VALUES_RULE", 14.0),
];

fn setup_rule(vm: &mut Vm, proto: ObjRef, ctor: ObjRef) {
    for &(name, v) in RULE_TYPES {
        constant(vm, proto, name, Value::Number(v));
        constant(vm, ctor, name, Value::Number(v));
    }
    attr(
        vm,
        proto,
        "type",
        |vm, c| {
            let (h, id) = this_rule(vm, &c, C::CSSRule)?;
            Ok(Value::Number(rule_data(&h, id, |r| r.data.type_number()) as f64))
        },
        None,
    );
    attr(
        vm,
        proto,
        "cssText",
        |vm, c| {
            let (h, id) = this_rule(vm, &c, C::CSSRule)?;
            let text = {
                let st = h.cssom.borrow();
                model::serialize_rule(&st.rebuild(id))
            };
            Ok(js(&text))
        },
        // CSSOM §6.4.2: setting cssText does nothing.
        Some(|_, _| Ok(Value::Undefined)),
    );
    attr(
        vm,
        proto,
        "parentRule",
        |vm, c| {
            let (h, id) = this_rule(vm, &c, C::CSSRule)?;
            let p = rule_data(&h, id, |r| r.parent_rule);
            Ok(p.map_or(Value::Null, |p| rule_value(vm, &h, p)))
        },
        None,
    );
    attr(
        vm,
        proto,
        "parentStyleSheet",
        |vm, c| {
            let (h, id) = this_rule(vm, &c, C::CSSRule)?;
            let s = rule_data(&h, id, |r| r.sheet);
            Ok(s.map_or(Value::Null, |s| sheet_value(vm, &h, s)))
        },
        None,
    );
}

/// A style or font-face rule's `style` ([SameObject], [PutForwards=cssText]).
fn rule_style(vm: &mut Vm, c: NativeCall) -> R {
    let (h, id) = this_rule(vm, &c, C::CSSRule)?;
    collection(vm, &h, CollKind::RuleStyle(id), Some((40, id)))
}

fn rule_style_set(vm: &mut Vm, c: NativeCall) -> R {
    let (h, id) = this_rule(vm, &c, C::CSSRule)?;
    let decl = collection(vm, &h, CollKind::RuleStyle(id), Some((40, id)))?;
    if let Value::Object(o) = decl {
        vm.set(o, bb_js::vm::PropKey::lit("cssText"), c.arg(0), decl.clone())?;
    }
    Ok(Value::Undefined)
}

fn setup_style_rule(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "selectorText",
        |vm, c| {
            let (h, id) = this_rule(vm, &c, C::CSSStyleRule)?;
            let text = rule_data(&h, id, |r| match &r.data {
                CssomRule::Style { selectors, .. } => model::serialize_selector_list(selectors),
                _ => String::new(),
            });
            Ok(js(&text))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, id) = this_rule(vm, &c, C::CSSStyleRule)?;
            // CSSOM §6.4.3: an invalid selector list changes nothing.
            let (ns, within) = {
                let st = h.cssom.borrow();
                let r = &st.rules[id as usize];
                let ns = r.sheet.map(|s| st.sheet_namespaces(s)).unwrap_or_default();
                (ns, within(&st, r.parent_rule))
            };
            let Some(list) = model::parse_selectors(&v, within, &ns) else {
                return Ok(Value::Undefined);
            };
            let sheet = {
                let mut st = h.cssom.borrow_mut();
                let r = &mut st.rules[id as usize];
                if let CssomRule::Style { selectors, .. } = &mut r.data {
                    *selectors = list;
                }
                r.sheet
            };
            commit_opt(vm, &h, sheet)?;
            Ok(Value::Undefined)
        }),
    );
    attr(vm, proto, "style", rule_style, Some(rule_style_set));
}

fn grouping_of(vm: &mut Vm, c: &NativeCall) -> JsResult<(std::rc::Rc<Host>, u64)> {
    let (h, id) = this_rule(vm, c, C::CSSGroupingRule)?;
    // A grouping rule whose sheet's rules are hidden hides its own.
    if let Some(s) = rule_data(&h, id, |r| r.sheet) {
        rules_readable(vm, &h, s)?;
    }
    Ok((h, id))
}

fn setup_grouping_rule(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "cssRules",
        |vm, c| {
            let (h, id) = grouping_of(vm, &c)?;
            Ok(list_value(vm, &h, List::RuleRules(id)))
        },
        None,
    );
    op(vm, proto, "insertRule", 1, |vm, c| {
        let text = rstr(vm, &c.arg(0))?;
        let index = index_arg(vm, &c.arg(1))?;
        let (h, id) = grouping_of(vm, &c)?;
        Ok(Value::Number(insert_rule(vm, &h, Err(id), &text, index)? as f64))
    });
    op(vm, proto, "deleteRule", 1, |vm, c| {
        let index = to_ulong(vm, &c.arg(0))?;
        let (h, id) = grouping_of(vm, &c)?;
        delete_rule(vm, &h, Err(id), index)?;
        Ok(Value::Undefined)
    });
}

fn setup_condition_rule(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "conditionText",
        |vm, c| {
            let (h, id) = this_rule(vm, &c, C::CSSConditionRule)?;
            let t = rule_data(&h, id, |r| match &r.data {
                CssomRule::Media { media, .. } => media.clone(),
                CssomRule::Supports { condition, .. } => condition.clone(),
                CssomRule::Group { prelude, .. } => prelude.clone(),
                _ => String::new(),
            });
            Ok(js(&t))
        },
        None,
    );
}

fn rule_media(vm: &mut Vm, c: NativeCall) -> R {
    let (h, id) = this_rule(vm, &c, C::CSSRule)?;
    // CSSOM §6.4.4: an @import rule's media is its style sheet's.
    if rule_data(&h, id, |r| matches!(r.data, CssomRule::Import { .. })) {
        if let Some(s) = imported_sheet(vm, &h, id)? {
            return Ok(list_value(vm, &h, List::SheetMedia(s)));
        }
    }
    Ok(list_value(vm, &h, List::RuleMedia(id)))
}

fn rule_media_set(vm: &mut Vm, c: NativeCall) -> R {
    let v = rstr_null_empty(vm, &c.arg(0))?;
    let (h, id) = this_rule(vm, &c, C::CSSRule)?;
    set_media_text(vm, &h, List::RuleMedia(id), &v)?;
    if rule_data(&h, id, |r| matches!(r.data, CssomRule::Import { .. })) {
        if let Some(s) = imported_sheet(vm, &h, id)? {
            set_media_text(vm, &h, List::SheetMedia(s), &v)?;
        }
    }
    Ok(Value::Undefined)
}

fn setup_import_rule(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "href",
        |vm, c| {
            let (h, id) = this_rule(vm, &c, C::CSSImportRule)?;
            let t = rule_data(&h, id, |r| match &r.data {
                CssomRule::Import { href, .. } => href.clone(),
                _ => String::new(),
            });
            Ok(js(&t))
        },
        None,
    );
    attr(vm, proto, "media", rule_media, Some(rule_media_set));
    attr(
        vm,
        proto,
        "styleSheet",
        |vm, c| {
            let (h, id) = this_rule(vm, &c, C::CSSImportRule)?;
            Ok(match imported_sheet(vm, &h, id)? {
                Some(s) => sheet_value(vm, &h, s),
                None => Value::Null,
            })
        },
        None,
    );
    attr(
        vm,
        proto,
        "layerName",
        |vm, c| {
            let (h, id) = this_rule(vm, &c, C::CSSImportRule)?;
            let l = rule_data(&h, id, |r| match &r.data {
                CssomRule::Import { layer, .. } => layer.clone(),
                _ => None,
            });
            Ok(l.map_or(Value::Null, |l| js(&l)))
        },
        None,
    );
    attr(
        vm,
        proto,
        "supportsText",
        |vm, c| {
            let (h, id) = this_rule(vm, &c, C::CSSImportRule)?;
            let s = rule_data(&h, id, |r| match &r.data {
                CssomRule::Import { supports, .. } => supports.clone(),
                _ => None,
            });
            Ok(s.map_or(Value::Null, |s| js(&s)))
        },
        None,
    );
}

/// The keyframes of CSSKeyframesRule `id` whose key text is `select`'s, serialized.
fn matching_keyframes(h: &Host, id: u64, select: &str) -> Vec<(usize, u64)> {
    let Some(key) = model::parse_key_text(select) else { return Vec::new() };
    let st = h.cssom.borrow();
    st.rules[id as usize]
        .children
        .iter()
        .enumerate()
        .filter(|(_, &k)| matches!(&st.rules[k as usize].data, CssomRule::Keyframe { key_text, .. } if *key_text == key))
        .map(|(i, &k)| (i, k))
        .collect()
}

/// CSSKeyframesRule (CSS Animations §6.2).
fn setup_keyframes_rule(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "name",
        |vm, c| {
            let (h, id) = this_rule(vm, &c, C::CSSKeyframesRule)?;
            let n = rule_data(&h, id, |r| match &r.data {
                CssomRule::Keyframes { name, .. } => name.clone(),
                _ => String::new(),
            });
            Ok(js(&n))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, id) = this_rule(vm, &c, C::CSSKeyframesRule)?;
            let sheet = {
                let mut st = h.cssom.borrow_mut();
                let r = &mut st.rules[id as usize];
                if let CssomRule::Keyframes { name, .. } = &mut r.data {
                    *name = v;
                }
                r.sheet
            };
            commit_opt(vm, &h, sheet)?;
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "cssRules",
        |vm, c| {
            let (h, id) = this_rule(vm, &c, C::CSSKeyframesRule)?;
            Ok(list_value(vm, &h, List::RuleRules(id)))
        },
        None,
    );
    attr(
        vm,
        proto,
        "length",
        |vm, c| {
            let (h, id) = this_rule(vm, &c, C::CSSKeyframesRule)?;
            Ok(Value::Number(rule_data(&h, id, |r| r.children.len()) as f64))
        },
        None,
    );
    // appendRule: a keyframe that doesn't parse is ignored.
    op(vm, proto, "appendRule", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let text = rstr(vm, &c.arg(0))?;
        let (h, id) = this_rule(vm, &c, C::CSSKeyframesRule)?;
        let Some(rule) = model::parse_keyframe(&text) else { return Ok(Value::Undefined) };
        let sheet = {
            let mut st = h.cssom.borrow_mut();
            let sheet = st.rules[id as usize].sheet;
            let k = st.add_rule(rule, sheet, Some(id));
            st.rules[id as usize].children.push(k);
            sheet
        };
        commit_opt(vm, &h, sheet)?;
        Ok(Value::Undefined)
    });
    // deleteRule and findRule act on the last keyframe with the selectors.
    op(vm, proto, "deleteRule", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let select = rstr(vm, &c.arg(0))?;
        let (h, id) = this_rule(vm, &c, C::CSSKeyframesRule)?;
        let Some(&(i, k)) = matching_keyframes(&h, id, &select).last() else { return Ok(Value::Undefined) };
        let sheet = {
            let mut st = h.cssom.borrow_mut();
            st.rules[id as usize].children.remove(i);
            st.detach_rule(k, true);
            st.rules[id as usize].sheet
        };
        commit_opt(vm, &h, sheet)?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "findRule", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let select = rstr(vm, &c.arg(0))?;
        let (h, id) = this_rule(vm, &c, C::CSSKeyframesRule)?;
        Ok(match matching_keyframes(&h, id, &select).last() {
            Some(&(_, k)) => rule_value(vm, &h, k),
            None => Value::Null,
        })
    });
}

/// CSSPageRule (CSSOM §6.4.6): selectorText (an invalid list changes nothing) and style.
fn setup_page_rule(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "selectorText",
        |vm, c| {
            let (h, id) = this_rule(vm, &c, C::CSSPageRule)?;
            let t = rule_data(&h, id, |r| match &r.data {
                CssomRule::Page { selector, .. } => selector.clone(),
                _ => String::new(),
            });
            Ok(js(&t))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, id) = this_rule(vm, &c, C::CSSPageRule)?;
            let Some(sel) = model::parse_page_selectors(&v) else { return Ok(Value::Undefined) };
            let sheet = {
                let mut st = h.cssom.borrow_mut();
                let r = &mut st.rules[id as usize];
                if let CssomRule::Page { selector, .. } = &mut r.data {
                    *selector = sel;
                }
                r.sheet
            };
            commit_opt(vm, &h, sheet)?;
            Ok(Value::Undefined)
        }),
    );
    attr(vm, proto, "style", rule_style, Some(rule_style_set));
}

/// CSSKeyframeRule (CSS Animations §6.1).
fn setup_keyframe_rule(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "keyText",
        |vm, c| {
            let (h, id) = this_rule(vm, &c, C::CSSKeyframeRule)?;
            let t = rule_data(&h, id, |r| match &r.data {
                CssomRule::Keyframe { key_text, .. } => key_text.clone(),
                _ => String::new(),
            });
            Ok(js(&t))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, id) = this_rule(vm, &c, C::CSSKeyframeRule)?;
            let Some(key) = model::parse_key_text(&v) else {
                return throw(vm, "SyntaxError", "the keyframe selector doesn't parse");
            };
            let sheet = {
                let mut st = h.cssom.borrow_mut();
                let r = &mut st.rules[id as usize];
                if let CssomRule::Keyframe { key_text, .. } = &mut r.data {
                    *key_text = key;
                }
                r.sheet
            };
            commit_opt(vm, &h, sheet)?;
            Ok(Value::Undefined)
        }),
    );
    attr(vm, proto, "style", rule_style, Some(rule_style_set));
}

/// CSSNamespaceRule (CSSOM §6.4.9).
fn setup_namespace_rule(vm: &mut Vm, proto: ObjRef) {
    fn field(vm: &mut Vm, c: &NativeCall, prefix: bool) -> R {
        let (h, id) = this_rule(vm, c, C::CSSNamespaceRule)?;
        let t = rule_data(&h, id, |r| match &r.data {
            CssomRule::Namespace { prefix: p, uri } => {
                if prefix {
                    p.clone()
                } else {
                    uri.clone()
                }
            }
            _ => String::new(),
        });
        Ok(js(&t))
    }
    attr(vm, proto, "namespaceURI", |vm, c| field(vm, &c, false), None);
    attr(vm, proto, "prefix", |vm, c| field(vm, &c, true), None);
}

/// A style or font-face rule's declarations, for its CSSStyleDeclaration: (name, value,
/// important).
pub(crate) fn rule_declarations(h: &Host, id: u64) -> Vec<(String, String, bool)> {
    let st = h.cssom.borrow();
    let ds = match st.rules.get(id as usize).map(|r| &r.data) {
        Some(CssomRule::Style { declarations, .. })
        | Some(CssomRule::Page { declarations, .. })
        | Some(CssomRule::FontFace { declarations })
        | Some(CssomRule::NestedDeclarations { declarations })
        | Some(CssomRule::Keyframe { declarations, .. }) => declarations,
        _ => return Vec::new(),
    };
    let mut out: Vec<(String, String, bool)> = Vec::new();
    for d in ds {
        let v = bb_css::parser::serialize_cvs(&d.value);
        out.retain(|x| x.0 != d.name);
        out.push((d.name.clone(), v, d.important));
    }
    out
}

/// Replace a style or font-face rule's declarations.
pub(crate) fn set_rule_declarations(
    vm: &mut Vm,
    h: &Host,
    id: u64,
    ds: &[(String, String, bool)],
) -> JsResult<()> {
    let text: String = ds
        .iter()
        .map(|(n, v, imp)| if *imp { format!("{n}: {v} !important;") } else { format!("{n}: {v};") })
        .collect();
    let parsed = bb_css::parser::parse_declaration_list(&text);
    let sheet = {
        let mut st = h.cssom.borrow_mut();
        let Some(r) = st.rules.get_mut(id as usize) else { return Ok(()) };
        match &mut r.data {
            CssomRule::Style { declarations, .. }
            | CssomRule::Page { declarations, .. }
            | CssomRule::NestedDeclarations { declarations }
            | CssomRule::Keyframe { declarations, .. } => *declarations = parsed,
            CssomRule::FontFace { declarations } => *declarations = bb_css::font_face::valid(parsed),
            _ => {}
        }
        r.sheet
    };
    commit_opt(vm, h, sheet)
}

/// A rule's wrapper, for CSSStyleDeclaration.parentRule.
pub(crate) fn rule_object(vm: &mut Vm, h: &Host, id: u64) -> Value {
    rule_value(vm, h, id)
}

// ---- adoptedStyleSheets (CSSOM §6.2.2, WebIDL §3.10.25 ObservableArray) ----

/// The ObservableArray exotic object: a Proxy over its backing list whose traps run the
/// "set an indexed value" and "delete an indexed value" algorithms through `validate` and
/// `commit` (WebIDL §3.10.25.1).
const OBSERVABLE_ARRAY: &str = r#"(function (validate, commit) {
  "use strict";
  const ReflectSet = Reflect.set, ReflectDefine = Reflect.defineProperty, ReflectDelete = Reflect.deleteProperty;
  const isIndex = (k) => typeof k === "string" && String(k >>> 0) === k && (k >>> 0) !== 4294967295;
  return function (root) {
    const backing = [];
    const setIndex = (i, v) => {
      if (i > backing.length) return false;
      validate(root, v);
      // CreateDataProperty: no setter on Array.prototype sees the backing list.
      ReflectDefine(backing, i, { value: v, writable: true, enumerable: true, configurable: true });
      commit(root, backing);
      return true;
    };
    const setLength = (v) => {
      const n = Number(v);
      if (n !== n >>> 0) throw new RangeError("Invalid array length");
      if (n > backing.length) return false;
      backing.length = n;
      commit(root, backing);
      return true;
    };
    const handler = {
      set(target, key, value) {
        if (isIndex(key)) return setIndex(key >>> 0, value);
        if (key === "length") return setLength(value);
        return ReflectSet(target, key, value);
      },
      defineProperty(target, key, desc) {
        if (isIndex(key) || key === "length") {
          if (!("value" in desc) || desc.get || desc.set) return false;
          return isIndex(key) ? setIndex(key >>> 0, desc.value) : setLength(desc.value);
        }
        return ReflectDefine(target, key, desc);
      },
      deleteProperty(target, key) {
        if (isIndex(key)) {
          const i = key >>> 0;
          if (i !== backing.length - 1) return false;
          backing.length = i;
          commit(root, backing);
          return true;
        }
        if (key === "length") return false;
        return ReflectDelete(target, key);
      },
      preventExtensions() {
        return false;
      },
    };
    const assign = (list) => {
      if ((typeof list !== "object" && typeof list !== "function") || list === null) {
        throw new TypeError("adoptedStyleSheets must be a sequence");
      }
      const items = [...list];
      for (const s of items) validate(root, s);
      backing.length = 0;
      for (let i = 0; i < items.length; i++) {
        ReflectDefine(backing, i, { value: items[i], writable: true, enumerable: true, configurable: true });
      }
      commit(root, backing);
    };
    return [new Proxy(backing, handler), backing, assign];
  };
})"#;

/// Whether `v` may be adopted by `root`: a constructed sheet of `root`'s document.
fn adoptable(vm: &mut Vm, c: NativeCall) -> R {
    let root = NodeRef::unpack(vm.to_number(&c.arg(0))? as u64);
    let v = c.arg(1);
    let h = host(vm)?;
    let id = match vm.host_data(&v) {
        Some((class, id)) if crate::class::implements(class, C::CSSStyleSheet) => id,
        _ => return vm.type_error("adoptedStyleSheets takes CSSStyleSheet objects"),
    };
    let doc = h.cssom.borrow().constructor_doc.get(&id).copied();
    if doc != Some(root.doc) {
        return throw(vm, "NotAllowedError", "only sheets constructed in this document can be adopted");
    }
    Ok(Value::Undefined)
}

/// The backing list of `root`'s adoptedStyleSheets changed.
fn adopted_changed(vm: &mut Vm, c: NativeCall) -> R {
    let root = NodeRef::unpack(vm.to_number(&c.arg(0))? as u64);
    let Value::Object(list) = c.arg(1) else { return Ok(Value::Undefined) };
    let h = host(vm)?;
    let len = vm.get(list, &bb_js::vm::PropKey::lit("length"))?;
    let len = vm.to_number(&len)? as u32;
    let mut ids = Vec::new();
    for i in 0..len {
        let v = vm.get(list, &bb_js::vm::PropKey::Index(i))?;
        if let Some((_, id)) = vm.host_data(&v) {
            ids.push(id);
        }
    }
    h.cssom.borrow_mut().adopted.insert(root, ids);
    push_adopted(vm, &h, root)?;
    Ok(Value::Undefined)
}

/// Hand the cascade `root`'s adopted sheets.
fn push_adopted(vm: &mut Vm, h: &Host, root: NodeRef) -> JsResult<()> {
    let sheets: Vec<(String, String)> = {
        let st = h.cssom.borrow();
        st.adopted
            .get(&root)
            .map(|ids| {
                ids.iter()
                    .filter(|&&id| !st.sheets[id as usize].disabled)
                    .map(|&id| {
                        let s = &st.sheets[id as usize];
                        // Relative URLs resolve against the sheet's base URL.
                        let base = s.href.as_deref().and_then(|b| bb_url::Url::parse(b).ok());
                        let text = match base {
                            Some(base) => model::absolutize_urls(&st.sheet_text(id), &|u| {
                                bb_url::Url::parse_with_base(u, Some(&base))
                                    .ok()
                                    .map(|u| u.href().to_string())
                            }),
                            None => st.sheet_text(id),
                        };
                        (text, s.media.clone())
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    with_doc_mut(vm, h, root.doc, |d| d.set_adopted_sheets(root.id, sheets))?;
    h.mark_doc_dirty(root.doc);
    Ok(())
}

/// `root`'s ObservableArray, made the first time.
fn adopted_array(vm: &mut Vm, h: &Host, root: NodeRef) -> JsResult<(ObjRef, ObjRef, ObjRef)> {
    if let Some(&a) = h.cssom.borrow().arrays.get(&root) {
        return Ok(a);
    }
    let maker = h.misc.borrow().get("observable_array").copied();
    let maker = match maker {
        Some(m) => m,
        None => {
            let f = vm.run_script_at(OBSERVABLE_ARRAY, Some("bb:observable-array.js"))?;
            let validate = bb_js::vm::realm::native(vm, "", 2, adoptable);
            let commit = bb_js::vm::realm::native(vm, "", 2, adopted_changed);
            let m = vm.call(&f, Value::Undefined, vec![Value::Object(validate), Value::Object(commit)])?;
            let Value::Object(m) = m else { return vm.type_error("adoptedStyleSheets didn't install") };
            h.misc.borrow_mut().insert("observable_array", m);
            m
        }
    };
    let made = vm.call(&Value::Object(maker), Value::Undefined, vec![Value::Number(root.pack() as f64)])?;
    let Value::Object(made) = made else { return vm.type_error("adoptedStyleSheets didn't install") };
    let mut parts = Vec::new();
    for i in 0..3 {
        match vm.get(made, &bb_js::vm::PropKey::Index(i))? {
            Value::Object(o) => parts.push(o),
            _ => return vm.type_error("adoptedStyleSheets didn't install"),
        }
    }
    let a = (parts[0], parts[1], parts[2]);
    h.cssom.borrow_mut().arrays.insert(root, a);
    Ok(a)
}

/// `adoptedStyleSheets` of a Document or ShadowRoot.
pub fn setup_adopted(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "adoptedStyleSheets",
        |vm, c| {
            let Some(n) = node_of(vm, &c.this) else { return vm.type_error("Illegal invocation") };
            let h = host(vm)?;
            Ok(Value::Object(adopted_array(vm, &h, n)?.0))
        },
        Some(|vm, c| {
            let Some(n) = node_of(vm, &c.this) else { return vm.type_error("Illegal invocation") };
            let h = host(vm)?;
            let (_, _, assign) = adopted_array(vm, &h, n)?;
            vm.call(&Value::Object(assign), Value::Undefined, vec![c.arg(0)])?;
            Ok(Value::Undefined)
        }),
    );
}

// ---- the CSS namespace ----

/// The `CSS` namespace object (CSSOM §7, CSS Conditional §8.1).
pub fn install_css_namespace(vm: &mut Vm, g: ObjRef) {
    let css = vm.new_object();
    op(vm, css, "escape", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let s = rstr(vm, &c.arg(0))?;
        Ok(js(&model::serialize_ident(&s)))
    });
    op(vm, css, "supports", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let a = rstr(vm, &c.arg(0))?;
        if c.args.len() >= 2 {
            let b = rstr(vm, &c.arg(1))?;
            return Ok(Value::Bool(bb_css::supports::supports_property(&a, &b)));
        }
        Ok(Value::Bool(bb_css::supports::supports_condition(&a)))
    });
    bb_js::vm::realm::to_string_tag(vm, css, "CSS");
    constant(vm, g, "CSS", Value::Object(css));
    if let Some(p) = vm.heap.obj_mut(g).props.get_mut(&bb_js::vm::PropKey::lit("CSS")) {
        p.configurable = true;
        p.writable = true;
    }
}

// ---- owners: document.styleSheets, LinkStyle.sheet, HTMLStyleElement.disabled ----

/// `styleSheets` of a Document or ShadowRoot.
pub fn style_sheets(vm: &mut Vm, c: NativeCall) -> R {
    let Some(n) = node_of(vm, &c.this) else { return vm.type_error("Illegal invocation") };
    let h = host(vm)?;
    Ok(list_value(vm, &h, List::Sheets(n)))
}

/// LinkStyle.sheet (CSSOM §6.2.1) of a `<style>` or `<link>`.
pub fn owner_sheet(vm: &mut Vm, c: NativeCall) -> R {
    let Some(n) = node_of(vm, &c.this) else { return vm.type_error("Illegal invocation") };
    let h = host(vm)?;
    Ok(match ensure(vm, &h, n)? {
        Some(id) => sheet_value(vm, &h, id),
        None => Value::Null,
    })
}

/// HTML §4.2.6: a style element's `disabled` is its sheet's disabled flag.
pub fn setup_style_element(vm: &mut Vm, proto: ObjRef) {
    attr(vm, proto, "sheet", owner_sheet, None);
    attr(
        vm,
        proto,
        "disabled",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::HTMLStyleElement)?;
            Ok(Value::Bool(match ensure(vm, &h, n)? {
                Some(id) => sheet_field(&h, id, |s| s.disabled),
                None => false,
            }))
        },
        Some(|vm, c| {
            let v = vm.to_boolean(&c.arg(0));
            let (h, n) = this_node(vm, &c.this, C::HTMLStyleElement)?;
            if let Some(id) = ensure(vm, &h, n)? {
                set_disabled(vm, &h, id, v)?;
            }
            Ok(Value::Undefined)
        }),
    );
}

pub fn setup(vm: &mut Vm, c: C, proto: ObjRef, ctor: ObjRef) {
    match c {
        C::StyleSheet => setup_style_sheet(vm, proto),
        C::CSSStyleSheet => setup_css_style_sheet(vm, proto),
        C::StyleSheetList => setup_sheet_list(vm, proto),
        C::CSSRuleList => setup_rule_list(vm, proto),
        C::MediaList => setup_media_list(vm, proto),
        C::CSSRule => setup_rule(vm, proto, ctor),
        C::CSSStyleRule => setup_style_rule(vm, proto),
        C::CSSGroupingRule => setup_grouping_rule(vm, proto),
        C::CSSConditionRule => setup_condition_rule(vm, proto),
        C::CSSMediaRule => attr(vm, proto, "media", rule_media, Some(rule_media_set)),
        C::CSSImportRule => setup_import_rule(vm, proto),
        C::CSSFontFaceRule | C::CSSNestedDeclarations => {
            attr(vm, proto, "style", rule_style, Some(rule_style_set))
        }
        C::CSSNamespaceRule => setup_namespace_rule(vm, proto),
        // CSS Cascade 5 §8.
        C::CSSLayerBlockRule => attr(
            vm,
            proto,
            "name",
            |vm, c| {
                let (h, id) = this_rule(vm, &c, C::CSSLayerBlockRule)?;
                Ok(js(&rule_data(&h, id, |r| r.data.layers().pop().unwrap_or_default())))
            },
            None,
        ),
        C::CSSLayerStatementRule => attr(
            vm,
            proto,
            "nameList",
            |vm, c| {
                let (h, id) = this_rule(vm, &c, C::CSSLayerStatementRule)?;
                // (The same FrozenArray each time.)
                if let Some(&list) = h.cssom.borrow().wrappers.get(&(3, id)) {
                    return Ok(Value::Object(list));
                }
                let names = rule_data(&h, id, |r| r.data.layers());
                let list = vm.new_array(names.iter().map(|n| js(n)).collect());
                vm.set_integrity(list, true)?;
                h.cssom.borrow_mut().wrappers.insert((3, id), list);
                Ok(Value::Object(list))
            },
            None,
        ),
        C::CSSKeyframesRule => setup_keyframes_rule(vm, proto),
        C::CSSPageRule => setup_page_rule(vm, proto),
        C::CSSKeyframeRule => setup_keyframe_rule(vm, proto),
        _ => {}
    }
}
