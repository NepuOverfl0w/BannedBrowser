//! WPT testharness.js tests run in bb-webapi (third_party/wpt, fetched by
//! scripts/fetch-spec-tests.sh): pages load at http://web-platform.test:8000/<path>
//! (secure variants use https://web-platform.test:8443/),
//! its scripts come from the checkout, and our testharnessreport.js collects the results.
//! A virtual clock jumps to the next timer, so timeouts cost nothing.
//!
//! `WPT_FILTER=dom/nodes/Node-` narrows the run; `cargo test -p bb-webapi --test wpt --
//! --nocapture` prints per-directory numbers; failures go to target/wpt-failures.txt.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use bb_url::Url;
use bb_webapi::{Embedder, Window};

#[path = "support/wpt_server.rs"]
mod wpt_server;

/// The directories run (and counted).
const DIRS: &[&str] = &[
    "dom/nodes",
    "dom/collections",
    "dom/events",
    "dom/lists",
    "dom/abort",
    "dom/ranges",
    "dom/traversal",
    "domparsing",
    "FileAPI",
    "xhr/formdata",
    "workers",
    "html/webappapis",
    "webmessaging",
    "html/canvas/element",
    "html/canvas/offscreen",
    "url",
    "encoding",
    "fetch/api/headers",
    "fetch/api/request",
    "fetch/api/basic",
    "fetch/api/response",
    "fetch/api/body",
    "fetch/api/cors",
    "css/geometry",
    "css/cssom",
    "custom-elements",
    "streams",
    "shadow-dom",
    "import-maps",
    "service-workers/service-worker",
    "service-workers/cache-storage",
    "html/browsers/the-window-object",
    "html/browsers/windows",
    "html/browsers/the-windowproxy-exotic-object",
    "html/user-activation",
    "html/browsers/history",
    "html/browsers/browsing-the-web/scroll-to-fragid",
    "fullscreen",
    "urlpattern",
    "websockets",
    "eventsource",
    "hr-time",
    "performance-timeline",
    "user-timing",
    "resource-timing",
    "IndexedDB",
    "navigation-timing",
    "server-timing",
    "paint-timing",
    "event-timing",
    "preload",
    "html/semantics/tabular-data",
    "html/semantics/popovers",
    "html/semantics/the-button-element",
    "html/semantics/interactive-elements",
    "html/semantics/forms",
    "html/dom",
    "html/semantics/document-metadata",
    "html/semantics/grouping-content",
    "html/semantics/text-level-semantics",
    "html/semantics/sections",
    "html/semantics/links",
    "html/semantics/selectors",
    "html/semantics/disabled-elements",
    "html/semantics/embedded-content/media-elements",
    "html/infrastructure",
    "html/editing/editing-0",
    "close-watcher",
    "web-animations",
    "css/css-animations",
    "css/css-transforms",
    "css/css-transitions",
    "css/cssom-view",
    "webstorage",
    "subresource-integrity",
    "html/browsers/browsing-the-web/navigating-across-documents",
    "html/browsers/origin/api",
    "content-security-policy",
    "html/browsers/sandboxing",
    "html/semantics/embedded-content/the-iframe-element",
    "html/browsers/origin/relaxing-the-same-origin-restriction",
    "navigation-api",
    "html/browsers/origin/inheritance",
    "html/semantics/embedded-content/the-frame-element",
    "pointerevents",
    "uievents",
    "html/rendering/widgets",
    "trusted-types",
    "css/css-grid",
    "css/css-font-loading",
    "css/css-fonts",
    "css/css-flexbox",
    "css/css-cascade",
    "css/css-nesting",
    "css/css-position",
    "css/css-sizing",
];

/// WPT_TIMEOUT_MULTIPLIER (default 1): scales the runner's real-time waits, and slows the
/// real-time part of the pages' clock by as much (see `TestEmbedder::now_ms`).
fn timeout_multiplier() -> f64 {
    std::env::var("WPT_TIMEOUT_MULTIPLIER")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|m| m.is_finite() && *m >= 1.0)
        .unwrap_or(1.0)
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../third_party/wpt")
}

const REPORT: &str = r#"
setup({ output: false, explicit_timeout: false });
add_completion_callback(function (tests, status) {
  self.__wpt_results = JSON.stringify({
    status: status.status,
    message: status.message || "",
    tests: tests.map(function (t) { return { name: t.name, status: t.status, message: t.message || "" }; })
  });
});
"#;

/// Styles, with the document (its address, generation and node count) they are of.
type CachedStyles = ((usize, u64, usize), Rc<bb_style::StyleMap>, Rc<bb_style::Stylist>);
/// The same with the viewport and the sheets that came, and the sheets' signature.
type CachedStylist = ((usize, u64, usize, (f64, f64), u64), String, Rc<bb_style::Stylist>);

/// The clock: real time since the test started, plus the virtual time skipped while idle.
struct TestEmbedder {
    clock: Rc<Cell<f64>>,
    start: std::time::Instant,
    /// The time origin (High Resolution Time §4): when the test file started, in ms since
    /// the epoch; its frames share it, as they share its clock.
    origin_ms: f64,
    /// WPT_TIMEOUT_MULTIPLIER, read once (`now_ms` is hot).
    slowness: f64,
    /// Each test file runs as if in a fresh profile (the runner runs files in parallel, so
    /// they must not share service worker registrations); its frames share it.
    partition: String,
    fetch_tx: std::sync::mpsc::Sender<FixtureCompletion>,
    fetch_rx: RefCell<std::sync::mpsc::Receiver<FixtureCompletion>>,
    /// The last document styled for getComputedStyle: (document address, generation, node
    /// count, its sheets' markup) and its styles.
    styles: RefCell<Option<CachedStyles>>,
    base: RefCell<Option<CachedStyles>>,
    stylist: RefCell<Option<CachedStylist>>,
    /// The style sheets the page fetches: their request ids, and by URL their responses once
    /// they have come (None until then, and if they failed).
    sheet_ids: RefCell<HashMap<u64, String>>,
    sheets: RefCell<HashMap<String, Option<bb_webapi::net::HttpResponse>>>,
    /// The integrity policies of the page's documents, by URL (as the browser has them).
    policies: RefCell<HashMap<String, Rc<bb_webapi::integrity_policy::Policies>>>,
    /// Counts the sheets that came (`with_styles` computes styles again then).
    sheets_come: Cell<u64>,
    /// The test file's cookie jar (shared with its frames and workers).
    cookies: std::sync::Arc<Cookies>,
    /// Its document's URL and its top-level document's, for `document.cookie`.
    url: RefCell<Option<Url>>,
    top: RefCell<Option<Url>>,
    /// The layout of what `styles` has, once a query needed it.
    layout: RefCell<Option<bb_layout::LayoutTree>>,
    /// The images that it has.
    images: RefCell<ImageSizes>,
    /// A frame's parent window and its container element there, which sizes its viewport.
    container: RefCell<Option<(std::rc::Weak<bb_webapi::Host>, bb_dom::NodeId)>>,
    /// Its window.
    host: RefCell<std::rc::Weak<bb_webapi::Host>>,
    /// The viewport of a top-level window.
    size: Cell<(f64, f64)>,
}

/// A test file's cookies, as a fresh browser profile has them: one jar for its windows and
/// workers, with the test page as the top-level site for SameSite.
#[derive(Default)]
struct Cookies {
    jar: bb_net::cookies::CookieJar,
    top: std::sync::Mutex<Option<Url>>,
}

impl Cookies {
    /// A request's context: its own site for cookies, else the test page's.
    fn context(&self, method: &str, http_api: bool, site: Option<Url>) -> bb_net::cookies::CookieContext {
        bb_net::cookies::CookieContext {
            site_for_cookies: site.or_else(|| self.top.lock().ok().and_then(|t| t.clone())),
            top_level_navigation: false,
            method: method.to_string(),
            http_api,
        }
    }
}

type FixtureCompletion = (u64, Result<bb_webapi::net::HttpResponse, String>);

/// A top-level window's viewport, as WPT's reftests have it.
const VIEWPORT: (f64, f64) = (800.0, 600.0);

/// The sizes of a document's images, by URL (None: broken).
type ImageSizes = std::collections::BTreeMap<String, Option<(u32, u32)>>;

/// What layout asks for: the document's web fonts, and its images as far as they have been loaded
/// (blank ones, since nothing is painted).
struct Loaded {
    fonts: Option<std::sync::Arc<bb_text::FontScope>>,
    images: ImageSizes,
    base: Option<Url>,
}

impl bb_layout::Resources for Loaded {
    fn fonts(&self) -> Option<std::sync::Arc<bb_text::FontScope>> {
        self.fonts.clone()
    }
    fn image(&self, url: &str) -> bb_layout::ImageState {
        let blank = |(w, h): (u32, u32)| {
            bb_image::Image::from_rgba(w, h, vec![0; w as usize * h as usize * 4]).map(std::sync::Arc::new)
        };
        match self.images.get(url) {
            None => bb_layout::ImageState::Loading,
            Some(size) => {
                size.and_then(blank).map_or(bb_layout::ImageState::Broken, bb_layout::ImageState::Ready)
            }
        }
    }
    fn resolve(&self, url: &str) -> String {
        Url::parse_with_base(url.trim(), self.base.as_ref()).map_or_else(|_| url.to_string(), |u| u.href())
    }
}

impl TestEmbedder {
    fn new(
        clock: Rc<Cell<f64>>,
        start: std::time::Instant,
        partition: String,
        cookies: std::sync::Arc<Cookies>,
    ) -> Self {
        let (fetch_tx, fetch_rx) = std::sync::mpsc::channel();
        let elapsed = start.elapsed().as_secs_f64() * 1000.0;
        let origin_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64() * 1000.0 - elapsed);
        Self {
            clock,
            start,
            origin_ms,
            slowness: timeout_multiplier(),
            partition,
            fetch_tx,
            fetch_rx: RefCell::new(fetch_rx),
            styles: RefCell::new(None),
            base: RefCell::new(None),
            stylist: RefCell::new(None),
            sheet_ids: Default::default(),
            sheets: Default::default(),
            sheets_come: Cell::new(0),
            policies: Default::default(),
            cookies,
            url: RefCell::new(None),
            top: RefCell::new(None),
            layout: RefCell::new(None),
            images: RefCell::default(),
            container: RefCell::new(None),
            host: RefCell::default(),
            size: Cell::new(VIEWPORT),
        }
    }

    /// The text of the style sheet at `url`: from the page's own fetch of it, once that is
    /// done (a sheet doesn't apply before), or from the fixtures if the page didn't fetch it.
    /// `link`: the link's crossorigin state and integrity, which decide whether the document at
    /// `page` may use it (as in bb-engine).
    /// And whether scripts may know it (without `link`: whether it is of the origin of `page`).
    fn sheet_text(
        &self,
        url: &Url,
        page: &Url,
        link: Option<(Option<bool>, &str)>,
    ) -> Option<(String, bool)> {
        let own = self.sheets.borrow().get(&url.href()).cloned();
        let r = match own {
            Some(r) => r?,
            None => serve(get_request(url.clone()), None).ok().filter(|r| (200..300).contains(&r.status))?,
        };
        let mut clean = !bb_webapi::integrity::cross_origin(page, &r.url);
        if let Some((cors, integrity)) = link {
            let policies = self.policies.borrow();
            if policies.get(&page.href()).is_some_and(|p| p.blocks(url, "style", cors.is_some(), integrity)) {
                return None;
            }
            clean = bb_webapi::integrity::sheet_allowed(page, &[url, &r.url], &r, cors, integrity).ok()?;
        }
        Some((bb_net::encoding::decode(&r.body, encoding_rs::UTF_8), clean))
    }

    /// The sheets that `css` imports (CSS Cascade 5 §2).
    fn imports(
        &self,
        css: &bb_css::Stylesheet,
        base: &Url,
        page: &Url,
        depth: u32,
    ) -> Vec<Option<bb_style::Imported>> {
        let import = |rule: &bb_css::Rule| {
            let bb_css::Rule::Import { url, media, supported, .. } = rule else { return None };
            let import = || {
                if !supported || depth >= 5 || !media.evaluate(&self.media()) {
                    return None;
                }
                let url = Url::parse_with_base(url.trim(), Some(base)).ok()?;
                let (text, clean) = self.sheet_text(&url, page, None)?;
                let stylesheet = Rc::new(parse_sheet(&text, &url, css.hidden || !clean));
                let imports = self.imports(&stylesheet, &url, page, depth + 1);
                Some(bb_style::Imported { stylesheet, imports })
            };
            Some(import())
        };
        css.rules.iter().filter_map(import).collect()
    }

    /// The document's style sheets: `<style>` elements and stylesheet links with their
    /// `@import`s, each scoped to its shadow tree (CSS Scoping §3).
    fn author_sheets(&self, doc: &bb_dom::Document) -> Vec<bb_style::Sheet> {
        let base = Url::parse(&doc.url).ok();
        let mut out = Vec::new();
        for n in doc.shadow_including_descendants(bb_dom::Document::ROOT) {
            let Some(e) = doc.element(n) else { continue };
            if e.ns != bb_dom::Namespace::Html {
                continue;
            }
            // CSSOM: a sheet script disabled doesn't apply; one script edited applies its text.
            if (e.name == "style" || e.name == "link") && (doc.sheet_disabled(n) || doc.sheet_refused(n)) {
                continue;
            }
            let mut own_base = base.clone();
            let mut hidden = false;
            let css = if let Some(text) =
                doc.sheet_override(n).filter(|_| e.name == "style" || e.name == "link")
            {
                Some(text.to_string())
            } else if e.name == "style" {
                Some(doc.text_content(n))
            } else if e.name == "link" {
                let url =
                    e.attr("href").and_then(|href| Url::parse_with_base(href.trim(), base.as_ref()).ok());
                match url {
                    Some(url) if doc.is_stylesheet_link(n) => {
                        let cors = e.attr("crossorigin").map(|v| v.eq_ignore_ascii_case("use-credentials"));
                        let integrity = e.attr("integrity").unwrap_or("");
                        let page = base.as_ref().unwrap_or(&url);
                        let text = self.sheet_text(&url, page, Some((cors, integrity)));
                        own_base = Some(url);
                        text.map(|(text, clean)| {
                            hidden = !clean;
                            text
                        })
                    }
                    _ => None,
                }
            } else {
                None
            };
            if let Some(css) = css {
                let media = e.attr("media").map(bb_css::MediaQueryList::parse_str).unwrap_or_default();
                let scope = doc.containing_shadow_root(n);
                let stylesheet = Rc::new(match &own_base {
                    Some(url) if e.name == "link" => parse_sheet(&css, url, hidden),
                    _ => bb_css::Stylesheet::parse(&css),
                });
                let mut imports = Vec::new();
                if let Some(own) = own_base.filter(|_| media.evaluate(&self.media())) {
                    imports = self.imports(&stylesheet, &own, base.as_ref().unwrap_or(&own), 0);
                }
                let origin = bb_style::Origin::Author;
                out.push(bb_style::Sheet { origin, stylesheet, media, scope, imports });
            }
        }
        // CSSOM §6.2.2: each tree's adopted style sheets follow its own.
        for root in doc.adopted_roots() {
            for (text, media) in doc.adopted_sheets(root) {
                out.push(bb_style::Sheet {
                    origin: bb_style::Origin::Author,
                    stylesheet: Rc::new(bb_css::Stylesheet::parse(text)),
                    media: bb_css::MediaQueryList::parse_str(media),
                    scope: (root != bb_dom::Document::ROOT).then_some(root),
                    imports: Vec::new(),
                });
            }
        }
        out
    }
}

impl TestEmbedder {
    /// What the document's sheets are and hang on.
    fn sheets_signature(&self, doc: &bb_dom::Document) -> String {
        let signature: String = doc
            .shadow_including_descendants(bb_dom::Document::ROOT)
            .into_iter()
            .filter(|&n| doc.is_html(n, "style") || doc.is_html(n, "link"))
            .map(|n| {
                // CSSOM edits and disabled sheets change the sheets too.
                format!(
                    "{}\u{1}{:?}{}\u{1}{:?}{}\u{1}",
                    doc.text_content(n),
                    // (Which media it is for, and which tree.)
                    (["href", "media", "type"].map(|a| doc.attr(n, a)), doc.tree_root(n)),
                    doc.is_stylesheet_link(n),
                    doc.sheet_override(n),
                    doc.sheet_disabled(n) || doc.sheet_refused(n)
                )
            })
            .collect();
        let (w, h) = self.viewport();
        format!("{w}x{h}\u{1}{}\u{1}{}\u{1}{signature}", doc.adopted_generation, self.sheets_come.get())
    }

    /// The document's sheets, prepared for matching (cached while they stay the same).
    fn stylist(&self, doc: &bb_dom::Document) -> Rc<bb_style::Stylist> {
        let state = (
            doc as *const bb_dom::Document as usize,
            doc.own_generation(),
            doc.len(),
            self.viewport(),
            self.sheets_come.get(),
        );
        let mut cache = self.stylist.borrow_mut();
        if let Some((_, _, stylist)) = cache.as_ref().filter(|c| c.0 == state) {
            return stylist.clone();
        }
        let signature = self.sheets_signature(doc);
        let known = cache.take().filter(|(s, sig, _)| s.0 == state.0 && *sig == signature);
        let stylist = known.map(|k| k.2).unwrap_or_else(|| {
            let mut sheets = bb_style::ua_sheets(doc.quirks_mode == bb_dom::QuirksMode::Quirks);
            sheets.push(bb_style::ua_scripting_sheet());
            sheets.extend(self.author_sheets(doc));
            Rc::new(bb_style::Stylist::new(&sheets, self.media()))
        });
        *cache = Some((state, signature, stylist.clone()));
        stylist
    }

    fn style_env(&self) -> bb_style::StyleEnv {
        let media = self.media();
        bb_style::StyleEnv { viewport: (media.width, media.height), ..Default::default() }
    }

    /// The document's styles without what animations do.
    fn base_of(&self, doc: &bb_dom::Document) -> Rc<bb_style::StyleMap> {
        let stylist = self.stylist(doc);
        let key = (doc as *const bb_dom::Document as usize, doc.own_generation(), doc.len());
        let mut cache = self.base.borrow_mut();
        if let Some((_, styles, _)) = cache.as_ref().filter(|(k, _, s)| *k == key && Rc::ptr_eq(s, &stylist))
        {
            return styles.clone();
        }
        let styles = Rc::new(stylist.compute_base(doc, &self.style_env()));
        *cache = Some((key, styles.clone(), stylist));
        styles
    }

    /// The document's styles, from bb-style's cascade over the UA sheets and the document's own
    /// (cached while the document and its sheets don't change), and the Stylist that computed
    /// them.
    fn styles_of(&self, doc: &bb_dom::Document) -> (Rc<bb_style::StyleMap>, Rc<bb_style::Stylist>) {
        let stylist = self.stylist(doc);
        let key = (doc as *const bb_dom::Document as usize, doc.generation, doc.len());
        let mut cache = self.styles.borrow_mut();
        if let Some((_, styles, s)) = cache.as_ref().filter(|(k, _, s)| *k == key && Rc::ptr_eq(s, &stylist))
        {
            return (styles.clone(), s.clone());
        }
        let mut styles = self.base_of(doc);
        if doc.has_effects() {
            styles = Rc::new(stylist.compute_over(doc, &self.style_env(), &styles));
        }
        *cache = Some((key, styles.clone(), stylist.clone()));
        *self.layout.borrow_mut() = None;
        (styles, stylist)
    }

    /// Run `f` with the document's styles.
    fn with_styles<R: Default>(
        &self,
        doc: &bb_dom::Document,
        f: impl FnOnce(&bb_style::StyleMap, &bb_style::Stylist) -> R,
    ) -> R {
        let (styles, stylist) = self.styles_of(doc);
        f(&styles, &stylist)
    }

    /// Run `f` with the document's boxes, laid out as bb-engine does.
    fn with_layout<R: Default>(
        &self,
        doc: &bb_dom::Document,
        f: impl FnOnce(&mut bb_layout::LayoutTree) -> R,
    ) -> R {
        let (w, h) = self.viewport();
        let host = self.host.borrow().upgrade();
        let images = host.as_ref().map(|h| h.images.borrow().sizes()).unwrap_or_default();
        let fonts = host.and_then(|h| bb_webapi::fonts::document_scope(&h));
        self.with_styles(doc, |styles, _| {
            let mut layout = self.layout.borrow_mut();
            if *self.images.borrow() != images {
                *self.images.borrow_mut() = images.clone();
                *layout = None;
            }
            if layout
                .as_ref()
                .is_some_and(|t| t.fonts.as_ref().map(|f| f.id()) != fonts.as_ref().map(|f| f.id()))
            {
                *layout = None;
            }
            let tree = layout.get_or_insert_with(|| {
                let loaded = Loaded { fonts, images, base: self.url.borrow().clone() };
                let mut tree = bb_layout::build_tree(doc, styles, &loaded, (w as f32, h as f32));
                bb_layout::layout(&mut tree);
                tree
            });
            tree.sync_scroll(doc);
            f(tree)
        })
    }

    fn media(&self) -> bb_css::MediaContext {
        let (w, h) = self.viewport();
        bb_css::MediaContext { width: w as f32, height: h as f32, dark: false, print: false, dppx: 1.0 }
    }
}

/// The style sheet `css` from `url`, which what it refers to is relative to.
fn parse_sheet(css: &str, url: &Url, hidden: bool) -> bb_css::Stylesheet {
    let resolve = |u: &str| Url::parse_with_base(u.trim(), Some(url)).ok().map(|u| u.href());
    let sheet = bb_css::Stylesheet::parse_at(css, &|u| resolve(u).filter(|_| !u.starts_with('#')));
    bb_css::Stylesheet { hidden, ..sheet }
}

/// The pseudo-elements bb-style computes, by getComputedStyle's name for them.
fn pseudo_element(name: &str) -> Option<bb_css::selectors::PseudoElement> {
    use bb_css::selectors::PseudoElement as P;
    Some(match name {
        "before" => P::Before,
        "after" => P::After,
        "marker" => P::Marker,
        "first-line" => P::FirstLine,
        "first-letter" => P::FirstLetter,
        "selection" => P::Selection,
        "placeholder" => P::Placeholder,
        _ => return None,
    })
}

/// A GET request for a fixture.
fn get_request(url: Url) -> bb_webapi::net::HttpRequest {
    bb_webapi::net::HttpRequest {
        method: "GET".into(),
        url,
        headers: Vec::new(),
        body: None,
        credentials: bb_webapi::net::Credentials::Include,
        allowed_origin: None,
        redirect: bb_webapi::net::RedirectMode::Follow,
        cache: bb_webapi::net::CacheMode::Default,
        referrer: None,
        referrer_policy: String::new(),
        keepalive: false,
        site_for_cookies: None,
    }
}

/// testharnessreport.js, the runner's own, as a response.
fn reporter(url: Url) -> bb_webapi::net::HttpResponse {
    bb_webapi::net::HttpResponse {
        url,
        status: 200,
        status_text: "OK".into(),
        headers: vec![("content-type".into(), "text/javascript;charset=utf-8".into())],
        body: REPORT.as_bytes().to_vec(),
        body_error: None,
        timing: None,
    }
}

impl Embedder for TestEmbedder {
    /// The runner's requests go through bb-net, which sends its User-Agent; scripts see the
    /// same string (HTML §8.9.1.1 navigator.userAgent is the `User-Agent` header value).
    fn user_agent(&self) -> String {
        bb_net::USER_AGENT.to_string()
    }
    fn decode_html(
        &self,
        bytes: &[u8],
        content_type: &str,
        parent_encoding: Option<&'static encoding_rs::Encoding>,
    ) -> (String, &'static encoding_rs::Encoding) {
        let charset = content_type.split(';').skip(1).find_map(|part| {
            let (name, value) = part.trim().split_once('=')?;
            name.trim().eq_ignore_ascii_case("charset").then(|| value.trim().trim_matches('"'))
        });
        bb_net::encoding::decode_html_with_parent(bytes, charset, parent_encoding)
    }
    fn fetch_script(&self, url: &Url) -> Result<String, String> {
        self.fetch_script_response(url).map(|(source, _)| source)
    }
    /// The fixture's response comes with the source (for the script's resource timing
    /// entry), but not testharnessreport.js, which is the runner's own.
    fn fetch_script_response(
        &self,
        url: &Url,
    ) -> Result<(String, Option<bb_webapi::net::HttpResponse>), String> {
        let path = url.pathname();
        if path == "/resources/testharnessreport.js" {
            return Ok((REPORT.to_string(), None));
        }
        let path = if path == "/resources/WebIDLParser.js" {
            "/resources/webidl2/lib/webidl2.js".to_string()
        } else {
            path
        };
        if url.scheme() == "data" {
            let (_, body) = bb_net::data_url::process(url).ok_or("bad data: URL")?;
            return Ok((String::from_utf8_lossy(&body).into_owned(), None));
        }
        let mut source = url.clone();
        source.set_pathname(&path);
        let response = serve(
            bb_webapi::net::HttpRequest {
                method: "GET".into(),
                url: source,
                headers: Vec::new(),
                body: None,
                credentials: bb_webapi::net::Credentials::Include,
                allowed_origin: None,
                redirect: bb_webapi::net::RedirectMode::Follow,
                cache: bb_webapi::net::CacheMode::Default,
                referrer: None,
                referrer_policy: String::new(),
                keepalive: false,
                site_for_cookies: None,
            },
            Some(&self.cookies),
        )?;
        if !(200..300).contains(&response.status) {
            return Err(format!("script {url}: HTTP {}", response.status));
        }
        // A body that broke off is a network error for a script.
        if let Some(e) = response.body_error {
            return Err(format!("script {url}: {e}"));
        }
        // Fetch §4.1 step 12, as bb-engine's script fetch does.
        if bb_webapi::net::blocked_as_script(&response.headers) {
            return Err(format!("script {url}: its MIME type isn't a script's"));
        }
        let text = bb_net::encoding::decode(&response.body, encoding_rs::UTF_8);
        Ok((text, Some(response)))
    }
    fn fetch_sync(&self, req: bb_webapi::net::HttpRequest) -> Result<bb_webapi::net::HttpResponse, String> {
        serve(req, Some(&self.cookies))
    }
    /// `document.cookie` (HTML §3.1.5): the jar's non-HttpOnly cookies for the document.
    fn cookie(&self) -> String {
        let Some(url) = self.url.borrow().clone() else { return String::new() };
        self.cookies
            .jar
            .cookie_header(&url, &self.cookies.context("GET", false, self.top.borrow().clone()))
            .unwrap_or_default()
    }
    fn set_cookie(&self, cookie: &str) {
        if let Some(url) = self.url.borrow().clone() {
            self.cookies.jar.store(
                &url,
                cookie,
                &self.cookies.context("GET", false, self.top.borrow().clone()),
            );
        }
    }
    fn start_fetch(&self, id: u64, req: bb_webapi::net::HttpRequest) -> bool {
        let tx = self.fetch_tx.clone();
        let cookies = self.cookies.clone();
        // The runner's own reporter, as in `fetch_script_response`.
        if req.url.pathname() == "/resources/testharnessreport.js" {
            return tx.send((id, Ok(reporter(req.url)))).is_ok();
        }
        // (The style destination's Accept, Fetch §4.1.)
        if req.headers.iter().any(|(k, v)| k == "accept" && v.starts_with("text/css")) {
            // (A redirect's next request has the same id: the sheet's URL stays the first.)
            self.sheet_ids.borrow_mut().entry(id).or_insert_with(|| {
                self.sheets.borrow_mut().entry(req.url.href()).or_insert(None);
                req.url.href()
            });
        }
        // Real concurrent requests preserve fixture response ordering/delays.
        // Serial synchronous fallback cannot test rolling keepalive quotas.
        std::thread::Builder::new()
            .name("wpt-fetch".into())
            .spawn(move || {
                let _ = tx.send((id, serve(req, Some(&cookies))));
            })
            .is_ok()
    }
    fn integrity_policies(&self, url: &Url, policies: &Rc<bb_webapi::integrity_policy::Policies>) {
        self.policies.borrow_mut().insert(url.href(), policies.clone());
    }
    fn background_scripts(&self) -> bool {
        true
    }
    fn poll_fetches(&self) -> Vec<FixtureCompletion> {
        let done: Vec<FixtureCompletion> = self.fetch_rx.borrow().try_iter().collect();
        for (id, r) in &done {
            if r.as_ref().is_ok_and(|r| (300..400).contains(&r.status)) {
                continue;
            }
            let Some(url) = self.sheet_ids.borrow_mut().remove(id) else { continue };
            let text = r.as_ref().ok().filter(|r| (200..300).contains(&r.status)).cloned();
            self.sheets.borrow_mut().insert(url, text);
            self.sheets_come.set(self.sheets_come.get() + 1);
        }
        done
    }
    fn style_source(&self, doc: &bb_dom::Document) -> Option<bb_webapi::StyleSource> {
        Some(bb_webapi::StyleSource { stylist: self.stylist(doc), env: self.style_env() })
    }
    fn wanted_fonts(&self, doc: &bb_dom::Document) -> Option<Vec<u64>> {
        Some(self.with_layout(doc, |tree| bb_layout::fonts::wanted(tree)))
    }
    fn window_made(&self, host: &Rc<bb_webapi::Host>) {
        *self.host.borrow_mut() = Rc::downgrade(host);
    }
    fn base_styles(&self, doc: &bb_dom::Document) -> Option<Rc<bb_style::StyleMap>> {
        Some(self.base_of(doc))
    }
    fn computed_transform(&self, doc: &bb_dom::Document, node: bb_dom::NodeId) -> Option<String> {
        self.with_styles(doc, |styles, _| styles.get(node).map(|s| bb_style::computed_transform(s)))
    }

    /// getComputedStyle from bb-style's cascade (UA sheets and the document's own), with the
    /// used sizes that layout gives, as bb-engine answers it.
    fn computed_style(&self, doc: &bb_dom::Document, node: bb_dom::NodeId) -> Vec<(String, String)> {
        let used = self.with_layout(doc, |tree| bb_layout::used_values(tree, node));
        self.with_styles(doc, |styles, _| {
            styles.get(node).map(|st| bb_style::computed::css_values(st, &used)).unwrap_or_default()
        })
    }
    fn box_info(
        &self,
        doc: &bb_dom::Document,
        node: bb_dom::NodeId,
        scroll: (f64, f64),
    ) -> Option<bb_webapi::BoxInfo> {
        let b = self.with_layout(doc, |tree| {
            tree.stick((scroll.0 as f32, scroll.1 as f32));
            bb_layout::element_box(tree, doc, node)
        })?;
        Some(bb_webapi::BoxInfo {
            border: [b.border.x, b.border.y, b.border.w, b.border.h].map(f64::from),
            plain: [b.plain.x, b.plain.y, b.plain.w, b.plain.h].map(f64::from),
            to_padding: b.to_padding,
            fixed: b.fixed,
            stuck: (b.stuck.0.into(), b.stuck.1.into()),
            contains_fixed: b.contains_fixed,
            range: b.range.map(|r| [r.min, r.max].map(|(x, y)| (x.into(), y.into()))),
            scrolled: (b.scrolled.0.into(), b.scrolled.1.into()),
            user_scrolls: b.user_scrolls,
            client: b.client.map(f64::from),
            scroll: (b.scroll.0.into(), b.scroll.1.into()),
        })
    }
    fn scroll_size(&self, doc: &bb_dom::Document) -> Option<(f64, f64)> {
        let (w, h) = self.with_layout(doc, |tree| Some(bb_layout::document_size(tree)))?;
        Some((w.into(), h.into()))
    }
    fn viewport_scrolls(&self, doc: &bb_dom::Document) -> (bool, bool) {
        self.with_layout(doc, |tree| Some(tree.viewport_scrolls())).unwrap_or((true, true))
    }
    fn scroll_containers(&self, doc: &bb_dom::Document, node: bb_dom::NodeId) -> Vec<bb_dom::NodeId> {
        self.with_layout(doc, |tree| bb_layout::scroll_containers(tree, node))
    }
    fn element_at(
        &self,
        doc: &bb_dom::Document,
        (x, y): (f64, f64),
        scroll: (f64, f64),
    ) -> Option<bb_dom::NodeId> {
        self.with_layout(doc, |tree| {
            tree.scroll = (scroll.0 as f32, scroll.1 as f32);
            tree.stick(tree.scroll);
            let hit = bb_layout::element_at(tree, doc, x as f32, y as f32);
            tree.scroll = (0.0, 0.0);
            hit
        })
    }
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
    /// A pseudo-element's style from the same cascade, whether or not it generates a box.
    fn computed_pseudo_style(
        &self,
        doc: &bb_dom::Document,
        node: bb_dom::NodeId,
        pseudo: &str,
    ) -> Option<Vec<(String, String)>> {
        let pe = pseudo_element(pseudo)?;
        Some(self.with_styles(doc, |styles, stylist| {
            stylist
                .pseudo_style(doc, styles, node, pe, &self.style_env())
                .map(|st| bb_style::computed::css_values(&st, &Default::default()))
                .unwrap_or_default()
        }))
    }
    fn storage_partition(&self) -> String {
        self.partition.clone()
    }
    fn same_site(&self, a: &Url, b: &Url) -> bool {
        bb_net::cookies::same_site(a, b)
    }
    fn viewport(&self) -> (f64, f64) {
        let container = self.container.borrow();
        let Some((parent, node)) = &*container else { return self.size.get() };
        // The content box of its container, whose window is laid out by an embedder like this one.
        let Some(parent) = parent.upgrade() else { return (300.0, 150.0) };
        match parent.embedder.as_any().and_then(|e| e.downcast_ref::<TestEmbedder>()) {
            Some(e) => {
                let Ok(docs) = parent.docs.try_borrow() else { return (300.0, 150.0) };
                let size = e.with_layout(&docs[parent.main() as usize], |tree| {
                    tree.node_box.get(node).map(|&b| tree.boxes[b].content_rect())
                });
                size.map_or((0.0, 0.0), |(_, _, w, h)| (w.into(), h.into()))
            }
            None => bb_webapi::frames::FrameContainer::new(&parent, *node).viewport(&*parent.embedder),
        }
    }
    fn frame_embedder(
        &self,
        url: &Url,
        parent: &Rc<bb_webapi::Host>,
        container: bb_dom::NodeId,
    ) -> Option<Rc<dyn Embedder>> {
        // Fetch ids are host-local: each frame needs its own completion queue,
        // even though its virtual clock is shared with the parent.
        let frame = Self::new(self.clock.clone(), self.start, self.partition.clone(), self.cookies.clone());
        *frame.url.borrow_mut() = Some(url.clone());
        *frame.top.borrow_mut() = self.top.borrow().clone().or_else(|| self.url.borrow().clone());
        *frame.container.borrow_mut() = Some((Rc::downgrade(parent), container));
        Some(Rc::new(frame))
    }
    fn auxiliary_embedder(
        &self,
        url: &Url,
        (width, height): (Option<f64>, Option<f64>),
    ) -> Option<Rc<dyn Embedder>> {
        let window = Self::new(self.clock.clone(), self.start, self.partition.clone(), self.cookies.clone());
        *window.url.borrow_mut() = Some(url.clone());
        window.size.set((width.unwrap_or(VIEWPORT.0), height.unwrap_or(VIEWPORT.1)));
        Some(Rc::new(window))
    }
    /// Real time counts so that CPU-heavy tests (a long synchronous loop) meet the
    /// harness's timeouts as on a typical machine: on one WPT_TIMEOUT_MULTIPLIER times
    /// slower, a real millisecond is 1/multiplier of one. This is what wptrunner's
    /// --timeout-multiplier does to testharness.js's timeouts, without moving them past
    /// the runner's virtual-time limit below.
    fn now_ms(&self) -> f64 {
        self.clock.get() + self.start.elapsed().as_secs_f64() * 1000.0 / self.slowness
    }
    fn time_origin_ms(&self) -> f64 {
        self.origin_ms
    }
    fn worker_net(&self) -> Option<std::sync::Arc<dyn bb_webapi::worker::WorkerNet>> {
        Some(std::sync::Arc::new(FileNet(self.cookies.clone())))
    }
    fn nested_browsing(&self) -> bool {
        true
    }
    fn test_driver(&self) -> bool {
        true
    }
    fn fullscreen(&self) -> bool {
        true
    }
    /// Images decode from the checkout (as a browser would have loaded them).
    fn image_bitmap(&self, url: &Url) -> Option<bb_image::Image> {
        let req = bb_webapi::net::HttpRequest {
            method: "GET".into(),
            url: url.clone(),
            headers: Vec::new(),
            body: None,
            credentials: bb_webapi::net::Credentials::Include,
            allowed_origin: None,
            redirect: bb_webapi::net::RedirectMode::Follow,
            cache: bb_webapi::net::CacheMode::Default,
            referrer: None,
            referrer_policy: String::new(),
            keepalive: false,
            site_for_cookies: None,
        };
        let r = serve(req, Some(&self.cookies)).ok()?;
        if r.status != 200 {
            return None;
        }
        bb_image::decode_tagged(&r.body).ok()
    }
}

/// Workers' requests, answered the same way.
struct FileNet(std::sync::Arc<Cookies>);

impl bb_webapi::worker::WorkerNet for FileNet {
    fn fetch(&self, req: bb_webapi::net::HttpRequest) -> Result<bb_webapi::net::HttpResponse, String> {
        serve(req, Some(&self.0))
    }
    fn same_site(&self, a: &Url, b: &Url) -> bool {
        bb_net::cookies::same_site(a, b)
    }
    /// Streamed responses (EventSource) come from the fixture server as they arrive, with
    /// the runner's cookies as `serve` sends and stores them; other URLs (data:, generated
    /// worker scripts) are served whole.
    fn fetch_streaming(
        &self,
        mut req: bb_webapi::net::HttpRequest,
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
        mut sink: Box<dyn FnMut(bb_webapi::net::StreamEvent<'_>) -> bool + Send>,
    ) -> Result<(), String> {
        if !matches!(req.url.scheme(), "http" | "https") {
            let mut resp = serve(req, Some(&self.0))?;
            let body = std::mem::take(&mut resp.body);
            if sink(bb_webapi::net::StreamEvent::Head(Box::new(resp))) && !body.is_empty() {
                sink(bb_webapi::net::StreamEvent::Data(&body));
            }
            return Ok(());
        }
        let c = self.0.clone();
        let credentials = match &req.credentials {
            bb_webapi::net::Credentials::Include => true,
            bb_webapi::net::Credentials::Omit => false,
            bb_webapi::net::Credentials::SameOrigin(o) => o.same_origin(&req.url.origin()),
        };
        let ctx = c.context(&req.method, true, req.site_for_cookies.clone());
        let url = req.url.clone();
        if credentials {
            req.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("cookie"));
            if let Some(v) = c.jar.cookie_header(&url, &ctx) {
                req.headers.push(("Cookie".into(), v));
            }
        }
        let sink = Box::new(move |event: bb_webapi::net::StreamEvent<'_>| {
            if let (true, bb_webapi::net::StreamEvent::Head(r)) = (credentials, &event) {
                for (_, v) in r.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie")) {
                    c.jar.store(&url, v, &ctx);
                }
            }
            sink(event)
        });
        wpt_server::fetch_streaming(req, cancel, sink)
    }
    /// WebSockets go to the fixture server's WebSocket handlers, with the runner's cookies
    /// for the http(s) form of the URL (Fetch §7.1).
    fn websocket(
        &self,
        req: &bb_webapi::websocket::Request,
    ) -> Result<(Box<dyn bb_webapi::websocket::Connection>, bb_webapi::websocket::Established), String> {
        let http = bb_net::ws::Handshake::new(req.url.clone(), String::new())
            .http_url()
            .map_err(|e| e.to_string())?;
        let ctx = self.0.context("GET", true, req.site_for_cookies.clone());
        let cookie = self.0.jar.cookie_header(&http, &ctx);
        let cookies = self.0.clone();
        let store = Box::new(move |values: Vec<String>| {
            for v in values {
                cookies.jar.store(&http, &v, &ctx);
            }
        });
        wpt_server::websocket(req, cookie, store)
    }
    /// Workers' clocks slow down with the pages' (`TestEmbedder::now_ms`).
    fn clock_rate(&self) -> f64 {
        1.0 / timeout_multiplier()
    }
}

/// A request as the embedder contract has it (`Embedder::fetch_sync`): the transport follows
/// redirects in Follow mode (as bb-engine's client does, up to 20, with the method change
/// for 301/302 POSTs and 303s), checks `allowed_origin` before each hop, and fails on one in
/// Error mode; Manual mode returns the redirect.
///
/// With `cookies`, a request whose credentials mode lets it (Fetch §4.6 "includeCredentials")
/// carries the jar's cookies for its URL, and the cookies its responses set are stored.
fn serve(
    mut req: bb_webapi::net::HttpRequest,
    cookies: Option<&Cookies>,
) -> Result<bb_webapi::net::HttpResponse, String> {
    for _ in 0..=20 {
        if req
            .allowed_origin
            .as_ref()
            .is_some_and(|o| req.url.scheme() != "data" && !o.same_origin(&req.url.origin()))
        {
            return Err(format!("{}: outside the allowed origin", req.url.href()));
        }
        let credentials = match &req.credentials {
            bb_webapi::net::Credentials::Include => true,
            bb_webapi::net::Credentials::Omit => false,
            bb_webapi::net::Credentials::SameOrigin(o) => o.same_origin(&req.url.origin()),
        };
        let jar = cookies.filter(|_| credentials && matches!(req.url.scheme(), "http" | "https"));
        let site = req.site_for_cookies.clone();
        let mut hop = req.clone();
        if let Some(c) = jar {
            hop.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("cookie"));
            if let Some(v) = c.jar.cookie_header(&req.url, &c.context(&req.method, true, site.clone())) {
                hop.headers.push(("Cookie".into(), v));
            }
        }
        let response = serve_once(hop)?;
        if let Some(c) = jar {
            for (_, v) in response.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie")) {
                c.jar.store(&req.url, v, &c.context(&req.method, true, site.clone()));
            }
        }
        let location =
            response.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("location")).map(|(_, v)| v.clone());
        let redirect = matches!(response.status, 301 | 302 | 303 | 307 | 308) && location.is_some();
        if !redirect || req.redirect == bb_webapi::net::RedirectMode::Manual {
            return Ok(response);
        }
        if req.redirect == bb_webapi::net::RedirectMode::Error {
            return Err(format!("{}: redirected in error mode", req.url.href()));
        }
        let next = Url::parse_with_base(location.as_deref().unwrap_or(""), Some(&response.url))
            .map_err(|_| format!("{}: bad redirect location", req.url.href()))?;
        if (matches!(response.status, 301 | 302) && req.method == "POST")
            || (response.status == 303 && req.method != "HEAD")
        {
            req.method = "GET".into();
            req.body = None;
        }
        req.url = next;
    }
    Err("too many redirects".into())
}

/// One request to the pinned WPT server, apart from our generated worker wrappers and data:.
fn serve_once(req: bb_webapi::net::HttpRequest) -> Result<bb_webapi::net::HttpResponse, String> {
    if req.url.scheme() == "data" {
        let (status, ct, body) = match bb_net::data_url::process(&req.url) {
            Some((ct, body)) => (200, ct, body),
            None => (400, String::new(), Vec::new()),
        };
        return Ok(bb_webapi::net::HttpResponse {
            url: req.url,
            status,
            status_text: if status == 200 { "OK" } else { "Bad Request" }.to_string(),
            headers: vec![("content-type".into(), ct)],
            body,
            body_error: None,
            timing: None,
        });
    }
    let mut path = req.url.pathname();
    // The runner's WebDriver emulation (see support/testdriver-vendor.js).
    if path == "/resources/testdriver-vendor.js" {
        return Ok(bb_webapi::net::HttpResponse {
            url: req.url,
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), "text/javascript;charset=utf-8".into())],
            body: include_bytes!("support/testdriver-vendor.js").to_vec(),
            body_error: None,
            timing: None,
        });
    }
    // wptserve's alias for the WebIDL parser idlharness.js loads.
    if path == "/resources/WebIDLParser.js" {
        path = "/resources/webidl2/lib/webidl2.js".to_string();
    }
    let generated =
        [("worker", "dedicatedworker"), ("sharedworker", "sharedworker"), ("serviceworker", "serviceworker")]
            .into_iter()
            .find_map(|(suffix, scope)| {
                path.strip_suffix(&format!(".any.{suffix}.js"))
                    .map(|base| worker_wrapper(&format!("{base}.any.js"), scope))
            });
    if generated.is_none() {
        let original = req.url.clone();
        let mut req = req;
        req.url.set_pathname(&path);
        let mut response = wpt_server::fetch(req)?;
        response.url = original;
        return Ok(response);
    }
    let file = root().join(path.trim_start_matches('/'));
    let (status, status_text, body) = match generated {
        Some(Some(src)) => (200, "OK", src.into_bytes()),
        _ => match std::fs::read(&file) {
            Ok(b) => (200, "OK", b),
            Err(_) => (404, "Not Found", b"not found".to_vec()),
        },
    };
    let body = if status == 200 && wants_sub(&req.url) {
        substitute(&String::from_utf8_lossy(&body), &req.url).into_bytes()
    } else {
        body
    };
    let ct = match file.extension().and_then(|e| e.to_str()) {
        Some("json") => "application/json",
        Some("js") => "text/javascript",
        Some("html") => "text/html",
        Some("xml") => "application/xml",
        Some("xhtml") => "application/xhtml+xml",
        Some("svg") => "image/svg+xml",
        Some("txt") => "text/plain",
        _ => "application/octet-stream",
    };
    let mut headers = vec![("content-type".into(), ct.into())];
    for (name, value) in fixture_headers(&file) {
        headers.retain(|(key, _): &(String, String)| !key.eq_ignore_ascii_case(&name));
        headers.push((name, substitute(&value, &req.url)));
    }
    Ok(bb_webapi::net::HttpResponse {
        url: req.url,
        status,
        status_text: status_text.to_string(),
        headers,
        body,
        body_error: None,
        timing: None,
    })
}

/// wptserve's response-header sidecars: ancestor __dir__.headers, then FILE.headers.
fn fixture_headers(file: &Path) -> Vec<(String, String)> {
    let root = root();
    let mut dirs: Vec<_> =
        file.parent().into_iter().flat_map(Path::ancestors).take_while(|p| p.starts_with(&root)).collect();
    dirs.reverse();
    let mut files: Vec<_> = dirs.into_iter().map(|dir| dir.join("__dir__.headers")).collect();
    files.push(PathBuf::from(format!("{}.headers", file.display())));
    let mut headers = Vec::new();
    for file in files {
        let Ok(src) = std::fs::read_to_string(file) else { continue };
        for line in src.lines() {
            let Some((name, value)) = line.split_once(':') else { continue };
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    headers
}

/// The query's (name, value) pairs, form-decoded.
fn query_pairs(url: &Url) -> Vec<(String, String)> {
    let decode = |s: &str| {
        let s = s.replace('+', " ");
        let b = s.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            match (b[i], b.get(i + 1).and_then(|&c| hex(c)), b.get(i + 2).and_then(|&c| hex(c))) {
                (b'%', Some(h), Some(l)) => {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                }
                (c, _, _) => {
                    out.push(c);
                    i += 1;
                }
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    };
    url.query()
        .unwrap_or("")
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (decode(k), decode(v))
        })
        .collect()
}

/// Whether wptserve's "sub" pipe applies: a `.sub.` file, or `?pipe=sub` (also in a `|`
/// list of pipes).
fn wants_sub(url: &Url) -> bool {
    url.pathname().rsplit('/').next().is_some_and(|f| f.contains(".sub."))
        || query_pairs(url).iter().any(|(k, v)| k == "pipe" && v.split('|').any(|p| p.trim() == "sub"))
}

/// wptserve's default configuration (tools/wptserve config.json): `{{hosts[alt][sub]}}`
/// (the alternate host or the main one, and a subdomain), `{{domains[sub]}}` (a subdomain
/// of the main host) and `{{ports[scheme][i]}}`.
/// The runner serves every host and port from the same checkout, so these are origins only.
fn sub_config(expr: &str) -> Option<String> {
    let args = |rest: &str| -> Option<Vec<String>> {
        let mut out = Vec::new();
        let mut rest = rest;
        while let Some(r) = rest.strip_prefix('[') {
            let end = r.find(']')?;
            out.push(r[..end].trim_matches(|c| c == '"' || c == '\'').to_string());
            rest = &r[end + 1..];
        }
        rest.is_empty().then_some(out)
    };
    // `hosts[host][subdomain]`, or `domains[subdomain]` on the main host.
    let hosts = expr.strip_prefix("hosts").and_then(args);
    let domains = expr.strip_prefix("domains").and_then(args).map(|a| [vec![String::new()], a].concat());
    if let Some(a) = hosts.or(domains) {
        let host = match a.first().map(String::as_str) {
            Some("") | None => "web-platform.test",
            Some("alt") => "not-web-platform.test",
            Some(_) => return None,
        };
        let sub = match a.get(1).map(String::as_str) {
            Some("") | None => "",
            Some("www") => "www.",
            Some("www1") => "www1.",
            Some("www2") => "www2.",
            // Punycode of "天気の良い日" and "élève".
            Some("天気の良い日") => "xn--n8j6ds53lwwkrqhv28a.",
            Some("élève") => "xn--lve-6lad.",
            Some(_) => return None,
        };
        return Some(format!("{sub}{host}"));
    }
    if let Some(rest) = expr.strip_prefix("ports") {
        let a = args(rest)?;
        let ports: &[u16] = match a.first()?.as_str() {
            "http" => &[8000, 8001],
            "https" => &[8443, 8444],
            "ws" => &[8666],
            "wss" => &[8667],
            "h2" => &[9000],
            _ => return None,
        };
        let i: usize = a.get(1).map_or(Some(0), |i| i.parse().ok())?;
        return ports.get(i).map(u16::to_string);
    }
    None
}

/// wptserve's "sub" pipe, for the substitutions these tests use: `{{GET[name]}}` (a query
/// parameter), `{{host}}`, and the configured hosts and ports (`sub_config`). Others are
/// left as they are.
fn substitute(src: &str, url: &Url) -> String {
    let pairs = query_pairs(url);
    let mut out = String::new();
    let mut rest = src;
    while let Some(i) = rest.find("{{") {
        out.push_str(&rest[..i]);
        let Some(j) = rest[i..].find("}}") else {
            out.push_str(&rest[i..]);
            return out;
        };
        let expr = &rest[i + 2..i + j];
        let value = if let Some(name) = expr.strip_prefix("GET[").and_then(|e| e.strip_suffix(']')) {
            Some(pairs.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()).unwrap_or_default())
        } else if expr == "host" {
            Some(url.hostname())
        } else {
            sub_config(expr)
        };
        match value {
            Some(v) => out.push_str(&v),
            None => out.push_str(&rest[i..i + j + 2]),
        }
        rest = &rest[i + j + 2..];
    }
    out.push_str(rest);
    out
}

/// The `.any.worker.js` wptserve makes for `.any.js` test `rel` (URL path): testharness,
/// the META scripts, the test, done().
fn worker_wrapper(rel: &str, scope: &str) -> Option<String> {
    let src = std::fs::read_to_string(root().join(rel.trim_start_matches('/'))).ok()?;
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let mut out = format!(
        "self.GLOBAL = {{ isWindow: () => false, isWorker: () => true, isShadowRealm: () => false,\
         isDedicatedWorker: () => {}, isSharedWorker: () => {}, isServiceWorker: () => {} }};\n\
         importScripts(\"/resources/testharness.js\");\n",
        scope == "dedicatedworker",
        scope == "sharedworker",
        scope == "serviceworker"
    );
    for s in meta_scripts(&src) {
        out.push_str(&format!("importScripts(\"{s}\");\n"));
    }
    out.push_str(&format!("importScripts(\"{name}\");\ndone();\n"));
    Some(out)
}

/// The `// META: script=` lines of a test.
fn meta_scripts(src: &str) -> Vec<String> {
    meta(src, "script=")
}

fn meta(src: &str, key: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in src.lines() {
        let Some(m) = line.strip_prefix("// META:") else {
            if !line.trim().is_empty() && !line.starts_with("//") {
                break;
            }
            continue;
        };
        if let Some(s) = m.trim().strip_prefix(key) {
            out.push(s.trim().to_string());
        }
    }
    out
}

/// Whether an `.any.js` test runs in dedicated workers (its `// META: global=` list, by
/// default window and dedicatedworker).
fn any_in_worker(src: &str) -> bool {
    let g = meta(src, "global=");
    g.is_empty()
        || g.iter().flat_map(|l| l.split(',')).any(|x| matches!(x.trim(), "dedicatedworker" | "worker"))
}

fn any_in_worker_scope(src: &str, scope: &str) -> bool {
    meta(src, "global=")
        .iter()
        .flat_map(|line| line.split(','))
        .any(|global| global.trim() == scope || global.trim() == "worker")
}

fn any_in_window(src: &str) -> bool {
    let g = meta(src, "global=");
    g.is_empty() || g.iter().flat_map(|l| l.split(',')).any(|x| x.trim() == "window")
}

/// The page for a test file: HTML as is; `.window.js` / `.any.js` wrapped as WPT serves them;
/// `.worker.js` and an `.any.js`'s worker variant (`#worker`) run in a dedicated worker.
fn page_for(rel: &str, variant: &str, src: &str) -> String {
    if rel.ends_with(".html") || rel.ends_with(".htm") {
        return src.to_string();
    }
    // wptserve's generated pages carry `// META: timeout=long` as the harness reads it.
    let timeout = if meta(src, "timeout=").iter().any(|t| t == "long") {
        "<meta name=timeout content=long>\n"
    } else {
        ""
    };
    let worker_script = if let Some(base) = rel.strip_suffix(".any.js#worker") {
        Some(format!("{}.any.worker.js", base.rsplit('/').next().unwrap_or(base)))
    } else if let Some(base) = rel.strip_suffix(".any.js#sharedworker") {
        Some(format!("{}.any.sharedworker.js", base.rsplit('/').next().unwrap_or(base)))
    } else if let Some(base) = rel.strip_suffix(".any.js#serviceworker") {
        Some(format!("{}.any.serviceworker.js", base.rsplit('/').next().unwrap_or(base)))
    } else if rel.ends_with(".worker.js") {
        Some(rel.rsplit('/').next().unwrap_or(rel).to_string())
    } else {
        None
    };
    if let Some(w) = worker_script {
        // The worker gets the variant's query (its fragment is the page's).
        let query = variant.split('#').next().unwrap_or("");
        let w = format!("{w}{query}");
        let worker = if rel.ends_with("#sharedworker") {
            format!("new SharedWorker(\"{w}\")")
        } else if rel.ends_with("#serviceworker") {
            format!("(await navigator.serviceWorker.register(\"{w}\")).installing")
        } else {
            format!("new Worker(\"{w}\")")
        };
        return format!(
            "<!doctype html>\n<meta charset=utf-8>\n{timeout}<script src=\"/resources/testharness.js\"></script>\n\
             <script src=\"/resources/testharnessreport.js\"></script>\n<div id=log></div>\n\
              <script>(async function() {{ await fetch_tests_from_worker({worker}); }})().catch(function(e) {{\
              queueMicrotask(function() {{ throw e; }}); }});</script>\n"
        );
    }
    let mut extra = String::new();
    for line in src.lines() {
        let Some(m) = line.strip_prefix("// META:") else {
            if !line.trim().is_empty() && !line.starts_with("//") {
                break;
            }
            continue;
        };
        if let Some(s) = m.trim().strip_prefix("script=") {
            extra.push_str(&format!("<script src=\"{}\"></script>\n", s.trim()));
        }
    }
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let global = if rel.ends_with(".any.js") {
        "<script>self.GLOBAL = { isWindow: () => true, isWorker: () => false, isShadowRealm: () => false, \
         isDedicatedWorker: () => false, isSharedWorker: () => false, isServiceWorker: () => false };</script>\n"
    } else {
        ""
    };
    format!(
        "<!doctype html>\n<meta charset=utf-8>\n{timeout}{global}<script src=\"/resources/testharness.js\"></script>\n\
         <script src=\"/resources/testharnessreport.js\"></script>\n{extra}<div id=log></div>\n<script src=\"{name}\"></script>\n"
    )
}

/// Run one test file: (subtests passed, subtests, harness error).
fn run_file(rel: &str) -> (usize, usize, Vec<String>) {
    let scope = ["worker", "sharedworker", "serviceworker"]
        .into_iter()
        .find(|scope| rel.contains(".any.js") && rel.ends_with(&format!("#{scope}")));
    let worker = scope.is_some();
    let base_rel = scope.map_or(rel, |scope| rel.strip_suffix(&format!("#{scope}")).unwrap_or(rel));
    // The variant: a query and/or fragment after the file name.
    let split = base_rel.find(['?', '#']).unwrap_or(base_rel.len());
    let (file_rel, variant) = base_rel.split_at(split);
    let file = root().join(file_rel);
    let Ok(bytes) = std::fs::read(&file) else { return (0, 1, vec![format!("{rel}: unreadable")]) };
    let headers = fixture_headers(&file);
    let content_type = headers
        .iter()
        .rev()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map_or("text/html", |(_, value)| value.as_str());
    let cookies = std::sync::Arc::new(Cookies::default());
    let emb = Rc::new(TestEmbedder::new(
        Rc::new(Cell::new(0.0)),
        std::time::Instant::now(),
        rel.to_string(),
        cookies.clone(),
    ));
    let (src, encoding) = if file_rel.ends_with(".html") {
        emb.decode_html(&bytes, content_type, None)
    } else {
        (bb_net::encoding::decode(&bytes, encoding_rs::UTF_8), encoding_rs::UTF_8)
    };
    let page_rel = match file_rel.strip_suffix(".any.js") {
        Some(b) if worker => format!("{b}.any.{}.html", scope.unwrap_or("worker")),
        _ => {
            file_rel.strip_suffix(".js").map(|r| format!("{r}.html")).unwrap_or_else(|| file_rel.to_string())
        }
    };
    // wptrunner loads a test over HTTPS for `.https.` in its name, and for the variant flag
    // `wpt_flags=https`.
    let https_flag = variant.trim_start_matches('?').split(['&', '#']).any(|p| p == "wpt_flags=https");
    let origin =
        wpt_server::origin(file_rel.contains(".https.") || https_flag || scope == Some("serviceworker"));
    let url = Url::parse(&format!("{origin}/{page_rel}{variant}")).expect("test URL");
    *cookies.top.lock().unwrap_or_else(|e| e.into_inner()) = Some(url.clone());
    *emb.url.borrow_mut() = Some(url.clone());
    *emb.top.borrow_mut() = Some(url.clone());
    // Top-level substituted HTML and response pipes must use the fixture server
    // too, rather than parsing the unprocessed source from disk.
    let mut doc_headers: Vec<(String, String)> = Vec::new();
    // A generated page has the headers of the script it is for (tools/serve/serve.py, where the
    // last header of a name counts).
    for (name, value) in &headers {
        doc_headers.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
        doc_headers.push((name.clone(), value.clone()));
    }
    let (src, encoding) = if file_rel.ends_with(".html") {
        let response = serve(
            bb_webapi::net::HttpRequest {
                method: "GET".into(),
                url: url.clone(),
                headers: Vec::new(),
                body: None,
                credentials: bb_webapi::net::Credentials::Include,
                allowed_origin: None,
                redirect: bb_webapi::net::RedirectMode::Follow,
                cache: bb_webapi::net::CacheMode::Default,
                referrer: None,
                referrer_policy: String::new(),
                keepalive: false,
                site_for_cookies: None,
            },
            Some(&cookies),
        );
        let response = match response {
            Ok(response) => response,
            Err(error) => return (0, 1, vec![format!("{rel}: test document network error: {error}")]),
        };
        if !(200..300).contains(&response.status) {
            return (0, 1, vec![format!("{rel}: test document HTTP {}", response.status)]);
        }
        doc_headers = response.headers.clone();
        let content_type = response
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
            .map_or("text/html", |(_, value)| value.as_str());
        emb.decode_html(&response.body, content_type, None)
    } else {
        (src, encoding)
    };
    let clock = emb.clock.clone();
    let mut w = Window::new(url, emb.clone());
    w.host.docs.borrow_mut()[0].encoding = encoding;
    let page_rel =
        if worker { format!("{file_rel}#{}", scope.unwrap_or("worker")) } else { file_rel.to_string() };
    let html = page_for(&page_rel, variant, &src);
    // Navigation Timing: the test document came over HTTP/1.1 from the start of the run
    // until now.
    let origin = emb.time_origin_ms();
    w.set_navigation(
        Some(bb_webapi::perf::NavFetch {
            start: origin,
            hop_start: origin,
            end: origin + emb.now_ms(),
            redirects: 0,
            same_origin: true,
            redirects_allowed: true,
            timing: Some(bb_webapi::net::NetTiming {
                encoded_body_size: html.len() as u64,
                protocol: "http/1.1".into(),
                ..Default::default()
            }),
            status: 200,
            content_type: "text/html".into(),
            content_encoding: header_list(&doc_headers, "content-encoding"),
            server_timing: header_list(&doc_headers, "server-timing"),
            decoded: html.len() as u64,
            https: w.host.url.borrow().scheme() == "https",
        }),
        "navigate",
    );
    let policies = bb_webapi::integrity_policy::headers(&doc_headers);
    if !policies.is_empty() {
        bb_webapi::integrity_policy::declare(&w.host, &policies);
    }
    w.load_html(&html);
    // HTML §13.2.7: the parent's load waits for its child navigables, including their
    // scripts and byte decoding. Match the real engine's initial-load lifecycle.
    w.settle_frames();
    w.load_fonts(false, false);
    w.load_fonts(true, false);
    w.fire_load();
    let mut results = None;
    let real_start = std::time::Instant::now();
    let mut busy_rounds: u64 = 0;
    let mut last_frame = f64::NEG_INFINITY;
    // How long to wait in real time for workers and fixture-server requests. A loaded or
    // slow machine scales it by WPT_TIMEOUT_MULTIPLIER, as wptrunner's
    // --timeout-multiplier does; the tests and their own (virtual-time) timeouts are
    // unchanged.
    let real_budget = std::time::Duration::from_secs(20).mul_f64(timeout_multiplier());
    for _ in 0..200_000 {
        w.run_tasks();
        w.load_fonts(false, false);
        w.load_fonts(true, false);
        if let Ok(bb_js::Value::String(s)) = w.vm.run_script("self.__wpt_results || ''") {
            let s = bb_js::vm::to_rust(&s);
            if !s.is_empty() {
                results = Some(s);
                break;
            }
        }
        // Workers and real fixture-server requests run in real time: don't advance
        // virtual timers past work which is waiting on another thread or process.
        let network_pending = bb_webapi::frames::family(&w.host)
            .iter()
            .any(|host| !host.pending.borrow().is_empty() || !host.keepalive_bytes.borrow().is_empty());
        if (w.has_live_workers() || w.has_live_sockets() || network_pending)
            && real_start.elapsed() < real_budget
        {
            // A browser keeps rendering while it waits: animation frames come every 16 ms
            // of the page's clock (which runs in real time here too).
            if (w.has_animation_frames() || w.has_new_styles()) && emb.now_ms() - last_frame >= 16.0 {
                last_frame = emb.now_ms();
                w.refresh_pointer();
                w.run_animation_frames();
                continue;
            }
            // A page waiting only on its WebSockets is waiting on the network, not computing:
            // that time counts in full on its clock (the multiplier stands for a slow CPU, not
            // a slow server; WPT websockets/Close-delayed times a server's one-second delay).
            let network_only = w.has_live_sockets() && !w.has_live_workers() && !network_pending;
            let waited = std::time::Instant::now();
            std::thread::sleep(std::time::Duration::from_millis(1));
            if network_only {
                let slowness = timeout_multiplier();
                clock.set(clock.get() + waited.elapsed().as_secs_f64() * 1000.0 * (1.0 - 1.0 / slowness));
            }
            continue;
        }
        // Work is waiting (messages, tasks): run it before any time passes. A page that
        // keeps queueing work (a frame reloading itself in a loop) still lets time move:
        // after 100 busy rounds in a row, 1 ms a round, as navigations take time in a
        // browser.
        if w.has_queued_tasks() {
            busy_rounds += 1;
            if busy_rounds > 100 {
                clock.set(clock.get() + 1.0);
            }
            continue;
        }
        busy_rounds = 0;
        // Animation frames come every 16 ms (unless a timer is due sooner).
        if w.has_animation_frames() || w.has_new_styles() {
            let now = emb.now_ms();
            let step = w.next_timer_due().map_or(16.0, |t| (t - now).clamp(0.0, 16.0));
            clock.set(clock.get() + step);
            last_frame = emb.now_ms();
            w.refresh_pointer();
            w.run_animation_frames();
            if emb.now_ms() > 60_000.0 {
                break;
            }
            continue;
        }
        // Idle: a rendering update first (its steps besides animation frames, such as the
        // focus fixup rule, can queue work), then jump to the next timer (or give up after
        // a minute of virtual time).
        w.refresh_pointer();
        if w.run_animation_frames() {
            continue;
        }
        match w.next_timer_due() {
            Some(t) if t < 60_000.0 => {
                let now = emb.now_ms();
                if t > now {
                    clock.set(clock.get() + (t - now));
                }
            }
            _ => {
                if w.has_live_workers() && real_start.elapsed() < real_budget {
                    // Workers run in real time: wait for them.
                    std::thread::sleep(std::time::Duration::from_millis(2));
                } else if !w.has_tasks() {
                    break;
                }
            }
        }
    }
    let Some(json) = results else {
        let mut msgs = vec![format!("{rel}: no results (harness never completed)")];
        for e in w.host.errors.borrow().iter().take(3) {
            msgs.push(format!("{rel}:   error: {e}"));
        }
        if std::env::var("WPT_VERBOSE").is_ok() {
            for l in w.take_console().into_iter().take(10) {
                msgs.push(format!("{rel}:   console: {l}"));
            }
        }
        return (0, 1, msgs);
    };
    // Parse the JSON with the engine itself.
    let key = "self.__wpt_parsed = JSON.parse(self.__wpt_results); self.__wpt_parsed.tests.length";
    let n = match w.vm.run_script(key) {
        Ok(bb_js::Value::Number(n)) => n as usize,
        _ => return (0, 1, vec![format!("{rel}: unparsable results {json}")]),
    };
    let mut passed = 0;
    let mut fails = Vec::new();
    if std::env::var("WPT_VERBOSE").is_ok() {
        for l in w.take_console().into_iter().take(10) {
            eprintln!("{rel}:   console: {l}");
        }
    }
    let status = w.vm.run_script("self.__wpt_parsed.status + ' ' + self.__wpt_parsed.message");
    if let Ok(bb_js::Value::String(s)) = status {
        let s = bb_js::vm::to_rust(&s);
        if !s.starts_with("0 ") {
            fails.push(format!("{rel}: harness status {s}"));
        }
    }
    for i in 0..n {
        let q = format!(
            "var t = self.__wpt_parsed.tests[{i}]; t.status + '\\u0001' + t.name + '\\u0001' + t.message"
        );
        if let Ok(bb_js::Value::String(s)) = w.vm.run_script(&q) {
            let s = bb_js::vm::to_rust(&s);
            let mut parts = s.splitn(3, '\u{1}');
            let (st, name, msg) =
                (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            if st == "0" {
                passed += 1;
            } else {
                // U+001F separates the subtest name from its message for `failure_key`.
                fails.push(format!("{rel}: [{st}] {name}\u{1f}{}", msg.replace('\n', " ")));
            }
        }
    }
    if n == 0 {
        fails.push(format!("{rel}: no subtest results"));
        return (0, 1, fails);
    }
    (passed, n, fails)
}

/// Whether an HTML test is a reftest (`<link rel=match>` / `mismatch`).
fn is_reftest(p: &Path) -> bool {
    let Ok(src) = std::fs::read_to_string(p) else { return false };
    let s = src.to_ascii_lowercase();
    (s.contains("rel=match")
        || s.contains("rel=\"match\"")
        || s.contains("rel='match'")
        || s.contains("rel=\"mismatch\""))
        && !s.contains("testharness.js")
}

/// WPT testharness tests include the harness script. Plain HTML fixture documents
/// (for example the legacy-encoding character tables loaded into iframes) are
/// resources, not standalone test cases; run them through their owning test.
fn is_testharness_html(src: &str) -> bool {
    if !src.contains("testharness.js") {
        return false;
    }
    let doc = bb_html::parse_document(src);
    doc.elements_by_tag("script").into_iter().any(|node| {
        doc.attr(node, "src").is_some_and(|src| {
            let path = src.split(['?', '#']).next().unwrap_or(src);
            path == "testharness.js" || path.ends_with("/testharness.js")
        })
    })
}

fn collect(dir: &Path, rel: &str, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let p = e.path();
        let r = format!("{rel}/{name}");
        if p.is_dir() {
            if !matches!(name.as_str(), "resources" | "support" | "crashtests" | "tools" | "non-automated") {
                collect(&p, &r, out);
            }
        } else if (name.ends_with(".html")
            || name.ends_with(".window.js")
            || name.ends_with(".any.js")
            || name.ends_with(".worker.js"))
            && !name.contains("-manual")
            && !name.contains("-ref.")
            && !name.contains("-expected.")
        {
            let src = std::fs::read(&p)
                .map(|bytes| {
                    if name.ends_with(".html") {
                        bb_net::encoding::decode_html(&bytes, None).0
                    } else {
                        bb_net::encoding::decode(&bytes, encoding_rs::UTF_8)
                    }
                })
                .unwrap_or_default();
            if name.ends_with(".any.js") {
                for v in variants(&r, &src) {
                    if any_in_window(&src) {
                        out.push(format!("{r}{v}"));
                    }
                    if any_in_worker(&src) {
                        out.push(format!("{r}{v}#worker"));
                    }
                    for scope in ["sharedworker", "serviceworker"] {
                        if any_in_worker_scope(&src, scope) {
                            out.push(format!("{r}{v}#{scope}"));
                        }
                    }
                }
            } else if name.ends_with(".html") && (is_reftest(&p) || !is_testharness_html(&src)) {
                // Reftests and support documents aren't standalone testharness cases.
            } else {
                out.extend(variants(&r, &src).into_iter().map(|v| format!("{r}{v}")));
            }
        }
    }
}

/// A test's variants (each a query and/or fragment it runs with): an HTML test's
/// `<meta name="variant" content="…">`, a `.js` test's `// META: variant=…`; one plain run
/// without any.
fn variants(rel: &str, src: &str) -> Vec<String> {
    let mut out = if rel.ends_with(".js") {
        meta(src, "variant=")
    } else {
        let doc = bb_html::parse_document(src);
        doc.elements_by_tag("meta")
            .into_iter()
            .filter_map(|node| {
                doc.attr(node, "name").filter(|name| name.eq_ignore_ascii_case("variant"))?;
                doc.attr(node, "content").map(str::to_string)
            })
            .collect()
    };
    out.retain(|v| v.is_empty() || v.starts_with('?') || v.starts_with('#'));
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// A failure's baseline key: the test file and the failing subtest's name, or `*` for a
/// problem with the whole file (harness error, no results, panic). Messages are left out:
/// they vary between runs.
fn failure_key(rel: &str, line: &str) -> String {
    let rest = line.strip_prefix(rel).and_then(|r| r.strip_prefix(": [")).unwrap_or("");
    match (rest.split_once("] "), line.contains('\u{1f}')) {
        (Some((status, after)), true) if status.bytes().all(|b| b.is_ascii_digit()) => {
            let name = after.split_once('\u{1f}').map_or(after, |x| x.0);
            format!("{rel}\t{}", name.replace(['\n', '\r', '\t'], " "))
        }
        _ => format!("{rel}\t*"),
    }
}

/// The known-failure baseline of this OS (`tests/wpt-baseline/<os>.txt`, one key per line).
fn baseline_path() -> PathBuf {
    let os = match std::env::consts::OS {
        "macos" => "macos",
        "windows" => "windows",
        _ => "linux",
    };
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("tests/wpt-baseline/{os}.txt"))
}

/// The regression check beside the 100 % gate (`AGENTS.md` rule 10 still applies): every
/// failure must be a known one. Failures that aren't in the baseline go to
/// `target/wpt-regressions.txt`; known failures of the selected files that now pass are
/// listed, so the baseline can shrink. `WPT_UPDATE_BASELINE=1` rewrites this OS's baseline
/// from a full run. Returns the number of regressions.
fn compare_with_baseline(files: &[String], keys: &std::collections::BTreeSet<String>) -> usize {
    let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target");
    let path = baseline_path();
    let full_run = std::env::var("WPT_FILTER").is_err();
    // This run's keys, in the baseline's format (CI uploads them).
    let all: String = keys.iter().map(|k| format!("{k}\n")).collect();
    let _ = std::fs::write(target.join("wpt-failure-keys.txt"), &all);
    if std::env::var_os("WPT_UPDATE_BASELINE").is_some() {
        assert!(full_run, "WPT_UPDATE_BASELINE needs a full run (no WPT_FILTER)");
        std::fs::create_dir_all(path.parent().unwrap()).expect("baseline directory");
        std::fs::write(&path, &all).expect("write the WPT baseline");
        println!("WPT baseline: wrote {} known failures to {}", keys.len(), path.display());
    }
    let Ok(text) = std::fs::read_to_string(&path) else {
        // Without a baseline every failure counts as new.
        let _ = std::fs::write(target.join("wpt-regressions.txt"), "no baseline for this OS\n");
        println!("WPT baseline: {} is missing", path.display());
        return keys.len().max(1);
    };
    let known: std::collections::BTreeSet<&str> = text.lines().filter(|l| !l.is_empty()).collect();
    let selected: std::collections::HashSet<&str> = files.iter().map(String::as_str).collect();
    // A file that failed as a whole (`*`: a harness error, no results) had no subtest
    // results to compare: once it runs, its individual failures aren't regressions until
    // the baseline is refreshed with them.
    let whole_file_known =
        |k: &str| k.split_once('\t').is_some_and(|(rel, _)| known.contains(format!("{rel}\t*").as_str()));
    let new: Vec<&String> =
        keys.iter().filter(|k| !known.contains(k.as_str()) && !whole_file_known(k)).collect();
    let fixed: Vec<&&str> = known
        .iter()
        .filter(|k| k.split_once('\t').is_some_and(|(rel, _)| selected.contains(rel)) && !keys.contains(**k))
        .collect();
    let report: String = new.iter().map(|k| format!("{k}\n")).collect();
    let _ = std::fs::write(target.join("wpt-regressions.txt"), report);
    println!(
        "WPT baseline: {} known failures, {} new (regressions), {} known failures now pass",
        known.len(),
        new.len(),
        fixed.len()
    );
    for k in new.iter().take(50) {
        println!("  new failure: {}", k.replace('\t', " :: "));
    }
    if !fixed.is_empty() && full_run {
        println!("  run with WPT_UPDATE_BASELINE=1 to drop the {} fixed entries", fixed.len());
    }
    new.len()
}

#[test]
fn wpt() {
    assert!(
        root().join("resources/testharness.js").is_file(),
        "third_party/wpt/resources missing: run scripts/fetch-spec-tests.sh"
    );
    let _server = wpt_server::Server::start(&root());
    let mut files = Vec::new();
    for d in DIRS {
        collect(&root().join(d), d, &mut files);
    }
    files.sort();
    if let Ok(f) = std::env::var("WPT_FILTER") {
        // One filter, or several separated by commas: files that contain any of them.
        files.retain(|x| f.split(',').any(|part| x.contains(part)));
    }
    assert!(!files.is_empty(), "no WPT test files matched");
    let next = AtomicUsize::new(0);
    let totals = Mutex::new((0usize, 0usize, 0usize, Vec::<String>::new(), Vec::<String>::new()));
    let keys = Mutex::new(std::collections::BTreeSet::<String>::new());
    let per_dir = Mutex::new(std::collections::BTreeMap::<String, (usize, usize)>::new());
    // Panics are counted (and fail the run); WPT_VERBOSE shows them.
    let original_hook = std::panic::take_hook();
    if std::env::var("WPT_VERBOSE").is_err() {
        std::panic::set_hook(Box::new(|_| {}));
    }
    // One test thread per core but one: the fixture server (a Python process) and the
    // tests' worker, fetch and service worker threads need CPU too, and a test thread that
    // shares its core runs a CPU-bound test (whose time limit is real time) much slower.
    let threads = std::env::var("WPT_THREADS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| {
            std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).saturating_sub(1).min(8)
        })
        .max(1);
    std::thread::scope(|s| {
        for _ in 0..threads {
            std::thread::Builder::new()
                .stack_size(64 * 1024 * 1024)
                .spawn_scoped(s, || loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    let Some(rel) = files.get(i) else { break };
                    if std::env::var("WPT_VERBOSE").is_ok() {
                        eprintln!("wpt: {rel}");
                    }
                    let started = std::time::Instant::now();
                    let r = std::panic::catch_unwind(|| run_file(rel));
                    if std::env::var("WPT_VERBOSE").is_ok() {
                        eprintln!("wpt: done {rel} ({:.1} s)", started.elapsed().as_secs_f64());
                    }
                    let mut t = totals.lock().unwrap();
                    let path = rel.split(['?', '#']).next().unwrap_or(rel);
                    let dir = path.rsplit_once('/').map_or("", |x| x.0).to_string();
                    match r {
                        Ok((p, n, fails)) => {
                            t.0 += p;
                            t.1 += n;
                            if p == n && fails.is_empty() {
                                t.2 += 1;
                            }
                            let mut k = keys.lock().unwrap();
                            for line in fails {
                                k.insert(failure_key(rel, &line));
                                t.3.push(line.replacen('\u{1f}', ": ", 1));
                            }
                            let mut pd = per_dir.lock().unwrap();
                            let e = pd.entry(dir).or_default();
                            e.0 += p;
                            e.1 += n;
                        }
                        Err(_) => {
                            t.1 += 1;
                            t.4.push(rel.clone());
                            keys.lock().unwrap().insert(format!("{rel}\t*"));
                        }
                    }
                })
                .expect("thread");
        }
    });
    std::panic::set_hook(original_hook);
    let (passed, total, files_ok, mut fails, panics) = totals.into_inner().unwrap();
    println!("WPT: {passed}/{total} subtests pass; {files_ok}/{} files fully", files.len());
    for (d, (p, n)) in per_dir.into_inner().unwrap() {
        println!("  {d}: {p}/{n}");
    }
    fails.extend(panics.iter().map(|rel| format!("{rel}: panicked")));
    fails.sort();
    let out = std::env::var_os("WPT_FAILURES")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/wpt-failures.txt"));
    std::fs::write(&out, fails.join("\n")).expect("write WPT failures");
    let regressions = compare_with_baseline(&files, &keys.into_inner().unwrap());
    assert!(panics.is_empty(), "panicked on: {panics:?}");
    assert!(
        regressions == 0,
        "{regressions} WPT failures aren't in the known-failure baseline; see target/wpt-regressions.txt"
    );
    assert!(
        total > 0 && passed == total && fails.is_empty() && files_ok == files.len(),
        "WPT is not conformant: {passed}/{total} subtests and {files_ok}/{} files pass; see {}",
        files.len(),
        out.display()
    );
}

#[test]
fn the_sub_pipe_knows_wptserves_hosts_and_ports() {
    let url = Url::parse("http://web-platform.test:8000/a/b.sub.html?x=1").unwrap();
    assert_eq!(
        substitute(
            "{{hosts[][]}}:{{ports[http][0]}} {{hosts[alt][www]}}:{{ports[http][1]}} {{domains[www1]}} \
             {{domains[]}}:{{ports[https][0]}} {{hosts[alt][]}} {{GET[x]}} {{host}} {{ports[http-local][0]}} \
             {{domains[élève]}}",
            &url
        ),
        "web-platform.test:8000 www.not-web-platform.test:8001 www1.web-platform.test \
         web-platform.test:8443 not-web-platform.test 1 web-platform.test {{ports[http-local][0]}} \
         xn--lve-6lad.web-platform.test"
    );
}

#[test]
fn discovery_includes_secure_substituted_legacy_and_stream_tests() {
    let dir = std::env::temp_dir().join(format!("bb-wpt-discovery-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("legacy-mb-test")).unwrap();
    std::fs::create_dir_all(dir.join("streams")).unwrap();
    for file in [
        "plain.html",
        "secure.https.html",
        "replaced.sub.html",
        "legacy-mb-test/legacy.html",
        "streams/stream.any.js",
    ] {
        let src = if file.ends_with(".html") {
            "<!doctype html><script src='/resources/testharness.js'></script>"
        } else {
            ""
        };
        std::fs::write(dir.join(file), src).unwrap();
    }
    std::fs::write(dir.join("fixture.html"), "<p>fixture only</p>").unwrap();
    std::fs::write(dir.join("all-workers.any.js"), "// META: global=worker\n").unwrap();
    let mut files = Vec::new();
    collect(&dir, "encoding", &mut files);
    assert!(files.contains(&"encoding/plain.html".into()));
    assert!(files.contains(&"encoding/secure.https.html".into()));
    assert!(files.contains(&"encoding/replaced.sub.html".into()));
    assert!(files.contains(&"encoding/legacy-mb-test/legacy.html".into()));
    assert!(files.contains(&"encoding/streams/stream.any.js".into()));
    assert!(files.contains(&"encoding/streams/stream.any.js#worker".into()));
    assert!(!files.contains(&"encoding/fixture.html".into()));
    for scope in ["worker", "sharedworker", "serviceworker"] {
        assert!(files.contains(&format!("encoding/all-workers.any.js#{scope}")));
    }
    assert!(!files.contains(&"encoding/all-workers.any.js".into()));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn html_metadata_and_support_documents_are_discovered_by_markup() {
    assert_eq!(
        variants("case.html", "<META content='?a&amp;b' NAME=variant><meta name=variant content='#two'>"),
        vec!["?a&b", "#two"]
    );
    assert!(is_testharness_html("<script src='/resources/testharness.js?x=1'></script>"));
    assert!(!is_testharness_html("<p>testharness.js</p>"));
    assert!(!is_testharness_html("<!-- <script src='/resources/testharness.js'></script> -->"));
}

/// A header's values in a header list, joined with commas.
fn header_list(headers: &[(String, String)], name: &str) -> String {
    headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim())
        .collect::<Vec<_>>()
        .join(",")
}
