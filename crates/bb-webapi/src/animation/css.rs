//! CSS animations (CSS Animations 1 and 2) and transitions (CSS Transitions 1 and 2): the
//! `CSSAnimation` and `CSSTransition` objects that elements' styles make, and their events.
//!
//! [`flush`] is a "style change event": it compares a document's styles with those of the last
//! one, and starts, changes and cancels animations accordingly. It runs once a frame and before
//! scripts (or the embedder) get to see what styles do. The styles it goes by are without what
//! animations do, but for `display`: that says which elements there are to animate.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use bb_css::easing::Easing;
use bb_css::parser::Keyframes;
use bb_css::selectors::PseudoElement;
use bb_css::shorthands::{longhands, physical};
use bb_dom::{Composite, Document, NodeId};
use bb_js::vm::heap::ObjRef;
use bb_js::{JsResult, Value, Vm};
use bb_style::motion::{at, Animations, TransitionProperty, Transitions};
use bb_style::{ComputedStyle, Display, PseudoKind, StyleMap};

use super::timing::{Direction, Fill, Phase, Timing};
use super::*;

/// An element of a window's document, or its pseudo-element.
type Owner = (NodeId, Option<PseudoKind>);

/// The name of a pseudo-element, without colons.
fn pseudo_name(p: PseudoKind) -> &'static str {
    match p {
        PseudoKind::Before => "before",
        PseudoKind::After => "after",
        PseudoKind::Marker => "marker",
    }
}

fn pseudo_element(p: PseudoKind) -> PseudoElement {
    match p {
        PseudoKind::Before => PseudoElement::Before,
        PseudoKind::After => PseudoElement::After,
        PseudoKind::Marker => PseudoElement::Marker,
    }
}

/// A window's document as its styles were at the last style change event.
#[derive(Default)]
pub(super) struct Styled {
    /// The document and its state then.
    key: Option<Key>,
    source: Option<StyleSource>,
    styles: Option<Rc<StyleMap>>,
    owned: HashMap<Owner, Owned>,
    /// The "transition generation".
    generation: u64,
    busy: bool,
}

/// A document's index, generation and node count.
type Key = (u32, u64, usize);

impl Styled {
    pub(super) fn trace(&self, out: &mut Vec<ObjRef>) {
        for o in self.owned.values() {
            out.extend(o.animations.iter().map(|a| a.object));
            out.extend(o.transitions.iter().filter_map(|t| t.object));
        }
    }
}

/// What an element's style made.
#[derive(Default)]
struct Owned {
    /// In the order of `animation-name`.
    animations: Vec<Named>,
    transitions: Vec<Transition>,
}

struct Named {
    name: String,
    object: ObjRef,
    settings: Settings,
}

/// What a CSS animation was last made by.
#[derive(Clone, PartialEq)]
struct Settings {
    timing: Timing,
    paused: bool,
    composite: Composite,
    /// The default for its keyframes.
    easing: Easing,
    rule: Rc<Keyframes>,
}

/// A running or completed transition.
struct Transition {
    property: String,
    /// None for a completed one.
    object: Option<ObjRef>,
    /// The end value, as CSS.
    end: String,
    /// The "reversing-adjusted start value" and "reversing shortening factor".
    adjusted: String,
    shortening: f64,
}

/// What a CSS animation or transition is.
#[derive(Clone, PartialEq)]
pub(super) enum Kind {
    Animation(String),
    Transition(String),
}

/// Where a CSS animation or transition last was, for its events.
#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Idle,
    /// Of transitions: it waits to play.
    Pending,
    Before,
    Active,
    After,
}

/// The "owning element" of CSS animation `o`, which its events go to.
pub(super) fn owner(vm: &mut Vm, o: ObjRef) -> Option<(NodeRef, Option<PseudoKind>)> {
    let pseudo = with(vm, o, |a| a.css.as_ref().filter(|c| c.owned).map(|c| c.pseudo))?;
    let element = slot(vm, o, OWNER);
    crate::host::node_of(vm, &element).map(|n| (n, pseudo))
}

/// What CSS animations and transitions have over other animations.
pub(super) struct Css {
    pub kind: Kind,
    /// Its [`OWNER`] is its "owning element": it isn't a script's.
    pub owned: bool,
    /// It was played again after its element lost it.
    pub listed: bool,
    /// The pseudo-element of the owning element it is for.
    pseudo: Option<PseudoKind>,
    /// Its index in `animation-name`, or its transition generation.
    pub order: u64,
    stage: Stage,
    iteration: f64,
    /// Its active time when its timeline was last set, in milliseconds.
    elapsed: f64,
    /// What a script has set, which is no longer the style's to set: `play` for play states,
    /// `effect`, `keyframes`, `composite` and the names of timing properties.
    pub overridden: Vec<&'static str>,
}

// ---- style change events ----

/// Whether the styles of window `h`'s document may not be those of its last style change event.
pub(crate) fn stale(h: &Host) -> bool {
    let doc = h.main();
    let Ok(docs) = h.docs.try_borrow() else { return false };
    let Some(d) = docs.get(doc as usize) else { return false };
    let s = h.animations.borrow();
    let known = s.styled.get(&realm_of(h)).and_then(|s| s.key);
    known != Some((doc, d.own_generation(), d.len()))
}

/// A style change event for the window that shows document `doc`, if one does.
pub(crate) fn flush_document(vm: &mut Vm, h: &Host, doc: u32) {
    if doc == h.main() {
        return flush(vm, h);
    }
    if let Some(w) = crate::frames::doc_window(h, doc) {
        flush(vm, &w);
    }
}

/// A style change event (CSS Transitions §3) for window `h`'s document, if its styles can have
/// changed.
pub(crate) fn flush(vm: &mut Vm, h: &Host) {
    let realm = realm_of(h);
    if h.frames.borrow().destroyed {
        return;
    }
    vm.try_in_realm(realm, |vm| {
        vm.with_script_running(|vm| {
            // What starts can show more elements, with animations of their own.
            for _ in 0..4 {
                if !flush_once(vm, h, realm) {
                    break;
                }
            }
        })
    });
}

fn styled<T>(h: &Host, realm: u32, f: impl FnOnce(&mut Styled) -> T) -> T {
    f(h.animations.borrow_mut().styled.entry(realm).or_default())
}

/// The document's state now and where its styles come from.
fn look(h: &Host) -> Option<(Key, StyleSource)> {
    let doc = h.main();
    let docs = h.docs.try_borrow().ok()?;
    let d = docs.get(doc as usize)?;
    Some(((doc, d.own_generation(), d.len()), h.embedder.style_source(d)?))
}

/// The styles that count here.
fn compute(h: &Host, source: &StyleSource) -> Option<Rc<StyleMap>> {
    let docs = h.docs.try_borrow().ok()?;
    let d = docs.get(h.main() as usize)?;
    let known = h.embedder.base_styles(d);
    Some(known.unwrap_or_else(|| Rc::new(source.stylist.compute_base(d, &source.env))))
}

/// Returns whether it changed which elements are shown.
fn flush_once(vm: &mut Vm, h: &Host, realm: u32) -> bool {
    let Some((key, source)) = look(h) else { return false };
    let same = styled(h, realm, |s| {
        s.busy
            || (s.key == Some(key)
                && s.source
                    .as_ref()
                    .is_some_and(|o| Rc::ptr_eq(&o.stylist, &source.stylist) && o.env == source.env))
    });
    if same {
        return false;
    }
    let Some(mut now) = compute(h, &source) else { return false };
    let removed = match h.docs.try_borrow_mut() {
        Ok(mut docs) => docs.get_mut(key.0 as usize).map(Document::take_removed).unwrap_or_default(),
        Err(_) => return false,
    };
    let same_document = styled(h, realm, |s| s.key.is_some_and(|k| k.0 == key.0));
    let (before, mut owned) = styled(h, realm, |s| {
        s.busy = true;
        s.generation += 1;
        s.key = Some(key);
        s.source = Some(source.clone());
        (s.styles.replace(now.clone()), std::mem::take(&mut s.owned))
    });
    h.animations.borrow_mut().batch += 1;
    let event = Event { h, doc: key.0, source: &source };
    // The elements that left the document lose their animations, and were not there before if they
    // are again.
    for owner in owners(&owned).into_iter().filter(|o| removed.contains(&o.0)) {
        event.cancel_all(vm, owned.remove(&owner));
    }
    let before = before.filter(|_| same_document);
    for (owner, style) in now.all() {
        if style.transition.is_none() && !owned.get(&owner).is_some_and(|o| !o.transitions.is_empty()) {
            continue;
        }
        let was = before
            .as_deref()
            .filter(|_| !removed.contains(&owner.0))
            .and_then(|b| style_of(b, owner))
            .filter(|s| s.unanimated_display != Display::None);
        let of = owned.entry(owner).or_default();
        event.transitions(vm, owner, was, style, &now, of);
    }
    // Transitions of `display` can keep elements shown, or show them.
    apply_all(vm, h);
    if let Some((k, _)) = look(h).filter(|(k, _)| *k != key) {
        if let Some(styles) = compute(h, &source) {
            now = styles.clone();
            styled(h, realm, |s| (s.key, s.styles) = (Some(k), Some(styles)));
        }
    }
    for (owner, style) in now.all() {
        if style.animation.is_none() && !owned.get(&owner).is_some_and(|o| !o.animations.is_empty()) {
            continue;
        }
        let of = owned.entry(owner).or_default();
        event.animations(vm, owner, style, of);
    }
    for owner in owners(&owned) {
        match style_of(&now, owner) {
            None => event.cancel_all(vm, owned.remove(&owner)),
            Some(s) if s.display == Display::None && s.unanimated_display == Display::None => {
                let transitions = owned.get_mut(&owner).map(|o| std::mem::take(&mut o.transitions));
                let transitions = transitions.unwrap_or_default();
                event.cancel_all(vm, Some(Owned { transitions, ..Owned::default() }));
            }
            Some(_) => {}
        }
    }
    owned.retain(|_, o| !o.animations.is_empty() || !o.transitions.is_empty());
    h.animations.borrow_mut().batch -= 1;
    apply_all(vm, h);
    let key = styled(h, realm, |s| {
        s.owned = owned;
        s.busy = false;
        s.key
    });
    look(h).is_some_and(|(k, _)| Some(k) != key)
}

/// The elements in `owned`, always in the same order.
fn owners(owned: &HashMap<Owner, Owned>) -> Vec<Owner> {
    let mut v: Vec<Owner> = owned.keys().copied().collect();
    v.sort_by_key(|(n, p)| (n.0, p.map(pseudo_name)));
    v
}

fn style_of(map: &StyleMap, (id, pseudo): Owner) -> Option<&Rc<ComputedStyle>> {
    match pseudo {
        Some(p) => map.pseudo(id, p),
        None => map.get(id),
    }
}

/// A style change event.
struct Event<'a> {
    h: &'a Host,
    doc: u32,
    source: &'a StyleSource,
}

impl Event<'_> {
    fn node(&self, owner: Owner) -> NodeRef {
        NodeRef { doc: self.doc, id: owner.0 }
    }

    fn cancel_all(&self, vm: &mut Vm, owned: Option<Owned>) {
        let Some(owned) = owned else { return };
        let transitions = owned.transitions.into_iter().filter_map(|t| t.object);
        for o in owned.animations.into_iter().map(|a| a.object).chain(transitions) {
            self.cancel(vm, o);
        }
    }

    /// Cancel animation `o`, which no longer is of its element.
    fn cancel(&self, vm: &mut Vm, o: ObjRef) {
        vm.with_roots([Value::Object(o)], |vm| {
            // (Which only fails with exceptions of promise reactions, of which there are none.)
            let _ = cancel(vm, self.h, o);
            with(vm, o, |a| {
                if let Some(c) = &mut a.css {
                    c.owned = false;
                }
                // (Its events are in the order of now.)
                a.seq = next_seq();
            });
        });
    }

    /// A new animation for `owner`, with an effect of these keyframes and timing.
    fn start(
        &self,
        vm: &mut Vm,
        owner: Owner,
        kind: Kind,
        order: u64,
        mut effect: effect::Effect,
    ) -> JsResult<ObjRef> {
        let h = self.h;
        let node = self.node(owner);
        let target = wrap(vm, h, node)?;
        effect.pseudo = owner.1.map(|p| pseudo_name(p).to_string());
        let effect = effect::new_object(vm, h, target, effect, None);
        vm.with_roots([Value::Object(effect)], |vm| {
            let timeline = default_timeline(vm, h, self.doc);
            let class = match kind {
                Kind::Animation(_) => C::CSSAnimation,
                Kind::Transition(_) => C::CSSTransition,
            };
            let o = new_animation(vm, h, None, Some(timeline), class, None)?;
            let css = Css {
                kind,
                owned: true,
                listed: false,
                pseudo: owner.1,
                order,
                stage: Stage::Idle,
                iteration: 0.0,
                elapsed: 0.0,
                overridden: Vec::new(),
            };
            with(vm, o, |a| a.css = Some(Box::new(css)));
            let target = wrap(vm, h, node)?;
            set_slot(vm, o, OWNER, target);
            set_effect(vm, h, o, Some(effect))?;
            Ok(o)
        })
    }

    // ---- animations ----

    /// CSS Animations 2 §2: element `owner` with style `style` has the animations `owned`.
    fn animations(&self, vm: &mut Vm, owner: Owner, style: &ComputedStyle, owned: &mut Owned) {
        let none = Animations::default();
        let a = style.animation.as_deref().unwrap_or(&none);
        let mut old = std::mem::take(&mut owned.animations);
        let mut wanted = Vec::new();
        // Names repeat: the last animation of a name stays that of its last mention.
        for (i, name) in a.names.iter().enumerate().rev() {
            let Some(name) = name else { continue };
            let rule = {
                let Ok(docs) = self.h.docs.try_borrow() else { continue };
                let Some(d) = docs.get(self.doc as usize) else { continue };
                self.source.stylist.keyframes(d, a.scope.map(NodeId), name).cloned()
            };
            // An element that isn't displayed only has animations that can display it.
            let displays =
                |r: &Keyframes| r.frames.iter().flat_map(|f| &f.declarations).any(|d| d.name == "display");
            let shown = style.unanimated_display != Display::None;
            let Some(rule) = rule.filter(|r| shown || displays(r)) else { continue };
            let known = old.iter().rposition(|o| o.name == *name).map(|i| old.remove(i));
            wanted.push((i, name, settings(a, i, rule), known));
        }
        for gone in old {
            self.cancel(vm, gone.object);
        }
        for (i, name, settings, known) in wanted.into_iter().rev() {
            let made = match known {
                Some(mut known) => {
                    let r = vm.with_roots([Value::Object(known.object)], |vm| {
                        self.change(vm, known.object, i as u64, &known.settings, &settings)
                    });
                    known.settings = settings;
                    r.map(|()| known)
                }
                None => self.animate(vm, owner, name, i as u64, settings),
            };
            // (Making objects doesn't run scripts that could throw.)
            owned.animations.extend(made.ok());
        }
    }

    fn animate(
        &self,
        vm: &mut Vm,
        owner: Owner,
        name: &str,
        order: u64,
        settings: Settings,
    ) -> JsResult<Named> {
        let frames = keyframes::from_css(&settings.rule, &settings.easing);
        let effect = effect::Effect::css(frames, settings.timing.clone(), settings.composite);
        let object = self.start(vm, owner, Kind::Animation(name.to_string()), order, effect)?;
        vm.with_roots([Value::Object(object)], |vm| {
            if settings.paused {
                pause(vm, self.h, object)
            } else {
                play(vm, self.h, object, true)
            }
        })?;
        Ok(Named { name: name.to_string(), object, settings })
    }

    /// Animation `o` goes by new settings, but for what scripts have set.
    fn change(&self, vm: &mut Vm, o: ObjRef, order: u64, old: &Settings, new: &Settings) -> JsResult<()> {
        let overridden = with(vm, o, |a| match &mut a.css {
            Some(c) => {
                c.order = order;
                c.overridden.clone()
            }
            None => Vec::new(),
        });
        if old == new {
            return Ok(());
        }
        let own = |what: &str| overridden.contains(&what);
        if let (false, Some(e)) = (own("effect"), effect_of(vm, o)) {
            let (from, to) = (&old.timing, &new.timing);
            let mut t = effect::timing(vm, e);
            if from.duration != to.duration && !own("duration") {
                t.duration = to.duration;
            }
            if from.delay != to.delay && !own("delay") {
                t.delay = to.delay;
            }
            if from.iterations != to.iterations && !own("iterations") {
                t.iterations = to.iterations;
            }
            if from.direction != to.direction && !own("direction") {
                t.direction = to.direction;
            }
            if from.fill != to.fill && !own("fill") {
                t.fill = to.fill;
            }
            let composite = (!own("composite")).then_some(new.composite);
            let same_frames = old.rule == new.rule && old.easing == new.easing;
            let frames =
                (!same_frames && !own("keyframes")).then(|| keyframes::from_css(&new.rule, &new.easing));
            effect::restyle(vm, self.h, e, t, frames, composite)?;
        }
        if old.paused != new.paused && !own("play") {
            if new.paused {
                pause(vm, self.h, o)?;
            } else {
                play(vm, self.h, o, false)?;
            }
        }
        Ok(())
    }

    // ---- transitions ----

    /// CSS Transitions §3 "starting of transitions" for element `owner`, whose style was `was`
    /// (None: it wasn't rendered) and is `is`.
    fn transitions(
        &self,
        vm: &mut Vm,
        owner: Owner,
        was: Option<&Rc<ComputedStyle>>,
        is: &Rc<ComputedStyle>,
        all: &StyleMap,
        owned: &mut Owned,
    ) {
        // Those that ended, or that a script canceled.
        for t in &mut owned.transitions {
            let Some(o) = t.object else { continue };
            match play_state(vm, o) {
                Play::Finished => t.object = None,
                Play::Idle => (t.object, t.end) = (None, String::new()),
                _ => {}
            }
        }
        owned.transitions.retain(|t| t.object.is_some() || !t.end.is_empty());
        let none = Transitions::default();
        let t = is.transition.as_deref().unwrap_or(&none);
        let span = |i: usize| {
            let (duration, delay) = (at(&t.durations, i).unwrap_or(0.0), at(&t.delays, i).unwrap_or(0.0));
            (duration * 1000.0, delay * 1000.0)
        };
        let starts = (0..t.properties.len()).any(|i| span(i).0 + span(i).1 > 0.0);
        if (owned.transitions.is_empty() && !starts) || was.is_some_and(|w| Rc::ptr_eq(w, is) || w == is) {
            return;
        }
        // An element that wasn't rendered can have a "starting style".
        let starting;
        let was = match was {
            Some(w) => w,
            None if starts && is.unanimated_display != Display::None => {
                match self.starting_style(owner, all).filter(|s| s.display != Display::None) {
                    Some(s) => {
                        starting = Rc::new(ComputedStyle {
                            display: is.display,
                            unanimated_display: is.unanimated_display,
                            ..s
                        });
                        &starting
                    }
                    None => return,
                }
            }
            None => return,
        };
        let (mut before, mut after) = (bb_style::transition_values(was), bb_style::transition_values(is));
        // (Whatever keeps it shown.)
        for (values, style) in [(&mut before, was), (&mut after, is)] {
            if let Some((_, v)) = values.iter_mut().find(|(n, _)| n == "display") {
                if style.unanimated_display != style.display {
                    *v = bb_style::display_value(style.unanimated_display);
                }
            }
        }
        // Properties with animations don't have transitions.
        let mut animated: HashSet<String> = HashSet::new();
        let pseudo = owner.1.map(pseudo_name);
        if let Ok(docs) = self.h.docs.try_borrow() {
            let stack = docs.get(self.doc as usize).map_or(&[][..], |d| d.effect_stack(owner.0, pseudo));
            for k in stack.iter().filter(|e| !e.transition).flat_map(|e| e.keyframes.iter()) {
                animated.extend(k.values.iter().map(|(n, _)| n.clone()));
            }
        }
        let wanted = |property: &str| {
            t.properties.iter().rposition(|p| match p {
                TransitionProperty::None => false,
                TransitionProperty::All => true,
                TransitionProperty::Named(n) if n.starts_with("--") => n == property,
                TransitionProperty::Named(n) => {
                    let n = n.to_ascii_lowercase();
                    let n = n.strip_prefix("-webkit-").unwrap_or(&n);
                    physical(n) == property || longhands(n).contains(&property)
                }
            })
        };
        let generation = styled(self.h, realm_of(self.h), |s| s.generation);
        let shown = |s: &ComputedStyle| s.unanimated_display != Display::None;
        // An element that goes from the page only does so with a transition of `display`.
        if !shown(is) {
            let i = wanted("display")
                .filter(|&i| at(&t.discrete, i) == Some(true) && span(i).0 + span(i).1 > 0.0);
            if i.is_none() {
                return;
            }
        }
        // (A custom property can come or go.)
        if !Rc::ptr_eq(&was.custom, &is.custom) {
            let names = |v: &[(String, String)]| -> HashSet<String> {
                v.iter().map(|(n, _)| n).filter(|n| n.starts_with("--")).cloned().collect()
            };
            let (old, new) = (names(&before), names(&after));
            before.extend(new.difference(&old).map(|n| (n.clone(), String::new())));
            after.extend(old.difference(&new).map(|n| (n.clone(), String::new())));
        }
        // What stays `currentcolor` doesn't change with that.
        let same: Vec<&str> = bb_style::current_colors(was);
        let same: Vec<&str> = bb_style::current_colors(is).into_iter().filter(|n| same.contains(n)).collect();
        let before: HashMap<&str, &String> = before.iter().map(|(n, v)| (n.as_str(), v)).collect();
        for (property, value) in &after {
            let index = wanted(property);
            let known = owned.transitions.iter().position(|t| t.property == *property);
            let old = before.get(property.as_str()).copied();
            if known.is_none() && (index.is_none() || old == Some(value) || same.contains(&property.as_str()))
            {
                continue;
            }
            let Some(index) = index else {
                let gone = known.map(|k| owned.transitions.remove(k));
                if let Some(o) = gone.and_then(|t| t.object) {
                    self.cancel(vm, o);
                }
                continue;
            };
            let (duration, delay) = span(index);
            let discrete = at(&t.discrete, index).unwrap_or(false);
            let easing = at(&t.easings, index).unwrap_or_default();
            let goes = duration + delay > 0.0;
            let can = |from: &ComputedStyle| discrete || bb_style::interpolates(property, from, is);
            let new = |from: String, shortening: f64, adjusted: String| Starting {
                property: property.clone(),
                from,
                to: value.clone(),
                timing: Timing {
                    delay: if delay < 0.0 { delay * shortening } else { delay },
                    duration: Some(duration * shortening),
                    fill: Fill::Backwards,
                    easing: easing.clone(),
                    ..Timing::default()
                },
                adjusted,
                shortening,
            };
            let running = known.and_then(|k| {
                let t = &owned.transitions[k];
                Some((t.object?, t.end.clone(), t.adjusted.clone(), t.shortening))
            });
            let start = match running {
                None => {
                    // A completed transition isn't done again.
                    if known.is_some_and(|k| owned.transitions[k].end == *value) {
                        continue;
                    }
                    owned.transitions.retain(|t| t.property != *property);
                    old.filter(|o| *o != value && goes && can(was) && !animated.contains(property))
                        .map(|o| new(o.clone(), 1.0, o.clone()))
                }
                Some((_, end, _, _)) if end == *value => continue,
                Some((o, end, adjusted, shortening)) => {
                    let progress = moment(vm, o).progress;
                    let running: Vec<_> = owned.transitions.iter().filter_map(|t| t.object).collect();
                    let effects: Vec<_> = running.into_iter().filter_map(|o| active_effect(vm, o)).collect();
                    let current = bb_style::with_effects(was, &effects, &self.source.env);
                    let from = bb_style::transition_values(&current)
                        .into_iter()
                        .find(|(n, _)| n == property)
                        .map_or(String::new(), |(_, v)| v);
                    owned.transitions.retain(|t| t.property != *property);
                    self.cancel(vm, o);
                    if from == *value || !goes || !can(&current) {
                        None
                    } else if adjusted == *value {
                        // "Faster reversing of interrupted transitions" (§3.1).
                        let progress = progress.unwrap_or(0.0);
                        let factor = (progress * shortening + (1.0 - shortening)).abs().clamp(0.0, 1.0);
                        Some(new(from, factor, end))
                    } else {
                        Some(new(from.clone(), 1.0, from))
                    }
                }
            };
            let Some(s) = start else { continue };
            let (end, adjusted, shortening) = (s.to.clone(), s.adjusted.clone(), s.shortening);
            let frames = keyframes::between(property, &s.from, &s.to);
            let effect = effect::Effect::css(frames, s.timing, Composite::Replace);
            let kind = Kind::Transition(property.clone());
            let made = self
                .start(vm, owner, kind, generation, effect)
                .and_then(|o| vm.with_roots([Value::Object(o)], |vm| play(vm, self.h, o, true)).map(|()| o));
            if let Ok(object) = made {
                owned.transitions.push(Transition {
                    property: s.property,
                    object: Some(object),
                    end,
                    adjusted,
                    shortening,
                });
            }
        }
        let gone = |t: &Transition| !after.iter().any(|(n, _)| *n == t.property);
        while let Some(i) = owned.transitions.iter().position(gone) {
            if let Some(o) = owned.transitions.remove(i).object {
                self.cancel(vm, o);
            }
        }
    }

    /// The style that element `owner` has transitions from when it appears (CSS Transitions 2
    /// §3.3).
    fn starting_style(&self, owner: Owner, all: &StyleMap) -> Option<ComputedStyle> {
        let docs = self.h.docs.try_borrow().ok()?;
        let d = docs.get(self.doc as usize)?;
        let root = d.document_element().and_then(|r| all.get(r));
        let size = root.map_or(16.0, |s| s.font_size);
        let initial;
        let parent = match owner.1 {
            Some(_) => Some(owner.0),
            None => d.flat_parent(owner.0),
        };
        let parent = match parent.and_then(|p| all.get(p)) {
            Some(p) => p,
            None => {
                initial = Rc::new(ComputedStyle::initial());
                &initial
            }
        };
        let pseudo = owner.1.map(pseudo_element);
        self.source.stylist.starting_style(d, owner.0, pseudo, parent, size, &self.source.env)
    }
}

/// A transition to start.
struct Starting {
    property: String,
    from: String,
    to: String,
    timing: Timing,
    adjusted: String,
    shortening: f64,
}

/// What the `i`th animation in `a` is to be.
fn settings(a: &Animations, i: usize, rule: Rc<Keyframes>) -> Settings {
    let ms = |v: f64| v * 1000.0;
    Settings {
        timing: Timing {
            delay: ms(at(&a.delays, i).unwrap_or(0.0)),
            duration: Some(ms(at(&a.durations, i).flatten().unwrap_or(0.0))),
            iterations: at(&a.iterations, i).unwrap_or(1.0),
            direction: at(&a.directions, i).and_then(Direction::parse).unwrap_or(Direction::Normal),
            fill: at(&a.fills, i).and_then(Fill::parse).unwrap_or(Fill::None),
            ..Timing::default()
        },
        paused: at(&a.play_states, i) == Some("paused"),
        composite: at(&a.compositions, i).unwrap_or_default(),
        easing: at(&a.easings, i).unwrap_or_default(),
        rule,
    }
}

/// The values that a CSS animation's keyframes have for its target `node`, as CSS: of property
/// `property`, as `declaration` sets it, or (None) the element's own.
pub(super) fn keyframe_value(
    h: &Host,
    node: NodeRef,
    pseudo: Option<&str>,
    property: &str,
    declaration: Option<&bb_css::Declaration>,
) -> Option<String> {
    let s = h.animations.borrow();
    let s = s.styled.get(&realm_of(h)).filter(|s| s.key.is_some_and(|k| k.0 == node.doc))?;
    let kinds = [PseudoKind::Before, PseudoKind::After, PseudoKind::Marker];
    let kind = pseudo.and_then(|p| kinds.into_iter().find(|k| pseudo_name(*k) == p));
    let style = style_of(s.styles.as_deref()?, (node.id, kind))?;
    let env = &s.source.as_ref()?.env;
    let with = declaration.map(|d| bb_style::with_declaration(style, d, env));
    let values = bb_style::transition_values(with.as_ref().unwrap_or(style));
    values.into_iter().find(|(n, _)| n == property).map(|(_, v)| v)
}

// ---- composite order ----

/// Bring animations in composite order (Web Animations §5.4.2, CSS Transitions 2 §3.1.2, CSS
/// Animations 2 §3.1): transitions, CSS animations, then the others.
pub(super) fn in_order(vm: &mut Vm, h: &Host, list: &mut Vec<ObjRef>) {
    let mut keys: Vec<(u8, usize, u8, u64, String, u64, ObjRef)> = Vec::with_capacity(list.len());
    // The elements, by their first places in `list`.
    let mut owners: Vec<NodeRef> = Vec::new();
    let mut known: HashMap<NodeRef, usize> = HashMap::new();
    let mut css = false;
    for &o in list.iter() {
        let owner = owner(vm, o);
        keys.push(with(vm, o, |a| match (a.css.as_deref(), owner) {
            (Some(Css { kind, order, .. }), Some((n, p))) => {
                css = true;
                let place = *known.entry(n).or_insert_with(|| {
                    owners.push(n);
                    owners.len() - 1
                });
                let pseudo = match p {
                    None => 0,
                    Some(PseudoKind::Marker) => 1,
                    Some(PseudoKind::Before) => 2,
                    Some(PseudoKind::After) => 3,
                };
                match kind {
                    Kind::Transition(p) => (0, place, pseudo, *order, p.clone(), a.seq, o),
                    Kind::Animation(_) => (1, place, pseudo, *order, String::new(), a.seq, o),
                }
            }
            _ => (2, 0, 0, 0, String::new(), a.seq, o),
        }));
    }
    if !css {
        return list.sort_by_cached_key(|o| seq(vm, *o));
    }
    // Different elements are in tree order.
    if owners.len() > 1 {
        let mut places: HashMap<NodeRef, usize> = HashMap::new();
        if let Ok(docs) = h.docs.try_borrow() {
            let known: HashSet<u32> = owners.iter().map(|n| n.doc).collect();
            for doc in known {
                let Some(d) = docs.get(doc as usize) else { continue };
                for id in d.shadow_including_descendants(Document::ROOT) {
                    let next = places.len();
                    places.insert(NodeRef { doc, id }, next);
                }
            }
        }
        for k in keys.iter_mut().filter(|k| k.0 != 2) {
            k.1 = places.get(&owners[k.1]).copied().unwrap_or(usize::MAX);
        }
    }
    keys.sort_by(|a, b| (a.0, a.1, a.2, a.3, &a.4, a.5).cmp(&(b.0, b.1, b.2, b.3, &b.4, b.5)));
    *list = keys.into_iter().map(|k| k.6).collect();
}

// ---- events ----

/// The two ends of the "active interval" that events tell of, in milliseconds of active time.
fn interval(t: &Timing) -> (f64, f64) {
    let active = t.active_duration();
    let within = |v: f64| v.min(active).max(0.0);
    (within(-t.delay), within(t.end() - t.delay))
}

/// Queue the event `ty` of animation `o`, for when it was at active time `elapsed`.
fn queue(vm: &mut Vm, h: &Host, o: ObjRef, ty: &str, elapsed: f64, at: Option<f64>) -> JsResult<()> {
    let kind = with(vm, o, |a| a.css.as_ref().map(|c| c.kind.clone()));
    let (Some(kind), Some(owner)) = (kind, owner(vm, o)) else {
        return Ok(());
    };
    let window = crate::frames::doc_window(h, owner.0.doc);
    let h = window.as_deref().unwrap_or(h);
    let (class, field, name) = match kind {
        Kind::Animation(n) => (C::AnimationEvent, "animationName", n),
        Kind::Transition(p) => (C::TransitionEvent, "propertyName", p),
    };
    let target = wrap(vm, h, owner.0)?;
    let e = crate::events::trusted_event(vm, h, class, ty, true, false);
    crate::events::uncomposed(vm, e);
    crate::events::set_field(vm, e, "animation", Value::Object(o));
    crate::events::set_field(vm, e, field, js(&name));
    crate::events::set_field(vm, e, "elapsedTime", Value::Number((elapsed * 1000.0).round() / 1e6));
    let pseudo = owner.1.map_or(String::new(), |p| format!("::{}", pseudo_name(p)));
    crate::events::set_field(vm, e, "pseudoElement", js(&pseudo));
    let time = slot(vm, o, TIMELINE)
        .as_object()
        .and_then(|t| window_of(vm, t))
        .and_then(|(w, origin)| Some(at? + origin + w.time_offset.get()));
    let queued = Queued { animation: o, target, event: e, time, realm: realm_of(h) };
    h.animations.borrow_mut().events.push(queued);
    Ok(())
}

/// The events for where animation `o` has got since the last frame (CSS Animations 2 §4.1.2,
/// CSS Transitions 2 §5.1).
pub(super) fn sample(vm: &mut Vm, h: &Host, o: ObjRef) -> JsResult<()> {
    let Some((transition, from, was)) = with(vm, o, |a| {
        a.css.as_ref().map(|c| (matches!(c.kind, Kind::Transition(_)), c.stage, c.iteration))
    }) else {
        return Ok(());
    };
    let m = moment(vm, o);
    let timing = timing_of(vm, o);
    let pending = with(vm, o, |a| a.pending.is_some());
    let to = match m.phase {
        Phase::Idle => Stage::Idle,
        _ if pending && matches!(from, Stage::Idle | Stage::Pending) => {
            if transition {
                Stage::Pending
            } else {
                Stage::Idle
            }
        }
        Phase::Before => Stage::Before,
        Phase::Active => Stage::Active,
        Phase::After => Stage::After,
    };
    let iteration = m.iteration.unwrap_or(was);
    with(vm, o, |a| {
        if let Some(c) = &mut a.css {
            (c.stage, c.iteration) = (to, iteration);
        }
    });
    let (first, last) = interval(&timing);
    let (run, start, repeat, end) = if transition {
        ("transitionrun", "transitionstart", "", "transitionend")
    } else {
        ("", "animationstart", "animationiteration", "animationend")
    };
    let waits = |s| matches!(s, Stage::Idle | Stage::Pending | Stage::Before);
    let mut events: Vec<(&str, f64)> = Vec::new();
    if transition && from == Stage::Idle && to != Stage::Idle {
        events.push((run, first));
    }
    if to == Stage::Idle && !matches!(from, Stage::Idle | Stage::After) {
        let elapsed = with(vm, o, |a| a.css.as_ref().map_or(0.0, |c| c.elapsed));
        return queue(vm, h, o, cancel_type(transition), elapsed, None);
    }
    match (from, to) {
        (f, Stage::Active) if waits(f) => events.push((start, first)),
        (f, Stage::After) if waits(f) => events.extend([(start, first), (end, last)]),
        (Stage::Active, Stage::Active) if iteration != was && !transition => {
            let boundary = if iteration > was { iteration } else { was };
            let elapsed = (boundary - timing.iteration_start) * timing.duration.unwrap_or(0.0);
            events.push((repeat, elapsed));
        }
        (Stage::Active, Stage::Before | Stage::Pending) => events.push((end, first)),
        (Stage::Active, Stage::After) => events.push((end, last)),
        (Stage::After, Stage::Active) => events.push((start, last)),
        (Stage::After, Stage::Before | Stage::Pending) => events.extend([(start, last), (end, first)]),
        _ => {}
    }
    for (ty, elapsed) in events {
        let at =
            with(vm, o, |a| a.start.filter(|_| a.rate != 0.0).map(|s| s + (timing.delay + elapsed) / a.rate));
        // (Seeking can bring what is for later.)
        let now = timeline_now(vm, o);
        let at = at.or(now).map(|t| t.min(now.unwrap_or(t)));
        queue(vm, h, o, ty, elapsed, at)?;
    }
    Ok(())
}

/// Animation `o` is being canceled: the event for that.
pub(super) fn canceled(vm: &mut Vm, h: &Host, o: ObjRef) -> JsResult<()> {
    let Some((transition, stage)) = with(vm, o, |a| {
        a.css.as_mut().map(|c| {
            let stage = std::mem::replace(&mut c.stage, Stage::Idle);
            (matches!(c.kind, Kind::Transition(_)), stage)
        })
    }) else {
        return Ok(());
    };
    if matches!(stage, Stage::Idle | Stage::After) {
        return Ok(());
    }
    let elapsed = active_time(vm, o);
    // (These go before the events of what replaces it.)
    queue(vm, h, o, cancel_type(transition), elapsed, None)
}

fn cancel_type(transition: bool) -> &'static str {
    if transition {
        "transitioncancel"
    } else {
        "animationcancel"
    }
}

/// The active time of animation `o`, as if it filled in both directions.
fn active_time(vm: &mut Vm, o: ObjRef) -> f64 {
    let timing = timing_of(vm, o);
    let local = current_time(vm, o).unwrap_or(0.0);
    (local - timing.delay).min(timing.active_duration()).max(0.0)
}

/// Animation `o` is about to get another timeline, or none, which cancels it: that event has the
/// time until now.
pub(super) fn remember(vm: &mut Vm, o: ObjRef) {
    if with(vm, o, |a| a.css.is_some()) {
        let elapsed = active_time(vm, o);
        with(vm, o, |a| {
            if let Some(c) = &mut a.css {
                c.elapsed = elapsed;
            }
        });
    }
}

/// Do what a script does to animation `o`: if that pauses or unpauses it, it is no longer up to
/// `animation-play-state` (CSS Animations 2 §4.2).
pub(super) fn playing(vm: &mut Vm, o: ObjRef, f: impl FnOnce(&mut Vm) -> JsResult<()>) -> JsResult<()> {
    let before = play_state(vm, o) == Play::Paused;
    f(vm)?;
    if (play_state(vm, o) == Play::Paused) != before {
        overrides(vm, o, &["play"]);
    }
    Ok(())
}

// ---- interfaces ----

/// A script has set something of CSS animation `o` itself.
pub(super) fn overrides(vm: &mut Vm, o: ObjRef, what: &[&'static str]) {
    with(vm, o, |a| {
        if let Some(c) = &mut a.css {
            c.overridden.extend(what);
        }
    });
}

/// CSSAnimation's `animationName` and CSSTransition's `transitionProperty`.
pub fn setup_css(vm: &mut Vm, proto: ObjRef, class: C) {
    let get = |vm: &mut Vm, c: NativeCall| {
        let (_, o) = this_animation(vm, &c)?;
        match with(vm, o, |a| a.css.as_ref().map(|c| c.kind.clone())) {
            Some(Kind::Animation(name) | Kind::Transition(name)) => Ok(js(&name)),
            None => vm.type_error("Illegal invocation"),
        }
    };
    let name = if class == C::CSSAnimation { "animationName" } else { "transitionProperty" };
    attr(vm, proto, name, get, None);
}
