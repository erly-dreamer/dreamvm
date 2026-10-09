//! Audited inactive allocation-origin wrapper selected for qualification only.
//!
//! Header wrapping is adapted from tracking-allocator 0.4.0 allocator.rs,
//! copyright its contributors, under MPL-2.0 (LICENSE-MPL-2.0). The original
//! value owner still controls allocation and final release. Accounting does not
//! inspect object contents.
//!
//! Every successful allocation requests the checked padded header/object layout
//! from the same inner allocator. The returned pointer remains within that
//! original allocation. Release subtracts the identical checked offset and
//! reads only our initialized header before releasing the original base.
//! Resize uses a distinct allocation and copies only the caller-authorized
//! minimum extent, preserving old storage on refusal and original origin on
//! success. Zeroing touches object bytes only. No callback can unwind.

use crate::origin::{self, Origin};
use std::alloc::{GlobalAlloc, Layout, System};

#[repr(C)]
struct Header {
    origin: Option<Origin>,
}

/// Inactive allocator candidate, exposed only by its direct qualification feature.
pub struct Allocator<A> {
    inner: A,
}
impl<A> Allocator<A> {
    /// Wraps an existing allocator without changing its ownership contract.
    pub const fn from_allocator(inner: A) -> Self {
        Self { inner }
    }
}
impl Allocator<System> {
    /// Wraps the system allocator for explicit qualification binaries.
    pub const fn system() -> Self {
        Self::from_allocator(System)
    }
}
fn wrapped(layout: Layout) -> Option<(Layout, usize)> {
    Layout::new::<Header>()
        .extend(layout)
        .ok()
        .map(|(layout, offset)| (layout.pad_to_align(), offset))
}
impl<A: GlobalAlloc> Allocator<A> {
    unsafe fn allocate(&self, object: Layout, origin: Option<Origin>, zeroed: bool) -> *mut u8 {
        let Some((layout, offset)) = wrapped(object) else {
            return std::ptr::null_mut();
        };
        // SAFETY: wrapped returns a valid nonzero header-containing layout.
        let base = unsafe { self.inner.alloc(layout) };
        if base.is_null() {
            return base;
        }
        // SAFETY: base has Header alignment and space; offset is within layout.
        unsafe {
            base.cast::<Header>().write(Header { origin });
        }
        let output = unsafe { base.add(offset) };
        if zeroed {
            // SAFETY: the checked object extent lies within the new allocation.
            unsafe {
                output.write_bytes(0, object.size());
            }
        }
        // The initialized header exclusively owns the retained account handle.
        let retained = unsafe { &*base.cast::<Header>() };
        if !origin::allocated(retained.origin.as_ref(), layout.size()) {
            // SAFETY: this unpublished candidate alone owns the initialized
            // header. Withdraw it off the header loan, then release its base.
            let rejected = unsafe { base.cast::<Header>().read() };
            unsafe {
                self.inner.dealloc(base, layout);
            }
            drop(rejected);
            return std::ptr::null_mut();
        }
        output
    }
}
// SAFETY: preserves requested alignment and object extent, null on refusal,
// original-base deallocation, and realloc's original-pointer failure contract.
unsafe impl<A: GlobalAlloc> GlobalAlloc for Allocator<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe { self.allocate(layout, origin::current(), false) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        unsafe { self.allocate(layout, origin::current(), true) }
    }
    unsafe fn dealloc(&self, object: *mut u8, requested: Layout) {
        let Some((layout, offset)) = wrapped(requested) else {
            // A pointer produced by this allocator cannot have this layout.
            std::process::abort();
        };
        // SAFETY: caller supplies the original live object pointer and layout.
        let base = unsafe { object.sub(offset) };
        let header = unsafe { base.cast::<Header>().read() };
        unsafe {
            self.inner.dealloc(base, layout);
        }
        origin::released(header.origin.as_ref(), layout.size());
        drop(header);
    }
    unsafe fn realloc(&self, object: *mut u8, old: Layout, new_size: usize) -> *mut u8 {
        let Ok(new) = Layout::from_size_align(new_size, old.align()) else {
            return std::ptr::null_mut();
        };
        let Some((_, offset)) = wrapped(old) else {
            std::process::abort();
        };
        // SAFETY: caller supplies our original live allocation and exact layout.
        let header = unsafe { &*object.sub(offset).cast::<Header>() };
        let replacement = unsafe { self.allocate(new, header.origin.clone(), false) };
        if replacement.is_null() {
            return replacement;
        }
        // SAFETY: allocations are disjoint and both contain the minimum extent.
        unsafe {
            std::ptr::copy_nonoverlapping(object, replacement, old.size().min(new_size));
        }
        unsafe {
            self.dealloc(object, old);
        }
        replacement
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{OriginAccount, origin::account_weak};
    use std::{
        cell::RefCell,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
    };

    #[global_allocator]
    static GLOBAL: Allocator<System> = Allocator::system();

    struct Observed {
        refuse: AtomicBool,
        allocated: AtomicUsize,
        released: AtomicUsize,
    }
    impl Observed {
        fn new() -> Self {
            Self {
                refuse: AtomicBool::new(false),
                allocated: AtomicUsize::new(0),
                released: AtomicUsize::new(0),
            }
        }
    }
    // SAFETY: the test allocator delegates unchanged valid layouts and pointers
    // to System, or returns null without creating a deallocation obligation.
    unsafe impl GlobalAlloc for Observed {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            if self.refuse.load(Ordering::Relaxed) {
                return std::ptr::null_mut();
            }
            let pointer = unsafe { System.alloc(layout) };
            if !pointer.is_null() {
                self.allocated.fetch_add(layout.size(), Ordering::Relaxed);
            }
            pointer
        }
        unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
            self.released.fetch_add(layout.size(), Ordering::Relaxed);
            unsafe {
                System.dealloc(pointer, layout);
            }
        }
    }

    #[test]
    fn layouts_zeroing_and_final_release_match_inner_requests() {
        let allocator = Allocator::from_allocator(Observed::new());
        let account = OriginAccount::new();
        for alignment in [1, 2, 8, 64, 4096] {
            for size in [1, 3, 31, 64, 257, 4097] {
                let layout = Layout::from_size_align(size, alignment).unwrap();
                let pointer = account
                    .origin()
                    .with_scope(|| unsafe { allocator.alloc_zeroed(layout) });
                assert!(!pointer.is_null());
                assert_eq!(pointer.addr() % alignment, 0);
                assert!(
                    unsafe { std::slice::from_raw_parts(pointer, size) }
                        .iter()
                        .all(|byte| *byte == 0)
                );
                assert_eq!(
                    account.snapshot().live_bytes,
                    allocator.inner.allocated.load(Ordering::Relaxed)
                        - allocator.inner.released.load(Ordering::Relaxed)
                );
                unsafe {
                    allocator.dealloc(pointer, layout);
                }
                assert_eq!(account.snapshot().live_bytes, 0);
            }
        }
        let empty = Layout::from_size_align(0, 64).unwrap();
        assert_eq!(wrapped(empty).unwrap().0.size() % 64, 0);
        assert!(wrapped(Layout::from_size_align(isize::MAX as usize, 1).unwrap()).is_none());
    }

    #[test]
    fn null_overflow_and_failed_resize_leave_original_charge_and_bytes() {
        let allocator = Allocator::from_allocator(Observed::new());
        let account = OriginAccount::new();
        let layout = Layout::from_size_align(37, 64).unwrap();
        allocator.inner.refuse.store(true, Ordering::Relaxed);
        assert!(
            account
                .origin()
                .with_scope(|| unsafe { allocator.alloc(layout) })
                .is_null()
        );
        assert_eq!(account.snapshot().live_bytes, 0);
        assert!(
            unsafe { allocator.alloc(Layout::from_size_align(isize::MAX as usize, 1).unwrap()) }
                .is_null()
        );
        allocator.inner.refuse.store(false, Ordering::Relaxed);
        let pointer = account
            .origin()
            .with_scope(|| unsafe { allocator.alloc(layout) });
        unsafe {
            pointer.write_bytes(0x5a, layout.size());
        }
        let before = account.snapshot();
        allocator.inner.refuse.store(true, Ordering::Relaxed);
        assert!(unsafe { allocator.realloc(pointer, layout, 97) }.is_null());
        assert_eq!(account.snapshot(), before);
        assert!(
            unsafe { std::slice::from_raw_parts(pointer, layout.size()) }
                .iter()
                .all(|byte| *byte == 0x5a)
        );
        allocator.inner.refuse.store(false, Ordering::Relaxed);
        let foreign = OriginAccount::new();
        let resized = foreign
            .origin()
            .with_scope(|| unsafe { allocator.realloc(pointer, layout, 97) });
        assert!(!resized.is_null());
        assert_eq!(foreign.snapshot().live_bytes, 0);
        assert!(
            unsafe { std::slice::from_raw_parts(resized, layout.size()) }
                .iter()
                .all(|byte| *byte == 0x5a)
        );
        unsafe {
            allocator.dealloc(resized, Layout::from_size_align(97, 64).unwrap());
        }
        assert_eq!(account.snapshot().live_bytes, 0);
    }

    #[test]
    fn charge_refusal_releases_unpublished_backing_without_changing_account() {
        let allocator = Allocator::from_allocator(Observed::new());
        let account = OriginAccount::new();
        origin::inject_live_bytes(&account, usize::MAX);
        let layout = Layout::from_size_align(37, 64).unwrap();
        let pointer = account
            .origin()
            .with_scope(|| unsafe { allocator.alloc(layout) });
        assert!(pointer.is_null());
        assert_eq!(account.snapshot().live_bytes, usize::MAX);
        assert_eq!(
            allocator.inner.allocated.load(Ordering::Relaxed),
            allocator.inner.released.load(Ordering::Relaxed)
        );
        origin::inject_live_bytes(&account, 0);
    }

    #[test]
    fn shared_import_cross_thread_and_owner_shutdown_preserve_origin() {
        let account = OriginAccount::new();
        let origin = account.origin();
        let weak = account_weak(&account);
        let backing = origin.with_scope(|| Arc::new([7_u8; 37]));
        let charged = account.snapshot().live_bytes;
        assert!(charged > 37);
        let other = OriginAccount::new();
        let imported = other.origin().with_scope(|| Arc::clone(&backing));
        assert_eq!(account.snapshot().live_bytes, charged);
        assert_eq!(other.snapshot().live_bytes, 0);
        drop(backing);
        drop(origin);
        drop(account);
        assert!(weak.upgrade().is_some());
        std::thread::spawn(move || drop(imported)).join().unwrap();
        assert!(weak.upgrade().is_none());
    }

    thread_local! { static LAST: RefCell<Option<Arc<[u8; 37]>>> = const { RefCell::new(None) }; }
    #[test]
    fn tls_teardown_releases_after_scope_owner_shutdown() {
        let account = OriginAccount::new();
        let origin = account.origin();
        let worker = std::thread::spawn(move || {
            // Initialize payload first; CURRENT is initialized by later scope
            // entry and is destroyed before LAST's final charged allocation.
            LAST.with(|slot| assert!(slot.borrow().is_none()));
            origin.with_scope(|| LAST.with(|slot| *slot.borrow_mut() = Some(Arc::new([3_u8; 37]))));
        });
        worker.join().unwrap();
        assert_eq!(account.snapshot().live_bytes, 0);
    }

    #[test]
    fn nested_scope_restores_on_return_and_unwind() {
        let outer = OriginAccount::new();
        let inner = OriginAccount::new();
        outer.origin().with_scope(|| {
            let value = inner.origin().with_scope(|| Arc::new(7_u64));
            assert!(inner.snapshot().live_bytes > 0);
            drop(value);
            let _ =
                std::panic::catch_unwind(|| inner.origin().with_scope(|| panic!("scope unwind")));
            let restored = origin::current().expect("outer scope remains active");
            assert!(origin::same_account(&restored, &outer.origin()));
            let before = outer.snapshot().live_bytes;
            let value = Arc::new(9_u64);
            assert!(outer.snapshot().live_bytes > before);
            drop(value);
            assert_eq!(outer.snapshot().live_bytes, before);
        });
        assert!(origin::current().is_none());
    }
}
