//! The effect of animations on computed values (Web Animations §5.3.4 "the effect value of a
//! keyframe effect", §5.4 combining effects; interpolation as in CSS Values §9).
//!
//! An element's effect stack ([`Document::effect_stack`](bb_dom::Document::effect_stack)) is
//! applied between its normal and its important declarations (transitions: above them), in the stages the cascade
//! computes values in: custom properties, those others depend on (font size, color), the rest.
//! Values are combined as computed values, so only properties that [`ComputedStyle`] holds can
//! animate.

use std::collections::BTreeSet;
use std::rc::Rc;

use bb_css::calc::Calc;
use bb_css::{Declaration, Rgba};
use bb_dom::{ActiveEffect, Composite, Keyframe};

use crate::cascade::{apply_decl, custom_keyword, StyleEnv};
use crate::computed::*;
use crate::properties::{contains_var, copy_property, is_early, substitute_vars, Ctx, SIDES};
use crate::rollback::{back, Back};

/// Which properties to apply.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Stage {
    Custom,
    Early,
    Rest,
}

impl Stage {
    fn of(name: &str) -> Stage {
        if name.starts_with("--") {
            Stage::Custom
        } else if is_early(name) {
            Stage::Early
        } else {
            Stage::Rest
        }
    }
}

/// Whether the effects of `stack` only set properties that no other declarations of the element go
/// by: not `font-size`, `color`, or what `display` and `overflow` compute by.
pub(crate) fn is_separate(stack: &[ActiveEffect]) -> bool {
    let frames = stack.iter().flat_map(|e| e.keyframes.iter());
    // (Nor what other declarations there are.)
    if frames.clone().any(|k| k.values.iter().any(|(_, d)| back(&d.value).is_some())) {
        return false;
    }
    let mut names = frames.flat_map(|k| k.values.iter().map(|(n, _)| n).chain(&k.neutral));
    names.all(|n| {
        let linked = ["display", "position", "float", "overflow-x", "overflow-y"].contains(&n.as_str());
        !linked && !n.starts_with("--") && !is_early(n)
    })
}

/// Sets a property of a style to what a keyword in a keyframe that rolls back the cascade makes it.
pub(crate) type GoBack<'a> = &'a dyn Fn(&mut ComputedStyle, &str, Back);

/// Apply what effects of the stack `stack` do to the properties that `wanted` picks to `style`.
pub(crate) fn apply(
    style: &mut ComputedStyle,
    stack: &[ActiveEffect],
    stage: Stage,
    wanted: &dyn Fn(&ActiveEffect, &str) -> bool,
    go_back: GoBack,
    ctx: &Ctx,
) {
    let mut done: BTreeSet<&str> = BTreeSet::new();
    for e in stack {
        let names: BTreeSet<&str> = e
            .keyframes
            .iter()
            .flat_map(|k| k.values.iter().map(|(n, _)| n).chain(&k.neutral).map(String::as_str))
            .filter(|n| Stage::of(n) == stage && wanted(e, n))
            .collect();
        for name in names {
            let frames = Frames::of(&e.keyframes, name);
            let Some((from, to, distance)) = frames.interval(e.progress, e.before) else { continue };
            if stage == Stage::Custom {
                let frame = if distance < 0.5 { from } else { to };
                if let Some(d) = frame.value {
                    set_custom(style, name, d);
                }
                continue;
            }
            let a = frames.value(from, name, style, e.accumulations, go_back, ctx);
            if from.offset == to.offset {
                copy_property(name, style, &a);
            } else {
                let b = frames.value(to, name, style, e.accumulations, go_back, ctx);
                combine(name, style, &a, &b, Op::Mix(distance));
            }
            done.insert(name);
        }
    }
    for name in done {
        clamp(name, style);
    }
}

fn set_custom(style: &mut ComputedStyle, name: &str, d: &Declaration) {
    let value =
        if contains_var(&d.value) { substitute_vars(&d.value, style, 0) } else { Some(d.value.clone()) };
    // (What it would inherit isn't known here.)
    if value.as_deref().and_then(custom_keyword).is_some_and(|k| k != "initial") {
        return;
    }
    let custom = Rc::make_mut(&mut style.custom);
    custom.retain(|(k, _)| k != name);
    if let Some(v) = value.filter(|v| custom_keyword(v).is_none()) {
        custom.push((name.to_string(), Rc::new(v)));
    }
}

/// A "property-specific keyframe".
#[derive(Clone, Copy)]
struct Frame<'a> {
    offset: f64,
    /// None at an end that has no keyframe.
    keyframe: Option<&'a Keyframe>,
    /// None for the value under the effect.
    value: Option<&'a Declaration>,
}

struct Frames<'a>(Vec<Frame<'a>>);

impl<'a> Frames<'a> {
    fn of(keyframes: &'a [Keyframe], name: &str) -> Frames<'a> {
        let neutral = |offset| Frame { offset, keyframe: None, value: None };
        let mut v: Vec<Frame> = keyframes
            .iter()
            .filter_map(|k| {
                let value = k.values.iter().find(|(n, _)| n == name).map(|(_, d)| &**d);
                (value.is_some() || k.neutral.iter().any(|n| n == name)).then_some(Frame {
                    offset: k.offset,
                    keyframe: Some(k),
                    value,
                })
            })
            .collect();
        if !v.iter().any(|f| f.offset == 0.0) {
            v.insert(0, neutral(0.0));
        }
        if !v.iter().any(|f| f.offset == 1.0) {
            v.push(neutral(1.0));
        }
        Frames(v)
    }

    /// The "interval endpoints" for iteration progress `p`, and the "transformed distance"
    /// from the one to the other.
    fn interval(&self, p: f64, before: bool) -> Option<(Frame<'a>, Frame<'a>, f64)> {
        let v = &self.0;
        let several = |at: f64| v.iter().filter(|f| f.offset == at).count() > 1;
        if p < 0.0 && several(0.0) {
            return v.first().map(|f| (*f, *f, 0.0));
        }
        if p >= 1.0 && several(1.0) {
            return v.last().map(|f| (*f, *f, 0.0));
        }
        let start = v
            .iter()
            .rposition(|f| f.offset <= p && f.offset < 1.0)
            .or_else(|| v.iter().rposition(|f| f.offset == 0.0))?;
        let (from, to) = (v[start], *v.get(start + 1)?);
        let distance = (p - from.offset) / (to.offset - from.offset);
        Some((from, to, from.keyframe.map_or(distance, |k| k.easing.at(distance, before))))
    }

    /// The value of `name` at keyframe `f` over the value in `under`, in a style.
    fn value(
        &self,
        f: Frame,
        name: &str,
        under: &ComputedStyle,
        repeats: f64,
        go_back: GoBack,
        ctx: &Ctx,
    ) -> ComputedStyle {
        let (Some(k), Some(d)) = (f.keyframe, f.value) else { return under.clone() };
        let set = |d: &Declaration| {
            let mut s = under.clone();
            match back(&d.value) {
                Some(by) => go_back(&mut s, name, by),
                None => {
                    apply_decl(&mut s, d, ctx);
                }
            }
            s
        };
        let mut v = set(d);
        // "Iteration composite operation": the last value once more for each iteration.
        if repeats > 0.0 {
            if let Some(last) = self.0.last().and_then(|l| l.value).map(set) {
                let own = v.clone();
                combine(name, &mut v, &last, &own, Op::Repeat(repeats));
            }
        }
        if k.composite != Composite::Replace {
            let own = v.clone();
            let op = if k.composite == Composite::Add { Op::Add } else { Op::Repeat(1.0) };
            combine(name, &mut v, under, &own, op);
        }
        v
    }
}

/// How two values make one.
#[derive(Clone, Copy)]
pub(crate) enum Op {
    /// Interpolation, so far from the first to the second.
    Mix(f64),
    /// The second added to the first.
    Add,
    /// The second accumulated onto so many times the first.
    Repeat(f64),
}

impl Op {
    /// How much each value counts.
    pub(crate) fn weights(self) -> (f64, f64) {
        match self {
            Op::Mix(p) => (1.0 - p, p),
            Op::Add => (1.0, 1.0),
            Op::Repeat(n) => (n, 1.0),
        }
    }

    /// The result for values that don't combine is one of them: is it the second?
    pub(crate) fn second(self) -> bool {
        !matches!(self, Op::Mix(p) if p < 0.5)
    }

    pub(crate) fn num(self, a: f32, b: f32) -> f32 {
        let (wa, wb) = self.weights();
        (f64::from(a) * wa + f64::from(b) * wb) as f32
    }

    fn int(self, a: i32, b: i32) -> i32 {
        let (wa, wb) = self.weights();
        // Halfway between two integers is the one towards positive infinity.
        // (Progress isn't exact.)
        (f64::from(a) * wa + f64::from(b) * wb + 0.5 + 1e-4).floor() as i32
    }

    pub(crate) fn lp(self, a: &LP, b: &LP) -> LP {
        if let (Some(x), Some(y)) = (a.parts(), b.parts()) {
            let sum = |x: Option<f32>, y: Option<f32>| match (x, y) {
                (None, None) => None,
                _ => Some(self.num(x.unwrap_or(0.0), y.unwrap_or(0.0))),
            };
            return LP::from_parts(sum(x.0, y.0), sum(x.1, y.1));
        }
        let (wa, wb) = self.weights();
        let part = |v: &LP, w: f64| Box::new(Calc::Mul(Box::new(v.calc()), Box::new(Calc::Number(w as f32))));
        LP::Calc(Rc::new(Calc::Add(part(a, wa), part(b, wb))))
    }

    fn lpa(self, a: &LPA, b: &LPA) -> Option<LPA> {
        match (a, b) {
            (LPA::LP(a), LPA::LP(b)) => Some(LPA::LP(self.lp(a, b))),
            _ => None,
        }
    }

    /// Colors combine with premultiplied alpha (CSS Color 4 §12.3).
    fn color(self, a: Rgba, b: Rgba) -> Rgba {
        let (wa, wb) = self.weights();
        let alpha = |c: Rgba| f64::from(c.a) / 255.0;
        let sum = alpha(a) * wa + alpha(b) * wb;
        let out = sum.clamp(0.0, 1.0);
        if out == 0.0 {
            return Rgba::TRANSPARENT;
        }
        let channel = |x: u8, y: u8| {
            let v = f64::from(x) * alpha(a) * wa + f64::from(y) * alpha(b) * wb;
            (v / out).round().clamp(0.0, 255.0) as u8
        };
        Rgba {
            r: channel(a.r, b.r),
            g: channel(a.g, b.g),
            b: channel(a.b, b.b),
            a: (out * 255.0).round() as u8,
        }
    }

    /// Shadow lists: one shorter than the other goes on with transparent shadows, and an inner
    /// shadow doesn't become an outer one (CSS Backgrounds §6.1).
    fn shadows(self, a: &[Shadow], b: &[Shadow]) -> Option<Vec<Shadow>> {
        if matches!(self, Op::Add) {
            return Some(a.iter().chain(b).cloned().collect());
        }
        let nothing =
            |inset| Shadow { x: 0.0, y: 0.0, blur: 0.0, spread: 0.0, color: Rgba::TRANSPARENT, inset };
        (0..a.len().max(b.len()))
            .map(|i| {
                let x = a.get(i).cloned().unwrap_or_else(|| nothing(b[i].inset));
                let y = b.get(i).cloned().unwrap_or_else(|| nothing(x.inset));
                (x.inset == y.inset).then(|| Shadow {
                    x: self.num(x.x, y.x),
                    y: self.num(x.y, y.y),
                    blur: self.num(x.blur, y.blur).max(0.0),
                    spread: self.num(x.spread, y.spread),
                    color: self.color(x.color, y.color),
                    inset: x.inset,
                })
            })
            .collect()
    }
}

/// Set property `name` of `dst` to its values in `a` and `b` combined, or one of the two if
/// they don't combine (a "discrete" animation). Returns whether they do.
fn combine(name: &str, dst: &mut ComputedStyle, a: &ComputedStyle, b: &ComputedStyle, op: Op) -> bool {
    copy_property(name, dst, if op.second() { b } else { a });
    macro_rules! each {
        ($how:ident: $($f:tt)+) => {{
            dst.$($f)+ = op.$how(a.$($f)+, b.$($f)+);
            true
        }};
    }
    macro_rules! some {
        ($how:ident: $($f:tt)+) => {
            match op.$how(&a.$($f)+, &b.$($f)+) {
                Some(v) => {
                    dst.$($f)+ = v;
                    true
                }
                None => false,
            }
        };
    }
    match name {
        "color" => each!(color: color),
        "background-color" => {
            dst.set_current(4, false);
            each!(color: background_color)
        }
        "outline-color" | "text-decoration-color" => {
            // (`currentcolor` is the color computed before these.)
            let of = |s: &ComputedStyle| {
                if name == "outline-color" { s.outline_color } else { s.text_decoration_color }
                    .unwrap_or(s.color)
            };
            let c = Some(op.color(of(a), of(b)));
            if name == "outline-color" {
                dst.outline_color = c;
            } else {
                dst.text_decoration_color = c;
            }
            true
        }
        "opacity" => each!(num: opacity),
        "font-size" => each!(num: font_size),
        "font-weight" => {
            dst.font_weight =
                op.num(a.font_weight.into(), b.font_weight.into()).round().clamp(1.0, 1000.0) as u16;
            true
        }
        "line-height" => match (a.line_height, b.line_height) {
            (LineHeight::Number(x), LineHeight::Number(y)) => {
                dst.line_height = LineHeight::Number(op.num(x, y));
                true
            }
            (LineHeight::Px(x), LineHeight::Px(y)) => {
                dst.line_height = LineHeight::Px(op.num(x, y));
                true
            }
            _ => false,
        },
        "letter-spacing" => each!(num: letter_spacing),
        "word-spacing" => each!(num: word_spacing),
        "text-indent" => {
            dst.text_indent = op.lp(&a.text_indent, &b.text_indent);
            true
        }
        "border-spacing" => {
            each!(num: border_spacing.0);
            each!(num: border_spacing.1)
        }
        "width" => some!(lpa: width),
        "height" => some!(lpa: height),
        "min-width" => some!(lpa: min_width),
        "min-height" => some!(lpa: min_height),
        "max-width" | "max-height" => {
            let of =
                |s: &ComputedStyle| if name == "max-width" { &s.max_width } else { &s.max_height }.clone();
            let (Some(x), Some(y)) = (of(a), of(b)) else { return false };
            let v = Some(op.lp(&x, &y));
            if name == "max-width" {
                dst.max_width = v;
            } else {
                dst.max_height = v;
            }
            true
        }
        "top" => some!(lpa: top),
        "right" => some!(lpa: right),
        "bottom" => some!(lpa: bottom),
        "left" => some!(lpa: left),
        "flex-basis" if a.basis_is_content || b.basis_is_content => false,
        "flex-basis" => some!(lpa: flex_basis),
        "flex-grow" => each!(num: flex_grow),
        "flex-shrink" => each!(num: flex_shrink),
        "row-gap" => some!(lpa: row_gap),
        "column-gap" => some!(lpa: column_gap),
        name if bb_css::grid::property(name).is_some() => crate::grid::combine(name, dst, a, b, op),
        "order" => each!(int: order),
        "aspect-ratio" => {
            let Some(v) = bb_css::ratio::AspectRatio::mix(&a.aspect_ratio, &b.aspect_ratio, op.weights())
            else {
                return false;
            };
            dst.aspect_ratio = v;
            true
        }
        "z-index" => {
            let (Some(x), Some(y)) = (a.z_index, b.z_index) else { return false };
            dst.z_index = Some(op.int(x, y));
            true
        }
        "outline-width" => each!(num: outline_width),
        "box-shadow" => some!(shadows: box_shadow),
        "vertical-align" => {
            let (VerticalAlign::Length(x), VerticalAlign::Length(y)) = (&a.vertical_align, &b.vertical_align)
            else {
                return false;
            };
            dst.vertical_align = VerticalAlign::Length(op.lp(x, y));
            true
        }
        name if bb_css::transform::property(name).is_some() => crate::transform::combine(name, dst, a, b, op),
        "background-position-x" | "background-position-y" | "background-size" => {
            // (Without layers, there is one that doesn't show.)
            let layer = |s: &ComputedStyle, i| s.background.get(i).or(s.background.first()).cloned();
            if dst.background.is_empty() {
                dst.background.push(BgLayer::default());
            }
            let mut all = true;
            for (i, d) in dst.background.iter_mut().enumerate() {
                let (x, y) = (layer(a, i).unwrap_or_default(), layer(b, i).unwrap_or_default());
                match name {
                    "background-position-x" => d.pos_x = op.lp(&x.pos_x, &y.pos_x),
                    "background-position-y" => d.pos_y = op.lp(&x.pos_y, &y.pos_y),
                    _ => {
                        let size = match (&x.size, &y.size) {
                            (BgSize::Auto(xw, xh), BgSize::Auto(yw, yh)) => op
                                .lpa(xw, yw)
                                .and_then(|w| Some(BgSize::Auto(w, op.lpa(xh, yh)?)))
                                .or_else(|| (x.size == y.size).then(|| x.size.clone())),
                            _ => (x.size == y.size).then(|| x.size.clone()),
                        };
                        match size {
                            Some(s) => d.size = s,
                            None => all = false,
                        }
                    }
                }
            }
            all
        }
        // CSS Display 4 §2.10, CSS 2 §11.2: shown all the while something is shown at one end.
        "visibility" | "display" => {
            let shows = |s: &ComputedStyle| {
                if name == "display" {
                    s.display != Display::None
                } else {
                    s.visibility == Visibility::Visible
                }
            };
            if let Op::Mix(p) = op {
                if shows(a) != shows(b) {
                    let first = if p <= 0.0 { true } else { p < 1.0 && shows(a) };
                    copy_property(name, dst, if first { a } else { b });
                }
            }
            shows(a) != shows(b)
        }
        _ => {
            for (i, side) in SIDES.iter().enumerate() {
                if let Some(rest) = name.strip_prefix("border-").and_then(|r| r.strip_prefix(side)) {
                    return match rest {
                        "-width" => each!(num: border_width[i]),
                        "-color" => {
                            dst.set_current(i, false);
                            each!(color: border_color[i])
                        }
                        _ => break,
                    };
                } else if name.strip_prefix("margin-") == Some(side) {
                    return some!(lpa: margin[i]);
                } else if name.strip_prefix("padding-") == Some(side) {
                    dst.padding[i] = op.lp(&a.padding[i], &b.padding[i]);
                    return true;
                }
            }
            if let Some(i) = corner(name) {
                dst.border_radius[i] = op.lp(&a.border_radius[i], &b.border_radius[i]);
                return true;
            }
            false
        }
    }
}

/// Whether a transition of property `name` from its value in `a` to that in `b` isn't "discrete"
/// (CSS Transitions §3: "can be interpolated"). `display` only counts as shown or not when it is
/// allowed to at all.
pub fn interpolates(name: &str, a: &ComputedStyle, b: &ComputedStyle) -> bool {
    name != "display" && !name.starts_with("--") && combine(name, &mut a.clone(), a, b, Op::Mix(0.5))
}

/// `style` with nothing around it but the environment.
fn alone<T>(env: &StyleEnv, f: impl FnOnce(&Ctx) -> T) -> T {
    let parent = ComputedStyle::initial();
    f(&Ctx {
        parent: &parent,
        root_font_size: parent.font_size,
        viewport: env.viewport,
        prefers_dark: env.prefers_dark,
        quirks: false,
    })
}

/// `style` with what `effects` do to it, whose keyframes have computed values.
pub fn with_effects(style: &ComputedStyle, effects: &[ActiveEffect], env: &StyleEnv) -> ComputedStyle {
    let mut s = style.clone();
    alone(env, |ctx| {
        for stage in [Stage::Custom, Stage::Early, Stage::Rest] {
            apply(&mut s, effects, stage, &|_, _| true, &|_, _, _| {}, ctx);
        }
    });
    s.settle_colors();
    s
}

/// `style` with a declaration applied.
pub fn with_declaration(style: &ComputedStyle, d: &Declaration, env: &StyleEnv) -> ComputedStyle {
    let mut s = style.clone();
    if d.name.starts_with("--") {
        set_custom(&mut s, &d.name, d);
    } else {
        alone(env, |ctx| apply_decl(&mut s, d, ctx));
        s.settle_colors();
    }
    s
}

/// The properties that can have transitions, with their values as CSS: the longhands that
/// computed styles hold, and custom properties.
pub fn transition_values(s: &ComputedStyle) -> Vec<(String, String)> {
    // (`min-width: auto` stays what it is for them.)
    let mut v = css_values(s, &crate::transform::Used { automatic: true, ..Default::default() });
    // (Shorthands, and what isn't animatable.)
    v.retain(|(n, _)| {
        !matches!(n.as_str(), "overflow" | "background-position" | "direction")
            && bb_css::motion::property(n).is_none()
            && !bb_css::checked::SHORTHANDS.contains(&n.as_str())
    });
    // (As functions, which `getComputedStyle` doesn't tell.)
    if let Some((_, value)) = v.iter_mut().find(|(n, _)| n == "transform") {
        *value = computed_transform(s);
    }
    v
}

/// The computed value of `transform`: a list of functions.
pub fn computed_transform(s: &ComputedStyle) -> String {
    let functions = s.transforms.as_ref().map(|t| &t.functions[..]).unwrap_or_default();
    bb_css::transform::list_text(functions, &crate::computed::lp)
}

/// The corner that `border-…-radius` property `name` is of.
pub(crate) fn corner(name: &str) -> Option<usize> {
    let corners = [
        "border-top-left-radius",
        "border-top-right-radius",
        "border-bottom-right-radius",
        "border-bottom-left-radius",
    ];
    corners.iter().position(|c| *c == name)
}

/// Bring an animated value back into the property's range: easing functions and additions can
/// lead beyond it.
fn clamp(name: &str, s: &mut ComputedStyle) {
    let positive = |v: &mut LP| match v {
        LP::Px(x) | LP::Pct(x) => *x = x.max(0.0),
        LP::Calc(_) => {}
    };
    let positive_or_auto = |v: &mut LPA| {
        if let LPA::LP(v) = v {
            positive(v);
        }
    };
    match name {
        "opacity" => s.opacity = s.opacity.clamp(0.0, 1.0),
        "font-size" => s.font_size = s.font_size.max(0.0),
        "line-height" => {
            if let LineHeight::Number(v) | LineHeight::Px(v) = &mut s.line_height {
                *v = v.max(0.0);
            }
        }
        "border-spacing" => s.border_spacing = (s.border_spacing.0.max(0.0), s.border_spacing.1.max(0.0)),
        "width" => positive_or_auto(&mut s.width),
        "height" => positive_or_auto(&mut s.height),
        "min-width" => positive_or_auto(&mut s.min_width),
        "min-height" => positive_or_auto(&mut s.min_height),
        "flex-basis" => positive_or_auto(&mut s.flex_basis),
        "max-width" => s.max_width.iter_mut().for_each(positive),
        "max-height" => s.max_height.iter_mut().for_each(positive),
        "flex-grow" => s.flex_grow = s.flex_grow.max(0.0),
        "flex-shrink" => s.flex_shrink = s.flex_shrink.max(0.0),
        "row-gap" => positive_or_auto(&mut s.row_gap),
        "column-gap" => positive_or_auto(&mut s.column_gap),
        "outline-width" => s.outline_width = s.outline_width.max(0.0),
        "background-size" => {
            for layer in &mut s.background {
                if let BgSize::Auto(w, h) = &mut layer.size {
                    positive_or_auto(w);
                    positive_or_auto(h);
                }
            }
        }
        _ => {
            for (i, side) in SIDES.iter().enumerate() {
                if name.strip_prefix("padding-") == Some(side) {
                    positive(&mut s.padding[i]);
                } else if name.strip_prefix("border-").and_then(|r| r.strip_prefix(side)) == Some("-width") {
                    s.border_width[i] = s.border_width[i].max(0.0);
                }
            }
            if let Some(i) = corner(name) {
                positive(&mut s.border_radius[i]);
            }
        }
    }
}
