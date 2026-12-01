//! The Fullscreen API (Fullscreen Living Standard): `Element.requestFullscreen()`,
//! `Document.exitFullscreen()`, `fullscreenElement`, `fullscreenEnabled`, the
//! `fullscreenchange`/`fullscreenerror` events and the `:fullscreen` pseudo-class.
//!
//! Each window's document has a top layer (CSS Position 4 §3, which the Fullscreen standard
//! uses; only fullscreen elements are put in it so far). An element's fullscreen flag is
//! bb-dom's `NodeFlags::FULLSCREEN`, which `:fullscreen` matches. The steps the standard
//! runs "in parallel" run in a task queued on the window; the events wait for the next
//! rendering update (HTML §8.1.7.3 "run the fullscreen steps").
//!
//! Whether fullscreen is supported is the embedder's choice (`Embedder::fullscreen`): the
//! browser window doesn't go fullscreen yet, so it says no, and requests fail as they do on
//! a platform without fullscreen.

use bb_dom::{Namespace, NodeFlags, NodeId};
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::{realm, PropKey};
use bb_js::{JsResult, Value, Vm};
use std::rc::Rc;

use crate::class::C;
use crate::frames;
use crate::host::*;
use crate::idl::{attr, callee_slots, op, unscopable};

type R = JsResult<Value>;

/// A window's fullscreen state (its document's; documents without a browsing context
/// can't be fullscreen).
#[derive(Default)]
pub struct State {
    /// The document's top layer, bottom first.
    top_layer: Vec<NodeId>,
    /// Iframe elements whose iframe fullscreen flag is set (Fullscreen §2).
    iframe_flag: Vec<NodeId>,
    /// Elements whose keyboard lock flag is set (§2, §6).
    keyboard_lock: Vec<NodeId>,
    /// When the Escape key went down, while it is held (the top-level document's).
    escape_down: Option<f64>,
    /// Fullscreen §2 the document's "list of pending fullscreen events": the event type and
    /// its element (None: the element left the document before the request was handled).
    pending: Vec<(&'static str, Option<NodeId>)>,
    /// Whether the document may use fullscreen (decided when it was created).
    policy: Option<bool>,
    /// The step functions of requests whose steps haven't run yet (each is also in the
    /// window's task queue, which keeps it alive).
    requests: Vec<ObjRef>,
}

impl State {
    /// Whether events wait for the next rendering update.
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }
}

// ---- the model (Fullscreen §2) ----

fn flagged(h: &Host, id: NodeId) -> bool {
    h.docs.borrow()[h.main() as usize].node(id).flags.contains(NodeFlags::FULLSCREEN)
}

/// The document's "fullscreen element": the topmost element in its top layer whose
/// fullscreen flag is set.
pub fn fullscreen_element(h: &Host) -> Option<NodeId> {
    let top = h.fullscreen.borrow().top_layer.clone();
    top.into_iter().rev().find(|&x| flagged(h, x))
}

/// A "simple fullscreen document": exactly one element in its top layer has its
/// fullscreen flag set.
fn simple(h: &Host) -> bool {
    let top = h.fullscreen.borrow().top_layer.clone();
    top.into_iter().filter(|&x| flagged(h, x)).count() == 1
}

/// "Fullscreen an element" (steps 3–5; there are no popovers to hide).
fn fullscreen_an_element(h: &Host, id: NodeId) {
    h.docs.borrow_mut()[h.main() as usize].set_flag(id, NodeFlags::FULLSCREEN, true);
    let mut s = h.fullscreen.borrow_mut();
    s.top_layer.retain(|&x| x != id);
    s.top_layer.push(id);
}

/// "Unfullscreen an element": unset its flags and remove it from the top layer at once.
fn unfullscreen_element(h: &Host, id: NodeId) {
    h.docs.borrow_mut()[h.main() as usize].set_flag(id, NodeFlags::FULLSCREEN, false);
    let mut s = h.fullscreen.borrow_mut();
    s.iframe_flag.retain(|&x| x != id);
    s.keyboard_lock.retain(|&x| x != id);
    s.top_layer.retain(|&x| x != id);
}

/// "Unfullscreen a document": every element in its top layer whose fullscreen flag is set.
fn unfullscreen_document(h: &Host) {
    let top = h.fullscreen.borrow().top_layer.clone();
    for x in top {
        if flagged(h, x) {
            unfullscreen_element(h, x);
        }
    }
}

fn queue_event(h: &Host, ty: &'static str, id: Option<NodeId>) {
    h.fullscreen.borrow_mut().pending.push((ty, id));
}

/// §3 "collect documents to unfullscreen" `doc`: it, then its ancestors' documents while
/// each is a simple fullscreen document whose container isn't itself the one requested.
fn collect_documents_to_unfullscreen(h: &Rc<Host>) -> Vec<Rc<Host>> {
    let mut docs = vec![h.clone()];
    loop {
        let last = docs.last().expect("non-empty").clone();
        if !simple(&last) {
            break;
        }
        let Some((parent, container)) = frames::parent_of(&last) else { break };
        if parent.fullscreen.borrow().iframe_flag.contains(&container) {
            break;
        }
        docs.push(parent);
    }
    docs
}

/// The windows of `h`'s descendant navigables, in tree order.
fn descendants(h: &Host) -> Vec<Rc<Host>> {
    let mut out = Vec::new();
    for (_, k) in frames::children(h) {
        out.push(k.clone());
        out.extend(descendants(&k));
    }
    out
}

fn fully_active(h: &Host) -> bool {
    let f = h.frames.borrow();
    f.window_scope && !f.destroyed
}

/// HTML §7.1.6 "allowed to use" the "fullscreen" feature: the document's policy, decided
/// when it was created (`document_created`), while it is fully active.
fn allowed(h: &Rc<Host>) -> bool {
    if !fully_active(h) {
        return false;
    }
    let policy = h.fullscreen.borrow().policy;
    policy.unwrap_or_else(|| policy_allows(h))
}

/// Record whether a new window's document may use fullscreen. The container's attributes
/// count as they are now: changing them later affects the next document only. (The
/// standard takes them when the navigation starts.)
pub fn document_created(h: &Rc<Host>) {
    let allows = policy_allows(h);
    h.fullscreen.borrow_mut().policy = Some(allows);
}

/// Permissions Policy §9.8 "is feature enabled in document for origin" for "fullscreen",
/// whose default allowlist is 'self' (Fullscreen §7): a frame's document may use it when
/// its parent's may and the container policy allows the document's origin. That policy
/// comes from `allowfullscreen` (all origins, HTML §4.8.5) or an `allow` directive;
/// without either, the document must be same origin with its parent and with the
/// container's declared origin (where its `src` pointed).
fn policy_allows(h: &Rc<Host>) -> bool {
    let Some((parent, container)) = frames::parent_of(h) else { return true };
    if !allowed(&parent) {
        return false;
    }
    let (allowfullscreen, allow, src, srcdoc) = {
        let docs = parent.docs.borrow();
        let e = docs[parent.main() as usize].element(container);
        (
            e.is_some_and(|e| e.attr("allowfullscreen").is_some()),
            e.and_then(|e| e.attr("allow")).map(str::to_string),
            e.and_then(|e| e.attr("src")).map(str::to_string),
            e.is_some_and(|e| e.attr("srcdoc").is_some()),
        )
    };
    if allowfullscreen {
        return true;
    }
    let mine = frames::origin(h);
    let parents = frames::origin(&parent);
    // Permissions Policy §9.6 "declared origin": the src attribute's URL's origin, or the
    // parent's for srcdoc, a missing or unparsable src, and about: URLs.
    let declared = match src.as_deref().filter(|s| !s.is_empty() && !srcdoc) {
        Some(src) => match base_url(&parent, parent.main()).join(src) {
            Ok(u) if u.scheme() != "about" => frames::FrameOrigin::of_url(&u),
            _ => parents.clone(),
        },
        None => parents.clone(),
    };
    // §9.2 "parse policy directive": `feature allowlist; …`.
    for directive in allow.as_deref().unwrap_or("").split(';') {
        let mut tokens = directive.split_ascii_whitespace();
        if tokens.next() != Some("fullscreen") {
            continue;
        }
        let list: Vec<&str> = tokens.collect();
        // No allowlist means 'src' (§9.2 step 3.3).
        if list.is_empty() || list.contains(&"'src'") {
            if mine.same(&declared) {
                return true;
            }
        }
        if list.contains(&"*") || (list.contains(&"'self'") && mine.same(&parents)) {
            return true;
        }
        let serialized = mine.serialize();
        return list.iter().any(|o| o.trim_end_matches('/') == serialized);
    }
    mine.same(&parents) && mine.same(&declared)
}

/// "Fullscreen is supported": a property of the browser, so the top-level window's
/// embedder says (a frame's may be another).
fn supported(h: &Rc<Host>) -> bool {
    frames::top_of(h).embedder.fullscreen()
}

/// §3 "fullscreen element ready check" (popovers don't exist yet, so they are all hidden).
fn ready(h: &Rc<Host>, n: NodeRef) -> bool {
    n.doc == h.main() && h.docs.borrow()[h.main() as usize].is_connected(n.id) && allowed(h)
}

// ---- requestFullscreen() ----

fn new_promise(vm: &mut Vm) -> (ObjRef, Value, Value) {
    let p = vm.new_promise(None);
    let (resolve, reject) = vm.create_resolving_functions(p);
    (p, resolve, reject)
}

fn type_error(vm: &mut Vm, msg: &str) -> Value {
    match vm.type_error::<()>(msg) {
        Err(e) => e,
        Ok(()) => Value::Undefined,
    }
}

fn settle(vm: &mut Vm, f: &Value, v: Value) -> JsResult<()> {
    vm.call(f, Value::Undefined, vec![v]).map(|_| ())
}

/// FullscreenOptions (§3): its members must be FullscreenNavigationUI and
/// FullscreenKeyboardLock values.
fn check_options(vm: &mut Vm, options: &Value) -> JsResult<()> {
    let o = match options {
        Value::Undefined | Value::Null => return Ok(()),
        Value::Object(o) => *o,
        _ => return vm.type_error("FullscreenOptions must be an object"),
    };
    for (member, values) in
        [("keyboardLock", &["browser", "none"][..]), ("navigationUI", &["auto", "show", "hide"][..])]
    {
        let v = vm.get(o, &PropKey::named(member))?;
        if matches!(v, Value::Undefined) {
            continue;
        }
        let s = rstr(vm, &v)?;
        if !values.contains(&s.as_str()) {
            return vm.type_error(&format!("'{s}' is not a valid value for {member}"));
        }
    }
    Ok(())
}

/// §3 `requestFullscreen(options)`.
fn request_fullscreen(vm: &mut Vm, c: NativeCall) -> R {
    let (p, resolve, reject) = new_promise(vm);
    // WebIDL §3.7.6: a promise-returning operation rejects instead of throwing.
    let (h, n) = match this_node(vm, &c.this, C::Element) {
        Ok(x) => x,
        Err(e) => {
            settle(vm, &reject, e)?;
            return Ok(Value::Object(p));
        }
    };
    if let Err(e) = check_options(vm, &c.arg(0)) {
        settle(vm, &reject, e)?;
        return Ok(Value::Object(p));
    }
    // Steps 1–3: pendingDoc is this's node document (only a window's document can be
    // fully active).
    if n.doc != h.main() || !fully_active(&h) {
        let e = type_error(vm, "the element's document is not fully active");
        settle(vm, &reject, e)?;
        return Ok(Value::Object(p));
    }
    // Step 5.
    let kind_ok = {
        let docs = h.docs.borrow();
        docs[h.main() as usize].element(n.id).is_some_and(|e| match e.ns {
            Namespace::Html => e.name != "dialog",
            Namespace::Svg => e.name == "svg",
            Namespace::MathMl => e.name == "math",
            _ => false,
        })
    };
    let error = !kind_ok || !ready(&h, n) || !supported(&h) || !crate::auxiliary::has_transient(&h);
    // Step 6.
    if !error {
        crate::auxiliary::consume(&h);
    }
    let keyboard_lock = match &c.arg(0) {
        Value::Object(o) => {
            let v = vm.get(*o, &PropKey::named("keyboardLock"))?;
            Value::Bool(matches!(v, Value::String(_)) && rstr(vm, &v)? == "browser")
        }
        _ => Value::Bool(false),
    };
    // Steps 7–15 run in a task (the standard's "in parallel").
    let steps = realm::native_with(
        vm,
        "",
        0,
        request_steps,
        false,
        vec![c.this.clone(), resolve, reject, Value::Bool(error), keyboard_lock],
    );
    h.fullscreen.borrow_mut().requests.push(steps);
    h.tasks.borrow_mut().push_back(Task::Call(Value::Object(steps), Value::Undefined, Vec::new()));
    Ok(Value::Object(p))
}

/// §3 `requestFullscreen()` steps 9–15.
fn request_steps(vm: &mut Vm, c: NativeCall) -> R {
    let slots = callee_slots(vm, c.callee);
    let [this, resolve, reject, error, keyboard_lock] =
        <[Value; 5]>::try_from(slots).map_err(|_| Value::Undefined)?;
    let h = host(vm)?;
    h.fullscreen.borrow_mut().requests.retain(|&r| r != c.callee);
    let n = node_of(vm, &this);
    // Step 9: the element must still be in pendingDoc, and ready (so pendingDoc must still
    // be fully active).
    let n = n.filter(|n| !matches!(error, Value::Bool(true)) && ready(&h, *n));
    let Some(n) = n else {
        // Step 10.
        let id = node_of(vm, &this).filter(|n| n.doc == h.main()).map(|n| n.id);
        queue_event(&h, "fullscreenerror", id);
        let e = type_error(vm, "fullscreen request denied");
        settle(vm, &reject, e)?;
        return Ok(Value::Undefined);
    };
    // Steps 11–12: the element, then the containers of its document's navigables up.
    let mut elements = vec![(h.clone(), n.id)];
    while let Some((parent, container)) = frames::parent_of(&elements.last().expect("non-empty").0) {
        elements.push((parent, container));
    }
    // Step 13.
    for (i, (doc, element)) in elements.iter().enumerate() {
        if fullscreen_element(doc) == Some(*element) {
            continue;
        }
        if i == 0 && doc.docs.borrow()[doc.main() as usize].is_html(*element, "iframe") {
            doc.fullscreen.borrow_mut().iframe_flag.push(*element);
        }
        fullscreen_an_element(doc, *element);
        queue_event(doc, "fullscreenchange", Some(*element));
    }
    // Step 14: the keyboard lock flag follows `options.keyboardLock`.
    {
        let mut s = h.fullscreen.borrow_mut();
        s.keyboard_lock.retain(|&x| x != n.id);
        if matches!(keyboard_lock, Value::Bool(true)) {
            s.keyboard_lock.push(n.id);
        }
    }
    // Step 15.
    settle(vm, &resolve, Value::Undefined)?;
    Ok(Value::Undefined)
}

// ---- exitFullscreen() ----

/// §3 "exit fullscreen" `doc` (steps 1–8; the rest run in a task).
pub fn exit_fullscreen(vm: &mut Vm, h: &Rc<Host>) -> R {
    let (p, resolve, reject) = new_promise(vm);
    if !fully_active(h) || fullscreen_element(h).is_none() {
        let e = type_error(vm, "the document is not fullscreen");
        settle(vm, &reject, e)?;
        return Ok(Value::Object(p));
    }
    // Steps 3–6: when the top-level document would leave fullscreen too, exit from it
    // (resizing the viewport back).
    let docs = collect_documents_to_unfullscreen(h);
    let top = frames::top_of(h);
    let (doc, resize) = if docs.iter().any(|d| Rc::ptr_eq(d, &top)) && simple(&top) {
        (top, true)
    } else {
        (h.clone(), false)
    };
    // Step 7.
    if let Some(fe) = fullscreen_element(&doc) {
        if !doc.docs.borrow()[doc.main() as usize].is_connected(fe) {
            queue_event(&doc, "fullscreenchange", Some(fe));
            unfullscreen_element(&doc, fe);
        }
    }
    let id = doc.frames.borrow().doc_id;
    let steps = realm::native_with(
        vm,
        "",
        0,
        exit_steps,
        false,
        vec![Value::Number(id as f64), Value::Bool(resize), resolve],
    );
    doc.tasks.borrow_mut().push_back(Task::Call(Value::Object(steps), Value::Undefined, Vec::new()));
    Ok(Value::Object(p))
}

/// §3 "exit fullscreen" steps 9–16.
fn exit_steps(vm: &mut Vm, c: NativeCall) -> R {
    let slots = callee_slots(vm, c.callee);
    let [id, resize, resolve] = <[Value; 3]>::try_from(slots).map_err(|_| Value::Undefined)?;
    let h = host(vm)?;
    let doc = frames::family(&h)
        .into_iter()
        .find(|d| matches!(id, Value::Number(n) if d.frames.borrow().doc_id as f64 == n));
    let resize = matches!(resize, Value::Bool(true));
    if let Some(doc) = doc {
        if fullscreen_element(&doc).is_some() {
            exit_now(&doc, resize);
        }
    }
    settle(vm, &resolve, Value::Undefined)?;
    Ok(Value::Undefined)
}

/// §3 "exit fullscreen" steps 12–15 for `doc`, whose fullscreen element isn't null.
fn exit_now(doc: &Rc<Host>, resize: bool) {
    let exit_docs = collect_documents_to_unfullscreen(doc);
    let descendant_docs: Vec<Rc<Host>> =
        descendants(doc).into_iter().filter(|d| fullscreen_element(d).is_some()).collect();
    for d in &exit_docs {
        let Some(fe) = fullscreen_element(d) else { continue };
        queue_event(d, "fullscreenchange", Some(fe));
        if resize {
            unfullscreen_document(d);
        } else {
            unfullscreen_element(d, fe);
        }
    }
    for d in &descendant_docs {
        if let Some(fe) = fullscreen_element(d) {
            queue_event(d, "fullscreenchange", Some(fe));
        }
        unfullscreen_document(d);
    }
}

/// §2: "whenever the unloading document cleanup steps run with a document, fully exit
/// fullscreen" it. The window is going away, so the steps the standard runs in parallel
/// run now: its ancestors' documents leave fullscreen with it.
pub fn unloading(h: &Rc<Host>) {
    let Some(fe) = fullscreen_element(h) else { return };
    // "Fully exit fullscreen" step 2: all but the fullscreen element leave at once.
    let top = h.fullscreen.borrow().top_layer.clone();
    for x in top {
        if x != fe && flagged(h, x) {
            unfullscreen_element(h, x);
        }
    }
    let docs = collect_documents_to_unfullscreen(h);
    let top = frames::top_of(h);
    let resize = docs.iter().any(|d| Rc::ptr_eq(d, &top)) && simple(&top);
    let doc = if resize { top } else { h.clone() };
    exit_now(&doc, resize);
    unfullscreen_document(h);
    h.fullscreen.borrow_mut().pending.clear();
}

/// A window is being destroyed: its requests whose steps haven't run fail now (their
/// document is no longer fully active), as the tasks they wait in are dropped.
pub fn abandon(vm: &mut Vm, h: &Rc<Host>) {
    let requests = std::mem::take(&mut h.fullscreen.borrow_mut().requests);
    let realm = h.frames.borrow().realm;
    for r in requests {
        vm.try_in_realm(realm, |vm| {
            if let Err(e) = vm.call(&Value::Object(r), Value::Undefined, Vec::new()) {
                crate::events::report_exception(vm, e);
            }
        });
    }
    h.fullscreen.borrow_mut().pending.clear();
}

/// §2 "fully exit fullscreen" `doc`.
fn fully_exit(vm: &mut Vm, h: &Rc<Host>) -> JsResult<()> {
    let Some(fe) = fullscreen_element(h) else { return Ok(()) };
    let top = h.fullscreen.borrow().top_layer.clone();
    for x in top {
        if x != fe && flagged(h, x) {
            unfullscreen_element(h, x);
        }
    }
    exit_fullscreen(vm, h).map(|_| ())
}

/// How long Escape must be held to leave a keyboard-locked fullscreen (§6's example).
const ESCAPE_HOLD_MS: f64 = 2000.0;

/// The user agent's handling of a trusted key event `ty` for `key` in window `h` (§4): a
/// press of Escape is a close request, which fully exits fullscreen (before close watchers,
/// whether or not the page canceled the keydown). With the keyboard locked (§6), Escape
/// has to be held instead: a repeated keydown two seconds after the first exits.
pub fn key_event(vm: &mut Vm, h: &Rc<Host>, ty: &str, key: Option<&str>) -> JsResult<()> {
    if key != Some("Escape") {
        return Ok(());
    }
    let top = frames::top_of(h);
    if fullscreen_element(&top).is_none() {
        top.fullscreen.borrow_mut().escape_down = None;
        return Ok(());
    }
    if ty == "keyup" {
        top.fullscreen.borrow_mut().escape_down = None;
        return Ok(());
    }
    if ty != "keydown" {
        return Ok(());
    }
    let locked = std::iter::once(top.clone())
        .chain(descendants(&top))
        .any(|d| fullscreen_element(&d).is_some_and(|fe| d.fullscreen.borrow().keyboard_lock.contains(&fe)));
    if locked {
        let now = h.embedder.now_ms();
        let since = *top.fullscreen.borrow_mut().escape_down.get_or_insert(now);
        if now - since < ESCAPE_HOLD_MS {
            return Ok(());
        }
    }
    top.fullscreen.borrow_mut().escape_down = None;
    fully_exit(vm, &top)
}

/// §2 "removing steps": a removed element (or one in the removed subtree) leaves
/// fullscreen and the top layer.
pub fn removed(vm: &mut Vm, h: &Rc<Host>, node: NodeRef) -> JsResult<()> {
    if node.doc != h.main() || h.fullscreen.borrow().top_layer.is_empty() {
        return Ok(());
    }
    let nodes: Vec<NodeId> = {
        let docs = h.docs.borrow();
        let d = &docs[h.main() as usize];
        d.shadow_including_descendants(node.id)
            .into_iter()
            .filter(|&x| d.node(x).flags.contains(NodeFlags::FULLSCREEN))
            .collect()
    };
    for x in nodes {
        if fullscreen_element(h) == Some(x) {
            exit_fullscreen(vm, h)?;
        } else {
            unfullscreen_element(h, x);
        }
        h.fullscreen.borrow_mut().top_layer.retain(|&t| t != x);
    }
    Ok(())
}

/// §2 "run the fullscreen steps" for window `h`'s document (a step of HTML §8.1.7.3
/// "update the rendering"): fire the pending events, at their element if it is still
/// connected in the document, else at the document.
pub fn run_steps(vm: &mut Vm, h: &Rc<Host>) -> JsResult<()> {
    let pending = std::mem::take(&mut h.fullscreen.borrow_mut().pending);
    for (ty, id) in pending {
        let target = id
            .filter(|&x| h.docs.borrow()[h.main() as usize].is_connected(x))
            .unwrap_or(bb_dom::Document::ROOT);
        let target = wrap(vm, h, NodeRef { doc: h.main(), id: target })?;
        crate::events::fire_composed(vm, h, target, ty)?;
    }
    Ok(())
}

// ---- bindings ----

/// Element: `requestFullscreen()` and the event handlers.
pub fn setup_element(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "requestFullscreen", 0, request_fullscreen);
    crate::events::setup_named_handlers(vm, proto, &["onfullscreenchange", "onfullscreenerror"]);
}

/// [LegacyLenientSetter] (WebIDL §3.7.6): a setter which does nothing but check `this`.
fn lenient_document(vm: &mut Vm, c: NativeCall) -> R {
    this_node(vm, &c.this, C::Document)?;
    Ok(Value::Undefined)
}

fn lenient_shadow_root(vm: &mut Vm, c: NativeCall) -> R {
    this_node(vm, &c.this, C::ShadowRoot)?;
    Ok(Value::Undefined)
}

/// §3 DocumentOrShadowRoot `fullscreenElement`, retargeted against `this`.
fn element_of(vm: &mut Vm, h: &Rc<Host>, n: NodeRef) -> R {
    if n.doc != h.main() {
        return Ok(Value::Null);
    }
    let Some(fe) = fullscreen_element(h) else { return Ok(Value::Null) };
    // Step 1: a shadow root whose host isn't connected.
    if !h.docs.borrow()[h.main() as usize].is_connected(n.id) {
        return Ok(Value::Null);
    }
    let fe = wrap(vm, h, NodeRef { doc: h.main(), id: fe })?;
    let this = wrap(vm, h, n)?;
    let candidate = crate::events::retarget(vm, h, &fe, &this)?;
    let same_tree = node_of(vm, &candidate).is_some_and(|cn| {
        let docs = h.docs.borrow();
        docs[h.main() as usize].tree_root(cn.id) == docs[h.main() as usize].tree_root(n.id)
    });
    Ok(if same_tree { candidate } else { Value::Null })
}

/// Document: `fullscreenEnabled`, `fullscreen`, `fullscreenElement`, `exitFullscreen()`
/// and the event handlers.
pub fn setup_document(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "fullscreenEnabled",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::Document)?;
            Ok(Value::Bool(n.doc == h.main() && allowed(&h) && supported(&h)))
        },
        Some(lenient_document),
    );
    attr(
        vm,
        proto,
        "fullscreen",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::Document)?;
            Ok(Value::Bool(n.doc == h.main() && fullscreen_element(&h).is_some()))
        },
        Some(lenient_document),
    );
    unscopable(vm, proto, "fullscreen");
    attr(
        vm,
        proto,
        "fullscreenElement",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::Document)?;
            element_of(vm, &h, n)
        },
        Some(lenient_document),
    );
    op(vm, proto, "exitFullscreen", 0, |vm, c| {
        let h = match this_node(vm, &c.this, C::Document) {
            Ok((h, n)) if n.doc == h.main() => h,
            other => {
                let (p, _, reject) = new_promise(vm);
                let e = match other {
                    Err(e) => e,
                    Ok(_) => type_error(vm, "the document is not fully active"),
                };
                settle(vm, &reject, e)?;
                return Ok(Value::Object(p));
            }
        };
        exit_fullscreen(vm, &h)
    });
    crate::events::setup_named_handlers(vm, proto, &["onfullscreenchange", "onfullscreenerror"]);
}

/// ShadowRoot: `fullscreenElement`.
pub fn setup_shadow_root(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "fullscreenElement",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::ShadowRoot)?;
            element_of(vm, &h, n)
        },
        Some(lenient_shadow_root),
    );
}
