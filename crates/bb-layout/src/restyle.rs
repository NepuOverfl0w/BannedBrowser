//! New styles for boxes that stay where they are: when only colors and the like change (most
//! `:hover` rules, many animations), the page needn't be laid out again.

use std::rc::Rc;

use bb_style::{ComputedStyle, StyleMap};
use rustc_hash::FxHashMap;

use crate::tree::{LayoutTree, LineItem};

impl LayoutTree {
    /// The tree was made of the styles `old`, of a document that is as it was: take on `new`, if
    /// that is how it would be laid out with them. Returns whether it did; if not, nothing changes.
    pub fn restyle(&mut self, old: &StyleMap, new: &StyleMap) -> bool {
        if old.root_dark != new.root_dark {
            return false;
        }
        let Some(pairs) = old.pairs(new) else { return false };
        if !pairs.iter().all(|(a, b)| a.same_layout(b)) {
            return false;
        }
        // What is translucent flattens what is in it, which can be elsewhere then (CSS Transforms 2
        // §4.1.1).
        if self.has_transforms && pairs.iter().any(|(a, b)| (a.opacity < 1.0) != (b.opacity < 1.0)) {
            return false;
        }
        // What becomes of each style, whose boxes and lines share it.
        let mut now: FxHashMap<*const ComputedStyle, Rc<ComputedStyle>> =
            pairs.iter().map(|(a, b)| (Rc::as_ptr(a), Rc::clone(b))).collect();
        // Parents come first: anonymous boxes inherit from them.
        let mut stack = vec![self.root];
        let mut order = Vec::with_capacity(self.boxes.len());
        while let Some(id) = stack.pop() {
            order.push(id);
            stack.extend(self.boxes[id].children.iter().rev());
        }
        for &id in &order {
            let b = &self.boxes[id];
            let was = b.style.clone();
            let style = match (now.get(&Rc::as_ptr(&was)), b.node, b.parent) {
                (Some(s), ..) => s.clone(),
                // Its own box in the wrapper of an inline table or flex container: see `build`.
                (None, Some(n), _) if new.get(n).is_some() => {
                    let of = new.get(n).expect("a style");
                    let mut s = (*was).clone();
                    if b.anonymous {
                        s.take_inherited_paint(of);
                    } else {
                        s.take_paint(of);
                    }
                    Rc::new(s)
                }
                (None, _, Some(p)) => {
                    let mut s = (*was).clone();
                    s.take_inherited_paint(&self.boxes[p].style);
                    Rc::new(s)
                }
                (None, _, None) => was.clone(),
            };
            now.insert(Rc::as_ptr(&was), style.clone());
            let marker = b.marker.as_ref().map(|m| {
                now.get(&Rc::as_ptr(&m.style)).cloned().unwrap_or_else(|| {
                    let mut s = (*m.style).clone();
                    s.take_inherited_paint(&style);
                    Rc::new(s)
                })
            });
            let b = &mut self.boxes[id];
            if let (Some(m), Some(style)) = (&mut b.marker, marker) {
                m.style = style;
            }
            if style.background != was.background && !b.anonymous {
                // (None of them is an image that is loaded.)
                b.bg_images = vec![None; style.background.len()];
            }
            b.style = style;
        }
        for id in order {
            for item in self.boxes[id].lines.iter_mut().flat_map(|l| &mut l.items) {
                if let LineItem::Text { style, .. } = item {
                    if let Some(s) = now.get(&Rc::as_ptr(style)) {
                        *style = s.clone();
                    }
                }
            }
        }
        self.canvas_background = new.canvas_background;
        true
    }
}
