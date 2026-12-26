//! How far elements' own contents are scrolled (CSSOM View §6 `scrollTop`). Like focus this is
//! state of the element, not of its layout box, which each layout makes anew. What it means is
//! up to the layout: whether the element scrolls, and how far.

use std::collections::HashMap;

use crate::{Document, NodeId};

#[derive(Debug, Clone, Default)]
pub(crate) struct ScrollState {
    /// The elements that aren't where they began, and how far to the right and down they are.
    offsets: HashMap<NodeId, (f64, f64)>,
    changes: u64,
}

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

    /// Elements that leave the document lose their boxes, and with them their positions.
    pub(crate) fn scrolls_after_remove(&mut self, root: NodeId) {
        if self.scroll_state.offsets.is_empty() {
            return;
        }
        let gone: Vec<NodeId> = self
            .scroll_state
            .offsets
            .keys()
            .copied()
            .filter(|&n| std::iter::successors(Some(n), |&a| self.flat_parent(a)).any(|a| a == root))
            .collect();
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
}
