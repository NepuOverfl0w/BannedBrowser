//! Indexed Database keys (IndexedDB 3.0 §2.7), key ranges (§2.9) and key paths (§2.8, §7).

use std::cmp::Ordering;

use bb_js::vm::heap::ObjRef;
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};

use crate::exception::throw;
use crate::host::js;

/// A key (§2.7): number, date, string, binary or array. Numbers and dates are never NaN.
#[derive(Clone, Debug)]
pub enum Key {
    Number(f64),
    Date(f64),
    String(Vec<u16>),
    Binary(Vec<u8>),
    Array(Vec<Key>),
}

impl Key {
    fn rank(&self) -> u8 {
        match self {
            Key::Number(_) => 0,
            Key::Date(_) => 1,
            Key::String(_) => 2,
            Key::Binary(_) => 3,
            Key::Array(_) => 4,
        }
    }
}

/// §2.7 "compare two keys": array > binary > string > date > number; within a type, by
/// value (strings by code unit, binary by byte, arrays item by item then by length).
impl Ord for Key {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Key::Number(a), Key::Number(b)) | (Key::Date(a), Key::Date(b)) => {
                a.partial_cmp(b).unwrap_or(Ordering::Equal)
            }
            (Key::String(a), Key::String(b)) => a.cmp(b),
            (Key::Binary(a), Key::Binary(b)) => a.cmp(b),
            (Key::Array(a), Key::Array(b)) => {
                for (x, y) in a.iter().zip(b.iter()) {
                    match x.cmp(y) {
                        Ordering::Equal => {}
                        o => return o,
                    }
                }
                a.len().cmp(&b.len())
            }
            _ => self.rank().cmp(&other.rank()),
        }
    }
}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Key {}

/// §7.5 "convert a value to a key": Ok(None) when the value is invalid.
pub fn to_key(vm: &mut Vm, v: &Value) -> JsResult<Option<Key>> {
    to_key_seen(vm, v, &mut Vec::new())
}

fn to_key_seen(vm: &mut Vm, v: &Value, seen: &mut Vec<ObjRef>) -> JsResult<Option<Key>> {
    match v {
        Value::Number(n) => return Ok((!n.is_nan()).then_some(Key::Number(*n))),
        Value::String(s) => return Ok(Some(Key::String(s.to_vec()))),
        Value::Object(_) => {}
        _ => return Ok(None),
    }
    let Value::Object(o) = v else { return Ok(None) };
    let o = *o;
    if seen.contains(&o) {
        return Ok(None);
    }
    if let bb_js::vm::heap::Kind::Date(t) = vm.heap.obj(o).kind {
        return Ok((!t.is_nan()).then_some(Key::Date(t)));
    }
    if let Some(detached) = vm.buffer_source_detached(v) {
        if detached {
            return Ok(None);
        }
        return Ok(vm.buffer_source_bytes(v).map(Key::Binary));
    }
    // An Array exotic object: a proxy of one isn't (§7.5 step "If input is an Array exotic
    // object").
    if matches!(vm.heap.obj(o).kind, bb_js::vm::heap::Kind::Array) {
        seen.push(o);
        let len = vm.length_of_array_like(o)? as usize;
        let mut keys = Vec::with_capacity(len.min(1024));
        for i in 0..len {
            let k = PropKey::from_u32(i as u32);
            if !vm.has_own_property(o, &k)? {
                seen.pop();
                return Ok(None);
            }
            let entry = vm.get(o, &k)?;
            match to_key_seen(vm, &entry, seen)? {
                Some(key) => keys.push(key),
                None => {
                    seen.pop();
                    return Ok(None);
                }
            }
        }
        seen.pop();
        return Ok(Some(Key::Array(keys)));
    }
    Ok(None)
}

/// §7.5 "convert a value to a key", throwing a DataError when invalid.
pub fn to_key_or_throw(vm: &mut Vm, v: &Value) -> JsResult<Key> {
    match to_key(vm, v)? {
        Some(k) => Ok(k),
        None => throw(vm, "DataError", "the value is not a valid key"),
    }
}

/// §7.5 "convert a key to a value".
pub fn key_to_value(vm: &mut Vm, k: &Key) -> Value {
    match k {
        Key::Number(n) => Value::Number(*n),
        Key::Date(t) => Value::Object(vm.new_date(*t)),
        Key::String(s) => Value::String(s.clone().into()),
        Key::Binary(b) => Value::Object(vm.new_array_buffer(b.clone())),
        Key::Array(items) => {
            let values = items.iter().map(|k| key_to_value(vm, k)).collect();
            Value::Object(vm.new_array(values))
        }
    }
}

/// §7.5 "convert a value to a multiEntry key": an array's valid, distinct items.
pub fn to_multi_entry_keys(vm: &mut Vm, v: &Value) -> JsResult<Option<Vec<Key>>> {
    if vm.is_array(v)? {
        let Value::Object(o) = v else { return Ok(None) };
        let len = vm.length_of_array_like(*o)? as usize;
        let mut keys: Vec<Key> = Vec::new();
        for i in 0..len {
            let k = PropKey::from_u32(i as u32);
            if !vm.has_own_property(*o, &k)? {
                continue;
            }
            let entry = vm.get(*o, &k)?;
            if let Some(key) = to_key_seen(vm, &entry, &mut vec![*o])? {
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
        }
        return Ok(Some(keys));
    }
    Ok(to_key(vm, v)?.map(|k| vec![k]))
}

/// A key range (§2.9).
#[derive(Clone, Debug, Default)]
pub struct Range {
    pub lower: Option<Key>,
    pub upper: Option<Key>,
    pub lower_open: bool,
    pub upper_open: bool,
}

impl Range {
    pub fn only(k: Key) -> Range {
        Range { lower: Some(k.clone()), upper: Some(k), lower_open: false, upper_open: false }
    }

    pub fn unbounded() -> Range {
        Range::default()
    }

    /// §2.9 "in a key range".
    pub fn contains(&self, k: &Key) -> bool {
        if let Some(l) = &self.lower {
            match l.cmp(k) {
                Ordering::Greater => return false,
                Ordering::Equal if self.lower_open => return false,
                _ => {}
            }
        }
        if let Some(u) = &self.upper {
            match u.cmp(k) {
                Ordering::Less => return false,
                Ordering::Equal if self.upper_open => return false,
                _ => {}
            }
        }
        true
    }
}

/// A key path (§2.8).
#[derive(Clone, Debug, PartialEq)]
pub enum KeyPath {
    String(Vec<u16>),
    Array(Vec<Vec<u16>>),
}

/// §2.8 "valid key path" for a string: empty, or identifiers joined by periods.
pub fn valid_path_string(s: &[u16]) -> bool {
    if s.is_empty() {
        return true;
    }
    let text = String::from_utf16_lossy(s);
    if text.encode_utf16().ne(s.iter().copied()) {
        return false;
    }
    text.split('.').all(|id| {
        let mut chars = id.chars();
        let Some(first) = chars.next() else { return false };
        (first == '$' || first == '_' || bb_js::lexer::is_id_start(first))
            && chars
                .all(|c| c == '$' || c == '\u{200C}' || c == '\u{200D}' || bb_js::lexer::is_id_continue(c))
    })
}

/// A `(DOMString or sequence<DOMString>)? keyPath` member as a key path: None for null or
/// undefined; a SyntaxError when it isn't valid.
pub fn to_key_path(vm: &mut Vm, v: &Value) -> JsResult<Option<KeyPath>> {
    if v.is_nullish() {
        return Ok(None);
    }
    let path = if matches!(v, Value::Object(_)) && crate::host::is_iterable(vm, v) {
        let items = crate::host::sequence(vm, v)?;
        let mut out = Vec::with_capacity(items.len());
        for item in &items {
            out.push(vm.to_string(item)?.to_vec());
        }
        if out.is_empty() || !out.iter().all(|s| valid_path_string(s)) {
            return throw(vm, "SyntaxError", "the key path is not valid");
        }
        KeyPath::Array(out)
    } else {
        let s = vm.to_string(v)?.to_vec();
        if !valid_path_string(&s) {
            return throw(vm, "SyntaxError", "the key path is not valid");
        }
        KeyPath::String(s)
    };
    Ok(Some(path))
}

/// A key path as script sees it (IDBObjectStore.keyPath, IDBIndex.keyPath).
pub fn key_path_value(vm: &mut Vm, p: &Option<KeyPath>) -> Value {
    match p {
        None => Value::Null,
        Some(KeyPath::String(s)) => Value::String(s.clone().into()),
        Some(KeyPath::Array(items)) => {
            let values = items.iter().map(|s| Value::String(s.clone().into())).collect();
            Value::Object(vm.new_array(values))
        }
    }
}

/// §7.1 "evaluate a key path on a value": Ok(None) for failure.
pub fn evaluate(vm: &mut Vm, value: &Value, path: &KeyPath) -> JsResult<Option<Value>> {
    match path {
        KeyPath::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match evaluate_string(vm, value, item)? {
                    Some(v) => out.push(v),
                    None => return Ok(None),
                }
            }
            Ok(Some(Value::Object(vm.new_array(out))))
        }
        KeyPath::String(s) => evaluate_string(vm, value, s),
    }
}

fn split_path(s: &[u16]) -> Vec<Vec<u16>> {
    s.split(|&c| c == b'.' as u16).map(|p| p.to_vec()).collect()
}

fn evaluate_string(vm: &mut Vm, value: &Value, path: &[u16]) -> JsResult<Option<Value>> {
    if path.is_empty() {
        return Ok(Some(value.clone()));
    }
    let mut value = value.clone();
    for id in split_path(path) {
        let name = String::from_utf16_lossy(&id);
        if let Value::String(s) = &value {
            if name == "length" {
                value = Value::Number(s.len() as f64);
                continue;
            }
        }
        if vm.is_array(&value)? && name == "length" {
            let Value::Object(o) = value else { return Ok(None) };
            value = Value::Number(vm.length_of_array_like(o)?);
            continue;
        }
        if let Some((bytes, ty, file)) = crate::blob::blob_data(vm, &value) {
            match name.as_str() {
                "size" => {
                    value = Value::Number(bytes.len() as f64);
                    continue;
                }
                "type" => {
                    value = js(&ty);
                    continue;
                }
                "name" if file.is_some() => {
                    value = js(file.as_deref().unwrap_or(""));
                    continue;
                }
                "lastModified" if file.is_some() => {
                    let Value::Object(o) = value else { return Ok(None) };
                    value = vm.get(o, &PropKey::lit("lastModified"))?;
                    continue;
                }
                _ => {}
            }
        }
        let Value::Object(o) = value else { return Ok(None) };
        let key = PropKey::from_js(id.clone().into());
        if !vm.has_own_property(o, &key)? {
            return Ok(None);
        }
        value = vm.get(o, &key)?;
    }
    Ok(Some(value))
}

/// §7.1 "extract a key from a value using a key path": Ok(None) for failure, Some(None) for
/// an invalid key.
pub fn extract_key(
    vm: &mut Vm,
    value: &Value,
    path: &KeyPath,
    multi: bool,
) -> JsResult<Option<Option<Vec<Key>>>> {
    let Some(r) = evaluate(vm, value, path)? else { return Ok(None) };
    if multi {
        return Ok(Some(to_multi_entry_keys(vm, &r)?));
    }
    Ok(Some(to_key(vm, &r)?.map(|k| vec![k])))
}

/// §7.2 "check that a key could be injected into a value".
pub fn can_inject(vm: &mut Vm, value: &Value, path: &[u16]) -> JsResult<bool> {
    let mut ids = split_path(path);
    ids.pop();
    let mut value = value.clone();
    for id in ids {
        let Value::Object(o) = value else { return Ok(false) };
        let key = PropKey::from_js(id.clone().into());
        if !vm.has_own_property(o, &key)? {
            return Ok(true);
        }
        value = vm.get(o, &key)?;
    }
    Ok(matches!(value, Value::Object(_)))
}

/// §7.3 "inject a key into a value using a key path".
pub fn inject(vm: &mut Vm, value: &Value, path: &[u16], key: &Key) -> JsResult<()> {
    let mut ids = split_path(path);
    let Some(last) = ids.pop() else { return Ok(()) };
    let mut value = value.clone();
    for id in ids {
        let Value::Object(o) = value else { return Ok(()) };
        let k = PropKey::from_js(id.clone().into());
        if !vm.has_own_property(o, &k)? {
            let fresh = vm.new_object();
            vm.create_data_property(o, k.clone(), Value::Object(fresh))?;
        }
        value = vm.get(o, &k)?;
    }
    let Value::Object(o) = value else { return Ok(()) };
    let kv = key_to_value(vm, key);
    vm.create_data_property(o, PropKey::from_js(last.clone().into()), kv)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(t: &str) -> Vec<u16> {
        t.encode_utf16().collect()
    }

    #[test]
    fn key_order_and_ranges() {
        let keys = [
            Key::Number(-1.0),
            Key::Number(5.0),
            Key::Date(0.0),
            Key::String(s("a")),
            Key::String(s("b")),
            Key::Binary(vec![1]),
            Key::Array(vec![]),
            Key::Array(vec![Key::Number(1.0)]),
        ];
        for w in keys.windows(2) {
            assert!(w[0] < w[1], "{:?} < {:?}", w[0], w[1]);
        }
        assert_eq!(Key::Number(0.0), Key::Number(-0.0));
        let r = Range {
            lower: Some(Key::Number(1.0)),
            upper: Some(Key::Number(3.0)),
            lower_open: true,
            upper_open: false,
        };
        assert!(
            !r.contains(&Key::Number(1.0)) && r.contains(&Key::Number(2.0)) && r.contains(&Key::Number(3.0))
        );
        assert!(!r.contains(&Key::String(s("x"))));
    }

    #[test]
    fn key_path_validity() {
        for ok in ["", "a", "a.b", "$x._y", "\u{e9}t\u{e9}"] {
            assert!(valid_path_string(&s(ok)), "{ok}");
        }
        for bad in [" ", "a.", ".a", "a..b", "1a", "a b", "a-b"] {
            assert!(!valid_path_string(&s(bad)), "{bad}");
        }
    }
}
