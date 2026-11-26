//! The observing global allocator and the allocator handle.
//!
//! This module contains the crate's production `unsafe` code.
//!
//! - Backend blocks hold the requested layout, with no tracking header.
//!   Resize forwards to the backend when size and alignment permit it. A
//!   direct handle uses allocate, copy and release for a zero size or changed
//!   alignment, and clears newly grown bytes for a zeroed grow.
//! - The global allocator finds a block's origin from its jemalloc chunk or
//!   the slim address index. Index entries are removed before another thread
//!   can admit a block at a reused address.
//! - A refused allocation frees only the new block it just obtained. A resize
//!   the backend refuses leaves the original block, its bytes, and its charge
//!   untouched.
//! - Index and arena metadata allocate directly through System or jemalloc.
//!   Extent hooks never unwind.

#[cfg(all(feature = "jemalloc", unix, target_pointer_width = "64"))]
mod arena;
#[cfg(any(test, all(feature = "jemalloc", unix, target_pointer_width = "64")))]
mod placement;
mod slim;

use crate::{account, accounting::GlobalObservation, scope};
use allocator_api2::alloc::{AllocError, Allocator as ApiAllocator, Global};
use slim::SlimIndex;
use std::{
    alloc::{GlobalAlloc, Layout, System},
    ptr::NonNull,
    sync::OnceLock,
};

/// A global allocator that charges scoped allocations to their origin.
///
/// Install it with `#[global_allocator]`, wrapping the allocator that should
/// actually provide memory, then call [`observe_global`](Self::observe_global)
/// before creating a VM.
///
/// On 64-bit Unix with the `jemalloc` feature, `Allocator<Jemalloc>` can
/// place tracked allocations in per-origin arenas on opted-in threads. The
/// global path records other tracked blocks in a slim sharded address index.
pub struct Allocator<A> {
    inner: A,
    slim: SlimIndex,
}

impl<A> Allocator<A> {
    /// Wraps `inner`, which still provides and frees every block.
    pub const fn from_allocator(inner: A) -> Self {
        Self {
            inner,
            slim: SlimIndex::new(),
        }
    }
}

impl Allocator<System> {
    /// Wraps the system allocator.
    pub const fn system() -> Self {
        Self::from_allocator(System)
    }
}

/// Whether this backend supports origin placement. A constant after
/// monomorphization.
#[cfg(all(feature = "jemalloc", unix, target_pointer_width = "64"))]
#[inline(always)]
fn supports_placement<A: 'static>() -> bool {
    std::any::TypeId::of::<A>() == std::any::TypeId::of::<tikv_jemallocator::Jemalloc>()
}

#[cfg(feature = "count-allocations")]
thread_local! { static ALLOCATIONS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) }; }

/// The allocations (including reallocations) the calling thread has made
/// through [`Allocator`] since it started, including allocator-aware direct
/// requests. Feature `count-allocations`. Zero-sized direct requests and
/// deallocations do not advance the counter.
#[cfg(feature = "count-allocations")]
#[must_use]
pub fn thread_allocations() -> u64 {
    ALLOCATIONS.with(std::cell::Cell::get)
}

#[inline(always)]
fn count_allocation() {
    #[cfg(feature = "count-allocations")]
    ALLOCATIONS.with(|count| count.set(count.get() + 1));
}

/// Opts the calling thread into per-origin caches after the installed
/// jemalloc provider has been confirmed with [`Allocator::observe_global`].
/// Use this on scheduler and other bounded runtime worker threads on 64-bit
/// Unix. The caches are destroyed when the thread exits.
pub fn use_thread_caches() {
    #[cfg(all(feature = "jemalloc", unix, target_pointer_width = "64"))]
    if OBSERVED
        .get()
        .is_some_and(|provider| provider.supports_placement())
    {
        arena::use_thread_caches();
    }
}

/// Returns the calling thread's cached blocks to their origin arenas.
///
/// Nothing calls this automatically: a scheduler or worker thread calls it
/// itself when its cached blocks should return before it parks.
pub fn flush_thread_caches() {
    #[cfg(all(feature = "jemalloc", unix, target_pointer_width = "64"))]
    arena::flush_thread_caches();
}

impl<A: GlobalAlloc + 'static> Allocator<A> {
    /// A block charged to `slot`: placed in the slot's arena on a thread with
    /// explicit caches, otherwise taken from the backend and recorded in the
    /// slim index.
    unsafe fn allocate(&self, layout: Layout, slot: u16, zeroed: bool) -> *mut u8 {
        #[cfg(all(feature = "jemalloc", unix, target_pointer_width = "64"))]
        if supports_placement::<A>() {
            // SAFETY: the caller supplies a valid layout with a nonzero size.
            if let arena::Placed::Block(block) = unsafe { arena::alloc(slot, layout, zeroed) } {
                if !block.is_null() {
                    account::charge_block(slot, layout.size());
                }
                return block;
            }
            // A thread without explicit caches, or a slot without an arena:
            // an indexed block in the default arena.
        }
        // SAFETY: as above.
        let pointer = unsafe { self.host_allocate(layout, zeroed) };
        if pointer.is_null() {
            return pointer;
        }
        if !self.slim.admit(pointer.addr(), slot) {
            // SAFETY: the block was never handed out, so it is ours to free.
            unsafe { self.inner.dealloc(pointer, layout) };
            return std::ptr::null_mut();
        }
        account::charge_block(slot, layout.size());
        pointer
    }

    unsafe fn host_allocate(&self, layout: Layout, zeroed: bool) -> *mut u8 {
        // SAFETY: the caller supplies a valid layout with a nonzero size.
        unsafe {
            if zeroed {
                self.inner.alloc_zeroed(layout)
            } else {
                self.inner.alloc(layout)
            }
        }
    }
}

// SAFETY: every method forwards the caller's pointer and layout to the backend
// unchanged and returns the backend's result.
unsafe impl<A: GlobalAlloc + 'static> GlobalAlloc for Allocator<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count_allocation();
        let slot = scope::current_origin();
        if slot == 0 {
            // SAFETY: forwarded unchanged.
            return unsafe { self.inner.alloc(layout) };
        }
        unsafe { self.allocate(layout, slot, false) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count_allocation();
        let slot = scope::current_origin();
        if slot == 0 {
            // SAFETY: forwarded unchanged.
            return unsafe { self.inner.alloc_zeroed(layout) };
        }
        unsafe { self.allocate(layout, slot, true) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        #[cfg(all(feature = "jemalloc", unix, target_pointer_width = "64"))]
        if supports_placement::<A>() {
            let slot = arena::origin_of(pointer.addr());
            if slot != 0 {
                // SAFETY: a live block of that origin, with its own layout.
                unsafe { arena::dealloc(slot, pointer, layout) };
                account::release_block(slot, layout.size());
                return;
            }
        }
        let slot = self.slim.remove(pointer.addr());
        // SAFETY: the caller passes a live block and the layout it was
        // allocated with.
        unsafe { self.inner.dealloc(pointer, layout) };
        if let Some(slot) = slot {
            account::release_block(slot, layout.size());
        }
    }

    unsafe fn realloc(&self, pointer: *mut u8, old: Layout, new_size: usize) -> *mut u8 {
        count_allocation();
        let Ok(new) = Layout::from_size_align(new_size, old.align()) else {
            return std::ptr::null_mut();
        };
        // A tracked block stays charged to the origin that allocated it,
        // whatever scope is active now. A host block stays a host block, even
        // if resized inside a scope.
        #[cfg(all(feature = "jemalloc", unix, target_pointer_width = "64"))]
        if supports_placement::<A>() {
            let slot = arena::origin_of(pointer.addr());
            if slot != 0 {
                // SAFETY: a live block of that origin with `old`'s layout and
                // a nonzero size that keeps the alignment valid.
                return unsafe { arena::realloc(slot, pointer, old, new) };
            }
        }
        // SAFETY (both calls): the caller passes a live block, its layout, and
        // a nonzero size that keeps the alignment valid.
        let tracked = self.slim.resize(pointer.addr(), || unsafe {
            self.inner.realloc(pointer, old, new.size())
        });
        match tracked {
            Some((slot, resized)) => {
                if !resized.is_null() {
                    if new.size() > old.size() {
                        account::charge(slot, new.size() - old.size());
                    } else {
                        account::release(slot, old.size() - new.size());
                    }
                }
                resized
            }
            None => unsafe { self.inner.realloc(pointer, old, new.size()) },
        }
    }
}

/// The allocator that [`OriginAllocator`] handles charge directly. Type-erased
/// so a single process-wide slot can hold any `Allocator<A>`.
trait DirectProvider: Sync {
    /// Identifies the instance, for confirming it is the one installed.
    fn identity(&self) -> usize;
    #[cfg(all(feature = "jemalloc", unix, target_pointer_width = "64"))]
    fn supports_placement(&self) -> bool;
    fn allocate_direct(
        &self,
        layout: Layout,
        slot: u16,
        zeroed: bool,
    ) -> Result<NonNull<[u8]>, AllocError>;
    unsafe fn deallocate_direct(&self, pointer: NonNull<u8>, layout: Layout, slot: u16);
    unsafe fn resize_direct(
        &self,
        pointer: NonNull<u8>,
        old: Layout,
        new: Layout,
        slot: u16,
    ) -> Result<NonNull<[u8]>, AllocError>;
}

impl<A: GlobalAlloc + Sync + 'static> DirectProvider for Allocator<A> {
    fn identity(&self) -> usize {
        std::ptr::from_ref(self).addr()
    }

    #[cfg(all(feature = "jemalloc", unix, target_pointer_width = "64"))]
    fn supports_placement(&self) -> bool {
        supports_placement::<A>()
    }

    fn allocate_direct(
        &self,
        layout: Layout,
        slot: u16,
        zeroed: bool,
    ) -> Result<NonNull<[u8]>, AllocError> {
        if layout.size() == 0 {
            let dangling = NonNull::new(std::ptr::without_provenance_mut(layout.align()))
                .expect("Layout alignment is nonzero");
            return Ok(NonNull::slice_from_raw_parts(dangling, 0));
        }
        count_allocation();
        #[cfg(all(feature = "jemalloc", unix, target_pointer_width = "64"))]
        if slot != 0 && supports_placement::<A>() {
            // SAFETY: the layout has a nonzero size.
            if let arena::Placed::Block(block) = unsafe { arena::alloc(slot, layout, zeroed) } {
                let pointer = NonNull::new(block).ok_or(AllocError)?;
                account::charge(slot, layout.size());
                return Ok(NonNull::slice_from_raw_parts(pointer, layout.size()));
            }
        }
        let block = self.host_direct(layout, zeroed)?;
        if slot != 0 {
            account::charge(slot, layout.size());
        }
        Ok(block)
    }

    unsafe fn deallocate_direct(&self, pointer: NonNull<u8>, layout: Layout, slot: u16) {
        if layout.size() == 0 {
            return;
        }
        #[cfg(all(feature = "jemalloc", unix, target_pointer_width = "64"))]
        if slot != 0
            && supports_placement::<A>()
            && arena::origin_of(pointer.as_ptr().addr()) == slot
        {
            // SAFETY: the handle that allocated this block passes it back with
            // the layout it was allocated with.
            unsafe { arena::dealloc(slot, pointer.as_ptr(), layout) };
            account::release(slot, layout.size());
            return;
        }
        // SAFETY: the handle that allocated this block passes it back with
        // the layout it was allocated with.
        unsafe { self.inner.dealloc(pointer.as_ptr(), layout) };
        if slot != 0 {
            account::release(slot, layout.size());
        }
    }

    // The caller guarantees both sizes are nonzero and the alignment is
    // unchanged, which is what `GlobalAlloc::realloc` requires.
    unsafe fn resize_direct(
        &self,
        pointer: NonNull<u8>,
        old: Layout,
        new: Layout,
        slot: u16,
    ) -> Result<NonNull<[u8]>, AllocError> {
        count_allocation();
        #[cfg(all(feature = "jemalloc", unix, target_pointer_width = "64"))]
        if slot != 0
            && supports_placement::<A>()
            && arena::origin_of(pointer.as_ptr().addr()) == slot
        {
            // SAFETY: a live block of this arena with `old`'s layout.
            let resized = unsafe { arena::realloc(slot, pointer.as_ptr(), old, new) };
            let resized = NonNull::new(resized).ok_or(AllocError)?;
            return Ok(NonNull::slice_from_raw_parts(resized, new.size()));
        }
        // SAFETY: a live block from this backend, its layout, and a nonzero
        // new size with the same alignment. On null the original is intact.
        let raw = unsafe { self.inner.realloc(pointer.as_ptr(), old, new.size()) };
        let resized = NonNull::new(raw).ok_or(AllocError)?;
        if slot != 0 {
            if new.size() > old.size() {
                account::charge(slot, new.size() - old.size());
            } else {
                account::release(slot, old.size() - new.size());
            }
        }
        Ok(NonNull::slice_from_raw_parts(resized, new.size()))
    }
}

impl<A: GlobalAlloc> Allocator<A> {
    fn host_direct(&self, layout: Layout, zeroed: bool) -> Result<NonNull<[u8]>, AllocError> {
        // SAFETY: the layout has a nonzero size.
        let raw = unsafe {
            if zeroed {
                self.inner.alloc_zeroed(layout)
            } else {
                self.inner.alloc(layout)
            }
        };
        let pointer = NonNull::new(raw).ok_or(AllocError)?;
        Ok(NonNull::slice_from_raw_parts(pointer, layout.size()))
    }
}

// Set once, by `observe_global`, to the allocator confirmed as the installed
// global allocator.
static OBSERVED: OnceLock<&'static dyn DirectProvider> = OnceLock::new();

/// Whether [`Allocator::observe_global`] has confirmed that a `dreamvm_alloc::Allocator`
/// is installed as the process-wide `#[global_allocator]`.
#[inline]
#[must_use]
pub fn is_global_observed() -> bool {
    OBSERVED.get().is_some()
}

impl<A: GlobalAlloc + Sync + 'static> Allocator<A> {
    /// Confirms that this instance is the installed global allocator, and
    /// from then on lets [`OriginAllocator`] handles charge through it
    /// directly.
    ///
    /// It allocates a probe block inside a fresh account and checks that this
    /// instance charged and released exactly that block, attributed to the
    /// probe's origin. Call it on the `static` you installed with
    /// `#[global_allocator]`, before creating a VM. Calling it again on the
    /// same instance succeeds again.
    ///
    /// # Errors
    ///
    /// [`AccountingError::GlobalObservationUnavailable`](crate::AccountingError::GlobalObservationUnavailable)
    /// if a different instance is confirmed, the probe origin is unavailable,
    /// or this instance did not observe the probe allocation.
    pub fn observe_global(&'static self) -> Result<GlobalObservation, crate::AccountingError> {
        let unavailable = crate::AccountingError::GlobalObservationUnavailable;
        if let Some(confirmed) = OBSERVED.get() {
            return if confirmed.identity() == self.identity() {
                Ok(GlobalObservation::new())
            } else {
                Err(unavailable)
            };
        }
        let account = account::Account::try_new().map_err(|_| unavailable)?;
        // The calling thread can opt in to placement only after observation.
        // The probe therefore goes through the instance's own index.
        let observed = scope::with_account(&account, || {
            let probe = std::hint::black_box(Box::new(std::hint::black_box([0_u8; 257])));
            let address = std::hint::black_box(probe.as_ptr()).addr();
            let recorded =
                self.slim.slot_of(address) == Some(account.slot()) && account.live_bytes() == 257;
            drop(probe);
            recorded && account.live_bytes() == 0
        });
        if !observed {
            return Err(unavailable);
        }
        let confirmed = *OBSERVED.get_or_init(|| self);
        if confirmed.identity() != self.identity() {
            return Err(unavailable);
        }
        Ok(GlobalObservation::new())
    }
}

/// An allocator handle for allocator-aware containers, charging the origin
/// of an owned scope captured when it was created.
///
/// Containers keep the handle for the life of their buffer, so the buffer
/// stays charged to the same origin wherever and whenever it grows, shrinks,
/// or is freed. Do not move a buffer into a container that drops the handle
/// (for example a `std` `Vec` built from its raw parts); its charge would
/// never be released.
///
/// A handle created after [`Allocator::observe_global`] succeeds charges its
/// captured origin directly. It uses an origin arena when placement is
/// available and otherwise allocates directly through the backend. A handle
/// created before observation uses the global allocator for its whole life.
#[derive(Clone)]
pub struct OriginAllocator {
    direct: bool,
    account: Option<account::Account>,
    // Lets a test substitute a provider whose backend can be made to refuse.
    #[cfg(test)]
    test_provider: Option<&'static dyn DirectProvider>,
}

impl OriginAllocator {
    fn provider(&self) -> Option<&'static dyn DirectProvider> {
        #[cfg(test)]
        if let Some(provider) = self.test_provider {
            return Some(provider);
        }
        if self.direct {
            OBSERVED.get().copied()
        } else {
            None
        }
    }

    fn slot(&self) -> u16 {
        self.account.as_ref().map_or(0, account::Account::slot)
    }
}

/// Captures an owned account for the active origin, when available.
///
/// A raw slot supplies attribution to ordinary global allocations, but cannot
/// supply an owned account. If it overrides the owned scope, a captured
/// handle uses the observed backend without an origin charge. Before global
/// observation, the handle uses the ordinary global allocator at use time.
#[must_use]
pub fn capture_allocator() -> OriginAllocator {
    let direct = is_global_observed();
    OriginAllocator {
        direct,
        account: if direct {
            scope::current_account()
        } else {
            None
        },
        #[cfg(test)]
        test_provider: None,
    }
}

impl OriginAllocator {
    /// The provider, when this resize can stay in the backend: both sizes
    /// nonzero and the alignment unchanged.
    fn resize_provider(&self, old: Layout, new: Layout) -> Option<&'static dyn DirectProvider> {
        self.provider()
            .filter(|_| old.size() != 0 && new.size() != 0 && old.align() == new.align())
    }

    /// Resizes by allocating a new block, copying, and freeing the old one.
    /// A refused allocation leaves the old block intact.
    unsafe fn move_to(
        &self,
        pointer: NonNull<u8>,
        old: Layout,
        new: Layout,
        zeroed: bool,
    ) -> Result<NonNull<[u8]>, AllocError> {
        let block = if zeroed {
            self.allocate_zeroed(new)?
        } else {
            self.allocate(new)?
        };
        // SAFETY: both blocks are live and distinct, and each holds at least
        // the smaller size. The old block came from this handle.
        unsafe {
            std::ptr::copy_nonoverlapping(
                pointer.as_ptr(),
                block.cast::<u8>().as_ptr(),
                old.size().min(new.size()),
            );
            self.deallocate(pointer, old);
        }
        Ok(block)
    }
}

// SAFETY: clones share the same provider choice and account, so any clone may
// free a block another clone allocated. Each block is exactly the requested
// size. A resize either keeps the block in the backend through `realloc` or
// moves it through `move_to`; both leave the old block intact when refused.
unsafe impl ApiAllocator for OriginAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        match self.provider() {
            Some(provider) => provider.allocate_direct(layout, self.slot(), false),
            None => Global.allocate(layout),
        }
    }

    fn allocate_zeroed(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        match self.provider() {
            Some(provider) => provider.allocate_direct(layout, self.slot(), true),
            None => Global.allocate_zeroed(layout),
        }
    }

    unsafe fn deallocate(&self, pointer: NonNull<u8>, layout: Layout) {
        // SAFETY: the caller returns a block this handle (or a clone)
        // allocated, with the layout it was allocated with.
        unsafe {
            match self.provider() {
                Some(provider) => provider.deallocate_direct(pointer, layout, self.slot()),
                None => Global.deallocate(pointer, layout),
            }
        }
    }

    unsafe fn grow(
        &self,
        pointer: NonNull<u8>,
        old: Layout,
        new: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        // SAFETY: the caller's block and layouts, forwarded unchanged.
        unsafe {
            match (self.resize_provider(old, new), self.provider()) {
                (Some(provider), _) => provider.resize_direct(pointer, old, new, self.slot()),
                (None, Some(_)) => self.move_to(pointer, old, new, false),
                (None, None) => Global.grow(pointer, old, new),
            }
        }
    }

    unsafe fn grow_zeroed(
        &self,
        pointer: NonNull<u8>,
        old: Layout,
        new: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        // SAFETY: the caller's block and layouts, forwarded unchanged. The
        // zeroed tail lies inside the resized block.
        unsafe {
            match (self.resize_provider(old, new), self.provider()) {
                (Some(provider), _) => {
                    let block = provider.resize_direct(pointer, old, new, self.slot())?;
                    block
                        .cast::<u8>()
                        .as_ptr()
                        .add(old.size())
                        .write_bytes(0, new.size() - old.size());
                    Ok(block)
                }
                (None, Some(_)) => self.move_to(pointer, old, new, true),
                (None, None) => Global.grow_zeroed(pointer, old, new),
            }
        }
    }

    unsafe fn shrink(
        &self,
        pointer: NonNull<u8>,
        old: Layout,
        new: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        // SAFETY: the caller's block and layouts, forwarded unchanged.
        unsafe {
            match (self.resize_provider(old, new), self.provider()) {
                (Some(provider), _) => provider.resize_direct(pointer, old, new, self.slot()),
                (None, Some(_)) => self.move_to(pointer, old, new, false),
                (None, None) => Global.shrink(pointer, old, new),
            }
        }
    }
}

#[cfg(all(test, feature = "jemalloc", unix, target_pointer_width = "64"))]
mod arena_tests;
#[cfg(test)]
mod tests;
