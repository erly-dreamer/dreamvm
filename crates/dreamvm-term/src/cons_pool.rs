//! C4 cons-cell slab pool -- the sieve perf lever (ADR 0013 follow-on, the
//! ADR-0009 perf gate). This is the DEFAULT cons path; the safe `Box` path in
//! `tagged.rs` is behind the `safe-cons-box` opt-out feature.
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
//! See `docs/design/term/c4-cons-arena.md` section 3.
//!
//! # Unsafe posture (ADR 0009 + the `tagged.rs` discipline)
//!
//! This is the second `#[allow(unsafe_code)]` module in `dreamvm-term`,
//! compiled by default (the `safe-cons-box` opt-out drops it). Every `unsafe`
//! lives here behind a safe facade ([`alloc_cell`] / [`free_cell`]); each
//! `unsafe fn` carries a `# Safety` contract. Slabs are 8-aligned `Box`
//! allocations; cell pointers are derived from the slab `Box` (carrying its
//! provenance), so no int-to-ptr cast is needed. Miri
//! (`cargo +nightly miri test -p dreamvm-term cons_pool`) is the soundness
//! gate.
//!
//! # Slab lifetime: the cell decides, NOT the allocating thread (C4 section 9)
//!
//! The first slice tied slab `Box` storage to the ALLOCATING THREAD's lifetime
//! (a `thread_local` `Pool` owning `Vec<Slab>`). That is unsound for DREAM's
//! actual ownership model: a cons cell reachable from a cross-thread-owned
//! structure -- a `ProcessTable` torn down on a different thread than the
//! `spawn_scoped` worker that allocated the cells -- OUTLIVES the allocating
//! thread's pool. When that thread's pool dropped, the slab storage was freed
//! out from under still-live cells, and the later cross-thread `free_cell` wrote
//! into freed memory (a UAF / double-free; `dets_probe` caught it).
//!
//! The fix decouples slab storage lifetime from thread lifetime. Each slab's
//! backing storage is an [`Arc<SlabStore>`] held by BOTH the owning thread's
//! [`Pool`] (the local fast path) AND the process-global slab [`registry`] (so
//! the storage survives the thread). A slab's storage is reclaimed (its registry
//! `Arc` dropped) only when BOTH its owning pool is gone AND its live-cell count
//! has reached zero -- so a cell outliving its allocating thread keeps its slab
//! alive until that cell is itself freed. No cell is ever freed into reclaimed
//! storage.
//!
//! The live-cell count is split to keep the HOT PATH atomic-free (it is the
//! sieve lever, ~2x; per-cons atomics erased most of that win in an earlier
//! draft). While the pool is alive its owning thread is the sole mutator, so the
//! count is a PLAIN `usize` on the pool-local [`Slab`] (`+1` per alloc, `-1` per
//! local free -- no atomic, no lock). The shared [`SlabStore::post_drop_live`]
//! atomic is written exactly ONCE, at [`Pool::drop`], which publishes each
//! slab's settled live count and flips `pool_alive`. Only the cold cross-thread
//! teardown path -- a cell freed after its allocating pool is gone -- touches the
//! atomic (decrement; reclaim at zero). A cross-thread free while the pool is
//! still alive routes to the owner's remote-free stack and the OWNER settles the
//! plain count when it drains. The alive/dead decision and the count publish both
//! happen under the owner's `remote_free` `Mutex`, so the freer and `Pool::drop`
//! never race on the transition.
//!
//! # Ownership: the cell address decides, NOT the current thread
//!
//! A `Term` allocated on thread A can be dropped on thread B. The owning pool is
//! decided by WHICH SLAB the cell address falls in, never by the freeing
//! thread's identity. Each thread-local [`Pool`] records its own slabs' address
//! ranges; [`free_cell`] first checks the cell against the LOCAL pool's ranges
//! -- a couple of integer comparisons, no lock, no syscall (the entire sieve
//! case: one process, one thread, alloc and free both local). Only a cell NOT in
//! the local pool's ranges (the rare genuine cross-thread drop) consults the
//! slab registry to find its owner and pushes onto that owner's `Mutex`-guarded
//! remote-free stack, drained by the owner on its next allocation -- or, when the
//! owning pool is already gone, decrements the slab's published `post_drop_live`
//! count and reclaims the slab storage once it hits zero. No cell is leaked,
//! double-freed, or used after free. See `docs/design/term/c4-cons-arena.md` sections
//! 3.3 and 9.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::tagged::ConsCell;
use crate::term::Term;

/// Cons cells per slab. 4096 * 16 bytes = 64 KiB per slab: one global-allocator
/// call amortised across 4096 cons cells (a 4096x reduction in allocator
/// traffic on a list-heavy workload vs one `Box` per cell).
const SLAB_CELLS: usize = 4096;

/// The free-list payload of a slot: the `next` link plus the index of the slab
/// this slot lives in. A `ConsCell` is 16 bytes (two `Term` words); this is two
/// `usize`-sized words, so it fits in place. Carrying the slab index lets a
/// free-list pop find its owning slab in O(1) (to bump the slab's `live` count)
/// instead of an address scan over the pool's slabs on every allocation.
#[derive(Clone, Copy)]
struct FreeLink {
    /// Previous free-list head; null terminates the list.
    next: *mut Slot,
    /// Index in the owning [`Pool`]'s `slabs` of the slab containing this slot.
    slab_idx: usize,
}

/// A slab slot: either a live [`ConsCell`] (when handed out) or, while on the
/// free-list, a [`FreeLink`]. A `ConsCell` is two `Term` words (16 bytes); the
/// link is two words, so it fits in place. The variants never alias: the
/// head/tail are always moved OUT before a slot is pushed onto the free-list,
/// and both words are overwritten before a slot is handed back out (section
/// 3.2). `Slot` has no `Drop` (a `union` cannot), so the backing array frees as
/// plain memory.
union Slot {
    /// A live cons cell (initialized while handed out to a `Term`).
    cell: std::mem::ManuallyDrop<ConsCell>,
    /// The free-list link (set while the slot is on the free-list).
    link: FreeLink,
}

/// One slab's backing storage: a fixed-size, 8-aligned allocation for
/// [`SLAB_CELLS`] slots, its cached `[start, end)` address range, a live-cell
/// count, and the owning pool's "alive" flag.
///
/// Held behind an `Arc` so the storage outlives the allocating thread when any
/// cell it handed out is still live (C4 section 9). The `Arc` is co-held by the
/// owning [`Pool`] (fast local path) and the [`registry`] (cross-thread reach +
/// post-thread-death survival).
///
/// The slot array is owned as a RAW base pointer (from `Box::into_raw`), not a
/// live `Box` field. The owning thread mutates slots through that raw pointer,
/// which carries the original allocation's provenance (exposed once at
/// construction, mirroring `tagged.rs`). Storing a raw base -- rather than
/// re-borrowing a `Box` field through the shared `&SlabStore` on every access --
/// keeps the borrow stack flat under Miri: there is no transient `&mut Box`
/// whose derived raw pointer would outlive it. The `Box` is reconstituted and
/// freed exactly once in [`SlabStore`]'s `Drop`.
struct SlabStore {
    /// Raw base pointer to the `[Slot; SLAB_CELLS]` array (from `Box::into_raw`).
    /// `*mut Slot` to the first slot; slot `i` is `base.add(i)`.
    base: *mut Slot,
    /// `[start, end)` address range of the slots, for the local ownership check
    /// (avoids recomputing on every free). Cached at construction; the backing
    /// allocation never moves, so these stay valid for the slab's life.
    start: usize,
    end: usize,
    /// Cells still live in this slab AFTER its owning pool has dropped. While the
    /// pool is alive the count lives in the pool-local [`Slab::live`] (a plain
    /// `usize`, touched on the hot path with NO atomic); at [`Pool::drop`] the
    /// final live count is published here and `pool_alive` flipped. Only post-
    /// drop cross-thread frees touch this atomic (decrement to reclaim) -- never
    /// the same-thread sieve hot path. Initialized to `usize::MAX` as a "not yet
    /// published" sentinel (a live pool never reads it).
    post_drop_live: AtomicUsize,
    /// True while the owning thread's [`Pool`] is alive. Set false by the pool's
    /// `Drop` (after publishing `post_drop_live`). A slab whose pool is gone AND
    /// whose `post_drop_live` count is zero is reclaimable (registry drops its
    /// `Arc`).
    pool_alive: AtomicBool,
}

// SAFETY: the `*mut Slot` `base` (and the slot pointers derived from it) never
// carry a live `Term` across a thread boundary -- the head/tail are moved out
// (`ptr::read`) before a slot is recycled or pushed remote. The owning thread is
// the SOLE mutator of the slot array (alloc/bump/drain); the only cross-thread
// touches are remote-free pushes (which only enqueue the raw pointer, never
// deref a slot -- serialized by `Shared::remote_free`'s `Mutex`) and the reclaim
// path (which runs only after `post_drop_live` hits zero, i.e. no slot is in
// use). No `&`/`&mut` `Slot` aliases the same slot across threads concurrently.
unsafe impl Send for SlabStore {}
unsafe impl Sync for SlabStore {}

impl SlabStore {
    fn new() -> Arc<SlabStore> {
        // Build the backing array with every slot in an inert `link` variant.
        // Nothing reads a slot until `alloc` writes it (the cursor gates the
        // bump path; the free-list only holds explicitly-written slots), so the
        // initial value is immaterial -- a null/zero link is inert.
        let slots: Box<[Slot; SLAB_CELLS]> = (0..SLAB_CELLS)
            .map(|_| Slot {
                link: FreeLink {
                    next: std::ptr::null_mut(),
                    slab_idx: 0,
                },
            })
            .collect::<Vec<_>>()
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("exactly SLAB_CELLS slots"));
        // Leak the `Box` to a raw base; `Drop` reclaims it. `Box::into_raw`
        // yields a `*mut [Slot; N]`; cast to the element pointer.
        let base = Box::into_raw(slots) as *mut Slot;
        let start = base as usize;
        let end = start + SLAB_CELLS * std::mem::size_of::<Slot>();
        Arc::new(SlabStore {
            base,
            start,
            end,
            post_drop_live: AtomicUsize::new(usize::MAX),
            pool_alive: AtomicBool::new(true),
        })
    }

    /// Raw pointer to slot `idx`. Derived from the `base` pointer (carrying the
    /// original allocation's provenance); no int-to-ptr cast.
    ///
    /// # Safety
    /// `idx < SLAB_CELLS`. The returned pointer is valid for the slab's life
    /// (the `Arc` keeps the storage alive); the caller must not create aliasing
    /// `&mut Slot` references across threads (upheld by the single-allocator-
    /// thread discipline).
    #[inline]
    unsafe fn slot_ptr(&self, idx: usize) -> *mut Slot {
        // SAFETY: `idx < SLAB_CELLS` per the contract, so `base.add(idx)` stays
        // within the slab allocation; `base` is live for the slab's lifetime.
        unsafe { self.base.add(idx) }
    }
}

impl Drop for SlabStore {
    /// Reclaim the slot array. Runs when the LAST `Arc<SlabStore>` drops -- the
    /// registry's, dropped by `registry::reclaim` once the slab has zero live
    /// cells and its owning pool is gone (C4 section 9). All slots are inert by
    /// then (every cell's `Term`s were moved out at free), and `Slot` has no
    /// `Drop`, so this frees plain memory.
    fn drop(&mut self) {
        // SAFETY: `base` came from `Box::into_raw` of a `Box<[Slot; SLAB_CELLS]>`
        // in `new`, reconstituted here exactly once (the last-`Arc` `Drop`).
        unsafe {
            drop(Box::from_raw(self.base as *mut [Slot; SLAB_CELLS]));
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

/// A pool-local view of one slab: the shared backing storage, this thread's
/// bump cursor, and the live-cell count. All three are touched ONLY by the
/// owning thread, so they are plain (non-atomic) `usize` -- the hot path never
/// pays for an atomic. The count migrates to [`SlabStore::post_drop_live`] at
/// [`Pool::drop`] for the cross-thread teardown case (C4 section 9).
struct Slab {
    store: Arc<SlabStore>,
    /// Index of the next never-yet-handed-out slot.
    cursor: usize,
    /// Cells handed out from this slab and not yet freed. `+1` on alloc (bump or
    /// free-list pop), `-1` on local free. Plain `usize`: the owning thread is
    /// the sole mutator while the pool is alive.
    live: usize,
}

/// Address-sorted slab range pointing back to the stable index in `Pool::slabs`.
#[derive(Clone, Copy)]
struct SlabRange {
    start: usize,
    end: usize,
    slab_idx: usize,
}

/// A thread's cons-cell pool: its slabs (each `Arc`-shared with the registry),
/// the intrusive free-list head, and the `Arc<Shared>` cross-thread frees route
/// to.
struct Pool {
    slabs: Vec<Slab>,
    /// Slab address ranges sorted by `start` for ownership lookup.
    slab_ranges: Vec<SlabRange>,
    /// Head of the free-list of recycled slots (LIFO; null = empty). Each slot's
    /// [`FreeLink`] carries the `next` link and the slot's owning slab index.
    free_head: *mut Slot,
    shared: Arc<Shared>,
}

impl Pool {
    fn new() -> Pool {
        Pool {
            slabs: Vec::new(),
            slab_ranges: Vec::new(),
            free_head: std::ptr::null_mut(),
            shared: Arc::new(Shared {
                has_remote: AtomicBool::new(false),
                remote_free: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Index in `self.slabs` of the slab whose range contains `addr`, if this
    /// pool owns it (the local-ownership check: a binary search over address
    /// ranges, no lock).
    #[inline]
    fn slab_index_for(&self, addr: usize) -> Option<usize> {
        let candidate = self
            .slab_ranges
            .partition_point(|range| range.start <= addr)
            .checked_sub(1)?;
        let range = self.slab_ranges[candidate];
        (addr < range.end).then_some(range.slab_idx)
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

        let (slot, slab_idx): (*mut Slot, usize) = if !self.free_head.is_null() {
            // Pop the free-list. SAFETY: `free_head` is a slot we pushed earlier
            // (local free or drained remote), inside a retained slab that
            // outlives it; its `link` is initialized, carrying the next link and
            // the owning slab index (so no address scan is needed here).
            let reused = self.free_head;
            let link = unsafe { (*reused).link };
            self.free_head = link.next;
            (reused, link.slab_idx)
        } else {
            self.bump_slot()
        };

        // Account the new live cell against its owning slab. PLAIN `usize`: this
        // thread is the sole mutator while the pool is alive, so no atomic is
        // needed on the hot path (the atomic `post_drop_live` is written once at
        // `Pool::drop` and only touched by post-drop cross-thread frees).
        self.slabs[slab_idx].live += 1;

        // SAFETY: `slot` is a valid, owned, 8-aligned slot pointer inside a
        // retained slab. Writing the `cell` variant overwrites BOTH words so no
        // stale free-list link survives; we return the cell field's address.
        unsafe {
            (*slot).cell = std::mem::ManuallyDrop::new(ConsCell { head, tail });
            std::ptr::addr_of_mut!((*slot).cell) as *mut ConsCell
        }
    }

    /// Get a fresh slot by bumping the current slab, allocating + registering a
    /// new slab when the cursor is exhausted. Returns the slot pointer and the
    /// index of its slab in `self.slabs`.
    #[cold]
    fn bump_slot(&mut self) -> (*mut Slot, usize) {
        let need_new = match self.slabs.last() {
            Some(s) => s.cursor >= SLAB_CELLS,
            None => true,
        };
        if need_new {
            let store = SlabStore::new();
            registry::register(Arc::clone(&store), Arc::clone(&self.shared));
            let slab_idx = self.slabs.len();
            let range_position = self
                .slab_ranges
                .partition_point(|range| range.start < store.start);
            self.slab_ranges.insert(
                range_position,
                SlabRange {
                    start: store.start,
                    end: store.end,
                    slab_idx,
                },
            );
            self.slabs.push(Slab {
                store,
                cursor: 0,
                live: 0,
            });
        }
        let idx = self.slabs.len() - 1;
        let slab = &mut self.slabs[idx];
        let cell_idx = slab.cursor;
        slab.cursor += 1;
        // SAFETY: `cell_idx < SLAB_CELLS` (the `need_new` check rolls to a fresh
        // slab before the cursor reaches `SLAB_CELLS`); the slab storage is live
        // (just pushed or carried over).
        let slot = unsafe { slab.store.slot_ptr(cell_idx) };
        (slot, idx)
    }

    /// Push an inert slot onto the local free-list, recording its owning slab
    /// index in the slot's [`FreeLink`] (so a later pop accounts it in O(1)).
    ///
    /// # Safety
    /// `slot` is an owned, inert (head/tail moved out) slot in `slab_idx`'s
    /// slab; pushed exactly once until reused.
    #[inline]
    unsafe fn push_free(&mut self, slot: *mut Slot, slab_idx: usize) {
        // SAFETY (delegated): the slot is inert; overwrite both words with the
        // free-link (next + owning slab index).
        unsafe {
            (*slot).link = FreeLink {
                next: self.free_head,
                slab_idx,
            };
        }
        self.free_head = slot;
    }

    /// Drain slots freed by other threads back onto the local free-list, so the
    /// owner can reuse the storage, and account each as freed (decrement its
    /// slab's live count -- the remote freer left the cell counted live while the
    /// pool was alive; the owner settles it on drain). The remote freer could not
    /// know the owner-relative slab index, so we recover it by scan here (the
    /// cold cross-thread path -- never the sieve hot path).
    #[cold]
    fn drain_remote(&mut self) {
        let drained: Vec<*mut Slot> = {
            let mut guard = self.shared.remote_free.lock().expect("remote_free lock");
            // Clear the flag while holding the lock so a racing push re-sets it.
            self.shared.has_remote.store(false, Ordering::Release);
            guard.drain(..).collect()
        };
        for slot in drained {
            let idx = self
                .slab_index_for(slot as usize)
                .expect("drained remote slot belongs to one of this pool's slabs");
            self.slabs[idx].live -= 1;
            // SAFETY: each `slot` is an inert (head/tail already moved out) slot
            // inside one of this pool's retained slabs; recycle the storage onto
            // the local free-list.
            unsafe { self.push_free(slot, idx) };
        }
    }

    /// Return a locally-owned slot (whose `Term`s are already moved out) to the
    /// free-list, and decrement its slab's live count. This is the hot path
    /// (same thread alloc+free) -- a plain `usize` decrement, no atomic.
    ///
    /// # Safety
    /// `slot` came from this pool's [`alloc`](Pool::alloc), its contained
    /// `head`/`tail` have already been moved out, and it is freed exactly once.
    #[inline]
    unsafe fn free_local(&mut self, slot: *mut Slot, slab_idx: usize) {
        // SAFETY (delegated): the slot is inert; recycle it to the free-list.
        unsafe { self.push_free(slot, slab_idx) };
        // Account the freed cell against the pool-local PLAIN count (no atomic).
        // The pool is alive (we are inside it), so the storage stays alive via
        // this pool's own `Arc`; the count migrates to `post_drop_live` at
        // `Pool::drop` for the cross-thread teardown case.
        self.slabs[slab_idx].live -= 1;
    }
}

impl Drop for Pool {
    /// On thread exit, settle every slab's live count and hand the cross-thread
    /// teardown case off to the registry (C4 section 9).
    ///
    /// Under the shared `remote_free` lock (so it serializes against a concurrent
    /// [`free_remote`], which reads `pool_alive` under the same lock): drain any
    /// pending remote frees into the local count, PUBLISH each slab's final live
    /// count into [`SlabStore::post_drop_live`], then flip `pool_alive` to false.
    /// After this, a cross-thread `free_remote` for a still-live cell decrements
    /// `post_drop_live` and reclaims the slab when it reaches zero. A slab already
    /// at zero live cells is reclaimed here directly. `reclaim` is idempotent.
    fn drop(&mut self) {
        // Drain + account + publish + flip in ONE continuous lock hold, so no
        // remote push can slip between draining and publishing (which would leave
        // a freed cell counted live forever -- a leak, not a UAF). Any push that
        // lands AFTER we release reads `pool_alive == false` and decrements
        // `post_drop_live` instead.
        let mut zeroed: Vec<usize> = Vec::new();
        {
            // Clone the `Arc<Shared>` so the lock guard does not borrow `self`
            // (we need `&mut self` for `push_free` inside the critical section).
            let shared = Arc::clone(&self.shared);
            let mut guard = shared.remote_free.lock().expect("remote_free lock");
            shared.has_remote.store(false, Ordering::Release);
            let drained: Vec<*mut Slot> = guard.drain(..).collect();
            // Hold the guard for the whole critical section (do NOT release).
            for slot in drained {
                let idx = self
                    .slab_index_for(slot as usize)
                    .expect("drained remote slot belongs to one of this pool's slabs");
                self.slabs[idx].live -= 1;
                // SAFETY: inert slot in a retained slab; recycle to the free-list
                // (harmless -- the pool is about to drop -- but keeps the slot
                // accounted as freed, not live).
                unsafe { self.push_free(slot, idx) };
            }
            for (idx, slab) in self.slabs.iter().enumerate() {
                // Publish the settled live count (Release pairs with the freer's
                // Acquire) BEFORE flipping `pool_alive`.
                slab.store
                    .post_drop_live
                    .store(slab.live, Ordering::Release);
                if slab.live == 0 {
                    zeroed.push(idx);
                }
            }
            for slab in &self.slabs {
                slab.store.pool_alive.store(false, Ordering::Release);
            }
            drop(guard);
        }
        // Slabs with no live cells are reclaimable now; the rest are reclaimed by
        // the `free_remote` that frees their last live cell.
        for idx in zeroed {
            registry::reclaim(self.slabs[idx].store.start);
        }
    }
}

thread_local! {
    /// The calling scheduler thread's cons-cell pool.
    static POOL: std::cell::RefCell<Pool> = std::cell::RefCell::new(Pool::new());
}

/// Physical route used to recycle a cons cell in observer-enabled builds.
#[cfg(feature = "test-observability")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConsPoolFreeRoute {
    /// The freeing thread owns the slab and recycles the cell directly.
    Local,
    /// The live allocating thread will drain this cell from its remote queue.
    RemoteEnqueue,
    /// The allocating thread exited, but other live cells retain its slab.
    OrphanAtomicRelease,
    /// The allocating thread exited and this final cell reclaimed its slab.
    OrphanFinalReclaim,
    /// No ownership-registry entry existed, so the cell was leaked fail-safe.
    UnregisteredLeak,
}

#[cfg(feature = "test-observability")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemoteFreeRoute {
    Enqueued,
    OrphanAtomicRelease,
    OrphanFinalReclaim,
    UnregisteredLeak,
}

#[cfg(feature = "test-observability")]
pub(crate) type ConsPoolFreeResult = ConsPoolFreeRoute;
#[cfg(not(feature = "test-observability"))]
pub(crate) type ConsPoolFreeResult = ();
#[cfg(feature = "test-observability")]
type RemoteFreeResult = RemoteFreeRoute;
#[cfg(not(feature = "test-observability"))]
type RemoteFreeResult = ();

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
pub(crate) unsafe fn free_cell(cell: *mut ConsCell) -> ConsPoolFreeResult {
    // `cell` points at the `cell` field of a `Slot`, the first union field, so
    // the slot pointer shares the address.
    let slot = cell as *mut Slot;
    let addr = slot as usize;
    let owned_locally = POOL.with(|p| {
        let mut pool = p.borrow_mut();
        // SAFETY (delegated): per the fn contract the cell came from a pool
        // alloc with its `Term`s moved out, freed once. `slab_index_for`
        // confirms it belongs to THIS thread-local pool, so a local recycle is
        // correct.
        if let Some(idx) = pool.slab_index_for(addr) {
            unsafe { pool.free_local(slot, idx) };
            true
        } else {
            false
        }
    });
    #[cfg(feature = "test-observability")]
    {
        if owned_locally {
            ConsPoolFreeRoute::Local
        } else {
            // Rare: a cell allocated on another thread's pool (or a pool whose
            // thread has already exited). Find its exact physical release route.
            match free_remote(slot) {
                RemoteFreeRoute::Enqueued => ConsPoolFreeRoute::RemoteEnqueue,
                RemoteFreeRoute::OrphanAtomicRelease => ConsPoolFreeRoute::OrphanAtomicRelease,
                RemoteFreeRoute::OrphanFinalReclaim => ConsPoolFreeRoute::OrphanFinalReclaim,
                RemoteFreeRoute::UnregisteredLeak => ConsPoolFreeRoute::UnregisteredLeak,
            }
        }
    }
    #[cfg(not(feature = "test-observability"))]
    {
        if !owned_locally {
            // Preserve the feature-off cold path exactly: find the owner and
            // enqueue or reclaim without constructing observation state.
            free_remote(slot);
        }
    }
}

/// Free a slot that the local pool does not own: it belongs to another thread's
/// pool, found through the slab registry. The alive/dead decision is made UNDER
/// the owner's `remote_free` `Mutex`, which [`Pool::drop`] also holds while it
/// publishes `post_drop_live` and flips `pool_alive` -- so this sees a consistent
/// snapshot with no TOCTOU window. Exactly one of two outcomes:
///
/// - **Owner alive:** push the inert slot onto the remote-free stack. The owner
///   settles the live count when it drains (`drain_remote` / `Pool::drop`
///   decrements its pool-local count). The freer touches no count -- the hot
///   path stays atomic-free, and the cross-thread free is accounted exactly once,
///   by the owner.
/// - **Owner gone:** no one will ever drain, so the freer accounts the cell
///   directly against the published `post_drop_live` atomic; when that reaches
///   zero the slab is reclaimed (the registry `Arc` kept its storage alive past
///   the allocating thread's death -- C4 section 9).
#[cold]
fn free_remote(slot: *mut Slot) -> RemoteFreeResult {
    let Some((store, shared)) = registry::owner_of(slot) else {
        // Unreachable for a cell from `alloc_cell` (every slab is registered).
        // Leak the single slot rather than risk a cross-pool double-free.
        debug_assert!(false, "cons slot with no registered owning pool");
        #[cfg(feature = "test-observability")]
        return RemoteFreeRoute::UnregisteredLeak;
        #[cfg(not(feature = "test-observability"))]
        return;
    };

    let owner_alive = {
        let mut guard = shared.remote_free.lock().expect("remote_free lock");
        // Read `pool_alive` under the lock: `Pool::drop` flips it false under
        // this same lock (after publishing `post_drop_live`), so we see a
        // consistent alive/dead snapshot.
        if store.pool_alive.load(Ordering::Acquire) {
            guard.push(slot);
            true
        } else {
            false
        }
    };

    if owner_alive {
        shared.has_remote.store(true, Ordering::Release);
        #[cfg(feature = "test-observability")]
        return RemoteFreeRoute::Enqueued;
        #[cfg(not(feature = "test-observability"))]
        return;
    }

    // Owner gone: `post_drop_live` was published by `Pool::drop` (a settled,
    // exact live count). Account this free against it; reclaim when it empties.
    // Release publishes our decrement to the reader; if we observe the prior
    // value as 1 we took it to zero and own the reclaim. The Acquire fence
    // synchronizes with every other freer's decrement so the storage is dropped
    // only after the last cell is accounted.
    let prev = store.post_drop_live.fetch_sub(1, Ordering::Release);
    debug_assert!(
        prev != usize::MAX && prev > 0,
        "cons slot freed more times than its slab's published live count"
    );
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        registry::reclaim(store.start);
        #[cfg(feature = "test-observability")]
        return RemoteFreeRoute::OrphanFinalReclaim;
    }
    #[cfg(feature = "test-observability")]
    {
        RemoteFreeRoute::OrphanAtomicRelease
    }
    #[cfg(not(feature = "test-observability"))]
    {}
}

/// A process-global registry mapping each retained slab's address range to its
/// backing storage and owning pool's `Shared`, so a cross-thread free can find
/// the owner AND keep the slab storage alive after the allocating thread exits
/// (C4 section 9). Slabs are registered on creation and removed only when fully
/// drained after their pool is gone. Readers binary-search an immutable,
/// address-sorted snapshot without taking the publication mutex. Consulted only
/// on the cold cross-thread-free / reclaim path, never on alloc or same-thread
/// free.
mod registry {
    use std::sync::{Arc, Mutex, OnceLock};

    use super::{Shared, SlabStore, Slot};
    use arc_swap::ArcSwap;

    /// `(slab_start_addr, slab_end_addr, store, owner_shared)`, sorted by start
    /// address. A cell's owning slab is the entry whose `[start, end)` range
    /// contains the cell address. Holding the `Arc<SlabStore>` here keeps the
    /// slab storage alive after the allocating thread's `Pool` drops.
    type Entry = (usize, usize, Arc<SlabStore>, Arc<Shared>);

    struct Registry {
        /// Immutable read snapshot. Old snapshots retain slab storage until
        /// every concurrent owner lookup has finished cloning its result.
        entries: ArcSwap<Vec<Entry>>,
        /// Serializes rare registration and reclamation publications.
        writer: Mutex<()>,
    }

    fn registry() -> &'static Registry {
        static REGISTRY: OnceLock<Registry> = OnceLock::new();
        REGISTRY.get_or_init(|| Registry {
            entries: ArcSwap::from_pointee(Vec::new()),
            writer: Mutex::new(()),
        })
    }

    /// Register a slab's storage + owning pool's `Shared`.
    pub(super) fn register(store: Arc<SlabStore>, shared: Arc<Shared>) {
        let entry = (store.start, store.end, store, shared);
        let registry = registry();
        let _writer = registry.writer.lock().expect("registry writer");
        let mut entries = registry.entries.load_full().as_ref().clone();
        let position = entries
            .binary_search_by_key(&entry.0, |candidate| candidate.0)
            .expect_err("one live cons slab cannot be registered twice");
        entries.insert(position, entry);
        registry.entries.store(Arc::new(entries));
    }

    /// Find the owning `(SlabStore, Shared)` for a slot address, if registered.
    pub(super) fn owner_of(slot: *mut Slot) -> Option<(Arc<SlabStore>, Arc<Shared>)> {
        let addr = slot as usize;
        let entries = registry().entries.load();
        let candidate = entries
            .partition_point(|(start, _, _, _)| *start <= addr)
            .checked_sub(1)?;
        let (_, end, store, shared) = &entries[candidate];
        (addr < *end).then(|| (Arc::clone(store), Arc::clone(shared)))
    }

    /// Drop the registry's `Arc<SlabStore>` for the slab starting at `start`,
    /// reclaiming the backing storage if this was the last `Arc` (it is, once
    /// the owning pool has also dropped its `Slab`). Idempotent: a slab already
    /// removed is a no-op.
    pub(super) fn reclaim(start: usize) {
        let registry = registry();
        let _writer = registry.writer.lock().expect("registry writer");
        let mut entries = registry.entries.load_full().as_ref().clone();
        if let Ok(position) = entries.binary_search_by_key(&start, |entry| entry.0) {
            // Removing the entry drops its `Arc<SlabStore>`. When the owning
            // pool has also gone (the only caller context), this is the last
            // strong ref and the `Box<[Slot; N]>` is freed here -- on whichever
            // thread ran the last free, NOT the dead allocating thread.
            entries.remove(position);
            registry.entries.store(Arc::new(entries));
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::atomic::{AtomicBool, Ordering};

        #[test]
        fn registrations_publish_a_sorted_searchable_snapshot() {
            let first = SlabStore::new();
            let second = SlabStore::new();
            let shared = Arc::new(Shared {
                has_remote: AtomicBool::new(false),
                remote_free: Mutex::new(Vec::new()),
            });
            let mut stores = [first, second];
            stores.sort_by_key(|store| store.start);

            register(Arc::clone(&stores[1]), Arc::clone(&shared));
            register(Arc::clone(&stores[0]), shared);

            let entries = registry().entries.load_full();
            assert!(entries.windows(2).all(|pair| pair[0].0 < pair[1].0));
            for store in &stores {
                // SAFETY: zero is inside this live test slab.
                let slot = unsafe { store.slot_ptr(0) };
                let (owner, _) = owner_of(slot).expect("registered slab has an owner");
                assert!(Arc::ptr_eq(&owner, store));
            }

            for store in &stores {
                reclaim(store.start);
                assert!(owner_of(store.base).is_none());
                assert!(store.pool_alive.load(Ordering::Acquire));
            }
        }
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

    #[test]
    fn slab_lookup_uses_address_order_without_reordering_slab_indices() {
        let mut pool = Pool::new();
        for expected_index in 0..4 {
            let (_, slab_idx) = pool.bump_slot();
            assert_eq!(slab_idx, expected_index);
            pool.slabs[slab_idx].cursor = SLAB_CELLS;
        }

        assert!(
            pool.slab_ranges
                .windows(2)
                .all(|ranges| ranges[0].start < ranges[1].start)
        );
        for (slab_idx, slab) in pool.slabs.iter().enumerate() {
            assert_eq!(pool.slab_index_for(slab.store.start), Some(slab_idx));
            assert_eq!(pool.slab_index_for(slab.store.end - 1), Some(slab_idx));
        }
        assert_eq!(pool.slab_index_for(0), None);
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
    /// (The owning thread STAYS ALIVE across the child's free here -- the
    /// live-owner path; the dead-owner path is the next test.)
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

    /// The C4-section-9 teardown hazard, reproduced at the pool layer: the
    /// ALLOCATING thread (and its `Pool`) dies FIRST, then the cell it handed
    /// out is freed from another thread. The first-slice model freed the slab
    /// `Box` storage when the allocating thread's pool dropped, so this free
    /// landed in reclaimed memory (the `dets_probe` UAF). The Arc-owned,
    /// live-counted slab keeps the storage alive until this last cell is freed.
    ///
    /// Miri (`cargo +nightly miri test -p dreamvm-term cons_pool`) validates no
    /// UAF / no double-free on this exact allocating-thread-dies-first ordering
    /// -- the gate the first default-on attempt lacked.
    #[test]
    fn allocating_thread_dies_first_then_freed_elsewhere() {
        use std::sync::mpsc;

        // The worker allocates a batch of cells (more than one slab's worth, so
        // the slab boundary is exercised) and ships their addresses out, THEN
        // exits -- dropping its `thread_local` Pool. The slab storage must
        // survive because the cells are still live.
        let (tx, rx) = mpsc::channel::<usize>();
        let worker = std::thread::spawn(move || {
            for n in 0..(SLAB_CELLS + 32) as i64 {
                let c = alloc_cell(Term::int(n), Term::int(n + 1));
                tx.send(c as usize).expect("send cell addr");
            }
            // Worker thread returns here: its POOL thread_local drops NOW.
        });
        worker.join().expect("worker thread");

        // The worker (and its pool) is gone. Free every cell from THIS thread.
        // With the first-slice model this dereferenced freed slab memory; with
        // the Arc-owned model the storage is alive (the registry's `Arc`) and
        // each free decrements the slab's live count, reclaiming the slab when
        // its last cell goes.
        let mut freed = 0;
        for addr in rx {
            let c = addr as *mut ConsCell;
            // SAFETY: `c` is a live pool cell from the (now-dead) worker thread,
            // freed exactly once here; head/tail moved out first.
            unsafe {
                let cell = std::ptr::read(c);
                free_cell(c);
                drop(cell.head);
                drop(cell.tail);
            }
            freed += 1;
        }
        assert_eq!(freed, SLAB_CELLS + 32, "every worker cell was freed once");
    }
}
