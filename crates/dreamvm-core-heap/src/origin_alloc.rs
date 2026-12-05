//! Byte accounting for the VM's own allocations: `OriginAlloc<C>` is a zero-sized
//! `std::alloc::Allocator` that delegates every request to `std::alloc::Global` and
//! counts the bytes against one origin category, used as
//! `Vec<T, OriginAlloc<C>>` or `Box<[T], OriginAlloc<C>>`.
//!
//! Each change is recorded in two independent places:
//!
//! - the category's process-wide [`OriginStats`] (`Processes`, `Ets`, `Code`,
//!   `Binary`), the aggregate behind `erlang:memory/0,1`, which lives for the whole
//!   program;
//! - the isolate quota active on the current thread when the operation runs, if
//!   any. The allocator stores no owner: a resize or release is charged to
//!   whichever isolate's scope is active at that moment. Resizing or releasing
//!   bytes an isolate was charged for therefore requires that isolate's scope to
//!   be active; a release anywhere else leaves the bytes charged to it.
//!
//! This module is the crate's only `unsafe impl Allocator`.

use core::marker::PhantomData;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::alloc::{AllocError, Allocator, Global, Layout};

/// Lock-free counters for one allocation category.
///
/// Byte counters are in bytes. `record_alloc` and `record_dealloc` adjust the live
/// byte count and each count one event when `bytes > 0`; `record_grow` and
/// `record_shrink` adjust the byte counts but count no event. Allocation and
/// growth also raise the peak to the new live count when it exceeds it.
/// Callers pair every release or shrink with the bytes an earlier record added:
/// the live counter is a plain atomic subtraction and wraps on an unpaired
/// release. Each getter is an independent relaxed snapshot.
pub struct OriginStats {
    live_bytes: AtomicUsize,
    peak_bytes: AtomicUsize,
    alloc_count: AtomicUsize,
    dealloc_count: AtomicUsize,
}

impl OriginStats {
    pub const fn new() -> Self {
        Self {
            live_bytes: AtomicUsize::new(0),
            peak_bytes: AtomicUsize::new(0),
            alloc_count: AtomicUsize::new(0),
            dealloc_count: AtomicUsize::new(0),
        }
    }

    #[inline(always)]
    pub fn record_alloc(&self, bytes: usize) {
        if bytes > 0 {
            let prev = self.live_bytes.fetch_add(bytes, Ordering::Relaxed);
            let cur = prev.saturating_add(bytes);
            self.peak_bytes.fetch_max(cur, Ordering::Relaxed);
            self.alloc_count.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[inline(always)]
    pub fn record_dealloc(&self, bytes: usize) {
        if bytes > 0 {
            self.live_bytes.fetch_sub(bytes, Ordering::Relaxed);
            self.dealloc_count.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[inline(always)]
    pub fn record_grow(&self, old_bytes: usize, new_bytes: usize) {
        let delta = new_bytes.saturating_sub(old_bytes);
        if delta > 0 {
            let prev = self.live_bytes.fetch_add(delta, Ordering::Relaxed);
            let cur = prev.saturating_add(delta);
            self.peak_bytes.fetch_max(cur, Ordering::Relaxed);
        }
    }

    #[inline(always)]
    pub fn record_shrink(&self, old_bytes: usize, new_bytes: usize) {
        let delta = old_bytes.saturating_sub(new_bytes);
        if delta > 0 {
            self.live_bytes.fetch_sub(delta, Ordering::Relaxed);
        }
    }

    #[inline(always)]
    pub fn live_bytes(&self) -> usize {
        self.live_bytes.load(Ordering::Relaxed)
    }

    #[inline(always)]
    pub fn peak_bytes(&self) -> usize {
        self.peak_bytes.load(Ordering::Relaxed)
    }

    #[inline(always)]
    pub fn alloc_count(&self) -> usize {
        self.alloc_count.load(Ordering::Relaxed)
    }

    #[inline(always)]
    pub fn dealloc_count(&self) -> usize {
        self.dealloc_count.load(Ordering::Relaxed)
    }
}

impl Default for OriginStats {
    fn default() -> Self {
        Self::new()
    }
}

/// Marker trait identifying a subsystem memory accounting bucket (`erlang:memory/0,1`).
pub trait AllocCategory: Copy + Clone + Default + 'static {
    const NAME: &'static str;
    /// The isolate quota category these bytes count toward, if any.
    const QUOTA_CAT: Option<crate::quota::QuotaCategory> = None;
    fn stats() -> &'static OriginStats;

    #[inline(always)]
    fn live_bytes() -> usize {
        Self::stats().live_bytes()
    }

    #[inline(always)]
    fn peak_bytes() -> usize {
        Self::stats().peak_bytes()
    }

    #[inline(always)]
    fn alloc_count() -> usize {
        Self::stats().alloc_count()
    }

    #[inline(always)]
    fn dealloc_count() -> usize {
        Self::stats().dealloc_count()
    }
}

macro_rules! define_alloc_category {
    ($vis:vis struct $name:ident => $label:literal $(, quota = $qcat:expr)?) => {
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        $vis struct $name;

        impl AllocCategory for $name {
            const NAME: &'static str = $label;
            $(const QUOTA_CAT: Option<crate::quota::QuotaCategory> = Some($qcat);)?

            #[inline(always)]
            fn stats() -> &'static OriginStats {
                static STATS: OriginStats = OriginStats::new();
                &STATS
            }
        }
    };
}

define_alloc_category!(pub struct Processes => "processes", quota = crate::quota::QuotaCategory::Processes);
define_alloc_category!(pub struct Ets => "ets", quota = crate::quota::QuotaCategory::Ets);
define_alloc_category!(pub struct Code => "code", quota = crate::quota::QuotaCategory::Code);
define_alloc_category!(pub struct Binary => "binary", quota = crate::quota::QuotaCategory::Binary);

/// Zero-sized `std::alloc::Allocator` tagging allocations to category `C`.
///
/// Requests the caller's layout (size and alignment) from `Global` and returns a
/// slice of exactly `layout.size()` bytes, so `Vec<T, OriginAlloc<C>>` sees the
/// capacity it asked for and releases the same byte count it recorded.
#[derive(Debug, PartialEq, Eq)]
pub struct OriginAlloc<C: AllocCategory>(PhantomData<C>);

impl<C: AllocCategory> OriginAlloc<C> {
    #[inline(always)]
    pub const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<C: AllocCategory> Clone for OriginAlloc<C> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: AllocCategory> Copy for OriginAlloc<C> {}

impl<C: AllocCategory> Default for OriginAlloc<C> {
    #[inline(always)]
    fn default() -> Self {
        Self::new()
    }
}

#[inline(always)]
fn exact_slice(ptr: NonNull<[u8]>, requested_len: usize) -> NonNull<[u8]> {
    NonNull::slice_from_raw_parts(ptr.cast::<u8>(), requested_len)
}

// SAFETY: Delegates every allocation, growth, shrinkage, and deallocation 1:1 to
// `std::alloc::Global` while clamping the returned slice length to `layout.size()`
// (which is always `<= ptr.len()` guaranteed by `Global`).
unsafe impl<C: AllocCategory> Allocator for OriginAlloc<C> {
    #[inline]
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let ptr = Global.allocate(layout)?;
        C::stats().record_alloc(layout.size());
        if let Some(cat) = C::QUOTA_CAT {
            crate::quota::record_thread_isolate_alloc(cat, layout.size());
        }
        Ok(exact_slice(ptr, layout.size()))
    }

    #[inline]
    fn allocate_zeroed(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let ptr = Global.allocate_zeroed(layout)?;
        C::stats().record_alloc(layout.size());
        if let Some(cat) = C::QUOTA_CAT {
            crate::quota::record_thread_isolate_alloc(cat, layout.size());
        }
        Ok(exact_slice(ptr, layout.size()))
    }

    #[inline]
    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: Upheld by the `Allocator::deallocate` caller contract.
        unsafe { Global.deallocate(ptr, layout) };
        C::stats().record_dealloc(layout.size());
        if let Some(cat) = C::QUOTA_CAT {
            crate::quota::record_thread_isolate_dealloc(cat, layout.size());
        }
    }

    #[inline]
    unsafe fn grow(
        &self,
        ptr: NonNull<u8>,
        old_layout: Layout,
        new_layout: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        // SAFETY: Upheld by the `Allocator::grow` caller contract.
        let new_ptr = unsafe { Global.grow(ptr, old_layout, new_layout)? };
        C::stats().record_grow(old_layout.size(), new_layout.size());
        if let Some(cat) = C::QUOTA_CAT {
            crate::quota::record_thread_isolate_alloc(
                cat,
                new_layout.size().saturating_sub(old_layout.size()),
            );
        }
        Ok(exact_slice(new_ptr, new_layout.size()))
    }

    #[inline]
    unsafe fn grow_zeroed(
        &self,
        ptr: NonNull<u8>,
        old_layout: Layout,
        new_layout: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        // SAFETY: Upheld by the `Allocator::grow_zeroed` caller contract.
        let new_ptr = unsafe { Global.grow_zeroed(ptr, old_layout, new_layout)? };
        C::stats().record_grow(old_layout.size(), new_layout.size());
        if let Some(cat) = C::QUOTA_CAT {
            crate::quota::record_thread_isolate_alloc(
                cat,
                new_layout.size().saturating_sub(old_layout.size()),
            );
        }
        Ok(exact_slice(new_ptr, new_layout.size()))
    }

    #[inline]
    unsafe fn shrink(
        &self,
        ptr: NonNull<u8>,
        old_layout: Layout,
        new_layout: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        // SAFETY: Upheld by the `Allocator::shrink` caller contract.
        let new_ptr = unsafe { Global.shrink(ptr, old_layout, new_layout)? };
        C::stats().record_shrink(old_layout.size(), new_layout.size());
        if let Some(cat) = C::QUOTA_CAT {
            crate::quota::record_thread_isolate_dealloc(
                cat,
                old_layout.size().saturating_sub(new_layout.size()),
            );
        }
        Ok(exact_slice(new_ptr, new_layout.size()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quota::{
        IsolateMemoryQuota, IsolateQuotaAccount, IsolateQuotaAuditEvent, with_isolate_quota,
    };
    use std::sync::{Arc, Mutex};

    define_alloc_category!(struct IsolatedTestCat => "isolated_test");

    #[test]
    fn origin_alloc_delivers_the_watermark_after_growth_and_quota_scope_exit() {
        let quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_total_bytes: 140,
            ..IsolateMemoryQuota::default()
        });
        let events = Arc::new(Mutex::new(Vec::new()));
        quota.set_audit_hook(Some(Arc::new({
            let events = Arc::clone(&events);
            move |event| {
                events
                    .lock()
                    .unwrap()
                    .push((crate::quota::has_active_isolate_quota(), event))
            }
        })));

        with_isolate_quota(Some(&quota), || {
            let mut bytes = Vec::with_capacity_in(16, OriginAlloc::<Binary>::new());
            bytes.extend_from_slice(b"preserve");
            bytes.reserve_exact(120);
            assert_eq!(bytes, b"preserve");
            assert!(events.lock().unwrap().is_empty());
        });
        assert_eq!(quota.total_live_bytes(), 0);
        assert_eq!(
            *events.lock().unwrap(),
            [(
                false,
                IsolateQuotaAuditEvent::MemorySoftWatermark {
                    used_bytes: 128,
                    max_total_bytes: 140,
                }
            )]
        );
    }

    #[test]
    fn a_release_outside_the_charged_scope_leaves_the_isolate_charged() {
        let quota = IsolateQuotaAccount::new(IsolateMemoryQuota::default());
        let bytes = with_isolate_quota(Some(&quota), || {
            Vec::<u8, _>::with_capacity_in(16, OriginAlloc::<Binary>::new())
        });
        assert_eq!(quota.total_live_bytes(), 16);
        drop(bytes);
        assert_eq!(quota.total_live_bytes(), 16);
    }

    #[test]
    fn origin_alloc_tracks_exact_bytes_across_alloc_grow_shrink_and_drop() {
        assert_eq!(core::mem::size_of::<OriginAlloc<IsolatedTestCat>>(), 0);
        assert_eq!(IsolatedTestCat::live_bytes(), 0);

        {
            // A zero-capacity vector never reaches the allocator.
            let empty: Vec<u64, OriginAlloc<IsolatedTestCat>> =
                Vec::with_capacity_in(0, OriginAlloc::new());
            assert_eq!(empty.capacity(), 0);
            assert_eq!(IsolatedTestCat::alloc_count(), 0);

            let mut v: Vec<u64, OriginAlloc<IsolatedTestCat>> =
                Vec::with_capacity_in(16, OriginAlloc::new());
            assert_eq!(IsolatedTestCat::live_bytes(), 16 * 8);
            assert_eq!(IsolatedTestCat::alloc_count(), 1);
            v.extend(0..32u64);
            assert_eq!(IsolatedTestCat::live_bytes(), v.capacity() * 8);
            assert_eq!(IsolatedTestCat::peak_bytes(), v.capacity() * 8);
            v.truncate(4);
            v.shrink_to_fit();
            assert_eq!(IsolatedTestCat::live_bytes(), 4 * 8);
            // Growth and shrinkage move bytes without counting events.
            assert_eq!(IsolatedTestCat::alloc_count(), 1);
            assert_eq!(IsolatedTestCat::dealloc_count(), 0);
        }

        assert_eq!(IsolatedTestCat::live_bytes(), 0);
        assert_eq!(IsolatedTestCat::alloc_count(), 1);
        assert_eq!(IsolatedTestCat::dealloc_count(), 1);
    }
}
