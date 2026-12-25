//! Custom elements (HTML §4.13): the CustomElementRegistry (`customElements`), element
//! definitions, custom element states, reactions (§4.13.6) and upgrades (§4.13.5), and the
//! [HTMLConstructor] steps of HTML element constructors (§3.2.3).
//!
//! Reactions are queued on their elements and run when the outermost of the DOM's mutation
//! algorithms (insert, remove, replace all, adopt, attribute changes) or createElement /
//! define / upgrade returns: the [CEReactions] scope is that algorithm rather than the whole
//! API call. Elements the HTML parser creates are upgraded right after each pump of the
//! parser (between scripts) rather than constructed as each start tag is read.
//!
//! Registries (§4.13.4, DOM §4.9): the page's windows share one table of them; each window
//! has its own for `customElements` (`Host::win_reg`; the top-level window's is 0), and
//! scripts make scoped ones with `new CustomElementRegistry()`. Every element and shadow
//! root has a registry, null or one of these: a window's document's elements use its
//! window's registry and other documents' none, unless an entry in `Registry::node_reg`
//! (or `doc_reg`) says otherwise
//! (createElement's and attachShadow's options, declarative shadow roots'
//! `shadowrootcustomelementregistry`, `initialize()`, cloning and adoption).
//!
//! ElementInternals and form-associated custom elements are in `internals.rs`.

use std::collections::{HashMap, HashSet, VecDeque};

use bb_dom::{Namespace, NodeId};
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::exception::throw;
use crate::host::*;
use crate::idl::op;

type R = JsResult<Value>;

/// A custom element definition (§4.13.4).
pub struct Def {
    /// The registry it is in.
    pub registry: u32,
    pub name: String,
    pub local_name: String,
    pub ctor: ObjRef,
    pub proto: ObjRef,
    pub observed: Vec<String>,
    pub connected: Value,
    pub disconnected: Value,
    pub connected_move: Value,
    pub adopted: Value,
    pub attribute_changed: Value,
    /// `disabledFeatures` has "shadow": attachShadow() throws (§4.13.4 "disable shadow").
    pub disable_shadow: bool,
    /// `disabledFeatures` has "internals": attachInternals() throws.
    pub disable_internals: bool,
    /// `static formAssociated = true` (§4.13.7).
    pub form_associated: bool,
    /// formAssociatedCallback, formResetCallback, formDisabledCallback,
    /// formStateRestoreCallback.
    pub form_callbacks: [Value; 4],
    /// The construction stack: elements being upgraded; None is the "already constructed"
    /// marker.
    pub construction: Vec<Option<ObjRef>>,
}

/// A custom element state (DOM §4.9).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Undefined,
    Failed,
    Uncustomized,
    Custom,
}

pub enum Reaction {
    Upgrade(usize),
    Callback(Value, Vec<Value>),
}

pub struct Elem {
    pub state: State,
    pub def: Option<usize>,
    pub is: Option<String>,
    pub queue: VecDeque<Reaction>,
}

/// A node's custom element registry: None is null.
pub type RegId = Option<u32>;

/// A CustomElementRegistry (HTML §4.13.4).
#[derive(Default)]
pub struct RegInfo {
    /// "Is scoped" (made by the constructor).
    pub scoped: bool,
    /// Its object, once made.
    pub obj: Option<ObjRef>,
    /// The "element definition is running" flag.
    pub defining: bool,
    /// The when-defined promise map: (promise, resolve function) by name.
    pub when: HashMap<String, (Value, Value)>,
    /// The "scoped document set" (document indices).
    pub docs: Vec<u32>,
    /// The realm it belongs to (its window's, or the one that constructed it).
    pub realm: u32,
}

#[derive(Default)]
pub struct Registry {
    pub defs: Vec<Def>,
    /// The registries by id (0, the top-level window's, is made on first use; other windows' when they are made).
    pub regs: Vec<RegInfo>,
    /// Elements' and shadow roots' registries where they aren't their document's (by
    /// packed node).
    pub node_reg: HashMap<u64, RegId>,
    /// Elements and shadow roots whose "keep custom element registry null" is set (a
    /// declarative shadow root's is in its bb-dom ShadowRootInfo too).
    pub keep_null: HashSet<u64>,
    /// Documents' registries other than the defaults (registry 0 for the top-level window's
    /// document, null for the others; other windows' documents have entries).
    pub doc_reg: HashMap<u32, RegId>,
    /// HTML §4.13.4 the "active custom element constructor map": constructors running for
    /// createElement or an upgrade, with the registry they run for.
    pub active_ctor: Vec<(ObjRef, RegId)>,
    /// The node whose children a fragment parse will replace (a shadow root, say), when
    /// its registry is the one to parse with rather than the context element's.
    pub parse_target: Option<NodeRef>,
    /// Elements' custom element data, by packed node (absent: never looked at).
    pub elems: HashMap<u64, Elem>,
    /// The custom element reactions stack (§4.13.6): an element queue per [CEReactions]
    /// scope entered.
    pub stack: Vec<Vec<u64>>,
    /// The backup element queue, for reactions outside any scope.
    pub backup: Vec<u64>,
    /// "Defined" changes waiting for the document to be free (see `mark_defined`).
    pub pending_defined: Vec<(u64, bool)>,
    /// Elements whose upgrade constructor is running: state "precustomized" (§4.13.5 step
    /// 8.2).
    pub upgrading: Vec<u64>,
}

impl Registry {
    /// Objects to keep alive: definitions and registries of live realms, and definitions
    /// elements of live documents use.
    pub fn trace(&self, live: &crate::host::Live, out: &mut Vec<ObjRef>) {
        let push = |v: &Value, out: &mut Vec<ObjRef>| {
            if let Value::Object(o) = v {
                out.push(*o);
            }
        };
        let reg_live = |r: u32| self.regs.get(r as usize).is_none_or(|g| live.realm(g.realm));
        let used: HashSet<usize> =
            self.elems.iter().filter(|(&n, _)| live.node(n)).filter_map(|(_, e)| e.def).collect();
        for (i, d) in self.defs.iter().enumerate() {
            if !reg_live(d.registry) && !used.contains(&i) {
                continue;
            }
            out.push(d.ctor);
            out.push(d.proto);
            for v in [&d.connected, &d.disconnected, &d.connected_move, &d.adopted, &d.attribute_changed]
                .into_iter()
                .chain(d.form_callbacks.iter())
            {
                push(v, out);
            }
            out.extend(d.construction.iter().flatten());
        }
        for e in self.elems.values() {
            for r in &e.queue {
                if let Reaction::Callback(f, args) = r {
                    push(f, out);
                    for a in args {
                        push(a, out);
                    }
                }
            }
        }
        for reg in self.regs.iter().filter(|g| live.realm(g.realm)) {
            out.extend(reg.obj);
            for (p, r) in reg.when.values() {
                push(p, out);
                push(r, out);
            }
        }
        out.extend(self.active_ctor.iter().map(|(c, _)| *c));
    }

    /// Realm `realm` was freed: its registries and their definitions (which no element of
    /// a live document uses) are gone, and so are the custom element data of its documents'
    /// elements (`dead`).
    pub fn release(&mut self, realm: u32, dead: &dyn Fn(u64) -> bool) {
        let gone: Vec<u32> =
            (0..self.regs.len() as u32).filter(|&i| self.regs[i as usize].realm == realm).collect();
        for &g in &gone {
            let r = &mut self.regs[g as usize];
            r.obj = None;
            r.when.clear();
        }
        // A definition can't be looked up again: no registry has it.
        for d in self.defs.iter_mut().filter(|d| gone.contains(&d.registry)) {
            d.registry = u32::MAX;
        }
        self.elems.retain(|&n, _| !dead(n));
        self.node_reg.retain(|&n, _| !dead(n));
        self.keep_null.retain(|&n| !dead(n));
    }

    /// Registry `id`'s data (made as needed).
    pub fn reg(&mut self, id: u32) -> &mut RegInfo {
        while self.regs.len() <= id as usize {
            self.regs.push(RegInfo::default());
        }
        &mut self.regs[id as usize]
    }

    fn scoped(&self, id: u32) -> bool {
        self.regs.get(id as usize).is_some_and(|r| r.scoped)
    }
}

// ---- names ----

/// HTML §4.13.2 "valid custom element name": a valid element local name (DOM §4.9; it
/// starts with an ASCII alpha, so only ASCII whitespace, NULL, "/" and ">" are out) that
/// starts with an ASCII lower alpha, has no ASCII upper alphas, contains "-", and isn't one
/// of the reserved names.
pub fn valid_name(name: &str) -> bool {
    const RESERVED: [&str; 8] = [
        "annotation-xml",
        "color-profile",
        "font-face",
        "font-face-src",
        "font-face-uri",
        "font-face-format",
        "font-face-name",
        "missing-glyph",
    ];
    name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && name.contains('-')
        && !RESERVED.contains(&name)
        && !name.chars().any(|c| {
            c.is_ascii_uppercase() || matches!(c, '\0' | '\t' | '\n' | '\x0C' | '\r' | ' ' | '/' | '>')
        })
}

/// HTML §4.13.4 "look up a custom element definition" in `registry`.
pub fn lookup(h: &Host, registry: RegId, ns: Namespace, local: &str, is: Option<&str>) -> Option<usize> {
    let registry = registry?;
    if ns != Namespace::Html {
        return None;
    }
    let r = h.ce.borrow();
    let mut defs = r.defs.iter().enumerate().filter(|(_, d)| d.registry == registry);
    defs.clone().find(|(_, d)| d.name == local && d.local_name == local).map(|(i, _)| i).or_else(|| {
        let is = is?;
        defs.find(|(_, d)| d.name == is && d.local_name == local).map(|(i, _)| i)
    })
}

// ---- registries of nodes ----

/// A document's custom element registry (DOM §4.5): the window's for its document, null
/// for others, unless `initialize()` (or cloning) gave it one.
pub fn doc_registry(h: &Host, doc: u32) -> RegId {
    if let Some(r) = h.ce.borrow().doc_reg.get(&doc) {
        return *r;
    }
    // The top-level window's document is the node store's first; other windows' documents
    // get entries when they are made (`window_created`).
    (doc == 0).then_some(0)
}

/// A new window `h` in a shared node store gets a registry of its own for `customElements`
/// and its document.
pub fn window_created(h: &Host) {
    let mut ce = h.ce.borrow_mut();
    ce.reg(0);
    ce.regs.push(RegInfo { realm: h.frames.borrow().realm, ..Default::default() });
    let id = ce.regs.len() as u32 - 1;
    h.win_reg.set(id);
    ce.doc_reg.insert(h.main(), Some(id));
}

/// Element or shadow root `n`'s custom element registry (DOM §4.9, §4.8); `n` may be the
/// document itself.
pub fn node_registry(h: &Host, d: &bb_dom::Document, n: NodeRef) -> RegId {
    if n.id == bb_dom::Document::ROOT {
        return doc_registry(h, n.doc);
    }
    if let Some(r) = h.ce.borrow().node_reg.get(&n.pack()) {
        return *r;
    }
    if d.shadow_info(n.id).is_some_and(|i| i.keep_registry_null) {
        return None;
    }
    doc_registry(h, n.doc)
}

/// Whether element or shadow root `n`'s "keep custom element registry null" is set.
pub fn keeps_null(h: &Host, d: &bb_dom::Document, n: NodeRef) -> bool {
    h.ce.borrow().keep_null.contains(&n.pack()) || d.shadow_info(n.id).is_some_and(|i| i.keep_registry_null)
}

/// HTML §4.13.4 "look up a custom element registry" for `n`: an element's, a shadow root's
/// or a document's registry; null for other nodes.
pub fn lookup_registry(h: &Host, d: &bb_dom::Document, n: NodeRef) -> RegId {
    if n.id == bb_dom::Document::ROOT || d.element(n.id).is_some() || d.shadow_info(n.id).is_some() {
        node_registry(h, d, n)
    } else {
        None
    }
}

pub fn set_registry(h: &Host, n: NodeRef, registry: RegId) {
    h.ce.borrow_mut().node_reg.insert(n.pack(), registry);
}

/// Set `n`'s registry, keeping an entry only where it isn't the default (its document's,
/// or null for a declarative shadow root that keeps it so).
pub fn set_registry_in(h: &Host, d: &bb_dom::Document, n: NodeRef, registry: RegId) {
    let default =
        if d.shadow_info(n.id).is_some_and(|i| i.keep_registry_null) { None } else { doc_registry(h, n.doc) };
    let mut ce = h.ce.borrow_mut();
    if registry == default {
        ce.node_reg.remove(&n.pack());
    } else {
        ce.node_reg.insert(n.pack(), registry);
    }
}

/// "Is a global custom element registry": not scoped.
pub fn is_global(h: &Host, registry: RegId) -> bool {
    registry.is_some_and(|r| !h.ce.borrow().scoped(r))
}

/// A registry's "effective global custom element registry": itself when it is global (a
/// scoped registry has none).
pub fn effective_global(h: &Host, registry: RegId) -> RegId {
    registry.filter(|_| is_global(h, registry))
}

/// Registry `id`'s object (null for none).
pub fn registry_value(vm: &mut Vm, h: &Host, registry: RegId) -> R {
    let Some(id) = registry else { return Ok(Value::Null) };
    if let Some(o) = h.ce.borrow().regs.get(id as usize).and_then(|r| r.obj) {
        return Ok(Value::Object(o));
    }
    // A window's registry whose object hasn't been made yet: make it in its window's realm.
    if id == h.win_reg.get() {
        return window_registry(vm, h);
    }
    let owner = crate::frames::family(h).into_iter().find(|w| w.win_reg.get() == id);
    match owner {
        Some(w) => {
            let realm = w.frames.borrow().realm;
            vm.try_in_realm(realm, |vm| window_registry(vm, &w)).unwrap_or(Ok(Value::Null))
        }
        None => Ok(Value::Null),
    }
}

/// The registry a CustomElementRegistry object `v` is (None: not one of this window's).
pub fn registry_of(vm: &Vm, h: &Host, v: &Value) -> Option<u32> {
    let (class, id) = vm.host_data(v)?;
    if class != C::CustomElementRegistry as u32 {
        return None;
    }
    let Value::Object(o) = v else { return None };
    let mine = h.ce.borrow().regs.get(id as usize).and_then(|r| r.obj) == Some(*o);
    mine.then_some(id as u32)
}

// ---- element data ----

/// The element's custom element data, made on first use (an element whose name is a valid
/// custom element name, or that has an `is` value, starts "undefined").
fn ensure(h: &Host, d: &bb_dom::Document, n: NodeRef) {
    let mut r = h.ce.borrow_mut();
    r.elems.entry(n.pack()).or_insert_with(|| {
        let e = d.element(n.id);
        let is = e.and_then(|e| e.attr("is")).map(str::to_string);
        let custom_name = e.is_some_and(|e| e.ns == Namespace::Html && valid_name(&e.name));
        let state = if custom_name || is.is_some() { State::Undefined } else { State::Uncustomized };
        Elem { state, def: None, is, queue: VecDeque::new() }
    });
}

/// An element's `is` value.
pub fn is_value(h: &Host, n: NodeRef) -> Option<String> {
    h.ce.borrow().elems.get(&n.pack()).and_then(|e| e.is.clone())
}

/// Whether `n`'s custom element state is "precustomized": its constructor is running for an
/// upgrade.
pub fn is_precustomized(h: &Host, n: NodeRef) -> bool {
    h.ce.borrow().upgrading.contains(&n.pack())
}

pub fn state(h: &Host, n: NodeRef) -> Option<State> {
    h.ce.borrow().elems.get(&n.pack()).map(|e| e.state)
}

fn is_custom(h: &Host, n: NodeRef) -> Option<usize> {
    let r = h.ce.borrow();
    let e = r.elems.get(&n.pack())?;
    (e.state == State::Custom).then_some(e.def).flatten()
}

/// §4.13.6 "enqueue an element on the appropriate element queue" with its reaction.
fn enqueue(h: &Host, n: NodeRef, reaction: Reaction) {
    let mut r = h.ce.borrow_mut();
    let k = n.pack();
    let Some(e) = r.elems.get_mut(&k) else { return };
    e.queue.push_back(reaction);
    let q = match r.stack.last_mut() {
        Some(q) => q,
        None => &mut r.backup,
    };
    if !q.contains(&k) {
        q.push(k);
    }
}

/// §4.13.6 "enqueue a custom element callback reaction".
fn enqueue_callback(h: &Host, n: NodeRef, which: &str, args: Vec<Value>) {
    let Some(def) = is_custom(h, n) else { return };
    let f = {
        let r = h.ce.borrow();
        let d = &r.defs[def];
        match which {
            "connectedCallback" => d.connected.clone(),
            "disconnectedCallback" => d.disconnected.clone(),
            "connectedMoveCallback" => d.connected_move.clone(),
            "adoptedCallback" => d.adopted.clone(),
            "formAssociatedCallback" => d.form_callbacks[0].clone(),
            "formResetCallback" => d.form_callbacks[1].clone(),
            "formDisabledCallback" => d.form_callbacks[2].clone(),
            "formStateRestoreCallback" => d.form_callbacks[3].clone(),
            _ => {
                let name = match args.first() {
                    Some(Value::String(s)) => bb_js::vm::to_rust(s),
                    _ => String::new(),
                };
                if !d.observed.contains(&name) {
                    return;
                }
                d.attribute_changed.clone()
            }
        }
    };
    if !f.is_undefined() {
        enqueue(h, n, Reaction::Callback(f, args));
    }
}

// ---- [CEReactions] ----

pub fn enter(h: &Host) {
    h.ce.borrow_mut().stack.push(Vec::new());
}

/// Leave a [CEReactions] scope: pop its element queue and invoke its reactions.
pub fn leave(vm: &mut Vm, h: &Host) {
    selectedcontent_updates(vm, h);
    let q = h.ce.borrow_mut().stack.pop().unwrap_or_default();
    invoke(vm, h, q);
}

/// WebIDL [CEReactions]: keep parser upgrades on the API call's element queue
/// until its DOM work is complete, including when the operation throws.
pub fn with_reactions<T>(
    vm: &mut Vm,
    h: &Host,
    operation: impl FnOnce(&mut Vm) -> JsResult<T>,
) -> JsResult<T> {
    enter(h);
    let result = operation(vm);
    leave(vm, h);
    result
}

/// Invoke the reactions of the backup element queue (outside any scope).
pub fn flush(vm: &mut Vm, h: &Host) {
    let q = std::mem::take(&mut h.ce.borrow_mut().backup);
    invoke(vm, h, q);
    let pending = std::mem::take(&mut h.ce.borrow_mut().pending_defined);
    for (k, d) in pending {
        mark_defined(h, NodeRef::unpack(k), d);
    }
}

/// §4.13.6 "invoke custom element reactions" in an element queue.
fn invoke(vm: &mut Vm, h: &Host, queue: Vec<u64>) {
    for k in queue {
        loop {
            let reaction = h.ce.borrow_mut().elems.get_mut(&k).and_then(|e| e.queue.pop_front());
            let Some(reaction) = reaction else { break };
            let n = NodeRef::unpack(k);
            let r = match reaction {
                Reaction::Upgrade(def) => upgrade(vm, h, n, def),
                Reaction::Callback(f, args) => match wrap(vm, h, n) {
                    Ok(this) => vm.call(&f, this, args).map(|_| ()),
                    Err(e) => Err(e),
                },
            };
            if let Err(e) = r {
                crate::events::report_exception(vm, e);
            }
        }
    }
}

// ---- upgrades (§4.13.5) ----

/// "Try to upgrade an element": enqueue its upgrade if it has a definition now.
fn try_upgrade(h: &Host, d: &bb_dom::Document, n: NodeRef) {
    let Some(e) = d.element(n.id) else { return };
    ensure(h, d, n);
    let st = state(h, n);
    if st != Some(State::Undefined) {
        return;
    }
    // A fragment parser may already have enqueued this upgrade in the outer
    // API's reaction scope. Insertion must not enqueue it into an inner scope
    // and run its constructor before the outer operation finishes.
    if h.ce
        .borrow()
        .elems
        .get(&n.pack())
        .is_some_and(|element| element.queue.iter().any(|reaction| matches!(reaction, Reaction::Upgrade(_))))
    {
        return;
    }
    let is = h.ce.borrow().elems.get(&n.pack()).and_then(|x| x.is.clone());
    if let Some(def) = lookup(h, node_registry(h, d, n), e.ns, &e.name, is.as_deref()) {
        enqueue(h, n, Reaction::Upgrade(def));
    }
}

/// "Upgrade an element".
fn upgrade(vm: &mut Vm, h: &Host, n: NodeRef, def: usize) -> JsResult<()> {
    // Step 1.
    if !matches!(state(h, n), Some(State::Undefined | State::Uncustomized)) {
        return Ok(());
    }
    // Steps 2–3.
    {
        let mut r = h.ce.borrow_mut();
        if let Some(e) = r.elems.get_mut(&n.pack()) {
            e.def = Some(def);
            e.state = State::Failed;
        }
    }
    // Step 4: attributeChangedCallback for each attribute (state "failed" lets the
    // callbacks be queued once the definition is set, as custom).
    let (attrs, connected) = with_doc(vm, h, n.doc, |d| {
        let attrs: Vec<(String, String, Option<String>)> = d
            .element(n.id)
            .map(|e| {
                e.attrs
                    .iter()
                    .map(|a| {
                        let ns = (a.ns != Namespace::None).then(|| a.ns.url().to_string());
                        (a.name.clone(), a.value.clone(), ns)
                    })
                    .collect()
            })
            .unwrap_or_default();
        (attrs, d.is_connected(n.id))
    })?;
    set_state(h, n, State::Custom);
    for (name, value, ns) in attrs {
        let ns = ns.map_or(Value::Null, |u| js(&u));
        enqueue_callback(h, n, "attributeChangedCallback", vec![js(&name), Value::Null, js(&value), ns]);
    }
    // Step 5.
    if connected {
        enqueue_callback(h, n, "connectedCallback", Vec::new());
    }
    set_state(h, n, State::Failed);
    // Steps 6–8: construct, with the element on the construction stack.
    let el = wrap(vm, h, n)?;
    let Value::Object(eo) = el else { return Ok(()) };
    let ctor = {
        let mut r = h.ce.borrow_mut();
        r.defs[def].construction.push(Some(eo));
        r.defs[def].ctor
    };
    // Step 9.1.
    let has_shadow = with_doc(vm, h, n.doc, |d| d.shadow_root(n.id).is_some())?;
    let result = if has_shadow && h.ce.borrow().defs[def].disable_shadow {
        throw(vm, "NotSupportedError", "this custom element disables shadow roots")
    } else {
        // Steps 9–10: the constructor runs for the element's registry.
        let registry = with_doc(vm, h, n.doc, |d| node_registry(h, d, n))?;
        h.ce.borrow_mut().active_ctor.push((ctor, registry));
        h.ce.borrow_mut().upgrading.push(n.pack());
        let r = vm.construct(ctor, Vec::new(), None);
        h.ce.borrow_mut().upgrading.retain(|&k| k != n.pack());
        pop_active(h, ctor);
        r
    };
    h.ce.borrow_mut().defs[def].construction.pop();
    match result {
        Ok(Value::Object(o)) if o == eo => {
            set_state(h, n, State::Custom);
            mark_form_associated(h, n);
            // Step 11: a form-associated element's form owner is reset (its callback).
            crate::internals::forms_changed(vm, h, n.doc);
            Ok(())
        }
        Ok(_) => {
            fail(h, n);
            vm.type_error("the custom element constructor didn't return the element being upgraded")
        }
        Err(e) => {
            fail(h, n);
            Err(e)
        }
    }
}

/// The active custom element constructor map's entry for `ctor` goes back to what it was.
fn pop_active(h: &Host, ctor: ObjRef) {
    let mut ce = h.ce.borrow_mut();
    if let Some(i) = ce.active_ctor.iter().rposition(|(c, _)| *c == ctor) {
        ce.active_ctor.remove(i);
    }
}

fn set_state(h: &Host, n: NodeRef, s: State) {
    if let Some(e) = h.ce.borrow_mut().elems.get_mut(&n.pack()) {
        e.state = s;
    }
    mark_defined(h, n, matches!(s, State::Custom | State::Uncustomized));
}

/// An upgrade finished: a custom element whose definition is form-associated is now a
/// form-associated custom element (§4.13.7; not while its constructor runs).
fn mark_form_associated(h: &Host, n: NodeRef) {
    let fa = {
        let r = h.ce.borrow();
        r.elems.get(&n.pack()).and_then(|e| e.def).is_some_and(|d| r.defs[d].form_associated)
    };
    if fa {
        if let Ok(mut docs) = h.docs.try_borrow_mut() {
            if let Some(d) = docs.get_mut(n.doc as usize) {
                d.set_form_associated_custom(n.id, true);
            }
        }
    }
}

/// Whether `n`'s definition is form-associated and it is custom or being upgraded (its
/// internals' form methods work then, also in an upgrade constructor).
pub fn form_associated_def(h: &Host, n: NodeRef) -> bool {
    let r = h.ce.borrow();
    r.elems.get(&n.pack()).and_then(|e| e.def).is_some_and(|d| r.defs[d].form_associated)
        && (matches!(r.elems.get(&n.pack()).map(|e| e.state), Some(State::Custom))
            || r.upgrading.contains(&n.pack()))
}

/// Enqueue a form-associated custom element callback reaction (§4.13.7).
pub fn enqueue_form_callback(h: &Host, n: NodeRef, which: &str, args: Vec<Value>) {
    enqueue_callback(h, n, which, args);
}

/// Tell the document whether `n` is defined (for `:defined`); while the document is
/// borrowed, the change waits for the next [`flush`].
fn mark_defined(h: &Host, n: NodeRef, defined: bool) {
    match h.docs.try_borrow_mut() {
        Ok(mut docs) => {
            if let Some(d) = docs.get_mut(n.doc as usize) {
                d.set_defined(n.id, defined);
            }
        }
        Err(_) => h.ce.borrow_mut().pending_defined.push((n.pack(), defined)),
    }
}

/// An upgrade threw: no definition, no reactions (§4.13.5 step 8.1).
fn fail(h: &Host, n: NodeRef) {
    if let Some(e) = h.ce.borrow_mut().elems.get_mut(&n.pack()) {
        e.state = State::Failed;
        e.def = None;
        e.queue.clear();
    }
    mark_defined(h, n, false);
}

// ---- hooks from the DOM's algorithms ----

/// Nodes were inserted: connected custom elements get connectedCallback, others may upgrade
/// (DOM §4.2.3 "insert" step 7.7).
pub fn inserted(vm: &mut Vm, h: &Host, roots: &[NodeRef]) {
    // (Scoped registries must learn the documents their nodes are connected to before
    // anything is defined in them.)
    if h.ce.borrow().defs.is_empty() && h.ce.borrow().regs.len() < 2 && !has_custom_names(h, roots) {
        return;
    }
    for r in roots {
        let _ = with_doc(vm, h, r.doc, |d| {
            if !d.is_connected(r.id) {
                return;
            }
            // DOM §4.2.3 "insert" step 7.7: connected elements with a registry get their
            // connectedCallback or an upgrade; scoped registries learn the document.
            for x in d.shadow_including_descendants(r.id) {
                let n = r.with(x);
                let registry = node_registry(h, d, n);
                let is_element = d.element(x).is_some();
                if !is_element && d.shadow_info(x).is_none() {
                    continue;
                }
                if let Some(id) = registry.filter(|&id| h.ce.borrow().scoped(id)) {
                    let mut ce = h.ce.borrow_mut();
                    let docs = &mut ce.reg(id).docs;
                    if !docs.contains(&r.doc) {
                        docs.push(r.doc);
                    }
                }
                if !is_element {
                    continue;
                }
                // A custom element gets its connectedCallback whatever its registry (an
                // adopted one's may be null now); only an upgrade needs one.
                if is_custom(h, n).is_some() {
                    enqueue_callback(h, n, "connectedCallback", Vec::new());
                } else if registry.is_some() {
                    ensure(h, d, n);
                    try_upgrade(h, d, n);
                }
            }
        });
    }
}

/// HTML §4.10.17: the selectedcontent updates bb-dom made (it replaces a selectedcontent's
/// children with clones of the selected option's) get the reactions of the DOM steps they
/// stand for: the removed custom elements their disconnectedCallback, the clones those of
/// "clone a node" and "insert" (upgrades, connectedCallback).
pub fn selectedcontent_updates(vm: &mut Vm, h: &Host) {
    let count = h.docs.borrow().len();
    for doc in 0..count {
        let log = match h.docs.borrow_mut().get_mut(doc) {
            Some(d) => d.take_selectedcontent_log(),
            None => continue,
        };
        let doc = doc as u32;
        for u in log {
            if !h.ce.borrow().elems.is_empty() {
                let removed: Vec<NodeRef> = with_doc(vm, h, doc, |d| {
                    u.removed
                        .iter()
                        .flat_map(|&r| d.shadow_including_descendants(r))
                        .map(|x| NodeRef { doc, id: x })
                        .collect()
                })
                .unwrap_or_default();
                for n in removed {
                    if is_custom(h, n).is_some() {
                        enqueue_callback(h, n, "disconnectedCallback", Vec::new());
                    }
                }
            }
            if u.clones.is_empty() {
                continue;
            }
            let pairs: Vec<(NodeRef, NodeRef)> =
                u.clones.iter().map(|&(a, b)| (NodeRef { doc, id: a }, NodeRef { doc, id: b })).collect();
            cloned(vm, h, &pairs, None, doc);
            // The clones that are the selectedcontent's children are the inserted roots.
            let roots: Vec<NodeRef> = with_doc(vm, h, doc, |d| {
                u.clones
                    .iter()
                    .filter(|&&(_, c)| d.parent(c) == Some(u.selectedcontent))
                    .map(|&(_, c)| NodeRef { doc, id: c })
                    .collect()
            })
            .unwrap_or_default();
            inserted(vm, h, &roots);
        }
    }
}

fn has_custom_names(h: &Host, roots: &[NodeRef]) -> bool {
    !h.ce.borrow().elems.is_empty() && !roots.is_empty()
}

/// A node is about to be removed from the window's document (it is still connected): its custom
/// elements get disconnectedCallback (DOM §4.2.3 "remove" step 15).
pub fn removing(vm: &mut Vm, h: &Host, node: NodeRef) {
    if h.ce.borrow().elems.is_empty() {
        return;
    }
    let _ = with_doc(vm, h, node.doc, |d| {
        if !d.is_connected(node.id) {
            return;
        }
        for x in d.shadow_including_descendants(node.id) {
            enqueue_callback(h, node.with(x), "disconnectedCallback", Vec::new());
        }
    });
}

/// DOM §4.2.3 / HTML §4.13: connectedMoveCallback replaces the fallback pair,
/// with reactions ordered per element in shadow-including tree order.
pub fn moved(vm: &mut Vm, h: &Host, node: NodeRef) {
    let _ = with_doc(vm, h, node.doc, |doc| {
        if !doc.is_connected(node.id) {
            return;
        }
        for id in doc.shadow_including_descendants(node.id) {
            let element = node.with(id);
            let Some(definition) = is_custom(h, element) else { continue };
            let has_move = !h.ce.borrow().defs[definition].connected_move.is_undefined();
            if has_move {
                enqueue_callback(h, element, "connectedMoveCallback", vec![]);
            } else {
                enqueue_callback(h, element, "disconnectedCallback", vec![]);
                enqueue_callback(h, element, "connectedCallback", vec![]);
            }
        }
    });
}

/// An attribute changed (DOM §4.9 "handle attribute changes" step 2).
pub fn attribute_changed(
    h: &Host,
    n: NodeRef,
    ns: Namespace,
    local: &str,
    old: Option<&str>,
    new: Option<&str>,
) {
    if is_custom(h, n).is_none() {
        return;
    }
    let s = |v: Option<&str>| v.map_or(Value::Null, js);
    let ns = if ns == Namespace::None { Value::Null } else { js(ns.url()) };
    enqueue_callback(h, n, "attributeChangedCallback", vec![js(local), s(old), s(new), ns]);
}

/// Nodes moved to another document (DOM §4.5 "adopt" step 3.2): their data follows, and
/// custom elements get adoptedCallback(old document, new document).
pub fn adopted(vm: &mut Vm, h: &Host, pairs: &[(u64, u64)], old_doc: u32, new_doc: u32) {
    adopt_registries(vm, h, pairs, new_doc);
    let mut moved = Vec::new();
    {
        let mut r = h.ce.borrow_mut();
        for &(o, n) in pairs {
            if let Some(e) = r.elems.remove(&o) {
                if e.state == State::Custom {
                    moved.push(n);
                }
                r.elems.insert(n, e);
            }
            let Registry { stack, backup, .. } = &mut *r;
            for k in stack.iter_mut().flatten().chain(backup.iter_mut()) {
                if *k == o {
                    *k = n;
                }
            }
        }
    }
    if moved.is_empty() {
        return;
    }
    let root = bb_dom::Document::ROOT;
    let (Ok(od), Ok(nd)) =
        (wrap(vm, h, NodeRef { doc: old_doc, id: root }), wrap(vm, h, NodeRef { doc: new_doc, id: root }))
    else {
        return;
    };
    for n in moved {
        enqueue_callback(h, NodeRef::unpack(n), "adoptedCallback", vec![od.clone(), nd.clone()]);
    }
}

/// DOM §4.5 "adopt" step 3: registries follow the nodes to their copies, and those that
/// were null (not kept so) or global become the new document's (an element in the
/// adopted tree takes its parent's).
fn adopt_registries(vm: &mut Vm, h: &Host, pairs: &[(u64, u64)], new_doc: u32) {
    {
        let mut r = h.ce.borrow_mut();
        for &(o, n) in pairs {
            if let Some(reg) = r.node_reg.remove(&o) {
                r.node_reg.insert(n, reg);
            }
            if r.keep_null.remove(&o) {
                r.keep_null.insert(n);
            }
        }
    }
    let doc_reg = doc_registry(h, new_doc);
    let _ = with_doc(vm, h, new_doc, |d| {
        for &(o, n) in pairs {
            let n = NodeRef::unpack(n);
            let is_element = d.element(n.id).is_some();
            if !is_element && d.shadow_info(n.id).is_none() {
                continue;
            }
            // The copy's registry is still the original's (its entry moved; otherwise the
            // old document's default).
            let old = NodeRef::unpack(o);
            let entry = h.ce.borrow().node_reg.get(&n.pack()).copied();
            let registry = match entry {
                Some(r) => r,
                None if d.shadow_info(n.id).is_some_and(|i| i.keep_registry_null) => None,
                None => doc_registry(h, old.doc),
            };
            let keep = keeps_null(h, d, n);
            if !((registry.is_none() && !keep) || is_global(h, registry)) {
                set_registry_in(h, d, n, registry);
                continue;
            }
            let base = if !is_element {
                doc_reg
            } else {
                match d.parent(n.id) {
                    Some(p)
                        if registry.is_none()
                            && !(matches!(d.node(p).data, bb_dom::NodeData::DocumentFragment)
                                && d.shadow_info(p).is_none()) =>
                    {
                        lookup_registry(h, d, n.with(p))
                    }
                    _ => doc_reg,
                }
            };
            set_registry_in(h, d, n, effective_global(h, base));
        }
    });
}

/// DOM §4.5 "clone a node" for the pairs (original, copy) of a clone, in tree order (the
/// first is the clone's root): each copy's registry is the original's, or `fallback` for
/// one that was null without being kept so (but not under a kept-null element, in a cloned
/// shadow tree or in template contents); a global one becomes the global registry of
/// `doc`'s registry, the copies' document. Copies get their originals' `is` values, and
/// defined ones an upgrade reaction.
pub fn cloned(vm: &mut Vm, h: &Host, pairs: &[(NodeRef, NodeRef)], fallback: RegId, doc: u32) {
    let Some(&(root, _)) = pairs.first() else { return };
    let doc_global = effective_global(h, doc_registry(h, doc));
    let _ = with_doc(vm, h, root.doc, |d| {
        // The fallback for an original's copy: the clone's own, unless something between
        // the original and the clone's root says null.
        let fallback_for = |src: NodeRef| -> RegId {
            let mut cur = src.id;
            loop {
                if cur == root.id {
                    return fallback;
                }
                let p = d.parent(cur)?;
                if d.element(p).is_some()
                    && node_registry(h, d, src.with(p)).is_none()
                    && keeps_null(h, d, src.with(p))
                {
                    return None;
                }
                cur = p;
            }
        };
        for &(src, copy) in pairs {
            let element = d.element(src.id);
            let shadow = d.shadow_info(src.id).is_some();
            if element.is_none() && !shadow {
                continue;
            }
            let mut registry = node_registry(h, d, src);
            if element.is_some() && registry.is_none() && !keeps_null(h, d, src) {
                registry = fallback_for(src);
            }
            if is_global(h, registry) {
                registry = doc_global;
            }
            set_registry_in(h, d, copy, registry);
            if h.ce.borrow().keep_null.contains(&src.pack()) {
                h.ce.borrow_mut().keep_null.insert(copy.pack());
            }
            let Some(e) = element else { continue };
            let is = h.ce.borrow().elems.get(&src.pack()).and_then(|x| x.is.clone());
            let custom = e.ns == Namespace::Html && valid_name(&e.name);
            if !custom && is.is_none() {
                continue;
            }
            h.ce.borrow_mut().elems.insert(
                copy.pack(),
                Elem { state: State::Undefined, def: None, is: is.clone(), queue: VecDeque::new() },
            );
            if let Some(def) = lookup(h, registry, e.ns, &e.name, is.as_deref()) {
                enqueue(h, copy, Reaction::Upgrade(def));
            }
        }
    });
}

/// HTML §13.2.6.1 "create an element for a token" steps 5, 15–16 and 23, for an element
/// the parser made: an element with a `customelementregistry` attribute keeps a null
/// registry; others take their parent's (`top` for children of `top_parent`). Template
/// contents keep their document's (they are in the document's arena here, not an inert
/// document of their own).
fn parser_registry(h: &Host, d: &bb_dom::Document, n: NodeRef, top_parent: Option<(NodeId, RegId)>) {
    let Some(e) = d.element(n.id) else { return };
    if e.ns == Namespace::Html && e.attr("customelementregistry").is_some() {
        set_registry_in(h, d, n, None);
        h.ce.borrow_mut().keep_null.insert(n.pack());
        return;
    }
    let Some(p) = d.parent(n.id) else { return };
    let registry = match top_parent {
        Some((tp, registry)) if tp == p => registry,
        _ if matches!(d.node(p).data, bb_dom::NodeData::DocumentFragment) && d.shadow_info(p).is_none() => {
            return
        }
        _ => lookup_registry(h, d, n.with(p)),
    };
    set_registry_in(h, d, n, registry);
}

/// Elements the HTML parser created (arena indices from `before`) get their registries and
/// data, and are upgraded if defined (HTML §13.2.6.1 "create an element for a token",
/// approximated).
pub fn parsed(vm: &mut Vm, h: &Host, doc: u32, before: usize) {
    let _ = with_doc(vm, h, doc, |d| {
        for i in before..d.len() {
            parser_registry(h, d, NodeRef { doc, id: NodeId(i as u32) }, None);
        }
    });
    if h.ce.borrow().defs.is_empty() {
        // Record `is` values and states lazily later; nothing to upgrade now.
        return;
    }
    enter(h);
    let _ = with_doc(vm, h, doc, |d| {
        for i in before..d.len() {
            let n = NodeRef { doc, id: NodeId(i as u32) };
            if d.element(n.id).is_some() && d.is_connected(n.id) {
                ensure(h, d, n);
                try_upgrade(h, d, n);
            }
        }
    });
    leave(vm, h);
}

/// HTML §13.2.6.1 / §13.4: fragment parsing for `context` (an element or shadow root)
/// creates elements with the context's registry (a node with a scoped registry uses it to
/// parse, HTML §4.13.1), and asynchronous custom-element creation enqueues upgrades even
/// for disconnected elements. Template contents are not shadow-including descendants and
/// remain inert.
pub fn fragment_parsed(vm: &mut Vm, h: &Host, fragment: NodeRef, context: NodeRef) -> JsResult<()> {
    let target = h.ce.borrow().parse_target.unwrap_or(context);
    let registry = with_doc(vm, h, target.doc, |d| lookup_registry(h, d, target))?;
    with_doc(vm, h, fragment.doc, |document| {
        for id in document.shadow_including_descendants(fragment.id) {
            parser_registry(h, document, fragment.with(id), Some((fragment.id, registry)));
        }
    })?;
    if h.ce.borrow().defs.is_empty() {
        return Ok(());
    }
    with_doc(vm, h, fragment.doc, |document| {
        for id in document.shadow_including_descendants(fragment.id) {
            if document.element(id).is_some() {
                try_upgrade(h, document, fragment.with(id));
            }
        }
    })
}

// ---- document.createElement (DOM §4.9 "create an element", synchronous custom elements) ----

/// createElement's custom element steps with `registry`: Some(element) when a definition
/// made it, else None (the caller creates a plain element and records its state and
/// registry with `created`).
pub fn create(
    vm: &mut Vm,
    h: &Host,
    doc: u32,
    local: &str,
    is: Option<&str>,
    registry: RegId,
) -> JsResult<Option<Value>> {
    let Some(def) = lookup(h, registry, Namespace::Html, local, is) else { return Ok(None) };
    let (autonomous, ctor) = {
        let r = h.ce.borrow();
        (r.defs[def].name == r.defs[def].local_name, r.defs[def].ctor)
    };
    if autonomous {
        // Step 6.1: construct it; the result must be a fresh element of this document. If
        // any of this throws, the exception is reported and the element is an
        // HTMLUnknownElement in the "failed" state.
        // Steps 6.1.2–6.1.3: the constructor runs for this registry.
        h.ce.borrow_mut().active_ctor.push((ctor, registry));
        let made = (|| -> JsResult<Value> {
            let v = vm.construct(ctor, Vec::new(), None)?;
            let Some(n) = node_of(vm, &v) else {
                return vm.type_error("the custom element constructor didn't return an element");
            };
            let ok = with_doc(vm, h, n.doc, |d| {
                let e = d.element(n.id);
                n.doc == doc
                    && e.is_some_and(|e| e.attrs.is_empty() && e.name == local && e.ns == Namespace::Html)
                    && d.first_child(n.id).is_none()
                    && d.parent(n.id).is_none()
            })?;
            if !ok {
                return throw(
                    vm,
                    "NotSupportedError",
                    "the custom element constructor returned an unsuitable element",
                );
            }
            Ok(v)
        })();
        pop_active(h, ctor);
        let e = match made {
            Ok(v) => {
                // Step 6.1.4.11 (the constructor made it with this registry already).
                if let Some(n) = node_of(vm, &v) {
                    with_doc(vm, h, n.doc, |d| set_registry_in(h, d, n, registry))?;
                }
                return Ok(Some(v));
            }
            Err(e) => e,
        };
        if vm.terminated {
            return Err(e);
        }
        crate::events::report_exception(vm, e);
        let id = with_doc_mut(vm, h, doc, |d| d.create_element(Namespace::Html, local, Vec::new()))?;
        let n = NodeRef { doc, id };
        with_doc(vm, h, doc, |d| set_registry_in(h, d, n, registry))?;
        h.ce.borrow_mut()
            .elems
            .insert(n.pack(), Elem { state: State::Failed, def: None, is: None, queue: VecDeque::new() });
        mark_defined(h, n, false);
        let w = wrap(vm, h, n)?;
        if let Value::Object(o) = w {
            vm.heap.obj_mut(o).proto = Some(h.proto(C::HTMLUnknownElement));
        }
        return Ok(Some(w));
    }
    // A customized built-in element: created, then upgraded synchronously (step 5).
    let id = with_doc_mut(vm, h, doc, |d| d.create_element(Namespace::Html, local, Vec::new()))?;
    let n = NodeRef { doc, id };
    with_doc(vm, h, doc, |d| set_registry_in(h, d, n, registry))?;
    h.ce.borrow_mut().elems.insert(
        n.pack(),
        Elem { state: State::Undefined, def: None, is: is.map(str::to_string), queue: VecDeque::new() },
    );
    record_is(h, n, is);
    let w = wrap(vm, h, n)?;
    if let Err(e) = upgrade(vm, h, n, def) {
        crate::events::report_exception(vm, e);
    }
    Ok(Some(w))
}

/// Record element `n`'s `is` value in its document too (for serialization).
fn record_is(h: &Host, n: NodeRef, is: Option<&str>) {
    let Some(is) = is else { return };
    if let Ok(mut docs) = h.docs.try_borrow_mut() {
        if let Some(d) = docs.get_mut(n.doc as usize) {
            d.set_is_value(n.id, is);
        }
    }
}

/// Record a created element's registry, state and `is` value (no definition applied).
pub fn created(h: &Host, n: NodeRef, local: &str, is: Option<&str>, registry: RegId) {
    if let Ok(docs) = h.docs.try_borrow() {
        if let Some(d) = docs.get(n.doc as usize) {
            set_registry_in(h, d, n, registry);
        }
    }
    record_is(h, n, is);
    let custom = valid_name(local) || is.is_some();
    if !custom && h.ce.borrow().elems.is_empty() {
        return;
    }
    h.ce.borrow_mut().elems.insert(
        n.pack(),
        Elem {
            state: if custom { State::Undefined } else { State::Uncustomized },
            def: None,
            is: is.map(str::to_string),
            queue: VecDeque::new(),
        },
    );
    if is.is_some() {
        mark_defined(h, n, false);
    }
}

// ---- [HTMLConstructor] (HTML §3.2.3) ----

pub fn html_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("Illegal constructor") };
    let h = host(vm)?;
    // Step 2: `new HTMLElement()` itself.
    if nt == c.callee {
        return vm.type_error("Illegal constructor");
    }
    // Steps 3–4: the registry is the one the constructor runs for (createElement, an
    // upgrade), else the window's; the definition is its for NewTarget.
    let registry = {
        let ce = h.ce.borrow();
        ce.active_ctor.iter().rev().find(|(c, _)| *c == nt).map_or(Some(h.win_reg.get()), |(_, r)| *r)
    };
    let def = registry.and_then(|r| h.ce.borrow().defs.iter().position(|d| d.ctor == nt && d.registry == r));
    let Some(def) = def else {
        return vm.type_error("Illegal constructor: no custom element is defined with it");
    };
    let (name, local) = {
        let r = h.ce.borrow();
        (r.defs[def].name.clone(), r.defs[def].local_name.clone())
    };
    // Steps 4–5: the interface must match.
    let class = if name == local { C::HTMLElement } else { crate::class::html_class(&local) };
    if c.callee != h.ctor(class) {
        return vm.type_error("Illegal constructor: wrong interface for this custom element");
    }
    // Step 6.
    let proto = match vm.get(nt, &PropKey::lit("prototype"))? {
        Value::Object(p) => p,
        _ => h.proto(class),
    };
    // Step 7: a new element.
    let top = h.ce.borrow().defs[def].construction.last().copied();
    let Some(top) = top else {
        let id = with_doc_mut(vm, &h, h.main(), |d| d.create_element(Namespace::Html, &local, Vec::new()))?;
        let n = NodeRef { doc: h.main(), id };
        with_doc(vm, &h, h.main(), |d| set_registry_in(&h, d, n, registry))?;
        h.ce.borrow_mut().elems.insert(
            n.pack(),
            Elem {
                state: State::Custom,
                def: Some(def),
                is: (name != local).then(|| name.clone()),
                queue: VecDeque::new(),
            },
        );
        mark_defined(&h, n, true);
        if h.ce.borrow().defs[def].form_associated {
            with_doc_mut(vm, &h, h.main(), |d| d.set_form_associated_custom(id, true))?;
        }
        let w = wrap(vm, &h, n)?;
        if let Value::Object(o) = w {
            vm.heap.obj_mut(o).proto = Some(proto);
        }
        return Ok(w);
    };
    // Steps 9–14: the element being upgraded.
    let Some(el) = top else { return vm.type_error("this custom element is already constructed") };
    vm.heap.obj_mut(el).proto = Some(proto);
    if let Some(slot) = h.ce.borrow_mut().defs[def].construction.last_mut() {
        *slot = None;
    }
    Ok(Value::Object(el))
}

// ---- CustomElementRegistry (§4.13.4) ----

fn callback(vm: &mut Vm, proto: ObjRef, name: &str) -> R {
    let v = vm.get(proto, &PropKey::named(name))?;
    if !v.is_undefined() && !vm.is_callable(&v) {
        return vm.type_error(&format!("{name} must be a function"));
    }
    Ok(v)
}

/// `this` CustomElementRegistry's id.
fn this_registry(vm: &mut Vm, c: &NativeCall) -> JsResult<(std::rc::Rc<Host>, u32)> {
    let (_, id) = this_of(vm, &c.this, C::CustomElementRegistry)?;
    Ok((host(vm)?, id as u32))
}

fn define(vm: &mut Vm, c: NativeCall) -> R {
    let (h, reg) = this_registry(vm, &c)?;
    let scoped = h.ce.borrow().scoped(reg);
    let name = rstr(vm, &c.arg(0))?;
    let ctor = c.arg(1);
    // Step 1.
    let Value::Object(ctor_o) = ctor else { return vm.type_error("the constructor must be a constructor") };
    if !vm.is_constructor(&ctor) {
        return vm.type_error("the constructor must be a constructor");
    }
    // Steps 2–4.
    if !valid_name(&name) {
        return throw(vm, "SyntaxError", &format!("'{name}' is not a valid custom element name"));
    }
    {
        let r = h.ce.borrow();
        if r.defs.iter().any(|d| d.registry == reg && d.name == name) {
            return throw(vm, "NotSupportedError", &format!("'{name}' is already defined"));
        }
        if r.defs.iter().any(|d| d.registry == reg && d.ctor == ctor_o) {
            return throw(vm, "NotSupportedError", "this constructor is already defined");
        }
    }
    // Steps 5–7: extends.
    let mut local = name.clone();
    let ext = dict_get(vm, &c.arg(2), "extends")?;
    if !ext.is_undefined() {
        let e = rstr(vm, &ext)?;
        if scoped {
            return throw(
                vm,
                "NotSupportedError",
                "a scoped registry can't define customized built-in elements",
            );
        }
        if valid_name(&e) {
            return throw(vm, "NotSupportedError", "a custom element can't extend another custom element");
        }
        if crate::class::html_class(&e) == C::HTMLUnknownElement {
            return throw(vm, "NotSupportedError", &format!("'{e}' is not an HTML element"));
        }
        local = e;
    }
    // Steps 8–9.
    if h.ce.borrow_mut().reg(reg).defining {
        return throw(vm, "NotSupportedError", "a custom element is already being defined");
    }
    h.ce.borrow_mut().reg(reg).defining = true;
    let r = (|| -> JsResult<(ObjRef, [Value; 5], Vec<String>, [bool; 3], [Value; 4])> {
        // Step 14.1–14.2.
        let Value::Object(proto) = vm.get(ctor_o, &PropKey::lit("prototype"))? else {
            return vm.type_error("the constructor's prototype must be an object");
        };
        let cbs = [
            callback(vm, proto, "connectedCallback")?,
            callback(vm, proto, "disconnectedCallback")?,
            callback(vm, proto, "connectedMoveCallback")?,
            callback(vm, proto, "adoptedCallback")?,
            callback(vm, proto, "attributeChangedCallback")?,
        ];
        let mut observed = Vec::new();
        if !cbs[4].is_undefined() {
            let v = vm.get(ctor_o, &PropKey::lit("observedAttributes"))?;
            if !v.is_undefined() {
                for x in vm.iterate_to_vec(&v)? {
                    observed.push(rstr(vm, &x)?);
                }
            }
        }
        // Steps 14.5–14.7: disabledFeatures.
        let (mut disable_shadow, mut disable_internals) = (false, false);
        let v = vm.get(ctor_o, &PropKey::lit("disabledFeatures"))?;
        if !v.is_undefined() {
            for x in vm.iterate_to_vec(&v)? {
                match rstr(vm, &x)?.as_str() {
                    "shadow" => disable_shadow = true,
                    "internals" => disable_internals = true,
                    _ => {}
                }
            }
        }
        // Steps 14.8–14.9: formAssociated, and then the form callbacks.
        let v = vm.get(ctor_o, &PropKey::lit("formAssociated"))?;
        let form_associated = vm.to_boolean(&v);
        let mut form_cbs = [Value::Undefined, Value::Undefined, Value::Undefined, Value::Undefined];
        if form_associated {
            for (i, name) in [
                "formAssociatedCallback",
                "formResetCallback",
                "formDisabledCallback",
                "formStateRestoreCallback",
            ]
            .into_iter()
            .enumerate()
            {
                form_cbs[i] = callback(vm, proto, name)?;
            }
        }
        Ok((proto, cbs, observed, [disable_shadow, disable_internals, form_associated], form_cbs))
    })();
    h.ce.borrow_mut().reg(reg).defining = false;
    let (
        proto,
        [connected, disconnected, connected_move, adopted, attribute_changed],
        observed,
        [disable_shadow, disable_internals, form_associated],
        form_callbacks,
    ) = r?;
    // Steps 15–16.
    let def = {
        let mut r = h.ce.borrow_mut();
        r.defs.push(Def {
            registry: reg,
            name: name.clone(),
            local_name: local.clone(),
            ctor: ctor_o,
            proto,
            observed,
            connected,
            disconnected,
            connected_move,
            adopted,
            attribute_changed,
            disable_shadow,
            disable_internals,
            form_associated,
            form_callbacks,
            construction: Vec::new(),
        });
        r.defs.len() - 1
    };
    // Steps 17–18: "upgrade particular elements within a document": the documents of a
    // scoped registry's scoped document set, or the window's document; the elements there
    // whose registry this is, in shadow-including tree order.
    let docs = if scoped {
        h.ce.borrow_mut().reg(reg).docs.clone()
    } else {
        // A window that went away (or whose Window a new document reused, HTML §7.5.1)
        // has no document of this registry's to upgrade in.
        let owner = crate::frames::family(&h).into_iter().find(|w| w.win_reg.get() == reg);
        owner.map(|w| w.main()).into_iter().collect()
    };
    enter(&h);
    for doc in docs {
        let _ = with_doc(vm, &h, doc, |d| {
            for x in d.shadow_including_descendants(bb_dom::Document::ROOT) {
                let Some(e) = d.element(x) else { continue };
                if e.ns != Namespace::Html || e.name != local {
                    continue;
                }
                let n = NodeRef { doc, id: x };
                if node_registry(&h, d, n) != Some(reg) {
                    continue;
                }
                ensure(&h, d, n);
                let is = h.ce.borrow().elems.get(&n.pack()).and_then(|x| x.is.clone());
                let matches = if name == local { true } else { is.as_deref() == Some(name.as_str()) };
                if matches && state(&h, n) == Some(State::Undefined) {
                    enqueue(&h, n, Reaction::Upgrade(def));
                }
            }
        });
    }
    leave(vm, &h);
    // Step 19: resolve whenDefined.
    let waiting = h.ce.borrow_mut().reg(reg).when.remove(&name);
    if let Some((_, resolve)) = waiting {
        vm.call(&resolve, Value::Undefined, vec![ctor])?;
    }
    Ok(Value::Undefined)
}

pub fn setup_registry(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "define", 2, define);
    op(vm, proto, "get", 1, |vm, c| {
        let name = rstr(vm, &c.arg(0))?;
        let (h, reg) = this_registry(vm, &c)?;
        let r = h.ce.borrow();
        let found = r.defs.iter().find(|d| d.registry == reg && d.name == name);
        Ok(found.map_or(Value::Undefined, |d| Value::Object(d.ctor)))
    });
    op(vm, proto, "getName", 1, |vm, c| {
        let (h, reg) = this_registry(vm, &c)?;
        let Value::Object(o) = c.arg(0) else {
            return vm.type_error("getName needs a constructor");
        };
        let r = h.ce.borrow();
        Ok(r.defs.iter().find(|d| d.registry == reg && d.ctor == o).map_or(Value::Null, |d| js(&d.name)))
    });
    op(vm, proto, "whenDefined", 1, |vm, c| {
        let Ok((h, reg)) = this_registry(vm, &c) else {
            return crate::idl::rejected_this(vm, "CustomElementRegistry");
        };
        let name = rstr(vm, &c.arg(0))?;
        let p = vm.new_promise(None);
        let (res, rej) = vm.create_resolving_functions(p);
        if !valid_name(&name) {
            let e = crate::exception::make(
                vm,
                "SyntaxError",
                &format!("'{name}' is not a valid custom element name"),
            );
            vm.call(&rej, Value::Undefined, vec![e])?;
            return Ok(Value::Object(p));
        }
        let defined = h.ce.borrow().defs.iter().find(|d| d.registry == reg && d.name == name).map(|d| d.ctor);
        if let Some(ctor) = defined {
            vm.call(&res, Value::Undefined, vec![Value::Object(ctor)])?;
            return Ok(Value::Object(p));
        }
        if let Some((existing, _)) = h.ce.borrow_mut().reg(reg).when.get(&name) {
            return Ok(existing.clone());
        }
        h.ce.borrow_mut().reg(reg).when.insert(name, (Value::Object(p), res));
        Ok(Value::Object(p))
    });
    // upgrade(root): the shadow-including inclusive descendants whose registry this is.
    op(vm, proto, "upgrade", 1, |vm, c| {
        let (h, reg) = this_registry(vm, &c)?;
        let Some(root) = node_of(vm, &c.arg(0)) else { return vm.type_error("upgrade needs a node") };
        enter(&h);
        let _ = with_doc(vm, &h, root.doc, |d| {
            for x in d.shadow_including_descendants(root.id) {
                if d.element(x).is_some() && node_registry(&h, d, root.with(x)) == Some(reg) {
                    try_upgrade(&h, d, root.with(x));
                }
            }
        });
        leave(vm, &h);
        Ok(Value::Undefined)
    });
    op(vm, proto, "initialize", 1, initialize);
}

/// HTML §4.13.4 `initialize(root)`: a document or shadow root without a registry, and the
/// elements of root's tree without one, get this registry (for good); those with it are
/// upgraded.
fn initialize(vm: &mut Vm, c: NativeCall) -> R {
    let (h, reg) = this_registry(vm, &c)?;
    let Some(root) = node_of(vm, &c.arg(0)) else { return vm.type_error("initialize needs a node") };
    let scoped = h.ce.borrow().scoped(reg);
    let is_doc = root.id == bb_dom::Document::ROOT;
    // Step 1.
    if !scoped && (is_doc || doc_registry(&h, root.doc) != Some(reg)) {
        return throw(
            vm,
            "NotSupportedError",
            "the global registry can only initialize its document's nodes",
        );
    }
    enter(&h);
    let r = with_doc(vm, &h, root.doc, |d| {
        // Steps 2–3.
        if is_doc && doc_registry(&h, root.doc).is_none() {
            // The document's nodes made so far keep their null registries.
            for i in 0..d.len() {
                let n = root.with(NodeId(i as u32));
                if (d.element(n.id).is_some() || d.shadow_info(n.id).is_some()) && n.id != root.id {
                    h.ce.borrow_mut().node_reg.entry(n.pack()).or_insert(None);
                }
            }
            h.ce.borrow_mut().doc_reg.insert(root.doc, Some(reg));
        } else if d.shadow_info(root.id).is_some() && node_registry(&h, d, root).is_none() {
            set_registry(&h, root, Some(reg));
        }
        // Step 4: root's inclusive descendants (not into shadow trees).
        for x in std::iter::once(root.id).chain(d.descendants(root.id)) {
            if d.element(x).is_none() {
                continue;
            }
            let n = root.with(x);
            if node_registry(&h, d, n).is_none() {
                set_registry(&h, n, Some(reg));
                h.ce.borrow_mut().keep_null.remove(&n.pack());
                if scoped {
                    let mut ce = h.ce.borrow_mut();
                    let docs = &mut ce.reg(reg).docs;
                    if !docs.contains(&root.doc) {
                        docs.push(root.doc);
                    }
                }
            }
            if node_registry(&h, d, n) != Some(reg) {
                continue;
            }
            try_upgrade(&h, d, n);
        }
    });
    leave(vm, &h);
    r?;
    Ok(Value::Undefined)
}

/// `new CustomElementRegistry()` (HTML §4.13.4): a scoped registry.
pub fn registry_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("CustomElementRegistry requires 'new'") };
    let h = host(vm)?;
    let proto = match vm.get(nt, &PropKey::lit("prototype"))? {
        Value::Object(p) => p,
        _ => h.proto(C::CustomElementRegistry),
    };
    let id = {
        let mut ce = h.ce.borrow_mut();
        ce.reg(0);
        ce.regs.push(RegInfo { scoped: true, realm: vm.cur_realm, ..Default::default() });
        ce.regs.len() as u32 - 1
    };
    let o = vm.new_host_object(Some(proto), C::CustomElementRegistry as u32, id as u64, false);
    h.ce.borrow_mut().reg(id).obj = Some(o);
    Ok(Value::Object(o))
}

/// The customElementRegistry getters of Element, ShadowRoot and Document (DOM §4.9,
/// §4.8, §4.5).
pub fn setup_registry_getter(vm: &mut Vm, proto: ObjRef, iface: C) {
    let get: bb_js::vm::heap::NativeFn = match iface {
        C::Document => |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::Document)?;
            let r = doc_registry(&h, n.doc);
            registry_value(vm, &h, r)
        },
        C::ShadowRoot => |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::ShadowRoot)?;
            let r = with_doc(vm, &h, n.doc, |d| node_registry(&h, d, n))?;
            registry_value(vm, &h, r)
        },
        _ => |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::Element)?;
            let r = with_doc(vm, &h, n.doc, |d| node_registry(&h, d, n))?;
            registry_value(vm, &h, r)
        },
    };
    crate::idl::attr(vm, proto, "customElementRegistry", get, None);
}

/// window.customElements: the registry object, made once.
pub fn registry_getter(vm: &mut Vm, _c: NativeCall) -> R {
    let h = host(vm)?;
    window_registry(vm, &h)
}

/// The window's registry object (`Host::win_reg`).
fn window_registry(vm: &mut Vm, h: &Host) -> R {
    if let Some(o) = h.misc.borrow().get("customElements") {
        return Ok(Value::Object(*o));
    }
    let id = h.win_reg.get();
    let o = vm.new_host_object(
        Some(h.proto(C::CustomElementRegistry)),
        C::CustomElementRegistry as u32,
        id as u64,
        false,
    );
    h.misc.borrow_mut().insert("customElements", o);
    h.ce.borrow_mut().reg(id).obj = Some(o);
    Ok(Value::Object(o))
}
