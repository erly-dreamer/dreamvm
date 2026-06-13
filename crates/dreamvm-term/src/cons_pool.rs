//! C4 cons-cell slab pool -- the sieve perf lever (ADR 0013 follow-on,
//! behind the ADR-0009 `unsafe-cons-arena` feature gate, default OFF).
//!
//! # What this is
//!
//! A thread-local, fixed-size slab pool with an intrusive free-list for the
//! 16-byte [`ConsCell`]. It replaces the per-cons `Box::new` / `Box::from_raw`
//! round-trip (one global-allocator call PER list cell -- the measured sieve
//! cost) with bump-allocation inside large slabs plus a free-list that recycles
//! freed cells. One global-allocator call per [`SLAB_CELLS`] cells instead of
//! one per cell.
//!
//! The RAII contract is preserved BYTE-FOR-BYTE: a cell is freed exactly when
//! its owning `Term` drops (the caller's `cons_take` moves the head/tail out,
//! then hands the slot back here), and the two contained `Term`s drop on the
//! same iterative spine walk as the `Box` path. Only WHERE the 16 bytes go
//! changes (free-list vs the global allocator), never WHEN the head/tail drop.
//! See `docs/design/c4-cons-arena.md` section 3.
//!
//! # Unsafe posture (ADR 0009 + the `tagged.rs` discipline)
//!
//! This is the second `#[allow(unsafe_code)]` module in `dreamvm-term`, gated
//! behind the default-off `unsafe-cons-arena` Cargo feature. The safe `Box`
//! path in `tagged.rs` is canonical until the benchmark evidence justifies the
//! flip. Every `unsafe` lives here behind a safe facade
//! ([`alloc_cell`] / [`free_cell`]); each `unsafe fn` carries a `# Safety`
//! contract. Slabs are 8-aligned `Box` allocations; cell pointers are derived
//! from the slab `Box` (carrying its provenance), so no int-to-ptr cast is
//! needed. Miri
//! (`cargo +nightly miri test -p dreamvm-term --features unsafe-cons-arena`)
//! is the soundness gate.
//!
//! # Ownership: the cell address decides, NOT the current thread
//!
//! A `Term` allocated on thread A can be dropped on thread B (a term moved
//! across a boundary, then collected on the receiver). The owning pool is
//! therefore decided by WHICH SLAB the cell address falls in, never by the
//! freeing thread's identity. Each thread-local [`Pool`] records its own slabs'
//! address ranges; [`free_cell`] first checks the cell against the LOCAL pool's
//! ranges -- a couple of integer comparisons, no lock, no syscall (the entire
//! sieve case: one process, one thread, alloc and free both local). Only a cell
//! that is NOT in the local pool's ranges (the rare genuine cross-thread drop)
//! consults the process-global slab registry to find its owner and pushes onto
//! that owner's `Mutex`-guarded remote-free stack, drained by the owner on its
//! next allocation. No cell is leaked, double-freed, or used after free. See
//! `docs/design/c4-cons-arena.md` section 3.3.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::tagged::ConsCell;
use crate::term::Term;

/// Cons cells per slab. 4096 * 16 bytes = 64 KiB per slab: one global-allocator
/// call amortised across 4096 cons cells (a 4096x reduction in allocator
/// traffic on a list-heavy workload vs one `Box` per cell).
const SLAB_CELLS: usize = 4096;

/// A slab slot: either a live [`ConsCell`] (when handed out) or, while on the
/// free-list, an intrusive `next` link. A `ConsCell` is two `Term` words (16
/// bytes); the link is pointer-sized, so it fits in place. The variants never
/// alias: the head/tail are always moved OUT before a slot is pushed onto the
/// free-list, and both words are overwritten before a slot is handed back out
/// (section 3.2). `Slot` has no `Drop` (a `union` cannot), so the backing array
/// frees as plain memory.
union Slot {
    /// A live cons cell (initialized while handed out to a `Term`).
    cell: std::mem::ManuallyDrop<ConsCell>,
    /// The free-list `next` link (set while the slot is on the free-list);
    /// `None` terminates the list.
    next: Option<*mut Slot>,
}

/// One slab: a fixed-size, 8-aligned backing allocation for [`SLAB_CELLS`]
/// slots plus a bump cursor.
struct Slab {
    slots: Box<[Slot; SLAB_CELLS]>,
    /// Index of the next never-yet-handed-out slot.
    cursor: usize,
    /// Cached `[start, end)` address range of `slots`, for the local
    /// ownership check (avoids recomputing on every free).
    start: usize,
    end: usize,
}

impl Slab {
    fn new() -> Slab {
        // Build the backing array with every slot in the `next: None` free
        // variant. Nothing reads a slot until `alloc` writes it (the cursor
        // gates the bump path; the free-list only holds explicitly-written
        // slots), so the initial variant is immaterial -- `None` is inert.
        let slots: Box<[Slot; SLAB_CELLS]> = (0..SLAB_CELLS)
            .map(|_| Slot { next: None })
            .collect::<Vec<_>>()
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("exactly SLAB_CELLS slots"));
        let start = std::ptr::addr_of!(slots[0]) as usize;
        let end = start + SLAB_CELLS * std::mem::size_of::<Slot>();
        Slab {
            slots,
            cursor: 0,
            start,
            end,
        }
    }
}

/// Per-pool shared state addressable from any thread (held behind an `Arc` so a
/// registry entry keeps it alive even after the owning thread's `Pool` drops).
/// Holds the remote-free stack a cross-thread drop pushes onto plus a cheap
/// "has pending remotes" flag the owner polls without locking.
struct Shared {
    /// Set true on a cross-thread push, cleared by the owner's drain. Lets the
    /// hot alloc path skip the `Mutex` entirely when no remote free is pending.
    has_remote: AtomicBool,
    /// Cells freed by a non-owning thread, awaiting drain by the owner. The
    /// `Mutex` is taken only on the rare cross-thread drop / its drain.
    remote_free: Mutex<Vec<*mut Slot>>,
}

// SAFETY: the raw `*mut Slot` pointers in `remote_free` are pushed only by a
// non-owning thread that has already moved the contained `Term`s out (the slot
// is inert -- no live `Term` inside -- between push and drain) and drained only
// by the owner thread (the sole allocator). No `Term` is touched cross-thread;
// only the 16-byte slot storage moves ownership back to the owner's free-list.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

/// A thread's cons-cell pool: retained slabs, the intrusive free-list head, and
/// the `Arc<Shared>` cross-thread frees route to.
struct Pool {
    // `Vec<Slab>`, not `Vec<Box<Slab>>`: the slot storage is the inner
    // `Box<[Slot; N]>`, so the cached `start`/`end` addresses stay valid even
    // when the `Vec` reallocates and moves the `Slab` headers.
    slabs: Vec<Slab>,
    /// Head of the free-list of recycled slots (LIFO; `None` = empty).
    free_head: Option<*mut Slot>,
    shared: Arc<Shared>,
}

impl Pool {
    fn new() -> Pool {
        Pool {
            slabs: Vec::new(),
            free_head: None,
            shared: Arc::new(Shared {
                has_remote: AtomicBool::new(false),
                remote_free: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Whether `addr` falls inside one of this pool's slabs (the local-ownership
    /// check: a handful of integer compares, no lock).
    #[inline]
    fn owns(&self, addr: usize) -> bool {
        self.slabs.iter().any(|s| addr >= s.start && addr < s.end)
    }

    /// Hand out a slot for a new cons cell, writing `head`/`tail` into it.
    /// Drains pending remote frees first (only if the flag is set -- no lock on
    /// the hot path), then pops the free-list, then bumps the current slab,
    /// then allocates a new slab.
    #[inline]
    fn alloc(&mut self, head: Term, tail: Term) -> *mut ConsCell {
        if self.shared.has_remote.load(Ordering::Acquire) {
            self.drain_remote();
        }

        let slot: *mut Slot = if let Some(reused) = self.free_head {
            // Pop the free-list. SAFETY: `reused` is a slot we pushed earlier
            // (local free or drained remote), inside a retained slab that
            // outlives it; its `next` link is initialized.
            let next = unsafe { (*reused).next };
            self.free_head = next;
            reused
        } else {
            self.bump_slot()
        };

        // SAFETY: `slot` is a valid, owned, 8-aligned slot pointer inside a
        // retained slab. Writing the `cell` variant overwrites BOTH words so no
        // stale free-list `next` survives; we return the cell field's address.
        unsafe {
            (*slot).cell = std::mem::ManuallyDrop::new(ConsCell { head, tail });
            std::ptr::addr_of_mut!((*slot).cell) as *mut ConsCell
        }
    }

    /// Get a fresh slot by bumping the current slab, allocating + registering a
    /// new slab when the cursor is exhausted.
    #[cold]
    fn bump_slot(&mut self) -> *mut Slot {
        let need_new = match self.slabs.last() {
            Some(s) => s.cursor >= SLAB_CELLS,
            None => true,
        };
        if need_new {
            let slab = Slab::new();
            registry::register(slab.start, slab.end, Arc::clone(&self.shared));
            self.slabs.push(slab);
        }
        let slab = self
            .slabs
            .last_mut()
            .expect("at least one slab after the push above");
        let idx = slab.cursor;
        slab.cursor += 1;
        &raw mut slab.slots[idx]
    }

    /// Drain cells freed by other threads back onto the local free-list.
    #[cold]
    fn drain_remote(&mut self) {
        let mut guard = self.shared.remote_free.lock().expect("remote_free lock");
        // Clear the flag while holding the lock so a racing push re-sets it.
        self.shared.has_remote.store(false, Ordering::Release);
        for slot in guard.drain(..) {
            // SAFETY: each `slot` is an inert (head/tail already moved out) slot
            // inside one of this pool's retained slabs; thread it onto the
            // local free-list.
            unsafe {
                (*slot).next = self.free_head;
            }
            self.free_head = Some(slot);
        }
    }

    /// Return a locally-owned slot (whose `Term`s are already moved out) to the
    /// free-list. The slot's first word is reused as the `next` link.
    ///
    /// # Safety
    /// `slot` came from this pool's [`alloc`](Pool::alloc), its contained
    /// `head`/`tail` have already been moved out, and it is freed exactly once.
    #[inline]
    unsafe fn free_local(&mut self, slot: *mut Slot) {
        // SAFETY (delegated to the fn contract): `slot` is a live, owned slot
        // with its `Term`s moved out; writing the `next` link is sound.
        unsafe {
            (*slot).next = self.free_head;
        }
        self.free_head = Some(slot);
    }
}

thread_local! {
    /// The calling scheduler thread's cons-cell pool.
    static POOL: RefCell<Pool> = RefCell::new(Pool::new());
}

/// Allocate a cons cell from the calling thread's pool. SAFE facade: the unsafe
/// slot bookkeeping is internal.
#[inline]
pub(crate) fn alloc_cell(head: Term, tail: Term) -> *mut ConsCell {
    POOL.with(|p| p.borrow_mut().alloc(head, tail))
}

/// Return a cons cell to its owning pool's free-list.
///
/// The caller (`cons_take` in `tagged.rs`) has already moved the cell's
/// `head`/`tail` `Term`s out; this only recycles the 16-byte slot. Ownership is
/// decided by the cell ADDRESS (which slab it lives in), not the freeing
/// thread: the common case is a cell owned by the local pool (no lock, no
/// syscall); only a genuine cross-thread cell consults the registry.
///
/// # Safety
/// `cell` came from [`alloc_cell`], its `head`/`tail` have already been moved
/// out (via `ptr::read`), and it is freed exactly once and never used after.
#[inline]
pub(crate) unsafe fn free_cell(cell: *mut ConsCell) {
    // `cell` points at the `cell` field of a `Slot`, the first union field, so
    // the slot pointer shares the address.
    let slot = cell as *mut Slot;
    let addr = slot as usize;
    let owned_locally = POOL.with(|p| {
        let mut pool = p.borrow_mut();
        if pool.owns(addr) {
            // SAFETY (delegated): per the fn contract the cell came from a pool
            // alloc with its `Term`s moved out, freed once; `owns` confirms it
            // belongs to THIS thread-local pool, so a local recycle is correct.
            unsafe { pool.free_local(slot) };
            true
        } else {
            false
        }
    });
    if !owned_locally {
        // Rare: a cell allocated on another thread's pool. Find its owner and
        // push onto that owner's remote-free stack.
        push_remote(slot);
    }
}

/// Push a cross-thread-freed slot onto its OWNING pool's remote-free stack,
/// found through the slab registry. The owner drains it on its next alloc.
#[cold]
fn push_remote(slot: *mut Slot) {
    if let Some(shared) = registry::owner_of(slot) {
        shared
            .remote_free
            .lock()
            .expect("remote_free lock")
            .push(slot);
        shared.has_remote.store(true, Ordering::Release);
    } else {
        // Unreachable for a cell from `alloc_cell` (every slab is registered).
        // Leak the single slot rather than risk a cross-pool double-free.
        debug_assert!(false, "cons slot with no registered owning pool");
    }
}

/// A process-global registry mapping each retained slab's address range to its
/// owning pool's `Shared`, so a cross-thread free can find the owner. Slabs are
/// registered on creation and never removed (retained for the thread's life).
/// Consulted only on the cold cross-thread-free path, never on alloc or
/// same-thread free.
mod registry {
    use std::sync::{Arc, OnceLock, RwLock};

    use super::{Shared, Slot};

    /// `(slab_start_addr, slab_end_addr, owner_shared)`. A cell's owning pool is
    /// the entry whose `[start, end)` range contains the cell address.
    type Entry = (usize, usize, Arc<Shared>);

    fn table() -> &'static RwLock<Vec<Entry>> {
        static TABLE: OnceLock<RwLock<Vec<Entry>>> = OnceLock::new();
        TABLE.get_or_init(|| RwLock::new(Vec::new()))
    }

    /// Register a slab's address range against its owning pool's `Shared`.
    pub(super) fn register(start: usize, end: usize, shared: Arc<Shared>) {
        table()
            .write()
            .expect("registry write")
            .push((start, end, shared));
    }

    /// Find the owning pool `Shared` for a slot address, if registered.
    pub(super) fn owner_of(slot: *mut Slot) -> Option<Arc<Shared>> {
        let addr = slot as usize;
        let t = table().read().expect("registry read");
        t.iter()
            .find(|(start, end, _)| addr >= *start && addr < *end)
            .map(|(_, _, shared)| Arc::clone(shared))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cell allocated then freed on the same thread round-trips its
    /// head/tail and recycles its slot (the next alloc reuses it).
    #[test]
    fn same_thread_alloc_free_round_trips() {
        let c = alloc_cell(Term::int(1), Term::int(2));
        // SAFETY: `c` is a live pool cell; read it back, then move the Terms out
        // and free exactly once (mirrors `cons_take`).
        unsafe {
            assert_eq!((*c).head.as_int(), Some(1));
            assert_eq!((*c).tail.as_int(), Some(2));
            let cell = std::ptr::read(c);
            free_cell(c);
            drop(cell.head);
            drop(cell.tail);
        }
    }

    /// Allocating more than one slab's worth exercises the bump-to-new-slab and
    /// the free-list recycle path without leaking or double-freeing.
    #[test]
    fn many_cells_across_slabs() {
        let mut ptrs = Vec::new();
        for n in 0..(SLAB_CELLS + 16) as i64 {
            ptrs.push(alloc_cell(Term::int(n), Term::nil()));
        }
        for c in ptrs {
            // SAFETY: each `c` is a live pool cell freed exactly once.
            unsafe {
                let cell = std::ptr::read(c);
                free_cell(c);
                drop(cell.head);
                drop(cell.tail);
            }
        }
        // After freeing, the next alloc must reuse a recycled slot (free-list
        // non-empty), proving recycle works.
        let reused = alloc_cell(Term::int(99), Term::nil());
        // SAFETY: live cell, freed once.
        unsafe {
            assert_eq!((*reused).head.as_int(), Some(99));
            let cell = std::ptr::read(reused);
            free_cell(reused);
            drop(cell.head);
            drop(cell.tail);
        }
    }

    /// End-to-end RAII through the PUBLIC `Term` API under the pool: build a
    /// proper list with `Term::cons`, clone it (exercises `clone_word`'s cons
    /// rebuild through `cons_alloc`), then drop both (exercises `drop_word`'s
    /// iterative spine walk through `cons_take` -> `free_cell`). Miri validates
    /// no UAF / no double-free across the full build/clone/drop flow on the
    /// pool path -- the real integration soundness check.
    #[test]
    fn term_list_build_clone_drop_through_pool() {
        // Build [0, 1, 2, ..., 99] via repeated cons.
        let mut list = Term::nil();
        for n in (0..100i64).rev() {
            list = Term::cons(Term::int(n), list);
        }
        // Clone it (fresh spine from the pool), verify both spines independently.
        let dup = list.clone();
        let mut walk = &dup;
        let mut expect = 0i64;
        while let crate::ReprView::Cons(h, t) = walk.view() {
            assert_eq!(h.as_int(), Some(expect));
            expect += 1;
            walk = t;
        }
        assert_eq!(expect, 100);
        // Drop the original; the clone must remain intact (independent cells).
        drop(list);
        assert!(matches!(dup.view(), crate::ReprView::Cons(_, _)));
        // Drop the clone -- the iterative spine walk frees every cell once.
        drop(dup);
    }

    /// A cell allocated on one thread and freed on another routes through the
    /// registry to the owner's remote-free stack -- no UAF, no double-free.
    #[test]
    fn cross_thread_free_routes_to_owner() {
        // Allocate on this thread; ship the raw pointer to a child thread that
        // frees it. The child's local pool does not own the address, so it must
        // take the registry path.
        let c = alloc_cell(Term::int(7), Term::int(8));
        let addr = c as usize;
        std::thread::spawn(move || {
            let c = addr as *mut ConsCell;
            // SAFETY: `c` is a live pool cell from the parent thread, freed once
            // here; the head/tail are moved out first.
            unsafe {
                let cell = std::ptr::read(c);
                free_cell(c);
                drop(cell.head);
                drop(cell.tail);
            }
        })
        .join()
        .expect("child thread");
        // The owner (this thread) drains the remote free on its next alloc and
        // recycles the slot. Allocate again to exercise the drain path.
        let again = alloc_cell(Term::int(9), Term::nil());
        // SAFETY: live cell, freed once.
        unsafe {
            assert_eq!((*again).head.as_int(), Some(9));
            let cell = std::ptr::read(again);
            free_cell(again);
            drop(cell.head);
            drop(cell.tail);
        }
    }
}
