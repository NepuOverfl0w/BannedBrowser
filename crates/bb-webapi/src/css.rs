//! CSSOM (CSSOM §6.6 CSSStyleDeclaration, §9 getComputedStyle) and CSSOM View (§6
//! element geometry, DOMRect from Geometry Interfaces §2).
//!
//! `element.style` reads and writes the element's `style` attribute; computed values,
//! boxes and hit tests come from the embedder (which owns style and layout).

use bb_css::checked::{property, SHORTHANDS};
use bb_css::shorthands::{is_in_all, longhands};
use std::rc::Rc;

use bb_dom::Document;
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::collections::{collection, CollKind};
use crate::exception::throw;
use crate::host::*;
use crate::idl::{attr, attr_with, callee_slots, op};

type R = JsResult<Value>;

/// The CSS properties CSSStyleDeclaration exposes as attributes (CSSOM §6.7: camel-cased,
/// dashed and, for `-webkit-` ones, webkit-cased).
const PROPERTIES: &[&str] = &[
    "-webkit-appearance",
    "-webkit-backface-visibility",
    "-webkit-box-shadow",
    "-webkit-filter",
    "-webkit-perspective",
    "-webkit-perspective-origin",
    "-webkit-text-size-adjust",
    "-webkit-transform",
    "-webkit-transform-origin",
    "-webkit-transform-style",
    "-webkit-transition",
    "-webkit-user-select",
    "align-content",
    "align-items",
    "align-self",
    "all",
    "animation",
    "animation-composition",
    "animation-delay",
    "animation-direction",
    "animation-duration",
    "animation-fill-mode",
    "animation-iteration-count",
    "animation-name",
    "animation-play-state",
    "animation-timing-function",
    "appearance",
    "aspect-ratio",
    "backface-visibility",
    "background",
    "background-attachment",
    "background-blend-mode",
    "background-clip",
    "background-color",
    "background-image",
    "background-origin",
    "background-position",
    "background-position-x",
    "background-position-y",
    "background-repeat",
    "background-size",
    "block-size",
    "border",
    "border-block",
    "border-block-end",
    "border-block-start",
    "border-bottom",
    "border-bottom-color",
    "border-bottom-left-radius",
    "border-bottom-right-radius",
    "border-bottom-style",
    "border-bottom-width",
    "border-collapse",
    "border-color",
    "border-image",
    "border-inline",
    "border-inline-end",
    "border-inline-start",
    "border-left",
    "border-left-color",
    "border-left-style",
    "border-left-width",
    "border-radius",
    "border-right",
    "border-right-color",
    "border-right-style",
    "border-right-width",
    "border-spacing",
    "border-style",
    "border-top",
    "border-top-color",
    "border-top-left-radius",
    "border-top-right-radius",
    "border-top-style",
    "border-top-width",
    "border-width",
    "bottom",
    "box-shadow",
    "box-sizing",
    "break-after",
    "break-before",
    "break-inside",
    "caption-side",
    "caret-color",
    "clear",
    "clip",
    "clip-path",
    "color",
    "color-scheme",
    "column-count",
    "column-gap",
    "column-width",
    "columns",
    "contain",
    "content",
    "counter-increment",
    "counter-reset",
    "cursor",
    "direction",
    "display",
    "empty-cells",
    "fill",
    "filter",
    "flex",
    "flex-basis",
    "flex-direction",
    "flex-flow",
    "flex-grow",
    "flex-shrink",
    "flex-wrap",
    "float",
    "font",
    "font-family",
    "font-feature-settings",
    "font-kerning",
    "font-size",
    "font-stretch",
    "font-style",
    "font-variant",
    "font-weight",
    "gap",
    "grid",
    "grid-area",
    "grid-auto-columns",
    "grid-auto-flow",
    "grid-auto-rows",
    "grid-column",
    "grid-column-end",
    "grid-column-gap",
    "grid-column-start",
    "grid-row",
    "grid-gap",
    "grid-row-end",
    "grid-row-gap",
    "grid-row-start",
    "grid-template",
    "grid-template-areas",
    "grid-template-columns",
    "grid-template-rows",
    "height",
    "hyphens",
    "image-rendering",
    "inline-size",
    "inset",
    "inset-block",
    "inset-block-end",
    "inset-block-start",
    "inset-inline",
    "inset-inline-end",
    "inset-inline-start",
    "isolation",
    "justify-content",
    "justify-items",
    "justify-self",
    "left",
    "letter-spacing",
    "line-break",
    "line-height",
    "list-style",
    "list-style-image",
    "list-style-position",
    "list-style-type",
    "margin",
    "margin-block",
    "margin-block-end",
    "margin-block-start",
    "margin-bottom",
    "margin-inline",
    "margin-inline-end",
    "margin-inline-start",
    "margin-left",
    "margin-right",
    "margin-top",
    "mask",
    "max-block-size",
    "max-height",
    "max-inline-size",
    "max-width",
    "min-block-size",
    "min-height",
    "min-inline-size",
    "min-width",
    "mix-blend-mode",
    "object-fit",
    "object-position",
    "opacity",
    "order",
    "outline",
    "outline-color",
    "outline-offset",
    "outline-style",
    "outline-width",
    "overflow",
    "overflow-wrap",
    "overflow-x",
    "overflow-y",
    "overscroll-behavior",
    "padding",
    "padding-block",
    "padding-block-end",
    "padding-block-start",
    "padding-bottom",
    "padding-inline",
    "padding-inline-end",
    "padding-inline-start",
    "padding-left",
    "padding-right",
    "padding-top",
    "perspective",
    "perspective-origin",
    "place-content",
    "place-items",
    "place-self",
    "pointer-events",
    "position",
    "quotes",
    "resize",
    "right",
    "rotate",
    "row-gap",
    "scale",
    "scroll-behavior",
    "stroke",
    "stroke-width",
    "tab-size",
    "table-layout",
    "text-align",
    "text-decoration",
    "text-decoration-color",
    "text-decoration-line",
    "text-decoration-style",
    "text-indent",
    "text-overflow",
    "text-shadow",
    "text-transform",
    "text-wrap",
    "top",
    "touch-action",
    "transform",
    "transform-box",
    "transform-origin",
    "transform-style",
    "transition",
    "transition-behavior",
    "transition-delay",
    "transition-duration",
    "transition-property",
    "transition-timing-function",
    "translate",
    "unicode-bidi",
    "user-select",
    "vertical-align",
    "visibility",
    "white-space",
    "width",
    "will-change",
    "word-break",
    "word-spacing",
    "word-wrap",
    "writing-mode",
    "z-index",
];

/// Legacy name aliases (CSS Cascade 4 §2.1 "legacy name alias", Compatibility Standard §5): a
/// declaration of the alias is one of the property it aliases, and serializes as that.
const ALIASES: &[(&str, &str)] = &[
    ("-webkit-appearance", "appearance"),
    ("-webkit-box-shadow", "box-shadow"),
    ("-webkit-filter", "filter"),
    ("grid-column-gap", "column-gap"),
    ("grid-gap", "gap"),
    ("grid-row-gap", "row-gap"),
    ("-webkit-perspective", "perspective"),
    ("-webkit-perspective-origin", "perspective-origin"),
    ("-webkit-backface-visibility", "backface-visibility"),
    ("-webkit-transform", "transform"),
    ("-webkit-transform-origin", "transform-origin"),
    ("-webkit-transform-style", "transform-style"),
    ("-webkit-transition", "transition"),
];

/// The property a (lowercase) property name names: itself, or the one it is an alias of.
fn unalias(p: String) -> String {
    match ALIASES.iter().find(|(alias, _)| *alias == p) {
        Some((_, real)) => real.to_string(),
        None => p,
    }
}

/// CSSOM §6.7 "IDL attribute to CSS property": `backgroundColor` for `background-color`.
pub(crate) fn camel(p: &str) -> String {
    let p = p.strip_prefix('-').unwrap_or(p);
    let mut out = String::new();
    let mut up = false;
    for c in p.chars() {
        if c == '-' {
            up = true;
        } else if up {
            out.push(c.to_ascii_uppercase());
            up = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// CSSOM §6.7 "IDL attribute to CSS property": the property that the camel-cased attribute
/// `name` of CSSStyleDeclaration stands for.
pub(crate) fn property_of_attribute(name: &str) -> Option<String> {
    let mut p = String::new();
    if name.starts_with("webkit") {
        p.push('-');
    }
    for c in name.chars() {
        if c.is_ascii_uppercase() {
            p.push('-');
        }
        p.push(c.to_ascii_lowercase());
    }
    (!name.contains('-') && PROPERTIES.contains(&p.as_str())).then(|| unalias(p))
}

/// Whether element `n` has a style attribute (CSSOM §6.7.1 ElementCSSInlineStyle).
pub(crate) fn has_style_attribute(d: &Document, n: bb_dom::NodeId) -> bool {
    use bb_dom::Namespace as N;
    d.element(n).is_some_and(|e| matches!(e.ns, N::Html | N::Svg | N::MathMl))
}

/// Set properties in element `n`'s style attribute, in one change.
pub(crate) fn set_inline(vm: &mut Vm, h: &Host, n: NodeRef, set: &[(String, String)]) -> JsResult<()> {
    let kind = CollKind::InlineStyle(n);
    let mut ds = decls(h, &kind);
    if set.iter().all(|(p, v)| ds.iter().any(|d| d.0 == *p && d.1 == *v && !d.2)) {
        return Ok(());
    }
    for (p, v) in set {
        ds.retain(|d| d.0 != *p);
        ds.push((p.clone(), v.clone(), false));
    }
    write(vm, h, &kind, &ds)
}

/// The declarations an inline or computed style object has: (name, value, important).
fn decls(h: &Host, kind: &CollKind) -> Vec<(String, String, bool)> {
    let all = declared(h, kind);
    if matches!(kind, CollKind::Computed(..)) || !all.iter().any(|d| property(&d.0).is_some()) {
        return all;
    }
    // Of these properties, shorthands are there as their longhands.
    let mut out: Vec<(String, String, bool)> = Vec::with_capacity(all.len());
    for (name, value, important) in all {
        let Some(parts) = checked_longhands(&name, &value) else {
            // (Of these properties, one with `var()`; invalid ones aren't there.)
            if property(&name).is_none() || value.contains("var(") {
                out.push((name, value, important));
            }
            continue;
        };
        for (name, value) in parts {
            if name == "all" {
                out.retain(|x| !is_in_all(&x.0) || x.2 && !important);
            }
            out.retain(|x| x.0 != name);
            out.push((name.to_string(), value, important));
        }
    }
    out
}

/// What a declaration sets, if it is valid and of a property whose values are checked.
fn checked_longhands(name: &str, value: &str) -> Option<Vec<(&'static str, String)>> {
    let name = property(name)?;
    bb_css::checked::specified(name, &bb_css::parser::parse_component_values(value))
}

/// The value and priority of property `name` in `ds`, which can be a shorthand of what is there.
fn find(ds: &[(String, String, bool)], name: &str) -> Option<(String, bool)> {
    if let Some(d) = ds.iter().find(|d| d.0 == name) {
        return Some((d.1.clone(), d.2));
    }
    // One that has a CSS-wide keyword gives it to all that it sets (CSS Cascade 5 §7.3).
    let own = longhands(name);
    let sets = |d: &str| {
        let parts = longhands(d);
        d == "all" && is_in_all(name)
            || parts.contains(&name)
            || !own.is_empty() && own.iter().all(|n| parts.contains(n))
    };
    let all = || {
        let wide = |v: &str| bb_css::motion::WIDE.contains(&v);
        // (Unless something of it has another value.)
        let is_of = |d: &str| own.contains(&d) || longhands(d).iter().any(|n| own.contains(n));
        let last = ds.iter().rev().find(|d| sets(&d.0) || is_of(&d.0))?;
        (sets(&last.0) && wide(&last.1)).then(|| (last.1.clone(), last.2))
    };
    if !SHORTHANDS.contains(&name) {
        return all();
    }
    let parts: Vec<_> = ds.iter().filter(|d| longhands(name).contains(&d.0.as_str())).collect();
    if parts.is_empty() {
        return all();
    }
    let important = parts[0].2;
    if parts.len() != longhands(name).len() || parts.iter().any(|d| d.2 != important) {
        return None;
    }
    let get = |n: &str| parts.iter().find(|d| d.0 == n).map(|d| d.1.clone());
    let value = bb_css::checked::shorthand(name, &get);
    (!value.is_empty()).then_some((value, important))
}

/// The value and priority of property `name` in a style object.
fn value_of(h: &Host, kind: &CollKind, name: &str) -> Option<(String, bool)> {
    let ds = decls(h, kind);
    let found = find(&ds, name);
    if found.is_some() || !matches!(kind, CollKind::Computed(..)) {
        return found;
    }
    // What is known has the physical longhands (CSS Logical Properties 1 §4): the others stand for
    // those.
    let get = |n: &str| ds.iter().find(|d| d.0 == bb_css::shorthands::physical(n)).map(|d| d.1.clone());
    let sides = ["margin", "padding", "inset", "border-width", "border-style", "border-color"];
    let base = name.strip_suffix("-block").or(name.strip_suffix("-inline")).unwrap_or(name);
    if !sides.contains(&base) {
        return get(name).map(|v| (v, false));
    }
    let values: Option<Vec<String>> = longhands(name).iter().map(|n| get(n)).collect();
    let mut values = values.filter(|v| !v.is_empty())?;
    // (A value is left out where it is that of the opposite side, or of the only one there is.)
    if values.len() == 4 && values[3] == values[1] {
        values.pop();
    }
    if values.len() == 3 && values[2] == values[0] {
        values.pop();
    }
    if values.len() == 2 && values[1] == values[0] {
        values.pop();
    }
    Some((values.join(" "), false))
}

/// Take property `name` out of `ds`, with its longhands. Returns whether there was any.
fn take_out(ds: &mut Vec<(String, String, bool)>, name: &str) -> bool {
    let n = ds.len();
    let parts = if SHORTHANDS.contains(&name) { longhands(name) } else { &[] };
    ds.retain(|d| d.0 != name && !parts.contains(&d.0.as_str()));
    ds.len() != n
}

/// `ds` with longhands as shorthands where those can stand for them (CSSOM §6.6 "serialize a CSS
/// declaration block").
fn contracted(ds: &[(String, String, bool)]) -> Vec<(String, String, bool)> {
    let mut out = ds.to_vec();
    for name in SHORTHANDS {
        // (With a variable in it, a shorthand is there as it is.)
        if out.iter().any(|d| d.0 == *name) {
            continue;
        }
        let at = out.iter().position(|d| longhands(name).contains(&d.0.as_str()));
        if let (Some(at), Some((value, important))) = (at, find(&out, name)) {
            take_out(&mut out, name);
            out.insert(at, (name.to_string(), value, important));
        }
    }
    out
}

/// The declarations in `text` of properties that there are, with values that they take where those are
/// checked.
pub(crate) fn supported_declarations(text: &str) -> Vec<bb_css::Declaration> {
    let mut all = bb_css::parse_declaration_list(text);
    all.retain(|d| {
        let name = unalias(d.name.clone());
        name.starts_with("--") || PROPERTIES.contains(&name.as_str()) && is_supported(&name, &d.value)
    });
    all
}

/// Whether property `name` takes `value`, if it is one whose values are checked.
fn is_supported(name: &str, value: &[bb_css::Cv]) -> bool {
    property(name).is_none()
        || bb_css::parser::contains_var(value)
        || bb_css::checked::specified(name, value).is_some()
}

fn declared(h: &Host, kind: &CollKind) -> Vec<(String, String, bool)> {
    match kind {
        CollKind::InlineStyle(n) => {
            let text = {
                let docs = h.docs.borrow();
                docs.get(n.doc as usize).and_then(|d| d.style_attribute(n.id)).unwrap_or("").to_string()
            };
            let mut out: Vec<(String, String, bool)> = Vec::new();
            for d in bb_css::parser::parse_declaration_list(&text) {
                // (An invalid one doesn't take the place of one before it.)
                if !is_supported(&unalias(d.name.clone()), &d.value) {
                    continue;
                }
                let v = bb_css::parser::serialize_cvs(&d.value);
                let name = unalias(d.name);
                out.retain(|x| x.0 != name);
                out.push((name, v, d.important));
            }
            out
        }
        // CSSOM §9: the declarations are live, so they're the element's values now (those
        // from when getComputedStyle was called when its document is busy or isn't the
        // window's).
        CollKind::Computed(n, v, of) => {
            let fresh = (*of != ComputedOf::Nothing && n.doc == h.main())
                .then(|| h.docs.try_borrow().ok().map(|docs| computed_of(h, &docs[n.doc as usize], n.id, of)))
                .flatten();
            fresh.as_ref().unwrap_or(v).iter().map(|(k, v)| (k.clone(), v.clone(), false)).collect()
        }
        CollKind::RuleStyle(id) => crate::cssom::rule_declarations(h, *id)
            .into_iter()
            .map(|(n, v, i)| (if n.starts_with("--") { n } else { unalias(n) }, v, i))
            .collect(),
        _ => Vec::new(),
    }
}

/// Property names, for length / item / the indexed properties.
pub fn decl_names(h: &Host, kind: &CollKind) -> Vec<String> {
    decls(h, kind).into_iter().map(|d| d.0).collect()
}

fn serialize(ds: &[(String, String, bool)]) -> String {
    contracted(ds)
        .iter()
        .map(|(n, v, imp)| if *imp { format!("{n}: {v} !important;") } else { format!("{n}: {v};") })
        .collect::<Vec<_>>()
        .join(" ")
}

fn this_decl(vm: &mut Vm, c: &NativeCall) -> JsResult<(Rc<Host>, CollKind)> {
    let (_, id) = this_of(vm, &c.this, C::CSSStyleDeclaration)?;
    let h = host(vm)?;
    let k = h.collections.borrow().get(id as usize).cloned();
    match k {
        Some(k) => Ok((h, k)),
        None => vm.type_error("Illegal invocation"),
    }
}

/// Replace an inline style's declarations (the readonly computed ones refuse).
fn write(vm: &mut Vm, h: &Host, kind: &CollKind, ds: &[(String, String, bool)]) -> JsResult<()> {
    if let CollKind::RuleStyle(id) = kind {
        return crate::cssom::set_rule_declarations(vm, h, *id, &contracted(ds));
    }
    let CollKind::InlineStyle(n) = kind else {
        return throw(vm, "NoModificationAllowedError", "computed styles are read-only");
    };
    let text = serialize(ds);
    // (CSP3 §4.2.3: a policy is about what a style attribute says, not about the CSSOM.)
    h.csp.borrow_mut().cssom_writes = true;
    let r = crate::mutation::set_or_remove(vm, h, *n, "style", Some(&text));
    h.csp.borrow_mut().cssom_writes = false;
    r
}

fn property_name(p: &str) -> String {
    if p.starts_with("--") {
        p.to_string()
    } else {
        unalias(p.to_ascii_lowercase())
    }
}

/// CSSOM §6.6 setProperty.
fn set_property(vm: &mut Vm, h: &Host, kind: &CollKind, p: &str, v: &str, priority: &str) -> JsResult<()> {
    if matches!(kind, CollKind::Computed(..)) {
        return throw(vm, "NoModificationAllowedError", "computed styles are read-only");
    }
    let p = property_name(p);
    let mut ds = decls(h, kind);
    if v.is_empty() {
        take_out(&mut ds, &p);
        return write(vm, h, kind, &ds);
    }
    let important = match priority.to_ascii_lowercase().as_str() {
        "" => false,
        "important" => true,
        _ => return Ok(()),
    };
    // The value must parse as a single declaration of this property (otherwise ignored).
    let parsed = bb_css::parser::parse_declaration_list(&format!("{p}: {v}"));
    let [d] = parsed.as_slice() else { return Ok(()) };
    if d.name != p || d.important {
        return Ok(());
    }
    if property(&p).is_some() && !bb_css::parser::contains_var(&d.value) {
        let Some(parts) = bb_css::checked::specified(&p, &d.value) else { return Ok(()) };
        for (name, value) in parts {
            if name == "all" {
                ds.retain(|x| !is_in_all(&x.0));
            }
            match ds.iter_mut().find(|x| x.0 == name) {
                Some(x) => (x.1, x.2) = (value, important),
                None => ds.push((name.to_string(), value, important)),
            }
        }
        return write(vm, h, kind, &ds);
    }
    let value = bb_css::parser::serialize_cvs(&d.value);
    match ds.iter_mut().find(|x| x.0 == p) {
        Some(x) => {
            x.1 = value;
            x.2 = important;
        }
        None => ds.push((p, value, important)),
    }
    write(vm, h, kind, &ds)
}

fn prop_get(vm: &mut Vm, c: NativeCall) -> R {
    let p = match callee_slots(vm, c.callee).first() {
        Some(v) => rstr(vm, v)?,
        None => return Ok(js("")),
    };
    let p = unalias(p);
    let (h, k) = this_decl(vm, &c)?;
    if let CollKind::Computed(n, ..) = &k {
        crate::animation::flush_document(vm, &h, n.doc);
    }
    let v = value_of(&h, &k, &p).map(|d| d.0).unwrap_or_default();
    Ok(js(&v))
}

fn prop_set(vm: &mut Vm, c: NativeCall) -> R {
    let p = match callee_slots(vm, c.callee).first() {
        Some(v) => rstr(vm, v)?,
        None => return Ok(Value::Undefined),
    };
    let v = rstr_null_empty(vm, &c.arg(0))?;
    let (h, k) = this_decl(vm, &c)?;
    set_property(vm, &h, &k, &p, &v, "")?;
    Ok(Value::Undefined)
}

pub fn setup_style_declaration(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "cssText",
        |vm, c| {
            let (h, k) = this_decl(vm, &c)?;
            if matches!(k, CollKind::Computed(..)) {
                return Ok(js(""));
            }
            Ok(js(&serialize(&decls(&h, &k))))
        },
        Some(|vm, c| {
            let v = rstr_null_empty(vm, &c.arg(0))?;
            let (h, k) = this_decl(vm, &c)?;
            let mut ds: Vec<(String, String, bool)> = Vec::new();
            for d in bb_css::parser::parse_declaration_list(&v) {
                let val = bb_css::parser::serialize_cvs(&d.value);
                let name = if d.name.starts_with("--") { d.name } else { unalias(d.name) };
                if !is_supported(&name, &d.value) {
                    continue;
                }
                ds.retain(|x| x.0 != name);
                ds.push((name, val, d.important));
            }
            write(vm, &h, &k, &ds)?;
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "length",
        |vm, c| {
            let (h, k) = this_decl(vm, &c)?;
            Ok(Value::Number(decls(&h, &k).len() as f64))
        },
        None,
    );
    attr(
        vm,
        proto,
        "parentRule",
        |vm, c| {
            let (h, k) = this_decl(vm, &c)?;
            Ok(match k {
                CollKind::RuleStyle(id) => crate::cssom::rule_object(vm, &h, id),
                _ => Value::Null,
            })
        },
        None,
    );
    op(vm, proto, "item", 1, |vm, c| {
        let i = to_ulong(vm, &c.arg(0))?;
        let (h, k) = this_decl(vm, &c)?;
        Ok(js(&decl_names(&h, &k).get(i as usize).cloned().unwrap_or_default()))
    });
    op(vm, proto, "getPropertyValue", 1, |vm, c| {
        let p = property_name(&rstr(vm, &c.arg(0))?);
        let (h, k) = this_decl(vm, &c)?;
        if let CollKind::Computed(n, ..) = &k {
            crate::animation::flush_document(vm, &h, n.doc);
        }
        Ok(js(&value_of(&h, &k, &p).map(|d| d.0).unwrap_or_default()))
    });
    op(vm, proto, "getPropertyPriority", 1, |vm, c| {
        let p = property_name(&rstr(vm, &c.arg(0))?);
        let (h, k) = this_decl(vm, &c)?;
        let imp = find(&decls(&h, &k), &p).is_some_and(|d| d.1);
        Ok(js(if imp { "important" } else { "" }))
    });
    op(vm, proto, "setProperty", 2, |vm, c| {
        let p = rstr(vm, &c.arg(0))?;
        let v = rstr_null_empty(vm, &c.arg(1))?;
        let prio = match c.arg(2) {
            Value::Undefined => String::new(),
            x => rstr_null_empty(vm, &x)?,
        };
        let (h, k) = this_decl(vm, &c)?;
        set_property(vm, &h, &k, &p, &v, &prio)?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "removeProperty", 1, |vm, c| {
        let p = property_name(&rstr(vm, &c.arg(0))?);
        let (h, k) = this_decl(vm, &c)?;
        let mut ds = decls(&h, &k);
        let old = find(&ds, &p).map(|d| d.0).unwrap_or_default();
        if matches!(k, CollKind::Computed(..)) {
            return throw(vm, "NoModificationAllowedError", "computed styles are read-only");
        }
        if take_out(&mut ds, &p) {
            write(vm, &h, &k, &ds)?;
        }
        Ok(js(&old))
    });
    // WebIDL §3.7.9.1: it has indexed properties.
    crate::collections::array_iterable(vm, proto, false);
    for &p in PROPERTIES {
        let data = vec![js(p)];
        attr_with(vm, proto, &camel(p), prop_get, Some(prop_set), data.clone());
        attr_with(vm, proto, p, prop_get, Some(prop_set), data.clone());
        if let Some(rest) = p.strip_prefix("-webkit-") {
            // `-webkit-transform` is also `webkitTransform` (CSSOM §6.7 "webkit-cased attribute").
            let c = camel(rest);
            let mut cs = c.chars();
            let cap: String = cs.next().map(|f| f.to_ascii_uppercase()).into_iter().chain(cs).collect();
            attr_with(vm, proto, &format!("webkit{cap}"), prop_get, Some(prop_set), data);
        }
    }
    attr_with(vm, proto, "cssFloat", prop_get, Some(prop_set), vec![js("float")]);
}

/// ElementCSSInlineStyle (CSSOM §6.7.1) on HTML, SVG and MathML elements.
pub fn setup_inline_style(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "style",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::Element)?;
            collection(vm, &h, CollKind::InlineStyle(n), Some((7, n.pack())))
        },
        Some(|vm, c| {
            // [PutForwards=cssText]
            let v = rstr_null_empty(vm, &c.arg(0))?;
            let (h, n) = this_node(vm, &c.this, C::Element)?;
            crate::mutation::set_or_remove(vm, &h, n, "style", Some(&v))?;
            Ok(Value::Undefined)
        }),
    );
}

/// window.getComputedStyle (CSSOM §9).
pub fn get_computed_style(vm: &mut Vm, c: NativeCall) -> R {
    let n = match node_of(vm, &c.arg(0)) {
        Some(n) => n,
        None => return vm.type_error("getComputedStyle: parameter 1 is not an Element"),
    };
    let h = host(vm)?;
    let is_el = with_doc(vm, &h, n.doc, |d| d.node(n.id).is_element())?;
    if !is_el {
        return vm.type_error("getComputedStyle: parameter 1 is not an Element");
    }
    // CSSOM §9 step 3: a pseudo-element argument that doesn't parse, or names one that
    // isn't supported, gets an empty declaration block.
    let pseudo = match c.arg(1) {
        Value::Undefined | Value::Null => String::new(),
        v => rstr(vm, &v)?,
    };
    if !pseudo_element_arg_ok(&pseudo) {
        return collection(vm, &h, CollKind::Computed(n, Vec::new(), ComputedOf::Nothing), None);
    }
    let of = match pseudo_name(&pseudo) {
        Some(p) => ComputedOf::Pseudo(p),
        None => ComputedOf::Element,
    };
    crate::animation::flush_document(vm, &h, n.doc);
    let values = if n.doc == h.main() {
        let docs = h.docs.borrow();
        computed_of(&h, &docs[h.main() as usize], n.id, &of)
    } else {
        Vec::new()
    };
    collection(vm, &h, CollKind::Computed(n, values, of), None)
}

/// The computed values of element `n` or its pseudo-element, from the embedder (which
/// may not compute that pseudo-element: then the element's).
fn computed_of(h: &Host, doc: &Document, n: bb_dom::NodeId, of: &ComputedOf) -> Vec<(String, String)> {
    match of {
        ComputedOf::Pseudo(p) => {
            h.embedder.computed_pseudo_style(doc, n, p).unwrap_or_else(|| h.embedder.computed_style(doc, n))
        }
        ComputedOf::Element => h.embedder.computed_style(doc, n),
        ComputedOf::Nothing => Vec::new(),
    }
}

/// The lowercased name of a single-colon legacy or `::name` pseudo-element argument.
fn pseudo_name(arg: &str) -> Option<String> {
    let name = arg.strip_prefix("::").or_else(|| arg.strip_prefix(':'))?;
    (!name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .then(|| name.to_ascii_lowercase())
}

/// CSSOM §9 getComputedStyle step 3: whether `arg` is no pseudo-element (empty, or not
/// starting with a colon, which is ignored), a legacy single-colon one (`:before`,
/// `:after`, `:first-line`, `:first-letter`), or a `<pseudo-element-selector>` naming a
/// pseudo-element that getComputedStyle supports (`::part()` and `::slotted()` aren't),
/// with nothing around it.
pub(crate) fn pseudo_element_arg_ok(arg: &str) -> bool {
    use bb_css::parser::Cv;
    use bb_css::tokenizer::Token;
    if !arg.starts_with(':') {
        return true;
    }
    let legacy = ["before", "after", "first-line", "first-letter"];
    let Some(rest) = arg.strip_prefix("::") else {
        return legacy.iter().any(|l| arg[1..].eq_ignore_ascii_case(l));
    };
    if rest.starts_with(|c: char| c.is_ascii_whitespace()) {
        return false;
    }
    // Whitespace before or after the pseudo-element makes it invalid too.
    let cvs = bb_css::parser::parse_component_values(rest);
    let ident = |cv: &[&Cv]| matches!(cv, [Cv::Token(Token::Ident(_))]);
    match cvs.as_slice() {
        [Cv::Token(Token::Ident(n))] => matches!(
            n.to_ascii_lowercase().as_str(),
            "before"
                | "after"
                | "marker"
                | "first-line"
                | "first-letter"
                | "placeholder"
                | "selection"
                | "backdrop"
                | "file-selector-button"
                | "target-text"
                | "spelling-error"
                | "grammar-error"
                | "view-transition"
                | "details-content"
                | "checkmark"
                | "picker-icon"
                | "cue"
        ),
        [Cv::Function(f, args)] => {
            let args: Vec<&Cv> = args.iter().filter(|c| !c.is_ws()).collect();
            match f.to_ascii_lowercase().as_str() {
                "highlight"
                | "view-transition-group"
                | "view-transition-image-pair"
                | "view-transition-old"
                | "view-transition-new" => ident(&args),
                "picker" => {
                    matches!(args.as_slice(), [Cv::Token(Token::Ident(s))] if s.eq_ignore_ascii_case("select"))
                }
                _ => false,
            }
        }
        _ => false,
    }
}

// ---- geometry ----

fn new_rect(vm: &mut Vm, h: &Host, r: [f64; 4]) -> Value {
    let o = vm.new_host_object(Some(h.proto(C::DOMRect)), C::DOMRect as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = r.iter().map(|&x| Value::Number(x)).collect();
    }
    Value::Object(o)
}

pub fn rect_ctor(vm: &mut Vm, c: NativeCall) -> R {
    if c.new_target.is_none() {
        return vm.type_error("DOMRect requires 'new'");
    }
    let mut r = [0.0; 4];
    for (i, v) in r.iter_mut().enumerate() {
        let a = c.arg(i);
        *v = if a.is_undefined() { 0.0 } else { vm.to_number(&a)? };
    }
    let h = host(vm)?;
    let class = if c.callee == h.ctor(C::DOMRectReadOnly) { C::DOMRectReadOnly } else { C::DOMRect };
    let o = vm.new_host_object(Some(h.proto(class)), class as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = r.iter().map(|&x| Value::Number(x)).collect();
    }
    Ok(Value::Object(o))
}

fn rect_of(vm: &mut Vm, c: &NativeCall) -> JsResult<(ObjRef, [f64; 4])> {
    this_of(vm, &c.this, C::DOMRectReadOnly)?;
    let Value::Object(o) = c.this else { return vm.type_error("Illegal invocation") };
    let mut r = [0.0; 4];
    if let Some(ho) = vm.host_obj(o) {
        for (i, v) in r.iter_mut().enumerate() {
            if let Some(Value::Number(n)) = ho.slots.get(i) {
                *v = *n;
            }
        }
    }
    Ok((o, r))
}

fn rect_field(vm: &mut Vm, c: NativeCall) -> R {
    let (_, r) = rect_of(vm, &c)?;
    let which = match callee_slots(vm, c.callee).first() {
        Some(Value::Number(n)) => *n as usize,
        _ => 0,
    };
    Ok(Value::Number(rect_value(r, which)))
}

/// DOMRectReadOnly field `which` (x, y, width, height, top, right, bottom, left; Geometry
/// §4): the edges are the min or max of a coordinate and the coordinate plus the size,
/// NaN when either is (unlike `f64::min`, which skips a NaN).
fn rect_value([x, y, w, h]: [f64; 4], which: usize) -> f64 {
    let min = |a: f64, b: f64| if a.is_nan() || b.is_nan() { f64::NAN } else { a.min(b) };
    let max = |a: f64, b: f64| if a.is_nan() || b.is_nan() { f64::NAN } else { a.max(b) };
    match which {
        0 => x,
        1 => y,
        2 => w,
        3 => h,
        4 => min(y, y + h),
        5 => max(x, x + w),
        6 => max(y, y + h),
        _ => min(x, x + w),
    }
}

pub fn setup_rect_readonly(vm: &mut Vm, proto: ObjRef) {
    for (i, n) in ["x", "y", "width", "height", "top", "right", "bottom", "left"].iter().enumerate() {
        attr_with(vm, proto, n, rect_field, None, vec![Value::Number(i as f64)]);
    }
    op(vm, proto, "toJSON", 0, |vm, c| {
        let (_, r) = rect_of(vm, &c)?;
        let o = vm.new_object();
        // WebIDL §3.7.7 default toJSON: each attribute's value, as its getter returns it.
        for (i, k) in ["x", "y", "width", "height", "top", "right", "bottom", "left"].iter().enumerate() {
            crate::idl::json_field(vm, o, k, Value::Number(rect_value(r, i)))?;
        }
        Ok(Value::Object(o))
    });
}

pub fn setup_rect(vm: &mut Vm, proto: ObjRef) {
    for (i, n) in ["x", "y", "width", "height"].iter().enumerate() {
        attr_with(
            vm,
            proto,
            n,
            rect_field,
            Some(|vm, c| {
                let v = vm.to_number(&c.arg(0))?;
                let (o, _) = rect_of(vm, &c)?;
                let which = match callee_slots(vm, c.callee).first() {
                    Some(Value::Number(n)) => *n as usize,
                    _ => 0,
                };
                if let Some(ho) = vm.host_obj_mut(o) {
                    if let Some(s) = ho.slots.get_mut(which) {
                        *s = Value::Number(v);
                    }
                }
                Ok(Value::Undefined)
            }),
            vec![Value::Number(i as f64)],
        );
    }
}

/// DOMRectList (Geometry §4): a legacy platform object whose rects are in its slots and
/// whose indices come from `rect_list_get` (the collections' exotic hooks).
pub fn setup_rect_list(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "item", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let i = to_ulong(vm, &c.arg(0))?;
        this_of(vm, &c.this, C::DOMRectList)?;
        let Value::Object(o) = c.this else { return Ok(Value::Null) };
        Ok(rect_list_get(vm, o, i).unwrap_or(Value::Null))
    });
    attr(
        vm,
        proto,
        "length",
        |vm, c| {
            this_of(vm, &c.this, C::DOMRectList)?;
            let Value::Object(o) = c.this else { return Ok(Value::Number(0.0)) };
            Ok(Value::Number(rect_list_len(vm, o) as f64))
        },
        None,
    );
}

pub fn rect_list_get(vm: &Vm, o: ObjRef, i: u32) -> Option<Value> {
    vm.host_obj(o)?.slots.get(i as usize).cloned()
}

pub fn rect_list_len(vm: &Vm, o: ObjRef) -> usize {
    vm.host_obj(o).map_or(0, |h| h.slots.len())
}

/// The layout box of `n`, an element of the window's document, when it is rendered, and where it
/// is in the document now.
pub(crate) fn box_info_of(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<Option<BoxInfo>> {
    let mut info = box_info(vm, h, n)?;
    if let Some(b) = info.as_mut().filter(|b| b.fixed) {
        let (x, y) = crate::scroll::position(h);
        for r in [&mut b.border, &mut b.plain] {
            r[0] += x;
            r[1] += y;
        }
        b.to_padding = b.to_padding.map(|p| p.after(&bb_paint::Plane::translate(-x, -y)));
    }
    Ok(info)
}

/// The same, but what is fixed is where it is if the document isn't scrolled.
fn box_info(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<Option<BoxInfo>> {
    if n.doc != h.main() {
        return Ok(None);
    }
    crate::animation::flush(vm, h);
    let docs = match h.docs.try_borrow() {
        Ok(d) => d,
        Err(_) => return throw(vm, "InvalidStateError", "the document is busy"),
    };
    Ok(h.embedder.box_info(&docs[h.main() as usize], n.id, crate::scroll::position(h)))
}

fn el(vm: &mut Vm, c: &NativeCall) -> JsResult<(Rc<Host>, NodeRef)> {
    this_node(vm, &c.this, C::Element)
}

/// Element geometry (CSSOM View §6.1) and HTMLElement's offset* (§7.1).
pub fn setup_element_geometry(vm: &mut Vm, el_proto: ObjRef, html_proto: ObjRef) {
    op(vm, el_proto, "getBoundingClientRect", 0, |vm, c| {
        let (h, n) = el(vm, &c)?;
        let b = box_info_of(vm, &h, n)?.map_or([0.0; 4], |b| {
            let mut r = b.border;
            let (x, y) = crate::scroll::position(&h);
            r[0] -= x;
            r[1] -= y;
            r
        });
        Ok(new_rect(vm, &h, b))
    });
    op(vm, el_proto, "getClientRects", 0, |vm, c| {
        let (h, n) = el(vm, &c)?;
        let rects = match box_info_of(vm, &h, n)? {
            Some(b) => {
                let mut r = b.border;
                let (x, y) = crate::scroll::position(&h);
                r[0] -= x;
                r[1] -= y;
                vec![new_rect(vm, &h, r)]
            }
            None => Vec::new(),
        };
        let o = vm.new_host_object(Some(h.proto(C::DOMRectList)), C::DOMRectList as u32, 0, true);
        if let Some(ho) = vm.host_obj_mut(o) {
            ho.slots = rects;
        }
        Ok(Value::Object(o))
    });
    for (name, i) in [("clientLeft", 0usize), ("clientTop", 1), ("clientWidth", 2), ("clientHeight", 3)] {
        attr_with(
            vm,
            el_proto,
            name,
            |vm, c| {
                let i = match callee_slots(vm, c.callee).first() {
                    Some(Value::Number(n)) => *n as usize,
                    _ => 0,
                };
                let (h, n) = el(vm, &c)?;
                // The element that stands for the viewport has its size.
                if i >= 2 && crate::scroll::is_viewport(vm, &h, n)? {
                    let (w, height) = h.embedder.viewport();
                    return Ok(Value::Number(if i == 2 { w } else { height }));
                }
                let v = box_info(vm, &h, n)?.map_or(0.0, |b| b.client[i]);
                Ok(Value::Number(v.round()))
            },
            None,
            vec![Value::Number(i as f64)],
        );
    }
    for (name, i) in [("scrollWidth", 0usize), ("scrollHeight", 1)] {
        attr_with(
            vm,
            el_proto,
            name,
            |vm, c| {
                let i = match callee_slots(vm, c.callee).first() {
                    Some(Value::Number(n)) => *n as usize,
                    _ => 0,
                };
                let (h, n) = el(vm, &c)?;
                if crate::scroll::is_viewport(vm, &h, n)? {
                    let (w, height) = crate::scroll::area(&h);
                    return Ok(Value::Number(if i == 0 { w } else { height }.round()));
                }
                let v = box_info(vm, &h, n)?.map_or(0.0, |b| if i == 0 { b.scroll.0 } else { b.scroll.1 });
                Ok(Value::Number(v.round()))
            },
            None,
            vec![Value::Number(i as f64)],
        );
    }
    crate::scroll::setup_element(vm, el_proto);
    attr(
        vm,
        html_proto,
        "offsetParent",
        |vm, c| {
            let (h, n) = el(vm, &c)?;
            if box_info(vm, &h, n)?.is_none() {
                return Ok(Value::Null);
            }
            let parent = offset_parent(vm, &h, n)?;
            wrap_opt(vm, &h, parent.map(|p| n.with(p)))
        },
        None,
    );
    for (name, i) in [("offsetLeft", 0usize), ("offsetTop", 1), ("offsetWidth", 2), ("offsetHeight", 3)] {
        attr_with(
            vm,
            html_proto,
            name,
            |vm, c| {
                let i = match callee_slots(vm, c.callee).first() {
                    Some(Value::Number(n)) => *n as usize,
                    _ => 0,
                };
                let (h, n) = el(vm, &c)?;
                let Some(b) = box_info(vm, &h, n)? else { return Ok(Value::Number(0.0)) };
                let mut v = b.plain[i];
                if i < 2 {
                    v -= offset_origin(vm, &h, n)?.map_or(v, |o| o[i]);
                    let (x, y) = scrolled_from(vm, &h, n)?;
                    v += [x, y][i];
                }
                Ok(Value::Number(v.round()))
            },
            None,
            vec![Value::Number(i as f64)],
        );
    }
}

/// CSSOM View §7 `offsetParent` of element `n`, which has a box.
fn offset_parent(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<Option<bb_dom::NodeId>> {
    with_doc(vm, h, n.doc, |d| {
        if d.is_html(n.id, "body") || Some(n.id) == d.document_element() {
            return None;
        }
        let style = |id| h.embedder.computed_style(d, id);
        let is = |style: &[(String, String)], name: &str, value: &str| {
            style.iter().any(|(k, v)| k == name && v == value)
        };
        let contains_fixed = |id| h.embedder.box_info(d, id, (0.0, 0.0)).is_some_and(|b| b.contains_fixed);
        let own = style(n.id);
        let fixed = is(&own, "position", "fixed");
        let in_flow = is(&own, "position", "static");
        let mut at = d.flat_parent(n.id);
        while let Some(a) = at {
            // What is in a shadow tree that `n` isn't in stays hidden.
            if d.node(a).is_element() && !hidden_from(d, a, n.id) {
                let cell = ["td", "th", "table"].iter().any(|t| d.is_html(a, t));
                // What is fixed is in the viewport, or in an ancestor that contains such boxes.
                let contains = !fixed
                    && (d.is_html(a, "body") || in_flow && cell || !is(&style(a), "position", "static"));
                if contains || contains_fixed(a) {
                    return Some(a);
                }
            } else if d.node(a).is_element() && is(&style(a), "position", "fixed") {
                return None;
            }
            at = d.flat_parent(a);
        }
        None
    })
}

/// Whether `a` is "closed-shadow-hidden" from `b` (CSSOM View §2): in a closed shadow tree which
/// `b` isn't in.
fn hidden_from(d: &Document, a: bb_dom::NodeId, b: bb_dom::NodeId) -> bool {
    let mut root = d.containing_shadow_root(a);
    while let Some(r) = root {
        let mut around = d.containing_shadow_root(b);
        while around.is_some_and(|x| x != r) {
            around = around.and_then(|x| d.shadow_host(x)).and_then(|x| d.containing_shadow_root(x));
        }
        if around.is_none() && d.shadow_info(r).is_some_and(|i| !i.open) {
            return true;
        }
        root = d.shadow_host(r).and_then(|x| d.containing_shadow_root(x));
    }
    false
}

/// What `offsetLeft` and `offsetTop` of element `n` are measured from: the padding edge of its
/// `offsetParent`, or the document's origin. None for a body element, whose are 0.
fn offset_origin(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<Option<[f64; 2]>> {
    let (body, parent_static) = with_doc(vm, h, n.doc, |d| {
        let positioned = d.body().is_some_and(|b| {
            h.embedder.computed_style(d, b).iter().any(|(k, v)| k == "position" && v != "static")
        });
        (d.body(), !positioned)
    })?;
    if body == Some(n.id) {
        return Ok(None);
    }
    Ok(Some(match offset_parent(vm, h, n)? {
        // (Browsers measure from the document's origin when the body isn't positioned.)
        Some(p) if Some(p) != body || !parent_static => box_info(vm, h, n.with(p))?
            .map_or([0.0; 2], |b| [b.plain[0] + b.client[0], b.plain[1] + b.client[1]]),
        _ => [0.0; 2],
    }))
}

/// How far element `n` is scrolled in its `offsetParent`, which its offsets don't tell.
fn scrolled_from(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<(f64, f64)> {
    let parent = offset_parent(vm, h, n)?;
    let around = with_doc(vm, h, n.doc, |d| {
        let beyond = parent.map_or(Vec::new(), |p| h.embedder.scroll_containers(d, p));
        let mut around = h.embedder.scroll_containers(d, n.id);
        around.retain(|c| !beyond.contains(c));
        around
    })?;
    let (mut x, mut y) = (0.0, 0.0);
    for c in around {
        if let Some(b) = box_info(vm, h, n.with(c))? {
            (x, y) = (x + b.scrolled.0, y + b.scrolled.1);
        }
    }
    Ok((x, y))
}

/// The topmost element of window `h`'s document at a point of its viewport.
pub(crate) fn element_at(h: &Host, x: f64, y: f64) -> Option<bb_dom::NodeId> {
    let (w, height) = h.embedder.viewport();
    if !(x >= 0.0 && y >= 0.0 && x < w && y < height) {
        return None;
    }
    let (sx, sy) = crate::scroll::position(h);
    let docs = h.docs.try_borrow().ok()?;
    h.embedder.element_at(docs.get(h.main() as usize)?, (x + sx, y + sy), (sx, sy))
}

/// document.elementFromPoint / elementsFromPoint (CSSOM View §5).
pub fn setup_document_geometry(vm: &mut Vm, proto: ObjRef) {
    crate::scroll::setup_document(vm, proto);
    op(vm, proto, "elementFromPoint", 2, |vm, c| {
        let x = vm.to_number(&c.arg(0))?;
        let y = vm.to_number(&c.arg(1))?;
        let (h, n) = this_node(vm, &c.this, C::Document)?;
        if n.doc != h.main() {
            return Ok(Value::Null);
        }
        let hit = element_at(&h, x, y);
        wrap_opt(vm, &h, hit.map(|e| n.with(e)))
    });
    op(vm, proto, "elementsFromPoint", 2, |vm, c| {
        let x = vm.to_number(&c.arg(0))?;
        let y = vm.to_number(&c.arg(1))?;
        let (h, n) = this_node(vm, &c.this, C::Document)?;
        let chain: Vec<bb_dom::NodeId> = if n.doc == h.main() {
            let hit = element_at(&h, x, y);
            let docs = h.docs.borrow();
            let d: &Document = &docs[h.main() as usize];
            match hit {
                Some(e) => {
                    std::iter::once(e).chain(d.ancestors(e)).filter(|&a| d.node(a).is_element()).collect()
                }
                None => Vec::new(),
            }
        } else {
            Vec::new()
        };
        let mut out = Vec::new();
        for e in chain {
            out.push(wrap(vm, &h, n.with(e))?);
        }
        Ok(Value::Object(vm.new_array(out)))
    });
}
