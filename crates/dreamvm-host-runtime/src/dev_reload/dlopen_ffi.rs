#![allow(unsafe_code)]
//! Audited FFI module (`< 150` LOC, `ADR 0066`): `RTLD_NODELETE` `dlopen`, ABI stamp, `Any` reborrow, `GlobalAlloc`.

use core::alloc::{GlobalAlloc, Layout};
use core::any::Any;
use core::ffi::{CStr, c_char, c_void};
use std::alloc::{System, alloc, alloc_zeroed, dealloc, realloc};
use std::ffi::CString;
use std::path::Path;

use crate::dev_reload::abi::{
    ABI_STAMP_SYMBOL, AbiStamp, DEV_REGISTER_SYMBOL, DevHostProxyAlloc, DevRegisterEntryFn,
    DevStaticStr, DreamDevHostVtable, HostAllocFns, PinnedDlopenError,
};
use dreamvm_core_bif::CoreBifRegistration;

fn last_dlerror() -> String {
    let p = unsafe { libc::dlerror() };
    if p.is_null() {
        return "unknown dlopen/dlsym error".to_owned();
    }
    unsafe { CStr::from_ptr(p as *const c_char) }
        .to_string_lossy()
        .into_owned()
}
unsafe fn req_sym(
    h: *mut c_void,
    csym: &CStr,
    symbol: &'static str,
) -> Result<*mut c_void, PinnedDlopenError> {
    let p = unsafe { libc::dlsym(h, csym.as_ptr()) };
    (!p.is_null())
        .then_some(p)
        .ok_or_else(|| PinnedDlopenError::MissingSymbol {
            symbol,
            detail: last_dlerror(),
        })
}
pub(crate) fn load_and_register_pinned_cdylib(
    cdylib_path: &Path,
    expected_stamp: &AbiStamp,
    vtable: &DreamDevHostVtable,
) -> Result<usize, PinnedDlopenError> {
    #[cfg(not(feature = "dev-reload-leaf"))]
    let _ = core::hint::black_box(&__DREAMVM_DEV_HOST_ALLOC);
    let c_path = CString::new(cdylib_path.as_os_str().as_encoded_bytes())
        .map_err(|_| PinnedDlopenError::InvalidPath)?;
    let flags = libc::RTLD_NOW | libc::RTLD_LOCAL | libc::RTLD_NODELETE;
    let handle = unsafe {
        let _ = libc::dlerror();
        libc::dlopen(c_path.as_ptr(), flags)
    };
    if handle.is_null() {
        return Err(PinnedDlopenError::DlopenFailed(last_dlerror()));
    }
    let stamp_ptr = unsafe { req_sym(handle, c"__DREAMVM_ABI_STAMP", ABI_STAMP_SYMBOL)? };
    let candidate =
        AbiStamp::from_bytes(unsafe { core::ptr::read_unaligned(stamp_ptr.cast::<[u8; 64]>()) });
    expected_stamp
        .verify(&candidate)
        .map_err(PinnedDlopenError::AbiMismatch)?;
    let reg_ptr = unsafe { req_sym(handle, c"__dreamvm_dev_register", DEV_REGISTER_SYMBOL)? };
    let entry: DevRegisterEntryFn = unsafe { core::mem::transmute::<*mut c_void, _>(reg_ptr) };
    let status = entry(core::ptr::from_ref(vtable));
    (status == 0)
        .then_some(handle as usize)
        .ok_or(PinnedDlopenError::RegisterFailed(status))
}

pub(crate) fn pinned_static_str(s: DevStaticStr) -> Option<&'static str> {
    s.ptr
        .is_null()
        .then_some("")
        .or_else(|| core::str::from_utf8(unsafe { core::slice::from_raw_parts(s.ptr, s.len) }).ok())
}
pub(crate) fn pinned_bif_registration(
    ptr: *const CoreBifRegistration,
) -> Option<&'static CoreBifRegistration> {
    unsafe { ptr.as_ref() }
}
pub(crate) fn reborrow_checked_any<T: Any + Send + Sync + 'static>(
    any: &(dyn Any + Send + Sync),
) -> &T {
    unsafe { &*(any as *const (dyn Any + Send + Sync)).cast::<T>() }
}

pub(crate) extern "C" fn host_alloc_cb(s: usize, a: usize) -> *mut u8 {
    Layout::from_size_align(s, a).map_or(core::ptr::null_mut(), |l| unsafe { alloc(l) })
}
pub(crate) extern "C" fn host_dealloc_cb(p: *mut u8, s: usize, a: usize) {
    if let Ok(l) = Layout::from_size_align(s, a)
        && !p.is_null()
    {
        unsafe { dealloc(p, l) };
    }
}
pub(crate) extern "C" fn host_alloc_zeroed_cb(s: usize, a: usize) -> *mut u8 {
    Layout::from_size_align(s, a).map_or(core::ptr::null_mut(), |l| unsafe { alloc_zeroed(l) })
}
pub(crate) extern "C" fn host_realloc_cb(p: *mut u8, o: usize, a: usize, n: usize) -> *mut u8 {
    Layout::from_size_align(o, a).map_or(core::ptr::null_mut(), |l| unsafe { realloc(p, l, n) })
}

#[cfg(not(feature = "dev-reload-leaf"))]
#[used]
#[cfg_attr(not(test), unsafe(no_mangle))]
pub static __DREAMVM_DEV_HOST_ALLOC: HostAllocFns = HostAllocFns {
    alloc: host_alloc_cb,
    dealloc: host_dealloc_cb,
    alloc_zeroed: host_alloc_zeroed_cb,
    realloc: host_realloc_cb,
};
pub(crate) fn probe_rtld_default_host_alloc() -> Option<HostAllocFns> {
    unsafe {
        libc::dlsym(libc::RTLD_DEFAULT, c"__DREAMVM_DEV_HOST_ALLOC".as_ptr())
            .cast::<HostAllocFns>()
            .as_ref()
            .copied()
    }
}
unsafe impl GlobalAlloc for DevHostProxyAlloc {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        self.host_fns().map_or_else(
            || unsafe { System.alloc(l) },
            |t| (t.alloc)(l.size(), l.align()),
        )
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        self.host_fns().map_or_else(
            || unsafe { System.dealloc(p, l) },
            |t| (t.dealloc)(p, l.size(), l.align()),
        );
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        self.host_fns().map_or_else(
            || unsafe { System.alloc_zeroed(l) },
            |t| (t.alloc_zeroed)(l.size(), l.align()),
        )
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        self.host_fns().map_or_else(
            || unsafe { System.realloc(p, l, n) },
            |t| (t.realloc)(p, l.size(), l.align(), n),
        )
    }
}
