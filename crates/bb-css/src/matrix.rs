//! Matrices that transform boxes, and what lies between two of them (CSS Transforms 2 §13, §14).

/// A 4×4 matrix: `m[c][r]` is column c, row r (so m11 = m[0][0], m21 = m[1][0], m41 = m[3][0]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mat {
    pub m: [[f64; 4]; 4],
    pub is_2d: bool,
}

impl Mat {
    pub const IDENTITY: Mat = Mat {
        m: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]],
        is_2d: true,
    };

    pub fn from_2d(a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) -> Mat {
        let mut m = Mat::IDENTITY;
        m.m[0][0] = a;
        m.m[0][1] = b;
        m.m[1][0] = c;
        m.m[1][1] = d;
        m.m[3][0] = e;
        m.m[3][1] = f;
        m
    }

    /// From 16 values in column order (m11, m12, … m44).
    pub fn from_16(v: &[f64]) -> Mat {
        let mut m = Mat::IDENTITY;
        for (i, x) in v.iter().take(16).enumerate() {
            m.m[i / 4][i % 4] = *x;
        }
        m.is_2d = false;
        m
    }

    pub fn values(&self) -> [f64; 16] {
        let mut out = [0.0; 16];
        for (i, o) in out.iter_mut().enumerate() {
            *o = self.m[i / 4][i % 4];
        }
        out
    }

    /// `self × o`.
    pub fn mul(&self, o: &Mat) -> Mat {
        let mut r = [[0.0; 4]; 4];
        for (c, col) in r.iter_mut().enumerate() {
            for (row, x) in col.iter_mut().enumerate() {
                *x = (0..4).map(|k| self.m[k][row] * o.m[c][k]).sum();
            }
        }
        Mat { m: r, is_2d: self.is_2d && o.is_2d }
    }

    pub fn translate(x: f64, y: f64, z: f64) -> Mat {
        let mut m = Mat::IDENTITY;
        m.m[3][0] = x;
        m.m[3][1] = y;
        m.m[3][2] = z;
        m.is_2d = z == 0.0;
        m
    }

    pub fn scale(x: f64, y: f64, z: f64) -> Mat {
        let mut m = Mat::IDENTITY;
        m.m[0][0] = x;
        m.m[1][1] = y;
        m.m[2][2] = z;
        m.is_2d = z == 1.0;
        m
    }

    /// CSS Transforms 2 §13 rotate3d(x, y, z, angle in degrees).
    pub fn rotate_axis(x: f64, y: f64, z: f64, deg: f64) -> Mat {
        let len = (x * x + y * y + z * z).sqrt();
        let mut m = Mat::IDENTITY;
        m.is_2d = x == 0.0 && y == 0.0;
        if len == 0.0 || !len.is_finite() {
            return m;
        }
        let (x, y, z) = (x / len, y / len, z / len);
        // (Quarter turns are exact, so that a box seen from its edge isn't there.)
        let quarter = (deg / 90.0).rem_euclid(4.0);
        let (sc, sq) = match [0.0, 1.0, 2.0, 3.0].iter().position(|q| *q == quarter) {
            Some(q) => [(0.0, 0.0), (0.5, 0.5), (0.0, 1.0), (-0.5, 0.5)][q],
            None => {
                let (sin, cos) = (deg.to_radians() / 2.0).sin_cos();
                (sin * cos, sin * sin)
            }
        };
        m.m[0][0] = 1.0 - 2.0 * (y * y + z * z) * sq;
        m.m[0][1] = 2.0 * (x * y * sq + z * sc);
        m.m[0][2] = 2.0 * (x * z * sq - y * sc);
        m.m[1][0] = 2.0 * (x * y * sq - z * sc);
        m.m[1][1] = 1.0 - 2.0 * (x * x + z * z) * sq;
        m.m[1][2] = 2.0 * (y * z * sq + x * sc);
        m.m[2][0] = 2.0 * (x * z * sq + y * sc);
        m.m[2][1] = 2.0 * (y * z * sq - x * sc);
        m.m[2][2] = 1.0 - 2.0 * (x * x + y * y) * sq;
        m
    }

    pub fn skew(ax_deg: f64, ay_deg: f64) -> Mat {
        let mut m = Mat::IDENTITY;
        m.m[1][0] = ax_deg.to_radians().tan();
        m.m[0][1] = ay_deg.to_radians().tan();
        m
    }

    /// The matrix of `perspective()`: None is no perspective, and less than 1px counts as that much
    /// (CSS Transforms 2 §12.1).
    pub fn perspective(d: Option<f64>) -> Mat {
        let mut m = Mat::IDENTITY;
        if let Some(d) = d {
            m.is_2d = false;
            m.m[2][3] = -1.0 / d.max(1.0);
        }
        m
    }

    pub fn is_identity(&self) -> bool {
        self.m == Mat::IDENTITY.m
    }

    /// The inverse, or None when it isn't invertible.
    pub fn inverse(&self) -> Option<Mat> {
        if self.is_2d {
            let [a, b, c, d, e, f] =
                [self.m[0][0], self.m[0][1], self.m[1][0], self.m[1][1], self.m[3][0], self.m[3][1]];
            let det = a * d - b * c;
            if det == 0.0 || !det.is_finite() {
                return None;
            }
            return Some(Mat::from_2d(
                d / det,
                -b / det,
                -c / det,
                a / det,
                (c * f - d * e) / det,
                (b * e - a * f) / det,
            ));
        }
        // The adjugate divided by the determinant (cofactor expansion), on the 16 values in
        // column order.
        let m = self.values();
        let mut inv = [0.0f64; 16];
        inv[0] = m[5] * m[10] * m[15] - m[5] * m[11] * m[14] - m[9] * m[6] * m[15]
            + m[9] * m[7] * m[14]
            + m[13] * m[6] * m[11]
            - m[13] * m[7] * m[10];
        inv[4] = -m[4] * m[10] * m[15] + m[4] * m[11] * m[14] + m[8] * m[6] * m[15]
            - m[8] * m[7] * m[14]
            - m[12] * m[6] * m[11]
            + m[12] * m[7] * m[10];
        inv[8] = m[4] * m[9] * m[15] - m[4] * m[11] * m[13] - m[8] * m[5] * m[15]
            + m[8] * m[7] * m[13]
            + m[12] * m[5] * m[11]
            - m[12] * m[7] * m[9];
        inv[12] = -m[4] * m[9] * m[14] + m[4] * m[10] * m[13] + m[8] * m[5] * m[14]
            - m[8] * m[6] * m[13]
            - m[12] * m[5] * m[10]
            + m[12] * m[6] * m[9];
        inv[1] = -m[1] * m[10] * m[15] + m[1] * m[11] * m[14] + m[9] * m[2] * m[15]
            - m[9] * m[3] * m[14]
            - m[13] * m[2] * m[11]
            + m[13] * m[3] * m[10];
        inv[5] = m[0] * m[10] * m[15] - m[0] * m[11] * m[14] - m[8] * m[2] * m[15]
            + m[8] * m[3] * m[14]
            + m[12] * m[2] * m[11]
            - m[12] * m[3] * m[10];
        inv[9] = -m[0] * m[9] * m[15] + m[0] * m[11] * m[13] + m[8] * m[1] * m[15]
            - m[8] * m[3] * m[13]
            - m[12] * m[1] * m[11]
            + m[12] * m[3] * m[9];
        inv[13] = m[0] * m[9] * m[14] - m[0] * m[10] * m[13] - m[8] * m[1] * m[14]
            + m[8] * m[2] * m[13]
            + m[12] * m[1] * m[10]
            - m[12] * m[2] * m[9];
        inv[2] = m[1] * m[6] * m[15] - m[1] * m[7] * m[14] - m[5] * m[2] * m[15]
            + m[5] * m[3] * m[14]
            + m[13] * m[2] * m[7]
            - m[13] * m[3] * m[6];
        inv[6] = -m[0] * m[6] * m[15] + m[0] * m[7] * m[14] + m[4] * m[2] * m[15]
            - m[4] * m[3] * m[14]
            - m[12] * m[2] * m[7]
            + m[12] * m[3] * m[6];
        inv[10] = m[0] * m[5] * m[15] - m[0] * m[7] * m[13] - m[4] * m[1] * m[15]
            + m[4] * m[3] * m[13]
            + m[12] * m[1] * m[7]
            - m[12] * m[3] * m[5];
        inv[14] = -m[0] * m[5] * m[14] + m[0] * m[6] * m[13] + m[4] * m[1] * m[14]
            - m[4] * m[2] * m[13]
            - m[12] * m[1] * m[6]
            + m[12] * m[2] * m[5];
        inv[3] = -m[1] * m[6] * m[11] + m[1] * m[7] * m[10] + m[5] * m[2] * m[11]
            - m[5] * m[3] * m[10]
            - m[9] * m[2] * m[7]
            + m[9] * m[3] * m[6];
        inv[7] = m[0] * m[6] * m[11] - m[0] * m[7] * m[10] - m[4] * m[2] * m[11]
            + m[4] * m[3] * m[10]
            + m[8] * m[2] * m[7]
            - m[8] * m[3] * m[6];
        inv[11] = -m[0] * m[5] * m[11] + m[0] * m[7] * m[9] + m[4] * m[1] * m[11]
            - m[4] * m[3] * m[9]
            - m[8] * m[1] * m[7]
            + m[8] * m[3] * m[5];
        inv[15] = m[0] * m[5] * m[10] - m[0] * m[6] * m[9] - m[4] * m[1] * m[10]
            + m[4] * m[2] * m[9]
            + m[8] * m[1] * m[6]
            - m[8] * m[2] * m[5];
        let det = m[0] * inv[0] + m[1] * inv[4] + m[2] * inv[8] + m[3] * inv[12];
        if det == 0.0 || !det.is_finite() {
            return None;
        }
        let out: Vec<f64> = inv.iter().map(|x| x / det).collect();
        if out.iter().any(|v| !v.is_finite()) {
            return None;
        }
        Some(Mat::from_16(&out))
    }

    pub fn transform(&self, p: [f64; 4]) -> [f64; 4] {
        let mut out = [0.0; 4];
        for (r, o) in out.iter_mut().enumerate() {
            *o = (0..4).map(|c| self.m[c][r] * p[c]).sum();
        }
        out
    }
}

// ---- interpolation of matrices ----

type V3 = [f64; 3];

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn mixed<const N: usize>(a: [f64; N], b: [f64; N], p: f64) -> [f64; N] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * p)
}

/// A rotation as (x, y, z, w).
pub type Quaternion = [f64; 4];

/// The rotation by `deg` around `axis`.
pub fn quaternion(axis: V3, deg: f64) -> Quaternion {
    let len = dot(&axis, &axis).sqrt();
    if len == 0.0 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    let (s, c) = (deg.to_radians() / 2.0).sin_cos();
    [axis[0] / len * s, axis[1] / len * s, axis[2] / len * s, c]
}

/// The axis and the angle in degrees that a rotation has.
pub fn axis_angle(q: Quaternion) -> (V3, f64) {
    let s = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2]).sqrt();
    if s < 1e-9 {
        return ([0.0, 0.0, 1.0], 0.0);
    }
    ([q[0] / s, q[1] / s, q[2] / s], (2.0 * s.atan2(q[3])).to_degrees())
}

/// Rotation `b` and then `a`.
pub fn multiply(a: Quaternion, b: Quaternion) -> Quaternion {
    let v = cross([a[0], a[1], a[2]], [b[0], b[1], b[2]]);
    [
        a[3] * b[0] + b[3] * a[0] + v[0],
        a[3] * b[1] + b[3] * a[1] + v[1],
        a[3] * b[2] + b[3] * a[2] + v[2],
        a[3] * b[3] - dot(&a[..3], &b[..3]),
    ]
}

/// So far from `a` to `b` (CSS Transforms 2 §14.2.3 "interpolation of quaternions"), the short way
/// around, as browsers go.
pub fn slerp(a: Quaternion, b: Quaternion, p: f64) -> Quaternion {
    let product = dot(&a, &b).clamp(-1.0, 1.0);
    if product < 0.0 {
        return slerp(a.map(|x| -x), b, p);
    }
    if product > 1.0 - 1e-12 {
        return a;
    }
    let theta = product.acos();
    let w = (p * theta).sin() / (1.0 - product * product).sqrt();
    let k = (p * theta).cos() - product * w;
    std::array::from_fn(|i| a[i] * k + b[i] * w)
}

/// A 2D matrix as a translation, a rotation, a skew and a scale. (CSS Transforms 1 §11.1 leaves the
/// skew as what remains of the matrix; browsers, and the tests of the standard, do as in 3D.)
struct Flat {
    translate: [f64; 2],
    scale: [f64; 2],
    /// In degrees.
    angle: f64,
    skew: f64,
}

impl Flat {
    fn of(m: &Mat) -> Flat {
        let (a, b, c, d) = (m.m[0][0], m.m[0][1], m.m[1][0], m.m[1][1]);
        let det = a * d - b * c;
        // One axis is flipped if the determinant is negative.
        let x = if det < 0.0 && a < d { -a.hypot(b) } else { a.hypot(b) };
        let y = det / x;
        Flat {
            translate: [m.m[3][0], m.m[3][1]],
            scale: [x, y],
            angle: (b / x).atan2(a / x).to_degrees(),
            skew: (a * c + b * d) / (x * y),
        }
    }

    fn matrix(&self) -> Mat {
        Mat::translate(self.translate[0], self.translate[1], 0.0)
            .mul(&Mat::rotate_axis(0.0, 0.0, 1.0, self.angle))
            .mul(&Mat::from_2d(1.0, 0.0, self.skew, 1.0, 0.0, 0.0))
            .mul(&Mat::scale(self.scale[0], self.scale[1], 1.0))
    }

    fn mix(mut self, mut to: Flat, p: f64) -> Flat {
        // Where one has its x axis flipped and the other its y axis, one of them is turned instead.
        let flipped = |a: &Flat, b: &Flat| a.scale[0] < 0.0 && b.scale[1] < 0.0;
        if flipped(&self, &to) || flipped(&to, &self) {
            self.scale = self.scale.map(|s| -s);
            self.angle += if self.angle < 0.0 { 180.0 } else { -180.0 };
        }
        // Not the long way around.
        if (self.angle - to.angle).abs() > 180.0 {
            if self.angle > to.angle {
                self.angle -= 360.0;
            } else {
                to.angle -= 360.0;
            }
        }
        Flat {
            translate: mixed(self.translate, to.translate, p),
            scale: mixed(self.scale, to.scale, p),
            angle: self.angle + (to.angle - self.angle) * p,
            skew: self.skew + (to.skew - self.skew) * p,
        }
    }
}

/// CSS Transforms 2 §14.1 "decomposing a 3D matrix".
struct Parts {
    translate: V3,
    scale: V3,
    /// XY, XZ and YZ.
    skew: V3,
    perspective: [f64; 4],
    rotation: Quaternion,
}

impl Parts {
    fn of(m: &Mat) -> Option<Parts> {
        let w = m.m[3][3];
        if w == 0.0 {
            return None;
        }
        let m = m.m.map(|c| c.map(|v| v / w));
        let mut upright = Mat { m, is_2d: false };
        for c in 0..3 {
            upright.m[c][3] = 0.0;
        }
        upright.m[3][3] = 1.0;
        let inverse = upright.inverse()?;
        let rhs = [m[0][3], m[1][3], m[2][3], m[3][3]];
        let perspective = if rhs[..3] == [0.0; 3] {
            [0.0, 0.0, 0.0, 1.0]
        } else {
            // (By the transposed inverse.)
            std::array::from_fn(|c| dot(&inverse.m[c], &rhs))
        };
        let mut row: [V3; 3] = std::array::from_fn(|i| [m[i][0], m[i][1], m[i][2]]);
        let (mut scale, mut skew) = ([0.0; 3], [0.0; 3]);
        let normalize = |v: &mut V3| {
            let len = dot(v, v).sqrt();
            if len != 0.0 {
                *v = v.map(|x| x / len);
            }
            len
        };
        let without = |v: V3, of: V3, by: f64| std::array::from_fn(|i| v[i] - of[i] * by);
        scale[0] = normalize(&mut row[0]);
        skew[0] = dot(&row[0], &row[1]);
        row[1] = without(row[1], row[0], skew[0]);
        scale[1] = normalize(&mut row[1]);
        skew[0] /= scale[1];
        skew[1] = dot(&row[0], &row[2]);
        row[2] = without(row[2], row[0], skew[1]);
        skew[2] = dot(&row[1], &row[2]);
        row[2] = without(row[2], row[1], skew[2]);
        scale[2] = normalize(&mut row[2]);
        skew[1] /= scale[2];
        skew[2] /= scale[2];
        // The coordinate system is flipped if its determinant is -1.
        if dot(&row[0], &cross(row[1], row[2])) < 0.0 {
            scale = scale.map(|s| -s);
            row = row.map(|r| r.map(|x| -x));
        }
        let half = |v: f64| 0.5 * v.max(0.0).sqrt();
        let (x, y, z) = (row[0][0], row[1][1], row[2][2]);
        let sign = |v: f64, minus: bool| if minus { -v } else { v };
        let rotation = [
            sign(half(1.0 + x - y - z), row[2][1] > row[1][2]),
            sign(half(1.0 - x + y - z), row[0][2] > row[2][0]),
            sign(half(1.0 - x - y + z), row[1][0] > row[0][1]),
            half(1.0 + x + y + z),
        ];
        Some(Parts { translate: [m[3][0], m[3][1], m[3][2]], scale, skew, perspective, rotation })
    }

    /// §14.4 "recomposing to a 3D matrix".
    fn matrix(&self) -> Mat {
        let mut m = Mat { is_2d: false, ..Mat::IDENTITY };
        for c in 0..4 {
            m.m[c][3] = self.perspective[c];
        }
        let [x, y, z] = self.translate;
        m = m.mul(&Mat::translate(x, y, z));
        let (axis, deg) = axis_angle(self.rotation);
        m = m.mul(&Mat::rotate_axis(axis[0], axis[1], axis[2], deg));
        for (i, (c, r)) in [(1, 0), (2, 0), (2, 1)].into_iter().enumerate().rev() {
            if self.skew[i] != 0.0 {
                let mut s = Mat { is_2d: false, ..Mat::IDENTITY };
                s.m[c][r] = self.skew[i];
                m = m.mul(&s);
            }
        }
        m.mul(&Mat::scale(self.scale[0], self.scale[1], self.scale[2]))
    }
}

/// How two matrices make one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Combine {
    /// So far from the first to the second.
    Mix(f64),
    /// The second accumulated onto so many times the first.
    Repeat(f64),
}

impl Mat {
    /// Whether it does nothing in depth, however it was made.
    pub fn is_flat(&self) -> bool {
        let m = &self.m;
        m[2] == [0.0, 0.0, 1.0, 0.0]
            && [m[0][2], m[0][3], m[1][2], m[1][3], m[3][2]] == [0.0; 5]
            && m[3][3] == 1.0
    }

    /// The matrix with its depth left out (CSS Transforms 2 §4.1 "flattening"): what is in the plane
    /// it is for has no depth for what is around that.
    pub fn flattened(&self) -> Mat {
        let mut m = *self;
        for i in 0..4 {
            m.m[2][i] = 0.0;
            m.m[i][2] = 0.0;
        }
        m.m[2][2] = 1.0;
        m
    }

    /// §4.4: whether the back of the plane is seen.
    pub fn shows_back(&self) -> bool {
        self.inverse().is_some_and(|i| i.m[2][2] < 0.0)
    }

    /// The matrices combined by what they decompose into (§13 "interpolation of matrices"); None if
    /// that isn't possible.
    pub fn combine(&self, to: &Mat, how: Combine) -> Option<Mat> {
        if self.is_flat() && to.is_flat() {
            let singular = |m: &Mat| m.m[0][0] * m.m[1][1] - m.m[0][1] * m.m[1][0] == 0.0;
            if singular(self) || singular(to) {
                return None;
            }
            if let Combine::Mix(p) = how {
                return Some(Flat::of(self).mix(Flat::of(to), p).matrix());
            }
        }
        let (a, b) = (Parts::of(self)?, Parts::of(to)?);
        let parts = match how {
            Combine::Mix(p) => Parts {
                translate: mixed(a.translate, b.translate, p),
                scale: mixed(a.scale, b.scale, p),
                skew: mixed(a.skew, b.skew, p),
                perspective: mixed(a.perspective, b.perspective, p),
                rotation: slerp(a.rotation, b.rotation, p),
            },
            Combine::Repeat(n) => {
                let sum = |x: V3, y: V3| std::array::from_fn(|i| x[i] * n + y[i]);
                let (axis, deg) = axis_angle(a.rotation);
                let mut perspective: [f64; 4] =
                    std::array::from_fn(|i| a.perspective[i] * n + b.perspective[i]);
                perspective[3] -= n;
                Parts {
                    translate: sum(a.translate, b.translate),
                    // (These begin at 1.)
                    scale: std::array::from_fn(|i| (a.scale[i] - 1.0) * n + b.scale[i]),
                    skew: sum(a.skew, b.skew),
                    perspective,
                    rotation: multiply(quaternion(axis, deg * n), b.rotation),
                }
            }
        };
        let mut m = parts.matrix();
        m.is_2d = self.is_2d && to.is_2d;
        Some(m)
    }
}

impl std::fmt::Display for Mat {
    /// `matrix()`, or `matrix3d()` if it does anything in depth (§16 "serialization of the computed
    /// value").
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // (What turning all the way around leaves over isn't any depth.)
        let rounded = Mat { m: self.m.map(|c| c.map(|v| (v * 1e6).round() / 1e6 + 0.0)), ..*self };
        let m = &rounded.m;
        if rounded.is_flat() {
            let v = [m[0][0], m[0][1], m[1][0], m[1][1], m[3][0], m[3][1]];
            write!(f, "matrix({})", v.map(plain).join(", "))
        } else {
            write!(f, "matrix3d({})", self.values().map(plain).join(", "))
        }
    }
}

/// A number with at most six decimals.
pub fn plain(v: f64) -> String {
    format!("{}", (v * 1e6).round() / 1e6 + 0.0)
}
