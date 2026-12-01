//! Attributes of processing instructions (DOM §4.13): a ProcessingInstruction's attributes
//! are the pseudo-attributes of its data (Associating Style Sheets with XML documents §3
//! PseudoAtts), parsed whenever they are read; the attribute methods write them back
//! through DOM's "update data from attributes", a "replace data" (so mutation observers
//! see a characterData record).

use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::JsString;
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::exception::throw;
use crate::host::*;
use crate::idl::op;

/// XML 1.0 §2.3 NameStartChar.
fn name_start(c: char) -> bool {
    matches!(c, ':' | 'A'..='Z' | '_' | 'a'..='z'
        | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{2FF}' | '\u{370}'..='\u{37D}'
        | '\u{37F}'..='\u{1FFF}' | '\u{200C}'..='\u{200D}' | '\u{2070}'..='\u{218F}'
        | '\u{2C00}'..='\u{2FEF}' | '\u{3001}'..='\u{D7FF}' | '\u{F900}'..='\u{FDCF}'
        | '\u{FDF0}'..='\u{FFFD}' | '\u{10000}'..='\u{EFFFF}')
}

/// XML 1.0 §2.3 NameChar.
fn name_char(c: char) -> bool {
    name_start(c)
        || matches!(c, '-' | '.' | '0'..='9' | '\u{B7}' | '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}')
}

/// XML 1.0 §2.3 Name.
pub fn is_xml_name(s: &str) -> bool {
    let mut cs = s.chars();
    cs.next().is_some_and(name_start) && cs.all(name_char)
}

/// XML 1.0 §2.2 Char.
fn is_char(c: u32) -> bool {
    matches!(c, 0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF)
}

/// S: XML whitespace.
fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

/// The pseudo-attributes of `data` in order, or None when it doesn't match PseudoAtts
/// (`(S? PseudoAtt (S PseudoAtt)*)? S?`, with `PseudoAtt ::= Name S? '=' S? PseudoAttValue`)
/// or names one twice.
pub fn parse(data: &str) -> Option<Vec<(String, String)>> {
    let cs: Vec<char> = data.chars().collect();
    let mut i = 0;
    let skip = |i: &mut usize| {
        let start = *i;
        while *i < cs.len() && is_space(cs[*i]) {
            *i += 1;
        }
        *i > start
    };
    let mut out: Vec<(String, String)> = Vec::new();
    skip(&mut i);
    while i < cs.len() {
        // Name.
        if !name_start(cs[i]) {
            return None;
        }
        let start = i;
        while i < cs.len() && name_char(cs[i]) {
            i += 1;
        }
        let name: String = cs[start..i].iter().collect();
        skip(&mut i);
        if cs.get(i) != Some(&'=') {
            return None;
        }
        i += 1;
        skip(&mut i);
        // PseudoAttValue: a quoted run of Chars (not the quote, '<' or '&') and
        // references (CharRef, PredefEntityRef).
        let quote = *cs.get(i).filter(|&&q| q == '"' || q == '\'')?;
        i += 1;
        let mut value = String::new();
        loop {
            let c = *cs.get(i)?;
            i += 1;
            if c == quote {
                break;
            }
            match c {
                '<' => return None,
                '&' => {
                    let end = (i..cs.len()).find(|&j| cs[j] == ';')?;
                    let body: String = cs[i..end].iter().collect();
                    i = end + 1;
                    let ch = match body.as_str() {
                        "amp" => '&',
                        "lt" => '<',
                        "gt" => '>',
                        "quot" => '"',
                        "apos" => '\'',
                        b => {
                            let (digits, radix) = if let Some(h) = b.strip_prefix("#x") {
                                (h, 16)
                            } else {
                                (b.strip_prefix('#')?, 10)
                            };
                            let ok = !digits.is_empty()
                                && digits.chars().all(|d| {
                                    if radix == 16 {
                                        d.is_ascii_hexdigit()
                                    } else {
                                        d.is_ascii_digit()
                                    }
                                });
                            if !ok {
                                return None;
                            }
                            let n = u32::from_str_radix(digits, radix).ok().filter(|&n| is_char(n))?;
                            char::from_u32(n)?
                        }
                    };
                    value.push(ch);
                }
                c if is_char(c as u32) => value.push(c),
                _ => return None,
            }
        }
        if out.iter().any(|(n, _)| *n == name) {
            return None;
        }
        out.push((name, value));
        // Another pseudo-attribute needs whitespace first.
        if !skip(&mut i) && i < cs.len() {
            return None;
        }
    }
    Some(out)
}

/// DOM "update data from attributes": `name="value"` pairs, separated by a space, with
/// `&`, `"`, `<` and `>` escaped.
pub fn serialize(attrs: &[(String, String)]) -> String {
    attrs
        .iter()
        .map(|(n, v)| {
            let v = v.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;").replace('>', "&gt;");
            format!("{n}=\"{v}\"")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn pi_this(vm: &mut Vm, c: &NativeCall) -> JsResult<(std::rc::Rc<Host>, NodeRef)> {
    this_node(vm, &c.this, C::ProcessingInstruction)
}

fn data_of(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<String> {
    with_doc(vm, h, n.doc, |d| match &d.node(n.id).data {
        bb_dom::NodeData::ProcessingInstruction { data, .. } => data.clone(),
        _ => String::new(),
    })
}

fn attrs_of(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<Vec<(String, String)>> {
    Ok(parse(&data_of(vm, h, n)?).unwrap_or_default())
}

/// Write `attrs` back as the data ("replace data" of the whole of it).
fn update_data(vm: &mut Vm, h: &Host, n: NodeRef, attrs: &[(String, String)]) -> JsResult<()> {
    let len = crate::mutation::data16(vm, h, n)?.len() as u32;
    crate::mutation::replace_data(vm, h, n, 0, len, &serialize(attrs))
}

/// `v` converted to a string, and whether it matches XML's Name. A lone surrogate would
/// come out of the conversion as U+FFFD (a NameStartChar), so the JS string is checked.
pub fn xml_name_arg(vm: &mut Vm, v: &Value) -> JsResult<(String, bool)> {
    let s = vm.to_string(v)?;
    let lone = char::decode_utf16(s.iter().copied()).any(|c| c.is_err());
    let name = bb_js::vm::to_rust(&s);
    let ok = !lone && is_xml_name(&name);
    Ok((name, ok))
}

/// A name for setAttribute() and toggleAttribute(): it must match XML's Name.
fn checked_name(vm: &mut Vm, v: &Value) -> JsResult<String> {
    let (name, ok) = xml_name_arg(vm, v)?;
    if !ok {
        return throw(vm, "InvalidCharacterError", &format!("'{name}' is not a valid attribute name"));
    }
    Ok(name)
}

/// A value for setAttribute(): its code points must match XML's Char (a lone surrogate
/// doesn't), checked on the JS string itself.
fn checked_value(vm: &mut Vm, v: &Value) -> JsResult<String> {
    let s: JsString = match v {
        Value::String(s) => s.clone(),
        other => {
            let s = rstr(vm, other)?;
            return if s.chars().all(|c| is_char(c as u32)) {
                Ok(s)
            } else {
                throw(
                    vm,
                    "InvalidCharacterError",
                    "the value has characters a processing instruction can't hold",
                )
            };
        }
    };
    let ok = char::decode_utf16(s.iter().copied()).all(|c| c.is_ok_and(|c| is_char(c as u32)));
    if !ok {
        return throw(
            vm,
            "InvalidCharacterError",
            "the value has characters a processing instruction can't hold",
        );
    }
    rstr(vm, v)
}

pub fn setup(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "getAttribute", 1, |vm, c| {
        let name = rstr(vm, &c.arg(0))?;
        let (h, n) = pi_this(vm, &c)?;
        let attrs = attrs_of(vm, &h, n)?;
        Ok(attrs.into_iter().find(|(k, _)| *k == name).map_or(Value::Null, |(_, v)| js(&v)))
    });
    op(vm, proto, "hasAttribute", 1, |vm, c| {
        let name = rstr(vm, &c.arg(0))?;
        let (h, n) = pi_this(vm, &c)?;
        Ok(Value::Bool(attrs_of(vm, &h, n)?.iter().any(|(k, _)| *k == name)))
    });
    op(vm, proto, "getAttributeNames", 0, |vm, c| {
        let (h, n) = pi_this(vm, &c)?;
        let names: Vec<Value> = attrs_of(vm, &h, n)?.into_iter().map(|(k, _)| js(&k)).collect();
        Ok(Value::Object(vm.new_array(names)))
    });
    op(vm, proto, "hasAttributes", 0, |vm, c| {
        let (h, n) = pi_this(vm, &c)?;
        Ok(Value::Bool(!attrs_of(vm, &h, n)?.is_empty()))
    });
    op(vm, proto, "setAttribute", 2, |vm, c| {
        let name = checked_name(vm, &c.arg(0))?;
        let value = checked_value(vm, &c.arg(1))?;
        let (h, n) = pi_this(vm, &c)?;
        let mut attrs = attrs_of(vm, &h, n)?;
        match attrs.iter_mut().find(|(k, _)| *k == name) {
            Some(a) => a.1 = value,
            None => attrs.push((name, value)),
        }
        update_data(vm, &h, n, &attrs)?;
        Ok(Value::Undefined)
    });
    op(vm, proto, "removeAttribute", 1, |vm, c| {
        let name = rstr(vm, &c.arg(0))?;
        let (h, n) = pi_this(vm, &c)?;
        let mut attrs = attrs_of(vm, &h, n)?;
        let before = attrs.len();
        attrs.retain(|(k, _)| *k != name);
        if attrs.len() != before {
            update_data(vm, &h, n, &attrs)?;
        }
        Ok(Value::Undefined)
    });
    op(vm, proto, "toggleAttribute", 1, |vm, c| {
        let name = checked_name(vm, &c.arg(0))?;
        let force = match c.arg(1) {
            Value::Undefined => None,
            v => Some(vm.to_boolean(&v)),
        };
        let (h, n) = pi_this(vm, &c)?;
        let mut attrs = attrs_of(vm, &h, n)?;
        let present = attrs.iter().any(|(k, _)| *k == name);
        match (present, force) {
            (true, Some(true)) => Ok(Value::Bool(true)),
            (false, Some(false)) => Ok(Value::Bool(false)),
            (true, _) => {
                attrs.retain(|(k, _)| *k != name);
                update_data(vm, &h, n, &attrs)?;
                Ok(Value::Bool(false))
            }
            (false, _) => {
                attrs.push((name, String::new()));
                update_data(vm, &h, n, &attrs)?;
                Ok(Value::Bool(true))
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pseudo_attributes_parse_strictly() {
        let p = |s: &str| parse(s);
        assert_eq!(p(""), Some(vec![]));
        assert_eq!(p(" a='b'   c = \"d\" "), Some(vec![("a".into(), "b".into()), ("c".into(), "d".into())]));
        assert_eq!(p("a=\"&#65;&#x4a;&amp;&#38;lt;\""), Some(vec![("a".into(), "AJ&&lt;".into())]));
        for bad in [
            "a=b",
            "a=\"b\"c=\"d\"",
            "a=\"1\" a=\"2\"",
            "a=\"&#X41;\"",
            "a=\"&#0;\"",
            "a=\"<\"",
            "1a=\"1\"",
            "a=\"&AMP;\"",
            "a=\"b",
        ] {
            assert_eq!(p(bad), None, "{bad}");
        }
        assert_eq!(serialize(&[("x".into(), "a\"&<>'".into())]), "x=\"a&quot;&amp;&lt;&gt;'\"");
        assert!(is_xml_name("a:b") && is_xml_name("_") && !is_xml_name("-a") && !is_xml_name("$"));
    }
}
