//! `bb-engine` — the per-page pipeline:
//! fetch → decode → parse → stylesheets → images → style → layout → display list.
//!
//! [`Page::load`] runs the whole pipeline synchronously (used by headless mode
//! and by each tab's worker thread). Panics inside the pipeline are caught and
//! turned into the "BannedBrowser hit a snag" page.

mod fonts;
pub mod forms;
mod frames;
pub mod interact;
mod internal;
pub mod pointer;
mod policy;
pub mod script;
mod scroll;

pub use bb_webapi::wheel::{Hears, Wheel};
pub use forms::{FormSubmission, Landing, NavRequest, PostBody};
pub use frames::{runs_script, ChildFrame, LinkDisposition, LinkHit, MAX_FRAMES, MAX_FRAME_DEPTH};
pub use interact::{FocusKind, KeyMods, Outcome, PageKey, PopupItem, SelectPopup};
pub use internal::{about_handler, cert_error_page_html, error_page_html, snag_page_html};
pub use pointer::{Keys, Mouse};

use bb_css::{MediaContext, MediaQueryList, Rule, Stylesheet};
use bb_dom::{Document, NodeId};
use bb_layout::{ImageState, LayoutTree, Resources};
use bb_net::{Client, NetError, NetErrorKind, Request};
use bb_paint::DisplayList;
use bb_style::{Imported, Origin, Sheet, StyleEnv, StyleMap, Stylist};
use bb_url::Url;
use bb_webapi::frames::FrameOrigin;
use bb_webapi::integrity_policy::Policies;
use policy::{Guard, Purpose};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Rendering parameters for a page.
#[derive(Debug, Clone, Copy)]
pub struct PageConfig {
    /// Viewport in CSS px.
    pub viewport: (f32, f32),
    pub prefers_dark: bool,
    pub no_author_styles: bool,
    /// Overall budget for subresources (stylesheets + images).
    pub subresource_timeout: Duration,
    pub load_images: bool,
    /// Nesting depth: 0 for a tab's top-level page, +1 per frame.
    pub frame_depth: u8,
    /// The frame container's `marginwidth`/`marginheight` (HTML §15.3.3).
    pub container_margins: (Option<f32>, Option<f32>),
    /// Run page scripts (HTML's "scripting is enabled").
    pub scripting: bool,
    /// Sandboxing flags of the page's tab (`NavRequest::sandbox`), or of a frame that has no
    /// window (one of a page without scripts).
    pub sandbox: bb_webapi::sandbox::Flags,
    /// Where the page is scrolled to once it has loaded.
    pub landing: Landing,
}

impl Default for PageConfig {
    fn default() -> Self {
        PageConfig {
            viewport: (1024.0, 768.0),
            prefers_dark: false,
            no_author_styles: false,
            subresource_timeout: Duration::from_secs(20),
            load_images: true,
            frame_depth: 0,
            container_margins: (None, None),
            scripting: true,
            sandbox: 0,
            landing: Landing::Fragment,
        }
    }
}

/// Timing / diagnostic information for a load.
#[derive(Debug, Clone, Default)]
pub struct LoadStats {
    pub fetch_ms: u128,
    pub parse_ms: u128,
    pub subresources_ms: u128,
    pub style_ms: u128,
    pub layout_ms: u128,
    pub stylesheets: usize,
    pub images: usize,
    pub images_failed: usize,
}

/// See `Page::layout_key`.
type LayoutKey = (u64, usize, (f32, f32), Option<u64>);

/// A loaded page: DOM, styles, layout and display list.
pub struct Page {
    /// The document's URL, which its scripts may change (`pushState()`, `location.hash`).
    pub url: Url,
    /// The URL it was loaded from.
    pub loaded_url: Url,
    /// The base of the images and style sheets that came with it. (Links: `Page::link_base`.)
    pub base_url: Url,
    pub doc: Document,
    pub title: String,
    pub status: u16,
    pub secure: bool,
    pub sheets: Rc<Vec<Sheet>>,
    pub images: HashMap<String, ImageState>,
    pub styles: Rc<StyleMap>,
    pub layout: LayoutTree,
    /// What `layout` was made for, with `styles`.
    laid_out: Option<LayoutKey>,
    /// Its web fonts, if it has no window.
    fonts: fonts::Faces,
    pub display_list: DisplayList,
    pub favicon_url: Option<Url>,
    /// The origins of the documents around it, if no window knows them (scripting is off).
    within: Vec<FrameOrigin>,
    pub config: PageConfig,
    pub stats: LoadStats,
    /// Set when the page is an internal error page (network / snag).
    pub error: Option<NetError>,
    /// Child frames (`<frame>` in a frameset, `<iframe>`), in load order.
    pub frames: Vec<ChildFrame>,
    /// The `<frameset>` that replaces the body, for frameset documents.
    pub frameset: Option<NodeId>,
    /// Find in page: the query, its matches (rects per match, as they were laid out, and the boxes
    /// whose lines those are in) and the active one.
    pub find_query: String,
    pub find_matches: Vec<Vec<(bb_layout::BoxId, bb_paint::Rect)>>,
    pub find_active: Option<usize>,
    /// The document's character encoding (form submissions use it).
    pub encoding: &'static encoding_rs::Encoding,
    /// Keyboard focus in this document (see `interact.rs`).
    pub focus: interact::FocusState,
    /// Where the mouse is, if this is the top-level page, and what it presses.
    pub(crate) pointer: pointer::Pointer,
    pub(crate) press: Vec<pointer::Press>,
    /// What the click that `release` told the page of leaves to the browser, in which window.
    clicked: Option<(Rc<bb_webapi::Host>, bb_webapi::activation::UserAct)>,
    /// What the Space key is held on, to be clicked when it is let go of.
    held: Option<NodeId>,
    /// A newly focused area to reveal; absent for `focus({preventScroll:true})`.
    pub focus_scroll: Option<bb_paint::Rect>,
    /// A submission was blocked by an invalid control: its rect (page coordinates) and the
    /// validation message, for the browser to show (HTML §4.10.21.2 "report the problems").
    pub validation_report: Option<(bb_paint::Rect, String)>,
    /// The page's scripting global, when scripts are enabled (see `script.rs`).
    pub script: Option<bb_webapi::Window>,
    /// For a frame of a scripted page: the frame's window in the page's Window (whose
    /// document this page shows; it is lent back to the window whenever scripts run).
    pub frame_host: Option<Rc<bb_webapi::Host>>,
    /// A form submission scripts asked for (the tab follows it).
    script_submission: Option<forms::FormSubmission>,
    /// The client the page loaded with (scripts fetch with it; stylesheets are re-collected
    /// with it after scripts change them).
    pub client: Client,
    /// The style and stylesheet-link markup the sheets were collected from.
    style_signature: String,
    /// Set when scripts changed the page (the tab repaints and clears it).
    pub script_repaint: bool,
    /// Set when scripts changed the title (the tab tells the UI and clears it).
    pub script_title_changed: bool,
    /// What scripts' layout queries style and lay out with (kept current here).
    layout_ctx: Rc<std::cell::RefCell<script::LayoutCtx>>,
    /// Canvas bitmaps as images for layout, and the canvas generation they are from.
    canvas_images: HashMap<bb_dom::NodeId, Arc<bb_image::Image>>,
    canvas_gen: u64,
    /// How far down the page is scrolled, as whoever shows it knows it.
    scroll_y: f32,
    /// It was scrolled by itself (without a window), which `take_scroll` hasn't told yet.
    scrolled: bool,
}

pub(crate) struct PageResources<'a> {
    pub(crate) base: &'a Url,
    pub(crate) images: &'a HashMap<String, ImageState>,
    pub(crate) canvases: Option<&'a HashMap<bb_dom::NodeId, Arc<bb_image::Image>>>,
    pub(crate) fonts: Option<Arc<bb_text::FontScope>>,
}

impl Resources for PageResources<'_> {
    fn fonts(&self) -> Option<Arc<bb_text::FontScope>> {
        self.fonts.clone()
    }
    fn image(&self, url: &str) -> ImageState {
        self.images.get(url).cloned().unwrap_or(ImageState::Loading)
    }
    fn canvas(&self, node: bb_dom::NodeId) -> Option<Arc<bb_image::Image>> {
        self.canvases?.get(&node).cloned()
    }
    fn resolve(&self, url: &str) -> String {
        self.base.join(url.trim()).map(|u| u.href()).unwrap_or_else(|_| url.to_string())
    }
}

/// A fetched document ready to parse.
struct Fetched {
    url: Url,
    status: u16,
    secure: bool,
    html: String,
    encoding: &'static encoding_rs::Encoding,
    error: Option<NetError>,
    /// The `Refresh` header.
    refresh: Option<String>,
    /// The headers of its integrity policies and reporting endpoints.
    policies: Vec<(String, String)>,
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

thread_local! {
    /// The fetch of the document `Page::from_html_encoding` is about to show, for its
    /// window's Navigation Timing (set by `load_in`).
    static NAV_FETCH: std::cell::RefCell<Option<bb_webapi::perf::NavFetch>> = const { std::cell::RefCell::new(None) };
    /// Its `Refresh` header.
    static REFRESH: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// The headers of the integrity policies and reporting endpoints of the document being
    /// loaded.
    static POLICIES: std::cell::RefCell<Vec<(String, String)>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The policies that the next document gets from the one that it is in (a `srcdoc` one).
    static INHERITED: std::cell::RefCell<Option<Rc<Policies>>> = const { std::cell::RefCell::new(None) };
    /// The window whose document it replaces, if a `javascript:` URL made it.
    static REPLACED: std::cell::RefCell<Option<Rc<bb_webapi::Host>>> = const { std::cell::RefCell::new(None) };
}

/// Milliseconds since the epoch now.
fn epoch_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

thread_local! {
    /// The top-level document's URL while a frame's page is being built or navigated on this
    /// thread (`None` for the top-level page itself). It is the "site for cookies" of every
    /// request below it (RFC 6265bis §5.2).
    static TOP_SITE: std::cell::RefCell<Option<Url>> = const { std::cell::RefCell::new(None) };
}

thread_local! {
    /// The origins of the documents around the one that is being made.
    static WITHIN: std::cell::RefCell<Vec<FrameOrigin>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Run `f`, which makes a document in those with the origins `around`.
pub(crate) fn with_ancestors<R>(around: Vec<FrameOrigin>, f: impl FnOnce() -> R) -> R {
    let old = WITHIN.with(|w| w.replace(around));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    WITHIN.with(|w| *w.borrow_mut() = old);
    r.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// Run `f` with `top` as the top-level site, unless an outer frame already set one.
pub(crate) fn with_top_site<R>(top: &Url, f: impl FnOnce() -> R) -> R {
    let set = TOP_SITE.with(|t| {
        let mut t = t.borrow_mut();
        if t.is_none() {
            *t = Some(top.clone());
            true
        } else {
            false
        }
    });
    let r = f();
    if set {
        TOP_SITE.with(|t| *t.borrow_mut() = None);
    }
    r
}

thread_local! {
    /// The cache mode of the page load running on this thread.
    static CACHE_MODE: std::cell::Cell<bb_net::cache::CacheMode> = const { std::cell::Cell::new(bb_net::cache::CacheMode::Default) };
}

/// Run `f` with this thread's fetches using `mode` (restored afterwards).
pub(crate) fn with_cache_mode<R>(mode: bb_net::cache::CacheMode, f: impl FnOnce() -> R) -> R {
    let old = CACHE_MODE.with(|m| m.replace(mode));
    let r = f();
    CACHE_MODE.with(|m| m.set(old));
    r
}

pub(crate) fn cache_mode() -> bb_net::cache::CacheMode {
    CACHE_MODE.with(|m| m.get())
}

/// The top-level site for requests made while building `page_url`'s document.
pub(crate) fn top_site(page_url: &Url) -> Url {
    TOP_SITE.with(|t| t.borrow().clone()).unwrap_or_else(|| page_url.clone())
}

/// Cookie context of a request made by a document (a subresource), or of a frame's document.
pub(crate) fn subresource_context(page_url: &Url) -> bb_net::cookies::CookieContext {
    bb_net::cookies::CookieContext {
        site_for_cookies: Some(top_site(page_url)),
        top_level_navigation: false,
        ..Default::default()
    }
}

/// The markup stylesheets come from: `<style>` text and stylesheet `<link>`s (if scripts
/// change it, the sheets are collected again).
pub(crate) fn style_signature(doc: &Document) -> String {
    // Adopted style sheets change them too.
    let mut s = format!("{}\u{1}", doc.adopted_generation);
    for n in doc.shadow_including_descendants(Document::ROOT) {
        // CSSOM edits and disabled sheets change the sheets too.
        if doc.is_html(n, "style") || doc.is_html(n, "link") {
            if let Some(t) = doc.sheet_override(n) {
                s.push('\u{2}');
                s.push_str(t);
            }
            if doc.sheet_disabled(n) {
                s.push('\u{3}');
            }
            if doc.sheet_refused(n) {
                s.push('\u{4}');
            }
            // Which media it is for, and which tree.
            for name in ["media", "type"] {
                s.push_str(doc.attr(n, name).unwrap_or(""));
                s.push(' ');
            }
            s.push_str(&doc.tree_root(n).0.to_string());
        }
        if doc.is_html(n, "style") {
            s.push_str(&doc.text_content(n));
            s.push('\u{1}');
        } else if doc.is_html(n, "link") {
            for name in ["rel", "href", "integrity", "crossorigin"] {
                s.push_str(doc.attr(n, name).unwrap_or(""));
                s.push(' ');
            }
            s.push(if doc.is_stylesheet_link(n) { '\u{1}' } else { '\u{4}' });
        }
    }
    s
}

impl Fetched {
    /// What is shown for a document that a policy keeps out of a frame.
    fn refused(url: &Url) -> Fetched {
        let html = error_page_html(
            "Access blocked",
            "A security policy doesn't let this page be shown here.",
            &url.href(),
            "",
        );
        Fetched {
            url: url.clone(),
            status: 0,
            secure: false,
            html,
            encoding: encoding_rs::UTF_8,
            error: None,
            refresh: None,
            policies: Vec::new(),
        }
    }
}

/// Fetch a document. `frame_top`: for a frame's document, the top-level document's URL (its
/// site for cookies); `None` for a top-level navigation.
/// `framed`: what a frame's must satisfy.
fn fetch_document(
    client: &Client,
    url: &Url,
    frame_top: Option<&Url>,
    post: Option<&PostBody>,
    framed: Option<&policy::Framed>,
) -> Fetched {
    let mut req = match post {
        Some(p) => Request::post(url.clone(), &p.content_type, p.body.clone()),
        None => Request::get(url.clone()),
    };
    req.timeout = Duration::from_secs(45);
    req.cache_mode = cache_mode();
    if framed.is_some_and(|f| !f.prepare(&mut req)) {
        return Fetched::refused(url);
    }
    if let Some(top) = frame_top {
        req.cookie_context = bb_net::cookies::CookieContext {
            site_for_cookies: Some(top.clone()),
            top_level_navigation: false,
            ..Default::default()
        };
    }
    match client.fetch(req) {
        Ok(resp) => {
            let ct = resp.content_type();
            let essence = ct
                .as_ref()
                .map(|c| c.essence.clone())
                .unwrap_or_else(|| bb_net::mime::sniff(&resp.body).to_string());
            let charset = ct.as_ref().and_then(|c| c.charset.clone());
            let refresh = resp.headers.get_combined("refresh");
            let headers: Vec<(String, String)> =
                resp.headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            if framed.is_some_and(|f| !f.allows(&headers, &resp.url)) {
                return Fetched::refused(&resp.url);
            }
            let policies = bb_webapi::integrity_policy::headers(&headers);
            let mut encoding = encoding_rs::UTF_8;
            let html = if essence == "text/html" || essence == "application/xhtml+xml" || essence.is_empty() {
                let (html, enc) = bb_net::encoding::decode_html(&resp.body, charset.as_deref());
                encoding = enc;
                html
            } else if essence.starts_with("image/") {
                format!(
                    "<!DOCTYPE html><html><head><title>{t}</title><style>html{{background:#222}}body{{margin:0;display:flex}}img{{margin:auto}}</style></head><body><img src=\"{u}\"></body></html>",
                    t = escape_html(resp.url.pathname().rsplit('/').next().unwrap_or("")),
                    u = escape_html(&resp.url.href())
                )
            } else if essence.starts_with("text/")
                || essence == "application/json"
                || essence == "application/javascript"
                || essence == "application/xml"
            {
                let (text, _) =
                    bb_net::encoding::decode_html(&resp.body, charset.as_deref().or(Some("utf-8")));
                format!("<!DOCTYPE html><html><head><title>{}</title></head><body><pre style=\"white-space:pre-wrap;word-wrap:break-word\">{}</pre></body></html>", escape_html(&resp.url.href()), escape_html(&text))
            } else {
                // TODO(M9): hand non-renderable types to the downloads manager.
                error_page_html(
                    "Can't show this file",
                    &format!("BannedBrowser can't display files of type {essence} yet."),
                    &resp.url.href(),
                    "",
                )
            };
            Fetched {
                url: resp.url,
                status: resp.status,
                secure: resp.secure,
                html,
                encoding,
                error: None,
                refresh,
                policies,
            }
        }
        Err(e) => {
            let (title, msg) = match e.kind {
                NetErrorKind::Dns => (
                    "Hmm. We're having trouble finding that site.",
                    "BannedBrowser can't find the server for this address.",
                ),
                NetErrorKind::Connect => {
                    ("Unable to connect", "BannedBrowser can't establish a connection to the server.")
                }
                NetErrorKind::Timeout => {
                    ("The connection has timed out", "The server took too long to respond.")
                }
                NetErrorKind::Certificate => (
                    "Warning: Potential Security Risk Ahead",
                    "The site's certificate is not trusted. Someone could be trying to impersonate it.",
                ),
                NetErrorKind::Tls => {
                    ("Secure Connection Failed", "An error occurred during a connection to the server.")
                }
                NetErrorKind::FileNotFound => {
                    ("File not found", "BannedBrowser can't find the file or page.")
                }
                NetErrorKind::UnsupportedScheme => {
                    ("The address wasn't understood", "BannedBrowser doesn't know how to open this address.")
                }
                NetErrorKind::Blocked => {
                    ("Access blocked", "The connection was refused by a proxy or policy.")
                }
                NetErrorKind::TooManyRedirects => (
                    "The page isn't redirecting properly",
                    "The server is redirecting in a way that will never complete.",
                ),
                _ => ("Problem loading page", "The page could not be loaded."),
            };
            let html = match &e.certificate {
                Some(problem) => internal::cert_error_page_html(problem),
                None => error_page_html(title, msg, &url.href(), &e.message),
            };
            Fetched {
                url: url.clone(),
                status: 0,
                secure: false,
                html,
                encoding: encoding_rs::UTF_8,
                error: Some(e),
                refresh: None,
                policies: Vec::new(),
            }
        }
    }
}

/// Collect `<style>` and `<link rel=stylesheet>` in document order, fetching
/// external sheets (and `@import`s) in parallel.
pub(crate) fn collect_stylesheets(
    client: &Client,
    doc: &Document,
    base: &Url,
    media: &MediaContext,
    deadline: Instant,
    guard: &Guard,
) -> Vec<Sheet> {
    enum Src {
        Inline(String, MediaQueryList),
        External(SubRequest, MediaQueryList),
        /// Text script set through the CSSOM, with the URL it resolves against.
        Edited(String, Url, MediaQueryList),
    }
    // Sheets in shadow trees style only their tree (CSS Scoping §3), so each has its scope.
    let mut srcs = Vec::new();
    for n in doc.shadow_including_descendants(Document::ROOT) {
        let Some(e) = doc.element(n) else { continue };
        if e.ns != bb_dom::Namespace::Html {
            continue;
        }
        let scope = doc.containing_shadow_root(n);
        let media_attr = || e.attr("media").map(MediaQueryList::parse_str).unwrap_or_default();
        // CSSOM: a sheet script disabled doesn't apply; one script edited applies its text.
        // Nor does one that the document's policies keep out.
        if (e.name == "style" || e.name == "link") && (doc.sheet_disabled(n) || doc.sheet_refused(n)) {
            continue;
        }
        if let Some(text) = doc.sheet_override(n) {
            let own = (e.name == "link")
                .then(|| e.attr("href").and_then(|h| base.join(h.trim()).ok()))
                .flatten()
                .unwrap_or_else(|| base.clone());
            srcs.push((Src::Edited(text.to_string(), own, media_attr()), scope));
            continue;
        }
        if e.name == "style" {
            srcs.push((Src::Inline(doc.text_content(n), media_attr()), scope));
        } else if e.name == "link" {
            if doc.is_stylesheet_link(n) {
                if let Some(href) = e.attr("href") {
                    if let Ok(url) = base.join(href.trim()) {
                        let request = SubRequest {
                            url,
                            cors: e.attr("crossorigin").map(|v| v.eq_ignore_ascii_case("use-credentials")),
                            integrity: e.attr("integrity").unwrap_or("").to_string(),
                            purpose: Purpose { nonce: guard.nonce(doc, n), ..Purpose::new("style") },
                        };
                        // (bb-webapi reports what these refuse.)
                        let quiet = Purpose { quiet: true, ..request.purpose.clone() };
                        if !guard.allows(&request.url, &quiet) {
                            continue;
                        }
                        // Subresource Integrity §3.8.2.
                        if guard.policies.blocks(
                            &request.url,
                            "style",
                            request.cors.is_some(),
                            &request.integrity,
                        ) {
                            continue;
                        }
                        srcs.push((Src::External(request, media_attr()), scope));
                    }
                }
            }
        }
    }
    // CSSOM §6.2.2: each tree's adopted style sheets follow its own.
    for root in doc.adopted_roots() {
        let scope = (root != Document::ROOT).then_some(root);
        for (text, media) in doc.adopted_sheets(root) {
            srcs.push((Src::Inline(text.clone(), MediaQueryList::parse_str(media)), scope));
        }
    }
    // Fetch external sheets in parallel.
    let requests: Vec<SubRequest> = srcs
        .iter()
        .filter_map(|(s, _)| if let Src::External(r, _) = s { Some(r.clone()) } else { None })
        .collect();
    // (CORS is about the document's origin, which its base URL may not have.)
    let page = Url::parse(&doc.url).unwrap_or_else(|_| base.clone());
    let fetched = sheet_texts(fetch_all(client, requests, deadline, &page, guard));
    let mut out = Vec::new();
    for (s, scope) in srcs {
        let (ss, url, media_list) = match s {
            Src::Inline(css, m) => (Stylesheet::parse(&css), base.clone(), m),
            Src::Edited(css, u, m) => (parse_sheet(&css, &u, false), u, m),
            Src::External(r, m) => {
                let Some(Some((css, clean))) = fetched.get(&r.key()) else { continue };
                (parse_sheet(css, &r.url, !clean), r.url, m)
            }
        };
        let mut imports = Vec::new();
        if media_list.evaluate(media) {
            imports = resolve_imports(client, &ss, &url, media, deadline, &page, guard, 0);
        }
        out.push(Sheet {
            origin: Origin::Author,
            stylesheet: Rc::new(ss),
            media: media_list,
            scope,
            imports,
        });
    }
    out
}

/// The style sheet `css` from `url`, which what it refers to is relative to. `hidden`: see
/// `Stylesheet`.
fn parse_sheet(css: &str, url: &Url, hidden: bool) -> Stylesheet {
    // (A mere fragment is of the document: CSS Values 4 §4.5.4.)
    let resolve = |u: &str| url.join(u.trim()).ok().filter(|_| !u.starts_with('#')).map(|u| u.href());
    Stylesheet { hidden, ..Stylesheet::parse_at(css, &resolve) }
}

/// The sheets that `sheet` imports, for the document at `page` (CSS Cascade 5 §2).
#[allow(clippy::too_many_arguments)]
fn resolve_imports(
    client: &Client,
    sheet: &Stylesheet,
    base: &Url,
    ctx: &MediaContext,
    deadline: Instant,
    page: &Url,
    guard: &Guard,
    depth: usize,
) -> Vec<Option<Imported>> {
    let purpose = Purpose::new("style");
    // (§2.1: one whose `supports()` condition doesn't hold must not be fetched.)
    let urls: Vec<Option<Url>> = sheet
        .rules
        .iter()
        .filter_map(|r| match r {
            Rule::Import { url, media, supported, .. } => {
                let url = base.join(url).ok().filter(|u| {
                    *supported
                        && depth < 4
                        && media.evaluate(ctx)
                        && !guard.policies.blocks(u, "style", false, "")
                        && guard.allows(u, &purpose)
                });
                Some(url)
            }
            _ => None,
        })
        .collect();
    if urls.iter().all(|u| u.is_none()) {
        return Vec::new();
    }
    let requests = urls.iter().flatten().map(|u| SubRequest::plain(u.clone(), purpose.clone())).collect();
    let texts = sheet_texts(fetch_all(client, requests, deadline, page, guard));
    let import = |url: Option<Url>| {
        let url = url?;
        let (css, clean) = texts.get(&url.href())?.as_ref()?;
        let stylesheet = parse_sheet(css, &url, sheet.hidden || !clean);
        let imports = resolve_imports(client, &stylesheet, &url, ctx, deadline, page, guard, depth + 1);
        Some(Imported { stylesheet: Rc::new(stylesheet), imports })
    };
    urls.into_iter().map(import).collect()
}

/// A subresource's request: a no-cors one, or for a link with a crossorigin attribute a CORS
/// one (with credentials or without).
#[derive(Clone)]
struct SubRequest {
    url: Url,
    cors: Option<bool>,
    integrity: String,
    purpose: Purpose,
}

impl SubRequest {
    fn plain(url: Url, purpose: Purpose) -> SubRequest {
        SubRequest { url, cors: None, integrity: String::new(), purpose }
    }

    /// Identifies its response: the URL, and what else decides whether it may be used.
    fn key(&self) -> String {
        if self.cors.is_none() && self.integrity.is_empty() {
            return self.url.href();
        }
        format!("{}\0{:?}\0{}", self.url.href(), self.cors, self.integrity)
    }

    /// Its response's body, if the document at `page` may use it: a CORS request's response
    /// must be shared with it, and match the integrity metadata. And whether scripts may know it.
    fn body(&self, page: &Url, resp: bb_net::Response, start: Instant) -> Result<Loaded, String> {
        let asserts = ["unencoded-digest", "signature-input"].iter().any(|h| resp.headers.get(h).is_some());
        let url_list = resp.url_list.clone();
        let mut urls: Vec<&Url> = url_list.iter().collect();
        if urls.is_empty() {
            urls.push(&self.url);
        }
        if self.cors.is_none() && self.integrity.is_empty() && !asserts {
            let own = !urls.iter().any(|u| bb_webapi::integrity::cross_origin(page, u));
            return Ok((resp.body, own));
        }
        let resp = script::web_response(resp, start);
        // (A body that broke off can't be told from a changed one: the digest decides.)
        let clean = bb_webapi::integrity::sheet_allowed(page, &urls, &resp, self.cors, &self.integrity)?;
        Ok((resp.body, clean))
    }
}

/// The body of a subresource, and whether scripts may know it (it is same-origin with the document,
/// or shared by CORS).
type Loaded = (Vec<u8>, bool);

/// Fetch subresources of the document at `page_url` in parallel; by `SubRequest::key`.
fn fetch_all(
    client: &Client,
    requests: Vec<SubRequest>,
    deadline: Instant,
    page_url: &Url,
    guard: &Guard,
) -> HashMap<String, Result<Loaded, String>> {
    let ctx = subresource_context(page_url);
    let mode = cache_mode();
    let mut out = HashMap::new();
    if requests.is_empty() {
        return out;
    }
    let mut uniq: Vec<(SubRequest, Option<bb_net::RedirectFilter>)> = Vec::new();
    for r in requests {
        if !uniq.iter().any(|(x, _)| x.key() == r.key()) {
            let filter = guard.redirects(&r.url, &r.purpose);
            uniq.push((r, filter));
        }
    }
    let workers = uniq.len().min(6);
    let queue = std::sync::Mutex::new(uniq);
    let results = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                let next = queue.lock().ok().and_then(|mut q| q.pop());
                let Some((sub, filter)) = next else { break };
                let remaining = deadline.saturating_duration_since(Instant::now());
                let r = if remaining.is_zero() {
                    Err("timed out".to_string())
                } else {
                    let mut req = Request::get(sub.url.clone());
                    req.timeout = remaining.min(Duration::from_secs(20));
                    req.cookie_context = ctx.clone();
                    req.cache_mode = mode;
                    req.redirects_to = filter;
                    if let Some(v) = bb_webapi::integrity::accept_signature(&sub.integrity) {
                        req.headers.set("Accept-Signature", &v);
                    }
                    if let Some(include) = sub.cors {
                        // Fetch §3.2 the Origin header; "same-origin" credentials.
                        if bb_webapi::integrity::cross_origin(page_url, &sub.url) {
                            req.headers.set("Origin", &page_url.origin().serialize());
                        }
                        if !include {
                            req.credentials_origin = Some(page_url.origin());
                        }
                    }
                    let start = Instant::now();
                    match client.fetch(req) {
                        Ok(resp) if resp.ok() || resp.status == 0 => sub.body(page_url, resp, start),
                        Ok(resp) => Err(format!("HTTP {}", resp.status)),
                        Err(e) => Err(e.to_string()),
                    }
                };
                if let Ok(mut res) = results.lock() {
                    res.push((sub.key(), r));
                }
            });
        }
    });
    guard.follow_up();
    for (k, v) in results.into_inner().unwrap_or_default() {
        out.insert(k, v);
    }
    out
}

/// `fetch_all` for images, but for those that the document's policies refuse.
fn fetch_images(
    client: &Client,
    requests: Vec<SubRequest>,
    deadline: Instant,
    page_url: &Url,
    guard: &Guard,
) -> HashMap<String, Result<Vec<u8>, String>> {
    let (allowed, refused): (Vec<_>, Vec<_>) =
        requests.into_iter().partition(|r| guard.allows(&r.url, &r.purpose));
    let loaded = fetch_all(client, allowed, deadline, page_url, guard);
    let mut out: HashMap<_, _> = loaded.into_iter().map(|(k, r)| (k, r.map(|(body, _)| body))).collect();
    out.extend(refused.into_iter().map(|r| (r.key(), Err(bb_webapi::violation::BLOCKED.to_string()))));
    out
}

/// The texts of style sheets, and whether they are origin-clean (CSSOM §6.1).
fn sheet_texts(fetched: HashMap<String, Result<Loaded, String>>) -> HashMap<String, Option<(String, bool)>> {
    let text = |b: Vec<u8>| bb_net::encoding::decode_html(&b, Some("utf-8")).0;
    fetched.into_iter().map(|(k, v)| (k, v.ok().map(|(b, clean)| (text(b), clean)))).collect()
}

/// `<base href>` (HTML §4.2.3), else the document URL.
fn base_url(doc: &Document, url: &Url) -> Url {
    doc.base_href().and_then(|h| url.join(h.trim()).ok()).unwrap_or_else(|| url.clone())
}

fn favicon(doc: &Document, base: &Url, guard: &Guard) -> Option<Url> {
    let purpose = Purpose::new("image");
    for n in doc.elements_by_tag("link") {
        let rel = doc.attr(n, "rel").unwrap_or("").to_ascii_lowercase();
        if rel.split_ascii_whitespace().any(|r| r == "icon") {
            if let Some(h) = doc.attr(n, "href") {
                if let Ok(u) = base.join(h.trim()) {
                    return guard.allows(&u, &purpose).then_some(u);
                }
            }
        }
    }
    if matches!(base.scheme(), "http" | "https") {
        // (The page didn't ask for this one.)
        let purpose = Purpose { quiet: true, ..purpose };
        return base.join("/favicon.ico").ok().filter(|u| guard.allows(u, &purpose));
    }
    None
}

/// The images that `doc` shows.
fn image_requests(doc: &Document, styles: &StyleMap, base: &Url) -> Vec<SubRequest> {
    let mut out = Vec::new();
    let request = |url: Url| SubRequest::plain(url, Purpose::new("image"));
    for n in doc.descendants(Document::ROOT) {
        let Some(e) = doc.element(n) else { continue };
        let src = match e.name.as_str() {
            "img" => e.attr("src"),
            "input" if e.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("image")) => e.attr("src"),
            _ => None,
        };
        if let Some(s) = src.filter(|s| !s.trim().is_empty()) {
            if let Ok(u) = base.join(s.trim()) {
                // (bb-webapi loads what `<img>`s show too.)
                let quiet = e.name == "img";
                out.push(SubRequest::plain(u, Purpose { quiet, ..Purpose::new("image") }));
            }
        }
        if let Some(st) = styles.get(n) {
            if st.display == bb_style::Display::None {
                continue;
            }
            for layer in &st.background {
                if let Some(bb_style::Image::Url(u)) = &layer.image {
                    if let Ok(u) = base.join(u.trim()) {
                        out.push(request(u));
                    }
                }
            }
            if let Some(li) = &st.list_style_image {
                if let Ok(u) = base.join(li.trim()) {
                    out.push(request(u));
                }
            }
        }
    }
    out
}

impl Page {
    /// Load and render `url` completely (blocking).
    pub fn load(client: &Client, url: &Url, config: PageConfig) -> Page {
        Self::load_in(client, url, config, None, None, None)
    }

    /// Load a navigation request (a URL, or a form POST) completely (blocking).
    pub fn load_request(client: &Client, req: &NavRequest, config: PageConfig) -> Page {
        let config = PageConfig { landing: req.landing, ..config };
        with_cache_mode(req.cache_mode, || {
            Self::load_in(client, &req.url, config, None, req.post.as_ref(), None)
        })
    }

    /// Load `url`; `frame_top` is the top-level document's URL when this page is a frame.
    pub(crate) fn load_in(
        client: &Client,
        url: &Url,
        config: PageConfig,
        frame_top: Option<&Url>,
        post: Option<&PostBody>,
        framed: Option<&policy::Framed>,
    ) -> Page {
        let started = Instant::now();
        let started_epoch = epoch_ms();
        let fetched = fetch_document(client, url, frame_top, post, framed);
        let fetch_ms = started.elapsed().as_millis();
        // Navigation Timing: the fetch's start, end, status and size (the transport's
        // phases aren't kept for documents yet).
        let same_origin = fetched.url.origin() == url.origin();
        REFRESH.with(|r| *r.borrow_mut() = fetched.refresh.clone());
        POLICIES.with(|p| *p.borrow_mut() = fetched.policies.clone());
        NAV_FETCH.with(|n| {
            *n.borrow_mut() = Some(bb_webapi::perf::NavFetch {
                start: started_epoch,
                hop_start: started_epoch,
                end: epoch_ms(),
                redirects: 0,
                same_origin,
                redirects_allowed: same_origin,
                timing: None,
                status: fetched.status,
                content_type: "text/html".into(),
                content_encoding: String::new(),
                server_timing: String::new(),
                decoded: fetched.html.len() as u64,
                https: fetched.secure,
            })
        });
        let mut page = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            Page::from_html_encoding(
                client,
                &fetched.html,
                &fetched.url,
                config,
                fetched.status,
                fetched.secure,
                fetched.encoding,
            )
        })) {
            Ok(p) => p,
            Err(panic) => {
                let detail = panic
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_default();
                log::error!("page pipeline panicked for {}: {detail}", fetched.url);
                let html = snag_page_html(&fetched.url.href(), &detail);
                Page::from_html(client, &html, &fetched.url, config, 0, false)
            }
        };
        page.error = fetched.error;
        page.encoding = fetched.encoding;
        page.stats.fetch_ms = fetch_ms;
        page
    }

    /// Run the pipeline on already-fetched HTML.
    pub fn from_html(
        client: &Client,
        html: &str,
        url: &Url,
        config: PageConfig,
        status: u16,
        secure: bool,
    ) -> Page {
        Self::from_html_encoding(client, html, url, config, status, secure, encoding_rs::UTF_8)
    }

    /// Parse decoded HTML while retaining its original encoding for scripts and forms.
    pub(crate) fn from_html_encoding(
        client: &Client,
        html: &str,
        url: &Url,
        config: PageConfig,
        status: u16,
        secure: bool,
        encoding: &'static encoding_rs::Encoding,
    ) -> Page {
        let stats = LoadStats::default();
        let t0 = Instant::now();
        // With scripting on, the parser runs the page's scripts as it goes (bb-webapi).
        let scripting = config.scripting && url.scheme() != "about" && status != 0;
        let mut window = None;
        let layout_ctx =
            Rc::new(std::cell::RefCell::new(script::LayoutCtx::new(url.clone(), config, client.clone())));
        let policies = POLICIES.with(|p| std::mem::take(&mut *p.borrow_mut()));
        let own = match INHERITED.with(|p| p.borrow_mut().take()) {
            Some(inherited) => inherited,
            None => Rc::new(Policies::from_headers(&policies, url)),
        };
        layout_ctx.borrow_mut().policies = own;
        let mut doc = if scripting {
            let emb = Rc::new(script::PageEmbedder::new(
                client.clone(),
                url.clone(),
                config.viewport,
                layout_ctx.clone(),
            ));
            let mut w = bb_webapi::Window::new(url.clone(), emb);
            w.host.docs.borrow_mut()[0].encoding = encoding;
            let nav = NAV_FETCH.with(|n| n.borrow_mut().take());
            let refresh = REFRESH.with(|r| r.borrow_mut().take());
            // Navigation Timing's type, from how the navigation uses the cache: a reload
            // revalidates or bypasses it, Back/Forward takes any entry.
            let kind = match cache_mode() {
                bb_net::cache::CacheMode::Reload | bb_net::cache::CacheMode::NoCache => "reload",
                bb_net::cache::CacheMode::ForceCache => "back_forward",
                _ => "navigate",
            };
            w.set_navigation(nav, kind);
            bb_webapi::sandbox::restrict(&w.host, config.sandbox);
            match config.landing {
                Landing::Fragment => {}
                Landing::Restore(y) => bb_webapi::scroll::land_at(&w.host, Some((0.0, y.into()))),
                Landing::Stay => bb_webapi::scroll::land_at(&w.host, None),
            }
            if !policies.is_empty() {
                bb_webapi::integrity_policy::declare(&w.host, &policies);
            }
            if let Some(old) = REPLACED.with(|r| r.borrow_mut().take()) {
                bb_webapi::script_url::replace_page(&old, &w.host);
            }
            layout_ctx.borrow_mut().scripting = bb_webapi::sandbox::scripting(&w.host);
            if let Some(r) = refresh {
                bb_webapi::refresh::declare(&w.host, &r);
            }
            w.load_html(html);
            // The page's load waits for its frames' documents (and their scripts).
            w.settle_frames();
            let mut d = Document::new();
            w.swap_document(&mut d);
            window = Some(w);
            d
        } else {
            let mut doc = bb_html::parse_document_with_shadow_roots(html);
            if status != 0 {
                let mut ctx = layout_ctx.borrow_mut();
                let mut policies = (*ctx.policies).clone();
                bb_webapi::violation::hold(&mut policies.csp, &mut doc, url);
                ctx.policies = Rc::new(policies);
            }
            doc
        };
        doc.url = url.href();
        doc.encoding = encoding;
        let scripting = scripting && layout_ctx.borrow().scripting;
        Self::assemble(
            client, doc, url, config, status, secure, window, None, layout_ctx, stats, t0, scripting,
        )
    }

    /// A frame's page showing the document of `host`, a frame window of a scripted page.
    /// `parent_base` is the parent document's base URL (a srcdoc or about:blank document's
    /// fallback base URL).
    pub fn from_frame_host(
        client: &Client,
        host: Rc<bb_webapi::Host>,
        config: PageConfig,
        parent_base: &Url,
    ) -> Page {
        let t0 = Instant::now();
        let mut doc = Document::new();
        host.embedder.set_viewport(config.viewport.0 as f64, config.viewport.1 as f64);
        bb_webapi::frames::swap_document(&host, &mut doc);
        let url = host.url.borrow().clone();
        doc.url = url.href();
        let secure = url.scheme() == "https";
        let layout_ctx = host
            .embedder
            .as_any()
            .and_then(|e| e.downcast_ref::<script::PageEmbedder>())
            .map(|e| e.layout.clone())
            .unwrap_or_else(|| {
                Rc::new(std::cell::RefCell::new(script::LayoutCtx::new(url.clone(), config, client.clone())))
            });
        layout_ctx.borrow_mut().host = Rc::downgrade(&host);
        if url.scheme() == "about" {
            layout_ctx.borrow_mut().base = base_url(&doc, parent_base);
        }
        // (A sandbox can turn its scripts off.)
        let scripting = bb_webapi::sandbox::scripting(&host);
        layout_ctx.borrow_mut().scripting = scripting;
        let stats = LoadStats::default();
        let mut page = Self::assemble(
            client,
            doc,
            &url,
            config,
            200,
            secure,
            None,
            Some(host),
            layout_ctx,
            stats,
            t0,
            scripting,
        );
        if url.scheme() == "about" {
            page.base_url = base_url(&page.doc, parent_base);
        }
        page
    }

    /// The pipeline after parsing: stylesheets, styles, images, layout, frames, load event.
    #[allow(clippy::too_many_arguments)]
    fn assemble(
        client: &Client,
        doc: Document,
        url: &Url,
        config: PageConfig,
        status: u16,
        secure: bool,
        window: Option<bb_webapi::Window>,
        frame_host: Option<Rc<bb_webapi::Host>>,
        layout_ctx: Rc<std::cell::RefCell<script::LayoutCtx>>,
        mut stats: LoadStats,
        t0: Instant,
        scripting: bool,
    ) -> Page {
        let base = if frame_host.is_some() && url.scheme() == "about" {
            layout_ctx.borrow().base.clone()
        } else {
            base_url(&doc, url)
        };
        // HTML §15.6: a frameset document renders its frames instead of a body.
        let frameset = doc.body().filter(|&b| doc.is_html(b, "frameset"));
        stats.parse_ms = t0.elapsed().as_millis();
        let t1 = Instant::now();
        let deadline = Instant::now() + config.subresource_timeout;
        let media = MediaContext {
            width: config.viewport.0,
            height: config.viewport.1,
            dark: config.prefers_dark,
            print: false,
            dppx: 1.0,
        };
        let guard = layout_ctx.borrow().guard();
        let author = if config.no_author_styles {
            Vec::new()
        } else {
            collect_stylesheets(client, &doc, &base, &media, deadline, &guard)
        };
        stats.stylesheets = author.len();
        let mut sheets = bb_style::ua_sheets(doc.quirks_mode == bb_dom::QuirksMode::Quirks);
        if scripting {
            sheets.push(bb_style::ua_scripting_sheet());
        }
        sheets.extend(author);
        let style_signature = style_signature(&doc);
        let env = StyleEnv {
            viewport: config.viewport,
            prefers_dark: config.prefers_dark,
            no_author_styles: config.no_author_styles,
            min_font_size: 0.0,
            container_margins: config.container_margins,
        };
        let ts = Instant::now();
        let stylist = Stylist::new(&sheets, media);
        let has_fonts = !stylist.font_faces.is_empty();
        let styles = stylist.compute(&doc, &env);
        stats.style_ms = ts.elapsed().as_millis();
        // Images (after styles, so background images are known).
        let mut images = HashMap::new();
        if config.load_images {
            let requests = image_requests(&doc, &styles, &base);
            for (k, v) in fetch_images(client, requests, deadline, url, &guard) {
                let st = match v {
                    Ok(bytes) => match bb_image::decode(&bytes) {
                        Ok(img) => ImageState::Ready(Arc::new(img)),
                        Err(e) => {
                            log::debug!("image {k}: {e}");
                            ImageState::Broken
                        }
                    },
                    Err(e) => {
                        log::debug!("image {k}: {e}");
                        ImageState::Broken
                    }
                };
                if matches!(st, ImageState::Broken) {
                    stats.images_failed += 1;
                }
                stats.images += 1;
                images.insert(k, st);
            }
        }
        stats.subresources_ms = t1.elapsed().as_millis();
        let title = doc.title();
        let favicon_url = favicon(&doc, &base, &guard);
        let encoding = doc.encoding;
        let mut page = Page {
            canvas_images: HashMap::new(),
            canvas_gen: u64::MAX,
            scroll_y: 0.0,
            scrolled: false,
            url: url.clone(),
            loaded_url: url.clone(),
            base_url: base,
            title,
            status,
            secure,
            sheets: Rc::new(sheets),
            images,
            styles: Rc::new(styles),
            layout: LayoutTree::empty(config.viewport),
            laid_out: None,
            fonts: Default::default(),
            display_list: DisplayList::default(),
            favicon_url,
            within: WITHIN.with(|w| w.borrow().clone()),
            config,
            stats,
            doc,
            error: None,
            frames: Vec::new(),
            frameset,
            find_query: String::new(),
            find_matches: Vec::new(),
            find_active: None,
            encoding,
            focus: interact::FocusState { window_focus: true, ..Default::default() },
            focus_scroll: None,
            pointer: Default::default(),
            press: Vec::new(),
            clicked: None,
            held: None,
            validation_report: None,
            script: window,
            frame_host,
            script_submission: None,
            client: client.clone(),
            style_signature,
            script_repaint: false,
            script_title_changed: false,
            layout_ctx,
        };
        {
            let mut ctx = page.layout_ctx.borrow_mut();
            ctx.base = page.base_url.clone();
            ctx.follow(&page.sheets, &page.style_signature, page.config);
        }
        let has_fonts =
            has_fonts || page.page_host().is_some_and(|h| bb_webapi::fonts::document_scope(&h).is_some());
        if has_fonts {
            // (The page is laid out here if it gets any.)
            page.with_window(|w| w.load_fonts(false, true));
        }
        if page.laid_out.is_none() {
            page.relayout_styles_ready();
        }
        page.load_frames(client);
        // HTML §13.2.7 "the end": the load event once subresources are in.
        page.with_window(|w| {
            w.load_fonts(true, true);
            w.fire_load();
        });
        if page.page_host().is_none() {
            page.land();
        }
        page
    }

    /// Scroll a page without a window (one without scripts) to where it was, or to what its URL's
    /// fragment names (HTML §7.4.6.4 "scroll to the fragment").
    fn land(&mut self) {
        use bb_webapi::scroll::Part;
        let part = bb_webapi::scroll::indicated_part(&self.doc, self.url.fragment());
        let mut to = 0.0;
        if let Part::Element(n) = part {
            self.doc.set_target(Some(n));
            self.restyle();
            self.reveal_node_in_elements(n, true);
            // (What doesn't scroll is in view already.)
            to = bb_layout::element_box(&self.layout, &self.doc, n)
                .filter(|b| !b.fixed)
                .map_or(0.0, |b| b.border.y);
        }
        match self.config.landing {
            Landing::Fragment => {}
            Landing::Restore(y) => to = y,
            Landing::Stay => return,
        }
        self.scroll_y = to.clamp(0.0, self.max_scroll());
        self.place_fixed();
        self.scrolled = self.scroll_y > 0.0;
    }

    /// Lend the document (and its frames' documents) to the page's Window for `f`, then
    /// restyle what scripts changed.
    pub fn with_window(&mut self, f: impl FnOnce(&mut bb_webapi::Window)) {
        let Some(mut w) = self.script.take() else { return };
        w.swap_document(&mut self.doc);
        self.lend_frame_documents();
        f(&mut w);
        w.update_styles();
        self.lend_frame_documents();
        w.swap_document(&mut self.doc);
        let dirty = w.take_dirty();
        self.url.clone_from(&w.host.url.borrow());
        self.sync_frame_urls();
        // form.submit(): a submission without a submit event (HTML §4.10.21.3 step 6).
        if let Some(submission) = w.take_form_submission() {
            self.script_submission = Some(submission.into());
        } else if w.host.pending_navigation.borrow().is_some() {
            // A navigation after it takes its place.
            self.script_submission = None;
        }
        for line in w.take_console() {
            log::info!("console [{}]: {line}", self.url);
        }
        let focus = w.take_focus_request();
        self.script = Some(w);
        if dirty {
            self.after_script_mutation();
            self.script_repaint = true;
        } else if self.follow_element_scrolls() {
            self.script_repaint = true;
        }
        if self.sync_script_frames() {
            self.script_repaint = true;
            self.moved_under_pointer();
        }
        // Children are synchronized first, so the complete focus chain is available.
        if let Some(request) = focus {
            self.apply_script_focus(request);
            self.script_repaint = true;
        }
    }

    /// The URLs that the frames' scripts gave their documents.
    fn sync_frame_urls(&mut self) {
        for f in &mut self.frames {
            if let Some(h) = f.page.page_host() {
                f.page.url.clone_from(&h.url.borrow());
            }
            f.page.sync_frame_urls();
        }
    }

    /// The document's base URL (HTML §2.4.3) for its links and forms, which follow the URL its
    /// scripts gave it; what has been loaded keeps the base it had.
    pub(crate) fn link_base(&self) -> Url {
        if self.url == self.loaded_url || self.url.scheme() == "about" {
            return self.base_url.clone();
        }
        base_url(&self.doc, &self.url)
    }

    /// Scripts changed the DOM: pick up new stylesheets, then restyle and lay out.
    fn after_script_mutation(&mut self) {
        let title = self.doc.title();
        if title != self.title {
            self.title = title;
            self.script_title_changed = true;
        }
        let sig = style_signature(&self.doc);
        if sig != self.style_signature {
            // Collected with the page's settings, where they may not have been before.
            let mut ctx = self.layout_ctx.borrow_mut();
            ctx.base = self.base_url.clone();
            ctx.set_config(self.config);
            ctx.stylist(&self.doc);
            self.sheets = ctx.sheets.clone();
            self.style_signature = sig;
        }
        self.restyle();
    }

    /// Run the page's due timers and queued tasks (HTML §8.1.7 event loop); returns whether
    /// any ran.
    pub fn run_scripts(&mut self) -> bool {
        let mut ran = false;
        self.with_window(|w| {
            ran = w.run_tasks();
            ran |= w.run_animation_frames();
        });
        ran
    }

    /// How long until the page's scripts next need to run (None: nothing pending).
    pub fn script_wakeup(&self) -> Option<Duration> {
        let w = self.script.as_ref()?;
        if w.has_tasks() {
            // Animation frames run at about 60 Hz.
            return Some(Duration::from_millis(16));
        }
        let due = w.next_timer_due()?;
        let now = w.host.embedder.now_ms();
        Some(Duration::from_secs_f64(((due - now).max(0.0)) / 1000.0))
    }

    /// Whether the page's scripts asked something of the browser that hasn't been taken yet: to
    /// go elsewhere (`take_script_navigation`, `take_script_submission`,
    /// `take_script_document`) or a new tab (`take_script_popups`). They can ask while the page
    /// loads, and leave no task behind (see `script_wakeup`).
    pub fn has_script_requests(&self) -> bool {
        let Some(w) = self.script.as_ref() else { return false };
        self.script_submission.is_some()
            || (w.host.pending_navigation.borrow().is_some() && !bb_webapi::frames::plans_submission(&w.host))
            || w.host.pending_document.borrow().is_some()
            || !w.host.pending_popups.borrow().is_empty()
    }

    /// A navigation the page asked for (`location.href = …`, a declarative refresh), and
    /// whether it replaces the page's session history entry.
    pub fn take_script_navigation(&mut self) -> Option<(Url, bool)> {
        let w = self.script.as_ref()?;
        if bb_webapi::frames::plans_submission(&w.host) {
            return None;
        }
        let (to, replace) = w.host.pending_navigation.borrow_mut().take()?;
        Some((Url::parse(&to).ok()?, replace))
    }

    /// The document that a `javascript:` URL made from its script's string, in place of the
    /// page's (HTML §7.4.2.3.2): a page at the same URL, to show without a new session history
    /// entry. None if there is none, or the page navigates elsewhere.
    pub fn take_script_document(&mut self) -> Option<Page> {
        let host = self.script.as_ref()?.host.clone();
        let html = host.pending_document.borrow_mut().take()?;
        if host.pending_navigation.borrow().is_some() || self.script_submission.is_some() {
            return None;
        }
        REPLACED.with(|r| *r.borrow_mut() = Some(host));
        let mut page = Page::from_html(&self.client, &html, &self.url, self.config, self.status, self.secure);
        // (Unused if the page's scripts are off.)
        REPLACED.with(|r| r.borrow_mut().take());
        page.focus.window_focus = self.focus.window_focus;
        Some(page)
    }

    /// Changes the page's scripts made to its session history (`pushState()`,
    /// `replaceState()`, fragment navigations, traversals): its top-level URL now, and
    /// whether a new entry was added.
    pub fn take_script_history(&mut self) -> Vec<(Url, bool)> {
        let Some(w) = self.script.as_ref() else { return Vec::new() };
        let Some(e) = w.host.embedder.as_any().and_then(|a| a.downcast_ref::<script::PageEmbedder>()) else {
            return Vec::new();
        };
        std::mem::take(&mut *e.history_changes.borrow_mut())
    }

    /// Move through the page's own session history by `delta` (Back and Forward between
    /// entries its scripts made): HTML §7.4.6.1 "traverse the history by a delta".
    pub fn traverse_history(&mut self, delta: i64) {
        self.with_window(|w| w.traverse_history(delta));
    }

    /// Whether the page's session history entry gets its scroll position back when the user
    /// returns to it, rather than from the page itself (`history.scrollRestoration`).
    pub fn restores_scroll(&self) -> bool {
        self.page_host()
            .and_then(|h| bb_webapi::history::current_entry(&h))
            .is_none_or(|e| !e.manual_scroll.get())
    }

    /// What the page's scripts opened with window.open, for the browser to show in new tabs.
    pub fn take_script_popups(&mut self) -> Vec<NavRequest> {
        let Some(w) = self.script.as_ref() else { return Vec::new() };
        let popups = std::mem::take(&mut *w.host.pending_popups.borrow_mut());
        popups.into_iter().map(|(url, sandbox)| NavRequest { sandbox, ..NavRequest::get(url) }).collect()
    }

    /// The request for the page's icon. (A refused redirect of it isn't reported.)
    pub fn favicon_request(&self) -> Option<Request> {
        let url = self.favicon_url.as_ref()?;
        let mut req = Request::get(url.clone());
        req.timeout = Duration::from_secs(8);
        // A subresource of the page (cookies follow the page's site).
        req.cookie_context = subresource_context(&self.url);
        let purpose = Purpose { quiet: true, ..Purpose::new("image") };
        req.redirects_to = self.layout_ctx.borrow().guard().redirects(url, &purpose);
        Some(req)
    }

    /// The active sandboxing flag set of the page's document (HTML §7.1.5).
    pub(crate) fn sandbox(&self) -> bb_webapi::sandbox::Flags {
        match self.page_host() {
            Some(h) => bb_webapi::sandbox::flags(&h),
            None => self.config.sandbox | self.layout_ctx.borrow().policies.sandbox,
        }
    }

    /// Recompute styles (e.g. after a viewport or color-scheme change), then lay out.
    pub fn restyle(&mut self) {
        let ts = Instant::now();
        if let Ok(mut ctx) = self.layout_ctx.try_borrow_mut() {
            ctx.base = self.base_url.clone();
            ctx.follow(&self.sheets, &self.style_signature, self.config);
        }
        self.update_animations();
        let styles = self.layout_ctx.borrow_mut().styles(&self.doc);
        let before = std::mem::replace(&mut self.styles, styles);
        self.stats.style_ms = ts.elapsed().as_millis();
        let new_images = self.page_host().is_some() && self.load_new_images();
        // Where only colors and the like are others, everything stays where it is.
        let still = !new_images && self.laid_out == Some(self.layout_key()) && !self.canvases_changed();
        if still && self.layout.restyle(&before, &self.styles) {
            self.moved_under_pointer();
            self.rebuild_display();
            self.sync_frames(); // (What is hidden shows no document.)
            self.doc.clear_dirty();
        } else {
            self.relayout_styles_ready();
        }
    }

    /// What the layout depends on besides the styles and images: the document (as
    /// `Document::own_generation` has it, without what animations do), the viewport and the
    /// web fonts.
    fn layout_key(&self) -> LayoutKey {
        let fonts = self.layout_ctx.try_borrow().ok().and_then(|c| c.fonts());
        (self.doc.own_generation(), self.doc.len(), self.config.viewport, fonts.map(|f| f.id()))
    }

    /// Mark the style of `n`, which matches `:hover` or the like now or no longer does: nothing
    /// else in the document has changed by that.
    pub(crate) fn mark_state_changed(&mut self, n: NodeId) {
        let current = self.laid_out == Some(self.layout_key());
        self.doc.mark_style_dirty(n);
        self.laid_out = current.then(|| self.layout_key());
    }

    /// CSS animations and transitions start, stop and go by what the styles are now, before the
    /// page is styled with them. (Those in frames do when scripts could have run.)
    fn update_animations(&mut self) {
        let Some(mut w) = self.script.take() else { return };
        w.swap_document(&mut self.doc);
        self.lend_frame_documents();
        w.update_styles();
        self.lend_frame_documents();
        w.swap_document(&mut self.doc);
        // (The page is restyled now.)
        w.take_dirty();
        self.script = Some(w);
    }

    /// Fetch images the page now uses that weren't loaded (scripts added `<img>` elements,
    /// changed `src`, or styles with new backgrounds).
    /// Returns whether there were any.
    fn load_new_images(&mut self) -> bool {
        if !self.config.load_images {
            return false;
        }
        let requests: Vec<SubRequest> = image_requests(&self.doc, &self.styles, &self.base_url)
            .into_iter()
            .filter(|r| !self.images.contains_key(&r.url.href()))
            .collect();
        if requests.is_empty() {
            return false;
        }
        let deadline = Instant::now() + self.config.subresource_timeout;
        let guard = self.layout_ctx.borrow().guard();
        for (k, v) in fetch_images(&self.client, requests, deadline, &self.url, &guard) {
            let st = match v.ok().and_then(|b| bb_image::decode(&b).ok()) {
                Some(img) => ImageState::Ready(Arc::new(img)),
                None => ImageState::Broken,
            };
            self.images.insert(k, st);
        }
        true
    }

    /// Whether scripts drew on a canvas since `refresh_canvases`.
    fn canvases_changed(&self) -> bool {
        self.script.as_ref().is_some_and(|w| w.host.canvas.borrow().generation != self.canvas_gen)
    }

    /// The window's canvas bitmaps as images (rebuilt when scripts drew).
    fn refresh_canvases(&mut self) {
        let Some(w) = &self.script else { return };
        let st = w.host.canvas.borrow();
        if st.generation == self.canvas_gen {
            return;
        }
        self.canvas_gen = st.generation;
        self.canvas_images.clear();
        for (n, bitmap, profile) in st.element_bitmaps() {
            if n.doc != 0 || bitmap.w == 0 || bitmap.h == 0 {
                continue;
            }
            let mut img = bb_image::Image {
                width: bitmap.w,
                height: bitmap.h,
                frames: vec![bb_image::Frame { pixels: Arc::new(bitmap.data), delay_ms: 0 }],
                // A wide-gamut canvas is shown in sRGB.
                profile,
            };
            img.to_srgb();
            self.canvas_images.insert(n.id, Arc::new(img));
        }
    }

    fn relayout_styles_ready(&mut self) {
        let tl = Instant::now();
        self.refresh_canvases();
        self.sync_fonts();
        loop {
            let res = PageResources {
                base: &self.base_url,
                images: &self.images,
                canvases: Some(&self.canvas_images),
                fonts: self.layout_ctx.try_borrow().ok().and_then(|c| c.fonts()),
            };
            let mut tree = bb_layout::build_tree(&self.doc, &self.styles, &res, self.config.viewport);
            bb_layout::layout(&mut tree);
            self.layout = tree;
            // (Each round, a face that wasn't loaded is or has failed.)
            if !self.load_wanted_fonts() {
                break;
            }
        }
        self.laid_out = Some(self.layout_key());
        self.moved_under_pointer();
        self.layout.scroll = (0.0, self.scroll_y);
        self.layout.stick(self.layout.scroll);
        self.layout.sync_scroll(&self.doc);
        self.rebuild_display();
        self.sync_frames();
        if !self.find_query.is_empty() {
            self.find_again();
            self.find_active = self.find_active.map(|a| a.min(self.find_matches.len().saturating_sub(1)));
            if self.find_matches.is_empty() {
                self.find_active = None;
            }
        }
        self.stats.layout_ms = tl.elapsed().as_millis();
        self.doc.clear_dirty();
        if self.page_host().is_some() {
            if let Ok(mut c) = self.layout_ctx.try_borrow_mut() {
                c.images = self.images.clone();
                c.forget_layout();
            }
        }
    }

    /// Rebuild the display list from the current layout, with the focused text control's caret
    /// and selection and the focus ring (no restyle or relayout: typing only repaints).
    pub(crate) fn rebuild_display(&mut self) {
        if let Some((n, view)) = self.edit_view() {
            bb_layout::tree::refresh_control(&mut self.layout, &self.doc, n, Some(view));
        }
        self.display_list = match self.frameset {
            Some(fs) => frames::layout_frameset(&self.doc, fs, self.config.viewport),
            None => bb_layout::paint::build_display_list(&self.layout),
        };
        let Some(&id) = self.focus.node.and_then(|n| self.layout.node_box.get(&n)) else { return };
        let up = if self.layout.is_fixed(id) { self.scroll_y } else { 0.0 };
        for (place, r) in self.focus_ring() {
            // (What is transformed isn't moved by the document's scrolling in its space.)
            let up = if place.plane().is_some() { 0.0 } else { up };
            let r = r.translate(place.off.0, place.off.1 - up);
            let ring = bb_paint::Rect::new(r.x - 2.0, r.y - 2.0, r.w + 4.0, r.h + 4.0);
            let item = bb_paint::display::Item::Path {
                path: bb_paint::Path::rounded_rect(ring, bb_paint::Radii::uniform(3.0)).stroke(2.0),
                paint: bb_paint::Paint::Solid(bb_paint::Color::rgba(0x7c, 0x5c, 0xff, 0xd0)),
            };
            bb_layout::paint::paint_with(&self.layout, &mut self.display_list, id, true, |_| vec![item]);
        }
    }

    /// Change the viewport; restyles (media queries, vw/vh) and relayouts.
    pub fn set_viewport(&mut self, w: f32, h: f32) {
        if (self.config.viewport.0 - w).abs() < 0.5 && (self.config.viewport.1 - h).abs() < 0.5 {
            return;
        }
        self.config.viewport = (w, h);
        if let Some(host) = self.page_host() {
            host.embedder.set_viewport(w as f64, h as f64);
        }
        self.restyle();
    }

    /// The page is shown scrolled to (x, y): its scripts see that, and hear of it if it wasn't
    /// they who scrolled there.
    pub fn set_scroll_offset(&mut self, x: f32, y: f32) {
        if y != self.scroll_y {
            self.moved_under_pointer();
        }
        self.scroll_y = y;
        self.place_fixed();
        if let Some(host) = self.page_host() {
            bb_webapi::scroll::scrolled_by_user(&host, x as f64, y as f64);
        }
    }

    /// How far down the page is scrolled.
    pub fn scroll_y(&self) -> f32 {
        self.scroll_y
    }

    /// Where the page has scrolled itself to since it was last asked (scripts, a fragment, a
    /// session history entry), if it has: it is to be shown there.
    pub fn take_scroll(&mut self) -> Option<f32> {
        let mut moved = std::mem::take(&mut self.scrolled);
        if let Some(host) = self.page_host() {
            let y = (bb_webapi::scroll::offset(&host).1 as f32).min(self.max_scroll());
            moved |= (y - self.scroll_y).abs() > 0.05;
            if moved {
                self.scroll_y = y;
                self.place_fixed();
            }
        }
        moved.then_some(self.scroll_y)
    }

    /// Whether some of the page can stay in place when it is scrolled (`position: fixed` and
    /// `sticky`).
    pub fn has_fixed(&self) -> bool {
        self.layout.has_fixed || self.layout.sticks_to_viewport()
    }

    /// How far down the page can be scrolled.
    pub fn max_scroll(&self) -> f32 {
        (self.content_height() - self.config.viewport.1).max(0.0)
    }

    pub fn set_dark(&mut self, dark: bool) {
        for f in &mut self.frames {
            f.page.set_dark(dark);
        }
        if self.config.prefers_dark != dark {
            self.config.prefers_dark = dark;
            self.restyle();
        }
    }

    /// Document height in CSS px.
    pub fn content_height(&self) -> f32 {
        self.display_list.height
    }

    /// The link (resolved URL) at a page point, if any.
    pub fn link_at(&self, x: f32, y: f32) -> Option<Url> {
        self.link_hit_at(x, y).map(|h| h.url)
    }

    /// The link element (and its resolved URL) containing `node`.
    fn link_for_node(&self, node: NodeId, x: f32, y: f32) -> Option<(Url, NodeId)> {
        let doc = &self.doc;
        let mut cur = Some(bb_layout::map::area_at(&self.layout, doc, node, x, y).unwrap_or(node));
        while let Some(n) = cur {
            if let Some(e) = doc.element(n) {
                if e.ns == bb_dom::Namespace::Html {
                    if (e.name == "a" || e.name == "area") && e.has_attr("href") {
                        return self.link_base().join(e.attr("href")?.trim()).ok().map(|u| (u, n));
                    }
                }
            }
            cur = doc.parent(n);
        }
        None
    }

    /// Start (or refine) a find: the active match is the first one at or below `from_y`.
    /// Returns (number of matches, active index).
    pub fn find(&mut self, query: &str, from_y: f32) -> (usize, Option<usize>) {
        self.find_query = query.to_string();
        self.find_matches = bb_layout::find::find_text(&self.layout, query);
        self.find_active = if self.find_matches.is_empty() {
            None
        } else {
            let below = |i: &usize| self.match_rect(*i).is_some_and(|r| r.y >= from_y);
            Some((0..self.find_matches.len()).find(below).unwrap_or(0))
        };
        self.show_match();
        (self.find_matches.len(), self.find_active)
    }

    /// Move to the next / previous match (wrapping).
    pub fn find_step(&mut self, forward: bool) -> (usize, Option<usize>) {
        let n = self.find_matches.len();
        if n > 0 {
            self.find_active = Some(match self.find_active {
                Some(a) if forward => (a + 1) % n,
                Some(a) => (a + n - 1) % n,
                None => 0,
            });
            self.show_match();
        }
        (n, self.find_active)
    }

    /// Stop highlighting matches.
    pub fn find_clear(&mut self) {
        self.find_query.clear();
        self.find_matches.clear();
        self.find_active = None;
    }

    /// The active match's first rect (page coordinates).
    pub fn find_active_rect(&self) -> Option<bb_paint::Rect> {
        self.match_rect(self.find_active?)
    }

    /// The first rect of match `i` (page coordinates).
    pub fn match_rect(&self, i: usize) -> Option<bb_paint::Rect> {
        let &(id, r) = self.find_matches.get(i)?.first()?;
        Some(self.layout.contents(id, &self.layout.place(id)).rect(&r))
    }

    /// Border-box rects (page coordinates: x, y, w, h) of the laid-out elements that have an
    /// `id`, in document order. The GUI tests use it to find buttons on internal pages.
    pub fn element_rects_by_id(&self) -> Vec<(String, [f32; 4])> {
        let mut out = Vec::new();
        for n in self.doc.descendants(Document::ROOT) {
            let Some(id) = self.doc.attr(n, "id") else { continue };
            if let Some(&i) = self.layout.node_box.get(&n) {
                let b = &self.layout.boxes[i];
                if b.w > 0.0 && b.h > 0.0 {
                    let r = self.layout.place(i).rect(&b.border_rect());
                    out.push((id.to_string(), [r.x, r.y, r.w, r.h]));
                    continue;
                }
            }
            // Inline elements (links, labels): the union of their line fragments.
            if let Some(r) =
                bb_layout::node_rects(&self.layout, &self.doc, n).into_iter().reduce(|a, b| a.union(&b))
            {
                out.push((id.to_string(), [r.x, r.y, r.w, r.h]));
            }
        }
        out
    }

    /// HTML §4.11.2: the `details` element a `summary` is "the summary for", i.e. the parent
    /// `details` whose first `summary` child it is.
    pub(crate) fn details_for_summary(&self, summary: NodeId) -> Option<NodeId> {
        let parent = self.doc.parent(summary)?;
        if !self.doc.is_html(parent, "details") {
            return None;
        }
        let first = self.doc.children(parent).find(|&c| self.doc.is_html(c, "summary"))?;
        (first == summary).then_some(parent)
    }

    /// Cursor style at a page point.
    pub fn cursor_at(&self, x: f32, y: f32) -> Option<bb_style::Cursor> {
        if let Some((i, lx, ly)) = self.frame_at(x, y) {
            return self.frames[i].page.cursor_at(lx, ly);
        }
        let hit = bb_layout::hit_test(&self.layout, &self.doc, x, y);
        if let Some(n) = hit.node {
            if self.link_for_node(n, x, y).is_some() {
                return Some(bb_style::Cursor::Pointer);
            }
        }
        hit.cursor
    }

    /// Render the viewport at `scroll` into a new canvas of device size.
    pub fn render(
        &self,
        scroll_y: f32,
        scale: f32,
        width_px: u32,
        height_px: u32,
    ) -> bb_paint::SoftwareCanvas {
        let mut c = bb_paint::SoftwareCanvas::new(width_px, height_px);
        self.render_into(&mut c, scroll_y, scale);
        c
    }

    pub fn render_into(&self, c: &mut bb_paint::SoftwareCanvas, scroll_y: f32, scale: f32) {
        use bb_paint::Canvas;
        c.clear(self.display_list.background);
        self.paint_into(c, &bb_paint::Plane::upright(scale.into(), 0.0, 0.0), scroll_y);
    }
}

/// Build the network client with the internal `about:` handler installed.
/// A random secret for this browser session. Internal pages that can trigger privileged
/// actions (e.g. the certificate error page's "Accept the Risk and Continue") embed it, and
/// the browser only honours an action that carries it, so web pages can't link their way
/// past a security warning.
pub fn session_token() -> &'static str {
    static TOKEN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TOKEN.get_or_init(|| {
        use std::hash::{BuildHasher, Hasher};
        // Each RandomState is keyed from the OS's random source; two hashes give 128 bits.
        let mut out = String::new();
        for i in 0..2u8 {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u8(i);
            h.write_u128(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0),
            );
            out.push_str(&format!("{:016x}", h.finish()));
        }
        out
    })
}

pub fn new_client(extra_ca: Vec<std::path::PathBuf>) -> Client {
    new_client_with(extra_ca, None)
}

/// [`new_client`] with an optional `User-Agent` override.
pub fn new_client_with(extra_ca: Vec<std::path::PathBuf>, user_agent: Option<String>) -> Client {
    new_client_with_cache(extra_ca, user_agent, None)
}

/// [`new_client_with`] and an HTTP cache.
pub fn new_client_with_cache(
    extra_ca: Vec<std::path::PathBuf>,
    user_agent: Option<String>,
    cache: Option<Arc<bb_net::cache::HttpCache>>,
) -> Client {
    // Forms' pattern and URL checks (constraint validation in bb-dom) need bb-js and bb-url.
    bb_webapi::forms::install_validity_hooks();
    Client::new(bb_net::ClientConfig {
        extra_ca_files: extra_ca,
        user_agent,
        about_handler: Some(Arc::new(about_handler)),
        cache,
        ..Default::default()
    })
}
