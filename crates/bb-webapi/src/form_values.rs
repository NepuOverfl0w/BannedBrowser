//! The value interfaces of `<progress>` (HTML §4.10.13), `<meter>` (HTML §4.10.14) and
//! `<output>` (HTML §4.10.12).

use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::host::*;
use crate::idl::attr;

type R = JsResult<Value>;

/// HTML §2.3.4.3 "rules for parsing floating-point number values" (None for an error).
pub fn parse_float(s: &str) -> Option<f64> {
    let s = s.trim_start_matches([' ', '\t', '\n', '\x0c', '\r']);
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
        i += 1;
    }
    let digits_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let mut had = i > digits_start;
    if i < b.len() && b[i] == b'.' {
        let f = i + 1;
        let mut j = f;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j > f {
            had = true;
            i = j;
        } else if had {
            i = f - 1;
        }
    }
    if !had {
        return None;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'-' || b[j] == b'+') {
            j += 1;
        }
        let e = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j > e {
            i = j;
        }
    }
    // "-0" is 0 (the rules return 0 for a zero value); a value too large to represent is
    // an error.
    s[..i].parse::<f64>().ok().filter(|n| n.is_finite()).map(|n| if n == 0.0 { 0.0 } else { n })
}

/// The parsed content attribute `name` of `n` (None if absent or an error).
fn number_attr(vm: &mut Vm, h: &Host, n: NodeRef, name: &str) -> JsResult<Option<f64>> {
    with_doc(vm, h, n.doc, |d| d.attr(n.id, name).and_then(parse_float))
}

/// A `double` IDL argument (WebIDL §3.2.4.6: a non-finite value is a TypeError).
fn double_arg(vm: &mut Vm, v: &Value) -> JsResult<f64> {
    let x = vm.to_number(v)?;
    if !x.is_finite() {
        return vm.type_error("the value is not a finite number");
    }
    Ok(x)
}

/// Set content attribute `name` to "the best representation of the number as a
/// floating-point number" (HTML §2.3.4.3: the JavaScript Number to String conversion).
fn set_number(vm: &mut Vm, h: &Host, n: NodeRef, name: &str, x: f64) -> JsResult<()> {
    let s = bb_js::vm::value::number_to_string(x);
    crate::mutation::set_or_remove(vm, h, n, name, Some(&s))
}

// ---- progress (HTML §4.10.13) ----

/// (current value or None when indeterminate, maximum value).
fn progress_values(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<(Option<f64>, f64)> {
    let max = number_attr(vm, h, n, "max")?.filter(|m| *m > 0.0).unwrap_or(1.0);
    let present = with_doc(vm, h, n.doc, |d| d.attr(n.id, "value").is_some())?;
    if !present {
        return Ok((None, max));
    }
    let v = number_attr(vm, h, n, "value")?.filter(|v| *v > 0.0).unwrap_or(0.0);
    Ok((Some(v.min(max)), max))
}

pub fn setup_progress(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "value",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::HTMLProgressElement)?;
            Ok(Value::Number(progress_values(vm, &h, n)?.0.unwrap_or(0.0)))
        },
        Some(|vm, c| {
            let x = double_arg(vm, &c.arg(0))?;
            let (h, n) = this_node(vm, &c.this, C::HTMLProgressElement)?;
            set_number(vm, &h, n, "value", x)?;
            Ok(Value::Undefined)
        }),
    );
    // Reflects max, limited to only positive numbers with fallback 1.0 (HTML §2.6.1).
    attr(
        vm,
        proto,
        "max",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::HTMLProgressElement)?;
            Ok(Value::Number(progress_values(vm, &h, n)?.1))
        },
        Some(|vm, c| {
            let x = double_arg(vm, &c.arg(0))?;
            let (h, n) = this_node(vm, &c.this, C::HTMLProgressElement)?;
            if x > 0.0 {
                set_number(vm, &h, n, "max", x)?;
            }
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "position",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::HTMLProgressElement)?;
            Ok(Value::Number(match progress_values(vm, &h, n)? {
                (Some(v), max) => v / max,
                (None, _) => -1.0,
            }))
        },
        None,
    );
    crate::collections::setup_labels(vm, proto);
}

// ---- meter (HTML §4.10.14) ----

/// The meter's (minimum, maximum, actual value, low boundary, high boundary, optimum point).
fn meter_values(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<[f64; 6]> {
    let min = number_attr(vm, h, n, "min")?.unwrap_or(0.0);
    let max = number_attr(vm, h, n, "max")?.unwrap_or(1.0).max(min);
    let value = number_attr(vm, h, n, "value")?.unwrap_or(0.0).clamp(min, max);
    let low = number_attr(vm, h, n, "low")?.unwrap_or(min).clamp(min, max);
    let high = number_attr(vm, h, n, "high")?.unwrap_or(max).clamp(low, max);
    let optimum = number_attr(vm, h, n, "optimum")?.unwrap_or((min + max) / 2.0).clamp(min, max);
    Ok([min, max, value, low, high, optimum])
}

pub fn setup_meter(vm: &mut Vm, proto: ObjRef) {
    // Each IDL attribute returns its computed value and sets its content attribute.
    macro_rules! meter_attr {
        ($idl:literal, $i:expr) => {
            attr(
                vm,
                proto,
                $idl,
                |vm, c| {
                    let (h, n) = this_node(vm, &c.this, C::HTMLMeterElement)?;
                    Ok(Value::Number(meter_values(vm, &h, n)?[$i]))
                },
                Some(|vm, c| {
                    let x = double_arg(vm, &c.arg(0))?;
                    let (h, n) = this_node(vm, &c.this, C::HTMLMeterElement)?;
                    set_number(vm, &h, n, $idl, x)?;
                    Ok(Value::Undefined)
                }),
            )
        };
    }
    meter_attr!("min", 0);
    meter_attr!("max", 1);
    meter_attr!("value", 2);
    meter_attr!("low", 3);
    meter_attr!("high", 4);
    meter_attr!("optimum", 5);
    crate::collections::setup_labels(vm, proto);
}

// ---- output (HTML §4.10.12) ----

/// DOM §4.4 "string replace all" in `n` with `s`.
fn replace_all_text(vm: &mut Vm, h: &Host, n: NodeRef, s: &str) -> JsResult<()> {
    let node =
        if s.is_empty() { None } else { Some(n.with(with_doc_mut(vm, h, n.doc, |d| d.create_text(s))?)) };
    crate::tree::replace_all(vm, h, node, n)
}

/// The output's default value: its default value override, else its descendant text content.
fn output_default(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<String> {
    with_doc(vm, h, n.doc, |d| {
        d.output_default_override(n.id).map_or_else(|| d.text_content(n.id), str::to_string)
    })
}

/// The output element's reset algorithm: string replace all with its default value, then
/// clear the default value override.
pub fn reset_output(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    let v = output_default(vm, h, n)?;
    replace_all_text(vm, h, n, &v)?;
    with_doc_mut(vm, h, n.doc, |d| d.set_output_default_override(n.id, None))
}

fn output_value_get(vm: &mut Vm, c: NativeCall) -> R {
    let (h, n) = this_node(vm, &c.this, C::HTMLOutputElement)?;
    Ok(js(&with_doc(vm, &h, n.doc, |d| d.text_content(n.id))?))
}

pub fn setup_output(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "defaultValue",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::HTMLOutputElement)?;
            Ok(js(&output_default(vm, &h, n)?))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, n) = this_node(vm, &c.this, C::HTMLOutputElement)?;
            let overridden = with_doc(vm, &h, n.doc, |d| d.output_default_override(n.id).is_some())?;
            if overridden {
                with_doc_mut(vm, &h, n.doc, |d| d.set_output_default_override(n.id, Some(v)))?;
            } else {
                replace_all_text(vm, &h, n, &v)?;
            }
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "value",
        output_value_get,
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, n) = this_node(vm, &c.this, C::HTMLOutputElement)?;
            let def = output_default(vm, &h, n)?;
            with_doc_mut(vm, &h, n.doc, |d| d.set_output_default_override(n.id, Some(def)))?;
            replace_all_text(vm, &h, n, &v)?;
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "type",
        |vm, c| {
            this_node(vm, &c.this, C::HTMLOutputElement)?;
            Ok(js("output"))
        },
        None,
    );
    crate::collections::setup_html_for(vm, proto);
    crate::collections::setup_labels(vm, proto);
}

#[cfg(test)]
mod tests {
    use super::parse_float;

    #[test]
    fn floating_point_rules() {
        assert_eq!(parse_float(" 1.5e2x"), Some(150.0));
        assert_eq!(parse_float("+2"), Some(2.0));
        assert_eq!(parse_float(".5"), Some(0.5));
        assert_eq!(parse_float("1."), Some(1.0));
        assert_eq!(parse_float("-0"), Some(0.0));
        assert!(parse_float("-0").unwrap().is_sign_positive());
        assert_eq!(parse_float("e5"), None);
        assert_eq!(parse_float("1e400"), None);
    }
}
