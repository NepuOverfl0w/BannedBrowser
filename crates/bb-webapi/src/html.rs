//! HTML element interfaces (HTML §3.2.8 HTMLElement and the element sections): reflected
//! content attributes (HTML §2.6.1), innerHTML / outerHTML / insertAdjacentHTML (DOM
//! Parsing and Serialization, HTML §8.5), and `dataset` (HTML §3.2.6.6 DOMStringMap).

use bb_dom::{Document, Namespace, NodeData, NodeId};
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::object::PropDesc;
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::collections::{collection, CollKind};
use crate::exception::throw;
use crate::host::*;
use crate::idl::{attr, attr_with, callee_slots, op};
use crate::tree;
use crate::trusted_types::{Input, Type};

/// How a reflected attribute converts (HTML §2.6.1).
#[derive(Clone, Copy)]
pub enum Reflect {
    Str,
    Bool,
    /// `long` with a default.
    Long(i32),
    /// `unsigned long` with a default.
    ULong(u32),
    /// A URL resolved against the document's base URL.
    Url,
    /// `unsigned long` with a default, clamped to [min, max] (HTML §2.6.1).
    Clamped(u32, u32, u32),
    /// A form's `action` or a submit button's `formAction` (HTML §4.10.18.6): a URL, or the
    /// document's URL when the attribute is missing or empty.
    Action,
    /// `long` limited to only non-negative numbers (HTML §2.6.1): -1 by default; setting a
    /// negative number throws.
    NonNeg,
    /// An enumerated attribute limited to only known values (HTML §2.6.1, §2.3.3): an index
    /// into [`ENUMS`].
    Enum(u32),
    /// A string with [LegacyNullToEmptyString]: setting null sets "".
    NullToEmpty,
    /// `unsigned long` limited to only positive numbers, with a default (HTML §2.6.1):
    /// setting 0 throws.
    Positive(u32),
    /// `unsigned long` limited to only positive numbers with fallback: setting 0 sets the
    /// default.
    PositiveFallback(u32),
}

/// An enumerated attribute's keywords (lowercase; a non-canonical keyword maps to the state
/// of the canonical one after it), its missing value default (None: the IDL attribute is
/// nullable and gives null) and its invalid value default ("" when it has none).
pub struct EnumSpec {
    pub keywords: &'static [(&'static str, &'static str)],
    pub missing: Option<&'static str>,
    pub invalid: &'static str,
}

const REFERRER_POLICY: EnumSpec = EnumSpec {
    keywords: &[
        ("", ""),
        ("no-referrer", "no-referrer"),
        ("no-referrer-when-downgrade", "no-referrer-when-downgrade"),
        ("same-origin", "same-origin"),
        ("origin", "origin"),
        ("strict-origin", "strict-origin"),
        ("origin-when-cross-origin", "origin-when-cross-origin"),
        ("strict-origin-when-cross-origin", "strict-origin-when-cross-origin"),
        ("unsafe-url", "unsafe-url"),
    ],
    missing: Some(""),
    invalid: "",
};

/// The enumerated attributes reflected through [`Reflect::Enum`] (HTML's attribute tables).
pub const ENUMS: &[EnumSpec] = &[
    // 0: referrerpolicy (Referrer Policy §8.1, HTML §2.5.5).
    REFERRER_POLICY,
    // 1: crossorigin (HTML §2.5.4): nullable; "" is anonymous.
    EnumSpec {
        keywords: &[("anonymous", "anonymous"), ("", "anonymous"), ("use-credentials", "use-credentials")],
        missing: None,
        invalid: "anonymous",
    },
    // 2: formenctype (HTML §4.10.18.6): no missing value default.
    EnumSpec {
        keywords: &[
            ("application/x-www-form-urlencoded", "application/x-www-form-urlencoded"),
            ("multipart/form-data", "multipart/form-data"),
            ("text/plain", "text/plain"),
        ],
        missing: Some(""),
        invalid: "application/x-www-form-urlencoded",
    },
    // 3: an input's formmethod (get, post, dialog).
    EnumSpec {
        keywords: &[("get", "get"), ("post", "post"), ("dialog", "dialog")],
        missing: Some(""),
        invalid: "get",
    },
    // 4: th/td scope (HTML §4.9.10).
    EnumSpec {
        keywords: &[("row", "row"), ("col", "col"), ("rowgroup", "rowgroup"), ("colgroup", "colgroup")],
        missing: Some(""),
        invalid: "",
    },
    // 5: img decoding (HTML §4.8.4).
    EnumSpec {
        keywords: &[("async", "async"), ("sync", "sync"), ("auto", "auto")],
        missing: Some("auto"),
        invalid: "auto",
    },
    // 6: loading (HTML §2.5.7).
    EnumSpec { keywords: &[("lazy", "lazy"), ("eager", "eager")], missing: Some("eager"), invalid: "eager" },
    // 7: media preload (HTML §4.8.11.5): the missing value default is the user agent's; this
    // one's is metadata, and "" is auto.
    EnumSpec {
        keywords: &[("none", "none"), ("metadata", "metadata"), ("auto", "auto"), ("", "auto")],
        missing: Some("metadata"),
        invalid: "metadata",
    },
    // 8: track kind (HTML §4.8.12).
    EnumSpec {
        keywords: &[
            ("subtitles", "subtitles"),
            ("captions", "captions"),
            ("descriptions", "descriptions"),
            ("chapters", "chapters"),
            ("metadata", "metadata"),
        ],
        missing: Some("subtitles"),
        invalid: "metadata",
    },
    // 9: inputmode (HTML §6.8.8).
    EnumSpec {
        keywords: &[
            ("none", "none"),
            ("text", "text"),
            ("tel", "tel"),
            ("url", "url"),
            ("email", "email"),
            ("numeric", "numeric"),
            ("decimal", "decimal"),
            ("search", "search"),
        ],
        missing: Some(""),
        invalid: "",
    },
    // 10: enterkeyhint (HTML §6.8.9).
    EnumSpec {
        keywords: &[
            ("enter", "enter"),
            ("done", "done"),
            ("go", "go"),
            ("next", "next"),
            ("previous", "previous"),
            ("search", "search"),
            ("send", "send"),
        ],
        missing: Some(""),
        invalid: "",
    },
    // 11: a button's formmethod (get, post, dialog).
    EnumSpec {
        keywords: &[("get", "get"), ("post", "post"), ("dialog", "dialog")],
        missing: Some(""),
        invalid: "get",
    },
    // 12: fetchpriority (HTML §2.5.8).
    EnumSpec {
        keywords: &[("high", "high"), ("low", "low"), ("auto", "auto")],
        missing: Some("auto"),
        invalid: "auto",
    },
    // 13: a color input's colorspace (HTML §4.10.5.1.16).
    EnumSpec {
        keywords: &[("limited-srgb", "limited-srgb"), ("display-p3", "display-p3")],
        missing: Some("limited-srgb"),
        invalid: "limited-srgb",
    },
];

/// Indices into [`ENUMS`].
pub mod enums {
    pub const REFERRER_POLICY: u32 = 0;
    pub const CROSS_ORIGIN: u32 = 1;
    pub const FORM_ENCTYPE: u32 = 2;
    pub const FORM_METHOD: u32 = 3;
    pub const SCOPE: u32 = 4;
    pub const DECODING: u32 = 5;
    pub const LOADING: u32 = 6;
    pub const PRELOAD: u32 = 7;
    pub const TRACK_KIND: u32 = 8;
    pub const INPUT_MODE: u32 = 9;
    pub const ENTER_KEY_HINT: u32 = 10;
    pub const BUTTON_FORM_METHOD: u32 = 11;
    pub const FETCH_PRIORITY: u32 = 12;
    pub const COLOR_SPACE: u32 = 13;
}

/// The IDL value of enumerated attribute `spec` whose content attribute is `v`.
pub fn enum_value(spec: &EnumSpec, v: Option<&str>) -> Option<&'static str> {
    let Some(v) = v else { return spec.missing };
    Some(spec.keywords.iter().find(|(k, _)| k.eq_ignore_ascii_case(v)).map_or(spec.invalid, |(_, s)| *s))
}

fn reflect_kind(slots: &[Value]) -> Reflect {
    let n = match slots.get(1) {
        Some(Value::Number(n)) => *n as i64,
        _ => 0,
    };
    let def = match slots.get(2) {
        Some(Value::Number(n)) => *n,
        _ => 0.0,
    };
    let num = |i: usize| match slots.get(i) {
        Some(Value::Number(n)) => *n as u32,
        _ => 0,
    };
    match n {
        1 => Reflect::Bool,
        2 => Reflect::Long(def as i32),
        3 => Reflect::ULong(def as u32),
        4 => Reflect::Url,
        5 => Reflect::Clamped(def as u32, num(3), num(4)),
        6 => Reflect::Action,
        7 => Reflect::NonNeg,
        8 => Reflect::Enum(def as u32),
        9 => Reflect::NullToEmpty,
        10 => Reflect::Positive(def as u32),
        11 => Reflect::PositiveFallback(def as u32),
        _ => Reflect::Str,
    }
}

/// Define IDL attribute `idl` reflecting content attribute `content`.
pub fn reflect(vm: &mut Vm, proto: ObjRef, idl: &str, content: &str, kind: Reflect) {
    let (tag, def, min, max) = match kind {
        Reflect::Str => (0.0, 0.0, 0.0, 0.0),
        Reflect::Bool => (1.0, 0.0, 0.0, 0.0),
        Reflect::Long(d) => (2.0, d as f64, 0.0, 0.0),
        Reflect::ULong(d) => (3.0, d as f64, 0.0, 0.0),
        Reflect::Url => (4.0, 0.0, 0.0, 0.0),
        Reflect::Clamped(d, lo, hi) => (5.0, d as f64, lo as f64, hi as f64),
        Reflect::Action => (6.0, 0.0, 0.0, 0.0),
        Reflect::NonNeg => (7.0, 0.0, 0.0, 0.0),
        Reflect::Enum(i) => (8.0, i as f64, 0.0, 0.0),
        Reflect::NullToEmpty => (9.0, 0.0, 0.0, 0.0),
        Reflect::Positive(d) => (10.0, d as f64, 0.0, 0.0),
        Reflect::PositiveFallback(d) => (11.0, d as f64, 0.0, 0.0),
    };
    attr_with(
        vm,
        proto,
        idl,
        reflect_get,
        Some(reflect_set),
        vec![js(content), Value::Number(tag), Value::Number(def), Value::Number(min), Value::Number(max)],
    );
}

fn reflect_get(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
    let slots = callee_slots(vm, c.callee);
    let name = match slots.first() {
        Some(v) => rstr(vm, v)?,
        None => return Ok(Value::Undefined),
    };
    let kind = reflect_kind(&slots);
    let (h, n) = this_node(vm, &c.this, C::Element)?;
    let v = with_doc(vm, &h, n.doc, |d| d.attr(n.id, &name).map(str::to_string))?;
    Ok(match kind {
        Reflect::Str => js(v.as_deref().unwrap_or("")),
        Reflect::Bool => Value::Bool(v.is_some()),
        Reflect::Long(d) => Value::Number(
            v.and_then(|s| parse_int(&s)).filter(|x| i32::try_from(*x).is_ok()).unwrap_or(d as i64) as f64,
        ),
        Reflect::ULong(d) => Value::Number(
            v.and_then(|s| parse_int(&s)).filter(|x| (0..=2147483647).contains(x)).unwrap_or(d as i64) as f64,
        ),
        Reflect::Enum(i) => match ENUMS.get(i as usize).and_then(|spec| enum_value(spec, v.as_deref())) {
            Some(s) => js(s),
            None => Value::Null,
        },
        Reflect::NullToEmpty => js(v.as_deref().unwrap_or("")),
        Reflect::Positive(d) | Reflect::PositiveFallback(d) => Value::Number(
            v.and_then(|s| parse_int(&s)).filter(|x| (1..=2147483647).contains(x)).unwrap_or(d as i64) as f64,
        ),
        Reflect::NonNeg => Value::Number(
            v.and_then(|s| parse_int(&s)).filter(|x| (0..=2147483647).contains(x)).unwrap_or(-1) as f64,
        ),
        // A non-negative integer below min is min, above max is max; else the default.
        Reflect::Clamped(d, lo, hi) => {
            Value::Number(match v.and_then(|s| parse_int(&s)).filter(|x| *x >= 0) {
                Some(x) => x.clamp(lo as i64, hi as i64) as f64,
                None => d as f64,
            })
        }
        Reflect::Action if v.as_deref().is_none_or(str::is_empty) => {
            js(&with_doc(vm, &h, n.doc, |d| d.url.clone())?)
        }
        Reflect::Url | Reflect::Action => match v {
            None => js(""),
            Some(s) => {
                let base = base_url(&h, n.doc);
                let encoding = with_doc(vm, &h, n.doc, |d| d.encoding)?;
                match bb_url::Url::parse_with_base_and_encoding(&s, Some(&base), encoding) {
                    Ok(u) => js(&u.href()),
                    Err(_) => js(&s),
                }
            }
        },
    })
}

fn reflect_set(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
    let slots = callee_slots(vm, c.callee);
    let name = match slots.first() {
        Some(v) => rstr(vm, v)?,
        None => return Ok(Value::Undefined),
    };
    let kind = reflect_kind(&slots);
    let v = match kind {
        Reflect::Bool => {
            if vm.to_boolean(&c.arg(0)) {
                Some(String::new())
            } else {
                None
            }
        }
        Reflect::Long(_) => Some(vm.to_int32(&c.arg(0))?.to_string()),
        // A nullable enumerated attribute: null (or undefined, WebIDL §3.2.6) removes it.
        Reflect::Enum(i)
            if ENUMS.get(i as usize).is_some_and(|s| s.missing.is_none())
                && matches!(c.arg(0), Value::Null | Value::Undefined) =>
        {
            None
        }
        Reflect::NullToEmpty if matches!(c.arg(0), Value::Null) => Some(String::new()),
        Reflect::Positive(d) | Reflect::PositiveFallback(d) => {
            this_node(vm, &c.this, C::Element)?;
            let x = vm.to_uint32(&c.arg(0))?;
            if x == 0 {
                if matches!(kind, Reflect::Positive(_)) {
                    return crate::exception::throw(vm, "IndexSizeError", "the value must be positive");
                }
                Some(d.to_string())
            } else {
                Some(if x > 2147483647 { d } else { x }.to_string())
            }
        }
        Reflect::NonNeg => {
            this_node(vm, &c.this, C::Element)?;
            let x = vm.to_int32(&c.arg(0))?;
            if x < 0 {
                return crate::exception::throw(vm, "IndexSizeError", "the value can't be negative");
            }
            Some(x.to_string())
        }
        Reflect::ULong(d) | Reflect::Clamped(d, _, _) => {
            let x = vm.to_uint32(&c.arg(0))?;
            Some(if x > 2147483647 { d } else { x }.to_string())
        }
        // An iframe's `srcdoc` and a script's `src` may want trusted strings.
        Reflect::Str | Reflect::Url if matches!(name.as_str(), "src" | "srcdoc") => {
            let input = match kind {
                Reflect::Url => Input::from_url(vm, &c.arg(0))?,
                _ => Input::from(vm, &c.arg(0))?,
            };
            let (h, n) = this_node(vm, &c.this, C::Element)?;
            Some(crate::trusted_types::compliant_attribute(vm, &h, n, Namespace::None, &name, &input)?)
        }
        _ => Some(rstr(vm, &c.arg(0))?),
    };
    let (h, n) = this_node(vm, &c.this, C::Element)?;
    // HTML §4.12.5: a placeholder canvas's size belongs to its OffscreenCanvas.
    if matches!(name.as_str(), "width" | "height") && h.canvas.borrow().placeholders.contains_key(&n.pack()) {
        return crate::exception::throw(
            vm,
            "InvalidStateError",
            "the canvas is a placeholder for an OffscreenCanvas",
        );
    }
    crate::mutation::set_or_remove(vm, &h, n, &name, v.as_deref())?;
    Ok(Value::Undefined)
}

/// HTML §2.3.4.1 "rules for parsing integers".
pub fn parse_int(s: &str) -> Option<i64> {
    let t = s.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let (neg, t) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let digits: &str = &t[..t.find(|c: char| !c.is_ascii_digit()).unwrap_or(t.len())];
    if digits.is_empty() {
        return None;
    }
    let v: i64 = digits.parse().ok()?;
    Some(if neg { -v } else { v })
}

// ---- HTMLElement ----

/// Document's `dir` (HTML §3.1.5: the html element's `dir`, limited to known values) and the
/// legacy colour attributes (HTML §16.3.4: the body element's `text`, `link`, `vlink`,
/// `alink` and `bgcolor`, with [LegacyNullToEmptyString]). Without that element the getter
/// gives "" and the setter does nothing.
pub fn setup_document_reflection(vm: &mut Vm, proto: ObjRef) {
    fn target(vm: &mut Vm, c: &NativeCall) -> JsResult<(std::rc::Rc<Host>, Option<NodeRef>, String)> {
        let slots = callee_slots(vm, c.callee);
        let content = match slots.first() {
            Some(v) => rstr(vm, v)?,
            None => String::new(),
        };
        let (h, n) = this_node(vm, &c.this, C::Document)?;
        let el = with_doc(vm, &h, n.doc, |d| {
            if content == "dir" {
                d.document_element().filter(|&e| d.is_html(e, "html"))
            } else {
                d.body().filter(|&b| d.is_html(b, "body"))
            }
        })?;
        Ok((h, el.map(|e| n.with(e)), content))
    }
    fn get(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
        let (h, el, content) = target(vm, &c)?;
        let Some(el) = el else { return Ok(js("")) };
        let v = with_doc(vm, &h, el.doc, |d| d.attr(el.id, &content).unwrap_or("").to_string())?;
        if content == "dir" {
            let v = v.to_ascii_lowercase();
            return Ok(js(if matches!(v.as_str(), "ltr" | "rtl" | "auto") { &v } else { "" }));
        }
        Ok(js(&v))
    }
    fn set(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
        let (h, el, content) = target(vm, &c)?;
        // The colours treat null as ""; dir doesn't.
        let v = if content != "dir" && matches!(c.arg(0), Value::Null) {
            String::new()
        } else {
            rstr(vm, &c.arg(0))?
        };
        if let Some(el) = el {
            crate::mutation::set_or_remove(vm, &h, el, &content, Some(&v))?;
        }
        Ok(Value::Undefined)
    }
    for (idl, content) in [
        ("dir", "dir"),
        ("fgColor", "text"),
        ("linkColor", "link"),
        ("vlinkColor", "vlink"),
        ("alinkColor", "alink"),
        ("bgColor", "bgcolor"),
    ] {
        attr_with(vm, proto, idl, get, Some(set), vec![js(content)]);
    }
}

/// The HTMLOrSVGElement mixin (HTML §3.2.6): `dataset`, `nonce`, `autofocus` and `tabIndex`,
/// on HTML, SVG and MathML elements.
pub fn setup_html_or_svg_element(vm: &mut Vm, proto: ObjRef) {
    reflect(vm, proto, "autofocus", "autofocus", Reflect::Bool);
    crate::nonce::setup(vm, proto);
    attr(
        vm,
        proto,
        "tabIndex",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::Element)?;
            let (v, focusable) = with_doc(vm, &h, n.doc, |d| {
                let v = d.attr(n.id, "tabindex").and_then(parse_int);
                let f = d.element(n.id).is_some_and(|e| {
                    matches!(
                        e.name.as_str(),
                        "a" | "button" | "input" | "select" | "textarea" | "iframe" | "summary"
                    )
                });
                (v, f)
            })?;
            Ok(Value::Number(
                v.filter(|x| i32::try_from(*x).is_ok()).unwrap_or(if focusable { 0 } else { -1 }) as f64,
            ))
        },
        Some(|vm, c| {
            let v = vm.to_int32(&c.arg(0))?;
            let (h, n) = this_node(vm, &c.this, C::Element)?;
            crate::mutation::set_or_remove(vm, &h, n, "tabindex", Some(&v.to_string()))?;
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "dataset",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::Element)?;
            collection(vm, &h, CollKind::Dataset(n), Some((4, n.pack())))
        },
        None,
    );
}

// ---- editing hints (HTML §6.8, editing: autocapitalization, autocorrection, writing
// suggestions) ----

/// The autocapitalize-and-autocorrect inheriting elements (HTML §6.8, autocapitalization).
const AUTO_INHERITING: &[&str] = &["button", "fieldset", "input", "output", "select", "textarea"];

/// An element's "own autocapitalization hint": its `autocapitalize` state ("" for the
/// default state), else its form owner's when it inherits one.
fn own_autocapitalization_hint(d: &bb_dom::Document, el: NodeId) -> &'static str {
    if let Some(v) = d.attr(el, "autocapitalize").filter(|v| !v.is_empty()) {
        return match v.to_ascii_lowercase().as_str() {
            "off" | "none" => "none",
            "words" => "words",
            "characters" => "characters",
            // "on", "sentences", and the invalid value default.
            _ => "sentences",
        };
    }
    if AUTO_INHERITING.iter().any(|n| d.is_html(el, n)) {
        if let Some(form) = d.form_owner(el) {
            return own_autocapitalization_hint(d, form);
        }
    }
    ""
}

/// An element's "used autocorrection state": off for URL, e-mail and password inputs; else
/// its `autocorrect` state (on for "on", "" and invalid values; off for "off"); else its
/// form owner's when it inherits one; else on.
fn autocorrection_on(d: &bb_dom::Document, el: NodeId) -> bool {
    use bb_dom::InputType;
    if d.is_html(el, "input")
        && matches!(d.input_type(el), InputType::Url | InputType::Email | InputType::Password)
    {
        return false;
    }
    if let Some(v) = d.attr(el, "autocorrect") {
        return !v.eq_ignore_ascii_case("off");
    }
    if AUTO_INHERITING.iter().any(|n| d.is_html(el, n)) {
        if let Some(form) = d.form_owner(el) {
            return autocorrection_on(d, form);
        }
    }
    true
}

/// An element's "computed writing suggestions value": "false" if its `writingsuggestions`
/// is "false", or if the attribute is missing (the default state) and its parent element's
/// value is "false"; else "true" ("true", "" and invalid values are the true state).
fn writing_suggestions(d: &bb_dom::Document, el: NodeId) -> bool {
    match d.attr(el, "writingsuggestions") {
        Some(v) => !v.eq_ignore_ascii_case("false"),
        None => d.parent(el).filter(|&p| d.node(p).is_element()).is_none_or(|p| writing_suggestions(d, p)),
    }
}

fn setup_editing_hints(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "autocapitalize",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::HTMLElement)?;
            Ok(js(with_doc(vm, &h, n.doc, |d| own_autocapitalization_hint(d, n.id))?))
        },
        Some(|vm, c| {
            let (h, n) = this_node(vm, &c.this, C::HTMLElement)?;
            let v = rstr(vm, &c.arg(0))?;
            crate::mutation::set_or_remove(vm, &h, n, "autocapitalize", Some(&v))?;
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "autocorrect",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::HTMLElement)?;
            Ok(Value::Bool(with_doc(vm, &h, n.doc, |d| autocorrection_on(d, n.id))?))
        },
        Some(|vm, c| {
            let (h, n) = this_node(vm, &c.this, C::HTMLElement)?;
            let on = vm.to_boolean(&c.arg(0));
            crate::mutation::set_or_remove(vm, &h, n, "autocorrect", Some(if on { "on" } else { "off" }))?;
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "writingSuggestions",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::HTMLElement)?;
            let on = with_doc(vm, &h, n.doc, |d| writing_suggestions(d, n.id))?;
            Ok(js(if on { "true" } else { "false" }))
        },
        Some(|vm, c| {
            let (h, n) = this_node(vm, &c.this, C::HTMLElement)?;
            let v = rstr(vm, &c.arg(0))?;
            crate::mutation::set_or_remove(vm, &h, n, "writingsuggestions", Some(&v))?;
            Ok(Value::Undefined)
        }),
    );
}

pub fn setup_html_element(vm: &mut Vm, proto: ObjRef) {
    setup_editing_hints(vm, proto);
    reflect(vm, proto, "inputMode", "inputmode", Reflect::Enum(enums::INPUT_MODE));
    reflect(vm, proto, "headingOffset", "headingoffset", Reflect::Clamped(0, 0, 8));
    reflect(vm, proto, "headingReset", "headingreset", Reflect::Bool);
    reflect(vm, proto, "enterKeyHint", "enterkeyhint", Reflect::Enum(enums::ENTER_KEY_HINT));
    for (idl, content) in [("title", "title"), ("lang", "lang"), ("accessKey", "accesskey")] {
        reflect(vm, proto, idl, content, Reflect::Str);
    }
    reflect(vm, proto, "hidden", "hidden", Reflect::Bool);
    reflect(vm, proto, "inert", "inert", Reflect::Bool);
    setup_html_or_svg_element(vm, proto);
    attr(
        vm,
        proto,
        "dir",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::HTMLElement)?;
            let v = with_doc(vm, &h, n.doc, |d| d.attr(n.id, "dir").unwrap_or("").to_ascii_lowercase())?;
            Ok(js(if matches!(v.as_str(), "ltr" | "rtl" | "auto") { &v } else { "" }))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, n) = this_node(vm, &c.this, C::HTMLElement)?;
            crate::mutation::set_or_remove(vm, &h, n, "dir", Some(&v))?;
            Ok(Value::Undefined)
        }),
    );
    setup_editing_attrs(vm, proto);
    crate::popover::setup_html_element(vm, proto);
    attr(vm, proto, "innerText", inner_text_get, Some(inner_text_set));
    attr(vm, proto, "outerText", inner_text_get, Some(outer_text_set));
    op(vm, proto, "click", 0, |vm, c| {
        let (h, n) = this_node(vm, &c.this, C::HTMLElement)?;
        // HTML §6.5.3 click(): a disabled form control gets none.
        if with_doc(vm, &h, n.doc, |d| crate::forms::is_disabled_control(d, n.id))? {
            return Ok(Value::Undefined);
        }
        crate::events::fire_synthetic_click(vm, &h, n, false, Default::default())?;
        Ok(Value::Undefined)
    });
    crate::focus::setup_element(vm, proto);
    crate::events::setup_event_handlers(vm, proto);
    crate::css::setup_inline_style(vm, proto);
    if let Ok(h) = host(vm) {
        let ep = h.proto(C::Element);
        crate::css::setup_element_geometry(vm, ep, proto);
    }
}

/// A getter returning the child text content (DOM §4.4) of `this`.
fn child_text_get(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
    let (h, n) = this_node(vm, &c.this, C::HTMLElement)?;
    Ok(js(&with_doc(vm, &h, n.doc, |d| d.child_text(n.id))?))
}

/// Set content attribute `name` of `this` to `v`.
fn set_attr_of_this(vm: &mut Vm, c: &NativeCall, name: &str, v: &str) -> JsResult<Value> {
    let (h, n) = this_node(vm, &c.this, C::HTMLElement)?;
    crate::mutation::set_or_remove(vm, &h, n, name, Some(v))?;
    Ok(Value::Undefined)
}

/// The contenteditable state of `el` (HTML §6.8.1): Some("true" | "false" | "plaintext-only"),
/// or None for the inherit state.
fn editable_state(d: &Document, el: NodeId) -> Option<&'static str> {
    let v = d.attr(el, "contenteditable")?;
    if v.is_empty() || v.eq_ignore_ascii_case("true") {
        Some("true")
    } else if v.eq_ignore_ascii_case("false") {
        Some("false")
    } else if v.eq_ignore_ascii_case("plaintext-only") {
        Some("plaintext-only")
    } else {
        None
    }
}

/// Whether `el` is editable or an editing host (HTML §6.8.1): the nearest HTML element ancestor
/// (inclusive) with a contenteditable state other than inherit decides.
fn is_content_editable(d: &Document, el: NodeId) -> bool {
    let mut x = Some(el);
    while let Some(e) = x {
        if d.element(e).is_some_and(|el| el.ns == Namespace::Html) {
            if let Some(s) = editable_state(d, e) {
                return s != "false";
            }
        }
        x = d.parent(e).filter(|&p| d.element(p).is_some());
    }
    false
}

/// HTMLElement's translate, draggable, spellcheck, contentEditable and isContentEditable.
fn setup_editing_attrs(vm: &mut Vm, proto: ObjRef) {
    // HTML §3.2.6.4 the translate attribute: "yes" or "" is the yes state, "no" the no state;
    // otherwise the parent element's translation mode (yes at the root).
    attr(
        vm,
        proto,
        "translate",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::HTMLElement)?;
            let yes = with_doc(vm, &h, n.doc, |d| {
                let mut x = Some(n.id);
                while let Some(e) = x {
                    match d.attr(e, "translate").map(str::to_ascii_lowercase).as_deref() {
                        Some("yes" | "") => return true,
                        Some("no") => return false,
                        _ => {}
                    }
                    x = d.parent(e).filter(|&p| d.element(p).is_some());
                }
                true
            })?;
            Ok(Value::Bool(yes))
        },
        Some(|vm, c| {
            let on = vm.to_boolean(&c.arg(0));
            set_attr_of_this(vm, &c, "translate", if on { "yes" } else { "no" })
        }),
    );
    // HTML §6.11.7 the draggable attribute: "true" or "false" (ASCII case-insensitive);
    // otherwise images and links with an href are draggable by default.
    attr(
        vm,
        proto,
        "draggable",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::HTMLElement)?;
            let v = with_doc(vm, &h, n.doc, |d| match d.attr(n.id, "draggable") {
                Some(v) if v.eq_ignore_ascii_case("true") => true,
                Some(v) if v.eq_ignore_ascii_case("false") => false,
                _ => d.is_html(n.id, "img") || (d.is_html(n.id, "a") && d.attr(n.id, "href").is_some()),
            })?;
            Ok(Value::Bool(v))
        },
        Some(|vm, c| {
            let on = vm.to_boolean(&c.arg(0));
            set_attr_of_this(vm, &c, "draggable", if on { "true" } else { "false" })
        }),
    );
    // HTML §6.8.4 spelling and grammar checking: "" or "true" is the true state, "false" the
    // false state; the default state follows the parent element (checked at the root).
    attr(
        vm,
        proto,
        "spellcheck",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::HTMLElement)?;
            let on = with_doc(vm, &h, n.doc, |d| {
                let mut x = Some(n.id);
                while let Some(e) = x {
                    match d.attr(e, "spellcheck") {
                        Some(v) if v.is_empty() || v.eq_ignore_ascii_case("true") => return true,
                        Some(v) if v.eq_ignore_ascii_case("false") => return false,
                        _ => {}
                    }
                    x = d.parent(e).filter(|&p| d.element(p).is_some());
                }
                true
            })?;
            Ok(Value::Bool(on))
        },
        Some(|vm, c| {
            let on = vm.to_boolean(&c.arg(0));
            set_attr_of_this(vm, &c, "spellcheck", if on { "true" } else { "false" })
        }),
    );
    // HTML §6.8.1 contentEditable: the state's keyword or "inherit"; setting "inherit" removes
    // the attribute, other keywords are set in lowercase, anything else is a SyntaxError.
    attr(
        vm,
        proto,
        "contentEditable",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::HTMLElement)?;
            let s = with_doc(vm, &h, n.doc, |d| editable_state(d, n.id))?;
            Ok(js(s.unwrap_or("inherit")))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?.to_ascii_lowercase();
            let (h, n) = this_node(vm, &c.this, C::HTMLElement)?;
            match v.as_str() {
                "inherit" => crate::mutation::set_or_remove(vm, &h, n, "contenteditable", None)?,
                "true" | "false" | "plaintext-only" => {
                    crate::mutation::set_or_remove(vm, &h, n, "contenteditable", Some(&v))?
                }
                _ => {
                    return throw(
                        vm,
                        "SyntaxError",
                        "contentEditable must be true, false, plaintext-only or inherit",
                    )
                }
            }
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "isContentEditable",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::HTMLElement)?;
            Ok(Value::Bool(with_doc(vm, &h, n.doc, |d| is_content_editable(d, n.id))?))
        },
        None,
    );
}

/// innerText without layout: the text content, with `<br>` as a line break (HTML §3.2.7,
/// approximated: no CSS-dependent spacing).
fn inner_text_get(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
    let (h, n) = this_node(vm, &c.this, C::HTMLElement)?;
    let s = with_doc(vm, &h, n.doc, |d| {
        let mut s = String::new();
        for x in d.descendants(n.id) {
            match &d.node(x).data {
                NodeData::Text(t) => {
                    let in_hidden = d.ancestors(x).take_while(|&a| a != n.id).any(|a| {
                        d.element(a).is_some_and(|e| {
                            matches!(e.name.as_str(), "script" | "style" | "template" | "head")
                        })
                    });
                    if !in_hidden {
                        s.push_str(t);
                    }
                }
                NodeData::Element(e) if e.name == "br" => s.push('\n'),
                _ => {}
            }
        }
        s
    })?;
    Ok(js(&s))
}

/// HTML §3.2.7 "rendered text fragment": text with `<br>` for line breaks.
fn text_fragment(d: &mut Document, text: &str) -> NodeId {
    let frag = d.create_fragment();
    let mut first = true;
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if !first {
            let br = d.create_html_element("br");
            d.append_child(frag, br);
        }
        first = false;
        if !line.is_empty() {
            let t = d.create_text(line);
            d.append_child(frag, t);
        }
    }
    frag
}

fn inner_text_set(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
    let v = rstr_null_empty(vm, &c.arg(0))?;
    let (h, n) = this_node(vm, &c.this, C::HTMLElement)?;
    let frag = with_doc_mut(vm, &h, n.doc, |d| text_fragment(d, &v))?;
    tree::replace_all(vm, &h, Some(n.with(frag)), n)?;
    Ok(Value::Undefined)
}

/// The setters of a script element's `innerText`, `textContent` and `text` (HTML §4.12.1): what
/// they put there may run.
fn script_text_set(vm: &mut Vm, c: NativeCall, name: &str) -> JsResult<Value> {
    // (`textContent` is nullable, `innerText` [LegacyNullToEmptyString].)
    let input = match (name, c.arg(0)) {
        ("textContent", Value::Undefined) => Input::string(""),
        ("text", v) => Input::from(vm, &v)?,
        (_, v) => Input::from_nullable(vm, &v)?,
    };
    let (h, n) = this_node(vm, &c.this, C::HTMLScriptElement)?;
    let sink = format!("HTMLScriptElement {name}");
    let text = crate::trusted_types::compliant_in(vm, &h, n.doc, Type::Script, &input, &sink)?;
    crate::trusted_types::trust_script(&h, n, &text);
    let c = NativeCall { args: vec![js(&text)], ..c };
    match name {
        "innerText" => inner_text_set(vm, c),
        _ => crate::dom::text_content_set(vm, c),
    }
}

fn outer_text_set(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
    let v = rstr_null_empty(vm, &c.arg(0))?;
    let (h, n) = this_node(vm, &c.this, C::HTMLElement)?;
    let Some(parent) = with_doc(vm, &h, n.doc, |d| d.parent(n.id))? else {
        return throw(vm, "NoModificationAllowedError", "the element has no parent");
    };
    let frag = with_doc_mut(vm, &h, n.doc, |d| text_fragment(d, &v))?;
    tree::replace(vm, &h, n, n.with(frag), n.with(parent))?;
    Ok(Value::Undefined)
}

// ---- serialization and fragment parsing ----

/// HTML §13.3 "serialize the children" of `id` (a template's contents for a template).
fn serialize_children(d: &Document, id: NodeId) -> String {
    let src = d.template_of(id).unwrap_or(id);
    d.children(src).map(|k| bb_dom::serialize_html(d, k)).collect()
}

pub fn inner_html_get(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
    let (h, n) = this_node(vm, &c.this, C::Node)?;
    if crate::xml::in_xml_document(&h, n) {
        return Ok(js(&crate::xml::serialize_markup(vm, &h, n, true)?));
    }
    let s = with_doc(vm, &h, n.doc, |d| serialize_children(d, n.id))?;
    Ok(js(&s))
}

pub fn outer_html_get(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
    let (h, n) = this_node(vm, &c.this, C::Element)?;
    if crate::xml::in_xml_document(&h, n) {
        return Ok(js(&crate::xml::serialize_markup(vm, &h, n, false)?));
    }
    let s = with_doc(vm, &h, n.doc, |d| bb_dom::serialize_html(d, n.id))?;
    Ok(js(&s))
}

/// HTML §8.5.2 "fragment parsing algorithm steps" for the legacy members (innerHTML and the
/// like), with `context`: the nodes, imported into document `doc` as a fragment. The scripts in
/// it never run (they are marked "already started") unless `options` let them. (Those are the
/// member's own, or those that a Trusted Types policy gave it.)
pub(crate) fn parse_fragment_into(
    vm: &mut Vm,
    h: &Host,
    doc: u32,
    context: NodeRef,
    markup: &str,
    options: &crate::html_insert::Options,
) -> JsResult<NodeRef> {
    // XML documents use the XML fragment parsing algorithm (HTML §13.4).
    if !crate::dom::is_html_doc(h, doc) {
        return crate::xml::parse_fragment(vm, h, doc, context, markup);
    }
    let config = crate::sanitizer::config_from_options(vm, options.sanitizer.as_ref(), false)?;
    parse_html_fragment(vm, h, doc, context, markup, options.run_scripts, false, config.as_ref())
}

/// HTML §8.5.2 "fragment parsing algorithm steps" for the HTML insertion methods (not the
/// legacy ones): the HTML fragment parser even in an XML document, declarative shadow roots
/// allowed, the result sanitized with `sanitizer` if there is one (see `sanitizer.rs`), and
/// its scripts able to run when inserted if `run_scripts`.
pub fn parse_fragment_for_insertion(
    vm: &mut Vm,
    h: &Host,
    doc: u32,
    context: NodeRef,
    markup: &str,
    run_scripts: bool,
    sanitizer: Option<&crate::sanitizer::Config>,
) -> JsResult<NodeRef> {
    parse_html_fragment(vm, h, doc, context, markup, run_scripts, true, sanitizer)
}

#[allow(clippy::too_many_arguments)]
fn parse_html_fragment(
    vm: &mut Vm,
    h: &Host,
    doc: u32,
    context: NodeRef,
    markup: &str,
    scripts_run: bool,
    shadow_roots: bool,
    sanitizer: Option<&crate::sanitizer::Config>,
) -> JsResult<NodeRef> {
    let (ns, name) = with_doc(vm, h, context.doc, |d| {
        d.element(context.id).map_or((Namespace::Html, "body".to_string()), |e| (e.ns, e.name.clone()))
    })?;
    let (mut src, root, eof_scripts) =
        bb_html::tree_builder::TreeBuilder::parse_fragment_scripts(markup, ns, &name, shadow_roots);
    if let Some(config) = sanitizer {
        crate::sanitizer::sanitize(&mut src, root, config);
    }
    let before = with_doc(vm, h, doc, |d| d.len())?;
    let (frag, pairs) = with_doc_mut(vm, h, doc, |d| {
        let frag = d.create_fragment();
        let mut all = Vec::new();
        let kids: Vec<NodeId> = src.children(root).collect();
        for k in kids {
            let (copy, pairs) = d.import_node(&src, k, true);
            d.append_child(frag, copy);
            all.extend(pairs);
        }
        (frag, all)
    })?;
    // Scripts stay unable to run unless asked for; the ones the end of the input closed
    // never run (they are already started). The fragment parser sets "force async" to false,
    // except for scripts it parses to run (`runScripts`), which run as async ones.
    let scripts: Vec<u64> = with_doc(vm, h, doc, |d| {
        pairs
            .iter()
            .filter(|(old, new)| d.is_html(*new, "script") && (!scripts_run || eof_scripts.contains(old)))
            .map(|(_, new)| NodeRef { doc, id: *new }.pack())
            .collect()
    })?;
    if !scripts_run {
        h.unforced_scripts.borrow_mut().extend(scripts.iter().copied());
    }
    if scripts_run {
        for &(_, new) in pairs.iter().filter(|(old, _)| !eof_scripts.contains(old)) {
            if with_doc(vm, h, doc, |d| d.is_html(new, "script"))? {
                crate::loader::trust_parsed(vm, h, NodeRef { doc, id: new });
            }
        }
    }
    h.started_scripts.borrow_mut().extend(scripts);
    // The parser appended their attributes: details elements' steps run.
    crate::violation::fragment_parsed(vm, h, doc, before)?;
    crate::details::parsed(vm, h, doc, before);
    crate::dialog::parsed(h, doc, before);
    let fragment = NodeRef { doc, id: frag };
    let template = with_doc(vm, h, context.doc, |document| document.is_html(context.id, "template"))?;
    if !template {
        crate::ce::fragment_parsed(vm, h, fragment, context)?;
    }
    Ok(fragment)
}

/// Range.createContextualFragment (HTML "DOM parsing and serialization APIs"): parse
/// `markup` in the context of `node` (the range's start node). Unlike innerHTML, its
/// scripts run when the fragment is inserted.
pub(crate) fn create_contextual_fragment(
    vm: &mut Vm,
    h: &Host,
    node: NodeRef,
    markup: &Input,
) -> JsResult<NodeRef> {
    let sink = "Range createContextualFragment";
    let (markup, options) = crate::trusted_types::compliant_markup(vm, h, node, markup, sink, true)?;
    // Steps 1–5: the context element.
    let element = with_doc(vm, h, node.doc, |d| match &d.node(node.id).data {
        NodeData::Element(_) => Some(node.id),
        NodeData::Text(_) | NodeData::Comment(_) => d.parent(node.id).filter(|&p| d.element(p).is_some()),
        _ => None,
    })?;
    let is_html_root = match element {
        Some(e) => {
            with_doc(vm, h, node.doc, |d| crate::dom::is_html_doc(h, node.doc) && d.is_html(e, "html"))?
        }
        None => true,
    };
    let context = match element {
        Some(e) if !is_html_root => node.with(e),
        _ => node.with(with_doc_mut(vm, h, node.doc, |d| d.create_html_element("body"))?),
    };
    crate::ce::with_reactions(vm, h, |vm| parse_fragment_into(vm, h, node.doc, context, &markup, &options))
}

pub fn inner_html_set(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
    let v = Input::from_nullable(vm, &c.arg(0))?;
    let (h, n) = this_node(vm, &c.this, C::Node)?;
    crate::ce::with_reactions(vm, &h, |vm| {
        let (v, options) = crate::trusted_types::compliant_markup(vm, &h, n, &v, "Element innerHTML", false)?;
        let frag = parse_fragment_into(vm, &h, n.doc, n, &v, &options)?;
        let target = with_doc(vm, &h, n.doc, |d| d.template_of(n.id))?.map_or(n, |t| n.with(t));
        tree::replace_all(vm, &h, Some(frag), target)?;
        Ok(Value::Undefined)
    })
}

pub fn outer_html_set(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
    let v = Input::from_nullable(vm, &c.arg(0))?;
    let (h, n) = this_node(vm, &c.this, C::Element)?;
    let (v, options) = crate::trusted_types::compliant_markup(vm, &h, n, &v, "Element outerHTML", false)?;
    let Some(parent) = with_doc(vm, &h, n.doc, |d| d.parent(n.id))? else { return Ok(Value::Undefined) };
    let parent_kind = with_doc(vm, &h, n.doc, |d| match d.node(parent).data {
        NodeData::Document => 0,
        NodeData::DocumentFragment => 1,
        _ => 2,
    })?;
    if parent_kind == 0 {
        return throw(vm, "NoModificationAllowedError", "can't replace the document element this way");
    }
    let context = if parent_kind == 1 {
        let body = with_doc_mut(vm, &h, n.doc, |d| d.create_html_element("body"))?;
        n.with(body)
    } else {
        n.with(parent)
    };
    crate::ce::with_reactions(vm, &h, |vm| {
        let frag = parse_fragment_into(vm, &h, n.doc, context, &v, &options)?;
        tree::replace(vm, &h, n, frag, n.with(parent))?;
        Ok(Value::Undefined)
    })
}

pub fn insert_adjacent_html(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
    let w = rstr(vm, &c.arg(0))?.to_ascii_lowercase();
    let markup = Input::from(vm, &c.arg(1))?;
    let (h, n) = this_node(vm, &c.this, C::Element)?;
    let sink = "Element insertAdjacentHTML";
    let (markup, options) = crate::trusted_types::compliant_markup(vm, &h, n, &markup, sink, false)?;
    let parent = with_doc(vm, &h, n.doc, |d| d.parent(n.id))?;
    let context = match w.as_str() {
        "beforebegin" | "afterend" => {
            let ok = parent.is_some_and(|p| p != Document::ROOT)
                && with_doc(vm, &h, n.doc, |d| {
                    parent.is_some_and(|p| !matches!(d.node(p).data, NodeData::Document))
                })?;
            if !ok {
                return throw(vm, "NoModificationAllowedError", "the element has no parent element");
            }
            n.with(parent.unwrap_or(Document::ROOT))
        }
        "afterbegin" | "beforeend" => n,
        _ => {
            return throw(
                vm,
                "SyntaxError",
                "the position must be beforebegin, afterbegin, beforeend or afterend",
            )
        }
    };
    crate::ce::with_reactions(vm, &h, |vm| {
        let frag = parse_fragment_into(vm, &h, n.doc, context, &markup, &options)?;
        crate::dom::insert_adjacent(vm, &h, n, &w, frag)?;
        Ok(Value::Undefined)
    })
}

// ---- dataset ----

fn dataset_element(kind: &CollKind) -> Option<NodeRef> {
    match kind {
        CollKind::Dataset(n) => Some(*n),
        _ => None,
    }
}

/// The supported property names of a DOMStringMap and their values (HTML §3.2.6.6).
pub fn dataset_names(h: &Host, kind: &CollKind) -> Vec<(String, String)> {
    let Some(n) = dataset_element(kind) else { return Vec::new() };
    let docs = h.docs.borrow();
    let Some(e) = docs.get(n.doc as usize).and_then(|d| d.element(n.id)) else { return Vec::new() };
    let mut out = Vec::new();
    for a in &e.attrs {
        if a.ns != Namespace::None
            || !a.name.starts_with("data-")
            || a.name.chars().any(|c| c.is_ascii_uppercase())
        {
            continue;
        }
        let mut name = String::new();
        let mut cs = a.name["data-".len()..].chars().peekable();
        while let Some(c) = cs.next() {
            if c == '-' {
                if let Some(&nx) = cs.peek() {
                    if nx.is_ascii_lowercase() {
                        name.push(nx.to_ascii_uppercase());
                        cs.next();
                        continue;
                    }
                }
            }
            name.push(c);
        }
        out.push((name, a.value.clone()));
    }
    out
}

/// A dataset name as its content attribute (HTML §3.2.6.6 setter steps 1–4).
fn data_attr_name(vm: &mut Vm, name: &str) -> JsResult<String> {
    let cs: Vec<char> = name.chars().collect();
    if cs.windows(2).any(|w| w[0] == '-' && w[1].is_ascii_lowercase()) {
        return throw(vm, "SyntaxError", "a dataset name can't contain '-' followed by a lowercase letter");
    }
    let mut out = String::from("data-");
    for c in cs {
        if c.is_ascii_uppercase() {
            out.push('-');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    if !crate::dom::valid_attribute_local_name(&out) {
        return throw(vm, "InvalidCharacterError", "not a valid attribute name");
    }
    Ok(out)
}

pub fn dataset_set(vm: &mut Vm, h: &Host, kind: &CollKind, name: &str, v: &str) -> JsResult<bool> {
    let Some(n) = dataset_element(kind) else { return Ok(false) };
    let a = data_attr_name(vm, name)?;
    crate::mutation::set_or_remove(vm, h, n, &a, Some(v))?;
    Ok(true)
}

pub fn dataset_define(
    vm: &mut Vm,
    h: &Host,
    kind: &CollKind,
    k: &PropKey,
    d: &PropDesc,
) -> JsResult<Option<bool>> {
    if matches!(k, PropKey::Sym(_)) {
        return Ok(None);
    }
    if d.get.is_some() || d.set.is_some() {
        return Ok(Some(false));
    }
    let v = match &d.value {
        Some(v) => rstr(vm, v)?,
        None => return Ok(Some(false)),
    };
    dataset_set(vm, h, kind, &k.display(), &v).map(Some)
}

pub fn dataset_delete(vm: &mut Vm, h: &Host, kind: &CollKind, k: &PropKey) -> JsResult<Option<bool>> {
    if matches!(k, PropKey::Sym(_)) {
        return Ok(None);
    }
    let Some(n) = dataset_element(kind) else { return Ok(None) };
    let name = k.display();
    if !dataset_names(h, kind).iter().any(|x| x.0 == name) {
        return Ok(None);
    }
    let Ok(a) = data_attr_name(vm, &name) else { return Ok(Some(true)) };
    crate::mutation::set_or_remove(vm, h, n, &a, None)?;
    Ok(Some(true))
}

// ---- HTMLHyperlinkElementUtils (HTML §4.6.4) ----

/// The element's URL: its href parsed against the document's base (None if it has none or
/// it doesn't parse).
fn hyperlink_url(
    vm: &mut Vm,
    c: &NativeCall,
) -> JsResult<(std::rc::Rc<Host>, NodeRef, Option<bb_url::Url>, Option<String>)> {
    let (h, n) = this_node(vm, &c.this, C::Element)?;
    if !with_doc(vm, &h, n.doc, |d| is_hyperlink(d, n.id))? {
        return vm.type_error("Illegal invocation: not a hyperlink element");
    }
    let (url, href) = link_url(vm, &h, n)?;
    Ok((h, n, url, href))
}

/// Whether `n` is an element with HyperlinkElementUtils: an HTML `a` or `area`, or an SVG or
/// MathML `a`.
pub(crate) fn is_hyperlink(d: &bb_dom::Document, n: bb_dom::NodeId) -> bool {
    use bb_dom::Namespace;
    d.element(n).is_some_and(|e| match e.ns {
        Namespace::Html => matches!(e.name.as_str(), "a" | "area"),
        Namespace::Svg | Namespace::MathMl => e.name == "a",
        _ => false,
    })
}

/// A hyperlink element's `href` attribute (SVG 2 §16.1.2: an SVG one's `xlink:href` when it
/// has no `href`).
pub(crate) fn link_href(d: &bb_dom::Document, n: bb_dom::NodeId) -> Option<&str> {
    let e = d.element(n)?;
    let xlink = || e.attr_ns(bb_dom::Namespace::XLink, "href").filter(|_| e.ns == bb_dom::Namespace::Svg);
    e.attr("href").or_else(xlink)
}

/// Hyperlink element `n`'s URL and `href` attribute.
pub(crate) fn link_url(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<(Option<bb_url::Url>, Option<String>)> {
    let (href, encoding) = with_doc(vm, h, n.doc, |d| (link_href(d, n.id).map(str::to_string), d.encoding))?;
    let base = base_url(h, n.doc);
    let url = href
        .as_deref()
        .and_then(|v| bb_url::Url::parse_with_base_and_encoding(v, Some(&base), encoding).ok());
    Ok((url, href))
}

fn hyperlink_get(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
    let part = match callee_slots(vm, c.callee).first() {
        Some(v) => rstr(vm, v)?,
        None => String::new(),
    };
    let (_, _, url, href) = hyperlink_url(vm, &c)?;
    let Some(u) = url else {
        // HTML §4.6.4: without a URL, href is the attribute and protocol is ":".
        return Ok(js(match part.as_str() {
            "href" => href.as_deref().unwrap_or(""),
            "protocol" => ":",
            _ => "",
        }));
    };
    let s = match part.as_str() {
        "href" => u.href(),
        "origin" => u.origin().serialize(),
        "protocol" => u.protocol(),
        "username" => u.username().to_string(),
        "password" => u.password().to_string(),
        "host" => u.host_with_port(),
        "hostname" => u.hostname(),
        "port" => u.port().map(|p| p.to_string()).unwrap_or_default(),
        "pathname" => u.pathname(),
        "search" => u.search(),
        "hash" => u.hash(),
        _ => String::new(),
    };
    Ok(js(&s))
}

fn hyperlink_set(vm: &mut Vm, c: NativeCall) -> JsResult<Value> {
    let part = match callee_slots(vm, c.callee).first() {
        Some(v) => rstr(vm, v)?,
        None => String::new(),
    };
    let v = rstr(vm, &c.arg(0))?;
    let (h, n, url, _) = hyperlink_url(vm, &c)?;
    if part == "href" {
        crate::mutation::set_or_remove(vm, &h, n, "href", Some(&v))?;
        return Ok(Value::Undefined);
    }
    // Without a URL (or with an opaque path, for most parts) nothing changes.
    let Some(mut u) = url else { return Ok(Value::Undefined) };
    match part.as_str() {
        "protocol" => u.set_protocol(&v),
        "username" => u.set_username(&v),
        "password" => u.set_password(&v),
        "host" => u.set_host(&v),
        "hostname" => u.set_hostname(&v),
        "port" => u.set_port(&v),
        "pathname" => u.set_pathname(&v),
        // HTML §4.6.4: the basic URL parser with the query state override, so UTF-8 (only
        // parsing the href attribute uses the document's encoding).
        "search" => u.set_search(&v),
        "hash" => u.set_hash(&v),
        _ => return Ok(Value::Undefined),
    }
    let href = u.href();
    crate::mutation::set_or_remove(vm, &h, n, "href", Some(&href))?;
    Ok(Value::Undefined)
}

pub(crate) fn setup_hyperlink_utils(vm: &mut Vm, proto: ObjRef) {
    for part in ["protocol", "username", "password", "host", "hostname", "port", "pathname", "search", "hash"]
    {
        attr_with(vm, proto, part, hyperlink_get, Some(hyperlink_set), vec![js(part)]);
    }
    attr_with(vm, proto, "origin", hyperlink_get, None, vec![js("origin")]);
    reflect(vm, proto, "hreflang", "hreflang", Reflect::Str);
    reflect(vm, proto, "type", "type", Reflect::Str);
}

/// `href` of a hyperlink element whose attribute it is.
pub(crate) fn setup_href(vm: &mut Vm, proto: ObjRef) {
    attr_with(vm, proto, "href", hyperlink_get, Some(hyperlink_set), vec![js("href")]);
}

/// `href` and the stringifier (HTMLHyperlinkElementUtils).
fn setup_html_hyperlink_utils(vm: &mut Vm, proto: ObjRef) {
    setup_href(vm, proto);
    let f = bb_js::vm::realm::native_with(vm, "toString", 0, hyperlink_get, false, vec![js("href")]);
    vm.heap.obj_mut(proto).props.insert(
        PropKey::lit("toString"),
        bb_js::vm::heap::Prop {
            slot: bb_js::vm::heap::Slot::Data(Value::Object(f)),
            writable: true,
            enumerable: true,
            configurable: true,
        },
    );
}

// ---- element interfaces ----

pub fn setup_element_interface(vm: &mut Vm, c: C, proto: ObjRef) {
    use Reflect::*;
    if matches!(c, C::HTMLBodyElement | C::HTMLFrameSetElement) {
        crate::events::setup_body_handlers(vm, proto);
    }
    let s = |vm: &mut Vm, names: &[&str]| {
        for n in names {
            reflect(vm, proto, n, &n.to_ascii_lowercase(), Str);
        }
    };
    match c {
        C::HTMLAnchorElement | C::HTMLAreaElement => {
            crate::collections::setup_rel_list(vm, proto);
            setup_html_hyperlink_utils(vm, proto);
            setup_hyperlink_utils(vm, proto);
            s(vm, &["target", "download", "ping", "rel", "referrerPolicy"]);
            if c == C::HTMLAreaElement {
                s(vm, &["alt", "coords", "shape"]);
            }
            // HTML §4.6.3: text is the element's descendant text content; setting it is
            // string replace all.
            attr(vm, proto, "text", crate::dom::text_content_get, Some(crate::dom::text_content_set));
        }
        // HTML §4.2.2: text is the child text content; setting it is string replace all.
        C::HTMLTitleElement => attr(vm, proto, "text", child_text_get, Some(crate::dom::text_content_set)),
        C::HTMLImageElement => {
            reflect(vm, proto, "src", "src", Url);
            s(
                vm,
                &[
                    "alt",
                    "srcset",
                    "sizes",
                    "crossOrigin",
                    "useMap",
                    "referrerPolicy",
                    "decoding",
                    "loading",
                    "name",
                    "align",
                    "border",
                ],
            );
            reflect(vm, proto, "isMap", "ismap", Bool);
            // width, height, complete, naturalWidth/Height, currentSrc, decode().
            crate::image::setup(vm, proto);
        }
        C::HTMLScriptElement => {
            crate::collections::setup_blocking(vm, proto);
            reflect(vm, proto, "src", "src", Url);
            s(vm, &["type", "charset", "crossOrigin", "integrity", "referrerPolicy", "event"]);
            reflect(vm, proto, "htmlFor", "for", Str);
            // The interface has its own of these, which take trusted strings.
            attr(vm, proto, "innerText", inner_text_get, Some(|vm, c| script_text_set(vm, c, "innerText")));
            attr(
                vm,
                proto,
                "textContent",
                crate::dom::text_content_get,
                Some(|vm, c| script_text_set(vm, c, "textContent")),
            );
            // HTML §4.12.1 async: true when "force async" is or the attribute is present; the
            // setter clears "force async".
            attr(
                vm,
                proto,
                "async",
                |vm, c| {
                    let (h, n) = this_node(vm, &c.this, C::HTMLScriptElement)?;
                    let forced = !h.unforced_scripts.borrow().contains(&n.pack());
                    Ok(Value::Bool(forced || with_doc(vm, &h, n.doc, |d| d.attr(n.id, "async").is_some())?))
                },
                Some(|vm, c| {
                    let on = vm.to_boolean(&c.arg(0));
                    let (h, n) = this_node(vm, &c.this, C::HTMLScriptElement)?;
                    h.unforced_scripts.borrow_mut().insert(n.pack());
                    crate::mutation::set_or_remove(vm, &h, n, "async", on.then_some(""))?;
                    Ok(Value::Undefined)
                }),
            );
            reflect(vm, proto, "defer", "defer", Bool);
            reflect(vm, proto, "noModule", "nomodule", Bool);
            // HTML §4.12.1: text is the child text content; setting it is string replace all.
            attr(vm, proto, "text", child_text_get, Some(|vm, c| script_text_set(vm, c, "text")));
        }
        C::HTMLLinkElement => {
            crate::collections::setup_blocking(vm, proto);
            crate::collections::setup_rel_list(vm, proto);
            crate::preload::setup_as(vm, proto);
            reflect(vm, proto, "href", "href", Url);
            s(vm, &["rel", "media", "hreflang", "type", "crossOrigin", "integrity", "referrerPolicy"]);
            crate::collections::setup_sizes(vm, proto);
            reflect(vm, proto, "disabled", "disabled", Bool);
            attr(vm, proto, "sheet", crate::cssom::owner_sheet, None);
        }
        C::HTMLInputElement => {
            s(
                vm,
                &[
                    "name",
                    "accept",
                    "alt",
                    "dirName",
                    "max",
                    "min",
                    "pattern",
                    "placeholder",
                    "step",
                    "formEnctype",
                    "formMethod",
                    "formTarget",
                ],
            );
            reflect(vm, proto, "src", "src", Url);
            reflect(vm, proto, "formAction", "formaction", Action);
            for b in ["disabled", "required", "readOnly", "multiple", "autofocus", "formNoValidate"] {
                reflect(vm, proto, b, &b.to_ascii_lowercase(), Bool);
            }
            reflect(vm, proto, "defaultChecked", "checked", Bool);
            reflect(vm, proto, "defaultValue", "value", Str);
            reflect(vm, proto, "size", "size", ULong(20));
            reflect(vm, proto, "maxLength", "maxlength", NonNeg);
            reflect(vm, proto, "minLength", "minlength", NonNeg);
            crate::forms::setup_input(vm, proto);
            crate::forms::setup_autocomplete(vm, proto);
            crate::popover::setup_invoker(vm, proto);
            crate::collections::setup_labels(vm, proto);
        }
        C::HTMLButtonElement => {
            s(vm, &["name", "value", "formEnctype", "formMethod", "formTarget"]);
            reflect(vm, proto, "formAction", "formaction", Action);
            reflect(vm, proto, "disabled", "disabled", Bool);
            reflect(vm, proto, "formNoValidate", "formnovalidate", Bool);
            crate::forms::setup_button(vm, proto);
            crate::popover::setup_invoker(vm, proto);
            crate::command::setup_button(vm, proto);
            crate::collections::setup_labels(vm, proto);
        }
        C::HTMLSelectElement => {
            reflect(vm, proto, "name", "name", Str);
            reflect(vm, proto, "disabled", "disabled", Bool);
            reflect(vm, proto, "multiple", "multiple", Bool);
            reflect(vm, proto, "required", "required", Bool);
            reflect(vm, proto, "size", "size", ULong(0));
            crate::forms::setup_select(vm, proto);
            crate::forms::setup_autocomplete(vm, proto);
            crate::collections::setup_labels(vm, proto);
        }
        C::HTMLTextAreaElement => {
            s(vm, &["name", "placeholder", "wrap", "dirName"]);
            crate::forms::setup_autocomplete(vm, proto);
            for b in ["disabled", "required", "readOnly"] {
                reflect(vm, proto, b, &b.to_ascii_lowercase(), Bool);
            }
            reflect(vm, proto, "rows", "rows", ULong(2));
            reflect(vm, proto, "cols", "cols", ULong(20));
            reflect(vm, proto, "maxLength", "maxlength", NonNeg);
            reflect(vm, proto, "minLength", "minlength", NonNeg);
            crate::forms::setup_textarea(vm, proto);
            crate::collections::setup_labels(vm, proto);
        }
        C::HTMLOptionElement => {
            reflect(vm, proto, "disabled", "disabled", Bool);
            crate::forms::setup_option_label(vm, proto);
            reflect(vm, proto, "defaultSelected", "selected", Bool);
            crate::forms::setup_option(vm, proto);
        }
        C::HTMLOptGroupElement => {
            reflect(vm, proto, "disabled", "disabled", Bool);
            reflect(vm, proto, "label", "label", Str);
        }
        C::HTMLFormElement => {
            crate::collections::setup_rel_list(vm, proto);
            reflect(vm, proto, "acceptCharset", "accept-charset", Str);
            s(vm, &["name", "rel", "target"]);
            reflect(vm, proto, "action", "action", Action);
            reflect(vm, proto, "noValidate", "novalidate", Bool);
            crate::forms::setup_form(vm, proto);
        }
        C::HTMLLabelElement => {
            reflect(vm, proto, "htmlFor", "for", Str);
            crate::forms::setup_label(vm, proto);
        }
        C::HTMLFieldSetElement => {
            reflect(vm, proto, "disabled", "disabled", Bool);
            reflect(vm, proto, "name", "name", Str);
            crate::forms::setup_fieldset(vm, proto);
        }
        C::HTMLIFrameElement | C::HTMLFrameElement => {
            attr(vm, proto, "contentWindow", crate::frames::content_window, None);
            attr(vm, proto, "contentDocument", crate::frames::content_document, None);
            if c == C::HTMLIFrameElement {
                op(vm, proto, "getSVGDocument", 0, crate::frames::get_svg_document);
                crate::collections::setup_sandbox(vm, proto);
            }
            reflect(vm, proto, "src", "src", Url);
            s(
                vm,
                &[
                    "srcdoc",
                    "name",
                    "allow",
                    "width",
                    "height",
                    "referrerPolicy",
                    "loading",
                    "scrolling",
                    "frameBorder",
                ],
            );
            reflect(vm, proto, "allowFullscreen", "allowfullscreen", Bool);
        }
        C::HTMLEmbedElement => {
            op(vm, proto, "getSVGDocument", 0, crate::frames::get_svg_document);
            reflect(vm, proto, "src", "src", Url);
            s(vm, &["type", "width", "height"]);
        }
        C::HTMLObjectElement => {
            // An object element's content navigable (HTML §4.8.7): none is made for one
            // here, so these are null, as for an object showing an image or nothing.
            attr(vm, proto, "contentWindow", crate::frames::content_window, None);
            attr(vm, proto, "contentDocument", crate::frames::content_document, None);
            op(vm, proto, "getSVGDocument", 0, crate::frames::get_svg_document);
            reflect(vm, proto, "data", "data", Url);
            s(vm, &["type", "name", "useMap", "width", "height"]);
            crate::forms::setup_validation(vm, proto);
            crate::forms::setup_form_getter(vm, proto);
        }
        C::HTMLMediaElement => {
            reflect(vm, proto, "src", "src", Url);
            s(vm, &["crossOrigin", "preload"]);
            for b in ["autoplay", "loop", "controls"] {
                reflect(vm, proto, b, b, Bool);
            }
            reflect(vm, proto, "defaultMuted", "muted", Bool);
        }
        C::HTMLVideoElement => {
            reflect(vm, proto, "poster", "poster", Url);
            reflect(vm, proto, "width", "width", ULong(0));
            reflect(vm, proto, "height", "height", ULong(0));
            reflect(vm, proto, "playsInline", "playsinline", Bool);
            crate::media::setup_video(vm, proto);
        }
        C::HTMLSourceElement => {
            reflect(vm, proto, "src", "src", Url);
            s(vm, &["type", "srcset", "sizes", "media"]);
        }
        C::HTMLTrackElement => {
            reflect(vm, proto, "src", "src", Url);
            s(vm, &["kind", "srclang", "label"]);
            reflect(vm, proto, "default", "default", Bool);
        }
        C::HTMLMetaElement => {
            s(vm, &["name", "content", "media", "scheme"]);
            reflect(vm, proto, "httpEquiv", "http-equiv", Str);
        }
        C::HTMLStyleElement => {
            crate::collections::setup_blocking(vm, proto);
            s(vm, &["media", "type"]);
            crate::cssom::setup_style_element(vm, proto);
        }
        C::HTMLBaseElement => {
            // HTML §4.2.3: href resolves against the document's fallback base URL (its URL
            // here), not the base element itself; a missing attribute is "".
            attr(
                vm,
                proto,
                "href",
                |vm, c| {
                    let (h, n) = this_node(vm, &c.this, C::HTMLBaseElement)?;
                    let (url, doc_url, encoding) = with_doc(vm, &h, n.doc, |d| {
                        (d.attr(n.id, "href").unwrap_or("").to_string(), d.url.clone(), d.encoding)
                    })?;
                    let base = bb_url::Url::parse(&doc_url).ok();
                    Ok(js(&match bb_url::Url::parse_with_base_and_encoding(&url, base.as_ref(), encoding) {
                        Ok(u) => u.href(),
                        Err(_) => url,
                    }))
                },
                Some(|vm, c| {
                    let v = rstr(vm, &c.arg(0))?;
                    let (h, n) = this_node(vm, &c.this, C::HTMLBaseElement)?;
                    crate::mutation::set_or_remove(vm, &h, n, "href", Some(&v))?;
                    Ok(Value::Undefined)
                }),
            );
            reflect(vm, proto, "target", "target", Str);
        }
        C::HTMLQuoteElement | C::HTMLModElement => {
            reflect(vm, proto, "cite", "cite", Url);
            if c == C::HTMLModElement {
                reflect(vm, proto, "dateTime", "datetime", Str);
            }
        }
        C::HTMLOListElement => {
            reflect(vm, proto, "reversed", "reversed", Bool);
            reflect(vm, proto, "start", "start", Long(1));
            reflect(vm, proto, "type", "type", Str);
            reflect(vm, proto, "compact", "compact", Bool);
        }
        C::HTMLUListElement | C::HTMLDListElement | C::HTMLMenuElement | C::HTMLDirectoryElement => {
            reflect(vm, proto, "compact", "compact", Bool);
        }
        C::HTMLLIElement => {
            reflect(vm, proto, "value", "value", Long(0));
            reflect(vm, proto, "type", "type", Str);
        }
        C::HTMLTableCellElement => {
            // HTML §4.9.11: colSpan clamped to [1, 1000], rowSpan to [0, 65534].
            reflect(vm, proto, "colSpan", "colspan", Clamped(1, 1, 1000));
            reflect(vm, proto, "rowSpan", "rowspan", Clamped(1, 0, 65534));
            crate::tables::setup_cell(vm, proto);
            s(
                vm,
                &[
                    "headers", "scope", "abbr", "align", "axis", "height", "width", "ch", "chOff", "vAlign",
                    "bgColor",
                ],
            );
            reflect(vm, proto, "noWrap", "nowrap", Bool);
        }
        // HTML §4.9.4: span clamped to [1, 1000].
        C::HTMLTableColElement => reflect(vm, proto, "span", "span", Clamped(1, 1, 1000)),
        C::HTMLTableElement => {
            crate::tables::setup_table(vm, proto);
            s(
                vm,
                &[
                    "align",
                    "border",
                    "frame",
                    "rules",
                    "summary",
                    "width",
                    "bgColor",
                    "cellPadding",
                    "cellSpacing",
                ],
            )
        }
        C::HTMLDetailsElement => {
            reflect(vm, proto, "open", "open", Bool);
            reflect(vm, proto, "name", "name", Str);
        }
        C::HTMLDialogElement => crate::dialog::setup(vm, proto),
        C::HTMLDataElement => reflect(vm, proto, "value", "value", Str),
        C::HTMLTimeElement => reflect(vm, proto, "dateTime", "datetime", Str),
        C::HTMLProgressElement => crate::form_values::setup_progress(vm, proto),
        C::HTMLMeterElement => crate::form_values::setup_meter(vm, proto),
        C::HTMLDataListElement => crate::forms::setup_datalist(vm, proto),
        C::HTMLOutputElement => {
            reflect(vm, proto, "name", "name", Str);
            crate::form_values::setup_output(vm, proto);
            crate::forms::setup_validation(vm, proto);
            crate::forms::setup_form_getter(vm, proto);
        }
        C::HTMLCanvasElement => {
            reflect(vm, proto, "width", "width", ULong(300));
            reflect(vm, proto, "height", "height", ULong(150));
            crate::canvas::setup_canvas_element(vm, proto);
        }
        C::HTMLTemplateElement => {
            attr(
                vm,
                proto,
                "content",
                |vm, c| {
                    let (h, n) = this_node(vm, &c.this, C::HTMLTemplateElement)?;
                    let t = with_doc(vm, &h, n.doc, |d| d.template_of(n.id))?;
                    wrap_opt(vm, &h, t.map(|t| n.with(t)))
                },
                None,
            );
            // HTML §4.12.3: shadowRootMode reflects shadowrootmode, limited to known values.
            attr(
                vm,
                proto,
                "shadowRootMode",
                |vm, c| {
                    let (h, n) = this_node(vm, &c.this, C::HTMLTemplateElement)?;
                    let v = with_doc(vm, &h, n.doc, |d| {
                        d.attr(n.id, "shadowrootmode").map(str::to_ascii_lowercase)
                    })?;
                    Ok(js(match v.as_deref() {
                        Some("open") => "open",
                        Some("closed") => "closed",
                        _ => "",
                    }))
                },
                Some(|vm, c| {
                    let v = rstr(vm, &c.arg(0))?;
                    let (h, n) = this_node(vm, &c.this, C::HTMLTemplateElement)?;
                    crate::mutation::set_or_remove(vm, &h, n, "shadowrootmode", Some(&v))?;
                    Ok(Value::Undefined)
                }),
            );
            attr(
                vm,
                proto,
                "shadowRootSlotAssignment",
                |vm, c| {
                    let (h, n) = this_node(vm, &c.this, C::HTMLTemplateElement)?;
                    let manual = with_doc(vm, &h, n.doc, |d| {
                        d.attr(n.id, "shadowrootslotassignment")
                            .is_some_and(|v| v.eq_ignore_ascii_case("manual"))
                    })?;
                    Ok(js(if manual { "manual" } else { "named" }))
                },
                Some(|vm, c| {
                    let v = rstr(vm, &c.arg(0))?;
                    let (h, n) = this_node(vm, &c.this, C::HTMLTemplateElement)?;
                    crate::mutation::set_or_remove(vm, &h, n, "shadowrootslotassignment", Some(&v))?;
                    Ok(Value::Undefined)
                }),
            );
            reflect(vm, proto, "shadowRootDelegatesFocus", "shadowrootdelegatesfocus", Bool);
            reflect(vm, proto, "shadowRootClonable", "shadowrootclonable", Bool);
            reflect(vm, proto, "shadowRootSerializable", "shadowrootserializable", Bool);
            reflect(vm, proto, "shadowRootCustomElementRegistry", "shadowrootcustomelementregistry", Str);
        }
        C::HTMLHtmlElement => reflect(vm, proto, "version", "version", Str),
        C::HTMLBodyElement => s(vm, &["text", "link", "vLink", "aLink", "bgColor", "background"]),
        C::HTMLHeadingElement
        | C::HTMLParagraphElement
        | C::HTMLDivElement
        | C::HTMLTableCaptionElement
        | C::HTMLLegendElement => {
            reflect(vm, proto, "align", "align", Str);
            if c == C::HTMLLegendElement {
                crate::forms::setup_legend(vm, proto);
            }
        }
        C::HTMLHRElement => s(vm, &["align", "color", "size", "width"]),
        C::HTMLPreElement => reflect(vm, proto, "width", "width", Long(0)),
        C::HTMLBRElement => reflect(vm, proto, "clear", "clear", Str),
        C::HTMLFontElement => s(vm, &["color", "face", "size"]),
        C::HTMLParamElement => s(vm, &["name", "value", "type", "valueType"]),
        C::HTMLMapElement => {
            reflect(vm, proto, "name", "name", Str);
            // HTML §4.8.13: the map's area descendants, live.
            attr(
                vm,
                proto,
                "areas",
                |vm, c| {
                    let (h, n) = this_node(vm, &c.this, C::HTMLMapElement)?;
                    crate::collections::collection(
                        vm,
                        &h,
                        CollKind::Filtered(n, crate::host::DescFilter::Areas),
                        Some((18, n.pack())),
                    )
                },
                None,
            );
        }
        C::HTMLFrameSetElement => s(vm, &["cols", "rows"]),
        C::HTMLTableSectionElement => {
            crate::tables::setup_section(vm, proto);
            s(vm, &["align", "ch", "chOff", "vAlign"]);
        }
        C::HTMLTableRowElement => {
            crate::tables::setup_row(vm, proto);
            s(vm, &["align", "ch", "chOff", "vAlign", "bgColor"]);
        }
        _ => {}
    }
    setup_more_reflection(vm, c, proto);
}
/// Reflected attributes beyond the ones above: enumerated attributes, the obsolete
/// presentational attributes (HTML §16.3.4) and the length-limited numbers. Each entry is
/// (IDL name, content attribute, how it reflects); a later definition replaces an earlier one.
fn setup_more_reflection(vm: &mut Vm, c: C, proto: ObjRef) {
    use enums::*;
    use Reflect::*;
    let list: &[(&str, &str, Reflect)] = match c {
        C::HTMLAnchorElement => &[
            ("charset", "charset", Str),
            ("coords", "coords", Str),
            ("name", "name", Str),
            ("rev", "rev", Str),
            ("shape", "shape", Str),
            ("referrerPolicy", "referrerpolicy", Enum(REFERRER_POLICY)),
        ],
        C::HTMLAreaElement => {
            &[("noHref", "nohref", Bool), ("referrerPolicy", "referrerpolicy", Enum(REFERRER_POLICY))]
        }
        C::HTMLBodyElement => &[
            ("text", "text", NullToEmpty),
            ("link", "link", NullToEmpty),
            ("vLink", "vlink", NullToEmpty),
            ("aLink", "alink", NullToEmpty),
            ("bgColor", "bgcolor", NullToEmpty),
        ],
        C::HTMLTableColElement => &[
            ("align", "align", Str),
            ("ch", "char", Str),
            ("chOff", "charoff", Str),
            ("vAlign", "valign", Str),
            ("width", "width", Str),
        ],
        C::HTMLEmbedElement => &[
            ("align", "align", Str),
            ("name", "name", Str),
            ("hspace", "hspace", ULong(0)),
            ("vspace", "vspace", ULong(0)),
        ],
        C::HTMLSourceElement => &[("width", "width", ULong(0)), ("height", "height", ULong(0))],
        C::HTMLFontElement => &[("color", "color", NullToEmpty)],
        C::HTMLFrameElement => &[
            ("longDesc", "longdesc", Url),
            ("noResize", "noresize", Bool),
            ("marginHeight", "marginheight", NullToEmpty),
            ("marginWidth", "marginwidth", NullToEmpty),
        ],
        C::HTMLHRElement => &[("noShade", "noshade", Bool)],
        C::HTMLIFrameElement => &[
            ("align", "align", Str),
            ("longDesc", "longdesc", Url),
            ("marginHeight", "marginheight", NullToEmpty),
            ("marginWidth", "marginwidth", NullToEmpty),
            ("referrerPolicy", "referrerpolicy", Enum(REFERRER_POLICY)),
        ],
        C::HTMLImageElement => &[
            ("border", "border", NullToEmpty),
            ("crossOrigin", "crossorigin", Enum(CROSS_ORIGIN)),
            ("decoding", "decoding", Enum(DECODING)),
            ("hspace", "hspace", ULong(0)),
            ("vspace", "vspace", ULong(0)),
            ("longDesc", "longdesc", Url),
            ("lowsrc", "lowsrc", Url),
            ("referrerPolicy", "referrerpolicy", Enum(REFERRER_POLICY)),
            ("fetchPriority", "fetchpriority", Enum(FETCH_PRIORITY)),
        ],
        C::HTMLInputElement => &[
            ("align", "align", Str),
            ("useMap", "usemap", Str),
            ("formEnctype", "formenctype", Enum(FORM_ENCTYPE)),
            ("formMethod", "formmethod", Enum(FORM_METHOD)),
            ("size", "size", Positive(20)),
            ("width", "width", ULong(0)),
            ("height", "height", ULong(0)),
            ("switch", "switch", Bool),
            ("hspace", "hspace", ULong(0)),
            ("vspace", "vspace", ULong(0)),
            ("alpha", "alpha", Bool),
            ("colorSpace", "colorspace", Enum(COLOR_SPACE)),
        ],
        C::HTMLButtonElement => &[
            ("formEnctype", "formenctype", Enum(FORM_ENCTYPE)),
            ("formMethod", "formmethod", Enum(BUTTON_FORM_METHOD)),
        ],
        C::HTMLLinkElement => &[
            ("charset", "charset", Str),
            ("rev", "rev", Str),
            ("target", "target", Str),
            ("crossOrigin", "crossorigin", Enum(CROSS_ORIGIN)),
            ("referrerPolicy", "referrerpolicy", Enum(REFERRER_POLICY)),
            ("fetchPriority", "fetchpriority", Enum(FETCH_PRIORITY)),
            ("imageSizes", "imagesizes", Str),
            ("imageSrcset", "imagesrcset", Str),
        ],
        C::HTMLMarqueeElement => &[
            ("behavior", "behavior", Str),
            ("direction", "direction", Str),
            ("bgColor", "bgcolor", Str),
            ("height", "height", Str),
            ("width", "width", Str),
            ("hspace", "hspace", ULong(0)),
            ("vspace", "vspace", ULong(0)),
            ("scrollAmount", "scrollamount", ULong(6)),
            ("scrollDelay", "scrolldelay", ULong(85)),
            ("trueSpeed", "truespeed", Bool),
        ],
        C::HTMLObjectElement => &[
            ("align", "align", Str),
            ("archive", "archive", Str),
            ("code", "code", Str),
            ("codeType", "codetype", Str),
            ("standby", "standby", Str),
            ("border", "border", NullToEmpty),
            ("codeBase", "codebase", Url),
            ("declare", "declare", Bool),
            ("hspace", "hspace", ULong(0)),
            ("vspace", "vspace", ULong(0)),
        ],
        C::HTMLScriptElement => &[
            ("crossOrigin", "crossorigin", Enum(CROSS_ORIGIN)),
            ("fetchPriority", "fetchpriority", Enum(FETCH_PRIORITY)),
        ],
        C::HTMLTableElement => &[
            ("bgColor", "bgcolor", NullToEmpty),
            ("cellPadding", "cellpadding", NullToEmpty),
            ("cellSpacing", "cellspacing", NullToEmpty),
        ],
        C::HTMLTableSectionElement => &[("ch", "char", Str), ("chOff", "charoff", Str)],
        C::HTMLTableRowElement => {
            &[("ch", "char", Str), ("chOff", "charoff", Str), ("bgColor", "bgcolor", NullToEmpty)]
        }
        C::HTMLTableCellElement => &[
            ("ch", "char", Str),
            ("chOff", "charoff", Str),
            ("bgColor", "bgcolor", NullToEmpty),
            ("scope", "scope", Enum(SCOPE)),
        ],
        C::HTMLTextAreaElement => {
            &[("cols", "cols", PositiveFallback(20)), ("rows", "rows", PositiveFallback(2))]
        }
        C::HTMLTrackElement => &[("kind", "kind", Enum(TRACK_KIND))],
        C::HTMLUListElement => &[("type", "type", Str)],
        C::HTMLMediaElement => {
            // No media resource is ever fetched, so `loading="lazy"` has nothing to put off.
            &[
                ("crossOrigin", "crossorigin", Enum(CROSS_ORIGIN)),
                ("preload", "preload", Enum(PRELOAD)),
                ("loading", "loading", Enum(LOADING)),
            ]
        }
        _ => &[],
    };
    for &(idl, content, kind) in list {
        reflect(vm, proto, idl, content, kind);
    }
}
