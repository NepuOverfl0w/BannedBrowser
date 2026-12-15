//! The Performance interface (High Resolution Time §6), the Performance Timeline
//! (PerformanceEntry, PerformanceObserver, PerformanceObserverEntryList) and User Timing
//! (PerformanceMark, PerformanceMeasure, mark(), measure(), clearMarks(), clearMeasures()).
//!
//! Entries are host objects whose slots hold their attributes. Each global keeps its
//! performance entry buffer and its registered observers in [`PerfState`].
//!
//! Resource Timing: `net.rs` reports each fetch's start, redirects and end here
//! ([`begin_resource`], [`resource_redirect`], [`finish_resource`]), and the response's
//! network timing (`HttpResponse::timing`) gives the phases in between.

use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::exception::throw;
use crate::host::{dict_get, host, js, rstr, this_of, Host};
use crate::idl::{attr, op};

type R = JsResult<Value>;

// Entry slots.
const E_NAME: usize = 0;
const E_TYPE: usize = 1;
const E_START: usize = 2;
const E_DURATION: usize = 3;
const E_DETAIL: usize = 4;

/// The entry types this user agent supports (Performance Timeline §5.4 "supported entry
/// types"), sorted: a window's, and a worker's (no navigation entries).
const SUPPORTED: &[&str] = &["event", "first-input", "mark", "measure", "navigation", "paint", "resource"];
const SUPPORTED_WORKER: &[&str] = &["mark", "measure", "resource"];

fn supported(h: &Host) -> &'static [&'static str] {
    if is_window(h) {
        SUPPORTED
    } else {
        SUPPORTED_WORKER
    }
}

/// PerformanceNavigationTiming's own attributes (Navigation Timing §7.1), after the
/// resource timing ones; they read the window's load timing as it stands.
const NAV_ATTRS: &[&str] = &[
    "unloadEventStart",
    "unloadEventEnd",
    "domInteractive",
    "domContentLoadedEventStart",
    "domContentLoadedEventEnd",
    "domComplete",
    "loadEventStart",
    "loadEventEnd",
    "type",
    "redirectCount",
    "criticalCHRestart",
    "activationStart",
    "notRestoredReasons",
];

/// A moment of a document's load (HTML "document load timing info", Navigation Timing's
/// unload timing): an index into `NavState::marks`.
#[derive(Clone, Copy)]
pub enum Mark {
    UnloadStart,
    UnloadEnd,
    DomInteractive,
    DomContentLoadedStart,
    DomContentLoadedEnd,
    DomComplete,
    LoadStart,
    LoadEnd,
}

/// A navigation's fetch, for its document's navigation timing entry (times in
/// milliseconds since the epoch, so they carry over to the new window's clock).
#[derive(Clone, Default)]
pub struct NavFetch {
    /// When the fetch started, and when its final hop's request went out.
    pub start: f64,
    pub hop_start: f64,
    /// When the response's body was in.
    pub end: f64,
    pub redirects: u32,
    /// Every hop was same origin with the document (its unload timing is exposed).
    pub same_origin: bool,
    /// Every redirect was same origin with the document or passed the timing allow check
    /// for its origin (the redirects' count and times are exposed).
    pub redirects_allowed: bool,
    pub timing: Option<crate::net::NetTiming>,
    pub status: u16,
    pub content_type: String,
    pub content_encoding: String,
    /// The response's Server-Timing header values, joined with commas ("" when there are
    /// none, or when the response doesn't pass the timing allow check).
    pub server_timing: String,
    pub decoded: u64,
    pub https: bool,
}

/// A window's navigation timing: how its document came (the navigation's fetch and type)
/// and its load timing marks (on the window's clock, 0 until reached).
pub struct NavState {
    pub kind: &'static str,
    pub fetch: Option<NavFetch>,
    marks: [f64; 8],
    /// The PerformanceNavigationTiming entry (made on first use), and the legacy
    /// `performance.timing` and `performance.navigation` objects.
    entry: Option<ObjRef>,
    timing: Option<ObjRef>,
    navigation: Option<ObjRef>,
}

impl Default for NavState {
    fn default() -> Self {
        NavState {
            kind: "navigate",
            fetch: None,
            marks: [0.0; 8],
            entry: None,
            timing: None,
            navigation: None,
        }
    }
}

/// Resource Timing §4.3: the resource timing buffer's initial size limit.
const RESOURCE_BUFFER_SIZE: usize = 250;

/// PerformanceResourceTiming's attributes, in slot order after the entry's own.
const RESOURCE_ATTRS: &[&str] = &[
    "initiatorType",
    "deliveryType",
    "nextHopProtocol",
    "workerStart",
    "redirectStart",
    "redirectEnd",
    "fetchStart",
    "domainLookupStart",
    "domainLookupEnd",
    "connectStart",
    "connectEnd",
    "secureConnectionStart",
    "requestStart",
    "finalResponseHeadersStart",
    "firstInterimResponseStart",
    "responseStart",
    "responseEnd",
    "transferSize",
    "encodedBodySize",
    "decodedBodySize",
    "responseStatus",
    "renderBlockingStatus",
    "contentType",
    "contentEncoding",
    // Server Timing §4: the response's Server-Timing metrics (a frozen array).
    "serverTiming",
];

/// Navigation Timing's PerformanceTiming attribute names (User Timing §4).
const TIMING_NAMES: &[&str] = &[
    "navigationStart",
    "unloadEventStart",
    "unloadEventEnd",
    "redirectStart",
    "redirectEnd",
    "fetchStart",
    "domainLookupStart",
    "domainLookupEnd",
    "connectStart",
    "connectEnd",
    "secureConnectionStart",
    "requestStart",
    "responseStart",
    "responseEnd",
    "domLoading",
    "domInteractive",
    "domContentLoadedEventStart",
    "domContentLoadedEventEnd",
    "domComplete",
    "loadEventStart",
    "loadEventEnd",
];

/// A global's performance timeline state.
pub struct PerfState {
    /// The performance entry buffer (marks and measures), in the order they were added.
    entries: Vec<ObjRef>,
    /// The resource timing buffer, its size limit, its secondary buffer, whether a
    /// `resourcetimingbufferfull` event is pending, and how many entries were dropped
    /// (Resource Timing §4.3).
    resources: Vec<ObjRef>,
    resource_limit: usize,
    secondary: Vec<ObjRef>,
    full_pending: bool,
    dropped_resources: usize,
    /// Fetches whose resource timing entries are still to come, by request id.
    records: std::collections::HashMap<u64, ResourceRecord>,
    /// PerformanceObserver objects, by their id.
    observers: Vec<Observer>,
    /// The registered performance observer list: observer ids in registration order.
    registered: Vec<usize>,
    /// Performance Timeline §5.3 "performance observer task queued flag".
    task_queued: bool,
    /// The window's navigation timing.
    pub nav: NavState,
    /// A frame navigation in progress from this window: when it started (epoch ms) and,
    /// once fetched, its fetch; the new window takes them (`adopt_navigation`).
    pub nav_start: Option<f64>,
    pub nav_fetch: Option<NavFetch>,
    /// Paint Timing's state (paint.rs).
    pub paint: crate::paint::PaintState,
    /// Event Timing's state (event_timing.rs), and its buffer of `event` entries (which
    /// aren't available from the performance timeline, Event Timing §2.1).
    pub events: crate::event_timing::EventTimingState,
    event_entries: Vec<ObjRef>,
    /// Frame containers whose next navigation they started themselves (only those are
    /// reported to resource timing, HTML "create navigation params by fetching" step 10).
    container_initiated: std::collections::HashSet<bb_dom::NodeId>,
    /// Each container's navigation that is reported: its URL and, for an iframe, its
    /// pending resource-timing start time (HTML §4.8.5) until its fetch is reported.
    frame_navs: std::collections::HashMap<bb_dom::NodeId, FrameNav>,
    /// The resource record of the frame navigation being fetched, and its container.
    frame_fetch: Option<(u64, bb_dom::NodeId)>,
}

/// A frame navigation reported to resource timing.
struct FrameNav {
    url: bb_url::Url,
    initiator: &'static str,
    pending_start: Option<f64>,
}

impl Default for PerfState {
    fn default() -> Self {
        PerfState {
            entries: Vec::new(),
            resources: Vec::new(),
            resource_limit: RESOURCE_BUFFER_SIZE,
            secondary: Vec::new(),
            full_pending: false,
            dropped_resources: 0,
            records: Default::default(),
            observers: Vec::new(),
            registered: Vec::new(),
            task_queued: false,
            nav: NavState::default(),
            nav_start: None,
            nav_fetch: None,
            paint: Default::default(),
            events: Default::default(),
            event_entries: Vec::new(),
            container_initiated: Default::default(),
            frame_navs: Default::default(),
            frame_fetch: None,
        }
    }
}

/// A fetch on its way to a resource timing entry.
struct ResourceRecord {
    /// The request's first URL (the entry's name), and its client's origin.
    url: String,
    origin: String,
    initiator: &'static str,
    /// When the fetch started, and when its current (last) hop started.
    start: f64,
    hop_start: f64,
    redirects: u32,
    /// Resource Timing §4.5: every response so far passed the timing allow check.
    timing_allowed: bool,
    /// Every URL so far was same origin with the client.
    same_origin: bool,
    /// A render-blocking element started it (Resource Timing renderBlockingStatus).
    render_blocking: bool,
}

#[derive(Default)]
struct Observer {
    /// Its "requires dropped entries" flag (Performance Timeline §6.1.1 step 7).
    requires_dropped: bool,
    obj: Option<ObjRef>,
    /// Its observer buffer.
    buffer: Vec<ObjRef>,
    /// Its observer type: 0 undefined, 1 single, 2 multiple.
    kind: u8,
    /// Its options list: the entry types of each PerformanceObserverInit.
    options: Vec<Vec<String>>,
    /// The durationThreshold for `event` entries (Event Timing §4.5), when given.
    threshold: Option<f64>,
}

impl PerfState {
    /// The entries available from the performance timeline: the performance entry buffer
    /// and the resource timing buffer.
    fn timeline(&self) -> Vec<ObjRef> {
        self.nav.entry.iter().chain(self.entries.iter()).chain(self.resources.iter()).copied().collect()
    }

    pub fn trace(&self, out: &mut Vec<ObjRef>) {
        out.extend(self.nav.entry);
        out.extend(self.nav.timing);
        out.extend(self.nav.navigation);
        out.extend(self.entries.iter().copied());
        out.extend(self.resources.iter().copied());
        out.extend(self.secondary.iter().copied());
        out.extend(self.event_entries.iter().copied());
        self.events.trace(out);
        for &i in &self.registered {
            let o = &self.observers[i];
            out.extend(o.obj);
            out.extend(o.buffer.iter().copied());
        }
    }
}

fn now(h: &Host) -> f64 {
    coarsen(h.now())
}

/// High Resolution Time §7.1 "coarsen time": 100 µs steps, as no global here is
/// cross-origin isolated.
pub fn coarsen(t: f64) -> f64 {
    (t * 10.0).floor() / 10.0
}

fn slot(vm: &Vm, o: ObjRef, i: usize) -> Value {
    vm.host_obj(o).and_then(|h| h.slots.get(i).cloned()).unwrap_or(Value::Undefined)
}

fn num(vm: &Vm, o: ObjRef, i: usize) -> f64 {
    match slot(vm, o, i) {
        Value::Number(n) => n,
        _ => 0.0,
    }
}

fn text(vm: &Vm, o: ObjRef, i: usize) -> String {
    match slot(vm, o, i) {
        Value::String(s) => bb_js::vm::to_rust(&s),
        _ => String::new(),
    }
}

fn new_entry(
    vm: &mut Vm,
    h: &Host,
    class: C,
    proto: Option<ObjRef>,
    name: &str,
    ty: &str,
    start: f64,
    duration: f64,
    detail: Value,
) -> ObjRef {
    let proto = proto.unwrap_or_else(|| h.proto(class));
    let o = vm.new_host_object(Some(proto), class as u32, 0, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![js(name), js(ty), Value::Number(start), Value::Number(duration), detail];
    }
    o
}

/// User Timing: a `detail` is structured-cloned into the current realm (null if absent).
fn clone_detail(vm: &mut Vm, detail: Value) -> R {
    if detail.is_nullish() {
        return Ok(Value::Null);
    }
    let s = vm.structured_serialize(&detail, &[])?;
    vm.structured_deserialize(s)
}

fn is_window(h: &Host) -> bool {
    h.frames.borrow().window_scope
}

/// Install `performance` on global `g` (a Window or a worker global).
pub fn install(vm: &mut Vm, h: &Host, g: ObjRef) {
    let o = vm.new_host_object(Some(h.proto(C::Performance)), C::Performance as u32, 0, false);
    bb_js::vm::realm::value(vm, g, "performance", Value::Object(o));
}

/// A Window's Performance members (Navigation Timing §8: the legacy `timing` and
/// `navigation` attributes are [Exposed=Window]).
pub fn install_window(vm: &mut Vm, h: &Host) {
    {
        let proto = h.proto(C::Performance);
        attr(
            vm,
            proto,
            "timing",
            |vm, c| {
                this_of(vm, &c.this, C::Performance)?;
                let h = host(vm)?;
                Ok(legacy_object(vm, &h, C::PerformanceTiming))
            },
            None,
        );
        attr(
            vm,
            proto,
            "navigation",
            |vm, c| {
                this_of(vm, &c.this, C::Performance)?;
                let h = host(vm)?;
                Ok(legacy_object(vm, &h, C::PerformanceNavigation))
            },
            None,
        );
        // Event Timing §2.3: eventCounts and interactionCount ([Exposed=Window]).
        attr(
            vm,
            proto,
            "eventCounts",
            |vm, c| {
                this_of(vm, &c.this, C::Performance)?;
                let h = host(vm)?;
                crate::event_timing::event_counts(vm, &h)
            },
            None,
        );
        attr(
            vm,
            proto,
            "interactionCount",
            |vm, c| {
                this_of(vm, &c.this, C::Performance)?;
                let h = host(vm)?;
                Ok(Value::Number(crate::event_timing::interaction_count(&h)))
            },
            None,
        );
    }
}

pub fn setup_performance(vm: &mut Vm, proto: ObjRef) {
    // High Resolution Time §6: now(), timeOrigin, toJSON().
    op(vm, proto, "now", 0, |vm, c| {
        this_of(vm, &c.this, C::Performance)?;
        let h = host(vm)?;
        Ok(Value::Number(now(&h)))
    });
    attr(
        vm,
        proto,
        "timeOrigin",
        |vm, c| {
            this_of(vm, &c.this, C::Performance)?;
            let h = host(vm)?;
            Ok(Value::Number(coarsen(h.time_origin())))
        },
        None,
    );
    op(vm, proto, "toJSON", 0, |vm, c| {
        this_of(vm, &c.this, C::Performance)?;
        let h = host(vm)?;
        let o = vm.new_object();
        let origin = coarsen(h.time_origin());
        vm.create_data_property(o, PropKey::lit("timeOrigin"), Value::Number(origin))?;
        // [Default] toJSON: a window's timing and navigation objects (JSON types, as
        // interfaces with a toJSON operation; WebIDL §3.7.7.1).
        let windowed = vm.heap.obj(h.proto(C::Performance)).props.get(&PropKey::lit("timing")).is_some();
        if windowed {
            for (name, class) in [("timing", C::PerformanceTiming), ("navigation", C::PerformanceNavigation)]
            {
                let obj = legacy_object(vm, &h, class);
                vm.create_data_property(o, PropKey::named(name), obj)?;
            }
        }
        Ok(Value::Object(o))
    });
    // Performance Timeline §4.1.
    op(vm, proto, "getEntries", 0, |vm, c| {
        this_of(vm, &c.this, C::Performance)?;
        let h = host(vm)?;
        nav_entry(vm, &h);
        let list = h.perf.borrow().timeline();
        entries_array(vm, list, None, None)
    });
    op(vm, proto, "getEntriesByType", 1, |vm, c| {
        this_of(vm, &c.this, C::Performance)?;
        if c.args.is_empty() {
            return vm.type_error("getEntriesByType needs a type");
        }
        let ty = rstr(vm, &c.arg(0))?;
        let h = host(vm)?;
        nav_entry(vm, &h);
        let list = h.perf.borrow().timeline();
        entries_array(vm, list, None, Some(&ty))
    });
    op(vm, proto, "getEntriesByName", 1, |vm, c| {
        this_of(vm, &c.this, C::Performance)?;
        if c.args.is_empty() {
            return vm.type_error("getEntriesByName needs a name");
        }
        let name = rstr(vm, &c.arg(0))?;
        let ty = match c.arg(1) {
            Value::Undefined => None,
            v => Some(rstr(vm, &v)?),
        };
        let h = host(vm)?;
        nav_entry(vm, &h);
        let list = h.perf.borrow().timeline();
        entries_array(vm, list, Some(&name), ty.as_deref())
    });
    // User Timing §3.1.
    op(vm, proto, "mark", 1, |vm, c| {
        this_of(vm, &c.this, C::Performance)?;
        if c.args.is_empty() {
            return vm.type_error("mark needs a name");
        }
        let h = host(vm)?;
        let entry = construct_mark(vm, &h, &c.arg(0), &c.arg(1), None)?;
        queue_entry(vm, &h, entry, true);
        Ok(Value::Object(entry))
    });
    op(vm, proto, "clearMarks", 0, |vm, c| clear(vm, &c, "mark"));
    op(vm, proto, "measure", 1, measure);
    op(vm, proto, "clearMeasures", 0, |vm, c| clear(vm, &c, "measure"));
    // Resource Timing §4.2.
    op(vm, proto, "clearResourceTimings", 0, |vm, c| {
        this_of(vm, &c.this, C::Performance)?;
        let h = host(vm)?;
        h.perf.borrow_mut().resources.clear();
        Ok(Value::Undefined)
    });
    op(vm, proto, "setResourceTimingBufferSize", 1, |vm, c| {
        this_of(vm, &c.this, C::Performance)?;
        if c.args.is_empty() {
            return vm.type_error("setResourceTimingBufferSize needs a size");
        }
        // unsigned long (WebIDL ToUint32).
        let n = vm.to_number(&c.arg(0))?;
        let n = if n.is_finite() { n.trunc().rem_euclid(4_294_967_296.0) } else { 0.0 };
        let h = host(vm)?;
        h.perf.borrow_mut().resource_limit = n as usize;
        Ok(Value::Undefined)
    });
    crate::events::setup_named_handlers(vm, proto, &["onresourcetimingbufferfull"]);
}

/// Performance Timeline §5.2 "filter buffer by name and type", sorted by startTime.
fn entries_array(vm: &mut Vm, list: Vec<ObjRef>, name: Option<&str>, ty: Option<&str>) -> R {
    let mut picked: Vec<(f64, ObjRef)> = list
        .into_iter()
        .filter(|&e| {
            ty.is_none_or(|t| text(vm, e, E_TYPE) == t) && name.is_none_or(|n| text(vm, e, E_NAME) == n)
        })
        .map(|e| (num(vm, e, E_START), e))
        .collect();
    picked.sort_by(|a, b| a.0.total_cmp(&b.0));
    let values = picked.into_iter().map(|(_, e)| Value::Object(e)).collect();
    Ok(Value::Object(vm.new_array(values)))
}

/// clearMarks(markName) and clearMeasures(measureName).
fn clear(vm: &mut Vm, c: &NativeCall, ty: &str) -> R {
    this_of(vm, &c.this, C::Performance)?;
    let name = match c.arg(0) {
        Value::Undefined => None,
        v => Some(rstr(vm, &v)?),
    };
    let h = host(vm)?;
    let entries = h.perf.borrow().entries.clone();
    let keep: Vec<ObjRef> = entries
        .into_iter()
        .filter(|&e| text(vm, e, E_TYPE) != ty || name.as_ref().is_some_and(|n| text(vm, e, E_NAME) != *n))
        .collect();
    h.perf.borrow_mut().entries = keep;
    Ok(Value::Undefined)
}

/// The PerformanceMark constructor steps (User Timing §4.1.1).
fn construct_mark(
    vm: &mut Vm,
    h: &Host,
    name: &Value,
    options: &Value,
    proto: Option<ObjRef>,
) -> JsResult<ObjRef> {
    let name = rstr(vm, name)?;
    // Step 1: a Window's marks can't take Navigation Timing's attribute names.
    if is_window(h) && TIMING_NAMES.contains(&name.as_str()) {
        return throw(vm, "SyntaxError", &format!("'{name}' is a PerformanceTiming attribute name"));
    }
    if !matches!(options, Value::Undefined | Value::Null | Value::Object(_)) {
        return vm.type_error("the mark options must be a dictionary");
    }
    let detail = dict_get(vm, options, "detail")?;
    let start = match dict_get(vm, options, "startTime")? {
        Value::Undefined => now(h),
        v => {
            let t = vm.to_number(&v)?;
            if !t.is_finite() {
                return vm.type_error("startTime must be finite");
            }
            if t < 0.0 {
                return vm.type_error("startTime can't be negative");
            }
            t
        }
    };
    let detail = clone_detail(vm, detail)?;
    Ok(new_entry(vm, h, C::PerformanceMark, proto, &name, "mark", start, 0.0, detail))
}

/// `new PerformanceMark(markName, markOptions)`.
pub fn mark_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("PerformanceMark requires 'new'") };
    if c.args.is_empty() {
        return vm.type_error("PerformanceMark needs a name");
    }
    let h = host(vm)?;
    let proto = match vm.get(nt, &PropKey::lit("prototype"))? {
        Value::Object(p) => Some(p),
        _ => None,
    };
    let entry = construct_mark(vm, &h, &c.arg(0), &c.arg(1), proto)?;
    Ok(Value::Object(entry))
}

/// User Timing §4.2 "convert a mark to a timestamp".
fn mark_timestamp(vm: &mut Vm, h: &Host, mark: &Value) -> JsResult<f64> {
    if let Value::Number(t) = mark {
        if *t < 0.0 {
            return vm.type_error("a timestamp can't be negative");
        }
        return Ok(*t);
    }
    let name = rstr(vm, mark)?;
    // User Timing §4.1 "convert a mark to a timestamp": a PerformanceTiming attribute's
    // name comes before marks of that name (which only a worker can have).
    if TIMING_NAMES.contains(&name.as_str()) {
        if !is_window(h) {
            return vm.type_error(&format!("'{name}' is only available in a Window"));
        }
        // User Timing §4.1 "convert a name to a timestamp": navigationStart is 0; another
        // PerformanceTiming attribute is its value less navigationStart, unless it's 0
        // (its moment hasn't come).
        if name == "navigationStart" {
            return Ok(0.0);
        }
        let end = legacy_value(vm, h, &name);
        if end == 0.0 {
            return throw(vm, "InvalidAccessError", &format!("'{name}' isn't available yet"));
        }
        return Ok(end - legacy_value(vm, h, "navigationStart"));
    }
    let latest = {
        let entries = h.perf.borrow().entries.clone();
        entries.into_iter().rev().find(|&e| text(vm, e, E_TYPE) == "mark" && text(vm, e, E_NAME) == name)
    };
    if let Some(e) = latest {
        return Ok(num(vm, e, E_START));
    }
    throw(vm, "SyntaxError", &format!("there is no mark named '{name}'"))
}

/// A `(DOMString or DOMHighResTimeStamp)` member: a number stays one, anything else is a
/// string (WebIDL §3.2.24 union conversion).
fn string_or_time(vm: &mut Vm, v: Value) -> R {
    match v {
        Value::Number(_) => Ok(v),
        v => Ok(js(&rstr(vm, &v)?)),
    }
}

/// `performance.measure(measureName, startOrMeasureOptions, endMark)` (User Timing §3.1.3).
fn measure(vm: &mut Vm, c: NativeCall) -> R {
    this_of(vm, &c.this, C::Performance)?;
    if c.args.is_empty() {
        return vm.type_error("measure needs a name");
    }
    let h = host(vm)?;
    let name = rstr(vm, &c.arg(0))?;
    let arg = c.arg(1);
    // (DOMString or PerformanceMeasureOptions): null, undefined and objects are the
    // dictionary.
    let options = matches!(arg, Value::Undefined | Value::Null | Value::Object(_));
    let (start_m, end_m, duration_m, detail) = if options {
        let start = dict_get(vm, &arg, "start")?;
        let start = if start.is_undefined() { None } else { Some(string_or_time(vm, start)?) };
        let duration = dict_get(vm, &arg, "duration")?;
        let duration = if duration.is_undefined() { None } else { Some(vm.to_number(&duration)?) };
        let end = dict_get(vm, &arg, "end")?;
        let end = if end.is_undefined() { None } else { Some(string_or_time(vm, end)?) };
        let detail = dict_get(vm, &arg, "detail")?;
        (start, end, duration, detail)
    } else {
        (None, None, None, Value::Undefined)
    };
    let end_mark = match c.arg(2) {
        Value::Undefined => None,
        v => Some(js(&rstr(vm, &v)?)),
    };
    // Step 1: checks on a non-empty dictionary.
    let non_empty = start_m.is_some() || end_m.is_some() || duration_m.is_some() || !detail.is_undefined();
    if options && non_empty {
        if end_mark.is_some() {
            return vm.type_error("measure options and an end mark can't both be given");
        }
        if start_m.is_none() && end_m.is_none() {
            return vm.type_error("measure options need a start or an end");
        }
        if start_m.is_some() && duration_m.is_some() && end_m.is_some() {
            return vm.type_error("measure options can't have start, duration and end");
        }
    }
    let duration_time = |vm: &mut Vm, d: f64| -> JsResult<f64> { mark_timestamp(vm, &h, &Value::Number(d)) };
    // Step 2: the end time.
    let end = if let Some(m) = &end_mark {
        mark_timestamp(vm, &h, m)?
    } else if let Some(e) = &end_m {
        mark_timestamp(vm, &h, e)?
    } else if let (Some(s), Some(d)) = (&start_m, duration_m) {
        mark_timestamp(vm, &h, s)? + duration_time(vm, d)?
    } else {
        now(&h)
    };
    // Step 3: the start time.
    let start = if let Some(s) = &start_m {
        mark_timestamp(vm, &h, s)?
    } else if let (Some(d), Some(_)) = (duration_m, &end_m) {
        end - duration_time(vm, d)?
    } else if !options {
        let mark = js(&rstr(vm, &arg)?);
        mark_timestamp(vm, &h, &mark)?
    } else {
        0.0
    };
    let detail = if options { clone_detail(vm, detail)? } else { Value::Null };
    let entry = new_entry(vm, &h, C::PerformanceMeasure, None, &name, "measure", start, end - start, detail);
    queue_entry(vm, &h, entry, true);
    Ok(Value::Object(entry))
}

pub fn setup_entry(vm: &mut Vm, proto: ObjRef) {
    for (name, i) in
        [("name", E_NAME), ("entryType", E_TYPE), ("startTime", E_START), ("duration", E_DURATION)]
    {
        attr(vm, proto, name, entry_getter(i), None);
    }
    // [Default] toJSON: PerformanceEntry's attributes.
    op(vm, proto, "toJSON", 0, |vm, c| {
        let (_, _) = this_of(vm, &c.this, C::PerformanceEntry)?;
        let Value::Object(e) = c.this else { return Ok(Value::Undefined) };
        let o = vm.new_object();
        for (name, i) in
            [("name", E_NAME), ("entryType", E_TYPE), ("startTime", E_START), ("duration", E_DURATION)]
        {
            let v = slot(vm, e, i);
            vm.create_data_property(o, PropKey::named(name), v)?;
        }
        Ok(Value::Object(o))
    });
}

fn entry_getter(i: usize) -> bb_js::vm::heap::NativeFn {
    match i {
        E_NAME => |vm, c| field(vm, &c, E_NAME),
        E_TYPE => |vm, c| field(vm, &c, E_TYPE),
        E_START => |vm, c| field(vm, &c, E_START),
        _ => |vm, c| field(vm, &c, E_DURATION),
    }
}

fn field(vm: &mut Vm, c: &NativeCall, i: usize) -> R {
    this_of(vm, &c.this, C::PerformanceEntry)?;
    let Value::Object(e) = c.this else { return Ok(Value::Undefined) };
    Ok(slot(vm, e, i))
}

/// PerformanceMark and PerformanceMeasure: `detail`.
pub fn setup_detail(vm: &mut Vm, proto: ObjRef, class: C) {
    let f: bb_js::vm::heap::NativeFn = if class == C::PerformanceMark {
        |vm, c| {
            this_of(vm, &c.this, C::PerformanceMark)?;
            let Value::Object(e) = c.this else { return Ok(Value::Undefined) };
            Ok(slot(vm, e, E_DETAIL))
        }
    } else {
        |vm, c| {
            this_of(vm, &c.this, C::PerformanceMeasure)?;
            let Value::Object(e) = c.this else { return Ok(Value::Undefined) };
            Ok(slot(vm, e, E_DETAIL))
        }
    };
    attr(vm, proto, "detail", f, None);
}

/// Performance Timeline §5.1 "queue a PerformanceEntry": to each observer interested in
/// its type, then the performance entry buffer (`buffer`), then the observer task.
pub fn queue_entry(vm: &mut Vm, h: &Host, entry: ObjRef, buffer: bool) {
    let ty = text(vm, entry, E_TYPE);
    let mut any = false;
    {
        let mut p = h.perf.borrow_mut();
        let registered = p.registered.clone();
        for i in registered {
            let o = &mut p.observers[i];
            if o.options.iter().any(|types| types.contains(&ty)) {
                o.buffer.push(entry);
                any = true;
            }
        }
        if buffer {
            p.entries.push(entry);
        }
    }
    if any {
        queue_observer_task(vm, h);
    }
}

/// The most `event` entries buffered (Event Timing §2.1 registry: maxBufferSize).
const EVENT_BUFFER_SIZE: usize = 150;

/// Event Timing's "should add PerformanceEventTiming" (§4.5): an observer gets an `event`
/// entry whose duration meets its durationThreshold (104 when not given, at least 16).
fn wants_event(o: &Observer, duration: f64) -> bool {
    let threshold = o
        .threshold
        .map_or(crate::event_timing::DEFAULT_THRESHOLD, |t| t.max(crate::event_timing::MIN_THRESHOLD));
    duration >= threshold
}

/// Queue an `event` entry of `duration` (Performance Timeline §5.1 with Event Timing's
/// filter); `buffer` adds it to the event buffer, while that has room.
pub fn queue_event_entry(vm: &mut Vm, h: &Host, entry: ObjRef, duration: f64, buffer: bool) {
    let mut any = false;
    {
        let mut p = h.perf.borrow_mut();
        let registered = p.registered.clone();
        for i in registered {
            let o = &mut p.observers[i];
            if o.options.iter().any(|types| types.iter().any(|t| t == "event")) && wants_event(o, duration) {
                o.buffer.push(entry);
                any = true;
            }
        }
        if buffer && p.event_entries.len() < EVENT_BUFFER_SIZE {
            p.event_entries.push(entry);
        }
    }
    if any {
        queue_observer_task(vm, h);
    }
}

/// §5.3 "queue the PerformanceObserver task".
fn queue_observer_task(vm: &mut Vm, h: &Host) {
    {
        let mut p = h.perf.borrow_mut();
        if p.task_queued {
            return;
        }
        p.task_queued = true;
    }
    let f = bb_js::vm::realm::native(vm, "", 0, run_observer_task);
    h.tasks.borrow_mut().push_back(crate::host::Task::Call(Value::Object(f), Value::Undefined, Vec::new()));
}

/// The PerformanceObserver task: each registered observer with entries gets its callback.
fn run_observer_task(vm: &mut Vm, _c: NativeCall) -> R {
    let h = host(vm)?;
    let notify: Vec<usize> = {
        let mut p = h.perf.borrow_mut();
        p.task_queued = false;
        p.registered.clone()
    };
    for i in notify {
        let (obj, entries) = {
            let mut p = h.perf.borrow_mut();
            let o = &mut p.observers[i];
            (o.obj, std::mem::take(&mut o.buffer))
        };
        let Some(obj) = obj else { continue };
        if entries.is_empty() {
            continue;
        }
        let list = entry_list(vm, &h, entries);
        let callback = slot(vm, obj, 0);
        let options = vm.new_object();
        // §5.3 step 2.4.5: the first callback after observe() gets the dropped entries of
        // the types it observes (only the resource buffer is bounded).
        let dropped = {
            let mut p = h.perf.borrow_mut();
            let dropped = p.dropped_resources;
            let o = &mut p.observers[i];
            let count = std::mem::take(&mut o.requires_dropped).then(|| {
                if o.options.iter().any(|t| t.iter().any(|t| t == "resource")) {
                    dropped
                } else {
                    0
                }
            });
            count
        };
        if let Some(n) = dropped {
            vm.create_data_property(options, PropKey::lit("droppedEntriesCount"), Value::Number(n as f64))?;
        }
        let r = vm.call(
            &callback,
            Value::Object(obj),
            vec![Value::Object(list), Value::Object(obj), Value::Object(options)],
        );
        if let Err(e) = r {
            if vm.terminated {
                return Ok(Value::Undefined);
            }
            crate::events::report_exception(vm, e);
        }
        vm.run_jobs();
    }
    Ok(Value::Undefined)
}

/// A PerformanceObserverEntryList over `entries`.
fn entry_list(vm: &mut Vm, h: &Host, entries: Vec<ObjRef>) -> ObjRef {
    let o = vm.new_host_object(
        Some(h.proto(C::PerformanceObserverEntryList)),
        C::PerformanceObserverEntryList as u32,
        0,
        false,
    );
    let arr = vm.new_array(entries.into_iter().map(Value::Object).collect());
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![Value::Object(arr)];
    }
    o
}

fn list_entries(vm: &mut Vm, c: &NativeCall) -> JsResult<Vec<ObjRef>> {
    this_of(vm, &c.this, C::PerformanceObserverEntryList)?;
    let Value::Object(o) = c.this else { return Ok(Vec::new()) };
    let arr = slot(vm, o, 0);
    Ok(crate::host::sequence(vm, &arr)?
        .into_iter()
        .filter_map(|v| match v {
            Value::Object(o) => Some(o),
            _ => None,
        })
        .collect())
}

pub fn setup_entry_list(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "getEntries", 0, |vm, c| {
        let list = list_entries(vm, &c)?;
        entries_array(vm, list, None, None)
    });
    op(vm, proto, "getEntriesByType", 1, |vm, c| {
        let list = list_entries(vm, &c)?;
        if c.args.is_empty() {
            return vm.type_error("getEntriesByType needs a type");
        }
        let ty = rstr(vm, &c.arg(0))?;
        entries_array(vm, list, None, Some(&ty))
    });
    op(vm, proto, "getEntriesByName", 1, |vm, c| {
        let list = list_entries(vm, &c)?;
        if c.args.is_empty() {
            return vm.type_error("getEntriesByName needs a name");
        }
        let name = rstr(vm, &c.arg(0))?;
        let ty = match c.arg(1) {
            Value::Undefined => None,
            v => Some(rstr(vm, &v)?),
        };
        entries_array(vm, list, Some(&name), ty.as_deref())
    });
}

/// `new PerformanceObserver(callback)` (Performance Timeline §6.1).
pub fn observer_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("PerformanceObserver requires 'new'") };
    let callback = c.arg(0);
    if !vm.is_callable(&callback) {
        return vm.type_error("PerformanceObserver needs a callback");
    }
    let h = host(vm)?;
    let proto = match vm.get(nt, &PropKey::lit("prototype"))? {
        Value::Object(p) => p,
        _ => h.proto(C::PerformanceObserver),
    };
    let id = h.perf.borrow().observers.len();
    let o = vm.new_host_object(Some(proto), C::PerformanceObserver as u32, id as u64, false);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots = vec![callback];
    }
    h.perf.borrow_mut().observers.push(Observer { obj: Some(o), ..Default::default() });
    Ok(Value::Object(o))
}

fn observer_of(vm: &mut Vm, c: &NativeCall) -> JsResult<(std::rc::Rc<Host>, usize)> {
    let (_, id) = this_of(vm, &c.this, C::PerformanceObserver)?;
    Ok((host(vm)?, id as usize))
}

pub fn setup_observer(vm: &mut Vm, proto: ObjRef, ctor: ObjRef) {
    op(vm, proto, "observe", 0, observe);
    op(vm, proto, "disconnect", 0, |vm, c| {
        let (h, i) = observer_of(vm, &c)?;
        let mut p = h.perf.borrow_mut();
        p.registered.retain(|&r| r != i);
        let o = &mut p.observers[i];
        o.buffer.clear();
        o.options.clear();
        Ok(Value::Undefined)
    });
    op(vm, proto, "takeRecords", 0, |vm, c| {
        let (h, i) = observer_of(vm, &c)?;
        let taken = std::mem::take(&mut h.perf.borrow_mut().observers[i].buffer);
        Ok(Value::Object(vm.new_array(taken.into_iter().map(Value::Object).collect())))
    });
    // §6.1.6 supportedEntryTypes: the same frozen array each time.
    attr(
        vm,
        ctor,
        "supportedEntryTypes",
        |vm, _| {
            let h = host(vm)?;
            if let Some(&a) = h.misc.borrow().get("supportedEntryTypes") {
                return Ok(Value::Object(a));
            }
            let a = vm.new_array(supported(&h).iter().map(|t| js(t)).collect());
            vm.set_integrity(a, true)?;
            h.misc.borrow_mut().insert("supportedEntryTypes", a);
            Ok(Value::Object(a))
        },
        None,
    );
}

/// `observe(options)` (Performance Timeline §6.1.1).
fn observe(vm: &mut Vm, c: NativeCall) -> R {
    let (h, i) = observer_of(vm, &c)?;
    let options = c.arg(0);
    if !matches!(options, Value::Undefined | Value::Null | Value::Object(_)) {
        return vm.type_error("observe needs a dictionary");
    }
    // PerformanceObserverInit, members in order: buffered, durationThreshold, entryTypes,
    // type.
    let buffered = dict_get(vm, &options, "buffered")?;
    let buffered = (!buffered.is_undefined()).then(|| vm.to_boolean(&buffered));
    let threshold = match dict_get(vm, &options, "durationThreshold")? {
        Value::Undefined => None,
        v => Some(vm.to_number(&v)?),
    };
    let entry_types = match dict_get(vm, &options, "entryTypes")? {
        Value::Undefined => None,
        v => {
            let items = crate::host::sequence(vm, &v)?;
            Some(items.iter().map(|x| rstr(vm, x)).collect::<JsResult<Vec<String>>>()?)
        }
    };
    let ty = match dict_get(vm, &options, "type")? {
        Value::Undefined => None,
        v => Some(rstr(vm, &v)?),
    };
    // Steps 2-3.
    if entry_types.is_none() && ty.is_none() {
        return vm.type_error("observe needs entryTypes or type");
    }
    if entry_types.is_some() && (ty.is_some() || buffered.is_some()) {
        return vm.type_error("entryTypes can't be combined with type or buffered");
    }
    // Steps 4-6.
    let kind = h.perf.borrow().observers[i].kind;
    let kind = if kind == 0 {
        if entry_types.is_some() {
            2
        } else {
            1
        }
    } else {
        kind
    };
    if kind == 1 && entry_types.is_some() {
        return throw(vm, "InvalidModificationError", "this observer observes a single type");
    }
    if kind == 2 && ty.is_some() {
        return throw(vm, "InvalidModificationError", "this observer observes a list of types");
    }
    let mut p = h.perf.borrow_mut();
    p.observers[i].kind = kind;
    p.observers[i].requires_dropped = true;
    if threshold.is_some() {
        p.observers[i].threshold = threshold;
    }
    let registered = p.registered.contains(&i);
    if let Some(types) = entry_types {
        // Step 8: the supported ones only; none means nothing to observe.
        let types: Vec<String> = types.into_iter().filter(|t| supported(&h).contains(&t.as_str())).collect();
        if types.is_empty() {
            return Ok(Value::Undefined);
        }
        p.observers[i].options = vec![types];
        if !registered {
            p.registered.push(i);
        }
        return Ok(Value::Undefined);
    }
    // Step 9: a single type.
    let ty = ty.unwrap_or_default();
    if !supported(&h).contains(&ty.as_str()) {
        return Ok(Value::Undefined);
    }
    let o = &mut p.observers[i];
    match o.options.iter_mut().find(|t| t.first() == Some(&ty)) {
        Some(existing) => *existing = vec![ty.clone()],
        None => o.options.push(vec![ty.clone()]),
    }
    if !registered {
        p.registered.push(i);
    }
    if buffered == Some(true) {
        drop(p);
        nav_entry(vm, &h);
        let p = h.perf.borrow();
        let entries = if ty == "event" {
            let o = &p.observers[i];
            p.event_entries.iter().copied().filter(|&e| wants_event(o, num(vm, e, E_DURATION))).collect()
        } else {
            p.timeline()
        };
        drop(p);
        let matching: Vec<ObjRef> = entries.into_iter().filter(|&e| text(vm, e, E_TYPE) == ty).collect();
        if !matching.is_empty() {
            h.perf.borrow_mut().observers[i].buffer.extend(matching);
            queue_observer_task(vm, &h);
        }
    }
    Ok(Value::Undefined)
}

// ---- Resource Timing ----

/// Start a resource timing record for request `id` (Fetch's timing info "start time").
pub fn begin_resource(h: &Host, id: u64, url: &bb_url::Url, initiator: &'static str, origin: String) {
    if !matches!(url.scheme(), "http" | "https") {
        return;
    }
    let start = h.now();
    let same_origin = url.origin().serialize() == origin;
    h.perf.borrow_mut().records.insert(
        id,
        ResourceRecord {
            url: url.href(),
            origin,
            initiator,
            start,
            hop_start: start,
            redirects: 0,
            timing_allowed: true,
            same_origin,
            render_blocking: false,
        },
    );
}

/// The navigation of the frame of `container` (in window `h`'s document) was started by
/// the container itself (its src or srcdoc, or script in `h` navigating it).
pub fn container_navigation(h: &Host, container: bb_dom::NodeId) {
    h.perf.borrow_mut().container_initiated.insert(container);
}

/// A navigation of the frame of `container` starts (HTML "create navigation params by
/// fetching" step 10.3: a container-initiated one's request has the container's local
/// name as its initiator type). For an iframe, its pending resource-timing start time is
/// now (HTML §4.8.5 "process the iframe attributes").
pub fn begin_frame_navigation(
    h: &Host,
    container: bb_dom::NodeId,
    url: Option<&bb_url::Url>,
    initiator: &'static str,
) {
    let mut p = h.perf.borrow_mut();
    p.frame_fetch = None;
    p.frame_navs.remove(&container);
    if !p.container_initiated.remove(&container) {
        return;
    }
    let Some(url) = url.filter(|u| matches!(u.scheme(), "http" | "https")) else { return };
    let pending_start = (initiator == "iframe").then(|| h.now());
    p.frame_navs.insert(container, FrameNav { url: url.clone(), initiator, pending_start });
    drop(p);
    let id = h.next_fetch.get();
    h.next_fetch.set(id + 1);
    begin_resource(h, id, url, initiator, crate::frames::origin(h).serialize());
    h.perf.borrow_mut().frame_fetch = Some((id, container));
}

/// The frame navigation's fetch followed a redirect (see [`resource_redirect`]).
pub fn frame_navigation_redirect(h: &Host, headers: &[(String, String)], next: &bb_url::Url) {
    let id = h.perf.borrow().frame_fetch.map(|(id, _)| id);
    if let Some(id) = id {
        resource_redirect(h, id, headers, next);
    }
}

/// The frame navigation's fetch ended. A response that passes the timing allow check is
/// reported now (Fetch's "finalize and report timing"), and the iframe's fallback is no
/// longer needed (HTML "create navigation params by fetching" step 26); otherwise the
/// iframe reports its fallback entry at its load event.
pub fn end_frame_navigation(vm: &mut Vm, h: &Host, resp: Option<&crate::net::HttpResponse>) {
    let Some((id, container)) = h.perf.borrow_mut().frame_fetch.take() else { return };
    // A response that makes no document (a download: HTML "load a document" hands types it
    // doesn't render to external software) isn't reported at all.
    if let Some(resp) = resp {
        let content_type = header_values(&resp.headers, "content-type");
        if !crate::frames::renders_as_document(&content_type) {
            let mut p = h.perf.borrow_mut();
            p.records.remove(&id);
            p.frame_navs.remove(&container);
            return;
        }
    }
    let allowed = resp.is_some_and(|resp| {
        let p = h.perf.borrow();
        p.records
            .get(&id)
            .is_some_and(|r| r.timing_allowed && timing_allowed(&resp.headers, &r.origin, r.same_origin))
    });
    if !allowed {
        h.perf.borrow_mut().records.remove(&id);
        return;
    }
    if let Some(nav) = h.perf.borrow_mut().frame_navs.get_mut(&container) {
        nav.pending_start = None;
    }
    // A navigation's response isn't CORS-filtered (its mode is "navigate").
    finish_resource(vm, h, id, ResourceEnd { response: resp, headers: None, cors_same_origin: true });
}

/// HTML §4.8.5 "iframe load event steps" step 4: an iframe whose navigation wasn't
/// reported reports a fallback entry, from its pending resource-timing start time to now.
pub fn frame_load_fallback(vm: &mut Vm, h: &Host, container: bb_dom::NodeId) {
    let Some(nav) = h.perf.borrow_mut().frame_navs.remove(&container) else { return };
    let Some(start) = nav.pending_start else { return };
    let id = h.next_fetch.get();
    h.next_fetch.set(id + 1);
    begin_resource(h, id, &nav.url, nav.initiator, crate::frames::origin(h).serialize());
    if let Some(r) = h.perf.borrow_mut().records.get_mut(&id) {
        r.start = start;
        r.hop_start = start;
        r.timing_allowed = false;
    }
    finish_resource(vm, h, id, ResourceEnd { response: None, headers: None, cors_same_origin: false });
}

/// Resource Timing's contentType: MIME Sniffing §4.7 "minimize a supported MIME type" of
/// the Content-Type value (§4.4 "parse a MIME type"; one that doesn't parse is "").
pub fn minimize_mime_type(value: &str) -> String {
    let http_ws = [' ', '\t', '\n', '\r'];
    let essence = value.trim_matches(http_ws).split(';').next().unwrap_or("").trim_end_matches(http_ws);
    let Some((ty, sub)) = essence.split_once('/') else { return String::new() };
    let token = |s: &str| !s.is_empty() && s.chars().all(is_tchar);
    if !token(ty) || !token(sub) {
        return String::new();
    }
    let (ty, sub) = (ty.to_ascii_lowercase(), sub.to_ascii_lowercase());
    let essence = format!("{ty}/{sub}");
    // §4.6 MIME type groups.
    const JAVASCRIPT: &[&str] = &[
        "application/ecmascript",
        "application/javascript",
        "application/x-ecmascript",
        "application/x-javascript",
        "text/ecmascript",
        "text/javascript",
        "text/javascript1.0",
        "text/javascript1.1",
        "text/javascript1.2",
        "text/javascript1.3",
        "text/javascript1.4",
        "text/javascript1.5",
        "text/jscript",
        "text/livescript",
        "text/x-ecmascript",
        "text/x-javascript",
    ];
    // The types this user agent supports (documents, style sheets and the images
    // bb-image decodes).
    const SUPPORTED: &[&str] = &[
        "text/html",
        "text/plain",
        "text/css",
        "image/png",
        "image/jpeg",
        "image/jpg",
        "image/pjpeg",
        "image/gif",
        "image/webp",
        "image/bmp",
        "image/x-icon",
        "image/vnd.microsoft.icon",
    ];
    if JAVASCRIPT.contains(&essence.as_str()) {
        "text/javascript".into()
    } else if sub.ends_with("+json") || essence == "application/json" || essence == "text/json" {
        "application/json".into()
    } else if essence == "image/svg+xml" {
        essence
    } else if sub.ends_with("+xml") || essence == "text/xml" || essence == "application/xml" {
        "application/xml".into()
    } else if SUPPORTED.contains(&essence.as_str()) {
        essence
    } else {
        String::new()
    }
}

/// Request `id` doesn't go to the network (it consumes a preloaded response): no entry.
pub fn discard_resource(h: &Host, id: u64) {
    h.perf.borrow_mut().records.remove(&id);
}

/// Request `id` was started by a render-blocking element (HTML "render-blocking").
pub fn set_render_blocking(h: &Host, id: u64) {
    if let Some(r) = h.perf.borrow_mut().records.get_mut(&id) {
        r.render_blocking = true;
    }
}

/// Resource Timing §4.5 "timing allow check" for one response.
pub(crate) fn timing_allowed(headers: &[(String, String)], origin: &str, same_origin: bool) -> bool {
    if same_origin {
        return true;
    }
    headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("timing-allow-origin"))
        .flat_map(|(_, v)| v.split(','))
        .map(|v| v.trim_matches([' ', '\t']))
        .any(|v| v == "*" || v == origin)
}

/// Request `id` followed a redirect from `resp`; the next hop starts now.
pub fn resource_redirect(h: &Host, id: u64, headers: &[(String, String)], next: &bb_url::Url) {
    let now = h.now();
    let mut p = h.perf.borrow_mut();
    let Some(r) = p.records.get_mut(&id) else { return };
    r.timing_allowed &= timing_allowed(headers, &r.origin, r.same_origin);
    r.same_origin &= next.origin().serialize() == r.origin;
    r.redirects += 1;
    r.hop_start = now;
}

/// What the end of a fetch tells its resource timing entry.
pub struct ResourceEnd<'a> {
    /// The final response, or None for a network error.
    pub response: Option<&'a crate::net::HttpResponse>,
    /// Its header list before CORS filtering (for the timing allow check), when it
    /// was filtered.
    pub headers: Option<&'a [(String, String)]>,
    /// The response is CORS-same-origin (its sizes, status and type are exposed).
    pub cors_same_origin: bool,
}

/// Resource Timing §4.6 "mark resource timing" for request `id`, ended as `end` says.
pub fn finish_resource(vm: &mut Vm, h: &Host, id: u64, end: ResourceEnd<'_>) {
    let Some(r) = h.perf.borrow_mut().records.remove(&id) else { return };
    let now = h.now().max(r.hop_start);
    let resp = end.response;
    let allowed = resp.is_some_and(|resp| {
        let headers = end.headers.unwrap_or(&resp.headers);
        r.timing_allowed && timing_allowed(headers, &r.origin, r.same_origin)
    });
    let timing = resp.and_then(|resp| resp.timing.clone()).unwrap_or_default();
    let fetch_start = if allowed { r.hop_start } else { r.start };
    let at = |offset: Option<f64>, default: f64| -> f64 {
        offset.map_or(default, |o| (r.hop_start + o).clamp(fetch_start, now))
    };
    let https = resp.map(|resp| resp.url.scheme() == "https").unwrap_or(false);
    let mut values: Vec<Value> = Vec::with_capacity(RESOURCE_ATTRS.len());
    let push_time = |values: &mut Vec<Value>, t: f64| values.push(Value::Number(coarsen(t)));
    values.push(js(r.initiator));
    values.push(js(if timing.from_cache && allowed { "cache" } else { "" }));
    values.push(js(if allowed { &timing.protocol } else { "" }));
    push_time(&mut values, 0.0); // workerStart: no service worker handled it.
    if allowed {
        let dls = at(timing.domain_lookup_start, fetch_start);
        let dle = at(timing.domain_lookup_end, dls);
        let cs = at(timing.connect_start, dle);
        let ce = at(timing.connect_end, cs);
        // A TLS connection that was reused (or whose handshake the transport didn't
        // report) counts from connectStart.
        let scs = if https { at(timing.secure_connection_start, cs) } else { 0.0 };
        let rs = at(timing.request_start, ce);
        let resp_start = at(timing.response_start, now).max(rs);
        let (redirect_start, redirect_end) =
            if r.redirects > 0 { (r.start, r.hop_start) } else { (0.0, 0.0) };
        for t in [
            redirect_start,
            redirect_end,
            fetch_start,
            dls,
            dle,
            cs,
            ce,
            scs,
            rs,
            resp_start,
            0.0,
            resp_start,
        ] {
            push_time(&mut values, t);
        }
    } else {
        for t in [0.0, 0.0, fetch_start, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0] {
            push_time(&mut values, t);
        }
    }
    push_time(&mut values, now);
    let exposed = end.cors_same_origin && resp.is_some();
    let (encoded, decoded) = match resp {
        Some(resp) if exposed => (timing.encoded_body_size as f64, resp.body.len() as f64),
        _ => (0.0, 0.0),
    };
    // transferSize: 0 for a cache hit or when timing isn't allowed; otherwise the body
    // plus 300 bytes standing for the headers.
    let transfer = if !allowed || timing.from_cache { 0.0 } else { encoded + 300.0 };
    values.push(Value::Number(transfer));
    values.push(Value::Number(encoded));
    values.push(Value::Number(decoded));
    values.push(Value::Number(if exposed { resp.map_or(0.0, |r| r.status as f64) } else { 0.0 }));
    values.push(js(if r.render_blocking { "blocking" } else { "non-blocking" }));
    let header = |name: &str| {
        resp.and_then(|resp| {
            resp.headers.iter().rfind(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone())
        })
    };
    let content_type = if exposed {
        header("content-type").map(|v| minimize_mime_type(&v)).unwrap_or_default()
    } else {
        String::new()
    };
    values.push(js(&content_type));
    let encoding = if exposed {
        header("content-encoding").unwrap_or_default().trim().to_string()
    } else {
        String::new()
    };
    values.push(js(&encoding));
    // Server Timing §5: the metrics, when the response passes the timing allow check.
    let metrics = match resp {
        Some(resp) if allowed => {
            parse_server_timing(&header_values(end.headers.unwrap_or(&resp.headers), "server-timing"))
        }
        _ => Vec::new(),
    };
    let list = server_timing_list(vm, h, &metrics);
    values.push(list);
    let start = coarsen(r.start);
    let o = new_entry(
        vm,
        h,
        C::PerformanceResourceTiming,
        None,
        &r.url,
        "resource",
        start,
        coarsen(now) - start,
        Value::Null,
    );
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots.extend(values);
    }
    queue_entry(vm, h, o, false);
    add_resource_entry(vm, h, o);
}

/// Resource Timing §4.3 "add a PerformanceResourceTiming entry".
fn add_resource_entry(vm: &mut Vm, h: &Host, entry: ObjRef) {
    let mut p = h.perf.borrow_mut();
    if p.resources.len() < p.resource_limit && !p.full_pending {
        p.resources.push(entry);
        return;
    }
    p.secondary.push(entry);
    if !p.full_pending {
        p.full_pending = true;
        drop(p);
        let f = bb_js::vm::realm::native(vm, "", 0, fire_buffer_full);
        h.tasks.borrow_mut().push_back(crate::host::Task::Call(
            Value::Object(f),
            Value::Undefined,
            Vec::new(),
        ));
    }
}

/// Resource Timing §4.3 "fire a buffer full event".
fn fire_buffer_full(vm: &mut Vm, _c: NativeCall) -> R {
    let h = host(vm)?;
    let perf = vm.get(vm.realm.global, &PropKey::lit("performance"))?;
    loop {
        let before = h.perf.borrow().secondary.len();
        if before == 0 {
            break;
        }
        let full = {
            let p = h.perf.borrow();
            p.resources.len() >= p.resource_limit
        };
        if full {
            if let Err(e) =
                crate::events::fire(vm, &h, perf.clone(), "resourcetimingbufferfull", false, false)
            {
                crate::events::report_exception(vm, e);
            }
        }
        // "copy secondary buffer".
        {
            let mut p = h.perf.borrow_mut();
            while !p.secondary.is_empty() && p.resources.len() < p.resource_limit {
                let e = p.secondary.remove(0);
                p.resources.push(e);
            }
        }
        let after = h.perf.borrow().secondary.len();
        if after >= before {
            let mut p = h.perf.borrow_mut();
            p.dropped_resources += p.secondary.len();
            p.secondary.clear();
            break;
        }
    }
    h.perf.borrow_mut().full_pending = false;
    Ok(Value::Undefined)
}

pub fn setup_resource_timing(vm: &mut Vm, proto: ObjRef) {
    for (i, name) in RESOURCE_ATTRS.iter().enumerate() {
        crate::idl::attr_with(
            vm,
            proto,
            name,
            resource_getter,
            None,
            vec![Value::Number((E_DETAIL + 1 + i) as f64)],
        );
    }
    // [Default] toJSON: PerformanceEntry's attributes, then its own.
    op(vm, proto, "toJSON", 0, |vm, c| {
        this_of(vm, &c.this, C::PerformanceResourceTiming)?;
        let Value::Object(e) = c.this else { return Ok(Value::Undefined) };
        let o = vm.new_object();
        for (name, i) in
            [("name", E_NAME), ("entryType", E_TYPE), ("startTime", E_START), ("duration", E_DURATION)]
        {
            let v = slot(vm, e, i);
            vm.create_data_property(o, PropKey::named(name), v)?;
        }
        for (i, name) in RESOURCE_ATTRS.iter().enumerate() {
            let v = slot(vm, e, E_DETAIL + 1 + i);
            vm.create_data_property(o, PropKey::named(name), v)?;
        }
        Ok(Value::Object(o))
    });
}

fn resource_getter(vm: &mut Vm, c: NativeCall) -> R {
    this_of(vm, &c.this, C::PerformanceResourceTiming)?;
    let Value::Object(e) = c.this else { return Ok(Value::Undefined) };
    let i = match crate::idl::callee_slots(vm, c.callee).first() {
        Some(Value::Number(n)) => *n as usize,
        _ => return Ok(Value::Undefined),
    };
    Ok(slot(vm, e, i))
}

// ---- Navigation Timing ----

/// The current time in milliseconds since the epoch, on `h`'s clock.
pub fn epoch_now(h: &Host) -> f64 {
    h.time_origin() + h.now()
}

/// A frame navigation from window `h` starts: its new document's time origin.
pub fn begin_navigation(h: &Host) {
    let mut p = h.perf.borrow_mut();
    p.nav_start = Some(epoch_now(h));
    p.nav_fetch = None;
}

/// The navigation `h` started fetched its document (`net::fetch_now_navigate`).
pub fn record_navigation_fetch(h: &Host, fetch: NavFetch) {
    h.perf.borrow_mut().nav_fetch = Some(fetch);
}

/// Window `child` shows the document of the navigation its parent `parent` started, of
/// type `kind`: its time origin becomes the navigation's start (High Resolution Time §4:
/// "the time origin is the navigation's start time"), and it keeps the fetch.
pub fn adopt_navigation(parent: &Host, child: &Host, kind: &'static str) {
    let (start, fetch) = {
        let mut p = parent.perf.borrow_mut();
        (p.nav_start.take(), p.nav_fetch.take())
    };
    let start = start.unwrap_or_else(|| epoch_now(parent));
    child.time_offset.set(start - child.embedder.time_origin_ms());
    let mut c = child.perf.borrow_mut();
    c.nav.kind = kind;
    c.nav.fetch = fetch;
}

/// Record load timing mark `m` as now on `h`'s clock (or `at`, on it). A document's
/// marks are set once: `document.open()` and `close()` don't move them.
pub fn mark(h: &Host, m: Mark, at: Option<f64>) {
    let t = coarsen(at.unwrap_or_else(|| h.now())).max(0.0);
    let Ok(mut p) = h.perf.try_borrow_mut() else { return };
    let slot = &mut p.nav.marks[m as usize];
    if *slot == 0.0 {
        *slot = t;
    }
}

/// The window's PerformanceNavigationTiming entry (Navigation Timing §7.2 "create the
/// navigation timing entry"), made on first use from the navigation's fetch.
pub fn nav_entry(vm: &mut Vm, h: &Host) -> Option<ObjRef> {
    if !is_window(h) {
        return None;
    }
    if let Some(e) = h.perf.borrow().nav.entry {
        return Some(e);
    }
    let fetch = h.perf.borrow().nav.fetch.clone();
    let origin = h.time_origin();
    // Epoch times on the window's clock (never before its origin: the navigation's start is
    // the origin itself, up to rounding).
    let rel = |t: f64| coarsen((t - origin).max(0.0) + 1e-6);
    let mut values: Vec<Value> = Vec::with_capacity(RESOURCE_ATTRS.len());
    let num = |values: &mut Vec<Value>, t: f64| values.push(Value::Number(t));
    match &fetch {
        Some(f) => {
            let timing = f.timing.clone().unwrap_or_default();
            let exposed = f.redirects > 0 && f.redirects_allowed;
            let fetch_start = if exposed { rel(f.hop_start) } else { rel(f.start) };
            let end = rel(f.end).max(fetch_start);
            let at = |offset: Option<f64>, default: f64| -> f64 {
                offset.map_or(default, |o| rel(f.hop_start + o).clamp(fetch_start, end))
            };
            values.push(js("navigation"));
            values.push(js(if timing.from_cache { "cache" } else { "" }));
            values.push(js(if timing.protocol.is_empty() { "http/1.1" } else { &timing.protocol }));
            num(&mut values, 0.0); // workerStart
            let (rs, re) = if exposed { (rel(f.start), rel(f.hop_start)) } else { (0.0, 0.0) };
            let dls = at(timing.domain_lookup_start, fetch_start);
            let dle = at(timing.domain_lookup_end, dls);
            let cs = at(timing.connect_start, dle);
            let ce = at(timing.connect_end, cs);
            let scs = if f.https { at(timing.secure_connection_start, cs) } else { 0.0 };
            let req = at(timing.request_start, ce);
            let resp = at(timing.response_start, end).max(req);
            for t in [rs, re, fetch_start, dls, dle, cs, ce, scs, req, resp, 0.0, resp, end] {
                num(&mut values, t);
            }
            let encoded = timing.encoded_body_size as f64;
            num(&mut values, if timing.from_cache { 0.0 } else { encoded + 300.0 });
            num(&mut values, encoded);
            num(&mut values, f.decoded as f64);
            num(&mut values, f.status as f64);
            values.push(js("non-blocking"));
            values.push(js(&f.content_type));
            values.push(js(&f.content_encoding));
            let metrics = parse_server_timing(&f.server_timing);
            let list = server_timing_list(vm, h, &metrics);
            values.push(list);
        }
        None => {
            // No fetch (about:blank, srcdoc, data:, or the embedder's own load): its
            // phases are all at the time origin.
            values.push(js("navigation"));
            values.push(js(""));
            values.push(js(""));
            for _ in 0..14 {
                num(&mut values, 0.0);
            }
            for _ in 0..4 {
                num(&mut values, 0.0);
            }
            values.push(js("non-blocking"));
            values.push(js(""));
            values.push(js(""));
            let list = server_timing_list(vm, h, &[]);
            values.push(list);
        }
    }
    let url = h.url.borrow().href();
    let o = new_entry(vm, h, C::PerformanceNavigationTiming, None, &url, "navigation", 0.0, 0.0, Value::Null);
    if let Some(ho) = vm.host_obj_mut(o) {
        ho.slots.extend(values);
    }
    h.perf.borrow_mut().nav.entry = Some(o);
    update_nav_duration(vm, h);
    Some(o)
}

/// The entry's duration is its loadEventEnd (0 before the load event ends).
fn update_nav_duration(vm: &mut Vm, h: &Host) {
    let (entry, end) = {
        let p = h.perf.borrow();
        (p.nav.entry, p.nav.marks[Mark::LoadEnd as usize])
    };
    if let Some(e) = entry {
        if let Some(ho) = vm.host_obj_mut(e) {
            if let Some(slot) = ho.slots.get_mut(E_DURATION) {
                *slot = Value::Number(end);
            }
        }
    }
}

/// The load event ended (HTML §13.2.7 "the end" step 9): the duration is known, and the
/// entry goes to observers (Navigation Timing §7.3 "queue the navigation timing entry").
pub fn navigation_done(vm: &mut Vm, h: &Host) {
    if !is_window(h) {
        return;
    }
    let Some(entry) = nav_entry(vm, h) else { return };
    update_nav_duration(vm, h);
    queue_entry(vm, h, entry, false);
}

fn nav_attr(h: &Host, name: &str) -> Value {
    let p = h.perf.borrow();
    let m = |x: Mark| Value::Number(p.nav.marks[x as usize]);
    match name {
        "unloadEventStart" => m(Mark::UnloadStart),
        "unloadEventEnd" => m(Mark::UnloadEnd),
        "domInteractive" => m(Mark::DomInteractive),
        "domContentLoadedEventStart" => m(Mark::DomContentLoadedStart),
        "domContentLoadedEventEnd" => m(Mark::DomContentLoadedEnd),
        "domComplete" => m(Mark::DomComplete),
        "loadEventStart" => m(Mark::LoadStart),
        "loadEventEnd" => m(Mark::LoadEnd),
        "type" => js(p.nav.kind),
        "redirectCount" => Value::Number(
            p.nav.fetch.as_ref().filter(|f| f.redirects_allowed).map_or(0.0, |f| f.redirects as f64),
        ),
        "criticalCHRestart" | "activationStart" => Value::Number(0.0),
        _ => Value::Null,
    }
}

fn nav_getter(vm: &mut Vm, c: NativeCall) -> R {
    this_of(vm, &c.this, C::PerformanceNavigationTiming)?;
    let i = match crate::idl::callee_slots(vm, c.callee).first() {
        Some(Value::Number(n)) => *n as usize,
        _ => return Ok(Value::Undefined),
    };
    let h = host(vm)?;
    Ok(nav_attr(&h, NAV_ATTRS[i]))
}

pub fn setup_navigation_timing(vm: &mut Vm, proto: ObjRef) {
    for (i, name) in NAV_ATTRS.iter().enumerate() {
        crate::idl::attr_with(vm, proto, name, nav_getter, None, vec![Value::Number(i as f64)]);
    }
    // [Default] toJSON: the inherited attributes, then its own.
    op(vm, proto, "toJSON", 0, |vm, c| {
        this_of(vm, &c.this, C::PerformanceNavigationTiming)?;
        let Value::Object(e) = c.this else { return Ok(Value::Undefined) };
        let h = host(vm)?;
        let o = vm.new_object();
        for (name, i) in
            [("name", E_NAME), ("entryType", E_TYPE), ("startTime", E_START), ("duration", E_DURATION)]
        {
            let v = slot(vm, e, i);
            vm.create_data_property(o, PropKey::named(name), v)?;
        }
        for (i, name) in RESOURCE_ATTRS.iter().enumerate() {
            let v = slot(vm, e, E_DETAIL + 1 + i);
            vm.create_data_property(o, PropKey::named(name), v)?;
        }
        for name in NAV_ATTRS {
            let v = nav_attr(&h, name);
            vm.create_data_property(o, PropKey::named(name), v)?;
        }
        Ok(Value::Object(o))
    });
}

/// PerformanceTiming's attributes (Navigation Timing §8.1), and whether each is 0 when
/// its relative time is (an optional moment); the others always happened.
const LEGACY_TIMING: &[(&str, bool)] = &[
    ("navigationStart", false),
    ("unloadEventStart", true),
    ("unloadEventEnd", true),
    ("redirectStart", true),
    ("redirectEnd", true),
    ("fetchStart", false),
    ("domainLookupStart", false),
    ("domainLookupEnd", false),
    ("connectStart", false),
    ("connectEnd", false),
    ("secureConnectionStart", true),
    ("requestStart", false),
    ("responseStart", false),
    ("responseEnd", false),
    ("domLoading", false),
    ("domInteractive", true),
    ("domContentLoadedEventStart", true),
    ("domContentLoadedEventEnd", true),
    ("domComplete", true),
    ("loadEventStart", true),
    ("loadEventEnd", true),
];

/// A PerformanceTiming attribute: the moment as milliseconds since the epoch (an integer),
/// or 0 for an optional moment that hasn't happened.
fn legacy_value(vm: &mut Vm, h: &Host, name: &str) -> f64 {
    let Some(entry) = nav_entry(vm, h) else { return 0.0 };
    let relative = match name {
        "navigationStart" => 0.0,
        "domLoading" => {
            // When the document was created: its response's end.
            let i = RESOURCE_ATTRS.iter().position(|a| *a == "responseEnd").unwrap_or(0);
            num(vm, entry, E_DETAIL + 1 + i)
        }
        _ => match RESOURCE_ATTRS.iter().position(|a| *a == name) {
            Some(i) => num(vm, entry, E_DETAIL + 1 + i),
            None => match nav_attr(h, name) {
                Value::Number(n) => n,
                _ => 0.0,
            },
        },
    };
    let optional = LEGACY_TIMING.iter().find(|(n, _)| *n == name).is_some_and(|(_, o)| *o);
    // Redirects happened when they're counted (the first starts at the origin itself).
    let happened = match name {
        "redirectStart" | "redirectEnd" => {
            matches!(nav_attr(h, "redirectCount"), Value::Number(n) if n > 0.0)
        }
        _ => relative > 0.0,
    };
    if optional && !happened {
        return 0.0;
    }
    (h.time_origin() + relative).floor()
}

fn legacy_getter(vm: &mut Vm, c: NativeCall) -> R {
    this_of(vm, &c.this, C::PerformanceTiming)?;
    let i = match crate::idl::callee_slots(vm, c.callee).first() {
        Some(Value::Number(n)) => *n as usize,
        _ => return Ok(Value::Undefined),
    };
    let h = host(vm)?;
    Ok(Value::Number(legacy_value(vm, &h, LEGACY_TIMING[i].0)))
}

pub fn setup_timing(vm: &mut Vm, proto: ObjRef) {
    for (i, (name, _)) in LEGACY_TIMING.iter().enumerate() {
        crate::idl::attr_with(vm, proto, name, legacy_getter, None, vec![Value::Number(i as f64)]);
    }
    op(vm, proto, "toJSON", 0, |vm, c| {
        this_of(vm, &c.this, C::PerformanceTiming)?;
        let h = host(vm)?;
        let o = vm.new_object();
        for (name, _) in LEGACY_TIMING {
            let v = legacy_value(vm, &h, name);
            vm.create_data_property(o, PropKey::named(name), Value::Number(v))?;
        }
        Ok(Value::Object(o))
    });
}

/// PerformanceNavigation's type (Navigation Timing §8.2).
fn legacy_type(h: &Host) -> f64 {
    match h.perf.borrow().nav.kind {
        "navigate" => 0.0,
        "reload" => 1.0,
        "back_forward" => 2.0,
        _ => 255.0,
    }
}

fn legacy_redirects(h: &Host) -> Value {
    nav_attr(h, "redirectCount")
}

pub fn setup_navigation(vm: &mut Vm, proto: ObjRef, ctor: ObjRef) {
    for (name, v) in
        [("TYPE_NAVIGATE", 0.0), ("TYPE_RELOAD", 1.0), ("TYPE_BACK_FORWARD", 2.0), ("TYPE_RESERVED", 255.0)]
    {
        crate::idl::constant(vm, ctor, name, Value::Number(v));
        crate::idl::constant(vm, proto, name, Value::Number(v));
    }
    attr(
        vm,
        proto,
        "type",
        |vm, c| {
            this_of(vm, &c.this, C::PerformanceNavigation)?;
            let h = host(vm)?;
            Ok(Value::Number(legacy_type(&h)))
        },
        None,
    );
    attr(
        vm,
        proto,
        "redirectCount",
        |vm, c| {
            this_of(vm, &c.this, C::PerformanceNavigation)?;
            let h = host(vm)?;
            Ok(legacy_redirects(&h))
        },
        None,
    );
    op(vm, proto, "toJSON", 0, |vm, c| {
        this_of(vm, &c.this, C::PerformanceNavigation)?;
        let h = host(vm)?;
        let o = vm.new_object();
        vm.create_data_property(o, PropKey::lit("type"), Value::Number(legacy_type(&h)))?;
        let r = legacy_redirects(&h);
        vm.create_data_property(o, PropKey::lit("redirectCount"), r)?;
        Ok(Value::Object(o))
    });
}

/// `performance.timing` and `performance.navigation` ([SameObject], windows only).
fn legacy_object(vm: &mut Vm, h: &Host, class: C) -> Value {
    let cached = {
        let p = h.perf.borrow();
        if class == C::PerformanceTiming {
            p.nav.timing
        } else {
            p.nav.navigation
        }
    };
    if let Some(o) = cached {
        return Value::Object(o);
    }
    let o = vm.new_host_object(Some(h.proto(class)), class as u32, 0, false);
    let mut p = h.perf.borrow_mut();
    if class == C::PerformanceTiming {
        p.nav.timing = Some(o);
    } else {
        p.nav.navigation = Some(o);
    }
    Value::Object(o)
}

// ---- Server Timing ----

/// A header's values in a header list, joined with commas (Fetch "get, decode, and split"
/// combines them the same way).
pub(crate) fn header_values(headers: &[(String, String)], name: &str) -> String {
    headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
        .collect::<Vec<_>>()
        .join(",")
}

/// A Server-Timing metric: name, duration and description.
pub type ServerMetric = (String, f64, String);

fn is_tchar(c: char) -> bool {
    c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c)
}

/// Server Timing §3 and §5 "parse a Server-Timing header field": metrics separated by
/// commas, each a token name and `;`-separated parameters; the first `dur` (a number,
/// else 0) and `desc` (a token or quoted string) count, and anything else up to the next
/// `;` or `,` is skipped.
pub fn parse_server_timing(value: &str) -> Vec<ServerMetric> {
    let chars: Vec<char> = value.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    let ows = |i: &mut usize| {
        while *i < chars.len() && (chars[*i] == ' ' || chars[*i] == '\t') {
            *i += 1;
        }
    };
    let token = |i: &mut usize| -> String {
        let start = *i;
        while *i < chars.len() && is_tchar(chars[*i]) {
            *i += 1;
        }
        chars[start..*i].iter().collect()
    };
    // Skip to the next `;` or `,` (outside a quoted string).
    let skip = |i: &mut usize| {
        while *i < chars.len() && chars[*i] != ';' && chars[*i] != ',' {
            if chars[*i] == '"' {
                *i += 1;
                while *i < chars.len() && chars[*i] != '"' {
                    if chars[*i] == '\\' {
                        *i += 1;
                    }
                    *i += 1;
                }
            }
            *i += 1;
        }
    };
    while i < chars.len() {
        ows(&mut i);
        let name = token(&mut i);
        let (mut dur, mut desc): (Option<f64>, Option<String>) = (None, None);
        loop {
            ows(&mut i);
            skip(&mut i);
            if i >= chars.len() || chars[i] == ',' {
                break;
            }
            // A parameter.
            i += 1;
            ows(&mut i);
            let param = token(&mut i).to_ascii_lowercase();
            ows(&mut i);
            let mut v = String::new();
            if i < chars.len() && chars[i] == '=' {
                i += 1;
                ows(&mut i);
                if i < chars.len() && chars[i] == '"' {
                    // A quoted string; one without its closing quote is empty.
                    i += 1;
                    let mut text = String::new();
                    let mut closed = false;
                    while i < chars.len() {
                        match chars[i] {
                            '"' => {
                                closed = true;
                                i += 1;
                                break;
                            }
                            '\\' if i + 1 < chars.len() => {
                                text.push(chars[i + 1]);
                                i += 2;
                            }
                            '\\' => i += 1,
                            c => {
                                text.push(c);
                                i += 1;
                            }
                        }
                    }
                    if closed {
                        v = text;
                    }
                } else {
                    v = token(&mut i);
                }
            }
            match param.as_str() {
                "dur" if dur.is_none() => dur = Some(parse_float(&v).unwrap_or(0.0)),
                "desc" if desc.is_none() => desc = Some(v),
                _ => {}
            }
        }
        if !name.is_empty() {
            out.push((name, dur.unwrap_or(0.0), desc.unwrap_or_default()));
        }
        // Past the comma.
        i += 1;
    }
    out
}

/// HTML §2.3.4.3 "rules for parsing floating-point number values" (None for an error).
fn parse_float(s: &str) -> Option<f64> {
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
    s[..i].parse::<f64>().ok().filter(|n| n.is_finite())
}

/// The entry's `serverTiming`: a frozen array of PerformanceServerTiming objects.
fn server_timing_list(vm: &mut Vm, h: &Host, metrics: &[ServerMetric]) -> Value {
    let mut items = Vec::with_capacity(metrics.len());
    for (name, dur, desc) in metrics {
        let o = vm.new_host_object(
            Some(h.proto(C::PerformanceServerTiming)),
            C::PerformanceServerTiming as u32,
            0,
            false,
        );
        if let Some(ho) = vm.host_obj_mut(o) {
            ho.slots = vec![js(name), Value::Number(*dur), js(desc)];
        }
        items.push(Value::Object(o));
    }
    let a = vm.new_array(items);
    let _ = vm.set_integrity(a, true);
    Value::Object(a)
}

pub fn setup_server_timing(vm: &mut Vm, proto: ObjRef) {
    fn field(vm: &mut Vm, c: &NativeCall, i: usize) -> R {
        this_of(vm, &c.this, C::PerformanceServerTiming)?;
        let Value::Object(o) = c.this else { return Ok(Value::Undefined) };
        Ok(slot(vm, o, i))
    }
    attr(vm, proto, "name", |vm, c| field(vm, &c, 0), None);
    attr(vm, proto, "duration", |vm, c| field(vm, &c, 1), None);
    attr(vm, proto, "description", |vm, c| field(vm, &c, 2), None);
    op(vm, proto, "toJSON", 0, |vm, c| {
        this_of(vm, &c.this, C::PerformanceServerTiming)?;
        let Value::Object(e) = c.this else { return Ok(Value::Undefined) };
        let o = vm.new_object();
        for (i, name) in ["name", "duration", "description"].into_iter().enumerate() {
            let v = slot(vm, e, i);
            vm.create_data_property(o, PropKey::named(name), v)?;
        }
        Ok(Value::Object(o))
    });
}

// ---- Paint Timing ----

/// Paint Timing §4.3 "report paint timing": a PerformancePaintTiming entry named `name`
/// (first-paint or first-contentful-paint) at `time`, added to the performance entry buffer
/// and queued to observers. Its paintTime is that time; presentationTime is null (the
/// embedder doesn't say when the frame was shown).
pub fn paint_entry(vm: &mut Vm, h: &Host, name: &str, time: f64) {
    let e = new_entry(vm, h, C::PerformancePaintTiming, None, name, "paint", time, 0.0, Value::Null);
    if let Some(ho) = vm.host_obj_mut(e) {
        ho.slots.push(Value::Number(time));
        ho.slots.push(Value::Null);
    }
    queue_entry(vm, h, e, true);
}

pub fn setup_paint_timing(vm: &mut Vm, proto: ObjRef) {
    fn field(vm: &mut Vm, c: &NativeCall, i: usize) -> R {
        this_of(vm, &c.this, C::PerformancePaintTiming)?;
        let Value::Object(o) = c.this else { return Ok(Value::Undefined) };
        Ok(slot(vm, o, E_DETAIL + 1 + i))
    }
    // The PaintTimingMixin.
    attr(vm, proto, "paintTime", |vm, c| field(vm, &c, 0), None);
    attr(vm, proto, "presentationTime", |vm, c| field(vm, &c, 1), None);
    op(vm, proto, "toJSON", 0, |vm, c| {
        this_of(vm, &c.this, C::PerformancePaintTiming)?;
        let Value::Object(e) = c.this else { return Ok(Value::Undefined) };
        let o = vm.new_object();
        for (name, i) in [
            ("name", E_NAME),
            ("entryType", E_TYPE),
            ("startTime", E_START),
            ("duration", E_DURATION),
            ("paintTime", E_DETAIL + 1),
            ("presentationTime", E_DETAIL + 2),
        ] {
            let v = slot(vm, e, i);
            vm.create_data_property(o, PropKey::named(name), v)?;
        }
        Ok(Value::Object(o))
    });
}

#[cfg(test)]
mod tests {
    use super::{minimize_mime_type, parse_server_timing};

    #[test]
    fn mime_types_are_minimized() {
        for (input, output) in [
            ("application/x-javascript", "text/javascript"),
            ("TEXT/JavaScript1.5; charset=utf-8", "text/javascript"),
            ("application/ld+json", "application/json"),
            ("text/json", "application/json"),
            ("image/svg+xml", "image/svg+xml"),
            ("text/xml", "application/xml"),
            ("font/example+xml", "application/xml"),
            (" text/html ;charset=gbk", "text/html"),
            ("image/jpg", "image/jpg"),
            ("image/jpe", ""),
            ("application/octet-stream", ""),
            ("text", ""),
            ("te xt/html", ""),
        ] {
            assert_eq!(minimize_mime_type(input), output, "{input}");
        }
    }

    fn p(s: &str) -> Vec<(String, f64, String)> {
        parse_server_timing(s)
    }

    #[test]
    fn server_timing_parsing() {
        assert!(p("").is_empty());
        assert_eq!(
            p("metric;dur=123.4;desc=description"),
            vec![("metric".into(), 123.4, "description".into())]
        );
        assert_eq!(p("metric;dur=\"123.4\""), vec![("metric".into(), 123.4, "".into())]);
        assert_eq!(
            p("metric;desc=\"descr;,=iption\";dur=123.4"),
            vec![("metric".into(), 123.4, "descr;,=iption".into())]
        );
        assert_eq!(p("metric , "), vec![("metric".into(), 0.0, "".into())]);
        assert_eq!(p("m1,m2 ,m3, m4 , m5").len(), 5);
        assert_eq!(p("metric;desc=\"\\\\\""), vec![("metric".into(), 0.0, "\\".into())]);
        assert_eq!(p("metric;desc=\"\\\"\""), vec![("metric".into(), 0.0, "\"".into())]);
        assert_eq!(p("metric;desc=\"\\\""), vec![("metric".into(), 0.0, "".into())]);
        assert_eq!(p("metric;desc=\"\"\"\""), vec![("metric".into(), 0.0, "".into())]);
        assert_eq!(p("metric;DuR=123.4;DeSc=d"), vec![("metric".into(), 123.4, "d".into())]);
        assert_eq!(p("metric;dur=foo;dur=567.8"), vec![("metric".into(), 0.0, "".into())]);
        assert_eq!(p("m1;foo=bar;desc=d;foo=bar;dur=1;foo=bar,m2").len(), 2);
        assert_eq!(p("metric;desc=d1 d2;dur=123.4"), vec![("metric".into(), 123.4, "d1".into())]);
        assert_eq!(p("metric==   \"\"foo;dur=123.4"), vec![("metric".into(), 123.4, "".into())]);
        assert_eq!(p("metric;dur foo=12"), vec![("metric".into(), 0.0, "".into())]);
        assert_eq!(p("metric;foo dur=12"), vec![("metric".into(), 0.0, "".into())]);
        for s in ["=", "[", ";", ",", "=;", ";=", "=,", ",=", ";,", ",;", "=;,", " "] {
            assert!(p(s).is_empty(), "{s}");
        }
        assert_eq!(p("metric;\tdesc=\ttabs\t;dur=\t42\t"), vec![("metric".into(), 42.0, "tabs".into())]);
    }
}
