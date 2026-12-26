//! Scrolling the viewport of a window (CSSOM View §3.1, §4, §6 and §13.2): the methods and
//! attributes that scripts scroll with, `scroll` and `scrollend` events, and "scroll to the
//! fragment" with the document's target element (HTML §7.4.6.4).
//!
//! A window's position is kept here ([`Scroll`]); the embedder says how far the document
//! reaches ([`Embedder::scroll_size`](crate::host::Embedder::scroll_size)), follows
//! [`position`], and reports what the user scrolled with [`scrolled_by_user`].
//!
//! Not done yet:
//! - elements that scroll their own overflow: only a viewport scrolls, so their `scrollTop`
//!   stays 0;
//! - the `scroll-behavior`, `scroll-margin` and `scroll-padding` properties, scroll snapping and
//!   scroll anchoring.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bb_dom::{Document, NodeId, QuirksMode};
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::host::*;
use crate::idl::{attr, attr_with, op};

type R = JsResult<Value>;

/// How long a smooth scroll takes, in milliseconds (its duration is the user agent's to choose).
const SMOOTH_MS: f64 = 250.0;
/// A scroll by the user has ended once nothing has scrolled for so long, in milliseconds.
const USER_QUIET_MS: f64 = 100.0;
/// Positions closer than this are the same (the browser keeps its own in single precision).
const SAME: f64 = 0.05;

/// The scroll state of a window's viewport.
#[derive(Default)]
pub struct Scroll {
    /// The position, as last set (the document may have become shorter: see [`position`]).
    offset: Cell<(f64, f64)>,
    /// How often the position changed.
    count: Cell<u64>,
    /// "Pending scroll events" (CSSOM View §13.2): a `scroll` event at the document.
    pending: Cell<bool>,
    /// When the `scrollend` event is due, on the embedder's clock.
    end_due: Cell<Option<f64>>,
    /// The ongoing smooth scroll.
    smooth: Cell<Option<Smooth>>,
    /// "Pending scroll promises".
    promises: RefCell<Vec<ObjRef>>,
    /// Where the document goes once it has loaded.
    landing: Cell<Landing>,
}

impl Scroll {
    pub fn trace(&self, out: &mut Vec<ObjRef>) {
        out.extend(self.promises.borrow().iter().copied());
    }
}

#[derive(Clone, Copy)]
struct Smooth {
    from: (f64, f64),
    to: (f64, f64),
    /// On the embedder's clock.
    start: f64,
}

/// Where a loading document is scrolled to.
#[derive(Clone, Copy, Default, PartialEq)]
enum Landing {
    /// To what its URL's fragment names.
    #[default]
    Fragment,
    /// To the position its session history entry had.
    Restored(f64, f64),
    /// Nowhere: its session history entry leaves that to the page.
    Stay,
    /// It is there, or the user or the page has scrolled it since.
    Done,
}

/// ScrollBehavior; "auto" is instant here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Behavior {
    Instant,
    Smooth,
}

/// ScrollLogicalPosition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Start,
    Center,
    End,
    Nearest,
}

// ---- the position ----

/// The size of window `h`'s "viewport scrolling area": its document's, and at least the
/// viewport's.
pub(crate) fn area(h: &Host) -> (f64, f64) {
    let (w, height) = h.embedder.viewport();
    let Ok(docs) = h.docs.try_borrow() else { return (w, height) };
    match docs.get(h.main() as usize).and_then(|d| h.embedder.scroll_size(d)) {
        Some(s) => (s.0.max(w), s.1.max(height)),
        None => (w, height),
    }
}

/// The largest position of window `h`'s viewport: what its document has beyond it.
fn limits(h: &Host) -> (f64, f64) {
    let ((aw, ah), (w, height)) = (area(h), h.embedder.viewport());
    (aw - w, ah - height)
}

/// The scroll position of window `h`'s viewport (`scrollX`, `scrollY`).
pub fn position(h: &Host) -> (f64, f64) {
    let (x, y) = h.scroll.offset.get();
    if (x, y) == (0.0, 0.0) {
        return (x, y);
    }
    let (mx, my) = limits(h);
    (x.min(mx), y.min(my))
}

/// `position`, without asking for a layout: it can be past the end of a document that has
/// become shorter.
pub fn offset(h: &Host) -> (f64, f64) {
    h.scroll.offset.get()
}

/// How often the position of window `h`'s viewport has changed.
pub fn count(h: &Host) -> u64 {
    h.scroll.count.get()
}

fn clamped(h: &Host, (x, y): (f64, f64)) -> (f64, f64) {
    let (mx, my) = limits(h);
    (x.clamp(0.0, mx), y.clamp(0.0, my))
}

/// Move the viewport, whose document needs a `scroll` event then (CSSOM View §13.2).
fn place(h: &Host, to: (f64, f64)) -> bool {
    let s = &h.scroll;
    if s.offset.replace(to) == to {
        return false;
    }
    s.count.set(s.count.get() + 1);
    s.pending.set(true);
    true
}

/// "Perform a scroll" of window `h`'s viewport to `to` (CSSOM View §3.1), which is within
/// `limits`. Returns whether that changes the position, now or in time.
fn perform(vm: &mut Vm, h: &Host, to: (f64, f64), behavior: Behavior) -> bool {
    let s = &h.scroll;
    if s.smooth.take().is_some() {
        settle(vm, h, true);
    }
    let from = position(h);
    if from == to {
        // The document has become shorter than where it was scrolled to: it is here for good.
        if s.offset.get() != to {
            place(h, to);
        }
        return false;
    }
    let now = h.embedder.now_ms();
    match behavior {
        Behavior::Smooth => {
            s.smooth.set(Some(Smooth { from, to, start: now }));
            s.end_due.set(None);
        }
        Behavior::Instant => {
            place(h, to);
            s.end_due.set(Some(now));
        }
    }
    true
}

/// Scroll window `h`'s viewport to `to`, for a script or a navigation.
fn scroll_to(vm: &mut Vm, h: &Host, to: (f64, f64), behavior: Behavior) -> bool {
    h.scroll.landing.set(Landing::Done);
    let to = clamped(h, to);
    perform(vm, h, to, behavior)
}

/// Resolve the pending scroll promises with a ScrollResult (CSSOM View §3.1).
fn settle(vm: &mut Vm, h: &Host, interrupted: bool) {
    let promises = std::mem::take(&mut *h.scroll.promises.borrow_mut());
    let kept: Vec<Value> = promises.iter().copied().map(Value::Object).collect();
    vm.with_roots(kept, |vm| {
        for p in promises {
            let result = result(vm, interrupted);
            vm.fulfill_promise(p, result);
        }
    });
}

fn result(vm: &mut Vm, interrupted: bool) -> Value {
    let o = vm.new_object();
    let _ = crate::idl::json_field(vm, o, "interrupted", Value::Bool(interrupted));
    Value::Object(o)
}

/// The user scrolled window `h`'s viewport to (x, y), or its document became shorter.
pub fn scrolled_by_user(h: &Host, x: f64, y: f64) {
    let (ox, oy) = h.scroll.offset.get();
    if (ox - x).abs() < SAME && (oy - y).abs() < SAME {
        return;
    }
    h.scroll.smooth.set(None);
    h.scroll.landing.set(Landing::Done);
    place(h, (x, y));
    h.scroll.end_due.set(Some(h.embedder.now_ms() + USER_QUIET_MS));
}

// ---- the events ----

/// Whether window `h` has scroll steps to run in its next rendering update.
pub fn has_work(h: &Host) -> bool {
    let s = &h.scroll;
    s.pending.get()
        || s.end_due.get().is_some()
        || s.smooth.get().is_some()
        || !s.promises.borrow().is_empty()
}

/// CSSOM View §13.2 "run the scroll steps" for window `h`'s document, after taking an ongoing
/// smooth scroll on.
pub fn run_steps(vm: &mut Vm, h: &Host) -> JsResult<()> {
    let s = &h.scroll;
    let now = h.embedder.now_ms();
    if let Some(m) = s.smooth.get() {
        let t = ((now - m.start) / SMOOTH_MS).clamp(0.0, 1.0);
        // Fast at first, then slower.
        let eased = 1.0 - (1.0 - t).powi(3);
        let at = |a: f64, b: f64| if t >= 1.0 { b } else { (a + (b - a) * eased).round() };
        place(h, clamped(h, (at(m.from.0, m.to.0), at(m.from.1, m.to.1))));
        if t >= 1.0 {
            s.smooth.set(None);
            s.end_due.set(Some(now));
        }
    }
    let document = NodeRef { doc: h.main(), id: Document::ROOT };
    if s.pending.replace(false) {
        let target = wrap(vm, h, document)?;
        crate::events::fire(vm, h, target, "scroll", true, false)?;
    }
    if s.end_due.get().is_some_and(|due| due <= now) {
        s.end_due.set(None);
        let target = wrap(vm, h, document)?;
        crate::events::fire(vm, h, target, "scrollend", true, false)?;
    }
    if s.smooth.get().is_none() && s.end_due.get().is_none() {
        settle(vm, h, false);
    }
    Ok(())
}

// ---- scrolling an element into view ----

/// Where a viewport of size `view` at `pos` goes to show `len` at `start` as `align` asks
/// (CSSOM View §6.1 "determine the scroll-into-view position").
fn aligned(align: Align, pos: f64, view: f64, start: f64, len: f64) -> f64 {
    let (end, bottom) = (start + len, pos + view);
    match align {
        Align::Start => start,
        Align::End => end - view,
        Align::Center => start - (view - len) / 2.0,
        Align::Nearest if start >= pos && end <= bottom || start < pos && end > bottom => pos,
        Align::Nearest if (start < pos) == (len <= view) => start,
        Align::Nearest => end - view,
    }
}

/// "Scroll an element into view" (CSSOM View §6.1): the viewport of window `h`, which shows
/// element `n`, and (unless `nearest_only`) those of the frames around it that are of its origin.
/// Returns whether there was something to scroll to.
pub fn into_view(
    vm: &mut Vm,
    h: &Host,
    n: NodeId,
    behavior: Behavior,
    (block, inline): (Align, Align),
    nearest_only: bool,
) -> JsResult<bool> {
    let Some(b) = crate::css::box_info_of(vm, h, NodeRef { doc: h.main(), id: n })? else { return Ok(false) };
    let (mut rect, mut fixed) = (b.border, b.fixed);
    let mut window: Option<Rc<Host>> = None;
    h.scroll.landing.set(Landing::Done);
    loop {
        let w = window.as_deref().unwrap_or(h);
        let (pos, view) = (position(w), w.embedder.viewport());
        // (Scrolling the viewport doesn't move what is fixed to it.)
        let mut to = pos;
        if !fixed {
            to = (
                aligned(inline, pos.0, view.0, rect[0], rect[2]),
                aligned(block, pos.1, view.1, rect[1], rect[3]),
            );
            to = clamped(w, to);
            perform(vm, w, to, behavior);
        }
        if nearest_only {
            return Ok(true);
        }
        let Some((parent, container)) = crate::frames::parent_of(w) else { return Ok(true) };
        if !crate::frames::same_origin_domain(h, &parent) {
            return Ok(true);
        }
        // Its place in the parent's document, as far as the frame shows it.
        let at = NodeRef { doc: parent.main(), id: container };
        let Some(b) = crate::css::box_info_of(vm, &parent, at)? else { return Ok(true) };
        fixed = b.fixed;
        let (left, top) = (b.border[0] + b.client[0], b.border[1] + b.client[1]);
        rect = [left + rect[0] - to.0, top + rect[1] - to.1, rect[2].min(view.0), rect[3].min(view.1)];
        window = Some(parent);
    }
}

/// Scroll window `h`'s viewport, and the frames around it, so that all of element `n` shows: to
/// the middle if it doesn't already.
pub fn reveal(vm: &mut Vm, h: &Host, n: NodeId) -> JsResult<()> {
    let Some(b) = crate::css::box_info_of(vm, h, NodeRef { doc: h.main(), id: n })? else { return Ok(()) };
    let (pos, view, r) = (position(h), h.embedder.viewport(), b.border);
    let shows = |start: f64, len: f64, pos: f64, view: f64| start >= pos && start + len <= pos + view;
    let align = |shown: bool| if shown { Align::Nearest } else { Align::Center };
    let block = align(shows(r[1], r[3], pos.1, view.1));
    into_view(vm, h, n, Behavior::Instant, (block, Align::Nearest), false).map(|_| ())
}

// ---- fragments and session history ----

/// What a URL's fragment names in a document (HTML §7.4.6.4 "indicated part").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Nothing,
    Top,
    Element(NodeId),
}

/// "Select the indicated part" for the fragment `fragment` of document `d`'s URL.
pub fn indicated_part(d: &Document, fragment: Option<&str>) -> Part {
    let Some(fragment) = fragment else { return Part::Nothing };
    if fragment.is_empty() {
        return Part::Top;
    }
    match crate::render_blocking::indicated(d, fragment) {
        Some(n) => Part::Element(n),
        None => {
            let decoded = bb_url::percent::percent_decode(fragment.as_bytes());
            if decoded.eq_ignore_ascii_case(b"top") {
                Part::Top
            } else {
                Part::Nothing
            }
        }
    }
}

/// The indicated part of window `h`'s document, which becomes its target element.
fn target(vm: &mut Vm, h: &Host) -> JsResult<Part> {
    let fragment = h.url.borrow().fragment().map(str::to_string);
    let (part, old) = with_doc(vm, h, h.main(), |d| (indicated_part(d, fragment.as_deref()), d.target()))?;
    let new = match part {
        Part::Element(n) => Some(n),
        _ => None,
    };
    if old != new {
        with_doc_mut(vm, h, h.main(), |d| d.set_target(new))?;
    }
    Ok(part)
}

/// HTML §7.4.6.4 "scroll to the fragment" of window `h`'s document.
pub fn to_fragment(vm: &mut Vm, h: &Host) -> JsResult<Part> {
    let part = target(vm, h)?;
    match part {
        Part::Nothing => {}
        Part::Top => {
            scroll_to(vm, h, (0.0, 0.0), Behavior::Instant);
        }
        Part::Element(n) => {
            crate::details::reveal(vm, h, n)?;
            into_view(vm, h, n, Behavior::Instant, (Align::Start, Align::Nearest), false)?;
            crate::focus::fragment_target(vm, h, n)?;
        }
    }
    Ok(part)
}

/// Scroll window `h` back to where session history entry `entry` was left, unless the page sees
/// to that (HTML §7.4.6.5 "restore persisted state").
pub fn restore(vm: &mut Vm, h: &Rc<Host>, entry: &crate::history::Entry) -> JsResult<()> {
    target(vm, h)?;
    if let (true, Some(to)) = (crate::history::restores_scroll(h), entry.scroll.get()) {
        scroll_to(vm, h, to, Behavior::Instant);
    }
    Ok(())
}

/// "Process scroll behavior" of a NavigateEvent that window `h`'s page handles (HTML
/// §7.2.6.10.5). `traversal`: how often the document had scrolled when it began, if it is one.
pub fn after_navigation(vm: &mut Vm, h: &Rc<Host>, traversal: Option<u64>) -> JsResult<()> {
    if let Some(before) = traversal {
        target(vm, h)?;
        let entry = crate::history::current_entry(h);
        if let (Some(to), true) = (entry.and_then(|e| e.scroll.get()), count(h) == before) {
            scroll_to(vm, h, to, Behavior::Instant);
        }
        return Ok(());
    }
    if to_fragment(vm, h)? == Part::Nothing {
        scroll_to(vm, h, (0.0, 0.0), Behavior::Instant);
    }
    Ok(())
}

/// Window `h`'s new document takes the place of the one that session history entry `entry` had:
/// it goes to where that was.
pub fn returns_to(h: &Host, entry: &crate::history::Entry) {
    h.scroll.landing.set(match entry.scroll.get() {
        _ if entry.manual_scroll.get() => Landing::Stay,
        Some((x, y)) => Landing::Restored(x, y),
        None => Landing::Fragment,
    });
}

/// Window `h`'s document goes to `to` once it has loaded, rather than to its URL's fragment (None:
/// it stays where it is).
pub fn land_at(h: &Host, to: Option<(f64, f64)>) {
    h.scroll.landing.set(to.map_or(Landing::Stay, |(x, y)| Landing::Restored(x, y)));
}

/// "Try to scroll to the fragment" (HTML §7.4.6.3) once window `h`'s document is parsed, and
/// again (`loaded`) once all that moves its contents about has come; neither once the user or
/// the page has scrolled it.
pub fn land(vm: &mut Vm, h: &Host, loaded: bool) {
    let landing = h.scroll.landing.get();
    let r = match landing {
        Landing::Fragment => to_fragment(vm, h).map(|_| ()),
        Landing::Restored(x, y) => target(vm, h).map(|_| {
            scroll_to(vm, h, (x, y), Behavior::Instant);
        }),
        Landing::Stay => target(vm, h).map(|_| ()),
        Landing::Done => Ok(()),
    };
    if let Err(e) = r {
        crate::events::report_exception(vm, e);
    }
    h.scroll.landing.set(if loaded { Landing::Done } else { landing });
}

// ---- the APIs ----

/// The outcome of an operation that returns a promise: what goes wrong rejects it.
fn promised(vm: &mut Vm, r: JsResult<Option<Rc<Host>>>) -> R {
    let p = vm.new_promise(None);
    match r {
        // The scroll that this window has begun, or a rendering update for one just done.
        Ok(Some(h)) => h.scroll.promises.borrow_mut().push(p),
        Ok(None) => {
            let result = vm.with_roots(vec![Value::Object(p)], |vm| result(vm, false));
            vm.fulfill_promise(p, result);
        }
        Err(e) if vm.terminated => return Err(e),
        Err(e) => vm.reject_promise(p, e),
    }
    Ok(Value::Object(p))
}

/// A dictionary's member, None when it isn't there.
fn member(vm: &mut Vm, options: &Value, name: &str) -> JsResult<Option<Value>> {
    if options.is_nullish() {
        return Ok(None);
    }
    let v = vm.get_value_prop(options, &Value::str(name))?;
    Ok((!matches!(v, Value::Undefined)).then_some(v))
}

/// A dictionary's member of an enumeration type.
fn choice<T: Copy>(vm: &mut Vm, options: &Value, name: &str, values: &[(&str, T)]) -> JsResult<Option<T>> {
    let Some(v) = member(vm, options, name)? else { return Ok(None) };
    let s = rstr(vm, &v)?;
    match values.iter().find(|(n, _)| *n == s) {
        Some(&(_, t)) => Ok(Some(t)),
        None => vm.type_error(&format!("'{s}' is not a valid value for {name}")),
    }
}

fn behavior(vm: &mut Vm, options: &Value) -> JsResult<Behavior> {
    use Behavior::*;
    let values = [("auto", Instant), ("instant", Instant), ("smooth", Smooth)];
    Ok(choice(vm, options, "behavior", &values)?.unwrap_or(Instant))
}

/// CSSOM View §3.2 "normalize non-finite values".
fn finite(x: f64) -> f64 {
    if x.is_finite() {
        x
    } else {
        0.0
    }
}

/// The arguments of `scroll()` and `scrollBy()`: (x, y), and how; a coordinate that the
/// options don't have is None.
fn arguments(vm: &mut Vm, c: &NativeCall) -> JsResult<((Option<f64>, Option<f64>), Behavior)> {
    if c.args.len() >= 2 {
        let x = finite(vm.to_number(&c.arg(0))?);
        let y = finite(vm.to_number(&c.arg(1))?);
        return Ok(((Some(x), Some(y)), Behavior::Instant));
    }
    let options = c.arg(0);
    if !options.is_nullish() && !matches!(options, Value::Object(_)) {
        return vm.type_error("the options are not an object");
    }
    let behavior = behavior(vm, &options)?;
    let mut number = |name: &str| match member(vm, &options, name)? {
        Some(v) => vm.to_number(&v).map(|n| Some(finite(n))),
        None => Ok(None),
    };
    let (x, y) = (number("left")?, number("top")?);
    Ok(((x, y), behavior))
}

/// Which of the two methods.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Method {
    To,
    By,
}

/// `scroll()`, `scrollTo()` or `scrollBy()` of window `h`'s viewport.
fn scroll_window(vm: &mut Vm, h: &Rc<Host>, c: &NativeCall, how: Method) -> JsResult<Option<Rc<Host>>> {
    let ((x, y), behavior) = arguments(vm, c)?;
    if h.frames.borrow().destroyed {
        return Ok(None);
    }
    let now = position(h);
    let to = match how {
        Method::To => (x.unwrap_or(now.0), y.unwrap_or(now.1)),
        Method::By => (now.0 + x.unwrap_or(0.0), now.1 + y.unwrap_or(0.0)),
    };
    Ok(scroll_to(vm, h, to, behavior).then(|| h.clone()))
}

/// Whether element `n` stands for its window's viewport in the scrolling APIs: the root
/// element, or (quirks mode) the body element unless it can scroll by itself.
pub(crate) fn is_viewport(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<bool> {
    if n.doc != h.main() || h.frames.borrow().destroyed {
        return Ok(false);
    }
    let docs = match h.docs.try_borrow() {
        Ok(d) => d,
        Err(_) => return crate::exception::throw(vm, "InvalidStateError", "the document is busy"),
    };
    let d = &docs[h.main() as usize];
    Ok(if d.quirks_mode == QuirksMode::Quirks {
        body_element(d) == Some(n.id) && !potentially_scrollable(h, d, n.id)
    } else {
        d.document_element() == Some(n.id)
    })
}

/// "The body element" (HTML §3.1.3), which a frameset isn't.
fn body_element(d: &Document) -> Option<NodeId> {
    d.body().filter(|&b| d.is_html(b, "body"))
}

/// "Potentially scrollable" (CSSOM View §2) for a body element: it has a box, and neither its
/// `overflow` nor its parent's (which would be the viewport's then) is `visible` or `clip`.
fn potentially_scrollable(h: &Host, d: &Document, body: NodeId) -> bool {
    let scrolls = |n: NodeId| {
        let style = h.embedder.computed_style(d, n);
        let of = |name: &str| style.iter().find(|(k, _)| k == name).map_or("visible", |(_, v)| v.as_str());
        of("display") != "none"
            && ["overflow-x", "overflow-y"].iter().all(|p| !matches!(of(p), "visible" | "clip"))
    };
    d.parent(body).is_some_and(scrolls) && scrolls(body)
}

fn element(vm: &mut Vm, c: &NativeCall) -> JsResult<(Rc<Host>, NodeRef)> {
    this_node(vm, &c.this, C::Element)
}

fn scroll_element(vm: &mut Vm, c: &NativeCall, how: Method) -> JsResult<Option<Rc<Host>>> {
    let (h, n) = element(vm, c)?;
    if is_viewport(vm, &h, n)? {
        return scroll_window(vm, &h, c, how);
    }
    arguments(vm, c)?;
    Ok(None)
}

/// `Element.scrollIntoView()`.
fn scroll_into_view(vm: &mut Vm, c: &NativeCall) -> JsResult<Option<Rc<Host>>> {
    let (h, n) = element(vm, c)?;
    let arg = c.arg(0);
    let (mut how, mut align, mut nearest) = (Behavior::Instant, (Align::Start, Align::Nearest), false);
    if arg.is_nullish() || matches!(arg, Value::Object(_)) {
        let positions = [
            ("start", Align::Start),
            ("center", Align::Center),
            ("end", Align::End),
            ("nearest", Align::Nearest),
        ];
        how = behavior(vm, &arg)?;
        align.0 = choice(vm, &arg, "block", &positions)?.unwrap_or(align.0);
        nearest = choice(vm, &arg, "container", &[("all", false), ("nearest", true)])?.unwrap_or(nearest);
        align.1 = choice(vm, &arg, "inline", &positions)?.unwrap_or(align.1);
    } else if !vm.to_boolean(&arg) {
        align.0 = Align::End;
    }
    if n.doc != h.main() || h.frames.borrow().destroyed {
        return Ok(None);
    }
    into_view(vm, &h, n.id, how, align, nearest)?;
    Ok(has_work(&h).then_some(h))
}

/// `scrollLeft` (0) or `scrollTop` (1): the callee's slot says which.
fn axis(vm: &Vm, c: &NativeCall) -> usize {
    match crate::idl::callee_slots(vm, c.callee).first() {
        Some(Value::Number(n)) => *n as usize,
        _ => 0,
    }
}

/// Window: `scrollX`, `scrollY` and the scroll methods (CSSOM View §4).
pub fn setup_window(vm: &mut Vm, g: ObjRef) {
    for name in ["scrollX", "pageXOffset"] {
        attr(vm, g, name, |vm, _| Ok(Value::Number(position(&*host(vm)?).0)), None);
    }
    for name in ["scrollY", "pageYOffset"] {
        attr(vm, g, name, |vm, _| Ok(Value::Number(position(&*host(vm)?).1)), None);
    }
    fn run(vm: &mut Vm, c: &NativeCall, how: Method) -> R {
        let h = host(vm)?;
        let r = scroll_window(vm, &h, c, how);
        promised(vm, r)
    }
    for name in ["scroll", "scrollTo"] {
        op(vm, g, name, 0, |vm, c| run(vm, &c, Method::To));
    }
    op(vm, g, "scrollBy", 0, |vm, c| run(vm, &c, Method::By));
}

/// Element: `scrollLeft`, `scrollTop` and the scroll methods (CSSOM View §6).
pub fn setup_element(vm: &mut Vm, proto: ObjRef) {
    for (name, i) in [("scrollLeft", 0usize), ("scrollTop", 1)] {
        attr_with(
            vm,
            proto,
            name,
            |vm, c| {
                let (h, n) = element(vm, &c)?;
                if !is_viewport(vm, &h, n)? {
                    return Ok(Value::Number(0.0));
                }
                let (x, y) = position(&h);
                Ok(Value::Number(if axis(vm, &c) == 0 { x } else { y }))
            },
            Some(|vm, c| {
                let (h, n) = element(vm, &c)?;
                let to = finite(vm.to_number(&c.arg(0))?);
                if is_viewport(vm, &h, n)? {
                    let (x, y) = position(&h);
                    let to = if axis(vm, &c) == 0 { (to, y) } else { (x, to) };
                    scroll_to(vm, &h, to, Behavior::Instant);
                }
                Ok(Value::Undefined)
            }),
            vec![Value::Number(i as f64)],
        );
    }
    for name in ["scroll", "scrollTo"] {
        op(vm, proto, name, 0, |vm, c| {
            let r = scroll_element(vm, &c, Method::To);
            promised(vm, r)
        });
    }
    op(vm, proto, "scrollBy", 0, |vm, c| {
        let r = scroll_element(vm, &c, Method::By);
        promised(vm, r)
    });
    op(vm, proto, "scrollIntoView", 0, |vm, c| {
        let r = scroll_into_view(vm, &c);
        promised(vm, r)
    });
}

/// Document: `scrollingElement` (CSSOM View §5).
pub fn setup_document(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "scrollingElement",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::Document)?;
            let of = with_doc(vm, &h, n.doc, |d| {
                if d.quirks_mode == QuirksMode::Quirks {
                    body_element(d).filter(|&b| !potentially_scrollable(&h, d, b))
                } else {
                    d.document_element()
                }
            })?;
            wrap_opt(vm, &h, of.map(|e| n.with(e)))
        },
        None,
    );
}
