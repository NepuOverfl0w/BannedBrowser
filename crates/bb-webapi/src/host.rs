//! The state the Web API natives share (`Vm::host`), and the helpers they use to reach it.
//!
//! Natives never hold a `RefCell` borrow across a call back into JavaScript (argument
//! conversions included): they convert their arguments first, then borrow, then release.
//! A borrow that fails anyway (a host bug) throws instead of panicking.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use bb_dom::{Document, NodeId};
use bb_html::TreeBuilder;
use bb_js::vm::heap::ObjRef;
use bb_js::vm::{to_rust, PropKey};
use bb_js::{JsResult, Value, Vm};
use bb_url::Url;

use crate::class::{self, C};

/// Where a document's styles come from ([`Embedder::style_source`]).
#[derive(Clone)]
pub struct StyleSource {
    pub stylist: Rc<bb_style::Stylist>,
    pub env: bb_style::StyleEnv,
}

/// A node: which document's arena, and its index there.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct NodeRef {
    pub doc: u32,
    pub id: NodeId,
}

impl NodeRef {
    pub fn pack(self) -> u64 {
        (self.doc as u64) << 32 | self.id.0 as u64
    }
    pub fn unpack(v: u64) -> NodeRef {
        NodeRef { doc: (v >> 32) as u32, id: NodeId(v as u32) }
    }
    pub fn with(self, id: NodeId) -> NodeRef {
        NodeRef { doc: self.doc, id }
    }
}

/// What the embedder (the browser's page, or a test runner) provides.
pub trait Embedder {
    /// Decode a fetched HTML document using the embedder's transport/BOM/meta sniffing.
    fn decode_html(
        &self,
        bytes: &[u8],
        content_type: &str,
        _parent_encoding: Option<&'static encoding_rs::Encoding>,
    ) -> (String, &'static encoding_rs::Encoding) {
        crate::frames::decode(bytes, content_type)
    }
    /// Optional concrete embedder access, to reconnect platform-owned per-window state.
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        None
    }
    /// Fetch a classic script's source (HTML §4.12.1.1 "fetch a classic script").
    fn fetch_script(&self, url: &Url) -> Result<String, String>;
    /// `fetch_script`, with the response it came in (its headers and network timing, for
    /// the script's resource timing entry) when the embedder has it.
    fn fetch_script_response(&self, url: &Url) -> Result<(String, Option<crate::net::HttpResponse>), String> {
        self.fetch_script(url).map(|s| (s, None))
    }
    /// Milliseconds since the time origin (HTML §8.1.7.1 DOMHighResTimeStamp); monotonic.
    fn now_ms(&self) -> f64;
    /// The time origin, in milliseconds since the epoch (performance.timeOrigin).
    fn time_origin_ms(&self) -> f64 {
        0.0
    }
    /// The viewport size in CSS pixels (innerWidth, innerHeight).
    /// Whether the user prefers a dark color scheme (Media Queries §12.5
    /// `prefers-color-scheme`).
    fn prefers_dark(&self) -> bool {
        false
    }
    fn viewport(&self) -> (f64, f64) {
        (1024.0, 768.0)
    }
    /// navigator.userAgent.
    fn user_agent(&self) -> String {
        "Mozilla/5.0".to_string()
    }
    /// Do an HTTP request now, blocking (synchronous XMLHttpRequest, and requests when
    /// `start_fetch` declines).
    fn fetch_sync(&self, _req: crate::net::HttpRequest) -> Result<crate::net::HttpResponse, String> {
        Err("no network".to_string())
    }
    /// Start an HTTP request in the background; its result comes back from `poll_fetches`
    /// with this id. Returns false if the embedder can't (the request is then done with
    /// `fetch_sync` in a task).
    fn start_fetch(&self, _id: u64, _req: crate::net::HttpRequest) -> bool {
        false
    }
    /// Whether the parser's scripts go through `start_fetch` too: the parser then returns
    /// to the event loop while a script it needs is on its way. Without it they are fetched
    /// with `fetch_script`, as they are reached.
    fn background_scripts(&self) -> bool {
        false
    }
    /// Background requests that finished since the last call.
    fn poll_fetches(&self) -> Vec<(u64, Result<crate::net::HttpResponse, String>)> {
        Vec::new()
    }
    /// Network access for worker threads (None: workers can't fetch).
    fn worker_net(&self) -> Option<std::sync::Arc<dyn crate::worker::WorkerNet>> {
        None
    }
    /// Whether the embedder loads the page's images itself (its `image_bitmap` has them):
    /// an img then takes its image from there instead of fetching it. An embedder that
    /// doesn't leaves img loads to Fetch (with their CORS, headers and resource timing).
    fn preloads_images(&self) -> bool {
        false
    }
    /// Whether the embedder loads the page's style sheets itself (for its own styling): a
    /// `<link rel=stylesheet>` then isn't fetched here. An embedder that doesn't leaves the
    /// links' loads to Fetch (with their load and error events, the load event they delay,
    /// and resource timing).
    fn preloads_stylesheets(&self) -> bool {
        false
    }
    /// The integrity policies of the document at `url`, before it is parsed. An embedder that
    /// loads style sheets itself doesn't apply those they block.
    fn integrity_policies(&self, _url: &Url, _: &Rc<crate::integrity_policy::Policies>) {}
    /// A loaded image, decoded (premultiplied RGBA) with its colour profile, for drawImage.
    fn image_bitmap(&self, _url: &Url) -> Option<bb_image::Image> {
        None
    }
    /// Wakes the embedder's event loop from another thread (a worker sent a message).
    fn waker(&self) -> Option<crate::worker::Waker> {
        None
    }
    /// The storage partition of the window's environment, added to its origin in storage
    /// keys (service worker registrations): profiles and private windows that must not
    /// share them use different partitions.
    fn storage_partition(&self) -> String {
        String::new()
    }
    /// Whether the embedder keeps localStorage (else it lives with the window).
    fn has_storage(&self) -> bool {
        false
    }
    /// Run `_f` on the page's origin's localStorage area in place; it says whether it
    /// changed it.
    fn with_storage_area(&self, _f: &mut dyn FnMut(&mut crate::storage::Area) -> bool) {}
    /// Whether the embedder keeps the page's tab's sessionStorage (a tab outlives its pages);
    /// else it lasts as long as the page and its popups' windows.
    fn has_session_storage(&self) -> bool {
        false
    }
    /// As `with_storage_area`, for the tab's sessionStorage area of storage key `_key`.
    fn with_session_area(&self, _key: &str, _f: &mut dyn FnMut(&mut crate::storage::Area) -> bool) {}
    /// All the tab's sessionStorage areas by storage key.
    fn session_areas(&self) -> Vec<(String, crate::storage::Area)> {
        Vec::new()
    }
    /// The page's cookies as document.cookie sees them.
    fn cookie(&self) -> String {
        String::new()
    }
    /// Store a cookie set through document.cookie.
    fn set_cookie(&self, _cookie: &str) {}
    /// Whether two URLs are schemeful same-site (HTML §7.1.1: same scheme and registrable
    /// domain). The default compares scheme and host (no Public Suffix List here); the
    /// embedder's network layer knows registrable domains.
    fn same_site(&self, a: &Url, b: &Url) -> bool {
        a.scheme() == b.scheme() && a.hostname() == b.hostname()
    }
    /// The style sheets for `_doc`, prepared for matching, and the environment they are for. The
    /// same `Rc` as before means that they are the same. CSS animations and transitions need
    /// this.
    fn style_source(&self, _doc: &Document) -> Option<StyleSource> {
        None
    }
    /// The faces in the window's `fonts::document_scope` that `_doc`'s text needs and that aren't
    /// loaded, by their keys. (None: the embedder doesn't lay documents out.)
    fn wanted_fonts(&self, _doc: &Document) -> Option<Vec<u64>> {
        None
    }
    /// The window that the embedder is for.
    fn window_made(&self, _host: &Rc<Host>) {}
    /// The styles of the whole document without what animations do (`compute_base`), if the
    /// embedder keeps them.
    fn base_styles(&self, _doc: &Document) -> Option<Rc<bb_style::StyleMap>> {
        None
    }
    /// An element's computed values (CSSOM §9 getComputedStyle), as (property, CSS text).
    fn computed_style(&self, _doc: &Document, _node: NodeId) -> Vec<(String, String)> {
        Vec::new()
    }
    /// The computed value of an element's `transform`: the functions, where `computed_style` has the
    /// matrix that those make.
    fn computed_transform(&self, _doc: &Document, _node: NodeId) -> Option<String> {
        None
    }
    /// The computed values of an element's pseudo-element (`pseudo`: "before", "after",
    /// "marker", "first-line", "first-letter", "placeholder" or "selection"), or None when
    /// the embedder can't compute that one (getComputedStyle then gives the element's).
    fn computed_pseudo_style(
        &self,
        _doc: &Document,
        _node: NodeId,
        _pseudo: &str,
    ) -> Option<Vec<(String, String)>> {
        None
    }
    /// An element's boxes (CSSOM View §6), if it has a layout box, while the document is scrolled by
    /// `scroll` (which moves sticky boxes).
    fn box_info(&self, _doc: &Document, _node: NodeId, _scroll: (f64, f64)) -> Option<BoxInfo> {
        None
    }
    /// The size of the document's scrolling area: how far its boxes reach, in CSS px (CSSOM
    /// View §2). None: it is the viewport's size, so nothing scrolls.
    fn scroll_size(&self, _doc: &Document) -> Option<(f64, f64)> {
        None
    }
    /// Whether the user can scroll the viewport sideways, and up and down (`overflow: hidden` on
    /// the root element or the body keeps it from that). Only the WPT runner's wheel asks.
    fn viewport_scrolls(&self, _doc: &Document) -> (bool, bool) {
        (true, true)
    }
    /// The elements whose scrolling moves element `_node`, the innermost first (CSS Overflow 3
    /// §3.1 scroll containers).
    fn scroll_containers(&self, _doc: &Document, _node: NodeId) -> Vec<NodeId> {
        Vec::new()
    }
    /// The topmost element at a point of the document, which is scrolled to `_scroll` (CSSOM View
    /// §5 elementFromPoint).
    fn element_at(&self, _doc: &Document, _at: (f64, f64), _scroll: (f64, f64)) -> Option<NodeId> {
        None
    }
    /// Whether iframes and frames get windows of their own (`frames.rs`): their documents
    /// load through `fetch_sync`, and their scripts run in this page's VM.
    fn nested_browsing(&self) -> bool {
        false
    }
    /// An embedder for a frame's window showing `url` (layout, storage and cookies for that
    /// document); None gives the frame a restricted one (see `frames.rs`).
    fn frame_embedder(&self, _url: &Url, _parent: &Rc<Host>, _container: NodeId) -> Option<Rc<dyn Embedder>> {
        None
    }
    /// The same for a window of the page that a script opened. (None makes its requests block.)
    fn auxiliary_embedder(&self, _url: &Url, _size: (Option<f64>, Option<f64>)) -> Option<Rc<dyn Embedder>> {
        None
    }
    /// window.open (HTML §7.2.2.1) needs a new top-level window for `url`; `activated` says
    /// whether the opening window has transient activation (HTML §6.4.3). `Window` makes it
    /// a window of this page, which its opener can script; `Elsewhere` leaves it to the
    /// embedder (the URL is queued in the page's `Host::pending_popups`) and `Blocked` is a
    /// blocked popup: window.open returns null for both.
    fn open_auxiliary(&self, _url: &Url, _activated: bool) -> OpenDisposition {
        OpenDisposition::Window
    }
    /// A window's document URL changed without a navigation (`pushState()`, `replaceState()`,
    /// a fragment navigation, or a traversal between entries of one document), in a new
    /// session history entry when `push`.
    fn url_changed(&self, _url: &Url, _push: bool) {}
    /// A traversal reached a top-level entry of another document: the embedder shows it.
    fn traverse_history(&self, _url: Url) {}
    /// Whether windows get `__bbTestDriver(target, type, init)`, which dispatches a trusted
    /// UI event (a test runner's WebDriver emulation; never a browser's).
    fn test_driver(&self) -> bool {
        false
    }
    /// Whether the embedder can show an element fullscreen (Fullscreen §2 "fullscreen is
    /// supported"); without it, `requestFullscreen()` fails and `fullscreenEnabled` is false.
    fn fullscreen(&self) -> bool {
        false
    }
    /// Update a window's viewport after the embedder lays out its container.
    fn set_viewport(&self, _width: f64, _height: f64) {}
}

/// Where a window that window.open asks for goes (`Embedder::open_auxiliary`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenDisposition {
    Window,
    Elsewhere,
    Blocked,
}

/// Layout facts about an element's box, in CSS px.
#[derive(Clone, Copy, Debug, Default)]
pub struct BoxInfo {
    /// The border box (x, y, width, height) in document coordinates, if that isn't scrolled: the
    /// rectangle around it if it is turned.
    pub border: [f64; 4],
    /// The same as if nothing were transformed.
    pub plain: [f64; 4],
    /// Where a point of the document is in its padding box, if that can be told.
    pub to_padding: Option<bb_paint::Plane>,
    /// It doesn't scroll with the document (CSS `position: fixed`): it is as much further along
    /// in it as that is scrolled.
    pub fixed: bool,
    /// How far `position: sticky` has moved it, or what it is in.
    pub stuck: (f64, f64),
    /// It is the containing block of all positioned elements in it, fixed ones too (CSS
    /// `transform`).
    pub contains_fixed: bool,
    /// The least and the greatest position it can be scrolled to, if it is a scroll container.
    pub range: Option<[(f64, f64); 2]>,
    /// The position that `border` of what is in it was measured at.
    pub scrolled: (f64, f64),
    /// Whether the user can scroll it sideways, and up and down (scripts can scroll more).
    pub user_scrolls: (bool, bool),
    /// The padding box relative to the border box: (left border, top border, width, height).
    pub client: [f64; 4],
    /// The scrollable overflow size (width, height).
    pub scroll: (f64, f64),
}

impl BoxInfo {
    /// Where its border box would be if nothing were sticky. That is what is scrolled to, as in other
    /// browsers (although CSS Positioned Layout 3 §3.4.1 has it otherwise).
    pub(crate) fn unstuck(&self) -> [f64; 4] {
        let [x, y, w, h] = self.border;
        [x - self.stuck.0, y - self.stuck.1, w, h]
    }

    /// Where the point (x, y) of the document is from the corner of its padding box.
    pub fn in_padding(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let p = self.to_padding?.map(x as f32, y as f32)?;
        Some((p.x.into(), p.y.into()))
    }
}

/// An event listener (DOM §2.7).
pub struct Listener {
    pub ty: String,
    pub callback: Value,
    pub capture: bool,
    pub once: bool,
    pub passive: bool,
    /// Set when removed, so a dispatch already holding the list skips it (DOM §2.10 step 2.5).
    pub removed: Rc<Cell<bool>>,
    /// The listener standing for an event handler (HTML §8.1.8.1): its callback is looked
    /// up in `Host::handlers` when it runs.
    pub handler: bool,
    /// The AbortSignal that removes it (DOM §2.7 addEventListener `signal`).
    pub signal: Option<ObjRef>,
    /// The realm of its event target (for the collector: see [`Live`]).
    pub realm: u32,
}

/// A timer (HTML §8.6): when it is due, and its callback.
pub struct Timer {
    pub id: u32,
    pub due: f64,
    /// Set for setInterval: the repeat period.
    pub interval: Option<f64>,
    pub callback: Value,
    pub args: Vec<Value>,
    /// Insertion order, for timers due at the same time.
    pub seq: u64,
    /// HTML §8.6 the task's "timer nesting level".
    pub nesting: u32,
}

/// A queued task (HTML §8.1.7.1).
pub enum Task {
    /// Call a function.
    Call(Value, Value, Vec<Value>),
    /// Fire a simple event named `.1` at target `.0` (bubbles, cancelable).
    Event(Value, String, bool, bool),
    /// A request the embedder can only do synchronously: do it now (`fetch_sync`).
    Fetch(u64, Box<crate::net::HttpRequest>),
    /// A scheme fetch whose resolved URL entry was captured before queuing.
    FetchResult(u64, Box<Result<crate::net::HttpResponse, String>>),
    /// Fetch and run a script element a script inserted (HTML §4.12.1.1: such external
    /// scripts are async).
    Script(NodeRef),
    /// A step of a FileReader read (File API).
    Read(Box<crate::blob::ReadTask>),
    /// A message window.postMessage posted: (target, message, the sender's origin, the
    /// sender's navigable).
    Message(Value, Box<bb_js::vm::clone::Serialized>, String, Option<Rc<crate::frames::Nav>>),
    /// Navigate the frame of this container element of the window's document (HTML §7.4.2.2), with
    /// its history handling and the frame's sandboxing flags.
    Navigate(NodeId, crate::frames::NavTarget, crate::history::Handling, crate::sandbox::Flags),
    /// A planned form navigation, with a captured native entry-list encoding.
    Submit(
        NodeRef,
        std::rc::Weak<crate::frames::Nav>,
        crate::form_submission::FormSubmission,
        Box<crate::navigation::Initiation>,
    ),
    /// A details element's toggle event task (HTML §4.11.1), with its number.
    Toggle(NodeRef, u64),
    /// A popover's toggle event task (HTML §6.12), with its number.
    PopoverToggle(NodeRef, u64),
    /// A dialog's toggle event task (HTML §4.11.4), with its number.
    DialogToggle(NodeRef, u64),
    /// A dialog's `close` event.
    DialogClose(NodeRef),
    /// A text control's `select` event (HTML §4.10.18.4), once per batch of changes.
    Select(NodeRef),
    /// An img element's image fetch and decode (HTML §4.8.4.3), for one run of "update the
    /// image data".
    ImageLoad(NodeRef, u64),
    /// Load these faces, which the window's document needs (`fonts::want`).
    Fonts(Vec<u64>),
    /// Navigate this window's top-level traversable, an auxiliary one this page's scripts
    /// opened (HTML §7.4.2.2; see `auxiliary.rs`).
    NavigateTop(crate::frames::NavTarget, crate::history::Handling),
    /// HTML §7.3.1.6 "definitely close" this window's top-level traversable (window.close).
    Close,
    /// Traverse this top-level traversable's history (HTML §7.4.6.1), for a script (or the
    /// user).
    Traverse(crate::history::Jump, Option<crate::sandbox::Source>),
    /// Fire a hashchange event at the window: (old URL, new URL).
    HashChange(String, String),
    /// A `storage` event for a change another window made.
    Storage(Box<crate::storage::Change>),
    /// The WPT runner's pointer does something (`pointer.rs`).
    Pointer(Box<crate::pointer::Act>),
    /// Report a violation of the page's policies (`violation::refused`).
    Refused(Box<crate::violation::Refusal>),
    /// What the document's load waited for has come (a script, a style sheet, a frame): the
    /// parser goes on (`loader::advance`).
    Parser,
}

/// What a live (or static) collection object lists.
/// The descendant filters of the HTML collections `document.forms` &c. (HTML §3.1.5) and
/// `fieldset.elements` (§4.10.15).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DescFilter {
    Forms,
    Images,
    Embeds,
    Links,
    Anchors,
    Scripts,
    /// `document.applets`: always empty.
    Nothing,
    /// A fieldset's listed elements.
    FieldsetElements,
    /// A datalist's option descendants (HTML §4.10.8).
    Options,
    /// A map's area descendants (HTML §4.8.13).
    Areas,
}

/// The table API's live collections (HTML §4.9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableColl {
    /// HTMLTableElement.rows.
    Rows,
    /// HTMLTableElement.tBodies.
    Bodies,
    /// HTMLTableSectionElement.rows.
    SectionRows,
    /// HTMLTableRowElement.cells.
    Cells,
}

/// What a getComputedStyle declaration block is the style of.
#[derive(Clone, Debug, PartialEq)]
pub enum ComputedOf {
    /// The element (or a pseudo-element the embedder can't compute, given the element's).
    Element,
    /// One of its pseudo-elements, by name ("before", "marker"…).
    Pseudo(String),
    /// Nothing: an invalid pseudo-element argument's empty block.
    Nothing,
}

#[derive(Clone, Debug)]
pub enum CollKind {
    /// Node.childNodes.
    ChildNodes(NodeRef),
    /// ParentNode.children.
    Children(NodeRef),
    /// getElementsByTagName (qualified name; "*" for all).
    TagName(NodeRef, String),
    /// getElementsByTagNameNS (namespace or None for any ("*"), local name or "*").
    TagNameNs(NodeRef, Option<Option<String>>, String),
    /// getElementsByClassName.
    ClassName(NodeRef, Vec<String>),
    /// querySelectorAll's static NodeList.
    Static(Vec<NodeRef>),
    /// Element.attributes (NamedNodeMap).
    Attributes(NodeRef),
    /// Element.classList (DOMTokenList over `class`).
    ClassList(NodeRef),
    /// The `blocking` DOMTokenList of a script, link or style element (HTML §2.6.4).
    Blocking(NodeRef),
    /// The `relList` DOMTokenList of a link, a, area or form element (HTML §4.6.6).
    RelList(NodeRef),
    /// HTMLOutputElement.htmlFor (HTML §4.10.12: DOMTokenList over `for`).
    HtmlFor(NodeRef),
    /// HTMLLinkElement.sizes (HTML §4.2.4: DOMTokenList over `sizes`).
    Sizes(NodeRef),
    /// The `sandbox` tokens of an iframe.
    Sandbox(NodeRef),
    /// A labelable element's `labels` NodeList (HTML §4.10.4).
    Labels(NodeRef),
    /// HTMLElement.dataset.
    Dataset(NodeRef),
    /// Element.style (the declarations of its style attribute).
    InlineStyle(NodeRef),
    /// getComputedStyle's read-only declarations: (element, its computed values when
    /// getComputedStyle was called, what they're the style of).
    Computed(NodeRef, Vec<(String, String)>, ComputedOf),
    /// A style or font-face rule's declarations (CSSOM `style`), by rule id.
    RuleStyle(u64),
    /// HTMLSelectElement.options (its list of options).
    Options(NodeRef),
    /// HTMLFormElement.elements (its listed controls).
    FormElements(NodeRef),
    /// A filtered list of the descendants of a document or element (see [`DescFilter`]).
    Filtered(NodeRef, DescFilter),
    /// The Window's named objects with this name (HTML §7.2.2.3).
    WindowNamed(String),
    /// A table, section or row's live collection (HTML §4.9).
    Table(NodeRef, TableColl),
    /// `document.all` (HTML §2.6.2): every element of the document.
    All(NodeRef),
    /// The "all"-named elements with one name, of `document.all` (HTML §2.6.2.1).
    AllNamed(NodeRef, String),
    /// A document's named elements with one name (HTML §3.1.6), for its named getter.
    DocNamed(NodeRef, String),
    /// HTMLSelectElement.selectedOptions (HTML §4.10.7).
    SelectedOptions(NodeRef),
    /// Document.getElementsByName's live NodeList (HTML §3.1.5).
    ByName(NodeRef, String),
    /// A form's RadioNodeList of the controls (or, with `true`, the img elements) it owns
    /// whose id or name is the string (HTML §2.6.2.1, §4.10.3).
    Radio(NodeRef, String, bool),
}

/// The document's readiness (HTML §3.1.1).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReadyState {
    Loading,
    Interactive,
    Complete,
}

impl ReadyState {
    pub fn as_str(self) -> &'static str {
        match self {
            ReadyState::Loading => "loading",
            ReadyState::Interactive => "interactive",
            ReadyState::Complete => "complete",
        }
    }
}

/// An attribute node (DOM §4.9.2): its element (None when detached) and identity.
#[derive(Clone, Debug)]
pub struct AttrRec {
    pub owner: Option<NodeRef>,
    pub ns: bb_dom::Namespace,
    pub prefix: Option<String>,
    pub local: String,
    /// The value while detached (attached ones read their element).
    pub value: String,
    /// The document it belongs to.
    pub doc: u32,
}

pub struct Host {
    /// The node store this window shares with the other windows of its page.
    pub nodes: Rc<Nodes>,
    /// The index of the window's document in the node store.
    pub main_doc: Cell<u32>,
    /// Set by a change the embedder must restyle and lay out again for (focus, a canvas,
    /// …); DOM mutations mark their document instead (`Nodes::dirty_docs`).
    pub dirty: Cell<bool>,
    /// The id of the window's own custom element registry (`customElements`) among the
    /// node store's registries.
    pub win_reg: Cell<u32>,
    /// Interface prototype and constructor objects, by class.
    pub protos: RefCell<Vec<ObjRef>>,
    pub ctors: RefCell<Vec<ObjRef>>,
    pub timers: RefCell<Vec<Timer>>,
    pub next_timer: Cell<u32>,
    pub timer_seq: Cell<u64>,
    /// The timer nesting level of the timer task running now, if one is (HTML §8.6).
    pub timer_nesting: Cell<Option<u32>>,
    pub tasks: RefCell<VecDeque<Task>>,
    /// requestAnimationFrame callbacks (id, callback).
    pub frame_callbacks: RefCell<Vec<(u32, Value)>>,
    /// The document's top layer and fullscreen state (Fullscreen §2).
    pub fullscreen: RefCell<crate::fullscreen::State>,
    /// The HTML parser while the document is being parsed.
    pub parser: RefCell<Option<Box<TreeBuilder>>>,
    /// Ends of the text `document.write` calls inserted (innermost last).
    pub write_ends: RefCell<Vec<usize>>,
    /// `defer` scripts waiting for the end of parsing.
    pub deferred: RefCell<Vec<NodeRef>>,
    /// The document's throw-on-dynamic-markup-insertion counter (HTML §13.2.6.1): above 0
    /// while the parser runs a custom element constructor.
    pub throw_on_dynamic_markup: Cell<u32>,
    /// Module scripts whose graphs were fetched when they were prepared, by packed
    /// `NodeRef`: the module, or whether it failed to fetch (else to parse or load).
    pub prepared_modules: RefCell<HashMap<u64, Result<usize, bool>>>,
    /// Native preparation snapshots (no managed references) for script tasks.
    pub prepared_scripts: RefCell<HashMap<u64, crate::loader::PreparedScript>>,
    /// document.currentScript.
    pub current_script: RefCell<Value>,
    pub url: RefCell<Url>,
    pub ready_state: Cell<ReadyState>,
    /// Text written with console.*.
    pub console: RefCell<Vec<String>>,
    pub embedder: Rc<dyn Embedder>,
    /// The global object (Window).
    pub window: Cell<Option<ObjRef>>,
    /// Exceptions reported (HTML §8.1.4.6 "report an exception"), as messages.
    pub errors: RefCell<Vec<String>>,
    /// A form `submit()` asked for: the embedder submits it (HTML §4.10.21.3).
    pub pending_submit: RefCell<Option<crate::form_submission::FormSubmission>>,
    /// A navigation scripts asked for (location.href = …).
    /// (The URL, and whether it replaces the current session history entry.)
    pub pending_navigation: RefCell<Option<(String, bool)>>,
    /// The HTML of a document that replaces the page's (the string a `javascript:` URL made),
    /// at its URL, for the embedder to show.
    pub pending_document: RefCell<Option<String>>,
    /// The document's declarative refresh.
    pub refresh: RefCell<Option<crate::refresh::Refresh>>,
    /// URLs the page's scripts asked the embedder to show in windows of its own
    /// (`Embedder::open_auxiliary` answered `Elsewhere`).
    pub pending_popups: RefCell<Vec<(Url, crate::sandbox::Flags)>>,
    /// Shared objects made once (e.g. the isTrusted getter), by name.
    pub misc: RefCell<HashMap<&'static str, ObjRef>>,
    /// The HTML streaming methods' parsers, by id (HTML §8.5.3).
    pub html_streams: RefCell<Vec<crate::html_stream::StreamSlot>>,
    /// Set while an error is being reported, so an error in an error handler isn't again.
    pub reporting: Cell<bool>,
    pub strings: RefCell<HashMap<&'static str, String>>,
    /// Requests in flight, by id.
    pub pending: RefCell<HashMap<u64, crate::net::Pending>>,
    /// Fetch §4.6 rolling keepalive byte reservations. Abort does not release a
    /// reservation before its actual transport completion arrives.
    pub keepalive_bytes: RefCell<HashMap<u64, usize>>,
    /// fetch()/XHR requests to HTTP(S) URLs: their Fetch state across redirects (`cors.rs`).
    pub requests: RefCell<HashMap<u64, crate::cors::RequestState>>,
    /// CORS-preflight requests in flight: their id → the request waiting for them.
    pub preflights: RefCell<HashMap<u64, (u64, crate::net::HttpRequest)>>,
    /// Fetch Metadata of requests in flight: (mode, destination), by request id.
    pub fetch_meta: RefCell<HashMap<u64, crate::net::FetchMeta>>,
    /// The referrer policy its document's or worker script's response set with a
    /// Referrer-Policy header (its policy container's, unless a `<meta>` overrides it).
    pub header_referrer_policy: RefCell<Option<String>>,
    /// Its integrity policies (Subresource Integrity §3.8), from its response's headers.
    pub integrity_policies: RefCell<Rc<crate::integrity_policy::Policies>>,
    /// What its Content Security Policy checked already, and how its scripts were fetched.
    pub csp: RefCell<crate::violation::State>,
    /// Its reports and their observers.
    pub reports: RefCell<crate::reporting::State>,
    /// A worker's site for cookies: its creator's top-level site (CHIPS partitions it so).
    pub worker_top_site: RefCell<Option<Url>>,
    /// HTML §8.1.4.7: the about-to-be-notified rejected promises list and the outstanding
    /// rejected promises (held strongly here; at most `MAX_OUTSTANDING_REJECTIONS`).
    pub rejections_pending: RefCell<Vec<ObjRef>>,
    pub rejections_outstanding: RefCell<std::collections::VecDeque<ObjRef>>,
    /// URLPattern objects' URL patterns, by id.
    pub url_patterns: RefCell<Vec<std::sync::Arc<crate::urlpattern::UrlPattern>>>,
    pub next_fetch: Cell<u64>,
    /// XMLHttpRequest states, by the objects' payloads.
    pub xhrs: RefCell<Vec<crate::net::XhrState>>,
    /// Nodes of the window's document up to this index have had their `on…` attributes registered.
    pub scanned: Cell<u32>,
    /// The window's document's selection.
    pub selection: RefCell<crate::selection::State>,
    /// FileReader states, by the objects' payloads.
    pub readers: RefCell<Vec<crate::blob::ReaderState>>,
    /// The blob URL store (File API §8.3): URL → Blob.
    pub blob_urls: RefCell<HashMap<String, crate::blob::UrlEntry>>,
    /// Dedicated workers this global started, and (in a worker) its parent.
    pub workers: RefCell<crate::worker::WorkerState>,
    /// Its img elements' image requests (HTML §4.8.4.3).
    pub images: RefCell<crate::image::Images>,
    /// Its stylesheet links' fetches (HTML §4.6.7).
    pub links: RefCell<crate::stylesheet::Links>,
    /// Its preload, prefetch and modulepreload links' fetches.
    pub preloads: RefCell<crate::preload::Preloads>,
    /// Script-inserted scripts' fetches in flight (each delays the load event, HTML
    /// §4.12.1.1), and whether the load event waits for them.
    pub script_fetches: Cell<u32>,
    /// Where the document's load is, and what its parser waits for.
    pub loading: crate::loader::Loading,
    /// What keeps the document from rendering (HTML §3.1.8 "render-blocked").
    pub render_blocking: crate::render_blocking::RenderBlocking,
    /// The viewport's scroll position, and what is to come of it.
    pub scroll: crate::scroll::Scroll,
    pub scripts_load_waiting: Cell<bool>,
    /// Service worker state: this window as a client, or the service worker it is.
    pub sw: RefCell<crate::service_worker::SwHost>,
    /// The global's CacheStorage (`caches`), once read.
    pub caches: RefCell<Option<ObjRef>>,
    /// A worker called close() (HTML §10.2.3).
    pub closing: Cell<bool>,
    /// MessagePorts living in this global, by the objects' payloads.
    pub ports: RefCell<Vec<crate::port::PortState>>,
    /// BroadcastChannels of this global.
    pub broadcasts: RefCell<Vec<crate::port::BroadcastState>>,
    /// The global's WebSocket objects (websocket.rs).
    pub sockets: RefCell<Vec<crate::websocket::SocketState>>,
    /// The global's EventSource objects (eventsource.rs).
    pub event_sources: RefCell<Vec<crate::eventsource::SourceState>>,
    /// The performance entry buffer and observers (perf.rs).
    pub perf: RefCell<crate::perf::PerfState>,
    /// The Indexed Database connections, transactions and requests (idb/).
    pub idb: RefCell<crate::idb::Agent>,
    /// Set when an event listener throws (IndexedDB §5.7 "fire a success event").
    pub listener_threw: Cell<bool>,
    /// Where this window's clock starts on its embedder's (`Embedder::now_ms`): its time
    /// origin is its navigation's start (High Resolution Time §4), which can be before or
    /// after the embedder's own origin for a frame.
    pub time_offset: Cell<f64>,
    /// Canvases' 2D contexts and the canvas API objects' data.
    pub canvas: RefCell<crate::canvas::CanvasState>,
    /// CSS Font Loading: FontFaces and FontFaceSets.
    pub fonts: RefCell<crate::fonts::FontState>,
    /// The window's place among the page's windows (frames).
    pub frames: RefCell<crate::frames::FrameState>,
    /// HTML §7.2.2 the window's current event.
    pub current_event: Cell<Option<ObjRef>>,
    /// While the user's click is dispatched in a browser: what of its activation behavior is the
    /// browser's to do (`activation::for_browser`).
    pub left_to_browser: RefCell<Option<Option<crate::activation::UserAct>>>,
    /// The selected coordinate of the image button that was activated last (HTML §4.10.5.1.19).
    pub selected_coordinate: Cell<Option<(NodeRef, (i32, i32))>>,
    /// Queued details toggle event tasks (HTML §4.11.1).
    pub toggles: RefCell<crate::details::Toggles>,
    /// The popovers of the window's document (HTML §6.12).
    pub popovers: RefCell<crate::popover::State>,
    /// The dialogs of the window's document (HTML §4.11.4).
    pub dialogs: RefCell<crate::dialog::State>,
    /// The window's last close watcher number (dialogs and popovers, HTML §6.9).
    pub close_watchers: RefCell<crate::close_watcher::Manager>,
    /// The window's Navigation API state (HTML §7.2.6).
    pub navigation: RefCell<crate::navigation::State>,
    /// Text controls with a `select` event task queued.
    pub select_scheduled: RefCell<HashSet<u64>>,
    /// A focus change scripts made in the window's document, including its scroll policy.
    pub focus_request: Cell<Option<crate::focus::FocusRequest>>,
    pub autofocus_processed: Cell<bool>,
    /// The window's import map and resolved module set (HTML §8.1.5).
    pub import_map: RefCell<crate::importmap::State>,
}

/// The documents of a page's windows (its frames and popups) and everything kept per node
/// or per document, shared so that nodes keep their identity when they move between the
/// windows' documents (DOM §4.2.1 "adopt"). `Host` derefs to it.
pub struct Nodes {
    /// Documents by index; 0 is the top-level window's, `Host::main` each window's own.
    pub docs: RefCell<Vec<Document>>,
    /// Content types of the documents ("text/html", "application/xml", …).
    pub doc_types: RefCell<Vec<String>>,
    /// Platform object wrappers of nodes, by packed `NodeRef`.
    pub wrappers: RefCell<bb_js::vm::fx::HashMap<u64, ObjRef>>,
    /// Collections by id, and the cached ones ([SameObject]) by (kind tag, node).
    pub collections: RefCell<Vec<CollKind>>,
    pub coll_cache: RefCell<HashMap<(u8, u64), ObjRef>>,
    /// Attribute nodes by id, and the id of each attached one by (element, ns, local name).
    pub attrs: RefCell<Vec<AttrRec>>,
    pub attr_ids: RefCell<HashMap<(u64, String, String), u64>>,
    /// Event listeners by target object.
    pub listeners: RefCell<HashMap<ObjRef, Vec<Listener>>>,
    /// Whether any of them is for the wheel (`wheel.rs`).
    pub hears_wheel: Cell<crate::wheel::Hears>,
    /// What of the pointers' events anything listens to (`pointer.rs`).
    pub hears_pointer: Cell<crate::pointer::Hears>,
    /// The page's pointers (in its top-level window).
    pub(crate) pointers: RefCell<crate::pointer::Pointers>,
    /// The windows' animations.
    pub animations: RefCell<crate::animation::State>,
    /// Event handler attributes' compiled functions (target, "onclick" …).
    pub handlers: RefCell<HashMap<(ObjRef, String), Value>>,
    /// Scripts that have "already started" (HTML §4.12.1), by packed node.
    pub started_scripts: RefCell<HashSet<u64>>,
    /// Scripts whose "force async" is false (HTML §4.12.1): the parsers' and those an
    /// `async` attribute or the `async` setter touched. Every other script's is true.
    pub unforced_scripts: RefCell<HashSet<u64>>,
    /// Documents changed since their windows last laid out (see `Host::take_dirty`).
    pub dirty_docs: RefCell<HashSet<u32>>,
    /// Forms currently running validation/submit events (prevents recursive submission).
    pub submitting_forms: RefCell<HashSet<NodeRef>>,
    /// Forms whose entry list is being constructed (HTML §4.10.21.4 "constructing entry list").
    pub constructing_entry_lists: RefCell<HashSet<NodeRef>>,
    /// Each document's named elements (HTML §3.1.6) by name, with the document generation
    /// they were computed at.
    pub doc_named: RefCell<HashMap<u32, (u64, std::rc::Rc<HashMap<String, Vec<NodeId>>>)>>,
    /// Each form's past names map (HTML §4.10.3): names its named getter returned an element
    /// for.
    pub past_names: RefCell<HashMap<NodeRef, Vec<(String, NodeRef)>>>,
    /// A file input's current FileList: native live selection and traced wrapper.
    pub input_files: RefCell<HashMap<u64, (Option<bb_dom::FileSelection>, ObjRef)>>,
    /// Popover invokers' explicitly set `popoverTargetElement`s (HTML §2.6.2
    /// "explicitly set attr-element"), by packed invoker and target.
    pub popover_targets: RefCell<HashMap<u64, u64>>,
    /// Buttons' explicitly set `commandForElement`s, likewise.
    pub command_targets: RefCell<HashMap<u64, u64>>,
    /// Mutation observers and the nodes they observe (DOM §4.3).
    pub mo: RefCell<crate::mutation::State>,
    /// Style sheets and their rules as script sees them (CSSOM §6).
    pub cssom: RefCell<crate::cssom::Store>,
    /// Media elements' states (HTML §4.8.11).
    pub media: RefCell<crate::media::Media>,
    /// Text tracks and cues (HTML §4.8.11.11).
    pub text_tracks: RefCell<crate::text_track::TextTracks>,
    /// Ranges' boundary points, by the objects' payloads (DOM §5).
    pub ranges: RefCell<Vec<crate::range::RangeData>>,
    /// NodeIterators' and TreeWalkers' states (DOM §6).
    pub traversers: RefCell<Vec<crate::traversal::Traverser>>,
    /// Documents made by createDocument: their interface is XMLDocument (DOM §4.5.1).
    pub xml_documents: RefCell<HashSet<u32>>,
    /// Cloned documents' fallback base URLs: the base URL their source had (DOM §4.5
    /// "clone a node" copies it; whatwg/dom#454).
    pub inherited_base: RefCell<HashMap<u32, Url>>,
    /// Documents whose designMode is on (HTML §6.8.3).
    pub design_mode: RefCell<HashSet<u32>>,
    /// Custom element definitions and element states (HTML §4.13).
    pub ce: RefCell<crate::ce::Registry>,
    /// Slots' last-known assigned nodes and the signal slots (DOM §4.2.2.5).
    pub slots: RefCell<crate::shadow::SlotState>,
    /// ElementInternals by target element (HTML §4.13.7).
    pub internals: RefCell<crate::internals::State>,
    /// The realm each document belongs to (its relevant global's): node wrappers are made
    /// there.
    pub doc_realm: RefCell<Vec<u32>>,
    /// The page's localStorage areas by storage key, when the embedder keeps none.
    pub local_areas: RefCell<HashMap<String, crate::storage::Area>>,
}

/// `Nodes::doc_realm` of a document whose realm was freed.
pub const DEAD_REALM: u32 = u32::MAX;

/// Which realms the collector is tracing for (see [`Nodes::trace`]).
pub struct Live<'a> {
    pub live: &'a dyn Fn(u32) -> bool,
    pub doc_realm: &'a [u32],
}

impl Live<'_> {
    pub fn realm(&self, r: u32) -> bool {
        (self.live)(r)
    }

    /// Whether document `d`'s realm is live.
    pub fn doc(&self, d: u32) -> bool {
        self.doc_realm.get(d as usize).is_some_and(|&r| r != DEAD_REALM && (self.live)(r))
    }

    /// Whether the document of the node packed as `n` is live.
    pub fn node(&self, n: u64) -> bool {
        self.doc(NodeRef::unpack(n).doc)
    }
}

impl std::ops::Deref for Host {
    type Target = Nodes;
    fn deref(&self) -> &Nodes {
        &self.nodes
    }
}

impl Nodes {
    /// Adds document `doc` of content type `ty`, belonging to realm `realm`; returns its
    /// index.
    pub fn add_document(&self, doc: Document, ty: &str, realm: u32) -> u32 {
        let mut docs = self.docs.borrow_mut();
        docs.push(doc);
        self.doc_types.borrow_mut().push(ty.to_string());
        self.doc_realm.borrow_mut().push(realm);
        docs.len() as u32 - 1
    }

    /// The objects the node store holds for realms `live` says are live, for the
    /// collector: a document's entries (its nodes' wrappers, cached collections, …) count
    /// for its realm, listeners for their target's, so a frame that went away doesn't keep
    /// its realm alive through the page's shared tables.
    pub fn trace(&self, live: &dyn Fn(u32) -> bool, out: &mut Vec<ObjRef>) {
        let realms = self.doc_realm.borrow();
        let live = Live { live, doc_realm: &realms };
        let push = |v: &Value, out: &mut Vec<ObjRef>| {
            if let Value::Object(o) = v {
                out.push(*o);
            }
        };
        out.extend(self.wrappers.borrow().iter().filter(|(&k, _)| live.node(k)).map(|(_, o)| *o));
        // A rule's `style` (cache key 40) is keyed by rule, not node; it lives with the rule.
        out.extend(
            self.coll_cache
                .borrow()
                .iter()
                .filter(|(&(kind, k), _)| kind == 40 || live.node(k))
                .map(|(_, o)| *o),
        );
        // The CSSOM's sheets, rules and lists keep their identity for the page's life.
        self.cssom.borrow().trace(out);
        self.media.borrow().trace(out);
        self.text_tracks.borrow().trace(out);
        let listeners = self.listeners.borrow();
        let target_live =
            |k: &ObjRef| listeners.get(k).and_then(|ls| ls.first()).is_none_or(|l| live.realm(l.realm));
        for (k, ls) in listeners.iter().filter(|(k, _)| target_live(k)) {
            out.push(*k);
            for l in ls {
                push(&l.callback, out);
                if let Some(s) = l.signal {
                    out.push(s);
                }
            }
        }
        for ((k, _), v) in self.handlers.borrow().iter().filter(|((k, _), _)| target_live(k)) {
            out.push(*k);
            push(v, out);
        }
        self.mo.borrow().trace(&live, out);
        self.ce.borrow().trace(&live, out);
        self.internals.borrow().trace(&live, out);
        self.animations.borrow().trace(&live, out);
        out.extend(
            self.input_files.borrow().iter().filter(|(&k, _)| live.node(k)).map(|(_, (_, object))| *object),
        );
    }

    /// Realm `realm` was freed (no object of it is reachable): its documents are emptied,
    /// and the shared tables forget them and the objects of the realm.
    pub fn release(&self, realm: u32) {
        let dead_docs: HashSet<u32> = {
            let mut realms = self.doc_realm.borrow_mut();
            let mut dead = HashSet::new();
            for (d, r) in realms.iter_mut().enumerate() {
                if *r == realm {
                    *r = DEAD_REALM;
                    dead.insert(d as u32);
                }
            }
            dead
        };
        if let Ok(mut docs) = self.docs.try_borrow_mut() {
            for &d in &dead_docs {
                if let Some(doc) = docs.get_mut(d as usize) {
                    *doc = Document::new();
                }
            }
        }
        let dead = |n: u64| dead_docs.contains(&NodeRef::unpack(n).doc);
        self.wrappers.borrow_mut().retain(|&k, _| !dead(k));
        self.coll_cache.borrow_mut().retain(|&(_, k), _| !dead(k));
        self.input_files.borrow_mut().retain(|&k, _| !dead(k));
        let gone: HashSet<ObjRef> = self
            .listeners
            .borrow()
            .iter()
            .filter(|(_, ls)| ls.first().is_some_and(|l| l.realm == realm))
            .map(|(k, _)| *k)
            .collect();
        self.listeners.borrow_mut().retain(|k, _| !gone.contains(k));
        self.handlers.borrow_mut().retain(|(k, _), _| !gone.contains(k));
        self.started_scripts.borrow_mut().retain(|&k| !dead(k));
        self.unforced_scripts.borrow_mut().retain(|&k| !dead(k));
        self.dirty_docs.borrow_mut().retain(|d| !dead_docs.contains(d));
        self.inherited_base.borrow_mut().retain(|d, _| !dead_docs.contains(d));
        self.mo.borrow_mut().release(realm, &dead);
        self.ce.borrow_mut().release(realm, &dead);
        self.internals.borrow_mut().release(&dead);
        self.animations.borrow_mut().release(realm, &dead_docs);
    }
}

impl Host {
    /// The current high resolution time on this window's clock (milliseconds since its time
    /// origin; not coarsened).
    pub fn now(&self) -> f64 {
        self.embedder.now_ms() - self.time_offset.get()
    }

    /// This window's time origin, in milliseconds since the epoch.
    pub fn time_origin(&self) -> f64 {
        self.embedder.time_origin_ms() + self.time_offset.get()
    }

    pub fn new(doc: Document, url: Url, embedder: Rc<dyn Embedder>) -> Host {
        let nodes = Rc::new(Nodes {
            docs: RefCell::new(vec![doc]),
            doc_types: RefCell::new(vec!["text/html".to_string()]),
            wrappers: RefCell::default(),
            collections: RefCell::default(),
            coll_cache: RefCell::default(),
            attrs: RefCell::default(),
            attr_ids: RefCell::default(),
            listeners: RefCell::default(),
            hears_wheel: Cell::default(),
            hears_pointer: Cell::default(),
            pointers: RefCell::default(),
            animations: RefCell::default(),
            handlers: RefCell::default(),
            started_scripts: RefCell::default(),
            unforced_scripts: RefCell::default(),
            dirty_docs: RefCell::default(),
            submitting_forms: RefCell::new(HashSet::new()),
            constructing_entry_lists: RefCell::default(),
            past_names: RefCell::default(),
            doc_named: RefCell::default(),
            input_files: RefCell::default(),
            popover_targets: RefCell::default(),
            command_targets: RefCell::default(),
            mo: RefCell::default(),
            cssom: RefCell::default(),
            media: RefCell::default(),
            text_tracks: RefCell::default(),
            ranges: RefCell::default(),
            traversers: RefCell::default(),
            xml_documents: RefCell::default(),
            inherited_base: RefCell::default(),
            design_mode: RefCell::default(),
            ce: RefCell::default(),
            slots: RefCell::default(),
            internals: RefCell::default(),
            doc_realm: RefCell::new(vec![0]),
            local_areas: RefCell::default(),
        });
        Host::new_in(nodes, 0, url, embedder)
    }

    /// A window whose document is `main` in the node store `nodes`.
    pub fn new_in(nodes: Rc<Nodes>, main: u32, url: Url, embedder: Rc<dyn Embedder>) -> Host {
        Host {
            nodes,
            main_doc: Cell::new(main),
            dirty: Cell::new(false),
            win_reg: Cell::new(0),
            protos: RefCell::default(),
            ctors: RefCell::default(),
            timers: RefCell::default(),
            next_timer: Cell::new(1),
            timer_seq: Cell::new(0),
            timer_nesting: Cell::new(None),
            tasks: RefCell::default(),
            frame_callbacks: RefCell::default(),
            fullscreen: RefCell::default(),
            parser: RefCell::new(None),
            write_ends: RefCell::default(),
            deferred: RefCell::default(),
            throw_on_dynamic_markup: Cell::new(0),
            prepared_modules: RefCell::default(),
            prepared_scripts: RefCell::default(),
            current_script: RefCell::new(Value::Null),
            url: RefCell::new(url),
            ready_state: Cell::new(ReadyState::Loading),
            console: RefCell::default(),
            embedder,
            window: Cell::new(None),
            errors: RefCell::default(),
            pending_submit: RefCell::new(None),
            pending_navigation: RefCell::new(None),
            pending_document: RefCell::new(None),
            refresh: RefCell::new(None),
            pending_popups: RefCell::default(),
            misc: RefCell::default(),
            html_streams: RefCell::default(),
            reporting: Cell::new(false),
            strings: RefCell::default(),
            pending: RefCell::default(),
            keepalive_bytes: RefCell::default(),
            requests: RefCell::default(),
            preflights: RefCell::default(),
            fetch_meta: RefCell::default(),
            url_patterns: RefCell::default(),
            rejections_pending: RefCell::default(),
            rejections_outstanding: RefCell::default(),
            worker_top_site: RefCell::default(),
            header_referrer_policy: RefCell::default(),
            integrity_policies: RefCell::default(),
            csp: RefCell::default(),
            reports: RefCell::default(),
            next_fetch: Cell::new(1),
            xhrs: RefCell::default(),
            scanned: Cell::new(0),
            selection: RefCell::default(),
            readers: RefCell::default(),
            blob_urls: RefCell::default(),
            workers: RefCell::default(),
            sw: RefCell::default(),
            images: RefCell::default(),
            links: RefCell::default(),
            preloads: RefCell::default(),
            script_fetches: Cell::new(0),
            loading: Default::default(),
            render_blocking: Default::default(),
            scroll: Default::default(),
            scripts_load_waiting: Cell::new(false),
            caches: RefCell::default(),
            closing: Cell::new(false),
            ports: RefCell::default(),
            broadcasts: RefCell::default(),
            sockets: RefCell::default(),
            event_sources: RefCell::default(),
            perf: RefCell::default(),
            idb: RefCell::default(),
            listener_threw: Cell::new(false),
            time_offset: Cell::new(0.0),
            canvas: RefCell::default(),
            fonts: RefCell::default(),
            frames: RefCell::default(),
            current_event: Cell::new(None),
            left_to_browser: RefCell::new(None),
            selected_coordinate: Cell::new(None),
            toggles: RefCell::default(),
            popovers: RefCell::default(),
            dialogs: RefCell::default(),
            close_watchers: RefCell::default(),
            navigation: RefCell::default(),
            select_scheduled: RefCell::default(),
            focus_request: Cell::new(None),
            autofocus_processed: Cell::new(false),
            import_map: RefCell::default(),
        }
    }

    /// Every object and value the window holds, for the collector (its node store's
    /// too).
    pub fn trace(&self, out: &mut Vec<ObjRef>) {
        let realm = self.frames.borrow().realm;
        self.nodes.trace(&|r| r == realm, out);
        self.trace_own(out);
    }

    /// Every object and value the window holds outside its node store.
    pub fn trace_own(&self, out: &mut Vec<ObjRef>) {
        let push = |v: &Value, out: &mut Vec<ObjRef>| {
            if let Value::Object(o) = v {
                out.push(*o);
            }
        };
        out.extend(self.protos.borrow().iter());
        out.extend(self.ctors.borrow().iter());
        out.extend(self.rejections_pending.borrow().iter());
        out.extend(self.rejections_outstanding.borrow().iter());
        out.extend(self.misc.borrow().values());
        self.close_watchers.borrow().trace(out);
        self.navigation.borrow().trace(out);
        for t in self.timers.borrow().iter() {
            push(&t.callback, out);
            for a in &t.args {
                push(a, out);
            }
        }
        for t in self.tasks.borrow().iter() {
            match t {
                Task::Call(f, this, args) => {
                    push(f, out);
                    push(this, out);
                    for a in args {
                        push(a, out);
                    }
                }
                Task::Event(t, ..) => push(t, out),
                Task::Message(t, ..) => push(t, out),
                Task::Read(r) => {
                    out.push(r.reader);
                    out.push(r.blob);
                }
                Task::Fetch(..)
                | Task::FetchResult(..)
                | Task::Script(..)
                | Task::Navigate(..)
                | Task::Submit(..)
                | Task::Toggle(..)
                | Task::PopoverToggle(..)
                | Task::DialogToggle(..)
                | Task::DialogClose(..)
                | Task::Select(..)
                | Task::ImageLoad(..)
                | Task::Fonts(..)
                | Task::NavigateTop(..)
                | Task::Pointer(..)
                | Task::Refused(..)
                | Task::Parser
                | Task::Close
                | Task::Traverse(..)
                | Task::HashChange(..)
                | Task::Storage(..) => {}
            }
        }
        for (_, f) in self.frame_callbacks.borrow().iter() {
            push(f, out);
        }
        self.selection.borrow().trace(out);
        self.workers.borrow().trace(out);
        self.sw.borrow().trace(out);
        self.images.borrow().trace(out);
        out.extend(*self.caches.borrow());
        crate::port::trace(self, out);
        crate::port::trace_broadcasts(self, out);
        crate::websocket::trace(self, out);
        crate::eventsource::trace(self, out);
        self.perf.borrow().trace(out);
        self.reports.borrow().trace(out);
        self.idb.borrow().trace(out);
        self.canvas.borrow().trace(out);
        self.fonts.borrow().trace(out);
        self.frames.borrow().trace(out);
        self.scroll.trace(out);
        out.extend(self.current_event.get());
        for v in self.blob_urls.borrow().values().map(|e| &e.blob) {
            push(v, out);
        }
        push(&self.current_script.borrow(), out);
        if let Some(w) = self.window.get() {
            out.push(w);
        }
        for p in self.pending.borrow().values() {
            match p {
                crate::net::Pending::Fetch { resolve, reject, signal, .. } => {
                    push(resolve, out);
                    push(reject, out);
                    push(signal, out);
                }
                crate::net::Pending::Xhr(o) => out.push(*o),
                crate::net::Pending::Image(..)
                | crate::net::Pending::Script(..)
                | crate::net::Pending::Style(..)
                | crate::net::Pending::Track(..)
                | crate::net::Pending::Report(..)
                | crate::net::Pending::Preload(..) => {}
                crate::net::Pending::Font(r) => out.push(r.1),
            }
        }
    }

    /// The index of the window's document.
    pub fn main(&self) -> u32 {
        self.main_doc.get()
    }

    /// The prototype of interface `c`.
    pub fn proto(&self, c: C) -> ObjRef {
        self.protos.borrow()[c as usize]
    }

    pub fn ctor(&self, c: C) -> ObjRef {
        self.ctors.borrow()[c as usize]
    }

    /// A string kept for the page's lifetime (window.name, …).
    pub fn misc_str(&self, k: &'static str) -> String {
        self.strings.borrow().get(k).cloned().unwrap_or_default()
    }

    pub fn set_misc_str(&self, k: &'static str, v: &str) {
        self.strings.borrow_mut().insert(k, v.to_string());
    }

    pub fn mark_dirty(&self) {
        self.dirty.set(true);
    }

    /// Mark document `doc` changed: its window restyles and lays out again.
    pub fn mark_doc_dirty(&self, doc: u32) {
        if let Ok(mut d) = self.dirty_docs.try_borrow_mut() {
            d.insert(doc);
        }
    }

    /// Whether the window must restyle and lay out again (its document changed).
    pub fn is_dirty(&self) -> bool {
        self.dirty.get() || self.dirty_docs.try_borrow().is_ok_and(|d| d.contains(&self.main()))
    }

    /// `is_dirty`, clearing it.
    pub fn take_dirty(&self) -> bool {
        let doc = self.dirty_docs.try_borrow_mut().is_ok_and(|mut d| d.remove(&self.main()));
        self.dirty.replace(false) || doc
    }
}

/// The document base URL of document `doc` (HTML §2.4.1): the first `<base href>`'s URL
/// resolved against the document's URL, else the document's URL.
/// HTML §2.4.2 "encoding-parse a URL": `input` against document `doc`'s base URL, its
/// query encoded in the document's character encoding.
pub fn encoding_parse_url(h: &Host, doc: u32, input: &str) -> Option<Url> {
    let base = base_url(h, doc);
    let encoding = h
        .docs
        .try_borrow()
        .ok()
        .and_then(|d| d.get(doc as usize).map(|d| d.encoding))
        .unwrap_or(encoding_rs::UTF_8);
    Url::parse_with_base_and_encoding(input, Some(&base), encoding).ok()
}

pub fn base_url(h: &Host, doc: u32) -> Url {
    let doc_url = fallback_base_url(h, doc);
    let (href, encoding) = {
        let docs = h.docs.borrow();
        let d = docs.get(doc as usize);
        let href = d.and_then(|d| d.base_href().map(str::to_string));
        (href, d.map_or(encoding_rs::UTF_8, |d| d.encoding))
    };
    // HTML §4.2.3 "set the frozen base URL": the href, encoding-parsed against the fallback
    // base URL; one that fails, or is a data: or javascript: URL, leaves the fallback.
    match href.and_then(|href| Url::parse_with_base_and_encoding(&href, Some(&doc_url), encoding).ok()) {
        Some(u) if !matches!(u.scheme(), "data" | "javascript") => u,
        _ => doc_url,
    }
}

/// HTML §2.4.1 "fallback base URL" of document `doc`: its base URL without `<base>` elements.
pub fn fallback_base_url(h: &Host, doc: u32) -> Url {
    let doc_url = {
        let docs = h.docs.borrow();
        docs.get(doc as usize).and_then(|d| Url::parse(&d.url).ok())
    }
    .unwrap_or_else(|| h.url.borrow().clone());
    // The fallback base URL of a frame's srcdoc or about:blank document is its parent
    // document's base URL.
    let doc_url = match crate::frames::parent_of(h) {
        Some((p, _))
            if doc == h.main()
                && doc_url.scheme() == "about"
                && matches!(doc_url.pathname().as_str(), "srcdoc" | "blank") =>
        {
            base_url(&p, p.main())
        }
        _ => doc_url,
    };
    // A cloned document's fallback base URL is the base URL its source had.
    h.inherited_base.borrow().get(&doc).cloned().unwrap_or(doc_url)
}

// ---- reaching the host from natives ----

pub fn host(vm: &mut Vm) -> JsResult<Rc<Host>> {
    match vm.host::<Host>() {
        Some(h) => Ok(h),
        None => vm.type_error("no Web API host"),
    }
}

/// Read document `d`.
pub fn with_doc<R>(vm: &mut Vm, h: &Host, d: u32, f: impl FnOnce(&Document) -> R) -> JsResult<R> {
    let docs = match h.docs.try_borrow() {
        Ok(d) => d,
        Err(_) => return crate::exception::throw(vm, "InvalidStateError", "the document is busy"),
    };
    match docs.get(d as usize) {
        Some(doc) => Ok(f(doc)),
        None => vm.type_error("no such document"),
    }
}

/// Change document `d` (marks it dirty).
pub fn with_doc_mut<R>(vm: &mut Vm, h: &Host, d: u32, f: impl FnOnce(&mut Document) -> R) -> JsResult<R> {
    let mut docs = match h.docs.try_borrow_mut() {
        Ok(d) => d,
        Err(_) => return crate::exception::throw(vm, "InvalidStateError", "the document is busy"),
    };
    h.mark_doc_dirty(d);
    match docs.get_mut(d as usize) {
        Some(doc) => Ok(f(doc)),
        None => vm.type_error("no such document"),
    }
}

// ---- wrappers ----

/// The platform object for node `n` (created on first use; the same object afterwards),
/// made in the realm of its document (a node's wrapper keeps its realm when the node moves
/// to another window's document).
pub fn wrap(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<Value> {
    if let Some(o) = h.wrappers.borrow().get(&n.pack()) {
        return Ok(Value::Object(*o));
    }
    let realm = h.doc_realm.borrow().get(n.doc as usize).copied();
    if let Some(realm) = realm.filter(|&r| r != h.frames.borrow().realm) {
        if let Some(owner) = vm.realm_host::<Host>(realm) {
            if Rc::ptr_eq(&owner.nodes, &h.nodes) {
                if let Some(r) = vm.try_in_realm(realm, |vm| wrap_here(vm, &owner, n)) {
                    return r;
                }
            }
        }
    }
    wrap_here(vm, h, n)
}

/// Wrap `n` with the current realm's (`h`'s) interfaces.
fn wrap_here(vm: &mut Vm, h: &Host, n: NodeRef) -> JsResult<Value> {
    let mut c = with_doc(vm, h, n.doc, |d| class::node_class(d, n.id))?;
    if c == C::Document {
        // HTML documents are HTMLDocument, createDocument's XMLDocument, others Document.
        c = if h.doc_types.borrow().get(n.doc as usize).map(String::as_str) == Some("text/html") {
            C::HTMLDocument
        } else if h.xml_documents.borrow().contains(&n.doc) {
            C::XMLDocument
        } else {
            C::Document
        };
    }
    let proto = h.proto(c);
    // Selects and forms have indexed (and forms named) properties (HTML §4.10.7, §4.10.3).
    // Documents have named properties (HTML §3.1.6).
    let exotic = matches!(
        c,
        C::HTMLSelectElement | C::HTMLFormElement | C::Document | C::HTMLDocument | C::XMLDocument
    );
    let o = vm.new_host_object(Some(proto), c as u32, n.pack(), exotic);
    h.wrappers.borrow_mut().insert(n.pack(), o);
    if matches!(c, C::Document | C::HTMLDocument | C::XMLDocument) {
        crate::window::define_document_location(vm, h, o);
    }
    Ok(Value::Object(o))
}

pub fn wrap_opt(vm: &mut Vm, h: &Host, n: Option<NodeRef>) -> JsResult<Value> {
    match n {
        Some(n) => wrap(vm, h, n),
        None => Ok(Value::Null),
    }
}

/// `Vm::host_shares`: the windows of a page share their node store, so nodes and the
/// objects whose state lives in it (attributes, collections, ranges, iterators, registries)
/// work from any of the page's realms.
pub fn shares(vm: &Vm, c: u32, realm: u32) -> bool {
    let shared = [
        C::Node,
        C::Attr,
        C::NodeList,
        C::HTMLCollection,
        C::HTMLAllCollection,
        C::NamedNodeMap,
        C::DOMTokenList,
        C::DOMStringMap,
        C::CSSStyleDeclaration,
        C::StyleSheet,
        C::StyleSheetList,
        C::CSSRuleList,
        C::CSSRule,
        C::MediaList,
        C::MediaError,
        C::TimeRanges,
        C::AudioTrackList,
        C::VideoTrackList,
        C::TextTrackList,
        C::TextTrack,
        C::TextTrackCueList,
        C::TextTrackCue,
        C::VTTRegion,
        C::DOMImplementation,
        C::AbstractRange,
        C::NodeIterator,
        C::TreeWalker,
        C::CustomElementRegistry,
        // The page's animations are together, whose timelines and targets may be another
        // window's.
        C::AnimationTimeline,
        C::Animation,
        C::AnimationEffect,
        // Events keep their state in their own slots: one made in a window can be
        // dispatched at another window's targets of the page.
        C::Event,
        // No state of their own: any of the page's realms may call their methods.
        C::DOMParser,
        C::XMLSerializer,
    ];
    if !shared.iter().any(|&i| class::implements(c, i)) {
        return false;
    }
    match (vm.host::<Host>(), vm.realm_host::<Host>(realm)) {
        (Some(a), Some(b)) => Rc::ptr_eq(&a.nodes, &b.nodes),
        _ => false,
    }
}

/// The node a value wraps, if it is a Node.
pub fn node_of(vm: &Vm, v: &Value) -> Option<NodeRef> {
    let (c, id) = vm.host_data(v)?;
    // Attr implements Node, but its payload is an attribute record, not a tree node.
    (class::implements(c, C::Node) && !class::implements(c, C::Attr)).then(|| NodeRef::unpack(id))
}

/// `this` as an object implementing `iface`, or TypeError ("Illegal invocation", WebIDL §3.7.6).
pub fn this_of(vm: &mut Vm, this: &Value, iface: C) -> JsResult<(u32, u64)> {
    match vm.host_data(this) {
        Some((c, id)) if class::implements(c, iface) => Ok((c, id)),
        _ => vm.type_error(&format!("Illegal invocation: not a {}", class::name(iface))),
    }
}

pub fn this_node(vm: &mut Vm, this: &Value, iface: C) -> JsResult<(Rc<Host>, NodeRef)> {
    let (c, id) = this_of(vm, this, iface)?;
    if class::implements(c, C::Attr) {
        return crate::exception::throw(vm, "HierarchyRequestError", "attributes have no children");
    }
    let h = host(vm)?;
    let n = NodeRef::unpack(id);
    // Payloads are made by this crate; check anyway, since the arena indexes directly.
    let ok =
        h.docs.try_borrow().is_ok_and(|d| d.get(n.doc as usize).is_some_and(|d| (n.id.0 as usize) < d.len()));
    if !ok {
        return vm.type_error("Illegal invocation: a stale node");
    }
    Ok((h, n))
}

/// A Node argument (WebIDL conversion to an interface type).
pub fn arg_node(vm: &mut Vm, v: &Value, what: &str) -> JsResult<NodeRef> {
    match node_of(vm, v) {
        Some(n) => Ok(n),
        None => vm.type_error(&format!("{what} is not a Node")),
    }
}

// ---- conversions ----

/// ToString as a Rust string (DOMString; lone surrogates become U+FFFD).
pub fn rstr(vm: &mut Vm, v: &Value) -> JsResult<String> {
    let s = vm.to_string(v)?;
    Ok(to_rust(&s))
}

/// A `DOMString?` argument: null and undefined are None (WebIDL §3.2.21 nullable types).
pub fn rstr_opt(vm: &mut Vm, v: &Value, _undef_null: bool) -> JsResult<Option<String>> {
    match v {
        Value::Null | Value::Undefined => Ok(None),
        _ => rstr(vm, v).map(Some),
    }
}

/// [LegacyNullToEmptyString] DOMString.
pub fn rstr_null_empty(vm: &mut Vm, v: &Value) -> JsResult<String> {
    match v {
        Value::Null => Ok(String::new()),
        _ => rstr(vm, v),
    }
}

pub fn js(s: &str) -> Value {
    Value::str(s)
}

/// ToNumber then WebIDL `unsigned long` (modulo 2^32).
pub fn to_ulong(vm: &mut Vm, v: &Value) -> JsResult<u32> {
    vm.to_uint32(v)
}

/// WebIDL §3.2.20 a sequence<any> from an iterable object.
pub fn sequence(vm: &mut Vm, v: &Value) -> JsResult<Vec<Value>> {
    if !matches!(v, Value::Object(_)) {
        return vm.type_error("the value is not a sequence");
    }
    let it = vm.get_iterator(v)?;
    let mut out = Vec::new();
    while let Some(x) = vm.iter_step(it)? {
        out.push(x);
    }
    Ok(out)
}

/// Whether a value converts to a sequence (an object with a callable @@iterator).
pub fn is_iterable(vm: &mut Vm, v: &Value) -> bool {
    let Value::Object(o) = v else { return false };
    let key = PropKey::Sym(vm.realm.sym_iterator.clone());
    vm.get(*o, &key).is_ok_and(|f| vm.is_callable(&f))
}

/// A property of an options dictionary (undefined when the dictionary is undefined/null).
pub fn dict_get(vm: &mut Vm, d: &Value, name: &'static str) -> JsResult<Value> {
    match d {
        Value::Object(o) => vm.get(*o, &PropKey::lit(name)),
        Value::Undefined | Value::Null => Ok(Value::Undefined),
        _ => vm.type_error("the options must be an object"),
    }
}

/// UTF-16 length of a Rust string.
pub fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// The byte offset of UTF-16 offset `n` in `s` (clamped; inside a pair, after it).
pub fn utf16_to_byte(s: &str, n: usize) -> usize {
    let mut units = 0;
    for (i, c) in s.char_indices() {
        if units >= n {
            return i;
        }
        units += c.len_utf16();
    }
    s.len()
}
