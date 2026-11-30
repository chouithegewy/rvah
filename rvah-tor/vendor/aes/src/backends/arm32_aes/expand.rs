//! AES key expansion, as in the `aarch64_aes` backend, with the ARMv8 `aese`
//! instruction (against a zero round key) for SubWord, and `aesimc` for the
//! decryption keys. Both are constant time, as the table-free design needs.

/// The expanded keys: `RK` round keys of 16 bytes each.
pub(super) type RoundKeys<const RK: usize> = [[u8; 16]; RK];

/// There are 4 AES words in a block.
const BLOCK_WORDS: usize = 4;

/// The AES (nee Rijndael) notion of a word is always 32-bits, or 4-bytes.
const WORD_SIZE: usize = 4;

/// The most words an expanded key has (AES-256: 15 round keys).
const MAX_WORDS: usize = 15 * BLOCK_WORDS;

/// AES round constants.
const ROUND_CONSTS: [u32; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];

/// AES key expansion.
///
/// # Safety
/// The AES instructions must be present.
#[inline]
pub(super) unsafe fn expand_key<const N: usize, const RK: usize>(key: &[u8; N]) -> RoundKeys<RK> {
    const { assert!(matches!((N, RK), (16, 11) | (24, 13) | (32, 15))) }

    let mut words = [0u32; MAX_WORDS];
    let columns = &mut words[..RK * BLOCK_WORDS];

    for (i, chunk) in key.chunks_exact(WORD_SIZE).enumerate() {
        columns[i] = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }

    // From "The Rijndael Block Cipher" Section 4.1:
    // > The number of columns of the Cipher Key is denoted by `Nk` and is
    // > equal to the key length divided by 32 [bits].
    let nk = N / WORD_SIZE;

    for i in nk..(RK * BLOCK_WORDS) {
        let mut word = columns[i - 1];

        if i % nk == 0 {
            // SAFETY: the caller guarantees the AES instructions are present.
            word = unsafe { sub_word(word) }.rotate_right(8) ^ ROUND_CONSTS[i / nk - 1];
        } else if nk > 6 && i % nk == 4 {
            // SAFETY: as above.
            word = unsafe { sub_word(word) };
        }

        columns[i] = columns[i - nk] ^ word;
    }

    let mut keys = [[0u8; 16]; RK];
    for (round_key, cols) in keys.iter_mut().zip(columns.chunks_exact(BLOCK_WORDS)) {
        for (dst, word) in round_key.chunks_exact_mut(WORD_SIZE).zip(cols) {
            dst.copy_from_slice(&word.to_le_bytes());
        }
    }

    #[cfg(feature = "zeroize")]
    zeroize::Zeroize::zeroize(&mut words);

    keys
}

/// Compute inverse expanded keys (for decryption).
///
/// This is the reverse of the encryption keys, with the Inverse Mix Columns
/// operation applied to all but the first and last expanded key.
///
/// # Safety
/// The AES instructions must be present.
#[inline]
pub(super) unsafe fn inv_expanded_keys<const RK: usize>(keys: &RoundKeys<RK>) -> RoundKeys<RK> {
    const { assert!(matches!(RK, 11 | 13 | 15)) }

    core::array::from_fn(|i| {
        let k = &keys[RK - 1 - i];
        if i == 0 || i == RK - 1 {
            *k
        } else {
            // SAFETY: the caller guarantees the AES instructions are present.
            unsafe { inv_mix_columns(k) }
        }
    })
}

/// Sub bytes for a single AES word: used for key expansion.
///
/// The word is put in all four columns, so ShiftRows leaves it in place, and
/// a round with an all-zero round key leaves SubBytes in each column.
///
/// # Safety
/// The AES instructions must be present.
#[inline]
unsafe fn sub_word(input: u32) -> u32 {
    let output: u32;
    // SAFETY: the caller guarantees the AES instructions are present. The
    // block touches only the registers it names.
    unsafe {
        core::arch::asm!(
            ".arch armv8-a",
            ".fpu crypto-neon-fp-armv8",
            "vdup.32 q0, {input}",
            "vmov.i8 q1, #0",
            "aese.8 q0, q1",
            "vmov.32 {output}, d0[0]",
            input = in(reg) input,
            output = lateout(reg) output,
            out("d0") _, out("d1") _, out("d2") _, out("d3") _,
            options(pure, nomem, nostack),
        );
    }
    output
}

/// AES Inverse Mix Columns of one round key.
///
/// # Safety
/// The AES instructions must be present.
#[inline]
unsafe fn inv_mix_columns(key: &[u8; 16]) -> [u8; 16] {
    let mut output = [0u8; 16];
    // SAFETY: the caller guarantees the AES instructions are present; the
    // block reads 16 bytes of `key` and writes 16 bytes of `output`.
    unsafe {
        core::arch::asm!(
            ".arch armv8-a",
            ".fpu crypto-neon-fp-armv8",
            "vld1.8 {{d0-d1}}, [{src}]",
            "aesimc.8 q0, q0",
            "vst1.8 {{d0-d1}}, [{dst}]",
            src = in(reg) key.as_ptr(),
            dst = in(reg) output.as_mut_ptr(),
            out("d0") _, out("d1") _,
            options(nostack),
        );
    }
    output
}
