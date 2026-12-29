//! Page scripts (milestone E): a bb-webapi Window per page. The Window owns the document
//! while scripts run; the page holds it the rest of the time (styling, layout, painting) and
//! lends it back around each task (`Page::run_scripts`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bb_dom::Document;
use bb_layout::{ImageState, LayoutTree};
use bb_net::{Client, Request};
use bb_style::{StyleEnv, StyleMap, Stylist};
use bb_url::Url;

/// What the page's style and layout need, shared with the embedder so scripts' layout
/// queries (getComputedStyle, getBoundingClientRect, …) can style and lay out the document
/// they hold. The page keeps it current after each layout.
pub struct LayoutCtx {
    pub sheets: Rc<Vec<bb_style::Sheet>>,
    pub images: HashMap<String, ImageState>,
    pub base: Url,
    pub config: crate::PageConfig,
    /// The style markup `sheets` were collected from (see `crate::style_signature`).
    pub signature: Option<String>,
    pub client: Client,
    /// The state of the document that `signature` was last compared with.
    checked: Option<Key>,
    stylist: Option<Rc<Stylist>>,
    /// The styles without animations, and as they are.
    base_styles: Option<(Key, Rc<StyleMap>)>,
    styles: Option<(Key, Rc<StyleMap>)>,
    tree: Option<(Key, LayoutTree)>,
    /// The web fonts of a document without a window.
    pub own_fonts: Option<std::sync::Arc<bb_text::FontScope>>,
    /// The document's policies, which what it loads must satisfy.
    pub policies: Rc<bb_webapi::integrity_policy::Policies>,
    /// The document's window, which hears of their violations.
    pub host: std::rc::Weak<bb_webapi::Host>,
    told: crate::policy::Told,
    /// Scripting is enabled for the document (`<noscript>` isn't rendered then).
    pub scripting: bool,
}

/// A state of a document: its generation and node count.
type Key = (u64, usize);

impl LayoutCtx {
    pub fn new(base: Url, config: crate::PageConfig, client: Client) -> LayoutCtx {
        LayoutCtx {
            sheets: Rc::default(),
            images: HashMap::new(),
            base,
            config,
            signature: None,
            client,
            checked: None,
            stylist: None,
            base_styles: None,
            styles: None,
            tree: None,
            own_fonts: None,
            policies: Default::default(),
            host: Default::default(),
            told: Default::default(),
            scripting: true,
        }
    }

    pub(crate) fn guard(&self) -> crate::policy::Guard {
        crate::policy::Guard::new(self.policies.clone(), self.host.upgrade(), self.told.clone())
    }

    /// The document's web fonts.
    pub(crate) fn fonts(&self) -> Option<std::sync::Arc<bb_text::FontScope>> {
        match self.host.upgrade() {
            Some(host) => bb_webapi::fonts::document_scope(&host),
            None => self.own_fonts.clone(),
        }
    }

    fn media(&self) -> bb_css::MediaContext {
        bb_css::MediaContext {
            width: self.config.viewport.0,
            height: self.config.viewport.1,
            dark: self.config.prefers_dark,
            print: false,
            dppx: 1.0,
        }
    }

    pub(crate) fn env(&self) -> StyleEnv {
        let c = &self.config;
        StyleEnv {
            viewport: c.viewport,
            prefers_dark: c.prefers_dark,
            no_author_styles: c.no_author_styles,
            min_font_size: 0.0,
            container_margins: c.container_margins,
        }
    }

    /// The page's sheets, images and settings are these now.
    pub(crate) fn follow(
        &mut self,
        sheets: &Rc<Vec<bb_style::Sheet>>,
        signature: &str,
        config: crate::PageConfig,
    ) {
        if !Rc::ptr_eq(&self.sheets, sheets) {
            self.sheets = sheets.clone();
            self.stylist = None;
        }
        self.signature = Some(signature.to_string());
        self.set_config(config);
    }

    pub(crate) fn set_config(&mut self, config: crate::PageConfig) {
        let before = (self.env(), self.media());
        self.config = config;
        if before != (self.env(), self.media()) {
            self.stylist = None;
        }
    }

    /// The last layout isn't what it would be now: images came.
    pub(crate) fn forget_layout(&mut self) {
        self.tree = None;
    }

    /// The style sheets of `doc` as they are now, prepared for matching: scripts can run before
    /// the page collected them, or add new ones.
    pub(crate) fn stylist(&mut self, doc: &Document) -> Rc<Stylist> {
        let key = (doc.own_generation(), doc.len());
        if self.checked != Some(key) || self.stylist.is_none() {
            self.checked = Some(key);
            let sig = crate::style_signature(doc);
            if self.signature.as_deref() != Some(sig.as_str()) {
                let deadline = Instant::now() + self.config.subresource_timeout;
                let author = if self.config.no_author_styles {
                    Vec::new()
                } else {
                    let (media, guard) = (self.media(), self.guard());
                    crate::collect_stylesheets(&self.client, doc, &self.base, &media, deadline, &guard)
                };
                let mut sheets = bb_style::ua_sheets(doc.quirks_mode == bb_dom::QuirksMode::Quirks);
                if self.scripting {
                    sheets.push(bb_style::ua_scripting_sheet());
                }
                sheets.extend(author);
                self.sheets = Rc::new(sheets);
                self.signature = Some(sig);
                self.stylist = None;
            }
        }
        let media = self.media();
        if self.stylist.is_none() {
            (self.base_styles, self.styles, self.tree) = (None, None, None);
        }
        self.stylist.get_or_insert_with(|| Rc::new(Stylist::new(&self.sheets, media))).clone()
    }

    /// Whether the styles of `doc` can depend on whether one of `nodes` matches `:active` (or else
    /// `:hover`).
    pub(crate) fn minds_pointer(&mut self, doc: &Document, nodes: &[NodeId], active: bool) -> bool {
        let stylist = self.stylist(doc);
        nodes.iter().any(|&n| stylist.minds_pointer(doc, n, active))
    }

    /// The styles of `doc` as it is now, without what animations do to more than `display`.
    fn base_styles(&mut self, doc: &Document) -> Rc<StyleMap> {
        let stylist = self.stylist(doc);
        let key = (doc.own_generation(), doc.len());
        match &self.base_styles {
            Some((k, styles)) if *k == key => styles.clone(),
            _ => {
                let styles = Rc::new(stylist.compute_base(doc, &self.env()));
                self.base_styles = Some((key, styles.clone()));
                styles
            }
        }
    }

    /// The styles of `doc` as it is now (computed again when it changed).
    pub(crate) fn styles(&mut self, doc: &Document) -> Rc<StyleMap> {
        let stylist = self.stylist(doc);
        let key = (doc.generation, doc.len());
        match &self.styles {
            Some((k, styles)) if *k == key => styles.clone(),
            _ => {
                let mut styles = self.base_styles(doc);
                if doc.has_effects() {
                    styles = Rc::new(stylist.compute_over(doc, &self.env(), &styles));
                }
                self.styles = Some((key, styles.clone()));
                styles
            }
        }
    }

    /// Styles and layout for `doc` as it is now.
    fn ensure(&mut self, doc: &Document) -> (Rc<StyleMap>, &mut LayoutTree) {
        let styles = self.styles(doc);
        let key = (doc.generation, doc.len());
        let fonts = self.fonts();
        let same = |t: &LayoutTree| t.fonts.as_ref().map(|f| f.id()) == fonts.as_ref().map(|f| f.id());
        if self.tree.as_ref().is_some_and(|(k, t)| *k != key || !same(t)) {
            self.tree = None;
        }
        let (_, tree) = self.tree.get_or_insert_with(|| {
            let res = crate::PageResources { base: &self.base, images: &self.images, canvases: None, fonts };
            let mut tree = bb_layout::build_tree(doc, &styles, &res, self.config.viewport);
            bb_layout::layout(&mut tree);
            (key, tree)
        });
        tree.sync_scroll(doc);
        (styles, tree)
    }

    /// The computed style of `node`'s pseudo-element `pe`, whether or not it has a box.
    fn pseudo_style(
        &mut self,
        doc: &Document,
        node: NodeId,
        pe: bb_css::selectors::PseudoElement,
    ) -> Option<bb_style::ComputedStyle> {
        let (stylist, styles) = (self.stylist(doc), self.styles(doc));
        stylist.pseudo_style(doc, &styles, node, pe, &self.env())
    }
}

/// What a page's Window gets from the engine: script fetching, the clock, the viewport,
/// and style and layout answers.
pub struct PageEmbedder {
    pub client: Client,
    pub page_url: Url,
    pub start: Instant,
    pub origin_ms: f64,
    pub viewport: Cell<(f64, f64)>,
    frame_parent: Option<(std::rc::Weak<bb_webapi::Host>, NodeId)>,
    pub layout: Rc<RefCell<LayoutCtx>>,
    /// Background requests' results, sent by their threads.
    done_tx: std::sync::mpsc::Sender<(u64, Result<bb_webapi::net::HttpResponse, String>)>,
    done_rx: std::sync::mpsc::Receiver<(u64, Result<bb_webapi::net::HttpResponse, String>)>,
    /// Changes of the page's session history its scripts made: (the top-level URL, whether
    /// a new entry was added), for the browser's own history (`Page::take_script_history`).
    pub history_changes: RefCell<Vec<(Url, bool)>>,
}

impl PageEmbedder {
    fn frame_viewport(&self, doc: &Document, container: NodeId) -> (f32, f32) {
        self.sync_viewport();
        let mut parent = self.layout.borrow_mut();
        let size = if let Some(frames) = crate::frames::frameset_rects(doc, parent.config.viewport) {
            frames.iter().find(|(n, _)| *n == container).map(|(_, r)| (r.w, r.h))
        } else {
            let (_, tree) = parent.ensure(doc);
            tree.node_box.get(&container).map(|&i| {
                let (_, _, w, h) = tree.boxes[i].content_rect();
                (w, h)
            })
        };
        size.unwrap_or((300.0, 150.0))
    }

    /// A synchronous layout query can follow a parent style mutation in the very same
    /// task, before the engine has rebuilt its child Pages. Use the current container box.
    fn sync_viewport(&self) {
        let Some((parent, container)) = &self.frame_parent else { return };
        let Some(host) = parent.upgrade() else { return };
        let Some(parent) = host.embedder.as_any().and_then(|e| e.downcast_ref::<PageEmbedder>()) else {
            return;
        };
        let Ok(docs) = host.docs.try_borrow() else { return };
        let doc = &docs[host.main() as usize];
        if container.index() >= doc.len() {
            return; // The native page currently owns the parent's document.
        }
        let (w, h) = parent.frame_viewport(doc, *container);
        bb_webapi::Embedder::set_viewport(self, w as f64, h as f64);
    }

    /// document.cookie is a non-HTTP API in the page's own site (HTML §3.1.5).
    fn document_cookie_context(&self) -> bb_net::cookies::CookieContext {
        bb_net::cookies::CookieContext {
            site_for_cookies: Some(self.page_url.clone()),
            top_level_navigation: false,
            method: "GET".into(),
            http_api: false,
        }
    }
}

/// Do a script's HTTP request with the page's client (its cookies and cache).
fn http(
    client: &Client,
    page_url: &Url,
    req: bb_webapi::net::HttpRequest,
) -> Result<bb_webapi::net::HttpResponse, String> {
    let start = std::time::Instant::now();
    let resp = client.fetch(net_request(page_url, req)).map_err(|e| e.to_string())?;
    Ok(web_response(resp, start))
}

/// bb-net's phase instants as offsets from `start`, when the request was handed over.
fn net_timing(start: std::time::Instant, resp: &bb_net::Response) -> bb_webapi::net::NetTiming {
    let t = &resp.timing;
    let ms =
        |i: Option<std::time::Instant>| i.map(|i| i.saturating_duration_since(start).as_secs_f64() * 1000.0);
    bb_webapi::net::NetTiming {
        domain_lookup_start: ms(t.domain_lookup_start),
        domain_lookup_end: ms(t.domain_lookup_end),
        connect_start: ms(t.connect_start),
        connect_end: ms(t.connect_end),
        secure_connection_start: ms(t.secure_connection_start),
        request_start: ms(t.request_start),
        response_start: ms(t.response_start),
        response_end: ms(t.response_end),
        encoded_body_size: if resp.cache == bb_net::cache::CacheStatus::Network {
            t.encoded_body_size
        } else {
            resp.body.len() as u64
        },
        cache: match resp.cache {
            bb_net::cache::CacheStatus::Network => bb_webapi::net::CacheState::Network,
            bb_net::cache::CacheStatus::Hit => bb_webapi::net::CacheState::Local,
            bb_net::cache::CacheStatus::Revalidated => bb_webapi::net::CacheState::Validated,
        },
        protocol: match resp.version {
            "HTTP/2" => "h2",
            "HTTP/1.1" => "http/1.1",
            "HTTP/1.0" => "http/1.0",
            _ => "",
        }
        .to_string(),
    }
}

/// bb-net's response as bb-webapi's.
pub(crate) fn web_response(
    resp: bb_net::Response,
    start: std::time::Instant,
) -> bb_webapi::net::HttpResponse {
    let timing = Some(net_timing(start, &resp));
    bb_webapi::net::HttpResponse {
        url: resp.url,
        status: resp.status,
        status_text: resp.status_text,
        headers: resp.headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        body_error: (!resp.complete).then(|| "the response body ended early".to_string()),
        body: resp.body,
        timing,
    }
}

/// A streamed fetch for bb-webapi (`WorkerNet::fetch_streaming`): bb-net hands the head
/// and the body to the sink as they arrive (`Request::stream`).
fn http_streaming(
    client: &Client,
    page_url: &Url,
    req: bb_webapi::net::HttpRequest,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    sink: Box<dyn FnMut(bb_webapi::net::StreamEvent<'_>) -> bool + Send>,
) -> Result<(), String> {
    let start = std::time::Instant::now();
    let mut r = net_request(page_url, req);
    r.cancel = bb_net::CancelToken::from_flag(cancel);
    let sink = std::sync::Mutex::new(sink);
    r.stream = Some(std::sync::Arc::new(move |part: bb_net::StreamPart<'_>| {
        let Ok(mut sink) = sink.lock() else { return false };
        match part {
            bb_net::StreamPart::Head(resp) => {
                let mut head = web_response(resp.clone(), start);
                head.body_error = None;
                sink(bb_webapi::net::StreamEvent::Head(Box::new(head)))
            }
            bb_net::StreamPart::Data(d) => sink(bb_webapi::net::StreamEvent::Data(d)),
        }
    }));
    match client.fetch(r) {
        Ok(resp) if !resp.complete => Err("the response body ended early".into()),
        Ok(_) => Ok(()),
        // The sink (or the page) stopped it.
        Err(e) if e.kind == bb_net::NetErrorKind::Cancelled => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// bb-webapi's request as bb-net's.
fn net_request(page_url: &Url, req: bb_webapi::net::HttpRequest) -> Request {
    let mut r = Request::get(req.url);
    r.method = req.method;
    for (k, v) in &req.headers {
        r.headers.append(k, v);
    }
    r.body = req.body;
    r.allowed_origin = req.allowed_origin;
    r.follow_redirects = req.redirect == bb_webapi::net::RedirectMode::Follow;
    r.referrer = Some(bb_net::referrer::Referrer {
        source: req.referrer,
        policy: bb_net::referrer::Policy::parse(&req.referrer_policy).unwrap_or_default(),
    });
    match req.credentials {
        bb_webapi::net::Credentials::Omit => r.credentials = false,
        bb_webapi::net::Credentials::Include => r.credentials = true,
        bb_webapi::net::Credentials::SameOrigin(origin) => {
            r.credentials = true;
            r.credentials_origin = Some(origin);
        }
    }
    r.timeout = Duration::from_secs(60);
    r.cache_mode = match req.cache {
        bb_webapi::net::CacheMode::Default => crate::cache_mode(),
        bb_webapi::net::CacheMode::NoStore => bb_net::cache::CacheMode::NoStore,
        bb_webapi::net::CacheMode::Reload => bb_net::cache::CacheMode::Reload,
        bb_webapi::net::CacheMode::NoCache => bb_net::cache::CacheMode::NoCache,
        bb_webapi::net::CacheMode::ForceCache => bb_net::cache::CacheMode::ForceCache,
        bb_webapi::net::CacheMode::OnlyIfCached => bb_net::cache::CacheMode::OnlyIfCached,
    };
    r.cookie_context = crate::subresource_context(req.site_for_cookies.as_ref().unwrap_or(page_url));
    r
}

/// Establish a WebSocket connection with the client (Fetch §7.1), for bb-webapi.
pub(crate) fn websocket(
    client: &Client,
    req: &bb_webapi::websocket::Request,
) -> Result<(Box<dyn bb_webapi::websocket::Connection>, bb_webapi::websocket::Established), String> {
    let mut hs = bb_net::ws::Handshake::new(req.url.clone(), req.origin.clone());
    hs.protocols = req.protocols.clone();
    hs.cancel = bb_net::CancelToken::from_flag(req.cancel.clone());
    hs.cookie_context = bb_net::cookies::CookieContext {
        site_for_cookies: req.site_for_cookies.clone(),
        top_level_navigation: false,
        ..Default::default()
    };
    let (socket, est) = client.websocket(&hs).map_err(|e| e.to_string())?;
    let client = client.clone();
    let headers = est.headers;
    let est = bb_webapi::websocket::Established {
        protocol: est.protocol,
        extensions: est.extensions,
        on_open: Some(Box::new(move || client.store_websocket_cookies(&hs, &headers))),
    };
    Ok((Box::new(NetSocket(socket)), est))
}

/// bb-net's WebSocket as bb-webapi's connection.
pub(crate) struct NetSocket(pub bb_net::ws::Socket);

impl bb_webapi::websocket::Connection for NetSocket {
    fn run(
        self: Box<Self>,
        next: &mut dyn FnMut() -> Result<Option<bb_webapi::websocket::Command>, ()>,
        emit: &mut dyn FnMut(bb_webapi::websocket::ConnectionEvent),
    ) {
        use bb_net::ws::{Event, Outgoing};
        use bb_webapi::websocket::{Command, ConnectionEvent};
        let mut next = || {
            next().map(|c| {
                c.map(|c| match c {
                    Command::Text(s) => Outgoing::Text(s),
                    Command::Binary(b) => Outgoing::Binary(b),
                    Command::Close(code, reason) => Outgoing::Close(code, reason),
                    Command::Fail => Outgoing::Fail,
                })
            })
        };
        self.0.run(&mut next, &mut |e| {
            emit(match e {
                Event::Message { text, data } => ConnectionEvent::Message { text, data },
                Event::Sent(n) => ConnectionEvent::Sent(n),
                Event::ClosingStarted => ConnectionEvent::ClosingStarted,
                Event::Closed { clean, code, reason, failed } => {
                    ConnectionEvent::Closed { clean, code, reason, failed }
                }
            })
        });
    }
}

impl PageEmbedder {
    pub fn new(
        client: Client,
        page_url: Url,
        viewport: (f32, f32),
        layout: Rc<RefCell<LayoutCtx>>,
    ) -> PageEmbedder {
        let origin_ms =
            SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0);
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        PageEmbedder {
            client,
            page_url,
            start: Instant::now(),
            origin_ms,
            viewport: Cell::new((viewport.0 as f64, viewport.1 as f64)),
            frame_parent: None,
            layout,
            done_tx,
            done_rx,
            history_changes: RefCell::default(),
        }
    }
}

thread_local! {
    /// Wakes the thread's event loop (the tab's) when a page's worker sends a message.
    static SCRIPT_WAKER: RefCell<Option<bb_webapi::worker::Waker>> = const { RefCell::new(None) };
}

/// Set the waker of this thread's event loop: pages created on it hand it to their workers.
pub fn set_script_waker(w: Option<bb_webapi::worker::Waker>) {
    SCRIPT_WAKER.with(|s| *s.borrow_mut() = w);
}

/// Network access for a page's workers: its client, with the page as the request context.
struct WorkerNet {
    client: Client,
    page_url: Url,
}

impl bb_webapi::worker::WorkerNet for WorkerNet {
    fn fetch(&self, req: bb_webapi::net::HttpRequest) -> Result<bb_webapi::net::HttpResponse, String> {
        http(&self.client, &self.page_url, req)
    }
    fn same_site(&self, a: &Url, b: &Url) -> bool {
        bb_net::cookies::same_site(a, b)
    }
    fn websocket(
        &self,
        req: &bb_webapi::websocket::Request,
    ) -> Result<(Box<dyn bb_webapi::websocket::Connection>, bb_webapi::websocket::Established), String> {
        websocket(&self.client, req)
    }
    fn fetch_streaming(
        &self,
        req: bb_webapi::net::HttpRequest,
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
        sink: Box<dyn FnMut(bb_webapi::net::StreamEvent<'_>) -> bool + Send>,
    ) -> Result<(), String> {
        http_streaming(&self.client, &self.page_url, req, cancel, sink)
    }
}

impl bb_webapi::Embedder for PageEmbedder {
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
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
    fn frame_embedder(
        &self,
        url: &Url,
        parent_host: &Rc<bb_webapi::Host>,
        container: NodeId,
    ) -> Option<Rc<dyn bb_webapi::Embedder>> {
        let docs = parent_host.docs.try_borrow().ok()?;
        let doc = &docs[parent_host.main() as usize];
        let rect = self.frame_viewport(doc, container);
        let parent = self.layout.borrow();
        let px = |name: &str| doc.attr(container, name).and_then(|v| v.trim().parse().ok());
        let config = crate::PageConfig {
            viewport: rect,
            frame_depth: parent.config.frame_depth + 1,
            container_margins: (px("marginwidth"), px("marginheight")),
            ..parent.config
        };
        let base = if url.scheme() == "about" { parent.base.clone() } else { url.clone() };
        let layout = Rc::new(RefCell::new(LayoutCtx::new(base, config, self.client.clone())));
        let context_url = if url.scheme() == "about" { self.page_url.clone() } else { url.clone() };
        let mut embedder = PageEmbedder::new(self.client.clone(), context_url, rect, layout);
        embedder.frame_parent = Some((Rc::downgrade(parent_host), container));
        Some(Rc::new(embedder))
    }
    fn set_viewport(&self, width: f64, height: f64) {
        self.viewport.set((width, height));
        let mut ctx = self.layout.borrow_mut();
        if ctx.config.viewport != (width as f32, height as f32) {
            let config = crate::PageConfig { viewport: (width as f32, height as f32), ..ctx.config };
            ctx.set_config(config);
            // (Which sheets there are can depend on it.)
            ctx.signature = None;
        }
    }
    fn nested_browsing(&self) -> bool {
        true
    }
    fn url_changed(&self, url: &Url, push: bool) {
        self.history_changes.borrow_mut().push((url.clone(), push));
    }
    /// A window that window.open asks for opens in a tab of its own, only after user input
    /// (popup blocking); the tab can't script it, so window.open returns null.
    fn open_auxiliary(&self, _url: &Url, activated: bool) -> bb_webapi::OpenDisposition {
        if activated {
            bb_webapi::OpenDisposition::Elsewhere
        } else {
            bb_webapi::OpenDisposition::Blocked
        }
    }
    /// The page pipeline loads the document's images for layout; img elements use them.
    fn preloads_images(&self) -> bool {
        true
    }
    /// The page pipeline loads the document's style sheets itself (bb-engine's stylesheet
    /// collection), so links aren't fetched again through Fetch.
    fn preloads_stylesheets(&self) -> bool {
        true
    }
    fn integrity_policies(&self, _: &Url, policies: &Rc<bb_webapi::integrity_policy::Policies>) {
        if let Ok(mut layout) = self.layout.try_borrow_mut() {
            layout.policies = policies.clone();
        }
    }
    fn image_bitmap(&self, url: &Url) -> Option<bb_image::Image> {
        let ctx = self.layout.try_borrow().ok()?;
        match ctx.images.get(&url.href())? {
            // The page's images are decoded to sRGB for display.
            bb_layout::tree::ImageState::Ready(img) => Some(bb_image::Image::clone(img)),
            _ => None,
        }
    }
    fn worker_net(&self) -> Option<std::sync::Arc<dyn bb_webapi::worker::WorkerNet>> {
        Some(std::sync::Arc::new(WorkerNet { client: self.client.clone(), page_url: self.page_url.clone() }))
    }
    fn waker(&self) -> Option<bb_webapi::worker::Waker> {
        SCRIPT_WAKER.with(|s| s.borrow().clone())
    }
    fn fetch_script(&self, url: &Url) -> Result<String, String> {
        self.fetch_script_response(url).map(|(source, _)| source)
    }
    fn fetch_script_response(
        &self,
        url: &Url,
    ) -> Result<(String, Option<bb_webapi::net::HttpResponse>), String> {
        let start = std::time::Instant::now();
        let mut req = Request::get(url.clone());
        req.timeout = Duration::from_secs(20);
        req.cache_mode = crate::cache_mode();
        req.cookie_context = crate::subresource_context(&self.page_url);
        let resp = self.client.fetch(req).map_err(|e| e.to_string())?;
        if !(200..300).contains(&resp.status) {
            return Err(format!("HTTP {}", resp.status));
        }
        // A body that broke off is a network error for a script.
        if !resp.complete {
            return Err("the script's body ended early".into());
        }
        // Fetch §4.1 step 12: an audio, image, video or CSV response is never a script.
        let headers: Vec<(String, String)> =
            resp.headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        if bb_webapi::net::blocked_as_script(&headers) {
            return Err("the response's MIME type isn't a script's".into());
        }
        // HTML §4.12.1.1: classic scripts default to UTF-8 (a BOM wins).
        let text = encoding_rs::UTF_8.decode(&resp.body).0.into_owned();
        Ok((text, Some(web_response(resp, start))))
    }
    fn fetch_sync(&self, req: bb_webapi::net::HttpRequest) -> Result<bb_webapi::net::HttpResponse, String> {
        http(&self.client, &self.page_url, req)
    }
    fn start_fetch(&self, id: u64, req: bb_webapi::net::HttpRequest) -> bool {
        let (client, page_url, tx) = (self.client.clone(), self.page_url.clone(), self.done_tx.clone());
        std::thread::Builder::new()
            .name("bb-script-fetch".into())
            .spawn(move || {
                let r = http(&client, &page_url, req);
                let _ = tx.send((id, r));
            })
            .is_ok()
    }
    fn has_storage(&self) -> bool {
        true
    }
    fn same_site(&self, a: &Url, b: &Url) -> bool {
        bb_net::cookies::same_site(a, b)
    }
    fn storage_partition(&self) -> String {
        self.client.partition()
    }
    fn with_storage_area(&self, f: &mut dyn FnMut(&mut bb_webapi::storage::Area) -> bool) {
        self.client.storage().with_area(&self.page_url.origin().serialize(), f);
    }
    fn has_session_storage(&self) -> bool {
        true
    }
    fn with_session_area(&self, key: &str, f: &mut dyn FnMut(&mut bb_webapi::storage::Area) -> bool) {
        self.client.session_storage().with_area(key, f);
    }
    fn session_areas(&self) -> Vec<(String, bb_webapi::storage::Area)> {
        self.client.session_storage().areas()
    }
    fn cookie(&self) -> String {
        let ctx = self.document_cookie_context();
        self.client.cookies().cookie_header(&self.page_url, &ctx).unwrap_or_default()
    }
    fn set_cookie(&self, cookie: &str) {
        let ctx = self.document_cookie_context();
        self.client.cookies().store(&self.page_url, cookie, &ctx);
    }
    fn background_scripts(&self) -> bool {
        true
    }
    fn poll_fetches(&self) -> Vec<(u64, Result<bb_webapi::net::HttpResponse, String>)> {
        self.done_rx.try_iter().collect()
    }
    fn now_ms(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 1000.0
    }
    fn time_origin_ms(&self) -> f64 {
        self.origin_ms
    }
    fn viewport(&self) -> (f64, f64) {
        self.sync_viewport();
        self.viewport.get()
    }
    fn prefers_dark(&self) -> bool {
        self.layout.borrow().config.prefers_dark
    }
    fn user_agent(&self) -> String {
        self.client.user_agent().to_string()
    }
    fn style_source(&self, doc: &Document) -> Option<bb_webapi::StyleSource> {
        self.sync_viewport();
        let mut ctx = self.layout.try_borrow_mut().ok()?;
        Some(bb_webapi::StyleSource { stylist: ctx.stylist(doc), env: ctx.env() })
    }
    fn wanted_fonts(&self, doc: &Document) -> Option<Vec<u64>> {
        self.sync_viewport();
        let Ok(mut ctx) = self.layout.try_borrow_mut() else { return Some(Vec::new()) };
        Some(bb_layout::fonts::wanted(ctx.ensure(doc).1))
    }
    fn window_made(&self, host: &Rc<bb_webapi::Host>) {
        if let Ok(mut layout) = self.layout.try_borrow_mut() {
            layout.host = Rc::downgrade(host);
        }
    }
    fn base_styles(&self, doc: &Document) -> Option<Rc<StyleMap>> {
        self.sync_viewport();
        Some(self.layout.try_borrow_mut().ok()?.base_styles(doc))
    }
    fn computed_style(&self, doc: &Document, node: NodeId) -> Vec<(String, String)> {
        self.sync_viewport();
        let Ok(mut ctx) = self.layout.try_borrow_mut() else { return Vec::new() };
        let (styles, tree) = ctx.ensure(doc);
        let Some(st) = styles.get(node) else { return Vec::new() };
        let used = bb_layout::used_boxes(tree, node);
        bb_style::computed::css_values(st, used.as_ref())
    }
    fn computed_transform(&self, doc: &Document, node: NodeId) -> Option<String> {
        self.sync_viewport();
        let mut ctx = self.layout.try_borrow_mut().ok()?;
        Some(bb_style::computed_transform(ctx.ensure(doc).0.get(node)?))
    }
    fn computed_pseudo_style(
        &self,
        doc: &Document,
        node: NodeId,
        pseudo: &str,
    ) -> Option<Vec<(String, String)>> {
        use bb_css::selectors::PseudoElement as P;
        let pe = match pseudo {
            "before" => P::Before,
            "after" => P::After,
            "marker" => P::Marker,
            "first-line" => P::FirstLine,
            "first-letter" => P::FirstLetter,
            "selection" => P::Selection,
            "placeholder" => P::Placeholder,
            _ => return None,
        };
        self.sync_viewport();
        let Ok(mut ctx) = self.layout.try_borrow_mut() else { return Some(Vec::new()) };
        Some(
            ctx.pseudo_style(doc, node, pe)
                .map(|st| bb_style::computed::css_values(&st, None))
                .unwrap_or_default(),
        )
    }
    fn box_info(&self, doc: &Document, node: NodeId, scroll: (f64, f64)) -> Option<bb_webapi::BoxInfo> {
        self.sync_viewport();
        let Ok(mut ctx) = self.layout.try_borrow_mut() else { return None };
        if let Some(frames) = crate::frames::frameset_rects(doc, ctx.config.viewport) {
            let (_, r) = frames.into_iter().find(|(n, _)| *n == node)?;
            let [x, y, w, h] = [r.x, r.y, r.w, r.h].map(f64::from);
            return Some(bb_webapi::BoxInfo {
                border: [x, y, w, h],
                plain: [x, y, w, h],
                to_padding: Some(bb_paint::Plane::translate(-x, -y)),
                client: [0.0, 0.0, w, h],
                scroll: (w, h),
                ..Default::default()
            });
        }
        let (_, tree) = ctx.ensure(doc);
        tree.stick((scroll.0 as f32, scroll.1 as f32));
        let b = bb_layout::element_box(tree, doc, node)?;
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
    /// The browser scrolls pages (and frames) only up and down, so they are never wider than
    /// their viewports.
    fn scroll_size(&self, doc: &Document) -> Option<(f64, f64)> {
        self.sync_viewport();
        if doc.body().is_some_and(|b| doc.is_html(b, "frameset")) {
            return None;
        }
        let mut ctx = self.layout.try_borrow_mut().ok()?;
        let (_, tree) = ctx.ensure(doc);
        Some((self.viewport.get().0, bb_layout::document_size(tree).1.into()))
    }
    fn scroll_containers(&self, doc: &Document, node: NodeId) -> Vec<NodeId> {
        self.sync_viewport();
        let Ok(mut ctx) = self.layout.try_borrow_mut() else { return Vec::new() };
        bb_layout::scroll_containers(ctx.ensure(doc).1, node)
    }
    fn element_at(&self, doc: &Document, (x, y): (f64, f64), scroll: (f64, f64)) -> Option<NodeId> {
        self.sync_viewport();
        let Ok(mut ctx) = self.layout.try_borrow_mut() else { return None };
        if let Some(frames) = crate::frames::frameset_rects(doc, ctx.config.viewport) {
            let hit = frames.iter().find(|(_, r)| r.contains(x as f32, y as f32));
            return hit.map(|(n, _)| *n).or_else(|| doc.body());
        }
        let (_, tree) = ctx.ensure(doc);
        tree.scroll = (scroll.0 as f32, scroll.1 as f32);
        tree.stick(tree.scroll);
        let hit = bb_layout::element_at(tree, doc, x as f32, y as f32);
        tree.scroll = (0.0, 0.0);
        hit
    }
}

use bb_dom::NodeId;
use bb_js::Value;
use bb_webapi::class::C;

use crate::interact::{KeyMods, PageKey};
use crate::Page;

/// UI Events KeyboardEvent `key` and `code` values for the keys the page handles.
fn key_names(k: PageKey) -> (&'static str, &'static str) {
    match k {
        PageKey::Tab => ("Tab", "Tab"),
        PageKey::Enter => ("Enter", "Enter"),
        PageKey::Space => (" ", "Space"),
        PageKey::Escape => ("Escape", "Escape"),
        PageKey::Backspace => ("Backspace", "Backspace"),
        PageKey::Delete => ("Delete", "Delete"),
        PageKey::Left => ("ArrowLeft", "ArrowLeft"),
        PageKey::Right => ("ArrowRight", "ArrowRight"),
        PageKey::Up => ("ArrowUp", "ArrowUp"),
        PageKey::Down | PageKey::Open => ("ArrowDown", "ArrowDown"),
        PageKey::Home => ("Home", "Home"),
        PageKey::End => ("End", "End"),
        PageKey::SelectAll => ("a", "KeyA"),
        PageKey::Undo => ("z", "KeyZ"),
        PageKey::Redo => ("y", "KeyY"),
        PageKey::Copy => ("c", "KeyC"),
        PageKey::Cut => ("x", "KeyX"),
    }
}

/// The legacy keyCode of a key (UI Events §7.3).
fn key_code(k: PageKey) -> f64 {
    match k {
        PageKey::Tab => 9.0,
        PageKey::Enter => 13.0,
        PageKey::Space => 32.0,
        PageKey::Escape => 27.0,
        PageKey::Backspace => 8.0,
        PageKey::Delete => 46.0,
        PageKey::Left => 37.0,
        PageKey::Up => 38.0,
        PageKey::Right => 39.0,
        PageKey::Down | PageKey::Open => 40.0,
        PageKey::Home => 36.0,
        PageKey::End => 35.0,
        PageKey::SelectAll => 65.0,
        PageKey::Undo => 90.0,
        PageKey::Redo => 89.0,
        PageKey::Copy => 67.0,
        PageKey::Cut => 88.0,
    }
}

impl Page {
    /// The element a point hits (text hits count as their parent element).
    pub(crate) fn element_at(&self, x: f32, y: f32) -> Option<NodeId> {
        bb_layout::element_at(&self.layout, &self.doc, x, y)
    }

    /// The element key events go to: the focused element, else the body.
    fn key_target(&self) -> Option<NodeId> {
        self.focus.node.or_else(|| self.doc.body()).or_else(|| self.doc.document_element())
    }

    fn key_fields(key: &str, code: &str, key_code: f64, m: KeyMods) -> Vec<(&'static str, Value)> {
        vec![
            ("key", Value::str(key)),
            ("code", Value::str(code)),
            ("keyCode", Value::Number(key_code)),
            ("shiftKey", Value::Bool(m.shift)),
            ("ctrlKey", Value::Bool(m.primary || m.word)),
            ("repeat", Value::Bool(m.repeat)),
        ]
    }

    /// The fields of keypress for a key that makes character `c` (UI Events §7.2.1, §7.3.1).
    fn press_fields(mut fields: Vec<(&'static str, Value)>, c: char) -> Vec<(&'static str, Value)> {
        fields.retain(|(name, _)| *name != "keyCode");
        let code = Value::Number(f64::from(c as u32));
        fields.extend([("charCode", code.clone()), ("keyCode", code)]);
        fields
    }

    /// keydown for `k` (UI Events §5.6), and keypress if it makes a character: false if the page
    /// canceled what the key does.
    pub fn script_key_down(&mut self, k: PageKey, m: KeyMods) -> bool {
        self.input_modality(true);
        if let Some(i) = self.focus.frame {
            return self.in_frame(i, |p| p.script_key_down(k, m));
        }
        if self.script.is_none() {
            return true;
        }
        let target = self.key_target();
        let (key, code) = key_names(k);
        let fields = Self::key_fields(key, code, key_code(k), m);
        let mut proceed = true;
        self.with_window(|w| {
            proceed = w.dispatch_ui(C::KeyboardEvent, "keydown", target, true, true, &fields)
        });
        // (Not for shortcuts. A page that cancels Space's still gets the click of it, as in other
        // browsers.)
        let character = match k {
            PageKey::Enter => '\r',
            PageKey::Space => ' ',
            _ => return proceed,
        };
        if proceed && !m.primary {
            let target = self.key_target();
            let fields = Self::press_fields(fields, character);
            self.with_window(|w| {
                let go = w.dispatch_ui(C::KeyboardEvent, "keypress", target, true, true, &fields);
                proceed = go || k == PageKey::Space;
            });
        }
        proceed
    }

    /// keyup for `k`: false if the page canceled what that does (`key_up`).
    pub fn script_key_up(&mut self, k: PageKey, m: KeyMods) -> bool {
        if let Some(i) = self.focus.frame {
            return self.in_frame(i, |p| p.script_key_up(k, m));
        }
        if self.script.is_none() {
            return true;
        }
        let target = self.key_target();
        let (key, code) = key_names(k);
        let fields = Self::key_fields(key, code, key_code(k), m);
        let mut proceed = true;
        self.with_window(|w| {
            proceed = w.dispatch_ui(C::KeyboardEvent, "keyup", target, true, true, &fields);
        });
        proceed
    }

    /// keydown and keypress for typed text: false if the page canceled them.
    pub fn script_text_key(&mut self, text: &str) -> bool {
        self.input_modality(true);
        if let Some(i) = self.focus.frame {
            return self.in_frame(i, |p| p.script_text_key(text));
        }
        if self.script.is_none() {
            return true;
        }
        let target = self.key_target();
        let code = text.chars().next().map_or(0.0, |c| c.to_ascii_uppercase() as u32 as f64);
        let fields = Self::key_fields(text, "", code, KeyMods::default());
        let press = Self::press_fields(fields.clone(), text.chars().next().unwrap_or_default());
        let mut proceed = true;
        self.with_window(|w| {
            proceed = w.dispatch_ui(C::KeyboardEvent, "keydown", target, true, true, &fields)
                && w.dispatch_ui(C::KeyboardEvent, "keypress", target, true, true, &press);
            w.dispatch_ui(C::KeyboardEvent, "keyup", target, true, true, &fields);
        });
        proceed
    }

    /// `input` at the focused control after its value changed (HTML §4.10.5.5).
    pub fn script_input(&mut self) {
        if let Some(i) = self.focus.frame {
            self.in_frame(i, |p| p.script_input());
            return;
        }
        if self.script.is_none() {
            return;
        }
        let Some(target) = self.focus.node else { return };
        self.with_window(|w| {
            w.dispatch_ui(C::Event, "input", Some(target), true, false, &[]);
        });
    }

    /// `input` then `change` at a control whose checkedness or selection the user changed
    /// (HTML §4.10.5.5 "input activation behavior", §4.10.7 select).
    pub(crate) fn script_changed(&mut self, n: NodeId) {
        if self.script.is_none() {
            return;
        }
        self.with_window(|w| {
            w.dispatch_ui(C::Event, "input", Some(n), true, false, &[]);
            w.dispatch_ui(C::Event, "change", Some(n), true, false, &[]);
        });
    }

    /// A simple bubbling event at `n` from the browser; false if a listener canceled it.
    pub(crate) fn script_event(&mut self, ty: &str, n: NodeId, cancelable: bool) -> bool {
        if self.script.is_none() {
            return true;
        }
        let mut proceed = true;
        self.with_window(|w| proceed = w.dispatch_ui(C::Event, ty, Some(n), true, cancelable, &[]));
        proceed
    }

    /// A submission a script asked for (`form.submit()`, `requestSubmit()`), taken.
    pub fn take_script_submission(&mut self) -> Option<crate::forms::FormSubmission> {
        self.script_submission.take()
    }
}
