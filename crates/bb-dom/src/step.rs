//! HTML §4.10.5.3.8: test allowed value steps without rounding a huge quotient
//! to an integer. Shortest decimal representations permit exact divisibility
//! tests and avoid binary subtraction noise for decimal steps such as 0.1.

struct Decimal {
    negative: bool,
    digits: Vec<u8>, // little endian
    exponent: i32,
}

impl Decimal {
    fn of(number: f64) -> Self {
        let text = number.abs().to_string();
        let (coefficient, exponent) = text.split_once('e').unwrap_or((&text, "0"));
        let fractional = coefficient.split_once('.').map_or(0, |(_, fraction)| fraction.len());
        let mut exponent = exponent.parse::<i32>().unwrap_or(0) - fractional as i32;
        let mut digits: Vec<u8> =
            coefficient.bytes().rev().filter(|&byte| byte != b'.').map(|byte| byte - b'0').collect();
        trim(&mut digits);
        let zeroes = digits.iter().take_while(|&&digit| digit == 0).count();
        if zeroes == digits.len() {
            digits = vec![0];
            exponent = 0;
        } else if zeroes != 0 {
            digits.drain(..zeroes);
            exponent += zeroes as i32;
        }
        Self { negative: number.is_sign_negative(), digits, exponent }
    }

    fn scaled(&self, exponent: i32) -> Vec<u8> {
        let mut digits = vec![0; (self.exponent - exponent) as usize];
        digits.extend_from_slice(&self.digits);
        trim(&mut digits);
        digits
    }
}

fn trim(digits: &mut Vec<u8>) {
    while digits.len() > 1 && digits.last() == Some(&0) {
        digits.pop();
    }
}

/// Magnitude of a+b or a-b. Finite f64 exponents bound storage/work to hundreds
/// of decimal digits, independently of the original web content's length.
fn combine(a: Vec<u8>, b: Vec<u8>, add: bool) -> Vec<u8> {
    if add {
        let mut result = Vec::with_capacity(a.len().max(b.len()) + 1);
        let mut carry = 0;
        for index in 0..a.len().max(b.len()) {
            let digit = a.get(index).copied().unwrap_or(0) + b.get(index).copied().unwrap_or(0) + carry;
            result.push(digit % 10);
            carry = digit / 10;
        }
        if carry != 0 {
            result.push(carry);
        }
        return result;
    }
    let ordering = a.len().cmp(&b.len()).then_with(|| a.iter().rev().cmp(b.iter().rev()));
    let (greater, lesser) = if ordering.is_lt() { (b, a) } else { (a, b) };
    let mut result = Vec::with_capacity(greater.len());
    let mut borrow = 0i16;
    for (index, &digit) in greater.iter().enumerate() {
        let digit = digit as i16 - lesser.get(index).copied().unwrap_or(0) as i16 - borrow;
        result.push(digit.rem_euclid(10) as u8);
        borrow = i16::from(digit < 0);
    }
    trim(&mut result);
    result
}

pub(crate) fn mismatch(number: f64, base: f64, step: f64) -> bool {
    if !number.is_finite() || !base.is_finite() || !step.is_finite() || step <= 0.0 {
        return false;
    }
    let number = Decimal::of(number);
    let base = Decimal::of(base);
    let step = Decimal::of(step);
    let exponent = number.exponent.min(base.exponent).min(step.exponent);
    let difference =
        combine(number.scaled(exponent), base.scaled(exponent), number.negative != base.negative);
    let zeroes = (step.exponent - exponent) as usize;
    if difference.iter().take(zeroes).any(|&digit| digit != 0) {
        return true;
    }
    // A shortest f64 decimal has at most 17 significant digits. Its coefficient
    // and a one-digit long-division intermediate therefore fit in u128.
    let divisor = step.digits.iter().rev().fold(0u128, |value, &digit| value * 10 + digit as u128);
    let mut remainder = 0u128;
    for &digit in difference.iter().skip(zeroes).rev() {
        remainder = (remainder * 10 + digit as u128) % divisor;
    }
    remainder != 0
}

#[cfg(test)]
mod tests {
    use super::mismatch;

    #[test]
    fn huge_quotients_do_not_hide_step_mismatches() {
        assert!(mismatch(17.0, 0.0, 3e-15));
        assert!(!mismatch(-12345678.9, 0.0, 1e-12));
        assert!(!mismatch(3.6, 0.0, 0.003));
        assert!(!mismatch(0.3, 0.1, 0.1));
        assert!(mismatch(0.31, 0.1, 0.1));
        assert!(mismatch(-0.31, -0.1, 0.1));
        assert!(!mismatch(-0.3, -0.1, 0.1));
        assert!(!mismatch(-0.3, 0.1, 0.1));
        assert!(mismatch(0.0, 0.1, 0.03));
    }

    #[test]
    fn extreme_and_random_finite_numbers_terminate_without_panics() {
        assert!(!mismatch(f64::MAX, f64::MAX, f64::from_bits(1)));
        assert!(!mismatch(f64::MAX, 0.0, f64::from_bits(1)));
        assert!(mismatch(f64::from_bits(1), 0.0, f64::MAX));
        let mut seed = 0x5538_9d10u64;
        for _ in 0..5000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let number = f64::from_bits(seed);
            let step = f64::from_bits(seed.rotate_left(23)).abs();
            let base = f64::from_bits(seed.rotate_left(41));
            let _ = mismatch(number, base, step);
        }
    }
}
