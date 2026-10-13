//! The observing global allocator and the allocator handle.
//!
//! This is the crate's only `unsafe` code. Its rules:
//!
//! - Every pointer and layout passes to and from the inner allocator
//!   unchanged. No header is added; the caller's block is never read or
//!   written except to copy it during a resize.
//! - Addresses are used only as index keys. No pointer is rebuilt from a key.
//! - A block's index entry is removed before the block is freed. Otherwise
//!   another thread could be handed the same address and find a stale entry.
//! - A refused allocation frees only the new block it just obtained. A resize
//!   the backend refuses leaves the original block, its bytes, and its charge
//!   untouched.

use crate::{
    account::Account,
    accounting::GlobalObservation,
    index::{Entry, Index},
    scope,
};
use allocator_api2::alloc::{AllocError, Allocator as ApiAllocator, Global};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    ptr::NonNull,
    sync::OnceLock,
};

/// A global allocator that charges scoped allocations to their account.
///
/// Install it with `#[global_allocator]`, wrapping the allocator that should
/// actually provide memory, then call [`observe_global`](Self::observe_global)
/// before creating a VM.
pub struct Allocator<A> {
    inner: A,
    index: Index,
}

impl<A> Allocator<A> {
    /// Wraps `inner`, which still provides and frees every block.
    pub const fn from_allocator(inner: A) -> Self {
        Self {
            inner,
            index: Index::new(),
        }
    }
}

impl Allocator<System> {
    /// Wraps the system allocator.
    pub const fn system() -> Self {
        Self::from_allocator(System)
    }
}

impl<A: GlobalAlloc> Allocator<A> {
    unsafe fn allocate(&self, layout: Layout, account: Option<Account>, zeroed: bool) -> *mut u8 {
        // SAFETY: the caller supplies a valid layout with a nonzero size.
        let pointer = unsafe {
            if zeroed {
                self.inner.alloc_zeroed(layout)
            } else {
                self.inner.alloc(layout)
            }
        };
        if pointer.is_null() {
            return pointer;
        }
        if let Some(account) = account
            && let Err(account) = self.index.admit(pointer.addr(), account, layout.size())
        {
            // SAFETY: the block was never handed out, so it is ours to free.
            unsafe { self.inner.dealloc(pointer, layout) };
            drop(account);
            return std::ptr::null_mut();
        }
        pointer
    }
}

// SAFETY: every method forwards the caller's pointer and layout to the inner
// allocator unchanged and returns the inner allocator's result.
unsafe impl<A: GlobalAlloc> GlobalAlloc for Allocator<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe { self.allocate(layout, scope::current_account(), false) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        unsafe { self.allocate(layout, scope::current_account(), true) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        let entry = self.index.remove(pointer.addr());
        // SAFETY: the caller passes a live block and the layout it was
        // allocated with.
        unsafe { self.inner.dealloc(pointer, layout) };
        if let Some(entry) = entry {
            entry.account.release(entry.bytes);
        }
    }

    unsafe fn realloc(&self, pointer: *mut u8, old: Layout, new_size: usize) -> *mut u8 {
        let Ok(new) = Layout::from_size_align(new_size, old.align()) else {
            return std::ptr::null_mut();
        };
        // Take the entry out before the backend resizes: once it moves the
        // block, the old address can be handed to another thread at once.
        let entry = self.index.remove(pointer.addr());
        // SAFETY: the caller passes a live block, its layout, and a nonzero
        // size that keeps the alignment valid.
        let resized = unsafe { self.inner.realloc(pointer, old, new.size()) };
        // A host block stays a host block, even if resized inside a scope. A
        // tracked block stays charged to the account that allocated it,
        // whatever scope is active now.
        if let Some(entry) = entry {
            if resized.is_null() {
                self.index.reinsert(pointer.addr(), entry);
            } else {
                if new.size() > old.size() {
                    entry.account.charge(new.size() - old.size());
                } else {
                    entry.account.release(old.size() - new.size());
                }
                let entry = Entry {
                    account: entry.account,
                    bytes: new.size(),
                };
                self.index.reinsert(resized.addr(), entry);
            }
        }
        resized
    }
}

/// The allocator that [`OriginAllocator`] handles charge directly. Type-erased
/// so a single process-wide slot can hold any `Allocator<A>`.
trait DirectProvider: Sync {
    fn index(&self) -> &Index;
    fn allocate_direct(
        &self,
        layout: Layout,
        account: Option<&Account>,
        zeroed: bool,
    ) -> Result<NonNull<[u8]>, AllocError>;
    unsafe fn deallocate_direct(
        &self,
        pointer: NonNull<u8>,
        layout: Layout,
        account: Option<&Account>,
    );
    unsafe fn resize_direct(
        &self,
        pointer: NonNull<u8>,
        old: Layout,
        new: Layout,
        account: Option<&Account>,
    ) -> Result<NonNull<[u8]>, AllocError>;
}

impl<A: GlobalAlloc + Sync + 'static> DirectProvider for Allocator<A> {
    fn index(&self) -> &Index {
        &self.index
    }

    fn allocate_direct(
        &self,
        layout: Layout,
        account: Option<&Account>,
        zeroed: bool,
    ) -> Result<NonNull<[u8]>, AllocError> {
        if layout.size() == 0 {
            let dangling = NonNull::new(std::ptr::without_provenance_mut(layout.align()))
                .expect("Layout alignment is nonzero");
            return Ok(NonNull::slice_from_raw_parts(dangling, 0));
        }
        // SAFETY: the layout has a nonzero size.
        let raw = unsafe {
            if zeroed {
                self.inner.alloc_zeroed(layout)
            } else {
                self.inner.alloc(layout)
            }
        };
        let pointer = NonNull::new(raw).ok_or(AllocError)?;
        if let Some(account) = account {
            account.charge(layout.size());
        }
        Ok(NonNull::slice_from_raw_parts(pointer, layout.size()))
    }

    unsafe fn deallocate_direct(
        &self,
        pointer: NonNull<u8>,
        layout: Layout,
        account: Option<&Account>,
    ) {
        if layout.size() == 0 {
            return;
        }
        // SAFETY: the handle that allocated this block passes it back with
        // the layout it was allocated with.
        unsafe { self.inner.dealloc(pointer.as_ptr(), layout) };
        if let Some(account) = account {
            account.release(layout.size());
        }
    }

    // The caller guarantees both sizes are nonzero and the alignment is
    // unchanged, which is what `GlobalAlloc::realloc` requires.
    unsafe fn resize_direct(
        &self,
        pointer: NonNull<u8>,
        old: Layout,
        new: Layout,
        account: Option<&Account>,
    ) -> Result<NonNull<[u8]>, AllocError> {
        // SAFETY: a live block from this backend, its layout, and a nonzero
        // new size with the same alignment. On null the original is intact.
        let raw = unsafe { self.inner.realloc(pointer.as_ptr(), old, new.size()) };
        let resized = NonNull::new(raw).ok_or(AllocError)?;
        if let Some(account) = account {
            if new.size() > old.size() {
                account.charge(new.size() - old.size());
            } else {
                account.release(old.size() - new.size());
            }
        }
        Ok(NonNull::slice_from_raw_parts(resized, new.size()))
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
    /// instance recorded and released exactly that block. Call it on the
    /// `static` you installed with `#[global_allocator]`, before creating a
    /// VM. Calling it again on the same instance succeeds again.
    ///
    /// # Errors
    ///
    /// [`AccountingError::GlobalObservationUnavailable`](crate::AccountingError::GlobalObservationUnavailable)
    /// if this instance did not see the probe allocation (it is not the
    /// installed global allocator), or if a different instance was already
    /// confirmed.
    pub fn observe_global(&'static self) -> Result<GlobalObservation, crate::AccountingError> {
        let account = Account::new();
        let observed = scope::with_account(&account, || {
            let probe = std::hint::black_box(Box::new(std::hint::black_box([0_u8; 257])));
            let address = std::hint::black_box(probe.as_ptr()).addr();
            let recorded =
                self.index.observes(address, &account, 257) && account.live_bytes() == 257;
            drop(probe);
            recorded && account.live_bytes() == 0
        });
        if !observed {
            return Err(crate::AccountingError::GlobalObservationUnavailable);
        }
        let confirmed = *OBSERVED.get_or_init(|| self);
        if !std::ptr::eq(confirmed.index(), &self.index) {
            return Err(crate::AccountingError::GlobalObservationUnavailable);
        }
        Ok(GlobalObservation::new())
    }
}

/// An allocator handle for allocator-aware containers, charging the account
/// that was in scope when it was created.
///
/// Containers keep the handle for the life of their buffer, so the buffer
/// stays charged to the same account wherever and whenever it grows, shrinks,
/// or is freed. Do not move a buffer into a container that drops the handle
/// (for example a `std` `Vec` built from its raw parts); its charge would
/// never be released.
///
/// A handle created after [`Allocator::observe_global`] succeeds charges its
/// account directly, without an index entry. A handle created before then
/// allocates through the ordinary global allocator for its whole life.
#[derive(Clone)]
pub struct OriginAllocator {
    direct: bool,
    account: Option<Account>,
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
}

/// Creates a handle that charges the current scope's account.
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
            Some(provider) => provider.allocate_direct(layout, self.account.as_ref(), false),
            None => Global.allocate(layout),
        }
    }

    fn allocate_zeroed(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        match self.provider() {
            Some(provider) => provider.allocate_direct(layout, self.account.as_ref(), true),
            None => Global.allocate_zeroed(layout),
        }
    }

    unsafe fn deallocate(&self, pointer: NonNull<u8>, layout: Layout) {
        // SAFETY: the caller returns a block this handle (or a clone)
        // allocated, with the layout it was allocated with.
        unsafe {
            match self.provider() {
                Some(provider) => {
                    provider.deallocate_direct(pointer, layout, self.account.as_ref())
                }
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
                (Some(provider), _) => {
                    provider.resize_direct(pointer, old, new, self.account.as_ref())
                }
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
                    let block = provider.resize_direct(pointer, old, new, self.account.as_ref())?;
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
                (Some(provider), _) => {
                    provider.resize_direct(pointer, old, new, self.account.as_ref())
                }
                (None, Some(_)) => self.move_to(pointer, old, new, false),
                (None, None) => Global.shrink(pointer, old, new),
            }
        }
    }
}

#[cfg(test)]
mod tests;
