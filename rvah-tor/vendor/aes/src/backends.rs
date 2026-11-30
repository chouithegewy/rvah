pub(crate) mod soft;

cpubits::cfg_if! {
    if #[cfg(aes_backend = "soft")] {
        // Do not add other backends if software backend is forced
    } else if #[cfg(all(target_arch = "aarch64", not(miri)))] {
        // Note: Miri does not support AArch64 AES intrinsics yet
        pub(crate) mod aarch64_aes;
    } else if #[cfg(all(target_arch = "arm", not(miri)))] {
        // ARMv8 AES instructions in 32-bit (AArch32) mode, through inline
        // assembly, chosen at run time when the kernel reports them.
        pub(crate) mod arm32_aes;
        pub(crate) use arm32_aes as aarch64_aes;
    } else if #[cfg(any(target_arch = "x86_64", target_arch = "x86"))] {
        pub(crate) mod x86_aes;
        pub(crate) mod x86_vaes256;
        pub(crate) mod x86_vaes512;
    }
}
