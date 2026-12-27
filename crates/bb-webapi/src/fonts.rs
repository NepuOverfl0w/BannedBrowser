//! CSS Font Loading Module Level 3: FontFace (§2), FontFaceSet (§3) on documents
//! (`document.fonts`) and workers (`self.fonts`), and FontFaceSetLoadEvent (§3.1).
//!
//! A FontFace's payload indexes `FontState::faces`; its loaded promise and resolving
//! functions are in its object's slots. A face's font data loads into bb-text's font
//! system (`FontSystem::add_web_face`), and the loaded faces of a FontFaceSet make the
//! `bb_text::FontScope` that canvas text resolves its families in (`scope_for`). Fonts from
//! CSS `@font-face` rules aren't part of the sets yet (no CSS-connected faces).

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};
use bb_url::Url;

use crate::class::C;
use crate::exception::throw;
use crate::host::{host, js, rstr, this_of, Host, NodeRef};
use crate::idl::{attr, op};

type R = JsResult<Value>;

/// FontFaceLoadStatus.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Unloaded,
    Loading,
    Loaded,
    Error,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Status::Unloaded => "unloaded",
            Status::Loading => "loading",
            Status::Loaded => "loaded",
            Status::Error => "error",
        }
    }
}

/// The FontFaceDescriptors members, in the order of `DESCRIPTORS`.
const DESCRIPTORS: [(&str, &str); 10] = [
    ("style", "normal"),
    ("weight", "normal"),
    ("stretch", "normal"),
    ("unicodeRange", "U+0-10FFFF"),
    ("featureSettings", "normal"),
    ("variationSettings", "normal"),
    ("display", "auto"),
    ("ascentOverride", "normal"),
    ("descentOverride", "normal"),
    ("lineGapOverride", "normal"),
];

/// One `src` entry: a URL, or a local() font name (which never loads here: no local fonts
/// are exposed to pages).
#[derive(Clone, Debug)]
pub enum Source {
    Url(String),
    Local,
}

pub struct Face {
    family: String,
    descriptors: [String; 10],
    status: Status,
    /// The `src` list ([[Urls]]), for a face made from a string.
    sources: Option<Vec<Source>>,
    font: Option<bb_text::FontId>,
    /// A CSS-connected face (§2.3): made from an `@font-face` rule of its document.
    css: bool,
}

/// A FontFaceSet's state.
#[derive(Default)]
pub struct Set {
    obj: Option<ObjRef>,
    /// The set's entries in insertion order: (face id, its object).
    members: Vec<(u64, ObjRef)>,
    /// [[LoadingFonts]], [[LoadedFonts]], [[FailedFonts]].
    loading: Vec<(u64, ObjRef)>,
    loaded: Vec<ObjRef>,
    failed: Vec<ObjRef>,
    /// The scope of its loaded faces (None: not built since the last change).
    scope: Option<Arc<bb_text::FontScope>>,
}

/// A FontFaceSet load() call waiting for its faces.
struct Waiter {
    faces: Vec<(u64, ObjRef)>,
    resolve: Value,
    reject: Value,
}

#[derive(Default)]
pub struct FontState {
    faces: Vec<Face>,
    sets: Vec<Set>,
    /// The FontFaceSet of each document (by document index; a worker uses its main index).
    by_doc: HashMap<u32, usize>,
    waiters: Vec<Waiter>,
    /// Each document's CSS-connected faces, in rule order: (rule key, face id, object).
    css: HashMap<u32, Vec<(String, u64, ObjRef)>>,
    /// The document state each document's faces were last synced with: (generation, nodes).
    synced: HashMap<u32, (u64, usize)>,
}

impl FontState {
    pub fn trace(&self, out: &mut Vec<ObjRef>) {
        for faces in self.css.values() {
            out.extend(faces.iter().map(|f| f.2));
        }
        for s in &self.sets {
            out.extend(s.obj);
            out.extend(s.members.iter().map(|m| m.1));
            out.extend(s.loading.iter().map(|m| m.1));
            out.extend(s.loaded.iter().copied());
            out.extend(s.failed.iter().copied());
        }
        for w in &self.waiters {
            out.extend(w.faces.iter().map(|f| f.1));
            for v in [&w.resolve, &w.reject] {
                if let Value::Object(o) = v {
                    out.push(*o);
                }
            }
        }
    }
}

// FontFace object slots.
const F_LOADED: usize = 0;
const F_RESOLVE: usize = 1;
const F_REJECT: usize = 2;
// FontFaceSet object slots.
const S_READY: usize = 0;
const S_RESOLVE: usize = 1;
/// Whether the ready promise was resolved (a new one replaces it when loading starts).
const S_SETTLED: usize = 2;

fn slot(vm: &Vm, o: ObjRef, i: usize) -> Value {
    vm.host_obj(o).and_then(|h| h.slots.get(i).cloned()).unwrap_or_default()
}

fn set_slot(vm: &mut Vm, o: ObjRef, i: usize, v: Value) {
    if let Some(h) = vm.host_obj_mut(o) {
        if h.slots.len() <= i {
            h.slots.resize(i + 1, Value::Undefined);
        }
        h.slots[i] = v;
    }
}

// ---- descriptor parsing (CSS Fonts §4) ----

fn is_ident(s: &str) -> bool {
    let s = s.strip_prefix('-').unwrap_or(s);
    s.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_' || !c.is_ascii())
        && s.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-' || !c.is_ascii())
}

fn number(s: &str) -> Option<f64> {
    if s.is_empty() || s.ends_with('.') || s.contains(char::is_whitespace) {
        return None;
    }
    s.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn percentage(s: &str) -> Option<f64> {
    number(s.strip_suffix('%')?).filter(|v| *v >= 0.0)
}

fn unquote(s: &str) -> Option<String> {
    let q = s.chars().next()?;
    if (q == '"' || q == '\'') && s.len() >= 2 && s.ends_with(q) {
        Some(s[1..s.len() - 1].to_string())
    } else {
        None
    }
}

/// `<family-name>`: a string, or identifiers (not CSS-wide keywords or generic families).
fn parse_family(s: &str) -> Option<String> {
    let s = s.trim();
    if let Some(u) = unquote(s) {
        return Some(u);
    }
    let words: Vec<&str> = s.split_ascii_whitespace().collect();
    let bad_first = |w: &str| {
        matches!(
            w.to_ascii_lowercase().as_str(),
            "inherit"
                | "initial"
                | "unset"
                | "default"
                | "revert"
                | "revert-layer"
                | "serif"
                | "sans-serif"
                | "monospace"
                | "cursive"
                | "fantasy"
                | "system-ui"
        )
    };
    if words.is_empty() || !words.iter().all(|w| is_ident(w)) || (words.len() == 1 && bad_first(words[0])) {
        return None;
    }
    Some(words.join(" "))
}

/// Whether `v` is a valid value of descriptor `i` (CSS Fonts §4.2–§4.10).
fn valid_descriptor(i: usize, v: &str) -> bool {
    let v = v.trim();
    let lower = v.to_ascii_lowercase();
    let words: Vec<&str> = lower.split_ascii_whitespace().collect();
    match DESCRIPTORS[i].0 {
        "style" => match words.as_slice() {
            ["normal"] | ["italic"] | ["oblique"] => true,
            ["oblique", rest @ ..] if rest.len() <= 2 => rest
                .iter()
                .all(|a| a.strip_suffix("deg").and_then(number).is_some_and(|d| (-90.0..=90.0).contains(&d))),
            _ => false,
        },
        "weight" => match words.as_slice() {
            ["normal"] | ["bold"] => true,
            ws if !ws.is_empty() && ws.len() <= 2 => {
                ws.iter().all(|w| number(w).is_some_and(|n| (1.0..=1000.0).contains(&n)))
            }
            _ => false,
        },
        "stretch" => match words.as_slice() {
            [w] => {
                matches!(
                    *w,
                    "normal"
                        | "ultra-condensed"
                        | "extra-condensed"
                        | "condensed"
                        | "semi-condensed"
                        | "semi-expanded"
                        | "expanded"
                        | "extra-expanded"
                        | "ultra-expanded"
                ) || percentage(w).is_some()
            }
            [a, b] => percentage(a).is_some() && percentage(b).is_some(),
            _ => false,
        },
        "unicodeRange" => !v.is_empty() && v.split(',').all(|r| valid_urange(r.trim())),
        "display" => matches!(lower.as_str(), "auto" | "block" | "swap" | "fallback" | "optional"),
        "ascentOverride" | "descentOverride" | "lineGapOverride" => {
            lower == "normal" || percentage(&lower).is_some()
        }
        // font-feature-settings / font-variation-settings: normal, or a comma list of a
        // 4-character string and an optional value.
        _ => {
            lower == "normal"
                || (!v.is_empty()
                    && v.split(',').all(|item| {
                        let item = item.trim();
                        let (tag, rest) = match item.find(|c: char| c.is_whitespace()) {
                            Some(i) => (&item[..i], item[i..].trim()),
                            None => (item, ""),
                        };
                        unquote(tag)
                            .is_some_and(|t| t.len() == 4 && t.chars().all(|c| (' '..='~').contains(&c)))
                            && (rest.is_empty() || rest == "on" || rest == "off" || number(rest).is_some())
                    }))
        }
    }
}

/// A `<urange>`: U+ then hex digits with `?` wildcards, or a hex range.
fn valid_urange(r: &str) -> bool {
    let Some(body) = r.strip_prefix("U+").or_else(|| r.strip_prefix("u+")) else { return false };
    let hex = |s: &str| !s.is_empty() && s.len() <= 6 && s.chars().all(|c| c.is_ascii_hexdigit());
    match body.split_once('-') {
        Some((a, b)) => hex(a) && hex(b),
        None => {
            let digits = body.trim_end_matches('?');
            !body.is_empty()
                && body.len() <= 6
                && digits.chars().all(|c| c.is_ascii_hexdigit())
                && body[digits.len()..].chars().all(|c| c == '?')
        }
    }
}

/// The `src` descriptor's list (CSS Fonts §4.3): url()s, with optional format()/tech(),
/// and local()s. None when it doesn't parse.
fn parse_src(s: &str) -> Option<Vec<Source>> {
    let mut out = Vec::new();
    for item in split_top_level(s) {
        let item = item.trim();
        let lower = item.to_ascii_lowercase();
        if lower.starts_with("url(") {
            let close = closing_paren(item)?;
            let inner = item[4..close].trim();
            let url = unquote(inner).unwrap_or_else(|| inner.to_string());
            let rest = item[close + 1..].trim().to_ascii_lowercase();
            if !(rest.is_empty() || rest.starts_with("format(") || rest.starts_with("tech(")) {
                return None;
            }
            out.push(Source::Url(url));
        } else if lower.starts_with("local(") && item.ends_with(')') {
            parse_family(&item[6..item.len() - 1])?;
            out.push(Source::Local);
        } else {
            return None;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// The first ")" of `s` outside quotes: the end of its url().
fn closing_paren(s: &str) -> Option<usize> {
    let mut quote = None;
    for (i, c) in s.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, ')') => return Some(i),
            _ => {}
        }
    }
    None
}

/// Split at commas outside parentheses and quotes.
fn split_top_level(s: &str) -> Vec<&str> {
    let (mut depth, mut quote, mut start, mut out) = (0i32, None, 0, Vec::new());
    for (i, c) in s.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(') => depth += 1,
            (None, ')') => depth -= 1,
            (None, ',') if depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

/// The weight and italic flag a face registers with (the first of a range).
fn weight_and_style(f: &Face) -> (u16, bool) {
    let w = f.descriptors[1].to_ascii_lowercase();
    let weight = match w.split_ascii_whitespace().next() {
        Some("bold") => 700,
        Some(n) => number(n).map_or(400, |v| v.round() as u16),
        None => 400,
    };
    let style = f.descriptors[0].to_ascii_lowercase();
    (weight, style.starts_with("italic") || style.starts_with("oblique"))
}

// ---- FontFace ----

fn this_face(vm: &mut Vm, c: &NativeCall) -> JsResult<(Rc<Host>, u64, ObjRef)> {
    let (_, id) = this_of(vm, &c.this, C::FontFace)?;
    let Value::Object(o) = c.this else { return vm.type_error("Illegal invocation") };
    Ok((host(vm)?, id, o))
}

/// new FontFace(family, source, descriptors) (§2.1).
pub fn font_face_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("FontFace requires 'new'") };
    let h = host(vm)?;
    let family_arg = rstr(vm, &c.arg(0))?;
    // (CSSOMString or BinaryData) source.
    let source = c.arg(1);
    let data = match &source {
        Value::Object(_) => vm.buffer_source_bytes(&source),
        _ => None,
    };
    let source_text = match data {
        Some(_) => None,
        None => Some(rstr(vm, &source)?),
    };
    // FontFaceDescriptors, read in member order (lexicographic).
    let dict = c.arg(2);
    let mut given: Vec<(usize, String)> = Vec::new();
    let mut order: Vec<usize> = (0..DESCRIPTORS.len()).collect();
    order.sort_by_key(|&i| DESCRIPTORS[i].0);
    for i in order {
        match crate::host::dict_get(vm, &dict, DESCRIPTORS[i].0)? {
            Value::Undefined => {}
            v => given.push((i, rstr(vm, &v)?)),
        }
    }
    let proto = match vm.get(nt, &PropKey::lit("prototype"))? {
        Value::Object(p) => p,
        _ => h.proto(C::FontFace),
    };
    let mut descriptors = DESCRIPTORS.map(|(_, d)| d.to_string());
    let mut ok = true;
    let family = parse_family(&family_arg);
    ok &= family.is_some();
    for (i, v) in given {
        if valid_descriptor(i, &v) {
            descriptors[i] = v.trim().to_string();
        } else {
            ok = false;
        }
    }
    let sources = match &source_text {
        Some(t) => {
            let s = parse_src(t);
            ok &= s.is_some();
            s
        }
        None => None,
    };
    let face = Face {
        family: family.unwrap_or_default(),
        descriptors,
        status: Status::Unloaded,
        sources,
        font: None,
        css: false,
    };
    let (id, o) = new_face(vm, &h, proto, face);
    if !ok {
        // A family, descriptor or source that doesn't parse: the attributes become the
        // empty string and the face is in error.
        if let Some(f) = h.fonts.borrow_mut().faces.get_mut(id as usize) {
            f.family.clear();
            f.descriptors = Default::default();
        }
        let err = crate::exception::make(vm, "SyntaxError", "the font face doesn't parse");
        set_status(vm, &h, id, o, Status::Error, Some(err))?;
        return Ok(Value::Object(o));
    }
    if let Some(bytes) = data {
        // §2.1 step: binary data loads "in parallel", then a task settles the face.
        set_status(vm, &h, id, o, Status::Loading, None)?;
        let decoded = add_font(&h, id, &bytes);
        queue_settle(vm, &h, o, decoded);
    }
    Ok(Value::Object(o))
}

/// A FontFace object for `face`, with its pending loaded promise.
fn new_face(vm: &mut Vm, h: &Host, proto: ObjRef, face: Face) -> (u64, ObjRef) {
    let id = {
        let mut st = h.fonts.borrow_mut();
        st.faces.push(face);
        st.faces.len() as u64 - 1
    };
    let o = vm.new_host_object(Some(proto), C::FontFace as u32, id, false);
    let p = vm.new_promise(None);
    let (resolve, reject) = vm.create_resolving_functions(p);
    set_slot(vm, o, F_LOADED, Value::Object(p));
    set_slot(vm, o, F_RESOLVE, resolve);
    set_slot(vm, o, F_REJECT, reject);
    (id, o)
}

/// Decode `bytes` as face `id`'s font into the font system.
fn add_font(h: &Host, id: u64, bytes: &[u8]) -> bool {
    let (family, weight, italic) = {
        let st = h.fonts.borrow();
        let Some(f) = st.faces.get(id as usize) else { return false };
        let (w, i) = weight_and_style(f);
        (f.family.clone(), w, i)
    };
    let font = bb_text::FontSystem::lock().add_web_face(&family, bytes, weight, italic);
    if let Some(f) = h.fonts.borrow_mut().faces.get_mut(id as usize) {
        f.font = font;
    }
    font.is_some()
}

/// Queue a task that settles face `o` as loaded (or as failed to parse).
fn queue_settle(vm: &mut Vm, h: &Host, o: ObjRef, ok: bool) {
    let f = bb_js::vm::realm::native_with(vm, "", 1, settle_task, false, vec![Value::Bool(ok)]);
    h.tasks.borrow_mut().push_back(crate::host::Task::Call(
        Value::Object(f),
        Value::Undefined,
        vec![Value::Object(o)],
    ));
}

fn settle_task(vm: &mut Vm, c: NativeCall) -> R {
    let ok = matches!(crate::idl::callee_slots(vm, c.callee).first(), Some(Value::Bool(true)));
    let Value::Object(o) = c.arg(0) else { return Ok(Value::Undefined) };
    let Some((_, id)) = vm.host_data(&Value::Object(o)) else { return Ok(Value::Undefined) };
    let h = host(vm)?;
    if ok {
        set_status(vm, &h, id, o, Status::Loaded, None)?;
    } else {
        let err = crate::exception::make(vm, "SyntaxError", "the font data isn't a usable font");
        set_status(vm, &h, id, o, Status::Error, Some(err))?;
    }
    Ok(Value::Undefined)
}

/// Change face `id`'s status: settle its loaded promise, and tell the sets that hold it
/// (§2.2 load steps, §3 "font face set" bookkeeping).
fn set_status(
    vm: &mut Vm,
    h: &Rc<Host>,
    id: u64,
    o: ObjRef,
    status: Status,
    err: Option<Value>,
) -> JsResult<()> {
    {
        let mut st = h.fonts.borrow_mut();
        let Some(f) = st.faces.get_mut(id as usize) else { return Ok(()) };
        f.status = status;
    }
    match status {
        Status::Loaded => {
            let resolve = slot(vm, o, F_RESOLVE);
            vm.call(&resolve, Value::Undefined, vec![Value::Object(o)])?;
        }
        Status::Error => {
            let reject = slot(vm, o, F_REJECT);
            let e = err.unwrap_or_else(|| crate::exception::make(vm, "NetworkError", "the font didn't load"));
            vm.call(&reject, Value::Undefined, vec![e])?;
        }
        _ => {}
    }
    let sets: Vec<usize> = {
        let st = h.fonts.borrow();
        st.sets
            .iter()
            .enumerate()
            .filter(|(_, s)| s.members.iter().any(|m| m.0 == id))
            .map(|(i, _)| i)
            .collect()
    };
    for s in sets {
        match status {
            Status::Loading => start_loading(vm, h, s, id, o),
            Status::Loaded | Status::Error => finish_loading(vm, h, s, id, o, status == Status::Loaded)?,
            Status::Unloaded => {}
        }
    }
    settle_waiters(vm, h)
}

/// The load() steps (§2.2): fetch the first source that gives a usable font.
fn load(vm: &mut Vm, h: &Rc<Host>, id: u64, o: ObjRef) -> JsResult<()> {
    let sources = {
        let st = h.fonts.borrow();
        let Some(f) = st.faces.get(id as usize) else { return Ok(()) };
        if f.status != Status::Unloaded {
            return Ok(());
        }
        f.sources.clone()
    };
    let Some(sources) = sources else { return Ok(()) };
    set_status(vm, h, id, o, Status::Loading, None)?;
    fetch_source(vm, h, id, o, sources, 0)
}

/// Start fetching source `i` of face `id` (or fail the face when none is left).
fn fetch_source(
    vm: &mut Vm,
    h: &Rc<Host>,
    id: u64,
    o: ObjRef,
    sources: Vec<Source>,
    i: usize,
) -> JsResult<()> {
    let base = crate::host::base_url(h, h.main());
    for (j, s) in sources.iter().enumerate().skip(i) {
        let Source::Url(u) = s else { continue };
        let Ok(url) = Url::parse_with_base(u, Some(&base)) else { continue };
        crate::net::start_font(vm, h, url, (id, o, sources.clone(), j));
        return Ok(());
    }
    set_status(vm, h, id, o, Status::Error, None)
}

/// A source's fetch is done: decode its font, or try the next source.
pub(crate) fn fetched(
    vm: &mut Vm,
    h: &Rc<Host>,
    (id, o, sources, i): FontRequest,
    result: Result<crate::net::HttpResponse, String>,
) -> JsResult<()> {
    if let Ok(resp) = result {
        if (200..300).contains(&resp.status) && add_font(h, id, &resp.body) {
            return set_status(vm, h, id, o, Status::Loaded, None);
        }
    }
    fetch_source(vm, h, id, o, sources, i + 1)
}

/// A font source request in flight: (face id, face object, its sources, which one).
pub type FontRequest = (u64, ObjRef, Vec<Source>, usize);

pub fn setup_font_face(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "family",
        |vm, c| {
            let (h, id, _) = this_face(vm, &c)?;
            let f = h.fonts.borrow().faces.get(id as usize).map(|f| f.family.clone()).unwrap_or_default();
            Ok(js(&f))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, id, _) = this_face(vm, &c)?;
            let Some(family) = parse_family(&v) else {
                return throw(vm, "SyntaxError", "not a font family name");
            };
            if let Some(f) = h.fonts.borrow_mut().faces.get_mut(id as usize) {
                f.family = family;
            }
            invalidate(&h, id);
            Ok(Value::Undefined)
        }),
    );
    for (i, (name, _)) in DESCRIPTORS.iter().enumerate() {
        crate::idl::attr_with(
            vm,
            proto,
            name,
            |vm, c| {
                let i = descriptor_index(vm, &c);
                let (h, id, _) = this_face(vm, &c)?;
                let v = h.fonts.borrow().faces.get(id as usize).map(|f| f.descriptors[i].clone());
                Ok(js(&v.unwrap_or_default()))
            },
            Some(|vm, c| {
                let i = descriptor_index(vm, &c);
                let v = rstr(vm, &c.arg(0))?;
                let (h, id, _) = this_face(vm, &c)?;
                if !valid_descriptor(i, &v) {
                    return throw(vm, "SyntaxError", &format!("not a valid {} descriptor", DESCRIPTORS[i].0));
                }
                if let Some(f) = h.fonts.borrow_mut().faces.get_mut(id as usize) {
                    f.descriptors[i] = v.trim().to_string();
                }
                invalidate(&h, id);
                Ok(Value::Undefined)
            }),
            vec![Value::Number(i as f64)],
        );
    }
    attr(
        vm,
        proto,
        "status",
        |vm, c| {
            let (h, id, _) = this_face(vm, &c)?;
            let s = h.fonts.borrow().faces.get(id as usize).map_or(Status::Error, |f| f.status);
            Ok(js(s.name()))
        },
        None,
    );
    attr(
        vm,
        proto,
        "loaded",
        |vm, c| {
            let (_, _, o) = this_face(vm, &c)?;
            Ok(slot(vm, o, F_LOADED))
        },
        None,
    );
    op(vm, proto, "load", 0, |vm, c| {
        let (h, id, o) = this_face(vm, &c)?;
        load(vm, &h, id, o)?;
        Ok(slot(vm, o, F_LOADED))
    });
}

fn descriptor_index(vm: &Vm, c: &NativeCall) -> usize {
    match crate::idl::callee_slots(vm, c.callee).first() {
        Some(Value::Number(n)) => (*n as usize).min(DESCRIPTORS.len() - 1),
        _ => 0,
    }
}

/// Face `id` changed: the scopes of the sets holding it are rebuilt on next use.
fn invalidate(h: &Host, id: u64) {
    for s in h.fonts.borrow_mut().sets.iter_mut() {
        if s.members.iter().any(|m| m.0 == id) {
            s.scope = None;
        }
    }
}

// ---- FontFaceSet ----

fn new_set(vm: &mut Vm, h: &Host, proto: Option<ObjRef>) -> (usize, ObjRef) {
    let index = {
        let mut st = h.fonts.borrow_mut();
        st.sets.push(Set::default());
        st.sets.len() - 1
    };
    let o = vm.new_host_object(
        Some(proto.unwrap_or_else(|| h.proto(C::FontFaceSet))),
        C::FontFaceSet as u32,
        index as u64,
        false,
    );
    h.fonts.borrow_mut().sets[index].obj = Some(o);
    // The ready promise starts resolved: nothing is loading.
    let p = vm.new_promise(None);
    vm.fulfill_promise(p, Value::Object(o));
    set_slot(vm, o, S_READY, Value::Object(p));
    set_slot(vm, o, S_SETTLED, Value::Bool(true));
    (index, o)
}

/// The FontFaceSet of document `doc` (or a worker's), made on first use.
fn set_of_doc(vm: &mut Vm, h: &Host, doc: u32) -> ObjRef {
    let existing = {
        let st = h.fonts.borrow();
        st.by_doc.get(&doc).and_then(|&i| st.sets[i].obj)
    };
    if let Some(o) = existing {
        return o;
    }
    let (i, o) = new_set(vm, h, None);
    h.fonts.borrow_mut().by_doc.insert(doc, i);
    o
}

/// `document.fonts` (§4.1, FontFaceSource).
pub fn setup_document(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "fonts",
        |vm, c| {
            let (h, n) = crate::host::this_node(vm, &c.this, C::Document)?;
            let o = set_of_doc(vm, &h, n.doc);
            sync_css(vm, &h, n.doc)?;
            Ok(Value::Object(o))
        },
        None,
    );
}

/// `self.fonts` in a worker (§4.1, WorkerGlobalScope includes FontFaceSource).
pub fn setup_worker_global(vm: &mut Vm, g: ObjRef) {
    attr(
        vm,
        g,
        "fonts",
        |vm, _| {
            let h = host(vm)?;
            let doc = h.main();
            Ok(Value::Object(set_of_doc(vm, &h, doc)))
        },
        None,
    );
}

fn this_set(vm: &mut Vm, c: &NativeCall) -> JsResult<(Rc<Host>, usize, ObjRef)> {
    let (_, id) = this_of(vm, &c.this, C::FontFaceSet)?;
    let Value::Object(o) = c.this else { return vm.type_error("Illegal invocation") };
    Ok((host(vm)?, id as usize, o))
}

fn face_arg(vm: &mut Vm, v: &Value) -> JsResult<(u64, ObjRef)> {
    match (vm.host_data(v), v) {
        (Some((class, id)), Value::Object(o)) if class == C::FontFace as u32 => Ok((id, *o)),
        _ => vm.type_error("the argument is not a FontFace"),
    }
}

/// new FontFaceSet(initialFaces) (§3).
pub fn font_face_set_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("FontFaceSet requires 'new'") };
    let h = host(vm)?;
    let faces = vm.iterate_to_vec(&c.arg(0))?;
    let mut initial = Vec::new();
    for f in faces {
        initial.push(face_arg(vm, &f)?);
    }
    let proto = match vm.get(nt, &PropKey::lit("prototype"))? {
        Value::Object(p) => Some(p),
        _ => None,
    };
    let (index, o) = new_set(vm, &h, proto);
    for (id, f) in initial {
        add(vm, &h, index, id, f);
    }
    Ok(Value::Object(o))
}

/// add() (§3.3): a loading face makes the set loading.
fn add(vm: &mut Vm, h: &Rc<Host>, s: usize, id: u64, f: ObjRef) {
    let status = {
        let mut st = h.fonts.borrow_mut();
        let st = &mut *st;
        let status = st.faces.get(id as usize).map_or(Status::Error, |x| x.status);
        let set = &mut st.sets[s];
        if set.members.iter().any(|m| m.0 == id) {
            return;
        }
        set.members.push((id, f));
        set.scope = None;
        status
    };
    if status == Status::Loading {
        start_loading(vm, h, s, id, f);
    }
}

/// A face of set `s` started loading (§3 "switch the FontFaceSet to loading").
fn start_loading(vm: &mut Vm, h: &Host, s: usize, id: u64, f: ObjRef) {
    let (was_idle, o) = {
        let mut st = h.fonts.borrow_mut();
        let set = &mut st.sets[s];
        if set.loading.iter().any(|m| m.0 == id) {
            return;
        }
        let idle = set.loading.is_empty();
        set.loading.push((id, f));
        (idle, set.obj)
    };
    let Some(o) = o else { return };
    if was_idle {
        if matches!(slot(vm, o, S_SETTLED), Value::Bool(true)) {
            let p = vm.new_promise(None);
            let (resolve, _) = vm.create_resolving_functions(p);
            set_slot(vm, o, S_READY, Value::Object(p));
            set_slot(vm, o, S_RESOLVE, resolve);
            set_slot(vm, o, S_SETTLED, Value::Bool(false));
        }
        queue_load_event(vm, h, o, "loading", Vec::new());
    }
}

/// A loading face of set `s` finished; when none is left the set switches to loaded
/// (§3 "switch the FontFaceSet to loaded"): ready resolves and loadingdone (and
/// loadingerror) fire.
fn finish_loading(vm: &mut Vm, h: &Host, s: usize, id: u64, f: ObjRef, ok: bool) -> JsResult<()> {
    let done = {
        let mut st = h.fonts.borrow_mut();
        let set = &mut st.sets[s];
        let before = set.loading.len();
        set.loading.retain(|m| m.0 != id);
        if set.loading.len() == before {
            None
        } else {
            set.scope = None;
            if ok {
                set.loaded.push(f);
            } else {
                set.failed.push(f);
            }
            set.loading
                .is_empty()
                .then(|| (std::mem::take(&mut set.loaded), std::mem::take(&mut set.failed), set.obj))
        }
    };
    let Some((loaded, failed, Some(o))) = done else {
        h.fonts.borrow_mut().sets[s].scope = None;
        return Ok(());
    };
    let resolve = slot(vm, o, S_RESOLVE);
    set_slot(vm, o, S_SETTLED, Value::Bool(true));
    set_slot(vm, o, S_RESOLVE, Value::Undefined);
    if !matches!(resolve, Value::Undefined) {
        vm.call(&resolve, Value::Undefined, vec![Value::Object(o)])?;
    }
    queue_load_event(vm, h, o, "loadingdone", loaded);
    if !failed.is_empty() {
        queue_load_event(vm, h, o, "loadingerror", failed);
    }
    Ok(())
}

/// Queue a task that fires FontFaceSetLoadEvent `ty` with `faces` at set `o`.
fn queue_load_event(vm: &mut Vm, h: &Host, o: ObjRef, ty: &str, faces: Vec<ObjRef>) {
    let list = vm.new_array(faces.into_iter().map(Value::Object).collect());
    let f = bb_js::vm::realm::native_with(vm, "", 2, fire_load_event, false, vec![js(ty)]);
    h.tasks.borrow_mut().push_back(crate::host::Task::Call(
        Value::Object(f),
        Value::Undefined,
        vec![Value::Object(o), Value::Object(list)],
    ));
}

fn fire_load_event(vm: &mut Vm, c: NativeCall) -> R {
    let ty = match crate::idl::callee_slots(vm, c.callee).first() {
        Some(v) => rstr(vm, v)?,
        None => return Ok(Value::Undefined),
    };
    let h = host(vm)?;
    let e = crate::events::trusted_event(vm, &h, C::FontFaceSetLoadEvent, &ty, false, false);
    let faces = c.arg(1);
    if let Value::Object(a) = faces {
        vm.set_integrity(a, true)?;
    }
    crate::events::set_field(vm, e, "fontfaces", faces);
    crate::events::dispatch(vm, &h, e, c.arg(0))?;
    Ok(Value::Undefined)
}

/// The faces of set `s` that match CSS font shorthand `font` (§3.5 "find the matching font
/// faces": by family name); Err when it doesn't parse.
fn matching(h: &Host, s: usize, font: &str) -> Result<Vec<(u64, ObjRef)>, ()> {
    let parsed = bb_paint::canvas2d::parse_font(font).ok_or(())?;
    let families: Vec<String> = parsed.families.iter().map(|f| f.to_ascii_lowercase()).collect();
    let st = h.fonts.borrow();
    Ok(st.sets[s]
        .members
        .iter()
        .filter(|(id, _)| {
            st.faces.get(*id as usize).is_some_and(|f| families.contains(&f.family.to_ascii_lowercase()))
        })
        .copied()
        .collect())
}

/// Settle the FontFaceSet load() promises whose faces have all loaded, or one failed.
fn settle_waiters(vm: &mut Vm, h: &Host) -> JsResult<()> {
    let ready: Vec<(Value, Vec<Value>, bool)> = {
        let mut st = h.fonts.borrow_mut();
        let st = &mut *st;
        let faces = &st.faces;
        let status = |id: u64| faces.get(id as usize).map_or(Status::Error, |f| f.status);
        let mut out = Vec::new();
        st.waiters.retain(|w| {
            if w.faces.iter().any(|f| status(f.0) == Status::Error) {
                out.push((w.reject.clone(), Vec::new(), false));
                false
            } else if w.faces.iter().all(|f| status(f.0) == Status::Loaded) {
                out.push((w.resolve.clone(), w.faces.iter().map(|f| Value::Object(f.1)).collect(), true));
                false
            } else {
                true
            }
        });
        out
    };
    for (f, faces, ok) in ready {
        let v = if ok {
            Value::Object(vm.new_array(faces))
        } else {
            crate::exception::make(vm, "NetworkError", "a font failed to load")
        };
        vm.call(&f, Value::Undefined, vec![v])?;
    }
    Ok(())
}

pub fn setup_font_face_set(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "add", 1, |vm, c| {
        let (h, s, o) = this_set(vm, &c)?;
        let (id, f) = face_arg(vm, &c.arg(0))?;
        // §3.3 step 2: a CSS-connected face belongs to its document's set only.
        if is_css(&h, id) {
            return throw(vm, "InvalidModificationError", "the font face comes from an @font-face rule");
        }
        add(vm, &h, s, id, f);
        Ok(Value::Object(o))
    });
    op(vm, proto, "delete", 1, |vm, c| {
        let (h, s, _) = this_set(vm, &c)?;
        let (id, f) = face_arg(vm, &c.arg(0))?;
        // §3.4 step 1: CSS-connected faces stay.
        if is_css(&h, id) {
            return Ok(Value::Bool(false));
        }
        let removed = {
            let mut st = h.fonts.borrow_mut();
            let set = &mut st.sets[s];
            let before = set.members.len();
            set.members.retain(|m| m.0 != id);
            set.scope = None;
            set.members.len() != before
        };
        // A loading face leaves the set's loading list too (as if it finished).
        if removed {
            finish_loading(vm, &h, s, id, f, true)?;
            if let Some(set) = h.fonts.borrow_mut().sets.get_mut(s) {
                set.loaded.retain(|x| *x != f);
            }
        }
        Ok(Value::Bool(removed))
    });
    op(vm, proto, "clear", 0, |vm, c| {
        let (h, s, _) = this_set(vm, &c)?;
        // §3.5: clear() keeps the CSS-connected faces.
        let members = {
            let mut st = h.fonts.borrow_mut();
            let st = &mut *st;
            let all = std::mem::take(&mut st.sets[s].members);
            let (css, rest): (Vec<_>, Vec<_>) =
                all.into_iter().partition(|m| st.faces.get(m.0 as usize).is_some_and(|f| f.css));
            st.sets[s].members = css;
            rest
        };
        for (id, f) in members {
            finish_loading(vm, &h, s, id, f, true)?;
        }
        let mut st = h.fonts.borrow_mut();
        st.sets[s].loaded.clear();
        st.sets[s].scope = None;
        Ok(Value::Undefined)
    });
    op(vm, proto, "has", 1, |vm, c| {
        let (h, s, _) = this_set(vm, &c)?;
        let id = match vm.host_data(&c.arg(0)) {
            Some((class, id)) if class == C::FontFace as u32 => id,
            _ => return Ok(Value::Bool(false)),
        };
        let has = h.fonts.borrow().sets[s].members.iter().any(|m| m.0 == id);
        Ok(Value::Bool(has))
    });
    attr(
        vm,
        proto,
        "size",
        |vm, c| {
            let (h, s, _) = this_set(vm, &c)?;
            let n = h.fonts.borrow().sets[s].members.len();
            Ok(Value::Number(n as f64))
        },
        None,
    );
    // setlike iteration: over a snapshot of the entries (an Array iterator).
    for (name, pairs) in [("values", false), ("keys", false), ("entries", true)] {
        let f: bb_js::vm::heap::NativeFn =
            if pairs { |vm, c| members_iter(vm, &c, true) } else { |vm, c| members_iter(vm, &c, false) };
        let m = op(vm, proto, name, 0, f);
        if name == "values" {
            let key = PropKey::Sym(vm.realm.sym_iterator.clone());
            vm.heap.obj_mut(proto).props.insert(
                key,
                bb_js::vm::heap::Prop {
                    slot: bb_js::vm::heap::Slot::Data(Value::Object(m)),
                    writable: true,
                    enumerable: false,
                    configurable: true,
                },
            );
        }
    }
    op(vm, proto, "forEach", 1, |vm, c| {
        let (h, s, o) = this_set(vm, &c)?;
        let cb = c.arg(0);
        if !vm.is_callable(&cb) {
            return vm.type_error("forEach needs a function");
        }
        let members: Vec<ObjRef> = h.fonts.borrow().sets[s].members.iter().map(|m| m.1).collect();
        for f in members {
            vm.call(&cb, c.arg(1), vec![Value::Object(f), Value::Object(f), Value::Object(o)])?;
        }
        Ok(Value::Undefined)
    });
    // load(font, text) (§3.5): load the matching faces; a promise of them.
    op(vm, proto, "load", 1, |vm, c| {
        let (h, s, _) = this_set(vm, &c)?;
        let font = rstr(vm, &c.arg(0))?;
        if !matches!(c.arg(1), Value::Undefined) {
            rstr(vm, &c.arg(1))?;
        }
        let p = vm.new_promise(None);
        let (resolve, reject) = vm.create_resolving_functions(p);
        match matching(&h, s, &font) {
            Err(()) => {
                let e = crate::exception::make(vm, "SyntaxError", "not a CSS font value");
                vm.call(&reject, Value::Undefined, vec![e])?;
            }
            Ok(faces) => {
                for &(id, f) in &faces {
                    load(vm, &h, id, f)?;
                }
                h.fonts.borrow_mut().waiters.push(Waiter { faces, resolve, reject });
                settle_waiters(vm, &h)?;
            }
        }
        Ok(Value::Object(p))
    });
    // check(font, text) (§3.6): whether the matching faces are all loaded.
    op(vm, proto, "check", 1, |vm, c| {
        let (h, s, _) = this_set(vm, &c)?;
        let font = rstr(vm, &c.arg(0))?;
        if !matches!(c.arg(1), Value::Undefined) {
            rstr(vm, &c.arg(1))?;
        }
        let Ok(faces) = matching(&h, s, &font) else {
            return throw(vm, "SyntaxError", "not a CSS font value");
        };
        let st = h.fonts.borrow();
        Ok(Value::Bool(
            faces
                .iter()
                .all(|(id, _)| st.faces.get(*id as usize).is_some_and(|f| f.status == Status::Loaded)),
        ))
    });
    attr(
        vm,
        proto,
        "ready",
        |vm, c| {
            let (_, _, o) = this_set(vm, &c)?;
            Ok(slot(vm, o, S_READY))
        },
        None,
    );
    attr(
        vm,
        proto,
        "status",
        |vm, c| {
            let (h, s, _) = this_set(vm, &c)?;
            let loading = !h.fonts.borrow().sets[s].loading.is_empty();
            Ok(js(if loading { "loading" } else { "loaded" }))
        },
        None,
    );
    crate::events::setup_named_handlers(vm, proto, &["onloading", "onloadingdone", "onloadingerror"]);
}

fn members_iter(vm: &mut Vm, c: &NativeCall, pairs: bool) -> R {
    let (h, s, _) = this_set(vm, c)?;
    let members: Vec<ObjRef> = h.fonts.borrow().sets[s].members.iter().map(|m| m.1).collect();
    let items: Vec<Value> = members
        .into_iter()
        .map(|f| {
            if pairs {
                Value::Object(vm.new_array(vec![Value::Object(f), Value::Object(f)]))
            } else {
                Value::Object(f)
            }
        })
        .collect();
    let a = vm.new_array(items);
    let values = vm.get(a, &PropKey::lit("values"))?;
    vm.call(&values, Value::Object(a), vec![])
}

/// FontFaceSetLoadEvent's `fontfaces` (a frozen array; empty by default).
pub fn setup_load_event(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "fontfaces",
        |vm, c| {
            let Value::Object(o) = c.this else { return vm.type_error("Illegal invocation") };
            this_of(vm, &c.this, C::FontFaceSetLoadEvent)?;
            match crate::events::get_field(vm, o, "fontfaces") {
                Some(Value::Object(a)) => Ok(Value::Object(a)),
                _ => {
                    let a = vm.new_array(Vec::new());
                    vm.set_integrity(a, true)?;
                    crate::events::set_field(vm, o, "fontfaces", Value::Object(a));
                    Ok(Value::Object(a))
                }
            }
        },
        None,
    );
}

fn is_css(h: &Host, id: u64) -> bool {
    h.fonts.borrow().faces.get(id as usize).is_some_and(|f| f.css)
}

// ---- CSS-connected faces (§2.3, §4.1) ----

/// The `@font-face` rules of document `doc`'s `<style>` sheets (linked sheets aren't read
/// here yet).
fn css_rules(vm: &mut Vm, h: &Host, doc: u32) -> JsResult<Vec<bb_style::FontFaceRule>> {
    let texts = crate::host::with_doc(vm, h, doc, |d| {
        d.shadow_including_descendants(bb_dom::Document::ROOT)
            .into_iter()
            .filter(|&n| d.is_html(n, "style") && d.tree_root(n) == bb_dom::Document::ROOT)
            .map(|n| d.text_content(n))
            .collect::<Vec<_>>()
    })?;
    if !texts.iter().any(|t| t.to_ascii_lowercase().contains("@font-face")) {
        return Ok(Vec::new());
    }
    let sheets: Vec<bb_style::Sheet> = texts
        .iter()
        .map(|css| bb_style::Sheet {
            origin: bb_style::Origin::Author,
            stylesheet: Rc::new(bb_css::Stylesheet::parse(css)),
            media: Default::default(),
            scope: None,
        })
        .collect();
    let media = bb_css::MediaContext { width: 800.0, height: 600.0, dark: false, print: false, dppx: 1.0 };
    Ok(bb_style::Stylist::new(&sheets, media).font_faces)
}

/// Bring document `doc`'s set up to date with its `@font-face` rules: a CSS-connected face
/// for each (first in the set, in rule order), and faces of removed rules leave. A face
/// whose family an element with text uses starts loading (CSS Fonts §4.8.1: fonts load
/// when used).
pub(crate) fn sync_css(vm: &mut Vm, h: &Rc<Host>, doc: u32) -> JsResult<()> {
    // Nothing to do while the document is unchanged since the last sync.
    let Ok(state) = crate::host::with_doc(vm, h, doc, |d| (d.generation, d.len())) else { return Ok(()) };
    if h.fonts.borrow().synced.get(&doc) == Some(&state) {
        return Ok(());
    }
    h.fonts.borrow_mut().synced.insert(doc, state);
    let rules = css_rules(vm, h, doc)?;
    let had_any = h.fonts.borrow().css.get(&doc).is_some_and(|v| !v.is_empty());
    if rules.is_empty() && !had_any {
        return Ok(());
    }
    let set_obj = set_of_doc(vm, h, doc);
    let set = h.fonts.borrow().by_doc[&doc];
    let base = crate::host::base_url(h, doc);
    let old = h.fonts.borrow_mut().css.remove(&doc).unwrap_or_default();
    let mut current = Vec::new();
    for r in rules {
        let key = format!("{}\u{1}{:?}\u{1}{}\u{1}{}", r.family, r.sources, r.weight, r.italic);
        if let Some(pos) =
            old.iter().position(|o| o.0 == key && !current.iter().any(|c: &(String, u64, ObjRef)| c.1 == o.1))
        {
            current.push(old[pos].clone());
            continue;
        }
        let sources = r
            .sources
            .iter()
            .filter_map(|u| bb_url::Url::parse_with_base(u, Some(&base)).ok())
            .map(|u| Source::Url(u.href()))
            .collect();
        let mut descriptors = DESCRIPTORS.map(|(_, d)| d.to_string());
        descriptors[0] = if r.italic { "italic" } else { "normal" }.to_string();
        descriptors[1] = r.weight.to_string();
        let face = Face {
            family: r.family.clone(),
            descriptors,
            status: Status::Unloaded,
            sources: Some(sources),
            font: None,
            css: true,
        };
        let proto = h.proto(C::FontFace);
        let (id, o) = new_face(vm, h, proto, face);
        current.push((key, id, o));
    }
    // The set's members: the CSS-connected faces first, then the script-added ones.
    {
        let mut st = h.fonts.borrow_mut();
        let st = &mut *st;
        let rest: Vec<(u64, ObjRef)> = st.sets[set]
            .members
            .iter()
            .filter(|m| st.faces.get(m.0 as usize).is_some_and(|f| !f.css))
            .copied()
            .collect();
        let mut members: Vec<(u64, ObjRef)> = current.iter().map(|c| (c.1, c.2)).collect();
        members.extend(rest);
        st.sets[set].members = members;
        st.sets[set].scope = None;
        st.sets[set].loading.retain(|l| {
            current.iter().any(|c| c.1 == l.0) || st.faces.get(l.0 as usize).is_some_and(|f| !f.css)
        });
        st.css.insert(doc, current.clone());
    }
    let _ = set_obj;
    // Load the unloaded ones that text in the document uses.
    let unloaded: Vec<(u64, ObjRef, String)> = {
        let st = h.fonts.borrow();
        current
            .iter()
            .filter_map(|c| {
                let f = st.faces.get(c.1 as usize)?;
                (f.status == Status::Unloaded).then(|| (c.1, c.2, f.family.to_ascii_lowercase()))
            })
            .collect()
    };
    if unloaded.is_empty() {
        return Ok(());
    }
    let used = used_families(vm, h, doc)?;
    for (id, o, family) in unloaded {
        if used.contains(&family) {
            load(vm, h, id, o)?;
        }
    }
    Ok(())
}

/// The font families (lowercased) of the elements of document `doc` that have text.
fn used_families(vm: &mut Vm, h: &Host, doc: u32) -> JsResult<std::collections::HashSet<String>> {
    crate::host::with_doc(vm, h, doc, |d| {
        let mut out = std::collections::HashSet::new();
        for n in d.shadow_including_descendants(bb_dom::Document::ROOT) {
            if d.element(n).is_none() {
                continue;
            }
            let has_text = d
                .children(n)
                .any(|c| matches!(&d.node(c).data, bb_dom::NodeData::Text(t) if !t.trim().is_empty()));
            if !has_text {
                continue;
            }
            let mut families: Vec<String> = h
                .embedder
                .computed_style(d, n)
                .into_iter()
                .filter(|(k, _)| k == "font-family")
                .map(|(_, v)| v)
                .collect();
            // An embedder without styles: the element's own style attribute.
            if families.is_empty() {
                if let Some(style) = d.style_attribute(n) {
                    for decl in style.split(';') {
                        if let Some((k, v)) = decl.split_once(':') {
                            match k.trim().to_ascii_lowercase().as_str() {
                                "font-family" => families.push(v.to_string()),
                                "font" => families
                                    .extend(bb_paint::canvas2d::parse_font(v).map(|f| f.families.join(","))),
                                _ => {}
                            }
                        }
                    }
                }
            }
            for v in families {
                for f in split_top_level(&v) {
                    let f = f.trim();
                    out.insert(unquote(f).unwrap_or_else(|| f.to_string()).to_ascii_lowercase());
                }
            }
        }
        out
    })
}

// ---- canvas ----

/// The web fonts that a canvas's text may use: those loaded in the FontFaceSet of the
/// canvas element's document, or of the global (an OffscreenCanvas).
pub(crate) fn scope_for(h: &Host, element: Option<NodeRef>) -> Option<Arc<bb_text::FontScope>> {
    let doc = element.map_or(h.main(), |n| n.doc);
    let mut st = h.fonts.borrow_mut();
    let st = &mut *st;
    let &i = st.by_doc.get(&doc)?;
    let set = &mut st.sets[i];
    if set.members.is_empty() {
        return None;
    }
    if set.scope.is_none() {
        let faces = &st.faces;
        let loaded = set.members.iter().filter_map(|(id, _)| {
            let f = faces.get(*id as usize)?;
            (f.status == Status::Loaded).then_some((f.family.clone(), f.font?))
        });
        set.scope = Some(Arc::new(bb_text::FontScope::new(loaded)));
    }
    set.scope.clone().filter(|s| !s.is_empty())
}
