//! Keyframes as scripts give them (Web Animations §6.6.3 "processing a keyframes argument") and
//! get them back.

use std::collections::BTreeMap;
use std::rc::Rc;

use bb_css::easing::Easing;
use bb_css::shorthands::{longhands, physical};
use bb_css::Declaration;
use bb_dom::Composite;
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};

use crate::host::*;
use crate::idl::json_field;

/// A processed keyframe.
#[derive(Debug, Clone)]
pub struct Frame {
    pub offset: Option<f64>,
    pub computed: f64,
    pub easing: Easing,
    /// None is "auto": the effect's.
    pub composite: Option<Composite>,
    /// By the name of the IDL attribute, in the order they are applied: what isn't valid is
    /// left out.
    pub values: BTreeMap<String, Rc<Declaration>>,
}

pub fn composite_name(c: Option<Composite>) -> &'static str {
    match c {
        None => "auto",
        Some(Composite::Replace) => "replace",
        Some(Composite::Add) => "add",
        Some(Composite::Accumulate) => "accumulate",
    }
}

/// CompositeOperation, from a string.
pub fn composite(vm: &mut Vm, v: &Value) -> JsResult<Composite> {
    match composite_or_auto(vm, v)? {
        Some(c) => Ok(c),
        None => vm.type_error("'auto' is not a valid composite operation here"),
    }
}

/// CompositeOperationOrAuto.
fn composite_or_auto(vm: &mut Vm, v: &Value) -> JsResult<Option<Composite>> {
    Ok(match rstr(vm, v)?.as_str() {
        "auto" => None,
        "replace" => Some(Composite::Replace),
        "add" => Some(Composite::Add),
        "accumulate" => Some(Composite::Accumulate),
        s => return vm.type_error(&format!("'{s}' is not a composite operation")),
    })
}

/// An offset: `double?`, or a string that is a number or percentage.
fn offset(vm: &mut Vm, v: &Value) -> JsResult<Option<f64>> {
    use bb_css::{Cv, Token};
    if v.is_nullish() {
        return Ok(None);
    }
    if let Value::String(_) = v {
        let text = rstr(vm, v)?;
        let cvs = bb_css::parse_component_values(&text);
        let found = match cvs.iter().filter(|c| !c.is_ws()).collect::<Vec<_>>().as_slice() {
            [Cv::Token(Token::Number { value, .. })] => value.to_string().parse().ok(),
            [Cv::Token(Token::Percentage(p))] => p.to_string().parse::<f64>().ok().map(|p| p / 100.0),
            [Cv::Function(f, args)] => {
                bb_css::calc::parse_math_function(f, args).and_then(|c| c.eval_number()).map(f64::from)
            }
            _ => None,
        };
        return match found {
            Some(n) => Ok(Some(n)),
            None => vm.type_error("the offset is not a number"),
        };
    }
    let n = vm.to_number(v)?;
    if !n.is_finite() {
        return vm.type_error("the offset must be a finite number");
    }
    Ok(Some(n))
}

/// `(T or sequence<T>)`: its items, and whether it was one value.
fn list(vm: &mut Vm, v: &Value) -> JsResult<Vec<Value>> {
    if let Value::Object(_) = v {
        let key = PropKey::Sym(vm.realm.sym_iterator.clone());
        if vm.get_method(v, &key)?.is_some() {
            return sequence(vm, v);
        }
    }
    Ok(vec![v.clone()])
}

/// The property that a keyframe's member `name` stands for (§6.6.3 "IDL attribute name to
/// animation property name"), if it can be animated.
fn property_of(name: &str) -> Option<String> {
    if name.starts_with("--") {
        return Some(name.to_string());
    }
    let property = match name {
        "cssFloat" => "float".to_string(),
        "cssOffset" => "offset".to_string(),
        "float" | "offset" => return None,
        _ => crate::css::property_of_attribute(name)?,
    };
    // Not animatable (CSS Animations §3, CSS Transitions §2, CSS Writing Modes, …).
    let fixed = property.starts_with("animation")
        || property.starts_with("transition")
        || matches!(
            property.as_str(),
            "all" | "contain" | "direction" | "unicode-bidi" | "will-change" | "writing-mode"
        );
    (!fixed).then_some(property)
}

/// What "process a keyframe-like object" reads: the members as they are, and each property's
/// values.
struct Raw {
    composite: Value,
    easing: Value,
    offset: Value,
    properties: Vec<(String, Vec<String>)>,
}

fn keyframe_like(vm: &mut Vm, v: &Value, lists: bool) -> JsResult<Raw> {
    // The dictionary's members, in lexicographical order, are converted first.
    let mut raw = Raw {
        composite: Value::Undefined,
        easing: Value::Undefined,
        offset: Value::Undefined,
        properties: Vec::new(),
    };
    raw.composite = dict_get(vm, v, "composite")?;
    raw.easing = dict_get(vm, v, "easing")?;
    raw.offset = dict_get(vm, v, "offset")?;
    let Value::Object(o) = v else { return Ok(raw) };
    let mut names: Vec<(String, String)> = Vec::new();
    for k in vm.own_property_keys(*o)? {
        let PropKey::Str(s) = &k else { continue };
        let name = bb_js::vm::value::to_rust(s);
        let Some(property) = property_of(&name) else { continue };
        if vm.get_own_property(*o, &k)?.is_some_and(|d| d.enumerable == Some(true)) {
            names.push((name, property));
        }
    }
    names.sort();
    for (name, _) in names {
        let v = vm.get(*o, &PropKey::named(&name))?;
        let values = if lists { list(vm, &v)? } else { vec![v] };
        let values = values.iter().map(|v| rstr(vm, v)).collect::<JsResult<Vec<String>>>()?;
        raw.properties.push((name, values));
    }
    Ok(raw)
}

/// A property's value as a declaration, if it parses.
fn declaration(attribute: &str, value: &str) -> Option<Rc<Declaration>> {
    let property = property_of(attribute)?;
    let parsed = bb_css::parse_declaration_list(&format!("{property}: {value}"));
    let [d] = parsed.as_slice() else { return None };
    (d.name == property
        && !d.important
        && (!d.value.is_empty() || property.starts_with("--"))
        && bb_style::properties::accepts(&property, &d.value))
    .then(|| Rc::new(d.clone()))
}

/// §6.6.3 "compute missing keyframe offsets".
fn compute_offsets(frames: &mut [Frame]) {
    let n = frames.len();
    let mut known: Vec<Option<f64>> = frames.iter().map(|f| f.offset).collect();
    if let Some(last) = known.last_mut() {
        last.get_or_insert(1.0);
    }
    if n > 1 {
        known[0].get_or_insert(0.0);
    }
    let mut i = 0;
    while i < n {
        let Some(from) = known[i] else { break };
        let Some(next) = (i + 1..n).find(|&j| known[j].is_some()) else { break };
        let to = known[next].unwrap_or(1.0);
        for (step, k) in known[i + 1..next].iter_mut().enumerate() {
            *k = Some(from + (to - from) * (step + 1) as f64 / (next - i) as f64);
        }
        i = next;
    }
    for (f, k) in frames.iter_mut().zip(known) {
        f.computed = k.unwrap_or(0.0);
    }
}

/// §6.6.3 "process a keyframes argument".
pub fn process(vm: &mut Vm, arg: &Value) -> JsResult<Vec<Frame>> {
    match arg {
        Value::Null | Value::Undefined => return Ok(Vec::new()),
        Value::Object(_) => {}
        _ => return vm.type_error("the keyframes must be an object"),
    }
    let frame = || Frame {
        offset: None,
        computed: 0.0,
        easing: Easing::Linear,
        composite: None,
        values: BTreeMap::new(),
    };
    let key = PropKey::Sym(vm.realm.sym_iterator.clone());
    let mut frames: Vec<Frame> = Vec::new();
    // Easings are parsed last.
    let mut easings: Vec<String> = Vec::new();
    if vm.get_method(arg, &key)?.is_some() {
        let it = vm.get_iterator(arg)?;
        while let Some(item) = vm.iter_step(it)? {
            if !matches!(item, Value::Object(_) | Value::Null | Value::Undefined) {
                return vm.type_error("a keyframe must be an object");
            }
            let raw = keyframe_like(vm, &item, false)?;
            let mut f = frame();
            if !raw.composite.is_undefined() {
                f.composite = composite_or_auto(vm, &raw.composite)?;
            }
            easings.push(match &raw.easing {
                Value::Undefined => "linear".to_string(),
                v => rstr(vm, v)?,
            });
            f.offset = offset(vm, &raw.offset)?;
            for (name, values) in raw.properties {
                if let Some(d) = values.first().and_then(|v| declaration(&name, v)) {
                    f.values.insert(name, d);
                }
            }
            frames.push(f);
        }
    } else {
        let raw = keyframe_like(vm, arg, true)?;
        let mut composites = Vec::new();
        if !raw.composite.is_undefined() {
            for v in list(vm, &raw.composite)? {
                composites.push(composite_or_auto(vm, &v)?);
            }
        }
        if !raw.easing.is_undefined() {
            for v in list(vm, &raw.easing)? {
                easings.push(rstr(vm, &v)?);
            }
        }
        let mut offsets = Vec::new();
        if !raw.offset.is_undefined() {
            for v in list(vm, &raw.offset)? {
                offsets.push(offset(vm, &v)?);
            }
        }
        // Each property has keyframes of its own, and those at the same place become one.
        for (name, values) in raw.properties {
            let mut own: Vec<Frame> = values
                .iter()
                .map(|v| {
                    let mut f = frame();
                    f.values.extend(declaration(&name, v).map(|d| (name.clone(), d)));
                    f
                })
                .collect();
            compute_offsets(&mut own);
            frames.extend(own);
        }
        frames.sort_by(|a, b| a.computed.total_cmp(&b.computed));
        frames.dedup_by(|b, a| {
            let same = a.computed == b.computed;
            if same {
                a.values.append(&mut b.values);
            }
            same
        });
        for (f, o) in frames.iter_mut().zip(&offsets) {
            f.offset = *o;
        }
        if !composites.is_empty() {
            for (i, f) in frames.iter_mut().enumerate() {
                f.composite = composites[i % composites.len()];
            }
        }
        if easings.is_empty() {
            easings.push("linear".to_string());
        }
    }
    let mut last = 0.0;
    for o in frames.iter().filter_map(|f| f.offset) {
        if o < last || !(0.0..=1.0).contains(&o) {
            return vm.type_error("the offsets must be in order and between 0 and 1");
        }
        last = o;
    }
    let mut parsed = Vec::new();
    for e in &easings {
        parsed.push(easing(vm, e)?);
    }
    for (i, f) in frames.iter_mut().enumerate() {
        f.easing = parsed[i % parsed.len()].clone();
    }
    compute_offsets(&mut frames);
    Ok(frames)
}

/// An easing function, or a TypeError.
pub fn easing(vm: &mut Vm, text: &str) -> JsResult<Easing> {
    match Easing::parse(text) {
        Some(e) => Ok(e),
        None => vm.type_error(&format!("'{text}' is not an easing function")),
    }
}

/// `getKeyframes()`: the frames as objects.
pub fn to_objects(vm: &mut Vm, frames: &[Frame]) -> JsResult<Value> {
    let mut out: Vec<Value> = Vec::new();
    for f in frames {
        let o = vm.new_object();
        out.push(Value::Object(o));
        json_field(vm, o, "offset", f.offset.map_or(Value::Null, Value::Number))?;
        json_field(vm, o, "computedOffset", Value::Number(f.computed))?;
        json_field(vm, o, "easing", js(&f.easing.to_string()))?;
        json_field(vm, o, "composite", js(composite_name(f.composite)))?;
        for (name, d) in &f.values {
            json_field(vm, o, name, js(&bb_css::parser::serialize_cvs(&d.value)))?;
        }
    }
    Ok(Value::Object(vm.new_array(out)))
}

/// The keyframes for the cascade: longhands, with `default` for "auto" composite operations.
/// Where declarations of a keyframe set the same longhand, the one of the shorthand with the
/// fewest longhands (a longhand itself, before all) counts, then the one whose attribute's name
/// comes last (§5.3.3 "calculating computed keyframes").
pub fn computed(frames: &[Frame], default: Composite) -> Vec<bb_dom::Keyframe> {
    frames
        .iter()
        .map(|f| {
            let mut values: BTreeMap<String, (usize, &Rc<Declaration>)> = BTreeMap::new();
            for d in f.values.values() {
                let longs = longhands(&d.name);
                let one = [physical(&d.name)];
                for name in if longs.is_empty() { &one[..] } else { longs } {
                    let slot = values.entry(name.to_string()).or_insert((longs.len(), d));
                    if longs.len() <= slot.0 {
                        *slot = (longs.len(), d);
                    }
                }
            }
            bb_dom::Keyframe {
                offset: f.computed,
                easing: f.easing.clone(),
                composite: f.composite.unwrap_or(default),
                values: values.into_iter().map(|(n, (_, d))| (n, d.clone())).collect(),
            }
        })
        .collect()
}
