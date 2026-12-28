//! Per-tab worker threads. Each tab owns its `Page` (pages are not `Send`)
//! on a dedicated thread; the UI thread talks to it with messages and never
//! blocks on network, parsing or layout.

use bb_engine::{
    FocusKind, Hears, KeyMods, Landing, Mouse, NavRequest, Outcome, Page, PageConfig, PageKey, PostBody,
    SelectPopup, Wheel,
};
use bb_net::Client;
use bb_url::Url;
use crossbeam_channel::{Receiver, Sender};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub enum TabCmd {
    Navigate(Box<NavRequest>),
    Render {
        viewport: (f32, f32),
        scale: f32,
        scroll_y: f32,
        /// The number of the last `TabEvent::ScrollTo` that `scroll_y` comes after.
        scroll_seq: u64,
        dark: bool,
    },
    /// The mouse is at this page point. Without `over` it has left the page, or is outside of it
    /// with a button that was pressed there.
    Hover {
        x: f32,
        y: f32,
        over: bool,
        mouse: Mouse,
    },
    /// A button is pressed at a page point; `Release` follows. (The secondary one asks for the
    /// context menu: `ContextMenu` tells.)
    Press {
        x: f32,
        y: f32,
        mouse: Mouse,
    },
    /// The button is let go of. That can be a click with `click`: of the primary one, or of the
    /// middle one, which opens links in a new tab, as `new_tab` says of the primary one (Ctrl/Cmd).
    Release {
        x: f32,
        y: f32,
        mouse: Mouse,
        click: bool,
        new_tab: bool,
    },
    /// Find in page: `step` 0 = new query (first match at/after `from_y`), ±1 = next/previous.
    Find {
        query: String,
        step: i8,
        from_y: f32,
    },
    FindClose,
    /// Traverse the page's own session history by a delta (Back/Forward between its
    /// entries).
    Traverse(i64),
    /// Back/Forward between history entries of the same document: bring the frames to this
    /// snapshot (only frames whose URL differs are reloaded).
    RestoreFrames(FrameState),
    /// Scroll what is at a page point, or the page (`WheelUnconsumed` tells).
    ScrollAt {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
    },
    /// The wheel over a page point: the page hears of it, and unless it cancels that, what is
    /// there scrolls as for `ScrollAt`, if that is still to be done (`scrolls`).
    Wheel {
        x: f32,
        y: f32,
        wheel: Wheel,
        scrolls: bool,
    },
    /// A key for the focused element in the page.
    Key {
        key: PageKey,
        mods: KeyMods,
    },
    /// It is let go of.
    KeyUp {
        key: PageKey,
        mods: KeyMods,
    },
    /// Typed or pasted text for the focused text control.
    Text(String),
    /// The user picked an option in a `<select>` drop-down.
    ChooseOption {
        frame_path: Vec<usize>,
        select: bb_dom::NodeId,
        index: usize,
    },
    /// Whether the page area has keyboard focus (false while the URL bar or find bar has it).
    WindowFocus(bool),
    Shutdown,
}

/// A rendered viewport (premultiplied RGBA8, device pixels).
#[derive(Debug, Clone)]
pub struct Frame {
    pub pixels: Arc<Vec<u8>>,
    pub w: u32,
    pub h: u32,
    pub scroll_y: f32,
    /// Some of the page doesn't scroll with it.
    pub fixed: bool,
    pub content_height: f32,
    /// How many child frames there are.
    pub frames: usize,
    /// Where child frames and elements that scroll are, in page coordinates (wheel events over
    /// them go to the tab).
    pub scrollers: Vec<bb_paint::Rect>,
    /// For internal pages (about:, error pages): rects of elements with an `id`, in page
    /// coordinates, so the GUI tests can find the page's buttons. Empty for web pages.
    pub targets: Vec<(String, [f32; 4])>,
}

/// Where a clicked link should open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkOpen {
    Current,
    /// In the same tab, in place of its current session history entry.
    Replace,
    BackgroundTab,
    ForegroundTab,
}

/// The URL of every child frame: (path of frame indices, URL); see `Page::frame_urls`.
pub type FrameState = Vec<(Vec<usize>, Url)>;

/// A session history entry: the top-level document and its frames' URLs.
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryEntry {
    pub url: Url,
    /// Empty until the document has loaded (then its initial frames are recorded).
    pub frames: FrameState,
    /// The form data a POST navigation sent (Back/Forward/Reload send it again).
    pub post: Option<PostBody>,
    /// The page made this entry from the one before it (`pushState()`, a fragment
    /// navigation): moving between them is a traversal within the page's document.
    pub in_page: bool,
    /// The number of the load whose document it shows, or last showed.
    pub document: u64,
    /// See `NavRequest::sandbox`.
    pub sandbox: u32,
    /// Where the page was scrolled when it went on to another entry.
    pub scroll_y: f32,
    /// The page restores its position itself (`history.scrollRestoration`).
    pub manual_scroll: bool,
}

/// Numbers that are never given twice: of loads, and of `TabEvent::ScrollTo`s.
pub fn next_number() -> u64 {
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    LAST.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

impl HistoryEntry {
    pub fn new(url: Url) -> Self {
        HistoryEntry {
            url,
            frames: Vec::new(),
            post: None,
            in_page: false,
            document: next_number(),
            sandbox: 0,
            scroll_y: 0.0,
            manual_scroll: false,
        }
    }

    /// The entry of navigation `req`.
    pub fn of(req: &NavRequest) -> Self {
        HistoryEntry { post: req.post.clone(), sandbox: req.sandbox, ..HistoryEntry::new(req.url.clone()) }
    }

    /// The request that loads it again, scrolled to where it was.
    pub fn request(&self) -> NavRequest {
        let landing = if self.manual_scroll { Landing::Stay } else { Landing::Restore(self.scroll_y) };
        NavRequest {
            post: self.post.clone(),
            sandbox: self.sandbox,
            landing,
            ..NavRequest::get(self.url.clone())
        }
    }
}

#[derive(Debug, Clone)]
pub enum TabEvent {
    Started,
    Loaded {
        url: Url,
        title: String,
        content_height: f32,
        secure: bool,
        frame_titles: Vec<String>,
        /// The frames' URLs now (for the session history entry).
        frames: FrameState,
    },
    /// A link navigated a frame: a new session history entry with these frame URLs.
    FrameNavigated {
        frames: FrameState,
    },
    /// The page's scripts changed its session history: its URL is now `url`, in a new entry
    /// (`push`) or the current one.
    HistoryChanged {
        url: Url,
        push: bool,
    },
    /// The page has scrolled itself (a script, a fragment, a session history entry): it is `y`
    /// down now, and what `TabCmd::Render` says counts again once it has seen `seq`.
    ScrollTo {
        y: f32,
        seq: u64,
    },
    /// Whether the page's session history entry is to get its scroll position back.
    ScrollRestoration(bool),
    Favicon(bb_paint::ImageData),
    Frame(Frame),
    Hover {
        link: Option<String>,
        image: Option<String>,
        pointer: bool,
    },
    Clicked {
        link: Option<NavRequest>,
        open: LinkOpen,
    },
    /// The focused element in the page changed: its kind (none = nothing focused) and its rect
    /// in page coordinates (to scroll it into view).
    Focus {
        kind: Option<FocusKind>,
        rect: Option<bb_paint::Rect>,
    },
    /// Show a `<select>` drop-down.
    Popup(SelectPopup),
    /// A submission was blocked: show `message` at the invalid control (`rect`, page
    /// coordinates).
    Validation {
        rect: bb_paint::Rect,
        message: String,
    },
    /// Put this text on the clipboard (copy/cut in a text control).
    Copy(String),
    /// Tab moved focus out of the page (past its last or first element).
    FocusExit,
    FindResult {
        total: usize,
        active: Option<usize>,
        rect: Option<bb_paint::Rect>,
    },
    /// Who listens to the wheel in the page: whether the UI may scroll without asking it.
    HearsWheel(Hears),
    /// Whether listeners in the page may keep the context menu from it: `ContextMenu` then tells
    /// whether to show it after a press.
    HearsMenu(bool),
    ContextMenu,
    /// Nothing in the page could scroll (that far); the page itself should.
    WheelUnconsumed {
        dy: f32,
    },
    /// An internal page asked the browser to go back (or home when there's no history).
    GoBack,
}

pub type Notify = Box<dyn Fn(u64, TabEvent) + Send>;

fn loaded_event(p: &Page) -> TabEvent {
    loaded_event_at(p, &p.url)
}

fn loaded_event_at(p: &Page, url: &Url) -> TabEvent {
    TabEvent::Loaded {
        url: url.clone(),
        title: p.title.clone(),
        content_height: p.content_height(),
        secure: p.secure,
        frame_titles: p.frames.iter().map(|f| f.page.title.clone()).collect(),
        frames: p.frame_urls(),
    }
}

/// Scheme of the links internal pages use to ask the browser to do something. They are never
/// fetched; see `browser_action`.
pub const BB_ACTION: &str = "bb-action";

/// Run a `bb-action:` link clicked in the current top-level page.
///   - `bb-action:go-back` — go back, or home when there's no history.
///   - `bb-action:accept-certificate?token=…` — on a certificate error page, trust that exact
///     certificate for this session and load the page again. The token must be this session's
///     secret (`bb_engine::session_token`), which only our error pages contain, and the page
///     must itself be the error page for the certificate being accepted.
fn browser_action(id: u64, p: &Page, client: &Client, url: &Url, notify: &Notify) {
    match url.pathname().as_str() {
        "go-back" => notify(id, TabEvent::GoBack),
        "accept-certificate" => {
            let token = url
                .query()
                .unwrap_or_default()
                .split('&')
                .find_map(|kv| kv.strip_prefix("token="))
                .unwrap_or_default()
                .to_string();
            if token != bb_engine::session_token() {
                log::warn!("tab {id}: ignoring certificate exception request without a valid token");
                return;
            }
            let Some(problem) = p.error.as_ref().and_then(|e| e.certificate.as_deref()) else {
                log::warn!(
                    "tab {id}: ignoring certificate exception request outside a certificate error page"
                );
                return;
            };
            client.add_certificate_exception(problem);
            log::warn!("user accepted the certificate for {} ({})", problem.host, problem.code);
            notify(id, TabEvent::Clicked { link: Some(p.url.clone().into()), open: LinkOpen::Current });
        }
        other => log::warn!("tab {id}: unknown browser action {other:?}"),
    }
}

pub fn spawn(id: u64, client: Arc<Client>, notify: Notify) -> Sender<TabCmd> {
    let (tx, rx) = crossbeam_channel::unbounded();
    std::thread::Builder::new()
        .name(format!("tab-{id}"))
        .spawn(move || worker(id, client, rx, notify))
        .expect("spawn tab thread");
    tx
}

fn under_test() -> bool {
    static T: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *T.get_or_init(|| std::env::var_os("BB_TEST_STATE").is_some())
}

fn worker(id: u64, client: Arc<Client>, rx: Receiver<TabCmd>, notify: Notify) {
    // The tab's pages share its session storage.
    let client = client.for_tab();
    // Page workers wake this loop through their own channel (so it never keeps the command
    // channel alive).
    let (wake_tx, wake_rx) = crossbeam_channel::unbounded::<()>();
    bb_engine::script::set_script_waker(Some(Arc::new(move || {
        let _ = wake_tx.send(());
    })));
    let mut page: Option<Page> = None;
    let mut last_render: Option<(f32, f32, f32, bool)> = None;
    let mut window_focus = true;
    let render =
        |page: &mut Page, viewport: (f32, f32), scale: f32, scroll_y: f32, dark: bool| -> Option<Frame> {
            page.set_dark(dark);
            page.set_viewport(viewport.0, viewport.1);
            let (w, h) = ((viewport.0 * scale).round() as u32, (viewport.1 * scale).round() as u32);
            if w == 0 || h == 0 {
                return None;
            }
            let max_scroll = (page.content_height() - viewport.1).max(0.0);
            let sy = scroll_y.clamp(0.0, max_scroll);
            page.set_scroll_offset(0.0, sy);
            let c = page.render(sy, scale, w, h);
            // Element rects for the GUI tests: internal pages always, every page under test.
            let internal = page.error.is_some() || page.url.scheme() == "about";
            let targets = if internal || under_test() { page.element_rects_by_id() } else { Vec::new() };
            let content_height = page.content_height();
            let scrollers = page.wheel_rects();
            Some(Frame {
                pixels: Arc::new(c.pixels),
                w,
                h,
                scroll_y: sy,
                fixed: page.has_fixed(),
                content_height,
                frames: page.frames.len(),
                scrollers,
                targets,
            })
        };
    let (mut hears_wheel, mut hears_menu) = (Hears::Nobody, false);
    loop {
        let hears = page.as_ref().map_or(Hears::Nobody, |p| p.hears_wheel());
        if hears != hears_wheel {
            hears_wheel = hears;
            notify(id, TabEvent::HearsWheel(hears));
        }
        let hears = page.as_ref().is_some_and(|p| p.hears_mouse().menu);
        if hears != hears_menu {
            hears_menu = hears;
            notify(id, TabEvent::HearsMenu(hears));
        }
        // Wait for a command, or until the page's scripts are due (timers, animation frames).
        let wakeup = page.as_ref().and_then(|p| match p.has_script_requests() {
            true => Some(std::time::Duration::ZERO),
            false => p.script_wakeup(),
        });
        // A long wait when nothing is due: a worker's message wakes it earlier.
        let mut wait = wakeup.unwrap_or(std::time::Duration::from_secs(3600));
        // What is under the mouse now is looked at once the page rests for a moment.
        if page.as_ref().is_some_and(|p| p.pointer_is_stale()) {
            wait = wait.min(std::time::Duration::from_millis(80));
        }
        let got = crossbeam_channel::select! {
            recv(rx) -> c => Some(c),
            recv(wake_rx) -> _ => None,
            default(wait) => None,
        };
        let cmd = match got {
            Some(Ok(c)) => c,
            Some(Err(_)) => break,
            None => {
                while wake_rx.try_recv().is_ok() {}
                if let Some(p) = page.as_mut() {
                    refresh_pointer(id, &notify, p, &last_render, &render);
                    run_page_scripts(id, &notify, p, &last_render, &render);
                }
                continue;
            }
        };
        // Coalesce queued render requests: only the newest matters.
        let mut cmd = cmd;
        if matches!(cmd, TabCmd::Render { .. } | TabCmd::Hover { .. }) {
            while let Ok(next) = rx.try_recv() {
                let same = std::mem::discriminant(&next) == std::mem::discriminant(&cmd);
                if same {
                    cmd = next;
                } else {
                    // Process the pending one first, then the other.
                    handle(
                        id,
                        &client,
                        &notify,
                        &mut page,
                        &mut last_render,
                        &mut window_focus,
                        cmd,
                        &render,
                    );
                    cmd = next;
                }
            }
        }
        if matches!(cmd, TabCmd::Shutdown) {
            break;
        }
        handle(id, &client, &notify, &mut page, &mut last_render, &mut window_focus, cmd, &render);
    }
}

type RenderFn<'a> = &'a dyn Fn(&mut Page, (f32, f32), f32, f32, bool) -> Option<Frame>;

/// After the page's listeners ran: repaint if they changed the page; follow a navigation
/// they asked for.
fn after_script_event(
    id: u64,
    notify: &Notify,
    p: &mut Page,
    last_render: &Option<(f32, f32, f32, bool)>,
    render: RenderFn,
) {
    // Before what scrolls the page: its current entry keeps the position it had.
    for (url, push) in p.take_script_history() {
        notify(id, TabEvent::HistoryChanged { url, push });
    }
    sync_scroll(id, notify, p);
    notify(id, TabEvent::ScrollRestoration(p.restores_scroll()));
    let focus = p.focused();
    notify(id, TabEvent::Focus { kind: focus.map(|f| f.0), rect: p.focus_scroll.take() });
    if std::mem::take(&mut p.script_title_changed) {
        notify(id, loaded_event(p));
    }
    if std::mem::take(&mut p.script_repaint) {
        rerender(id, notify, p, last_render, render);
    }
    for u in p.take_script_popups() {
        notify(id, TabEvent::Clicked { link: Some(u), open: LinkOpen::ForegroundTab });
    }
    // A javascript: URL made a new document for the tab.
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p.take_script_document())) {
        Ok(Some(new)) => {
            let pointer = p.pointer();
            *p = new;
            p.take_pointer(pointer);
            notify(id, loaded_event(p));
            rerender(id, notify, p, last_render, render);
            notify(id, TabEvent::Focus { kind: p.focused().map(|f| f.0), rect: p.focus_scroll.take() });
        }
        Ok(None) => {}
        Err(_) => log::error!("tab {id}: showing a javascript: URL's document panicked"),
    }
    if let Some((u, replace)) = p.take_script_navigation() {
        let open = if replace { LinkOpen::Replace } else { LinkOpen::Current };
        let link = NavRequest { sandbox: p.config.sandbox, ..NavRequest::get(u) };
        notify(id, TabEvent::Clicked { link: Some(link), open });
    } else if let Some(s) = p.take_script_submission() {
        // A script's form.submit(): the whole tab navigates (its target isn't followed yet).
        let link = NavRequest { sandbox: p.config.sandbox, ..s.request };
        let open = if s.replace { LinkOpen::Replace } else { LinkOpen::Current };
        notify(id, TabEvent::Clicked { link: Some(link), open });
    }
}

/// See what is under the mouse now, if the page has changed or scrolled since that was looked at.
fn refresh_pointer(
    id: u64,
    notify: &Notify,
    p: &mut Page,
    last_render: &Option<(f32, f32, f32, bool)>,
    render: RenderFn,
) {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p.refresh_pointer())) {
        Ok(Some((at, changed))) => {
            tell_hover(id, notify, p, at);
            if changed {
                rerender(id, notify, p, last_render, render);
            }
        }
        Ok(None) => {}
        Err(_) => log::error!("tab {id}: looking at what is under the mouse panicked"),
    }
}

/// Tell the UI what the mouse is over.
fn tell_hover(id: u64, notify: &Notify, p: &Page, (x, y): (f32, f32)) {
    let link = p.link_at(x, y).map(|u| u.href());
    let image = p.image_at(x, y).map(|u| u.href());
    let pointer = link.is_some() || matches!(p.cursor_at(x, y), Some(bb_style::Cursor::Pointer));
    notify(id, TabEvent::Hover { link, image, pointer });
}

/// Run the page's due script tasks; repaint if they changed it, and follow a navigation
/// they asked for.
fn run_page_scripts(
    id: u64,
    notify: &Notify,
    p: &mut Page,
    last_render: &Option<(f32, f32, f32, bool)>,
    render: RenderFn,
) {
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p.run_scripts()));
    if r.is_err() {
        log::error!("tab {id}: a page script task panicked; scripts stopped");
        p.script = None;
        return;
    }
    after_script_event(id, notify, p, last_render, render);
}

thread_local! {
    /// The number of the last `TabEvent::ScrollTo` of this tab.
    static SCROLL_SEQ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Tell the UI where the page scrolled itself to, if it did.
fn sync_scroll(id: u64, notify: &Notify, p: &mut Page) {
    if let Some(y) = p.take_scroll() {
        tell_scroll(id, notify, y);
    }
}

fn tell_scroll(id: u64, notify: &Notify, y: f32) {
    let seq = next_number();
    SCROLL_SEQ.set(seq);
    notify(id, TabEvent::ScrollTo { y, seq });
}

/// Send a fresh frame for the current viewport.
fn rerender(
    id: u64,
    notify: &Notify,
    p: &mut Page,
    last_render: &Option<(f32, f32, f32, bool)>,
    render: RenderFn,
) {
    sync_scroll(id, notify, p);
    if let Some((vw, vh, scale, dark)) = *last_render {
        let y = p.scroll_y();
        if let Some(f) = render(p, (vw, vh), scale, y, dark) {
            notify(id, TabEvent::Frame(f));
        }
    }
}

/// Report an interaction's results: navigation (form submission, Enter on a link), a select
/// drop-down, clipboard text, focus changes, and a new frame.
#[allow(clippy::too_many_arguments)]
fn apply_outcome(
    id: u64,
    client: &Client,
    notify: &Notify,
    p: &mut Page,
    last_render: &Option<(f32, f32, f32, bool)>,
    render: RenderFn,
    out: Outcome,
    focus_before: Option<(FocusKind, bb_paint::Rect)>,
) {
    if let Some(text) = out.copied {
        notify(id, TabEvent::Copy(text));
    }
    let focus_now = p.focused();
    if focus_now != focus_before {
        notify(id, TabEvent::Focus { kind: focus_now.map(|f| f.0), rect: p.focus_scroll.take() });
    }
    if let Some((rect, message)) = p.validation_report.take() {
        notify(id, TabEvent::Validation { rect, message });
    }
    if out.repaint {
        rerender(id, notify, p, last_render, render);
    }
    if out.focus_exit.is_some() {
        notify(id, TabEvent::FocusExit);
    }
    if let Some(popup) = out.popup {
        notify(id, TabEvent::Popup(popup));
    }
    let hit = out
        .submit
        .map(|(s, path)| bb_engine::LinkHit {
            url: s.request.url,
            target: s.target,
            frame_path: path,
            post: s.request.post,
            source: s.source,
        })
        .or(out.follow);
    if let Some(hit) = hit {
        follow(id, client, notify, p, last_render, render, hit);
    }
}

/// Follow a link or form submission: the tab, a new tab, or a frame.
fn follow(
    id: u64,
    client: &Client,
    notify: &Notify,
    p: &mut Page,
    last_render: &Option<(f32, f32, f32, bool)>,
    render: RenderFn,
    hit: bb_engine::LinkHit,
) {
    // Frame targets are resolved here; only top-level navigations go to the UI. (A javascript:
    // URL loads nothing, and what its script does is handled like any script's work.)
    let script = bb_engine::runs_script(&hit.url);
    let frame_target = !script && (!hit.frame_path.is_empty() || !hit.target.is_empty());
    if frame_target {
        notify(id, TabEvent::Started);
    }
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p.follow_link(client, hit)));
    match r {
        Ok(bb_engine::LinkDisposition::Top(u)) => {
            notify(id, TabEvent::Clicked { link: Some(u), open: LinkOpen::Current })
        }
        Ok(bb_engine::LinkDisposition::NewTab(u)) => {
            notify(id, TabEvent::Clicked { link: Some(u), open: LinkOpen::ForegroundTab })
        }
        // A frame navigation is a new session history entry.
        Ok(bb_engine::LinkDisposition::Frame) => {
            notify(id, TabEvent::FrameNavigated { frames: p.frame_urls() })
        }
        Ok(bb_engine::LinkDisposition::Script) => after_script_event(id, notify, p, last_render, render),
        Ok(bb_engine::LinkDisposition::Blocked) => {}
        Err(_) => log::error!("tab {id}: frame navigation panicked"),
    }
    if frame_target {
        notify(id, loaded_event(p));
        rerender(id, notify, p, last_render, render);
    }
}

#[allow(clippy::too_many_arguments)]
fn handle(
    id: u64,
    client: &Client,
    notify: &Notify,
    page: &mut Option<Page>,
    last_render: &mut Option<(f32, f32, f32, bool)>,
    window_focus: &mut bool,
    cmd: TabCmd,
    render: RenderFn,
) {
    match cmd {
        TabCmd::Navigate(req) => {
            notify(id, TabEvent::Started);
            let url = req.url.clone();
            let (vw, vh, scale, dark) = last_render.unwrap_or((1280.0, 720.0, 1.0, false));
            let sandbox = req.sandbox;
            let cfg = PageConfig { viewport: (vw, vh), prefers_dark: dark, sandbox, ..Default::default() };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                Page::load_request(client, &req, cfg)
            }));
            let mut p = match result {
                Ok(p) => p,
                Err(_) => {
                    let html = bb_engine::snag_page_html(&url.href(), "internal error while loading");
                    Page::from_html(client, &html, &url, cfg, 0, false)
                }
            };
            p.set_window_focus(*window_focus);
            p.take_pointer(page.as_ref().and_then(|old| old.pointer()));
            // (Where its scripts went from there while it loaded follows with their other changes.)
            notify(id, loaded_event_at(&p, &p.loaded_url));
            // Where it has landed, or its beginning.
            p.take_scroll();
            tell_scroll(id, notify, p.scroll_y());
            notify(id, TabEvent::ScrollRestoration(p.restores_scroll()));
            *last_render = Some((vw, vh, scale, dark));
            rerender(id, notify, &mut p, last_render, render);
            notify(id, TabEvent::Focus { kind: p.focused().map(|f| f.0), rect: p.focus_scroll.take() });
            let icon = p.favicon_request();
            *page = Some(p);
            if let Some(req) = icon {
                if let Some(img) = fetch_favicon(client, req) {
                    notify(id, TabEvent::Favicon(img));
                }
            }
        }
        TabCmd::Render { viewport, scale, scroll_y, scroll_seq, dark } => {
            *last_render = Some((viewport.0, viewport.1, scale, dark));
            if let Some(p) = page.as_mut() {
                // (The UI may not have heard yet that the page scrolled itself.)
                sync_scroll(id, notify, p);
                let scroll_y = if scroll_seq == SCROLL_SEQ.get() { scroll_y } else { p.scroll_y() };
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    render(p, viewport, scale, scroll_y, dark)
                }));
                match r {
                    Ok(Some(f)) => notify(id, TabEvent::Frame(f)),
                    Ok(None) => {}
                    Err(_) => log::error!("tab {id}: render panicked"),
                }
            }
        }
        TabCmd::Hover { x, y, over, mouse } => {
            let Some(p) = page.as_mut() else { return };
            let changed = p.mouse_moved(Some((x, y)), over, &mouse);
            p.script_repaint |= changed;
            if over {
                tell_hover(id, notify, p, (x, y));
            }
            if p.hears_mouse().any {
                after_script_event(id, notify, p, last_render, render);
            } else if std::mem::take(&mut p.script_repaint) {
                rerender(id, notify, p, last_render, render);
            }
        }
        TabCmd::Press { x, y, mouse } => {
            let Some(p) = page.as_mut() else { return };
            let menu = p.press(x, y, &mouse);
            after_script_event(id, notify, p, last_render, render);
            if menu {
                notify(id, TabEvent::ContextMenu);
            }
        }
        TabCmd::Release { x, y, mouse, click, new_tab } => {
            let Some(p) = page.as_mut() else { return };
            // The page's mouse and click listeners first; a canceled click has no default action.
            let proceed = p.release(x, y, &mouse, click);
            after_script_event(id, notify, p, last_render, render);
            let new_tab = new_tab || mouse.button == 1;
            if !proceed || mouse.button > 1 {
                notify(id, TabEvent::Clicked { link: None, open: LinkOpen::Current });
                return;
            }
            // What the page leaves to the browser: a link to follow, a form to submit, a drop-down
            // list, and with scripts off all that the click does.
            let before = p.focused();
            let mut out = if mouse.button == 1 {
                Outcome { follow: p.link_hit_at(x, y), ..Outcome::default() }
            } else {
                p.activate_at(x, y)
            };
            let Some(hit) = out.follow.take() else {
                let elsewhere =
                    |s: &bb_engine::FormSubmission| new_tab && !bb_engine::runs_script(&s.request.url);
                let link = out.submit.take_if(|(s, _)| elsewhere(s)).map(|(s, _)| s.request);
                let open = if link.is_some() { LinkOpen::BackgroundTab } else { LinkOpen::Current };
                apply_outcome(id, client, notify, p, last_render, render, out, before);
                notify(id, TabEvent::Clicked { link, open });
                return;
            };
            if hit.url.scheme() == BB_ACTION {
                // Only a top-level internal page's own links, opened in place, are actions.
                if !new_tab && hit.frame_path.is_empty() {
                    browser_action(id, p, client, &hit.url, notify);
                }
                return;
            }
            if new_tab {
                if bb_engine::runs_script(&hit.url) {
                    return; // Its script has no page to run in there.
                }
                notify(id, TabEvent::Clicked { link: Some(hit.url.into()), open: LinkOpen::BackgroundTab });
                return;
            }
            follow(id, client, notify, p, last_render, render, hit);
        }
        TabCmd::Key { key, mods } => {
            let Some(p) = page.as_mut() else { return };
            let before = p.focused();
            if p.script_key_down(key, mods) {
                let out = p.key_down(key, mods);
                let changed = out.repaint;
                apply_outcome(id, client, notify, p, last_render, render, out, before);
                if changed && matches!(key, PageKey::Backspace | PageKey::Delete | PageKey::Cut) {
                    p.script_input();
                }
            }
            after_script_event(id, notify, p, last_render, render);
        }
        TabCmd::KeyUp { key, mods } => {
            let Some(p) = page.as_mut() else { return };
            let before = p.focused();
            let go = p.script_key_up(key, mods);
            let out = p.key_up(key, mods, go);
            apply_outcome(id, client, notify, p, last_render, render, out, before);
            after_script_event(id, notify, p, last_render, render);
        }
        TabCmd::Text(text) => {
            let Some(p) = page.as_mut() else { return };
            let before = p.focused();
            if p.script_text_key(&text) {
                let out = p.insert_text(&text);
                let changed = out.repaint;
                apply_outcome(id, client, notify, p, last_render, render, out, before);
                if changed {
                    p.script_input();
                }
            }
            after_script_event(id, notify, p, last_render, render);
        }
        TabCmd::ChooseOption { frame_path, select, index } => {
            let Some(p) = page.as_mut() else { return };
            if p.choose_option(&frame_path, select, index) {
                rerender(id, notify, p, last_render, render);
            }
        }
        TabCmd::WindowFocus(on) => {
            *window_focus = on;
            let Some(p) = page.as_mut() else { return };
            if p.set_window_focus(on) {
                rerender(id, notify, p, last_render, render);
            }
        }
        TabCmd::Find { query, step, from_y } => {
            let Some(p) = page.as_mut() else { return };
            let (total, active) = if step == 0 || p.find_query != query {
                p.find(&query, from_y)
            } else {
                p.find_step(step > 0)
            };
            let rect = p.find_active_rect();
            rerender(id, notify, p, last_render, render);
            notify(id, TabEvent::FindResult { total, active, rect });
        }
        TabCmd::RestoreFrames(state) => {
            let Some(p) = page.as_mut() else { return };
            notify(id, TabEvent::Started);
            let r =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p.restore_frames(client, &state)));
            if r.is_err() {
                log::error!("tab {id}: restoring frames panicked");
            }
            notify(id, loaded_event(p));
            rerender(id, notify, p, last_render, render);
        }
        TabCmd::Traverse(delta) => {
            let Some(p) = page.as_mut() else { return };
            p.traverse_history(delta);
            run_page_scripts(id, notify, p, last_render, render);
        }
        TabCmd::FindClose => {
            let Some(p) = page.as_mut() else { return };
            p.find_clear();
            rerender(id, notify, p, last_render, render);
        }
        TabCmd::ScrollAt { x, y, dx, dy } => {
            let Some(p) = page.as_mut() else { return };
            let left = p.scroll_at(x, y, dx, dy);
            if left != (dx, dy) {
                rerender(id, notify, p, last_render, render);
            }
            if left.1 != 0.0 {
                notify(id, TabEvent::WheelUnconsumed { dy: left.1 });
            }
        }
        TabCmd::Wheel { x, y, wheel, scrolls } => {
            let Some(p) = page.as_mut() else { return };
            let whole = (wheel.delta.0 as f32, wheel.delta.1 as f32);
            let left = p.wheel(x, y, &wheel, scrolls);
            if scrolls && left != whole {
                p.script_repaint = true;
            }
            after_script_event(id, notify, p, last_render, render);
            if left.1 != 0.0 {
                notify(id, TabEvent::WheelUnconsumed { dy: left.1 });
            }
        }
        TabCmd::Shutdown => {}
    }
}

fn fetch_favicon(client: &Client, req: bb_net::Request) -> Option<bb_paint::ImageData> {
    let resp = client.fetch(req).ok().filter(|r| r.ok())?;
    let img = bb_image::decode(&resp.body).ok()?;
    Some(bb_paint::ImageData { width: img.width, height: img.height, pixels: img.frames[0].pixels.clone() })
}
