//! Keyframe effects: what an animation does to an element (Web Animations §4.5, §5.3, §6.5 and
//! §6.6), and the dictionaries of their timing.

use std::rc::Rc;

use bb_dom::{ActiveEffect, Composite, Keyframe};
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::{JsResult, Value, Vm};

use super::keyframes::{self, Frame};
use super::timing::{Direction, Fill, Moment, Timing};
use super::{double, number_or_null, object_or_null, proto_of, set_slot, slot, update_finished};
use crate::class::C;
use crate::exception::throw;
use crate::host::*;
use crate::idl::{attr, json_field, op};

type R = JsResult<Value>;

/// What a KeyframeEffect object keeps in its slots: its target's object (whichever document
/// that moves to) and its animation.
const TARGET: usize = 0;
const ANIMATION: usize = 1;

/// The state of a KeyframeEffect.
#[derive(Clone, Default)]
pub(super) struct Effect {
    timing: Timing,
    frames: Vec<Frame>,
    /// The frames for the cascade.
    computed: Rc<Vec<Keyframe>>,
    composite: Composite,
    /// The iteration composite operation is "accumulate".
    accumulate: bool,
    /// The target's pseudo-element, by its name without colons.
    pub pseudo: Option<String>,
    /// The frames are those of a style sheet: what scripts see are their computed values.
    styled: bool,
}

impl Effect {
    /// The effect of a CSS animation or transition.
    pub fn css(frames: Vec<Frame>, timing: Timing, composite: Composite) -> Effect {
        let computed = Rc::new(keyframes::computed(&frames, composite));
        Effect { timing, frames, computed, composite, styled: true, ..Effect::default() }
    }
}

/// Bring the effect of a CSS animation up to date with its style.
pub(super) fn restyle(
    vm: &mut Vm,
    h: &Host,
    o: ObjRef,
    timing: Timing,
    frames: Option<Vec<Frame>>,
    composite: Option<Composite>,
) -> JsResult<()> {
    let new_frames = with(vm, o, |e| {
        let new = frames.is_some() || composite.is_some_and(|c| c != e.composite);
        e.timing = timing;
        e.composite = composite.unwrap_or(e.composite);
        if let Some(f) = frames {
            e.frames = f;
        }
        new
    });
    if new_frames {
        changed(vm, h, o)
    } else {
        timing_changed(vm, h, o)
    }
}

/// A script sets something of effect `o` that the style of its element would.
fn overrides(vm: &mut Vm, o: ObjRef, what: &[&'static str]) {
    if let Some(a) = animation_of(vm, o) {
        super::css::overrides(vm, a, what);
    }
}

fn with<T>(vm: &mut Vm, o: ObjRef, f: impl FnOnce(&mut Effect) -> T) -> T {
    match vm.host_obj_mut(o).and_then(|h| h.native.as_mut()).and_then(|n| n.downcast_mut::<Effect>()) {
        Some(e) => f(e),
        // (Every KeyframeEffect object has one.)
        None => f(&mut Effect::default()),
    }
}

fn get(vm: &Vm, o: ObjRef) -> Option<&Effect> {
    vm.host_obj(o)?.native.as_ref()?.downcast_ref::<Effect>()
}

pub(super) fn timing(vm: &Vm, o: ObjRef) -> Timing {
    get(vm, o).map(|e| e.timing.clone()).unwrap_or_default()
}

pub(super) fn animation_of(vm: &Vm, o: ObjRef) -> Option<ObjRef> {
    slot(vm, o, ANIMATION).as_object()
}

pub(super) fn set_animation(vm: &mut Vm, o: ObjRef, animation: Option<ObjRef>) {
    if animation.is_none() {
        // (Without its CSS animation it has its keyframes as they are, from then on.)
        with(vm, o, |e| e.styled = false);
    }
    set_slot(vm, o, ANIMATION, object_or_null(animation));
}

/// The effect's target element, and its pseudo-element's name.
pub(super) fn target(vm: &Vm, o: ObjRef) -> Option<(NodeRef, Option<String>)> {
    Some((node_of(vm, &slot(vm, o, TARGET))?, get(vm, o)?.pseudo.clone()))
}

/// Its "target properties".
pub(super) fn properties(vm: &Vm, o: ObjRef) -> Vec<String> {
    let mut names: Vec<String> = get(vm, o)
        .map(|e| {
            e.computed
                .iter()
                .flat_map(|k| k.values.iter().map(|(n, _)| n).chain(&k.neutral).cloned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names.dedup();
    names
}

/// What the effect does at moment `m`, for the cascade.
pub(super) fn active(vm: &Vm, o: ObjRef, m: Moment, transition: bool) -> Option<ActiveEffect> {
    let e = get(vm, o)?;
    let progress = m.progress?;
    if e.computed.is_empty() {
        return None;
    }
    let accumulations = m.iteration.filter(|i| e.accumulate && i.is_finite()).unwrap_or(0.0);
    Some(ActiveEffect {
        keyframes: e.computed.clone(),
        progress,
        before: m.before,
        accumulations,
        transition,
    })
}

/// The effect has changed: its animation goes by it.
fn changed(vm: &mut Vm, h: &Host, o: ObjRef) -> JsResult<()> {
    with(vm, o, |e| e.computed = Rc::new(keyframes::computed(&e.frames, e.composite)));
    timing_changed(vm, h, o)
}

fn timing_changed(vm: &mut Vm, h: &Host, o: ObjRef) -> JsResult<()> {
    match animation_of(vm, o) {
        Some(a) => update_finished(vm, h, a, false, false),
        None => Ok(()),
    }
}

/// A pseudo-element selector (`pseudoElement`): the pseudo-element's name without colons.
pub(super) fn pseudo_element(vm: &mut Vm, selector: &str) -> JsResult<String> {
    if !selector.starts_with(':') || !crate::css::pseudo_element_arg_ok(selector) {
        return throw(vm, "SyntaxError", &format!("'{selector}' is not a pseudo-element"));
    }
    // (A name is ASCII case-insensitive, but not a custom identifier in its argument.)
    let name = selector.trim_start_matches(':');
    let (name, argument) = name.split_at(name.find('(').unwrap_or(name.len()));
    Ok(name.to_ascii_lowercase() + argument)
}

// ---- dictionaries ----

/// Read the members of EffectTiming that dictionary `v` has over `t`. The easing is parsed
/// last.
fn read_timing(vm: &mut Vm, v: &Value, t: &mut Timing) -> JsResult<Option<String>> {
    fn word<T>(vm: &mut Vm, v: &Value, parse: fn(&str) -> Option<T>) -> JsResult<T> {
        let s = rstr(vm, v)?;
        match parse(&s) {
            Some(w) => Ok(w),
            None => vm.type_error(&format!("'{s}' is not a value of the enumeration")),
        }
    }
    let member = |vm: &mut Vm, name| dict_get(vm, v, name).map(|v| Some(v).filter(|v| !v.is_undefined()));
    if let Some(v) = member(vm, "delay")? {
        t.delay = double(vm, &v)?;
    }
    if let Some(v) = member(vm, "direction")? {
        t.direction = word(vm, &v, Direction::parse)?;
    }
    if let Some(v) = member(vm, "duration")? {
        t.duration = match v {
            Value::Number(n) => Some(n),
            v => {
                if rstr(vm, &v)? != "auto" {
                    return vm.type_error("the duration must be a number or 'auto'");
                }
                None
            }
        };
    }
    let easing = match member(vm, "easing")? {
        Some(v) => Some(rstr(vm, &v)?),
        None => None,
    };
    if let Some(v) = member(vm, "endDelay")? {
        t.end_delay = double(vm, &v)?;
    }
    if let Some(v) = member(vm, "fill")? {
        t.fill = word(vm, &v, Fill::parse)?;
    }
    if let Some(v) = member(vm, "iterationStart")? {
        t.iteration_start = double(vm, &v)?;
    }
    if let Some(v) = member(vm, "iterations")? {
        t.iterations = vm.to_number(&v)?;
    }
    Ok(easing)
}

/// §6.5.4 "update the timing properties of an animation effect": the checks.
fn check_timing(vm: &mut Vm, t: &mut Timing, easing: Option<String>) -> JsResult<()> {
    if t.iteration_start < 0.0 {
        return vm.type_error("iterationStart must not be negative");
    }
    if t.iterations.is_nan() || t.iterations < 0.0 {
        return vm.type_error("iterations must not be negative");
    }
    if t.duration.is_some_and(|d| d.is_nan() || d < 0.0) {
        return vm.type_error("the duration must not be negative");
    }
    if let Some(e) = easing {
        t.easing = keyframes::easing(vm, &e)?;
    }
    Ok(())
}

/// What `animate()` takes besides the effect's own options.
#[derive(Default)]
pub(super) struct Options {
    pub id: String,
    /// The timeline, if there is one given.
    pub timeline: Option<Option<ObjRef>>,
}

fn iteration_composite(vm: &mut Vm, v: &Value) -> JsResult<bool> {
    match rstr(vm, v)?.as_str() {
        "replace" => Ok(false),
        "accumulate" => Ok(true),
        s => vm.type_error(&format!("'{s}' is not an iteration composite operation")),
    }
}

/// A new KeyframeEffect, for its constructor or `animate()`.
pub(super) fn new_effect(
    vm: &mut Vm,
    h: &Host,
    target: &Value,
    frames: &Value,
    options: &Value,
    proto: Option<ObjRef>,
    animates: bool,
) -> JsResult<(ObjRef, Options)> {
    let mut e = Effect::default();
    let mut more = Options::default();
    let mut easing = None;
    match options {
        Value::Undefined | Value::Null => {}
        Value::Object(_) => {
            easing = read_timing(vm, options, &mut e.timing)?;
            let v = dict_get(vm, options, "composite")?;
            if !v.is_undefined() {
                e.composite = keyframes::composite(vm, &v)?;
            }
            let v = dict_get(vm, options, "iterationComposite")?;
            if !v.is_undefined() {
                e.accumulate = iteration_composite(vm, &v)?;
            }
            let v = dict_get(vm, options, "pseudoElement")?;
            let pseudo = rstr_opt(vm, &v, true)?;
            if animates {
                let v = dict_get(vm, options, "id")?;
                if !v.is_undefined() {
                    more.id = rstr(vm, &v)?;
                }
                let v = dict_get(vm, options, "timeline")?;
                if !v.is_undefined() {
                    more.timeline = Some(super::interface_or_null(vm, &v, C::AnimationTimeline)?);
                }
            }
            if let Some(p) = pseudo {
                e.pseudo = Some(pseudo_element(vm, &p)?);
            }
        }
        // A number is the duration.
        v => e.timing.duration = Some(vm.to_number(v)?),
    }
    check_timing(vm, &mut e.timing, easing)?;
    e.frames = keyframes::process(vm, frames)?;
    e.computed = Rc::new(keyframes::computed(&e.frames, e.composite));
    Ok((new_object(vm, h, target.clone(), e, proto), more))
}

pub(super) fn new_object(vm: &mut Vm, h: &Host, target: Value, e: Effect, proto: Option<ObjRef>) -> ObjRef {
    let proto = proto.unwrap_or_else(|| h.proto(C::KeyframeEffect));
    let o = vm.new_host_object(Some(proto), C::KeyframeEffect as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![target, Value::Null];
        ho.native = Some(Box::new(e));
    }
    o
}

/// `new KeyframeEffect(target, keyframes, options)` and `new KeyframeEffect(source)`.
pub fn effect_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("Failed to construct: use 'new'") };
    let h = host(vm)?;
    if c.args.len() == 1 {
        this_of(vm, &c.arg(0), C::KeyframeEffect)?;
        let Some(source) = c.arg(0).as_object() else { return vm.type_error("Illegal invocation") };
        let proto = proto_of(vm, &h, nt, C::KeyframeEffect)?;
        let (e, target) = (with(vm, source, |e| e.clone()), slot(vm, source, TARGET));
        return Ok(Value::Object(new_object(vm, &h, target, e, Some(proto))));
    }
    crate::idl::require(vm, &c, 2)?;
    let target = object_or_null(super::interface_or_null(vm, &c.arg(0), C::Element)?);
    let proto = proto_of(vm, &h, nt, C::KeyframeEffect)?;
    let (o, _) = new_effect(vm, &h, &target, &c.arg(1), &c.arg(2), Some(proto), false)?;
    Ok(Value::Object(o))
}

// ---- interfaces ----

fn this_effect(vm: &mut Vm, c: &NativeCall, i: C) -> JsResult<(Rc<Host>, ObjRef)> {
    this_of(vm, &c.this, i)?;
    let Value::Object(o) = c.this else { return vm.type_error("Illegal invocation") };
    let h = host(vm)?;
    if let Some(a) = animation_of(vm, o) {
        super::follow_style(vm, &h, a);
    }
    Ok((h, o))
}

/// An EffectTiming dictionary; `computed` has "auto" replaced.
fn timing_object(vm: &mut Vm, t: &Timing, computed: bool) -> JsResult<ObjRef> {
    let o = vm.new_object();
    let fill = if computed && t.fill == Fill::Auto { Fill::None } else { t.fill };
    let duration = match t.duration {
        Some(d) => Value::Number(d),
        None if computed => Value::Number(0.0),
        None => js("auto"),
    };
    for (name, v) in [
        ("delay", Value::Number(t.delay)),
        ("direction", js(t.direction.name())),
        ("duration", duration),
        ("easing", js(&t.easing.to_string())),
        ("endDelay", Value::Number(t.end_delay)),
        ("fill", js(fill.name())),
        ("iterationStart", Value::Number(t.iteration_start)),
        ("iterations", Value::Number(t.iterations)),
    ] {
        json_field(vm, o, name, v)?;
    }
    Ok(o)
}

/// AnimationEffect.
pub fn setup_effect(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "getTiming", 0, |vm, c| {
        let (_, o) = this_effect(vm, &c, C::AnimationEffect)?;
        let t = timing(vm, o);
        timing_object(vm, &t, false).map(Value::Object)
    });
    op(vm, proto, "getComputedTiming", 0, |vm, c| {
        let (_, o) = this_effect(vm, &c, C::AnimationEffect)?;
        let t = timing(vm, o);
        let (local, m) = match animation_of(vm, o) {
            Some(a) => (super::current_time(vm, a), super::moment(vm, a)),
            None => (None, t.at(None, false)),
        };
        let out = timing_object(vm, &t, true)?;
        for (name, v) in [
            ("activeDuration", Value::Number(t.active_duration())),
            ("currentIteration", number_or_null(m.iteration)),
            ("endTime", Value::Number(t.end())),
            ("localTime", number_or_null(local)),
            ("progress", number_or_null(m.progress)),
            // (An effect without a parent starts at the time origin.)
            ("startTime", Value::Number(0.0)),
        ] {
            json_field(vm, out, name, v)?;
        }
        Ok(Value::Object(out))
    });
    op(vm, proto, "updateTiming", 0, |vm, c| {
        let (h, o) = this_effect(vm, &c, C::AnimationEffect)?;
        let mut t = timing(vm, o);
        let easing = read_timing(vm, &c.arg(0), &mut t)?;
        check_timing(vm, &mut t, easing)?;
        let mut set: Vec<&'static str> = Vec::new();
        for name in ["delay", "direction", "duration", "fill", "iterations"] {
            if !dict_get(vm, &c.arg(0), name)?.is_undefined() {
                set.push(name);
            }
        }
        overrides(vm, o, &set);
        with(vm, o, |e| e.timing = t);
        timing_changed(vm, &h, o).map(|_| Value::Undefined)
    });
}

/// KeyframeEffect.
pub fn setup_keyframe_effect(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "target",
        |vm, c| this_effect(vm, &c, C::KeyframeEffect).map(|(_, o)| slot(vm, o, TARGET)),
        Some(|vm, c| {
            let (h, o) = this_effect(vm, &c, C::KeyframeEffect)?;
            let to = super::interface_or_null(vm, &c.arg(0), C::Element)?;
            set_slot(vm, o, TARGET, object_or_null(to));
            timing_changed(vm, &h, o).map(|_| Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "pseudoElement",
        |vm, c| {
            let (_, o) = this_effect(vm, &c, C::KeyframeEffect)?;
            Ok(with(vm, o, |e| e.pseudo.clone()).map_or(Value::Null, |p| js(&format!("::{p}"))))
        },
        Some(|vm, c| {
            let (h, o) = this_effect(vm, &c, C::KeyframeEffect)?;
            let pseudo = match rstr_opt(vm, &c.arg(0), true)? {
                Some(p) => Some(pseudo_element(vm, &p)?),
                None => None,
            };
            with(vm, o, |e| e.pseudo = pseudo);
            timing_changed(vm, &h, o).map(|_| Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "composite",
        |vm, c| {
            let (_, o) = this_effect(vm, &c, C::KeyframeEffect)?;
            Ok(js(keyframes::composite_name(Some(with(vm, o, |e| e.composite)))))
        },
        Some(|vm, c| {
            let (h, o) = this_effect(vm, &c, C::KeyframeEffect)?;
            // (An enumeration's attribute ignores other strings.)
            let to = match rstr(vm, &c.arg(0))?.as_str() {
                "replace" => Composite::Replace,
                "add" => Composite::Add,
                "accumulate" => Composite::Accumulate,
                _ => return Ok(Value::Undefined),
            };
            overrides(vm, o, &["composite"]);
            with(vm, o, |e| e.composite = to);
            changed(vm, &h, o).map(|_| Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "iterationComposite",
        |vm, c| {
            let (_, o) = this_effect(vm, &c, C::KeyframeEffect)?;
            Ok(js(if with(vm, o, |e| e.accumulate) { "accumulate" } else { "replace" }))
        },
        Some(|vm, c| {
            let (h, o) = this_effect(vm, &c, C::KeyframeEffect)?;
            let to = match rstr(vm, &c.arg(0))?.as_str() {
                "replace" => false,
                "accumulate" => true,
                _ => return Ok(Value::Undefined),
            };
            with(vm, o, |e| e.accumulate = to);
            timing_changed(vm, &h, o).map(|_| Value::Undefined)
        }),
    );
    op(vm, proto, "getKeyframes", 0, |vm, c| {
        let (h, o) = this_effect(vm, &c, C::KeyframeEffect)?;
        let (frames, styled) = with(vm, o, |e| (e.frames.clone(), e.styled));
        let target = target(vm, o).filter(|_| styled);
        if let Some((n, _)) = &target {
            super::flush_document(vm, &h, n.doc);
        }
        let window = target.as_ref().and_then(|(n, _)| crate::frames::doc_window(&h, n.doc));
        let h = window.unwrap_or(h);
        keyframes::to_objects(vm, &frames, &|property, d| {
            let (n, pseudo) = target.as_ref()?;
            super::css::keyframe_value(&h, *n, pseudo.as_deref(), property, d)
        })
    });
    op(vm, proto, "setKeyframes", 1, |vm, c| {
        let (h, o) = this_effect(vm, &c, C::KeyframeEffect)?;
        let frames = keyframes::process(vm, &c.arg(0))?;
        overrides(vm, o, &["keyframes"]);
        with(vm, o, |e| (e.frames, e.styled) = (frames, false));
        changed(vm, &h, o).map(|_| Value::Undefined)
    });
}
