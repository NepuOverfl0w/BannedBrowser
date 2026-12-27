//! Mappings from one plane onto another as seen in perspective (3×3 projective matrices): what
//! CSS transforms come down to when they are painted.

use crate::path::{Path, PathCmd, Point, Rect};

/// Points nearer to the eye than this (or behind it) aren't seen.
const NEAR: f64 = 1e-3;

/// (x, y) goes to (x', y') / w, with [x', y', w] = m · [x, y, 1].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Plane {
    pub m: [[f64; 3]; 3],
}

impl Plane {
    pub const IDENTITY: Plane = Plane { m: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]] };

    pub const fn translate(x: f64, y: f64) -> Plane {
        Plane::upright(1.0, x, y)
    }

    /// Scaled by `s` and then moved.
    pub const fn upright(s: f64, x: f64, y: f64) -> Plane {
        Plane { m: [[s, 0.0, x], [0.0, s, y], [0.0, 0.0, 1.0]] }
    }

    /// The mapping that does `first` and then `self`.
    pub fn after(&self, first: &Plane) -> Plane {
        let at = |r: usize, c: usize| (0..3).map(|k| self.m[r][k] * first.m[k][c]).sum();
        Plane { m: std::array::from_fn(|r| std::array::from_fn(|c| at(r, c))) }
    }

    /// The mapping back; None if the plane is seen from its edge.
    pub fn inverse(&self) -> Option<Plane> {
        let m = &self.m;
        let minor = |r: usize, c: usize| {
            let (r0, r1, c0, c1) = ((r + 1) % 3, (r + 2) % 3, (c + 1) % 3, (c + 2) % 3);
            m[r0][c0] * m[r1][c1] - m[r0][c1] * m[r1][c0]
        };
        let det = (0..3).map(|c| m[0][c] * minor(0, c)).sum::<f64>();
        let size = m.iter().flatten().fold(0.0f64, |a, v| a.max(v.abs()));
        if !det.is_finite() || det == 0.0 || (det / size.powi(3)).abs() < 1e-30 {
            return None;
        }
        Some(Plane { m: std::array::from_fn(|r| std::array::from_fn(|c| minor(c, r) / det)) })
    }

    pub fn is_affine(&self) -> bool {
        self.m[2] == [0.0, 0.0, 1.0]
    }

    /// The scale and how far it moves, if it does nothing else and doesn't turn anything around.
    pub fn as_upright(&self) -> Option<(f64, f64, f64)> {
        let [[a, c, x], [b, d, y], _] = self.m;
        (self.is_affine() && b == 0.0 && c == 0.0 && a == d && a > 0.0).then_some((a, x, y))
    }

    fn at(&self, x: f64, y: f64) -> [f64; 3] {
        self.m.map(|r| r[0] * x + r[1] * y + r[2])
    }

    /// Where a point goes, if it is seen.
    pub fn map(&self, x: f32, y: f32) -> Option<Point> {
        let [x, y, w] = self.at(f64::from(x), f64::from(y));
        (w >= NEAR).then(|| Point::new((x / w) as f32, (y / w) as f32))
    }

    /// The bounds of what is seen of a rectangle; None if that is nothing.
    pub fn map_rect(&self, r: &Rect) -> Option<Rect> {
        bounds(&self.map_quad(r))
    }

    /// What is seen of a rectangle, as a convex polygon.
    pub fn map_quad(&self, r: &Rect) -> Vec<Point> {
        let corners = [(r.x, r.y), (r.right(), r.y), (r.right(), r.bottom()), (r.x, r.bottom())];
        self.map_polygon(&corners.map(|(x, y)| Point::new(x, y)))
    }

    /// What is seen of a polygon.
    pub fn map_polygon(&self, pts: &[Point]) -> Vec<Point> {
        let at: Vec<[f64; 3]> = pts.iter().map(|p| self.at(f64::from(p.x), f64::from(p.y))).collect();
        let mut out = Vec::with_capacity(pts.len() + 1);
        let mut put = |[x, y, w]: [f64; 3]| out.push(Point::new((x / w) as f32, (y / w) as f32));
        for (i, &p) in at.iter().enumerate() {
            let next = at[(i + 1) % at.len()];
            let seen = p[2] >= NEAR;
            if seen {
                put(p);
            }
            if seen != (next[2] >= NEAR) {
                let t = (NEAR - p[2]) / (next[2] - p[2]);
                put([p[0] + (next[0] - p[0]) * t, p[1] + (next[1] - p[1]) * t, NEAR]);
            }
        }
        out
    }

    pub fn map_path(&self, path: &Path) -> Path {
        if self.is_affine() {
            let t = |p: Point| {
                let [x, y, _] = self.at(f64::from(p.x), f64::from(p.y));
                Point::new(x as f32, y as f32)
            };
            let cmds = path.cmds.iter().map(|c| match *c {
                PathCmd::MoveTo(p) => PathCmd::MoveTo(t(p)),
                PathCmd::LineTo(p) => PathCmd::LineTo(t(p)),
                PathCmd::QuadTo(a, b) => PathCmd::QuadTo(t(a), t(b)),
                PathCmd::CubicTo(a, b, c) => PathCmd::CubicTo(t(a), t(b), t(c)),
                PathCmd::Close => PathCmd::Close,
            });
            return Path { cmds: cmds.collect() };
        }
        // (A curve in perspective isn't one of these curves.)
        let mut out = Path::new();
        for poly in path.flatten(0.05) {
            let poly = self.map_polygon(&poly);
            if poly.len() > 2 {
                out.cmds.extend(Path::polygon(&poly).cmds);
            }
        }
        out
    }

    /// How much larger things become at (x, y), at most in any direction (roughly).
    pub fn scale_at(&self, x: f32, y: f32) -> f64 {
        let (x, y) = (f64::from(x), f64::from(y));
        let [px, py, w] = self.at(x, y);
        if w < NEAR {
            return 1.0;
        }
        let m = &self.m;
        let along = |c: usize| {
            let d = |r: usize, p: f64| (m[r][c] - m[2][c] * p / w) / w;
            d(0, px).hypot(d(1, py))
        };
        along(0).max(along(1))
    }
}

/// The smallest rectangle around the points, if there are any.
pub fn bounds(pts: &[Point]) -> Option<Rect> {
    let first = pts.first()?;
    let (mut x0, mut y0, mut x1, mut y1) = (first.x, first.y, first.x, first.y);
    for p in pts {
        (x0, y0) = (x0.min(p.x), y0.min(p.y));
        (x1, y1) = (x1.max(p.x), y1.max(p.y));
    }
    Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
}

fn area(pts: &[Point]) -> f32 {
    let next = |i: usize| pts[(i + 1) % pts.len()];
    pts.iter().enumerate().map(|(i, p)| p.x * next(i).y - next(i).x * p.y).sum::<f32>() / 2.0
}

/// The part that two convex polygons have in common.
pub fn common(a: &[Point], b: &[Point]) -> Vec<Point> {
    let turn = area(b).signum();
    let mut out = a.to_vec();
    for (i, &from) in b.iter().enumerate() {
        let to = b[(i + 1) % b.len()];
        let side = |p: Point| ((to.x - from.x) * (p.y - from.y) - (to.y - from.y) * (p.x - from.x)) * turn;
        let pts = std::mem::take(&mut out);
        for (k, &p) in pts.iter().enumerate() {
            let next = pts[(k + 1) % pts.len()];
            let (d0, d1) = (side(p), side(next));
            if d0 >= 0.0 {
                out.push(p);
            }
            if (d0 >= 0.0) != (d1 >= 0.0) {
                let t = d0 / (d0 - d1);
                out.push(Point::new(p.x + (next.x - p.x) * t, p.y + (next.y - p.y) * t));
            }
        }
    }
    if b.is_empty() {
        out.clear();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inverse_maps_back() {
        let p = Plane { m: [[0.5, -0.8, 30.0], [0.7, 0.6, -5.0], [0.001, 0.002, 1.0]] };
        let back = p.inverse().expect("not singular");
        let q = p.map(40.0, 25.0).and_then(|q| back.map(q.x, q.y)).expect("seen");
        assert!((q.x - 40.0).abs() < 1e-3 && (q.y - 25.0).abs() < 1e-3, "{q:?}");
        let flat = Plane { m: [[0.0, 0.0, 3.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]] };
        assert_eq!(flat.inverse(), None);
    }

    #[test]
    fn what_is_behind_the_eye_is_cut_off() {
        // w is 0 at x = 100.
        let p = Plane { m: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [-0.01, 0.0, 1.0]] };
        assert_eq!(p.map(150.0, 0.0), None);
        let seen = p.map_quad(&Rect::new(0.0, 0.0, 200.0, 10.0));
        assert_eq!(seen.len(), 4);
        assert!(seen.iter().all(|p| p.x >= 0.0 && p.y >= 0.0), "{seen:?}");
        assert!(p.map_quad(&Rect::new(110.0, 0.0, 20.0, 10.0)).is_empty());
    }

    #[test]
    fn common_parts() {
        let quad = |x: f32, y: f32| Plane::IDENTITY.map_quad(&Rect::new(x, y, 10.0, 10.0));
        assert_eq!(bounds(&common(&quad(0.0, 0.0), &quad(5.0, 7.0))), Some(Rect::new(5.0, 7.0, 5.0, 3.0)));
        assert!(common(&quad(0.0, 0.0), &quad(20.0, 0.0)).is_empty());
        let mut other_way = quad(5.0, 7.0);
        other_way.reverse();
        assert_eq!(common(&quad(0.0, 0.0), &other_way).len(), 4);
    }

    #[test]
    fn upright_mappings_are_known() {
        let p = Plane::upright(2.0, 5.0, 7.0).after(&Plane::translate(1.0, 1.0));
        assert_eq!(p.as_upright(), Some((2.0, 7.0, 9.0)));
        assert_eq!(p.map(1.0, 0.0), Some(Point::new(9.0, 9.0)));
        let turned = Plane { m: [[-1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, 1.0]] };
        assert_eq!(turned.as_upright(), None);
        assert!((p.scale_at(3.0, 3.0) - 2.0).abs() < 1e-9);
    }
}
