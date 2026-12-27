//! Where the mouse is, and what it presses: `:hover` and `:active` (HTML §4.16.3), and the events
//! of a click.

use bb_dom::NodeId;
use bb_js::Value;
use bb_webapi::class::C;

use crate::interact::focus_kind;
use crate::Page;

/// The mouse over the page, in the top-level one.
#[derive(Default)]
pub struct Pointer {
    /// Where it is in the viewport.
    at: Option<(f32, f32)>,
    /// What is there may be something else than it was when the mouse came.
    stale: bool,
}

/// A pressed primary button.
pub struct Press {
    /// The element it was pressed over.
    node: Option<NodeId>,
    /// The page of the frame with this container has it.
    frame: Option<NodeId>,
    /// The page didn't cancel pointerdown, which would keep the mouse events from it (Pointer
    /// Events §11).
    mouse: bool,
}

impl Page {
    /// The mouse is at page point `at` now, or left the page. Returns whether the page looks
    /// different.
    pub fn hover(&mut self, at: Option<(f32, f32)>) -> bool {
        self.pointer.at = at.map(|(x, y)| (x, y - self.scroll_y));
        self.hover_over(at)
    }

    /// Where in the viewport the mouse is.
    pub fn pointer(&self) -> Option<(f32, f32)> {
        self.pointer.at
    }

    /// The mouse is over this page already, at `at` in the viewport.
    pub fn take_pointer(&mut self, at: Option<(f32, f32)>) {
        self.pointer = Pointer { at, stale: true };
    }

    /// What is under the mouse may have changed: the page was laid out or scrolled.
    pub(crate) fn moved_under_pointer(&mut self) {
        self.pointer.stale = true;
    }

    /// Whether `refresh_pointer` has something to look at.
    pub fn pointer_is_stale(&self) -> bool {
        self.pointer.at.is_some() && self.has_moved()
    }

    fn has_moved(&self) -> bool {
        self.pointer.stale || self.frames.iter().any(|f| f.page.has_moved())
    }

    fn settled(&mut self) {
        self.pointer.stale = false;
        self.frames.iter_mut().for_each(|f| f.page.settled());
    }

    /// See what is under the mouse now that the page has changed or moved. Returns the page point
    /// it is at, and whether the page looks different.
    pub fn refresh_pointer(&mut self) -> Option<((f32, f32), bool)> {
        let (x, y) = self.pointer.at.filter(|_| self.has_moved())?;
        let at = (x, y + self.scroll_y);
        Some((at, self.hover_over(Some(at))))
    }

    fn hover_over(&mut self, at: Option<(f32, f32)>) -> bool {
        let (mut own, mut inner) = (false, false);
        self.hover_at(at, &mut own, &mut inner);
        if inner {
            // (What that starts in the frames, such as transitions, is their window's.)
            self.with_window(|_| {});
        }
        // Not for the layout this brought: what moves away when it is hovered would come and go.
        self.settled();
        own || inner
    }

    /// The mouse is at page point `at` of this page. Whether that changed styles goes to `own`,
    /// and in the frames to `inner`.
    fn hover_at(&mut self, at: Option<(f32, f32)>, own: &mut bool, inner: &mut bool) {
        let frame = at.and_then(|(x, y)| self.frame_at(x, y));
        let node = match (&frame, at) {
            (Some((i, ..)), _) => Some(self.frames[*i].node),
            (None, Some((x, y))) => self.element_at(x, y),
            (None, None) => None,
        };
        let changed = self.doc.set_hovered(node);
        *own |= self.pointing_changed(&changed, false);
        for i in 0..self.frames.len() {
            let there = frame.filter(|(at, ..)| *at == i).map(|(_, x, y)| (x, y));
            // (Laying out the page again can take frames away.)
            let Some(f) = self.frames.get_mut(i) else { break };
            let (mut a, mut b) = (false, false);
            f.page.hover_at(there, &mut a, &mut b);
            *inner |= a || b;
        }
    }

    /// `:hover` or `:active` match other elements now: style the page again, if that matters.
    fn pointing_changed(&mut self, changed: &[NodeId], active: bool) -> bool {
        let Some(&first) = changed.first() else { return false };
        if !self.layout_ctx.borrow_mut().minds_pointer(&self.doc, changed, active) {
            return false;
        }
        self.mark_state_changed(first);
        self.restyle();
        true
    }

    fn set_pressed(&mut self, n: Option<NodeId>) {
        let changed = self.doc.set_pressed(n);
        if self.pointing_changed(&changed, true) {
            self.script_repaint = true;
        }
    }

    /// The fields of a mouse event at page point (x, y).
    fn mouse_fields(&self, x: f32, y: f32, buttons: f64) -> Vec<(&'static str, Value)> {
        let (sx, sy) = self.page_host().map_or((0.0, 0.0), |h| bb_webapi::scroll::offset(&h));
        vec![
            ("clientX", Value::Number(x as f64 - sx)),
            ("clientY", Value::Number(y as f64 - sy)),
            ("screenX", Value::Number(x.round() as f64)),
            ("screenY", Value::Number(y.round() as f64)),
            ("button", Value::Number(0.0)),
            ("buttons", Value::Number(buttons)),
            ("detail", Value::Number(1.0)),
        ]
    }

    /// The same of a pointer event. The mouse is the primary pointer, with id 1 (Pointer Events
    /// §4.1.1); a pressed button has pressure 0.5, none 0.
    fn pointer_fields(&self, x: f32, y: f32, buttons: f64) -> Vec<(&'static str, Value)> {
        let mut f = self.mouse_fields(x, y, buttons);
        f.extend([
            ("pointerId", Value::Number(1.0)),
            ("pointerType", Value::str("mouse")),
            ("isPrimary", Value::Bool(true)),
            ("pressure", Value::Number(if buttons > 0.0 { 0.5 } else { 0.0 })),
            ("detail", Value::Number(0.0)),
        ]);
        f
    }

    /// The primary button is pressed at a page point: what is there matches `:active` until it is
    /// let go of (`release`), and the page gets pointerdown and mousedown (Pointer Events §11, UI
    /// Events §3.5). (`script_repaint` tells whether the page looks different.)
    pub fn press(&mut self, x: f32, y: f32) {
        self.input_modality(false);
        if self.hover(Some((x, y))) {
            self.script_repaint = true;
        }
        self.press_at(x, y);
    }

    fn press_at(&mut self, x: f32, y: f32) {
        if let Some((i, lx, ly)) = self.frame_at(x, y) {
            self.press = Some(Press { node: None, frame: Some(self.frames[i].node), mouse: false });
            self.in_frame(i, |p| p.press_at(lx, ly));
            return;
        }
        let node = self.element_at(x, y);
        self.press = Some(Press { node, frame: None, mouse: true });
        self.set_pressed(node);
        let (pointer, mouse) = (self.pointer_fields(x, y, 1.0), self.mouse_fields(x, y, 1.0));
        let mut go = true;
        self.with_window(|w| {
            if node.is_none() {
                return;
            }
            go = w.dispatch_ui(C::PointerEvent, "pointerdown", node, true, true, &pointer);
            if go {
                w.dispatch_ui(C::MouseEvent, "mousedown", node, true, true, &mouse);
            }
        });
        if let Some(p) = &mut self.press {
            p.mouse = go;
        }
    }

    /// The button is let go of at a page point: the page gets pointerup and mouseup, and `click`
    /// if that is to be one (UI Events §3.5): at what is around both the element it was pressed
    /// over and this one. A canceled pointerdown suppresses the mouse events but not the click.
    /// Returns whether the browser is to do what a click there does: the page didn't cancel it,
    /// and pressed was the same control or link, if any.
    pub fn release(&mut self, x: f32, y: f32, click: bool) -> bool {
        let Some(press) = self.press.take() else { return false };
        if let Some(container) = press.frame {
            // (The frame has the mouse until then, wherever that is.)
            let Some(i) = self.frames.iter().position(|f| f.node == container) else { return false };
            let (lx, ly) = self.frames[i].inward(x, y);
            let there = self.frame_at(x, y).is_some_and(|(at, ..)| at == i);
            return self.in_frame(i, |p| p.release(lx, ly, click && there));
        }
        self.set_pressed(None);
        let over = self.element_at(x, y);
        let Some(target) = over.or_else(|| self.doc.document_element()) else { return click };
        let same = self.clickable(press.node) == self.clickable(over);
        let around = press.node.filter(|_| click).and_then(|n| self.around_both(n, target));
        let (pointer, mouse) = (self.pointer_fields(x, y, 0.0), self.mouse_fields(x, y, 0.0));
        let mut proceed = click;
        self.with_window(|w| {
            w.dispatch_ui(C::PointerEvent, "pointerup", Some(target), true, true, &pointer);
            if press.mouse {
                w.dispatch_ui(C::MouseEvent, "mouseup", Some(target), true, true, &mouse);
            }
            if around.is_some() {
                proceed = w.dispatch_ui(C::MouseEvent, "click", around, true, true, &mouse);
            }
        });
        proceed && same
    }

    /// The mouse goes to a page point and clicks there; returns what `release` does.
    pub fn script_click(&mut self, x: f32, y: f32) -> bool {
        self.press(x, y);
        self.release(x, y, true)
    }

    /// Nothing is pressed any longer, though the button may be: the keyboard took the focus
    /// elsewhere.
    pub(crate) fn unpress(&mut self) {
        self.set_pressed(None);
        for i in 0..self.frames.len() {
            if self.frames.get(i).is_some_and(|f| f.page.press.is_some()) {
                self.in_frame(i, |p| p.unpress());
            }
        }
    }

    /// The nearest element around both.
    fn around_both(&self, a: NodeId, b: NodeId) -> Option<NodeId> {
        let up = |n: NodeId| std::iter::successors(Some(n), |&n| self.doc.flat_parent(n));
        let of_b: Vec<NodeId> = up(b).collect();
        up(a).find(|n| of_b.contains(n)).filter(|&n| self.doc.node(n).is_element())
    }

    /// The control, label or link that a click at `n` is on.
    fn clickable(&self, n: Option<NodeId>) -> Option<NodeId> {
        let control = |n: NodeId| {
            focus_kind(&self.doc, n).is_some()
                || self.doc.is_html(n, "label")
                || (self.doc.is_disabled(n) && !self.doc.is_html(n, "fieldset"))
        };
        std::iter::successors(n, |&n| self.doc.flat_parent(n)).find(|&n| control(n))
    }
}
