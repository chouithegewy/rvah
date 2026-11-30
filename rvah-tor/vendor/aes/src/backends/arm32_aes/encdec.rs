//! AES encryption and decryption rounds with the ARMv8 instructions in 32-bit
//! mode, as in the `aarch64_aes` backend:
//!
//! - encryption: `aese` + `aesmc` with each round key but the last two, then
//!   `aese` with the second to last and an XOR with the last;
//! - decryption: the same with `aesd` + `aesimc`, over the inverse keys.
//!
//! The blocks are loaded and stored inside the assembly, through pointers: the
//! input is read whole before the output is written, so the two may be the
//! same memory. Registers d8 and d9 are callee-saved; naming them as clobbered
//! makes the compiler save and restore them.

use super::expand::RoundKeys;
use crate::Block;
use cipher::{
    array::{Array, ArraySize},
    inout::InOut,
};

macro_rules! one_block {
    ($round:literal, $mix:literal, $keys:expr, $block:expr, $rk:ident) => {{
        let (inp, out) = $block.into_raw();
        // SAFETY: the caller guarantees the AES instructions are present. The
        // block reads 16 bytes at `inp`, `RK` round keys, and writes 16 bytes
        // at `out`.
        unsafe {
            core::arch::asm!(
                ".arch armv8-a",
                ".fpu crypto-neon-fp-armv8",
                "vld1.8 {{d0-d1}}, [{inp}]",
                "vld1.8 {{d2-d3}}, [{rk}]!",
                "2:",
                concat!($round, ".8 q0, q1"),
                concat!($mix, ".8 q0, q0"),
                "vld1.8 {{d2-d3}}, [{rk}]!",
                "subs {n}, {n}, #1",
                "bne 2b",
                concat!($round, ".8 q0, q1"),
                "vld1.8 {{d2-d3}}, [{rk}]",
                "veor q0, q0, q1",
                "vst1.8 {{d0-d1}}, [{out}]",
                inp = in(reg) inp.cast::<u8>(),
                out = in(reg) out.cast::<u8>(),
                rk = inout(reg) $keys.as_ptr().cast::<u8>() => _,
                n = inout(reg) ($rk - 2) as u32 => _,
                out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                options(nostack),
            );
        }
    }};
}

macro_rules! four_blocks {
    ($round:literal, $mix:literal, $keys:expr, $inp:expr, $out:expr, $rk:ident) => {{
        // SAFETY: the caller guarantees the AES instructions are present. The
        // block reads 64 bytes at `inp`, `RK` round keys, and writes 64 bytes
        // at `out`.
        unsafe {
            core::arch::asm!(
                ".arch armv8-a",
                ".fpu crypto-neon-fp-armv8",
                "vld1.8 {{d0-d3}}, [{inp}]!",
                "vld1.8 {{d4-d7}}, [{inp}]",
                "vld1.8 {{d8-d9}}, [{rk}]!",
                "2:",
                concat!($round, ".8 q0, q4"),
                concat!($mix, ".8 q0, q0"),
                concat!($round, ".8 q1, q4"),
                concat!($mix, ".8 q1, q1"),
                concat!($round, ".8 q2, q4"),
                concat!($mix, ".8 q2, q2"),
                concat!($round, ".8 q3, q4"),
                concat!($mix, ".8 q3, q3"),
                "vld1.8 {{d8-d9}}, [{rk}]!",
                "subs {n}, {n}, #1",
                "bne 2b",
                concat!($round, ".8 q0, q4"),
                concat!($round, ".8 q1, q4"),
                concat!($round, ".8 q2, q4"),
                concat!($round, ".8 q3, q4"),
                "vld1.8 {{d8-d9}}, [{rk}]",
                "veor q0, q0, q4",
                "veor q1, q1, q4",
                "veor q2, q2, q4",
                "veor q3, q3, q4",
                "vst1.8 {{d0-d3}}, [{out}]!",
                "vst1.8 {{d4-d7}}, [{out}]",
                inp = inout(reg) $inp => _,
                out = inout(reg) $out => _,
                rk = inout(reg) $keys.as_ptr().cast::<u8>() => _,
                n = inout(reg) ($rk - 2) as u32 => _,
                out("d0") _, out("d1") _, out("d2") _, out("d3") _, out("d4") _,
                out("d5") _, out("d6") _, out("d7") _, out("d8") _, out("d9") _,
                options(nostack),
            );
        }
    }};
}

/// # Safety
/// The AES instructions must be present.
#[inline]
pub(super) unsafe fn encrypt<const RK: usize>(keys: &RoundKeys<RK>, block: InOut<'_, '_, Block>) {
    const { assert!(matches!(RK, 11 | 13 | 15)) }
    one_block!("aese", "aesmc", keys, block, RK);
}

/// # Safety
/// The AES instructions must be present.
#[inline]
pub(super) unsafe fn decrypt<const RK: usize>(keys: &RoundKeys<RK>, block: InOut<'_, '_, Block>) {
    const { assert!(matches!(RK, 11 | 13 | 15)) }
    one_block!("aesd", "aesimc", keys, block, RK);
}

/// # Safety
/// The AES instructions must be present.
#[inline]
pub(super) unsafe fn batch_encrypt<const RK: usize, ParBlocks: ArraySize>(
    keys: &RoundKeys<RK>,
    blocks: InOut<'_, '_, Array<Block, ParBlocks>>,
) {
    const { assert!(matches!(RK, 11 | 13 | 15)) }
    let (inp, out) = blocks.into_raw();
    let (inp, out) = (inp.cast::<u8>(), out.cast::<u8>());
    let mut i = 0;
    while i + 4 <= ParBlocks::USIZE {
        // SAFETY: blocks `i..i + 4` of the arrays, which are contiguous.
        let (inp, out) = unsafe { (inp.add(16 * i), out.add(16 * i)) };
        four_blocks!("aese", "aesmc", keys, inp, out, RK);
        i += 4;
    }
    while i < ParBlocks::USIZE {
        // SAFETY: block `i` of the arrays; the caller guarantees the AES
        // instructions are present.
        unsafe {
            let block = InOut::from_raw(inp.add(16 * i).cast::<Block>(), out.add(16 * i).cast::<Block>());
            encrypt(keys, block);
        }
        i += 1;
    }
}

/// # Safety
/// The AES instructions must be present.
#[inline]
pub(super) unsafe fn batch_decrypt<const RK: usize, ParBlocks: ArraySize>(
    keys: &RoundKeys<RK>,
    blocks: InOut<'_, '_, Array<Block, ParBlocks>>,
) {
    const { assert!(matches!(RK, 11 | 13 | 15)) }
    let (inp, out) = blocks.into_raw();
    let (inp, out) = (inp.cast::<u8>(), out.cast::<u8>());
    let mut i = 0;
    while i + 4 <= ParBlocks::USIZE {
        // SAFETY: blocks `i..i + 4` of the arrays, which are contiguous.
        let (inp, out) = unsafe { (inp.add(16 * i), out.add(16 * i)) };
        four_blocks!("aesd", "aesimc", keys, inp, out, RK);
        i += 4;
    }
    while i < ParBlocks::USIZE {
        // SAFETY: block `i` of the arrays; the caller guarantees the AES
        // instructions are present.
        unsafe {
            let block = InOut::from_raw(inp.add(16 * i).cast::<Block>(), out.add(16 * i).cast::<Block>());
            decrypt(keys, block);
        }
        i += 1;
    }
}
