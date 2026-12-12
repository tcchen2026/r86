use super::*;
use crate::x86::cpu::FpuState;
use core::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};

fn execute(code: [u8; 2], a: f64, b: f64, control: u16) -> FpuState {
    let mut ram = Ram::new();
    ram.data[..2].copy_from_slice(&code);
    let mut cpu = Cpu::new();
    cpu.enter_protected_flat(0, 0);
    cpu.fpu.control = control;
    cpu.fpu.push(b);
    cpu.fpu.push(a);
    step_running(&mut cpu, &mut ram);
    cpu.fpu
}

fn d9(op: u8, a: f64, b: f64) -> FpuState {
    execute([0xd9, op], a, b, 0x037f)
}

#[test]
fn trig_declines_large_arguments_without_changing_the_stack() {
    let limit = 2.0f64.powi(63);
    for op in [0xfe, 0xff, 0xfb, 0xf2] {
        for angle in [-limit, limit, f64::MAX] {
            let f = d9(op, angle, 42.0);
            assert_ne!(f.status & 0x0400, 0);
            assert_eq!((f.top, f.get(0), f.get(1)), (6, angle, 42.0));
        }
    }
}

#[test]
fn trig_uses_x87_quadrants_near_a_pole_and_at_large_angles() {
    // Native x87 results for binary64 pi/2 and 2^60.
    let cos = d9(0xff, FRAC_PI_2, 0.0).get(0);
    assert_eq!(cos.to_bits(), 0x3c91_a600_0000_0000);
    let tan = d9(0xf2, FRAC_PI_2, 0.0);
    assert_eq!((tan.top, tan.get(0)), (5, 1.0));
    assert_close(tan.get(1), 1.6331778728383844e16, 2.0);
    let f = d9(0xfb, 2.0f64.powi(60), 0.0);
    assert_close(f.get(0), -0.555562546664614, f64::EPSILON);
    assert_close(f.get(1), -0.831474748109363, f64::EPSILON);

    // FILD of i64::MAX rounds to 2^63 in binary64 but is still in range.
    let mut ram = Ram::new();
    ram.data[..8].copy_from_slice(&[0xdf, 0x2d, 0, 3, 0, 0, 0xd9, 0xfb]);
    ram.data[0x300..0x308].copy_from_slice(&i64::MAX.to_le_bytes());
    let mut cpu = Cpu::new();
    cpu.enter_protected_flat(0, 0);
    cpu.fpu.status |= 0x0400;
    step_running(&mut cpu, &mut ram);
    step_running(&mut cpu, &mut ram);
    assert_eq!(cpu.fpu.status & 0x0400, 0);
    assert_close(cpu.fpu.get(0), 0.8414310248950481, f64::EPSILON);
    assert_close(cpu.fpu.get(1), 0.5403645346838271, f64::EPSILON);
}

#[test]
fn atan_preserves_quadrants_at_zero_and_infinity() {
    for (x, y, expected) in [
        (-1.0, -0.0, -PI),
        (-0.0, 0.0, PI),
        (1.0, -0.0, -0.0),
        (f64::INFINITY, f64::INFINITY, FRAC_PI_4),
    ] {
        let f = d9(0xf3, x, y);
        assert_eq!(f.top, 7);
        assert_eq!(f.get(0).to_bits(), expected.to_bits());
    }
}

#[test]
fn remainder_reports_partial_reduction_then_low_quotient_bits() {
    for (op, result, cc) in [(0xf8, 2.0, 0x4000), (0xf5, -1.0, 0x4200)] {
        let f = d9(op, 2.0f64.powi(65), 3.0);
        assert_ne!(f.status & 0x0400, 0);
        assert_eq!((f.get(0), f.get(1)), (2.0f64.powi(33), 3.0));
        let f = d9(op, f.get(0), f.get(1));
        assert_eq!((f.get(0), f.status & 0x4700), (result, cc));
    }
    let f = d9(0xf8, -10.0, 3.0);
    assert_eq!((f.get(0), f.status & 0x4700), (-1.0, 0x4200));
    let f = d9(0xf8, 2.0f64.powi(64), 3.0);
    assert_eq!((f.get(0), f.status & 0x4700), (1.0, 0x0300));
}

#[test]
fn signed_zero_large_integers_and_small_exponential_arguments() {
    assert_eq!(d9(0xe1, -0.0, 0.0).get(0).to_bits(), 0);
    assert_eq!(d9(0xfc, -0.25, 0.0).get(0).to_bits(), (-0.0f64).to_bits());
    assert_eq!(d9(0xfc, 1e20, 0.0).get(0), 1e20);
    let small = 2.0f64.powi(-60);
    assert_eq!(
        d9(0xf0, -small, 0.0).get(0),
        -small * core::f64::consts::LN_2
    );
    assert_eq!(
        d9(0xf9, small, 1.0).get(0),
        small * core::f64::consts::LOG2_E
    );
}

#[test]
fn scale_applies_the_exponent_without_rounding_a_separate_factor() {
    assert_eq!(d9(0xfd, f64::MIN_POSITIVE, 1024.5).get(0), 4.0);
    assert_eq!(d9(0xfd, 2.0f64.powi(1023), -1075.5).get(0), f64::EPSILON);
}

#[test]
fn sqrt_handles_normal_and_subnormal_boundaries() {
    for value in [
        -0.0,
        f64::from_bits(1),
        f64::from_bits(2),
        f64::from_bits(9),
        f64::from_bits(f64::MIN_POSITIVE.to_bits() - 1),
        f64::MIN_POSITIVE,
        f64::MAX,
    ] {
        let result = d9(0xfa, value, 0.0).get(0);
        assert_eq!(result.to_bits(), value.sqrt().to_bits(), "{value:e}");
    }
}

#[test]
fn arithmetic_obeys_precision_and_rounding_control() {
    let half = 2.0f64.powi(-24);
    let add = |a, b, cw| execute([0xd8, 0xc1], a, b, cw).get(0);
    assert_eq!(add(1.0, half, 0x0c7f), 1.0);
    assert_eq!(add(1.0, half, 0x007f), 1.0);
    assert_eq!(add(1.0, half.next_up(), 0x007f), 1.0 + 2.0 * half);
    assert_eq!(add(1.0, 2.0f64.powi(-53), 0x0a7f), 1.0f64.next_up());
    assert_eq!(add(1.0, -1.0, 0x067f).to_bits(), (-0.0f64).to_bits());
    let sub = execute([0xd8, 0xe1], 1.0, 2.0f64.powi(-55), 0x047f);
    assert_eq!(sub.get(0), 1.0 - half);
    let mul = execute([0xd8, 0xc9], 2.0f64.powi(150), 1.0 + half, 0x087f);
    assert_eq!(mul.get(0), 2.0f64.powi(150) * (1.0 + 2.0 * half));
    let div = execute([0xd8, 0xf1], 1.0, -3.0, 0x067f);
    assert_eq!(div.get(0), (-1.0 / 3.0f64).next_down());
    let root = execute([0xd9, 0xfa], 2.0, 0.0, 0x067f);
    assert_eq!(root.get(0), core::f64::consts::SQRT_2.next_down());
}
