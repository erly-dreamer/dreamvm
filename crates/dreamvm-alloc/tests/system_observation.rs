//! Observation and leasing with System, including feature-unified builds.

use dreamvm_alloc::{AccountingError, Allocator, NativeAccount};
use std::alloc::System;

#[global_allocator]
static GLOBAL: Allocator<System> = Allocator::system();

#[cfg(all(feature = "jemalloc", target_os = "linux", target_pointer_width = "64"))]
#[allow(unsafe_code)]
fn arenas() -> std::ffi::c_uint {
    let mut count = 0;
    let mut size = size_of::<std::ffi::c_uint>();
    // SAFETY: `arenas.narenas` returns an unsigned arena count.
    let status = unsafe {
        tikv_jemalloc_sys::mallctl(
            c"arenas.narenas".as_ptr(),
            (&raw mut count).cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    assert_eq!(status, 0);
    count
}

#[test]
fn confirmed_system_needs_neither_arenas_nor_another_origin() {
    #[cfg(all(feature = "jemalloc", target_os = "linux", target_pointer_width = "64"))]
    let before = arenas();
    GLOBAL.observe_global().unwrap();
    #[cfg(all(feature = "jemalloc", target_os = "linux", target_pointer_width = "64"))]
    assert_eq!(arenas(), before, "observing System creates no origin arena");

    let accounts: Vec<_> = std::iter::from_fn(|| NativeAccount::try_new().ok()).collect();
    assert!(!accounts.is_empty());
    assert!(matches!(
        NativeAccount::try_new(),
        Err(AccountingError::OriginsExhausted)
    ));
    #[cfg(all(feature = "jemalloc", target_os = "linux", target_pointer_width = "64"))]
    assert_eq!(arenas(), before, "System accounts need no origin arenas");
    GLOBAL
        .observe_global()
        .expect("confirmation needs no new origin");
    drop(accounts);
}
