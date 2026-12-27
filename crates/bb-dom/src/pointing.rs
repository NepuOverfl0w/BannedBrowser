//! What the mouse points at and presses: the elements that `:hover` and `:active` match (HTML
//! §4.16.3).
//!
//! Only the innermost element is kept. The elements around it follow from the tree as it is when
//! they are asked for, so what changes that (a removal, a move, a popover that leaves the top
//! layer) changes them, too.

use std::cell::RefCell;

use crate::{Document, NodeFlags, NodeId};

#[derive(Clone, Debug, Default)]
pub(crate) struct Pointing {
    hovered: Option<NodeId>,
    pressed: Option<NodeId>,
    /// The elements that match `:hover` and `:active`, in this generation of the document.
    chains: RefCell<Option<(u64, [Vec<NodeId>; 2])>>,
}

impl Document {
    /// The innermost element that the mouse is over.
    pub fn hovered(&self) -> Option<NodeId> {
        self.pointing.hovered
    }

    /// The innermost element that is "being actively pointed at": the mouse was pressed over it,
    /// and hasn't been let go of.
    pub fn pressed(&self) -> Option<NodeId> {
        self.pointing.pressed
    }

    /// The mouse is over `n` now. Returns the elements that match `:hover` from now on or no
    /// longer do; if a style depends on that, one of them is to be marked
    /// ([`Document::mark_style_dirty`]).
    pub fn set_hovered(&mut self, n: Option<NodeId>) -> Vec<NodeId> {
        if self.pointing.hovered == n {
            return Vec::new();
        }
        self.repoint(0, |p| p.hovered = n)
    }

    /// The mouse is pressed over `n`, or let go of; the same as [`Document::set_hovered`] for
    /// `:active`.
    pub fn set_pressed(&mut self, n: Option<NodeId>) -> Vec<NodeId> {
        if self.pointing.pressed == n {
            return Vec::new();
        }
        self.repoint(1, |p| p.pressed = n)
    }

    fn repoint(&mut self, which: usize, set: impl FnOnce(&mut Pointing)) -> Vec<NodeId> {
        let before = self.pointed_chain(which);
        set(&mut self.pointing);
        *self.pointing.chains.borrow_mut() = None;
        let after = self.pointed_chain(which);
        let only = |a: &[NodeId], b: &[NodeId]| -> Vec<NodeId> {
            a.iter().filter(|n| !b.contains(n)).copied().collect()
        };
        let mut changed = only(&before, &after);
        changed.extend(only(&after, &before));
        changed
    }

    /// Whether `n` matches `:hover`.
    pub fn is_hovered(&self, n: NodeId) -> bool {
        self.pointing.hovered.is_some() && self.in_chain(0, n)
    }

    /// Whether `n` matches `:active`.
    pub fn is_active(&self, n: NodeId) -> bool {
        self.pointing.pressed.is_some() && self.in_chain(1, n)
    }

    fn in_chain(&self, which: usize, n: NodeId) -> bool {
        let mut chains = self.pointing.chains.borrow_mut();
        if chains.as_ref().is_none_or(|(g, _)| *g != self.generation) {
            *chains = Some((self.generation, [self.pointed_chain(0), self.pointed_chain(1)]));
        }
        chains.as_ref().is_some_and(|(_, c)| c[which].contains(&n))
    }

    /// The element that is pointed at, the flat tree ancestors of it, and the labeled controls of
    /// the labels among them. (What is in the top layer isn't seen in its ancestors, and they
    /// don't count: Selectors 4 §9.2.)
    fn pointed_chain(&self, which: usize) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut cur = [self.pointing.hovered, self.pointing.pressed][which];
        while let Some(n) = cur.filter(|&n| self.node(n).is_element()) {
            out.push(n);
            if self.is_html(n, "label") {
                out.extend(self.labeled_control(n));
            }
            let top = NodeFlags::POPOVER_OPEN | NodeFlags::MODAL | NodeFlags::FULLSCREEN;
            cur = if self.node(n).flags.intersects(top) { None } else { self.flat_parent(n) };
        }
        out
    }

    /// `root` is about to be removed: what was pointed at in it is no longer, but its parent.
    pub(crate) fn pointing_before_remove(&mut self, root: NodeId) {
        let p = &self.pointing;
        if p.hovered.is_none() && p.pressed.is_none() {
            return;
        }
        let up = self.flat_parent(root).filter(|&n| self.node(n).is_element());
        let left = |n: Option<NodeId>| {
            if n.is_some_and(|n| self.is_shadow_including_inclusive_ancestor(root, n)) {
                up
            } else {
                n
            }
        };
        let (hovered, pressed) = (left(p.hovered), left(p.pressed));
        (self.pointing.hovered, self.pointing.pressed) = (hovered, pressed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `<html><body><label><b></b><input></label></body></html>`
    fn doc() -> (Document, [NodeId; 5]) {
        let mut d = Document::new();
        let [html, body, label, b, input] =
            ["html", "body", "label", "b", "input"].map(|n| d.create_html_element(n));
        for (parent, child) in
            [(Document::ROOT, html), (html, body), (body, label), (label, b), (label, input)]
        {
            d.append_child(parent, child);
        }
        (d, [html, body, label, b, input])
    }

    #[test]
    fn ancestors_and_labeled_controls_are_hovered() {
        let (mut d, [html, body, label, b, input]) = doc();
        let mut changed = d.set_hovered(Some(b));
        changed.sort_by_key(|n| n.0);
        assert_eq!(changed, [html, body, label, b, input]);
        assert!(d.is_hovered(input) && !d.is_active(b));
        assert_eq!(d.set_hovered(Some(b)), []);
        let mut changed = d.set_hovered(Some(body));
        changed.sort_by_key(|n| n.0);
        assert_eq!(changed, [label, b, input]);
        assert!(d.is_hovered(html) && !d.is_hovered(label));
    }

    #[test]
    fn what_is_removed_is_no_longer_pointed_at() {
        let (mut d, [_, body, label, b, _]) = doc();
        d.set_hovered(Some(b));
        d.set_pressed(Some(b));
        d.detach(label);
        assert_eq!((d.hovered(), d.pressed()), (Some(body), Some(body)));
        assert!(!d.is_hovered(b) && !d.is_active(label) && d.is_active(body));
    }

    #[test]
    fn the_top_layer_ends_the_chain() {
        let (mut d, [html, body, label, b, _]) = doc();
        d.set_hovered(Some(b));
        assert!(d.is_hovered(body));
        d.set_flag(label, NodeFlags::POPOVER_OPEN, true);
        assert!(d.is_hovered(label) && !d.is_hovered(body) && !d.is_hovered(html));
        d.set_flag(label, NodeFlags::POPOVER_OPEN, false);
        assert!(d.is_hovered(html));
    }
}
