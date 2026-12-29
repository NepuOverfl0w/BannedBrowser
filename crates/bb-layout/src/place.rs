//! Where boxes are in the page once relative positions, scrolling and transforms are applied to
//! what layout made (CSS Transforms 1 §3, CSS Transforms 2 §4).
//!
//! A box keeps the coordinates that it was laid out with. Its [`Place`] says how far those are
//! moved, and, inside of what is turned, scaled or seen in perspective, which [`Space`] that is in.

use std::rc::Rc;

use bb_css::matrix::Mat;
use bb_dom::NodeId;
use bb_paint::{Plane, Point, Rect};

use crate::tree::*;

/// What a transformed box, and what is in it, is drawn on.
#[derive(Debug)]
pub struct Space {
    /// Where the plane of the 3D rendering context it is in is seen in the page.
    base: Plane,
    /// Its place in that context.
    local: Mat,
    /// The two together.
    plane: Plane,
    /// The way back; None if it is seen from its edge.
    back: Option<Plane>,
}

/// The points of a matrix that have no depth, and where they are seen from the front.
fn plane_of(m: &Mat) -> Plane {
    let m = &m.m;
    Plane { m: [0, 1, 3].map(|r| [m[0][r], m[1][r], m[3][r]]) }
}

impl Space {
    fn new(base: Plane, local: Mat) -> Space {
        let plane = base.after(&plane_of(&local));
        Space { base, local, plane, back: plane.inverse() }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Place {
    /// How far it is from where it was laid out: in the page, or in its space.
    pub off: (f32, f32),
    space: Option<Rc<Space>>,
    /// The perspective that what is directly in it is seen in: how far away from, and the point.
    perspective: Option<(f64, (f32, f32))>,
}

impl Place {
    fn at(off: (f32, f32)) -> Place {
        Place { off, ..Place::default() }
    }

    /// Where its space is seen in the page, if it has one.
    pub fn plane(&self) -> Option<&Plane> {
        self.space.as_deref().map(|s| &s.plane)
    }

    /// The corners of what is seen of a rectangle in it, in the page.
    pub fn quad(&self, r: &Rect) -> Vec<Point> {
        let r = r.translate(self.off.0, self.off.1);
        self.plane().unwrap_or(&Plane::IDENTITY).map_quad(&r)
    }

    /// The rectangle around that; an empty one where nothing is seen.
    pub fn rect(&self, r: &Rect) -> Rect {
        let moved = r.translate(self.off.0, self.off.1);
        match self.plane() {
            Some(p) => p.map_rect(&moved).unwrap_or_default(),
            None => moved,
        }
    }

    /// The point of it that is seen at (x, y) in the page.
    pub fn local(&self, x: f32, y: f32) -> Option<(f32, f32)> {
        let p = match &self.space {
            Some(s) => s.back?.map(x, y)?,
            None => Point::new(x, y),
        };
        Some((p.x - self.off.0, p.y - self.off.1))
    }

    /// The mapping from the page to it, moved by (x, y).
    pub fn back(&self, x: f32, y: f32) -> Option<Plane> {
        let back = match &self.space {
            Some(s) => s.back?,
            None => Plane::IDENTITY,
        };
        let by = |a: f32, b: f32| -f64::from(a) - f64::from(b);
        Some(Plane::translate(by(self.off.0, x), by(self.off.1, y)).after(&back))
    }

    /// How near what is seen at (x, y) in the page is, in its 3D rendering context.
    pub fn depth(&self, x: f32, y: f32) -> f64 {
        let Some(s) = &self.space else { return 0.0 };
        let Some(p) = s.back.and_then(|b| b.map(x, y)) else { return 0.0 };
        let (x, y, m) = (f64::from(p.x), f64::from(p.y), &s.local.m);
        let of = |r: usize| m[0][r] * x + m[1][r] * y + m[3][r];
        of(2) / of(3)
    }

    /// Whether it is its back that is seen (CSS Transforms 2 §4.4).
    pub fn is_turned_over(&self) -> bool {
        self.space.as_ref().is_some_and(|s| s.local.shows_back())
    }

    /// Without the depth it has: what is in it is on its plane.
    fn flattened(mut self) -> Place {
        if let Some(s) = self.space.as_ref().filter(|s| !s.local.is_identity()) {
            self.space =
                Some(Rc::new(Space { base: s.plane, local: Mat::IDENTITY, plane: s.plane, back: s.back }));
        }
        self
    }
}

fn moved(m: &Mat, (x, y): (f32, f32)) -> Mat {
    m.mul(&Mat::translate(x.into(), y.into(), 0.0))
}

/// `m` around a point.
fn around(m: &Mat, (x, y): (f32, f32)) -> Mat {
    moved(&Mat::translate(x.into(), y.into(), 0.0).mul(m), (-x, -y))
}

impl LayoutTree {
    /// Work out how each box is transformed. All of them are laid out.
    pub(crate) fn find_transforms(&mut self) {
        for b in &mut self.boxes {
            let Some(t) = b.transforms().cloned() else { continue };
            self.has_transforms = true;
            if !t.any() {
                continue;
            }
            let ((dx, dy), size) = b.used().reference(t.reference);
            let m = t.matrix(size);
            let (x, y, z) = (t.origin.0.resolve(size.0), t.origin.1.resolve(size.1), t.origin.2);
            let mut only_moved = m;
            (only_moved.m[3][0], only_moved.m[3][1]) = (0.0, 0.0);
            if only_moved.is_identity() {
                b.shift = (m.m[3][0] as f32, m.m[3][1] as f32);
                continue;
            }
            let deep = |z: f64, m: &Mat| match z {
                0.0 => *m,
                z => Mat::translate(0.0, 0.0, z).mul(m).mul(&Mat::translate(0.0, 0.0, -z)),
            };
            b.matrix = Some(Rc::new(around(&deep(z, &m), (b.x + dx + x, b.y + dy + y))));
        }
    }

    /// The box around `id` that comes from an element.
    fn parent_element(&self, id: BoxId) -> Option<BoxId> {
        std::iter::successors(self.boxes[id].parent, |&p| self.boxes[p].parent)
            .find(|&p| !self.boxes[p].anonymous)
    }

    /// Whether what is directly in box `id` shares its 3D rendering context (CSS Transforms 2 §4.1,
    /// with the grouping properties of §4.1.1 that there are).
    pub fn preserves_3d(&self, id: BoxId) -> bool {
        let b = &self.boxes[id];
        b.transforms().is_some_and(|t| t.preserve_3d) && b.style.opacity >= 1.0 && !self.clips(id)
    }

    /// Whether box `id` is in the 3D rendering context of the element around it.
    pub fn joins_3d(&self, id: BoxId) -> bool {
        self.has_transforms && self.parent_element(id).is_some_and(|p| self.preserves_3d(p))
    }

    /// Whether it is an item of a flex or grid container. Those are painted like inline blocks (CSS
    /// Flexbox 1 §4, CSS Grid 2 §6).
    pub fn is_item(&self, id: BoxId) -> bool {
        let b = &self.boxes[id];
        !matches!(b.kind, BoxKind::Text(_) | BoxKind::LineBreak)
            && b.parent.is_some_and(|p| matches!(self.boxes[p].kind, BoxKind::Flex | BoxKind::Grid))
    }

    /// Whether it is painted as a stacking context (or as if it were one).
    pub fn is_stacking(&self, id: BoxId) -> bool {
        let b = &self.boxes[id];
        b.is_stacking() || b.transforms().is_some_and(|t| t.hides_back) && self.joins_3d(id)
    }

    /// Whether box `id`, which is at `place`, isn't seen since that shows its back.
    pub fn hides_back(&self, id: BoxId, place: &Place) -> bool {
        self.boxes[id].transforms().is_some_and(|t| t.hides_back) && place.is_turned_over()
    }

    /// The place of box `id`, if the contents of its parent are at `outer`.
    pub fn place_in(&self, id: BoxId, outer: &Place) -> Place {
        if self.is_absolute(id) {
            return self.place(id);
        }
        self.step(id, outer)
    }

    /// The place of box `id`, if the contents of what it moves along with are at `outer`.
    pub(crate) fn step(&self, id: BoxId, outer: &Place) -> Place {
        let b = &self.boxes[id];
        let off = (outer.off.0 + b.rel_offset.0 + b.shift.0, outer.off.1 + b.rel_offset.1 + b.shift.1);
        if b.anonymous {
            return Place { off, ..outer.clone() };
        }
        let t = b.transforms().filter(|_| self.has_transforms);
        if t.is_none() && outer.perspective.is_none() {
            return Place { off, space: outer.space.clone(), perspective: None };
        }
        // Perspective, and depth, are only for what is directly in the box that gives them.
        let direct = self.parent_element(id) == self.container_element(id);
        let outer = if direct { outer.clone() } else { outer.clone().flattened() };
        let perspective = outer.perspective.filter(|_| direct && t.is_some());
        if b.matrix.is_none() && perspective.is_none() {
            return Place { off, space: outer.space, perspective: None };
        }
        let (base, mut local) = match outer.space {
            Some(s) => (s.base, s.local),
            None => (Plane::IDENTITY, Mat::IDENTITY),
        };
        if let Some((far, at)) = perspective {
            local = local.mul(&around(&Mat::perspective(Some(far)), at));
        }
        local = moved(&local, off);
        if let Some(m) = &b.matrix {
            local = local.mul(m);
        }
        Place { off: (0.0, 0.0), space: Some(Rc::new(Space::new(base, local))), perspective: None }
    }

    fn container_element(&self, id: BoxId) -> Option<BoxId> {
        let c = self.container(id)?;
        if self.boxes[c].anonymous {
            self.parent_element(c)
        } else {
            Some(c)
        }
    }

    /// The place of what is in box `id`, which is itself at `place`.
    pub fn contents(&self, id: BoxId, place: &Place) -> Place {
        let mut inner = self.unscrolled_contents(id, place);
        inner.off = self.scrolled(id, inner.off);
        inner
    }

    /// The same as if it weren't scrolled.
    pub(crate) fn unscrolled_contents(&self, id: BoxId, place: &Place) -> Place {
        let b = &self.boxes[id];
        if !self.has_transforms || b.anonymous {
            return place.clone();
        }
        let mut inner = if self.preserves_3d(id) { place.clone() } else { place.clone().flattened() };
        inner.perspective = b.transforms().and_then(|t| {
            let ((dx, dy), size) = b.used().reference(t.reference);
            let (x, y) = &t.perspective_origin;
            let at = (b.x + dx + x.resolve(size.0) + place.off.0, b.y + dy + y.resolve(size.1) + place.off.1);
            Some((t.perspective?, at))
        });
        inner
    }

    /// How far the contents of box `id` are, if the box is by `off` in its space.
    pub fn scrolled(&self, id: BoxId, off: (f32, f32)) -> (f32, f32) {
        let s = self.boxes[id].scroll;
        (off.0 - s.0, off.1 - s.1)
    }

    /// How far what is directly in inline box `id` is moved in the lines it is on, by its position and
    /// those of the inline boxes around it. (Lines have their items where they were laid out.)
    pub(crate) fn inline_offset(&self, id: BoxId) -> (f32, f32) {
        std::iter::successors(Some(id), |&i| self.boxes[i].parent)
            .map(|i| &self.boxes[i])
            .take_while(|b| matches!(b.kind, BoxKind::Inline))
            .fold((0.0, 0.0), |by, b| (by.0 + b.rel_offset.0, by.1 + b.rel_offset.1))
    }

    /// Where box `id` is in the page.
    pub fn place(&self, id: BoxId) -> Place {
        self.place_scrolled(id, self.scroll)
    }

    /// The same, if the document is scrolled by `scroll`.
    pub fn place_scrolled(&self, id: BoxId, scroll: (f32, f32)) -> Place {
        if !self.has_transforms {
            return Place::at(self.plain_offset(id, scroll));
        }
        let mut around = vec![id];
        while let Some(c) = around.last().filter(|&&i| !self.boxes[i].fixed).and_then(|&i| self.container(i))
        {
            around.push(c);
        }
        let outermost = around.last().is_some_and(|&i| self.boxes[i].fixed);
        let mut at = Place::at(if outermost { scroll } else { (0.0, 0.0) });
        for (i, &b) in around.iter().rev().enumerate() {
            at = self.step(b, &at);
            if i + 1 < around.len() {
                at = self.contents(b, &at);
            }
        }
        at
    }

    /// How far box `id` is in the page, leaving out what transforms do.
    pub fn plain_offset(&self, id: BoxId, scroll: (f32, f32)) -> (f32, f32) {
        let (mut x, mut y) = (0.0, 0.0);
        let mut at = id;
        loop {
            let b = &self.boxes[at];
            (x, y) = (x + b.rel_offset.0, y + b.rel_offset.1);
            if b.fixed {
                return (x + scroll.0, y + scroll.1);
            }
            let Some(c) = self.container(at) else { return (x, y) };
            (x, y) = self.scrolled(c, (x, y));
            at = c;
        }
    }

    /// The point of element `node`'s box, from the corner of its content box, that is seen at (x, y)
    /// in the page.
    pub fn point_in(&self, node: NodeId, x: f32, y: f32) -> Option<(f32, f32)> {
        let &id = self.node_box.get(&node)?;
        let ((cx, cy, ..), (x, y)) = (self.boxes[id].content_rect(), self.place(id).local(x, y)?);
        Some((x - cx, y - cy))
    }

    /// What is seen of `rect`, which is a place in the page in box `id`, if any of it is.
    pub fn visible_part(&self, id: BoxId, rect: Rect) -> Option<Rect> {
        let own = self.clips(id).then_some(id);
        let mut seen = Plane::IDENTITY.map_quad(&rect);
        for c in own.into_iter().chain(self.clipped_by(id)) {
            let (x, y, w, h) = self.boxes[c].padding_rect();
            seen = bb_paint::plane::common(&seen, &self.place(c).quad(&Rect::new(x, y, w, h)));
        }
        bb_paint::plane::bounds(&seen).filter(|r| !r.is_empty())
    }

    /// Whether box `a` is painted before (true) or after `b` in the 3D rendering context they are in,
    /// where they are over each other. (Planes that go through each other aren't taken apart.)
    pub(crate) fn is_behind(&self, a: &(Rect, Place), b: &(Rect, Place)) -> Option<bool> {
        let both = bb_paint::plane::common(&a.1.quad(&a.0), &b.1.quad(&b.0));
        let r = bb_paint::plane::bounds(&both).filter(|r| r.w > 0.01 && r.h > 0.01)?;
        let n = both.len() as f32;
        let middle = both.iter().fold((0.0, 0.0), |s, p| (s.0 + p.x / n, s.1 + p.y / n));
        let at = |x: f32, y: f32| a.1.depth(x, y) - b.1.depth(x, y);
        // (Not at the corners, which can be on the line where the two meet.)
        let inner = both.iter().map(|p| ((p.x + middle.0) / 2.0, (p.y + middle.1) / 2.0));
        let farthest = inner
            .chain([middle, (r.x + r.w / 2.0, r.y + r.h / 2.0)])
            .map(|(x, y)| at(x, y))
            .fold(0.0f64, |m, d| if d.abs() > m.abs() { d } else { m });
        (farthest.abs() > 1e-3).then_some(farthest < 0.0)
    }
}
