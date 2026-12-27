//! A canvas on a plane of another one: what is drawn on it is seen turned, stretched or in
//! perspective there.

use crate::canvas::{shadow_mask, Canvas, Color, ImageData, Paint};
use crate::path::{Path, Radii, Rect};
use crate::plane::Plane;
use crate::raster::Mask;
use std::sync::Arc;

pub struct Tilted<'a, C: ?Sized> {
    inner: &'a mut C,
    plane: Plane,
    back: Plane,
    visible: Rect,
}

impl<'a, C: Canvas + ?Sized> Tilted<'a, C> {
    /// None if nothing of the plane is seen.
    pub fn new(inner: &'a mut C, plane: Plane) -> Option<Self> {
        let back = plane.inverse()?;
        // (Where the horizon is seen, that is as far as it goes.)
        let far = 1e6;
        let all = Rect::new(-far, -far, 2.0 * far, 2.0 * far);
        let view = inner.visible();
        let whole = [
            (view.x, view.y),
            (view.right(), view.y),
            (view.right(), view.bottom()),
            (view.x, view.bottom()),
        ];
        // The way back is seen the same way around only if its w has the sign of the other's.
        let at = |(x, y): (f32, f32)| {
            let p = back.map(x, y)?;
            plane.map(p.x, p.y).map(|_| p)
        };
        let corners: Option<Vec<_>> = whole.into_iter().map(at).collect();
        let visible = corners.and_then(|c| crate::plane::bounds(&c)).unwrap_or(all).intersect(&all);
        Some(Tilted { inner, plane, back, visible })
    }

    /// Mask `m` of a picture that is `k` times as large, in color `c`.
    fn draw_mask(&mut self, m: &Mask, k: f32, c: Color) {
        let [r, g, b, a] = c.premul();
        let mut pixels = Vec::with_capacity(m.data.len() * 4);
        for &cov in &m.data {
            pixels.extend([r, g, b, a].map(|v| (v * u32::from(cov) / 255) as u8));
        }
        let img = ImageData { width: m.w, height: m.h, pixels: Arc::new(pixels) };
        let at = Rect::new(m.x as f32, m.y as f32, m.w as f32, m.h as f32).scale(1.0 / k);
        self.draw_image(&img, at, 1.0, true);
    }
}

impl<C: Canvas + ?Sized> Canvas for Tilted<'_, C> {
    fn width(&self) -> u32 {
        self.visible.right().max(0.0) as u32
    }

    fn height(&self) -> u32 {
        self.visible.bottom().max(0.0) as u32
    }

    fn visible(&self) -> Rect {
        self.visible
    }

    fn clear(&mut self, c: Color) {
        self.fill_rect(self.visible, c);
    }

    fn fill_rect(&mut self, r: Rect, c: Color) {
        if c.a != 0 && !r.is_empty() {
            self.fill_path(&Path::rect(r), &Paint::Solid(c));
        }
    }

    fn fill_path(&mut self, p: &Path, paint: &Paint) {
        self.inner.fill_path_from(&self.plane.map_path(p), paint, &self.back);
    }

    fn fill_path_from(&mut self, p: &Path, paint: &Paint, back: &Plane) {
        self.inner.fill_path_from(&self.plane.map_path(p), paint, &back.after(&self.back));
    }

    fn fill_mask(&mut self, m: &Mask, dx: i32, dy: i32, c: Color) {
        self.draw_mask(&Mask { x: m.x + dx, y: m.y + dy, ..m.clone() }, 1.0, c);
    }

    fn draw_image(&mut self, img: &ImageData, dst: Rect, opacity: f32, smooth: bool) {
        self.inner.draw_image_on(img, dst, opacity, smooth, &self.plane);
    }

    fn draw_image_on(&mut self, img: &ImageData, dst: Rect, opacity: f32, smooth: bool, plane: &Plane) {
        self.inner.draw_image_on(img, dst, opacity, smooth, &self.plane.after(plane));
    }

    fn push_clip(&mut self, r: Rect, radii: Option<Radii>) {
        let p = match radii {
            Some(radii) if !radii.is_zero() => Path::rounded_rect(r, radii),
            _ => Path::rect(r),
        };
        self.push_clip_path(&p);
    }

    fn push_clip_path(&mut self, p: &Path) {
        self.inner.push_clip_path(&self.plane.map_path(p));
    }

    fn pop_clip(&mut self) {
        self.inner.pop_clip();
    }

    fn push_layer(&mut self, opacity: f32) {
        self.inner.push_layer(opacity);
    }

    fn pop_layer(&mut self) {
        self.inner.pop_layer();
    }

    fn box_shadow(
        &mut self,
        r: Rect,
        radii: Radii,
        blur: f32,
        color: Color,
        clip_out: Option<(Rect, Radii)>,
    ) {
        // It is drawn as large as it is seen, and that is put on the plane.
        let around = r.inset(-blur, -blur, -blur, -blur).intersect(&self.visible);
        if around.is_empty() {
            return;
        }
        let middle = (around.x + around.w / 2.0, around.y + around.h / 2.0);
        let k = self.plane.scale_at(middle.0, middle.1).clamp(0.05, 8.0) as f32;
        let k = k.min(4000.0 / around.w.max(around.h));
        let larger = |r: Radii| {
            let [tl, tr, br, bl] = [r.tl, r.tr, r.br, r.bl].map(|(x, y)| (x * k, y * k));
            Radii { tl, tr, br, bl }
        };
        let v = around.scale(k);
        let clip =
            (v.x.floor() as i32, v.y.floor() as i32, v.right().ceil() as i32, v.bottom().ceil() as i32);
        let clip_out = clip_out.map(|(r, radii)| (r.scale(k), larger(radii)));
        if let Some(m) = shadow_mask(r.scale(k), larger(radii), blur * k, clip_out, clip) {
            self.draw_mask(&m, k, color);
        }
    }
}
