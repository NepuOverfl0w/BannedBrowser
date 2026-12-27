//! Media elements' DOM interface (HTML §4.8.11) without playback: the network and ready
//! states, the media element load algorithm and the resource selection algorithm, play(),
//! pause(), volume, rates, MediaError, TimeRanges and the audio and video track lists.
//!
//! No media formats are supported yet (playback is milestone I), so `canPlayType()` answers
//! "" and every resource the selection algorithm tries fails as one the user agent can't
//! render ("the dedicated media source failure steps", or "failed with elements" for
//! `<source>` children). That is a conforming user agent's behaviour for unsupported media.

use std::collections::HashMap;

use bb_dom::NodeId;
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::exception::throw;
use crate::host::*;
use crate::idl::{attr, constant, op};

type R = JsResult<Value>;

const NETWORK_EMPTY: u16 = 0;
const NETWORK_IDLE: u16 = 1;
const NETWORK_LOADING: u16 = 2;
const NETWORK_NO_SOURCE: u16 = 3;
const HAVE_NOTHING: u16 = 0;
const MEDIA_ERR_SRC_NOT_SUPPORTED: u16 = 4;

/// A media element's state (HTML §4.8.11).
pub struct MediaState {
    network: u16,
    ready: u16,
    paused: bool,
    /// The default playback start position (there is no media timeline).
    start: f64,
    default_rate: f64,
    rate: f64,
    volume: f64,
    muted: bool,
    preserves_pitch: bool,
    error: Option<u16>,
    error_obj: Option<ObjRef>,
    current_src: String,
    /// The pending play promises' (resolve, reject) functions.
    pending_play: Vec<(Value, Value)>,
    /// Bumped by each run of the load algorithm: older runs' tasks do nothing.
    generation: u64,
    /// The resource selection algorithm waits for another `<source>` child.
    waiting: bool,
    /// The `<source>` children already tried in this run.
    tried: Vec<NodeId>,
    src_object: Value,
    audio_tracks: Option<ObjRef>,
    video_tracks: Option<ObjRef>,
}

/// The media elements of a page, by element.
#[derive(Default)]
pub struct Media {
    states: HashMap<NodeRef, MediaState>,
}

impl Media {
    /// The objects the states hold, for the collector.
    pub(crate) fn trace(&self, out: &mut Vec<ObjRef>) {
        for s in self.states.values() {
            out.extend(s.error_obj);
            out.extend(s.audio_tracks);
            out.extend(s.video_tracks);
            for (a, b) in &s.pending_play {
                for v in [a, b] {
                    if let Value::Object(o) = v {
                        out.push(*o);
                    }
                }
            }
            if let Value::Object(o) = s.src_object {
                out.push(o);
            }
        }
    }
}

fn is_media(d: &bb_dom::Document, n: NodeId) -> bool {
    d.is_html(n, "audio") || d.is_html(n, "video")
}

/// Run `f` on `n`'s state, made the first time (HTML §4.8.11.10: a media element created
/// with a `muted` attribute starts muted).
fn with_state<T>(vm: &mut Vm, h: &Host, n: NodeRef, f: impl FnOnce(&mut MediaState) -> T) -> JsResult<T> {
    if !h.media.borrow().states.contains_key(&n) {
        let muted = with_doc(vm, h, n.doc, |d| d.attr(n.id, "muted").is_some())?;
        h.media.borrow_mut().states.insert(
            n,
            MediaState {
                network: NETWORK_EMPTY,
                ready: HAVE_NOTHING,
                paused: true,
                start: 0.0,
                default_rate: 1.0,
                rate: 1.0,
                volume: 1.0,
                muted,
                preserves_pitch: true,
                error: None,
                error_obj: None,
                current_src: String::new(),
                pending_play: Vec::new(),
                generation: 0,
                waiting: false,
                tried: Vec::new(),
                src_object: Value::Null,
                audio_tracks: None,
                video_tracks: None,
            },
        );
    }
    let mut media = h.media.borrow_mut();
    let s = media.states.get_mut(&n).expect("made above");
    Ok(f(s))
}

fn this_media(vm: &mut Vm, c: &NativeCall) -> JsResult<(std::rc::Rc<Host>, NodeRef)> {
    this_node(vm, &c.this, C::HTMLMediaElement)
}

// ---- tasks ----

/// What a queued media element task does.
#[derive(Clone, Copy)]
enum Step {
    /// The resource selection algorithm after "await a stable state".
    Select = 0,
    /// The dedicated media source failure steps.
    Fail = 1,
    /// After the `<source>` children were tried: wait for another.
    Exhausted = 2,
}

/// Queue a media element task running `step` for run `generation` of `n`'s load algorithm.
fn queue_step(vm: &mut Vm, h: &Host, n: NodeRef, generation: u64, step: Step) {
    let f = bb_js::vm::realm::native_with(
        vm,
        "",
        0,
        run_step,
        false,
        vec![
            Value::Number(n.pack() as f64),
            Value::Number(generation as f64),
            Value::Number(step as u8 as f64),
        ],
    );
    // "Await a stable state" runs the synchronous section once the current script ends,
    // before other tasks (HTML §8.1.7.3): at the microtask checkpoint here. The other
    // steps are queued media element tasks.
    match step {
        Step::Select => vm.enqueue_microtask(Value::Object(f)),
        _ => h.tasks.borrow_mut().push_back(Task::Call(Value::Object(f), Value::Undefined, Vec::new())),
    }
}

fn queue_event(vm: &mut Vm, h: &Host, n: NodeRef, ty: &str) -> JsResult<()> {
    let target = wrap(vm, h, n)?;
    h.tasks.borrow_mut().push_back(Task::Event(target, ty.to_string(), false, false));
    Ok(())
}

/// Queue a task that rejects `promises` with a DOMException named `name` (HTML §4.8.11.8
/// "reject pending play promises").
fn queue_reject(vm: &mut Vm, h: &Host, promises: Vec<(Value, Value)>, name: &'static str) {
    if promises.is_empty() {
        return;
    }
    let mut slots = vec![crate::host::js(name)];
    slots.extend(promises.into_iter().map(|(_, reject)| reject));
    let f = bb_js::vm::realm::native_with(vm, "", 0, reject_task, false, slots);
    h.tasks.borrow_mut().push_back(Task::Call(Value::Object(f), Value::Undefined, Vec::new()));
}

fn reject_task(vm: &mut Vm, c: NativeCall) -> R {
    let slots = crate::idl::callee_slots(vm, c.callee);
    let name = match slots.first() {
        Some(v) => rstr(vm, v)?,
        None => return Ok(Value::Undefined),
    };
    for reject in slots.iter().skip(1) {
        let e = crate::exception::make(vm, &name, "the media element's play request was aborted or failed");
        vm.call(reject, Value::Undefined, vec![e])?;
    }
    Ok(Value::Undefined)
}

fn run_step(vm: &mut Vm, c: NativeCall) -> R {
    let slots = crate::idl::callee_slots(vm, c.callee);
    let num = |i: usize| match slots.get(i) {
        Some(Value::Number(n)) => *n as u64,
        _ => 0,
    };
    let (n, generation, step) = (NodeRef::unpack(num(0)), num(1), num(2));
    let h = host(vm)?;
    if h.media.borrow().states.get(&n).is_none_or(|s| s.generation != generation) {
        return Ok(Value::Undefined);
    }
    match step {
        0 => select(vm, &h, n, generation)?,
        1 => fail(vm, &h, n)?,
        _ => {
            with_state(vm, &h, n, |s| {
                s.network = NETWORK_NO_SOURCE;
                s.waiting = true;
            })?;
        }
    }
    Ok(Value::Undefined)
}

// ---- the load and resource selection algorithms ----

/// HTML §4.8.11.5 "the media element load algorithm".
pub(crate) fn load(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    let (network, ready, paused) = with_state(vm, h, n, |s| (s.network, s.ready, s.paused))?;
    if matches!(network, NETWORK_LOADING | NETWORK_IDLE) {
        queue_event(vm, h, n, "abort")?;
    }
    if network != NETWORK_EMPTY {
        queue_event(vm, h, n, "emptied")?;
        let taken = with_state(vm, h, n, |s| {
            s.network = NETWORK_EMPTY;
            s.ready = HAVE_NOTHING;
            s.start = 0.0;
            let taken = if !paused { std::mem::take(&mut s.pending_play) } else { Vec::new() };
            s.paused = true;
            taken
        })?;
        let _ = ready;
        queue_reject(vm, h, taken, "AbortError");
    }
    with_state(vm, h, n, |s| {
        s.rate = s.default_rate;
        s.error = None;
        s.error_obj = None;
        s.generation += 1;
        s.waiting = false;
        s.tried.clear();
        s.current_src.clear();
    })?;
    resource_selection(vm, h, n)
}

/// HTML §4.8.11.5 "the resource selection algorithm", steps 1–4: the rest runs after the
/// current task ("await a stable state").
fn resource_selection(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    let generation = with_state(vm, h, n, |s| {
        s.network = NETWORK_NO_SOURCE;
        s.generation
    })?;
    queue_step(vm, h, n, generation, Step::Select);
    Ok(())
}

/// The resource selection algorithm from step 5.
fn select(vm: &mut Vm, h: &Host, n: NodeRef, generation: u64) -> JsResult<()> {
    let object = with_state(vm, h, n, |s| !s.src_object.is_nullish())?;
    let (src, sources) = with_doc(vm, h, n.doc, |d| {
        let src = d.attr(n.id, "src").map(str::to_string);
        let sources: Vec<NodeId> = d.children(n.id).filter(|&c| d.is_html(c, "source")).collect();
        (src, sources)
    })?;
    if !object && src.is_none() && sources.is_empty() {
        with_state(vm, h, n, |s| s.network = NETWORK_EMPTY)?;
        return Ok(());
    }
    with_state(vm, h, n, |s| s.network = NETWORK_LOADING)?;
    queue_event(vm, h, n, "loadstart")?;
    if object {
        // No media provider object can be played here.
        queue_step(vm, h, n, generation, Step::Fail);
        return Ok(());
    }
    if let Some(src) = src {
        // Mode "attribute": an empty or unparsable URL fails, and so does any resource
        // (no format is supported).
        if !src.is_empty() {
            if let Some(url) = encoding_parse_url(h, n.doc, &src) {
                with_state(vm, h, n, |s| s.current_src = url.href().to_string())?;
                ask_policies(vm, h, n, &url)?;
            }
        }
        queue_step(vm, h, n, generation, Step::Fail);
        return Ok(());
    }
    try_sources(vm, h, n, generation)
}

/// The resource fetch algorithm's request (HTML §4.8.11.5) isn't made, as nothing could play what
/// it gets, but the page hears if its policies refuse it (CSP3 §6.1.11 media-src).
fn ask_policies(vm: &mut Vm, h: &Host, n: NodeRef, url: &bb_url::Url) -> JsResult<()> {
    let video = with_doc(vm, h, n.doc, |d| d.is_html(n.id, "video"))?;
    let request = crate::csp::Request::plain(url, if video { "video" } else { "audio" }, false);
    crate::violation::blocks_request(vm, h, url, &request);
    Ok(())
}

/// Mode "children": each `<source>` child not yet tried fails (an error event at it), then
/// the algorithm waits for another child.
fn try_sources(vm: &mut Vm, h: &Host, n: NodeRef, generation: u64) -> JsResult<()> {
    let sources: Vec<(NodeId, Option<String>)> = with_doc(vm, h, n.doc, |d| {
        d.children(n.id)
            .filter(|&c| d.is_html(c, "source"))
            .map(|c| (c, d.attr(c, "src").map(str::to_string)))
            .collect()
    })?;
    for (c, src) in sources {
        if with_state(vm, h, n, |s| s.tried.contains(&c))? {
            continue;
        }
        with_state(vm, h, n, |s| s.tried.push(c))?;
        if let Some(url) = src.filter(|s| !s.is_empty()).and_then(|s| encoding_parse_url(h, n.doc, &s)) {
            with_state(vm, h, n, |s| s.current_src = url.href().to_string())?;
            ask_policies(vm, h, n, &url)?;
        }
        queue_event(vm, h, n.with(c), "error")?;
    }
    queue_step(vm, h, n, generation, Step::Exhausted);
    Ok(())
}

/// "The dedicated media source failure steps" (HTML §4.8.11.5).
fn fail(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    let taken = with_state(vm, h, n, |s| {
        s.error = Some(MEDIA_ERR_SRC_NOT_SUPPORTED);
        s.error_obj = None;
        s.network = NETWORK_NO_SOURCE;
        std::mem::take(&mut s.pending_play)
    })?;
    let target = wrap(vm, h, n)?;
    crate::events::fire(vm, h, target, "error", false, false)?;
    for (_, reject) in taken {
        let e = crate::exception::make(vm, "NotSupportedError", "the media resource isn't supported");
        vm.call(&reject, Value::Undefined, vec![e])?;
    }
    Ok(())
}

/// Media elements and `<source>` children among `nodes` (and, with `descendants`, their
/// descendants) that were inserted: a media element with a `src` attribute and no load
/// yet loads (the parser sets the attribute as it makes the element), and a `<source>`
/// inserted into a media element without `src` starts or resumes resource selection
/// (HTML §4.8.11.5, §4.8.8).
pub(crate) fn inserted(vm: &mut Vm, h: &Host, doc: u32, nodes: &[NodeId], descendants: bool) {
    let found: Vec<(NodeId, bool)> = match with_doc(vm, h, doc, |d| {
        let mut out = Vec::new();
        for &n in nodes {
            let all = if descendants { d.descendants(n).collect::<Vec<_>>() } else { vec![n] };
            for x in all {
                if is_media(d, x) {
                    out.push((x, true));
                } else if d.is_html(x, "source") {
                    if let Some(p) = d.parent(x).filter(|&p| is_media(d, p) && d.attr(p, "src").is_none()) {
                        out.push((p, false));
                    }
                }
            }
        }
        out
    }) {
        Ok(v) => v,
        Err(_) => return,
    };
    for (id, media) in found {
        let n = NodeRef { doc, id };
        let r = (|| -> JsResult<()> {
            let fresh = !h.media.borrow().states.contains_key(&n);
            if media {
                let has_src = with_doc(vm, h, doc, |d| d.attr(id, "src").is_some())?;
                if fresh && has_src {
                    load(vm, h, n)?;
                }
                return Ok(());
            }
            let (network, waiting, generation) =
                with_state(vm, h, n, |s| (s.network, s.waiting, s.generation))?;
            if network == NETWORK_EMPTY {
                resource_selection(vm, h, n)?;
            } else if waiting {
                with_state(vm, h, n, |s| {
                    s.waiting = false;
                    s.network = NETWORK_LOADING;
                })?;
                try_sources(vm, h, n, generation)?;
            }
            Ok(())
        })();
        if let Err(e) = r {
            crate::events::report_exception(vm, e);
        }
    }
}

/// A `<source>` moved within the document (`moveBefore()`): past the others, it is after the
/// point resource selection has come to (HTML §4.8.11.5 step 9 "pointer"), so it is tried
/// (again).
pub(crate) fn source_moved(vm: &mut Vm, h: &Host, node: NodeRef) -> JsResult<()> {
    let media = with_doc(vm, h, node.doc, |d| {
        let mut after = std::iter::successors(d.next_sibling(node.id), |&n| d.next_sibling(n));
        let last = d.is_html(node.id, "source") && !after.any(|n| d.is_html(n, "source"));
        d.parent(node.id).filter(|&p| last && is_media(d, p))
    })?;
    if let Some(id) = media {
        with_state(vm, h, node.with(id), |s| s.tried.retain(|&t| t != node.id))?;
        inserted(vm, h, node.doc, &[node.id], false);
    }
    Ok(())
}

/// HTML §4.8.11.8: when a media element is removed from a document, after a stable state,
/// if it's still not in a document, the internal pause steps run.
pub(crate) fn removed(vm: &mut Vm, h: &Host, node: NodeRef) -> JsResult<()> {
    let media: Vec<NodeId> =
        with_doc(vm, h, node.doc, |d| d.descendants(node.id).filter(|&x| is_media(d, x)).collect())?;
    for id in media {
        let n = node.with(id);
        if h.media.borrow().states.get(&n).is_none_or(|s| s.paused) {
            continue;
        }
        let f = bb_js::vm::realm::native_with(
            vm,
            "",
            0,
            |vm, c| {
                let slots = crate::idl::callee_slots(vm, c.callee);
                let Some(Value::Number(p)) = slots.first() else { return Ok(Value::Undefined) };
                let n = NodeRef::unpack(*p as u64);
                let h = host(vm)?;
                if with_doc(vm, &h, n.doc, |d| d.is_connected(n.id))? {
                    return Ok(Value::Undefined);
                }
                internal_pause(vm, &h, n)?;
                Ok(Value::Undefined)
            },
            false,
            vec![Value::Number(n.pack() as f64)],
        );
        vm.enqueue_microtask(Value::Object(f));
    }
    Ok(())
}

/// HTML §4.8.11.8 "internal pause steps".
fn internal_pause(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    let taken = with_state(vm, h, n, |s| {
        if s.paused {
            None
        } else {
            s.paused = true;
            Some(std::mem::take(&mut s.pending_play))
        }
    })?;
    if let Some(taken) = taken {
        queue_event(vm, h, n, "timeupdate")?;
        queue_event(vm, h, n, "pause")?;
        queue_reject(vm, h, taken, "AbortError");
    }
    Ok(())
}

/// A media element's `src` attribute was set or changed (HTML §4.8.11.2).
pub(crate) fn src_changed(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    let set = with_doc(vm, h, n.doc, |d| is_media(d, n.id) && d.attr(n.id, "src").is_some())?;
    if set {
        load(vm, h, n)?;
    }
    Ok(())
}

// ---- the interface ----

/// A WebIDL `double` (restricted: non-finite values are a TypeError).
fn restricted_double(vm: &mut Vm, v: &Value) -> JsResult<f64> {
    let d = vm.to_number(v)?;
    if !d.is_finite() {
        return vm.type_error("the value must be a finite number");
    }
    Ok(d)
}

fn time_ranges(vm: &mut Vm, h: &Host, ranges: &[(f64, f64)]) -> Value {
    let o = vm.new_host_object(Some(h.proto(C::TimeRanges)), C::TimeRanges as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = ranges.iter().flat_map(|&(a, b)| [Value::Number(a), Value::Number(b)]).collect();
    }
    Value::Object(o)
}

fn track_list(vm: &mut Vm, h: &Host, n: NodeRef, video: bool) -> JsResult<Value> {
    let existing = with_state(vm, h, n, |s| if video { s.video_tracks } else { s.audio_tracks })?;
    if let Some(o) = existing {
        return Ok(Value::Object(o));
    }
    let class = if video { C::VideoTrackList } else { C::AudioTrackList };
    let o = vm.new_host_object(Some(h.proto(class)), class as u32, n.pack(), false);
    with_state(vm, h, n, |s| {
        if video {
            s.video_tracks = Some(o);
        } else {
            s.audio_tracks = Some(o);
        }
    })?;
    Ok(Value::Object(o))
}

const NETWORK_STATES: &[(&str, f64)] =
    &[("NETWORK_EMPTY", 0.0), ("NETWORK_IDLE", 1.0), ("NETWORK_LOADING", 2.0), ("NETWORK_NO_SOURCE", 3.0)];
const READY_STATES: &[(&str, f64)] = &[
    ("HAVE_NOTHING", 0.0),
    ("HAVE_METADATA", 1.0),
    ("HAVE_CURRENT_DATA", 2.0),
    ("HAVE_FUTURE_DATA", 3.0),
    ("HAVE_ENOUGH_DATA", 4.0),
];

fn num_getter(vm: &mut Vm, c: NativeCall, f: fn(&MediaState) -> f64) -> R {
    let (h, n) = this_media(vm, &c)?;
    Ok(Value::Number(with_state(vm, &h, n, |s| f(s))?))
}

fn bool_getter(vm: &mut Vm, c: NativeCall, f: fn(&MediaState) -> bool) -> R {
    let (h, n) = this_media(vm, &c)?;
    Ok(Value::Bool(with_state(vm, &h, n, |s| f(s))?))
}

/// HTMLMediaElement (HTML §4.8.11).
pub fn setup_media_element(vm: &mut Vm, proto: ObjRef, ctor: ObjRef) {
    for &(name, v) in NETWORK_STATES.iter().chain(READY_STATES) {
        constant(vm, proto, name, Value::Number(v));
        constant(vm, ctor, name, Value::Number(v));
    }
    attr(
        vm,
        proto,
        "error",
        |vm, c| {
            let (h, n) = this_media(vm, &c)?;
            let (code, existing) = with_state(vm, &h, n, |s| (s.error, s.error_obj))?;
            let Some(code) = code else { return Ok(Value::Null) };
            if let Some(o) = existing {
                return Ok(Value::Object(o));
            }
            let o = vm.new_host_object(Some(h.proto(C::MediaError)), C::MediaError as u32, 0, false);
            if let Some(ho) = vm.host_obj_mut(o) {
                ho.slots = vec![Value::Number(code as f64)];
            }
            with_state(vm, &h, n, |s| s.error_obj = Some(o))?;
            Ok(Value::Object(o))
        },
        None,
    );
    attr(
        vm,
        proto,
        "currentSrc",
        |vm, c| {
            let (h, n) = this_media(vm, &c)?;
            Ok(js(&with_state(vm, &h, n, |s| s.current_src.clone())?))
        },
        None,
    );
    attr(
        vm,
        proto,
        "srcObject",
        |vm, c| {
            let (h, n) = this_media(vm, &c)?;
            with_state(vm, &h, n, |s| s.src_object.clone())
        },
        Some(|vm, c| {
            // (MediaStream or MediaSource or Blob)?: only Blob exists here.
            let v = match c.arg(0) {
                Value::Undefined | Value::Null => Value::Null,
                v if vm.host_data(&v).is_some_and(|(cl, _)| crate::class::implements(cl, C::Blob)) => v,
                _ => return vm.type_error("srcObject must be a MediaStream, MediaSource or Blob"),
            };
            let (h, n) = this_media(vm, &c)?;
            with_state(vm, &h, n, |s| s.src_object = v)?;
            load(vm, &h, n)?;
            Ok(Value::Undefined)
        }),
    );
    attr(vm, proto, "networkState", |vm, c| num_getter(vm, c, |s| s.network as f64), None);
    attr(vm, proto, "readyState", |vm, c| num_getter(vm, c, |s| s.ready as f64), None);
    attr(vm, proto, "seeking", |vm, c| bool_getter(vm, c, |_| false), None);
    attr(vm, proto, "ended", |vm, c| bool_getter(vm, c, |_| false), None);
    attr(vm, proto, "paused", |vm, c| bool_getter(vm, c, |s| s.paused), None);
    // No media timeline: the duration is unknown.
    attr(vm, proto, "duration", |vm, c| num_getter(vm, c, |_| f64::NAN), None);
    attr(
        vm,
        proto,
        "currentTime",
        |vm, c| num_getter(vm, c, |s| s.start),
        Some(|vm, c| {
            let t = restricted_double(vm, &c.arg(0))?;
            let (h, n) = this_media(vm, &c)?;
            // With readyState HAVE_NOTHING the value is the default playback start position.
            with_state(vm, &h, n, |s| s.start = t)?;
            Ok(Value::Undefined)
        }),
    );
    for (name, video) in [("audioTracks", false), ("videoTracks", true)] {
        let f: bb_js::vm::heap::NativeFn =
            if video { |vm, c| track(vm, c, true) } else { |vm, c| track(vm, c, false) };
        attr(vm, proto, name, f, None);
    }
    fn track(vm: &mut Vm, c: NativeCall, video: bool) -> R {
        let (h, n) = this_media(vm, &c)?;
        track_list(vm, &h, n, video)
    }
    for name in ["buffered", "played", "seekable"] {
        attr(
            vm,
            proto,
            name,
            |vm, c| {
                let (h, _) = this_media(vm, &c)?;
                Ok(time_ranges(vm, &h, &[]))
            },
            None,
        );
    }
    attr(
        vm,
        proto,
        "volume",
        |vm, c| num_getter(vm, c, |s| s.volume),
        Some(|vm, c| {
            let v = restricted_double(vm, &c.arg(0))?;
            if !(0.0..=1.0).contains(&v) {
                return throw(vm, "IndexSizeError", "the volume must be between 0 and 1");
            }
            let (h, n) = this_media(vm, &c)?;
            if with_state(vm, &h, n, |s| std::mem::replace(&mut s.volume, v) != v)? {
                queue_event(vm, &h, n, "volumechange")?;
            }
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "muted",
        |vm, c| bool_getter(vm, c, |s| s.muted),
        Some(|vm, c| {
            let v = vm.to_boolean(&c.arg(0));
            let (h, n) = this_media(vm, &c)?;
            if with_state(vm, &h, n, |s| std::mem::replace(&mut s.muted, v) != v)? {
                queue_event(vm, &h, n, "volumechange")?;
            }
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "defaultPlaybackRate",
        |vm, c| num_getter(vm, c, |s| s.default_rate),
        Some(|vm, c| {
            let v = restricted_double(vm, &c.arg(0))?;
            let (h, n) = this_media(vm, &c)?;
            if with_state(vm, &h, n, |s| std::mem::replace(&mut s.default_rate, v) != v)? {
                queue_event(vm, &h, n, "ratechange")?;
            }
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "playbackRate",
        |vm, c| num_getter(vm, c, |s| s.rate),
        Some(|vm, c| {
            let v = restricted_double(vm, &c.arg(0))?;
            let (h, n) = this_media(vm, &c)?;
            if with_state(vm, &h, n, |s| std::mem::replace(&mut s.rate, v) != v)? {
                queue_event(vm, &h, n, "ratechange")?;
            }
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "preservesPitch",
        |vm, c| bool_getter(vm, c, |s| s.preserves_pitch),
        Some(|vm, c| {
            let v = vm.to_boolean(&c.arg(0));
            let (h, n) = this_media(vm, &c)?;
            with_state(vm, &h, n, |s| s.preserves_pitch = v)?;
            Ok(Value::Undefined)
        }),
    );
    op(vm, proto, "load", 0, |vm, c| {
        let (h, n) = this_media(vm, &c)?;
        load(vm, &h, n)?;
        Ok(Value::Undefined)
    });
    // No media type can be played yet.
    op(vm, proto, "canPlayType", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        rstr(vm, &c.arg(0))?;
        this_media(vm, &c)?;
        Ok(js(""))
    });
    op(vm, proto, "fastSeek", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let t = restricted_double(vm, &c.arg(0))?;
        let (h, n) = this_media(vm, &c)?;
        with_state(vm, &h, n, |s| s.start = t)?;
        Ok(Value::Undefined)
    });
    // HTML §4.8.11.6: no timeline offset, so an invalid Date.
    op(vm, proto, "getStartDate", 0, |vm, c| {
        this_media(vm, &c)?;
        let g = vm.realm.global;
        let date = vm.get(g, &PropKey::lit("Date"))?;
        let Value::Object(date) = date else { return Ok(Value::Undefined) };
        vm.construct(date, vec![Value::Number(f64::NAN)], None)
    });
    op(vm, proto, "play", 0, play);
    op(vm, proto, "pause", 0, |vm, c| {
        let (h, n) = this_media(vm, &c)?;
        // HTML §4.8.11.8: an empty element selects a resource first.
        if with_state(vm, &h, n, |s| s.network)? == NETWORK_EMPTY {
            resource_selection(vm, &h, n)?;
        }
        internal_pause(vm, &h, n)?;
        Ok(Value::Undefined)
    });
}

/// HTML §4.8.11.8 play().
fn play(vm: &mut Vm, c: NativeCall) -> R {
    if this_of(vm, &c.this, C::HTMLMediaElement).is_err() {
        return crate::idl::rejected_this(vm, "HTMLMediaElement");
    }
    let (h, n) = this_media(vm, &c)?;
    let p = vm.new_promise(None);
    let (resolve, reject) = vm.create_resolving_functions(p);
    if with_state(vm, &h, n, |s| s.error)? == Some(MEDIA_ERR_SRC_NOT_SUPPORTED) {
        let e = crate::exception::make(vm, "NotSupportedError", "the media resource isn't supported");
        vm.call(&reject, Value::Undefined, vec![e])?;
        return Ok(Value::Object(p));
    }
    with_state(vm, &h, n, |s| s.pending_play.push((resolve, reject)))?;
    // The internal play steps.
    if with_state(vm, &h, n, |s| s.network)? == NETWORK_EMPTY {
        resource_selection(vm, &h, n)?;
    }
    let was_paused = with_state(vm, &h, n, |s| std::mem::replace(&mut s.paused, false))?;
    if was_paused {
        queue_event(vm, &h, n, "play")?;
        // readyState is HAVE_NOTHING: playback waits for data.
        queue_event(vm, &h, n, "waiting")?;
    }
    Ok(Value::Object(p))
}

/// MediaError (HTML §4.8.11.1).
/// HTMLVideoElement's videoWidth and videoHeight (HTML §4.8.9): 0 while readyState is
/// HAVE_NOTHING, which it stays without a decoder; else the video's intrinsic size.
pub fn setup_video(vm: &mut Vm, proto: ObjRef) {
    fn size(vm: &mut Vm, c: NativeCall) -> R {
        this_node(vm, &c.this, C::HTMLVideoElement)?;
        Ok(Value::Number(0.0))
    }
    attr(vm, proto, "videoWidth", size, None);
    attr(vm, proto, "videoHeight", size, None);
}

pub fn setup_media_error(vm: &mut Vm, proto: ObjRef, ctor: ObjRef) {
    for (name, v) in [
        ("MEDIA_ERR_ABORTED", 1.0),
        ("MEDIA_ERR_NETWORK", 2.0),
        ("MEDIA_ERR_DECODE", 3.0),
        ("MEDIA_ERR_SRC_NOT_SUPPORTED", 4.0),
    ] {
        constant(vm, proto, name, Value::Number(v));
        constant(vm, ctor, name, Value::Number(v));
    }
    attr(
        vm,
        proto,
        "code",
        |vm, c| {
            this_of(vm, &c.this, C::MediaError)?;
            let Value::Object(o) = c.this else { return Ok(Value::Number(0.0)) };
            Ok(vm.host_obj(o).and_then(|h| h.slots.first().cloned()).unwrap_or(Value::Number(0.0)))
        },
        None,
    );
    attr(
        vm,
        proto,
        "message",
        |vm, c| {
            this_of(vm, &c.this, C::MediaError)?;
            Ok(js(""))
        },
        None,
    );
}

/// TimeRanges (HTML §4.8.11.11).
pub fn setup_time_ranges(vm: &mut Vm, proto: ObjRef) {
    fn ranges(vm: &mut Vm, c: &NativeCall) -> JsResult<Vec<f64>> {
        this_of(vm, &c.this, C::TimeRanges)?;
        let Value::Object(o) = c.this else { return Ok(Vec::new()) };
        Ok(vm
            .host_obj(o)
            .map(|h| {
                h.slots
                    .iter()
                    .filter_map(|v| if let Value::Number(n) = v { Some(*n) } else { None })
                    .collect()
            })
            .unwrap_or_default())
    }
    attr(
        vm,
        proto,
        "length",
        |vm, c| {
            let r = ranges(vm, &c)?;
            Ok(Value::Number((r.len() / 2) as f64))
        },
        None,
    );
    fn edge(vm: &mut Vm, c: NativeCall, end: bool) -> R {
        crate::idl::require(vm, &c, 1)?;
        let i = to_ulong(vm, &c.arg(0))? as usize;
        let r = ranges(vm, &c)?;
        match r.get(i * 2 + end as usize) {
            Some(&t) => Ok(Value::Number(t)),
            None => throw(vm, "IndexSizeError", "there's no range at that index"),
        }
    }
    op(vm, proto, "start", 1, |vm, c| edge(vm, c, false));
    op(vm, proto, "end", 1, |vm, c| edge(vm, c, true));
}

/// AudioTrackList and VideoTrackList (HTML §4.8.11.10.1): no tracks without media.
pub fn setup_track_list(vm: &mut Vm, proto: ObjRef, video: bool) {
    fn this(vm: &mut Vm, c: &NativeCall) -> JsResult<()> {
        match vm.host_data(&c.this) {
            Some((k, _)) if k == C::AudioTrackList as u32 || k == C::VideoTrackList as u32 => Ok(()),
            _ => vm.type_error("Illegal invocation: not a track list"),
        }
    }
    let length: bb_js::vm::heap::NativeFn = |vm, c| {
        this(vm, &c)?;
        Ok(Value::Number(0.0))
    };
    attr(vm, proto, "length", length, None);
    op(vm, proto, "getTrackById", 1, |vm, c| {
        this(vm, &c)?;
        crate::idl::require(vm, &c, 1)?;
        rstr(vm, &c.arg(0))?;
        Ok(Value::Null)
    });
    if video {
        let selected: bb_js::vm::heap::NativeFn = |vm, c| {
            this(vm, &c)?;
            Ok(Value::Number(-1.0))
        };
        attr(vm, proto, "selectedIndex", selected, None);
    }
    crate::events::setup_named_handlers(vm, proto, &["onchange", "onaddtrack", "onremovetrack"]);
}
