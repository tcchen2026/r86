//! Numeric operations for the interpreter's binary64-backed x87 stack.

use crate::x86::cpu::FpuState;

const C2: u16 = 1 << 10;

pub(super) enum Trig {
    Sin,
    Cos,
    SinCos,
    Tan,
}

pub(super) fn trig(fpu: &mut FpuState, op: Trig) {
    let Some((sin, cos)) = sin_cos(fpu.get(0), fpu.integer_image(0)) else {
        // The guest must reduce the argument itself. Even the two-result
        // instructions leave TOP and the original register untouched.
        fpu.status |= C2;
        return;
    };
    fpu.status &= !C2;
    match op {
        Trig::Sin => fpu.set(0, sin),
        Trig::Cos => fpu.set(0, cos),
        Trig::SinCos => {
            fpu.set(0, sin);
            fpu.push(cos);
        }
        Trig::Tan => {
            fpu.set(0, sin / cos);
            fpu.push(if sin.is_nan() { sin } else { 1.0 });
        }
    }
}

/// Reduce by the nearest quadrant before evaluating either function. The
/// x87 approximation to pi/2 has 65 fractional bits. Multiplying by 2^65
/// makes both the divisor and every reducible input above pi/4 exact u128s.
/// This preserves the small cosine near a pole and the phase of large angles.
pub(super) fn sin_cos(value: f64, integer: Option<i64>) -> Option<(f64, f64)> {
    if !value.is_finite() || value.abs() <= core::f64::consts::FRAC_PI_4 {
        return Some(libm::sincos(value));
    }
    const SCALE: f64 = (1u128 << 65) as f64;
    const QUADRANT: u128 = 0x3_243f_6a88_85a3_08d3;
    let scaled = match integer {
        Some(i64::MIN) => return None,
        Some(n) => u128::from(n.unsigned_abs()) << 65,
        None if value.abs() >= (1u64 << 63) as f64 => return None,
        None => (value.abs() * SCALE) as u128,
    };
    let q = (scaled + QUADRANT / 2) / QUADRANT;
    let residual = scaled.wrapping_sub(q * QUADRANT) as i128;
    let (s, c) = libm::sincos(residual as f64 / SCALE);
    let (s, c) = match q & 3 {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    };
    Some((if value.is_sign_negative() { -s } else { s }, c))
}

/// Both instructions perform truncated partial reductions. Only the last
/// step differs, with FPREM1 choosing the nearest even quotient.
pub(super) fn remainder(fpu: &mut FpuState, nearest: bool) {
    let a = fpu.get(0);
    let b = fpu.get(1);
    if a.is_finite() && b.is_finite() && a != 0.0 && b != 0.0 {
        let gap = libm::ilogb(a) - libm::ilogb(b);
        if gap >= 64 {
            // Remove 32..63 high quotient bits. C2 asks the guest to retry.
            let shift = (gap - 32) & !31;
            fpu.set(0, libm::fmod(a, libm::scalbn(b, shift)));
            fpu.status |= C2;
            return;
        }
    }
    // remquo retains the low quotient bits even beyond the exact integer
    // range of f64. A reversed remainder sign means it rounded away from zero.
    let (mut r, quotient) = libm::remquo(a, b);
    let mut q = quotient.unsigned_abs();
    if !nearest && r.is_finite() && r != 0.0 && r.is_sign_negative() != a.is_sign_negative() {
        r += b.abs().copysign(a);
        q = q.wrapping_sub(1);
    }
    fpu.set(0, r);
    // Q2, Q1, Q0 are returned in C0, C3, C1 respectively.
    let cc = ((q & 4) << 6) | ((q & 2) << 13) | ((q & 1) << 9);
    fpu.status = (fpu.status & !0x4700) | cc as u16;
}

pub(super) fn scale(value: f64, exponent: f64) -> f64 {
    if exponent.is_nan() {
        return exponent;
    }
    if exponent.is_infinite() {
        return value
            * if exponent.is_sign_negative() {
                0.0
            } else {
                f64::INFINITY
            };
    }
    libm::scalbn(value, exponent as i32)
}

pub(super) fn round_integer(value: f64, mode: u16) -> f64 {
    match mode {
        0 => libm::roundeven(value),
        1 => libm::floor(value),
        2 => libm::ceil(value),
        _ => libm::trunc(value),
    }
}

/// Arithmetic starts with a nearest-even binary64 result. Only a rounding
/// boundary needs the sign of the exact residual (exact minus rounded).
/// Single precision limits the significand to 24 bits, retaining the wider
/// exponent range. Double and extended modes share the 53-bit storage limit.
#[inline]
fn rounded(value: f64, control: u16, residual: impl FnOnce() -> f64) -> f64 {
    let mode = (control >> 10) & 3;
    let single = control & 0x300 == 0;
    if (!single && mode == 0) || !value.is_finite() || value == 0.0 {
        return value;
    }
    let bits = value.abs().to_bits();
    let shift = if single {
        // Subnormal register values can have fewer than 53 significant bits.
        (63 - bits.leading_zeros()).saturating_sub(23).min(29)
    } else {
        0
    };
    let unit = 1u64 << shift;
    let low = bits & (unit - 1);
    let base = bits - low;
    let error = || {
        if value.is_sign_negative() {
            -residual()
        } else {
            residual()
        }
    };
    let magnitude = if mode == 0 {
        let twice = low * 2;
        let up = twice > unit
            || (twice == unit && {
                let delta = error();
                delta > 0.0 || (delta == 0.0 && base & unit != 0)
            });
        base + u64::from(up) * unit
    } else {
        let outward = match mode {
            1 => value.is_sign_negative(),
            2 => value.is_sign_positive(),
            _ => false,
        };
        if outward {
            base + u64::from(low != 0 || error() > 0.0) * unit
        } else if low == 0 && error() < 0.0 {
            // At a power of two the predecessor has a smaller spacing.
            (base - 1) & !(unit - 1)
        } else {
            base
        }
    };
    f64::from_bits(magnitude).copysign(value)
}

pub(super) fn add(a: f64, b: f64, control: u16) -> f64 {
    let sum = a + b;
    if sum == 0.0 && a.is_sign_negative() != b.is_sign_negative() && control & 0xc00 == 0x400 {
        return -0.0;
    }
    rounded(sum, control, || {
        let part = sum - a;
        (a - (sum - part)) + (b - part)
    })
}

pub(super) fn mul(a: f64, b: f64, control: u16) -> f64 {
    let product = a * b;
    rounded(product, control, || libm::fma(a, b, -product))
}

pub(super) fn div(a: f64, b: f64, control: u16) -> f64 {
    let quotient = a / b;
    rounded(quotient, control, || {
        let r = libm::fma(-quotient, b, a);
        if b.is_sign_negative() { -r } else { r }
    })
}

pub(super) fn sqrt(value: f64, control: u16) -> f64 {
    let root = libm::sqrt(value);
    rounded(root, control, || libm::fma(-root, root, value))
}
