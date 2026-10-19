//! The observing global allocator and the allocator handle.
//!
//! This is the crate's only `unsafe` code. Its rules:
//!
//! - Every pointer and layout passes to and from the backend unchanged. No
//!   header is added; the caller's block is never read or written except to
//!   copy it during a resize.
//! - A block's origin is found where the block lives, never by trusting a
//!   pointer it did not come from: the jemalloc backend reads the chunk the
//!   block sits in ([`arena`]), any other backend reads the slim index. Index
//!   entries are removed before the block is freed, so another thread cannot
//!   be handed the same address and find a stale entry.
//! - A refused allocation frees only the new block it just obtained. A resize
//!   the backend refuses leaves the original block, its bytes, and its charge
//!   untouched.
//! - Nothing here allocates through the allocator it implements, and no
//!   callback it hands to jemalloc unwinds.

#[cfg(feature = "jemalloc")]
mod arena;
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
/// How a block's origin is found depends on the backend, chosen by its type:
/// with the `jemalloc` feature, `Allocator<tikv_jemallocator::Jemalloc>` gives
/// each origin its own arena and reads the origin from where a block lives,
/// touching no shared state per allocation; every other backend records tracked
/// blocks in a slim sharded index. Both are exact.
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

/// Whether this instantiation places origins in jemalloc arenas. A constant
/// after monomorphization.
#[inline(always)]
fn places_in_arenas<A: 'static>() -> bool {
    #[cfg(feature = "jemalloc")]
    {
        std::any::TypeId::of::<A>() == std::any::TypeId::of::<tikv_jemallocator::Jemalloc>()
            && arena::ready()
    }
    #[cfg(not(feature = "jemalloc"))]
    {
        // Every backend is exact through the slim index; only the jemalloc
        // backend has arenas to read.
        let _ = std::marker::PhantomData::<A>;
        false
    }
}

#[cfg(feature = "count-allocations")]
thread_local! { static ALLOCATIONS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) }; }

/// The allocations (including reallocations) the calling thread has made
/// through [`Allocator`] since it started. Feature `count-allocations`.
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

/// Gives a freshly leased origin whatever placement the backend needs. Only
/// the jemalloc provider has any; `false` means the process cannot hold
/// another origin.
pub(crate) fn prepare_origin(slot: u16) -> bool {
    #[cfg(feature = "jemalloc")]
    {
        arena::prepare(slot)
    }
    #[cfg(not(feature = "jemalloc"))]
    {
        let _ = slot;
        true
    }
}

/// Gives the calling thread explicit thread caches for the origins it
/// allocates in. Call it from scheduler and dirty-scheduler threads only:
/// every other thread uses a cacheless path that is exact but slower, and
/// keeps the number of explicit caches bounded by the scheduler set. Without
/// the `jemalloc` feature, or with another backend, it does nothing. The
/// caches are destroyed when the thread exits.
pub fn use_thread_caches() {
    #[cfg(feature = "jemalloc")]
    arena::use_thread_caches();
}

/// Returns the calling thread's cached blocks to their arenas. A scheduler
/// calls it as it parks; with nothing cached, or without the `jemalloc`
/// provider, it does nothing.
pub fn flush_thread_caches() {
    #[cfg(feature = "jemalloc")]
    arena::flush_thread_caches();
}

impl<A: GlobalAlloc + 'static> Allocator<A> {
    /// The slot's block, or `None` when it must be a host block instead.
    unsafe fn allocate(&self, layout: Layout, slot: u16, zeroed: bool) -> *mut u8 {
        #[cfg(feature = "jemalloc")]
        if places_in_arenas::<A>() {
            // SAFETY: the caller supplies a valid layout with a nonzero size.
            return match unsafe { arena::alloc(slot, layout, zeroed) } {
                Ok(block) => block,
                // No arena for this slot: an untracked host block.
                // SAFETY: as above.
                Err(()) => unsafe { self.host_allocate(layout, zeroed) },
            };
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
        account::charge(slot, layout.size());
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
        #[cfg(feature = "jemalloc")]
        if places_in_arenas::<A>() {
            let slot = arena::origin_of(pointer.addr());
            if slot != 0 {
                // SAFETY: a live block of that origin, with its own layout.
                unsafe { arena::dealloc(slot, pointer, layout) };
                return;
            }
            // SAFETY: a host block, forwarded unchanged.
            unsafe { self.inner.dealloc(pointer, layout) };
            return;
        }
        let slot = self.slim.remove(pointer.addr());
        // SAFETY: the caller passes a live block and the layout it was
        // allocated with.
        unsafe { self.inner.dealloc(pointer, layout) };
        if let Some(slot) = slot {
            account::release(slot, layout.size());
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
        #[cfg(feature = "jemalloc")]
        if places_in_arenas::<A>() {
            let slot = arena::origin_of(pointer.addr());
            return if slot != 0 {
                // SAFETY: a live block of that origin with `old`'s layout and
                // a nonzero size that keeps the alignment valid.
                unsafe { arena::realloc(slot, pointer, old, new.size()) }
            } else {
                // SAFETY: a host block, forwarded unchanged.
                unsafe { self.inner.realloc(pointer, old, new.size()) }
            };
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
        #[cfg(feature = "jemalloc")]
        if slot != 0 && places_in_arenas::<A>() {
            // SAFETY: the layout has a nonzero size.
            if let Ok(block) = unsafe { arena::alloc(slot, layout, zeroed) } {
                let pointer = NonNull::new(block).ok_or(AllocError)?;
                return Ok(NonNull::slice_from_raw_parts(pointer, layout.size()));
            }
            // No arena for the slot: an uncharged host block, like a handle
            // that was never confirmed. It is freed the same way.
            return self.host_direct(layout, zeroed);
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
        #[cfg(feature = "jemalloc")]
        if slot != 0 && places_in_arenas::<A>() && arena::origin_of(pointer.as_ptr().addr()) == slot
        {
            // SAFETY: the handle that allocated this block passes it back with
            // the layout it was allocated with.
            unsafe { arena::dealloc(slot, pointer.as_ptr(), layout) };
            return;
        }
        #[cfg(feature = "jemalloc")]
        if slot != 0 && places_in_arenas::<A>() {
            // An uncharged host block from a slot that had no arena.
            // SAFETY: as above.
            unsafe { self.inner.dealloc(pointer.as_ptr(), layout) };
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
        #[cfg(feature = "jemalloc")]
        if slot != 0 && places_in_arenas::<A>() {
            let resized = if arena::origin_of(pointer.as_ptr().addr()) == slot {
                // SAFETY: a live block of this arena with `old`'s layout.
                unsafe { arena::realloc(slot, pointer.as_ptr(), old, new.size()) }
            } else {
                // SAFETY: an uncharged host block, resized in the backend.
                unsafe { self.inner.realloc(pointer.as_ptr(), old, new.size()) }
            };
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
    /// if this instance did not see the probe allocation (it is not the
    /// installed global allocator), or if a different instance was already
    /// confirmed.
    pub fn observe_global(&'static self) -> Result<GlobalObservation, crate::AccountingError> {
        let unavailable = crate::AccountingError::GlobalObservationUnavailable;
        // Set up before the probe's origin is leased, so a jemalloc provider
        // gives that origin its arena.
        let _ = places_in_arenas::<A>();
        let account = account::Account::try_new().map_err(|_| unavailable)?;
        let observed = scope::with_account(&account, || {
            let probe = std::hint::black_box(Box::new(std::hint::black_box([0_u8; 257])));
            let address = std::hint::black_box(probe.as_ptr()).addr();
            let recorded = self.attributes(address, account.slot()) && account.live_bytes() == 257;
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

    /// Whether `address` is attributed to `slot` by this provider.
    fn attributes(&self, address: usize, slot: u16) -> bool {
        #[cfg(feature = "jemalloc")]
        if places_in_arenas::<A>() {
            return arena::origin_of(address) == slot;
        }
        self.slim.slot_of(address) == Some(slot)
    }
}

/// An allocator handle for allocator-aware containers, charging the origin
/// that was in scope when it was created.
///
/// Containers keep the handle for the life of their buffer, so the buffer
/// stays charged to the same origin wherever and whenever it grows, shrinks,
/// or is freed. Do not move a buffer into a container that drops the handle
/// (for example a `std` `Vec` built from its raw parts); its charge would
/// never be released.
///
/// A handle created after [`Allocator::observe_global`] succeeds charges its
/// origin directly (with the jemalloc provider, allocating in the origin's
/// arena), without an index entry. A handle created before then allocates
/// through the ordinary global allocator for its whole life.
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

/// Creates a handle that charges the current scope's origin.
#[must_use]
pub fn capture_allocator() -> OriginAllocator {
    OriginAllocator {
        direct: OBSERVED.get().is_some(),
        account: scope::current_account(),
        #[cfg(test)]
        test_provider: None,
    }
}

impl OriginAllocator {
    /// The provider, when this resize can stay in the backend: both sizes
    /// nonzero and the alignment unchanged.
    fn in_place(&self, old: Layout, new: Layout) -> Option<&'static dyn DirectProvider> {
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
            match (self.in_place(old, new), self.provider()) {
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
            match (self.in_place(old, new), self.provider()) {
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
            match (self.in_place(old, new), self.provider()) {
                (Some(provider), _) => provider.resize_direct(pointer, old, new, self.slot()),
                (None, Some(_)) => self.move_to(pointer, old, new, false),
                (None, None) => Global.shrink(pointer, old, new),
            }
        }
    }
}

#[cfg(all(test, feature = "jemalloc"))]
mod arena_tests;
#[cfg(test)]
mod tests;
