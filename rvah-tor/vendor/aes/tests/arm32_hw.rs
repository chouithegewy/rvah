//! On 32-bit ARM with the ARMv8 AES instructions (as the test TVs have), the
//! hardware backend is the one in use, so the known-answer tests in `mod.rs`
//! exercise it. Also a round trip through every key size and through both
//! the one-block and the four-block paths.

use aes::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};

#[cfg(target_arch = "arm")]
#[test]
fn hardware_backend_is_in_use() {
    assert!(
        aes::hardware_accelerated(),
        "this test is meant for a device with the ARMv8 AES instructions"
    );
}

/// FIPS-197 Appendix C: the example vectors for all three key sizes.
#[test]
fn fips197_appendix_c() {
    let pt: [u8; 16] = *b"\x00\x11\x22\x33\x44\x55\x66\x77\x88\x99\xaa\xbb\xcc\xdd\xee\xff";
    let key: Vec<u8> = (0u8..32).collect();

    let cases: [(&[u8], [u8; 16]); 3] = [
        (&key[..16], *b"\x69\xc4\xe0\xd8\x6a\x7b\x04\x30\xd8\xcd\xb7\x80\x70\xb4\xc5\x5a"),
        (&key[..24], *b"\xdd\xa9\x7c\xa4\x86\x4c\xdf\xe0\x6e\xaf\x70\xa0\xec\x0d\x71\x91"),
        (&key[..32], *b"\x8e\xa2\xb7\xca\x51\x67\x45\xbf\xea\xfc\x49\x90\x4b\x49\x60\x89"),
    ];
    for (k, ct) in cases {
        // One block, then four at once (the batch path), both ways.
        macro_rules! check {
            ($cipher:ty) => {{
                let c = <$cipher>::new_from_slice(k).unwrap();
                let mut b = Array::from(pt);
                c.encrypt_block(&mut b);
                assert_eq!(b.as_slice(), &ct[..]);
                c.decrypt_block(&mut b);
                assert_eq!(b.as_slice(), &pt[..]);

                let mut blocks = [Array::from(pt); 9];
                c.encrypt_blocks(&mut blocks);
                for b in &blocks {
                    assert_eq!(b.as_slice(), &ct[..]);
                }
                c.decrypt_blocks(&mut blocks);
                for b in &blocks {
                    assert_eq!(b.as_slice(), &pt[..]);
                }
            }};
        }
        match k.len() {
            16 => check!(aes::Aes128),
            24 => check!(aes::Aes192),
            32 => check!(aes::Aes256),
            _ => unreachable!(),
        }
    }
}
