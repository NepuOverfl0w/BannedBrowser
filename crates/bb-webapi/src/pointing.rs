//! The mouse as the test driver moves it: what `:hover` and `:active` match (HTML §4.16.3) where no
//! browser tells. (The browser's own pages do this for themselves: bb-engine's `pointer`.)

use std::rc::Rc;

use crate::host::{Host, NodeRef};

/// The mouse is over `n` of a window's document (and over the containers of the frames that is
/// in), or presses it (`press`), and over or pressing nothing else in the page.
fn point(h: &Host, n: Option<NodeRef>, press: bool) {
    let family = crate::frames::family(h);
    let mut at = Vec::new();
    if let Some(n) = n {
        let window = family.iter().find(|w| w.main() == n.doc).cloned();
        let mut next = window.map(|w| (w, n.id));
        while let Some((w, id)) = next {
            next = crate::frames::parent_of(&w).filter(|_| !press);
            at.push((w, id));
        }
    }
    for w in family {
        let id = at.iter().find(|(x, _)| Rc::ptr_eq(x, &w)).map(|(_, id)| *id);
        let mut docs = w.docs.borrow_mut();
        let Some(d) = docs.get_mut(w.main() as usize) else { continue };
        let changed = if press { d.set_pressed(id) } else { d.set_hovered(id) };
        if let Some(&first) = changed.first() {
            d.mark_style_dirty(first);
        }
    }
}

/// `__bbTestDriver(target, ":hover", init)`: the mouse is over an element, at a place in its
/// window's viewport; `":active"`: it presses it, or nothing (any other target).
pub(crate) fn driver(h: &Host, n: Option<NodeRef>, press: bool, at: (f64, f64)) {
    if !press {
        for w in crate::frames::family(h) {
            w.pointer.set(None);
        }
        h.pointer.set(Some(at));
    }
    point(h, n, press);
}

impl crate::Window {
    /// See what is under the test driver's mouse now, before a rendering update: the page may
    /// have changed.
    pub fn refresh_pointer(&self) {
        for w in crate::frames::family(&self.host) {
            let Some((x, y)) = w.pointer.get() else { continue };
            let hit = crate::css::element_at(&w, x, y);
            let before = w.docs.borrow()[w.main() as usize].hovered();
            if hit != before {
                point(&w, hit.map(|id| NodeRef { doc: w.main(), id }), false);
            }
        }
    }
}
