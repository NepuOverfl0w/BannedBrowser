//! Child navigables: `<iframe>` and `<frame>` documents with their own Window (HTML §4.8.5,
//! §7.3), and how windows of one page reach each other (HTML §7.2.3 WindowProxy, §7.2.1.3
//! cross-origin objects).
//!
//! Every window of a page lives in the page's one VM, each in its own realm with its own
//! [`Host`]; the windows share one node store ([`crate::host::Nodes`]), so nodes move between
//! their documents like any adoption. A connected iframe gets a child host at once (an about:blank document), and its
//! `src`/`srcdoc` loads in a task, which replaces that host with a new one (a new realm) for
//! the new document. Code reaches a window only through its navigable's WindowProxy (HTML
//! §7.2.3), one bb-js proxy object per navigable that keeps its identity across
//! navigations. Each access asks `proxy_target` what it stands for in the accessing realm:
//! the window's global object itself when the two are same origin, otherwise a
//! cross-origin wrapper made in the accessing realm. That wrapper offers only the members
//! HTML §7.2.1.3.1 "CrossOriginProperties" lists, and throws a SecurityError for anything
//! else. Same origin is an equivalence relation, so a getter may decide by its own realm's
//! origin: code can only call a realm's functions if it is same origin with that realm.
//!
//! Not done yet: frames in documents other than the window's.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

use bb_dom::{Document, NodeId};
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::object::PropDesc;
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};
use bb_url::{Origin, Url};

use crate::exception::throw;
use crate::host::*;
use crate::idl::{attr, op};
use crate::navigation::{Initiation, Kind, UserInvolvement, UserNavigation};
use crate::sandbox::Source;

type R = JsResult<Value>;

/// Classes of the cross-origin wrappers (no interfaces of their own).
pub const CROSS_ORIGIN_WINDOW: u32 = 0xffff_0003;
pub const CROSS_ORIGIN_LOCATION: u32 = 0xffff_0004;

/// Frames nest at most this deep, and a page has at most this many windows.
const MAX_DEPTH: u32 = 8;
const MAX_WINDOWS: usize = 1024;

/// An origin with identity for opaque ones (HTML §7.1.1: an opaque origin is only same
/// origin with itself).
#[derive(Clone, Debug)]
pub enum FrameOrigin {
    Tuple(Origin),
    Opaque(u64),
}

static NEXT_OPAQUE: AtomicU64 = AtomicU64::new(1);

impl FrameOrigin {
    pub fn opaque() -> FrameOrigin {
        FrameOrigin::Opaque(NEXT_OPAQUE.fetch_add(1, Ordering::Relaxed))
    }

    pub fn of_url(u: &Url) -> FrameOrigin {
        match u.origin() {
            o @ Origin::Tuple(..) => FrameOrigin::Tuple(o),
            Origin::Opaque => FrameOrigin::opaque(),
        }
    }

    /// HTML §7.1.1 "same origin".
    pub fn same(&self, o: &FrameOrigin) -> bool {
        match (self, o) {
            (FrameOrigin::Tuple(a), FrameOrigin::Tuple(b)) => a == b,
            (FrameOrigin::Opaque(a), FrameOrigin::Opaque(b)) => a == b,
            _ => false,
        }
    }

    pub fn serialize(&self) -> String {
        match self {
            FrameOrigin::Tuple(o) => o.serialize(),
            FrameOrigin::Opaque(_) => "null".to_string(),
        }
    }

    /// A name no other origin has (unlike an opaque origin's serialization).
    pub fn unique(&self) -> String {
        match self {
            FrameOrigin::Tuple(o) => o.serialize(),
            FrameOrigin::Opaque(n) => format!("opaque-{n}"),
        }
    }

    /// The origin [`FrameOrigin::unique`] gave this name. `"null"`, some opaque origin's
    /// serialization, is a new one; an empty string isn't one.
    pub fn from_unique(s: &str) -> Option<FrameOrigin> {
        if let Some(n) = s.strip_prefix("opaque-").and_then(|n| n.parse().ok()) {
            return Some(FrameOrigin::Opaque(n));
        }
        match s {
            "" => None,
            "null" => Some(FrameOrigin::opaque()),
            _ => Url::parse(s).ok().map(|u| FrameOrigin::of_url(&u)),
        }
    }
}

/// The domain of an origin (HTML §7.1.1), which `document.domain` sets: None is null. The
/// documents an origin object is shared by, a document and its `srcdoc` and `about:blank`
/// frames, share it.
pub type Domain = Rc<RefCell<Option<String>>>;

/// What a document gets from the one that made or navigated it: the origin and the policies
/// of an `about:blank` or `srcdoc` document (HTML §7.4.2.1, a document state's initiator
/// origin and history policy container).
#[derive(Clone, Debug)]
pub struct Initiator {
    pub origin: FrameOrigin,
    pub domain: Domain,
    pub policies: Rc<crate::integrity_policy::Policies>,
    /// The origin is the new document's as it is: its sandbox doesn't give it one of its own.
    pub settled: bool,
    /// An `about:blank` document's about base URL (HTML §7.4.1.2), unless it is its parent's.
    pub base: Option<Url>,
}

impl Initiator {
    pub fn of(h: &Host) -> Initiator {
        let f = h.frames.borrow();
        Initiator {
            origin: f.origin.clone(),
            domain: f.domain.clone(),
            policies: h.integrity_policies.borrow().clone(),
            settled: false,
            base: None,
        }
    }

    /// Of a document with `origin` and policies of its own.
    pub(crate) fn own(origin: FrameOrigin) -> Initiator {
        Initiator { origin, domain: Domain::default(), policies: Rc::default(), settled: false, base: None }
    }

    /// The same policies, for a document with another origin.
    fn with_origin(self, origin: FrameOrigin) -> Initiator {
        Initiator { origin, domain: Domain::default(), policies: self.policies, settled: false, base: None }
    }

    /// Whether it may reach into window `h`: see [`same_origin_domain`].
    pub fn same_origin_domain(&self, h: &Host) -> bool {
        let f = h.frames.borrow();
        reaches((&self.origin, &self.domain), (&f.origin, &f.domain))
    }
}

/// A navigable (HTML §7.3.1): the window currently shown in it.
pub struct Nav {
    pub active: RefCell<Weak<Host>>,
    /// HTML §7.3.1.1: a top-level traversable's opener browsing context (window.opener).
    pub opener: RefCell<Weak<Nav>>,
    /// A top-level traversable this page's scripts opened (window.open): its navigations
    /// load in this VM, and scripts may close it (HTML §7.3.1.1 "is created by web
    /// content", "script-closable").
    pub auxiliary: Cell<bool>,
    /// HTML §7.3.1.1 "is closing".
    pub closing: Cell<bool>,
    /// The browsing context group of a top-level traversable (HTML §7.3.1.1): windows
    /// opened with noopener get a group of their own, so names don't find them.
    pub group: Cell<u64>,
    /// Its id for its WindowProxy (`NAVS`).
    pub id: u64,
    /// Its WindowProxy (HTML §7.2.3), once a window was shown in it.
    pub proxy: Cell<Option<ObjRef>>,
    /// An auxiliary window's viewport size and screen position from window.open's
    /// features (CSSOM View §4); a missing size is the page's.
    pub size: Cell<(Option<f64>, Option<f64>)>,
    pub position: Cell<(f64, f64)>,
    /// HTML §7.3.1.1 "is popup".
    pub popup: Cell<bool>,
    /// Its session history entries (HTML §7.4.1.1; see `history.rs`).
    pub entries: RefCell<Vec<Rc<crate::history::Entry>>>,
    /// A top-level traversable's joint session history (unused for a frame's).
    pub joint: Rc<crate::history::Joint>,
    /// HTML §7.1.5 a top-level browsing context's popup sandboxing flag set.
    pub sandbox: Cell<crate::sandbox::Flags>,
    /// HTML §7.3.2 a popup's one permitted sandboxed navigator.
    pub permitted_navigator: RefCell<Weak<Nav>>,
    /// Its next document comes from a reload (Navigation Timing's "reload" type).
    pub reloading: Cell<bool>,
    /// A top-level traversable's session storage, by storage key (HTML §12.2.3), when the
    /// embedder keeps none for it.
    pub session: RefCell<std::collections::HashMap<String, crate::storage::Area>>,
}

static NEXT_NAV: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// Navigables by id, for the WindowProxy objects of this thread's VMs.
    static NAVS: RefCell<std::collections::HashMap<u64, Weak<Nav>>> = RefCell::default();
}

impl Nav {
    pub(crate) fn new() -> Rc<Nav> {
        let nav = Rc::new(Nav {
            active: RefCell::new(Weak::new()),
            opener: RefCell::new(Weak::new()),
            auxiliary: Cell::new(false),
            closing: Cell::new(false),
            group: Cell::new(0),
            id: NEXT_NAV.fetch_add(1, Ordering::Relaxed),
            proxy: Cell::new(None),
            size: Cell::new((None, None)),
            position: Cell::new((0.0, 0.0)),
            popup: Cell::new(false),
            sandbox: Cell::new(0),
            permitted_navigator: RefCell::new(Weak::new()),
            entries: RefCell::default(),
            joint: Rc::default(),
            reloading: Cell::new(false),
            session: RefCell::default(),
        });
        NAVS.with(|m| {
            let mut m = m.borrow_mut();
            if m.len() >= 256 && m.len().is_power_of_two() {
                m.retain(|_, n| n.strong_count() > 0);
            }
            m.insert(nav.id, Rc::downgrade(&nav));
        });
        nav
    }
    pub fn host(&self) -> Option<Rc<Host>> {
        self.active.borrow().upgrade().filter(|h| !h.frames.borrow().destroyed)
    }
}

/// A child navigable of a window's document: its container element and its window.
pub struct Child {
    pub container: NodeId,
    pub nav: Rc<Nav>,
    pub host: Rc<Host>,
}

/// A wrapper for another origin's window made in this realm, and its Location wrapper.
pub struct Remote {
    nav: Weak<Nav>,
    window: ObjRef,
    location: Option<ObjRef>,
}

/// A window's place among the page's windows.
pub struct FrameState {
    /// Its realm in the page's VM.
    pub realm: u32,
    pub origin: FrameOrigin,
    /// The origin's domain (`document.domain`).
    pub domain: Domain,
    /// Its document's active sandboxing flag set (HTML §7.1.5).
    pub sandbox: crate::sandbox::Flags,
    /// The navigable it is shown in.
    pub nav: Rc<Nav>,
    /// The parent window and the container element in its document (None for the top).
    pub parent: Option<(Weak<Host>, NodeId)>,
    pub children: Vec<Child>,
    /// Every window of the page (for the collector and the event loop).
    pub family: Rc<RefCell<Vec<Weak<Host>>>>,
    pub depth: u32,
    /// The frame went away (its container was removed, or it navigated).
    pub destroyed: bool,
    pub remotes: Vec<Remote>,
    /// HTML §8.4.3: the ignore-destructive-writes counter.
    pub ignore_destructive: u32,
    /// The parser is a script-created one (document.open).
    pub script_parser: bool,
    /// Whether the embedder gives this page nested browsing contexts.
    pub nested: bool,
    /// The active document's resolved Blob URL entry or `srcdoc`, retained for reload.
    pub blob_document: Option<(Url, BlobDocument)>,
    /// The auxiliary top-level windows the page's scripts opened (shared by the family,
    /// which they join): this keeps them alive.
    pub popups: Rc<RefCell<Vec<Rc<Host>>>>,
    /// HTML §6.4.3 "last activation timestamp" (+∞: never activated).
    pub last_activation: f64,
    /// HTML §7.4.6.1 the document's unload counter is above 0: its navigable can't be
    /// navigated.
    pub unloading: bool,
    /// The global is a Window (not a worker's global scope): script sees it through the
    /// navigable's WindowProxy.
    pub window_scope: bool,
    /// The window's document is its navigable's initial about:blank document (HTML §7.1.4).
    pub initial_blank: bool,
    /// Its document stands for a response that isn't there, whose URL it has.
    pub error: bool,
    /// The window's document's identity in session history entries.
    pub doc_id: u64,
    /// HTML §7.2.4 the History object's state (its deserialized classic history API state).
    pub history_state: Value,
}

static NEXT_DOC: AtomicU64 = AtomicU64::new(1);

/// A new document identity (`FrameState::doc_id`).
pub fn new_doc_id() -> u64 {
    NEXT_DOC.fetch_add(1, Ordering::Relaxed)
}

impl Default for FrameState {
    fn default() -> Self {
        FrameState {
            realm: 0,
            origin: FrameOrigin::opaque(),
            domain: Domain::default(),
            sandbox: 0,
            nav: Nav::new(),
            parent: None,
            children: Vec::new(),
            family: Rc::default(),
            depth: 0,
            destroyed: false,
            remotes: Vec::new(),
            ignore_destructive: 0,
            script_parser: false,
            nested: false,
            blob_document: None,
            popups: Rc::default(),
            last_activation: f64::INFINITY,
            unloading: false,
            window_scope: false,
            initial_blank: false,
            error: false,
            doc_id: new_doc_id(),
            history_state: Value::Null,
        }
    }
}

impl FrameState {
    pub fn trace(&self, out: &mut Vec<ObjRef>) {
        out.extend(self.nav.proxy.get());
        if let Value::Object(o) = &self.history_state {
            out.push(*o);
        }
        for r in &self.remotes {
            out.push(r.window);
            out.extend(r.location);
        }
    }
}

/// Set up a page's top window (or a worker's global): its own family, navigable and origin.
pub fn init_top(h: &Rc<Host>) {
    let mut f = h.frames.borrow_mut();
    f.origin = FrameOrigin::of_url(&h.url.borrow());
    *f.nav.active.borrow_mut() = Rc::downgrade(h);
    f.family.borrow_mut().push(Rc::downgrade(h));
    f.nested = h.embedder.nested_browsing();
}

/// The windows of `h`'s page that are still there, top first.
pub fn family(h: &Host) -> Vec<Rc<Host>> {
    let fam = h.frames.borrow().family.clone();
    let mut out = Vec::new();
    fam.borrow_mut().retain(|w| match w.upgrade() {
        Some(x) => {
            if !x.frames.borrow().destroyed {
                out.push(x);
            }
            true
        }
        None => false,
    });
    out
}

/// The window of `h`'s page whose document is `doc`, if it is one (the page's windows
/// share their node store, so a document may be another window's).
pub fn doc_window(h: &Host, doc: u32) -> Option<Rc<Host>> {
    family(h).into_iter().find(|w| w.main() == doc)
}

/// Run `f` as the window whose document is `doc`, in its realm, when that is another window
/// of `h`'s page: the steps a mutation runs for the document's window (preparing scripts,
/// frames, fullscreen, focus) belong to the document's window, whichever window's code
/// made the change.
pub fn as_owner<T>(
    vm: &mut Vm,
    h: &Host,
    doc: u32,
    f: impl FnOnce(&mut Vm, &Host) -> JsResult<T>,
) -> JsResult<T> {
    if doc == h.main() {
        return f(vm, h);
    }
    match doc_window(h, doc) {
        Some(w) => {
            let realm = w.frames.borrow().realm;
            let mut f = Some(f);
            match vm.try_in_realm(realm, |vm| (f.take().expect("runs once"))(vm, &w)) {
                Some(r) => r,
                None => (f.take().expect("didn't run"))(vm, h),
            }
        }
        None => f(vm, h),
    }
}

pub fn origin(h: &Host) -> FrameOrigin {
    h.frames.borrow().origin.clone()
}

pub fn same_origin(a: &Host, b: &Host) -> bool {
    a.frames.borrow().origin.same(&b.frames.borrow().origin)
}

pub fn parent_of(h: &Host) -> Option<(Rc<Host>, NodeId)> {
    let f = h.frames.borrow();
    let (p, n) = f.parent.as_ref()?;
    let p = p.upgrade()?;
    Some((p, *n))
}

pub(crate) fn top_of(h: &Rc<Host>) -> Rc<Host> {
    let mut cur = h.clone();
    while let Some((p, _)) = parent_of(&cur) {
        cur = p;
    }
    cur
}

fn connected(d: &Document, x: NodeId) -> bool {
    d.is_connected(x)
}

/// The child windows in tree order of their containers (HTML §7.3.1.1 "document-tree child
/// navigables").
pub fn children(h: &Host) -> Vec<(NodeId, Rc<Host>)> {
    let mut kids: Vec<(NodeId, Rc<Host>)> =
        h.frames.borrow().children.iter().filter_map(|c| Some((c.container, c.nav.host()?))).collect();
    let Ok(docs) = h.docs.try_borrow() else { return kids };
    // Containers in shadow trees have child navigables, but not document-tree ones.
    if docs[h.main() as usize].has_shadow_trees() {
        kids.retain(|k| docs[h.main() as usize].tree_root(k.0) == Document::ROOT);
    }
    if kids.len() < 2 {
        return kids;
    }
    let order: Vec<NodeId> = docs[h.main() as usize]
        .descendants(Document::ROOT)
        .filter(|x| kids.iter().any(|k| k.0 == *x))
        .collect();
    kids.sort_by_key(|k| order.iter().position(|x| *x == k.0).unwrap_or(usize::MAX));
    kids
}

/// The WindowProxy of `target` as code of `acc`'s realm (the current one) sees it: the
/// global object if same origin, else the cross-origin wrapper.
pub fn proxy_for(vm: &mut Vm, acc: &Rc<Host>, target: &Rc<Host>) -> R {
    if target.frames.borrow().destroyed {
        return Ok(Value::Null);
    }
    let _ = acc;
    Ok(window_proxy(vm, target))
}

/// HTML §7.2.3 WindowProxy: the object script sees for window `h` (its navigable's
/// WindowProxy; a worker's global scope is itself).
pub fn window_proxy(vm: &mut Vm, h: &Host) -> Value {
    let Some(w) = h.window.get() else { return Value::Undefined };
    let nav = {
        let f = h.frames.borrow();
        if !f.window_scope {
            return Value::Object(w);
        }
        f.nav.clone()
    };
    if let Some(p) = nav.proxy.get() {
        return Value::Object(p);
    }
    let p = vm.new_window_proxy(w, nav.id);
    nav.proxy.set(Some(p));
    Value::Object(p)
}

/// Make window `h`'s WindowProxy stand for it (a new window in its navigable), and the
/// `this` of its realm's global code and its `globalThis`. Runs in `h`'s realm.
pub(crate) fn attach_proxy(vm: &mut Vm, h: &Host) {
    h.frames.borrow_mut().window_scope = true;
    let (Some(w), Some(p)) = (h.window.get(), h.frames.borrow().nav.proxy.get()) else {
        if let Value::Object(p) = window_proxy(vm, h) {
            vm.set_global_this(p);
            define_global_this(vm, p);
        }
        return;
    };
    vm.set_window_proxy_target(p, w);
    vm.set_global_this(p);
    define_global_this(vm, p);
}

fn define_global_this(vm: &mut Vm, p: ObjRef) {
    let g = vm.realm.global;
    vm.heap
        .obj_mut(g)
        .props
        .insert(PropKey::lit("globalThis"), bb_js::vm::heap::Prop::data(Value::Object(p), true, false, true));
}

/// The window shown in navigable `id`.
pub fn window_of_nav(id: u64) -> Option<Rc<Host>> {
    NAVS.with(|m| m.borrow().get(&id).and_then(Weak::upgrade))?.active.borrow().upgrade()
}

/// What a WindowProxy for navigable `id` stands for in the current realm
/// (`Vm::window_proxy_target`): the window shown in it, if same origin with the current
/// realm's, else this realm's cross-origin wrapper for it.
pub fn proxy_target(vm: &mut Vm, id: u64) -> Option<ObjRef> {
    let nav = NAVS.with(|m| m.borrow().get(&id).and_then(Weak::upgrade))?;
    let target = nav.active.borrow().upgrade()?;
    // The common case: a window's own code using `window`.
    if target.frames.borrow().realm == vm.cur_realm && !target.frames.borrow().destroyed {
        return target.window.get();
    }
    let acc = host(vm).ok()?;
    if same_origin_domain(&acc, &target) {
        return target.window.get();
    }
    match remote_window(vm, &acc, &nav) {
        Ok(Value::Object(o)) => Some(o),
        _ => None,
    }
}

/// A value going to script: a window's global object becomes its WindowProxy.
pub fn expose(vm: &mut Vm, v: Value) -> Value {
    let Value::Object(o) = v else { return v };
    // Platform objects (nodes and the rest) are never global objects.
    if matches!(vm.heap.obj(o).kind, bb_js::vm::heap::Kind::Host(_)) {
        return v;
    }
    let Some(realm) = vm.global_realm(o) else { return v };
    match vm.realm_host::<Host>(realm) {
        Some(h) if h.window.get() == Some(o) => window_proxy(vm, &h),
        _ => v,
    }
}

fn remote_index(acc: &Host, nav: &Rc<Nav>) -> Option<usize> {
    acc.frames.borrow().remotes.iter().position(|r| r.nav.upgrade().is_some_and(|n| Rc::ptr_eq(&n, nav)))
}

/// The cross-origin wrapper for `nav` in the current realm (`acc`'s), made once.
fn remote_window(vm: &mut Vm, acc: &Rc<Host>, nav: &Rc<Nav>) -> R {
    if let Some(i) = remote_index(acc, nav) {
        return Ok(Value::Object(acc.frames.borrow().remotes[i].window));
    }
    let id = acc.frames.borrow().remotes.len() as u64;
    let o = vm.new_host_object(None, CROSS_ORIGIN_WINDOW, id, true);
    // HTML §7.2.3.2-4: an immutable (null) prototype, and preventExtensions fails.
    vm.heap.obj_mut(o).immutable_proto = true;
    vm.heap.obj_mut(o).refuse_prevent_extensions = true;
    for name in ["window", "self", "frames"] {
        attr(vm, o, name, |_, c| Ok(c.this.clone()), None);
    }
    attr(
        vm,
        o,
        "closed",
        |vm, c| {
            let t = remote_target(vm, &c.this)?.1;
            Ok(Value::Bool(t.is_none_or(|t| t.frames.borrow().nav.closing.get())))
        },
        None,
    );
    attr(
        vm,
        o,
        "length",
        |vm, c| {
            let n = remote_target(vm, &c.this)?.1.map_or(0, |t| children(&t).len());
            Ok(Value::Number(n as f64))
        },
        None,
    );
    attr(
        vm,
        o,
        "parent",
        |vm, c| {
            let (acc, t) = remote_target(vm, &c.this)?;
            let Some(t) = t else { return Ok(Value::Null) };
            match parent_of(&t) {
                Some((p, _)) => proxy_for(vm, &acc, &p),
                None => Ok(c.this.clone()),
            }
        },
        None,
    );
    attr(
        vm,
        o,
        "top",
        |vm, c| {
            let (acc, t) = remote_target(vm, &c.this)?;
            let Some(t) = t else { return Ok(Value::Null) };
            let top = top_of(&t);
            proxy_for(vm, &acc, &top)
        },
        None,
    );
    attr(
        vm,
        o,
        "opener",
        |vm, c| {
            let (acc, t) = remote_target(vm, &c.this)?;
            match t.and_then(|t| crate::auxiliary::opener_of(&t)) {
                Some(op) => proxy_for(vm, &acc, &op),
                None => Ok(Value::Null),
            }
        },
        None,
    );
    attr(vm, o, "location", remote_location_get, Some(remote_location_set));
    op(vm, o, "postMessage", 1, |vm, c| {
        let (acc, t) = remote_target(vm, &c.this)?;
        let source = vm.realm_host::<Host>(vm.caller_realm).unwrap_or(acc);
        match t {
            Some(t) => crate::worker::post_message(vm, &source, &t, &c.args),
            None => Ok(Value::Undefined),
        }
    });
    op(vm, o, "close", 0, |vm, c| {
        let (acc, t) = remote_target(vm, &c.this)?;
        let source = vm.realm_host::<Host>(vm.caller_realm).unwrap_or(acc);
        if let Some(t) = t {
            crate::auxiliary::close(&source, &t);
        }
        Ok(Value::Undefined)
    });
    for name in ["focus", "blur"] {
        op(vm, o, name, 0, |vm, c| {
            remote_target(vm, &c.this)?;
            Ok(Value::Undefined)
        });
    }
    acc.frames.borrow_mut().remotes.push(Remote { nav: Rc::downgrade(nav), window: o, location: None });
    Ok(Value::Object(o))
}

/// A cross-origin wrapper's realm host and its window's host (None once it is gone).
fn remote_target(vm: &mut Vm, this: &Value) -> JsResult<(Rc<Host>, Option<Rc<Host>>)> {
    let this = &vm.unwrap_window_proxy(this);
    let Some((class, id)) = vm.host_data(this) else { return vm.type_error("Illegal invocation") };
    if class != CROSS_ORIGIN_WINDOW && class != CROSS_ORIGIN_LOCATION {
        return vm.type_error("Illegal invocation");
    }
    let acc = host(vm)?;
    let nav = acc.frames.borrow().remotes.get(id as usize).and_then(|r| r.nav.upgrade());
    Ok((acc, nav.and_then(|n| n.host())))
}

fn remote_location_get(vm: &mut Vm, c: NativeCall) -> R {
    let (acc, _) = remote_target(vm, &c.this)?;
    let this = vm.unwrap_window_proxy(&c.this);
    let Some((_, id)) = vm.host_data(&this) else { return Ok(Value::Undefined) };
    let id = id as usize;
    if let Some(l) = acc.frames.borrow().remotes.get(id).and_then(|r| r.location) {
        return Ok(Value::Object(l));
    }
    let o = vm.new_host_object(None, CROSS_ORIGIN_LOCATION, id as u64, true);
    // HTML §7.2.4 Location: an immutable (null) prototype, and preventExtensions fails.
    vm.heap.obj_mut(o).immutable_proto = true;
    vm.heap.obj_mut(o).refuse_prevent_extensions = true;
    attr(
        vm,
        o,
        "href",
        |vm, _| throw(vm, "SecurityError", "a cross-origin location can't be read"),
        Some(|vm, c| {
            let (acc, t) = remote_target(vm, &c.this)?;
            let href = rstr(vm, &c.arg(0))?;
            navigate_from(vm, &acc, t, &href, false)
        }),
    );
    op(vm, o, "replace", 1, |vm, c| {
        let (acc, t) = remote_target(vm, &c.this)?;
        let href = rstr(vm, &c.arg(0))?;
        navigate_from(vm, &acc, t, &href, true)
    });
    if let Some(r) = acc.frames.borrow_mut().remotes.get_mut(id) {
        r.location = Some(o);
    }
    Ok(Value::Object(o))
}

fn remote_location_set(vm: &mut Vm, c: NativeCall) -> R {
    let (acc, t) = remote_target(vm, &c.this)?;
    let href = rstr(vm, &c.arg(0))?;
    navigate_from(vm, &acc, t, &href, false)
}

/// Whether code of window `source` may navigate window `target`, sandboxing aside. HTML lets
/// it navigate any window it can name. As other browsers do, this allows only windows of
/// its own origin, its descendants, the windows the page opened, its top-level window's
/// opener and its top-level window, after user input or if a sandbox allows it explicitly (no
/// navigation of siblings of another origin, and no frame that takes the tab away by itself).
fn reachable(source: &Rc<Host>, target: &Rc<Host>) -> bool {
    if same_origin(source, target) {
        return true;
    }
    let mut up = parent_of(target);
    if up.is_none() {
        let top = top_of(source);
        return target.frames.borrow().nav.auxiliary.get()
            || Rc::ptr_eq(&top, source) && Rc::ptr_eq(source, target)
            || crate::auxiliary::opener_of(&top).is_some_and(|o| Rc::ptr_eq(&o, target))
            || Rc::ptr_eq(&top, target)
                && (crate::auxiliary::has_transient(source) || crate::sandbox::flags(source) != 0);
    }
    while let Some((p, _)) = up {
        if Rc::ptr_eq(&p, source) {
            return true;
        }
        up = parent_of(&p);
    }
    false
}

/// HTML §7.4.2.2 "navigate" `target` to `href` (parsed against `acc`'s document), asked by
/// `acc` through a cross-origin Location, if it may (`reachable`). `replace`: by `replace()`.
fn navigate_from(vm: &mut Vm, acc: &Rc<Host>, target: Option<Rc<Host>>, href: &str, replace: bool) -> R {
    let Some(t) = target else { return Ok(Value::Undefined) };
    let base = base_url(acc, acc.main());
    let Ok(url) = Url::parse_with_base(href, Some(&base)) else {
        return throw(vm, "SyntaxError", &format!("'{href}' is not a valid URL"));
    };
    if !Source::of(acc).may_navigate(&t) {
        return crate::sandbox::refuse_navigation(vm);
    }
    if !reachable(acc, &t) {
        acc.console.borrow_mut().push(format!(
            "navigation of a cross-origin window that isn't a descendant was blocked ({})",
            url.href()
        ));
        return Ok(Value::Undefined);
    }
    let replace = replace || crate::history::location_replaces(acc, &t);
    navigate_with(vm, acc, &t, url, replace);
    Ok(Value::Undefined)
}

/// Navigate window `t` to `url` (see [`navigate_by`]), replacing its current session history
/// entry if `replace`.
pub fn navigate_with(vm: &mut Vm, source: &Rc<Host>, t: &Rc<Host>, url: Url, replace: bool) {
    navigate_by(vm, source, t, url, replace.then_some(Kind::Replace), Initiation::default())
}

/// HTML §7.4.2.2 "navigate" window `t` to `url`, for code of window `source` (`by`: what
/// brought it about). `how`: whether it adds a session history entry or replaces the current
/// one (None: "auto"). A URL that differs from the document's only in its fragment is a
/// fragment navigation, done at once. Otherwise a frame's parent loads it in a task, and the
/// top window's navigation is the embedder's.
pub(crate) fn navigate_by(
    vm: &mut Vm,
    source: &Rc<Host>,
    t: &Rc<Host>,
    url: Url,
    how: Option<Kind>,
    by: Initiation,
) {
    start_navigation(vm, source, t, url, how, by, None)
}

/// WindowClient.navigate() (Service Workers §4.2.10) of window `t`, answering `reply` with the
/// client it ends up with (dropping `reply` rejects the call).
pub(crate) fn navigate_client(
    vm: &mut Vm,
    t: &Rc<Host>,
    url: Url,
    reply: crate::service_worker::NavigateReply,
) {
    // Mixed Content §4.4: a frame of a secure document doesn't load an insecure one.
    let secure_parent = parent_of(t).is_some_and(|(p, _)| p.url.borrow().scheme() == "https");
    if secure_parent && !crate::service_worker::potentially_trustworthy(&url) {
        return;
    }
    start_navigation(vm, t, t, url, None, Initiation::default(), Some(reply))
}

fn start_navigation(
    vm: &mut Vm,
    source: &Rc<Host>,
    t: &Rc<Host>,
    url: Url,
    how: Option<Kind>,
    by: Initiation,
    reply: Option<crate::service_worker::NavigateReply>,
) {
    if t.frames.borrow().destroyed || t.frames.borrow().unloading {
        return;
    }
    // Step 3. (The APIs that throw for this have checked it already.)
    if !Source::of(source).may_navigate(t) {
        source.console.borrow_mut().push(format!("the sandbox blocked a navigation to {}", url.href()));
        return;
    }
    let replace = match how {
        None => crate::history::auto_replaces(source, t, &url),
        // (The initial about:blank document never stays in the history.)
        Some(kind) => kind == Kind::Replace || t.frames.borrow().initial_blank,
    };
    if crate::history::is_fragment_navigation(t, &url) {
        crate::history::fragment_navigate(vm, t, url, replace, by);
        if let Some(reply) = reply {
            reply.finish(t);
        }
        return;
    }
    crate::navigation::abort_ongoing(vm, t);
    if t.frames.borrow().destroyed {
        return;
    }
    if crate::script_url::is(&url) {
        return crate::script_url::navigate(source, t, url, reply);
    }
    // A document from the network can't open the user's files.
    if url.scheme() == "file" && !matches!(source.url.borrow().scheme(), "file" | "about") {
        source
            .console
            .borrow_mut()
            .push(format!("a navigation to a local file was blocked ({})", url.href()));
        return;
    }
    let kind = if replace { Kind::Replace } else { Kind::Push };
    if !allowed_by_event(vm, source, t, kind, &url, by) {
        return;
    }
    let for_client = |target| match reply {
        Some(reply) => NavTarget::ForClient(Box::new(target), reply),
        None => target,
    };
    let handling = if replace { crate::history::Handling::Replace } else { crate::history::Handling::Push };
    match parent_of(t) {
        Some((p, container)) => {
            drop_planned(source, t);
            drop_queued(&p, container);
            let target = navigation_target(vm, source, url);
            if Rc::ptr_eq(source, &p) {
                crate::perf::container_navigation(&p, container);
            }
            let sandbox = crate::sandbox::creation_flags(&p, container);
            p.tasks.borrow_mut().push_back(Task::Navigate(container, for_client(target), handling, sandbox))
        }
        None if t.frames.borrow().nav.auxiliary.get() => {
            let target = navigation_target(vm, source, url);
            drop_queued_top(t);
            t.tasks.borrow_mut().push_back(Task::NavigateTop(for_client(target), handling))
        }
        None => {
            drop_planned(source, t);
            t.pending_submit.borrow_mut().take();
            *t.pending_navigation.borrow_mut() = Some((url.href(), replace));
        }
    }
}

/// The user follows a link or submits a form of window `source` that navigates window `t` to
/// `url`: what is done here before the embedder loads it.
pub(crate) fn user_navigates(
    vm: &mut Vm,
    source: &Rc<Host>,
    t: &Rc<Host>,
    url: &Url,
    post: bool,
    by: Initiation,
) -> UserNavigation {
    let gone = |t: &Host| t.frames.borrow().destroyed || t.frames.borrow().unloading;
    if gone(t) {
        return UserNavigation::Handled;
    }
    let replace = crate::history::auto_replaces(source, t, url);
    if !post && crate::history::is_fragment_navigation(t, url) {
        return match crate::history::fragment_navigate(vm, t, url.clone(), replace, by) {
            true => UserNavigation::Fragment,
            false => UserNavigation::Handled,
        };
    }
    crate::navigation::abort_ongoing(vm, t);
    let kind = if replace && !post { Kind::Replace } else { Kind::Push };
    if gone(t) || !allowed_by_event(vm, source, t, kind, url, by) {
        return UserNavigation::Handled;
    }
    UserNavigation::Continue
}

/// Fire the `navigate` event of a navigation of window `t` to another document, if it has one
/// (HTML §7.4.2.2 "navigate" step 23). Returns whether the navigation goes on.
fn allowed_by_event(vm: &mut Vm, source: &Host, t: &Rc<Host>, kind: Kind, url: &Url, by: Initiation) -> bool {
    // Fetch §2.1 "fetch scheme".
    let fetched = matches!(url.scheme(), "about" | "blob" | "data" | "file" | "http" | "https");
    if by.involvement == UserInvolvement::BrowserUi || !fetched || !same_origin_domain(source, t) {
        return true;
    }
    crate::navigation::fire_navigate(vm, t, kind, url, false, by) && !t.frames.borrow().unloading
}

/// A navigation of window `t` takes the place of a form submission that window `source` still
/// plans for it, as in the other browsers.
fn drop_planned(source: &Host, t: &Host) {
    let nav = Rc::downgrade(&t.frames.borrow().nav);
    source
        .tasks
        .borrow_mut()
        .retain(|task| !matches!(task, Task::Submit(_, planned, ..) if planned.ptr_eq(&nav)));
}

/// Whether window `h` still plans a form submission that navigates itself, which is later than
/// a navigation that waits for the embedder already.
pub fn plans_submission(h: &Host) -> bool {
    let nav = Rc::downgrade(&h.frames.borrow().nav);
    let tasks = h.tasks.borrow();
    tasks.iter().any(|task| matches!(task, Task::Submit(_, planned, ..) if planned.ptr_eq(&nav)))
}

/// Whether a waiting navigation is given up when another starts: that one is the navigable's
/// "ongoing navigation" then (HTML §7.4.2.2 "navigate"). A `javascript:` URL still runs, as in
/// other browsers, and a traversal goes on.
fn dropped_by_another(target: &NavTarget, handling: crate::history::Handling) -> bool {
    !target.is_script() && !matches!(handling, crate::history::Handling::Traverse(_))
}

/// Drop the navigations of the frame of `container` that wait in its parent `p`, as another
/// starts.
fn drop_queued(p: &Host, container: NodeId) {
    p.tasks.borrow_mut().retain(
        |t| !matches!(t, Task::Navigate(c, to, how, _) if *c == container && dropped_by_another(to, *how)),
    );
}

/// The same for the navigations of an auxiliary window `t`, which wait in its own tasks.
fn drop_queued_top(t: &Host) {
    t.tasks
        .borrow_mut()
        .retain(|task| !matches!(task, Task::NavigateTop(to, how) if dropped_by_another(to, *how)));
}

/// Whether `url` "matches about:blank" (URL §4.6): whatever its query and fragment.
pub(crate) fn matches_blank(url: &Url) -> bool {
    url.scheme() == "about" && url.pathname() == "blank"
}

/// HTML §7.4.2.4 "stop loading" navigable of window `h` (`window.stop()`): its ongoing
/// navigation is dropped, and its document is aborted.
pub fn stop_loading(vm: &mut Vm, h: &Rc<Host>) {
    if h.frames.borrow().destroyed {
        return;
    }
    crate::navigation::abort_ongoing(vm, h);
    drop_navigation(h);
    abort_document(vm, h);
}

/// Drop the ongoing navigation of window `h`'s navigable: a top-level window's own, an
/// auxiliary window's queued one, a frame's queued in its parent.
pub(crate) fn drop_navigation(h: &Rc<Host>) {
    h.pending_navigation.borrow_mut().take();
    h.tasks.borrow_mut().retain(|t| !matches!(t, Task::NavigateTop(..)));
    if let Some((p, container)) = parent_of(h) {
        p.tasks.borrow_mut().retain(|t| !matches!(t, Task::Navigate(c, ..) if *c == container));
        crate::loader::wake(&p);
    }
    // Its load event may have waited for the other document.
    crate::loader::wake(h);
}

/// HTML "abort a document": its frames' documents first, then its own fetches (the fetch
/// group is terminated) and EventSources. Runs each window's part in its realm.
fn abort_document(vm: &mut Vm, h: &Rc<Host>) {
    for (_, child) in children(h) {
        abort_document(vm, &child);
    }
    let realm = h.frames.borrow().realm;
    let _ = vm.try_in_realm(realm, |vm| {
        crate::image::stop_queued(h);
        crate::net::terminate_fetch_group(vm, h);
        crate::eventsource::stop_all(h);
    });
}

/// HTML §7.4.3: reload reuses the document URL record's resolved Blob entry,
/// rather than reparsing its string against a store that may have been revoked.
pub fn reload(vm: &mut Vm, source: &Rc<Host>, target: &Rc<Host>, mut by: Initiation) {
    if target.frames.borrow().destroyed || target.frames.borrow().unloading {
        return;
    }
    if !Source::of(source).may_navigate(target) {
        source.console.borrow_mut().push("the sandbox blocked a reload".into());
        return;
    }
    let url = target.url.borrow().clone();
    if by.state.is_none() {
        by.state = crate::history::current_entry(target).map(|e| e.nav_state.borrow().clone());
    }
    if !crate::navigation::fire_navigate(vm, target, Kind::Reload, &url, false, by) {
        return;
    }
    target.frames.borrow().nav.reloading.set(true);
    let snapshot = target.frames.borrow().blob_document.clone();
    let request = match snapshot {
        Some((url, document)) => NavTarget::Blob { url, document: Some(document) },
        None => navigation_target(vm, source, url.clone()),
    };
    drop_planned(source, target);
    let handling = crate::history::Handling::Reload;
    match parent_of(target) {
        Some((parent, container)) => {
            drop_queued(&parent, container);
            let sandbox = crate::sandbox::creation_flags(&parent, container);
            parent.tasks.borrow_mut().push_back(Task::Navigate(container, request, handling, sandbox));
        }
        None if target.frames.borrow().nav.auxiliary.get() => {
            drop_queued_top(target);
            target.tasks.borrow_mut().push_back(Task::NavigateTop(request, handling));
        }
        None => {
            target.pending_submit.borrow_mut().take();
            *target.pending_navigation.borrow_mut() = Some((url.href(), true));
        }
    }
}

/// HTML §7.4 / URL §4.5: resolve the Blob entry before returning to author code.
/// The queued document owns native bytes/origin, not an untraced managed value.
pub(crate) fn navigation_target(vm: &Vm, source: &Rc<Host>, url: Url) -> NavTarget {
    if matches!(url.scheme(), "http" | "https") {
        // HTML §7.4.2.2 "navigate": the request's referrer is the initiating document (with
        // its referrer policy), and Fetch Metadata §2.4 says how its site relates.
        let mut headers = Vec::new();
        if crate::service_worker::potentially_trustworthy(&url) {
            headers.push(("Sec-Fetch-Site".into(), fetch_site(source, &origin(source), &url).into()));
        }
        let request = Box::new(crate::net::HttpRequest {
            method: "GET".into(),
            url,
            headers,
            body: None,
            credentials: crate::net::Credentials::Include,
            allowed_origin: None,
            redirect: crate::net::RedirectMode::Follow,
            cache: crate::net::CacheMode::Default,
            referrer: Some(source.url.borrow().clone()),
            referrer_policy: crate::net::document_referrer_policy(source).unwrap_or_default(),
            keepalive: false,
            site_for_cookies: None,
        });
        return NavTarget::Request(request, None);
    }
    if crate::script_url::is(&url) {
        return crate::script_url::target(source, url);
    }
    if url.scheme() != "blob" {
        // An about:blank document's fallback base URL is its initiator's base URL.
        let base = matches_blank(&url).then(|| base_url(source, source.main()));
        return NavTarget::Url(url, Initiator { base, ..Initiator::of(source) });
    }
    let document = crate::blob::resolve_url_entry(source, &url).and_then(|(entry, origin, policies)| {
        let (bytes, content_type, _) = crate::blob::blob_data(vm, &entry)?;
        let initiator = Initiator { policies, ..Initiator::own(origin) };
        Some(BlobDocument { bytes: bytes.into(), content_type, initiator })
    });
    NavTarget::Blob { url, document }
}

/// A document that is shown from memory: a blob URL's or a `srcdoc` attribute's.
#[derive(Clone, Debug)]
pub struct BlobDocument {
    bytes: std::sync::Arc<[u8]>,
    content_type: String,
    initiator: Initiator,
}

/// The window `name` stands for as the target of window `source`'s hyperlink or form, if it
/// is there and `source` may navigate it (HTML §7.3.1.7).
pub(crate) fn existing_target(source: &Rc<Host>, name: &str) -> Option<Rc<Host>> {
    let target = match name.to_ascii_lowercase().as_str() {
        "" | "_self" => Some(source.clone()),
        "_parent" => Some(parent_of(source).map_or_else(|| source.clone(), |(p, _)| p)),
        "_top" => Some(top_of(source)),
        "_blank" => None,
        _ => family(source).into_iter().find(|host| host.misc_str("window.name") == name),
    }?;
    (Source::of(source).may_navigate(&target) && reachable(source, &target)).then_some(target)
}

/// HTML §4.10.21.3 "plan to navigate": a second submission of this form
/// replaces its previous planned task. The request bytes were captured already.
pub(crate) fn submit_form(
    source: &Rc<Host>,
    form: NodeRef,
    mut submission: crate::form_submission::FormSubmission,
    by: Initiation,
) {
    drop_submissions(source, |previous| previous == form);
    let Some(target) = existing_target(source, &submission.target) else { return };
    if crate::script_url::is(&submission.url) {
        return crate::script_url::submit(source, &target, submission.url);
    }
    // §4.10.21.3 "submit": a document's own form replaces it until it is completely loaded.
    // (A POST to the document's own URL adds an entry, as in other browsers: it is another
    // page's request.)
    submission.replace = Rc::ptr_eq(source, &target) && !target.loading.completed.get()
        || submission.post.is_none() && crate::history::auto_replaces(source, &target, &submission.url);
    if parent_of(&target).is_none() {
        target.pending_navigation.borrow_mut().take();
    }
    let nav = Rc::downgrade(&target.frames.borrow().nav);
    source.tasks.borrow_mut().push_back(Task::Submit(form, nav, submission, Box::new(by)));
}

/// Drop window `h`'s planned submissions of the forms that `which` chooses. The documents they
/// would have replaced may go on to their load events.
pub(crate) fn drop_submissions(h: &Host, which: impl Fn(NodeRef) -> bool) {
    let mut targets = Vec::new();
    h.tasks.borrow_mut().retain(|task| match task {
        Task::Submit(form, nav, ..) if which(*form) => {
            targets.push(nav.clone());
            false
        }
        _ => true,
    });
    for t in targets.iter().filter_map(|nav| nav.upgrade()?.host()) {
        crate::loader::wake(&t);
    }
}

/// Fetch Metadata §2.4 `Sec-Fetch-Site` of a request from `initiator` to `url`.
pub(crate) fn fetch_site(h: &Host, initiator: &FrameOrigin, url: &Url) -> &'static str {
    let FrameOrigin::Tuple(o) = initiator else { return "cross-site" };
    if FrameOrigin::of_url(url).same(initiator) {
        return "same-origin";
    }
    match Url::parse(&o.serialize()) {
        Ok(i) if h.embedder.same_site(&i, url) => "same-site",
        _ => "cross-site",
    }
}

/// The site after a redirect to `next` from a request whose site was `site` and whose
/// URL was `first` (Fetch Metadata §2.4: any URL less related to the initiator lowers it;
/// the first URL stands for the initiator here).
fn redirected_site(h: &Host, site: &str, first: &Url, next: &Url) -> &'static str {
    match site {
        "same-origin" if FrameOrigin::of_url(next).same(&FrameOrigin::of_url(first)) => "same-origin",
        "same-origin" | "same-site" if h.embedder.same_site(first, next) => "same-site",
        _ => "cross-site",
    }
}

/// The task of a planned submission: navigate the window that navigable `target` shows.
pub(crate) fn submit_now(
    vm: &mut Vm,
    source: &Rc<Host>,
    form: NodeRef,
    target: Weak<Nav>,
    submission: crate::form_submission::FormSubmission,
    by: Initiation,
) -> JsResult<()> {
    let Some(target) = target.upgrade().and_then(|nav| nav.host()) else { return Ok(()) };
    if !with_doc(vm, source, form.doc, |doc| doc.is_connected(form.id))? {
        crate::loader::wake(&target);
        return Ok(());
    }
    if target.frames.borrow().destroyed || target.frames.borrow().unloading {
        return Ok(());
    }
    if submission.post.is_none() && crate::history::is_fragment_navigation(&target, &submission.url) {
        crate::history::fragment_navigate(vm, &target, submission.url, submission.replace, by);
        crate::loader::wake(&target);
        return Ok(());
    }
    if crate::violation::blocks_form(vm, source, &submission.url) {
        crate::loader::wake(&target);
        return Ok(());
    }
    crate::navigation::abort_ongoing(vm, &target);
    let kind = if submission.replace { Kind::Replace } else { Kind::Push };
    if target.frames.borrow().destroyed || !allowed_by_event(vm, source, &target, kind, &submission.url, by) {
        crate::loader::wake(&target);
        return Ok(());
    }
    if parent_of(&target).is_none() && !target.frames.borrow().nav.auxiliary.get() {
        // The tab's page: the embedder loads it.
        target.pending_navigation.borrow_mut().take();
        *target.pending_submit.borrow_mut() = Some(submission);
        // (Its load event waited for the submission.)
        crate::loader::wake(&target);
        return Ok(());
    }
    let request = if matches!(submission.url.scheme(), "http" | "https") {
        let (method, mut headers, body) = match submission.post {
            Some(post) => (
                "POST",
                vec![
                    ("Content-Type".into(), post.content_type),
                    ("Origin".into(), origin(source).serialize()),
                ],
                Some(post.body),
            ),
            None => ("GET", Vec::new(), None),
        };
        if crate::service_worker::potentially_trustworthy(&submission.url) {
            headers
                .push(("Sec-Fetch-Site".into(), fetch_site(source, &origin(source), &submission.url).into()));
        }
        let request = Box::new(crate::net::HttpRequest {
            method: method.into(),
            url: submission.url,
            headers,
            body,
            credentials: crate::net::Credentials::Include,
            allowed_origin: None,
            redirect: crate::net::RedirectMode::Follow,
            cache: crate::net::CacheMode::Default,
            referrer: Some(source.url.borrow().clone()),
            referrer_policy: crate::net::document_referrer_policy(source).unwrap_or_default(),
            keepalive: false,
            site_for_cookies: None,
        });
        NavTarget::Request(request, Some(Rc::downgrade(source)))
    } else {
        NavTarget::Url(submission.url, Initiator::of(source))
    };
    let handling = match submission.replace {
        true => crate::history::Handling::Replace,
        false => crate::history::Handling::Push,
    };
    let Some((parent, container)) = parent_of(&target) else {
        // A window that script opened.
        drop_queued_top(&target);
        let realm = target.frames.borrow().realm;
        return vm
            .try_in_realm(realm, |vm| crate::auxiliary::navigate_now(vm, &target, request, handling))
            .unwrap_or(Ok(()));
    };
    let realm = parent.frames.borrow().realm;
    let sandbox = crate::sandbox::creation_flags(&parent, container);
    drop_queued(&parent, container);
    vm.try_in_realm(realm, |vm| navigate_now(vm, &parent, container, request, handling, sandbox))
        .unwrap_or(Ok(()))
}

/// What a frame navigates to.
#[derive(Debug)]
pub enum NavTarget {
    /// Any other URL, with who asked for it.
    Url(Url, Initiator),
    /// A `javascript:` URL, and whether a container's `src` attribute asked for it as the
    /// container was inserted.
    Script {
        url: Url,
        /// Who asks (none may, if its own scripts are off).
        by: Option<crate::script_url::Asker>,
        initial: bool,
    },
    /// An iframe's `srcdoc` attribute.
    Srcdoc(String),
    /// A request, and the window whose form it submits: that one's form-action directives are
    /// about redirects too.
    Request(Box<crate::net::HttpRequest>, Option<Weak<Host>>),
    Blob {
        url: Url,
        document: Option<BlobDocument>,
    },
    /// A service worker's WindowClient.navigate(), which hears about the new document.
    ForClient(Box<NavTarget>, crate::service_worker::NavigateReply),
}

impl NavTarget {
    /// The target proper, and who waits for its document.
    pub(crate) fn split(self) -> (NavTarget, Option<crate::service_worker::NavigateReply>) {
        match self {
            NavTarget::ForClient(t, reply) => (*t, Some(reply)),
            t => (t, None),
        }
    }

    pub(crate) fn is_script(&self) -> bool {
        match self {
            NavTarget::ForClient(t, _) => t.is_script(),
            t => matches!(t, NavTarget::Script { .. }),
        }
    }

    /// What a reload of the document in a frame of `h` shows again without a fetch: a blob
    /// URL's, a `srcdoc` attribute's, a data: URL's or an about:blank document (HTML §7.4.1.1, a document state's resource).
    pub(crate) fn snapshot(&self, h: &Host) -> Option<(Url, BlobDocument)> {
        match self {
            NavTarget::Blob { url, document: Some(document) } => Some((url.clone(), document.clone())),
            NavTarget::Srcdoc(s) => {
                let document = BlobDocument {
                    bytes: s.as_bytes().into(),
                    content_type: "text/html;charset=UTF-8".into(),
                    initiator: Initiator::of(h),
                };
                Some((Url::parse("about:srcdoc").ok()?, document))
            }
            // Another traversal to it gives it the same origin and base URL.
            NavTarget::Url(url, initiator) if matches_blank(url) => {
                let document = BlobDocument {
                    bytes: Vec::new().into(),
                    content_type: "text/html".into(),
                    initiator: initiator.clone(),
                };
                Some((url.clone(), document))
            }
            // Nor do a data: URL's policies change (its document state's history policy container).
            NavTarget::Url(url, initiator) if url.scheme() == "data" => {
                let (content_type, body) = data_url(url)?;
                let initiator = initiator.clone().with_origin(FrameOrigin::opaque());
                Some((url.clone(), BlobDocument { bytes: body.into(), content_type, initiator }))
            }
            _ => None,
        }
    }
}

// ---- the cross-origin wrappers' exotic internal methods (HTML §7.2.3) ----

/// CrossOriginProperties (HTML §7.2.1.3.1) of a WindowProxy or Location.
fn allowed(class: u32, name: &str) -> bool {
    if class == CROSS_ORIGIN_LOCATION {
        return matches!(name, "href" | "replace");
    }
    matches!(
        name,
        "window"
            | "self"
            | "location"
            | "close"
            | "closed"
            | "focus"
            | "blur"
            | "frames"
            | "length"
            | "top"
            | "opener"
            | "parent"
            | "postMessage"
    )
}

/// [[GetOwnProperty]]: child windows by index, the allowed members (ordinary own
/// properties), `then` and the well-known symbols as undefined; anything else throws.
pub fn exotic_get_own(vm: &mut Vm, this: ObjRef, class: u32, k: &PropKey) -> JsResult<Option<PropDesc>> {
    match k {
        PropKey::Index(i) if class == CROSS_ORIGIN_WINDOW => {
            let (acc, t) = remote_target(vm, &Value::Object(this))?;
            let kid = t.and_then(|t| children(&t).into_iter().nth(*i as usize));
            match kid {
                Some((_, kid)) => {
                    let v = proxy_for(vm, &acc, &kid)?;
                    Ok(Some(PropDesc::data(v, false, false, true)))
                }
                None => throw(vm, "SecurityError", "cross-origin access was blocked"),
            }
        }
        PropKey::Sym(_) => Ok(None),
        _ => {
            let name = k.display();
            if name == "then" || allowed(class, &name) {
                Ok(None)
            } else {
                throw(
                    vm,
                    "SecurityError",
                    &format!("access to '{name}' of a cross-origin object was blocked"),
                )
            }
        }
    }
}

pub fn exotic_keys(vm: &mut Vm, this: ObjRef, class: u32) -> JsResult<Vec<PropKey>> {
    if class != CROSS_ORIGIN_WINDOW {
        return Ok(Vec::new());
    }
    let (_, t) = remote_target(vm, &Value::Object(this))?;
    let n = t.map_or(0, |t| children(&t).len());
    Ok((0..n as u32).map(PropKey::Index).collect())
}

/// [[Set]]: only through the `location` (and Location `href`) setters.
pub fn exotic_set(vm: &mut Vm, class: u32, k: &PropKey) -> JsResult<Option<bool>> {
    let name = k.display();
    let ok = match class {
        CROSS_ORIGIN_LOCATION => name == "href",
        _ => name == "location",
    };
    if ok && !matches!(k, PropKey::Sym(_) | PropKey::Index(_)) {
        return Ok(None);
    }
    throw(vm, "SecurityError", &format!("setting '{name}' on a cross-origin object was blocked"))
}

pub fn exotic_refuse(vm: &mut Vm) -> JsResult<Option<bool>> {
    throw(vm, "SecurityError", "cross-origin objects can't be changed")
}

// ---- the Window members about frames (HTML §7.2.2) ----

pub fn parent_getter(vm: &mut Vm, _c: NativeCall) -> R {
    let h = host(vm)?;
    // "If navigable is null, then return null."
    if h.frames.borrow().destroyed {
        return Ok(Value::Null);
    }
    match parent_of(&h) {
        Some((p, _)) => proxy_for(vm, &h, &p),
        None => Ok(window_proxy(vm, &h)),
    }
}

pub fn top_getter(vm: &mut Vm, _c: NativeCall) -> R {
    let h = host(vm)?;
    if h.frames.borrow().destroyed {
        return Ok(Value::Null);
    }
    let t = top_of(&h);
    proxy_for(vm, &h, &t)
}

pub fn length_getter(vm: &mut Vm, _c: NativeCall) -> R {
    let h = host(vm)?;
    Ok(Value::Number(children(&h).len() as f64))
}

/// HTML §7.2.2.1 frameElement: the container, if same origin.
pub fn frame_element_getter(vm: &mut Vm, _c: NativeCall) -> R {
    let h = host(vm)?;
    match parent_of(&h) {
        Some((p, container)) if same_origin_domain(&h, &p) => {
            let realm = p.frames.borrow().realm;
            vm.try_in_realm(realm, |vm| wrap(vm, &p, NodeRef { doc: p.main(), id: container }))
                .unwrap_or(Ok(Value::Null))
        }
        _ => Ok(Value::Null),
    }
}

/// The closed attribute (HTML §7.2.2.1): the window's navigable went away or is closing.
pub fn closed_getter(vm: &mut Vm, _c: NativeCall) -> R {
    let h = host(vm)?;
    let f = h.frames.borrow();
    Ok(Value::Bool(f.destroyed || f.nav.closing.get()))
}

/// A child window by index (the WindowProxy's indexed properties, served by the
/// WindowProperties object here).
pub fn child_by_index(vm: &mut Vm, i: u32) -> JsResult<Option<Value>> {
    let h = host(vm)?;
    let kid = children(&h).into_iter().nth(i as usize);
    match kid {
        Some((_, k)) => proxy_for(vm, &h, &k).map(Some),
        None => Ok(None),
    }
}

/// A child window by its name (HTML §7.2.2.3 "document-tree child navigable target name
/// property set").
pub fn child_by_name(vm: &mut Vm, name: &str) -> JsResult<Option<Value>> {
    if name.is_empty() {
        return Ok(None);
    }
    let h = host(vm)?;
    let kid = children(&h).into_iter().find(|(_, k)| k.misc_str("window.name") == name);
    match kid {
        Some((_, k)) => proxy_for(vm, &h, &k).map(Some),
        None => Ok(None),
    }
}

pub fn child_count(h: &Host) -> usize {
    children(h).len()
}

pub fn child_names(h: &Host) -> Vec<String> {
    children(h).into_iter().map(|(_, k)| k.misc_str("window.name")).filter(|n| !n.is_empty()).collect()
}

/// HTML §7.1.1 "same origin-domain": whether code of one window may reach into the other
/// (their documents' origins, and the domains `document.domain` gave them).
pub fn same_origin_domain(a: &Host, b: &Host) -> bool {
    if std::ptr::eq(a, b) {
        return true;
    }
    let (a, b) = (a.frames.borrow(), b.frames.borrow());
    reaches((&a.origin, &a.domain), (&b.origin, &b.domain))
}

fn reaches(a: (&FrameOrigin, &Domain), b: (&FrameOrigin, &Domain)) -> bool {
    match (a.0, b.0, &*a.1.borrow(), &*b.1.borrow()) {
        (
            FrameOrigin::Tuple(Origin::Tuple(x, ..)),
            FrameOrigin::Tuple(Origin::Tuple(y, ..)),
            Some(dx),
            Some(dy),
        ) => x == y && dx == dy,
        (x, y, None, None) => x.same(y),
        _ => false,
    }
}

/// Swap a frame window's document with `doc` (an embedder lends documents to the windows
/// while scripts run, and takes them back for layout).
pub fn swap_document(h: &Host, doc: &mut Document) {
    if let Ok(mut docs) = h.docs.try_borrow_mut() {
        std::mem::swap(&mut docs[h.main() as usize], doc);
    }
}

/// The container element's window, if it has one.
pub fn child_of(h: &Host, container: NodeId) -> Option<Rc<Host>> {
    h.frames.borrow().children.iter().find(|c| c.container == container).and_then(|c| c.nav.host())
}

/// HTMLIFrameElement / HTMLFrameElement contentWindow.
pub fn content_window(vm: &mut Vm, c: NativeCall) -> R {
    let (h, n) = this_node(vm, &c.this, crate::class::C::HTMLElement)?;
    // (The element can be in another window's document than its interface.)
    let Some(w) = doc_window(&h, n.doc) else { return Ok(Value::Null) };
    match child_of(&w, n.id) {
        Some(k) => proxy_for(vm, &h, &k),
        None => Ok(Value::Null),
    }
}

/// The WindowProxy of iframe `n`'s content navigable, if it has one (for Document's named
/// getter, HTML §3.1.6).
pub fn iframe_window(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<Option<Value>> {
    let Some(w) = doc_window(h, n.doc) else { return Ok(None) };
    if n.doc != w.main() {
        return Ok(None);
    }
    match child_of(&w, n.id) {
        Some(k) => proxy_for(vm, &w, &k).map(Some),
        None => Ok(None),
    }
}

/// contentDocument: the child's document, if same origin (HTML §4.8.5).
pub fn content_document(vm: &mut Vm, c: NativeCall) -> R {
    let (h, n) = this_node(vm, &c.this, crate::class::C::HTMLElement)?;
    // (The element can be in another window's document than its interface.)
    let Some(h) = doc_window(&h, n.doc) else { return Ok(Value::Null) };
    match child_of(&h, n.id) {
        Some(k) if same_origin_domain(&h, &k) => {
            let realm = k.frames.borrow().realm;
            vm.try_in_realm(realm, |vm| wrap(vm, &k, NodeRef { doc: k.main(), id: Document::ROOT }))
                .unwrap_or(Ok(Value::Null))
        }
        _ => Ok(Value::Null),
    }
}

/// getSVGDocument() of iframe, embed and object (HTML §4.8, embedded content, "getting the
/// element's SVG document"): the content document if it's same origin and an SVG document
/// (its type is image/svg+xml), else null.
pub fn get_svg_document(vm: &mut Vm, c: NativeCall) -> R {
    let (h, n) = this_node(vm, &c.this, crate::class::C::HTMLElement)?;
    // (The element can be in another window's document than its interface.)
    let Some(h) = doc_window(&h, n.doc) else { return Ok(Value::Null) };
    match child_of(&h, n.id) {
        Some(k) if same_origin_domain(&h, &k) => {
            let svg = k.doc_types.borrow().get(k.main() as usize).is_some_and(|t| t == "image/svg+xml");
            if !svg {
                return Ok(Value::Null);
            }
            let realm = k.frames.borrow().realm;
            vm.try_in_realm(realm, |vm| wrap(vm, &k, NodeRef { doc: k.main(), id: Document::ROOT }))
                .unwrap_or(Ok(Value::Null))
        }
        _ => Ok(Value::Null),
    }
}

// ---- creating, loading and destroying frames ----

/// An embedder for a frame's window when the page's embedder has none of its own: it
/// fetches and keeps time like the page, but has no layout, keeps localStorage in memory and
/// sees no cookies unless the frame is same origin with the page (so another site's frame
/// never reads the page's storage).
struct FrameEmbedder {
    page: Rc<dyn Embedder>,
    same_as_page: bool,
    /// An auxiliary top-level window: its viewport is the size window.open asked for, else
    /// the page's.
    top_level: bool,
    size: (Option<f64>, Option<f64>),
    /// A frame's container element.
    container: Option<FrameContainer>,
}

/// A frame's container element, for an embedder without layout to size the frame's viewport.
pub struct FrameContainer {
    nodes: std::rc::Weak<crate::host::Nodes>,
    doc: u32,
    node: NodeId,
}

impl FrameContainer {
    /// Container `node` in `parent`'s document.
    pub fn new(parent: &Host, node: NodeId) -> FrameContainer {
        FrameContainer { nodes: Rc::downgrade(&parent.nodes), doc: parent.main(), node }
    }

    /// The frame's viewport: its container's content box, which is the container's computed
    /// `width` and `height` (as `styles` computes them) when they're lengths in px (with no
    /// layout, other values aren't resolved), else the 300×150 default size of a replaced
    /// element (CSS 2 §10.3.2, §10.6.2); a container with `display: none` has no box, so
    /// its frame's viewport is empty.
    pub fn viewport(&self, styles: &dyn Embedder) -> (f64, f64) {
        let mut size = (300.0, 150.0);
        let Some(nodes) = self.nodes.upgrade() else { return size };
        let Ok(docs) = nodes.docs.try_borrow() else { return size };
        let Some(d) = docs.get(self.doc as usize) else { return size };
        let px = |v: &str| v.strip_suffix("px").and_then(|n| n.trim().parse::<f64>().ok());
        for (name, value) in styles.computed_style(d, self.node) {
            match name.as_str() {
                "display" if value == "none" => return (0.0, 0.0),
                "width" => size.0 = px(&value).unwrap_or(size.0),
                "height" => size.1 = px(&value).unwrap_or(size.1),
                _ => {}
            }
        }
        size
    }
}

impl Embedder for FrameEmbedder {
    fn decode_html(
        &self,
        bytes: &[u8],
        content_type: &str,
        parent_encoding: Option<&'static encoding_rs::Encoding>,
    ) -> (String, &'static encoding_rs::Encoding) {
        self.page.decode_html(bytes, content_type, parent_encoding)
    }
    fn fetch_script(&self, url: &Url) -> Result<String, String> {
        self.page.fetch_script(url)
    }
    fn fetch_script_response(&self, url: &Url) -> Result<(String, Option<crate::net::HttpResponse>), String> {
        self.page.fetch_script_response(url)
    }
    fn now_ms(&self) -> f64 {
        self.page.now_ms()
    }
    fn time_origin_ms(&self) -> f64 {
        self.page.time_origin_ms()
    }
    fn prefers_dark(&self) -> bool {
        self.page.prefers_dark()
    }
    fn viewport(&self) -> (f64, f64) {
        if self.top_level {
            let (w, h) = self.page.viewport();
            (self.size.0.unwrap_or(w), self.size.1.unwrap_or(h))
        } else {
            self.container.as_ref().map_or((300.0, 150.0), |c| c.viewport(&*self.page))
        }
    }
    fn user_agent(&self) -> String {
        self.page.user_agent()
    }
    fn open_auxiliary(&self, url: &Url, activated: bool) -> crate::host::OpenDisposition {
        self.page.open_auxiliary(url, activated)
    }
    fn test_driver(&self) -> bool {
        self.page.test_driver()
    }
    fn fetch_sync(&self, req: crate::net::HttpRequest) -> Result<crate::net::HttpResponse, String> {
        self.page.fetch_sync(req)
    }
    fn same_site(&self, a: &Url, b: &Url) -> bool {
        self.page.same_site(a, b)
    }
    fn worker_net(&self) -> Option<std::sync::Arc<dyn crate::worker::WorkerNet>> {
        self.page.worker_net()
    }
    fn storage_partition(&self) -> String {
        self.page.storage_partition()
    }
    fn preloads_images(&self) -> bool {
        self.page.preloads_images()
    }
    fn preloads_stylesheets(&self) -> bool {
        self.page.preloads_stylesheets()
    }
    fn integrity_policies(&self, url: &Url, policies: &Rc<crate::integrity_policy::Policies>) {
        self.page.integrity_policies(url, policies);
    }
    fn image_bitmap(&self, url: &Url) -> Option<bb_image::Image> {
        self.page.image_bitmap(url)
    }
    fn waker(&self) -> Option<crate::worker::Waker> {
        self.page.waker()
    }
    fn has_storage(&self) -> bool {
        self.same_as_page && self.page.has_storage()
    }
    fn with_storage_area(&self, f: &mut dyn FnMut(&mut crate::storage::Area) -> bool) {
        if self.same_as_page {
            self.page.with_storage_area(f)
        }
    }
    fn cookie(&self) -> String {
        if self.same_as_page {
            self.page.cookie()
        } else {
            String::new()
        }
    }
    fn set_cookie(&self, cookie: &str) {
        if self.same_as_page {
            self.page.set_cookie(cookie)
        }
    }
    fn nested_browsing(&self) -> bool {
        self.page.nested_browsing()
    }
}

/// A new window shown in `nav`, with a new realm: for `container` in `parent`'s document,
/// or, with no container, a top-level window `parent`'s page opened (an auxiliary one).
/// `sandbox`: the document's sandboxing flags but for its policies' (HTML §7.1.5); an
/// opaque origin of its own can be one of them.
pub(crate) fn create_host(
    vm: &mut Vm,
    parent: &Rc<Host>,
    container: Option<NodeId>,
    nav: Rc<Nav>,
    url: Url,
    initiator: Initiator,
    sandbox: crate::sandbox::Flags,
) -> Option<Rc<Host>> {
    let sandbox = sandbox | initiator.policies.sandbox;
    let base = initiator.base.clone();
    let Initiator { origin, domain, policies, .. } =
        if sandbox & crate::sandbox::ORIGIN != 0 && !initiator.settled {
            initiator.with_origin(FrameOrigin::opaque())
        } else {
            initiator
        };
    let (family, popups, depth) = {
        let f = parent.frames.borrow();
        (f.family.clone(), f.popups.clone(), if container.is_some() { f.depth + 1 } else { 0 })
    };
    // A navigation replaces the active window of an existing navigable, so its
    // outgoing host is not an additional child navigable against the page limit.
    let windows = family
        .borrow()
        .iter()
        .filter_map(Weak::upgrade)
        .filter(|host| {
            let state = host.frames.borrow();
            !state.destroyed && !Rc::ptr_eq(&state.nav, &nav)
        })
        .count();
    if depth > MAX_DEPTH || windows >= MAX_WINDOWS {
        log::debug!("frame not created: too many or too deeply nested frames");
        return None;
    }
    let top = top_of(parent);
    let page = family.borrow().iter().find_map(Weak::upgrade).unwrap_or_else(|| top.clone());
    let own = match container {
        Some(c) => parent.embedder.frame_embedder(&url, parent, c),
        None => page.embedder.auxiliary_embedder(&url, nav.size.get()),
    };
    let embedder = own.unwrap_or_else(|| {
        Rc::new(FrameEmbedder {
            page: page.embedder.clone(),
            same_as_page: origin.same(&page.frames.borrow().origin),
            top_level: container.is_none(),
            size: nav.size.get(),
            container: container.map(|c| FrameContainer::new(parent, c)),
        })
    });
    let mut doc = Document::new();
    doc.url = url.href();
    let realm = vm.create_realm();
    let main = parent.nodes.add_document(doc, "text/html", realm);
    let child = Rc::new(Host::new_in(parent.nodes.clone(), main, url, embedder));
    child.embedder.window_made(&child);
    {
        let mut f = child.frames.borrow_mut();
        f.realm = realm;
        f.origin = origin;
        f.domain = domain;
        f.sandbox = sandbox;
        f.nav = nav.clone();
        f.parent = container.map(|c| (Rc::downgrade(parent), c));
        f.family = family.clone();
        f.popups = popups;
        f.depth = depth;
        f.nested = page.frames.borrow().nested;
    }
    if let Some(base) = base {
        child.inherited_base.borrow_mut().insert(main, base);
    }
    crate::integrity_policy::set(&child, policies);
    crate::ce::window_created(&child);
    *nav.active.borrow_mut() = Rc::downgrade(&child);
    family.borrow_mut().push(Rc::downgrade(&child));
    crate::fullscreen::document_created(&child);
    if let Some(c) = container {
        let name =
            with_doc_quiet(parent, |d| d.attr(c, "name").unwrap_or("").to_string()).unwrap_or_default();
        child.set_misc_str("window.name", &name);
    }
    let any: Rc<dyn Any> = child.clone();
    let weak = Rc::downgrade(&any);
    vm.try_in_realm(realm, |vm| {
        vm.set_realm_host(weak);
        child.window.set(Some(vm.realm.global));
        attach_proxy(vm, &child);
        crate::class::install_scope(vm, &child, crate::class::Scope::Window);
    });
    Some(child)
}

fn with_doc_quiet<T>(h: &Host, f: impl FnOnce(&Document) -> T) -> Option<T> {
    h.docs.try_borrow().ok().map(|d| f(&d[h.main() as usize]))
}

/// HTML §4.8.5 iframe "post-connection steps" (and the frame element's insertion steps):
/// create the child navigable with its initial about:blank document, then process the
/// container's attributes.
pub fn container_connected(vm: &mut Vm, h: &Rc<Host>, container: NodeId) -> JsResult<()> {
    {
        let f = h.frames.borrow();
        if !f.nested || f.destroyed || f.children.iter().any(|c| c.container == container) {
            return Ok(());
        }
    }
    let url = Url::parse("about:blank").expect("about:blank parses");
    let nav = Nav::new();
    let sandbox = crate::sandbox::creation_flags(h, container);
    let Some(child) = create_host(vm, h, Some(container), nav.clone(), url, Initiator::of(h), sandbox) else {
        return Ok(());
    };
    child.frames.borrow_mut().initial_blank = true;
    // HTML §7.3.1.3 "create a new browsing context": the referrer is the creator's URL.
    child.set_misc_str("document.referrer", &h.url.borrow().href());
    crate::history::document_shown(vm, &child, None, crate::history::Handling::Push);
    h.frames.borrow_mut().children.push(Child { container, nav, host: child.clone() });
    let realm = child.frames.borrow().realm;
    vm.try_in_realm(realm, |vm| crate::loader::load_initial(vm, &child));
    process_attributes(vm, h, container, true)
}

/// HTML §4.8.5 "process the iframe attributes" (`initial`: as the container is inserted).
pub fn process_attributes(vm: &mut Vm, h: &Rc<Host>, container: NodeId, initial: bool) -> JsResult<()> {
    use crate::history::Handling;
    let (srcdoc, src) = with_doc(vm, h, h.main(), |d| {
        let iframe = d.is_html(container, "iframe");
        let srcdoc = if iframe { d.attr(container, "srcdoc").map(str::to_string) } else { None };
        (srcdoc, d.attr(container, "src").map(str::to_string))
    })?;
    let Some(child) = child_of(h, container) else { return Ok(()) };
    // "Navigate an iframe or frame" step 2: a document that isn't completely loaded is replaced.
    let replace = !child.loading.completed.get();
    if let Some(s) = srcdoc {
        // (Another srcdoc document has the same URL, `history::auto_replaces`.)
        let again = child.url.borrow().href_without_fragment() == "about:srcdoc" && same_origin(h, &child);
        let (handling, kind) = match replace || again {
            true => (Handling::Replace, Kind::Replace),
            false => (Handling::Push, Kind::Push),
        };
        crate::navigation::abort_ongoing(vm, &child);
        let url = Url::parse("about:srcdoc").expect("about:srcdoc parses");
        if child.frames.borrow().destroyed
            || !allowed_by_event(vm, h, &child, kind, &url, Initiation::default())
            || child.frames.borrow().destroyed
        {
            return Ok(());
        }
        drop_queued(h, container);
        crate::perf::container_navigation(h, container);
        let sandbox = crate::sandbox::creation_flags(h, container);
        h.tasks.borrow_mut().push_back(Task::Navigate(container, NavTarget::Srcdoc(s), handling, sandbox));
        return Ok(());
    }
    // The "shared attribute processing steps for iframe and frame elements".
    let url = src
        .filter(|src| !src.trim().is_empty())
        .and_then(|src| crate::host::encoding_parse_url(h, h.main(), src.trim()))
        .unwrap_or_else(|| Url::parse("about:blank").expect("about:blank parses"));
    if initial && matches_blank(&url) {
        // The initial about:blank document stays; the container's load event fires at once.
        crate::history::opened_at(vm, &child, url);
        load_event(vm, h, container);
        return Ok(());
    }
    if crate::script_url::is(&url) {
        let mut target = navigation_target(vm, h, url);
        if let NavTarget::Script { initial: first, .. } = &mut target {
            *first = initial;
        }
        crate::perf::container_navigation(h, container);
        let sandbox = crate::sandbox::creation_flags(h, container);
        h.tasks.borrow_mut().push_back(Task::Navigate(container, target, Handling::Replace, sandbox));
        return Ok(());
    }
    // The container has a load event even if only the fragment of another origin's document
    // changes, as in other browsers: whether it does would tell that document's URL.
    let hidden = !same_origin(h, &child) && crate::history::is_fragment_navigation(&child, &url);
    navigate_with(vm, h, &child, url, replace);
    if hidden {
        let target = wrap(vm, h, NodeRef { doc: h.main(), id: container })?;
        h.tasks.borrow_mut().push_back(Task::Event(target, "load".into(), false, false));
    }
    Ok(())
}

/// How many of window `h` and those around it have `url`, whatever its fragment, for their documents.
fn showing(h: &Rc<Host>, url: &Url) -> usize {
    let url = url.href_without_fragment();
    let around = std::iter::successors(Some(h.clone()), |w| parent_of(w).map(|(parent, _)| parent));
    around.filter(|w| w.url.borrow().href_without_fragment() == url).count()
}

/// HTML §4.8.5 "iframe load event steps": a load event at the container.
pub(crate) fn load_event(vm: &mut Vm, h: &Host, container: NodeId) {
    crate::perf::frame_load_fallback(vm, h, container);
    if let Ok(t) = wrap(vm, h, NodeRef { doc: h.main(), id: container }) {
        if let Err(e) = crate::events::fire(vm, h, t, "load", false, false) {
            crate::events::report_exception(vm, e);
        }
    }
}

/// The src or srcdoc attribute of a connected container changed.
pub fn attribute_changed(vm: &mut Vm, h: &Rc<Host>, n: NodeRef, local: &str) -> JsResult<()> {
    if n.doc != h.main() || !matches!(local, "src" | "srcdoc") {
        return Ok(());
    }
    let ok = with_doc(vm, h, h.main(), |d| {
        (d.is_html(n.id, "iframe") || (local == "src" && d.is_html(n.id, "frame"))) && connected(d, n.id)
    })?;
    if ok && child_of(h, n.id).is_some() {
        process_attributes(vm, h, n.id, false)?;
    }
    Ok(())
}

/// Nodes were inserted into the window's document: containers among them that are now
/// connected get their frames.
pub fn nodes_inserted(vm: &mut Vm, h: &Rc<Host>, roots: &[NodeId]) -> JsResult<()> {
    if !h.frames.borrow().nested {
        return Ok(());
    }
    let found = with_doc(vm, h, h.main(), |d| {
        let mut out = Vec::new();
        for &r in roots {
            if !connected(d, r) {
                continue;
            }
            for x in d.shadow_including_descendants(r) {
                if d.is_html(x, "iframe") || d.is_html(x, "frame") {
                    out.push(x);
                }
            }
        }
        out
    })?;
    for c in found {
        container_connected(vm, h, c)?;
    }
    Ok(())
}

/// Nodes left the window's document: frames whose containers are no longer connected are
/// destroyed (HTML §4.8.5 iframe "removing steps").
pub fn nodes_removed(vm: &mut Vm, h: &Host) {
    if h.frames.borrow().children.is_empty() {
        return;
    }
    let gone: Vec<NodeId> = {
        let Ok(docs) = h.docs.try_borrow() else { return };
        let d = &docs[h.main() as usize];
        h.frames.borrow().children.iter().map(|c| c.container).filter(|&c| !connected(d, c)).collect()
    };
    for c in gone {
        let child = {
            let mut f = h.frames.borrow_mut();
            let i = f.children.iter().position(|x| x.container == c);
            i.map(|i| f.children.remove(i))
        };
        if let Some(child) = child {
            crate::navigation::navigable_destroyed(vm, &child.host);
            destroy(vm, &child.host);
        }
    }
}

/// HTML §7.3.1.4 "destroy a child navigable": stop its event loop and descendants,
/// but keep reachable objects' realms alive for calls from surviving documents.
pub fn destroy(vm: &mut Vm, h: &Host) {
    // Fullscreen §2: the unloading document cleanup steps fully exit fullscreen.
    if let Some(rc) = vm.realm_host::<Host>(h.frames.borrow().realm) {
        crate::fullscreen::unloading(&rc);
    }
    let kids = std::mem::take(&mut h.frames.borrow_mut().children);
    for k in kids {
        destroy(vm, &k.host);
    }
    // A frame that goes away while it loads no longer holds up its parent's load event.
    if h.loading.container_waiting.replace(false) {
        if let Some((parent, _)) = parent_of(h) {
            crate::loader::wake(&parent);
        }
    }
    let realm = {
        let mut f = h.frames.borrow_mut();
        f.destroyed = true;
        f.realm
    };
    if let Some(rc) = vm.realm_host::<Host>(realm) {
        crate::fullscreen::abandon(vm, &rc);
    }
    vm.detach_realm(realm);
    h.timers.borrow_mut().clear();
    h.refresh.borrow_mut().take();
    drop_submissions(h, |_| true);
    h.tasks.borrow_mut().clear();
    h.prepared_scripts.borrow_mut().clear();
    h.frame_callbacks.borrow_mut().clear();
    *h.workers.borrow_mut() = Default::default();
    h.sw.borrow_mut().leave();
    // File API §8.6: document unloading removes the URLs it created, even if
    // saved objects retain the document's realm and host.
    h.blob_urls.borrow_mut().clear();
}

/// Run a frame navigation task: fetch the document, make a new window for it in place of
/// the frame's current one, parse it (running its scripts), and fire the load events.
/// `sandbox`: the frame's sandboxing flags when the navigation was asked for.
pub fn navigate_now(
    vm: &mut Vm,
    h: &Rc<Host>,
    container: NodeId,
    target: NavTarget,
    handling: crate::history::Handling,
    sandbox: crate::sandbox::Flags,
) -> JsResult<()> {
    if child_of(h, container).is_none() {
        crate::loader::wake(h);
        return Ok(());
    }
    let (target, reply) = target.split();
    if let NavTarget::Script { url, by, initial } = target {
        return crate::script_url::navigate_frame(vm, h, container, (url, by, initial), reply);
    }
    let snapshot = target.snapshot(h);
    let destination = if with_doc_quiet(h, |d| d.is_html(container, "frame")).unwrap_or(false) {
        "frame"
    } else {
        "iframe"
    };
    // The new document's time origin is now, as its navigation starts.
    crate::perf::begin_navigation(h);
    let url = match &target {
        NavTarget::Url(u, _) => Some(u.clone()),
        NavTarget::Request(r, _) => Some(r.url.clone()),
        _ => None,
    };
    crate::perf::begin_frame_navigation(h, container, url.as_ref(), destination);
    // A page isn't put into itself again and again: as in other browsers, it is once. (HTML §4.8.5 has
    // that a `src` attribute doesn't even do that, but pages count on it.)
    // (A form's POST request may well get another one.)
    let posts = matches!(&target, NavTarget::Request(r, _) if r.method == "POST");
    let web = url.as_ref().filter(|u| matches!(u.scheme(), "http" | "https" | "file"));
    let again = !posts && web.is_some_and(|u| showing(h, u) > 1);
    let loaded = if again { None } else { load(vm, h, target, destination, sandbox) };
    let Some((document, controller)) = loaded else {
        // No load event comes to report the fetch (Resource Timing §4.3).
        crate::perf::frame_load_fallback(vm, h, container);
        crate::loader::wake(h);
        // The frame's document stays: its load event may have waited for another one.
        if let Some(child) = child_of(h, container) {
            crate::loader::wake(&child);
        }
        return Ok(());
    };
    let shown = install_document(vm, h, container, document, snapshot, controller, handling, sandbox);
    if let (Some(reply), Some(w)) = (reply, shown) {
        reply.finish(&w);
    }
    Ok(())
}

/// Show a document that the embedder fetched in the frame of `container` (`policies`: its
/// response's `integrity_policy::headers`): a new window replaces the frame's current one, the document is
/// parsed with its scripts, and the load events fire. Returns the new window.
#[allow(clippy::too_many_arguments)]
pub fn install(
    vm: &mut Vm,
    h: &Rc<Host>,
    container: NodeId,
    url: Url,
    content_type: &str,
    policies: Vec<(String, String)>,
    body: Vec<u8>,
    origin: FrameOrigin,
) -> Option<Rc<Host>> {
    // (The embedder looked after redirects.)
    let response = crate::net::HttpResponse {
        url: url.clone(),
        status: 200,
        status_text: String::new(),
        headers: policies.clone(),
        body: Vec::new(),
        body_error: None,
        timing: None,
    };
    let refused = matches!(url.scheme(), "http" | "https") && refuses_framing(vm, h, &response);
    let (body, policies) = if refused { Default::default() } else { (body, policies) };
    let initiator = if refused {
        failed()
    } else if url.scheme() == "about" {
        Initiator::of(h)
    } else {
        let policies = Rc::new(crate::integrity_policy::Policies::from_headers(&policies, &url));
        Initiator { policies, ..Initiator::own(origin) }
    };
    let headers = FromHeaders { policies, error: refused, ..Default::default() };
    install_document(
        vm,
        h,
        container,
        (url, content_type.to_string(), body, initiator, headers),
        None,
        None,
        crate::history::Handling::Push,
        crate::sandbox::creation_flags(h, container),
    )
}

/// A document to show: its URL, Content-Type, bytes, origin and policies, and what else its
/// response's headers say.
pub(crate) type LoadedDocument = (Url, String, Vec<u8>, Initiator, FromHeaders);

/// What a document's response headers say about it.
#[derive(Default)]
pub(crate) struct FromHeaders {
    /// `Referrer-Policy`'s policy.
    referrer_policy: Option<String>,
    /// The `Refresh` header's value.
    refresh: Option<String>,
    /// The headers that `integrity_policy::declare` reads.
    policies: Vec<(String, String)>,
    /// Not the response's but its request's: the referrer, for `document.referrer`.
    referrer: Option<Url>,
    /// It stands for a response that isn't there.
    error: bool,
    /// The window whose document a `javascript:` URL's replaces.
    replaces: Option<Rc<Host>>,
}

impl FromHeaders {
    /// None: the document takes the place of window `old`'s, whose response it is from.
    pub(crate) fn replacing(old: &Rc<Host>) -> FromHeaders {
        FromHeaders { replaces: Some(old.clone()), ..Default::default() }
    }

    /// Give them to the document's window, before the document is parsed.
    pub(crate) fn apply(self, h: &Host) {
        *h.header_referrer_policy.borrow_mut() = self.referrer_policy;
        h.frames.borrow_mut().error = self.error;
        if !self.policies.is_empty() {
            crate::integrity_policy::declare(h, &self.policies);
        }
        if let Some(u) = self.referrer {
            h.set_misc_str("document.referrer", &u.href());
        }
        if let Some(r) = self.refresh {
            crate::refresh::declare(h, &r);
        }
        if let Some(old) = self.replaces {
            crate::script_url::inherit(&old, h);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn install_document(
    vm: &mut Vm,
    h: &Rc<Host>,
    container: NodeId,
    (url, content_type, body, initiator, headers): LoadedDocument,
    snapshot: Option<(Url, BlobDocument)>,
    controller: Controller,
    handling: crate::history::Handling,
    sandbox: crate::sandbox::Flags,
) -> Option<Rc<Host>> {
    let nav = h.frames.borrow().children.iter().find(|c| c.container == container).map(|c| c.nav.clone())?;
    let content_type = content_type.to_ascii_lowercase();
    // Navigation Timing §7.1 type: a traversal, a reload, or another navigation.
    let kind = match handling {
        crate::history::Handling::Traverse(_) => "back_forward",
        _ if nav.reloading.replace(false) => "reload",
        _ => "navigate",
    };
    // HTML §7.4.6.1 "unload a document": the previous document's pagehide and unload events
    // (not for the initial about:blank, whose window the new document may take over).
    if let Some(old) = child_of(h, container) {
        crate::navigation::leaving(&old);
    }
    let unloaded = child_of(h, container).filter(|old| !old.frames.borrow().initial_blank).map(|old| {
        let start = crate::perf::epoch_now(&old);
        crate::auxiliary::unload(vm, &old);
        (start, crate::perf::epoch_now(&old))
    });
    // (Their listeners may have removed the frame.)
    child_of(h, container)?;
    let child = create_host(vm, h, Some(container), nav, url, initiator, sandbox)?;
    crate::perf::adopt_navigation(h, &child, kind);
    headers.apply(&child);
    if let Some((worker, client_id)) = controller {
        crate::service_worker::set_initial_controller(&child, worker, client_id);
    }
    if child.url.borrow().href_without_fragment() == "about:srcdoc" {
        crate::service_worker::inherit_controller(h, &child);
    }
    crate::service_worker::document_created(&child);
    child.frames.borrow_mut().blob_document = snapshot;
    let old = {
        let mut f = h.frames.borrow_mut();
        match f.children.iter_mut().find(|c| c.container == container) {
            Some(c) => Some(std::mem::replace(&mut c.host, child.clone())),
            None => None,
        }
    };
    if let Some(old) = old {
        crate::history::document_shown(vm, &child, Some(&old), handling);
        // The unload events' times are the new document's unload timing when the two are
        // same origin (Navigation Timing §7.1 unloadEventStart).
        if let Some((start, end)) = unloaded {
            let same_chain = child.perf.borrow().nav.fetch.as_ref().is_none_or(|f| f.same_origin);
            if same_origin(&old, &child) && same_chain {
                let origin = child.time_origin();
                crate::perf::mark(&child, crate::perf::Mark::UnloadStart, Some(start - origin));
                crate::perf::mark(&child, crate::perf::Mark::UnloadEnd, Some(end - origin));
            }
        }
        carry_over(vm, &old, &child);
        destroy(vm, &old);
    }
    let parent_encoding = if same_origin(h, &child) { with_doc_quiet(h, |doc| doc.encoding) } else { None };
    // The container's load event follows the window's (`child_loaded`).
    child.loading.container_waiting.set(true);
    show_document(vm, &child, &content_type, body, parent_encoding);
    Some(child)
}

/// Whether a child navigable's document is still loading, or its navigation has yet to start
/// (it delays its parent's load event).
pub(crate) fn loading_children(h: &Host) -> bool {
    if h.tasks.borrow().iter().any(|t| matches!(t, Task::Navigate(..))) {
        return true;
    }
    h.frames.borrow().children.iter().any(|c| c.host.loading.container_waiting.get())
}

/// Frame window `child`'s load event has fired: its container's does, and the parent's own
/// load goes on if it waited for this frame.
pub(crate) fn child_loaded(vm: &mut Vm, child: &Host) {
    let Some((parent, container)) = parent_of(child) else { return };
    // (Not if another document has taken its place.)
    if child_of(&parent, container).is_some_and(|c| std::ptr::eq(&*c, child)) {
        let realm = parent.frames.borrow().realm;
        vm.try_in_realm(realm, |vm| load_event(vm, &parent, container));
    }
    crate::loader::wake(&parent);
}

/// HTML §7.5.1 "initialize the document object": when a navigable's initial about:blank
/// document is replaced by a document of the same origin, the Window is reused, so what
/// script attached to it stays. Here the new window takes it over from the old one: the
/// old global's expandos (own properties a fresh Window doesn't have), and the event
/// listeners and handlers registered on it. (The new window's built-ins, such as
/// `Object`, are its own, unlike a reused Window's.)
pub(crate) fn carry_over(vm: &mut Vm, old: &Host, new: &Rc<Host>) {
    if !old.frames.borrow().initial_blank || !same_origin(old, new) {
        return;
    }
    let (Some(from), Some(to)) = (old.window.get(), new.window.get()) else { return };
    for key in vm.heap.obj(from).props.keys() {
        if vm.heap.obj(to).props.get(&key).is_some() {
            continue;
        }
        if let Some(p) = vm.heap.obj(from).props.get(&key).cloned() {
            vm.heap.obj_mut(to).props.insert(key, p);
        }
    }
    move_listeners(old, new, from, to);
    // The Navigation object would be the same one; the new window's stands for it.
    if let Some(from) = old.navigation.borrow().object() {
        let realm = new.frames.borrow().realm;
        if let Some(to) = vm.try_in_realm(realm, |vm| crate::navigation::object(vm, new)) {
            move_listeners(old, new, from, to);
        }
    }
}

/// The listeners and handlers of `from` in window `old` become `to`'s in window `new`, in its
/// realm. (The windows share their listener tables, `Nodes`.)
fn move_listeners(old: &Host, new: &Host, from: ObjRef, to: ObjRef) {
    let moved = old.listeners.borrow_mut().remove(&from);
    if let Some(mut ls) = moved {
        let realm = new.frames.borrow().realm;
        for l in &mut ls {
            l.realm = realm;
        }
        new.listeners.borrow_mut().entry(to).or_default().extend(ls);
    }
    let handlers: Vec<(String, Value)> = {
        let mut hs = old.handlers.borrow_mut();
        let names: Vec<String> = hs.keys().filter(|(t, _)| *t == from).map(|(_, n)| n.clone()).collect();
        names.into_iter().filter_map(|n| hs.remove(&(from, n.clone())).map(|v| (n, v))).collect()
    };
    for (name, v) in handlers {
        new.handlers.borrow_mut().insert((to, name), v);
    }
}

/// Parse a fetched document into new window `child` (running its scripts), and fire its
/// load events.
pub(crate) fn show_document(
    vm: &mut Vm,
    child: &Rc<Host>,
    content_type: &str,
    body: Vec<u8>,
    parent_encoding: Option<&'static encoding_rs::Encoding>,
) {
    let realm = child.frames.borrow().realm;
    vm.try_in_realm(realm, |vm| {
        let essence = content_type.split(';').next().unwrap_or("").trim().to_string();
        if essence.ends_with("+xml") || essence.ends_with("/xml") {
            let text = String::from_utf8_lossy(&body).into_owned();
            let mut doc = crate::xml::xml_or_error(&text);
            doc.url = child.url.borrow().href();
            if let Ok(mut docs) = child.docs.try_borrow_mut() {
                docs[child.main() as usize] = doc;
            }
            if let Ok(mut t) = child.doc_types.try_borrow_mut() {
                t[child.main() as usize] = essence.clone();
            }
            child.ready_state.set(ReadyState::Interactive);
        } else {
            let (html, encoding) = child.embedder.decode_html(&body, content_type, parent_encoding);
            child.docs.borrow_mut()[child.main() as usize].encoding = encoding;
            let html = if content_type.starts_with("text/html") || content_type.is_empty() {
                html
            } else if content_type.starts_with("text/") {
                format!("<pre>{}</pre>", escape(&html))
            } else {
                String::new()
            };
            crate::loader::load(vm, child, &html);
        }
        crate::loader::fire_load(vm, child);
    });
}

/// Whether a navigation response of `content_type` makes a document (HTML §7.5.2 "load a
/// document": HTML, XML, text and JSON types, and the image types bb-image decodes), and
/// isn't a download.
pub fn renders_as_document(content_type: &str) -> bool {
    let essence = content_type.split([';', ',']).next().unwrap_or("").trim().to_ascii_lowercase();
    essence.is_empty()
        || essence.starts_with("text/")
        || essence.ends_with("/xml")
        || essence.ends_with("+xml")
        || essence.ends_with("/json")
        || essence.ends_with("+json")
        || matches!(
            essence.as_str(),
            "application/javascript"
                | "application/ecmascript"
                | "application/x-javascript"
                | "image/png"
                | "image/jpeg"
                | "image/gif"
                | "image/webp"
                | "image/bmp"
                | "image/x-icon"
                | "image/vnd.microsoft.icon"
        )
}

/// The origin of a document the embedder fetched for a frame of `h` at `url`.
pub fn origin_for(h: &Host, url: &Url) -> FrameOrigin {
    match url.scheme() {
        "about" | "blob" => origin(h),
        _ => FrameOrigin::of_url(url),
    }
}

/// A frame document's controller and client: the service worker that handled its navigation
/// (if one did) and the client id reserved for it.
pub(crate) type Controller = Option<(Option<u64>, String)>;

/// The origin of an error page's document: its own.
fn failed() -> Initiator {
    Initiator::own(FrameOrigin::opaque())
}

/// Fetch a frame's document, whose sandboxing flags (but for its policies') are `sandbox`:
/// the document, and its controller. None: the response makes no document, and the navigable
/// keeps the one it has.
pub(crate) fn load(
    vm: &mut Vm,
    h: &Rc<Host>,
    target: NavTarget,
    destination: &str,
    sandbox: crate::sandbox::Flags,
) -> Option<(LoadedDocument, Controller)> {
    let html = "text/html".to_string();
    // (Requests are checked where they are made.)
    let local = match &target {
        NavTarget::Blob { url, .. } => Some(url),
        NavTarget::Url(url, _) if url.scheme() == "data" => Some(url),
        _ => None,
    };
    if let Some(url) = local.cloned() {
        if frame_refused(vm, h, destination, &url, &url, false) {
            let headers = FromHeaders { error: true, ..Default::default() };
            return Some(((url, html, Vec::new(), failed(), headers), None));
        }
    }
    let doc = match target {
        NavTarget::ForClient(t, _) => return load(vm, h, *t, destination, sandbox),
        NavTarget::Blob { url, document: Some(document) } => {
            (url, document.content_type, document.bytes.to_vec(), document.initiator, FromHeaders::default())
        }
        NavTarget::Blob { url, document: None } => (url, html, Vec::new(), failed(), FromHeaders::default()),
        NavTarget::Srcdoc(s) => (
            Url::parse("about:srcdoc").expect("about:srcdoc parses"),
            "text/html;charset=UTF-8".into(),
            s.into_bytes(),
            Initiator::of(h),
            FromHeaders::default(),
        ),
        // Only a srcdoc attribute makes an about:srcdoc document.
        NavTarget::Url(u, _) if u.scheme() == "about" && u.pathname() == "srcdoc" => {
            (u, html, Vec::new(), failed(), FromHeaders::default())
        }
        NavTarget::Url(u, initiator) if u.scheme() == "about" => {
            (u, html, Vec::new(), initiator, FromHeaders::default())
        }
        // (Run by `navigate_now`.)
        NavTarget::Script { .. } => return None,
        NavTarget::Url(u, initiator) if u.scheme() == "data" => match data_url(&u) {
            Some((ty, body)) => {
                (u, ty, body, initiator.with_origin(FrameOrigin::opaque()), FromHeaders::default())
            }
            None => (u, html, Vec::new(), failed(), FromHeaders::default()),
        },
        NavTarget::Url(u, _) => {
            let req = crate::net::HttpRequest {
                method: "GET".into(),
                url: u.clone(),
                headers: Vec::new(),
                body: None,
                credentials: crate::net::Credentials::Include,
                allowed_origin: None,
                redirect: crate::net::RedirectMode::Follow,
                cache: crate::net::CacheMode::Default,
                referrer: None,
                referrer_policy: String::new(),
                keepalive: false,
                site_for_cookies: None,
            };
            return load_request(vm, h, req, None, destination, sandbox);
        }
        NavTarget::Request(req, form) => return load_request(vm, h, *req, form, destination, sandbox),
    };
    Some((doc, None))
}

/// Whether the policies of window `h`, which a frame is in, refuse its document `url` (CSP3
/// §6.1.8 frame-src), which it came to from `first`.
fn frame_refused(vm: &mut Vm, h: &Host, destination: &str, first: &Url, url: &Url, redirected: bool) -> bool {
    if destination == "document" {
        return false;
    }
    let request = crate::csp::Request::plain(url, destination, redirected);
    crate::violation::blocks_request(vm, h, first, &request)
}

/// The origins of window `h` and of those that it is in.
pub fn origins(h: &Rc<Host>) -> Vec<FrameOrigin> {
    std::iter::successors(Some(h.clone()), |w| parent_of(w).map(|(p, _)| p)).map(|w| origin(&w)).collect()
}

/// Whether the response `r` for a frame in window `h` refuses to be framed there.
fn refuses_framing(vm: &mut Vm, h: &Rc<Host>, r: &crate::net::HttpResponse) -> bool {
    let (refused, violated) = framing(&r.headers, &r.url, &origins(h));
    for policy in violated {
        crate::violation::report_framing(vm, h, policy, r);
    }
    refused
}

/// Whether the response of `url` with `headers` refuses to be framed in documents with the origins
/// `ancestors`: CSP3 §6.4.2.2 frame-ancestors, or without one HTML §7.6 "X-Frame-Options". And the
/// policies that this violates.
pub fn framing(
    headers: &[(String, String)],
    url: &Url,
    ancestors: &[FrameOrigin],
) -> (bool, Vec<std::sync::Arc<crate::csp::Policy>>) {
    let nowhere = Url::parse("about:blank").expect("about:blank parses");
    let place = |o: &FrameOrigin| match o {
        FrameOrigin::Tuple(o) => Url::parse(&o.serialize()).unwrap_or_else(|_| nowhere.clone()),
        FrameOrigin::Opaque(_) => nowhere.clone(),
    };
    let list = crate::csp::List::from_headers(headers, url);
    let about = |p: &std::sync::Arc<crate::csp::Policy>| p.directive("frame-ancestors").is_some();
    let decided = list.0.iter().any(|p| about(p) && !p.report_only);
    let violates = |p: &std::sync::Arc<crate::csp::Policy>| {
        ancestors.iter().any(|o| p.refuses("frame-ancestors", &place(o), false))
    };
    let violated: Vec<_> = list.0.into_iter().filter(violates).collect();
    if decided {
        return (violated.iter().any(|p| !p.report_only), violated);
    }
    // HTML §7.6 step 4 on: the values, of all its headers.
    let values: std::collections::BTreeSet<String> = headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("x-frame-options"))
        .flat_map(|(_, v)| v.split(','))
        .map(|v| v.trim_matches([' ', '\t']).to_ascii_lowercase())
        .collect();
    let known = |v: &str| values.contains(v);
    if values.len() > 1 {
        return (known("deny") || known("allowall") || known("sameorigin"), violated);
    }
    let own = FrameOrigin::of_url(url);
    (known("deny") || known("sameorigin") && !ancestors.iter().all(|o| o.same(&own)), violated)
}

fn load_request(
    vm: &mut Vm,
    h: &Rc<Host>,
    mut req: crate::net::HttpRequest,
    form: Option<Weak<Host>>,
    destination: &str,
    sandbox: crate::sandbox::Flags,
) -> Option<(LoadedDocument, Controller)> {
    use crate::service_worker::FetchOutcome;
    let html = "text/html".to_string();
    // A top-level navigation is its own site for cookies; a frame's is its parent's top.
    if req.site_for_cookies.is_none() {
        req.site_for_cookies =
            if destination == "document" { Some(req.url.clone()) } else { crate::net::site_for_cookies(h) };
    }
    let mut u = req.url.clone();
    let referrer = req.referrer.clone().map(|r| (r, req.referrer_policy.clone()));
    // Handle Fetch: a registration whose scope covers the URL gets the navigation first,
    // and the document it leads to is its client. A worker's opaque-redirect response is
    // followed (Fetch §4.3 HTTP fetch step 6: a navigation's redirect mode is "manual"),
    // and the request at its Location is offered to service workers again.
    let mut hops = 0;
    // The client reserved by a worker that handled an earlier same-origin hop.
    let mut reserved: Option<String> = None;
    // Fetch Metadata §2: a navigation's Sec-Fetch-Mode and Sec-Fetch-Dest join the
    // Sec-Fetch-Site its initiator set (requests to potentially trustworthy URLs only).
    let first_url = req.url.clone();
    if req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("sec-fetch-site")) {
        req.headers.push(("Sec-Fetch-Mode".into(), "navigate".into()));
        req.headers.push(("Sec-Fetch-Dest".into(), destination.into()));
    }
    let mut refused = |vm: &mut Vm, url: &Url, redirected: bool| {
        let submitted = form.as_ref().filter(|_| redirected).and_then(Weak::upgrade).is_some_and(|w| {
            let list = crate::violation::policies(&w);
            let realm = w.frames.borrow().realm;
            let check = |vm: &mut Vm| {
                let first = &first_url;
                crate::violation::blocks_url(vm, &w, &list, "form-action", url, first, redirected)
            };
            vm.try_in_realm(realm, check).unwrap_or(false)
        });
        submitted || frame_refused(vm, h, destination, &first_url, url, redirected)
    };
    let (result, controller) = loop {
        if refused(vm, &req.url, hops > 0) {
            break (Err(crate::violation::BLOCKED.to_string()), None);
        }
        // A navigation request's redirect mode is "manual" (HTML "create navigation params
        // by fetching"); the network fallback below follows redirects itself.
        let mut offered = req.clone();
        offered.redirect = crate::net::RedirectMode::Manual;
        // The Sec-Fetch-* headers are the network's (forbidden request headers): a
        // FetchEvent's request doesn't have them.
        offered.headers.retain(|(k, _)| !k.to_ascii_lowercase().starts_with("sec-fetch-"));
        // A frame sandboxed into an opaque origin has a storage key of its own, which no
        // registration has.
        let outcome = if sandbox & crate::sandbox::ORIGIN != 0 {
            None
        } else {
            crate::service_worker::handle_navigation(
                &h.embedder.storage_partition(),
                &offered,
                destination,
                reserved.clone(),
            )
        };
        let kept = reserved.clone().map(|id| (None, id));
        break match outcome {
            Some((_, client, FetchOutcome::Respond(r, Some(ty)))) if ty == "opaqueredirect" => {
                reserved = Some(client);
                let location = r
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("location"))
                    .and_then(|(_, v)| Url::parse_with_base(v, Some(&req.url)).ok());
                match location {
                    // No Location: the redirect response itself is the document.
                    None => (Ok(*r), reserved.clone().map(|id| (None, id))),
                    Some(_) if hops >= 20 => (Err("too many redirects".to_string()), None),
                    Some(next) => {
                        hops += 1;
                        // Fetch §4.4 HTTP-redirect fetch step 12: 301/302 POST and 303
                        // non-HEAD become GET without a body.
                        if (matches!(r.status, 301 | 302) && req.method == "POST")
                            || (r.status == 303 && req.method != "HEAD")
                        {
                            req.method = "GET".into();
                            req.body = None;
                            req.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
                        }
                        // A redirect to another origin discards the reserved client.
                        if next.origin() != req.url.origin() {
                            reserved = None;
                        }
                        for (k, v) in req.headers.iter_mut() {
                            if k.eq_ignore_ascii_case("sec-fetch-site") {
                                *v = redirected_site(h, v, &first_url, &next).into();
                            }
                        }
                        req.url = next;
                        u = req.url.clone();
                        continue;
                    }
                }
            }
            // Fetch §4.3 HTTP fetch step 5.5: an opaque response to a navigation is a
            // network error; other types make the document.
            Some((_, _, FetchOutcome::Respond(_, Some(ty)))) if ty == "opaque" => {
                (Err(format!("a service worker answered a navigation with an {ty} response")), None)
            }
            Some((worker, client, FetchOutcome::Respond(r, _))) => (Ok(*r), Some((Some(worker), client))),
            Some((_, _, FetchOutcome::Error(e))) => (Err(e), None),
            Some((worker, client, FetchOutcome::Fallback)) => {
                (crate::net::fetch_now_navigate(vm, h, req, &mut refused), Some((Some(worker), client)))
            }
            None => (crate::net::fetch_now_navigate(vm, h, req, &mut refused), kept),
        };
    };
    // A navigation that ends up at another origin (one that the response's policies made
    // opaque too) doesn't make the worker's client there.
    let controller = match &result {
        Ok(r)
            if r.url.origin() == u.origin()
                && crate::sandbox::csp_flags(&r.headers) & crate::sandbox::ORIGIN == 0 =>
        {
            controller
        }
        _ => None,
    };
    let result = match result {
        Ok(r) if destination != "document" && refuses_framing(vm, h, &r) => {
            h.console.borrow_mut().push(format!("{} refused to be in a frame", r.url.href()));
            u = r.url;
            Err("refused to be in a frame".to_string())
        }
        r => r,
    };
    let doc = match result {
        // HTML §7.4.5 "attempt to populate the history entry's document" step 5: a response
        // without content, or a download, ends the navigation.
        Ok(r) if matches!(r.status, 204 | 205) => return None,
        Ok(r) if is_attachment(&r.headers) => {
            let blocked = sandbox & crate::sandbox::DOWNLOADS != 0;
            let why = if blocked { "the sandbox blocked it" } else { "windows can't start one yet" };
            h.console.borrow_mut().push(format!("{} is a download ({why})", r.url.href()));
            return None;
        }
        Ok(r) => {
            let ty = r
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                .map(|(_, v)| v.to_ascii_lowercase())
                .unwrap_or_else(|| html.clone());
            let policies = crate::integrity_policy::headers(&r.headers);
            let initiator = Initiator {
                policies: Rc::new(crate::integrity_policy::Policies::from_headers(&policies, &r.url)),
                ..Initiator::own(FrameOrigin::of_url(&r.url))
            };
            let refresh: Vec<&str> = r
                .headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("refresh"))
                .map(|(_, v)| v.as_str())
                .collect();
            let headers = FromHeaders {
                referrer_policy: crate::worker::referrer_policy_header(&r.headers),
                refresh: (!refresh.is_empty()).then(|| refresh.join(", ")),
                policies,
                referrer: referrer.and_then(|(source, policy)| {
                    bb_url::referrer::determine(
                        &source,
                        &r.url,
                        bb_url::referrer::Policy::parse(&policy).unwrap_or_default(),
                    )
                }),
                ..Default::default()
            };
            (r.url, ty, r.body, initiator, headers)
        }
        Err(e) => {
            log::debug!("frame {}: {e}", u.href());
            (u, html, Vec::new(), failed(), FromHeaders { error: true, ..Default::default() })
        }
    };
    Some((doc, controller))
}

/// The self-origin of policies that window `h`'s document declares itself.
pub(crate) fn self_origin(h: &Host) -> Option<Url> {
    // (A sandbox takes the document's origin away, but not where its policy came from.)
    if let Some(own) = crate::csp::self_origin(&h.url.borrow()) {
        return Some(own);
    }
    let srcdoc = h.url.borrow().href_without_fragment() == "about:srcdoc";
    if srcdoc {
        if let Some((parent, _)) = parent_of(h) {
            return self_origin(&parent);
        }
    }
    match origin(h) {
        FrameOrigin::Tuple(o) => Url::parse(&o.serialize()).ok(),
        FrameOrigin::Opaque(_) => None,
    }
}

/// Whether a response's `Content-Disposition` makes it a download (RFC 6266 §4.2: any type
/// but `inline`).
pub(crate) fn is_attachment(headers: &[(String, String)]) -> bool {
    let value = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-disposition"));
    let ty = value.map(|(_, v)| v.split(';').next().unwrap_or("").trim());
    ty.is_some_and(|t| !t.is_empty() && !t.contains('=') && !t.eq_ignore_ascii_case("inline"))
}

/// Fetch §4.2 "data: URL processor": (MIME type, body).
fn data_url(u: &Url) -> Option<(String, Vec<u8>)> {
    let href = u.href();
    let rest = href.strip_prefix("data:")?;
    let (mime, data) = rest.split_once(',')?;
    let mime = mime.trim();
    let (mime, b64) = match mime.strip_suffix(";base64").or_else(|| mime.strip_suffix(";BASE64")) {
        Some(m) => (m, true),
        None => (mime, false),
    };
    let bytes = bb_url::percent::percent_decode(data.as_bytes());
    let bytes = if b64 { crate::window::base64_decode(&String::from_utf8_lossy(&bytes))? } else { bytes };
    let mime = if mime.is_empty() { "text/plain".to_string() } else { mime.to_ascii_lowercase() };
    Some((mime, bytes))
}

/// Decode a document's bytes: the BOM, else the Content-Type charset, else UTF-8.
pub(crate) fn decode(body: &[u8], content_type: &str) -> (String, &'static encoding_rs::Encoding) {
    if let Some((enc, _)) = encoding_rs::Encoding::for_bom(body) {
        return (enc.decode_with_bom_removal(body).0.into_owned(), enc);
    }
    let label = content_type.split(';').skip(1).find_map(|p| {
        let (k, v) = p.split_once('=')?;
        k.trim().eq_ignore_ascii_case("charset").then(|| v.trim().trim_matches('"').to_string())
    });
    let enc =
        label.and_then(|l| encoding_rs::Encoding::for_label(l.as_bytes())).unwrap_or(encoding_rs::UTF_8);
    (enc.decode_without_bom_handling(body).0.into_owned(), enc)
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;")
}
