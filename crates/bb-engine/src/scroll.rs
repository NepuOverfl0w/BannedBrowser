//! Elements that scroll their own overflow, as the user and scripts move them: the wheel, what
//! has to be shown in them (the focused element, a match, a fragment), and all that has another
//! place in the page afterwards. The document keeps their positions, which bb-layout applies.

use bb_dom::NodeId;
use bb_layout::BoxId;
use bb_paint::Rect;

use crate::Page;

/// Less than this isn't a move.
const STILL: f32 = 0.01;

impl Page {
    /// Take on where the document says its elements are scrolled to. Returns whether anything
    /// moved.
    pub(crate) fn follow_element_scrolls(&mut self) -> bool {
        if !self.layout.sync_scroll(&self.doc) {
            return false;
        }
        self.rebuild_display();
        self.place_contents();
        true
    }

    /// Scroll element box `id` to `to`, for the user. Returns whether it moves.
    fn scroll_box(&mut self, id: BoxId, to: (f32, f32)) -> bool {
        let b = &self.layout.boxes[id];
        let (Some(n), Some(range)) = (b.node, b.scroll_range) else { return false };
        let to = range.clamp(to);
        if (to.0 - b.scroll.0).abs() <= STILL && (to.1 - b.scroll.1).abs() <= STILL {
            return false;
        }
        self.doc.set_element_scroll(n, (to.0.into(), to.1.into()));
        if let Some(host) = self.page_host() {
            bb_webapi::scroll::element_scrolled_by_user(&host, n);
        }
        true
    }

    /// The wheel over a page point: along each axis, the innermost thing there that can still go
    /// that way does, whether a frame's page, a frame or an element. Returns how far is left for
    /// the page itself to go.
    pub fn scroll_at(&mut self, x: f32, y: f32, dx: f32, dy: f32) -> (f32, f32) {
        let mut left = (dx, dy);
        let mut from = None;
        if let Some((i, lx, ly)) = self.frame_at(x, y) {
            let f = &mut self.frames[i];
            left = f.page.scroll_at(lx, ly, dx, dy);
            if f.scrolling && left.1 != 0.0 {
                let max = (f.page.content_height() - f.rect.h).max(0.0);
                let to = (f.scroll_y + left.1).clamp(0.0, max);
                if (to - f.scroll_y).abs() > STILL {
                    f.scroll_y = to;
                    f.page.set_scroll_offset(0.0, to);
                    left.1 = 0.0;
                }
            }
            from = Some(f.node);
        }
        if left == (0.0, 0.0) || self.layout.scrollers.is_empty() {
            return left;
        }
        let hit = from.or_else(|| bb_layout::hit_test(&self.layout, &self.doc, x, y).node);
        let mut n = hit;
        let id = loop {
            let Some(at) = n else { return left };
            if let Some(&id) = self.layout.node_box.get(&at) {
                break id;
            }
            n = self.doc.flat_parent(at);
        };
        let own = self.layout.boxes[id].scroll_range.is_some().then_some(id);
        let around: Vec<BoxId> = own.into_iter().chain(self.layout.scrollers_around(id)).collect();
        for s in around {
            let (sideways, down) = self.layout.user_scrolls(s);
            let at = self.layout.boxes[s].scroll;
            if sideways && left.0 != 0.0 && self.scroll_box(s, (at.0 + left.0, at.1)) {
                left.0 = 0.0;
                self.layout.sync_scroll(&self.doc);
            }
            let at = self.layout.boxes[s].scroll;
            if down && left.1 != 0.0 && self.scroll_box(s, (at.0, at.1 + left.1)) {
                left.1 = 0.0;
                self.layout.sync_scroll(&self.doc);
            }
        }
        if left != (dx, dy) {
            self.rebuild_display();
            self.place_contents();
        }
        left
    }

    /// The places (page coordinates) where something other than the page may take the wheel:
    /// frames, and elements that the user can scroll.
    pub fn wheel_rects(&self) -> Vec<Rect> {
        let seen = |id: BoxId, r: Rect| self.layout.visible_part(id, r);
        let frames = self.frames.iter().filter(|f| f.rect.w > 0.0 && f.rect.h > 0.0);
        let mut out: Vec<Rect> = frames
            .filter_map(|f| match self.layout.node_box.get(&f.node) {
                Some(&id) => seen(id, f.rect),
                None => Some(f.rect),
            })
            .collect();
        let scrollers = self.layout.scrollers.iter().copied();
        out.extend(
            scrollers
                .filter(|&s| self.layout.user_scrolls(s) != (false, false))
                .filter_map(|s| seen(s, self.layout.scrollport(s))),
        );
        out
    }

    /// Scroll the elements around box `id` for the place in it that `rect` tells to be seen: to
    /// the middle unless it is already, or (`to_start`) to their upper edges.
    pub(crate) fn reveal_in_elements(
        &mut self,
        id: BoxId,
        rect: impl Fn(&Page) -> Option<Rect>,
        to_start: bool,
    ) {
        let own = self.layout.boxes[id].scroll_range.is_some().then_some(id).filter(|_| !to_start);
        let around: Vec<BoxId> = own.into_iter().chain(self.layout.scrollers_around(id)).collect();
        let mut moved = false;
        for s in around {
            let Some(r) = rect(self) else { return };
            let (port, at) = (self.layout.scrollport(s), self.layout.boxes[s].scroll);
            let along = |start: f32, len: f32, port: f32, port_len: f32, to_start: bool| match () {
                _ if to_start => start - port,
                _ if start >= port && start + len <= port + port_len => 0.0,
                _ if len > port_len => start - port,
                _ => start - port - (port_len - len) / 2.0,
            };
            let to = (
                at.0 + along(r.x, r.w, port.x, port.w, false),
                at.1 + along(r.y, r.h, port.y, port.h, to_start),
            );
            if self.scroll_box(s, to) {
                self.layout.sync_scroll(&self.doc);
                moved = true;
            }
        }
        if moved {
            self.rebuild_display();
            self.place_contents();
        }
    }

    /// The same for element `n`.
    pub(crate) fn reveal_node_in_elements(&mut self, n: NodeId, to_start: bool) {
        let Some(&id) = self.layout.node_box.get(&n) else { return };
        let rect = |p: &Page| bb_layout::element_box(&p.layout, &p.doc, n).map(|b| b.border);
        self.reveal_in_elements(id, rect, to_start);
    }

    /// Things in the page have moved without a new layout: the frames and the matches among them.
    pub(crate) fn place_contents(&mut self) {
        for (n, rect) in crate::frames::subdocuments(&self.display_list, self.scroll_y) {
            if let Some(f) = self.frames.iter_mut().find(|f| f.node == n) {
                f.rect = rect;
            }
        }
        self.find_again();
    }

    /// Find the current query's matches where they are now.
    pub(crate) fn find_again(&mut self) {
        if !self.find_query.is_empty() {
            let found = bb_layout::find::find_text(&self.layout, &self.find_query);
            (self.find_boxes, self.find_matches) = found.into_iter().unzip();
        }
    }

    /// Scroll the elements that the active match is in, for it to be seen.
    pub(crate) fn show_match(&mut self) {
        let Some(&id) = self.find_active.and_then(|a| self.find_boxes.get(a)) else { return };
        self.reveal_in_elements(id, |p| p.find_active_rect(), false);
    }
}
