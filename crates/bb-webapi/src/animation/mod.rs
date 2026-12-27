//! Web Animations (Level 1, with what browsers have of Level 2): `Element.animate()`, the
//! `Animation` and `KeyframeEffect` interfaces, and document timelines.
//!
//! An animation's timing is state on its object ([`Anim`]), as is an effect's ([`Effect`]). The
//! page's [`State`] lists those that matter without a script holding them: the ones that play
//! or have an effect. What they do to elements now goes to the elements' documents
//! ([`bb_dom::Document::set_effect_stack`]), from where the cascade takes it, whenever an
//! animation changes ([`touch`]) and once a frame ([`update`], "update animations and send
//! events").
//!
//! CSS animations and transitions are animations too, which [`css`] makes from styles.
//!
//! Not done yet: scroll timelines, group effects and triggers.

mod css;
mod effect;
mod keyframes;
mod timing;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use bb_dom::{ActiveEffect, AnimationTarget};
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::realm::native_with;
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::exception::throw;
use crate::host::*;
use crate::idl::{attr, callee_slots, op, rejected_this};
use timing::{Phase, Timing};

pub use css::setup_css;
pub(crate) use css::{flush, flush_document, stale};
pub use effect::{effect_ctor, setup_effect, setup_keyframe_effect};

type R = JsResult<Value>;

/// What an Animation object keeps in its slots.
const EFFECT: usize = 0;
const TIMELINE: usize = 1;
const READY: usize = 2;
const FINISHED: usize = 3;
/// The element of a CSS animation or transition.
const OWNER: usize = 4;

/// A document that shows nothing new for so long has no frame that says what time it is, in
/// milliseconds.
const NO_FRAMES_MS: f64 = 50.0;

/// The animations of a page's windows.
#[derive(Default)]
pub struct State {
    /// Those that play, are about to, or are "relevant" (§5.4.1), in composite order.
    entries: Vec<Entry>,
    /// The windows' "pending animation event queues".
    events: Vec<Queued>,
    /// The documents' default timelines.
    timelines: HashMap<u32, ObjRef>,
    clocks: HashMap<u32, Clock>,
    /// What the windows' styles have made.
    styled: HashMap<u32, css::Styled>,
    /// CSS animations that changed since the last frame, which can have events.
    unsampled: Vec<(ObjRef, u32)>,
    /// So many style changes are under way, after which all effects are applied.
    batch: u32,
}

struct Entry {
    animation: ObjRef,
    realm: u32,
    seq: u64,
    /// It needs frames to go on.
    runs: bool,
    /// It has changed since "remove replaced animations" looked at it.
    changed: bool,
}

/// A pending animation event.
struct Queued {
    animation: ObjRef,
    /// The animation, or the element of a CSS animation.
    target: Value,
    event: ObjRef,
    /// The scheduled event time.
    time: Option<f64>,
    realm: u32,
}

/// What time a window's timelines go by: that of its last frame.
#[derive(Clone, Copy)]
struct Clock {
    now: f64,
    /// The time was looked at in the current task: it stays.
    seen: bool,
}

impl State {
    pub fn trace(&self, live: &Live, out: &mut Vec<ObjRef>) {
        out.extend(self.entries.iter().filter(|e| live.realm(e.realm)).map(|e| e.animation));
        for q in self.events.iter().filter(|q| live.realm(q.realm)) {
            out.extend([q.animation, q.event]);
            out.extend(q.target.as_object());
        }
        out.extend(self.unsampled.iter().filter(|(_, r)| live.realm(*r)).map(|(o, _)| *o));
        for s in self.styled.iter().filter(|(r, _)| live.realm(**r)).map(|(_, s)| s) {
            s.trace(out);
        }
        out.extend(self.timelines.iter().filter(|(d, _)| live.doc(**d)).map(|(_, o)| *o));
    }

    /// Realm `realm` was freed, and `docs` with it.
    pub fn release(&mut self, realm: u32, docs: &HashSet<u32>) {
        self.entries.retain(|e| e.realm != realm);
        self.events.retain(|e| e.realm != realm);
        self.timelines.retain(|d, _| !docs.contains(d));
        self.clocks.remove(&realm);
        self.styled.remove(&realm);
        self.unsampled.retain(|(_, r)| *r != realm);
    }
}

fn realm_of(h: &Host) -> u32 {
    h.frames.borrow().realm
}

/// Whether window `h` has animations to update or events to send in frames.
pub fn has_work(h: &Host) -> bool {
    let (state, realm) = (h.animations.borrow(), realm_of(h));
    state.entries.iter().any(|e| (e.runs || e.changed) && e.realm == realm)
        || state.events.iter().any(|q| q.realm == realm)
        || state.unsampled.iter().any(|(_, r)| *r == realm)
}

// ---- timelines ----

/// A DocumentTimeline.
struct Timeline {
    doc: u32,
    origin: f64,
}

fn new_timeline(vm: &mut Vm, h: &Host, doc: u32, origin: f64, proto: Option<ObjRef>) -> ObjRef {
    let proto = proto.unwrap_or_else(|| h.proto(C::DocumentTimeline));
    let o = vm.new_host_object(Some(proto), C::DocumentTimeline as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.native = Some(Box::new(Timeline { doc, origin }));
    }
    o
}

/// The default document timeline of document `doc` (`document.timeline`).
fn default_timeline(vm: &mut Vm, h: &Host, doc: u32) -> ObjRef {
    let known = h.animations.borrow().timelines.get(&doc).copied();
    known.unwrap_or_else(|| {
        let o = new_timeline(vm, h, doc, 0.0, None);
        h.animations.borrow_mut().timelines.insert(doc, o);
        o
    })
}

/// A task begins in window `h`: the time can have gone on.
pub(crate) fn new_task(h: &Host) {
    if let Ok(mut s) = h.animations.try_borrow_mut() {
        if let Some(c) = s.clocks.get_mut(&realm_of(h)) {
            c.seen = false;
        }
    }
}

/// The current time of window `h`'s timelines with no origin time of their own.
fn now(h: &Host) -> f64 {
    let idle = !has_work(h) && h.frame_callbacks.borrow().is_empty();
    let real = h.now();
    let mut s = h.animations.borrow_mut();
    let c = s.clocks.entry(realm_of(h)).or_insert(Clock { now: real, seen: true });
    if !c.seen && idle && real - c.now > NO_FRAMES_MS {
        c.now = real;
    }
    c.seen = true;
    c.now
}

/// The window of timeline `o` and its origin time, if it is active: its document is the one its
/// window shows (§4.3.1).
fn window_of(vm: &Vm, o: ObjRef) -> Option<(Rc<Host>, f64)> {
    let ho = vm.host_obj(o)?;
    let t = ho.native.as_ref()?.downcast_ref::<Timeline>()?;
    let h = vm.realm_host::<Host>(ho.realm)?;
    let active = h.main() == t.doc && !h.frames.borrow().destroyed;
    active.then_some((h, t.origin))
}

fn timeline_time(vm: &Vm, o: ObjRef) -> Option<f64> {
    window_of(vm, o).map(|(h, origin)| now(&h) - origin)
}

pub fn timeline_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("Failed to construct: use 'new'") };
    let v = dict_get(vm, &c.arg(0), "originTime")?;
    let origin = if v.is_undefined() { 0.0 } else { double(vm, &v)? };
    let h = host(vm)?;
    let proto = proto_of(vm, &h, nt, C::DocumentTimeline)?;
    Ok(Value::Object(new_timeline(vm, &h, h.main(), origin, Some(proto))))
}

pub fn setup_timeline(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "currentTime",
        |vm, c| {
            this_of(vm, &c.this, C::AnimationTimeline)?;
            let time = c.this.as_object().and_then(|o| timeline_time(vm, o));
            Ok(number_or_null(time))
        },
        None,
    );
    // (Only timelines that depend on progress have one.)
    attr(
        vm,
        proto,
        "duration",
        |vm, c| this_of(vm, &c.this, C::AnimationTimeline).map(|_| Value::Null),
        None,
    );
}

/// `document.timeline`.
pub fn setup_document(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "timeline",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::Document)?;
            Ok(Value::Object(default_timeline(vm, &h, n.doc)))
        },
        None,
    );
}

// ---- values ----

/// The prototype for `new`'s target `nt`, a constructor of interface `c`.
fn proto_of(vm: &mut Vm, h: &Host, nt: ObjRef, c: C) -> JsResult<ObjRef> {
    Ok(match vm.get(nt, &bb_js::vm::PropKey::lit("prototype"))? {
        Value::Object(p) => p,
        _ => h.proto(c),
    })
}

fn number_or_null(v: Option<f64>) -> Value {
    v.map_or(Value::Null, Value::Number)
}

/// A WebIDL `double`.
fn double(vm: &mut Vm, v: &Value) -> JsResult<f64> {
    let n = vm.to_number(v)?;
    if !n.is_finite() {
        return vm.type_error("the value must be a finite number");
    }
    Ok(n)
}

fn double_or_null(vm: &mut Vm, v: &Value) -> JsResult<Option<f64>> {
    if v.is_nullish() {
        return Ok(None);
    }
    double(vm, v).map(Some)
}

fn slot(vm: &Vm, o: ObjRef, i: usize) -> Value {
    vm.host_obj(o).and_then(|h| h.slots.get(i).cloned()).unwrap_or(Value::Undefined)
}

fn set_slot(vm: &mut Vm, o: ObjRef, i: usize, v: Value) {
    if let Some(s) = vm.host_obj_mut(o).and_then(|h| h.slots.get_mut(i)) {
        *s = v;
    }
}

/// An argument that is an object of interface `c`, or null.
fn interface_or_null(vm: &mut Vm, v: &Value, c: C) -> JsResult<Option<ObjRef>> {
    if v.is_nullish() {
        return Ok(None);
    }
    this_of(vm, v, c)?;
    Ok(v.as_object())
}

fn object_or_null(o: Option<ObjRef>) -> Value {
    o.map_or(Value::Null, Value::Object)
}

// ---- animations ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pending {
    Play,
    Pause,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Replace {
    Active,
    Removed,
    Persisted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Play {
    Idle,
    Running,
    Paused,
    Finished,
}

/// The state of an Animation (§4.4).
struct Anim {
    /// Its place in the "global animation list", which is the composite order.
    seq: u64,
    id: String,
    start: Option<f64>,
    hold: Option<f64>,
    previous: Option<f64>,
    rate: f64,
    pending_rate: Option<f64>,
    pending: Option<Pending>,
    replace: Replace,
    /// When it became ready for its pending task, which runs in the next frame.
    ready_at: Option<f64>,
    /// The current finished promise is resolved.
    finished: bool,
    /// The number of the microtask for the finish notification steps, while it is queued.
    notice: Option<u64>,
    notices: u64,
    /// What its effect was last applied to.
    applied: Option<(u32, AnimationTarget)>,
    /// For CSS animations and transitions.
    css: Option<Box<css::Css>>,
}

impl Default for Anim {
    fn default() -> Self {
        Anim {
            seq: 0,
            id: String::new(),
            start: None,
            hold: None,
            previous: None,
            rate: 1.0,
            pending_rate: None,
            pending: None,
            replace: Replace::Active,
            ready_at: None,
            finished: false,
            notice: None,
            notices: 0,
            applied: None,
            css: None,
        }
    }
}

impl Anim {
    /// §4.4.16 the "effective playback rate".
    fn effective_rate(&self) -> f64 {
        self.pending_rate.unwrap_or(self.rate)
    }

    /// "Apply any pending playback rate".
    fn apply_rate(&mut self) {
        if let Some(r) = self.pending_rate.take() {
            self.rate = r;
        }
    }

    /// §4.4.4 the current time, at timeline time `now`.
    fn current(&self, now: Option<f64>) -> Option<f64> {
        self.hold.or_else(|| self.unconstrained(now))
    }

    /// The current time as if there were no hold time.
    fn unconstrained(&self, now: Option<f64>) -> Option<f64> {
        // (No negative zero.)
        Some((now? - self.start?) * self.rate + 0.0)
    }

    /// §4.4.17 the play state, for an effect that ends at `end`.
    fn state(&self, now: Option<f64>, end: f64) -> Play {
        let current = self.current(now);
        if current.is_none() && self.start.is_none() && self.pending.is_none() {
            return Play::Idle;
        }
        if self.pending == Some(Pending::Pause)
            || (self.start.is_none() && self.pending != Some(Pending::Play))
        {
            return Play::Paused;
        }
        let rate = self.effective_rate();
        match current {
            Some(t) if (rate > 0.0 && t >= end) || (rate < 0.0 && t <= 0.0) => Play::Finished,
            _ => Play::Running,
        }
    }
}

fn with<T>(vm: &mut Vm, o: ObjRef, f: impl FnOnce(&mut Anim) -> T) -> T {
    match vm.host_obj_mut(o).and_then(|h| h.native.as_mut()).and_then(|n| n.downcast_mut::<Anim>()) {
        Some(a) => f(a),
        // (Every Animation object has one.)
        None => f(&mut Anim::default()),
    }
}

/// The time of the animation's timeline, if it has an active one.
fn timeline_now(vm: &Vm, o: ObjRef) -> Option<f64> {
    slot(vm, o, TIMELINE).as_object().and_then(|t| timeline_time(vm, t))
}

fn effect_of(vm: &Vm, o: ObjRef) -> Option<ObjRef> {
    slot(vm, o, EFFECT).as_object()
}

fn timing_of(vm: &Vm, o: ObjRef) -> Timing {
    effect_of(vm, o).map(|e| effect::timing(vm, e)).unwrap_or_default()
}

/// The "associated effect end".
fn end_of(vm: &Vm, o: ObjRef) -> f64 {
    timing_of(vm, o).end()
}

fn current_time(vm: &mut Vm, o: ObjRef) -> Option<f64> {
    let now = timeline_now(vm, o);
    with(vm, o, |a| a.current(now))
}

fn play_state(vm: &mut Vm, o: ObjRef) -> Play {
    let (now, end) = (timeline_now(vm, o), end_of(vm, o));
    with(vm, o, |a| a.state(now, end))
}

/// The seq of animation `o`.
fn seq(vm: &mut Vm, o: ObjRef) -> u64 {
    with(vm, o, |a| a.seq)
}

fn next_seq() -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    SEQ.fetch_add(1, Ordering::Relaxed)
}

fn new_animation(
    vm: &mut Vm,
    h: &Host,
    effect: Option<ObjRef>,
    timeline: Option<ObjRef>,
    class: C,
    proto: Option<ObjRef>,
) -> JsResult<ObjRef> {
    let proto = proto.unwrap_or_else(|| h.proto(class));
    let o = vm.new_host_object(Some(proto), class as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![Value::Null; 5];
        ho.native = Some(Box::new(Anim { seq: next_seq(), ..Anim::default() }));
    }
    vm.with_roots([Value::Object(o)], |vm| {
        let ready = vm.new_promise(None);
        set_slot(vm, o, READY, Value::Object(ready));
        vm.fulfill_promise(ready, Value::Object(o));
        let finished = vm.new_promise(None);
        set_slot(vm, o, FINISHED, Value::Object(finished));
        set_timeline(vm, h, o, timeline)?;
        set_effect(vm, h, o, effect)
    })?;
    Ok(o)
}

/// §4.4.1 "set the timeline of an animation".
fn set_timeline(vm: &mut Vm, h: &Host, o: ObjRef, timeline: Option<ObjRef>) -> JsResult<()> {
    if slot(vm, o, TIMELINE).as_object() == timeline {
        return Ok(());
    }
    set_slot(vm, o, TIMELINE, object_or_null(timeline));
    with(vm, o, |a| {
        a.ready_at = None;
        if a.start.is_some() {
            a.hold = None;
        }
    });
    update_finished(vm, h, o, false, false)
}

/// §4.4.2 "set the associated effect of an animation".
fn set_effect(vm: &mut Vm, h: &Host, o: ObjRef, new: Option<ObjRef>) -> JsResult<()> {
    let old = effect_of(vm, o);
    if old == new {
        return Ok(());
    }
    if let Some(old) = old {
        effect::set_animation(vm, old, None);
    }
    if let Some(new) = new {
        if let Some(other) = effect::animation_of(vm, new) {
            set_effect(vm, h, other, None)?;
        }
        effect::set_animation(vm, new, Some(o));
    }
    set_slot(vm, o, EFFECT, object_or_null(new));
    update_finished(vm, h, o, false, false)
}

/// "Silently set the current time" (§4.4.5).
fn seek(vm: &mut Vm, o: ObjRef, to: Option<f64>) -> JsResult<bool> {
    let now = timeline_now(vm, o);
    let Some(to) = to else {
        if with(vm, o, |a| a.current(now)).is_some() {
            return vm.type_error("the current time can't become null");
        }
        return Ok(false);
    };
    with(vm, o, |a| {
        match (now, a.start) {
            (Some(now), Some(_)) if a.hold.is_none() && a.rate != 0.0 => a.start = Some(now - to / a.rate),
            _ => a.hold = Some(to),
        }
        if now.is_none() {
            a.start = None;
        }
        a.previous = None;
    });
    Ok(true)
}

/// Resolve promise `slot` of animation `o` with it.
fn resolve(vm: &mut Vm, o: ObjRef, which: usize) {
    if let Some(p) = slot(vm, o, which).as_object() {
        let (resolve, _) = vm.create_resolving_functions(p);
        // (Which never throws.)
        let _ = vm.call(&resolve, Value::Undefined, vec![Value::Object(o)]);
    }
}

fn resolve_ready(vm: &mut Vm, o: ObjRef) {
    resolve(vm, o, READY);
}

/// §4.4.5 "set the current time".
fn set_current_time(vm: &mut Vm, h: &Host, o: ObjRef, to: Option<f64>) -> JsResult<()> {
    if !seek(vm, o, to)? {
        return Ok(());
    }
    let paused = with(vm, o, |a| {
        let paused = a.pending == Some(Pending::Pause);
        if paused {
            a.hold = to;
            a.apply_rate();
            a.start = None;
            a.pending = None;
        }
        paused
    });
    if paused {
        resolve_ready(vm, o);
    }
    update_finished(vm, h, o, true, false)
}

/// §4.4.6 "set the start time".
fn set_start_time(vm: &mut Vm, h: &Host, o: ObjRef, to: Option<f64>) -> JsResult<()> {
    let now = timeline_now(vm, o);
    let pending = with(vm, o, |a| {
        if now.is_none() && to.is_some() {
            a.hold = None;
        }
        let previous = a.current(now);
        a.apply_rate();
        a.start = to;
        if to.is_none() {
            a.hold = previous;
        } else if a.rate != 0.0 {
            a.hold = None;
        }
        a.pending.take().is_some()
    });
    if pending {
        resolve_ready(vm, o);
    }
    update_finished(vm, h, o, true, false)
}

/// "Has a pending ready promise": a pending task that `o` had is dropped, and otherwise it gets
/// a new ready promise.
fn reschedule(vm: &mut Vm, o: ObjRef, to: Pending) {
    let had = with(vm, o, |a| {
        a.ready_at = None;
        a.pending.replace(to)
    })
    .is_some();
    if !had {
        let p = vm.new_promise(None);
        set_slot(vm, o, READY, Value::Object(p));
    }
}

/// A script plays animation `o`, which may be a canceled one that no element has any more: it is a
/// script's now, the last of them (CSS Animations 2 §3.1).
fn again(vm: &mut Vm, o: ObjRef) {
    if play_state(vm, o) == Play::Idle {
        with(vm, o, |a| {
            if let Some(c) = a.css.as_mut().filter(|c| !c.owned && !c.listed) {
                c.listed = true;
                a.seq = next_seq();
            }
        });
    }
}

/// §4.4.8 "play an animation".
fn play(vm: &mut Vm, h: &Host, o: ObjRef, rewind: bool) -> JsResult<()> {
    let (now, end) = (timeline_now(vm, o), end_of(vm, o));
    let (rate, current) = with(vm, o, |a| (a.effective_rate(), a.current(now)));
    let to = if rate > 0.0 && (current.is_none() || (rewind && current.is_some_and(|t| t < 0.0 || t >= end)))
    {
        Some(0.0)
    } else if rate < 0.0 && (current.is_none() || (rewind && current.is_some_and(|t| t <= 0.0 || t > end))) {
        if end.is_infinite() {
            return throw(vm, "InvalidStateError", "an endless animation can't play from its end");
        }
        Some(end)
    } else if rate == 0.0 && current.is_none() {
        Some(0.0)
    } else {
        None
    };
    let goes = with(vm, o, |a| {
        if to.is_some() {
            a.hold = to;
        }
        if a.hold.is_some() {
            a.start = None;
        }
        a.hold.is_some() || a.pending == Some(Pending::Pause) || a.pending_rate.is_some()
    });
    if !goes {
        return Ok(());
    }
    reschedule(vm, o, Pending::Play);
    update_finished(vm, h, o, false, false)
}

/// §4.4.9 "pause an animation".
fn pause(vm: &mut Vm, h: &Host, o: ObjRef) -> JsResult<()> {
    let pending = with(vm, o, |a| a.pending);
    if pending == Some(Pending::Pause) || play_state(vm, o) == Play::Paused {
        return Ok(());
    }
    if current_time(vm, o).is_none() {
        let end = end_of(vm, o);
        let backwards = with(vm, o, |a| a.rate < 0.0);
        if backwards && end.is_infinite() {
            return throw(vm, "InvalidStateError", "an endless animation has no end to pause at");
        }
        with(vm, o, |a| a.hold = Some(if backwards { end } else { 0.0 }));
    }
    reschedule(vm, o, Pending::Pause);
    update_finished(vm, h, o, false, false)
}

/// The pending play or pause task, at timeline time `ready`.
fn run_pending(vm: &mut Vm, h: &Host, o: ObjRef, ready: f64) -> JsResult<()> {
    with(vm, o, |a| match a.pending.take() {
        Some(Pending::Play) => {
            if let Some(hold) = a.hold {
                a.apply_rate();
                if a.rate == 0.0 {
                    a.start = Some(ready);
                } else {
                    a.start = Some(ready - hold / a.rate);
                    a.hold = None;
                }
            } else if let (Some(start), true) = (a.start, a.pending_rate.is_some()) {
                let current = (ready - start) * a.rate;
                a.apply_rate();
                if a.rate == 0.0 {
                    a.hold = Some(current);
                    a.start = Some(ready);
                } else {
                    a.start = Some(ready - current / a.rate);
                }
            }
        }
        Some(Pending::Pause) => {
            if let (Some(start), None) = (a.start, a.hold) {
                a.hold = Some((ready - start) * a.rate);
            }
            a.apply_rate();
            a.start = None;
        }
        None => {}
    });
    resolve_ready(vm, o);
    update_finished(vm, h, o, false, false)
}

/// §4.4.13 "finish an animation".
fn finish(vm: &mut Vm, h: &Host, o: ObjRef) -> JsResult<()> {
    let end = end_of(vm, o);
    let rate = with(vm, o, |a| a.effective_rate());
    if rate == 0.0 || (rate > 0.0 && end.is_infinite()) {
        return throw(vm, "InvalidStateError", "the animation has no end to go to");
    }
    let limit = if rate > 0.0 { end } else { 0.0 };
    with(vm, o, Anim::apply_rate);
    seek(vm, o, Some(limit))?;
    let now = timeline_now(vm, o);
    let ready = with(vm, o, |a| {
        if let (None, Some(now)) = (a.start, now) {
            a.start = Some(now - limit / a.rate);
        }
        if a.start.is_none() {
            return false;
        }
        if a.pending == Some(Pending::Pause) {
            a.hold = None;
        }
        a.pending.take().is_some()
    });
    if ready {
        resolve_ready(vm, o);
    }
    update_finished(vm, h, o, true, true)
}

/// A promise rejected with an AbortError, which nobody has to handle.
fn abort(vm: &mut Vm, p: Value) {
    if let Some(p) = p.as_object() {
        let e = crate::exception::make(vm, "AbortError", "The animation was canceled");
        vm.mark_promise_handled(p);
        vm.reject_promise(p, e);
    }
}

/// §4.4.14 "cancel an animation".
fn cancel(vm: &mut Vm, h: &Host, o: ObjRef) -> JsResult<()> {
    if play_state(vm, o) != Play::Idle {
        css::canceled(vm, h, o)?;
        // "Reset an animation's pending tasks".
        let pending = with(vm, o, |a| {
            let pending = a.pending.take().is_some();
            if pending {
                a.apply_rate();
            }
            pending
        });
        if pending {
            let ready = slot(vm, o, READY);
            abort(vm, ready);
            let p = vm.new_promise(None);
            set_slot(vm, o, READY, Value::Object(p));
            vm.fulfill_promise(p, Value::Object(o));
        }
        if !with(vm, o, |a| std::mem::take(&mut a.finished)) {
            let finished = slot(vm, o, FINISHED);
            abort(vm, finished);
        }
        let p = vm.new_promise(None);
        set_slot(vm, o, FINISHED, Value::Object(p));
        let time = timeline_now(vm, o);
        queue_event(vm, h, o, "cancel", None, time, time);
    }
    with(vm, o, |a| (a.hold, a.start) = (None, None));
    touch(vm, h, o);
    Ok(())
}

/// §4.4.16 "seamlessly update the playback rate".
fn update_rate(vm: &mut Vm, h: &Host, o: ObjRef, rate: f64) -> JsResult<()> {
    let state = play_state(vm, o);
    let now = timeline_now(vm, o);
    let unresolved = current_time(vm, o).is_none();
    let pending = with(vm, o, |a| {
        a.pending_rate = Some(rate);
        a.pending.is_some()
    });
    if pending {
        return Ok(());
    }
    match state {
        // (Playing one without a current time would rewind it.)
        _ if unresolved => with(vm, o, Anim::apply_rate),
        Play::Idle | Play::Paused => with(vm, o, Anim::apply_rate),
        Play::Finished => {
            with(vm, o, |a| {
                if let (Some(now), Some(t)) = (now, a.unconstrained(now)) {
                    a.start = Some(if rate == 0.0 { now } else { now - t / rate });
                }
                a.apply_rate();
            });
            return update_finished(vm, h, o, false, false);
        }
        Play::Running => return play(vm, h, o, false),
    }
    touch(vm, h, o);
    Ok(())
}

/// §4.4.12 "update an animation's finished state".
fn update_finished(vm: &mut Vm, h: &Host, o: ObjRef, sought: bool, sync: bool) -> JsResult<()> {
    let (now, end) = (timeline_now(vm, o), end_of(vm, o));
    let state = with(vm, o, |a| {
        let unconstrained = if sought { a.current(now) } else { a.unconstrained(now) };
        if let (Some(t), Some(_), None) = (unconstrained, a.start, a.pending) {
            if a.rate > 0.0 && t >= end {
                a.hold = if sought { Some(t) } else { Some(a.previous.map_or(end, |p| p.max(end))) };
            } else if a.rate < 0.0 && t <= 0.0 {
                a.hold = if sought { Some(t) } else { Some(a.previous.map_or(0.0, |p| p.min(0.0))) };
            } else if let (true, Some(now)) = (a.rate != 0.0, now) {
                if let (true, Some(hold)) = (sought, a.hold) {
                    a.start = Some(now - hold / a.rate);
                }
                a.hold = None;
            }
        }
        a.previous = a.current(now);
        a.state(now, end)
    });
    let finished = with(vm, o, |a| a.finished);
    if state == Play::Finished && !finished {
        if sync {
            with(vm, o, |a| a.notice = None);
            notify_finished(vm, h, o)?;
        } else if with(vm, o, |a| a.notice.is_none()) {
            let n = with(vm, o, |a| {
                a.notices += 1;
                a.notice = Some(a.notices);
                a.notices
            });
            let slots = vec![Value::Object(o), Value::Number(n as f64)];
            let f = native_with(vm, "", 0, finish_notice, false, slots);
            vm.enqueue_microtask(Value::Object(f));
        }
    } else if state != Play::Finished && finished {
        with(vm, o, |a| a.finished = false);
        let p = vm.new_promise(None);
        set_slot(vm, o, FINISHED, Value::Object(p));
    }
    touch(vm, h, o);
    Ok(())
}

/// The microtask for the finish notification steps.
fn finish_notice(vm: &mut Vm, c: NativeCall) -> R {
    if let [Value::Object(o), Value::Number(n)] = callee_slots(vm, c.callee).as_slice() {
        let current = with(vm, *o, |a| {
            let current = a.notice == Some(*n as u64);
            if current {
                a.notice = None;
            }
            current
        });
        if current {
            let h = host(vm)?;
            notify_finished(vm, &h, *o)?;
        }
    }
    Ok(Value::Undefined)
}

/// The "finish notification steps".
fn notify_finished(vm: &mut Vm, h: &Host, o: ObjRef) -> JsResult<()> {
    if play_state(vm, o) != Play::Finished {
        return Ok(());
    }
    with(vm, o, |a| a.finished = true);
    resolve(vm, o, FINISHED);
    let (current, now, end) = (current_time(vm, o), timeline_now(vm, o), end_of(vm, o));
    // When the timeline got to its end.
    let at = with(vm, o, |a| {
        let end = if a.rate < 0.0 { 0.0 } else { end };
        a.start.filter(|_| a.rate != 0.0).map(|s| s + end / a.rate)
    });
    queue_event(vm, h, o, "finish", current, now, at);
    Ok(())
}

/// An AnimationPlaybackEvent, for the next "update animations and send events"; `at` is its
/// scheduled event time on the animation's timeline.
fn queue_event(
    vm: &mut Vm,
    h: &Host,
    o: ObjRef,
    ty: &str,
    current: Option<f64>,
    now: Option<f64>,
    at: Option<f64>,
) {
    // (Of the animation's own window.)
    let realm = vm.host_realm(o).unwrap_or_else(|| realm_of(h));
    let own = vm.realm_host::<Host>(realm);
    let h = own.as_deref().unwrap_or(h);
    let e = crate::events::trusted_event(vm, h, C::AnimationPlaybackEvent, ty, false, false);
    crate::events::uncomposed(vm, e);
    crate::events::set_field(vm, e, "currentTime", number_or_null(current));
    crate::events::set_field(vm, e, "timelineTime", number_or_null(now));
    let window = slot(vm, o, TIMELINE).as_object().and_then(|t| window_of(vm, t));
    match window {
        Some((w, origin)) => {
            // (Without the rounding errors of `at`.)
            let at = at.map(|t| now.filter(|n| (n - t).abs() < 1e-6).unwrap_or(t));
            let time = at.map(|t| t + origin + w.time_offset.get());
            let queued = Queued { animation: o, target: Value::Object(o), event: e, time, realm };
            h.animations.borrow_mut().events.push(queued);
        }
        // Without a document for its timing the event is an ordinary task's.
        None => {
            let f = native_with(
                vm,
                "",
                0,
                |vm, c| {
                    if let [Value::Object(e), target] = callee_slots(vm, c.callee).as_slice() {
                        let h = host(vm)?;
                        crate::events::dispatch(vm, &h, *e, target.clone())?;
                    }
                    Ok(Value::Undefined)
                },
                false,
                vec![Value::Object(e), Value::Object(o)],
            );
            h.tasks.borrow_mut().push_back(Task::Call(Value::Object(f), Value::Undefined, Vec::new()));
        }
    }
}

// ---- the effects of animations ----

/// Where an animation's effect is now.
fn moment(vm: &mut Vm, o: ObjRef) -> timing::Moment {
    let current = current_time(vm, o);
    let backwards = with(vm, o, |a| a.rate < 0.0);
    timing_of(vm, o).at(current, backwards)
}

/// Something about animation `o` has changed: list it if it matters, and bring what it does to
/// its target up to date.
fn touch(vm: &mut Vm, h: &Host, o: ObjRef) {
    let state = play_state(vm, o);
    let active = timeline_now(vm, o).is_some();
    let (seq, pending, rate, removed) =
        with(vm, o, |a| (a.seq, a.pending.is_some(), a.rate, a.replace == Replace::Removed));
    let runs = active && rendered(vm, h, o) && (pending || (state == Play::Running && rate != 0.0));
    let keep = !removed && (runs || pending || state == Play::Running || relevant(vm, o));
    let realm = vm.host_realm(o).unwrap_or_else(|| realm_of(h));
    let styled = with(vm, o, |a| a.css.is_some());
    {
        let mut s = h.animations.borrow_mut();
        if styled && !s.unsampled.iter().any(|(x, _)| *x == o) {
            s.unsampled.push((o, realm));
        }
        let at = s.entries.binary_search_by_key(&seq, |e| e.seq);
        match (at, keep) {
            (Ok(i), true) => {
                s.entries[i].runs = runs;
                s.entries[i].changed = true;
            }
            (Ok(i), false) => {
                s.entries.remove(i);
            }
            (Err(i), true) => s.entries.insert(i, Entry { animation: o, realm, seq, runs, changed: true }),
            (Err(_), false) => {}
        }
    }
    let target = effect_of(vm, o).and_then(|e| effect::target(vm, e)).map(|(n, p)| (n.doc, (n.id, p)));
    let before = with(vm, o, |a| std::mem::replace(&mut a.applied, target.clone()));
    if let Some((doc, t)) = before.filter(|b| Some(b) != target.as_ref()) {
        apply(vm, h, doc, &t);
    }
    if let Some((doc, t)) = target {
        apply(vm, h, doc, &t);
    }
}

/// Whether the target of `o` is in a document that a window shows, if it has one. The others are
/// never ready to play.
fn rendered(vm: &Vm, h: &Host, o: ObjRef) -> bool {
    match effect_of(vm, o).and_then(|e| effect::target(vm, e)) {
        Some((n, _)) => n.doc == h.main() || crate::frames::doc_window(h, n.doc).is_some(),
        None => true,
    }
}

/// Whether an animation is "relevant" (§5.4.1): its effect is current or in effect.
fn relevant(vm: &mut Vm, o: ObjRef) -> bool {
    if effect_of(vm, o).is_none() || with(vm, o, |a| a.replace == Replace::Removed) {
        return false;
    }
    let m = moment(vm, o);
    if m.progress.is_some() {
        return true;
    }
    // §4.5.6 "current": in play or before its play.
    let state = play_state(vm, o);
    let rate = with(vm, o, |a| a.rate);
    match m.phase {
        Phase::Active => state != Play::Finished,
        Phase::Before => rate > 0.0 && state != Play::Finished,
        Phase::After => rate < 0.0 && state != Play::Finished,
        Phase::Idle => false,
    }
}

/// The listed animations.
fn listed(h: &Host) -> Vec<ObjRef> {
    h.animations.borrow().entries.iter().map(|e| e.animation).collect()
}

/// What animation `o` does to its target now.
fn active_effect(vm: &mut Vm, o: ObjRef) -> Option<ActiveEffect> {
    let e = effect_of(vm, o)?;
    let m = moment(vm, o);
    let transition = is_transition(vm, o);
    effect::active(vm, e, m, transition)
}

fn is_transition(vm: &mut Vm, o: ObjRef) -> bool {
    with(vm, o, |a| a.css.as_ref().is_some_and(|c| matches!(c.kind, css::Kind::Transition(_))))
}

/// Bring the effect stack of `t` in document `doc` up to date.
fn apply(vm: &mut Vm, h: &Host, doc: u32, t: &AnimationTarget) {
    if h.animations.borrow().batch > 0 {
        return;
    }
    let mut own = listed(h);
    own.retain(|o| {
        let target = effect_of(vm, *o).and_then(|e| effect::target(vm, e));
        target.is_some_and(|(n, p)| n.doc == doc && n.id == t.0 && p == t.1)
    });
    css::in_order(vm, h, &mut own);
    let stack = own.into_iter().filter_map(|o| active_effect(vm, o)).collect();
    set_stack(h, doc, t, stack);
}

/// Returns whether it changes.
fn set_stack(h: &Host, doc: u32, t: &AnimationTarget, stack: Vec<ActiveEffect>) -> bool {
    let changed = match h.docs.try_borrow_mut() {
        Ok(mut docs) => docs.get_mut(doc as usize).is_some_and(|d| d.set_effect_stack(t, stack)),
        Err(_) => false,
    };
    if changed {
        h.mark_doc_dirty(doc);
    }
    changed
}

/// Bring all effect stacks up to date.
pub(crate) fn apply_all(vm: &mut Vm, h: &Host) {
    let mut stacks: HashMap<(u32, AnimationTarget), Vec<ActiveEffect>> = HashMap::new();
    if let Ok(docs) = h.docs.try_borrow() {
        for (i, d) in docs.iter().enumerate() {
            stacks.extend(d.animated().into_iter().map(|t| ((i as u32, t), Vec::new())));
        }
    }
    let mut all = listed(h);
    css::in_order(vm, h, &mut all);
    for o in all {
        let Some((n, p)) = effect_of(vm, o).and_then(|e| effect::target(vm, e)) else { continue };
        let target = (n.doc, (n.id, p));
        if let Some(e) = active_effect(vm, o) {
            stacks.entry(target.clone()).or_default().push(e);
        }
        with(vm, o, |a| a.applied = Some(target));
    }
    for ((doc, t), stack) in stacks {
        set_stack(h, doc, &t, stack);
    }
}

/// Elements were adopted by another document, and are other nodes there.
pub(crate) fn adopted(vm: &mut Vm, h: &Host) {
    for o in listed(h) {
        touch(vm, h, o);
    }
}

/// §5.5 "remove replaced animations" of window `h`.
fn remove_replaced(vm: &mut Vm, h: &Host) {
    let realm = realm_of(h);
    let mut all: Vec<ObjRef> = {
        let s = h.animations.borrow();
        s.entries.iter().filter(|e| e.realm == realm).map(|e| e.animation).collect()
    };
    css::in_order(vm, h, &mut all);
    for e in h.animations.borrow_mut().entries.iter_mut().filter(|e| e.realm == realm) {
        e.changed = false;
    }
    // What the finished animations later in composite order set.
    let mut covered: HashMap<(u32, AnimationTarget), HashSet<String>> = HashMap::new();
    let mut gone = Vec::new();
    for &o in all.iter().rev() {
        // "Replaceable".
        let replaceable = with(vm, o, |a| a.css.as_ref().is_none_or(|c| !c.owned))
            && timeline_now(vm, o).is_some()
            && play_state(vm, o) == Play::Finished
            && moment(vm, o).progress.is_some();
        let Some(e) = effect_of(vm, o).filter(|_| replaceable) else { continue };
        let Some((n, p)) = effect::target(vm, e) else { continue };
        let own = effect::properties(vm, e);
        let covers = covered.entry((n.doc, (n.id, p))).or_default();
        if !own.is_empty()
            && own.iter().all(|p| covers.contains(p))
            && with(vm, o, |a| a.replace) == Replace::Active
        {
            gone.push(o);
        } else {
            covers.extend(own);
        }
    }
    for o in gone.into_iter().rev() {
        with(vm, o, |a| a.replace = Replace::Removed);
        let (current, now) = (current_time(vm, o), timeline_now(vm, o));
        queue_event(vm, h, o, "remove", current, now, now);
        touch(vm, h, o);
    }
}

/// The animations of window `h` that are waiting to play or pause are ready at the time of its
/// frame; the rest of their pending tasks is the next frame's.
pub(crate) fn ready(vm: &mut Vm, h: &Host) {
    let realm = realm_of(h);
    let waiting: Vec<ObjRef> = {
        let s = h.animations.borrow();
        s.entries.iter().filter(|e| e.realm == realm && e.runs).map(|e| e.animation).collect()
    };
    for o in waiting {
        let now = timeline_now(vm, o);
        with(vm, o, |a| {
            if a.pending.is_some() && a.ready_at.is_none() {
                a.ready_at = now;
            }
        });
    }
}

/// Window `h` has a frame, at `time` on its clock.
pub(crate) fn set_time(h: &Host, time: f64) {
    h.animations.borrow_mut().clocks.insert(realm_of(h), Clock { now: time, seen: true });
}

/// §4.13 "update animations and send events" for window `h`.
pub(crate) fn update(vm: &mut Vm, h: &Rc<Host>) -> bool {
    let realm = realm_of(h);
    if !has_work(h) {
        return false;
    }
    crate::begin_task(vm);
    let r = vm.with_script_running(|vm| {
        let all: Vec<ObjRef> = {
            let s = h.animations.borrow();
            s.entries.iter().filter(|e| e.realm == realm && e.runs).map(|e| e.animation).collect()
        };
        let roots: Vec<Value> = all.iter().copied().map(Value::Object).collect();
        vm.with_roots(roots, |vm| {
            for o in all {
                match (with(vm, o, |a| a.pending), timeline_now(vm, o)) {
                    (Some(_), Some(now)) => {
                        let ready = with(vm, o, |a| a.ready_at.take());
                        run_pending(vm, h, o, ready.unwrap_or(now))?
                    }
                    _ => update_finished(vm, h, o, false, false)?,
                }
            }
            let changed: Vec<ObjRef> = {
                let mut s = h.animations.borrow_mut();
                let (own, others) =
                    std::mem::take(&mut s.unsampled).into_iter().partition(|(_, r)| *r == realm);
                s.unsampled = others;
                let own: Vec<(ObjRef, u32)> = own;
                own.into_iter().map(|(o, _)| o).collect()
            };
            for o in changed {
                css::sample(vm, h, o)?;
            }
            remove_replaced(vm, h);
            apply_all(vm, h);
            Ok(())
        })
    });
    // The microtask checkpoint.
    crate::end_task(vm, h, r);
    let mut events: Vec<Queued> = Vec::new();
    {
        let mut s = h.animations.borrow_mut();
        let (now, later) = std::mem::take(&mut s.events).into_iter().partition(|q| q.realm == realm);
        events.extend::<Vec<Queued>>(now);
        s.events = later;
    }
    let mut order: Vec<ObjRef> = events.iter().map(|q| q.animation).collect();
    css::in_order(vm, h, &mut order);
    events.sort_by_cached_key(|q| order.iter().position(|o| *o == q.animation));
    let time = |q: &Queued| q.time.unwrap_or(f64::NEG_INFINITY);
    events.sort_by(|a, b| time(a).total_cmp(&time(b)));
    let objects = events.iter().flat_map(|q| [Value::Object(q.event), Value::Object(q.animation)]);
    let roots: Vec<Value> = objects.chain(events.iter().map(|q| q.target.clone())).collect();
    vm.with_roots(roots, |vm| {
        for q in events {
            crate::begin_task(vm);
            let r = crate::events::dispatch(vm, h, q.event, q.target).map(|_| ());
            crate::end_task(vm, h, r);
        }
    });
    true
}

// ---- Animation ----

fn this_animation(vm: &mut Vm, c: &NativeCall) -> JsResult<(Rc<Host>, ObjRef)> {
    this_of(vm, &c.this, C::Animation)?;
    let Value::Object(o) = c.this else { return vm.type_error("Illegal invocation") };
    let h = host(vm)?;
    follow_style(vm, &h, o);
    Ok((h, o))
}

/// The same without looking at styles, for what doesn't depend on them.
fn this_animation_now(vm: &mut Vm, c: &NativeCall) -> JsResult<(Rc<Host>, ObjRef)> {
    this_of(vm, &c.this, C::Animation)?;
    let Value::Object(o) = c.this else { return vm.type_error("Illegal invocation") };
    Ok((host(vm)?, o))
}

/// A CSS animation is what the styles are now.
fn follow_style(vm: &mut Vm, h: &Host, o: ObjRef) {
    if let Some((n, _)) = css::owner(vm, o) {
        flush_document(vm, h, n.doc);
    }
}

/// `new Animation(effect, timeline)`.
pub fn animation_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("Failed to construct: use 'new'") };
    let effect = interface_or_null(vm, &c.arg(0), C::AnimationEffect)?;
    let timeline = match c.arg(1) {
        Value::Undefined => None,
        v => Some(interface_or_null(vm, &v, C::AnimationTimeline)?),
    };
    let h = host(vm)?;
    let proto = proto_of(vm, &h, nt, C::Animation)?;
    let timeline = timeline.unwrap_or_else(|| Some(default_timeline(vm, &h, h.main())));
    new_animation(vm, &h, effect, timeline, C::Animation, Some(proto)).map(Value::Object)
}

/// `element.animate(keyframes, options)`.
fn animate(vm: &mut Vm, c: NativeCall) -> R {
    crate::idl::require(vm, &c, 1)?;
    let (h, n) = this_node(vm, &c.this, C::Element)?;
    let options = c.arg(1);
    // The objects are of the element's realm.
    let owner = c.this.as_object().and_then(|o| vm.host_realm(o)).and_then(|r| vm.realm_host::<Host>(r));
    let owner = owner.unwrap_or_else(|| h.clone());
    let (effect, options) = effect::new_effect(vm, &owner, &c.this, &c.arg(0), &options, None, true)?;
    vm.with_roots([Value::Object(effect)], |vm| {
        let made = vm.try_in_realm(realm_of(&owner), |vm| {
            let timeline = options.timeline.unwrap_or_else(|| Some(default_timeline(vm, &owner, n.doc)));
            let o = new_animation(vm, &owner, Some(effect), timeline, C::Animation, None)?;
            with(vm, o, |a| a.id = options.id);
            play(vm, &owner, o, true)?;
            Ok(Value::Object(o))
        });
        made.unwrap_or_else(|| vm.type_error("the element's window is gone"))
    })
}

/// The relevant animations of the targets that `wanted` picks, in composite order.
fn animations_of(vm: &mut Vm, h: &Host, wanted: &dyn Fn(&Host, NodeRef, Option<&str>) -> bool) -> R {
    let mut out = Vec::new();
    let mut all = listed(h);
    css::in_order(vm, h, &mut all);
    for o in all {
        let Some((n, p)) = effect_of(vm, o).and_then(|e| effect::target(vm, e)) else { continue };
        if relevant(vm, o) && wanted(h, n, p.as_deref()) {
            out.push(Value::Object(o));
        }
    }
    Ok(Value::Object(vm.new_array(out)))
}

/// `element.getAnimations({subtree, pseudoElement})`.
fn element_animations(vm: &mut Vm, c: NativeCall) -> R {
    let (h, n) = this_node(vm, &c.this, C::Element)?;
    let pseudo = dict_get(vm, &c.arg(0), "pseudoElement")?;
    let pseudo = rstr_opt(vm, &pseudo, true)?;
    let subtree = dict_get(vm, &c.arg(0), "subtree")?;
    let subtree = vm.to_boolean(&subtree);
    let pseudo = match pseudo {
        Some(p) => Some(effect::pseudo_element(vm, &p)?),
        None => None,
    };
    flush_document(vm, &h, n.doc);
    animations_of(vm, &h, &|h, t, p| {
        if t.doc != n.doc {
            return false;
        }
        let own = t.id == n.id && (p == pseudo.as_deref() || (subtree && pseudo.is_none()));
        own || (subtree
            && pseudo.is_none()
            && h.docs
                .try_borrow()
                .is_ok_and(|d| d.get(n.doc as usize).is_some_and(|d| d.ancestors(t.id).any(|a| a == n.id))))
    })
}

/// `getAnimations()` of documents and shadow roots: of the elements in its tree.
fn tree_animations(vm: &mut Vm, c: NativeCall) -> R {
    let (h, n) = this_node(vm, &c.this, C::Node)?;
    flush_document(vm, &h, n.doc);
    animations_of(vm, &h, &|h, t, _| {
        t.doc == n.doc
            && h.docs
                .try_borrow()
                .is_ok_and(|d| d.get(n.doc as usize).is_some_and(|d| d.ancestors(t.id).any(|a| a == n.id)))
    })
}

pub fn setup_animatable(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "animate", 1, animate);
    op(vm, proto, "getAnimations", 0, element_animations);
}

pub fn setup_document_or_shadow_root(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "getAnimations", 0, tree_animations);
}

/// `animation.commitStyles()`: writes what the animation and those below it do to the target
/// into its style attribute (§6.4.1).
fn commit_styles(vm: &mut Vm, h: &Host, o: ObjRef) -> JsResult<()> {
    let Some(e) = effect_of(vm, o) else { return Ok(()) };
    let target = effect::target(vm, e);
    let no_style = "the target has no style attribute";
    let Some((n, None)) = target else { return throw(vm, "NoModificationAllowedError", no_style) };
    let (has_style, connected) =
        with_doc(vm, h, n.doc, |d| (crate::css::has_style_attribute(d, n.id), d.is_connected(n.id)))?;
    if !has_style {
        return throw(vm, "NoModificationAllowedError", no_style);
    }
    let mut stack = Vec::new();
    let mut all = listed(h);
    if !all.contains(&o) {
        all.push(o);
    }
    css::in_order(vm, h, &mut all);
    for other in all.into_iter().take_while(|x| *x != o) {
        let below = effect_of(vm, other)
            .and_then(|e| effect::target(vm, e))
            .is_some_and(|(t, p)| t == n && p.is_none());
        if below {
            stack.extend(active_effect(vm, other));
        }
    }
    // Its active interval includes its endpoints here.
    let current = current_time(vm, o);
    let m = timing_of(vm, o).committed(current);
    let transition = is_transition(vm, o);
    stack.extend(effect::active(vm, e, m, transition));
    let t = (n.id, None);
    set_stack(h, n.doc, &t, stack);
    let values = if n.doc == h.main() && connected {
        with_doc(vm, h, n.doc, |d| {
            let mut values = h.embedder.computed_style(d, n.id);
            if let Some((_, v)) = values.iter_mut().find(|(p, _)| p == "transform") {
                *v = h.embedder.computed_transform(d, n.id).unwrap_or(std::mem::take(v));
            }
            values
        })?
    } else {
        Vec::new()
    };
    apply(vm, h, n.doc, &t);
    let value = |p: &str| values.iter().find(|(k, _)| k == p).map(|(_, v)| v.clone());
    if value("display").is_none_or(|d| d == "none") {
        return throw(vm, "InvalidStateError", "the target isn't rendered");
    }
    let set: Vec<(String, String)> =
        effect::properties(vm, e).into_iter().filter_map(|p| value(&p).map(|v| (p, v))).collect();
    crate::css::set_inline(vm, h, n, &set)
}

macro_rules! ops {
    ($vm:ident, $proto:ident: $($name:literal => $f:expr;)*) => {
        $(op($vm, $proto, $name, 0, |vm, c| {
            let (h, o) = this_animation(vm, &c)?;
            let f: fn(&mut Vm, &Host, ObjRef) -> JsResult<()> = $f;
            f(vm, &h, o).map(|_| Value::Undefined)
        });)*
    };
}

pub fn setup_animation(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "id",
        |vm, c| {
            let (_, o) = this_animation(vm, &c)?;
            Ok(js(&with(vm, o, |a| a.id.clone())))
        },
        Some(|vm, c| {
            let (_, o) = this_animation(vm, &c)?;
            let id = rstr(vm, &c.arg(0))?;
            with(vm, o, |a| a.id = id);
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "effect",
        |vm, c| this_animation(vm, &c).map(|(_, o)| slot(vm, o, EFFECT)),
        Some(|vm, c| {
            let (h, o) = this_animation(vm, &c)?;
            let e = interface_or_null(vm, &c.arg(0), C::AnimationEffect)?;
            css::overrides(vm, o, &["effect"]);
            set_effect(vm, &h, o, e).map(|_| Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "timeline",
        |vm, c| this_animation(vm, &c).map(|(_, o)| slot(vm, o, TIMELINE)),
        Some(|vm, c| {
            let (h, o) = this_animation(vm, &c)?;
            let t = interface_or_null(vm, &c.arg(0), C::AnimationTimeline)?;
            css::remember(vm, o);
            set_timeline(vm, &h, o, t).map(|_| Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "startTime",
        |vm, c| {
            let (_, o) = this_animation(vm, &c)?;
            Ok(number_or_null(with(vm, o, |a| a.start)))
        },
        Some(|vm, c| {
            let (h, o) = this_animation(vm, &c)?;
            let t = double_or_null(vm, &c.arg(0))?;
            css::playing(vm, o, |vm| set_start_time(vm, &h, o, t)).map(|_| Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "currentTime",
        |vm, c| {
            let (_, o) = this_animation(vm, &c)?;
            Ok(number_or_null(current_time(vm, o)))
        },
        Some(|vm, c| {
            // (Which doesn't depend on styles.)
            let (h, o) = this_animation_now(vm, &c)?;
            let t = double_or_null(vm, &c.arg(0))?;
            set_current_time(vm, &h, o, t).map(|_| Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "playbackRate",
        |vm, c| {
            let (_, o) = this_animation(vm, &c)?;
            Ok(Value::Number(with(vm, o, |a| a.rate)))
        },
        // §4.4.15 "set the playback rate".
        Some(|vm, c| {
            let (h, o) = this_animation(vm, &c)?;
            let rate = double(vm, &c.arg(0))?;
            let previous = current_time(vm, o);
            with(vm, o, |a| (a.pending_rate, a.rate) = (None, rate));
            if previous.is_some() {
                set_current_time(vm, &h, o, previous)?;
            }
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "playState",
        |vm, c| {
            let (_, o) = this_animation(vm, &c)?;
            Ok(js(match play_state(vm, o) {
                Play::Idle => "idle",
                Play::Running => "running",
                Play::Paused => "paused",
                Play::Finished => "finished",
            }))
        },
        None,
    );
    attr(
        vm,
        proto,
        "replaceState",
        |vm, c| {
            let (_, o) = this_animation(vm, &c)?;
            Ok(js(match with(vm, o, |a| a.replace) {
                Replace::Active => "active",
                Replace::Removed => "removed",
                Replace::Persisted => "persisted",
            }))
        },
        None,
    );
    attr(
        vm,
        proto,
        "pending",
        |vm, c| {
            let (_, o) = this_animation(vm, &c)?;
            Ok(Value::Bool(with(vm, o, |a| a.pending.is_some())))
        },
        None,
    );
    // Level 2 §2.2.1: how far it is on the way to its end.
    attr(
        vm,
        proto,
        "overallProgress",
        |vm, c| {
            let (_, o) = this_animation(vm, &c)?;
            let (current, end) = (current_time(vm, o), end_of(vm, o));
            let progress = current.filter(|_| effect_of(vm, o).is_some()).map(|t| {
                if end == 0.0 {
                    f64::from(u8::from(t >= 0.0))
                } else if end.is_infinite() {
                    0.0
                } else {
                    (t / end).clamp(0.0, 1.0)
                }
            });
            Ok(number_or_null(progress))
        },
        None,
    );
    attr(
        vm,
        proto,
        "ready",
        |vm, c| match this_animation(vm, &c) {
            Ok((_, o)) => Ok(slot(vm, o, READY)),
            Err(_) => rejected_this(vm, "Animation"),
        },
        None,
    );
    // (A look at the styles could cancel it, and then this were the next promise.)
    attr(
        vm,
        proto,
        "finished",
        |vm, c| match this_animation_now(vm, &c) {
            Ok((_, o)) => Ok(slot(vm, o, FINISHED)),
            Err(_) => rejected_this(vm, "Animation"),
        },
        None,
    );
    ops! { vm, proto:
        "cancel" => |vm, h, o| {
            css::overrides(vm, o, &["play"]);
            cancel(vm, h, o)
        };
        "finish" => finish;
        "play" => |vm, h, o| {
            again(vm, o);
            play(vm, h, o, true)?;
            css::overrides(vm, o, &["play"]);
            Ok(())
        };
        "pause" => |vm, h, o| {
            again(vm, o);
            pause(vm, h, o)?;
            css::overrides(vm, o, &["play"]);
            Ok(())
        };
        // §4.4.18 "reverse an animation".
        "reverse" => |vm, h, o| {
            if timeline_now(vm, o).is_none() {
                return throw(vm, "InvalidStateError", "the animation has no active timeline");
            }
            let before = with(vm, o, |a| {
                let rate = a.effective_rate();
                a.pending_rate.replace(if rate == 0.0 { 0.0 } else { -rate })
            });
            let r = css::playing(vm, o, |vm| play(vm, h, o, true));
            if r.is_err() {
                with(vm, o, |a| a.pending_rate = before);
            }
            r
        };
        "persist" => |vm, h, o| {
            with(vm, o, |a| a.replace = Replace::Persisted);
            touch(vm, h, o);
            Ok(())
        };
        "commitStyles" => commit_styles;
    }
    op(vm, proto, "updatePlaybackRate", 1, |vm, c| {
        let (h, o) = this_animation(vm, &c)?;
        let rate = double(vm, &c.arg(0))?;
        update_rate(vm, &h, o, rate).map(|_| Value::Undefined)
    });
    crate::events::setup_named_handlers(vm, proto, &["onfinish", "oncancel", "onremove"]);
}
