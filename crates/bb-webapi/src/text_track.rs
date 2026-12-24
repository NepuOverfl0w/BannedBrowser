//! Timed text tracks (HTML §4.8.11.11): TextTrackList, TextTrack, TextTrackCueList,
//! TextTrackCue and VTTCue and VTTRegion (WebVTT §8), `addTextTrack()` and the tracks of
//! `<track>` elements.
//!
//! Tracks and cues live in an arena in the node store (`Nodes::text_tracks`); their
//! objects are host objects whose payload is the arena index. There is no media timeline,
//! so no cue is ever active.

use std::collections::HashMap;

use bb_dom::NodeId;
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::exception::throw;
use crate::host::*;
use crate::idl::{attr, constant, op};

type R = JsResult<Value>;

const KINDS: &[&str] = &["subtitles", "captions", "descriptions", "chapters", "metadata"];

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Disabled,
    Hidden,
    Showing,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Mode::Disabled => "disabled",
            Mode::Hidden => "hidden",
            Mode::Showing => "showing",
        }
    }
}

/// A text track (HTML §4.8.11.11.1).
pub struct Track {
    /// For a track made by addTextTrack(): its kind, label and language.
    kind: String,
    label: String,
    language: String,
    mode: Mode,
    /// Its cues, in text track cue order.
    cues: Vec<u64>,
    /// The media element whose list of text tracks it's in (addTextTrack()).
    media: Option<NodeRef>,
    /// The `<track>` element it's the track of.
    element: Option<NodeRef>,
    obj: Option<ObjRef>,
    cue_list: Option<ObjRef>,
    active_list: Option<ObjRef>,
    /// The text track readiness state (HTML §4.8.11.11.1): 0 not loaded, 1 loading,
    /// 2 loaded, 3 failed to load.
    readiness: u8,
    /// Bumped by each run of the track's loading: older runs' responses do nothing.
    generation: u64,
}

/// A VTTCue (WebVTT §8.2).
pub struct Cue {
    pub track: Option<u64>,
    pub id: String,
    pub start: f64,
    pub end: f64,
    pub pause_on_exit: bool,
    pub text: String,
    pub vertical: &'static str,
    pub snap_to_lines: bool,
    /// None is "auto".
    pub line: Option<f64>,
    pub line_align: &'static str,
    pub position: Option<f64>,
    pub position_align: &'static str,
    pub size: f64,
    pub align: &'static str,
    pub region: Option<ObjRef>,
    /// The order it was added to its track in.
    order: u64,
    pub obj: Option<ObjRef>,
}

impl Cue {
    pub fn new(start: f64, end: f64, text: String) -> Cue {
        Cue {
            track: None,
            id: String::new(),
            start,
            end,
            pause_on_exit: false,
            text,
            vertical: "",
            snap_to_lines: true,
            line: None,
            line_align: "start",
            position: None,
            position_align: "auto",
            size: 100.0,
            align: "center",
            region: None,
            order: 0,
            obj: None,
        }
    }
}

/// The text tracks and cues of a page.
#[derive(Default)]
pub struct TextTracks {
    tracks: Vec<Track>,
    pub cues: Vec<Cue>,
    /// The `<track>` elements' tracks.
    by_element: HashMap<NodeRef, u64>,
    /// Each media element's TextTrackList.
    lists: HashMap<NodeRef, ObjRef>,
    /// Tracks made by addTextTrack(), by media element, in order.
    added: HashMap<NodeRef, Vec<u64>>,
    next_order: u64,
}

impl TextTracks {
    pub(crate) fn trace(&self, out: &mut Vec<ObjRef>) {
        for t in &self.tracks {
            out.extend(t.obj);
            out.extend(t.cue_list);
            out.extend(t.active_list);
        }
        for c in &self.cues {
            out.extend(c.obj);
            out.extend(c.region);
        }
        out.extend(self.lists.values().copied());
    }

    fn new_track(&mut self, t: Track) -> u64 {
        self.tracks.push(t);
        self.tracks.len() as u64 - 1
    }

    /// Put cue `c` in track `t`'s list, in text track cue order (HTML §4.8.11.11.1: by start
    /// time, then by end time descending, then by the order they were added).
    fn insert_cue(&mut self, t: u64, c: u64) {
        self.next_order += 1;
        self.cues[c as usize].order = self.next_order;
        self.cues[c as usize].track = Some(t);
        self.tracks[t as usize].cues.push(c);
        self.sort(t);
    }

    fn sort(&mut self, t: u64) {
        let mut list = std::mem::take(&mut self.tracks[t as usize].cues);
        list.sort_by(|&a, &b| {
            let (a, b) = (&self.cues[a as usize], &self.cues[b as usize]);
            a.start
                .partial_cmp(&b.start)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(b.end.partial_cmp(&a.end).unwrap_or(std::cmp::Ordering::Equal))
                .then(a.order.cmp(&b.order))
        });
        self.tracks[t as usize].cues = list;
    }
}

// ---- objects ----

fn track_value(vm: &mut Vm, h: &Host, t: u64) -> Value {
    if let Some(o) = h.text_tracks.borrow().tracks[t as usize].obj {
        return Value::Object(o);
    }
    let o = vm.new_host_object(Some(h.proto(C::TextTrack)), C::TextTrack as u32, t, false);
    h.text_tracks.borrow_mut().tracks[t as usize].obj = Some(o);
    Value::Object(o)
}

pub(crate) fn cue_value(vm: &mut Vm, h: &Host, c: u64) -> Value {
    if let Some(o) = h.text_tracks.borrow().cues[c as usize].obj {
        return Value::Object(o);
    }
    let o = vm.new_host_object(Some(h.proto(C::VTTCue)), C::VTTCue as u32, c, false);
    h.text_tracks.borrow_mut().cues[c as usize].obj = Some(o);
    Value::Object(o)
}

/// The kind of a `<track>` element's track (HTML §4.8.8: missing is subtitles, invalid is
/// metadata).
fn element_kind(d: &bb_dom::Document, n: NodeId) -> String {
    match d.attr(n, "kind") {
        None => "subtitles".into(),
        Some(k) => {
            let k = k.to_ascii_lowercase();
            if KINDS.contains(&k.as_str()) {
                k
            } else {
                "metadata".into()
            }
        }
    }
}

/// The text track of `<track>` element `n`, made the first time (HTML §4.8.8: its mode
/// starts disabled).
pub(crate) fn element_track(h: &Host, n: NodeRef) -> u64 {
    if let Some(&t) = h.text_tracks.borrow().by_element.get(&n) {
        return t;
    }
    let mut tt = h.text_tracks.borrow_mut();
    let t = tt.new_track(Track {
        kind: String::new(),
        label: String::new(),
        language: String::new(),
        mode: Mode::Disabled,
        cues: Vec::new(),
        media: None,
        element: Some(n),
        obj: None,
        cue_list: None,
        active_list: None,
        readiness: 0,
        generation: 0,
    });
    tt.by_element.insert(n, t);
    t
}

/// A media element's list of text tracks: its `<track>` children's tracks, then those
/// addTextTrack() made (HTML §4.8.11.11.1).
fn media_tracks(vm: &mut Vm, h: &Host, media: NodeRef) -> JsResult<Vec<u64>> {
    let kids: Vec<NodeId> =
        with_doc(vm, h, media.doc, |d| d.children(media.id).filter(|&c| d.is_html(c, "track")).collect())?;
    let mut out: Vec<u64> = kids.into_iter().map(|c| element_track(h, media.with(c))).collect();
    out.extend(h.text_tracks.borrow().added.get(&media).cloned().unwrap_or_default());
    Ok(out)
}

fn list_value(vm: &mut Vm, h: &Host, media: NodeRef) -> Value {
    if let Some(&o) = h.text_tracks.borrow().lists.get(&media) {
        return Value::Object(o);
    }
    let o = vm.new_host_object(Some(h.proto(C::TextTrackList)), C::TextTrackList as u32, media.pack(), true);
    h.text_tracks.borrow_mut().lists.insert(media, o);
    Value::Object(o)
}

/// The media element whose list `t` is in.
fn track_media(vm: &mut Vm, h: &Host, t: u64) -> JsResult<Option<NodeRef>> {
    let (media, element) = {
        let tt = h.text_tracks.borrow();
        let tr = &tt.tracks[t as usize];
        (tr.media, tr.element)
    };
    if media.is_some() {
        return Ok(media);
    }
    let Some(e) = element else { return Ok(None) };
    with_doc(vm, h, e.doc, |d| {
        d.parent(e.id).filter(|&p| d.is_html(p, "audio") || d.is_html(p, "video")).map(|p| e.with(p))
    })
}

/// Queue a TrackEvent named `ty` at `media`'s TextTrackList for track `t`.
fn queue_track_event(vm: &mut Vm, h: &Host, media: NodeRef, t: u64, ty: &str) {
    let list = list_value(vm, h, media);
    let track = track_value(vm, h, t);
    let f = bb_js::vm::realm::native_with(
        vm,
        "",
        0,
        |vm, c| {
            let slots = crate::idl::callee_slots(vm, c.callee);
            let (Some(list), Some(track), Some(ty)) = (slots.first(), slots.get(1), slots.get(2)) else {
                return Ok(Value::Undefined);
            };
            let ty = rstr(vm, ty)?;
            let h = host(vm)?;
            let e = crate::events::trusted_event(vm, &h, C::TrackEvent, &ty, false, false);
            crate::events::set_field(vm, e, "track", track.clone());
            crate::events::dispatch(vm, &h, e, list.clone())?;
            Ok(Value::Undefined)
        },
        false,
        vec![list, track, js(ty)],
    );
    h.tasks.borrow_mut().push_back(Task::Call(Value::Object(f), Value::Undefined, Vec::new()));
}

/// Set track `t`'s mode; a change queues `change` at its media element's TextTrackList
/// (HTML §4.8.11.11.1).
fn set_mode(vm: &mut Vm, h: &Host, t: u64, mode: Mode) -> JsResult<()> {
    let old = std::mem::replace(&mut h.text_tracks.borrow_mut().tracks[t as usize].mode, mode);
    if old == mode {
        return Ok(());
    }
    if let Some(media) = track_media(vm, h, t)? {
        let list = list_value(vm, h, media);
        h.tasks.borrow_mut().push_back(Task::Event(list, "change".into(), false, false));
    }
    // A `<track>` element's track starts loading once it's hidden or showing.
    if mode != Mode::Disabled {
        start_loading(vm, h, t)?;
    }
    Ok(())
}

// ---- loading (HTML §4.8.11.11.2 "start the track processing model") ----

/// Start loading `<track>` element track `t` if it hasn't been: its WebVTT file is fetched
/// (a CORS request when the media element has a crossorigin attribute).
fn start_loading(vm: &mut Vm, h: &Host, t: u64) -> JsResult<()> {
    let (element, readiness) = {
        let tt = h.text_tracks.borrow();
        (tt.tracks[t as usize].element, tt.tracks[t as usize].readiness)
    };
    let Some(n) = element else { return Ok(()) };
    if readiness != 0 || track_media(vm, h, t)?.is_none() {
        return Ok(());
    }
    let generation = {
        let mut tt = h.text_tracks.borrow_mut();
        let tr = &mut tt.tracks[t as usize];
        tr.readiness = 1;
        tr.generation += 1;
        tr.generation
    };
    let (src, cors) = with_doc(vm, h, n.doc, |d| {
        let cors = d.parent(n.id).and_then(|p| d.attr(p, "crossorigin")).map(|v| {
            if v.eq_ignore_ascii_case("use-credentials") {
                "include"
            } else {
                "same-origin"
            }
        });
        (d.attr(n.id, "src").unwrap_or("").to_string(), cors)
    })?;
    let url = (!src.is_empty()).then(|| encoding_parse_url(h, n.doc, &src)).flatten();
    match url {
        Some(url) => {
            crate::net::start_track(vm, h, url, cors, n, generation);
        }
        // An empty or invalid URL fails, in a task.
        None => {
            let f = bb_js::vm::realm::native_with(
                vm,
                "",
                0,
                |vm, c| {
                    let slots = crate::idl::callee_slots(vm, c.callee);
                    let (Some(Value::Number(n)), Some(Value::Number(g))) = (slots.first(), slots.get(1))
                    else {
                        return Ok(Value::Undefined);
                    };
                    let h = host(vm)?;
                    fetched(vm, &h, NodeRef::unpack(*n as u64), *g as u64, Err("no URL".into()))?;
                    Ok(Value::Undefined)
                },
                false,
                vec![Value::Number(n.pack() as f64), Value::Number(generation as f64)],
            );
            h.tasks.borrow_mut().push_back(Task::Call(Value::Object(f), Value::Undefined, Vec::new()));
        }
    }
    Ok(())
}

/// Track element `n`'s WebVTT file arrived (or failed) for run `generation`: its cues are
/// the file's, then `load` fires (or `error`, for a network error, an error status or a
/// file that isn't WebVTT).
pub(crate) fn fetched(
    vm: &mut Vm,
    h: &Host,
    n: NodeRef,
    generation: u64,
    result: Result<crate::net::HttpResponse, String>,
) -> JsResult<()> {
    let Some(t) = h.text_tracks.borrow().by_element.get(&n).copied() else { return Ok(()) };
    if h.text_tracks.borrow().tracks[t as usize].generation != generation {
        return Ok(());
    }
    let cues = match result {
        Ok(r) if (200..300).contains(&r.status) && r.body_error.is_none() => crate::webvtt::parse(&r.body),
        _ => None,
    };
    let ok = cues.is_some();
    {
        let mut tt = h.text_tracks.borrow_mut();
        for p in cues.unwrap_or_default() {
            let mut c = Cue::new(p.start, p.end, p.text);
            c.id = p.id;
            c.vertical = p.vertical;
            c.snap_to_lines = p.snap_to_lines;
            c.line = p.line;
            c.line_align = p.line_align;
            c.position = p.position;
            c.position_align = p.position_align;
            c.size = p.size;
            c.align = p.align;
            tt.cues.push(c);
            let id = tt.cues.len() as u64 - 1;
            tt.insert_cue(t, id);
        }
        tt.tracks[t as usize].readiness = if ok { 2 } else { 3 };
    }
    let target = wrap(vm, h, n)?;
    crate::events::fire(vm, h, target, if ok { "load" } else { "error" }, false, false)?;
    Ok(())
}

/// A `<track>` element's src changed: its track is not loaded again, without cues, and
/// loads anew if it's hidden or showing (HTML §4.8.8).
pub(crate) fn src_changed(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    if !with_doc(vm, h, n.doc, |d| d.is_html(n.id, "track"))? {
        return Ok(());
    }
    let Some(t) = h.text_tracks.borrow().by_element.get(&n).copied() else { return Ok(()) };
    let mode = {
        let mut tt = h.text_tracks.borrow_mut();
        let cues = std::mem::take(&mut tt.tracks[t as usize].cues);
        for c in cues {
            tt.cues[c as usize].track = None;
        }
        let tr = &mut tt.tracks[t as usize];
        tr.readiness = 0;
        tr.generation += 1;
        tr.mode
    };
    if mode != Mode::Disabled {
        start_loading(vm, h, t)?;
    }
    Ok(())
}

// ---- hooks ----

/// `<track>` elements among the inserted nodes join their media element's list
/// (`addtrack`), and the media element's text tracks are selected (HTML §4.8.8,
/// §4.8.11.11.3).
pub(crate) fn inserted(vm: &mut Vm, h: &Host, doc: u32, nodes: &[NodeId], descendants: bool) -> JsResult<()> {
    let tracks: Vec<(NodeId, NodeId)> = with_doc(vm, h, doc, |d| {
        let mut out = Vec::new();
        for &n in nodes {
            let all: Vec<NodeId> = if descendants { d.descendants(n).collect() } else { vec![n] };
            for x in all {
                if d.is_html(x, "track") {
                    if let Some(p) = d.parent(x).filter(|&p| d.is_html(p, "audio") || d.is_html(p, "video")) {
                        out.push((x, p));
                    }
                }
            }
        }
        out
    })?;
    for (track, media) in tracks {
        let t = element_track(h, NodeRef { doc, id: track });
        queue_track_event(vm, h, NodeRef { doc, id: media }, t, "addtrack");
        select_tracks(vm, h, NodeRef { doc, id: media })?;
        // A track already hidden or showing loads now it has a media element.
        if h.text_tracks.borrow().tracks[t as usize].mode != Mode::Disabled {
            start_loading(vm, h, t)?;
        }
    }
    Ok(())
}

/// A `<track>` element left its media element `parent`: its track leaves the media
/// element's list (`removetrack`, HTML §4.8.8).
pub(crate) fn removed(vm: &mut Vm, h: &Host, parent: NodeRef, node: NodeRef) -> JsResult<()> {
    let is = with_doc(vm, h, node.doc, |d| {
        d.is_html(node.id, "track") && (d.is_html(parent.id, "audio") || d.is_html(parent.id, "video"))
    })?;
    if !is {
        return Ok(());
    }
    let t = element_track(h, node);
    queue_track_event(vm, h, parent, t, "removetrack");
    Ok(())
}

/// HTML §4.8.11.11.3 "honor user preferences for automatic text track selection": with no
/// user preferences, the first disabled track of each set with a `default` attribute
/// shows (metadata ones are hidden).
fn select_tracks(vm: &mut Vm, h: &Host, media: NodeRef) -> JsResult<()> {
    let tracks = media_tracks(vm, h, media)?;
    let mut info = Vec::new();
    for t in tracks {
        let (element, mode) = {
            let tt = h.text_tracks.borrow();
            (tt.tracks[t as usize].element, tt.tracks[t as usize].mode)
        };
        let Some(e) = element else { continue };
        let (kind, default) =
            with_doc(vm, h, e.doc, |d| (element_kind(d, e.id), d.attr(e.id, "default").is_some()))?;
        info.push((t, kind, default, mode));
    }
    for set in [&["subtitles", "captions"][..], &["descriptions"], &["chapters"]] {
        let members: Vec<&(u64, String, bool, Mode)> =
            info.iter().filter(|i| set.contains(&i.1.as_str())).collect();
        if members.iter().any(|i| i.3 == Mode::Showing) {
            continue;
        }
        if let Some(i) = members.iter().find(|i| i.2 && i.3 == Mode::Disabled) {
            set_mode(vm, h, i.0, Mode::Showing)?;
        }
    }
    for i in info.iter().filter(|i| i.1 == "metadata" && i.2 && i.3 == Mode::Disabled) {
        set_mode(vm, h, i.0, Mode::Hidden)?;
    }
    Ok(())
}

// ---- HTMLMediaElement additions ----

/// `textTracks` and `addTextTrack()` on HTMLMediaElement.
pub fn setup_media(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "textTracks",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::HTMLMediaElement)?;
            Ok(list_value(vm, &h, n))
        },
        None,
    );
    // HTML §4.8.11.11.4 addTextTrack(kind, label, language).
    op(vm, proto, "addTextTrack", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let kind = rstr(vm, &c.arg(0))?;
        if !KINDS.contains(&kind.as_str()) {
            return vm.type_error(&format!("'{kind}' is not a TextTrackKind"));
        }
        let label = match c.arg(1) {
            Value::Undefined => String::new(),
            v => rstr(vm, &v)?,
        };
        let language = match c.arg(2) {
            Value::Undefined => String::new(),
            v => rstr(vm, &v)?,
        };
        let (h, n) = this_node(vm, &c.this, C::HTMLMediaElement)?;
        let t = {
            let mut tt = h.text_tracks.borrow_mut();
            let t = tt.new_track(Track {
                kind,
                label,
                language,
                mode: Mode::Hidden,
                cues: Vec::new(),
                media: Some(n),
                element: None,
                obj: None,
                cue_list: None,
                active_list: None,
                // HTML §4.8.11.11.4: addTextTrack()'s track is loaded.
                readiness: 2,
                generation: 0,
            });
            tt.added.entry(n).or_default().push(t);
            t
        };
        queue_track_event(vm, &h, n, t, "addtrack");
        Ok(track_value(vm, &h, t))
    });
}

/// HTMLTrackElement's readyState and track (HTML §4.8.8).
pub fn setup_track_element(vm: &mut Vm, proto: ObjRef, ctor: ObjRef) {
    for (name, v) in [("NONE", 0.0), ("LOADING", 1.0), ("LOADED", 2.0), ("ERROR", 3.0)] {
        constant(vm, proto, name, Value::Number(v));
        constant(vm, ctor, name, Value::Number(v));
    }
    attr(
        vm,
        proto,
        "readyState",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::HTMLTrackElement)?;
            let t = element_track(&h, n);
            let readiness = h.text_tracks.borrow().tracks[t as usize].readiness;
            Ok(Value::Number(readiness as f64))
        },
        None,
    );
    attr(
        vm,
        proto,
        "track",
        |vm, c| {
            let (h, n) = this_node(vm, &c.this, C::HTMLTrackElement)?;
            let t = element_track(&h, n);
            Ok(track_value(vm, &h, t))
        },
        None,
    );
}

// ---- TextTrackList ----

fn list_media(vm: &mut Vm, c: &NativeCall) -> JsResult<(std::rc::Rc<Host>, NodeRef)> {
    let (_, id) = this_of(vm, &c.this, C::TextTrackList)?;
    Ok((host(vm)?, NodeRef::unpack(id)))
}

/// A TextTrackList's tracks (for its indexed properties).
pub(crate) fn list_items(vm: &mut Vm, id: u64) -> JsResult<Vec<Value>> {
    let h = host(vm)?;
    let ts = media_tracks(vm, &h, NodeRef::unpack(id))?;
    Ok(ts.into_iter().map(|t| track_value(vm, &h, t)).collect())
}

pub fn setup_track_list(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "length",
        |vm, c| {
            let (h, n) = list_media(vm, &c)?;
            Ok(Value::Number(media_tracks(vm, &h, n)?.len() as f64))
        },
        None,
    );
    op(vm, proto, "getTrackById", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let id = rstr(vm, &c.arg(0))?;
        let (h, n) = list_media(vm, &c)?;
        for t in media_tracks(vm, &h, n)? {
            if track_id(vm, &h, t)? == id {
                return Ok(track_value(vm, &h, t));
            }
        }
        Ok(Value::Null)
    });
    crate::events::setup_named_handlers(vm, proto, &["onchange", "onaddtrack", "onremovetrack"]);
}

// ---- TextTrack ----

fn this_track(vm: &mut Vm, c: &NativeCall) -> JsResult<(std::rc::Rc<Host>, u64)> {
    let (_, id) = this_of(vm, &c.this, C::TextTrack)?;
    Ok((host(vm)?, id))
}

/// A track's id: its `<track>` element's id attribute.
fn track_id(vm: &mut Vm, h: &Host, t: u64) -> JsResult<String> {
    let element = h.text_tracks.borrow().tracks[t as usize].element;
    match element {
        Some(e) => with_doc(vm, h, e.doc, |d| d.attr(e.id, "id").unwrap_or("").to_string()),
        None => Ok(String::new()),
    }
}

/// A track's kind, label or language: a `<track>` element's from its attributes.
fn track_field(vm: &mut Vm, c: NativeCall, which: u8) -> R {
    let (h, t) = this_track(vm, &c)?;
    let element = h.text_tracks.borrow().tracks[t as usize].element;
    let v = match element {
        Some(e) => with_doc(vm, &h, e.doc, |d| match which {
            0 => element_kind(d, e.id),
            1 => d.attr(e.id, "label").unwrap_or("").to_string(),
            _ => d.attr(e.id, "srclang").unwrap_or("").to_string(),
        })?,
        None => {
            let tt = h.text_tracks.borrow();
            let tr = &tt.tracks[t as usize];
            match which {
                0 => tr.kind.clone(),
                1 => tr.label.clone(),
                _ => tr.language.clone(),
            }
        }
    };
    Ok(js(&v))
}

pub fn setup_track(vm: &mut Vm, proto: ObjRef) {
    attr(vm, proto, "kind", |vm, c| track_field(vm, c, 0), None);
    attr(vm, proto, "label", |vm, c| track_field(vm, c, 1), None);
    attr(vm, proto, "language", |vm, c| track_field(vm, c, 2), None);
    attr(
        vm,
        proto,
        "id",
        |vm, c| {
            let (h, t) = this_track(vm, &c)?;
            Ok(js(&track_id(vm, &h, t)?))
        },
        None,
    );
    attr(
        vm,
        proto,
        "inBandMetadataTrackDispatchType",
        |vm, c| {
            this_track(vm, &c)?;
            Ok(js(""))
        },
        None,
    );
    attr(
        vm,
        proto,
        "mode",
        |vm, c| {
            let (h, t) = this_track(vm, &c)?;
            let m = h.text_tracks.borrow().tracks[t as usize].mode;
            Ok(js(m.name()))
        },
        // TextTrackMode: other values are ignored (WebIDL §3.2.18 for enumeration
        // attributes).
        Some(|vm, c| {
            this_track(vm, &c)?;
            let v = rstr(vm, &c.arg(0))?;
            let mode = match v.as_str() {
                "disabled" => Mode::Disabled,
                "hidden" => Mode::Hidden,
                "showing" => Mode::Showing,
                _ => return Ok(Value::Undefined),
            };
            let (h, t) = this_track(vm, &c)?;
            set_mode(vm, &h, t, mode)?;
            Ok(Value::Undefined)
        }),
    );
    // cues and activeCues are null while the track is disabled.
    fn cue_list(vm: &mut Vm, c: NativeCall, active: bool) -> R {
        let (h, t) = this_track(vm, &c)?;
        let (mode, existing) = {
            let tt = h.text_tracks.borrow();
            let tr = &tt.tracks[t as usize];
            (tr.mode, if active { tr.active_list } else { tr.cue_list })
        };
        if mode == Mode::Disabled {
            return Ok(Value::Null);
        }
        if let Some(o) = existing {
            return Ok(Value::Object(o));
        }
        // The payload: the track, with the top bit for the active cues.
        let id = t | if active { 1 << 63 } else { 0 };
        let o = vm.new_host_object(Some(h.proto(C::TextTrackCueList)), C::TextTrackCueList as u32, id, true);
        {
            let mut tt = h.text_tracks.borrow_mut();
            let tr = &mut tt.tracks[t as usize];
            if active {
                tr.active_list = Some(o);
            } else {
                tr.cue_list = Some(o);
            }
        }
        Ok(Value::Object(o))
    }
    attr(vm, proto, "cues", |vm, c| cue_list(vm, c, false), None);
    attr(vm, proto, "activeCues", |vm, c| cue_list(vm, c, true), None);
    // HTML §4.8.11.11.5 addCue(): the cue leaves any other track first.
    op(vm, proto, "addCue", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let cue = cue_of(vm, &c.arg(0))?;
        let (h, t) = this_track(vm, &c)?;
        let mut tt = h.text_tracks.borrow_mut();
        if let Some(old) = tt.cues[cue as usize].track {
            tt.tracks[old as usize].cues.retain(|&x| x != cue);
        }
        tt.insert_cue(t, cue);
        Ok(Value::Undefined)
    });
    op(vm, proto, "removeCue", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let cue = cue_of(vm, &c.arg(0))?;
        let (h, t) = this_track(vm, &c)?;
        let mut tt = h.text_tracks.borrow_mut();
        if tt.cues[cue as usize].track != Some(t) {
            drop(tt);
            return throw(vm, "NotFoundError", "the cue isn't in this track");
        }
        tt.tracks[t as usize].cues.retain(|&x| x != cue);
        tt.cues[cue as usize].track = None;
        Ok(Value::Undefined)
    });
    crate::events::setup_named_handlers(vm, proto, &["oncuechange"]);
}

fn cue_of(vm: &mut Vm, v: &Value) -> JsResult<u64> {
    match vm.host_data(v) {
        Some((c, id)) if crate::class::implements(c, C::TextTrackCue) => Ok(id),
        _ => vm.type_error("not a TextTrackCue"),
    }
}

// ---- TextTrackCueList ----

/// A TextTrackCueList's cues (no cue is active without a timeline).
pub(crate) fn cue_list_items(vm: &mut Vm, id: u64) -> JsResult<Vec<Value>> {
    if id & (1 << 63) != 0 {
        return Ok(Vec::new());
    }
    let h = host(vm)?;
    let cues = h.text_tracks.borrow().tracks.get(id as usize).map(|t| t.cues.clone()).unwrap_or_default();
    Ok(cues.into_iter().map(|c| cue_value(vm, &h, c)).collect())
}

pub fn setup_cue_list(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "length",
        |vm, c| {
            let (_, id) = this_of(vm, &c.this, C::TextTrackCueList)?;
            Ok(Value::Number(cue_list_items(vm, id)?.len() as f64))
        },
        None,
    );
    op(vm, proto, "getCueById", 1, |vm, c| {
        crate::idl::require(vm, &c, 1)?;
        let want = rstr(vm, &c.arg(0))?;
        let (_, id) = this_of(vm, &c.this, C::TextTrackCueList)?;
        // An empty id matches nothing.
        if want.is_empty() {
            return Ok(Value::Null);
        }
        for v in cue_list_items(vm, id)? {
            if let Some((_, c)) = vm.host_data(&v) {
                let h = host(vm)?;
                if h.text_tracks.borrow().cues[c as usize].id == want {
                    return Ok(v);
                }
            }
        }
        Ok(Value::Null)
    });
}

// ---- TextTrackCue and VTTCue ----

fn this_cue(vm: &mut Vm, c: &NativeCall) -> JsResult<(std::rc::Rc<Host>, u64)> {
    let (_, id) = this_of(vm, &c.this, C::TextTrackCue)?;
    Ok((host(vm)?, id))
}

fn restricted(vm: &mut Vm, v: &Value) -> JsResult<f64> {
    let d = vm.to_number(v)?;
    if !d.is_finite() {
        return vm.type_error("the value must be a finite number");
    }
    Ok(d)
}

/// An end time: an unrestricted double that can't be NaN or -Infinity (HTML §4.8.11.11.6).
fn end_time(vm: &mut Vm, v: &Value) -> JsResult<f64> {
    let d = vm.to_number(v)?;
    if d.is_nan() || d == f64::NEG_INFINITY {
        return vm.type_error("the end time must be a number or +Infinity");
    }
    Ok(d)
}

fn with_cue<T>(h: &Host, c: u64, f: impl FnOnce(&mut Cue) -> T) -> T {
    f(&mut h.text_tracks.borrow_mut().cues[c as usize])
}

/// Re-sort the track cue `c` is in (its times changed).
fn resort(h: &Host, c: u64) {
    let mut tt = h.text_tracks.borrow_mut();
    if let Some(t) = tt.cues[c as usize].track {
        tt.sort(t);
    }
}

pub fn setup_cue(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "track",
        |vm, c| {
            let (h, id) = this_cue(vm, &c)?;
            let t = with_cue(&h, id, |c| c.track);
            Ok(t.map_or(Value::Null, |t| track_value(vm, &h, t)))
        },
        None,
    );
    attr(
        vm,
        proto,
        "id",
        |vm, c| {
            let (h, id) = this_cue(vm, &c)?;
            Ok(js(&with_cue(&h, id, |c| c.id.clone())))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, id) = this_cue(vm, &c)?;
            with_cue(&h, id, |c| c.id = v);
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "startTime",
        |vm, c| {
            let (h, id) = this_cue(vm, &c)?;
            Ok(Value::Number(with_cue(&h, id, |c| c.start)))
        },
        Some(|vm, c| {
            let v = restricted(vm, &c.arg(0))?;
            let (h, id) = this_cue(vm, &c)?;
            with_cue(&h, id, |c| c.start = v);
            resort(&h, id);
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "endTime",
        |vm, c| {
            let (h, id) = this_cue(vm, &c)?;
            Ok(Value::Number(with_cue(&h, id, |c| c.end)))
        },
        Some(|vm, c| {
            let v = end_time(vm, &c.arg(0))?;
            let (h, id) = this_cue(vm, &c)?;
            with_cue(&h, id, |c| c.end = v);
            resort(&h, id);
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "pauseOnExit",
        |vm, c| {
            let (h, id) = this_cue(vm, &c)?;
            Ok(Value::Bool(with_cue(&h, id, |c| c.pause_on_exit)))
        },
        Some(|vm, c| {
            let v = vm.to_boolean(&c.arg(0));
            let (h, id) = this_cue(vm, &c)?;
            with_cue(&h, id, |c| c.pause_on_exit = v);
            Ok(Value::Undefined)
        }),
    );
    crate::events::setup_named_handlers(vm, proto, &["onenter", "onexit"]);
}

/// new VTTCue(startTime, endTime, text) (WebVTT §8.2.1).
pub fn vtt_cue_ctor(vm: &mut Vm, c: NativeCall) -> R {
    if c.new_target.is_none() {
        return vm.type_error("VTTCue requires 'new'");
    }
    crate::idl::require(vm, &c, 3)?;
    let start = restricted(vm, &c.arg(0))?;
    let end = end_time(vm, &c.arg(1))?;
    let text = rstr(vm, &c.arg(2))?;
    let h = host(vm)?;
    let id = {
        let mut tt = h.text_tracks.borrow_mut();
        tt.cues.push(Cue::new(start, end, text));
        tt.cues.len() as u64 - 1
    };
    Ok(cue_value(vm, &h, id))
}

/// One of a VTTCue's enumerated settings: `set` keeps only the listed keywords (WebIDL:
/// other values are ignored).
macro_rules! enum_setting {
    ($vm:ident, $proto:ident, $name:literal, $field:ident, [$($kw:literal),*]) => {
        attr(
            $vm,
            $proto,
            $name,
            |vm, c| {
                let (h, id) = this_cue(vm, &c)?;
                Ok(js(with_cue(&h, id, |c| c.$field)))
            },
            Some(|vm, c| {
                let v = rstr(vm, &c.arg(0))?;
                let (h, id) = this_cue(vm, &c)?;
                if let Some(kw) = [$($kw),*].into_iter().find(|k| *k == v) {
                    with_cue(&h, id, |c| c.$field = kw);
                }
                Ok(Value::Undefined)
            }),
        );
    };
}

/// WebVTT §6.5 "WebVTT cue text DOM construction rules": `nodes` as children of `parent`.
fn build_cue_dom(d: &mut bb_dom::Document, parent: NodeId, nodes: &[crate::webvtt::CueNode]) {
    use crate::webvtt::CueNode;
    for n in nodes {
        let child = match n {
            CueNode::Text(s) => d.create_text(s),
            CueNode::Timestamp(t) => {
                d.create_processing_instruction("timestamp", &crate::webvtt::serialize_timestamp(*t))
            }
            CueNode::Element { tag, classes, annotation, children } => {
                let name = match *tag {
                    "c" | "v" | "lang" => "span",
                    t => t,
                };
                let e = d.create_html_element(name);
                let class = classes.iter().filter(|c| !c.is_empty()).cloned().collect::<Vec<_>>().join(" ");
                if !class.is_empty() {
                    d.set_attr(e, "class", &class);
                }
                match *tag {
                    "v" => d.set_attr(e, "title", annotation),
                    "lang" => d.set_attr(e, "lang", annotation),
                    _ => {}
                }
                build_cue_dom(d, e, children);
                e
            }
        };
        d.append_child(parent, child);
    }
}

pub fn setup_vtt_cue(vm: &mut Vm, proto: ObjRef) {
    // getCueAsHTML(): a DocumentFragment in the media element's document (the window's for
    // a cue in no media element's track).
    op(vm, proto, "getCueAsHTML", 0, |vm, c| {
        let (h, id) = this_cue(vm, &c)?;
        let (text, track) = with_cue(&h, id, |c| (c.text.clone(), c.track));
        let doc = match track {
            Some(t) => track_media(vm, &h, t)?.map_or(h.main(), |m| m.doc),
            None => h.main(),
        };
        let nodes = crate::webvtt::parse_cue_text(&text);
        let frag = with_doc_mut(vm, &h, doc, |d| {
            let f = d.create_fragment();
            build_cue_dom(d, f, &nodes);
            f
        })?;
        wrap(vm, &h, NodeRef { doc, id: frag })
    });
    attr(
        vm,
        proto,
        "region",
        |vm, c| {
            let (h, id) = this_cue(vm, &c)?;
            Ok(with_cue(&h, id, |c| c.region).map_or(Value::Null, Value::Object))
        },
        Some(|vm, c| {
            let v = match c.arg(0) {
                Value::Null | Value::Undefined => None,
                Value::Object(o)
                    if vm.host_data(&Value::Object(o)).is_some_and(|(cl, _)| cl == C::VTTRegion as u32) =>
                {
                    Some(o)
                }
                _ => return vm.type_error("region must be a VTTRegion or null"),
            };
            let (h, id) = this_cue(vm, &c)?;
            with_cue(&h, id, |c| c.region = v);
            Ok(Value::Undefined)
        }),
    );
    enum_setting!(vm, proto, "vertical", vertical, ["", "rl", "lr"]);
    enum_setting!(vm, proto, "lineAlign", line_align, ["start", "center", "end"]);
    enum_setting!(vm, proto, "positionAlign", position_align, ["line-left", "center", "line-right", "auto"]);
    enum_setting!(vm, proto, "align", align, ["start", "center", "end", "left", "right"]);
    attr(
        vm,
        proto,
        "snapToLines",
        |vm, c| {
            let (h, id) = this_cue(vm, &c)?;
            Ok(Value::Bool(with_cue(&h, id, |c| c.snap_to_lines)))
        },
        Some(|vm, c| {
            let v = vm.to_boolean(&c.arg(0));
            let (h, id) = this_cue(vm, &c)?;
            with_cue(&h, id, |c| c.snap_to_lines = v);
            Ok(Value::Undefined)
        }),
    );
    // line: (double or AutoKeyword).
    attr(
        vm,
        proto,
        "line",
        |vm, c| {
            let (h, id) = this_cue(vm, &c)?;
            Ok(with_cue(&h, id, |c| c.line).map_or(js("auto"), Value::Number))
        },
        Some(|vm, c| {
            let v = c.arg(0);
            let line = match &v {
                Value::Number(n) if n.is_finite() => Some(*n),
                Value::Number(_) => return vm.type_error("line must be finite"),
                _ => {
                    let s = rstr(vm, &v)?;
                    if s != "auto" {
                        return vm.type_error("line must be a number or 'auto'");
                    }
                    None
                }
            };
            let (h, id) = this_cue(vm, &c)?;
            with_cue(&h, id, |c| c.line = line);
            Ok(Value::Undefined)
        }),
    );
    // position: (double or AutoKeyword), 0–100.
    attr(
        vm,
        proto,
        "position",
        |vm, c| {
            let (h, id) = this_cue(vm, &c)?;
            Ok(with_cue(&h, id, |c| c.position).map_or(js("auto"), Value::Number))
        },
        Some(|vm, c| {
            let v = c.arg(0);
            let pos = match &v {
                Value::Number(n) if n.is_finite() => {
                    if !(0.0..=100.0).contains(n) {
                        return throw(vm, "IndexSizeError", "position must be between 0 and 100");
                    }
                    Some(*n)
                }
                Value::Number(_) => return vm.type_error("position must be finite"),
                _ => {
                    let s = rstr(vm, &v)?;
                    if s != "auto" {
                        return vm.type_error("position must be a number or 'auto'");
                    }
                    None
                }
            };
            let (h, id) = this_cue(vm, &c)?;
            with_cue(&h, id, |c| c.position = pos);
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "size",
        |vm, c| {
            let (h, id) = this_cue(vm, &c)?;
            Ok(Value::Number(with_cue(&h, id, |c| c.size)))
        },
        Some(|vm, c| {
            let v = restricted(vm, &c.arg(0))?;
            if !(0.0..=100.0).contains(&v) {
                return throw(vm, "IndexSizeError", "size must be between 0 and 100");
            }
            let (h, id) = this_cue(vm, &c)?;
            with_cue(&h, id, |c| c.size = v);
            Ok(Value::Undefined)
        }),
    );
    attr(
        vm,
        proto,
        "text",
        |vm, c| {
            let (h, id) = this_cue(vm, &c)?;
            Ok(js(&with_cue(&h, id, |c| c.text.clone())))
        },
        Some(|vm, c| {
            let v = rstr(vm, &c.arg(0))?;
            let (h, id) = this_cue(vm, &c)?;
            with_cue(&h, id, |c| c.text = v);
            Ok(Value::Undefined)
        }),
    );
}

// ---- VTTRegion (WebVTT §8.3) ----

/// Slots: id, width, lines, regionAnchorX, regionAnchorY, viewportAnchorX,
/// viewportAnchorY, scroll.
pub fn vtt_region_ctor(vm: &mut Vm, c: NativeCall) -> R {
    if c.new_target.is_none() {
        return vm.type_error("VTTRegion requires 'new'");
    }
    let h = host(vm)?;
    let o = vm.new_host_object(Some(h.proto(C::VTTRegion)), C::VTTRegion as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![
            js(""),
            Value::Number(100.0),
            Value::Number(3.0),
            Value::Number(0.0),
            Value::Number(100.0),
            Value::Number(0.0),
            Value::Number(100.0),
            js(""),
        ];
    }
    Ok(Value::Object(o))
}

pub fn setup_vtt_region(vm: &mut Vm, proto: ObjRef) {
    fn slot(vm: &mut Vm, c: &NativeCall) -> JsResult<(ObjRef, usize)> {
        this_of(vm, &c.this, C::VTTRegion)?;
        let Value::Object(o) = c.this else { return vm.type_error("Illegal invocation") };
        let i = match crate::idl::callee_slots(vm, c.callee).first() {
            Some(Value::Number(n)) => *n as usize,
            _ => 0,
        };
        Ok((o, i))
    }
    fn get(vm: &mut Vm, c: NativeCall) -> R {
        let (o, i) = slot(vm, &c)?;
        Ok(vm.host_obj(o).and_then(|h| h.slots.get(i).cloned()).unwrap_or(Value::Undefined))
    }
    fn set(vm: &mut Vm, c: NativeCall) -> R {
        let (o, i) = slot(vm, &c)?;
        let v = match i {
            0 => js(&rstr(vm, &c.arg(0))?),
            // lines: unsigned long.
            2 => Value::Number(to_ulong(vm, &c.arg(0))? as f64),
            // scroll: ScrollSetting ("" or "up"); others are ignored.
            7 => {
                let s = rstr(vm, &c.arg(0))?;
                if !s.is_empty() && s != "up" {
                    return Ok(Value::Undefined);
                }
                js(&s)
            }
            // Percentages: 0–100.
            _ => {
                let d = restricted(vm, &c.arg(0))?;
                if !(0.0..=100.0).contains(&d) {
                    return throw(vm, "IndexSizeError", "the value must be between 0 and 100");
                }
                Value::Number(d)
            }
        };
        if let Some(ho) = vm.host_obj_mut(o) {
            if let Some(s) = ho.slots.get_mut(i) {
                *s = v;
            }
        }
        Ok(Value::Undefined)
    }
    for (i, name) in [
        "id",
        "width",
        "lines",
        "regionAnchorX",
        "regionAnchorY",
        "viewportAnchorX",
        "viewportAnchorY",
        "scroll",
    ]
    .iter()
    .enumerate()
    {
        crate::idl::attr_with(vm, proto, name, get, Some(set), vec![Value::Number(i as f64)]);
    }
}
