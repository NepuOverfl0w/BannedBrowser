//! Where the mouse is, and what it presses: `:hover` and `:active` (HTML §4.16.3), the events that
//! scripts get of it (bb-webapi's `pointer` module), and what the browser does then.

use std::rc::Rc;

use bb_dom::NodeId;
use bb_webapi::pointer::{Input, Released, MOUSE};
use bb_webapi::Host;

pub use bb_webapi::pointer::{Hears as HearsMouse, Keys};

use crate::interact::focus_kind;
use crate::Page;

/// The mouse over the page, in the top-level one.
#[derive(Default)]
pub struct Pointer {
    /// Where it is in the viewport.
    at: Option<(f32, f32)>,
    /// What is there may be something else than it was when the mouse came.
    stale: bool,
    last: Mouse,
    /// Something had captured it when `:hover` was brought up to date.
    captured: bool,
}

/// What else there is to tell of the mouse.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Mouse {
    /// The button that is pressed or let go of: 0 the primary one, 1 the middle, 2 the secondary
    /// (`MouseEvent.button`).
    pub button: i16,
    /// Where it is on the screen, in CSS px.
    pub screen: (f64, f64),
    pub keys: Keys,
    /// When, in ms of any clock that only goes forward.
    pub time: f64,
}

/// A pressed button.
pub struct Press {
    button: i16,
    /// The element it was pressed over.
    node: Option<NodeId>,
    /// The page of the frame with this container has it.
    frame: Option<NodeId>,
}

/// The window and its element that has captured the mouse.
type Captured = Option<(Rc<Host>, NodeId)>;

impl Page {
    /// The mouse is at page point `at` now, or left the page. Returns whether the page looks
    /// different.
    pub fn hover(&mut self, at: Option<(f32, f32)>) -> bool {
        self.mouse_moved(at, at.is_some(), &Mouse::default())
    }

    /// The mouse is at page point `at` now. Without `over` it is no longer over the page, unless
    /// it has a button pressed there: then it is outside of it. Returns whether the page looks
    /// different, besides what its scripts did (`script_repaint`).
    pub fn mouse_moved(&mut self, at: Option<(f32, f32)>, over: bool, m: &Mouse) -> bool {
        let was = self.pointer.at;
        let to = at.map(|(x, y)| (x, y - self.scroll_y)).or(was);
        let stays = over || !self.press.is_empty();
        self.pointer.at = to.filter(|_| stays);
        self.pointer.last = *m;
        let mut changed = self.hover_over(at.filter(|_| over));
        let Some(to) = to.filter(|_| stays || was.is_some()) else { return changed };
        let input = self.input(to, m);
        self.with_window(|w| if stays { w.pointer_moved(&input) } else { w.pointer_left(&input) });
        changed |= self.follow_capture();
        self.settled();
        changed
    }

    /// What events of the mouse scripts in the page and its frames listen to.
    pub fn hears_mouse(&self) -> HearsMouse {
        self.page_host().map_or(HearsMouse::default(), |h| bb_webapi::pointer::heard(&h))
    }

    /// The mouse at `at` in the viewport, for scripts.
    fn input(&self, (x, y): (f32, f32), m: &Mouse) -> Input {
        // (What scripts take for the scroll position is what they know of it.)
        let sy = self.page_host().map_or(0.0, |h| bb_webapi::scroll::offset(&h).1);
        let at = (f64::from(x), f64::from(y) + f64::from(self.scroll_y) - sy);
        Input::mouse(at, m.screen, m.button, m.keys, m.time)
    }

    /// Where in the viewport the mouse is.
    pub fn pointer(&self) -> Option<(f32, f32)> {
        self.pointer.at
    }

    /// The mouse is over this page already, at `at` in the viewport.
    pub fn take_pointer(&mut self, at: Option<(f32, f32)>) {
        self.pointer = Pointer { at, stale: true, ..Pointer::default() };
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
        let mut changed = self.hover_over(self.is_in_view(at).then_some(at));
        let input = self.input((x, y), &self.pointer.last);
        self.with_window(|w| w.pointer_stayed(&input));
        changed |= self.follow_capture();
        self.settled();
        Some((at, changed))
    }

    fn is_in_view(&self, (x, y): (f32, f32)) -> bool {
        let (w, h) = self.config.viewport;
        (0.0..w).contains(&x) && (0.0..h).contains(&(y - self.scroll_y))
    }

    /// What has captured the mouse, or does from its next event on (Pointer Events §4.1.3).
    fn captured(&self) -> Captured {
        self.page_host().and_then(|h| bb_webapi::pointer::captured(&h, MOUSE))
    }

    /// The listeners that ran may have captured the mouse, or let it go.
    fn follow_capture(&mut self) -> bool {
        if self.pointer.captured == self.captured().is_some() {
            return false;
        }
        let at = self.pointer.at.map(|(x, y)| (x, y + self.scroll_y));
        self.hover_over(at.filter(|&at| self.is_in_view(at)))
    }

    fn hover_over(&mut self, at: Option<(f32, f32)>) -> bool {
        let (mut own, mut inner) = (false, false);
        let captured = self.captured();
        self.pointer.captured = captured.is_some();
        self.hover_at(at, &captured, &mut own, &mut inner);
        if inner {
            // (What that starts in the frames, such as transitions, is their window's.)
            self.with_window(|_| {});
        }
        // Not for the layout this brought: what moves away when it is hovered would come and go.
        self.settled();
        own || inner
    }

    /// The mouse is at page point `at` of this page, or what has captured it is in there. Whether
    /// that changed styles goes to `own`, and in the frames to `inner`.
    fn hover_at(&mut self, at: Option<(f32, f32)>, captured: &Captured, own: &mut bool, inner: &mut bool) {
        let host = self.page_host();
        let here = captured.as_ref().filter(|(w, _)| host.is_some_and(|h| Rc::ptr_eq(w, &h)));
        let frame = match (captured, at) {
            (Some(_), _) if here.is_some() => None,
            (Some((w, _)), _) => self.frames.iter().position(|f| f.page.has_window(w)).map(|i| (i, None)),
            (None, Some((x, y))) => self.frame_at(x, y).map(|(i, x, y)| (i, Some((x, y)))),
            (None, None) => None,
        };
        let node = match (&frame, here, at) {
            (Some((i, _)), ..) => Some(self.frames[*i].node),
            (_, Some((_, n)), _) => {
                Some(*n).filter(|n| n.index() < self.doc.len() && self.doc.is_connected(*n))
            }
            (_, _, Some((x, y))) if captured.is_none() => self.element_at(x, y),
            _ => None,
        };
        let changed = self.doc.set_hovered(node);
        *own |= self.pointing_changed(&changed, false);
        for i in 0..self.frames.len() {
            let (at, captured) = match frame {
                Some((there, at)) if there == i => (at, captured),
                _ => (None, &None),
            };
            // (Laying out the page again can take frames away.)
            let Some(f) = self.frames.get_mut(i) else { break };
            let (mut a, mut b) = (false, false);
            f.page.hover_at(at, captured, &mut a, &mut b);
            *inner |= a || b;
        }
    }

    /// The frame whose window is `w`, as a path from this page.
    pub(crate) fn path_to(&self, w: &Rc<Host>) -> Option<Vec<usize>> {
        if self.page_host().is_some_and(|h| Rc::ptr_eq(&h, w)) {
            return Some(Vec::new());
        }
        self.frames.iter().enumerate().find_map(|(i, f)| {
            let mut path = f.page.path_to(w)?;
            path.insert(0, i);
            Some(path)
        })
    }

    /// Whether `w` is the window of this page or of a frame in it.
    fn has_window(&self, w: &Rc<Host>) -> bool {
        self.page_host().is_some_and(|h| Rc::ptr_eq(&h, w))
            || self.frames.iter().any(|f| f.page.has_window(w))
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
        self.active_changed(&changed);
    }

    /// The Space key is held on `n`, or on nothing.
    pub(crate) fn set_held(&mut self, n: Option<NodeId>) {
        self.held = n;
        let changed = self.doc.set_held(n);
        self.active_changed(&changed);
    }

    fn active_changed(&mut self, changed: &[NodeId]) {
        if self.pointing_changed(changed, true) {
            self.script_repaint = true;
        }
    }

    /// Button `m.button` is pressed at a page point. What is there matches `:active` until the
    /// primary one is let go of (`release`), the page gets the events of it (Pointer Events §11, UI
    /// Events §3.5), and unless it cancels mousedown, what is there gets the focus. Returns whether
    /// to show the context menu. (`script_repaint` tells whether the page looks different.)
    pub fn press(&mut self, x: f32, y: f32, m: &Mouse) -> bool {
        self.input_modality(false);
        let to = (x, y - self.scroll_y);
        (self.pointer.at, self.pointer.last) = (Some(to), *m);
        self.script_repaint |= self.hover_over(Some((x, y)));
        self.press_at(x, y, m.button);
        let input = self.input(to, m);
        let mut pressed = bb_webapi::pointer::Pressed { focus: true, menu: m.button == 2 };
        self.with_window(|w| pressed = w.pointer_pressed(&input));
        // (That was for what was there.)
        if pressed.focus && self.is_pressed(m.button) {
            self.script_repaint |= self.focus_at(x, y);
        }
        self.script_repaint |= self.follow_capture();
        self.settled();
        pressed.menu
    }

    fn is_pressed(&self, button: i16) -> bool {
        self.press.iter().any(|p| p.button == button)
    }

    fn press_at(&mut self, x: f32, y: f32, button: i16) {
        self.press.retain(|p| p.button != button);
        if let Some((i, lx, ly)) = self.frame_at(x, y) {
            self.press.push(Press { button, node: None, frame: Some(self.frames[i].node) });
            self.frames[i].page.press_at(lx, ly, button);
            return;
        }
        let node = self.element_at(x, y);
        self.press.push(Press { button, node, frame: None });
        if button == 0 {
            self.set_pressed(node);
        }
    }

    /// Button `m.button` is let go of at a page point: the page gets the events of that, and with
    /// `click` those of a click, if it is one: at what is around both the element it was pressed
    /// over and this one, or what has captured the mouse. Returns whether the browser is to do what
    /// a click there does (`activate_at`): the page didn't cancel it, and pressed was the same
    /// control or link, if any.
    pub fn release(&mut self, x: f32, y: f32, m: &Mouse, click: bool) -> bool {
        let to = (x, y - self.scroll_y);
        (self.pointer.at, self.pointer.last) = (Some(to), *m);
        let was = self.is_pressed(m.button);
        let same = self.release_at(Some((x, y)), m.button);
        let input = self.input(to, m);
        let mut done = Released { go: click, act: None };
        self.with_window(|w| done = w.pointer_released(&input, click && was));
        self.clicked = done.act;
        self.script_repaint |= self.follow_capture();
        self.settled();
        done.go && was && (same || self.clicked.is_some())
    }

    /// The button isn't pressed any longer. Returns whether (x, y) is on the same control or link
    /// as it was pressed over, if any.
    fn release_at(&mut self, at: Option<(f32, f32)>, button: i16) -> bool {
        let Some(i) = self.press.iter().position(|p| p.button == button) else { return false };
        let press = self.press.remove(i);
        let frame = at.and_then(|(x, y)| self.frame_at(x, y));
        if let Some(container) = press.frame {
            let Some(i) = self.frames.iter().position(|f| f.node == container) else { return false };
            let there = frame.filter(|(at, ..)| *at == i).map(|(_, x, y)| (x, y));
            return self.frames[i].page.release_at(there, button);
        }
        if button == 0 {
            self.set_pressed(None);
        }
        let over = at.filter(|_| frame.is_none()).and_then(|(x, y)| self.element_at(x, y));
        at.is_some() && self.clickable(press.node) == self.clickable(over)
    }

    /// The mouse goes to a page point and clicks there; returns what `release` does.
    pub fn script_click(&mut self, x: f32, y: f32) -> bool {
        self.press(x, y, &Mouse::default());
        self.release(x, y, &Mouse::default(), true)
    }

    /// Nothing is `:active` any longer, though the button may be pressed: the keyboard took the
    /// focus elsewhere.
    pub(crate) fn unpress(&mut self) {
        self.set_pressed(None);
        for i in 0..self.frames.len() {
            if self.frames.get(i).is_some_and(|f| !f.page.press.is_empty()) {
                self.in_frame(i, |p| p.unpress());
            }
        }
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
