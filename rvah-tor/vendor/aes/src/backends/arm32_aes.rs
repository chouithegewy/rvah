//! AES with the ARMv8 Cryptography Extension in 32-bit (AArch32) mode.
//!
//! A port of the `aarch64_aes` backend. Rust's 32-bit ARM NEON intrinsics and
//! target features are not stable, so the rounds are inline assembly that
//! loads and stores through pointers, and nothing here is marked with
//! `#[target_feature]`. Every function that runs an AES instruction is
//! `unsafe`: it may be called only after `features_aes::get()` (the kernel's
//! `HWCAP2_AES`) said the instructions are present.

use cipher::{
    Block, BlockCipherDecBackend, BlockCipherDecClosure, BlockCipherEncBackend,
    BlockCipherEncClosure, BlockSizeUser, ParBlocks, ParBlocksSizeUser,
    consts::{U4, U16},
    inout::InOut,
};

mod encdec;
mod expand;

use expand::RoundKeys;

/// Four blocks at a time: enough to hide the latency of `aese`, and they fit
/// in the low eight NEON registers with a round key.
type ParBlocksSize = U4;

pub(crate) type Aes128 = Aes<11>;
pub(crate) type Aes192 = Aes<13>;
pub(crate) type Aes256 = Aes<15>;

pub(crate) type Aes128Enc = AesEnc<11>;
pub(crate) type Aes192Enc = AesEnc<13>;
pub(crate) type Aes256Enc = AesEnc<15>;

pub(crate) type Aes128Dec = AesDec<11>;
pub(crate) type Aes192Dec = AesDec<13>;
pub(crate) type Aes256Dec = AesDec<15>;

#[derive(Clone, Copy)]
pub(crate) struct Aes<const RK: usize> {
    enc_rk: RoundKeys<RK>,
    dec_rk: RoundKeys<RK>,
}

impl<const RK: usize> Aes<RK> {
    /// # Safety
    /// The AES instructions must be present.
    #[inline]
    pub(crate) unsafe fn encrypt(&self, f: impl BlockCipherEncClosure<BlockSize = U16>) {
        f.call(self);
    }

    /// # Safety
    /// The AES instructions must be present.
    #[inline]
    pub(crate) unsafe fn decrypt(&self, f: impl BlockCipherDecClosure<BlockSize = U16>) {
        f.call(self);
    }
}

impl<const RK: usize> BlockSizeUser for Aes<RK> {
    type BlockSize = U16;
}

impl<const RK: usize> ParBlocksSizeUser for Aes<RK> {
    type ParBlocksSize = ParBlocksSize;
}

impl<const RK: usize> BlockCipherEncBackend for Aes<RK> {
    #[inline(always)]
    fn encrypt_block(&self, block: InOut<'_, '_, Block<Self>>) {
        // SAFETY: this trait impl is used only by the unsafe `Self::encrypt`,
        // which may be called only when the AES instructions are present.
        unsafe { encdec::encrypt(&self.enc_rk, block) };
    }

    #[inline(always)]
    fn encrypt_par_blocks(&self, blocks: InOut<'_, '_, ParBlocks<Self>>) {
        // SAFETY: as for `encrypt_block`.
        unsafe { encdec::batch_encrypt(&self.enc_rk, blocks) };
    }
}

impl<const RK: usize> BlockCipherDecBackend for Aes<RK> {
    #[inline(always)]
    fn decrypt_block(&self, block: InOut<'_, '_, Block<Self>>) {
        // SAFETY: this trait impl is used only by the unsafe `Self::decrypt`.
        unsafe { encdec::decrypt(&self.dec_rk, block) };
    }

    #[inline(always)]
    fn decrypt_par_blocks(&self, blocks: InOut<'_, '_, ParBlocks<Self>>) {
        // SAFETY: as for `decrypt_block`.
        unsafe { encdec::batch_decrypt(&self.dec_rk, blocks) };
    }
}

#[derive(Clone, Copy)]
pub(crate) struct AesEnc<const RK: usize> {
    enc_rk: RoundKeys<RK>,
}

impl<const RK: usize> AesEnc<RK> {
    /// # Safety
    /// The AES instructions must be present.
    #[inline]
    pub(crate) unsafe fn as_encdec(&self) -> Aes<RK> {
        let enc_rk = self.enc_rk;
        // SAFETY: the caller guarantees the AES instructions are present.
        let dec_rk = unsafe { expand::inv_expanded_keys(&enc_rk) };
        Aes { enc_rk, dec_rk }
    }

    /// # Safety
    /// The AES instructions must be present.
    #[inline]
    pub(crate) unsafe fn as_dec(&self) -> AesDec<RK> {
        // SAFETY: the caller guarantees the AES instructions are present.
        let dec_rk = unsafe { expand::inv_expanded_keys(&self.enc_rk) };
        AesDec { dec_rk }
    }

    /// # Safety
    /// The AES instructions must be present.
    #[inline]
    pub(crate) unsafe fn encrypt(&self, f: impl BlockCipherEncClosure<BlockSize = U16>) {
        f.call(self)
    }
}

impl<const RK: usize> BlockSizeUser for AesEnc<RK> {
    type BlockSize = U16;
}

impl<const RK: usize> ParBlocksSizeUser for AesEnc<RK> {
    type ParBlocksSize = ParBlocksSize;
}

impl<const RK: usize> BlockCipherEncBackend for AesEnc<RK> {
    #[inline(always)]
    fn encrypt_block(&self, block: InOut<'_, '_, Block<Self>>) {
        // SAFETY: this trait impl is used only by the unsafe `Self::encrypt`.
        unsafe { encdec::encrypt(&self.enc_rk, block) };
    }

    #[inline(always)]
    fn encrypt_par_blocks(&self, blocks: InOut<'_, '_, ParBlocks<Self>>) {
        // SAFETY: as for `encrypt_block`.
        unsafe { encdec::batch_encrypt(&self.enc_rk, blocks) };
    }
}

#[derive(Clone, Copy)]
pub(crate) struct AesDec<const RK: usize> {
    dec_rk: RoundKeys<RK>,
}

impl<const RK: usize> AesDec<RK> {
    /// # Safety
    /// The AES instructions must be present.
    #[inline]
    pub(crate) unsafe fn decrypt(&self, f: impl BlockCipherDecClosure<BlockSize = U16>) {
        f.call(self);
    }
}

impl<const RK: usize> BlockSizeUser for AesDec<RK> {
    type BlockSize = U16;
}

impl<const RK: usize> ParBlocksSizeUser for AesDec<RK> {
    type ParBlocksSize = ParBlocksSize;
}

impl<const RK: usize> BlockCipherDecBackend for AesDec<RK> {
    #[inline(always)]
    fn decrypt_block(&self, block: InOut<'_, '_, Block<Self>>) {
        // SAFETY: this trait impl is used only by the unsafe `Self::decrypt`.
        unsafe { encdec::decrypt(&self.dec_rk, block) };
    }

    #[inline(always)]
    fn decrypt_par_blocks(&self, blocks: InOut<'_, '_, ParBlocks<Self>>) {
        // SAFETY: as for `decrypt_block`.
        unsafe { encdec::batch_decrypt(&self.dec_rk, blocks) };
    }
}

macro_rules! impl_key_init {
    ($name:ty, $name_enc:ty, $name_dec:ty, $key_size:literal) => {
        impl $name {
            /// # Safety
            /// The AES instructions must be present.
            #[inline]
            pub(crate) unsafe fn new(key: &[u8; $key_size]) -> Self {
                // SAFETY: the caller guarantees the AES instructions are present.
                let enc_rk = unsafe { expand::expand_key(key) };
                let dec_rk = unsafe { expand::inv_expanded_keys(&enc_rk) };
                Self { enc_rk, dec_rk }
            }
        }

        impl $name_enc {
            /// # Safety
            /// The AES instructions must be present.
            #[inline]
            pub(crate) unsafe fn new(key: &[u8; $key_size]) -> Self {
                // SAFETY: the caller guarantees the AES instructions are present.
                let enc_rk = unsafe { expand::expand_key(key) };
                Self { enc_rk }
            }
        }

        impl $name_dec {
            /// # Safety
            /// The AES instructions must be present.
            #[inline]
            pub(crate) unsafe fn new(key: &[u8; $key_size]) -> Self {
                // SAFETY: the caller guarantees the AES instructions are present.
                let enc_rk = unsafe { expand::expand_key(key) };
                let dec_rk = unsafe { expand::inv_expanded_keys(&enc_rk) };
                Self { dec_rk }
            }
        }
    };
}

impl_key_init!(Aes128, Aes128Enc, Aes128Dec, 16);
impl_key_init!(Aes192, Aes192Enc, Aes192Dec, 24);
impl_key_init!(Aes256, Aes256Enc, Aes256Dec, 32);
