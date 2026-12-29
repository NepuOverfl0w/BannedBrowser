//! The img element's image data (HTML §4.8.4.3 "update the image data", §4.8.4.4 the
//! img element's IDL attributes and decode()).
//!
//! Each img element of a window's document has a current request: its state, its URL and,
//! once available, its natural size and pixels. A relevant mutation (the element gets or
//! changes its src, srcset, crossorigin or referrerpolicy, or arrives from another
//! document) starts a new request; a queued task fetches it through the Fetch layer (an
//! image the embedder already decoded is used as it is), its bytes are decoded with
//! bb-image, and `load` or `error` fires at the element. Images whose requests
//! are in flight delay the document's load event (§8.4.? "delay the load event").
//!
//! A `crossorigin` attribute makes the request a CORS request (HTML §2.5.4); an image from
//! an opaque response is CORS-cross-origin and taints the canvases it is drawn on.
//!
//! Not implemented: `<picture>` sources, `sizes`-based srcset selection (a srcset's 1x or
//! first candidate is used), the list of available images, lazy loading, and the pending
//! request (a new request replaces the current one at once).

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use bb_dom::NodeId;
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::{JsResult, Value, Vm};

use crate::class::C;
use crate::host::{js, this_node, with_doc, wrap, Host, NodeRef, Task};
use crate::idl::{attr, op};

type R = JsResult<Value>;

/// A request's state (HTML §4.8.4.3 "image request" states; "partially available" isn't
/// observable here, as images arrive decoded or not at all).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Unavailable,
    Complete,
    Broken,
}

/// An img element's current request.
pub struct Request {
    pub state: State,
    /// Its current URL ("" before any).
    pub url: String,
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA, once complete.
    pub pixels: Option<Rc<Vec<u8>>>,
    /// The pixels' colour space (None: sRGB).
    pub profile: Option<Arc<bb_image::color::Profile>>,
    /// The image is CORS-cross-origin (HTML §2.5.4): drawing it taints a canvas.
    pub cross_origin: bool,
    /// Which run of "update the image data" this is (a later run supersedes the task).
    generation: u64,
    /// decode() promises waiting for this request: (resolve, reject).
    decodes: Vec<(Value, Value)>,
    /// A run that selected no image (or an unparsable URL): its task makes the request
    /// broken, firing error when this is true.
    failure: Option<bool>,
}

/// The img elements' requests of a window, by node.
#[derive(Default)]
pub struct Images {
    requests: HashMap<u64, Request>,
    next: u64,
    /// Image loads in flight (each delays the load event).
    pub pending: u32,
    /// The load event waits for the pending images.
    pub load_waiting: bool,
}

impl Images {
    pub fn trace(&self, out: &mut Vec<ObjRef>) {
        for r in self.requests.values() {
            for (a, b) in &r.decodes {
                for v in [a, b] {
                    if let Value::Object(o) = v {
                        out.push(*o);
                    }
                }
            }
        }
    }

    /// The current request of img `n`, if it ever had one.
    pub fn get(&self, n: NodeRef) -> Option<&Request> {
        self.requests.get(&n.pack())
    }

    /// The sizes of the images that have arrived, by URL (None: broken), for an embedder that lays
    /// the page out but leaves loading them to Fetch.
    pub fn sizes(&self) -> std::collections::BTreeMap<String, Option<(u32, u32)>> {
        let one = |r: &Request| match r.state {
            State::Complete => Some((r.url.clone(), Some((r.width, r.height)))),
            State::Broken => Some((r.url.clone(), None)),
            State::Unavailable => None,
        };
        self.requests.values().filter_map(one).collect()
    }

    /// How many img elements have a complete current request (Paint Timing's change check).
    pub fn completed(&self) -> usize {
        self.requests.values().filter(|r| r.state == State::Complete).count()
    }
}

/// Whether img `n` has an available image (its current request is complete and has pixels).
pub fn available(h: &Host, n: NodeRef) -> bool {
    natural(h, n).is_some_and(|(w, ht)| w > 0 && ht > 0)
}

/// A srcset's URL to use: its 1x (or density-less) candidate, else its first (HTML
/// §4.8.4.3.? "parse a srcset attribute", without sizes or the viewport).
fn srcset_url(srcset: &str) -> Option<String> {
    let mut first = None;
    for candidate in srcset.split(',') {
        let mut parts = candidate.split_ascii_whitespace();
        let Some(url) = parts.next() else { continue };
        let descriptor = parts.next();
        if first.is_none() {
            first = Some(url.to_string());
        }
        if descriptor.is_none() || descriptor == Some("1x") {
            return Some(url.to_string());
        }
    }
    first
}

/// HTML §4.8.4.3 "update the image data" for img `n` (a relevant mutation happened).
pub fn update(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<()> {
    // Only a window's own document is fully active.
    if n.doc != h.main() {
        return Ok(());
    }
    let (is_img, src, srcset) = with_doc(vm, h, n.doc, |d| {
        (
            d.is_html(n.id, "img"),
            d.attr(n.id, "src").map(str::to_string),
            d.attr(n.id, "srcset").map(str::to_string),
        )
    })?;
    if !is_img {
        return Ok(());
    }
    let selected = srcset.as_deref().and_then(srcset_url).or(src.clone());
    let base = crate::host::base_url(h, n.doc);
    let url =
        selected.as_deref().filter(|s| !s.is_empty()).map(|s| bb_url::Url::parse_with_base(s, Some(&base)));
    let mut images = h.images.borrow_mut();
    images.next += 1;
    let generation = images.next;
    // The current request changes: decode() promises waiting for it fail (§4.8.4.4).
    let superseded =
        images.requests.get_mut(&n.pack()).map(|r| std::mem::take(&mut r.decodes)).unwrap_or_default();
    let request = images.requests.entry(n.pack()).or_insert(Request {
        state: State::Unavailable,
        url: String::new(),
        width: 0,
        height: 0,
        pixels: None,
        profile: None,
        cross_origin: false,
        generation,
        decodes: Vec::new(),
        failure: None,
    });
    request.generation = generation;
    request.width = 0;
    request.height = 0;
    request.pixels = None;
    request.profile = None;
    request.cross_origin = false;
    request.failure = None;
    match url {
        Some(Ok(url)) => {
            request.state = State::Unavailable;
            request.url = url.href();
            images.pending += 1;
            drop(images);
            h.tasks.borrow_mut().push_back(Task::ImageLoad(n, generation));
        }
        // Step 9 (no selected source) and an unparsable URL: the old image is gone now (a
        // canvas sees an image that isn't decodable); the request becomes broken in the
        // queued steps, with an error event only for a src or srcset (or a bad URL).
        None | Some(Err(_)) => {
            request.state = State::Unavailable;
            request.url = match url {
                Some(Err(_)) => selected.unwrap_or_default(),
                _ => String::new(),
            };
            request.failure = Some(matches!(url, Some(Err(_))) || src.is_some() || srcset.is_some());
            // Every queued image task counts until it runs (a superseded one too).
            images.pending += 1;
            drop(images);
            h.tasks.borrow_mut().push_back(Task::ImageLoad(n, generation));
        }
    }
    reject_decodes(vm, superseded);
    Ok(())
}

fn reject_decodes(vm: &mut Vm, decodes: Vec<(Value, Value)>) {
    for (_, reject) in decodes {
        let e = crate::exception::make(vm, "EncodingError", "the image request changed or failed");
        let _ = vm.call(&reject, Value::Undefined, vec![e]);
    }
}

/// The document is aborted (HTML §7.4.2.4): the image requests that wait to start fail, like
/// those in flight.
pub fn stop_queued(h: &Host) {
    let mut images = h.images.borrow_mut();
    for t in h.tasks.borrow().iter() {
        if let Task::ImageLoad(n, generation) = t {
            if let Some(r) = images.requests.get_mut(&n.pack()).filter(|r| r.generation == *generation) {
                r.failure.get_or_insert(true);
            }
        }
    }
}

/// The image load task: start fetching the request's URL (an image the embedder already
/// decoded, such as one the page's layout loaded, is used as it is).
pub fn run_load(vm: &mut Vm, h: &Rc<Host>, n: NodeRef, generation: u64) -> JsResult<()> {
    let failed = {
        let mut images = h.images.borrow_mut();
        match images.requests.get_mut(&n.pack()).filter(|r| r.generation == generation) {
            Some(r) => r.failure.take().map(|fire| (fire, std::mem::take(&mut r.decodes))),
            None => None,
        }
    };
    if let Some((fire, decodes)) = failed {
        {
            let mut images = h.images.borrow_mut();
            images.pending = images.pending.saturating_sub(1);
            if let Some(r) = images.requests.get_mut(&n.pack()) {
                r.state = State::Broken;
            }
        }
        reject_decodes(vm, decodes);
        let fired = if fire {
            let target = wrap(vm, h, n)?;
            crate::events::fire(vm, h, target, "error", false, false).map(|_| ())
        } else {
            Ok(())
        };
        finish_waiting_load(vm, h);
        return fired;
    }
    let current = {
        let images = h.images.borrow();
        images.requests.get(&n.pack()).filter(|r| r.generation == generation).map(|r| r.url.clone())
    };
    let Some(url) = current.as_deref().and_then(|u| bb_url::Url::parse(u).ok()) else {
        // Superseded by a later run: this load is over.
        h.images.borrow_mut().pending -= 1;
        finish_waiting_load(vm, h);
        return Ok(());
    };
    // HTML §2.5.4: the crossorigin attribute's state (missing: no CORS; "use-credentials":
    // include credentials; anything else is the anonymous state).
    let (policy, cors) = with_doc(vm, h, n.doc, |d| {
        let policy = d.attr(n.id, "referrerpolicy").unwrap_or("").to_ascii_lowercase();
        let cors = d.attr(n.id, "crossorigin").map(|v| {
            if v.eq_ignore_ascii_case("use-credentials") {
                "include"
            } else {
                "same-origin"
            }
        });
        (policy, cors)
    })?;
    // An image the embedder already loaded and decoded came without CORS: usable unless
    // the element asks for a CORS request or a service worker controls the window (its
    // requests go to the worker), and CORS-cross-origin unless its origin is ours.
    // (One that a policy is violated by goes through `net::start`, which says so.)
    let request = crate::csp::Request::plain(&url, "image", false);
    let violates = !crate::violation::policies(h).violated_by(&request).is_empty();
    if h.embedder.preloads_images() && cors.is_none() && !violates && !crate::service_worker::controlled(h) {
        if let Some(decoded) = h.embedder.image_bitmap(&url) {
            let cross = url.scheme() != "data"
                && !crate::frames::FrameOrigin::of_url(&url).same(&crate::frames::origin(h));
            return finish(vm, h, n, generation, Some(decoded), cross);
        }
    }
    crate::net::start_image(vm, h, url, policy, cors, n, generation);
    Ok(())
}

/// The image request's response arrived (HTML §4.8.4.3 step 26 "process response"): decode
/// it. A network error, a status that isn't ok or bytes that don't decode make it broken.
pub fn fetched(
    vm: &mut Vm,
    h: &Rc<Host>,
    n: NodeRef,
    generation: u64,
    result: Result<crate::net::HttpResponse, String>,
    cross_origin: bool,
) -> JsResult<()> {
    let decoded = match result {
        // An opaque response (a cross-origin no-cors image a service worker passed on) hides
        // its status as 0; its body is still the image.
        Ok(resp) if resp.status == 0 || (200..300).contains(&resp.status) => {
            bb_image::decode_tagged(&resp.body).ok()
        }
        _ => None,
    };
    finish(vm, h, n, generation, decoded, cross_origin)
}

/// The request of run `generation` is done: it becomes complete or broken, `load` or `error`
/// fires at the element, its decode() promises settle, and the load event may go ahead.
fn finish(
    vm: &mut Vm,
    h: &Rc<Host>,
    n: NodeRef,
    generation: u64,
    decoded: Option<bb_image::Image>,
    cross_origin: bool,
) -> JsResult<()> {
    let mut outcome = None;
    {
        let mut images = h.images.borrow_mut();
        images.pending = images.pending.saturating_sub(1);
        if let Some(r) = images.requests.get_mut(&n.pack()).filter(|r| r.generation == generation) {
            let decodes = std::mem::take(&mut r.decodes);
            match decoded {
                Some(img) if img.width > 0 && img.height > 0 => {
                    r.state = State::Complete;
                    r.width = img.width;
                    r.height = img.height;
                    r.pixels = Some(Rc::new(img.pixels().to_vec()));
                    r.profile = img.profile;
                    r.cross_origin = cross_origin;
                    outcome = Some((true, decodes));
                }
                _ => {
                    r.state = State::Broken;
                    outcome = Some((false, decodes));
                }
            }
        }
    }
    let mut fired = Ok(());
    if let Some((ok, decodes)) = outcome {
        let target = wrap(vm, h, n)?;
        fired =
            crate::events::fire(vm, h, target, if ok { "load" } else { "error" }, false, false).map(|_| ());
        if ok {
            for (resolve, _) in decodes {
                let _ = vm.call(&resolve, Value::Undefined, vec![Value::Undefined]);
            }
        } else {
            reject_decodes(vm, decodes);
        }
    }
    finish_waiting_load(vm, h);
    fired
}

/// The document's load event, held back while images load (HTML "delay the load event").
pub fn hold_load(h: &Host) -> bool {
    let mut images = h.images.borrow_mut();
    if images.pending > 0 {
        images.load_waiting = true;
        return true;
    }
    false
}

fn finish_waiting_load(vm: &mut Vm, h: &Host) {
    let fire = {
        let mut images = h.images.borrow_mut();
        let fire = images.pending == 0 && images.load_waiting;
        if fire {
            images.load_waiting = false;
        }
        fire
    };
    if fire {
        crate::loader::fire_load(vm, h);
    }
}

/// Start the image requests of the img elements the parser inserted into a window's
/// document (§4.8.4.3: an img created with a src or srcset updates its image data).
pub fn parsed(vm: &mut Vm, h: &Host, nodes: &[NodeId]) {
    let imgs: Vec<NodeId> = match with_doc(vm, h, h.main(), |d| {
        nodes
            .iter()
            .copied()
            .filter(|&id| {
                d.is_html(id, "img") && (d.attr(id, "src").is_some() || d.attr(id, "srcset").is_some())
            })
            .collect()
    }) {
        Ok(v) => v,
        Err(_) => return,
    };
    for id in imgs {
        let n = NodeRef { doc: h.main(), id };
        if h.images.borrow().get(n).is_none() {
            if let Err(e) = update(vm, h, n) {
                crate::events::report_exception(vm, e);
            }
        }
    }
}

/// An img (or a subtree with imgs) arrived in a window's document from another document
/// (its adopting steps): its image data is updated.
pub fn arrived(vm: &mut Vm, h: &Host, root: NodeRef) -> JsResult<()> {
    if root.doc != h.main() {
        return Ok(());
    }
    let imgs: Vec<NodeId> =
        with_doc(vm, h, h.main(), |d| d.descendants(root.id).filter(|&id| d.is_html(id, "img")).collect())?;
    for id in imgs {
        let n = NodeRef { doc: h.main(), id };
        if h.images.borrow().get(n).is_none() {
            update(vm, h, n)?;
        }
    }
    Ok(())
}

/// The pixels of img `n` for a canvas (HTML §4.12.5.1.? "check the usability of the
/// image argument"): Ok(None) when not fully decoded, InvalidStateError when broken.
#[allow(clippy::type_complexity)]
pub fn bitmap(
    vm: &mut Vm,
    h: &Host,
    n: NodeRef,
) -> JsResult<Option<(u32, u32, Rc<Vec<u8>>, Option<Arc<bb_image::color::Profile>>)>> {
    let state =
        h.images.borrow().get(n).map(|r| (r.state, r.width, r.height, r.pixels.clone(), r.profile.clone()));
    match state {
        Some((State::Complete, w, ht, Some(px), profile)) if w > 0 && ht > 0 => {
            Ok(Some((w, ht, px, profile)))
        }
        Some((State::Broken, ..)) => crate::exception::throw(vm, "InvalidStateError", "the image is broken"),
        _ => Ok(None),
    }
}

fn img(vm: &mut Vm, c: &NativeCall) -> JsResult<(Rc<Host>, NodeRef)> {
    this_node(vm, &c.this, C::HTMLImageElement)
}

/// The natural (density-corrected) size of img `n`'s current request when available.
fn natural(h: &Host, n: NodeRef) -> Option<(u32, u32)> {
    h.images.borrow().get(n).filter(|r| r.state == State::Complete).map(|r| (r.width, r.height))
}

pub fn setup(vm: &mut Vm, proto: ObjRef) {
    // §4.8.4.4 complete.
    attr(
        vm,
        proto,
        "complete",
        |vm, c| {
            let (h, n) = img(vm, &c)?;
            let (src, srcset) = with_doc(vm, &h, n.doc, |d| {
                (d.attr(n.id, "src").map(str::to_string), d.attr(n.id, "srcset").map(str::to_string))
            })?;
            if srcset.is_none() && src.as_deref().is_none_or(str::is_empty) {
                return Ok(Value::Bool(true));
            }
            let state = h.images.borrow().get(n).map(|r| r.state);
            Ok(Value::Bool(matches!(state, Some(State::Complete | State::Broken))))
        },
        None,
    );
    for (name, height) in [("naturalWidth", false), ("naturalHeight", true)] {
        let f: bb_js::vm::heap::NativeFn = if height {
            |vm, c| {
                let (h, n) = img(vm, &c)?;
                Ok(Value::Number(natural(&h, n).map_or(0, |s| s.1) as f64))
            }
        } else {
            |vm, c| {
                let (h, n) = img(vm, &c)?;
                Ok(Value::Number(natural(&h, n).map_or(0, |s| s.0) as f64))
            }
        };
        attr(vm, proto, name, f, None);
    }
    attr(
        vm,
        proto,
        "currentSrc",
        |vm, c| {
            let (h, n) = img(vm, &c)?;
            let url = h.images.borrow().get(n).map(|r| r.url.clone()).unwrap_or_default();
            Ok(js(&url))
        },
        None,
    );
    // §4.8.4.4 width and height: the rendered size, else the natural size, else 0; setting
    // them sets the content attribute.
    for (name, height) in [("width", false), ("height", true)] {
        let get: bb_js::vm::heap::NativeFn =
            if height { |vm, c| dimension(vm, &c, true) } else { |vm, c| dimension(vm, &c, false) };
        let set: bb_js::vm::heap::NativeFn = if height {
            |vm, c| set_dimension(vm, &c, "height")
        } else {
            |vm, c| set_dimension(vm, &c, "width")
        };
        attr(vm, proto, name, get, Some(set));
    }
    // §4.8.4.4 decode().
    op(vm, proto, "decode", 0, |vm, c| {
        if crate::host::this_of(vm, &c.this, C::HTMLImageElement).is_err() {
            return crate::idl::rejected_this(vm, "HTMLImageElement");
        }
        let (h, n) = img(vm, &c)?;
        let p = vm.new_promise(None);
        let (resolve, reject) = vm.create_resolving_functions(p);
        let state = h.images.borrow().get(n).map(|r| r.state);
        match state {
            Some(State::Complete) => {
                h.tasks.borrow_mut().push_back(Task::Call(resolve, Value::Undefined, vec![Value::Undefined]));
            }
            Some(State::Unavailable) => {
                if let Some(r) = h.images.borrow_mut().requests.get_mut(&n.pack()) {
                    r.decodes.push((resolve, reject));
                }
            }
            _ => {
                let e = crate::exception::make(vm, "EncodingError", "the image can't be decoded");
                h.tasks.borrow_mut().push_back(Task::Call(reject, Value::Undefined, vec![e]));
            }
        }
        Ok(Value::Object(p))
    });
}

fn dimension(vm: &mut Vm, c: &NativeCall, height: bool) -> R {
    let (h, n) = img(vm, c)?;
    // Being rendered: the layout box's size (its padding box, as images rarely have
    // padding; the content box isn't exposed by the embedder's box queries).
    if let Some(b) = crate::css::box_info_of(vm, &h, n)? {
        return Ok(Value::Number(if height { b.client[3] } else { b.client[2] }.round()));
    }
    Ok(Value::Number(natural(&h, n).map_or(0, |s| if height { s.1 } else { s.0 }) as f64))
}

fn set_dimension(vm: &mut Vm, c: &NativeCall, name: &str) -> R {
    let (h, n) = img(vm, c)?;
    // WebIDL unsigned long, reflected (§2.6.1): values above 2147483647 become 0.
    let v = vm.to_uint32(&c.arg(0))?;
    let v = if v > 2_147_483_647 { 0 } else { v };
    crate::mutation::set_attr(vm, &h, n, bb_dom::Namespace::None, None, name, &v.to_string())?;
    Ok(Value::Undefined)
}
