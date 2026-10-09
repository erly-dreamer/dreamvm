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

/// Allocation-origin observer forwarding to the original allocator.
pub struct Allocator<A> {
    inner: A,
    index: Index,
}
impl<A> Allocator<A> {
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
impl<A: GlobalAlloc> Allocator<A> {
    unsafe fn allocate(&self, requested: Layout, origin: Option<Origin>, zeroed: bool) -> *mut u8 {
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
            && let Err(rejected) = self.index.admit(pointer.addr(), origin, requested.size())
        {
            // SAFETY: unpublished candidate is still exclusively owned here.
            unsafe {
                self.inner.dealloc(pointer, requested);
            }
            drop(rejected);
            return std::ptr::null_mut();
        }
        pointer
    }
}
// SAFETY: forwards unchanged pointer, layout, alignment, zeroing and final free.
// Resize failure leaves the original live pointer and origin entry intact.
unsafe impl<A: GlobalAlloc> GlobalAlloc for Allocator<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe { self.allocate(layout, origin::current(), false) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        unsafe { self.allocate(layout, origin::current(), true) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, requested: Layout) {
        let retired = self.index.remove(pointer.addr());
        // SAFETY: caller supplies original live pointer and exact requested layout.
        unsafe {
            self.inner.dealloc(pointer, requested);
        }
        if let Some(entry) = retired {
            origin::released(Some(&entry.origin), entry.bytes);
            drop(entry);
        }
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
        let replacement = unsafe { self.allocate(new, origin, false) };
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

mod handles {
    use super::*;
    use allocator_api2::alloc::{AllocError, Allocator as ApiAllocator, Global};
    use std::{ptr::NonNull, sync::OnceLock};

    // Only a controlled allocation through the actual global instance can
    // publish this immutable provider. No caller-supplied callback is admitted.
    static OBSERVED: OnceLock<&'static dyn DirectProvider> = OnceLock::new();

    trait DirectProvider: Sync {
        fn index(&self) -> &Index;
        fn allocate_direct(
            &self,
            layout: Layout,
            origin: Option<&Origin>,
            zeroed: bool,
        ) -> Result<NonNull<[u8]>, AllocError>;
        unsafe fn deallocate_direct(
            &self,
            pointer: NonNull<u8>,
            layout: Layout,
            origin: Option<&Origin>,
        );
    }

    impl<A: GlobalAlloc + Sync + 'static> DirectProvider for Allocator<A> {
        fn index(&self) -> &Index {
            &self.index
        }

        fn allocate_direct(
            &self,
            layout: Layout,
            origin: Option<&Origin>,
            zeroed: bool,
        ) -> Result<NonNull<[u8]>, AllocError> {
            if layout.size() == 0 {
                let pointer = NonNull::new(std::ptr::without_provenance_mut(layout.align()))
                    .expect("Layout alignment is nonzero");
                return Ok(NonNull::slice_from_raw_parts(pointer, 0));
            }
            // SAFETY: Layout describes a nonzero allocation. The original
            // backend, not the global observer/index, owns this exact block.
            let raw = unsafe {
                if zeroed {
                    self.inner.alloc_zeroed(layout)
                } else {
                    self.inner.alloc(layout)
                }
            };
            let pointer = NonNull::new(raw).ok_or(AllocError)?;
            if !origin::allocated(origin, layout.size()) {
                // SAFETY: candidate is unpublished and retains the exact layout.
                unsafe { self.inner.dealloc(raw, layout) };
                return Err(AllocError);
            }
            Ok(NonNull::slice_from_raw_parts(pointer, layout.size()))
        }

        unsafe fn deallocate_direct(
            &self,
            pointer: NonNull<u8>,
            layout: Layout,
            origin: Option<&Origin>,
        ) {
            if layout.size() == 0 {
                return;
            }
            // SAFETY: handle retains the allocating backend and origin; caller
            // supplies a live block with its exact returned allocation layout.
            unsafe { self.inner.dealloc(pointer.as_ptr(), layout) };
            origin::released(origin, layout.size());
        }
    }

    impl<A: GlobalAlloc + Sync + 'static> Allocator<A> {
        /// Qualifies this exact installed global instance for owned handles.
        ///
        /// A live black-boxed allocation must appear in this instance's index
        /// with its fresh origin and exact extent, then return the origin to
        /// zero. Success publishes this immutable backend once. It does not
        /// certify VM context coverage or enable a memory query.
        ///
        /// # Errors
        /// Returns unavailable for an unobserved probe or a different instance
        /// than the provider previously published.
        pub fn observe_global(
            &'static self,
        ) -> Result<crate::GlobalObservation, crate::AccountingError> {
            let account = crate::OriginAccount::new();
            let origin = account.origin();
            let observed = origin.with_scope(|| {
                let value = std::hint::black_box(Box::new(std::hint::black_box([0_u8; 257])));
                let address = std::hint::black_box(value.as_ptr()).addr();
                let matched = self.index.observes(address, &origin, 257)
                    && account.snapshot().live_bytes == 257;
                drop(value);
                matched && account.snapshot().live_bytes == 0
            });
            if !observed {
                return Err(crate::AccountingError::GlobalObservationUnavailable);
            }
            let provider = *OBSERVED.get_or_init(|| self);
            if !std::ptr::eq(provider.index(), &self.index) {
                return Err(crate::AccountingError::GlobalObservationUnavailable);
            }
            Ok(crate::GlobalObservation::proved_provider())
        }
    }

    /// An immutable allocator handle retaining its original allocation origin.
    ///
    /// Before an installed provider is qualified, this forwards to Global with
    /// no direct accounting. Qualified handles allocate through the same
    /// backend and counters without an opaque address-index entry. Clones and
    /// allocator-aware containers preserve the handle through final release;
    /// converting ownership into a container that loses this allocator is not
    /// supported. The handle exposes no origin replacement, counter or
    /// tracking-disable controls.
    ///
    /// Allocator-aware conversions retain the handle:
    ///
    /// ```
    /// let mut values = allocator_api2::vec::Vec::new_in(dreamvm_alloc::capture_allocator());
    /// values.extend_from_slice(&[11_u64, 22, 33]);
    /// let values = values.into_boxed_slice();
    /// assert_eq!(&*values, &[11, 22, 33]);
    /// ```
    #[derive(Clone)]
    pub struct OriginAllocator {
        provider: Option<&'static dyn DirectProvider>,
        origin: Option<Origin>,
    }

    /// Captures the qualified backend and current original origin once.
    ///
    /// No direct charges are enabled before actual global-instance proof.
    #[must_use]
    pub fn capture_allocator() -> OriginAllocator {
        let provider = OBSERVED.get().copied();
        OriginAllocator {
            provider,
            origin: origin::current(),
        }
    }

    // SAFETY: every clone retains the same backend/origin. Exact-size blocks
    // permit only their original layout; no larger usable extent is advertised.
    // The default grow/shrink methods allocate before copying/freeing and leave
    // the original unchanged on refusal, including changed alignment and zeroed
    // growth. No final release consults TLS or reconstructs pointer provenance.
    unsafe impl ApiAllocator for OriginAllocator {
        fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
            match self.provider {
                Some(provider) => provider.allocate_direct(layout, self.origin.as_ref(), false),
                None => match &self.origin {
                    Some(origin) => origin.with_scope(|| Global.allocate(layout)),
                    None => origin::host_scope(|| Global.allocate(layout)),
                },
            }
        }

        fn allocate_zeroed(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
            match self.provider {
                Some(provider) => provider.allocate_direct(layout, self.origin.as_ref(), true),
                None => match &self.origin {
                    Some(origin) => origin.with_scope(|| Global.allocate_zeroed(layout)),
                    None => origin::host_scope(|| Global.allocate_zeroed(layout)),
                },
            }
        }

        unsafe fn deallocate(&self, pointer: NonNull<u8>, layout: Layout) {
            // SAFETY: caller returns the original live block to the same cloned
            // allocator with its fitting (here exact-size) layout.
            unsafe {
                match self.provider {
                    Some(provider) => {
                        provider.deallocate_direct(pointer, layout, self.origin.as_ref());
                    }
                    None => Global.deallocate(pointer, layout),
                }
            }
        }
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        use allocator_api2::{boxed::Box as AllocBox, vec::Vec as AllocVec};
        use std::{
            cell::RefCell,
            sync::atomic::{AtomicBool, Ordering},
        };

        static OTHER: Allocator<System> = Allocator::system();

        #[test]
        fn installed_instance_proof_preserves_original_vector_box_extent() {
            super::super::tests::GLOBAL.observe_global().unwrap();
            assert!(matches!(
                OTHER.observe_global(),
                Err(crate::AccountingError::GlobalObservationUnavailable)
            ));
            let account = crate::OriginAccount::new();
            let allocator = account.origin().with_scope(capture_allocator);
            let mut values = AllocVec::new_in(allocator);
            values.try_reserve_exact(17).unwrap();
            values.extend(0_u64..17);
            let bytes = values.capacity() * std::mem::size_of::<u64>();
            assert_eq!(account.snapshot().live_bytes, bytes);
            assert!(
                super::super::tests::GLOBAL
                    .index
                    .origin(values.as_ptr().addr())
                    .is_none()
            );
            let boxed = values.into_boxed_slice();
            assert_eq!(
                account.snapshot().live_bytes,
                17 * std::mem::size_of::<u64>()
            );
            let other = crate::OriginAccount::new();
            other.origin().with_scope(|| drop(boxed));
            assert_eq!(account.snapshot().live_bytes, 0);
            assert_eq!(other.snapshot().live_bytes, 0);
        }

        #[test]
        fn handles_release_original_origin_on_other_thread_and_tls_teardown() {
            super::super::tests::GLOBAL.observe_global().unwrap();
            let account = crate::OriginAccount::new();
            let allocator = account.origin().with_scope(capture_allocator);
            let boxed = AllocBox::new_in([7_u8; 31], allocator.clone());
            std::thread::spawn(move || drop(boxed)).join().unwrap();
            assert_eq!(account.snapshot().live_bytes, 0);
            thread_local! {
                static LAST: RefCell<Option<AllocVec<u8, OriginAllocator>>> = const { RefCell::new(None) };
            }
            let origin = account.origin();
            std::thread::spawn(move || {
                // Initialize LAST first, so CURRENT is destroyed before LAST.
                LAST.with(|last| assert!(last.borrow().is_none()));
                let allocator = origin.with_scope(capture_allocator);
                let mut value = AllocVec::new_in(allocator);
                value.try_reserve_exact(41).unwrap();
                value.push(9);
                LAST.with(|last| *last.borrow_mut() = Some(value));
            })
            .join()
            .unwrap();
            assert_eq!(account.snapshot().live_bytes, 0);
        }

        #[test]
        fn unpublished_handle_fallback_resize_keeps_original_origin() {
            // Private fallback construction models a capture before publication.
            let account = crate::OriginAccount::new();
            let other = crate::OriginAccount::new();
            let allocator = OriginAllocator {
                provider: None,
                origin: Some(account.origin()),
            };
            let mut value = AllocVec::new_in(allocator);
            value.try_reserve_exact(8).unwrap();
            value.extend_from_slice(&[1_u8; 8]);
            assert_eq!(account.snapshot().live_bytes, 8);
            other
                .origin()
                .with_scope(|| value.try_reserve_exact(8).unwrap());
            assert_eq!(account.snapshot().live_bytes, value.capacity());
            assert_eq!(other.snapshot().live_bytes, 0);
            drop(value);
            assert_eq!(account.snapshot().live_bytes, 0);
        }

        #[test]
        fn direct_layout_resize_and_zeroing_conserve_requested_extents() {
            super::super::tests::GLOBAL.observe_global().unwrap();
            let account = crate::OriginAccount::new();
            let allocator = account.origin().with_scope(capture_allocator);
            for size in [0, 1, 7, 257] {
                for alignment in [1, 8, 64] {
                    let layout = Layout::from_size_align(size, alignment).unwrap();
                    let block = allocator.allocate_zeroed(layout).unwrap();
                    assert_eq!(block.len(), size);
                    assert_eq!(block.cast::<u8>().as_ptr().addr() % alignment, 0);
                    assert_eq!(account.snapshot().live_bytes, size);
                    // SAFETY: returned exact extent is live and suitably aligned;
                    // all bytes were initialized by allocate_zeroed.
                    unsafe {
                        let bytes =
                            std::slice::from_raw_parts_mut(block.cast::<u8>().as_ptr(), size);
                        assert!(bytes.iter().all(|byte| *byte == 0));
                        bytes.fill(0x5a);
                        let grown_layout =
                            Layout::from_size_align(size + 19, alignment * 2).unwrap();
                        let grown = allocator
                            .grow_zeroed(block.cast(), layout, grown_layout)
                            .unwrap();
                        assert_eq!(grown.len(), size + 19);
                        assert_eq!(grown.cast::<u8>().as_ptr().addr() % (alignment * 2), 0);
                        let bytes =
                            std::slice::from_raw_parts(grown.cast::<u8>().as_ptr(), grown.len());
                        assert!(bytes[..size].iter().all(|byte| *byte == 0x5a));
                        assert!(bytes[size..].iter().all(|byte| *byte == 0));
                        assert_eq!(account.snapshot().live_bytes, size + 19);
                        let shrunk_layout =
                            Layout::from_size_align(size.min(3), alignment).unwrap();
                        let shrunk = allocator
                            .shrink(grown.cast(), grown_layout, shrunk_layout)
                            .unwrap();
                        assert_eq!(shrunk.len(), size.min(3));
                        assert_eq!(account.snapshot().live_bytes, size.min(3));
                        assert!(
                            std::slice::from_raw_parts(shrunk.cast::<u8>().as_ptr(), shrunk.len())
                                .iter()
                                .all(|byte| *byte == 0x5a)
                        );
                        allocator.deallocate(shrunk.cast(), shrunk_layout);
                    }
                    assert_eq!(account.snapshot().live_bytes, 0);
                }
            }
            crate::origin::inject_live_bytes(&account, usize::MAX);
            assert!(
                allocator
                    .allocate(Layout::from_size_align(1, 1).unwrap())
                    .is_err()
            );
            assert_eq!(account.snapshot().live_bytes, usize::MAX);
            crate::origin::inject_live_bytes(&account, 0);
        }

        #[test]
        fn direct_block_retains_origin_after_account_owner_shutdown() {
            super::super::tests::GLOBAL.observe_global().unwrap();
            let account = crate::OriginAccount::new();
            let weak = crate::origin::account_weak(&account);
            let allocator = account.origin().with_scope(capture_allocator);
            let value = AllocBox::new_in([3_u8; 29], allocator);
            drop(account);
            assert!(weak.upgrade().is_some());
            std::thread::spawn(move || drop(value)).join().unwrap();
            assert!(weak.upgrade().is_none());
        }

        struct Refusing {
            refuse: AtomicBool,
        }
        // SAFETY: unchanged System forwarding, with null refusal before allocation.
        unsafe impl GlobalAlloc for Refusing {
            unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
                if self.refuse.load(Ordering::Relaxed) {
                    std::ptr::null_mut()
                } else {
                    unsafe { System.alloc(layout) }
                }
            }
            unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
                unsafe { System.dealloc(pointer, layout) };
            }
        }
        static REFUSING: Allocator<Refusing> = Allocator::from_allocator(Refusing {
            refuse: AtomicBool::new(false),
        });

        #[test]
        fn direct_handle_resize_refusal_preserves_block_and_charge() {
            // Private kernel fault access does not publish an unproved provider.
            let account = crate::OriginAccount::new();
            let allocator = OriginAllocator {
                provider: Some(&REFUSING),
                origin: Some(account.origin()),
            };
            let mut values = AllocVec::new_in(allocator);
            values.try_reserve_exact(8).unwrap();
            values.extend_from_slice(&[1_u8, 2, 3, 4, 5, 6, 7, 8]);
            let pointer = values.as_ptr();
            REFUSING.inner.refuse.store(true, Ordering::Relaxed);
            assert!(values.try_reserve_exact(8).is_err());
            REFUSING.inner.refuse.store(false, Ordering::Relaxed);
            assert_eq!(values.as_ptr(), pointer);
            assert_eq!(values.as_slice(), &[1, 2, 3, 4, 5, 6, 7, 8]);
            assert_eq!(account.snapshot().live_bytes, 8);
            values.try_reserve_exact(8).unwrap();
            assert_eq!(account.snapshot().live_bytes, values.capacity());
            drop(values);
            assert_eq!(account.snapshot().live_bytes, 0);
        }
    }
}

pub use handles::{OriginAllocator, capture_allocator};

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
    pub(super) static GLOBAL: Allocator<System> = Allocator::system();

    struct Observed {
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
