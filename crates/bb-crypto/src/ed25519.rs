//! Ed25519 signature verification (RFC 8032 §5.1.7). Only verification: every input is public,
//! so nothing here needs to run in constant time.

/// An element of the field of integers modulo p = 2^255 - 19, as five 51-bit limbs (least
/// significant first). Between operations every limb is below 2^52.
#[derive(Clone, Copy)]
struct Field([u64; 5]);

const MASK: u64 = (1 << 51) - 1;
const ZERO: Field = Field([0; 5]);
const ONE: Field = Field([1, 0, 0, 0, 0]);

impl Field {
    fn small(n: u64) -> Field {
        Field([n, 0, 0, 0, 0])
    }

    /// The low 255 bits of `bytes`, little-endian; None if they are p or more.
    fn from_bytes(bytes: &[u8; 32]) -> Option<Field> {
        let bit = |i: usize| u64::from(bytes[i / 8] >> (i % 8) & 1);
        let mut limbs = [0u64; 5];
        for (l, limb) in limbs.iter_mut().enumerate() {
            for i in 0..51 {
                *limb |= bit(l * 51 + i) << i;
            }
        }
        let value = Field(limbs);
        let mut low = *bytes;
        low[31] &= 0x7f;
        (value.to_bytes() == low).then_some(value)
    }

    /// Bring every limb below 2^52, folding what passes 2^255 back in times 19.
    fn carry(mut self) -> Field {
        let mut carry = 0;
        for limb in &mut self.0 {
            *limb += carry;
            carry = *limb >> 51;
            *limb &= MASK;
        }
        self.0[0] += carry * 19;
        self
    }

    fn to_bytes(self) -> [u8; 32] {
        // (Twice: a carry out of the top can leave the lowest limb with one of its own.)
        let mut v = self.carry().carry();
        // v is now below 2^255 + 2^51: it is reduced by subtracting p at most twice, which is
        // adding 19 and dropping bit 255.
        for _ in 0..2 {
            let mut t = v;
            t.0[0] += 19;
            for i in 0..4 {
                t.0[i + 1] += t.0[i] >> 51;
                t.0[i] &= MASK;
            }
            if t.0[4] >> 51 != 0 {
                t.0[4] &= MASK;
                v = t;
            }
        }
        let mut out = [0u8; 32];
        for i in 0..255 {
            out[i / 8] |= ((v.0[i / 51] >> (i % 51) & 1) as u8) << (i % 8);
        }
        out
    }

    fn add(self, o: Field) -> Field {
        Field(std::array::from_fn(|i| self.0[i] + o.0[i])).carry()
    }

    fn sub(self, o: Field) -> Field {
        // Adding 4p keeps every limb positive.
        let four_p = |i: usize| if i == 0 { (MASK - 18) * 4 } else { MASK * 4 };
        Field(std::array::from_fn(|i| self.0[i] + four_p(i) - o.0[i])).carry()
    }

    fn neg(self) -> Field {
        ZERO.sub(self)
    }

    fn mul(self, o: Field) -> Field {
        let mut wide = [0u128; 5];
        for (i, &a) in self.0.iter().enumerate() {
            for (j, &b) in o.0.iter().enumerate() {
                // 2^255 is 19 modulo p.
                let fold = if i + j >= 5 { 19 } else { 1 };
                wide[(i + j) % 5] += u128::from(a) * u128::from(b) * fold;
            }
        }
        let mut limbs = [0u64; 5];
        let mut carry = 0u128;
        for (limb, w) in limbs.iter_mut().zip(wide) {
            let w = w + carry;
            *limb = w as u64 & MASK;
            carry = w >> 51;
        }
        // (The last carry is below 2^64: it goes back in in two parts.)
        let low = u128::from(limbs[0]) + carry * 19;
        limbs[0] = low as u64 & MASK;
        limbs[1] += (low >> 51) as u64;
        Field(limbs).carry()
    }

    /// self^e, for the exponent whose little-endian bytes are `low`, 30 times 0xff, `high`.
    fn pow(self, low: u8, high: u8) -> Field {
        let mut out = ONE;
        for i in (0..32).rev() {
            let byte = match i {
                0 => low,
                31 => high,
                _ => 0xff,
            };
            for bit in (0..8).rev() {
                out = out.mul(out);
                if byte >> bit & 1 == 1 {
                    out = out.mul(self);
                }
            }
        }
        out
    }

    /// self^(p-2).
    fn invert(self) -> Field {
        self.pow(0xeb, 0x7f)
    }

    fn is(self, o: Field) -> bool {
        self.to_bytes() == o.to_bytes()
    }
}

/// The curve's constant d = -121665/121666 (§5.1).
fn curve_d() -> Field {
    Field::small(121_665).neg().mul(Field::small(121_666).invert())
}

/// A point in extended homogeneous coordinates (§5.1.4): x = X/Z, y = Y/Z, xy = T/Z.
#[derive(Clone, Copy)]
struct Point {
    x: Field,
    y: Field,
    z: Field,
    t: Field,
}

impl Point {
    const NEUTRAL: Point = Point { x: ZERO, y: ONE, z: ONE, t: ZERO };

    /// §5.1.4 the addition formula, which is complete (it doubles too).
    fn add(self, o: Point, d2: Field) -> Point {
        let a = self.y.sub(self.x).mul(o.y.sub(o.x));
        let b = self.y.add(self.x).mul(o.y.add(o.x));
        let c = self.t.mul(d2).mul(o.t);
        let d = self.z.mul(o.z);
        let d = d.add(d);
        let (e, f, g, h) = (b.sub(a), d.sub(c), d.add(c), b.add(a));
        Point { x: e.mul(f), y: g.mul(h), z: f.mul(g), t: e.mul(h) }
    }

    fn neg(self) -> Point {
        Point { x: self.x.neg(), t: self.t.neg(), ..self }
    }

    /// §5.1.3 decoding: None if the bytes aren't a point's.
    fn decode(bytes: &[u8; 32]) -> Option<Point> {
        let y = Field::from_bytes(bytes)?;
        let sign = bytes[31] >> 7;
        // x² = (y² - 1) / (d y² + 1) = u / v; the candidate root is u v³ (u v⁷)^((p-5)/8).
        let yy = y.mul(y);
        let u = yy.sub(ONE);
        let v = curve_d().mul(yy).add(ONE);
        let v3 = v.mul(v).mul(v);
        let v7 = v3.mul(v3).mul(v);
        let mut x = u.mul(v3).mul(u.mul(v7).pow(0xfd, 0x0f));
        let vxx = v.mul(x).mul(x);
        if vxx.is(u.neg()) {
            // Times the square root of -1, 2^((p-1)/4).
            x = x.mul(Field::small(2).pow(0xfb, 0x1f));
        } else if !vxx.is(u) {
            return None;
        }
        if x.is(ZERO) && sign == 1 {
            return None;
        }
        if x.to_bytes()[0] & 1 != sign {
            x = x.neg();
        }
        Some(Point { x, y, z: ONE, t: x.mul(y) })
    }

    /// §5.1.2 encoding.
    fn encode(self) -> [u8; 32] {
        let z = self.z.invert();
        let mut out = self.y.mul(z).to_bytes();
        out[31] |= (self.x.mul(z).to_bytes()[0] & 1) << 7;
        out
    }
}

/// The base point: y = 4/5, x even (§5.1).
const BASE: [u8; 32] = {
    let mut b = [0x66; 32];
    b[0] = 0x58;
    b
};

/// The base point's order, L = 2^252 + 27742317777372353535851937790883648493.
const ORDER: [u64; 4] = [0x5812_631a_5cf5_d3ed, 0x14de_f9de_a2f7_9cd6, 0, 0x1000_0000_0000_0000];

/// `n` minus L, or None if it is less.
fn less_order(n: [u64; 4]) -> Option<[u64; 4]> {
    let mut out = [0; 4];
    let mut borrow = false;
    for i in 0..4 {
        let (d, b1) = n[i].overflowing_sub(ORDER[i]);
        let (d, b2) = d.overflowing_sub(u64::from(borrow));
        out[i] = d;
        borrow = b1 || b2;
    }
    (!borrow).then_some(out)
}

/// Little-endian `bytes` modulo L.
fn reduce(bytes: &[u8; 64]) -> [u64; 4] {
    let mut n = [0u64; 4];
    for i in (0..512).rev() {
        // n is below L, so twice it still fits.
        let mut next = u64::from(bytes[i / 8] >> (i % 8) & 1);
        for limb in &mut n {
            let top = *limb >> 63;
            *limb = *limb << 1 | next;
            next = top;
        }
        n = less_order(n).unwrap_or(n);
    }
    n
}

/// Whether `signature` is the one of `message` under the public key `key` (§5.1.7, with the
/// equation without its cofactor, [S]B = R + [k]A).
pub fn verify(key: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
    let (r, s) = signature.split_at(32);
    let s: [u64; 4] = std::array::from_fn(|i| (0..8).fold(0, |n, j| n | u64::from(s[i * 8 + j]) << (j * 8)));
    // An S of L or more is refused: it would be a second signature of the same message.
    if less_order(s).is_some() {
        return false;
    }
    let (Some(a), Some(base)) = (Point::decode(key), Point::decode(&BASE)) else { return false };
    let mut hashed = Vec::with_capacity(64 + message.len());
    hashed.extend_from_slice(r);
    hashed.extend_from_slice(key);
    hashed.extend_from_slice(message);
    let k = reduce(&crate::sha512(&hashed));
    // [S]B - [k]A, both multiplications in one pass over the scalars' bits.
    let d = curve_d();
    let d2 = d.add(d);
    let minus_a = a.neg();
    let mut sum = Point::NEUTRAL;
    for i in (0..256).rev() {
        sum = sum.add(sum, d2);
        if s[i / 64] >> (i % 64) & 1 == 1 {
            sum = sum.add(base, d2);
        }
        if k[i / 64] >> (i % 64) & 1 == 1 {
            sum = sum.add(minus_a, d2);
        }
    }
    sum.encode() == r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex<const N: usize>(s: &str) -> [u8; N] {
        std::array::from_fn(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap())
    }

    /// RFC 8032 §7.1: (public key, message, signature).
    const VECTORS: [(&str, &[u8], &str); 3] = [
        (
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
            b"",
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        ),
        (
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
            &[0x72],
            "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
        ),
        (
            "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
            &[0xaf, 0x82],
            "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a",
        ),
    ];

    #[test]
    fn rfc_8032_vectors() {
        for (key, message, signature) in VECTORS {
            let (key, signature) = (hex(key), hex(signature));
            assert!(verify(&key, message, &signature));
            // Anything changed: the message, either half of the signature, the key.
            assert!(!verify(&key, b"other", &signature));
            for i in [0, 31, 32, 60] {
                let mut bad = signature;
                bad[i] ^= 1;
                assert!(!verify(&key, message, &bad), "byte {i}");
            }
            let mut bad = key;
            bad[3] ^= 4;
            assert!(!verify(&bad, message, &signature));
        }
    }

    #[test]
    fn a_signature_has_one_form() {
        // S + L satisfies the equation as well.
        let (key, message, signature) = VECTORS[1];
        let mut signature: [u8; 64] = hex(signature);
        let mut carry = 0u16;
        for i in 0..32 {
            let l = (ORDER[i / 8] >> (i % 8 * 8)) as u8;
            let sum = u16::from(signature[32 + i]) + u16::from(l) + carry;
            signature[32 + i] = sum as u8;
            carry = sum >> 8;
        }
        assert_eq!(carry, 0);
        assert!(!verify(&hex(key), message, &signature));
    }

    #[test]
    fn field_arithmetic() {
        let p_minus_1 = Field::small(1).neg();
        let mut bytes = [0xff; 32];
        (bytes[0], bytes[31]) = (0xec, 0x7f);
        assert_eq!(p_minus_1.to_bytes(), bytes);
        assert!(p_minus_1.mul(p_minus_1).is(ONE));
        assert!(p_minus_1.add(ONE).is(ZERO) && ZERO.sub(ZERO).is(ZERO));
        assert!(curve_d().mul(curve_d().invert()).is(ONE));
        // p itself isn't a field element's encoding.
        bytes[0] = 0xed;
        assert!(Field::from_bytes(&bytes).is_none());
        // Every limb at its largest.
        let big = Field([(1 << 52) - 1; 5]);
        assert!(big.mul(big).is(Field::from_bytes(&big.to_bytes()).unwrap().mul(big)));
    }

    #[test]
    fn the_base_point() {
        let base = Point::decode(&BASE).unwrap();
        assert!(base.y.mul(Field::small(5)).is(Field::small(4)));
        assert_eq!(base.encode(), BASE);
        assert_eq!(base.x.to_bytes()[0] & 1, 0);
    }

    #[test]
    fn keys_that_are_no_points() {
        let (_, message, signature) = VECTORS[0];
        for key in [[0xff; 32], [2; 32]] {
            assert!(!verify(&key, message, &hex(signature)));
        }
    }
}
