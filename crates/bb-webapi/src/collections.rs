//! Collections (DOM §4.2.10 NodeList, §4.2.10.2 HTMLCollection, §7.1 DOMTokenList) and the
//! legacy platform object hooks (WebIDL §3.9) that give them, NamedNodeMap and DOMStringMap
//! their indexed and named properties. Live collections are recomputed on each access.

use bb_dom::{Document, Namespace, NodeData, NodeId};
use bb_js::vm::heap::{NativeCall, ObjRef, Prop, Slot};
use bb_js::vm::host::HostExotic;
use bb_js::vm::object::PropDesc;
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};

use crate::class::{self, C};
use crate::exception::throw;
pub use crate::host::CollKind;
use crate::host::*;
use crate::idl::{attr, op};

/// The object for collection `kind`; `cache` = (tag, node) for [SameObject] attributes.
pub fn collection(vm: &mut Vm, h: &Host, kind: CollKind, cache: Option<(u8, u64)>) -> JsResult<Value> {
    if let Some(k) = cache {
        if let Some(o) = h.coll_cache.borrow().get(&k) {
            return Ok(Value::Object(*o));
        }
    }
    let class = match &kind {
        CollKind::ChildNodes(_) | CollKind::Static(_) | CollKind::Labels(_) | CollKind::ByName(..) => {
            C::NodeList
        }
        CollKind::Radio(..) => C::RadioNodeList,
        CollKind::All(_) => C::HTMLAllCollection,
        CollKind::FormElements(_) => C::HTMLFormControlsCollection,
        CollKind::Attributes(_) => C::NamedNodeMap,
        CollKind::ClassList(_)
        | CollKind::Blocking(_)
        | CollKind::RelList(_)
        | CollKind::HtmlFor(_)
        | CollKind::Sizes(_)
        | CollKind::Sandbox(_) => C::DOMTokenList,
        CollKind::Dataset(_) => C::DOMStringMap,
        CollKind::InlineStyle(_) | CollKind::Computed(..) | CollKind::RuleStyle(_) => C::CSSStyleDeclaration,
        CollKind::Options(_) => C::HTMLOptionsCollection,
        _ => C::HTMLCollection,
    };
    let id = {
        let mut cs = h.collections.borrow_mut();
        cs.push(kind);
        cs.len() as u64 - 1
    };
    let o = vm.new_host_object(Some(h.proto(class)), class as u32, id, true);
    if let Some(k) = cache {
        h.coll_cache.borrow_mut().insert(k, o);
    }
    Ok(Value::Object(o))
}

/// An object made once per key (cached like the collections), e.g. a control's ValidityState.
pub fn cached_object(
    vm: &mut Vm,
    h: &Host,
    key: (u8, u64),
    make: impl FnOnce(&mut Vm, &Host) -> ObjRef,
) -> JsResult<Value> {
    if let Some(o) = h.coll_cache.borrow().get(&key) {
        return Ok(Value::Object(*o));
    }
    let o = make(vm, h);
    h.coll_cache.borrow_mut().insert(key, o);
    Ok(Value::Object(o))
}

pub(crate) fn kind_of(h: &Host, id: u64) -> Option<CollKind> {
    h.collections.borrow().get(id as usize).cloned()
}

// DOM §4.2.10: a static collection is a snapshot, so reading its size or an
// indexed member does not require copying the snapshot. Resolve the NodeRef
// before calling into the VM so no collection borrow survives script execution.
fn node_count(h: &Host, kind: &CollKind) -> usize {
    match kind {
        CollKind::Static(nodes) => nodes.len(),
        _ => items(h, kind).len(),
    }
}

fn node_at(h: &Host, kind: &CollKind, index: usize) -> Option<NodeRef> {
    match kind {
        CollKind::Static(nodes) => nodes.get(index).copied(),
        _ => items(h, kind).get(index).copied(),
    }
}

/// The nodes a node-collection lists, in tree order.
pub fn items(h: &Host, kind: &CollKind) -> Vec<NodeRef> {
    let docs = h.docs.borrow();
    let doc_of = |n: &NodeRef| docs.get(n.doc as usize);
    match kind {
        CollKind::ChildNodes(n) => {
            doc_of(n).map(|d| d.children(n.id).map(|k| n.with(k)).collect()).unwrap_or_default()
        }
        CollKind::WindowNamed(name) => {
            drop(docs);
            crate::window::named_objects(h, name)
                .into_iter()
                .map(|id| NodeRef { doc: h.main(), id })
                .collect()
        }
        CollKind::Children(n) => {
            doc_of(n).map(|d| d.element_children(n.id).map(|k| n.with(k)).collect()).unwrap_or_default()
        }
        CollKind::TagName(n, q) => {
            let Some(d) = doc_of(n) else { return Vec::new() };
            let html_doc = h.doc_types.borrow().get(n.doc as usize).map(String::as_str) == Some("text/html");
            let lower = q.to_ascii_lowercase();
            descendant_elements(d, n.id)
                .filter(|&x| {
                    if q == "*" {
                        return true;
                    }
                    let Some(e) = d.element(x) else { return false };
                    let qn = match &e.prefix {
                        Some(p) => format!("{p}:{}", e.name),
                        None => e.name.clone(),
                    };
                    if html_doc && e.ns == Namespace::Html {
                        qn == lower
                    } else {
                        qn == *q
                    }
                })
                .map(|x| n.with(x))
                .collect()
        }
        CollKind::TagNameNs(n, ns, local) => {
            let Some(d) = doc_of(n) else { return Vec::new() };
            descendant_elements(d, n.id)
                .filter(|&x| {
                    let Some(e) = d.element(x) else { return false };
                    let ns_ok = match ns {
                        None => true,
                        Some(None) => e.ns == Namespace::None,
                        Some(Some(u)) => e.ns.url() == u,
                    };
                    ns_ok && (local == "*" || e.name == *local)
                })
                .map(|x| n.with(x))
                .collect()
        }
        CollKind::ClassName(n, classes) => {
            let Some(d) = doc_of(n) else { return Vec::new() };
            if classes.is_empty() {
                return Vec::new();
            }
            let quirks = d.quirks_mode == bb_dom::QuirksMode::Quirks;
            descendant_elements(d, n.id)
                .filter(|&x| {
                    let Some(e) = d.element(x) else { return false };
                    classes.iter().all(|c| {
                        e.classes().any(|ec| if quirks { ec.eq_ignore_ascii_case(c) } else { ec == c })
                    })
                })
                .map(|x| n.with(x))
                .collect()
        }
        CollKind::Static(v) => v.clone(),
        // HTML §3.1.5: HTML elements whose name attribute is identical to the argument.
        CollKind::ByName(n, name) => {
            let Some(d) = doc_of(n) else { return Vec::new() };
            descendant_elements(d, n.id)
                .filter(|&x| {
                    d.element(x).is_some_and(|e| e.ns == Namespace::Html)
                        && d.attr(x, "name") == Some(name.as_str())
                })
                .map(|x| n.with(x))
                .collect()
        }
        CollKind::All(n) => {
            let Some(d) = doc_of(n) else { return Vec::new() };
            descendant_elements(d, Document::ROOT).map(|x| n.with(x)).collect()
        }
        CollKind::AllNamed(n, name) => {
            let Some(d) = doc_of(n) else { return Vec::new() };
            descendant_elements(d, Document::ROOT)
                .filter(|&x| all_named(d, x, name))
                .map(|x| n.with(x))
                .collect()
        }
        CollKind::DocNamed(n, name) => {
            let Some(map) = doc_named_map(h, n.doc) else { return Vec::new() };
            map.get(name).map(|v| v.iter().map(|&x| n.with(x)).collect()).unwrap_or_default()
        }
        CollKind::SelectedOptions(n) => doc_of(n)
            .map(|d| {
                d.list_of_options(n.id)
                    .into_iter()
                    .filter(|&o| d.option_selectedness(o))
                    .map(|k| n.with(k))
                    .collect()
            })
            .unwrap_or_default(),
        CollKind::Options(n) => doc_of(n)
            .map(|d| d.list_of_options(n.id).into_iter().map(|k| n.with(k)).collect())
            .unwrap_or_default(),
        CollKind::FormElements(n) => doc_of(n).map(|d| form_elements(d, n.id, n)).unwrap_or_default(),
        CollKind::Radio(n, name, images) => {
            let Some(d) = doc_of(n) else { return Vec::new() };
            let named = |x: NodeId| {
                d.attr(x, "id") == Some(name.as_str()) || d.attr(x, "name") == Some(name.as_str())
            };
            if *images {
                form_images(d, n.id).into_iter().filter(|&x| named(x)).map(|x| n.with(x)).collect()
            } else {
                form_elements(d, n.id, n).into_iter().filter(|x| named(x.id)).collect()
            }
        }
        CollKind::Filtered(n, f) => {
            let Some(d) = doc_of(n) else { return Vec::new() };
            let html = |x: NodeId, name: &str| d.is_html(x, name);
            descendant_elements(d, n.id)
                .filter(|&x| match f {
                    DescFilter::Forms => html(x, "form"),
                    DescFilter::Images => html(x, "img"),
                    DescFilter::Embeds => html(x, "embed"),
                    DescFilter::Links => (html(x, "a") || html(x, "area")) && d.attr(x, "href").is_some(),
                    DescFilter::Anchors => html(x, "a") && d.attr(x, "name").is_some(),
                    DescFilter::Scripts => html(x, "script"),
                    DescFilter::Nothing => false,
                    DescFilter::Options => html(x, "option"),
                    DescFilter::Areas => html(x, "area"),
                    DescFilter::FieldsetElements => {
                        d.element(x).is_some_and(|e| {
                            e.ns == Namespace::Html && bb_dom::LISTED.contains(&e.name.as_str())
                        }) || d.is_form_associated_custom(x)
                    }
                })
                .map(|x| n.with(x))
                .collect()
        }
        CollKind::Table(n, which) => doc_of(n)
            .map(|d| crate::tables::collection_nodes(d, n.id, which).into_iter().map(|x| n.with(x)).collect())
            .unwrap_or_default(),
        CollKind::Labels(n) => {
            doc_of(n).map(|d| labels_of(d, n.id).into_iter().map(|x| n.with(x)).collect()).unwrap_or_default()
        }
        CollKind::Attributes(_)
        | CollKind::ClassList(_)
        | CollKind::Blocking(_)
        | CollKind::RelList(_)
        | CollKind::HtmlFor(_)
        | CollKind::Sizes(_)
        | CollKind::Sandbox(_)
        | CollKind::Dataset(_)
        | CollKind::InlineStyle(_)
        | CollKind::Computed(..)
        | CollKind::RuleStyle(_) => Vec::new(),
    }
}

fn descendant_elements(d: &Document, root: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    d.descendants(root).filter(move |&x| x != root && d.node(x).is_element())
}

/// The ordered set of `class` tokens (DOM §7.1 DOMTokenList, "ordered set parser").
pub fn tokens(h: &Host, n: NodeRef) -> Vec<String> {
    tokens_in(h, n, "class")
}

/// The ordered set of tokens in element `n`'s attribute `attr` (DOM §7.1).
pub fn tokens_in(h: &Host, n: NodeRef, attr: &str) -> Vec<String> {
    let docs = h.docs.borrow();
    let v = docs.get(n.doc as usize).and_then(|d| d.attr(n.id, attr)).unwrap_or("").to_string();
    let mut out: Vec<String> = Vec::new();
    for t in v.split_ascii_whitespace() {
        if !out.iter().any(|x| x == t) {
            out.push(t.to_string());
        }
    }
    out
}

/// HTMLCollection's supported property names (DOM §4.2.10.2).
/// HTML §3.1.6 a document's named elements by name, in tree order: exposed embed, form,
/// iframe, img and exposed object elements by `name`, exposed objects by `id`, and img
/// elements with a non-empty `name` by `id` (an embed or object is exposed when no object
/// encloses it). Cached until the document changes.
fn doc_named_map(h: &Host, doc: u32) -> Option<std::rc::Rc<std::collections::HashMap<String, Vec<NodeId>>>> {
    let docs = h.docs.borrow();
    let d = docs.get(doc as usize)?;
    if let Some((generation, map)) = h.doc_named.borrow().get(&doc) {
        if *generation == d.generation {
            return Some(map.clone());
        }
    }
    let mut map: std::collections::HashMap<String, Vec<NodeId>> = std::collections::HashMap::new();
    for x in d.descendants(Document::ROOT) {
        let Some(e) = d.element(x).filter(|e| e.ns == Namespace::Html) else { continue };
        let name = e.name.as_str();
        if !matches!(name, "embed" | "form" | "iframe" | "img" | "object") {
            continue;
        }
        let exposed = !matches!(name, "embed" | "object") || !d.ancestors(x).any(|a| d.is_html(a, "object"));
        if !exposed {
            continue;
        }
        let nm = e.attr("name").filter(|v| !v.is_empty());
        let mut keys: Vec<&str> = nm.into_iter().collect();
        if let Some(id) = e.attr("id").filter(|v| !v.is_empty()) {
            if name == "object" || (name == "img" && nm.is_some()) {
                keys.push(id);
            }
        }
        keys.dedup();
        for k in keys {
            map.entry(k.to_string()).or_default().push(x);
        }
    }
    let map = std::rc::Rc::new(map);
    h.doc_named.borrow_mut().insert(doc, (d.generation, map.clone()));
    Some(map)
}

/// HTML §3.1.6 Document's named getter: one iframe gives its WindowProxy, one element itself,
/// several an HTMLCollection.
fn doc_named(vm: &mut Vm, h: &Host, doc: NodeRef, name: &str) -> JsResult<Option<Value>> {
    let found: Vec<NodeId> = match doc_named_map(h, doc.doc).and_then(|m| m.get(name).cloned()) {
        Some(v) if !v.is_empty() => v,
        _ => return Ok(None),
    };
    if let [x] = found[..] {
        let is_iframe = h.docs.borrow().get(doc.doc as usize).is_some_and(|d| d.is_html(x, "iframe"));
        if is_iframe {
            if let Some(w) = crate::frames::iframe_window(vm, h, doc.with(x))? {
                return Ok(Some(w));
            }
        }
        return wrap(vm, h, doc.with(x)).map(Some);
    }
    collection(vm, h, CollKind::DocNamed(doc, name.to_string()), None).map(Some)
}

/// HTML §2.6.2.1: whether element `x` is "all"-named `name`: its id is `name`, or it is one
/// of the elements whose `name` attribute names them and that attribute is `name`.
fn all_named(d: &Document, x: NodeId, name: &str) -> bool {
    if d.attr(x, "id") == Some(name) {
        return true;
    }
    const NAMED: &[&str] = &[
        "a", "button", "embed", "form", "frame", "frameset", "iframe", "img", "input", "map", "meta",
        "object", "select", "textarea",
    ];
    d.element(x).is_some_and(|e| e.ns == Namespace::Html && NAMED.contains(&e.name.as_str()))
        && d.attr(x, "name") == Some(name)
}

/// HTML §2.6.2.1 "get the 'all'-named element(s)": null for "" or no match, the element for
/// one, an HTMLCollection of several.
fn all_named_value(vm: &mut Vm, h: &Host, doc: NodeRef, name: &str) -> JsResult<Value> {
    if name.is_empty() {
        return Ok(Value::Null);
    }
    let kind = CollKind::AllNamed(doc, name.to_string());
    let found = items(h, &kind);
    match found.len() {
        0 => Ok(Value::Null),
        1 => wrap(vm, h, found[0]),
        _ => collection(vm, h, kind, None),
    }
}

/// HTMLAllCollection item(nameOrIndex) and its legacy caller (HTML §2.6.2.1): an array index
/// gives that element, anything else the "all"-named element(s).
fn all_item(vm: &mut Vm, h: &Host, doc: NodeRef, arg: &Value) -> JsResult<Value> {
    if arg.is_undefined() {
        return Ok(Value::Null);
    }
    let s = rstr(vm, arg)?;
    if let Some(i) = s.parse::<u32>().ok().filter(|i| *i != u32::MAX && i.to_string() == s) {
        let n = items(h, &CollKind::All(doc)).get(i as usize).copied();
        return wrap_opt(vm, h, n);
    }
    all_named_value(vm, h, doc, &s)
}

/// The document of an HTMLAllCollection `this`.
fn all_this(vm: &mut Vm, c: &NativeCall) -> JsResult<(std::rc::Rc<Host>, NodeRef)> {
    match this_coll(vm, c, C::HTMLAllCollection)? {
        (h, CollKind::All(doc)) => Ok((h, doc)),
        _ => vm.type_error("Illegal invocation"),
    }
}

/// HTMLAllCollection (HTML §2.6.2): length, item, namedItem.
pub fn setup_all_collection(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "length",
        |vm, c| {
            let (h, doc) = all_this(vm, &c)?;
            Ok(Value::Number(items(&h, &CollKind::All(doc)).len() as f64))
        },
        None,
    );
    op(vm, proto, "item", 0, |vm, c| {
        let (h, doc) = all_this(vm, &c)?;
        all_item(vm, &h, doc, &c.arg(0))
    });
    op(vm, proto, "namedItem", 1, |vm, c| {
        let name = rstr(vm, &c.arg(0))?;
        let (h, doc) = all_this(vm, &c)?;
        all_named_value(vm, &h, doc, &name)
    });
}

/// `document.all` (HTML §16.3.4): the document's HTMLAllCollection, an [[IsHTMLDDA]] object
/// whose legacy caller is `item`.
pub fn document_all(vm: &mut Vm, h: &Host, doc: NodeRef) -> JsResult<Value> {
    let v = collection(vm, h, CollKind::All(doc), Some((19, doc.pack())))?;
    if let Value::Object(o) = v {
        vm.heap.obj_mut(o).html_dda = true;
        if let Some(ho) = vm.host_obj_mut(o) {
            // The legacy caller works on the collection itself, whatever `this` is.
            ho.call = Some(|vm, c| {
                let call = NativeCall {
                    callee: c.callee,
                    this: Value::Object(c.callee),
                    args: c.args,
                    new_target: None,
                };
                let (h, doc) = all_this(vm, &call)?;
                all_item(vm, &h, doc, &call.arg(0))
            });
        }
    }
    Ok(v)
}

/// HTML §4.10.3 a form's `elements`: its listed elements but image buttons, in tree order.
fn form_elements(d: &Document, form: NodeId, n: &NodeRef) -> Vec<NodeRef> {
    d.form_controls(form)
        .into_iter()
        .filter(|&x| !(d.is_html(x, "input") && d.input_type(x) == bb_dom::InputType::Image))
        .map(|x| n.with(x))
        .collect()
}

/// The img elements whose form owner is `form`, in tree order.
fn form_images(d: &Document, form: NodeId) -> Vec<NodeId> {
    d.descendants(d.tree_root(form))
        .filter(|&x| d.is_html(x, "img") && d.form_owner(x) == Some(form))
        .collect()
}

/// HTML §2.6.2.1 HTMLFormControlsCollection namedItem(name): nothing for "", the one element
/// whose id or name is `name`, or a live RadioNodeList of several.
fn controls_named(vm: &mut Vm, h: &Host, form: NodeRef, name: &str) -> JsResult<Option<Value>> {
    if name.is_empty() {
        return Ok(None);
    }
    let kind = CollKind::Radio(form, name.to_string(), false);
    let found = items(h, &kind);
    match found.len() {
        0 => Ok(None),
        1 => wrap(vm, h, found[0]).map(Some),
        _ => collection(vm, h, kind, None).map(Some),
    }
}

/// HTML §4.10.3 the form's named getter: its controls with that id or name (or else its img
/// elements), or else the past names map; one element found goes into that map.
fn form_named(vm: &mut Vm, h: &Host, form: NodeRef, name: &str) -> JsResult<Option<Value>> {
    if name.is_empty() {
        return Ok(None);
    }
    let mut kind = CollKind::Radio(form, name.to_string(), false);
    let mut found = items(h, &kind);
    if found.is_empty() {
        kind = CollKind::Radio(form, name.to_string(), true);
        found = items(h, &kind);
    }
    match found.len() {
        0 => {
            // Step 3. An entry whose element has since changed form owner is gone.
            let past =
                h.past_names.borrow().get(&form).and_then(|m| m.iter().find(|x| x.0 == name).map(|x| x.1));
            let Some(p) = past else { return Ok(None) };
            let owned = h
                .docs
                .borrow()
                .get(p.doc as usize)
                .is_some_and(|d| p.doc == form.doc && d.form_owner(p.id) == Some(form.id));
            if !owned {
                if let Some(m) = h.past_names.borrow_mut().get_mut(&form) {
                    m.retain(|x| x.1 != p);
                }
                return Ok(None);
            }
            wrap(vm, h, p).map(Some)
        }
        1 => {
            let mut map = h.past_names.borrow_mut();
            let m = map.entry(form).or_default();
            m.retain(|x| x.0 != name);
            m.push((name.to_string(), found[0]));
            drop(map);
            wrap(vm, h, found[0]).map(Some)
        }
        _ => collection(vm, h, kind, None).map(Some),
    }
}

/// HTML §4.10.3 a form's supported property names: its controls' then its img elements' ids
/// and names, then its past names, in tree order, without "" or repeats.
fn form_names(vm: &mut Vm, h: &Host, form: NodeRef) -> JsResult<Vec<(String, Value)>> {
    let mut sourced: Vec<(NodeId, u8, String)> = Vec::new();
    {
        let docs = h.docs.borrow();
        let Some(d) = docs.get(form.doc as usize) else { return Ok(Vec::new()) };
        let elements = form_elements(d, form.id, &form).into_iter().map(|x| x.id);
        for x in elements.chain(form_images(d, form.id)) {
            if let Some(id) = d.attr(x, "id") {
                sourced.push((x, 0, id.to_string()));
            }
            if let Some(nm) = d.attr(x, "name") {
                sourced.push((x, 1, nm.to_string()));
            }
        }
        if let Some(m) = h.past_names.borrow().get(&form) {
            for (name, p) in m {
                if p.doc == form.doc && d.form_owner(p.id) == Some(form.id) {
                    sourced.push((p.id, 2, name.clone()));
                }
            }
        }
        // Tree order, then id, name and past entries (a stable sort keeps the past ones by age).
        let order: std::collections::HashMap<NodeId, usize> =
            d.descendants(d.tree_root(form.id)).enumerate().map(|(i, x)| (x, i)).collect();
        sourced.sort_by_key(|(x, src, _)| (order.get(x).copied().unwrap_or(usize::MAX), *src));
    }
    let mut out: Vec<(String, Value)> = Vec::new();
    for (_, _, name) in sourced {
        if name.is_empty() || out.iter().any(|x| x.0 == name) {
            continue;
        }
        let Some(v) = form_named(vm, h, form, &name)? else { continue };
        out.push((name, v));
    }
    Ok(out)
}

/// HTMLFormControlsCollection (HTML §2.6.2.1): namedItem gives a RadioNodeList for several.
pub fn setup_form_controls_collection(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "namedItem", 1, |vm, c| {
        let name = rstr(vm, &c.arg(0))?;
        let (h, k) = this_coll(vm, &c, C::HTMLFormControlsCollection)?;
        let CollKind::FormElements(form) = k else { return vm.type_error("Illegal invocation") };
        Ok(controls_named(vm, &h, form, &name)?.unwrap_or(Value::Null))
    });
}

/// RadioNodeList (HTML §2.6.2.2): `value`, over its radio buttons.
pub fn setup_radio_node_list(vm: &mut Vm, proto: ObjRef) {
    fn radios(vm: &mut Vm, c: &NativeCall) -> JsResult<(std::rc::Rc<Host>, Vec<NodeRef>)> {
        let (h, k) = this_coll(vm, c, C::RadioNodeList)?;
        let list = {
            let docs = h.docs.borrow();
            items(&h, &k)
                .into_iter()
                .filter(|x| {
                    docs.get(x.doc as usize).is_some_and(|d| {
                        d.is_html(x.id, "input") && d.input_type(x.id) == bb_dom::InputType::Radio
                    })
                })
                .collect()
        };
        Ok((h, list))
    }
    attr(
        vm,
        proto,
        "value",
        |vm, c| {
            let (h, list) = radios(vm, &c)?;
            // The first checked radio button's value ("on" without a value attribute).
            let docs = h.docs.borrow();
            let v = list.iter().find_map(|x| {
                let d = docs.get(x.doc as usize)?;
                d.checkedness(x.id).then(|| d.attr(x.id, "value").unwrap_or("on").to_string())
            });
            Ok(js(&v.unwrap_or_default()))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, list) = radios(vm, &c)?;
            // The first radio button whose value is the new value becomes checked.
            let target = {
                let docs = h.docs.borrow();
                list.into_iter().find(|x| {
                    docs.get(x.doc as usize).is_some_and(|d| d.attr(x.id, "value").unwrap_or("on") == v)
                })
            };
            if let Some(t) = target {
                with_doc_mut(vm, &h, t.doc, |d| d.set_checkedness(t.id, true))?;
            }
            Ok(Value::Undefined)
        }),
    );
}

fn collection_names(h: &Host, nodes: &[NodeRef]) -> Vec<(String, NodeRef)> {
    let docs = h.docs.borrow();
    let mut out: Vec<(String, NodeRef)> = Vec::new();
    for n in nodes {
        let Some(e) = docs.get(n.doc as usize).and_then(|d| d.element(n.id)) else { continue };
        if let Some(id) = e.id().filter(|s| !s.is_empty()) {
            if !out.iter().any(|x| x.0 == id) {
                out.push((id.to_string(), *n));
            }
        }
        if e.ns == Namespace::Html {
            if let Some(nm) = e.attr("name").filter(|s| !s.is_empty()) {
                if !out.iter().any(|x| x.0 == nm) {
                    out.push((nm.to_string(), *n));
                }
            }
        }
    }
    out
}

fn this_coll(vm: &mut Vm, c: &NativeCall, iface: C) -> JsResult<(std::rc::Rc<Host>, CollKind)> {
    let (_, id) = this_of(vm, &c.this, iface)?;
    let h = host(vm)?;
    match kind_of(&h, id) {
        Some(k) => Ok((h, k)),
        None => vm.type_error("Illegal invocation"),
    }
}

/// Make @@iterator, forEach, entries, keys and values Array.prototype's (WebIDL §3.7.9.1).
pub(crate) fn array_iterable(vm: &mut Vm, proto: ObjRef, with_methods: bool) {
    let ap = vm.realm.array_proto;
    let values = vm.heap.obj(ap).props.get(&PropKey::lit("values")).and_then(|p| match &p.slot {
        Slot::Data(v) => Some(v.clone()),
        _ => None,
    });
    if let Some(v) = values {
        let k = PropKey::Sym(vm.realm.sym_iterator.clone());
        vm.heap.obj_mut(proto).props.insert(k, Prop::method(v));
    }
    if with_methods {
        for m in ["forEach", "entries", "keys", "values"] {
            let f = vm.heap.obj(ap).props.get(&PropKey::named(m)).and_then(|p| match &p.slot {
                Slot::Data(v) => Some(v.clone()),
                _ => None,
            });
            if let Some(f) = f {
                vm.heap.obj_mut(proto).props.insert(
                    PropKey::named(m),
                    Prop { slot: Slot::Data(f), writable: true, enumerable: true, configurable: true },
                );
            }
        }
    }
}

pub fn setup_node_list(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "length",
        |vm, c| {
            let (_, id) = this_of(vm, &c.this, C::NodeList)?;
            let h = host(vm)?;
            let collections = h.collections.borrow();
            let Some(kind) = collections.get(id as usize) else {
                return vm.type_error("Illegal invocation");
            };
            Ok(Value::Number(node_count(&h, kind) as f64))
        },
        None,
    );
    op(vm, proto, "item", 1, |vm, c| {
        let i = to_ulong(vm, &c.arg(0))?;
        let (_, id) = this_of(vm, &c.this, C::NodeList)?;
        let h = host(vm)?;
        let n = {
            let collections = h.collections.borrow();
            let Some(kind) = collections.get(id as usize) else {
                return vm.type_error("Illegal invocation");
            };
            node_at(&h, kind, i as usize)
        };
        wrap_opt(vm, &h, n)
    });
    array_iterable(vm, proto, true);
}

pub fn setup_html_collection(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "length",
        |vm, c| {
            let (h, k) = this_coll(vm, &c, C::HTMLCollection)?;
            Ok(Value::Number(items(&h, &k).len() as f64))
        },
        None,
    );
    op(vm, proto, "item", 1, |vm, c| {
        let i = to_ulong(vm, &c.arg(0))?;
        let (h, k) = this_coll(vm, &c, C::HTMLCollection)?;
        let n = items(&h, &k).get(i as usize).copied();
        wrap_opt(vm, &h, n)
    });
    op(vm, proto, "namedItem", 1, |vm, c| {
        let name = rstr(vm, &c.arg(0))?;
        let (h, k) = this_coll(vm, &c, C::HTMLCollection)?;
        if name.is_empty() {
            return Ok(Value::Null);
        }
        let list = items(&h, &k);
        let n = collection_names(&h, &list).into_iter().find(|x| x.0 == name).map(|x| x.1);
        wrap_opt(vm, &h, n)
    });
    array_iterable(vm, proto, false);
}

// ---- DOMTokenList ----

/// A DOMTokenList's element and the attribute it's over.
fn token_this(vm: &mut Vm, c: &NativeCall) -> JsResult<(std::rc::Rc<Host>, NodeRef, &'static str)> {
    match this_coll(vm, c, C::DOMTokenList)? {
        (h, CollKind::ClassList(n)) => Ok((h, n, "class")),
        (h, CollKind::Blocking(n)) => Ok((h, n, "blocking")),
        (h, CollKind::RelList(n)) => Ok((h, n, "rel")),
        (h, CollKind::HtmlFor(n)) => Ok((h, n, "for")),
        (h, CollKind::Sizes(n)) => Ok((h, n, "sizes")),
        (h, CollKind::Sandbox(n)) => Ok((h, n, "sandbox")),
        _ => vm.type_error("Illegal invocation"),
    }
}

fn set_tokens(vm: &mut Vm, h: &Host, n: NodeRef, attr: &str, toks: &[String]) -> JsResult<()> {
    let v = toks.join(" ");
    crate::mutation::set_or_remove(vm, h, n, attr, Some(&v))
}

/// DOM §7.1 "validate a token".
fn check_token(vm: &mut Vm, t: &str) -> JsResult<()> {
    if t.is_empty() {
        return throw(vm, "SyntaxError", "the token is empty");
    }
    if t.chars().any(|c| c.is_ascii_whitespace()) {
        return throw(vm, "InvalidCharacterError", "the token contains whitespace");
    }
    Ok(())
}

fn args_tokens(vm: &mut Vm, c: &NativeCall) -> JsResult<Vec<String>> {
    let mut out = Vec::new();
    for a in &c.args {
        out.push(rstr(vm, a)?);
    }
    Ok(out)
}

pub fn setup_token_list(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "length",
        |vm, c| {
            let (h, n, a) = token_this(vm, &c)?;
            Ok(Value::Number(tokens_in(&h, n, a).len() as f64))
        },
        None,
    );
    op(vm, proto, "item", 1, |vm, c| {
        let i = to_ulong(vm, &c.arg(0))?;
        let (h, n, a) = token_this(vm, &c)?;
        Ok(tokens_in(&h, n, a).get(i as usize).map_or(Value::Null, |s| js(s)))
    });
    op(vm, proto, "contains", 1, |vm, c| {
        let t = rstr(vm, &c.arg(0))?;
        let (h, n, a) = token_this(vm, &c)?;
        Ok(Value::Bool(tokens_in(&h, n, a).contains(&t)))
    });
    op(vm, proto, "add", 0, |vm, c| {
        let ts = args_tokens(vm, &c)?;
        let (h, n, a) = token_this(vm, &c)?;
        for t in &ts {
            check_token(vm, t)?;
        }
        let mut cur = tokens_in(&h, n, a);
        for t in ts {
            if !cur.contains(&t) {
                cur.push(t);
            }
        }
        set_tokens(vm, &h, n, a, &cur)?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "remove", 0, |vm, c| {
        let ts = args_tokens(vm, &c)?;
        let (h, n, a) = token_this(vm, &c)?;
        for t in &ts {
            check_token(vm, t)?;
        }
        let mut cur = tokens_in(&h, n, a);
        cur.retain(|x| !ts.contains(x));
        let has = with_doc(vm, &h, n.doc, |d| d.attr(n.id, a).is_some())?;
        if has {
            set_tokens(vm, &h, n, a, &cur)?;
        }
        Ok(Value::Undefined)
    });
    op(vm, proto, "toggle", 1, |vm, c| {
        let t = rstr(vm, &c.arg(0))?;
        let force = match c.arg(1) {
            Value::Undefined => None,
            v => Some(vm.to_boolean(&v)),
        };
        let (h, n, a) = token_this(vm, &c)?;
        check_token(vm, &t)?;
        let mut cur = tokens_in(&h, n, a);
        if cur.contains(&t) {
            if force != Some(true) {
                cur.retain(|x| *x != t);
                set_tokens(vm, &h, n, a, &cur)?;
                return Ok(Value::Bool(false));
            }
            return Ok(Value::Bool(true));
        }
        if force == Some(false) {
            return Ok(Value::Bool(false));
        }
        cur.push(t);
        set_tokens(vm, &h, n, a, &cur)?;
        Ok(Value::Bool(true))
    });
    op(vm, proto, "replace", 2, |vm, c| {
        let t = rstr(vm, &c.arg(0))?;
        let nt = rstr(vm, &c.arg(1))?;
        let (h, n, a) = token_this(vm, &c)?;
        // DOM §7.1 replace: both empty checks come before the whitespace checks.
        if t.is_empty() || nt.is_empty() {
            return throw(vm, "SyntaxError", "the token is empty");
        }
        check_token(vm, &t)?;
        check_token(vm, &nt)?;
        let cur = tokens_in(&h, n, a);
        if !cur.contains(&t) {
            return Ok(Value::Bool(false));
        }
        let mut out: Vec<String> = Vec::new();
        for x in cur {
            let v = if x == t || x == nt { nt.clone() } else { x };
            if !out.contains(&v) {
                out.push(v);
            }
        }
        set_tokens(vm, &h, n, a, &out)?;
        Ok(Value::Bool(true))
    });
    op(vm, proto, "supports", 1, |vm, c| {
        let (h, n, a) = token_this(vm, &c)?;
        // DOM §7.1 supports(): classList has no supported tokens; `blocking`'s is "render"
        // (HTML §2.6.4); relList's are the link types the element processes (HTML §4.6.6).
        if a == "class" || a == "for" {
            return vm.type_error("the token list has no supported tokens");
        }
        let t = rstr(vm, &c.arg(0))?.to_ascii_lowercase();
        if a == "blocking" {
            return Ok(Value::Bool(t == "render"));
        }
        if a == "sandbox" {
            return Ok(Value::Bool(crate::sandbox::supports(&t)));
        }
        let link = with_doc(vm, &h, n.doc, |d| d.is_html(n.id, "link"))?;
        const LINK: &[&str] = &[
            "alternate",
            "dns-prefetch",
            "expect",
            "icon",
            "manifest",
            "modulepreload",
            "next",
            "pingback",
            "preconnect",
            "prefetch",
            "preload",
            "search",
            "stylesheet",
        ];
        const HYPERLINK: &[&str] = &["noopener", "noreferrer", "opener"];
        Ok(Value::Bool(if link { LINK } else { HYPERLINK }.contains(&t.as_str())))
    });
    attr(
        vm,
        proto,
        "value",
        |vm, c| {
            let (h, n, a) = token_this(vm, &c)?;
            let v = with_doc(vm, &h, n.doc, |d| d.attr(n.id, a).unwrap_or("").to_string())?;
            Ok(js(&v))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, n, a) = token_this(vm, &c)?;
            crate::mutation::set_or_remove(vm, &h, n, a, Some(&v))?;
            Ok(Value::Undefined)
        }),
    );
    // stringifier
    op(vm, proto, "toString", 0, |vm, c| {
        let (h, n, a) = token_this(vm, &c)?;
        let v = with_doc(vm, &h, n.doc, |d| d.attr(n.id, a).unwrap_or("").to_string())?;
        Ok(js(&v))
    });
    array_iterable(vm, proto, true);
}

// ---- the legacy platform object hooks ----

pub struct Exotic;

/// Whether named property `name` is visible on `o` (WebIDL §3.9 "named property visibility
/// algorithm", without [LegacyOverrideBuiltIns]).
fn named_visible(vm: &mut Vm, o: ObjRef, k: &PropKey) -> JsResult<bool> {
    if vm.heap.obj(o).props.get(k).is_some() {
        return Ok(false);
    }
    match vm.heap.obj(o).proto {
        Some(p) => Ok(!vm.has_property(p, k)?),
        None => Ok(true),
    }
}

/// [`named_visible`], where an interface with [LegacyOverrideBuiltIns] (HTMLFormElement)
/// lets only own properties hide its names.
fn visible_named(vm: &mut Vm, o: ObjRef, c: C, k: &PropKey) -> JsResult<bool> {
    if matches!(c, C::Document | C::HTMLDocument | C::XMLDocument) && k.display() == "location" {
        return Ok(false);
    }
    if matches!(c, C::HTMLFormElement | C::Document | C::HTMLDocument | C::XMLDocument) {
        return Ok(vm.heap.obj(o).props.get(k).is_none());
    }
    named_visible(vm, o, k)
}

fn index_desc(v: Value) -> PropDesc {
    PropDesc::data(v, false, true, true)
}

impl Exotic {
    /// (indexed items, named items, named enumerable) for object `o` of `class`.
    fn indexed_len(&self, h: &Host, class: C, kind: &CollKind) -> usize {
        match class {
            C::NodeList
            | C::RadioNodeList
            | C::HTMLCollection
            | C::HTMLOptionsCollection
            | C::HTMLFormControlsCollection
            | C::HTMLAllCollection
            | C::HTMLSelectElement
            | C::HTMLFormElement => node_count(h, kind),
            C::DOMTokenList => match kind {
                CollKind::ClassList(n) => tokens(h, *n).len(),
                CollKind::Blocking(n) => tokens_in(h, *n, "blocking").len(),
                CollKind::RelList(n) => tokens_in(h, *n, "rel").len(),
                CollKind::HtmlFor(n) => tokens_in(h, *n, "for").len(),
                CollKind::Sizes(n) => tokens_in(h, *n, "sizes").len(),
                CollKind::Sandbox(n) => tokens_in(h, *n, "sandbox").len(),
                _ => 0,
            },
            C::NamedNodeMap => crate::attr::map_len(h, kind),
            C::CSSStyleDeclaration => crate::css::decl_names(h, kind).len(),
            _ => 0,
        }
    }

    fn indexed_get(
        &self,
        vm: &mut Vm,
        h: &Host,
        class: C,
        kind: &CollKind,
        i: usize,
    ) -> JsResult<Option<Value>> {
        Ok(match class {
            C::NodeList
            | C::RadioNodeList
            | C::HTMLCollection
            | C::HTMLOptionsCollection
            | C::HTMLFormControlsCollection
            | C::HTMLAllCollection
            | C::HTMLSelectElement
            | C::HTMLFormElement => match node_at(h, kind, i) {
                Some(n) => Some(wrap(vm, h, n)?),
                None => None,
            },
            C::DOMTokenList => match kind {
                CollKind::ClassList(n) => tokens(h, *n).get(i).map(|s| js(s)),
                CollKind::Blocking(n) => tokens_in(h, *n, "blocking").get(i).map(|s| js(s)),
                CollKind::RelList(n) => tokens_in(h, *n, "rel").get(i).map(|s| js(s)),
                CollKind::HtmlFor(n) => tokens_in(h, *n, "for").get(i).map(|s| js(s)),
                CollKind::Sizes(n) => tokens_in(h, *n, "sizes").get(i).map(|s| js(s)),
                CollKind::Sandbox(n) => tokens_in(h, *n, "sandbox").get(i).map(|s| js(s)),
                _ => None,
            },
            C::NamedNodeMap => crate::attr::map_item(vm, h, kind, i)?,
            C::CSSStyleDeclaration => crate::css::decl_names(h, kind).get(i).map(|s| js(s)),
            _ => None,
        })
    }

    /// The supported property names and their values.
    fn names(&self, vm: &mut Vm, h: &Host, class: C, kind: &CollKind) -> JsResult<Vec<(String, Value)>> {
        Ok(match class {
            C::HTMLFormElement => match kind {
                CollKind::FormElements(form) => form_names(vm, h, *form)?,
                _ => Vec::new(),
            },
            C::Document | C::HTMLDocument | C::XMLDocument => {
                let CollKind::DocNamed(doc, _) = kind else { return Ok(Vec::new()) };
                // Supported names in tree order of their first element.
                let mut names: Vec<(NodeId, String)> = doc_named_map(h, doc.doc)
                    .map(|m| m.iter().filter_map(|(k, v)| v.first().map(|&x| (x, k.clone()))).collect())
                    .unwrap_or_default();
                let order: std::collections::HashMap<NodeId, usize> = {
                    let docs = h.docs.borrow();
                    match docs.get(doc.doc as usize) {
                        Some(d) => d.descendants(Document::ROOT).enumerate().map(|(i, x)| (x, i)).collect(),
                        None => Default::default(),
                    }
                };
                // Tree order; of one element's names, its id comes before its name.
                let from_name = |x: NodeId, name: &str| {
                    let docs = h.docs.borrow();
                    docs.get(doc.doc as usize).is_some_and(|d| d.attr(x, "id") != Some(name))
                };
                names.sort_by_cached_key(|(x, name)| {
                    (order.get(x).copied().unwrap_or(usize::MAX), from_name(*x, name), name.clone())
                });
                let mut out = Vec::new();
                for (_, name) in names {
                    if let Some(v) = doc_named(vm, h, *doc, &name)? {
                        out.push((name, v));
                    }
                }
                out
            }
            // HTMLAllCollection's supported names: ids, and names of the elements they name.
            C::HTMLAllCollection => {
                let CollKind::All(doc) = kind else { return Ok(Vec::new()) };
                let mut names: Vec<String> = Vec::new();
                {
                    let docs = h.docs.borrow();
                    if let Some(d) = docs.get(doc.doc as usize) {
                        for x in descendant_elements(d, Document::ROOT) {
                            for v in [d.attr(x, "id"), d.attr(x, "name")].into_iter().flatten() {
                                if !v.is_empty() && all_named(d, x, v) && !names.iter().any(|n| n == v) {
                                    names.push(v.to_string());
                                }
                            }
                        }
                    }
                }
                let mut out = Vec::new();
                for name in names {
                    let v = all_named_value(vm, h, *doc, &name)?;
                    out.push((name, v));
                }
                out
            }
            C::HTMLFormControlsCollection => {
                let CollKind::FormElements(form) = kind else { return Ok(Vec::new()) };
                let list = items(h, kind);
                let mut out = Vec::new();
                for (name, _) in collection_names(h, &list) {
                    if let Some(v) = controls_named(vm, h, *form, &name)? {
                        out.push((name, v));
                    }
                }
                out
            }
            // A select has indexed properties but no named ones (HTML §4.10.7).
            C::HTMLCollection | C::HTMLOptionsCollection => {
                let list = items(h, kind);
                let mut out = Vec::new();
                for (name, n) in collection_names(h, &list) {
                    let v = wrap(vm, h, n)?;
                    out.push((name, v));
                }
                out
            }
            C::NamedNodeMap => crate::attr::map_names(vm, h, kind)?,
            C::DOMStringMap => {
                crate::html::dataset_names(h, kind).into_iter().map(|(k, v)| (k, js(&v))).collect()
            }
            _ => Vec::new(),
        })
    }
}

/// The select whose options an indexed setter (HTML §4.10.7, §2.6.3) sets: a select's own, or
/// an HTMLOptionsCollection's.
fn indexed_select(c: C, id: u64, kind: &CollKind) -> Option<NodeRef> {
    match (c, kind) {
        (C::HTMLSelectElement, _) => Some(NodeRef::unpack(id)),
        (C::HTMLOptionsCollection, CollKind::Options(n)) => Some(*n),
        _ => None,
    }
}

fn setup(vm: &mut Vm, class: u32, id: u64) -> JsResult<Option<(std::rc::Rc<Host>, C, CollKind)>> {
    let Some(c) = class::from_u32(class) else { return Ok(None) };
    let h = host(vm)?;
    if c == C::HTMLSelectElement {
        return Ok(Some((h, c, CollKind::Options(NodeRef::unpack(id)))));
    }
    if c == C::HTMLFormElement {
        return Ok(Some((h, c, CollKind::FormElements(NodeRef::unpack(id)))));
    }
    if matches!(c, C::Document | C::HTMLDocument | C::XMLDocument) {
        return Ok(Some((h, c, CollKind::DocNamed(NodeRef::unpack(id), String::new()))));
    }
    if c == C::Storage {
        // Storage's payload is its area (0 local, 1 session), not a collection.
        return Ok(Some((h, c, CollKind::Static(Vec::new()))));
    }
    let Some(k) = kind_of(&h, id) else { return Ok(None) };
    Ok(Some((h, c, k)))
}

impl HostExotic for Exotic {
    fn get_own_for_set(
        &self,
        vm: &mut Vm,
        o: ObjRef,
        class: u32,
        id: u64,
        k: &PropKey,
    ) -> JsResult<Option<PropDesc>> {
        // WebIDL §3.9.2 LegacyPlatformObjectGetOwnProperty(O, P, true):
        // ignore named properties, even for a different receiver. The VM
        // subsequently checks stored own descriptors and the prototype chain.
        let named_only = class == C::DOMStringMap as u32 || class == C::Storage as u32;
        let named_and_indexed = matches!(
            class::from_u32(class),
            Some(
                C::HTMLCollection
                    | C::HTMLOptionsCollection
                    | C::HTMLFormControlsCollection
                    | C::HTMLAllCollection
                    | C::HTMLSelectElement
                    | C::HTMLFormElement
                    | C::NamedNodeMap
                    | C::Document
                    | C::HTMLDocument
                    | C::XMLDocument
            )
        );
        if named_only || (named_and_indexed && !matches!(k, PropKey::Index(_))) {
            return Ok(None);
        }
        self.get_own(vm, o, class, id, k)
    }

    fn get_own(
        &self,
        vm: &mut Vm,
        o: ObjRef,
        class: u32,
        id: u64,
        k: &PropKey,
    ) -> JsResult<Option<PropDesc>> {
        if class == crate::window::WINDOW_PROPERTIES {
            return crate::window::properties_get_own(vm, k);
        }
        if class == C::DOMRectList as u32 || class == C::DOMStringList as u32 {
            let PropKey::Index(i) = k else { return Ok(None) };
            return Ok(crate::css::rect_list_get(vm, o, *i).map(index_desc));
        }
        if class == C::FileList as u32 {
            let PropKey::Index(index) = k else { return Ok(None) };
            return Ok(crate::file_list::at(vm, o, *index).map(index_desc));
        }
        if crate::cssom::is_list(class) {
            let PropKey::Index(index) = k else { return Ok(None) };
            return Ok(crate::cssom::list_get(vm, class, id, *index)?.map(index_desc));
        }
        if class == C::DataTransferItemList as u32 {
            let PropKey::Index(index) = k else { return Ok(None) };
            return Ok(crate::data_transfer::list_at(vm, o, *index).map(index_desc));
        }
        if class == C::NodeList as u32 || class == C::RadioNodeList as u32 {
            // NodeList has indexed properties only. Ordinary own/prototype
            // properties (including a replaced length getter) are still
            // resolved by the VM after this WebIDL §3.9.1 hook returns None.
            let PropKey::Index(index) = k else { return Ok(None) };
            let h = host(vm)?;
            let node =
                h.collections.borrow().get(id as usize).and_then(|kind| node_at(&h, kind, *index as usize));
            return node.map(|node| wrap(vm, &h, node).map(index_desc)).transpose();
        }
        if class == crate::frames::CROSS_ORIGIN_WINDOW || class == crate::frames::CROSS_ORIGIN_LOCATION {
            return crate::frames::exotic_get_own(vm, o, class, k);
        }
        let Some((h, c, kind)) = setup(vm, class, id)? else { return Ok(None) };
        if c == C::Storage {
            if matches!(k, PropKey::Sym(_)) {
                return Ok(None);
            }
            let name = k.display();
            let Some(v) = crate::storage::named(&h, id, &name) else { return Ok(None) };
            if !named_visible(vm, o, k)? {
                return Ok(None);
            }
            return Ok(Some(PropDesc::data(js(&v), true, true, true)));
        }
        if let PropKey::Index(i) = k {
            if c != C::DOMStringMap {
                return Ok(self
                    .indexed_get(vm, &h, c, &kind, *i as usize)?
                    .map(|value| PropDesc::data(value, c == C::HTMLSelectElement, true, true)));
            }
        }
        if matches!(k, PropKey::Sym(_)) {
            return Ok(None);
        }
        let name = k.display();
        // Document's named getter ([LegacyOverrideBuiltIns], enumerable names) looks up just
        // this name.
        if let (C::Document | C::HTMLDocument | C::XMLDocument, CollKind::DocNamed(doc, _)) = (c, &kind) {
            // Own properties hide the names, and `location` is [LegacyUnforgeable], an own
            // property of every Document under WebIDL §3.7.5 (defined on the prototype here).
            if vm.heap.obj(o).props.get(k).is_some() || name == "location" {
                return Ok(None);
            }
            return Ok(doc_named(vm, &h, *doc, &name)?.map(|v| PropDesc::data(v, false, true, true)));
        }
        // A form's and its controls collection's named getters look up just this name.
        if let (C::HTMLFormElement | C::HTMLFormControlsCollection, CollKind::FormElements(form)) = (c, &kind)
        {
            let found = if c == C::HTMLFormElement {
                // [LegacyOverrideBuiltIns]: only own properties hide the form's names.
                if vm.heap.obj(o).props.get(k).is_some() {
                    return Ok(None);
                }
                form_named(vm, &h, *form, &name)?
            } else {
                match controls_named(vm, &h, *form, &name)? {
                    Some(v) if named_visible(vm, o, k)? => Some(v),
                    _ => None,
                }
            };
            return Ok(found.map(|v| PropDesc::data(v, false, false, true)));
        }
        let names = self.names(vm, &h, c, &kind)?;
        let Some((_, v)) = names.into_iter().find(|x| x.0 == name) else { return Ok(None) };
        // DOMStringMap has [LegacyOverrideBuiltIns]: its names win over the prototype's.
        if c != C::DOMStringMap && !named_visible(vm, o, k)? {
            return Ok(None);
        }
        let (writable, enumerable) = match c {
            C::DOMStringMap => (true, true),
            _ => (false, false),
        };
        Ok(Some(PropDesc::data(v, writable, enumerable, true)))
    }

    fn own_keys(&self, vm: &mut Vm, o: ObjRef, class: u32, id: u64) -> JsResult<Vec<PropKey>> {
        if class == crate::window::WINDOW_PROPERTIES {
            return crate::window::properties_keys(vm);
        }
        if class == C::DOMRectList as u32 || class == C::DOMStringList as u32 {
            return Ok((0..crate::css::rect_list_len(vm, o) as u32).map(PropKey::Index).collect());
        }
        if class == C::FileList as u32 {
            return Ok((0..crate::file_list::len(vm, o) as u32).map(PropKey::Index).collect());
        }
        if crate::cssom::is_list(class) {
            return Ok((0..crate::cssom::list_len(vm, class, id)? as u32).map(PropKey::Index).collect());
        }
        if class == C::DataTransferItemList as u32 {
            return Ok((0..crate::data_transfer::list_len(vm, o) as u32).map(PropKey::Index).collect());
        }
        if class == crate::frames::CROSS_ORIGIN_WINDOW || class == crate::frames::CROSS_ORIGIN_LOCATION {
            return crate::frames::exotic_keys(vm, o, class);
        }
        let Some((h, c, kind)) = setup(vm, class, id)? else { return Ok(Vec::new()) };
        if c == C::Storage {
            let mut keys = Vec::new();
            for name in crate::storage::names(&h, id) {
                let k = PropKey::named(&name);
                if named_visible(vm, o, &k)? {
                    keys.push(k);
                }
            }
            return Ok(keys);
        }
        let mut keys: Vec<PropKey> = (0..self.indexed_len(&h, c, &kind) as u32).map(PropKey::Index).collect();
        for (name, _) in self.names(vm, &h, c, &kind)? {
            let k = PropKey::named(&name);
            if c == C::DOMStringMap || visible_named(vm, o, c, &k)? {
                keys.push(k);
            }
        }
        Ok(keys)
    }

    fn define(
        &self,
        vm: &mut Vm,
        o: ObjRef,
        class: u32,
        id: u64,
        k: &PropKey,
        d: &PropDesc,
    ) -> JsResult<Option<bool>> {
        // WebIDL §3.7.4.2: the named properties object refuses definitions.
        if class == crate::window::WINDOW_PROPERTIES {
            return Ok(Some(false));
        }
        if class == crate::frames::CROSS_ORIGIN_WINDOW || class == crate::frames::CROSS_ORIGIN_LOCATION {
            return crate::frames::exotic_refuse(vm);
        }
        if class == C::DOMRectList as u32
            || class == C::DOMStringList as u32
            || class == C::FileList as u32
            || class == C::DataTransferItemList as u32
            || crate::cssom::is_list(class)
        {
            return Ok(if matches!(k, PropKey::Index(_)) { Some(false) } else { None });
        }
        let Some((h, c, kind)) = setup(vm, class, id)? else { return Ok(None) };
        if c == C::Storage {
            return crate::storage::define(vm, &h, id, k, d);
        }
        if c == C::DOMStringMap {
            return crate::html::dataset_define(vm, &h, &kind, k, d);
        }
        if let Some(select) = indexed_select(c, id, &kind) {
            if let PropKey::Index(index) = k {
                if !d.is_data() {
                    return Ok(Some(false));
                }
                crate::forms::set_select_index(vm, &h, select, *index, &d.value.clone().unwrap_or_default())?;
                return Ok(Some(true));
            }
        }
        if matches!(k, PropKey::Index(_)) {
            // No indexed setters: indices can't be defined (WebIDL §3.9.3 step 1).
            return Ok(Some(false));
        }
        if matches!(k, PropKey::Sym(_)) {
            return Ok(None);
        }
        let name = k.display();
        let supported = self.names(vm, &h, c, &kind)?.iter().any(|x| x.0 == name);
        if supported && vm.heap.obj(o).props.get(k).is_none() {
            return Ok(Some(false));
        }
        Ok(None)
    }

    fn delete(&self, vm: &mut Vm, o: ObjRef, class: u32, id: u64, k: &PropKey) -> JsResult<Option<bool>> {
        // WebIDL §3.7.4.3.
        if class == crate::window::WINDOW_PROPERTIES {
            return Ok(Some(false));
        }
        if class == crate::frames::CROSS_ORIGIN_WINDOW || class == crate::frames::CROSS_ORIGIN_LOCATION {
            return crate::frames::exotic_refuse(vm);
        }
        if class == C::DOMRectList as u32 || class == C::DOMStringList as u32 {
            return Ok(match k {
                PropKey::Index(i) => Some(*i as usize >= crate::css::rect_list_len(vm, o)),
                _ => None,
            });
        }
        if crate::cssom::is_list(class) {
            return Ok(match k {
                PropKey::Index(index) => Some(*index as usize >= crate::cssom::list_len(vm, class, id)?),
                _ => None,
            });
        }
        if class == C::FileList as u32 {
            return Ok(match k {
                PropKey::Index(index) => Some(*index as usize >= crate::file_list::len(vm, o)),
                _ => None,
            });
        }
        if class == C::DataTransferItemList as u32 {
            return Ok(match k {
                PropKey::Index(index) => Some(*index as usize >= crate::data_transfer::list_len(vm, o)),
                _ => None,
            });
        }
        let Some((h, c, kind)) = setup(vm, class, id)? else { return Ok(None) };
        if c == C::Storage {
            return crate::storage::delete(&h, id, k);
        }
        if c == C::DOMStringMap {
            return crate::html::dataset_delete(vm, &h, &kind, k);
        }
        if let PropKey::Index(i) = k {
            return Ok(Some((*i as usize) >= self.indexed_len(&h, c, &kind)));
        }
        if matches!(k, PropKey::Sym(_)) {
            return Ok(None);
        }
        let name = k.display();
        if self.names(vm, &h, c, &kind)?.iter().any(|x| x.0 == name) && visible_named(vm, o, c, k)? {
            return Ok(Some(false));
        }
        Ok(None)
    }

    fn set(
        &self,
        vm: &mut Vm,
        _o: ObjRef,
        class: u32,
        id: u64,
        k: &PropKey,
        v: &Value,
    ) -> JsResult<Option<bool>> {
        if class == crate::frames::CROSS_ORIGIN_WINDOW || class == crate::frames::CROSS_ORIGIN_LOCATION {
            return crate::frames::exotic_set(vm, class, k);
        }
        if class == C::DOMRectList as u32
            || class == C::DOMStringList as u32
            || class == C::FileList as u32
            || class == C::DataTransferItemList as u32
            || crate::cssom::is_list(class)
        {
            // No indexed setter: indices can't be set (WebIDL §3.9.2).
            return Ok(if matches!(k, PropKey::Index(_)) { Some(false) } else { None });
        }
        let Some((h, c, kind)) = setup(vm, class, id)? else { return Ok(None) };
        if let Some(select) = indexed_select(c, id, &kind) {
            if let PropKey::Index(index) = k {
                crate::forms::set_select_index(vm, &h, select, *index, v)?;
                return Ok(Some(true));
            }
        }
        if c == C::Storage {
            if matches!(k, PropKey::Sym(_)) {
                return Ok(None);
            }
            // WebIDL §3.9.2 [[Set]]: the named setter, whatever the object or its prototype
            // chain has (which may go on hiding the item).
            let s = rstr(vm, v)?;
            crate::storage::set_item(vm, &h, id == 0, &k.display(), &s)?;
            return Ok(Some(true));
        }
        if c == C::DOMStringMap {
            if let PropKey::Str(_) = k {
                let s = rstr(vm, v)?;
                return crate::html::dataset_set(vm, &h, &kind, &k.display(), &s).map(Some);
            }
        }
        Ok(None)
    }
}

/// Whether node `id` is an element of `d` (helper for other modules).
pub fn is_element(d: &Document, id: NodeId) -> bool {
    matches!(d.node(id).data, NodeData::Element(_))
}

/// The `blocking` attribute of HTMLScriptElement, HTMLLinkElement and HTMLStyleElement
/// (HTML §2.6.4: [SameObject, PutForwards=value] DOMTokenList).
pub fn setup_blocking(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "blocking",
        |vm, c| {
            let Value::Object(o) = c.this else { return vm.type_error("Illegal invocation") };
            let h = crate::host::host(vm)?;
            let Some(n) = crate::host::node_of(vm, &Value::Object(o)) else {
                return vm.type_error("Illegal invocation");
            };
            collection(vm, &h, CollKind::Blocking(n), Some((8, n.pack())))
        },
        Some(|vm, c| {
            // [PutForwards=value]: `this` must be an element (WebIDL §3.7.6 setter step 1).
            let Value::Object(o) = c.this else { return vm.type_error("Illegal invocation") };
            if crate::host::node_of(vm, &c.this).is_none() {
                return vm.type_error("Illegal invocation");
            }
            let list = vm.get(o, &PropKey::lit("blocking"))?;
            if let Value::Object(l) = list {
                vm.set(l, PropKey::lit("value"), c.arg(0), Value::Object(l))?;
            }
            Ok(Value::Undefined)
        }),
    );
}

/// The `relList` attribute of HTMLLinkElement, HTMLAnchorElement, HTMLAreaElement and
/// HTMLFormElement (HTML §4.6.6: [SameObject, PutForwards=value] DOMTokenList over `rel`).
pub fn setup_rel_list(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "relList",
        |vm, c| {
            let Value::Object(o) = c.this else { return vm.type_error("Illegal invocation") };
            let h = crate::host::host(vm)?;
            let Some(n) = crate::host::node_of(vm, &Value::Object(o)) else {
                return vm.type_error("Illegal invocation");
            };
            collection(vm, &h, CollKind::RelList(n), Some((9, n.pack())))
        },
        Some(|vm, c| {
            // [PutForwards=value]: `this` must be an element (WebIDL §3.7.6 setter step 1).
            let Value::Object(o) = c.this else { return vm.type_error("Illegal invocation") };
            if crate::host::node_of(vm, &c.this).is_none() {
                return vm.type_error("Illegal invocation");
            }
            let list = vm.get(o, &PropKey::lit("relList"))?;
            if let Value::Object(l) = list {
                vm.set(l, PropKey::lit("value"), c.arg(0), Value::Object(l))?;
            }
            Ok(Value::Undefined)
        }),
    );
}

/// HTML §4.10.4: the label elements in `el`'s tree whose labeled control is `el`, in tree order.
pub fn labels_of(d: &bb_dom::Document, el: bb_dom::NodeId) -> Vec<bb_dom::NodeId> {
    let root = d.tree_root(el);
    d.descendants(root).filter(|&x| d.is_html(x, "label") && d.labeled_control(x) == Some(el)).collect()
}

/// A [SameObject, PutForwards=value] DOMTokenList attribute `idl` over a content attribute
/// (`relList`, `htmlFor`, ...), made by `kind` and cached under `key`.
fn token_list_attr(vm: &mut Vm, c: &NativeCall, kind: fn(NodeRef) -> CollKind, key: u8) -> JsResult<Value> {
    let Value::Object(o) = c.this else { return vm.type_error("Illegal invocation") };
    let h = crate::host::host(vm)?;
    let Some(n) = crate::host::node_of(vm, &Value::Object(o)) else {
        return vm.type_error("Illegal invocation");
    };
    collection(vm, &h, kind(n), Some((key, n.pack())))
}

fn put_forwards_value(vm: &mut Vm, c: &NativeCall, idl: &'static str) -> JsResult<Value> {
    let Value::Object(o) = c.this else { return vm.type_error("Illegal invocation") };
    if crate::host::node_of(vm, &c.this).is_none() {
        return vm.type_error("Illegal invocation");
    }
    let list = vm.get(o, &PropKey::lit(idl))?;
    if let Value::Object(l) = list {
        vm.set(l, PropKey::lit("value"), c.arg(0), Value::Object(l))?;
    }
    Ok(Value::Undefined)
}

/// HTMLOutputElement.htmlFor (HTML §4.10.12: [SameObject, PutForwards=value] over `for`).
pub fn setup_html_for(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "htmlFor",
        |vm, c| token_list_attr(vm, &c, CollKind::HtmlFor, 14),
        Some(|vm, c| put_forwards_value(vm, &c, "htmlFor")),
    );
}

/// HTMLLinkElement.sizes (HTML §4.2.4: [SameObject, PutForwards=value] over `sizes`).
pub fn setup_sizes(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "sizes",
        |vm, c| token_list_attr(vm, &c, CollKind::Sizes, 20),
        Some(|vm, c| put_forwards_value(vm, &c, "sizes")),
    );
}

/// HTMLIFrameElement.sandbox (HTML §4.8.5: [SameObject, PutForwards=value] over `sandbox`).
pub fn setup_sandbox(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "sandbox",
        |vm, c| token_list_attr(vm, &c, CollKind::Sandbox, 21),
        Some(|vm, c| put_forwards_value(vm, &c, "sandbox")),
    );
}

/// The `labels` attribute of a labelable element (HTML §4.10.4): a live NodeList of its
/// labels, the same object each time (null for a hidden input).
pub fn setup_labels(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "labels",
        |vm, c| {
            let h = crate::host::host(vm)?;
            let Some(n) = crate::host::node_of(vm, &c.this) else {
                return vm.type_error("Illegal invocation");
            };
            let hidden = with_doc(vm, &h, n.doc, |d| {
                d.is_html(n.id, "input") && d.input_type(n.id) == bb_dom::InputType::Hidden
            })?;
            if hidden {
                return Ok(Value::Null);
            }
            collection(vm, &h, CollKind::Labels(n), Some((15, n.pack())))
        },
        None,
    );
}
