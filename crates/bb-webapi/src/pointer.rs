//! What pointing devices do in a page: the events of Pointer Events 3 and the mouse events that
//! go with them (UI Events §3), pointer capture, and the clicks that come of it.
//!
//! The embedder tells what happens with [`Window::pointer_moved`](crate::Window::pointer_moved),
//! `pointer_pressed` and `pointer_released`, which find out what the pointer is over in the page and
//! its frames, tell the scripts, and return what is left for the embedder to do. `driver` does the
//! embedder's part for the WPT runner, whose browser this crate is.

use std::rc::{Rc, Weak};

use bb_dom::{Document, NodeId, Teller, Told};
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::{JsResult, Value, Vm};

use crate::activation::{for_browser, UserAct};
use crate::class::C;
use crate::events::{set_field, trusted_event};
use crate::frames::{self, family, top_of};
use crate::host::{dict_get, this_node, wrap, Host, NodeRef};
use crate::idl::op;

type R = JsResult<Value>;

/// The id of the mouse, which is always there.
pub const MOUSE: i32 = 1;

/// How far a finger can move and still tap (CSS px).
const TAP: f64 = 15.0;

/// How long after a click another one makes it a double click, in ms, and how far away (CSS px).
const DOUBLE: (f64, f64) = (500.0, 5.0);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Mouse,
    Pen,
    Touch,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Mouse => "mouse",
            Kind::Pen => "pen",
            Kind::Touch => "touch",
        }
    }
}

/// The modifier keys that are down.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Keys {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

impl Keys {
    /// In the fields of event `e`.
    pub(crate) fn tell(self, vm: &mut Vm, e: ObjRef) {
        let fields =
            [("shiftKey", self.shift), ("ctrlKey", self.ctrl), ("altKey", self.alt), ("metaKey", self.meta)];
        for (name, v) in fields {
            set_field(vm, e, name, Value::Bool(v));
        }
    }
}

/// Where a pointer is, and what changed.
#[derive(Debug, Clone, Copy)]
pub struct Input {
    /// See [`MOUSE`].
    pub id: i32,
    pub kind: Kind,
    /// It is the only pointer of its kind, or the first.
    pub primary: bool,
    /// The button that is pressed or let go of: 0 the primary one, 1 the middle, 2 the secondary.
    pub button: i16,
    /// Where it is in the viewport of the page.
    pub at: (f64, f64),
    /// And on the screen, in CSS px.
    pub screen: (f64, f64),
    pub keys: Keys,
    /// When, in ms (of any clock that only goes forward).
    pub time: f64,
    /// It comes from the WPT runner, whose browser this crate is: do here what a browser does.
    drives: bool,
}

impl Input {
    /// The mouse.
    pub fn mouse(at: (f64, f64), screen: (f64, f64), button: i16, keys: Keys, time: f64) -> Input {
        let kind = Kind::Mouse;
        Input { id: MOUSE, kind, primary: true, button, at, screen, keys, time, drives: false }
    }

    /// Whether mouse events go with its events as they come (a finger's come of a tap).
    fn is_mouse(&self) -> bool {
        self.kind != Kind::Touch
    }
}

/// A window on the way from the page's own to the innermost frame that a pointer is over.
#[derive(Clone)]
struct Step {
    window: Rc<Host>,
    /// The innermost element of its document that is hit (a frame's container, if the way goes on).
    node: Option<NodeId>,
    /// Where the pointer is in its viewport.
    at: (f64, f64),
}

/// The element that a test names for a pointer to be over, and whether it is that whatever the
/// layout says (rather than if nothing is there, outside of the viewport).
type Named = (Rc<Host>, NodeId, bool);

/// An element of a window's document (which another one can take the place of).
#[derive(Clone)]
struct Place {
    window: Weak<Host>,
    node: NodeRef,
}

/// A button that was pressed, and what over.
struct Down {
    button: i16,
    target: Place,
    screen: (f64, f64),
}

/// The last click.
struct Click {
    button: i16,
    target: Place,
    screen: (f64, f64),
    time: f64,
    count: u32,
}

/// A pointer that scripts know of.
struct Pointer {
    id: i32,
    kind: Kind,
    primary: bool,
    /// The pressed buttons, as `MouseEvent.buttons` has them.
    buttons: u16,
    /// The "pointer capture target override" and the "pending" one (Pointer Events §4.1.3.2).
    capture: Option<Place>,
    pending: Option<Place>,
    /// The page canceled pointerdown, which keeps the mouse events of the press from it (§11).
    quiet: bool,
    down: Vec<Down>,
    click: Option<Click>,
    /// Where it was last, in the page and on the screen, and what a test named for that.
    at: (f64, f64),
    screen: (f64, f64),
    named: Option<Named>,
    /// The thumb of a switch that it drags.
    thumb: Option<Thumb>,
    /// The windows on the way there from the innermost out, with where it is in their viewports,
    /// and then those that it was in.
    way: Vec<(Weak<Host>, (f64, f64))>,
    /// Where on the screen the last move ended, for `movementX` and `movementY`.
    moved_to: Option<(f64, f64)>,
}

impl Pointer {
    fn new(i: &Input) -> Pointer {
        Pointer {
            id: i.id,
            kind: i.kind,
            primary: i.primary,
            buttons: 0,
            capture: None,
            pending: None,
            quiet: false,
            down: Vec::new(),
            click: None,
            at: i.at,
            screen: i.screen,
            named: None,
            thumb: None,
            way: Vec::new(),
            moved_to: None,
        }
    }
}

/// The pointers of a page (its top-level window has them).
#[derive(Default)]
pub struct Pointers {
    known: Vec<Pointer>,
    /// The one that moves the mouse, as far as mouse events tell: the last that did anything.
    mouse: i32,
    /// The modifier keys as input last told of them.
    keys: Keys,
}

/// Where a pointer has to be taken to be.
#[derive(Clone, Default)]
struct Holder {
    /// The containers of the frames that lead to it, from the page's own document on.
    frames: Vec<NodeId>,
    /// The element there that captured it; without one, whatever is hit in that frame.
    node: Option<NodeId>,
}

impl Holder {
    fn new(window: &Rc<Host>, node: Option<NodeId>) -> Holder {
        let mut frames = Vec::new();
        let mut cur = window.clone();
        while let Some((up, container)) = frames::parent_of(&cur) {
            frames.push(container);
            cur = up;
        }
        frames.reverse();
        Holder { frames, node }
    }
}

/// Which events of pointers anything in a window listens to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Hears {
    /// Any that tell where the pointer is.
    pub any: bool,
    /// Moves (`pointermove` and `mousemove`).
    pub moves: bool,
    /// `pointerrawupdate`.
    pub raw: bool,
    /// `contextmenu`, which can keep the browser from showing its menu.
    pub menu: bool,
}

/// Remember a new listener for events of type `ty` (as `wheel::listened` does).
pub(crate) fn listened(h: &Host, ty: &str) {
    let mut hears = h.hears_pointer.get();
    let starts = |with: &str| ty.starts_with(with);
    hears.any |= starts("pointer") || starts("mouse") || starts("gotpointer") || starts("lostpointer");
    hears.moves |= matches!(ty, "pointermove" | "mousemove");
    hears.raw |= ty == "pointerrawupdate";
    // (That comes of a press, whose listeners could ask for more.)
    hears.menu |= matches!(ty, "contextmenu" | "pointerdown" | "mousedown");
    h.hears_pointer.set(hears);
}

/// What the page that `h` is in listens to.
pub fn heard(h: &Host) -> Hears {
    family(h).iter().map(|w| w.hears_pointer.get()).fold(Hears::default(), |a, b| Hears {
        any: a.any || b.any,
        moves: a.moves || b.moves,
        raw: a.raw || b.raw,
        menu: a.menu || b.menu,
    })
}

/// Work on pointer `id` of the page that `h` is in.
fn with<T>(h: &Rc<Host>, id: i32, f: impl FnOnce(&mut Pointer) -> T) -> Option<T> {
    let top = top_of(h);
    let mut p = top.pointers.borrow_mut();
    p.known.iter_mut().find(|p| p.id == id).map(f)
}

fn place(h: &Rc<Host>, n: NodeId) -> Place {
    Place { window: Rc::downgrade(h), node: NodeRef { doc: h.main(), id: n } }
}

/// The place's window and element, if both are still there.
fn live(p: &Place) -> Option<(Rc<Host>, NodeId)> {
    let w = p.window.upgrade().filter(|w| !is_gone(w) && w.main() == p.node.doc)?;
    connected(&w, p.node.id).then_some((w, p.node.id))
}

/// Whether window `h` is no longer in its page.
fn is_gone(h: &Rc<Host>) -> bool {
    h.frames.borrow().destroyed || top_of(h).frames.borrow().destroyed
}

fn same(a: &Place, b: &Place) -> bool {
    a.node == b.node && Weak::ptr_eq(&a.window, &b.window)
}

fn doc<T>(h: &Host, f: impl FnOnce(&Document) -> T) -> T {
    f(&h.docs.borrow()[h.main() as usize])
}

fn connected(h: &Host, n: NodeId) -> bool {
    doc(h, |d| n.index() < d.len() && d.is_connected(n))
}

/// Element `n` and the elements around it in the flat tree.
fn around(d: &Document, n: NodeId) -> Vec<NodeId> {
    std::iter::successors(Some(n), |&n| d.flat_parent(n)).filter(|&n| d.node(n).is_element()).collect()
}

/// Whether `n` is in the document and its flat tree.
fn is_there(d: &Document, n: NodeId) -> bool {
    n.index() < d.len()
        && d.is_connected(n)
        && around(d, n).last().is_some_and(|&n| d.parent(n) == Some(Document::ROOT))
}

/// `n`, or what is left around it once it was taken away from under pointer `id`.
fn left_of(h: &Host, n: NodeId, id: i32) -> Option<NodeId> {
    doc(h, |d| {
        if is_there(d, n) {
            return Some(n);
        }
        d.told_over((id, false)).inside.into_iter().find(|&n| is_there(d, n))
    })
}

/// Who tells of what the pointer is over: itself or the mouse, of which there is one.
fn teller(i: &Input, mouse: bool) -> Teller {
    if mouse {
        (MOUSE, true)
    } else {
        (i.id, false)
    }
}

// ---- events ----

/// What an event is about besides its pointer.
#[derive(Clone, Copy, Default)]
struct About {
    at: (f64, f64),
    button: i16,
    related: Option<NodeId>,
    detail: u32,
    moved: (f64, f64),
}

/// Dispatch event `ty` at `n` (an element, or the document) in a task of window `h`. Returns
/// whether the page leaves it to the browser to do what comes of it.
fn fire(vm: &mut Vm, h: &Rc<Host>, n: NodeId, ty: &str, i: &Input, about: About) -> bool {
    if matches!(ty, "pointermove" | "mousemove") && !heard(h).moves {
        return true;
    }
    let realm = h.frames.borrow().realm;
    let run = |vm: &mut Vm| {
        crate::begin_task(vm);
        let r = dispatch(vm, h, n, ty, i, about);
        let go = *r.as_ref().unwrap_or(&true);
        crate::end_task(vm, h, r.map(|_| ()));
        go
    };
    vm.try_in_realm(realm, run).unwrap_or(true)
}

fn dispatch(vm: &mut Vm, h: &Rc<Host>, n: NodeId, ty: &str, i: &Input, about: About) -> JsResult<bool> {
    let clicks = matches!(ty, "click" | "auxclick" | "contextmenu");
    let class = if clicks || ty.contains("pointer") { C::PointerEvent } else { C::MouseEvent };
    let bubbles = !ty.ends_with("enter") && !ty.ends_with("leave");
    let cancelable =
        bubbles && !matches!(ty, "gotpointercapture" | "lostpointercapture" | "pointerrawupdate");
    let target = Some(n).filter(|&n| n != Document::ROOT);
    if crate::auxiliary::triggers_activation(ty, None, Some(i.kind.name())) {
        crate::auxiliary::notify(h);
    }
    let e = event(vm, h, class, ty, (bubbles, cancelable), i, about)?;
    if matches!(ty, "pointermove" | "pointerrawupdate") {
        // §4.1.1.2: a move has at least itself for the events it stands for.
        let one = event(vm, h, class, ty, (false, false), i, about)?;
        let list = vm.new_array(vec![Value::Object(one)]);
        set_field(vm, e, crate::events::COALESCED, Value::Object(list));
    }
    crate::popover::pointer_event(vm, h, ty, target, e)?;
    if crate::events::click_is_lost(h, ty, target) {
        return Ok(false);
    }
    let t = wrap(vm, h, NodeRef { doc: h.main(), id: n })?;
    crate::events::dispatch(vm, h, e, t)
}

fn event(
    vm: &mut Vm,
    h: &Rc<Host>,
    class: C,
    ty: &str,
    (bubbles, cancelable): (bool, bool),
    i: &Input,
    about: About,
) -> JsResult<ObjRef> {
    let e = trusted_event(vm, h, class, ty, bubbles, cancelable);
    if !bubbles {
        crate::events::uncomposed(vm, e);
    }
    let buttons = with(h, i.id, |p| p.buttons).unwrap_or(0);
    let mut fields = vec![
        ("clientX", about.at.0),
        ("clientY", about.at.1),
        ("screenX", i.screen.0),
        ("screenY", i.screen.1),
        ("movementX", about.moved.0),
        ("movementY", about.moved.1),
        ("button", about.button.into()),
        ("buttons", buttons.into()),
        ("detail", about.detail.into()),
    ];
    if class == C::PointerEvent {
        // §4.1: hardware that has no pressure to tell reports 0.5 while a button is pressed.
        fields.push(("pressure", if buttons != 0 { 0.5 } else { 0.0 }));
        fields.push(("pointerId", i.id.into()));
        set_field(vm, e, "pointerType", Value::str(i.kind.name()));
        set_field(vm, e, "isPrimary", Value::Bool(i.primary));
    }
    // (Other than pointer events, they have whole numbers: CSSOM View §10.)
    let whole = !crate::events::has_fractions(class, ty);
    for (name, v) in fields {
        let v = if whole && (name.ends_with('X') || name.ends_with('Y')) { v.floor() } else { v };
        set_field(vm, e, name, Value::Number(v));
    }
    i.keys.tell(vm, e);
    if let Some(n) = about.related {
        let v = wrap(vm, h, NodeRef { doc: h.main(), id: n })?;
        set_field(vm, e, "relatedTarget", v);
    }
    Ok(e)
}

/// The pointer is over `to` in window `h`, or no longer over it: the "boundary events" to say so
/// (Pointer Events §5.2.5 to 5.2.9, or with `mouse` UI Events §3.4.6), unless scripts know.
fn cross(vm: &mut Vm, h: &Rc<Host>, to: Option<NodeId>, i: &Input, at: (f64, f64), mouse: bool) {
    let by = teller(i, mouse);
    let (was, lost, chain) = doc(h, |d| {
        let was = d.told_over(by);
        // (What was around it, and no longer is, is not left.)
        let now = was.over.map(|over| around(d, over));
        let lost = was.inside.iter().filter(|n| now.as_ref().is_some_and(|now| !now.contains(n)));
        let lost: Vec<NodeId> = lost.copied().collect();
        (was, lost, to.map(|n| around(d, n)).unwrap_or_default())
    });
    if was.over == to && (to.is_some() || was.inside.is_empty()) {
        return;
    }
    let button = if mouse || i.kind == Kind::Touch { 0 } else { -1 };
    let tell = |vm: &mut Vm, what: &str, n: NodeId, related: Option<NodeId>| {
        if connected(h, n) {
            let ty = format!("{}{what}", if mouse { "mouse" } else { "pointer" });
            fire(vm, h, n, &ty, i, About { at, button, related, ..About::default() });
        }
    };
    let set = |told: Told| {
        let mut docs = h.docs.borrow_mut();
        if let Some(d) = docs.get_mut(h.main() as usize) {
            d.set_told_over(by, told);
        }
    };
    let both: Vec<NodeId> = was.inside.iter().filter(|n| chain.contains(n)).copied().collect();
    set(Told { over: None, inside: both.clone() });
    if let Some(n) = was.over {
        tell(vm, "out", n, to);
    }
    for &n in was.inside.iter().filter(|n| !both.contains(n) && !lost.contains(n)) {
        tell(vm, "leave", n, to);
    }
    let Some(to) = to else { return };
    let related = was.over.filter(|&n| connected(h, n));
    let still = doc(h, |d| chain.iter().copied().filter(|&n| d.is_connected(n)).collect());
    set(Told { over: Some(to).filter(|&n| connected(h, n)), inside: still });
    tell(vm, "over", to, related);
    for &n in chain.iter().rev().filter(|n| !both.contains(n)) {
        tell(vm, "enter", n, related);
    }
}

/// Where the last known pointer `i` is in window `w`, which it may have left.
fn seen_in(top: &Rc<Host>, w: &Rc<Host>, i: &Input) -> (f64, f64) {
    with(top, i.id, |p| p.way.iter().find(|(x, _)| x.as_ptr() == Rc::as_ptr(w)).map(|(_, at)| *at))
        .flatten()
        .unwrap_or_default()
}

/// The pointer (or with `mouse` the mouse) crosses to where the way leads.
fn cross_to(vm: &mut Vm, top: &Rc<Host>, way: &[Step], i: &Input, mouse: bool) {
    let here = |w: &Rc<Host>| way.iter().any(|s| Rc::ptr_eq(&s.window, w));
    // Innermost first.
    for w in family(top).iter().rev().filter(|w| !here(w) && Rc::ptr_eq(&top_of(w), top)) {
        cross(vm, w, None, i, seen_in(top, w, i), mouse);
    }
    for s in way {
        let n = s.node.and_then(|n| left_of(&s.window, n, i.id));
        cross(vm, &s.window, n, i, s.at, mouse);
    }
}

/// What the pointer is over.
#[derive(Clone, Copy, PartialEq)]
enum Heed {
    /// As far as events tell, what has captured it.
    Capture,
    /// What captures it from the next event on.
    Pending,
    /// What is really there.
    Nothing,
}

/// The way from the page's window to what the pointer is over.
fn way(vm: &mut Vm, top: &Rc<Host>, i: &Input, heed: Heed) -> Vec<Step> {
    let (captured, pressed, named) = with(top, i.id, |p| {
        // (The mouse stays in the frame that it was pressed in.)
        let pressed = p.down.first().filter(|_| i.is_mouse()).and_then(|d| d.target.window.upgrade());
        (
            if heed == Heed::Pending { &p.pending } else { &p.capture }.as_ref().and_then(live),
            pressed,
            p.named.clone(),
        )
    })
    .unwrap_or_default();
    let named = named.filter(|(w, n, _)| !is_gone(w) && Rc::ptr_eq(&top_of(w), top) && connected(w, *n));
    let forced = named.as_ref().filter(|n| n.2).map(|(w, n, _)| Holder::new(w, Some(*n)));
    let pressed = pressed.filter(|w| !is_gone(w)).map(|w| Holder::new(&w, None));
    let to = captured
        .map(|(w, n)| Holder::new(&w, Some(n)))
        .or_else(|| forced.clone())
        .or(pressed)
        .filter(|_| heed != Heed::Nothing)
        .or(forced);
    let elsewhere = |w: &Rc<Host>| to.as_ref().is_some_and(|to| to.frames != Holder::new(w, None).frames);
    let named = named.filter(|(w, ..)| !elsewhere(w));
    let to = to.unwrap_or_default();
    let (steps, hit) = lead(vm, top, &to, i.at);
    match named {
        Some((w, n, _)) if !hit => lead(vm, top, &Holder::new(&w, Some(n)), i.at).0,
        _ => steps,
    }
}

/// The way from the page's window at `at` to `to`, or to what is hit in the frame there; and
/// whether anything is.
fn lead(vm: &mut Vm, top: &Rc<Host>, to: &Holder, mut at: (f64, f64)) -> (Vec<Step>, bool) {
    let (mut out, mut w) = (Vec::new(), top.clone());
    loop {
        let depth = out.len();
        let end = depth == to.frames.len() && to.node.is_some();
        let hit = match to.frames.get(depth) {
            Some(&c) => Some(c),
            None if end => to.node,
            None => crate::css::element_at(&w, at.0, at.1),
        };
        let node = hit.or_else(|| doc(&w, |d| d.document_element()));
        out.push(Step { window: w.clone(), node, at });
        let child = hit.filter(|_| !end).and_then(|n| Some((frames::child_of(&w, n)?, n)));
        let Some((child, n)) = child else { return (out, hit.is_some()) };
        let n = NodeRef { doc: w.main(), id: n };
        if let Some(b) = crate::css::box_info_of(vm, &w, n).ok().flatten() {
            let scroll = crate::scroll::position(&w);
            at = b.in_padding(at.0 + scroll.0, at.1 + scroll.1).unwrap_or(at);
        }
        w = child;
    }
}

/// Take note of where the pointer is.
fn note(top: &Rc<Host>, i: &Input) {
    let mut p = top.pointers.borrow_mut();
    p.keys = i.keys;
    if i.is_mouse() {
        p.mouse = i.id;
    }
    match p.known.iter_mut().find(|p| p.id == i.id) {
        Some(p) => {
            // (Where it is in the frames that it may leave now.)
            let by = (i.at.0 - p.at.0, i.at.1 - p.at.1);
            p.way.iter_mut().for_each(|(_, at)| *at = (at.0 + by.0, at.1 + by.1));
            (p.at, p.screen) = (i.at, i.screen);
        }
        None => p.known.push(Pointer::new(i)),
    }
}

/// Bring what scripts know of the pointer up to where it is. With `events`, one of its events is
/// about to be dispatched, which got and lost captures come before ("process pending pointer
/// capture", §4.1.3.2).
fn arrive(vm: &mut Vm, top: &Rc<Host>, i: &Input, events: bool) -> Vec<Step> {
    let button = if i.kind == Kind::Touch { 0 } else { -1 };
    let mut got = None;
    // (What has captured it and is gone has lost it before anything else happens.)
    let dead = with(top, i.id, |p| p.capture.as_ref().is_some_and(|c| live(c).is_none()));
    if events || dead == Some(true) {
        let (old, new) = with(top, i.id, |p| {
            p.pending = p.pending.take().filter(|t| live(t).is_some());
            (p.capture.clone(), p.pending.clone())
        })
        .unwrap_or_default();
        let kept = old.as_ref().zip(new.as_ref()).is_some_and(|(a, b)| same(a, b));
        if !kept {
            with(top, i.id, |p| p.capture = None);
            if let Some(old) = old {
                lose(vm, top, &old, i, button);
            }
            got = new.as_ref().and_then(live);
            with(top, i.id, |p| p.capture = new.filter(|_| got.is_some()));
        }
    }
    let to = way(vm, top, i, Heed::Capture);
    let before = with(top, i.id, |p| {
        let here = to.iter().rev().map(|s| (Rc::downgrade(&s.window), s.at)).collect();
        std::mem::replace(&mut p.way, here)
    });
    // (Events in the windows that it has left tell where it was there.)
    with(top, i.id, |p| {
        for (w, at) in before.into_iter().flatten() {
            if w.strong_count() > 0 && !p.way.iter().any(|(x, _)| Weak::ptr_eq(x, &w)) {
                p.way.push((w, at));
            }
        }
    });
    cross_to(vm, top, &to, i, false);
    if let Some((w, n)) = got {
        let at = seen_in(top, &w, i);
        fire(vm, &w, n, "gotpointercapture", i, About { at, button, ..About::default() });
        if !connected(&w, n) {
            return arrive(vm, top, i, events);
        }
    }
    to
}

/// `lostpointercapture` at `old`, or if that is gone at its document (§4.1.3.4).
fn lose(vm: &mut Vm, top: &Rc<Host>, old: &Place, i: &Input, button: i16) {
    let Some(w) = old.window.upgrade() else { return };
    let n = live(old).map_or(Document::ROOT, |(_, n)| n);
    let at = seen_in(top, &w, i);
    fire(vm, &w, n, "lostpointercapture", i, About { at, button, ..About::default() });
}

/// Where an event of the pointer goes: the innermost element on the way that is still there.
fn target(way: &[Step], i: &Input) -> Option<(Rc<Host>, NodeId, (f64, f64))> {
    let s = way.last().filter(|s| !is_gone(&s.window))?;
    let n = left_of(&s.window, s.node?, i.id)?;
    Some((s.window.clone(), n, s.at))
}

/// Dispatch mouse event `ty` for the pointer event that led `to` where it is, which may have
/// changed that. Returns whether the page leaves it to the browser to do what comes of it.
fn mouse(vm: &mut Vm, top: &Rc<Host>, to: &[Step], i: &Input, ty: &str, about: About) -> bool {
    let again;
    let to = match to.last() {
        Some(s) if is_gone(&s.window) => {
            again = way(vm, top, i, Heed::Capture);
            &again
        }
        _ => to,
    };
    cross_to(vm, top, to, i, true);
    let Some((w, n, at)) = target(to, i) else { return true };
    if ty == "mousedown" {
        with(top, i.id, |p| {
            if let Some(d) = p.down.iter_mut().find(|d| d.button == i.button) {
                d.target = place(&w, n);
            }
        });
    }
    let go = fire(vm, &w, n, ty, i, About { at, ..about });
    if ty == "mousedown" && go && i.drives && i.button == 0 {
        focus(vm, &w, n, i);
    }
    go
}

/// The WPT runner's browser gives what was pressed the focus.
fn focus(vm: &mut Vm, w: &Rc<Host>, n: NodeId, i: &Input) {
    let realm = w.frames.borrow().realm;
    vm.try_in_realm(realm, |vm| {
        crate::begin_task(vm);
        let r = match left_of(w, n, i.id) {
            Some(n) => crate::focus::pointer_pressed(vm, w, n),
            None => Ok(()),
        };
        crate::end_task(vm, w, r);
    });
}

/// `pointermove` (after `pointerrawupdate`): the pointer or its buttons changed.
fn changed(vm: &mut Vm, top: &Rc<Host>, i: &Input, about: About) -> Vec<Step> {
    let mut to = arrive(vm, top, i, true);
    if heard(top).raw && hears_raw(top) {
        if let Some((w, n, at)) = target(&to, i) {
            if crate::service_worker::secure_context(&w) {
                fire(vm, &w, n, "pointerrawupdate", i, About { at, ..about });
                to = arrive(vm, top, i, true);
            }
        }
    }
    if let Some((w, n, at)) = target(&to, i) {
        fire(vm, &w, n, "pointermove", i, About { at, ..about });
    }
    to
}

/// Whether anything listens to `pointerrawupdate` now.
fn hears_raw(top: &Rc<Host>) -> bool {
    let any = |w: &Rc<Host>| w.listeners.borrow().values().flatten().any(|l| l.ty == "pointerrawupdate");
    family(top).iter().any(any)
}

fn moved(vm: &mut Vm, top: &Rc<Host>, i: &Input) {
    note(top, i);
    drag_thumb(top, i);
    let from = with(top, i.id, |p| (p.moved_to.replace(i.screen), p.quiet));
    let (from, quiet) = from.unwrap_or_default();
    let from = from.unwrap_or(i.screen);
    let moved = (i.screen.0 - from.0, i.screen.1 - from.1);
    let about = About { button: -1, moved, ..About::default() };
    let to = changed(vm, top, i, about);
    if i.is_mouse() {
        if quiet {
            cross_to(vm, top, &to, i, true);
        } else {
            mouse(vm, top, &to, i, "mousemove", About { button: 0, ..about });
        }
    }
}

/// See what is under the pointer now, which has stayed where it was.
fn look(vm: &mut Vm, top: &Rc<Host>, i: &Input) {
    let to = arrive(vm, top, i, false);
    if i.is_mouse() && top.pointers.borrow().mouse == i.id {
        cross_to(vm, top, &to, i, true);
    }
}

/// The pointer has left the page.
fn left(vm: &mut Vm, top: &Rc<Host>, i: &Input) {
    cross_to(vm, top, &[], i, false);
    if i.is_mouse() {
        cross_to(vm, top, &[], i, true);
    }
    top.pointers.borrow_mut().known.retain(|p| p.id != i.id);
}

/// The bit of `button` in `MouseEvent.buttons`.
fn bit(button: i16) -> u16 {
    match button {
        0 => 1,
        1 => 4,
        2 => 2,
        3 => 8,
        4 => 16,
        _ => 0,
    }
}

/// What a press leaves for the browser to do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pressed {
    /// Give the focus to what is there.
    pub focus: bool,
    /// Show the context menu.
    pub menu: bool,
}

fn pressed(vm: &mut Vm, top: &Rc<Host>, i: &Input) -> Pressed {
    note(top, i);
    let is_mouse = i.is_mouse();
    // (If that is pressed already, nobody told that it was let go of.)
    with(top, i.id, |p| p.down.retain(|d| d.button != i.button));
    let menu = i.button == 2 && is_mouse;
    let first = with(top, i.id, |p| p.down.is_empty()).unwrap_or(true);
    let about = About { button: i.button, ..About::default() };
    // (It is over what it is over before the button is; a finger isn't.)
    let mut to = Vec::new();
    if is_mouse {
        to = arrive(vm, top, i, true);
    }
    with(top, i.id, |p| {
        p.buttons |= bit(i.button);
        p.moved_to = p.moved_to.or(Some(i.screen));
    });
    if !is_mouse {
        to = arrive(vm, top, i, true);
    }
    let Some((w, n, at)) = target(&to, i) else { return Pressed { focus: true, menu } };
    // (What is pressed counts as such while its listeners run: they can capture the pointer.)
    with(top, i.id, |p| {
        p.down.push(Down { button: i.button, target: place(&w, n), screen: i.screen });
        if first && !is_mouse {
            // §4.1.3.3: what a finger touches captures it.
            p.pending = Some(place(&w, n));
        }
    });
    if first {
        if i.button == 0 {
            let thumb = Thumb::at(vm, &w, n);
            with(top, i.id, |p| p.thumb = thumb);
        }
        let go = fire(vm, &w, n, "pointerdown", i, About { at, ..about });
        with(top, i.id, |p| p.quiet = !go);
    } else {
        // §4.1.1.1: other buttons are "chorded".
        to = changed(vm, top, i, about);
    }
    if !is_mouse {
        return Pressed::default();
    }
    let (quiet, count) = with(top, i.id, |p| {
        let count = count(p, i);
        // (A press elsewhere starts over.)
        p.click.take_if(|_| count == 1);
        (p.quiet, count)
    })
    .unwrap_or((false, 1));
    let focus = quiet || mouse(vm, top, &to, i, "mousedown", About { detail: count, ..about });
    let menu = menu
        && target(&to, i).is_none_or(|(w, n, at)| fire(vm, &w, n, "contextmenu", i, About { at, ..about }));
    Pressed { focus, menu }
}

/// The how manieth click in a row one here and now is.
fn count(p: &Pointer, i: &Input) -> u32 {
    let near = |c: &&Click| {
        c.button == i.button
            && i.time - c.time < DOUBLE.0
            && (c.screen.0 - i.screen.0).abs() <= DOUBLE.1
            && (c.screen.1 - i.screen.1).abs() <= DOUBLE.1
    };
    p.click.as_ref().filter(near).map_or(1, |c| c.count + 1)
}

/// What came of letting go of a button.
#[derive(Default)]
pub struct Released {
    /// The browser is to do what a click there does besides its activation behavior: there was one,
    /// and the page didn't cancel it.
    pub go: bool,
    /// What that behavior leaves to the browser, in which window.
    pub act: Option<(Rc<Host>, UserAct)>,
}

impl From<bool> for Released {
    fn from(go: bool) -> Released {
        Released { go, act: None }
    }
}

/// The button is let go of. `click` tells whether that can be a click.
fn released(vm: &mut Vm, top: &Rc<Host>, i: &Input, click: bool) -> Released {
    note(top, i);
    drag_thumb(top, i);
    let thumb = with(top, i.id, |p| p.thumb.take().filter(|_| i.button == 0)).flatten();
    let to = arrive(vm, top, i, true);
    let Some((down, last, quiet, captured, count)) = with(top, i.id, |p| {
        p.buttons &= !bit(i.button);
        let down = p.down.iter().position(|d| d.button == i.button).map(|at| p.down.remove(at));
        if p.down.is_empty() {
            p.buttons = 0;
        }
        (down, p.down.is_empty(), p.quiet, p.capture.clone(), count(p, i))
    }) else {
        return click.into();
    };
    // (A finger that went on was no tap.)
    let far = |d: &Down| {
        let (x, y) = (d.screen.0 - i.screen.0, d.screen.1 - i.screen.1);
        !i.is_mouse() && x.hypot(y) > TAP
    };
    let down = down.filter(|d| click && !far(d));
    let about = About { button: i.button, ..About::default() };
    let mut to = to;
    if !last {
        to = changed(vm, top, i, about);
    } else if let Some((w, n, at)) = target(&to, i) {
        fire(vm, &w, n, "pointerup", i, About { at, ..about });
    }
    if i.is_mouse() && !quiet {
        mouse(vm, top, &to, i, "mouseup", About { detail: count, ..about });
    }
    // UI Events §3.4.5: a click is at the nearest element around both ends; a captured pointer's is
    // at what has captured it.
    let over = target(&to, i);
    let hit = down.as_ref().zip(over).and_then(|(d, (w, n, at))| {
        let n = match captured.as_ref().and_then(live) {
            Some((c, n)) => Rc::ptr_eq(&c, &w).then_some(n),
            None => live(&d.target).filter(|(d, _)| Rc::ptr_eq(d, &w)).and_then(|(_, a)| {
                doc(&w, |d| {
                    let of_n = around(d, n);
                    around(d, a).into_iter().find(|n| of_n.contains(n))
                })
            }),
        };
        Some((w, n?, at))
    });
    if last {
        // §4.1.3.4 "implicit release of pointer capture".
        let lost = with(top, i.id, |p| {
            (p.pending, p.quiet) = (None, false);
            p.capture.take()
        });
        if let Some(lost) = lost.flatten() {
            lose(vm, top, &lost, i, -1);
        }
    }
    with(top, i.id, |p| p.named.iter_mut().for_each(|n| n.2 = false));
    if i.is_mouse() {
        look(vm, top, i);
    } else {
        cross_to(vm, top, &[], i, false);
        if down.is_some() && !quiet && i.primary {
            tap(vm, top, i);
        }
    }
    // A switch whose thumb was dragged is clicked if that is at the other end, wherever the pointer
    // is, and not if it is back (HTML §4.10.5.1.15).
    let dragged = thumb.filter(|t| t.crossed && t.is_whole());
    let hit = match (&dragged, hit) {
        (Some(t), _) if !t.over => return false.into(),
        (Some(t), hit) => live(&t.switch).map(|(w, n)| (w, n, hit.map_or(i.at, |(_, _, at)| at))),
        (None, hit) => hit,
    };
    let Some((w, n, at)) = hit else { return down.is_some().into() };
    let count = with(top, i.id, |p| {
        let same = p.click.as_ref().is_some_and(|c| same(&c.target, &place(&w, n)));
        let count = if same { count } else { 1 };
        let target = place(&w, n);
        p.click = Some(Click { button: i.button, target, screen: i.screen, time: i.time, count });
        count
    });
    if !connected(&w, n) {
        return true.into();
    }
    let about = About { at, detail: count.unwrap_or(1), ..about };
    let ty = if i.button == 0 { "click" } else { "auxclick" };
    let mut click = || fire(vm, &w, n, ty, i, about);
    let (go, act) = if i.drives { (click(), None) } else { for_browser(&w, click) };
    if dragged.is_some() {
        // (The browser would do more to what is at the pointer.)
        return false.into();
    }
    if i.button == 0 && about.detail == 2 && connected(&w, n) {
        fire(vm, &w, n, "dblclick", i, about);
    }
    Released { go, act: act.map(|act| (w, act)) }
}

/// The thumb of a switch (HTML §4.10.5.1.15, `<input type=checkbox switch>`) as a pointer drags it
/// from one end of the track to the other.
struct Thumb {
    switch: Place,
    /// Whether the switch was on, which ends the drag if it changes.
    on: bool,
    /// How much of the way to the other end one px to the right and one px down is.
    along: (f64, f64),
    /// The thumb is nearer to the other end, and whether it ever was.
    over: bool,
    crossed: bool,
}

impl Thumb {
    fn at(vm: &mut Vm, w: &Rc<Host>, n: NodeId) -> Option<Thumb> {
        let on = Thumb::state(w, n)?;
        let b = crate::css::box_info_of(vm, w, NodeRef { doc: w.main(), id: n }).ok().flatten()?;
        let style = doc(w, |d| w.embedder.computed_style(d, n));
        let back = style.iter().any(|(n, v)| n == "direction" && v == "rtl");
        // (There are no vertical writing modes yet, and it looks like any check box: both ways do.)
        let sign = if on == back { 1.0 } else { -1.0 };
        let share = |size: f64| if size > 0.0 { sign / size } else { 0.0 };
        let along = (share(b.border[2]), share(b.border[3]));
        Some(Thumb { switch: place(w, n), on, along, over: false, crossed: false })
    }

    /// Whether `n` is a switch that can be used, and on.
    fn state(w: &Rc<Host>, n: NodeId) -> Option<bool> {
        doc(w, |d| {
            let switch = d.is_html(n, "input")
                && d.input_type(n) == bb_dom::InputType::Checkbox
                && d.attr(n, "switch").is_some()
                && !d.is_disabled(n);
            switch.then(|| d.checkedness(n))
        })
    }

    /// Whether it is still what it was when the drag began.
    fn is_whole(&self) -> bool {
        live(&self.switch).and_then(|(w, n)| Thumb::state(&w, n)) == Some(self.on)
    }
}

/// The pointer moves the thumb that it drags, if any.
fn drag_thumb(top: &Rc<Host>, i: &Input) {
    with(top, i.id, |p| {
        p.thumb.take_if(|t| !t.is_whole());
        let Some(from) = p.down.first().map(|d| d.screen) else { return };
        if let Some(t) = &mut p.thumb {
            let (x, y) = (i.screen.0 - from.0, i.screen.1 - from.1);
            t.over = x * t.along.0 + y * t.along.1 >= 0.5;
            t.crossed |= t.over;
        }
    });
}

/// §11: the mouse events of a tap, for pages that know of nothing else. The mouse then stays there.
fn tap(vm: &mut Vm, top: &Rc<Host>, i: &Input) {
    let to = way(vm, top, i, Heed::Nothing);
    top.pointers.borrow_mut().mouse = i.id;
    mouse(vm, top, &to, i, "mousemove", About::default());
    for (ty, buttons) in [("mousedown", 1), ("mouseup", 0)] {
        with(top, i.id, |p| p.buttons = buttons);
        mouse(vm, top, &to, i, ty, About { detail: 1, ..About::default() });
    }
}

// ---- pointer capture (§4.1.3) ----

/// The pointer that the call is about, an active one.
fn active(vm: &mut Vm, c: &NativeCall) -> JsResult<(Rc<Host>, NodeId, i32)> {
    let (h, n) = this_node(vm, &c.this, C::Element)?;
    let v = c.arg(0);
    let id = vm.to_int32(&v)?;
    let h = frames::doc_window(&h, n.doc).unwrap_or(h);
    if id != MOUSE && with(&h, id, |_| ()).is_none() {
        return crate::exception::throw(vm, "NotFoundError", "there is no such pointer");
    }
    Ok((h, n.id, id))
}

pub fn setup_element(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "setPointerCapture", 1, |vm, c| {
        let (h, n) = this_node(vm, &c.this, C::Element)?;
        let there = crate::host::with_doc(vm, &h, n.doc, |d| d.is_connected(n.id))?;
        let (h, n, id) = active(vm, &c)?;
        if !there {
            return crate::exception::throw(vm, "InvalidStateError", "the element is not in a document");
        }
        with(&h, id, |p| {
            // (It must be pressed, and over the element's document.)
            let here = p.way.first().is_some_and(|(w, _)| w.as_ptr() == Rc::as_ptr(&h));
            if !p.down.is_empty() && here {
                p.pending = Some(place(&h, n));
            }
        });
        Ok(Value::Undefined)
    });
    op(vm, proto, "releasePointerCapture", 1, |vm, c| {
        let (h, n, id) = active(vm, &c)?;
        with(&h, id, |p| {
            if p.pending.as_ref().is_some_and(|t| same(t, &place(&h, n))) {
                p.pending = None;
            }
        });
        Ok(Value::Undefined)
    });
    op(vm, proto, "hasPointerCapture", 1, |vm, c| {
        let (h, n) = this_node(vm, &c.this, C::Element)?;
        let v = c.arg(0);
        let id = vm.to_int32(&v)?;
        let h = frames::doc_window(&h, n.doc).unwrap_or(h);
        let has = with(&h, id, |p| p.pending.as_ref().is_some_and(|t| same(t, &place(&h, n.id))));
        Ok(Value::Bool(has.unwrap_or(false)))
    });
}

// ---- for the embedder ----

/// The window and element of the page of `h` that has captured pointer `id`, or does from its next
/// event on. (The element may have been removed since: the embedder has the document.)
pub fn captured(h: &Rc<Host>, id: i32) -> Option<(Rc<Host>, NodeId)> {
    let p = with(&top_of(h), id, |p| p.pending.clone())??;
    let w = p.window.upgrade().filter(|w| !is_gone(w) && w.main() == p.node.doc)?;
    Some((w, p.node.id))
}

impl crate::Window {
    /// The pointer is somewhere else.
    pub fn pointer_moved(&mut self, i: &Input) {
        let top = top_of(&self.host);
        moved(&mut self.vm, &top, i);
    }

    /// The pointer has left the page.
    pub fn pointer_left(&mut self, i: &Input) {
        let top = top_of(&self.host);
        left(&mut self.vm, &top, i);
    }

    /// What is under the pointer may have changed.
    pub fn pointer_stayed(&mut self, i: &Input) {
        let top = top_of(&self.host);
        if with(&top, i.id, |_| ()).is_some() {
            look(&mut self.vm, &top, i);
        }
    }

    /// `i.button` was pressed.
    pub fn pointer_pressed(&mut self, i: &Input) -> Pressed {
        let top = top_of(&self.host);
        pressed(&mut self.vm, &top, i)
    }

    /// `i.button` was let go of; `click` tells whether that can be a click.
    pub fn pointer_released(&mut self, i: &Input, click: bool) -> Released {
        let top = top_of(&self.host);
        released(&mut self.vm, &top, i, click)
    }
}

// ---- the WPT runner's pointers ----

/// What the runner's `test_driver` does with a pointer.
pub struct Act {
    what: What,
    i: Input,
    on: Option<Named>,
}

#[derive(Clone, Copy, PartialEq)]
enum What {
    Move,
    Down,
    Up,
}

/// Where a point of window `h`'s viewport is in the page's.
fn outward(vm: &mut Vm, h: &Rc<Host>, mut at: (f64, f64)) -> (f64, f64) {
    let mut cur = h.clone();
    while let Some((up, container)) = frames::parent_of(&cur) {
        let n = NodeRef { doc: up.main(), id: container };
        let info = crate::css::box_info_of(vm, &up, n).ok().flatten();
        let back = info.and_then(|b| b.to_padding).and_then(|p| p.inverse());
        if let Some(p) = back.and_then(|p| p.map(at.0 as f32, at.1 as f32)) {
            let scroll = crate::scroll::position(&up);
            at = (f64::from(p.x) - scroll.0, f64::from(p.y) - scroll.1);
        }
        cur = up;
    }
    at
}

/// `:hover` and `:active` for the end of the way.
fn point(top: &Rc<Host>, way: &[Step], press: Option<bool>) {
    for w in family(top).into_iter().filter(|w| Rc::ptr_eq(&top_of(w), top)) {
        let id = way.iter().find(|s| Rc::ptr_eq(&s.window, &w)).and_then(|s| s.node);
        let end = way.last().is_some_and(|s| Rc::ptr_eq(&s.window, &w));
        let mut docs = w.docs.borrow_mut();
        let Some(d) = docs.get_mut(w.main() as usize) else { continue };
        let changed = match press {
            None => d.set_hovered(id),
            Some(down) => d.set_pressed(id.filter(|_| down && end)),
        };
        if let Some(&first) = changed.first() {
            d.mark_style_dirty(first);
        }
    }
}

/// `__bbTestDriver(window, ":pointer", init)`: a pointer does something, in a task of its own.
/// `init.done` is called after that.
pub(crate) fn driver(vm: &mut Vm, h: &Rc<Host>, init: &Value) -> R {
    let mut number = |name: &'static str| -> JsResult<f64> {
        let v = dict_get(vm, init, name)?;
        vm.to_number(&v)
    };
    let at = (number("clientX")?, number("clientY")?);
    let (id, button) = (number("pointerId")? as i32, number("button")? as i16);
    let mut flag = |name: &'static str| -> JsResult<bool> {
        let v = dict_get(vm, init, name)?;
        Ok(vm.to_boolean(&v))
    };
    let keys = Keys {
        shift: flag("shiftKey")?,
        ctrl: flag("ctrlKey")?,
        alt: flag("altKey")?,
        meta: flag("metaKey")?,
    };
    let primary = flag("isPrimary")?;
    let mut text = |name: &'static str| -> JsResult<String> {
        let v = dict_get(vm, init, name)?;
        vm.to_string(&v).map(|s| bb_js::vm::to_rust(&s))
    };
    let (what, kind) = (text("what")?, text("pointerType")?);
    let what = match what.as_str() {
        "down" => What::Down,
        "up" => What::Up,
        "move" => What::Move,
        // Only the modifier keys have changed (and Tab lets go of what is pressed). Space presses the
        // element that it will click.
        _ => {
            top_of(h).pointers.borrow_mut().keys = keys;
            if what == "space" || what == "tab" {
                let v = dict_get(vm, init, "on")?;
                let n = crate::host::node_of(vm, &v).filter(|n| n.doc == h.main()).map(|n| n.id);
                let mut docs = h.docs.borrow_mut();
                let d = &mut docs[h.main() as usize];
                if let Some(&first) = d.set_held(n).first() {
                    d.mark_style_dirty(first);
                }
            }
            if what == "tab" {
                point(&top_of(h), &[], Some(false));
            }
            return Ok(Value::Undefined);
        }
    };
    let kind = match kind.as_str() {
        "touch" => Kind::Touch,
        "pen" => Kind::Pen,
        _ => Kind::Mouse,
    };
    let node = |vm: &mut Vm, name: &'static str| -> JsResult<Option<(Rc<Host>, NodeId)>> {
        let v = dict_get(vm, init, name)?;
        Ok(crate::host::node_of(vm, &v).and_then(|n| Some((frames::doc_window(h, n.doc)?, n.id))))
    };
    // The coordinates are in the viewport of this document's window.
    let from = node(vm, "view")?.map_or_else(|| h.clone(), |(w, _)| w);
    let at = outward(vm, &from, at);
    let force = dict_get(vm, init, "force")?;
    let force = vm.to_boolean(&force);
    let on = node(vm, "on")?.map(|(w, n)| match frames::child_of(&w, n) {
        // (A frame's container stands for what is in the frame.)
        Some(child) => {
            let body = doc(&child, |d| d.body().or_else(|| d.document_element()));
            (child, body.unwrap_or(Document::ROOT), false)
        }
        None => (w, n, force),
    });
    let time = h.embedder.now_ms();
    let i = Input { id, kind, primary, button, at, screen: at, keys, time, drives: true };
    let done = dict_get(vm, init, "done")?;
    let mut tasks = h.tasks.borrow_mut();
    tasks.push_back(crate::host::Task::Pointer(Box::new(Act { what, i, on })));
    tasks.push_back(crate::host::Task::Call(done, Value::Undefined, Vec::new()));
    Ok(Value::Undefined)
}

pub(crate) fn act(vm: &mut Vm, h: &Rc<Host>, a: Act) {
    let (top, i) = (top_of(a.on.as_ref().map_or(h, |(w, ..)| w)), a.i);
    if a.what == What::Down && !i.is_mouse() {
        let mut p = top.pointers.borrow_mut();
        p.known.retain(|p| p.id != i.id);
        p.known.push(Pointer::new(&i));
    }
    let is_down = with(&top, i.id, |p| !p.down.is_empty()).unwrap_or(false);
    if !i.is_mouse() && a.what == What::Move && !is_down {
        return; // It isn't anywhere yet.
    }
    note(&top, &i);
    with(&top, i.id, |p| p.named = a.on);
    let to = way(vm, &top, &i, Heed::Pending);
    if i.is_mouse() {
        point(&top, &to, None);
    }
    match a.what {
        What::Move => moved(vm, &top, &i),
        What::Down => {
            if i.button == 0 {
                point(&top, &to, Some(true));
            }
            pressed(vm, &top, &i);
        }
        What::Up => {
            if i.button == 0 {
                point(&top, &[], Some(false));
            }
            released(vm, &top, &i, true);
            if !i.is_mouse() {
                top.pointers.borrow_mut().known.retain(|p| p.id != i.id);
            }
        }
    }
}

impl crate::Window {
    /// See what is under the test driver's pointers now, before a rendering update: the page may
    /// have changed.
    pub fn refresh_pointer(&mut self) {
        for top in family(&self.host).into_iter().filter(|w| frames::parent_of(w).is_none()) {
            let time = top.embedder.now_ms();
            let input = |x: &Pointer, keys: Keys| {
                let (id, kind, primary, at, screen) = (x.id, x.kind, x.primary, x.at, x.screen);
                Input { id, kind, primary, button: -1, at, screen, keys, time, drives: true }
            };
            let inputs: Vec<Input> = {
                let p = top.pointers.borrow();
                p.known.iter().map(|x| input(x, p.keys)).filter(Input::is_mouse).collect()
            };
            for i in inputs {
                point(&top, &way(&mut self.vm, &top, &i, Heed::Pending), None);
                look(&mut self.vm, &top, &i);
            }
        }
    }
}
