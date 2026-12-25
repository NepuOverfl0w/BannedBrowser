//! CSS Color 4 and 5: colors in any color space, conversion between the spaces, `lab()`,
//! `lch()`, `oklab()`, `oklch()`, `color()`, relative colors, `color-mix()` and
//! `contrast-color()`.
//!
//! Everything is painted in 8-bit sRGB: [`Color::to_rgba`] converts and clips. Until then a
//! color keeps its own space and full precision, as mixing needs.

use crate::parser::Cv;
use crate::tokenizer::Token;
use crate::values::{ColorValue, Rgba, Unit};

type V3 = [f64; 3];
type M3 = [V3; 3];

/// A color space, or a polar or cylindrical form of one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Space {
    Srgb,
    SrgbLinear,
    DisplayP3,
    DisplayP3Linear,
    A98Rgb,
    ProphotoRgb,
    Rec2020,
    XyzD50,
    XyzD65,
    /// Hue in degrees, saturation and lightness in 0–100.
    Hsl,
    /// Hue in degrees, whiteness and blackness in 0–100.
    Hwb,
    Lab,
    Lch,
    Oklab,
    Oklch,
}

/// A color: three components (in the ranges their function's numbers use; `rgb` spaces in
/// 0–1) and an alpha. A `None` component is missing (`none`, or a powerless hue).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    pub space: Space,
    pub c: [Option<f64>; 3],
    pub alpha: Option<f64>,
}

/// What a component means, to carry missing ones over a conversion (CSS Color 4 §12.2,
/// "analogous components").
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Red,
    Green,
    Blue,
    Lightness,
    Colorfulness,
    Hue,
    OpponentA,
    OpponentB,
    Whiteness,
    Blackness,
}

impl Space {
    /// The spaces `color()` takes (CSS Color 4 §10), and `color-mix()` besides the others.
    fn predefined(name: &str) -> Option<Space> {
        Some(match name {
            "srgb" => Space::Srgb,
            "srgb-linear" => Space::SrgbLinear,
            "display-p3" => Space::DisplayP3,
            "display-p3-linear" => Space::DisplayP3Linear,
            "a98-rgb" => Space::A98Rgb,
            "prophoto-rgb" => Space::ProphotoRgb,
            "rec2020" => Space::Rec2020,
            "xyz-d50" => Space::XyzD50,
            "xyz" | "xyz-d65" => Space::XyzD65,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Space::Srgb => "srgb",
            Space::SrgbLinear => "srgb-linear",
            Space::DisplayP3 => "display-p3",
            Space::DisplayP3Linear => "display-p3-linear",
            Space::A98Rgb => "a98-rgb",
            Space::ProphotoRgb => "prophoto-rgb",
            Space::Rec2020 => "rec2020",
            Space::XyzD50 => "xyz-d50",
            Space::XyzD65 => "xyz-d65",
            Space::Hsl => "hsl",
            Space::Hwb => "hwb",
            Space::Lab => "lab",
            Space::Lch => "lch",
            Space::Oklab => "oklab",
            Space::Oklch => "oklch",
        }
    }

    fn roles(self) -> [Role; 3] {
        match self {
            Space::Hsl => [Role::Hue, Role::Colorfulness, Role::Lightness],
            Space::Hwb => [Role::Hue, Role::Whiteness, Role::Blackness],
            Space::Lab | Space::Oklab => [Role::Lightness, Role::OpponentA, Role::OpponentB],
            Space::Lch | Space::Oklch => [Role::Lightness, Role::Colorfulness, Role::Hue],
            _ => [Role::Red, Role::Green, Role::Blue],
        }
    }

    /// The index of the hue, in a space that has one.
    fn hue(self) -> Option<usize> {
        self.roles().iter().position(|r| *r == Role::Hue)
    }

    /// The names a relative color gives the components, and the factor from this module's
    /// range to the one those names use (CSS Color 5 §4: `rgb()`'s are 0–255).
    fn channels(self, function: &str) -> ([&'static str; 3], f64) {
        match self {
            Space::Hsl => (["h", "s", "l"], 1.0),
            Space::Hwb => (["h", "w", "b"], 1.0),
            Space::Lab | Space::Oklab => (["l", "a", "b"], 1.0),
            Space::Lch | Space::Oklch => (["l", "c", "h"], 1.0),
            Space::XyzD50 | Space::XyzD65 => (["x", "y", "z"], 1.0),
            _ if function == "color" => (["r", "g", "b"], 1.0),
            _ => (["r", "g", "b"], 255.0),
        }
    }
}

fn mul(m: &M3, v: V3) -> V3 {
    m.map(|r| r[0] * v[0] + r[1] * v[1] + r[2] * v[2])
}

/// The inverse of `m` (every matrix here has one).
fn inverse(m: &M3) -> M3 {
    let co = |r: usize, c: usize| {
        let (r1, r2, c1, c2) = ((r + 1) % 3, (r + 2) % 3, (c + 1) % 3, (c + 2) % 3);
        m[r1][c1] * m[r2][c2] - m[r1][c2] * m[r2][c1]
    };
    let det = m[0][0] * co(0, 0) + m[0][1] * co(0, 1) + m[0][2] * co(0, 2);
    let mut out = [[0.0; 3]; 3];
    for (r, row) in out.iter_mut().enumerate() {
        for (c, x) in row.iter_mut().enumerate() {
            *x = co(c, r) / det;
        }
    }
    out
}

// CSS Color 4 §18 (the sample conversion code): linear light to CIE XYZ, relative to the
// space's own white point (D50 for ProPhoto, D65 for the others).
const SRGB_XYZ: M3 = [
    [506752.0 / 1228815.0, 87881.0 / 245763.0, 12673.0 / 70218.0],
    [87098.0 / 409605.0, 175762.0 / 245763.0, 12673.0 / 175545.0],
    [7918.0 / 409605.0, 87881.0 / 737289.0, 1001167.0 / 1053270.0],
];
const P3_XYZ: M3 = [
    [608311.0 / 1250200.0, 189793.0 / 714400.0, 198249.0 / 1000160.0],
    [35783.0 / 156275.0, 247089.0 / 357200.0, 198249.0 / 2500400.0],
    [0.0, 32229.0 / 714400.0, 5220557.0 / 5000800.0],
];
const A98_XYZ: M3 = [
    [573536.0 / 994567.0, 263643.0 / 1420810.0, 187206.0 / 994567.0],
    [591459.0 / 1989134.0, 6239551.0 / 9945670.0, 374412.0 / 4972835.0],
    [53769.0 / 1989134.0, 351524.0 / 4972835.0, 4929758.0 / 4972835.0],
];
const REC2020_XYZ: M3 = [
    [63426534.0 / 99577255.0, 20160776.0 / 139408157.0, 47086771.0 / 278816314.0],
    [26158966.0 / 99577255.0, 472592308.0 / 697040785.0, 8267143.0 / 139408157.0],
    [0.0, 19567812.0 / 697040785.0, 295819943.0 / 278816314.0],
];
const PROPHOTO_XYZ_D50: M3 = [
    [0.7977666449006423, 0.13518129740053308, 0.0313477341283922],
    [0.2880748288194013, 0.711835234241873, 0.00008993693872564],
    [0.0, 0.0, 0.8251046025104602],
];
/// Bradford chromatic adaptation.
const D65_D50: M3 = [
    [1.0479297925449969, 0.022946870601609652, -0.05019226628920524],
    [0.02962780877005599, 0.9904344267538799, -0.017073799063418826],
    [-0.009243040646204504, 0.015055191490298152, 0.7518742814281371],
];
const XYZ_LMS: M3 = [
    [0.819022437996703, 0.3619062600528904, -0.1288737815209879],
    [0.0329836539323885, 0.9292868615863434, 0.0361446663506424],
    [0.0481771893596242, 0.2642395317527308, 0.6335478284694309],
];
const LMS_OKLAB: M3 = [
    [0.210454268309314, 0.7936177747023054, -0.0040720430116193],
    [1.9779985324311684, -2.42859224204858, 0.450593709617411],
    [0.0259040424655478, 0.7827717124575296, -0.8086757549230774],
];
const D50: V3 = [0.3457 / 0.3585, 1.0, (1.0 - 0.3457 - 0.3585) / 0.3585];
const KAPPA: f64 = 24389.0 / 27.0;
const EPSILON: f64 = 216.0 / 24389.0;

/// `f` of the magnitude, with the sign kept (the transfer functions extend to negative values
/// that way).
fn signed(v: V3, f: impl Fn(f64) -> f64) -> V3 {
    v.map(|x| f(x.abs()).copysign(x))
}

fn srgb_decode(v: V3) -> V3 {
    signed(v, |x| if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) })
}

fn srgb_encode(v: V3) -> V3 {
    signed(v, |x| if x > 0.0031308 { 1.055 * x.powf(1.0 / 2.4) - 0.055 } else { 12.92 * x })
}

const REC2020_ALPHA: f64 = 1.09929682680944;
const REC2020_BETA: f64 = 0.018053968510807;

/// Components (missing ones as 0) of `space` to XYZ D65.
fn to_xyz(space: Space, c: V3) -> V3 {
    match space {
        Space::Srgb => mul(&SRGB_XYZ, srgb_decode(c)),
        Space::SrgbLinear => mul(&SRGB_XYZ, c),
        Space::DisplayP3 => mul(&P3_XYZ, srgb_decode(c)),
        Space::DisplayP3Linear => mul(&P3_XYZ, c),
        Space::A98Rgb => mul(&A98_XYZ, signed(c, |x| x.powf(563.0 / 256.0))),
        Space::Rec2020 => mul(
            &REC2020_XYZ,
            signed(c, |x| {
                if x < REC2020_BETA * 4.5 {
                    x / 4.5
                } else {
                    ((x + REC2020_ALPHA - 1.0) / REC2020_ALPHA).powf(1.0 / 0.45)
                }
            }),
        ),
        Space::ProphotoRgb => to_xyz(
            Space::XyzD50,
            mul(&PROPHOTO_XYZ_D50, signed(c, |x| if x <= 16.0 / 512.0 { x / 16.0 } else { x.powf(1.8) })),
        ),
        Space::XyzD50 => mul(&inverse(&D65_D50), c),
        Space::XyzD65 => c,
        Space::Hsl => to_xyz(Space::Srgb, hsl_to_srgb(c)),
        Space::Hwb => to_xyz(Space::Srgb, hwb_to_srgb(c)),
        Space::Lab => {
            let fy = (c[0] + 16.0) / 116.0;
            let (fx, fz) = (c[1] / 500.0 + fy, fy - c[2] / 200.0);
            let cube = |f: f64| if f.powi(3) > EPSILON { f.powi(3) } else { (116.0 * f - 16.0) / KAPPA };
            let y = if c[0] > KAPPA * EPSILON { fy.powi(3) } else { c[0] / KAPPA };
            to_xyz(Space::XyzD50, [cube(fx) * D50[0], y * D50[1], cube(fz) * D50[2]])
        }
        Space::Oklab => mul(&inverse(&XYZ_LMS), mul(&inverse(&LMS_OKLAB), c).map(|x| x.powi(3))),
        Space::Lch => to_xyz(Space::Lab, from_polar(c)),
        Space::Oklch => to_xyz(Space::Oklab, from_polar(c)),
    }
}

fn from_xyz(space: Space, xyz: V3) -> V3 {
    match space {
        Space::Srgb => srgb_encode(mul(&inverse(&SRGB_XYZ), xyz)),
        Space::SrgbLinear => mul(&inverse(&SRGB_XYZ), xyz),
        Space::DisplayP3 => srgb_encode(mul(&inverse(&P3_XYZ), xyz)),
        Space::DisplayP3Linear => mul(&inverse(&P3_XYZ), xyz),
        Space::A98Rgb => signed(mul(&inverse(&A98_XYZ), xyz), |x| x.powf(256.0 / 563.0)),
        Space::Rec2020 => signed(mul(&inverse(&REC2020_XYZ), xyz), |x| {
            if x > REC2020_BETA {
                REC2020_ALPHA * x.powf(0.45) - (REC2020_ALPHA - 1.0)
            } else {
                4.5 * x
            }
        }),
        Space::ProphotoRgb => signed(mul(&inverse(&PROPHOTO_XYZ_D50), from_xyz(Space::XyzD50, xyz)), |x| {
            if x >= 1.0 / 512.0 {
                x.powf(1.0 / 1.8)
            } else {
                16.0 * x
            }
        }),
        Space::XyzD50 => mul(&D65_D50, xyz),
        Space::XyzD65 => xyz,
        Space::Hsl => srgb_to_hsl(from_xyz(Space::Srgb, xyz)),
        Space::Hwb => srgb_to_hwb(from_xyz(Space::Srgb, xyz)),
        Space::Lab => {
            let d50 = from_xyz(Space::XyzD50, xyz);
            let f = |i: usize| {
                let x = d50[i] / D50[i];
                if x > EPSILON {
                    x.cbrt()
                } else {
                    (KAPPA * x + 16.0) / 116.0
                }
            };
            let (x, y, z) = (f(0), f(1), f(2));
            [116.0 * y - 16.0, 500.0 * (x - y), 200.0 * (y - z)]
        }
        Space::Oklab => mul(&LMS_OKLAB, mul(&XYZ_LMS, xyz).map(f64::cbrt)),
        Space::Lch => to_polar(from_xyz(Space::Lab, xyz)),
        Space::Oklch => to_polar(from_xyz(Space::Oklab, xyz)),
    }
}

fn from_polar([l, c, h]: V3) -> V3 {
    let h = h.to_radians();
    [l, c * h.cos(), c * h.sin()]
}

fn to_polar([l, a, b]: V3) -> V3 {
    [l, a.hypot(b), b.atan2(a).to_degrees().rem_euclid(360.0)]
}

/// CSS Color 4 §7.1.
fn hsl_to_srgb([h, s, l]: V3) -> V3 {
    let (h, s, l) = (h.rem_euclid(360.0), s / 100.0, l / 100.0);
    [0.0, 8.0, 4.0].map(|n: f64| {
        let k = (n + h / 30.0) % 12.0;
        l - s * l.min(1.0 - l) * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    })
}

/// CSS Color 4 §7.2.
fn srgb_to_hsl([r, g, b]: V3) -> V3 {
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let (d, l) = (max - min, (min + max) / 2.0);
    let (mut h, mut s) = (0.0, 0.0);
    // Rounding in a conversion to here mustn't give a gray a hue.
    if d > 1e-6 {
        s = if l == 0.0 || l == 1.0 { 0.0 } else { (max - l) / l.min(1.0 - l) };
        h = if max == r {
            (g - b) / d + if g < b { 6.0 } else { 0.0 }
        } else if max == g {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        } * 60.0;
    }
    // Very out of gamut: a negative saturation is the opposite hue.
    if s < 0.0 {
        h += 180.0;
        s = -s;
    }
    [h.rem_euclid(360.0), s * 100.0, l * 100.0]
}

/// CSS Color 4 §8.1.
fn hwb_to_srgb([h, w, b]: V3) -> V3 {
    let (w, b) = (w / 100.0, b / 100.0);
    if w + b >= 1.0 {
        return [w / (w + b); 3];
    }
    hsl_to_srgb([h, 100.0, 50.0]).map(|x| x * (1.0 - w - b) + w)
}

fn srgb_to_hwb(c: V3) -> V3 {
    let h = srgb_to_hsl(c)[0];
    [h, c[0].min(c[1]).min(c[2]) * 100.0, (1.0 - c[0].max(c[1]).max(c[2])) * 100.0]
}

impl Color {
    pub fn new(space: Space, c: V3, alpha: f64) -> Color {
        Color { space, c: c.map(Some), alpha: Some(alpha) }
    }

    pub fn of_rgba(c: Rgba) -> Color {
        let f = |x: u8| x as f64 / 255.0;
        Color::new(Space::Srgb, [f(c.r), f(c.g), f(c.b)], f(c.a))
    }

    /// The components, missing ones as 0.
    pub fn values(&self) -> V3 {
        self.c.map(|x| x.unwrap_or(0.0))
    }

    pub fn alpha(&self) -> f64 {
        self.alpha.unwrap_or(0.0)
    }

    /// This color in `space`, with no missing component.
    pub fn convert(&self, space: Space) -> Color {
        let v = self.values();
        // The forms of one space convert directly, with no rounding on the way.
        let c = match (self.space, space) {
            (a, b) if a == b => v,
            (Space::Hsl, Space::Srgb) => hsl_to_srgb(v),
            (Space::Hwb, Space::Srgb) => hwb_to_srgb(v),
            (Space::Srgb, Space::Hsl) => srgb_to_hsl(v),
            (Space::Srgb, Space::Hwb) => srgb_to_hwb(v),
            (Space::Lch, Space::Lab) | (Space::Oklch, Space::Oklab) => from_polar(v),
            (Space::Lab, Space::Lch) | (Space::Oklab, Space::Oklch) => to_polar(v),
            (a, b) => from_xyz(b, to_xyz(a, v)),
        };
        Color::new(space, c, self.alpha())
    }

    /// This color in `space` for interpolation (CSS Color 4 §12.2): powerless hues and the
    /// components analogous to missing ones are missing.
    fn for_mixing(&self, space: Space) -> Color {
        if self.space == space {
            return *self;
        }
        let mut out = self.convert(space);
        out.alpha = self.alpha;
        let v = out.values();
        if let Some(h) = space.hue() {
            let powerless = match space {
                Space::Hsl => v[1].abs() < 1e-3,
                Space::Hwb => v[1] + v[2] >= 100.0 - 1e-3,
                Space::Lch => v[1] < 0.0015,
                _ => v[1] < 4e-6,
            };
            if powerless {
                out.c[h] = None;
            }
        }
        let (from, to) = (self.space.roles(), space.roles());
        for (i, role) in from.iter().enumerate() {
            if self.c[i].is_none() {
                if let Some(j) = to.iter().position(|r| r == role) {
                    out.c[j] = None;
                }
            }
        }
        out
    }

    /// 8-bit sRGB, clipped to its gamut.
    pub fn to_rgba(&self) -> Rgba {
        let f = |x: f64| if x.is_nan() { 0 } else { (x * 255.0).round().clamp(0.0, 255.0) as u8 };
        let v = self.convert(Space::Srgb).values();
        Rgba::rgba(f(v[0]), f(v[1]), f(v[2]), f(self.alpha()))
    }

    /// The `color()` serialization (CSS Color 4 §15.3), for the spaces `color()` takes.
    pub fn serialize(&self) -> String {
        let n = |v: Option<f64>| match v {
            None => "none".to_string(),
            Some(v) => {
                let s = format!("{v:.6}");
                let s = s.trim_end_matches('0').trim_end_matches('.');
                if s == "-0" { "0" } else { s }.to_string()
            }
        };
        let [a, b, c] = self.c.map(n);
        let alpha = if self.alpha == Some(1.0) { String::new() } else { format!(" / {}", n(self.alpha)) };
        format!("color({} {a} {b} {c}{alpha})", self.space.name())
    }
}

/// How two hues are joined (CSS Color 4 §12.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HueMethod {
    Shorter,
    Longer,
    Increasing,
    Decreasing,
}

/// CSS Color 4 §12: `a` and `b` mixed in `space`, `p` (0–1) of the way to `b`.
pub fn interpolate(a: &Color, b: &Color, p: f64, space: Space, hue: HueMethod) -> Color {
    let (mut a, mut b) = (a.for_mixing(space), b.for_mixing(space));
    for i in 0..3 {
        a.c[i] = a.c[i].or(b.c[i]);
        b.c[i] = b.c[i].or(a.c[i]);
    }
    a.alpha = a.alpha.or(b.alpha);
    b.alpha = b.alpha.or(a.alpha);
    let h = space.hue();
    if let Some((h, (Some(x), Some(y)))) = h.map(|h| (h, (a.c[h], b.c[h]))) {
        let (mut x, mut y) = (x.rem_euclid(360.0), y.rem_euclid(360.0));
        let d = y - x;
        match hue {
            HueMethod::Shorter if d > 180.0 => x += 360.0,
            HueMethod::Shorter if d < -180.0 => y += 360.0,
            HueMethod::Longer if 0.0 < d && d < 180.0 => x += 360.0,
            HueMethod::Longer if -180.0 < d && d <= 0.0 => y += 360.0,
            HueMethod::Increasing if d < 0.0 => y += 360.0,
            HueMethod::Decreasing if d > 0.0 => x += 360.0,
            _ => {}
        }
        (a.c[h], b.c[h]) = (Some(x), Some(y));
    }
    let lerp = |x: f64, y: f64| x + (y - x) * p;
    let alpha = match (a.alpha, b.alpha) {
        (Some(x), Some(y)) => Some(lerp(x, y)),
        _ => None,
    };
    let (aa, ba) = (a.alpha.unwrap_or(1.0), b.alpha.unwrap_or(1.0));
    let mut c = [None; 3];
    for i in 0..3 {
        let (Some(x), Some(y)) = (a.c[i], b.c[i]) else { continue };
        c[i] = Some(if h == Some(i) {
            lerp(x, y).rem_euclid(360.0)
        } else {
            // §12.3: premultiplied, but for the hue.
            let v = lerp(x * aa, y * ba);
            match alpha {
                Some(al) if al != 0.0 => v / al,
                Some(_) => lerp(x, y),
                None => v,
            }
        });
    }
    Color { space, c, alpha }
}

/// A `color-mix()`: colors resolved at computed-value time, and their shares.
#[derive(Debug, Clone, PartialEq)]
pub struct Mix {
    space: Space,
    hue: HueMethod,
    /// Each color and its normalized percentage (0–1; together 1).
    colors: Vec<(ColorValue, f64)>,
    /// Below 1 when the percentages add up to less than 100%.
    alpha: f64,
}

impl Mix {
    pub(crate) fn resolve(&self, current: Rgba, dark: bool) -> Color {
        let mut it = self.colors.iter();
        let Some((first, mut share)) = it.next().map(|(c, p)| (c.color(current, dark), *p)) else {
            return Color::of_rgba(Rgba::TRANSPARENT);
        };
        let mut out = first.for_mixing(self.space);
        for (c, p) in it {
            let total = share + p;
            let at = if total > 0.0 { p / total } else { 0.5 };
            out = interpolate(&out, &c.color(current, dark), at, self.space, self.hue);
            share = total;
        }
        out.alpha = out.alpha.map(|a| a * self.alpha);
        // The polar forms of sRGB aren't spaces a color can be in (§12.1): sRGB is.
        if matches!(self.space, Space::Hsl | Space::Hwb) {
            out = out.convert(Space::Srgb);
        }
        out
    }
}

/// A relative color (CSS Color 5 §4): the function and its arguments after the origin color.
#[derive(Debug, Clone, PartialEq)]
pub struct Relative {
    origin: ColorValue,
    function: String,
    /// Without the space's name, for `color()`.
    args: Vec<Cv>,
    space: Space,
}

impl Relative {
    pub(crate) fn resolve(&self, current: Rgba, dark: bool) -> Option<Color> {
        let origin = self.origin.color(current, dark);
        let from = origin.for_mixing(self.space);
        let (names, scale) = self.space.channels(&self.function);
        let mut keywords: Vec<(&str, Option<f64>)> =
            names.iter().zip(from.c).map(|(n, v)| (*n, v.map(|v| v * scale))).collect();
        keywords.push(("alpha", from.alpha));
        let args = substitute(&self.args, &keywords, false);
        let mut c = components(&self.function, self.space, &args)?;
        if !args.iter().any(|a| a.is_delim('/')) {
            c.alpha = origin.alpha;
        }
        Some(c)
    }
}

/// `args` with each channel keyword replaced by its value. A missing component is `none`, or
/// 0 inside a math function.
fn substitute(args: &[Cv], keywords: &[(&str, Option<f64>)], math: bool) -> Vec<Cv> {
    args.iter()
        .map(|cv| match cv {
            Cv::Token(Token::Ident(i)) => match keywords.iter().find(|(k, _)| i.eq_ignore_ascii_case(k)) {
                Some((_, None)) if !math => Cv::Token(Token::Ident("none".into())),
                Some((_, v)) => Cv::Token(Token::Number { value: v.unwrap_or(0.0) as f32, int: false }),
                None => cv.clone(),
            },
            Cv::Function(f, inner) => Cv::Function(f.clone(), substitute(inner, keywords, true)),
            Cv::Block(b, inner) => Cv::Block(*b, substitute(inner, keywords, true)),
            _ => cv.clone(),
        })
        .collect()
}

/// A number, percentage (of `whole`) or math function; `none` is a missing component. The
/// outer None is a syntax error.
fn component(cv: &Cv, whole: f64) -> Option<Option<f64>> {
    Some(Some(match cv {
        Cv::Token(Token::Number { value, .. }) => *value as f64,
        Cv::Token(Token::Percentage(p)) => *p as f64 / 100.0 * whole,
        Cv::Token(Token::Ident(i)) if i.eq_ignore_ascii_case("none") => return Some(None),
        Cv::Function(f, args) => math(f, args, whole, false)?,
        _ => return None,
    }))
}

/// A `<hue>` in degrees.
fn hue(cv: &Cv) -> Option<Option<f64>> {
    Some(Some(match cv {
        Cv::Token(Token::Dimension { value, unit }) => {
            let v = *value as f64;
            match unit.to_ascii_lowercase().as_str() {
                "deg" => v,
                "rad" => v.to_degrees(),
                "grad" => v * 0.9,
                "turn" => v * 360.0,
                _ => return None,
            }
        }
        Cv::Token(Token::Percentage(_)) => return None,
        Cv::Function(f, args) => math(f, args, f64::NAN, true)?,
        _ => return component(cv, 1.0),
    }))
}

/// A math function's value; the only unit it may use is `deg`, in a hue (`calc.rs` keeps a
/// dimension that isn't a length as one of px).
fn math(name: &str, args: &[Cv], whole: f64, angle: bool) -> Option<f64> {
    struct Deg(bool);
    impl crate::calc::LengthResolver for Deg {
        fn length_px(&self, l: &crate::values::Length) -> f32 {
            if self.0 && l.unit == Unit::Px {
                l.value
            } else {
                f32::NAN
            }
        }
    }
    let v = crate::calc::parse_math_function(name, args)?.eval_px(&Deg(angle), whole as f32) as f64;
    (!v.is_nan()).then_some(v)
}

/// The components and optional alpha of a color function in the modern (space-separated)
/// syntax. `rgb()` gives 0–1.
fn components(function: &str, space: Space, args: &[Cv]) -> Option<Color> {
    let items: Vec<&Cv> = args.iter().filter(|c| !c.is_ws()).collect();
    let (c, alpha) = match items.as_slice() {
        [a, b, c] => ([*a, *b, *c], None),
        [a, b, c, s, al] if s.is_delim('/') => ([*a, *b, *c], Some(*al)),
        _ => return None,
    };
    let alpha = match alpha {
        None => Some(1.0),
        Some(cv) => component(cv, 1.0)?.map(|a| a.clamp(0.0, 1.0)),
    };
    // §9.3, §9.4: 100% of a component.
    let whole = match (space, function) {
        (Space::Hsl | Space::Hwb, _) => [f64::NAN, 100.0, 100.0],
        (Space::Lab, _) => [100.0, 125.0, 125.0],
        (Space::Lch, _) => [100.0, 150.0, f64::NAN],
        (Space::Oklab, _) => [1.0, 0.4, 0.4],
        (Space::Oklch, _) => [1.0, 0.4, f64::NAN],
        (_, "color") => [1.0; 3],
        _ => [255.0; 3],
    };
    let mut out = [None; 3];
    for i in 0..3 {
        out[i] = if space.hue() == Some(i) { hue(c[i])? } else { component(c[i], whole[i])? };
    }
    let clamp = |v: &mut Option<f64>, lo: f64, hi: f64| *v = v.map(|v| v.clamp(lo, hi));
    match space {
        Space::Lab | Space::Lch => clamp(&mut out[0], 0.0, 100.0),
        Space::Oklab | Space::Oklch => clamp(&mut out[0], 0.0, 1.0),
        Space::Hsl => clamp(&mut out[1], 0.0, f64::INFINITY),
        _ if function != "color" && space == Space::Srgb => out = out.map(|v| v.map(|v| v / 255.0)),
        _ => {}
    }
    if matches!(space, Space::Lch | Space::Oklch) {
        clamp(&mut out[1], 0.0, f64::INFINITY);
    }
    Some(Color { space, c: out, alpha })
}

fn function_space(name: &str) -> Option<Space> {
    Some(match name {
        "rgb" | "rgba" => Space::Srgb,
        "hsl" | "hsla" => Space::Hsl,
        "hwb" => Space::Hwb,
        "lab" => Space::Lab,
        "lch" => Space::Lch,
        "oklab" => Space::Oklab,
        "oklch" => Space::Oklch,
        _ => return None,
    })
}

fn skip_ws(mut args: &[Cv]) -> &[Cv] {
    while args.first().is_some_and(Cv::is_ws) {
        args = &args[1..];
    }
    args
}

/// The keyword `args` start with, lowercased, and what follows it.
fn keyword(args: &[Cv]) -> Option<(String, &[Cv])> {
    let args = skip_ws(args);
    Some((args.first()?.ident()?.to_ascii_lowercase(), &args[1..]))
}

/// A color function of CSS Color 4 §9–10 or CSS Color 5 (`rgb()`, `hsl()` and `hwb()` only in
/// their relative form).
pub(crate) fn parse_function(name: &str, args: &[Cv]) -> Option<ColorValue> {
    match name {
        "color-mix" => return parse_mix(args).map(|m| ColorValue::Mix(Box::new(m))),
        "contrast-color" => {
            return Some(ColorValue::Contrast(Box::new(crate::values::parse_color(args)?)));
        }
        _ => {}
    }
    let (origin, args) = match keyword(args) {
        Some((k, rest)) if k == "from" => {
            let rest = skip_ws(rest);
            (Some(crate::values::parse_color_cv(rest.first()?)?), &rest[1..])
        }
        _ => (None, args),
    };
    let (space, args) = if name == "color" {
        let (space, rest) = keyword(args)?;
        (Space::predefined(&space)?, rest)
    } else {
        (function_space(name)?, args)
    };
    let Some(origin) = origin else {
        return components(name, space, args).map(ColorValue::Color);
    };
    let r = Relative { origin, function: name.to_string(), args: args.to_vec(), space };
    // Whether it parses doesn't depend on the origin's value.
    r.resolve(Rgba::BLACK, false)?;
    Some(ColorValue::Relative(Box::new(r)))
}

/// CSS Color 5 §3 `color-mix()`.
fn parse_mix(args: &[Cv]) -> Option<Mix> {
    let mut parts = args.split(Cv::is_comma).peekable();
    let (mut space, mut method) = (Space::Oklab, HueMethod::Shorter);
    if let Some((k, rest)) = parts.peek().and_then(|p| keyword(p)).filter(|(k, _)| k == "in") {
        debug_assert_eq!(k, "in");
        parts.next();
        let (name, rest) = keyword(rest)?;
        space = Space::predefined(&name).or_else(|| function_space(&name))?;
        if let Some((m, rest)) = keyword(rest) {
            method = match m.as_str() {
                "shorter" => HueMethod::Shorter,
                "longer" => HueMethod::Longer,
                "increasing" => HueMethod::Increasing,
                "decreasing" => HueMethod::Decreasing,
                _ => return None,
            };
            let (h, rest) = keyword(rest)?;
            if h != "hue" || space.hue().is_none() || !skip_ws(rest).is_empty() {
                return None;
            }
        } else if !skip_ws(rest).is_empty() {
            return None;
        }
    }
    let mut colors: Vec<(ColorValue, Option<f64>)> = Vec::new();
    for part in parts {
        let items: Vec<&Cv> = part.iter().filter(|c| !c.is_ws()).collect();
        let pct = |cv: &Cv| match cv {
            Cv::Token(Token::Percentage(p)) => Some(*p as f64 / 100.0),
            Cv::Function(f, a) => math(f, a, 1.0, false),
            _ => None,
        };
        let (c, p) = match items.as_slice() {
            [c] => (crate::values::parse_color_cv(c)?, None),
            [a, b] => match (crate::values::parse_color_cv(a), pct(b)) {
                (Some(c), Some(p)) => (c, Some(p)),
                _ => (crate::values::parse_color_cv(b)?, Some(pct(a)?)),
            },
            _ => return None,
        };
        if p.is_some_and(|p| !(0.0..=1.0).contains(&p)) {
            return None;
        }
        colors.push((c, p));
    }
    if colors.is_empty() {
        return None;
    }
    // §3.2 "normalize mix percentages".
    let given: f64 = colors.iter().filter_map(|c| c.1).sum();
    let omitted = colors.iter().filter(|c| c.1.is_none()).count();
    let rest = if omitted == 0 { 0.0 } else { (1.0 - given).max(0.0) / omitted as f64 };
    let total = given + rest * omitted as f64;
    if total <= 0.0 {
        return None;
    }
    let colors = colors.into_iter().map(|(c, p)| (c, p.unwrap_or(rest) / total)).collect();
    Some(Mix { space, hue: method, colors, alpha: if total < 1.0 - 1e-6 { total } else { 1.0 } })
}

/// CSS Color 5 §5 `contrast-color()`: black or white, whichever contrasts more with `c`
/// (WCAG 2.1 contrast; white on a tie).
pub(crate) fn contrast(c: &Color) -> Rgba {
    let y = to_xyz(c.space, c.values())[1].max(0.0);
    if 1.05 / (y + 0.05) >= (y + 0.05) / 0.05 {
        Rgba::WHITE
    } else {
        Rgba::BLACK
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Option<ColorValue> {
        crate::values::parse_color(&crate::parser::parse_component_values(s))
    }

    fn color(s: &str) -> Color {
        parse(s).unwrap_or_else(|| panic!("{s} doesn't parse")).color(Rgba::rgb(1, 2, 3), false)
    }

    #[track_caller]
    fn near(s: &str, space: Space, want: [f64; 4]) {
        let c = color(s).convert(space);
        let v = c.values();
        let got = [v[0], v[1], v[2], c.alpha()];
        // Legacy colors are 8-bit, and so off by up to 1/510 (more once unpremultiplied).
        let eps = if s.contains("hsl") { 0.006 } else { 0.0006 };
        assert!(got.iter().zip(want).all(|(a, b)| (a - b).abs() < eps), "{s}: {got:?}, not {want:?}");
    }

    /// The tests of WPT's css/css-color: each is sRGB's `green`, or white.
    #[test]
    fn spaces_reach_green() {
        for s in [
            "lab(46.2775% -47.5621 48.5837)",
            "lch(46.2775% 67.9892 134.3912)",
            "oklab(51.975% -0.1403 0.10768)",
            "oklch(51.975% 0.17686 142.495)",
            "color(srgb 0% 50.2% 0%)",
            "color(srgb-linear 0 0.21586 0)",
            "color(display-p3 0.21604 0.49418 0.13151)",
            "color(a98-rgb 0.281363 0.498012 0.116746)",
            "color(prophoto-rgb 0.230479 0.395789 0.129968)",
            "color(rec2020 0.235202 0.431704 0.085432)",
            "color(xyz-d50 0.08312 0.154746 0.020961)",
            "color(xyz 0.07719 0.15438 0.02573)",
            "color(xyz-d65 0.07719 0.15438 0.02573)",
        ] {
            assert_eq!(color(s).to_rgba(), Rgba::rgb(0, 128, 0), "{s}");
        }
        for s in ["color(rec2020 1 1 1)", "color(prophoto-rgb 1 1 1)", "oklch(1 0 none)", "lab(100 0 0)"] {
            assert_eq!(color(s).to_rgba(), Rgba::WHITE, "{s}");
        }
    }

    #[test]
    fn conversions_round_trip() {
        let all = [
            Space::Srgb,
            Space::SrgbLinear,
            Space::DisplayP3,
            Space::DisplayP3Linear,
            Space::A98Rgb,
            Space::ProphotoRgb,
            Space::Rec2020,
            Space::XyzD50,
            Space::XyzD65,
            Space::Hsl,
            Space::Hwb,
            Space::Lab,
            Space::Lch,
            Space::Oklab,
            Space::Oklch,
        ];
        for c in [[0.2, 0.4, 0.9], [0.99, 0.01, 0.5], [0.003, 0.002, 0.001], [0.5, 0.5, 0.4]] {
            let c = Color::new(Space::Srgb, c, 1.0);
            for s in all {
                let back = c.convert(s).convert(Space::Srgb).values();
                assert!(back.iter().zip(c.values()).all(|(a, b)| (a - b).abs() < 1e-6), "{s:?}: {back:?}");
            }
        }
    }

    #[test]
    fn wide_gamut_is_clipped() {
        assert_eq!(color("color(display-p3 0 1 0)").to_rgba(), Rgba::rgb(0, 255, 0));
        assert_eq!(color("color(srgb 2 -1 0.5 / 50%)").to_rgba(), Rgba::rgba(255, 0, 128, 128));
        near("crimson", Space::DisplayP3, [0.791711, 0.191507, 0.257367, 1.0]);
    }

    /// Expected values from css/css-color/parsing/color-computed-color-mix-function.html.
    #[test]
    fn mixes() {
        for (s, want) in [
            ("color-mix(in hsl, hsl(120deg 10% 20%), hsl(30deg 30% 40%))", [0.33, 0.36, 0.24, 1.0]),
            (
                "color-mix(in hsl, 25% hsl(120deg 10% 20%), hsl(30deg 30% 40%))",
                [0.4375, 0.415625, 0.2625, 1.0],
            ),
            (
                "color-mix(in hsl, hsl(120deg 10% 20%) 12.5%, hsl(30deg 30% 40%) 37.5%)",
                [0.4375, 0.415625, 0.2625, 0.5],
            ),
            (
                "color-mix(in hsl, hsl(120deg 10% 20% / .4), hsl(30deg 30% 40% / .8))",
                [0.372222, 0.411111, 0.255556, 0.6],
            ),
            ("color-mix(in hsl, transparent 10%, hsl(30deg 30% 40%))", [0.52, 0.4, 0.28, 0.9]),
            ("color-mix(in hsl, white 10%, blue)", [0.145, 0.145, 0.955, 1.0]),
            (
                "color-mix(in hsl longer hue, hsl(40deg 50% 50%), hsl(60deg 50% 50%))",
                [0.25, 0.333333, 0.75, 1.0],
            ),
            (
                "color-mix(in hsl increasing hue, hsl(60deg 50% 50%), hsl(40deg 50% 50%))",
                [0.25, 0.333333, 0.75, 1.0],
            ),
            ("color-mix(in srgb, red, blue)", [0.5, 0.0, 0.5, 1.0]),
        ] {
            near(s, Space::Srgb, want);
        }
        // currentcolor is resolved when it is used.
        near(
            "color-mix(in srgb, currentcolor 100%, red 0%)",
            Space::Srgb,
            [1.0 / 255.0, 2.0 / 255.0, 3.0 / 255.0, 1.0],
        );
        // Missing components come from the other color.
        near(
            "color-mix(in oklch, oklch(0.5 0.1 none), oklch(0.7 0.1 40))",
            Space::Oklch,
            [0.6, 0.1, 40.0, 1.0],
        );
        for bad in [
            "color-mix(in srgb, red 0%, blue 0%)",
            "color-mix(in srgb, red -10%, blue)",
            "color-mix(in srgb, red 110%, blue)",
            "color-mix(in srgb shorter hue, red, blue)",
            "color-mix(in cmyk, red, blue)",
            "color-mix(red blue)",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn relative_colors() {
        near("rgb(from rebeccapurple r g b)", Space::Srgb, [0.4, 0.2, 0.6, 1.0]);
        near("rgb(from rebeccapurple b g r / 50%)", Space::Srgb, [0.6, 0.2, 0.4, 0.5]);
        near("rgb(from rgb(20% 40% 60% / 80%) r g b)", Space::Srgb, [0.2, 0.4, 0.6, 0.8]);
        near("rgb(from red calc(r / 2) 0 0 / calc(alpha * 0.5))", Space::Srgb, [0.5, 0.0, 0.0, 0.5]);
        near(
            "oklch(from oklch(0.7 0.1 40) calc(l - 0.2) c calc(h + 30))",
            Space::Oklch,
            [0.5, 0.1, 70.0, 1.0],
        );
        near(
            "color(from color(display-p3 0.1 0.2 0.3) display-p3 b g r)",
            Space::DisplayP3,
            [0.3, 0.2, 0.1, 1.0],
        );
        near("rgb(from currentcolor r g b)", Space::Srgb, [1.0 / 255.0, 2.0 / 255.0, 3.0 / 255.0, 1.0]);
        for bad in ["rgb(from red r g)", "rgb(from red r g x)", "lab(from red r g b)", "rgb(from r g b)"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn syntax_and_serialization() {
        for bad in [
            "color(srgb 1 1)",
            "color(srgb 1 1 1 1)",
            "color(cmyk 1 1 1)",
            "color(display-p3 10deg 0 0)",
            "lab(10%, 20, 30)",
            "oklch(50% 0.1 10px)",
            "color()",
            "lab()",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
        assert_eq!(
            color("color(display-p3 3 none .2 / .6)").serialize(),
            "color(display-p3 3 none 0.2 / 0.6)"
        );
        assert_eq!(color("color(srgb 100% 0.25 calc(1 / 2))").serialize(), "color(srgb 1 0.25 0.5)");
        assert_eq!(color("contrast-color(yellow)").to_rgba(), Rgba::BLACK);
        assert_eq!(color("contrast-color(navy)").to_rgba(), Rgba::WHITE);
        // Out-of-range math never panics.
        for s in [
            "oklch(calc(1/0) calc(1/0) calc(1/0))",
            "color(xyz 1e38 -1e38 1e38 / 1e38)",
            "lab(1e39 1e39 1e39)",
        ] {
            if let Some(c) = parse(s) {
                c.resolve(Rgba::BLACK, false);
            }
        }
    }
}
