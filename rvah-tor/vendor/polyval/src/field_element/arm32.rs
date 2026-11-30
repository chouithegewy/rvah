//! POLYVAL multiplication with the ARMv8 `vmull.p64` instruction in 32-bit
//! (AArch32) mode, chosen at run time when the kernel reports it
//! (`HWCAP2_PMULL`).
//!
//! The 128-bit product is assembled as the 64-bit software backend does (a
//! Karatsuba of three 64x64 products), but each 64x64 carryless product is one
//! instruction and gives both halves, so the bit-reversal trick that the
//! software uses for the high halves is not needed. The reduction is the
//! 64-bit backend's `mont_reduce`, unchanged.

use super::FieldElement;
use core::sync::atomic::{AtomicU8, Ordering};

/// `HWCAP2_PMULL` in `AT_HWCAP2`, for 32-bit ARM.
const HWCAP2_PMULL: libc::c_ulong = 1 << 1;

/// 0: not yet known; 1: absent; 2: present.
static STATE: AtomicU8 = AtomicU8::new(0);

/// Whether `vmull.p64` is present.
#[inline]
pub(super) fn pmull_available() -> bool {
    match STATE.load(Ordering::Relaxed) {
        2 => true,
        1 => false,
        _ => {
            // SAFETY: `getauxval` has no preconditions.
            let caps = unsafe { libc::getauxval(libc::AT_HWCAP2) };
            let present = caps & HWCAP2_PMULL != 0;
            STATE.store(if present { 2 } else { 1 }, Ordering::Relaxed);
            present
        }
    }
}

/// The full 128-bit carryless product of `a` and `b`, as `(low, high)`.
///
/// # Safety
/// `vmull.p64` must be present ([`pmull_available`]).
#[inline]
unsafe fn clmul64(a: u64, b: u64) -> (u64, u64) {
    let lo: f64;
    let hi: f64;
    // SAFETY: the caller guarantees the instruction is present. The values
    // travel as `f64` bit patterns (the register class that stable Rust can
    // name here) and are only moved, never computed on as floats.
    unsafe {
        core::arch::asm!(
            ".arch armv8-a",
            ".fpu crypto-neon-fp-armv8",
            "vmull.p64 q1, d0, d1",
            in("d0") f64::from_bits(a),
            in("d1") f64::from_bits(b),
            lateout("d2") lo,
            lateout("d3") hi,
            options(pure, nomem, nostack, preserves_flags),
        );
    }
    (lo.to_bits(), hi.to_bits())
}

/// `x * y` in POLYVAL's field.
///
/// # Safety
/// `vmull.p64` must be present ([`pmull_available`]).
#[inline]
pub(super) unsafe fn mul(x: FieldElement, y: FieldElement) -> FieldElement {
    let x = u128::from(x);
    let y = u128::from(y);
    let (x0, x1) = (x as u64, (x >> 64) as u64);
    let (y0, y1) = (y as u64, (y >> 64) as u64);

    // SAFETY: the caller guarantees the instruction is present.
    let (p0l, p0h) = unsafe { clmul64(x0, y0) };
    let (p1l, p1h) = unsafe { clmul64(x1, y1) };
    let (p2l, p2h) = unsafe { clmul64(x0 ^ x1, y0 ^ y1) };

    // Karatsuba recombination: the middle term.
    let ml = p2l ^ p0l ^ p1l;
    let mh = p2h ^ p0h ^ p1h;

    // The 256-bit product as u64 x 4, low first.
    mont_reduce([p0l, p0h ^ ml, p1l ^ mh, p1h])
}

/// Reduce the 256-bit carryless product modulo the POLYVAL polynomial
/// `x^128 + x^127 + x^126 + x^121 + 1`: the 64-bit backend's `mont_reduce`.
#[inline]
fn mont_reduce(v: [u64; 4]) -> FieldElement {
    let (v0, mut v1, mut v2, mut v3) = (v[0], v[1], v[2], v[3]);
    v2 ^= v0 ^ (v0 >> 1) ^ (v0 >> 2) ^ (v0 >> 7);
    v1 ^= (v0 << 63) ^ (v0 << 62) ^ (v0 << 57);
    v3 ^= v1 ^ (v1 >> 1) ^ (v1 >> 2) ^ (v1 >> 7);
    v2 ^= (v1 << 63) ^ (v1 << 62) ^ (v1 << 57);
    (u128::from(v2) | u128::from(v3) << 64).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hardware product equals the software one, on many inputs. It runs
    /// only where the instruction is present; elsewhere it says so and passes.
    #[test]
    fn hardware_product_matches_software() {
        // On a device without the instruction there is nothing to compare.
        if !pmull_available() {
            return;
        }
        let mut s = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move || {
            // xorshift64*
            s ^= s >> 12;
            s ^= s << 25;
            s ^= s >> 27;
            s.wrapping_mul(0x2545_f491_4f6c_dd1d)
        };
        let edges = [0u128, 1, u128::MAX, 1 << 127, 1 << 64, (1 << 64) - 1];
        for &a in &edges {
            for &b in &edges {
                let (x, y) = (FieldElement::from(a), FieldElement::from(b));
                assert!(unsafe { mul(x, y) } == x.karatsuba_mul(y).mont_reduce(), "{a:x} * {b:x}");
            }
        }
        for _ in 0..100_000 {
            let a = (u128::from(next()) << 64) | u128::from(next());
            let b = (u128::from(next()) << 64) | u128::from(next());
            let (x, y) = (FieldElement::from(a), FieldElement::from(b));
            assert!(unsafe { mul(x, y) } == x.karatsuba_mul(y).mont_reduce(), "{a:x} * {b:x}");
        }
    }
}
