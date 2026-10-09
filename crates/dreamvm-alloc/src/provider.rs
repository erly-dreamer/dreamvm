//! Audited allocation-origin forwarding kernel.
//!
//! The exact inner pointer and layout are returned unchanged. Safe System-backed
//! metadata retains allocation origin out of band; object addresses are lookup
//! keys only, never reconstructed pointers. No object prefix is accessed.
//! Deallocation removes metadata before freeing, then retires the retained
//! account outside the index guard. Tracked resize admits a distinct replacement
//! before copying the caller-authorized minimum extent and retiring the original.
//! Untracked Host resize forwards to the inner allocator without new attribution.

use crate::{
    origin::{self, Origin},
    origin_index::Index,
};
use std::alloc::{GlobalAlloc, Layout, System};

mod sealed {
    pub trait Sealed {}
    impl Sealed for std::alloc::System {}
    #[cfg(feature = "backend-jemalloc")]
    impl Sealed for tikv_jemallocator::Jemalloc {}
    #[cfg(feature = "backend-mimalloc")]
    impl Sealed for mimalloc::MiMalloc {}
    #[cfg(test)]
    impl Sealed for super::tests::Observed {}
}

/// Supported inner allocator with no Rust accounting-scope reentry.
///
/// This sealed boundary supports System and the explicitly enabled jemalloc
/// and mimalloc backends. Arbitrary callback-bearing GlobalAlloc implementations
/// are excluded: allocation admission borrows the current accounting origin
/// until the supported backend and original index admission return.
pub trait AllocationBackend: GlobalAlloc + sealed::Sealed {}
impl AllocationBackend for System {}
#[cfg(feature = "backend-jemalloc")]
impl AllocationBackend for tikv_jemallocator::Jemalloc {}
#[cfg(feature = "backend-mimalloc")]
impl AllocationBackend for mimalloc::MiMalloc {}
#[cfg(test)]
impl AllocationBackend for tests::Observed {}

/// Allocation-origin observer forwarding to the original allocator.
pub struct Allocator<A: AllocationBackend> {
    inner: A,
    index: Index,
}
impl<A: AllocationBackend> Allocator<A> {
    /// Wraps an existing allocator without changing its ownership contract.
    pub const fn from_allocator(inner: A) -> Self {
        Self {
            inner,
            index: Index::new(),
        }
    }
}
impl Allocator<System> {
    /// Wraps the system allocator for explicit application installation.
    pub const fn system() -> Self {
        Self::from_allocator(System)
    }
}
impl<A: AllocationBackend> Allocator<A> {
    unsafe fn allocate(&self, requested: Layout, origin: Option<&Origin>, zeroed: bool) -> *mut u8 {
        // SAFETY: the caller supplies a valid nonzero allocation layout.
        let pointer = if zeroed {
            unsafe { self.inner.alloc_zeroed(requested) }
        } else {
            unsafe { self.inner.alloc(requested) }
        };
        if pointer.is_null() {
            return pointer;
        }
        if let Some(origin) = origin
            && self
                .index
                .admit(pointer.addr(), origin, requested.size())
                .is_err()
        {
            // SAFETY: unpublished candidate is still exclusively owned here.
            unsafe {
                self.inner.dealloc(pointer, requested);
            }
            return std::ptr::null_mut();
        }
        pointer
    }
}
// SAFETY: forwards unchanged pointer, layout, alignment, zeroing and final free.
// Resize failure leaves the original live pointer and origin entry intact.
unsafe impl<A: AllocationBackend> GlobalAlloc for Allocator<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        origin::with_current(|origin| unsafe { self.allocate(layout, origin, false) })
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        origin::with_current(|origin| unsafe { self.allocate(layout, origin, true) })
    }
    unsafe fn dealloc(&self, pointer: *mut u8, requested: Layout) {
        let retired = self.index.remove(pointer.addr());
        // SAFETY: caller supplies original live pointer and exact requested layout.
        unsafe {
            self.inner.dealloc(pointer, requested);
        }
        drop(retired);
    }
    unsafe fn realloc(&self, pointer: *mut u8, old: Layout, new_size: usize) -> *mut u8 {
        let Ok(new) = Layout::from_size_align(new_size, old.align()) else {
            return std::ptr::null_mut();
        };
        let origin = self.index.origin(pointer.addr());
        if origin.is_none() {
            // No entry means the original allocation has Host origin. Preserve
            // it even under a VM scope and let the backend perform its resize.
            // SAFETY: caller supplies the live inner pointer and original layout;
            // the new layout retains alignment; the caller requires nonzero size.
            return unsafe { self.inner.realloc(pointer, old, new_size) };
        }
        let replacement = unsafe { self.allocate(new, origin.as_ref(), false) };
        if replacement.is_null() {
            return replacement;
        }
        // SAFETY: distinct live allocations each contain the minimum extent.
        unsafe {
            std::ptr::copy_nonoverlapping(pointer, replacement, old.size().min(new_size));
        }
        unsafe {
            self.dealloc(pointer, old);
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

    pub(super) struct Observed {
        refuse: AtomicBool,
        allocated: AtomicUsize,
        released: AtomicUsize,
        resized: AtomicUsize,
    }
    impl Observed {
        fn new() -> Self {
            Self {
                refuse: AtomicBool::new(false),
                allocated: AtomicUsize::new(0),
                released: AtomicUsize::new(0),
                resized: AtomicUsize::new(0),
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
        unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            self.resized.fetch_add(1, Ordering::Relaxed);
            if self.refuse.load(Ordering::Relaxed) {
                return std::ptr::null_mut();
            }
            // SAFETY: forward the caller's unchanged live pointer and layout.
            let replacement = unsafe { System.realloc(pointer, layout, new_size) };
            if !replacement.is_null() {
                self.allocated.fetch_add(new_size, Ordering::Relaxed);
                self.released.fetch_add(layout.size(), Ordering::Relaxed);
            }
            replacement
        }
    }

    #[test]
    fn multiple_providers_retain_one_account_until_both_last_blocks_release() {
        let first = Allocator::system();
        let second = Allocator::system();
        let account = OriginAccount::new();
        let weak = account_weak(&account);
        let origin = account.origin();
        let first_layout = Layout::from_size_align(17, 8).unwrap();
        let second_layout = Layout::from_size_align(23, 8).unwrap();
        let (first_pointer, second_pointer) = origin.with_scope(|| {
            // SAFETY: both layouts are valid and nonzero; each provider owns
            // its separate result and retains the original account.
            unsafe { (first.alloc(first_layout), second.alloc(second_layout)) }
        });
        assert!(!first_pointer.is_null());
        assert!(!second_pointer.is_null());
        assert_eq!(account.snapshot().live_bytes, 40);
        drop(origin);
        drop(account);
        // SAFETY: the original first provider receives its exact live pointer
        // and layout. The second block still retains the same account.
        unsafe { first.dealloc(first_pointer, first_layout) };
        assert!(weak.upgrade().is_some());
        // SAFETY: retire the separately owned second block exactly once.
        unsafe { second.dealloc(second_pointer, second_layout) };
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn host_resize_delegates_and_preserves_origin_under_vm_scope() {
        let allocator = Allocator::from_allocator(Observed::new());
        let layout = Layout::from_size_align(37, 64).unwrap();
        let pointer = origin::host_scope(|| unsafe { allocator.alloc(layout) });
        assert!(!pointer.is_null());
        // SAFETY: this live allocation contains every initialized byte.
        unsafe { pointer.write_bytes(0x5a, layout.size()) };
        let account = OriginAccount::new();
        allocator.inner.refuse.store(true, Ordering::Relaxed);
        let refused = account
            .origin()
            .with_scope(|| unsafe { allocator.realloc(pointer, layout, 97) });
        assert!(refused.is_null());
        assert_eq!(allocator.inner.resized.load(Ordering::Relaxed), 1);
        assert_eq!(account.snapshot().live_bytes, 0);
        assert!(
            unsafe { std::slice::from_raw_parts(pointer, layout.size()) }
                .iter()
                .all(|&byte| byte == 0x5a)
        );
        allocator.inner.refuse.store(false, Ordering::Relaxed);
        let replacement = account
            .origin()
            .with_scope(|| unsafe { allocator.realloc(pointer, layout, 97) });
        assert!(!replacement.is_null());
        assert_eq!(allocator.inner.resized.load(Ordering::Relaxed), 2);
        assert_eq!(replacement.addr() % layout.align(), 0);
        assert_eq!(account.snapshot().live_bytes, 0);
        assert!(
            unsafe { std::slice::from_raw_parts(replacement, layout.size()) }
                .iter()
                .all(|&byte| byte == 0x5a)
        );
        unsafe { allocator.dealloc(replacement, Layout::from_size_align(97, 64).unwrap()) };
        assert_eq!(
            allocator.inner.allocated.load(Ordering::Relaxed),
            allocator.inner.released.load(Ordering::Relaxed)
        );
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
        assert!(unsafe { allocator.realloc(pointer, layout, usize::MAX) }.is_null());
        assert_eq!(account.snapshot(), before);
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
    fn metadata_refusal_retires_candidate_and_preserves_resize_source() {
        let allocator = Allocator::from_allocator(Observed::new());
        let account = OriginAccount::new();
        let layout = Layout::from_size_align(37, 64).unwrap();
        crate::origin_index::refuse_next_reservation();
        assert!(
            account
                .origin()
                .with_scope(|| unsafe { allocator.alloc(layout) })
                .is_null()
        );
        assert_eq!(account.snapshot().live_bytes, 0);
        assert_eq!(
            allocator.inner.allocated.load(Ordering::Relaxed),
            allocator.inner.released.load(Ordering::Relaxed)
        );
        let pointer = account
            .origin()
            .with_scope(|| unsafe { allocator.alloc(layout) });
        unsafe {
            pointer.write_bytes(0x6b, layout.size());
        }
        let before = account.snapshot();
        crate::origin_index::refuse_next_reservation();
        assert!(unsafe { allocator.realloc(pointer, layout, 97) }.is_null());
        assert_eq!(account.snapshot(), before);
        assert!(
            unsafe { std::slice::from_raw_parts(pointer, layout.size()) }
                .iter()
                .all(|byte| *byte == 0x6b)
        );
        unsafe {
            allocator.dealloc(pointer, layout);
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

    #[test]
    fn group_reservation_refusal_and_multiple_blocks_preserve_origin_lifetime() {
        let allocator = Allocator::from_allocator(Observed::new());
        let account = OriginAccount::new();
        let weak = account_weak(&account);
        let layout = Layout::from_size_align(37, 8).unwrap();
        crate::origin_index::refuse_next_group_reservation();
        assert!(
            account
                .origin()
                .with_scope(|| unsafe { allocator.alloc(layout) })
                .is_null()
        );
        assert_eq!(account.snapshot().live_bytes, 0);
        assert_eq!(
            allocator.inner.allocated.load(Ordering::Relaxed),
            allocator.inner.released.load(Ordering::Relaxed)
        );
        let (first, second) = account
            .origin()
            .with_scope(|| unsafe { (allocator.alloc(layout), allocator.alloc(layout)) });
        assert!(!first.is_null() && !second.is_null());
        assert_eq!(account.snapshot().live_bytes, 74);
        unsafe {
            allocator.dealloc(first, layout);
        }
        assert_eq!(account.snapshot().live_bytes, 37);
        drop(account);
        assert!(weak.upgrade().is_some());
        unsafe {
            allocator.dealloc(second, layout);
        }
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
