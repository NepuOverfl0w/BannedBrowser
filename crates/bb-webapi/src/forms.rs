//! Form control state (HTML §4.10): values, checkedness, `<select>` options, form owners and
//! `form.elements`, read from and written to bb-dom's form state (shared with the page's
//! own interaction code).

use bb_dom::NodeData;
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::{JsResult, Value, Vm};

use crate::activation::{is_browsers, leave, UserAct};
use crate::class::C;
use crate::collections::{collection, CollKind};
use crate::host::*;
use crate::idl::{attr, op};
use crate::navigation::Initiation;

type R = JsResult<Value>;

fn el(vm: &mut Vm, c: &NativeCall, iface: C) -> JsResult<(std::rc::Rc<Host>, NodeRef)> {
    this_node(vm, &c.this, iface)
}

fn form_attr(vm: &mut Vm, c: NativeCall) -> R {
    let (h, n) = el(vm, &c, C::HTMLElement)?;
    let f = with_doc(vm, &h, n.doc, |d| d.form_owner(n.id))?;
    wrap_opt(vm, &h, f.map(|f| n.with(f)))
}

fn value_get(vm: &mut Vm, c: NativeCall) -> R {
    let (h, n) = el(vm, &c, C::HTMLElement)?;
    let v = with_doc(vm, &h, n.doc, |d| d.control_value(n.id))?;
    Ok(js(&v))
}

fn value_set(vm: &mut Vm, c: NativeCall) -> R {
    let v = rstr_null_empty(vm, &c.arg(0))?;
    let (h, n) = el(vm, &c, C::HTMLElement)?;
    if !v.is_empty()
        && with_doc(vm, &h, n.doc, |document| {
            document.is_html(n.id, "input") && document.input_type(n.id) == bb_dom::InputType::File
        })?
    {
        return crate::exception::throw(vm, "InvalidStateError", "a file input value can only be cleared");
    }
    let reflects = with_doc(vm, &h, n.doc, |document| {
        document.is_html(n.id, "input")
            && document.input_type(n.id) != bb_dom::InputType::File
            && !document.input_type(n.id).value_mode_is_value()
    })?;
    if reflects {
        crate::mutation::set_or_remove(vm, &h, n, "value", Some(&v))?;
        return Ok(Value::Undefined);
    }
    with_doc_mut(vm, &h, n.doc, |d| {
        d.set_control_value(n.id, &v);
        // Not a user edit: maxlength/minlength don't apply to it (§4.10.5.3.3).
        d.mark_user_edited(n.id, false);
    })?;
    Ok(Value::Undefined)
}

pub fn setup_input(vm: &mut Vm, proto: ObjRef) {
    attr(vm, proto, "files", crate::file_list::input_get, Some(crate::file_list::input_set));
    attr(vm, proto, "value", value_get, Some(value_set));
    attr(vm, proto, "form", form_attr, None);
    attr(
        vm,
        proto,
        "type",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLInputElement)?;
            let t = with_doc(vm, &h, n.doc, |d| d.input_type(n.id).keyword())?;
            Ok(js(t))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, n) = el(vm, &c, C::HTMLInputElement)?;
            crate::mutation::set_or_remove(vm, &h, n, "type", Some(&v))?;
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "checked",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLInputElement)?;
            Ok(Value::Bool(with_doc(vm, &h, n.doc, |d| d.checkedness(n.id))?))
        },
        Some(|vm, c| {
            let v = vm.to_boolean(&c.arg(0));
            let (h, n) = el(vm, &c, C::HTMLInputElement)?;
            with_doc_mut(vm, &h, n.doc, |d| d.set_checkedness(n.id, v))?;
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "indeterminate",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLInputElement)?;
            Ok(Value::Bool(with_doc(vm, &h, n.doc, |d| d.indeterminate(n.id))?))
        },
        Some(|vm, c| {
            let on = vm.to_boolean(&c.arg(0));
            let (h, n) = el(vm, &c, C::HTMLInputElement)?;
            with_doc_mut(vm, &h, n.doc, |d| d.set_indeterminate(n.id, on))?;
            h.mark_dirty();
            Ok(Value::Undefined)
        }),
    );
    setup_selection(vm, proto);
    setup_validation(vm, proto);
    setup_input_numbers(vm, proto);
    op(vm, proto, "showPicker", 0, show_picker);
    // HTML §4.10.5.3.9: the first element in the input's tree whose ID is the list
    // attribute's value, if it is a datalist.
    attr(
        vm,
        proto,
        "list",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLInputElement)?;
            let found = with_doc(vm, &h, n.doc, |d| {
                let id = d.attr(n.id, "list").filter(|v| !v.is_empty())?;
                let first = d.descendants(d.tree_root(n.id)).find(|&x| d.attr(x, "id") == Some(id))?;
                d.is_html(first, "datalist").then_some(first)
            })?;
            wrap_opt(vm, &h, found.map(|x| n.with(x)))
        },
        None,
    );
}

/// HTML §4.10.5.4 `showPicker()` for select elements: like an input's, and it must be
/// being rendered.
fn select_show_picker(vm: &mut Vm, c: NativeCall) -> R {
    let (h, n) = el(vm, &c, C::HTMLSelectElement)?;
    if with_doc(vm, &h, n.doc, |d| d.is_disabled(n.id))? {
        return crate::exception::throw(vm, "InvalidStateError", "the select isn't mutable");
    }
    let top = crate::frames::top_of(&h);
    if !crate::frames::same_origin(&h, &top) {
        return crate::exception::throw(vm, "SecurityError", "showPicker() from a cross-origin frame");
    }
    if !crate::auxiliary::has_transient(&h) {
        return crate::exception::throw(vm, "NotAllowedError", "showPicker() needs user activation");
    }
    if !with_doc(vm, &h, n.doc, |d| being_rendered(&h, d, n.id))? {
        return crate::exception::throw(vm, "NotSupportedError", "the select isn't being rendered");
    }
    crate::auxiliary::consume(&h);
    Ok(Value::Undefined)
}

/// HTML §15.1 "being rendered": the element has a box, so neither it nor a flat tree
/// ancestor has `display: none`, and no ancestor skips its contents (`content-visibility:
/// hidden`).
fn being_rendered(h: &Host, d: &bb_dom::Document, n: bb_dom::NodeId) -> bool {
    if !d.is_connected(n) {
        return false;
    }
    let mut cur = Some(n);
    while let Some(x) = cur {
        let style = h.embedder.computed_style(d, x);
        if style.iter().any(|(k, v)| {
            (k == "display" && v == "none") || (x != n && k == "content-visibility" && v == "hidden")
        }) {
            return false;
        }
        cur = d.flat_parent(x);
    }
    true
}

/// HTML §4.10.5.4 `showPicker()` for input elements. The runner and the browser have no picker
/// UI to show from script, so showing one only consumes the activation ("show the picker, if
/// applicable").
fn show_picker(vm: &mut Vm, c: NativeCall) -> R {
    use bb_dom::InputType as T;
    let (h, n) = el(vm, &c, C::HTMLInputElement)?;
    // Step 1: "If this is not mutable, then throw" (readonly only where it applies).
    let (ty, mutable) = with_doc(vm, &h, n.doc, |d| {
        let ty = d.input_type(n.id);
        let readonly_applies = matches!(
            ty,
            T::Text
                | T::Search
                | T::Url
                | T::Tel
                | T::Email
                | T::Password
                | T::Date
                | T::Month
                | T::Week
                | T::Time
                | T::DateTimeLocal
                | T::Number
        );
        (ty, !d.is_disabled(n.id) && !(readonly_applies && d.attr(n.id, "readonly").is_some()))
    })?;
    if !mutable {
        return crate::exception::throw(vm, "InvalidStateError", "the input isn't mutable");
    }
    // Step 2: a cross-origin frame may show only file and color pickers.
    let top = crate::frames::top_of(&h);
    if !matches!(ty, T::File | T::Color) && !crate::frames::same_origin(&h, &top) {
        return crate::exception::throw(vm, "SecurityError", "showPicker() from a cross-origin frame");
    }
    // Step 3.
    if !crate::auxiliary::has_transient(&h) {
        return crate::exception::throw(vm, "NotAllowedError", "showPicker() needs user activation");
    }
    // Step 4: show the picker, if applicable — it consumes the user activation.
    crate::auxiliary::consume(&h);
    Ok(Value::Undefined)
}

// ---- the text control selection API (HTML §4.10.18.4) ----

/// `this` as a textarea or input.
fn text_control(vm: &mut Vm, c: &NativeCall) -> JsResult<(std::rc::Rc<Host>, NodeRef)> {
    el(vm, c, C::HTMLElement)
}

fn direction_name(d: u8) -> &'static str {
    match d {
        1 => "forward",
        2 => "backward",
        _ => "none",
    }
}

fn direction_of(s: &str) -> u8 {
    match s {
        "forward" => 1,
        "backward" => 2,
        _ => 0,
    }
}

/// Queue the `select` event for `n`, unless one is already queued.
fn queue_select(h: &Host, n: NodeRef) {
    if h.select_scheduled.borrow_mut().insert(n.pack()) {
        h.tasks.borrow_mut().push_back(Task::Select(n));
    }
}

/// Fire the queued `select` event (bubbles, not cancelable).
pub fn run_select(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    h.select_scheduled.borrow_mut().remove(&n.pack());
    let e = crate::events::trusted_event(vm, h, C::Event, "select", true, false);
    let t = wrap(vm, h, n)?;
    crate::events::dispatch(vm, h, e, t)?;
    Ok(())
}

/// "Set the selection range" on `n`, queuing `select` when it changed.
fn set_range(vm: &mut Vm, h: &Host, n: NodeRef, start: u32, end: u32, direction: u8) -> JsResult<()> {
    let changed = with_doc_mut(vm, h, n.doc, |d| d.set_selection(n.id, start, end, direction))?;
    if changed {
        queue_select(h, n);
        h.mark_dirty();
    }
    Ok(())
}

/// The selection API applies to `n`, or InvalidStateError.
fn require_selection(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    if with_doc(vm, h, n.doc, |d| d.selection_applies(n.id))? {
        Ok(())
    } else {
        crate::exception::throw(vm, "InvalidStateError", "the selection API doesn't apply to this control")
    }
}

/// select(), selectionStart, selectionEnd, selectionDirection, setSelectionRange() and
/// setRangeText() on textareas and inputs.
fn setup_selection(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "select", 0, |vm, c| {
        let (h, n) = text_control(vm, &c)?;
        // Controls without selectable text (and those the API doesn't apply to) do nothing.
        if !with_doc(vm, &h, n.doc, |d| d.selection_applies(n.id))? {
            return Ok(Value::Undefined);
        }
        let len = with_doc(vm, &h, n.doc, |d| d.control_value(n.id).encode_utf16().count() as u32)?;
        set_range(vm, &h, n, 0, len, 0)?;
        Ok(Value::Undefined)
    });
    for (name, which) in [("selectionStart", 0u8), ("selectionEnd", 1u8)] {
        let get: fn(&mut Vm, NativeCall) -> R = if which == 0 {
            |vm, c| {
                let (h, n) = text_control(vm, &c)?;
                let s = with_doc(vm, &h, n.doc, |d| d.selection_applies(n.id).then(|| d.selection(n.id)))?;
                Ok(s.map_or(Value::Null, |s| Value::Number(f64::from(s.0))))
            }
        } else {
            |vm, c| {
                let (h, n) = text_control(vm, &c)?;
                let s = with_doc(vm, &h, n.doc, |d| d.selection_applies(n.id).then(|| d.selection(n.id)))?;
                Ok(s.map_or(Value::Null, |s| Value::Number(f64::from(s.1))))
            }
        };
        let set: fn(&mut Vm, NativeCall) -> R = if which == 0 {
            |vm, c| {
                // unsigned long? : null is 0.
                let v = if matches!(c.arg(0), Value::Null) { 0 } else { vm.to_uint32(&c.arg(0))? };
                let (h, n) = text_control(vm, &c)?;
                require_selection(vm, &h, n)?;
                let (_, end, dir) = with_doc(vm, &h, n.doc, |d| d.selection(n.id))?;
                set_range(vm, &h, n, v, end.max(v), dir)?;
                Ok(Value::Undefined)
            }
        } else {
            |vm, c| {
                let v = if matches!(c.arg(0), Value::Null) { 0 } else { vm.to_uint32(&c.arg(0))? };
                let (h, n) = text_control(vm, &c)?;
                require_selection(vm, &h, n)?;
                let (start, _, dir) = with_doc(vm, &h, n.doc, |d| d.selection(n.id))?;
                set_range(vm, &h, n, start, v, dir)?;
                Ok(Value::Undefined)
            }
        };
        attr(vm, proto, name, get, Some(set));
    }
    attr(
        vm,
        proto,
        "selectionDirection",
        |vm, c| {
            let (h, n) = text_control(vm, &c)?;
            let s = with_doc(vm, &h, n.doc, |d| d.selection_applies(n.id).then(|| d.selection(n.id)))?;
            Ok(s.map_or(Value::Null, |s| js(direction_name(s.2))))
        },
        Some(|vm, c| {
            let dir = if matches!(c.arg(0), Value::Null) { String::new() } else { rstr(vm, &c.arg(0))? };
            let (h, n) = text_control(vm, &c)?;
            require_selection(vm, &h, n)?;
            let (start, end, _) = with_doc(vm, &h, n.doc, |d| d.selection(n.id))?;
            set_range(vm, &h, n, start, end, direction_of(&dir))?;
            Ok(Value::Undefined)
        }),
    );
    op(vm, proto, "setSelectionRange", 2, |vm, c| {
        let start = vm.to_uint32(&c.arg(0))?;
        let end = vm.to_uint32(&c.arg(1))?;
        let dir = match c.arg(2) {
            Value::Undefined => String::new(),
            v => rstr(vm, &v)?,
        };
        let (h, n) = text_control(vm, &c)?;
        require_selection(vm, &h, n)?;
        set_range(vm, &h, n, start, end, direction_of(&dir))?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "setRangeText", 1, |vm, c| {
        // WebIDL overload resolution: (replacement) or (replacement, start, end, mode?).
        if c.args.is_empty() || c.args.len() == 2 {
            return vm.type_error("setRangeText takes a replacement, or a replacement, start and end");
        }
        let replacement = rstr(vm, &c.arg(0))?;
        let explicit = c.args.len() >= 3;
        let (start_arg, end_arg) =
            if explicit { (vm.to_uint32(&c.arg(1))?, vm.to_uint32(&c.arg(2))?) } else { (0, 0) };
        let mode = match c.arg(3) {
            Value::Undefined => "preserve".to_string(),
            v => rstr(vm, &v)?,
        };
        if explicit && !matches!(mode.as_str(), "select" | "start" | "end" | "preserve") {
            return vm.type_error("setRangeText's selectMode must be select, start, end or preserve");
        }
        let (h, n) = text_control(vm, &c)?;
        require_selection(vm, &h, n)?;
        let (value, (sel_start, sel_end, _)) =
            with_doc(vm, &h, n.doc, |d| (d.control_value(n.id), d.selection(n.id)))?;
        let units: Vec<u16> = value.encode_utf16().collect();
        let len = units.len() as u32;
        let (mut start, mut end) = if explicit { (start_arg, end_arg) } else { (sel_start, sel_end) };
        if start > end {
            return crate::exception::throw(vm, "IndexSizeError", "the start is after the end");
        }
        start = start.min(len);
        end = end.min(len);
        let repl: Vec<u16> = replacement.encode_utf16().collect();
        let mut out: Vec<u16> = units[..start as usize].to_vec();
        out.extend_from_slice(&repl);
        out.extend_from_slice(&units[end as usize..]);
        let new_value = String::from_utf16_lossy(&out);
        let new_end = start + repl.len() as u32;
        let (s, e) = match if explicit { mode.as_str() } else { "preserve" } {
            "select" => (start, new_end),
            "start" => (start, start),
            "end" => (new_end, new_end),
            _ => {
                let delta = repl.len() as i64 - i64::from(end - start);
                let s = if sel_start > end {
                    (i64::from(sel_start) + delta) as u32
                } else if sel_start > start {
                    start
                } else {
                    sel_start
                };
                let e = if sel_end > end {
                    (i64::from(sel_end) + delta) as u32
                } else if sel_end > start {
                    new_end
                } else {
                    sel_end
                };
                (s, e)
            }
        };
        // The value changes with its dirty value flag set, then the selection is set.
        with_doc_mut(vm, &h, n.doc, |d| {
            d.set_control_value(n.id, &new_value);
            d.mark_user_edited(n.id, false);
        })?;
        set_range(vm, &h, n, s, e, 0)?;
        Ok(Value::Undefined)
    });
}

/// The input's value set from script (its dirty value flag set, not a user edit).
fn set_input_value(vm: &mut Vm, h: &Host, n: NodeRef, v: &str) -> JsResult<()> {
    with_doc_mut(vm, h, n.doc, |d| {
        d.set_control_value(n.id, v);
        d.mark_user_edited(n.id, false);
    })?;
    h.mark_dirty();
    Ok(())
}

/// HTML §4.10.5.1 "convert a number to a string" for input type `ty`: the date and time
/// types' own forms, and for number and range the JavaScript Number to String conversion.
fn number_to_value(ty: bb_dom::InputType, x: f64) -> Option<String> {
    match ty {
        bb_dom::InputType::Number | bb_dom::InputType::Range => {
            x.is_finite().then(|| bb_js::vm::value::number_to_string(x))
        }
        _ => bb_dom::validity::number_to_value(ty, x),
    }
}

/// valueAsNumber, valueAsDate, stepUp() and stepDown() (HTML §4.10.5.4).
fn setup_input_numbers(vm: &mut Vm, proto: ObjRef) {
    use bb_dom::InputType as T;
    attr(
        vm,
        proto,
        "valueAsNumber",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLInputElement)?;
            let v = with_doc(vm, &h, n.doc, |d| {
                bb_dom::validity::is_numeric(d.input_type(n.id)).then(|| d.value_as_number(n.id)).flatten()
            })?;
            Ok(Value::Number(v.unwrap_or(f64::NAN)))
        },
        Some(|vm, c| {
            let x = vm.to_number(&c.arg(0))?;
            let (h, n) = el(vm, &c, C::HTMLInputElement)?;
            if x.is_infinite() {
                return vm.type_error("valueAsNumber can't be infinite");
            }
            let ty = with_doc(vm, &h, n.doc, |d| d.input_type(n.id))?;
            if !bb_dom::validity::is_numeric(ty) {
                return crate::exception::throw(
                    vm,
                    "InvalidStateError",
                    "valueAsNumber doesn't apply to this input",
                );
            }
            let v = if x.is_nan() { String::new() } else { number_to_value(ty, x).unwrap_or_default() };
            set_input_value(vm, &h, n, &v)?;
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "valueAsDate",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLInputElement)?;
            let t = with_doc(vm, &h, n.doc, |d| {
                bb_dom::validity::value_to_date_ms(d.input_type(n.id), &d.control_value(n.id))
            })?;
            // A time value outside a Date's range (ECMA-262 TimeClip) is none.
            Ok(match t.filter(|t| t.abs() <= 8.64e15) {
                Some(t) => Value::Object(vm.new_date(t)),
                None => Value::Null,
            })
        },
        Some(|vm, c| {
            let v = c.arg(0);
            let (h, n) = el(vm, &c, C::HTMLInputElement)?;
            let ty = with_doc(vm, &h, n.doc, |d| d.input_type(n.id))?;
            if !matches!(ty, T::Date | T::Month | T::Week | T::Time) {
                return crate::exception::throw(
                    vm,
                    "InvalidStateError",
                    "valueAsDate doesn't apply to this input",
                );
            }
            let t = match &v {
                Value::Null => None,
                Value::Object(o) => match vm.heap.obj(*o).kind {
                    bb_js::vm::heap::Kind::Date(t) => Some(t),
                    _ => return vm.type_error("valueAsDate must be a Date or null"),
                },
                _ => return vm.type_error("valueAsDate must be a Date or null"),
            };
            let s = t.and_then(|t| bb_dom::validity::date_ms_to_value(ty, t)).unwrap_or_default();
            set_input_value(vm, &h, n, &s)?;
            Ok(Value::Undefined)
        }),
    );
    for (name, up) in [("stepUp", true), ("stepDown", false)] {
        let f = if up { step_up as fn(&mut Vm, NativeCall) -> R } else { step_down };
        op(vm, proto, name, 0, f);
    }
}

fn step_up(vm: &mut Vm, c: NativeCall) -> R {
    step(vm, c, true)
}

fn step_down(vm: &mut Vm, c: NativeCall) -> R {
    step(vm, c, false)
}

/// stepUp(n) / stepDown(n) (HTML §4.10.5.4 "step up" and "step down").
fn step(vm: &mut Vm, c: NativeCall, up: bool) -> R {
    // (optional long n = 1)
    let k = match c.arg(0) {
        Value::Undefined => 1,
        v => vm.to_int32(&v)?,
    };
    let (h, n) = el(vm, &c, C::HTMLInputElement)?;
    let (r, ty) = with_doc(vm, &h, n.doc, |d| (d.step_input(n.id, f64::from(k), up), d.input_type(n.id)))?;
    match r {
        Err(name) => crate::exception::throw(vm, name, "stepUp() and stepDown() don't apply to this input"),
        Ok(None) => Ok(Value::Undefined),
        Ok(Some(x)) => {
            if let Some(s) = number_to_value(ty, x) {
                set_input_value(vm, &h, n, &s)?;
            }
            Ok(Value::Undefined)
        }
    }
}

pub fn setup_button(vm: &mut Vm, proto: ObjRef) {
    setup_validation(vm, proto);
    attr(vm, proto, "form", form_attr, None);
    attr(
        vm,
        proto,
        "type",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLButtonElement)?;
            Ok(js(with_doc(vm, &h, n.doc, |d| d.button_type(n.id))?))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, n) = el(vm, &c, C::HTMLButtonElement)?;
            crate::mutation::set_or_remove(vm, &h, n, "type", Some(&v))?;
            Ok(Value::Undefined)
        }),
    );
}

pub fn setup_textarea(vm: &mut Vm, proto: ObjRef) {
    setup_validation(vm, proto);
    setup_selection(vm, proto);
    attr(vm, proto, "value", value_get, Some(value_set));
    attr(vm, proto, "form", form_attr, None);
    // HTML §4.10.11: the default value is the child text content.
    attr(
        vm,
        proto,
        "defaultValue",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLTextAreaElement)?;
            Ok(js(&with_doc(vm, &h, n.doc, |d| d.child_text(n.id))?))
        },
        Some(crate::dom::text_content_set),
    );
    attr(
        vm,
        proto,
        "textLength",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLTextAreaElement)?;
            let v = with_doc(vm, &h, n.doc, |d| d.control_value(n.id))?;
            Ok(Value::Number(utf16_len(&v) as f64))
        },
        None,
    );
    attr(
        vm,
        proto,
        "type",
        |vm, c| {
            el(vm, &c, C::HTMLTextAreaElement)?;
            Ok(js("textarea"))
        },
        None,
    );
}

/// HTML §4.10.13: the select element's indexed setter. Tree algorithms preserve
/// observers, live ranges and option selectedness when replacing/moving options.
pub(crate) fn set_select_index(
    vm: &mut Vm,
    h: &Host,
    select: NodeRef,
    index: u32,
    value: &Value,
) -> JsResult<()> {
    let options = with_doc(vm, h, select.doc, |document| document.list_of_options(select.id))?;
    let current = options.get(index as usize).copied().map(|id| select.with(id));
    if value.is_nullish() {
        if let Some(current) = current {
            crate::tree::remove(vm, h, current, false)?;
        }
        return Ok(());
    }
    if !matches!(vm.host_data(value), Some((class, _)) if class == C::HTMLOptionElement as u32) {
        return vm.type_error("the indexed value must be an option or null");
    }
    let Some(option) = node_of(vm, value) else {
        return vm.type_error("the indexed value must be an option");
    };
    if option.doc == select.doc
        && with_doc(vm, h, select.doc, |document| {
            crate::tree::is_inclusive_ancestor(document, option.id, select.id)
        })?
    {
        return crate::exception::throw(vm, "HierarchyRequestError", "the option contains the select");
    }
    if current == Some(option) {
        return Ok(());
    }
    if let Some(current) = current {
        let parent = with_doc(vm, h, select.doc, |document| document.parent(current.id))?
            .map(|id| select.with(id))
            .unwrap_or(select);
        crate::tree::replace(vm, h, current, option, parent)?;
        return Ok(());
    }
    // Bound generated padding to prevent hostile assignments from allocating
    // billions of DOM nodes. This is a resource ceiling, not a
    // different index conversion; ordinary indices still use WebIDL unsigned long.
    if (index as usize).saturating_sub(options.len()) > 100_000 {
        return crate::exception::throw(vm, "QuotaExceededError", "too many generated select options");
    }
    for _ in options.len()..index as usize {
        let empty = with_doc_mut(vm, h, select.doc, |document| {
            document.create_element(bb_dom::Namespace::Html, "option", Vec::new())
        })?;
        crate::tree::pre_insert(vm, h, select.with(empty), select, None)?;
    }
    crate::tree::pre_insert(vm, h, option, select, None)?;
    Ok(())
}

/// §4.10.7 / §2.6.3 add(element, before) of a select or its HTMLOptionsCollection: an option
/// or optgroup goes in before `before` (an element, or the index of an option), or at the end.
fn options_add(vm: &mut Vm, h: &Host, n: NodeRef, c: &NativeCall) -> R {
    let elm = match vm.host_data(&c.arg(0)) {
        Some((k, _)) if k == C::HTMLOptionElement as u32 || k == C::HTMLOptGroupElement as u32 => {
            node_of(vm, &c.arg(0)).ok_or(())
        }
        _ => Err(()),
    };
    let Ok(elm) = elm else { return vm.type_error("add() takes an option or optgroup") };
    let before = match c.arg(1) {
        Value::Undefined | Value::Null => None,
        v if node_of(vm, &v).is_some() => node_of(vm, &v),
        v => {
            let i = vm.to_int32(&v)?;
            let opts = with_doc(vm, h, n.doc, |d| d.list_of_options(n.id))?;
            usize::try_from(i).ok().and_then(|i| opts.get(i).copied()).map(|o| n.with(o))
        }
    };
    let (cycle, foreign) = with_doc(vm, h, n.doc, |d| {
        let cycle = elm.doc == n.doc && crate::tree::is_inclusive_ancestor(d, elm.id, n.id);
        let foreign = before.is_some_and(|b| b.doc != n.doc || !d.ancestors(b.id).any(|a| a == n.id));
        (cycle, foreign)
    })?;
    if cycle {
        return crate::exception::throw(vm, "HierarchyRequestError", "the element contains the select");
    }
    if foreign {
        return crate::exception::throw(vm, "NotFoundError", "the reference element isn't in the select");
    }
    if before == Some(elm) {
        return Ok(Value::Undefined);
    }
    let parent = match before {
        Some(b) => with_doc(vm, h, n.doc, |d| d.parent(b.id))?.map_or(n, |p| n.with(p)),
        None => n,
    };
    crate::tree::pre_insert(vm, h, elm, parent, before)?;
    Ok(Value::Undefined)
}

/// §2.6.3 remove(index): remove the option at `index` from its parent, if any.
fn options_remove(vm: &mut Vm, h: &Host, n: NodeRef, index: &Value) -> R {
    let i = vm.to_int32(index)?;
    let opts = with_doc(vm, h, n.doc, |d| d.list_of_options(n.id))?;
    if let Some(&o) = usize::try_from(i).ok().and_then(|i| opts.get(i)) {
        crate::tree::remove(vm, h, n.with(o), false)?;
    }
    Ok(Value::Undefined)
}

/// §2.6.3 setting the length of the options: add new blank options at the end of the select,
/// or remove the last options from their parents.
fn options_set_length(vm: &mut Vm, h: &Host, n: NodeRef, v: &Value) -> R {
    let len = vm.to_uint32(v)? as usize;
    let opts = with_doc(vm, h, n.doc, |d| d.list_of_options(n.id))?;
    // Growing to more than 100,000 options does nothing.
    if len > opts.len() && len > 100_000 {
        return Ok(Value::Undefined);
    }
    if len > opts.len() {
        let frag = with_doc_mut(vm, h, n.doc, |d| {
            let frag = d.create_fragment();
            for _ in opts.len()..len {
                let o = d.create_element(bb_dom::Namespace::Html, "option", Vec::new());
                d.append_child(frag, o);
            }
            frag
        })?;
        crate::tree::pre_insert(vm, h, n.with(frag), n, None)?;
    } else {
        for &o in opts[len..].iter().rev() {
            crate::tree::remove(vm, h, n.with(o), false)?;
        }
    }
    Ok(Value::Undefined)
}

fn options_selected_index(vm: &mut Vm, h: &Host, n: NodeRef) -> R {
    let i =
        with_doc(vm, h, n.doc, |d| d.list_of_options(n.id).iter().position(|&o| d.option_selectedness(o)))?;
    Ok(Value::Number(i.map_or(-1.0, |i| i as f64)))
}

fn options_set_selected_index(vm: &mut Vm, h: &Host, n: NodeRef, v: &Value) -> R {
    let i = vm.to_int32(v)?;
    // [CEReactions]: the selectedcontent's new clones get theirs before this returns.
    crate::ce::enter(h);
    let r = with_doc_mut(vm, h, n.doc, |d| d.set_selected_index(n.id, usize::try_from(i).ok()));
    crate::ce::leave(vm, h);
    r?;
    Ok(Value::Undefined)
}

/// The select of an HTMLOptionsCollection `this`.
fn options_select(vm: &mut Vm, c: &NativeCall) -> JsResult<(std::rc::Rc<Host>, NodeRef)> {
    let (_, id) = this_of(vm, &c.this, C::HTMLOptionsCollection)?;
    let h = host(vm)?;
    match crate::collections::kind_of(&h, id) {
        Some(CollKind::Options(n)) => Ok((h, n)),
        _ => vm.type_error("Illegal invocation"),
    }
}

/// HTMLOptionsCollection (HTML §2.6.3): length (settable), add, remove and selectedIndex;
/// its indexed setter is the select's (`set_select_index`).
pub fn setup_options_collection(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "length",
        |vm, c| {
            let (h, n) = options_select(vm, &c)?;
            Ok(Value::Number(with_doc(vm, &h, n.doc, |d| d.list_of_options(n.id).len())? as f64))
        },
        Some(|vm, c| {
            let (h, n) = options_select(vm, &c)?;
            options_set_length(vm, &h, n, &c.arg(0))
        }),
    );
    op(vm, proto, "add", 1, |vm, c| {
        let (h, n) = options_select(vm, &c)?;
        options_add(vm, &h, n, &c)
    });
    op(vm, proto, "remove", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let (h, n) = options_select(vm, &c)?;
        options_remove(vm, &h, n, &c.arg(0))
    });
    attr(
        vm,
        proto,
        "selectedIndex",
        |vm, c| {
            let (h, n) = options_select(vm, &c)?;
            options_selected_index(vm, &h, n)
        },
        Some(|vm, c| {
            let (h, n) = options_select(vm, &c)?;
            options_set_selected_index(vm, &h, n, &c.arg(0))
        }),
    );
}

pub fn setup_select(vm: &mut Vm, proto: ObjRef) {
    // WebIDL §3.7.11: implicit iteration uses the live indexed properties.
    crate::collections::array_iterable(vm, proto, false);
    setup_validation(vm, proto);
    // §4.10.7 add(element, before): an option or optgroup goes in before `before` (an
    // element, or the index of an option), or at the end.
    op(vm, proto, "add", 1, |vm, c| {
        let (h, n) = el(vm, &c, C::HTMLSelectElement)?;
        options_add(vm, &h, n, &c)
    });
    // remove(index) removes an option; remove() is ChildNode's.
    op(vm, proto, "remove", 0, |vm, c| {
        let (h, n) = el(vm, &c, C::HTMLSelectElement)?;
        if c.args.is_empty() {
            crate::tree::remove(vm, &h, n, false)?;
            return Ok(Value::Undefined);
        }
        options_remove(vm, &h, n, &c.arg(0))
    });
    op(vm, proto, "item", 1, |vm, c| {
        let (h, n) = el(vm, &c, C::HTMLSelectElement)?;
        let i = vm.to_uint32(&c.arg(0))? as usize;
        let o = with_doc(vm, &h, n.doc, |d| d.list_of_options(n.id).get(i).copied())?;
        wrap_opt(vm, &h, o.map(|o| n.with(o)))
    });
    op(vm, proto, "namedItem", 1, |vm, c| {
        let name = rstr(vm, &c.arg(0))?;
        let (h, n) = el(vm, &c, C::HTMLSelectElement)?;
        // HTML §2.6.2 namedItem: nothing for the empty string.
        if name.is_empty() {
            return Ok(Value::Null);
        }
        let o = with_doc(vm, &h, n.doc, |d| {
            d.list_of_options(n.id)
                .into_iter()
                .find(|&o| d.attr(o, "id") == Some(name.as_str()) || d.attr(o, "name") == Some(name.as_str()))
        })?;
        wrap_opt(vm, &h, o.map(|o| n.with(o)))
    });
    attr(vm, proto, "form", form_attr, None);
    op(vm, proto, "showPicker", 0, select_show_picker);
    // HTML §4.10.7: the selected options, live.
    attr(
        vm,
        proto,
        "selectedOptions",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLSelectElement)?;
            collection(vm, &h, CollKind::SelectedOptions(n), Some((16, n.pack())))
        },
        None,
    );
    attr(
        vm,
        proto,
        "options",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLSelectElement)?;
            collection(vm, &h, CollKind::Options(n), Some((5, n.pack())))
        },
        None,
    );
    attr(
        vm,
        proto,
        "length",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLSelectElement)?;
            Ok(Value::Number(with_doc(vm, &h, n.doc, |d| d.list_of_options(n.id).len())? as f64))
        },
        Some(|vm, c| {
            let (h, n) = el(vm, &c, C::HTMLSelectElement)?;
            options_set_length(vm, &h, n, &c.arg(0))
        }),
    );
    attr(
        vm,
        proto,
        "type",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLSelectElement)?;
            let m = with_doc(vm, &h, n.doc, |d| d.attr(n.id, "multiple").is_some())?;
            Ok(js(if m { "select-multiple" } else { "select-one" }))
        },
        None,
    );
    attr(
        vm,
        proto,
        "selectedIndex",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLSelectElement)?;
            options_selected_index(vm, &h, n)
        },
        Some(|vm, c| {
            let (h, n) = el(vm, &c, C::HTMLSelectElement)?;
            options_set_selected_index(vm, &h, n, &c.arg(0))
        }),
    );
    attr(
        vm,
        proto,
        "value",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLSelectElement)?;
            let v = with_doc(vm, &h, n.doc, |d| {
                d.list_of_options(n.id)
                    .into_iter()
                    .find(|&o| d.option_selectedness(o))
                    .map(|o| option_value(d, o))
            })?;
            Ok(js(&v.unwrap_or_default()))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, n) = el(vm, &c, C::HTMLSelectElement)?;
            crate::ce::enter(&h);
            // HTML §4.10.7: only the first option with that value stays selected (none if no
            // option has it).
            let r = with_doc_mut(vm, &h, n.doc, |d| {
                let i = d.list_of_options(n.id).iter().position(|&o| option_value(d, o) == v);
                d.set_selected_index(n.id, i);
            });
            crate::ce::leave(vm, &h);
            r?;
            Ok(Value::Undefined)
        }),
    );
}

/// HTML §4.10.10 option value: its value attribute, else its text.
fn option_value(d: &bb_dom::Document, o: bb_dom::NodeId) -> String {
    match d.attr(o, "value") {
        Some(v) => v.to_string(),
        None => option_text(d, o),
    }
}

/// HTML §4.10.10 option text: descendant text (not in scripts), whitespace collapsed.
fn option_text(d: &bb_dom::Document, o: bb_dom::NodeId) -> String {
    let mut s = String::new();
    for x in d.descendants(o) {
        if let NodeData::Text(t) = &d.node(x).data {
            // Not inside an HTML or SVG script element.
            let script = |a: bb_dom::NodeId| {
                d.element(a).is_some_and(|e| {
                    e.name == "script" && matches!(e.ns, bb_dom::Namespace::Html | bb_dom::Namespace::Svg)
                })
            };
            if !d.ancestors(x).take_while(|&a| a != o).any(script) {
                s.push_str(t);
            }
        }
    }
    s.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn setup_option(vm: &mut Vm, proto: ObjRef) {
    // HTML §4.10.10: the form of the select that is its parent (or its optgroup parent's
    // parent), else null.
    attr(
        vm,
        proto,
        "form",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLOptionElement)?;
            let f = with_doc(vm, &h, n.doc, |d| {
                let parent = d.parent(n.id)?;
                let select = if d.is_html(parent, "optgroup") { d.parent(parent)? } else { parent };
                d.is_html(select, "select").then(|| d.form_owner(select)).flatten()
            })?;
            wrap_opt(vm, &h, f.map(|f| n.with(f)))
        },
        None,
    );
    attr(
        vm,
        proto,
        "value",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLOptionElement)?;
            Ok(js(&with_doc(vm, &h, n.doc, |d| option_value(d, n.id))?))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, n) = el(vm, &c, C::HTMLOptionElement)?;
            crate::mutation::set_or_remove(vm, &h, n, "value", Some(&v))?;
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "text",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLOptionElement)?;
            Ok(js(&with_doc(vm, &h, n.doc, |d| option_text(d, n.id))?))
        },
        Some(crate::dom::text_content_set),
    );
    attr(
        vm,
        proto,
        "selected",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLOptionElement)?;
            Ok(Value::Bool(with_doc(vm, &h, n.doc, |d| d.option_selectedness(n.id))?))
        },
        Some(|vm, c| {
            let v = vm.to_boolean(&c.arg(0));
            let (h, n) = el(vm, &c, C::HTMLOptionElement)?;
            crate::ce::enter(&h);
            let r = with_doc_mut(vm, &h, n.doc, |d| d.set_option_selected(n.id, v));
            crate::ce::leave(vm, &h);
            r?;
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "index",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLOptionElement)?;
            let i = with_doc(vm, &h, n.doc, |d| {
                d.nearest_ancestor_select(n.id)
                    .and_then(|s| d.list_of_options(s).iter().position(|&o| o == n.id))
            })?;
            Ok(Value::Number(i.unwrap_or(0) as f64))
        },
        None,
    );
}

/// HTMLFieldSetElement (§4.10.15): `elements`, `form`, `type`.
pub fn setup_fieldset(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "elements",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLFieldSetElement)?;
            collection(vm, &h, CollKind::Filtered(n, DescFilter::FieldsetElements), Some((30, n.pack())))
        },
        None,
    );
    attr(vm, proto, "form", form_attr, None);
    setup_validation(vm, proto);
    attr(
        vm,
        proto,
        "type",
        |vm, c| {
            el(vm, &c, C::HTMLFieldSetElement)?;
            Ok(js("fieldset"))
        },
        None,
    );
}

/// HTMLLabelElement (§4.10.4): `control` and `form`.
pub fn setup_label(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "control",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLLabelElement)?;
            let t = with_doc(vm, &h, n.doc, |d| d.labeled_control(n.id))?;
            wrap_opt(vm, &h, t.map(|t| n.with(t)))
        },
        None,
    );
    attr(
        vm,
        proto,
        "form",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLLabelElement)?;
            let f = with_doc(vm, &h, n.doc, |d| d.labeled_control(n.id).and_then(|t| d.form_owner(t)))?;
            wrap_opt(vm, &h, f.map(|f| n.with(f)))
        },
        None,
    );
}

/// The `autocomplete` IDL attribute of input, select and textarea elements (HTML §4.10.18.7.1):
/// the IDL-exposed autofill value; setting it sets the content attribute.
pub fn setup_autocomplete(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "autocomplete",
        |vm, c| {
            let Some(n) = node_of(vm, &c.this) else { return vm.type_error("Illegal invocation") };
            let h = crate::host::host(vm)?;
            Ok(js(&with_doc(vm, &h, n.doc, |d| d.autofill_idl_value(n.id))?))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let Some(n) = node_of(vm, &c.this) else { return vm.type_error("Illegal invocation") };
            let h = crate::host::host(vm)?;
            crate::mutation::set_or_remove(vm, &h, n, "autocomplete", Some(&v))?;
            Ok(Value::Undefined)
        }),
    );
}

/// HTMLOptionElement `label` (HTML §4.10.10): the label attribute, or else the option's text.
pub fn setup_option_label(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "label",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLOptionElement)?;
            let label = with_doc(vm, &h, n.doc, |d| {
                d.attr(n.id, "label").map(str::to_string).unwrap_or_else(|| option_text(d, n.id))
            })?;
            Ok(js(&label))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, n) = el(vm, &c, C::HTMLOptionElement)?;
            crate::mutation::set_or_remove(vm, &h, n, "label", Some(&v))?;
            Ok(Value::Undefined)
        }),
    );
}

/// HTMLLegendElement `form` (HTML §4.10.16): its fieldset parent's form owner, or null.
pub fn setup_legend(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "form",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLLegendElement)?;
            let f = with_doc(vm, &h, n.doc, |d| {
                d.parent(n.id).filter(|&p| d.is_html(p, "fieldset")).and_then(|p| d.form_owner(p))
            })?;
            wrap_opt(vm, &h, f.map(|f| n.with(f)))
        },
        None,
    );
}

/// HTMLDataListElement `options` (HTML §4.10.8): its option descendants.
pub fn setup_datalist(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "options",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLDataListElement)?;
            collection(vm, &h, CollKind::Filtered(n, crate::host::DescFilter::Options), Some((17, n.pack())))
        },
        None,
    );
}

/// The `form` getter of a listed element without other form members here (object; HTML
/// §4.10.18.3).
pub fn setup_form_getter(vm: &mut Vm, proto: ObjRef) {
    attr(vm, proto, "form", form_attr, None);
}

pub fn setup_form(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "elements",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLFormElement)?;
            collection(vm, &h, CollKind::FormElements(n), Some((6, n.pack())))
        },
        None,
    );
    attr(
        vm,
        proto,
        "length",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLFormElement)?;
            // The number of `elements`: the listed controls but image buttons (HTML §4.10.3).
            let count = with_doc(vm, &h, n.doc, |d| {
                d.form_controls(n.id)
                    .into_iter()
                    .filter(|&x| !(d.is_html(x, "input") && d.input_type(x) == bb_dom::InputType::Image))
                    .count()
            })?;
            Ok(Value::Number(count as f64))
        },
        None,
    );
    // HTML §4.10.3: autocomplete is an enumerated attribute, "on" when missing or invalid.
    attr(
        vm,
        proto,
        "autocomplete",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLFormElement)?;
            let off = with_doc(vm, &h, n.doc, |d| {
                d.attr(n.id, "autocomplete").is_some_and(|v| v.eq_ignore_ascii_case("off"))
            })?;
            Ok(js(if off { "off" } else { "on" }))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, n) = el(vm, &c, C::HTMLFormElement)?;
            crate::mutation::set_or_remove(vm, &h, n, "autocomplete", Some(&v))?;
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "method",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLFormElement)?;
            let m = with_doc(vm, &h, n.doc, |d| d.attr(n.id, "method").unwrap_or("").to_ascii_lowercase())?;
            Ok(js(if matches!(m.as_str(), "post" | "dialog") { &m } else { "get" }))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, n) = el(vm, &c, C::HTMLFormElement)?;
            crate::mutation::set_or_remove(vm, &h, n, "method", Some(&v))?;
            Ok(Value::Undefined)
        }),
    );
    // enctype and its alias encoding reflect the enctype attribute, limited to known values
    // (HTML §4.10.18.6).
    for name in ["enctype", "encoding"] {
        attr(
            vm,
            proto,
            name,
            |vm, c| {
                let (h, n) = el(vm, &c, C::HTMLFormElement)?;
                let m =
                    with_doc(vm, &h, n.doc, |d| d.attr(n.id, "enctype").unwrap_or("").to_ascii_lowercase())?;
                Ok(js(if matches!(m.as_str(), "multipart/form-data" | "text/plain") {
                    &m
                } else {
                    "application/x-www-form-urlencoded"
                }))
            },
            Some(|vm, c| {
                let v = rstr(vm, &c.arg(0))?;
                let (h, n) = el(vm, &c, C::HTMLFormElement)?;
                crate::mutation::set_or_remove(vm, &h, n, "enctype", Some(&v))?;
                Ok(Value::Undefined)
            }),
        );
    }
    op(vm, proto, "reset", 0, |vm, c| {
        let (h, n) = el(vm, &c, C::HTMLFormElement)?;
        // [CEReactions]: formResetCallback runs before reset() returns.
        crate::ce::enter(&h);
        let r = reset(vm, &h, n);
        crate::ce::leave(vm, &h);
        r?;
        Ok(Value::Undefined)
    });
    // submit() submits without a submit event; requestSubmit(submitter) fires one first and
    // submits unless it is canceled (HTML §4.10.18.4). The embedder does the submission.
    op(vm, proto, "submit", 0, |vm, c| {
        let (h, n) = el(vm, &c, C::HTMLFormElement)?;
        submit(vm, &h, n, None, false)?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "requestSubmit", 0, |vm, c| {
        let (h, n) = el(vm, &c, C::HTMLFormElement)?;
        let submitter = match c.arg(0) {
            Value::Undefined | Value::Null => None,
            v => {
                let Some(s) = node_of(vm, &v) else {
                    return vm.type_error("the submitter must be an element");
                };
                if !with_doc(vm, &h, s.doc, |d| crate::forms::submit_button(d, s.id))? {
                    return vm.type_error("the submitter must be a submit button");
                }
                let owner = with_doc(vm, &h, s.doc, |d| d.form_owner(s.id))?;
                if owner != Some(n.id) || s.doc != n.doc {
                    return crate::exception::throw(
                        vm,
                        "NotFoundError",
                        "the submitter isn't a submit button of this form",
                    );
                }
                Some(s)
            }
        };
        request_submit(vm, &h, n, submitter, false)?;
        Ok(Value::Undefined)
    });
    for name in ["checkValidity", "reportValidity"] {
        op(vm, proto, name, 0, |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLFormElement)?;
            Ok(Value::Bool(check_form(vm, &h, n)?))
        });
    }
}

/// HTML §4.10.21.3 step 4: the sandboxed forms browsing context flag stops a submission,
/// before its validation and submit event.
fn sandboxed(h: &Host) -> bool {
    let sandboxed = crate::sandbox::has(h, crate::sandbox::FORMS);
    if sandboxed {
        h.console.borrow_mut().push("the sandbox blocked a form submission".into());
    }
    sandboxed
}

/// HTML §4.10.21.3: interactive validation and the cancelable submit event.
/// No RefCell borrow survives a callback, including recursive requestSubmit().
/// `trusted`: the user submits it, rather than a script.
pub fn request_submit(
    vm: &mut Vm,
    h: &Host,
    form: NodeRef,
    submitter: Option<NodeRef>,
    trusted: bool,
) -> JsResult<()> {
    if sandboxed(h) {
        return Ok(());
    }
    if !with_doc(vm, h, form.doc, |doc| doc.is_connected(form.id))?
        || !h.submitting_forms.borrow_mut().insert(form)
    {
        return Ok(());
    }
    let result = (|| {
        let skip_validation = with_doc(vm, h, form.doc, |doc| {
            doc.attr(form.id, "novalidate").is_some()
                || submitter.is_some_and(|s| doc.attr(s.id, "formnovalidate").is_some())
        })?;
        if !skip_validation {
            let invalid = invalid_controls(vm, h, form)?;
            if !invalid.is_empty() {
                // §4.10.21.2 "interactively validate the constraints" step 3.
                // TODO: for requestSubmit() and reportValidity(), too.
                let shown = invalid.iter().find(|(_, shown)| *shown);
                if let Some((n, _)) = shown.filter(|_| is_browsers(h, trusted)) {
                    leave(h, UserAct::Invalid(n.id));
                }
                return Ok(());
            }
        }
        if crate::events::fire_submit(vm, h, form, submitter)? {
            submit(vm, h, form, submitter, trusted)?;
        }
        Ok(())
    })();
    h.submitting_forms.borrow_mut().remove(&form);
    result
}

/// HTML §4.10.21.3: capture the entry list now; navigate an existing frame in a
/// later task, or hand a top-level navigation to the embedder. New auxiliary
/// contexts are not implemented here yet.
pub fn submit(
    vm: &mut Vm,
    h: &Host,
    form: NodeRef,
    submitter: Option<NodeRef>,
    trusted: bool,
) -> JsResult<()> {
    if sandboxed(h) {
        return Ok(());
    }
    // The dialog method closes the form's dialog (the submitter's formmethod wins).
    let method = with_doc(vm, h, form.doc, |d| {
        submitter
            .and_then(|s| d.attr(s.id, "formmethod"))
            .or_else(|| d.attr(form.id, "method"))
            .map(str::to_ascii_lowercase)
    })?;
    if method.as_deref() == Some("dialog") {
        return crate::dialog::submit_form(vm, h, form, submitter);
    }
    if form.doc != h.main() {
        return Ok(());
    }
    // Steps 12–14: the entry list, constructed with the formdata event (none while it's
    // already being constructed).
    let encoding =
        with_doc(vm, h, form.doc, |d| crate::form_submission::form_encoding(d, form.id, d.encoding))?;
    let Some(list) = crate::blob::construct_entry_list(vm, h, form, submitter.map(|n| n.id), encoding, None)?
    else {
        return Ok(());
    };
    let entries = crate::blob::entry_values(vm, list);
    let base = base_url(h, form.doc);
    let url = h.url.borrow().clone();
    let submission = with_doc(vm, h, form.doc, |doc| {
        // Step 15: the formdata event's listeners may have disconnected the form.
        if !doc.is_connected(form.id) {
            return None;
        }
        crate::form_submission::submission_of(
            doc,
            form.id,
            submitter.map(|n| n.id),
            entries,
            &url,
            &base,
            doc.encoding,
        )
    })?;
    let Some(mut submission) = submission else { return Ok(()) };
    if is_browsers(h, trusted) {
        crate::frames::drop_submissions(h, |previous| previous == form);
        leave(h, UserAct::Submit(submission.into()));
        return Ok(());
    }
    if let Some(source) = crate::frames::family(h).into_iter().find(|source| std::ptr::eq(source.as_ref(), h))
    {
        let mut by = Initiation::by_element(submitter.unwrap_or(form), trusted);
        by.form = submission.source.entries.take();
        crate::frames::submit_form(&source, form, submission, by);
    }
    Ok(())
}

/// HTML §4.10.21.5 "reset" form `form` (after its reset event): the controls' reset
/// algorithms, then its form-associated custom elements' formResetCallback.
/// (Called from `form.reset()` its callbacks run at the end of that [CEReactions] scope;
/// from a reset button, in the backup element queue.)
pub fn reset(vm: &mut Vm, h: &Host, form: NodeRef) -> JsResult<()> {
    // An output's reset algorithm changes its children (HTML §4.10.12).
    let outputs: Vec<NodeRef> = with_doc(vm, h, form.doc, |d| {
        d.form_controls(form.id)
            .into_iter()
            .filter(|&x| d.is_html(x, "output"))
            .map(|x| form.with(x))
            .collect()
    })?;
    for o in outputs {
        crate::form_values::reset_output(vm, h, o)?;
    }
    let r = with_doc_mut(vm, h, form.doc, |d| d.reset_form(form.id));
    crate::internals::form_reset(vm, h, form);
    h.mark_dirty();
    r
}

// ---- constraint validation (HTML §4.10.21) ----

/// HTML §4.10.5.3.6: whether `value` matches `pattern` compiled as `^(?:pattern)$` with the
/// `v` flag (None if the pattern isn't a valid regular expression with that flag).
fn pattern_matches(pattern: &str, value: &str) -> Option<bool> {
    bb_js::regexp::validate(pattern, true, true).ok()?;
    let body = format!("^(?:{pattern})$");
    bb_js::regexp::validate(&body, true, true).ok()?;
    let flags = bb_js::vm::regex::Flags { unicode: true, sets: true, ..Default::default() };
    let re = bb_js::vm::regex::Regex::new(&body.encode_utf16().collect::<Vec<u16>>(), flags);
    let text: Vec<u16> = value.encode_utf16().collect();
    let mut budget = 10_000_000u64;
    // TODO(HTML §4.10.5.3.6): non-regular patterns (backreferences/lookarounds)
    // can still exceed the work budget and need a non-exponential fallback.
    re.test_at(&text, 0, &mut budget).ok()
}

/// Give bb-dom the checks it can't do itself (patterns, absolute URLs).
pub fn install_validity_hooks() {
    bb_dom::validity::set_hooks(bb_dom::validity::Hooks {
        pattern_matches,
        valid_absolute_url: |s| bb_url::Url::parse(s).is_ok(),
    });
}

/// §4.10.21.2 "check validity" of a built-in control or form-associated custom element: an
/// invalid candidate fires a cancelable `invalid`; returns (valid, the event wasn't
/// canceled).
pub fn check_element(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<(bool, bool)> {
    let (candidate, face) =
        with_doc(vm, h, n.doc, |d| (d.is_validation_candidate(n.id), d.is_form_associated_custom(n.id)))?;
    if face {
        return Ok((crate::internals::check_face(vm, h, n)?, true));
    }
    if !candidate || with_doc(vm, h, n.doc, |d| d.is_valid_control(n.id))? {
        return Ok((true, true));
    }
    let t = wrap(vm, h, n)?;
    let not_canceled = crate::events::fire(vm, h, t, "invalid", false, true)?;
    Ok((false, not_canceled))
}

/// §4.10.21.2 "statically validate the constraints" of a form: `invalid` at each invalid
/// candidate; returns these, each with whether that event wasn't canceled.
fn invalid_controls(vm: &mut Vm, h: &Host, form: NodeRef) -> JsResult<Vec<(NodeRef, bool)>> {
    let controls = with_doc(vm, h, form.doc, |d| d.form_controls(form.id))?;
    let mut out = Vec::new();
    for c in controls {
        let (valid, shown) = check_element(vm, h, form.with(c))?;
        if !valid {
            out.push((form.with(c), shown));
        }
    }
    Ok(out)
}

/// Whether all of a form's controls are valid (`invalid` is fired at the others).
pub fn check_form(vm: &mut Vm, h: &Host, form: NodeRef) -> JsResult<bool> {
    Ok(invalid_controls(vm, h, form)?.is_empty())
}

/// The constraint validation API on a control interface (§4.10.21.3): willValidate,
/// validity, validationMessage, checkValidity, reportValidity, setCustomValidity.
pub fn setup_validation(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "willValidate",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLElement)?;
            Ok(Value::Bool(with_doc(vm, &h, n.doc, |d| d.is_validation_candidate(n.id))?))
        },
        None,
    );
    attr(
        vm,
        proto,
        "validity",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLElement)?;
            crate::collections::cached_object(vm, &h, (40, n.pack()), |vm, h| {
                vm.new_host_object(Some(h.proto(C::ValidityState)), C::ValidityState as u32, n.pack(), false)
            })
        },
        None,
    );
    attr(
        vm,
        proto,
        "validationMessage",
        |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLElement)?;
            Ok(js(&with_doc(vm, &h, n.doc, |d| d.validation_message(n.id))?))
        },
        None,
    );
    for name in ["checkValidity", "reportValidity"] {
        // reportValidity would also show the problem; the browser does that only when a
        // submission is blocked (there is no reporting from scripts yet).
        op(vm, proto, name, 0, |vm, c| {
            let (h, n) = el(vm, &c, C::HTMLElement)?;
            Ok(Value::Bool(check_element(vm, &h, n)?.0))
        });
    }
    op(vm, proto, "setCustomValidity", 1, |vm, c| {
        let m = rstr(vm, &c.arg(0))?;
        let (h, n) = el(vm, &c, C::HTMLElement)?;
        with_doc_mut(vm, &h, n.doc, |d| d.set_custom_validity(n.id, &bb_dom::normalize_newlines(&m)))?;
        h.mark_dirty();
        Ok(Value::Undefined)
    });
}

/// Whether `el` is a submit button (HTML §4.10.2): a `<button>` in the Submit Button state
/// (the default), `<input type=submit>` or `<input type=image>`.
pub fn submit_button(d: &bb_dom::Document, el: bb_dom::NodeId) -> bool {
    if d.is_html(el, "button") {
        return d.button_type(el) == "submit";
    }
    d.is_html(el, "input") && matches!(d.input_type(el), bb_dom::InputType::Submit | bb_dom::InputType::Image)
}

/// Whether `n` is a disabled form control: such a one gets no `click` events, whether from input
/// (HTML §4.10.19.5) or from `click()` (§6.5.3).
pub fn is_disabled_control(d: &bb_dom::Document, n: bb_dom::NodeId) -> bool {
    ["button", "input", "select", "textarea"].iter().any(|t| d.is_html(n, t)) && d.is_disabled(n)
}
