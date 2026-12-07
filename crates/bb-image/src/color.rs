//! Colour management: RGB colour spaces described by ICC matrix/TRC profiles (ICC.1:2022
//! §10.6 curveType, §10.18 parametricCurveType, §10.31 XYZType) and the predefined
//! colour spaces of HTML canvases (HTML §4.12.5.1 PredefinedColorSpace: "srgb",
//! "srgb-linear", "display-p3", "display-p3-linear"; CSS Color 4 §10).
//!
//! Every profile maps its encoded values through per-channel transfer curves to linear
//! light and then through a matrix to the ICC profile connection space (CIE XYZ, D50).
//! Converting between two profiles goes through that space; values outside the
//! destination's gamut are clipped per channel.

use std::sync::{Arc, OnceLock};

/// A transfer curve from encoded values in [0, 1] to linear light.
#[derive(Debug, Clone, PartialEq)]
pub enum Curve {
    Linear,
    /// The sRGB curve (CSS Color 4 §10.2), shared by Display P3.
    Srgb,
    Gamma(f32),
    /// Evenly spaced samples over [0, 1] (an ICC `curv` table).
    Table(Vec<f32>),
    /// The ICC parametric function type 4, `[g, a, b, c, d, e, f]`:
    /// `(a·x + b)^g + e` for `x ≥ d`, else `c·x + f`. Types 0 to 3 are special cases.
    Param([f32; 7]),
}

impl Curve {
    /// Linear light for an encoded value.
    pub fn eval(&self, x: f32) -> f32 {
        match self {
            Curve::Linear => x,
            Curve::Srgb => {
                let a = x.abs();
                let v = if a <= 0.04045 { a / 12.92 } else { ((a + 0.055) / 1.055).powf(2.4) };
                v.copysign(x)
            }
            Curve::Gamma(g) => x.max(0.0).powf(*g),
            Curve::Table(t) => {
                let x = x.clamp(0.0, 1.0) * (t.len() - 1) as f32;
                let i = (x.floor() as usize).min(t.len() - 2);
                let f = x - i as f32;
                t[i] + (t[i + 1] - t[i]) * f
            }
            Curve::Param([g, a, b, c, d, e, f]) => {
                if x >= *d {
                    (a * x + b).max(0.0).powf(*g) + e
                } else {
                    c * x + f
                }
            }
        }
    }

    /// The encoded value for linear light `y` (the inverse of [`Curve::eval`]).
    pub fn encode(&self, y: f32) -> f32 {
        match self {
            Curve::Linear => y,
            Curve::Srgb => {
                let a = y.abs();
                let v = if a <= 0.0031308 { a * 12.92 } else { 1.055 * a.powf(1.0 / 2.4) - 0.055 };
                v.copysign(y)
            }
            Curve::Gamma(g) if *g > 0.0 => y.max(0.0).powf(1.0 / g),
            _ => {
                // Monotonic curves: bisect.
                let (mut lo, mut hi) = (0.0f32, 1.0f32);
                for _ in 0..24 {
                    let mid = (lo + hi) / 2.0;
                    if self.eval(mid) < y {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                (lo + hi) / 2.0
            }
        }
    }
}

/// An RGB colour space: transfer curves and the matrix from linear RGB to XYZ (D50).
#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    pub to_xyz: [[f32; 3]; 3],
    pub curves: [Curve; 3],
}

/// The ICC profile connection space's white point (D50).
const D50: [f64; 3] = [0.9642, 1.0, 0.8249];

/// The colour spaces a canvas and ImageData can use (HTML PredefinedColorSpace).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorSpace {
    #[default]
    Srgb,
    SrgbLinear,
    DisplayP3,
    DisplayP3Linear,
}

impl ColorSpace {
    pub const ALL: [ColorSpace; 4] =
        [ColorSpace::Srgb, ColorSpace::SrgbLinear, ColorSpace::DisplayP3, ColorSpace::DisplayP3Linear];

    pub fn name(self) -> &'static str {
        match self {
            ColorSpace::Srgb => "srgb",
            ColorSpace::SrgbLinear => "srgb-linear",
            ColorSpace::DisplayP3 => "display-p3",
            ColorSpace::DisplayP3Linear => "display-p3-linear",
        }
    }

    pub fn from_name(s: &str) -> Option<ColorSpace> {
        ColorSpace::ALL.into_iter().find(|c| c.name() == s)
    }

    pub fn profile(self) -> &'static Arc<Profile> {
        static P: OnceLock<[Arc<Profile>; 4]> = OnceLock::new();
        let all = P.get_or_init(|| {
            // CSS Color 4 §10.2 (sRGB) and §10.4 (display-p3): primaries and D65 white.
            const SRGB: [[f64; 2]; 3] = [[0.640, 0.330], [0.300, 0.600], [0.150, 0.060]];
            const P3: [[f64; 2]; 3] = [[0.680, 0.320], [0.265, 0.690], [0.150, 0.060]];
            let s = matrix_from_primaries(SRGB, [0.3127, 0.3290]);
            let p = matrix_from_primaries(P3, [0.3127, 0.3290]);
            let srgb = [Curve::Srgb, Curve::Srgb, Curve::Srgb];
            let lin = [Curve::Linear, Curve::Linear, Curve::Linear];
            [
                Arc::new(Profile { to_xyz: s, curves: srgb.clone() }),
                Arc::new(Profile { to_xyz: s, curves: lin.clone() }),
                Arc::new(Profile { to_xyz: p, curves: srgb }),
                Arc::new(Profile { to_xyz: p, curves: lin }),
            ]
        });
        &all[self as usize]
    }
}

/// The RGB → XYZ (D50) matrix of a space with these xy primaries and white point,
/// chromatically adapted to D50 with the Bradford transform (as ICC profiles are).
pub fn matrix_from_primaries(primaries: [[f64; 2]; 3], white: [f64; 2]) -> [[f32; 3]; 3] {
    let xyz = |[x, y]: [f64; 2]| [x / y, 1.0, (1.0 - x - y) / y];
    let cols = primaries.map(xyz);
    let p = [
        [cols[0][0], cols[1][0], cols[2][0]],
        [cols[0][1], cols[1][1], cols[2][1]],
        [cols[0][2], cols[1][2], cols[2][2]],
    ];
    let w = xyz(white);
    let s = mul_vec(&invert(&p).unwrap_or(IDENTITY), w);
    let m = [
        [p[0][0] * s[0], p[0][1] * s[1], p[0][2] * s[2]],
        [p[1][0] * s[0], p[1][1] * s[1], p[1][2] * s[2]],
        [p[2][0] * s[0], p[2][1] * s[1], p[2][2] * s[2]],
    ];
    let adapted = mul(&bradford(w, D50), &m);
    adapted.map(|r| r.map(|v| v as f32))
}

const IDENTITY: [[f64; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

fn bradford(from: [f64; 3], to: [f64; 3]) -> [[f64; 3]; 3] {
    const B: [[f64; 3]; 3] =
        [[0.8951, 0.2664, -0.1614], [-0.7502, 1.7135, 0.0367], [0.0389, -0.0685, 1.0296]];
    let (s, d) = (mul_vec(&B, from), mul_vec(&B, to));
    let scale = [[d[0] / s[0], 0.0, 0.0], [0.0, d[1] / s[1], 0.0], [0.0, 0.0, d[2] / s[2]]];
    mul(&invert(&B).unwrap_or(IDENTITY), &mul(&scale, &B))
}

fn mul(a: &[[f64; 3]; 3], b: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut r = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            r[i][j] = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    r
}

fn mul_vec(a: &[[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| a[i][0] * v[0] + a[i][1] * v[1] + a[i][2] * v[2])
}

fn invert(m: &[[f64; 3]; 3]) -> Option<[[f64; 3]; 3]> {
    let [[a, b, c], [d, e, f], [g, h, i]] = *m;
    let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    if det.abs() < 1e-12 || !det.is_finite() {
        return None;
    }
    let r = [
        [e * i - f * h, c * h - b * i, b * f - c * e],
        [f * g - d * i, a * i - c * g, c * d - a * f],
        [d * h - e * g, b * g - a * h, a * e - b * d],
    ];
    Some(r.map(|row| row.map(|v| v / det)))
}

impl Profile {
    /// Parse an ICC profile's RGB or grey matrix/TRC model. Profiles of other data
    /// colour spaces (CMYK, Lab…), or with only lookup-table transforms, give `None`.
    pub fn from_icc(icc: &[u8]) -> Option<Profile> {
        let be32 = |i: usize| icc.get(i..i + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
        if icc.len() < 132 || icc.get(36..40)? != b"acsp" || icc.get(20..24)? != b"XYZ " {
            return None;
        }
        let space = icc.get(16..20)?;
        let count = be32(128)? as usize;
        let tag = |sig: &[u8; 4]| -> Option<&[u8]> {
            for n in 0..count.min(1024) {
                let e = 132 + n * 12;
                if icc.get(e..e + 4)? == sig {
                    let (off, len) = (be32(e + 4)? as usize, be32(e + 8)? as usize);
                    return icc.get(off..off.checked_add(len)?);
                }
            }
            None
        };
        match space {
            b"RGB " => {
                let col = |sig| xyz_tag(tag(sig)?);
                let (r, g, b) = (col(b"rXYZ")?, col(b"gXYZ")?, col(b"bXYZ")?);
                let to_xyz = [[r[0], g[0], b[0]], [r[1], g[1], b[1]], [r[2], g[2], b[2]]];
                let curves =
                    [curve_tag(tag(b"rTRC")?)?, curve_tag(tag(b"gTRC")?)?, curve_tag(tag(b"bTRC")?)?];
                Some(Profile { to_xyz, curves })
            }
            b"GRAY" => {
                let k = curve_tag(tag(b"kTRC")?)?;
                // Equal channels map to Y times the D50 white point.
                let w = D50.map(|v| (v / 3.0) as f32);
                Some(Profile { to_xyz: [[w[0]; 3], [w[1]; 3], [w[2]; 3]], curves: [k.clone(), k.clone(), k] })
            }
            _ => None,
        }
    }

    /// A PNG's `gAMA` (the encoding gamma) and `cHRM` (white point, then red, green and
    /// blue xy) chunks.
    pub fn from_png_chunks(gamma: f64, chrm: [[f64; 2]; 4]) -> Option<Profile> {
        if !(gamma > 0.0 && gamma.is_finite()) || chrm.iter().flatten().any(|v| !v.is_finite() || *v <= 0.0) {
            return None;
        }
        let m = matrix_from_primaries([chrm[1], chrm[2], chrm[3]], chrm[0]);
        if m.iter().flatten().any(|v| !v.is_finite()) {
            return None;
        }
        let g = Curve::Gamma((1.0 / gamma) as f32);
        Some(Profile { to_xyz: m, curves: [g.clone(), g.clone(), g] })
    }

    /// The profile as numbers (structured clone): the matrix, then each curve as a kind,
    /// a count and its values.
    pub fn to_numbers(&self) -> Vec<f64> {
        let mut v: Vec<f64> = self.to_xyz.iter().flatten().map(|&x| x as f64).collect();
        for c in &self.curves {
            let (kind, vals): (f64, Vec<f32>) = match c {
                Curve::Linear => (0.0, Vec::new()),
                Curve::Srgb => (1.0, Vec::new()),
                Curve::Gamma(g) => (2.0, vec![*g]),
                Curve::Table(t) => (3.0, t.clone()),
                Curve::Param(p) => (4.0, p.to_vec()),
            };
            v.push(kind);
            v.push(vals.len() as f64);
            v.extend(vals.iter().map(|&x| x as f64));
        }
        v
    }

    /// The inverse of [`Profile::to_numbers`] (None for malformed input).
    pub fn from_numbers(n: &[f64]) -> Option<Profile> {
        let m: Vec<f32> = n.get(..9)?.iter().map(|&x| x as f32).collect();
        let to_xyz = [[m[0], m[1], m[2]], [m[3], m[4], m[5]], [m[6], m[7], m[8]]];
        let mut i = 9;
        let mut curves = Vec::new();
        for _ in 0..3 {
            let kind = *n.get(i)?;
            let len = *n.get(i + 1)? as usize;
            let vals: Vec<f32> = n.get(i + 2..i + 2 + len)?.iter().map(|&x| x as f32).collect();
            i += 2 + len;
            curves.push(match (kind as u8, vals.len()) {
                (0, 0) => Curve::Linear,
                (1, 0) => Curve::Srgb,
                (2, 1) => Curve::Gamma(vals[0]),
                (3, 2..) => Curve::Table(vals),
                (4, 7) => Curve::Param(vals.try_into().ok()?),
                _ => return None,
            });
        }
        if to_xyz.iter().flatten().any(|v| !v.is_finite()) {
            return None;
        }
        let [r, g, b]: [Curve; 3] = curves.try_into().ok()?;
        Some(Profile { to_xyz, curves: [r, g, b] })
    }

    /// Whether this profile is sRGB in all but rounding (an embedded sRGB profile).
    pub fn is_srgb(&self) -> bool {
        let s = ColorSpace::Srgb.profile();
        let close =
            self.to_xyz.iter().flatten().zip(s.to_xyz.iter().flatten()).all(|(a, b)| (a - b).abs() < 0.002);
        close
            && self.curves.iter().all(|c| {
                (0..=32).all(|i| {
                    let x = i as f32 / 32.0;
                    (c.eval(x) - Curve::Srgb.eval(x)).abs() < 0.002
                })
            })
    }
}

fn s15f16(b: &[u8]) -> f32 {
    i32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f32 / 65536.0
}

fn xyz_tag(t: &[u8]) -> Option<[f32; 3]> {
    if t.len() < 20 || &t[..4] != b"XYZ " {
        return None;
    }
    Some([s15f16(&t[8..12]), s15f16(&t[12..16]), s15f16(&t[16..20])])
}

fn curve_tag(t: &[u8]) -> Option<Curve> {
    let u16_at = |i: usize| t.get(i..i + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    match t.get(..4)? {
        b"curv" => {
            let n = u32::from_be_bytes(t.get(8..12)?.try_into().ok()?) as usize;
            match n {
                0 => Some(Curve::Linear),
                1 => Some(Curve::Gamma(u16_at(12)? as f32 / 256.0)),
                _ => {
                    let mut v = Vec::with_capacity(n.min(65536));
                    for i in 0..n.min(65536) {
                        v.push(u16_at(12 + i * 2)? as f32 / 65535.0);
                    }
                    Some(Curve::Table(v))
                }
            }
        }
        b"para" => {
            let kind = u16_at(8)?;
            let count = [1, 3, 4, 5, 7].get(kind as usize).copied()?;
            let mut p = [0.0f32; 7];
            for (i, slot) in p.iter_mut().enumerate().take(count) {
                *slot = s15f16(t.get(12 + i * 4..16 + i * 4)?);
            }
            let [g, a, b, c, d, e, f] = p;
            let start = if a != 0.0 { -b / a } else { 0.0 };
            Some(Curve::Param(match kind {
                0 => [g, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
                1 => [g, a, b, 0.0, start, 0.0, 0.0],
                2 => [g, a, b, 0.0, start, c, c],
                3 => [g, a, b, c, d, 0.0, 0.0],
                _ => [g, a, b, c, d, e, f],
            }))
        }
        _ => None,
    }
}

/// The matrix taking linear `from` RGB to linear `to` RGB.
fn rgb_to_rgb(from: &Profile, to: &Profile) -> [[f32; 3]; 3] {
    let f = from.to_xyz.map(|r| r.map(f64::from));
    let t = to.to_xyz.map(|r| r.map(f64::from));
    mul(&invert(&t).unwrap_or(IDENTITY), &f).map(|r| r.map(|v| v as f32))
}

/// Convert one colour with straight alpha (components in [0, 1]) from one space to
/// another; the result is clipped to the destination's gamut.
pub fn convert_color(rgb: [f32; 3], from: &Profile, to: &Profile) -> [f32; 3] {
    if from == to {
        return rgb;
    }
    let m = rgb_to_rgb(from, to);
    let lin = [0, 1, 2].map(|i| from.curves[i].eval(rgb[i]));
    [0, 1, 2].map(|i| {
        let v = m[i][0] * lin[0] + m[i][1] * lin[1] + m[i][2] * lin[2];
        to.curves[i].encode(v.clamp(0.0, 1.0)).clamp(0.0, 1.0)
    })
}

/// Convert premultiplied RGBA8 pixels in place from one space to another.
pub fn convert_pixels(px: &mut [u8], from: &Profile, to: &Profile) {
    convert(px, from, to, true);
}

/// Convert straight-alpha RGBA8 pixels (ImageData) in place from one space to another.
pub fn convert_straight(px: &mut [u8], from: &Profile, to: &Profile) {
    convert(px, from, to, false);
}

fn convert(px: &mut [u8], from: &Profile, to: &Profile, premultiplied: bool) {
    if from == to {
        return;
    }
    let m = rgb_to_rgb(from, to);
    // Decoding tables per channel, and an encoding table over linear light.
    let dec: [Vec<f32>; 3] =
        [0, 1, 2].map(|c| (0..256).map(|v| from.curves[c].eval(v as f32 / 255.0)).collect());
    const N: usize = 16384;
    let enc: [Vec<u8>; 3] = [0, 1, 2].map(|c| {
        (0..=N)
            .map(|i| (to.curves[c].encode(i as f32 / N as f32).clamp(0.0, 1.0) * 255.0).round() as u8)
            .collect()
    });
    for p in px.chunks_exact_mut(4) {
        let a = if premultiplied { p[3] } else { 255 };
        if a == 0 {
            continue;
        }
        let un =
            |v: u8| if a == 255 { v } else { ((v as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8 };
        let lin = [dec[0][un(p[0]) as usize], dec[1][un(p[1]) as usize], dec[2][un(p[2]) as usize]];
        for c in 0..3 {
            let v = (m[c][0] * lin[0] + m[c][1] * lin[1] + m[c][2] * lin[2]).clamp(0.0, 1.0);
            let e = enc[c][(v * N as f32).round() as usize];
            p[c] = if a == 255 { e } else { ((e as u32 * a as u32 + 127) / 255) as u8 };
        }
    }
}

/// Convert premultiplied pixels stored as 0..255 floats in place; with `clip` the result
/// is clipped to the destination's gamut, otherwise it keeps extended-range values.
pub fn convert_premultiplied_f32(px: &mut [f32], from: &Profile, to: &Profile, clip: bool) {
    convert_f32(px, from, to, clip, true);
}

/// Convert straight-alpha pixels stored as 0..1 floats in place (see
/// [`convert_premultiplied_f32`]).
pub fn convert_straight_f32(px: &mut [f32], from: &Profile, to: &Profile, clip: bool) {
    convert_f32(px, from, to, clip, false);
}

fn convert_f32(px: &mut [f32], from: &Profile, to: &Profile, clip: bool, premultiplied: bool) {
    if from == to && !clip {
        return;
    }
    let m = rgb_to_rgb(from, to);
    for p in px.chunks_exact_mut(4) {
        let (scale, a) = if premultiplied { (255.0, p[3] / 255.0) } else { (1.0, 1.0) };
        if a <= 0.0 {
            continue;
        }
        let enc = [0, 1, 2].map(|c| p[c] / scale / a);
        let lin = [0, 1, 2].map(|c| from.curves[c].eval(enc[c]));
        for c in 0..3 {
            let mut v = m[c][0] * lin[0] + m[c][1] * lin[1] + m[c][2] * lin[2];
            if clip {
                v = v.clamp(0.0, 1.0);
            }
            let mut e = to.curves[c].encode(v);
            if clip {
                e = e.clamp(0.0, 1.0);
            }
            p[c] = e * a * scale;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(rgba: [u8; 4], from: ColorSpace, to: ColorSpace) -> [u8; 4] {
        let mut p = rgba;
        convert_pixels(&mut p, from.profile(), to.profile());
        p
    }

    #[test]
    fn srgb_d50_matrix_matches_the_icc_srgb_profile() {
        let m = ColorSpace::Srgb.profile().to_xyz;
        // The red column of sRGB IEC61966-2.1's rXYZ tag.
        assert!((m[0][0] - 0.4361).abs() < 0.0005 && (m[1][0] - 0.2225).abs() < 0.0005, "{m:?}");
    }

    #[test]
    fn srgb_and_display_p3_round_trip_known_values() {
        // The values WPT's wide-gamut canvas tests expect.
        assert_eq!(px([255, 0, 0, 255], ColorSpace::Srgb, ColorSpace::DisplayP3), [234, 51, 35, 255]);
        assert_eq!(px([187, 0, 0, 255], ColorSpace::Srgb, ColorSpace::DisplayP3), [171, 35, 23, 255]);
        assert_eq!(px([187, 0, 0, 255], ColorSpace::DisplayP3, ColorSpace::Srgb), [205, 0, 0, 255]);
        assert_eq!(px([234, 51, 35, 255], ColorSpace::DisplayP3, ColorSpace::Srgb), [255, 0, 0, 255]);
        let p = px([204, 0, 0, 204], ColorSpace::Srgb, ColorSpace::DisplayP3);
        assert!(p.iter().zip([187u8, 41, 28, 204]).all(|(a, b)| a.abs_diff(b) <= 1), "{p:?}");
    }

    #[test]
    fn parametric_and_table_curves() {
        let srgb_para = Curve::Param([2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045, 0.0, 0.0]);
        let table = Curve::Table((0..1024).map(|i| Curve::Srgb.eval(i as f32 / 1023.0)).collect());
        for i in 0..=10 {
            let x = i as f32 / 10.0;
            assert!((srgb_para.eval(x) - Curve::Srgb.eval(x)).abs() < 1e-4);
            assert!((table.eval(x) - Curve::Srgb.eval(x)).abs() < 1e-3);
            assert!((table.encode(table.eval(x)) - x).abs() < 1e-3);
        }
    }
}
