#![allow(unsafe_code)]

//! Sole audited FFI module in `dreamvm-dev-reload` (`< 150` LOC, `ADR 0066`):
//! `dlopen(RTLD_NOW | RTLD_LOCAL | RTLD_NODELETE)` + `64 B` ABI stamp check + `GlobalAlloc` proxy.

use core::alloc::{GlobalAlloc, Layout};
use core::ffi::{CStr, c_char, c_void};
use core::sync::atomic::Ordering;
use std::ffi::CString;
use std::path::Path;

use dreamvm_core_bif::CoreBifRegistration;

use crate::abi::{
    ABI_STAMP_SYMBOL, AbiStamp, DEV_REGISTER_SYMBOL, DevHostProxyAlloc, DevRegisterEntryFn,
    DevStaticStr, DreamDevHostVtable, PinnedDlopenError,
};

fn last_dlerror() -> String {
    unsafe {
        let ptr = libc::dlerror();
        if ptr.is_null() {
            "unknown dlopen/dlsym error".to_owned()
        } else {
            CStr::from_ptr(ptr as *const c_char)
                .to_string_lossy()
                .into_owned()
        }
    }
}

pub(crate) fn load_and_register_pinned_cdylib(
    cdylib_path: &Path,
    expected_stamp: &AbiStamp,
    vtable: &DreamDevHostVtable,
) -> Result<usize, PinnedDlopenError> {
    let c_path = CString::new(cdylib_path.as_os_str().as_encoded_bytes())
        .map_err(|_| PinnedDlopenError::InvalidPath)?;
    let stamp_sym = CString::new(ABI_STAMP_SYMBOL).expect("static C symbol");
    let reg_sym = CString::new(DEV_REGISTER_SYMBOL).expect("static C symbol");
    let handle = unsafe {
        let _ = libc::dlerror();
        libc::dlopen(
            c_path.as_ptr(),
            libc::RTLD_NOW | libc::RTLD_LOCAL | libc::RTLD_NODELETE,
        )
    };
    if handle.is_null() {
        return Err(PinnedDlopenError::DlopenFailed(last_dlerror()));
    }
    let candidate_bytes = unsafe {
        let _ = libc::dlerror();
        let sym = libc::dlsym(handle, stamp_sym.as_ptr());
        if sym.is_null() {
            return Err(PinnedDlopenError::MissingSymbol {
                symbol: ABI_STAMP_SYMBOL,
                detail: last_dlerror(),
            });
        }
        core::ptr::read_unaligned(sym as *const [u8; 64])
    };
    expected_stamp
        .verify(&AbiStamp::from_bytes(candidate_bytes))
        .map_err(PinnedDlopenError::AbiMismatch)?;
    let status = unsafe {
        let _ = libc::dlerror();
        let sym = libc::dlsym(handle, reg_sym.as_ptr());
        if sym.is_null() {
            return Err(PinnedDlopenError::MissingSymbol {
                symbol: DEV_REGISTER_SYMBOL,
                detail: last_dlerror(),
            });
        }
        let entry: DevRegisterEntryFn =
            core::mem::transmute::<*mut c_void, DevRegisterEntryFn>(sym);
        entry(core::ptr::from_ref(vtable))
    };
    (status == 0)
        .then_some(handle as usize)
        .ok_or(PinnedDlopenError::RegisterFailed(status))
}

pub(crate) fn pinned_static_str(s: DevStaticStr) -> Option<&'static str> {
    if s.ptr.is_null() {
        return Some("");
    }
    core::str::from_utf8(unsafe { core::slice::from_raw_parts(s.ptr, s.len) }).ok()
}

pub(crate) fn pinned_bif_registration(
    ptr: *const CoreBifRegistration,
) -> Option<&'static CoreBifRegistration> {
    unsafe { ptr.as_ref() }
}

pub(crate) extern "C" fn host_alloc_cb(size: usize, align: usize) -> *mut u8 {
    Layout::from_size_align(size, align)
        .map_or(core::ptr::null_mut(), |l| unsafe { std::alloc::alloc(l) })
}
pub(crate) extern "C" fn host_dealloc_cb(ptr: *mut u8, size: usize, align: usize) {
    if let Ok(l) = Layout::from_size_align(size, align)
        && !ptr.is_null()
    {
        unsafe { std::alloc::dealloc(ptr, l) };
    }
}
pub(crate) extern "C" fn host_alloc_zeroed_cb(size: usize, align: usize) -> *mut u8 {
    Layout::from_size_align(size, align).map_or(core::ptr::null_mut(), |l| unsafe {
        std::alloc::alloc_zeroed(l)
    })
}
pub(crate) extern "C" fn host_realloc_cb(
    ptr: *mut u8,
    old: usize,
    align: usize,
    new: usize,
) -> *mut u8 {
    Layout::from_size_align(old, align).map_or(core::ptr::null_mut(), |l| unsafe {
        std::alloc::realloc(ptr, l, new)
    })
}

unsafe impl GlobalAlloc for DevHostProxyAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let f = self.alloc_fn.load(Ordering::Acquire);
        if f != 0 {
            let cb: extern "C" fn(usize, usize) -> *mut u8 = unsafe { core::mem::transmute(f) };
            cb(layout.size(), layout.align())
        } else {
            unsafe { std::alloc::System.alloc(layout) }
        }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let f = self.dealloc_fn.load(Ordering::Acquire);
        if f != 0 {
            let cb: extern "C" fn(*mut u8, usize, usize) = unsafe { core::mem::transmute(f) };
            cb(ptr, layout.size(), layout.align());
        } else {
            unsafe { std::alloc::System.dealloc(ptr, layout) };
        }
    }
}
