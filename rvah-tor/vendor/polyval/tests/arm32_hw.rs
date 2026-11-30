//! On 32-bit ARM, the hardware multiply must be the one in use on the test TVs.
#[cfg(target_arch = "arm")]
#[test]
fn pmull_is_present_on_this_device() {
    // SAFETY: `getauxval` has no preconditions.
    let caps = unsafe { libc::getauxval(libc::AT_HWCAP2) };
    assert!(caps & (1 << 1) != 0, "this test is meant for a device with vmull.p64 (HWCAP2_PMULL)");
}
