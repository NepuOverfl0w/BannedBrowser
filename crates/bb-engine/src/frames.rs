//! Frames: `<frameset>`/`<frame>` (HTML §15.6) and `<iframe>` (HTML §4.8.5).
//!
//! Each frame owns a nested [`Page`]. Layout and paint of the parent emit an
//! [`Item::SubDocument`] where the frame goes; [`Page::render_into`] draws the
//! child page there. Link targets follow HTML §7.3.1.7 "the rules for choosing
//! a navigable".

use crate::policy::Framed;
use crate::{fetch_document, Page, PageConfig};
use bb_dom::{Document, NodeId};
use bb_net::Client;
use bb_paint::{Color, DisplayList, Item, Plane, Rect};
use bb_url::Url;
use bb_webapi::frames::FrameOrigin;
use bb_webapi::sandbox;
use std::rc::Rc;

/// Frames nest at most this deep (guards against self-framing pages).
pub const MAX_FRAME_DEPTH: u8 = 4;
/// At most this many child frames per document.
pub const MAX_FRAMES: usize = 32;

/// A child browsing context.
pub struct ChildFrame {
    /// The `<frame>` / `<iframe>` element in the parent document.
    pub node: NodeId,
    /// The `name` attribute (target for links).
    pub name: String,
    /// Content rect in the parent's page coordinates (CSS px), or on `plane`.
    pub rect: Rect,
    /// Where what it is on is seen in the parent's page, if that is transformed.
    pub plane: Option<Plane>,
    pub page: Box<Page>,
    /// The frame's window in the scripted page's Window (None for frames loaded without
    /// one: pages without scripts, or past the Window's frame limits).
    pub host: Option<std::rc::Rc<bb_webapi::Host>>,
    pub scroll_y: f32,
    /// `scrolling="no"` turns scrolling off.
    pub scrolling: bool,
}

impl ChildFrame {
    /// Scroll the frame to where its page went by itself. Returns whether it did.
    fn follow_scroll(&mut self) -> bool {
        let to = self.page.take_scroll();
        self.scroll_y = to.unwrap_or(self.scroll_y);
        to.is_some()
    }

    /// Where its page is seen in the parent's.
    fn page_plane(&self) -> Plane {
        let (x, y) = (self.rect.x, self.rect.y - self.scroll_y);
        self.plane.unwrap_or(Plane::IDENTITY).after(&Plane::translate(x.into(), y.into()))
    }

    /// The rectangle in the parent's page around `r`, which is in this one.
    pub(crate) fn outward(&self, r: Rect) -> Rect {
        match self.plane {
            Some(_) => self.page_plane().map_rect(&r).unwrap_or_default(),
            None => r.translate(self.rect.x, self.rect.y - self.scroll_y),
        }
    }

    /// The point of its page that is at (x, y) in the parent's.
    pub(crate) fn inward(&self, x: f32, y: f32) -> (f32, f32) {
        if self.plane.is_none() {
            return (x - self.rect.x, y - self.rect.y + self.scroll_y);
        }
        self.page_plane().inverse().and_then(|p| p.map(x, y)).map_or((0.0, 0.0), |p| (p.x, p.y))
    }

    /// The rectangle around it in the parent's page.
    pub(crate) fn bounds(&self) -> Rect {
        self.plane.map_or(self.rect, |p| p.map_rect(&self.rect).unwrap_or_default())
    }

    /// Whether it is at (x, y) in the parent's page.
    fn covers(&self, x: f32, y: f32) -> bool {
        let at = match self.plane {
            Some(p) => p.inverse().and_then(|p| p.map(x, y)),
            None => Some(bb_paint::Point::new(x, y)),
        };
        at.is_some_and(|p| self.rect.contains(p.x, p.y))
    }
}

/// A link under the pointer, possibly inside nested frames.
#[derive(Debug, Clone, PartialEq)]
pub struct LinkHit {
    pub url: Url,
    /// The link's `target` (or the document's `<base target>`), lowercased
    /// for keywords; empty when absent.
    pub target: String,
    /// Indices into `frames` from the top page down to the document holding the link.
    pub frame_path: Vec<usize>,
    /// A form POST's body (form submissions navigate like links).
    pub post: Option<crate::PostBody>,
    /// The link or form it comes from, for the page's `navigate` event.
    pub source: crate::forms::NavSource,
}

/// What following a link did.
#[derive(Debug, Clone, PartialEq)]
pub enum LinkDisposition {
    /// Navigate the whole tab.
    Top(crate::NavRequest),
    /// Open in a new tab (`_blank` or an unknown name).
    NewTab(crate::NavRequest),
    /// A frame inside the page was navigated; re-render.
    Frame,
    /// A `javascript:` URL: its script ran in a window of the page.
    Script,
    /// The sandbox of the link's document doesn't allow it, or it's a `javascript:` URL that
    /// has no window to run in.
    Blocked,
}

/// Whether following a link to `url` runs a script in the page instead of loading anything.
pub fn runs_script(url: &Url) -> bool {
    bb_webapi::script_url::is(url)
}

/// A `javascript:` link to a new window: its script would run in that window with the page as
/// its opener, but new tabs aren't part of the page that opens them.
fn no_window_for_script() -> LinkDisposition {
    log::info!("a javascript: link can't open a new tab");
    LinkDisposition::Blocked
}

// ---------------------------------------------------------------------------
// Frameset layout

#[derive(Debug, Clone, Copy, PartialEq)]
enum Dim {
    Absolute(f32),
    Percent(f32),
    Relative(f32),
}

/// HTML §2.3.4.6 "rules for parsing a list of dimensions".
fn parse_dimensions(s: &str) -> Vec<Dim> {
    let s = s.strip_suffix(',').unwrap_or(s);
    let mut out = Vec::new();
    for raw in s.split(',') {
        let t = raw.trim_start_matches([' ', '\t', '\n', '\r', '\x0c']);
        let mut chars = t.chars().peekable();
        let mut num = String::new();
        while let Some(&c) = chars.peek() {
            if c.is_ascii_digit() {
                num.push(c);
                chars.next();
            } else {
                break;
            }
        }
        if chars.peek() == Some(&'.') {
            chars.next();
            let mut frac = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_ascii_digit() || c == ' ' {
                    if c != ' ' {
                        frac.push(c);
                    }
                    chars.next();
                } else {
                    break;
                }
            }
            if !frac.is_empty() {
                num.push('.');
                num.push_str(&frac);
            }
        }
        while chars.peek().is_some_and(|c| c.is_ascii_whitespace()) {
            chars.next();
        }
        let had_number = !num.is_empty();
        let value: f32 = num.parse().unwrap_or(0.0);
        out.push(match chars.peek() {
            Some('%') => Dim::Percent(value),
            Some('*') => Dim::Relative(if had_number { value } else { 1.0 }),
            _ => Dim::Absolute(value),
        });
    }
    out
}

/// HTML §15.6.2 "convert a list of dimensions to a list of pixel values".
fn to_pixels(dims: &[Dim], total: f32) -> Vec<f32> {
    let total = total.max(0.0);
    let mut px: Vec<f32> = dims
        .iter()
        .map(|d| match *d {
            Dim::Absolute(v) => v,
            Dim::Percent(v) => v * total / 100.0,
            Dim::Relative(_) => 0.0,
        })
        .collect();
    let fixed: f32 = px.iter().sum();
    let rel_sum: f32 = dims.iter().map(|d| if let Dim::Relative(v) = d { *v } else { 0.0 }).sum();
    let has_rel = dims.iter().any(|d| matches!(d, Dim::Relative(_)));
    if fixed > total && fixed > 0.0 {
        // Too big: shrink absolute and percentage sizes proportionally.
        let k = total / fixed;
        px.iter_mut().for_each(|v| *v *= k);
    } else if has_rel {
        let rest = total - fixed;
        for (p, d) in px.iter_mut().zip(dims) {
            if let Dim::Relative(v) = d {
                *p = if rel_sum > 0.0 { rest * v / rel_sum } else { rest / dims.len() as f32 };
            }
        }
    } else if fixed > 0.0 && fixed < total {
        // Nothing relative to absorb the slack: grow everything proportionally.
        let k = total / fixed;
        px.iter_mut().for_each(|v| *v *= k);
    }
    px
}

/// Split `start..start+len` (minus gaps) into rounded segments.
fn segments(dims: &[Dim], start: f32, len: f32, gap: f32) -> Vec<(f32, f32)> {
    let n = dims.len().max(1);
    let avail = (len - gap * (n as f32 - 1.0)).max(0.0);
    let px = to_pixels(dims, avail);
    let mut out = Vec::with_capacity(n);
    let mut acc = 0.0;
    for (i, p) in px.iter().enumerate() {
        let a = (start + acc + gap * i as f32).round();
        acc += p;
        let b = (start + acc + gap * i as f32).round();
        out.push((a, (b - a).max(0.0)));
    }
    out
}

fn border_off(v: &str) -> bool {
    let v = v.trim();
    v == "0" || v.eq_ignore_ascii_case("no")
}

/// Lay out a `<frameset>` filling the viewport. Returns the display list
/// (borders + one [`Item::SubDocument`] per frame).
pub(crate) fn layout_frameset(doc: &Document, frameset: NodeId, viewport: (f32, f32)) -> DisplayList {
    let mut dl =
        DisplayList { width: viewport.0, height: viewport.1, background: Color::WHITE, items: Vec::new() };
    lay_set(doc, frameset, Rect::new(0.0, 0.0, viewport.0, viewport.1), 6.0, true, &mut dl, 0);
    dl
}

/// Where the frames of a document with a `<frameset>` for its body are, which has no other boxes.
pub(crate) fn frameset_rects(doc: &Document, viewport: (f32, f32)) -> Option<Vec<(NodeId, Rect)>> {
    let set = doc.body().filter(|&b| doc.is_html(b, "frameset"))?;
    let frame = |item: &Item| match item {
        Item::SubDocument { id, rect } => Some((NodeId(*id), *rect)),
        _ => None,
    };
    Some(layout_frameset(doc, set, viewport).items.iter().filter_map(frame).collect())
}

fn lay_set(doc: &Document, set: NodeId, r: Rect, border: f32, on: bool, dl: &mut DisplayList, depth: usize) {
    if depth > 16 {
        return;
    }
    let attr = |n: &str| doc.attr(set, n);
    let on = match attr("frameborder") {
        Some(v) => !border_off(v),
        None => on,
    };
    let border = attr("border")
        .or(attr("framespacing"))
        .and_then(|v| v.trim().parse::<f32>().ok())
        .map(|v| v.clamp(0.0, 100.0))
        .unwrap_or(border);
    let gap = if on { border } else { 0.0 };
    let rows =
        attr("rows").map(parse_dimensions).filter(|d| !d.is_empty()).unwrap_or(vec![Dim::Relative(1.0)]);
    let cols =
        attr("cols").map(parse_dimensions).filter(|d| !d.is_empty()).unwrap_or(vec![Dim::Relative(1.0)]);
    if gap > 0.0 {
        // Frame borders: a light 3D bar between cells (CSS system color ButtonFace).
        dl.push(Item::Rect { rect: r, color: Color::rgb(0xE3, 0xE3, 0xE3) });
    }
    let ys = segments(&rows, r.y, r.h, gap);
    let xs = segments(&cols, r.x, r.w, gap);
    let mut kids = doc.children(set).filter(|&c| doc.is_html(c, "frame") || doc.is_html(c, "frameset"));
    for &(y, h) in &ys {
        for &(x, w) in &xs {
            let Some(kid) = kids.next() else { return };
            let cell = Rect::new(x, y, w, h);
            if doc.is_html(kid, "frameset") {
                lay_set(doc, kid, cell, border, on, dl, depth + 1);
            } else {
                if gap > 0.0 {
                    // Sunken edge around each frame.
                    let edge = Rect::new(x - 1.0, y - 1.0, w + 2.0, h + 2.0);
                    dl.push(Item::Rect { rect: edge, color: Color::rgb(0xA0, 0xA0, 0xA0) });
                }
                dl.push(Item::SubDocument { rect: cell, id: kid.0 });
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Page integration

/// Top-level sub-document rects in a display list (nested lists excluded), and the planes they are
/// on.
pub(crate) fn subdocuments(dl: &DisplayList, scroll_y: f32) -> Vec<(NodeId, Rect, Option<Plane>)> {
    let (mut out, mut fixed) = (Vec::new(), 0usize);
    let mut planes = Vec::new();
    for item in &dl.items {
        match item {
            Item::PushFixed => fixed += 1,
            Item::PopFixed => fixed = fixed.saturating_sub(1),
            Item::PushTransform(p) => planes.push(*p),
            Item::PopTransform => {
                planes.pop();
            }
            Item::SubDocument { rect, id } => {
                let down = if fixed > 0 { scroll_y } else { 0.0 };
                let plane = planes.last().map(|p| Plane::translate(0.0, down.into()).after(p));
                let rect = if plane.is_some() { *rect } else { rect.translate(0.0, down) };
                out.push((NodeId(*id), rect, plane));
            }
            _ => {}
        }
    }
    out
}

impl Page {
    /// Run an interaction in a child page using its realm of the shared VM. Parent and
    /// sibling documents are lent to their hosts too, so a frame listener can access them.
    /// Only the interacting subtree is reclaimed while its native default action runs.
    pub(crate) fn in_frame<T: Default>(&mut self, index: usize, f: impl FnOnce(&mut Page) -> T) -> T {
        if index >= self.frames.len() {
            return T::default(); // A focus listener may have removed its own container.
        }
        let Some(mut window) = self.script.take() else {
            return f(&mut self.frames[index].page);
        };
        let parent = window.host.clone();
        let Some(child) = self.frames[index].host.clone() else {
            self.script = Some(window);
            return f(&mut self.frames[index].page);
        };
        window.swap_document(&mut self.doc);
        self.lend_frame_documents();
        let page = &mut self.frames[index].page;
        bb_webapi::frames::swap_document(&child, &mut page.doc);
        page.lend_frame_documents();
        if !window.retarget(child.clone()) {
            page.lend_frame_documents();
            bb_webapi::frames::swap_document(&child, &mut page.doc);
            self.lend_frame_documents();
            bb_webapi::frames::swap_document(&parent, &mut self.doc);
            self.script = Some(window);
            return f(&mut self.frames[index].page);
        }
        page.script = Some(window);
        let result = f(page);
        let mut window = page.script.take().expect("interaction retains the shared VM");
        page.lend_frame_documents();
        bb_webapi::frames::swap_document(&child, &mut page.doc);
        self.lend_frame_documents();
        bb_webapi::frames::swap_document(&parent, &mut self.doc);
        window.retarget(parent);
        self.script = Some(window);
        // Drain changes made to the parent or siblings by the child's listeners.
        self.with_window(|_| {});
        result
    }

    /// Reveal a child's newly focused area in its own viewport, then pass the visible
    /// area upward. `preventScroll` produces no request, so neither viewport moves.
    pub(crate) fn scroll_focused_frame(&mut self, index: usize) {
        let f = &mut self.frames[index];
        let Some(r) = f.page.focus_scroll.take() else { return };
        if f.scrolling {
            if r.y < f.scroll_y || r.bottom() > f.scroll_y + f.rect.h {
                let max = (f.page.content_height() - f.rect.h).max(0.0);
                f.scroll_y = (r.y - (f.rect.h - r.h) / 2.0).clamp(0.0, max);
            }
        }
        f.page.set_scroll_offset(0.0, f.scroll_y);
        self.focus_scroll = Some(f.outward(Rect { h: r.h.min(f.rect.h), ..r }));
    }

    /// Update frame rects after a relayout (resizing child viewports).
    pub(crate) fn sync_frames(&mut self) {
        let subs = subdocuments(&self.display_list, self.scroll_y);
        for f in &mut self.frames {
            let sub = subs.iter().find(|(n, ..)| *n == f.node);
            let (rect, plane) = sub.map(|(_, r, p)| (*r, *p)).unwrap_or_default();
            (f.rect, f.plane) = (rect, plane);
            if rect.w >= 1.0 && rect.h >= 1.0 {
                f.page.set_viewport(rect.w, rect.h);
                f.follow_scroll();
                let max = (f.page.content_height() - rect.h).max(0.0);
                f.scroll_y = f.scroll_y.min(max);
                f.page.set_scroll_offset(0.0, f.scroll_y);
            }
        }
    }

    /// The page has been scrolled: what is fixed to its viewport, or keeps in view, is at another
    /// place in it.
    pub(crate) fn place_fixed(&mut self) {
        self.layout.scroll = (0.0, self.scroll_y);
        let moved = self.layout.stick(self.layout.scroll);
        if moved {
            self.rebuild_display();
        }
        if !moved && !self.layout.has_fixed {
            return;
        }
        self.place_contents();
    }

    /// Load documents for frames that appear in the display list but have no page yet.
    pub(crate) fn load_frames(&mut self, client: &Client) {
        if self.config.frame_depth >= MAX_FRAME_DEPTH {
            return;
        }
        let subs = subdocuments(&self.display_list, self.scroll_y);
        // A scripted page's frames show its Window's frame windows.
        if let Some(ph) = self.page_host() {
            for &(node, rect, plane) in &subs {
                if self.frames.iter().any(|f| f.node == node) || self.frames.len() >= MAX_FRAMES {
                    continue;
                }
                let Some(ch) = bb_webapi::frames::child_of(&ph, node) else { continue };
                let px = |n: &str| {
                    self.doc.attr(node, n).and_then(|v| v.trim().trim_end_matches("px").parse::<f32>().ok())
                };
                let cfg = PageConfig {
                    viewport: (rect.w.max(1.0), rect.h.max(1.0)),
                    frame_depth: self.config.frame_depth + 1,
                    container_margins: (px("marginwidth"), px("marginheight")),
                    landing: Default::default(),
                    ..self.config
                };
                let page = Page::from_frame_host(client, ch.clone(), cfg, &self.base_url);
                let name = self.doc.attr(node, "name").unwrap_or("").to_string();
                let scrolling =
                    !self.doc.attr(node, "scrolling").is_some_and(|v| v.trim().eq_ignore_ascii_case("no"));
                self.frames.push(ChildFrame {
                    node,
                    name,
                    rect,
                    plane,
                    page: Box::new(page),
                    host: Some(ch),
                    scroll_y: 0.0,
                    scrolling,
                });
            }
        }
        enum Src {
            Url(Url),
            Doc(String),
        }
        let mut todo: Vec<(NodeId, (Rect, Option<Plane>), Src)> = Vec::new();
        for (node, rect, plane) in subs {
            if self.frames.iter().any(|f| f.node == node) || self.frames.len() + todo.len() >= MAX_FRAMES {
                continue;
            }
            let doc = &self.doc;
            let src = if doc.is_html(node, "iframe") && doc.attr(node, "srcdoc").is_some() {
                Src::Doc(doc.attr(node, "srcdoc").unwrap_or("").to_string())
            } else {
                match doc.attr(node, "src").map(str::trim).filter(|s| !s.is_empty()) {
                    Some(s) => match self.base_url.join(s) {
                        Ok(u) => Src::Url(u),
                        Err(_) => continue,
                    },
                    None => Src::Doc(String::new()),
                }
            };
            todo.push((node, (rect, plane), src));
        }
        if todo.is_empty() {
            return;
        }
        // Fetch the frame documents in parallel; build pages on this thread
        // (pages hold `Rc`s and are not `Send`).
        let urls: Vec<Option<Url>> =
            todo.iter().map(|(_, _, s)| if let Src::Url(u) = s { Some(u.clone()) } else { None }).collect();
        // Frames' requests are made in the top-level document's site (cookies).
        let top = crate::top_site(&self.url);
        let top_ref = &top;
        let mode = crate::cache_mode();
        let guard = self.layout_ctx.borrow().guard();
        let framed: Vec<Option<(&Url, Framed)>> = urls
            .iter()
            .map(|u| u.as_ref().map(|u| (u, Framed::new(&guard, u, Some(self.ancestors())))))
            .collect();
        let fetched: Vec<Option<crate::Fetched>> = std::thread::scope(|sc| {
            let handles: Vec<_> = framed
                .iter()
                .map(|f| {
                    f.as_ref().map(|(u, framed)| {
                        sc.spawn(move || {
                            let fetch = || fetch_document(client, u, Some(top_ref), None, Some(framed));
                            crate::with_cache_mode(mode, fetch)
                        })
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.and_then(|h| h.join().ok())).collect()
        });
        guard.follow_up();
        let own_sandbox = self.sandbox();
        for ((node, (rect, plane), src), f) in todo.into_iter().zip(fetched) {
            let px = |n: &str| {
                self.doc.attr(node, n).and_then(|v| v.trim().trim_end_matches("px").parse::<f32>().ok())
            };
            let cfg = PageConfig {
                viewport: (rect.w.max(1.0), rect.h.max(1.0)),
                frame_depth: self.config.frame_depth + 1,
                container_margins: (px("marginwidth"), px("marginheight")),
                landing: Default::default(),
                sandbox: own_sandbox | self.doc.attr(node, "sandbox").map_or(0, sandbox::parse),
                ..self.config
            };
            let page = match (&src, f) {
                (Src::Url(_), Some(f)) => {
                    crate::POLICIES.with(|p| *p.borrow_mut() = f.policies.clone());
                    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        crate::with_top_site(&top, || {
                            crate::with_ancestors(self.ancestors(), || {
                                Page::from_html(client, &f.html, &f.url, cfg, f.status, f.secure)
                            })
                        })
                    }));
                    match r {
                        Ok(mut p) => {
                            p.error = f.error;
                            p.encoding = f.encoding;
                            p
                        }
                        Err(_) => Page::from_html(
                            client,
                            &crate::snag_page_html(&f.url.href(), "internal error in frame"),
                            &f.url,
                            cfg,
                            0,
                            false,
                        ),
                    }
                }
                (Src::Doc(html), _) => {
                    crate::INHERITED.with(|p| *p.borrow_mut() = Some(guard.policies.clone()));
                    crate::with_ancestors(self.ancestors(), || {
                        Page::from_html(client, html, &self.base_url, cfg, 200, self.secure)
                    })
                }
                (Src::Url(u), None) => Page::from_html(
                    client,
                    &crate::snag_page_html(&u.href(), "frame fetch failed"),
                    u,
                    cfg,
                    0,
                    false,
                ),
            };
            let name = self.doc.attr(node, "name").unwrap_or("").to_string();
            let scrolling =
                !self.doc.attr(node, "scrolling").is_some_and(|v| v.trim().eq_ignore_ascii_case("no"));
            self.frames.push(ChildFrame {
                node,
                name,
                rect,
                plane,
                page: Box::new(page),
                host: None,
                scroll_y: 0.0,
                scrolling,
            });
        }
    }

    /// The window whose document this page shows: its own Window's, or (for a frame of a
    /// scripted page) its frame window.
    pub fn page_host(&self) -> Option<Rc<bb_webapi::Host>> {
        self.script.as_ref().map(|w| w.host.clone()).or_else(|| self.frame_host.clone())
    }

    /// Swap the frames' documents with their windows' (twice puts them back).
    pub(crate) fn lend_frame_documents(&mut self) {
        for f in &mut self.frames {
            if let Some(h) = &f.host {
                bb_webapi::frames::swap_document(h, &mut f.page.doc);
            }
            f.page.lend_frame_documents();
        }
    }

    /// After scripts ran: frames whose window navigated get a page for the new document,
    /// frames whose document scripts changed are restyled, and new frames are loaded.
    /// Returns whether anything changed.
    pub(crate) fn sync_script_frames(&mut self) -> bool {
        let Some(ph) = self.page_host() else { return false };
        let mut changed = false;
        let focused_container = self.focus.frame.and_then(|i| self.frames.get(i).map(|f| f.node));
        let before = self.frames.len();
        self.frames.retain(|f| f.host.is_none() || bb_webapi::frames::child_of(&ph, f.node).is_some());
        if self.frames.len() != before {
            changed = true;
            self.focus.frame = focused_container.and_then(|n| self.frames.iter().position(|f| f.node == n));
        }
        for f in &mut self.frames {
            let Some(old) = f.host.clone() else { continue };
            let Some(cur) = bb_webapi::frames::child_of(&ph, f.node) else { continue };
            for line in std::mem::take(&mut *cur.console.borrow_mut()) {
                log::info!("console [{}]: {line}", f.page.url);
            }
            if !Rc::ptr_eq(&cur, &old) {
                let base = self.base_url.clone();
                let cfg = f.page.config;
                let client = f.page.client.clone();
                *f.page = Page::from_frame_host(&client, cur.clone(), cfg, &base);
                f.host = Some(cur);
                f.scroll_y = 0.0;
                changed = true;
            } else {
                if cur.take_dirty() {
                    f.page.after_script_mutation();
                    changed = true;
                } else {
                    changed |= f.page.follow_element_scrolls();
                }
                changed |= f.page.sync_script_frames();
                changed |= f.follow_scroll();
                if let Some(request) = cur.focus_request.take() {
                    f.page.apply_script_focus(request);
                    changed = true;
                }
            }
        }
        for index in 0..self.frames.len() {
            self.scroll_focused_frame(index);
        }
        if ph.is_dirty() || changed {
            let client = self.client.clone();
            let before = self.frames.len();
            self.load_frames(&client);
            changed |= self.frames.len() != before;
        }
        changed
    }

    /// The child frame under a page point, with the point in the child's page coordinates.
    pub(crate) fn frame_at(&self, x: f32, y: f32) -> Option<(usize, f32, f32)> {
        let inside = |f: &ChildFrame| f.covers(x, y);
        let idx = if self.frameset.is_some() {
            self.frames.iter().rposition(inside)?
        } else {
            // iframes: only when the iframe itself is the topmost hit.
            let hit = bb_layout::hit_test(&self.layout, &self.doc, x, y).node?;
            self.frames.iter().position(|f| f.node == hit && inside(f))?
        };
        let (x, y) = self.frames[idx].inward(x, y);
        Some((idx, x, y))
    }

    /// The image (`<img src>`) at a page point, descending into frames.
    pub fn image_at(&self, x: f32, y: f32) -> Option<Url> {
        if let Some((i, lx, ly)) = self.frame_at(x, y) {
            return self.frames[i].page.image_at(lx, ly);
        }
        let node = bb_layout::hit_test(&self.layout, &self.doc, x, y).node?;
        if !self.doc.is_html(node, "img") {
            return None;
        }
        let src = self.doc.attr(node, "src")?.trim();
        if src.is_empty() {
            return None;
        }
        self.base_url.join(src).ok()
    }

    /// Rects (page coordinates) of the top-level child frames.
    pub fn frame_rects(&self) -> Vec<Rect> {
        self.frames.iter().map(ChildFrame::bounds).filter(|r| r.w > 0.0 && r.h > 0.0).collect()
    }

    /// The link at a page point, descending into frames.
    pub fn link_hit_at(&self, x: f32, y: f32) -> Option<LinkHit> {
        if let Some((i, lx, ly)) = self.frame_at(x, y) {
            let mut h = self.frames[i].page.link_hit_at(lx, ly)?;
            h.frame_path.insert(0, i);
            return Some(h);
        }
        let node = bb_layout::hit_test(&self.layout, &self.doc, x, y).node?;
        let (url, el) = self.link_for_node(node, x, y)?;
        if self.download_blocked(el) {
            return None;
        }
        let target = self
            .doc
            .attr(el, "target")
            .or_else(|| self.doc.elements_by_tag("base").into_iter().find_map(|b| self.doc.attr(b, "target")))
            .unwrap_or("")
            .trim()
            .to_string();
        let source = crate::forms::NavSource { element: Some(el), entries: None };
        Some(LinkHit { url, target, frame_path: Vec::new(), post: None, source })
    }

    /// The origins of the documents that a frame of this page is in.
    fn ancestors(&self) -> Vec<FrameOrigin> {
        if let Some(host) = self.page_host() {
            return bb_webapi::frames::origins(&host);
        }
        let own = match self.sandbox() & sandbox::ORIGIN {
            0 => FrameOrigin::of_url(&self.url),
            _ => FrameOrigin::opaque(),
        };
        std::iter::once(own).chain(self.within.iter().cloned()).collect()
    }

    /// The page of the frame at `path` (this one's, for an empty path).
    fn page_at(&self, path: &[usize]) -> Option<&Page> {
        match path.split_first() {
            None => Some(self),
            Some((&i, rest)) => self.frames.get(i)?.page.page_at(rest),
        }
    }

    /// Whether link `el` starts a download that the document's sandbox doesn't allow (HTML
    /// §4.6.5, the sandboxed downloads browsing context flag).
    pub(crate) fn download_blocked(&self, el: NodeId) -> bool {
        self.sandbox() & sandbox::DOWNLOADS != 0 && self.doc.attr(el, "download").is_some()
    }

    /// `req` in a new tab, for a link of the document at `source` (HTML §7.3.1.7 step 8).
    fn new_tab(&self, source: &[usize], req: crate::NavRequest) -> LinkDisposition {
        let flags = self.page_at(source).map_or(0, |p| p.sandbox());
        if flags & sandbox::POPUPS != 0 {
            log::info!("a sandbox blocked a popup ({})", req.url);
            return LinkDisposition::Blocked;
        }
        let sandbox = if flags & sandbox::PROPAGATES != 0 { flags } else { 0 };
        LinkDisposition::NewTab(crate::NavRequest { sandbox, ..req })
    }

    /// Whether the sandbox of the document at `source` lets it navigate the frame at `target`
    /// (HTML §7.4.2.4 "allowed by sandboxing to navigate"), at the user's request.
    fn may_navigate(&self, source: &[usize], target: &[usize]) -> bool {
        let (Some(from), Some(to)) = (self.page_at(source), self.page_at(target)) else { return true };
        if let (Some(from), Some(to)) = (from.page_host(), to.page_host()) {
            return sandbox::Source::of(&from).may_navigate(&to);
        }
        let flag = if target.is_empty() { sandbox::TOP_NAVIGATION_ACTIVATED } else { sandbox::NAVIGATION };
        target.starts_with(source) || from.sandbox() & flag == 0
    }

    fn find_frame_named(&self, name: &str, path: &mut Vec<usize>) -> bool {
        for (i, f) in self.frames.iter().enumerate() {
            path.push(i);
            if f.name == name || f.page.find_frame_named(name, path) {
                return true;
            }
            path.pop();
        }
        false
    }

    /// Follow a link hit: HTML §7.3.1.7 "the rules for choosing a navigable".
    pub fn follow_link(&mut self, client: &Client, hit: LinkHit) -> LinkDisposition {
        let t = hit.target.to_ascii_lowercase();
        let req = crate::NavRequest { post: hit.post.clone(), ..crate::NavRequest::get(hit.url.clone()) };
        let source = hit.frame_path.clone();
        let script = bb_webapi::script_url::is(&hit.url);
        let path = match t.as_str() {
            "" | "_self" => hit.frame_path,
            "_parent" => {
                let mut p = hit.frame_path;
                p.pop();
                p
            }
            "_top" => Vec::new(),
            "_blank" if script => return no_window_for_script(),
            "_blank" => return self.new_tab(&source, req),
            _ => {
                let mut p = Vec::new();
                if !self.find_frame_named(&hit.target, &mut p) {
                    if script {
                        return no_window_for_script();
                    }
                    return self.new_tab(&source, req);
                }
                p
            }
        };
        if !self.may_navigate(&source, &path) {
            log::info!("a sandbox blocked a navigation to {}", req.url);
            return LinkDisposition::Blocked;
        }
        if script {
            return self.run_script_url(&source, &path, req.url);
        }
        if !self.page_lets_navigate(&source, &path, &req, hit.source) {
            return LinkDisposition::Script;
        }
        if path.is_empty() {
            return LinkDisposition::Top(crate::NavRequest { sandbox: self.config.sandbox, ..req });
        }
        self.navigate_frame_request(client, &path, &req);
        LinkDisposition::Frame
    }

    /// The part of a navigation that the user started in the document at `source` which the
    /// scripts of the page at `target` have a say in: a link to a fragment stays in the
    /// document, and a `navigate` event's listener may cancel or handle any (HTML §7.4.2.2).
    /// Returns whether the page is still to be loaded.
    fn page_lets_navigate(
        &mut self,
        source: &[usize],
        target: &[usize],
        req: &crate::NavRequest,
        by: crate::forms::NavSource,
    ) -> bool {
        use bb_webapi::navigation::UserNavigation;
        let host = |path: &[usize]| self.page_at(path).and_then(Page::page_host);
        let (Some(from), Some(to), true) = (host(source), host(target), self.script.is_some()) else {
            return true;
        };
        let mut outcome = UserNavigation::Continue;
        self.with_window(|w| outcome = w.user_navigates(&from, &to, &req.url, req.post.is_some(), by));
        match outcome {
            UserNavigation::Continue => return true,
            UserNavigation::Fragment | UserNavigation::Handled => {}
        }
        self.run_scripts();
        false
    }

    /// Navigate the frame at `target` (or the page itself) to `javascript:` URL `url`, which the
    /// document at `source` links to: its script runs there.
    fn run_script_url(&mut self, source: &[usize], target: &[usize], url: Url) -> LinkDisposition {
        let host = |path: &[usize]| self.page_at(path).and_then(Page::page_host);
        let (Some(from), Some(to), true) = (host(source), host(target), self.script.is_some()) else {
            return LinkDisposition::Blocked; // Scripting is off.
        };
        // (With the windows' own documents in them.)
        self.with_window(|_| bb_webapi::script_url::navigate(&from, &to, url, None));
        self.run_scripts();
        LinkDisposition::Script
    }

    /// The URL of every child frame, recursively, as (path of indices into `frames`, URL),
    /// parents before their children. A session history entry stores this so Back/Forward can
    /// restore frame navigations (HTML §7.4 joint session history, simplified).
    pub fn frame_urls(&self) -> Vec<(Vec<usize>, Url)> {
        let mut out = Vec::new();
        for (i, f) in self.frames.iter().enumerate() {
            out.push((vec![i], f.page.url.clone()));
            for (mut sub, url) in f.page.frame_urls() {
                sub.insert(0, i);
                out.push((sub, url));
            }
        }
        out
    }

    fn frame_url_at(&self, path: &[usize]) -> Option<&Url> {
        let (&first, rest) = path.split_first()?;
        let f = self.frames.get(first)?;
        if rest.is_empty() {
            Some(&f.page.url)
        } else {
            f.page.frame_url_at(rest)
        }
    }

    /// Bring the frames back to a `frame_urls` snapshot, navigating only the frames whose URL
    /// differs (parents first, so their new documents' frames are then compared in turn).
    /// Returns whether any frame was navigated.
    pub fn restore_frames(&mut self, client: &Client, state: &[(Vec<usize>, Url)]) -> bool {
        let mut state: Vec<&(Vec<usize>, Url)> = state.iter().collect();
        state.sort_by_key(|(path, _)| path.len());
        let mut changed = false;
        for (path, url) in state {
            if self.frame_url_at(path) != Some(url) {
                changed |= self.navigate_frame(client, path, url);
            }
        }
        changed
    }

    /// Load `url` into the frame at `path`.
    pub fn navigate_frame(&mut self, client: &Client, path: &[usize], url: &Url) -> bool {
        self.navigate_frame_request(client, path, &crate::NavRequest::get(url.clone()))
    }

    /// Load a request (a URL or a form POST) into the frame at `path`.
    pub fn navigate_frame_request(
        &mut self,
        client: &Client,
        path: &[usize],
        req: &crate::NavRequest,
    ) -> bool {
        let top = crate::top_site(&self.url);
        // A frame of a scripted page: the document is fetched here and shown by its window.
        if let Some((parent, container)) = self.script_frame_at(path) {
            if self.script.is_some() {
                // (bb-webapi asks the response whether it may be framed.)
                let guard = self.page_at(&path[..path.len() - 1]).map(|p| p.layout_ctx.borrow().guard());
                let framed = guard.as_ref().map(|g| Framed::new(g, &req.url, None));
                let f = crate::with_top_site(&top, || {
                    fetch_document(client, &req.url, Some(&top), req.post.as_ref(), framed.as_ref())
                });
                if let Some(guard) = &guard {
                    guard.follow_up();
                }
                let ty = "text/html; charset=utf-8".to_string();
                let mut ok = false;
                self.with_window(|w| {
                    let body = f.html.into_bytes();
                    ok = w.load_frame(&parent, container, f.url, &ty, f.policies, body).is_some()
                });
                if ok {
                    return true;
                }
            }
        }
        crate::with_top_site(&top.clone(), || self.navigate_frame_in(client, path, req, &top))
    }

    /// The frame window's parent and container for the frame at `path`, if the frame is one
    /// of a scripted page's frame windows.
    fn script_frame_at(&self, path: &[usize]) -> Option<(Rc<bb_webapi::Host>, NodeId)> {
        let (&first, rest) = path.split_first()?;
        let f = self.frames.get(first)?;
        if rest.is_empty() {
            f.host.as_ref()?;
            return Some((self.page_host()?, f.node));
        }
        f.page.script_frame_at(rest)
    }

    fn navigate_frame_in(
        &mut self,
        client: &Client,
        path: &[usize],
        req: &crate::NavRequest,
        top: &Url,
    ) -> bool {
        let Some((&first, rest)) = path.split_first() else { return false };
        let ancestors = self.ancestors();
        let guard = self.layout_ctx.borrow().guard();
        let Some(f) = self.frames.get_mut(first) else { return false };
        if !rest.is_empty() {
            return f.page.navigate_frame_in(client, rest, req, top);
        }
        let cfg = f.page.config;
        let url = &req.url;
        let framed = Framed::new(&guard, url, Some(ancestors.clone()));
        let page = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            crate::with_ancestors(ancestors, || {
                Page::load_in(client, url, cfg, Some(top), req.post.as_ref(), Some(&framed))
            })
        }))
        .unwrap_or_else(|_| {
            Page::from_html(client, &crate::snag_page_html(&url.href(), "frame"), url, cfg, 0, false)
        });
        guard.follow_up();
        *f.page = page;
        f.scroll_y = 0.0;
        true
    }

    /// Paint this page (and its frames, recursively), scrolled down by `scroll_y`, onto `c`, with
    /// its viewport seen there as in `view`.
    pub(crate) fn paint_into(&self, c: &mut bb_paint::SoftwareCanvas, view: &Plane, scroll_y: f32) {
        self.paint_document(c, view, scroll_y);
        // Find-in-page highlights over the text (active match in the glitch cyan).
        let mut marks = DisplayList::default();
        for (i, m) in self.find_matches.iter().enumerate() {
            let color = if Some(i) == self.find_active {
                Color::rgba(0x3D, 0xF2, 0xE0, 0x90)
            } else {
                Color::rgba(0x7C, 0x5C, 0xFF, 0x55)
            };
            for &(id, r) in m {
                // (What clips the text clips its highlight.)
                bb_layout::paint::paint_with(&self.layout, &mut marks, id, false, |(x, y)| {
                    vec![Item::Rect { rect: r.translate(x, y), color }]
                });
            }
        }
        bb_paint::render_with(&marks, c, view, (0.0, scroll_y), &mut |_, _| {});
    }

    fn paint_document(&self, c: &mut bb_paint::SoftwareCanvas, view: &Plane, scroll_y: f32) {
        bb_paint::render_with(&self.display_list, c, view, (0.0, scroll_y), &mut |canvas, p| {
            let Some(f) = self.frames.iter().find(|f| f.node.0 == p.id) else { return };
            let port = Rect::new(0.0, 0.0, f.rect.w, f.rect.h);
            let color = f.page.display_list.background;
            bb_paint::draw(&[Item::Rect { rect: port, color }], canvas, &p.view);
            f.page.paint_into(canvas, &p.view, f.scroll_y);
            // A thin scroll indicator for frames with overflowing content.
            let ch = f.page.content_height();
            if f.scrolling && ch > port.h + 0.5 && port.h > 0.0 {
                let w = 4.0;
                let th = (port.h * port.h / ch).max(16.0).min(port.h);
                let max = (ch - port.h).max(1.0);
                let ty = (port.h - th) * (f.scroll_y / max).clamp(0.0, 1.0);
                let rect = Rect::new(port.w - w - 2.0, ty, w, th);
                let paint = bb_paint::Paint::Solid(Color::rgba(0, 0, 0, 0x60));
                let radii = bb_paint::Radii::uniform(w / 2.0);
                bb_paint::draw(&[Item::RoundedRect { rect, radii, paint }], canvas, &p.view);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dimensions_parse() {
        assert_eq!(
            parse_dimensions("100, 25%,*, 2*,"),
            vec![Dim::Absolute(100.0), Dim::Percent(25.0), Dim::Relative(1.0), Dim::Relative(2.0)]
        );
        assert_eq!(parse_dimensions("1.5*"), vec![Dim::Relative(1.5)]);
        assert_eq!(parse_dimensions("junk"), vec![Dim::Absolute(0.0)]);
    }

    #[test]
    fn dimensions_to_pixels() {
        let d = parse_dimensions("100,25%,*,2*");
        assert_eq!(to_pixels(&d, 1000.0), vec![100.0, 250.0, 650.0 / 3.0, 1300.0 / 3.0]);
        // Absolute overflow shrinks proportionally.
        assert_eq!(to_pixels(&parse_dimensions("600,400"), 500.0), vec![300.0, 200.0]);
        // No relative: scale up to fill.
        assert_eq!(to_pixels(&parse_dimensions("100,100"), 400.0), vec![200.0, 200.0]);
    }

    #[test]
    fn segments_cover_the_axis() {
        let s = segments(&parse_dimensions("150,*"), 0.0, 800.0, 6.0);
        assert_eq!(s, vec![(0.0, 150.0), (156.0, 644.0)]);
    }
}
