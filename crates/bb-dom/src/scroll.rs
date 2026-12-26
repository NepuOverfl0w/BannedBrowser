//! How far elements' own contents are scrolled (CSSOM View §6 `scrollTop`). Like focus this is
//! state of the element, not of its layout box, which each layout makes anew. What it means is
//! up to the layout: whether the element scrolls, and how far.

use std::cell::Cell;
use std::collections::HashMap;

use crate::{Document, NodeId};

#[derive(Debug, Clone, Default)]
pub(crate) struct ScrollState {
    /// The elements that aren't where they began, and how far to the right and down they are.
    offsets: HashMap<NodeId, (f64, f64)>,
    changes: u64,
    wheel: Cell<Option<Turning>>,
}

/// Where the wheel has been turning (UI Events §3.4.1 "wheel event transaction").
#[derive(Debug, Clone, Copy)]
struct Turning {
    target: NodeId,
    /// Where the pointer was then, in the viewport.
    at: (f64, f64),
    last: f64,
}

/// The wheel has stopped when it hasn't turned for this long.
const PAUSE_MS: f64 = 500.0;
/// The pointer is still at the same place this near to it (hands shake), in CSS px.
const SLOP: f64 = 10.0;

impl Document {
    /// How far element `id` was last scrolled to the right and down.
    pub fn element_scroll(&self, id: NodeId) -> (f64, f64) {
        self.scroll_state.offsets.get(&id).copied().unwrap_or_default()
    }

    /// Scroll element `id`. No styles depend on that, so it isn't a mutation. Returns whether it
    /// changes anything.
    pub fn set_element_scroll(&mut self, id: NodeId, to: (f64, f64)) -> bool {
        if self.element_scroll(id) == to {
            return false;
        }
        let s = &mut self.scroll_state;
        if to == (0.0, 0.0) {
            s.offsets.remove(&id);
        } else {
            s.offsets.insert(id, to);
        }
        s.changes += 1;
        true
    }

    /// Counts the changes: a layout that has seen as many is up to date.
    pub fn element_scrolls(&self) -> u64 {
        self.scroll_state.changes
    }

    /// The element that the wheel turns for at time `now` (ms), while the pointer is over `hit` at
    /// `at` in the viewport. As long as it keeps turning at one place that stays the element it
    /// began at, so that a page scrolls on when another box arrives under the pointer; unless that
    /// element is gone, or has no box anymore (`shown`).
    pub fn wheel_target(
        &self,
        hit: Option<NodeId>,
        shown: impl Fn(&Document, NodeId) -> bool,
        at: (f64, f64),
        now: f64,
    ) -> Option<NodeId> {
        let same = self.scroll_state.wheel.get().filter(|w| {
            now - w.last < PAUSE_MS
                && (at.0 - w.at.0).abs() <= SLOP
                && (at.1 - w.at.1).abs() <= SLOP
                && shown(self, w.target)
        });
        let turning = match same {
            Some(w) => Some(Turning { last: now, ..w }),
            None => hit.map(|target| Turning { target, at, last: now }),
        };
        self.scroll_state.wheel.set(turning);
        turning.map(|w| w.target)
    }

    /// The wheel stopped: where it turns next is found anew.
    pub fn wheel_stopped(&self) {
        self.scroll_state.wheel.set(None);
    }

    /// Elements that leave the document lose their boxes, and with them their positions.
    pub(crate) fn scrolls_after_remove(&mut self, root: NodeId) {
        let within =
            |d: &Document, n| std::iter::successors(Some(n), |&a| d.flat_parent(a)).any(|a| a == root);
        if self.scroll_state.wheel.get().is_some_and(|w| within(self, w.target)) {
            self.wheel_stopped();
        }
        if self.scroll_state.offsets.is_empty() {
            return;
        }
        let gone: Vec<NodeId> =
            self.scroll_state.offsets.keys().copied().filter(|&n| within(self, n)).collect();
        for n in gone {
            self.scroll_state.offsets.remove(&n);
            self.scroll_state.changes += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Namespace;

    #[test]
    fn positions_go_with_the_element() {
        let mut d = Document::new();
        let outer = d.create_element(Namespace::Html, "div", Vec::new());
        let inner = d.create_element(Namespace::Html, "div", Vec::new());
        d.append_child(Document::ROOT, outer);
        d.append_child(outer, inner);
        assert!(d.set_element_scroll(inner, (0.0, 20.0)));
        assert!(!d.set_element_scroll(inner, (0.0, 20.0)));
        assert_eq!((d.element_scroll(inner), d.element_scrolls()), ((0.0, 20.0), 1));
        d.detach(outer);
        assert_eq!((d.element_scroll(inner), d.element_scrolls()), ((0.0, 0.0), 2));
    }

    #[test]
    fn the_wheel_keeps_its_target_while_it_turns() {
        let mut d = Document::new();
        let [a, b] = [(); 2].map(|_| {
            let e = d.create_element(Namespace::Html, "div", Vec::new());
            d.append_child(Document::ROOT, e);
            e
        });
        let all = |_: &Document, _| true;
        assert_eq!(d.wheel_target(Some(a), all, (5.0, 5.0), 0.0), Some(a));
        assert_eq!(d.wheel_target(Some(b), all, (5.0, 9.0), 400.0), Some(a));
        assert_eq!(d.wheel_target(Some(b), all, (5.0, 5.0), 800.0), Some(a));
        // The pointer moves on; the wheel pauses; the element isn't shown, or leaves.
        assert_eq!(d.wheel_target(Some(b), all, (5.0, 25.0), 900.0), Some(b));
        assert_eq!(d.wheel_target(Some(a), all, (5.0, 25.0), 1400.0), Some(a));
        assert_eq!(d.wheel_target(Some(b), |_, n| n != a, (5.0, 25.0), 1500.0), Some(b));
        d.detach(b);
        d.append_child(Document::ROOT, b);
        assert_eq!(d.wheel_target(Some(a), all, (5.0, 25.0), 1600.0), Some(a));
        assert_eq!(d.wheel_target(None, all, (90.0, 25.0), 1700.0), None);
    }
}
