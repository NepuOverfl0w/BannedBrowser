//! CSS Font Loading Module Level 3: FontFace (§2), FontFaceSet (§3) on documents
//! (`document.fonts`) and workers (`self.fonts`), and FontFaceSetLoadEvent (§3.1).
//!
//! A FontFace's payload indexes `FontState::faces`; its loaded promise and resolving
//! functions are in its object's slots. The faces of a FontFaceSet make a `bb_text::FontScope`:
//! that of a document is what its text and canvases find their fonts in (`scope`).
//!
//! A document's set has a CSS-connected face for each of its `@font-face` rules (`sync_css`).
//! These load once text needs them, which layout tells: see `Window::load_fonts` and `want`.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use bb_css::font_face::{self, FontDisplay, FontFace, Source, Values, DESCRIPTORS};
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};
use bb_text::{FaceState, FontScope, ScopeFace, WebFont};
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

pub struct Face {
    family: String,
    /// The values of `DESCRIPTORS`.
    descriptors: Values,
    status: Status,
    /// The `src` list ([[Urls]]), for a face made from a string.
    sources: Option<Vec<Source>>,
    font: Option<Arc<WebFont>>,
    /// A CSS-connected face (§2.3): made from an `@font-face` rule of its document.
    css: bool,
    /// When it started to load.
    started: f64,
    /// It came too late to be shown (CSS Fonts 4 §4.9).
    late: bool,
    /// Its rule is in a sheet that scripts may not look into.
    hidden: bool,
}

impl Face {
    fn new(family: String, descriptors: Values, sources: Option<Vec<Source>>) -> Face {
        Face {
            family,
            descriptors,
            status: Status::Unloaded,
            sources,
            font: None,
            css: false,
            started: 0.0,
            late: false,
            hidden: false,
        }
    }

    /// Its family, in quotes if it couldn't do without. (None after it failed to be made.)
    fn family_text(&self) -> String {
        match &self.family {
            f if self.descriptors[0].is_empty() || parse_family(f).as_ref() == Some(f) => f.clone(),
            f => bb_css::cssom::serialize_string(f),
        }
    }

    fn in_scope(&self, key: u64) -> ScopeFace {
        let state = match (self.status, &self.font) {
            (Status::Loaded, Some(f)) if !self.late => FaceState::Loaded(f.clone()),
            (Status::Loaded | Status::Error, _) => FaceState::Failed,
            _ if self.late => FaceState::Failed,
            (Status::Loading, _) => FaceState::Loading,
            (Status::Unloaded, _) => FaceState::Unloaded,
        };
        ScopeFace {
            key,
            family: self.family.clone(),
            descriptors: Arc::new(bb_style::font_face::descriptors(&self.descriptors)),
            state,
        }
    }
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
    /// Its faces for text (None: not built since the last change).
    scope: Option<Arc<FontScope>>,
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
    /// Each document's CSS-connected faces, in rule order: (rule, face id, object).
    css: HashMap<u32, Vec<(FontFace, u64, ObjRef)>>,
    /// The style sheets that each document's faces were last synced with.
    synced: HashMap<u32, Synced>,
    /// The requests for fonts that haven't come yet.
    fetching: Vec<u64>,
    /// The document's load event waits for those.
    load_waiting: bool,
}

enum Synced {
    Sheets(Rc<bb_style::Stylist>),
    /// (Generation, nodes) of the document, for an embedder that has no sheets.
    Markup((u64, usize)),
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

fn parse_family(s: &str) -> Option<String> {
    font_face::parse_family(&bb_css::parse_component_values(s))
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
    // (`stretch` is `width` by its name of old, and counts if that isn't there.)
    let width = descriptor("width");
    let mut order: Vec<(&str, usize)> = DESCRIPTORS.iter().enumerate().map(|(i, d)| (d.0, i)).collect();
    order.retain(|d| d.0 != "sizeAdjust"); // (It is in no dictionary.)
    order.push(("stretch", width));
    order.sort_unstable();
    for (name, i) in order {
        match crate::host::dict_get(vm, &dict, name)? {
            Value::Undefined => {}
            v => {
                given.retain(|g| g.0 != i);
                given.push((i, rstr(vm, &v)?));
            }
        }
    }
    let proto = match vm.get(nt, &PropKey::lit("prototype"))? {
        Value::Object(p) => p,
        _ => h.proto(C::FontFace),
    };
    let mut descriptors = font_face::initial_values();
    let mut ok = true;
    // What isn't quite a family name is one as a string.
    let quoted = family_arg.starts_with(['"', '\'']);
    let family = parse_family(&family_arg).filter(|f| quoted || *f == family_arg).unwrap_or(family_arg);
    for (i, v) in given {
        match font_face::parse_value(i, &v) {
            Some(v) => descriptors[i] = v,
            None => ok = false,
        }
    }
    let sources = match &source_text {
        Some(t) => {
            let s = font_face::parse_sources(&bb_css::parse_component_values(t));
            ok &= s.is_some();
            s
        }
        None => None,
    };
    let face = Face::new(family, descriptors, sources);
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
    vm.mark_promise_handled(p); // (Nobody has to ask how it went.)
    let (resolve, reject) = vm.create_resolving_functions(p);
    set_slot(vm, o, F_LOADED, Value::Object(p));
    set_slot(vm, o, F_RESOLVE, resolve);
    set_slot(vm, o, F_REJECT, reject);
    (id, o)
}

/// Decode `bytes` as face `id`'s font.
fn add_font(h: &Host, id: u64, bytes: &[u8]) -> bool {
    let font = WebFont::parse(bytes);
    let ok = font.is_some();
    if let Some(f) = h.fonts.borrow_mut().faces.get_mut(id as usize) {
        f.font = font;
    }
    ok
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
        let now = h.embedder.now_ms();
        match status {
            Status::Loading => f.started = now,
            Status::Loaded => f.late |= f.css && now - f.started > FontDisplay::of(&f.descriptors).deadline(),
            _ => {}
        }
    }
    if status != Status::Loading {
        invalidate(h, id);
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
        let url = match s {
            Source::Url(u) => u,
            Source::Local(name) => {
                let font = bb_text::FontSystem::lock().local_font(name);
                if font.is_none() {
                    continue;
                }
                if let Some(f) = h.fonts.borrow_mut().faces.get_mut(id as usize) {
                    f.font = font;
                }
                return set_status(vm, h, id, o, Status::Loaded, None);
            }
        };
        let Ok(url) = Url::parse_with_base(url, Some(&base)) else { continue };
        let request = crate::net::start_font(vm, h, url, (id, o, sources.clone(), j));
        let hidden = {
            let mut st = h.fonts.borrow_mut();
            st.fetching.push(request);
            st.faces.get(id as usize).is_some_and(|f| f.hidden)
        };
        // Resource Timing §3.3: what a cross-origin style sheet loads isn't told.
        if hidden {
            crate::perf::discard_resource(h, request);
        }
        return Ok(());
    }
    set_status(vm, h, id, o, Status::Error, None)
}

/// A source's fetch is done: decode its font, or try the next source.
pub(crate) fn fetched(
    vm: &mut Vm,
    h: &Rc<Host>,
    request: u64,
    (id, o, sources, i): FontRequest,
    result: Result<crate::net::HttpResponse, String>,
) -> JsResult<()> {
    h.fonts.borrow_mut().fetching.retain(|r| *r != request);
    let font = result.is_ok_and(|r| (200..300).contains(&r.status) && add_font(h, id, &r.body));
    let r = match font {
        true => set_status(vm, h, id, o, Status::Loaded, None),
        false => fetch_source(vm, h, id, o, sources, i + 1),
    };
    let fire = {
        let mut st = h.fonts.borrow_mut();
        st.fetching.is_empty() && std::mem::take(&mut st.load_waiting)
    };
    // HTML §13.2.7 step 9: the load event has a task of its own, after what this one causes.
    if fire {
        h.loading.load_waiting.set(true);
        crate::loader::wake(h);
    }
    r
}

/// The document's load event, held back while fonts load.
pub(crate) fn hold_load(h: &Host) -> bool {
    let mut st = h.fonts.borrow_mut();
    st.load_waiting = !st.fetching.is_empty();
    st.load_waiting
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
            let st = h.fonts.borrow();
            Ok(js(&st.faces.get(id as usize).map(Face::family_text).unwrap_or_default()))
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
    let stretch = ("stretch", descriptor("width"));
    for (name, i) in DESCRIPTORS.iter().enumerate().map(|(i, d)| (d.0, i)).chain([stretch]) {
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
                let Some(v) = font_face::parse_value(i, &v) else {
                    return throw(vm, "SyntaxError", &format!("not a valid {} descriptor", DESCRIPTORS[i].0));
                };
                if let Some(f) = h.fonts.borrow_mut().faces.get_mut(id as usize) {
                    f.descriptors[i] = v;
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
            let Ok((_, _, o)) = this_face(vm, &c) else { return crate::idl::rejected_this(vm, "FontFace") };
            Ok(slot(vm, o, F_LOADED))
        },
        None,
    );
    op(vm, proto, "load", 0, |vm, c| {
        let Ok((h, id, o)) = this_face(vm, &c) else { return crate::idl::rejected_this(vm, "FontFace") };
        load(vm, &h, id, o)?;
        Ok(slot(vm, o, F_LOADED))
    });
}

/// The index in `DESCRIPTORS` of the one that FontFace calls `name`.
fn descriptor(name: &str) -> usize {
    DESCRIPTORS.iter().position(|d| d.0 == name).unwrap_or_default()
}

fn descriptor_index(vm: &Vm, c: &NativeCall) -> usize {
    match crate::idl::callee_slots(vm, c.callee).first() {
        Some(Value::Number(n)) => (*n as usize).min(DESCRIPTORS.len() - 1),
        _ => 0,
    }
}

/// Face `id` changed: so did the scopes of the sets that have it.
fn invalidate(h: &Host, id: u64) {
    let sets: Vec<usize> = {
        let st = h.fonts.borrow();
        let has = |s: &Set| s.members.iter().any(|m| m.0 == id);
        st.sets.iter().enumerate().filter(|(_, s)| has(s)).map(|(i, _)| i).collect()
    };
    for s in sets {
        changed(h, s);
    }
}

/// Set `s` changed: a document whose it is may show other fonts now.
fn changed(h: &Host, s: usize) {
    let mut st = h.fonts.borrow_mut();
    st.sets[s].scope = None;
    for (&doc, _) in st.by_doc.iter().filter(|(_, &i)| i == s) {
        h.mark_doc_dirty(doc);
    }
}

// ---- FontFaceSet ----

fn new_set(vm: &mut Vm, h: &Host) -> (usize, ObjRef) {
    let index = {
        let mut st = h.fonts.borrow_mut();
        st.sets.push(Set::default());
        st.sets.len() - 1
    };
    let o = vm.new_host_object(Some(h.proto(C::FontFaceSet)), C::FontFaceSet as u32, index as u64, false);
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
    let (i, o) = new_set(vm, h);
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
            load_used(vm, &h, n.doc)?;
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

/// The FontFaceSet `c` is a call for, with the document's rules as they are now.
fn this_set(vm: &mut Vm, c: &NativeCall) -> JsResult<(Rc<Host>, usize, ObjRef)> {
    let (_, id) = this_of(vm, &c.this, C::FontFaceSet)?;
    let Value::Object(o) = c.this else { return vm.type_error("Illegal invocation") };
    let (h, s) = (host(vm)?, id as usize);
    let doc = h.fonts.borrow().by_doc.iter().find(|(_, &i)| i == s).map(|(&doc, _)| doc);
    if let Some(doc) = doc {
        sync_css(vm, &h, doc)?;
    }
    Ok((h, s, o))
}

fn face_arg(vm: &mut Vm, v: &Value) -> JsResult<(u64, ObjRef)> {
    match (vm.host_data(v), v) {
        (Some((class, id)), Value::Object(o)) if class == C::FontFace as u32 => Ok((id, *o)),
        _ => vm.type_error("the argument is not a FontFace"),
    }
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
        status
    };
    changed(h, s);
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
    let Some((loaded, failed, Some(o))) = done else { return Ok(()) };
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

/// The faces of set `s` for `text` in the CSS font shorthand `font` (§3.4 "find the matching font
/// faces"); Err when it doesn't parse.
fn matching(h: &Host, s: usize, font: &str, text: &str) -> Result<Vec<(u64, ObjRef)>, ()> {
    let font = bb_paint::canvas2d::parse_font(font).ok_or(())?;
    let style = bb_text::TextStyle { families: font.families, weight: font.weight, italic: font.italic };
    let st = h.fonts.borrow();
    let members = &st.sets[s].members;
    // (Those that failed count, too.)
    let face = |(id, _): &(u64, ObjRef)| {
        Some(ScopeFace { state: FaceState::Unloaded, ..st.faces.get(*id as usize)?.in_scope(*id) })
    };
    let keys = FontScope::new(members.iter().filter_map(face).collect()).faces_for(&style, text);
    Ok(members.iter().filter(|m| keys.contains(&m.0)).copied().collect())
}

/// The `text` argument of load() and check().
fn text_arg(vm: &mut Vm, c: &NativeCall) -> JsResult<String> {
    match c.arg(1) {
        Value::Undefined => Ok(" ".into()),
        v => rstr(vm, &v),
    }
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
            set.members.len() != before
        };
        // A loading face leaves the set's loading list too (as if it finished).
        if removed {
            changed(&h, s);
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
        h.fonts.borrow_mut().sets[s].loaded.clear();
        changed(&h, s);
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
        let Ok((h, s, _)) = this_set(vm, &c) else { return crate::idl::rejected_this(vm, "FontFaceSet") };
        let font = rstr(vm, &c.arg(0))?;
        let text = text_arg(vm, &c)?;
        let p = vm.new_promise(None);
        let (resolve, reject) = vm.create_resolving_functions(p);
        match matching(&h, s, &font, &text) {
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
        let text = text_arg(vm, &c)?;
        let Ok(faces) = matching(&h, s, &font, &text) else {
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
            let Ok((_, _, o)) = this_set(vm, &c) else { return crate::idl::rejected_this(vm, "FontFaceSet") };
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

/// The `fontfaces` of a FontFaceSetLoadEventInit: a sequence of FontFaces, as a frozen array.
pub(crate) fn faces_init(vm: &mut Vm, v: &Value) -> R {
    let faces = match v {
        Value::Undefined => Vec::new(),
        v => crate::host::sequence(vm, v)?,
    };
    for f in &faces {
        face_arg(vm, f)?;
    }
    let a = vm.new_array(faces);
    vm.set_integrity(a, true)?;
    Ok(Value::Object(a))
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

/// The `@font-face` rules of document `doc`, if they can have changed since they were last synced.
fn css_rules(vm: &mut Vm, h: &Host, doc: u32) -> JsResult<Option<Vec<bb_style::FontFaceRule>>> {
    if let Some(source) = crate::host::with_doc(vm, h, doc, |d| h.embedder.style_source(d))? {
        let same = |s: &Synced| matches!(s, Synced::Sheets(s) if Rc::ptr_eq(s, &source.stylist));
        if h.fonts.borrow().synced.get(&doc).is_some_and(same) {
            return Ok(None);
        }
        let rules = source.stylist.font_faces.clone();
        h.fonts.borrow_mut().synced.insert(doc, Synced::Sheets(source.stylist));
        return Ok(Some(rules));
    }
    // An embedder without styles: those in `<style>`s.
    let state = crate::host::with_doc(vm, h, doc, |d| (d.generation, d.len()))?;
    if matches!(h.fonts.borrow().synced.get(&doc), Some(Synced::Markup(s)) if *s == state) {
        return Ok(None);
    }
    h.fonts.borrow_mut().synced.insert(doc, Synced::Markup(state));
    let sheets: Vec<bb_style::Sheet> = crate::host::with_doc(vm, h, doc, |d| {
        d.shadow_including_descendants(bb_dom::Document::ROOT)
            .into_iter()
            .filter(|&n| d.is_html(n, "style") && d.tree_root(n) == bb_dom::Document::ROOT)
            .map(|n| bb_style::Sheet {
                origin: bb_style::Origin::Author,
                stylesheet: Rc::new(bb_css::Stylesheet::parse(&d.text_content(n))),
                media: Default::default(),
                scope: None,
                imports: Vec::new(),
            })
            .collect()
    })?;
    let media = bb_css::MediaContext { width: 800.0, height: 600.0, dark: false, print: false, dppx: 1.0 };
    Ok(Some(bb_style::Stylist::new(&sheets, media).font_faces))
}

/// Bring document `doc`'s set up to date with its `@font-face` rules: a CSS-connected face
/// for each (first in the set, in rule order), and faces of removed rules leave.
pub(crate) fn sync_css(vm: &mut Vm, h: &Rc<Host>, doc: u32) -> JsResult<()> {
    if h.docs.borrow().get(doc as usize).is_none() {
        return Ok(()); // (A worker has no document.)
    }
    let Some(rules) = css_rules(vm, h, doc)? else { return Ok(()) };
    let (rules, hidden): (Vec<FontFace>, Vec<bool>) =
        rules.iter().filter_map(|r| Some((FontFace::of(&r.declarations)?, r.hidden))).unzip();
    let hide = |faces: &[(FontFace, u64, ObjRef)]| {
        let mut st = h.fonts.borrow_mut();
        for ((_, id, _), hidden) in faces.iter().zip(&hidden) {
            if let Some(f) = st.faces.get_mut(*id as usize) {
                f.hidden = *hidden;
            }
        }
    };
    let mut old = h.fonts.borrow_mut().css.remove(&doc).unwrap_or_default();
    if rules.iter().eq(old.iter().map(|o| &o.0)) {
        hide(&old);
        h.fonts.borrow_mut().css.insert(doc, old);
        return Ok(());
    }
    set_of_doc(vm, h, doc);
    let set = h.fonts.borrow().by_doc[&doc];
    let mut current: Vec<(FontFace, u64, ObjRef)> = Vec::new();
    for r in rules {
        if let Some(pos) = old.iter().position(|o| o.0 == r) {
            current.push(old.swap_remove(pos));
            continue;
        }
        let face =
            Face { css: true, ..Face::new(r.family.clone(), r.values.clone(), Some(r.sources.clone())) };
        let proto = h.proto(C::FontFace);
        let (id, o) = new_face(vm, h, proto, face);
        current.push((r, id, o));
    }
    hide(&current);
    // The set's members: the CSS-connected faces first, then the script-added ones.
    {
        let mut st = h.fonts.borrow_mut();
        let st = &mut *st;
        let faces = &st.faces;
        let scripts = |m: &&(u64, ObjRef)| faces.get(m.0 as usize).is_some_and(|f| !f.css);
        let set = &mut st.sets[set];
        let mut members: Vec<(u64, ObjRef)> = current.iter().map(|c| (c.1, c.2)).collect();
        members.extend(set.members.iter().filter(scripts));
        set.members = members;
        st.css.insert(doc, current);
    }
    changed(h, set);
    // §3.2: faces whose rules went no longer load for the set.
    for (_, id, o) in old {
        finish_loading(vm, h, set, id, o, true)?;
        h.fonts.borrow_mut().sets[set].loaded.retain(|x| *x != o);
    }
    Ok(())
}

/// Load the CSS-connected faces that the text of document `doc` needs (CSS Fonts 4 §4.8.1).
fn load_used(vm: &mut Vm, h: &Rc<Host>, doc: u32) -> JsResult<()> {
    sync_css(vm, h, doc)?;
    let unloaded = scope(h, doc).is_some_and(|s| s.has_unloaded());
    if !unloaded || h.docs.borrow().get(doc as usize).is_none() {
        return Ok(());
    }
    let keys = crate::host::with_doc(vm, h, doc, |d| h.embedder.wanted_fonts(d))?;
    let keys = match keys {
        Some(keys) => keys,
        None => named_fonts(vm, h, doc)?,
    };
    load_faces(vm, h, doc, &keys)
}

/// Faces that have been loading for too long to be shown count as failed (CSS Fonts 4 §4.9): others
/// can be needed then.
fn give_up_late(h: &Host) {
    let now = h.embedder.now_ms();
    let late: Vec<u64> = {
        let mut st = h.fonts.borrow_mut();
        let late = |f: &Face| {
            let over = now - f.started > FontDisplay::of(&f.descriptors).deadline();
            f.css && !f.late && f.status == Status::Loading && over
        };
        let faces = st.faces.iter_mut().enumerate().filter(|(_, f)| late(f));
        faces.map(|(i, f)| (i as u64, f.late = true).0).collect()
    };
    late.into_iter().for_each(|id| invalidate(h, id));
}

/// Load those faces of document `doc`.
fn load_faces(vm: &mut Vm, h: &Rc<Host>, doc: u32, keys: &[u64]) -> JsResult<()> {
    let faces: Vec<(u64, ObjRef)> = {
        let st = h.fonts.borrow();
        let Some(set) = st.by_doc.get(&doc).map(|&i| &st.sets[i]) else { return Ok(()) };
        set.members.iter().filter(|m| keys.contains(&m.0)).copied().collect()
    };
    for (id, o) in faces {
        load(vm, h, id, o)?;
    }
    Ok(())
}

/// For an embedder that doesn't lay out documents: the faces of document `doc` whose families the
/// style attributes of its elements name.
fn named_fonts(vm: &mut Vm, h: &Host, doc: u32) -> JsResult<Vec<u64>> {
    let families: Vec<String> = crate::host::with_doc(vm, h, doc, |d| {
        let mut out = Vec::new();
        for n in d.shadow_including_descendants(bb_dom::Document::ROOT) {
            for decl in bb_css::parse_declaration_list(d.style_attribute(n).unwrap_or_default()) {
                let value = bb_css::parser::serialize_cvs(&decl.value);
                let font = match decl.name.as_str() {
                    "font-family" => format!("10px {value}"),
                    "font" => value,
                    _ => continue,
                };
                out.extend(bb_paint::canvas2d::parse_font(&font).into_iter().flat_map(|f| f.families));
            }
        }
        out
    })?;
    let st = h.fonts.borrow();
    let named = |id: &u64| {
        let family = st.faces.get(*id as usize).map(|f| f.family.to_lowercase());
        families.iter().any(|f| Some(f.to_lowercase()) == family)
    };
    Ok(st.css.get(&doc).into_iter().flatten().map(|c| c.1).filter(named).collect())
}

/// The window's document as it is shown needs these faces (by their keys in its `scope`): they are
/// loaded by a task.
pub fn want(h: &Rc<Host>, keys: Vec<u64>) {
    let unloaded =
        |id: &u64| h.fonts.borrow().faces.get(*id as usize).is_some_and(|f| f.status == Status::Unloaded);
    let keys: Vec<u64> = keys.into_iter().filter(unloaded).collect();
    if !keys.is_empty() {
        h.tasks.borrow_mut().push_back(crate::host::Task::Fonts(keys));
    }
}

/// Run `want`'s task.
pub(crate) fn run_wanted(vm: &mut Vm, h: &Rc<Host>, keys: &[u64]) -> JsResult<()> {
    load_faces(vm, h, h.main(), keys)
}

/// The document's `@font-face` rules can be others than they were.
pub(crate) fn update(vm: &mut Vm, h: &Rc<Host>) {
    give_up_late(h);
    if let Err(e) = sync_css(vm, h, h.main()) {
        crate::events::report_exception(vm, e);
    }
}

/// Load the fonts that the window's document needs now. With `wait`, as long as its text is better
/// not shown without them (CSS Fonts 4 §4.9).
pub(crate) fn load_needed(vm: &mut Vm, h: &Rc<Host>, wait: bool) {
    give_up_late(h);
    if let Err(e) = load_used(vm, h, h.main()) {
        crate::events::report_exception(vm, e);
    }
    if !wait {
        return;
    }
    let start = std::time::Instant::now();
    loop {
        let (ids, period) = {
            let st = h.fonts.borrow();
            let loading = st.faces.iter().filter(|f| f.css && f.status == Status::Loading);
            let periods = loading.map(|f| FontDisplay::of(&f.descriptors).block_period());
            (st.fetching.clone(), periods.fold(0.0, f64::max))
        };
        if ids.is_empty() || start.elapsed().as_secs_f64() * 1000.0 >= period {
            break;
        }
        if !crate::stylesheet::step_fetches(vm, h, &ids) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

/// The fonts of document `doc` of a window: the faces in its FontFaceSet.
pub(crate) fn scope(h: &Host, doc: u32) -> Option<Arc<FontScope>> {
    let mut st = h.fonts.borrow_mut();
    let st = &mut *st;
    let &i = st.by_doc.get(&doc)?;
    let set = &mut st.sets[i];
    if set.members.is_empty() {
        return None;
    }
    let faces = &st.faces;
    let build = || {
        let face = |&(id, _): &(u64, ObjRef)| Some(faces.get(id as usize)?.in_scope(id));
        Arc::new(FontScope::new(set.members.iter().filter_map(face).collect()))
    };
    if set.scope.is_none() {
        set.scope = Some(build());
    }
    set.scope.clone()
}

/// The fonts of a window's document, for its layout.
pub fn document_scope(h: &Host) -> Option<Arc<FontScope>> {
    scope(h, h.main())
}

// ---- canvas ----

/// The web fonts that the text of a canvas can use: those of the canvas element's document, or of
/// the global (an OffscreenCanvas).
pub(crate) fn canvas_scope(
    vm: &mut Vm,
    h: &Rc<Host>,
    element: Option<NodeRef>,
) -> JsResult<Option<Arc<FontScope>>> {
    let doc = element.map_or(h.main(), |n| n.doc);
    sync_css(vm, h, doc)?;
    Ok(scope(h, doc))
}

/// A canvas's `text` was drawn or measured: load the faces it needs, for the next time.
pub(crate) fn canvas_used(
    vm: &mut Vm,
    h: &Rc<Host>,
    element: Option<NodeRef>,
    font: &str,
    text: &str,
) -> JsResult<()> {
    let doc = element.map_or(h.main(), |n| n.doc);
    let Some(scope) = scope(h, doc).filter(|s| s.has_unloaded()) else { return Ok(()) };
    let Some(font) = bb_paint::canvas2d::parse_font(font) else { return Ok(()) };
    let style = bb_text::TextStyle { families: font.families, weight: font.weight, italic: font.italic };
    let mut keys = Default::default();
    let chars = text.chars().collect();
    bb_text::FontSystem::lock().wanted_faces(&scope, &style, &chars, &mut keys);
    load_faces(vm, h, doc, &keys.into_iter().collect::<Vec<_>>())
}
