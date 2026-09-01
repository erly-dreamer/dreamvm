//! Term-copy destinations and the scheduler's current process arena.
//!
//! [`Arena`] selects one of three destinations for [`Term::copy_into`]: the
//! region currently installed on the scheduler thread, a specifically borrowed
//! process region, or heap-independent storage. A region-targeted arena carries
//! the lifetime of its exclusive borrow, so the region cannot be moved or
//! mutated concurrently during a copy. The returned [`Term`] does not carry
//! that lifetime; creating such a destination is therefore unsafe and its
//! caller remains responsible for tracing every copied term before reclaim.
//!
//! Term constructors do not take an arena parameter. The runtime therefore
//! installs the selected destination in thread-local state for the duration of
//! a copy or scheduler slot. The guard used by `copy_into` always restores the
//! previous destination, including during unwinding.

use std::cell::Cell;
#[cfg(feature = "unsafe-arena")]
use std::cell::RefCell;
use std::marker::PhantomData;
use std::ptr::NonNull;
#[cfg(feature = "unsafe-arena")]
use std::sync::{Arc, Weak};

use crate::term::Term;

/// Selects where [`Term::copy_into`] allocates the copied term.
///
/// Runtime code uses [`Arena::current`] for the running process,
/// `Arena::for_region` for a specific process heap when `unsafe-arena` is
/// enabled, and [`Arena::off_heap`]
/// for storage that is not traced as a process GC root.
#[derive(Debug, Default)]
pub struct Arena<'region> {
    // Kept type-erased because the same thread-local slot also represents
    // current (null) and off-heap (sentinel) destinations, and `Region` is
    // feature-gated. Any other value names the borrowed Region tracked below.
    dest: *mut (),
    // A region destination is usable only while the exclusive borrow that
    // minted it remains live. Current and off-heap destinations use `'static`.
    _region: PhantomData<&'region mut ()>,
}

impl Arena<'static> {
    /// Select the process arena currently installed on this thread.
    ///
    /// If no process arena is installed, cons cells use the heap-independent
    /// fallback representation.
    #[inline]
    pub fn current() -> Arena<'static> {
        Arena {
            dest: std::ptr::null_mut(),
            _region: PhantomData,
        }
    }

    /// Select heap-independent storage not owned by any process region.
    ///
    /// ETS, `persistent_term`, timers, and similar long-lived stores use this
    /// destination so a process collection cannot relocate or reclaim their
    /// values. [`OffHeapTerm`](crate::OffHeapTerm) is the preferred wrapper for
    /// that ownership contract.
    #[inline]
    pub fn off_heap() -> Arena<'static> {
        Arena {
            dest: copy_into_sentinel(),
            _region: PhantomData,
        }
    }
}

#[cfg(feature = "unsafe-arena")]
impl<'region> Arena<'region> {
    /// Select a specific process region for the duration of its exclusive borrow.
    ///
    /// Runtime code normally obtains this capability from the process heap. The
    /// borrow prevents the region from being moved, reclaimed, or accessed by a
    /// second writer while term allocation may dereference its address.
    ///
    /// Safe code cannot create a region-backed destination:
    ///
    /// ```compile_fail
    /// # use dreamvm_term::{Arena, arena_kernel::Region};
    /// let mut region = Region::new();
    /// let arena = Arena::for_region(&mut region);
    /// # drop(arena);
    /// ```
    ///
    /// The exclusive borrow cannot outlive the region, even inside an unsafe
    /// block:
    ///
    /// ```compile_fail
    /// # use dreamvm_term::{Arena, arena_kernel::Region};
    /// let arena = {
    ///     let mut region = Region::new();
    ///     unsafe { Arena::for_region(&mut region) }
    /// };
    /// # drop(arena);
    /// ```
    ///
    /// # Safety
    ///
    /// Every non-immediate [`Term`] copied into this arena may contain pointers
    /// owned by `dest`. Before the region is reclaimed, the caller must either:
    ///
    /// - include every such term and all of its copies in the owning process's
    ///   GC root set so collection rewrites the live pointers; or
    /// - prove that those terms can no longer be observed and discard them
    ///   according to the collector's region-reclaim protocol.
    ///
    /// A copied term must never be read after its region is reclaimed. The
    /// lifetime on `Arena` enforces exclusive access only while copying; it does
    /// not attach the region lifetime to the returned `Term`.
    #[inline]
    #[allow(unsafe_code)]
    pub unsafe fn for_region(dest: &'region mut crate::arena_kernel::Region) -> Arena<'region> {
        Arena {
            dest: (dest as *mut crate::arena_kernel::Region).cast(),
            _region: PhantomData,
        }
    }
}

impl Arena<'_> {
    /// arc A: true when this arena is the heap-independent, table-owned off-heap
    /// form ([`Arena::off_heap`]). Terms copied here are SHARED cross-thread
    /// (ETS / persistent_term / cross-scheduler transient / detach), so their boxes
    /// must be atomically (`Arc`) refcounted.
    // Only the refcounting flip's `copy_into` consults this (to choose atomic
    // vs non-atomic boxes for cross-thread-shared off-heap copies); gated to
    // that build so the RAII flip doesn't carry it as dead code.
    #[cfg(any(
        feature = "test-observability",
        all(not(feature = "safe-cons-box"), feature = "unsafe-arena")
    ))]
    #[inline]
    pub(crate) fn is_off_heap(&self) -> bool {
        self.dest == copy_into_sentinel()
    }

    #[cfg(feature = "test-observability")]
    #[inline]
    fn copy_observation(
        &self,
    ) -> (
        crate::storage_observation::TermCopyRequest,
        crate::storage_observation::TermCopyMode,
    ) {
        use crate::storage_observation::{TermCopyMode, TermCopyRequest};

        let request = if self.dest.is_null() {
            TermCopyRequest::Current
        } else if self.is_off_heap() {
            TermCopyRequest::OffHeap
        } else {
            TermCopyRequest::ExplicitProcessRegion
        };

        #[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
        let mode = TermCopyMode::IndependentOwned;

        #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
        let mode = if self.is_off_heap() {
            TermCopyMode::SharedOffHeap
        } else if !self.dest.is_null() {
            TermCopyMode::ProcessArena
        } else {
            let current = current_arena_ptr();
            if current.is_null() {
                TermCopyMode::ArenaFallback
            } else if current == copy_into_sentinel() {
                TermCopyMode::SharedOffHeap
            } else {
                TermCopyMode::ProcessArena
            }
        };

        (request, mode)
    }
}

struct YoungAllocCells {
    cap: Cell<usize>,
    count: Cell<usize>,
    stack_words: Cell<usize>,
    pressure: Cell<bool>,
    need: Cell<usize>,
}

impl YoungAllocCells {
    const fn empty() -> Self {
        Self {
            cap: Cell::new(0),
            count: Cell::new(0),
            stack_words: Cell::new(0),
            pressure: Cell::new(false),
            need: Cell::new(0),
        }
    }
}

#[cfg(feature = "unsafe-arena")]
#[derive(Clone, Copy)]
struct YoungAllocState {
    cap: usize,
    count: usize,
    stack_words: usize,
    pressure: bool,
    need: usize,
}

thread_local! {
    /// Type-erased pointer to the running process's young `Region`. The GC owns
    /// the concrete type, which this lower-layer crate cannot name. Cons
    /// constructors allocate into this region while a process owns the
    /// scheduler slot. The pointer is null outside a process slot and outside a
    /// scoped [`Term::copy_into`](crate::Term::copy_into), selecting the
    /// heap-independent fallback representation.
    ///
    /// See the scheduler arena contract in `docs/crates/dreamvm-gc.md`.
    static CURRENT_ARENA: Cell<*mut ()> = const { Cell::new(std::ptr::null_mut()) };

    /// Weak liveness token for the process heap named by `CURRENT_ARENA`.
    /// Context entry/drop and heap teardown consult this cold-path companion;
    /// cons allocation keeps its single `Cell` read.
    #[cfg(feature = "unsafe-arena")]
    static CURRENT_ARENA_OWNER: RefCell<Option<Weak<()>>> = const { RefCell::new(None) };

    /// Allocation cap, physical occupancy, logical stack occupancy, pressure,
    /// and pending reservation for the running process. The record resolves
    /// TLS once per operation, while its individual cells avoid copying all
    /// five fields on every recursive frame mutation or term allocation.
    static YOUNG_ALLOC_STATE: YoungAllocCells = const { YoungAllocCells::empty() };
}

/// One word C BEAM keeps between the heap and stack in optimized builds.
///
/// OTP 29's `GC_TEST` compares the requested heap + stack words plus
/// `S_RESERVED`; `erl_vm.h` defines that reserve as one word when
/// `S_REDZONE == 0`. Keeping it here makes DREAM's capacity boundary match the
/// pinned oracle without coupling the physical Rust representations.
pub const STACK_HEAP_RESERVED_WORDS: usize = 1;

/// Liveness identity for one process arena.
///
/// A process heap owns the sole strong token. Installed contexts retain weak
/// tokens so heap teardown can invalidate forgotten or nested arena guards
/// without keeping the region alive behind the heap owner's back.
#[cfg(feature = "unsafe-arena")]
#[derive(Debug)]
pub struct ArenaOwner(Arc<()>);

#[cfg(feature = "unsafe-arena")]
impl ArenaOwner {
    /// Create a liveness identity for a new process heap.
    pub fn new() -> Self {
        Self(Arc::new(()))
    }
}

#[cfg(feature = "unsafe-arena")]
impl Default for ArenaOwner {
    fn default() -> Self {
        Self::new()
    }
}

/// Publish the running process's young-generation soft cap in BEAM words for
/// the mid-slot allocation-pressure trigger. The counter is seeded from the
/// running process's current occupancy and stale pressure is cleared unless
/// that occupancy already exceeds the cap.
///
/// Arena context-in installs this from `ProcessHeap::young_limit()`, and the
/// scheduler re-arms it after a collection. With the cap installed, process
/// cons and box allocation count physical words and trip
/// [`young_alloc_pressure`] once the count exceeds the cap. Passing `0`
/// disables the trip outside a process slot. The explicit occupancy argument
/// keeps the arena and snapshot collectors on the same reservation boundary.
#[inline]
pub fn set_young_alloc_cap(cap: usize, occupied: usize) {
    YOUNG_ALLOC_STATE.with(|state| {
        state.cap.set(cap);
        state.count.set(occupied);
        state.stack_words.set(0);
        state
            .pressure
            .set(cap != 0 && occupied.saturating_add(STACK_HEAP_RESERVED_WORDS) > cap);
        state.need.set(0);
    });
}

/// Publish the running process's logical BEAM-stack occupancy.
///
/// DREAM stores Y registers and continuation metadata separately from the
/// young heap. OTP places them at opposite ends of one block, so capacity
/// checks must still include the stack. The interpreter updates this value
/// only when a frame is allocated, trimmed, deallocated, returned from, or
/// unwound. Shrink-only updates cannot create pressure and stay one scalar TLS
/// write; growth checks the current heap occupancy and cap.
#[inline]
pub fn set_young_stack_words(words: usize) {
    YOUNG_ALLOC_STATE.with(|state| {
        let previous = state.stack_words.replace(words);
        if words > previous {
            let cap = state.cap.get();
            if cap != 0
                && state
                    .count
                    .get()
                    .saturating_add(words)
                    .saturating_add(STACK_HEAP_RESERVED_WORDS)
                    > cap
            {
                state.pressure.set(true);
            }
        }
    });
}

/// Return the installed process's logical BEAM-stack occupancy.
#[inline]
pub fn young_stack_words() -> usize {
    YOUNG_ALLOC_STATE.with(|state| state.stack_words.get())
}

/// Return the native stack words that fit without another capacity request.
///
/// Native code may cache this value only while it cannot allocate heap terms.
/// Heap allocation changes the physical occupancy used to derive the limit;
/// ordinary JIT regions therefore keep using [`request_young_capacity`].
#[doc(hidden)]
#[inline]
pub fn young_native_stack_limit() -> usize {
    YOUNG_ALLOC_STATE.with(|state| {
        let cap = state.cap.get();
        if cap == 0 {
            return usize::MAX;
        }
        cap.saturating_sub(
            state
                .count
                .get()
                .saturating_add(state.stack_words.get())
                .saturating_add(STACK_HEAP_RESERVED_WORDS),
        )
    })
}

/// Clear the young-generation soft cap and pressure flag (context-OUT).
///
/// Restores the no-cap state so a `Term::cons` outside a process slot does not
/// trip the pressure flag. Paired with [`set_young_alloc_cap`].
#[inline]
pub fn clear_young_alloc_cap() {
    YOUNG_ALLOC_STATE.with(|state| {
        state.cap.set(0);
        state.count.set(0);
        state.stack_words.set(0);
        state.pressure.set(false);
        state.need.set(0);
    });
}

#[cfg(feature = "unsafe-arena")]
impl YoungAllocState {
    #[inline]
    fn capture() -> Self {
        YOUNG_ALLOC_STATE.with(|state| Self {
            cap: state.cap.get(),
            count: state.count.get(),
            stack_words: state.stack_words.get(),
            pressure: state.pressure.get(),
            need: state.need.get(),
        })
    }

    #[inline]
    fn restore(self) {
        YOUNG_ALLOC_STATE.with(|state| {
            state.cap.set(self.cap);
            state.count.set(self.count);
            state.stack_words.set(self.stack_words);
            state.pressure.set(self.pressure);
            state.need.set(self.need);
        });
    }
}

/// Account one in-slot arena allocation against the young soft cap,
/// tripping [`ALLOC_PRESSURE`] when the running count exceeds the cap (K3
/// alloc-pressure). `words` is the allocation's shallow physical footprint:
/// two for a cons, or the box's own size without recursively referenced terms.
/// O(1): a single counter increment and compare, no region walk.
///
/// A no-op when no cap is installed (cap `0`): outside a process slot, and
/// under the snapshot collector where cons does not bump the arena.
///
/// Gated to the arena path (`unsafe-arena`, no `safe-cons-box`); the snapshot
/// build never advances this counter.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
#[inline]
pub(crate) fn account_young_alloc(words: usize) {
    YOUNG_ALLOC_STATE.with(|state| {
        let cap = state.cap.get();
        if cap == 0 {
            return;
        }
        let count = state.count.get().saturating_add(words);
        state.count.set(count);
        if count
            .saturating_add(state.stack_words.get())
            .saturating_add(STACK_HEAP_RESERVED_WORDS)
            > cap
        {
            state.pressure.set(true);
        }
    });
}

/// Record one process-local boxed allocation in the installed young region.
///
/// The region ledger is accounting metadata, not an owner of the Rc payload.
/// It stores the allocation address plus its shallow BEAM-word footprint so a
/// collection can retain or discard the record using the traced live-address
/// set. Nested allocations register separately and are therefore counted once.
///
/// `binary_words` is the off-heap refc binary payload this box retains, in BEAM
/// words. It rides alongside the word footprint because the two budgets are
/// independent: a refc binary costs a fixed handful of heap words regardless of
/// payload, so only the second budget can notice a process holding megabytes of
/// binary in an otherwise empty heap (OTP's binary virtual heap). Only the
/// young-region ledger counts here; the `Term` word budget is unchanged.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
#[inline]
pub(crate) fn account_young_box_alloc(addr: usize, words: usize, binary_words: usize) {
    let arena = current_arena_ptr();
    if arena.is_null() || arena == copy_into_sentinel() {
        return;
    }
    // SAFETY: the real current arena is a live, exclusively scheduler-owned
    // Region. `boxed_alloc` runs on that same thread while its guard is active.
    crate::arena_kernel::region_register_box(arena, addr, words, binary_words);
    account_young_alloc(words);
}

/// Whether the running process has crossed its young-generation soft cap
/// mid-slot and should yield so the slot-boundary GC bounds its young gen (K3
/// alloc-pressure). Polled by the interpreter's reduction-boundary yield check.
#[inline]
pub fn young_alloc_pressure() -> bool {
    YOUNG_ALLOC_STATE.with(|state| state.pressure.get())
}

/// Check whether the installed young generation has room for `words` more
/// BEAM heap words.
///
/// A failed check raises the same pressure flag as an allocation crossing the
/// cap and records the requested size for the scheduler. A zero cap means no
/// scheduled process arena is installed, so standalone term/interpreter use
/// remains unconstrained.
///
/// Returns `true` when the request fits without collection.
#[inline]
pub fn request_young_capacity(words: usize) -> bool {
    YOUNG_ALLOC_STATE.with(|state| {
        let cap = state.cap.get();
        if cap == 0 {
            return true;
        }
        let non_heap_need = state
            .stack_words
            .get()
            .saturating_add(words)
            .saturating_add(STACK_HEAP_RESERVED_WORDS);
        if state.count.get().saturating_add(non_heap_need) <= cap {
            return true;
        }
        state.need.set(state.need.get().max(non_heap_need));
        state.pressure.set(true);
        false
    })
}

/// Consume the heap reservation that caused the current pressure yield.
///
/// The scheduler calls this once at the owning process's slot boundary. An
/// ordinary allocation-pressure yield has no explicit reservation and returns
/// `None`.
#[inline]
pub fn take_young_capacity_request() -> Option<usize> {
    let words = YOUNG_ALLOC_STATE.with(|state| state.need.replace(0));
    (words != 0).then_some(words)
}

/// A non-null sentinel used by the [`Term::copy_into`](crate::Term::copy_into)
/// scope guard when there is no real `Region` to install. It marks a
/// heap-independent copy destination without pointing at a process arena.
/// Allocation code recognizes the sentinel and never dereferences it.
#[inline]
pub(crate) fn copy_into_sentinel() -> *mut () {
    NonNull::<()>::dangling().as_ptr()
}

/// Restores the calling thread's previous process arena when dropped.
///
/// This guard is the context-out half of [`enter_current_arena`]. Keeping the
/// restoration in `Drop` makes early returns and unwinding clear the installed
/// pointer instead of leaving thread-local state aimed at a dead process heap.
#[must_use = "dropping the guard ends the installed arena scope"]
#[cfg(feature = "unsafe-arena")]
pub struct CurrentArenaGuard {
    prev: *mut (),
    prev_owner: Option<Weak<()>>,
    prev_alloc: YoungAllocState,
    // Thread-local state must be restored on the thread where it was changed.
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

#[cfg(feature = "unsafe-arena")]
impl Drop for CurrentArenaGuard {
    #[inline]
    fn drop(&mut self) {
        let prev_owner = self.prev_owner.take();
        let previous_is_live = prev_owner
            .as_ref()
            .is_none_or(|owner| owner.strong_count() != 0);
        CURRENT_ARENA.with(|c| {
            c.set(if previous_is_live {
                self.prev
            } else {
                std::ptr::null_mut()
            })
        });
        CURRENT_ARENA_OWNER.with(|current| {
            *current.borrow_mut() = if previous_is_live { prev_owner } else { None };
        });
        if previous_is_live {
            self.prev_alloc.restore();
        } else {
            clear_young_alloc_cap();
        }
    }
}

/// Install `arena` as the calling thread's current process arena until the
/// returned guard drops.
///
/// The scheduler uses this at context-in so every [`Term::cons`] constructed
/// during the guarded scope lands in the running process's young region. The
/// previous arena and allocation-pressure state are restored on normal return,
/// early return, or unwinding. Each heap supplies a liveness token: if a nested
/// guard's previous heap has already dropped, context-out restores the null
/// fallback instead of its stale pointer.
///
/// # Safety
///
/// `arena` must point to the live, exclusively owned `arena_kernel::Region`
/// identified by `owner` for the guard's entire lifetime. Guards must be
/// strictly nested and dropped in reverse order on this thread; they must not
/// be forgotten. The owner must outlive its guard. Every term allocated while
/// the guard is active must also obey the process collector's rooting and
/// reclamation contract. Rust cannot attach the region lifetime to `Term`, so
/// scheduler ownership—not a nominal safe wrapper—must discharge these
/// obligations. Owner invalidation is a fail-closed teardown backstop, not a
/// substitute for this protocol.
#[inline]
#[cfg(feature = "unsafe-arena")]
#[allow(unsafe_code)]
pub unsafe fn enter_current_arena(
    arena: *mut (),
    owner: &ArenaOwner,
    young_alloc_cap: usize,
) -> CurrentArenaGuard {
    let prev_alloc = YoungAllocState::capture();
    let prev = CURRENT_ARENA.with(|c| c.replace(arena));
    let prev_owner =
        CURRENT_ARENA_OWNER.with(|current| current.borrow_mut().replace(Arc::downgrade(&owner.0)));
    // Install the pointer before seeding the cap so the initial counter reads
    // the region's existing physical occupancy (not merely allocations since
    // context-in or since the preceding full sweep).
    let occupied = crate::arena_kernel::region_word_len_via_ptr(arena);
    set_young_alloc_cap(young_alloc_cap, occupied);
    CurrentArenaGuard {
        prev,
        prev_owner,
        prev_alloc,
        _thread_bound: PhantomData,
    }
}

/// Invalidate an installed context owned by a process heap that is dropping.
///
/// This is a teardown backstop for an unsafe caller that leaked its guard. It
/// also lets a nested guard notice that its previous heap died and restore null
/// instead of a stale pointer.
#[cfg(feature = "unsafe-arena")]
pub fn invalidate_current_arena(owner: &ArenaOwner) -> bool {
    let owner = Arc::downgrade(&owner.0);
    let is_current = CURRENT_ARENA_OWNER.with(|current| {
        current
            .borrow()
            .as_ref()
            .is_some_and(|installed| Weak::ptr_eq(installed, &owner))
    });
    if is_current {
        CURRENT_ARENA.with(|current| current.set(std::ptr::null_mut()));
        CURRENT_ARENA_OWNER.with(|current| *current.borrow_mut() = None);
        clear_young_alloc_cap();
    }
    is_current
}

/// The calling thread's current process arena pointer, or null if none is set.
///
/// Exposed for scheduler integration tests and for `cons_alloc` to consult.
/// Returns the exact pointer `enter_current_arena`
/// installed (or the copy-into sentinel inside a `copy_into` scope, or null).
#[inline]
pub fn current_arena_ptr() -> *mut () {
    CURRENT_ARENA.with(|c| c.get())
}

// ---------------------------------------------------------------------------
// C9 cross-process foreign-pointer registry (diagnostic only; unsafe-arena).
// ---------------------------------------------------------------------------
//
// A global map of every LIVE process young-region's slab address ranges keyed by
// owner id, plus the inverse: which ranges have been FREED (and by whom). The
// scheduler updates it at context-in and at GC/region-free. A per-op check then
// answers "does this cons pointer in pid P's register address a region owned by a
// DIFFERENT process (or an already-freed region)?" -- the exact cross-process
// escape C8 characterised. Diagnostic-only: gated behind `DREAMVM_GC_LEAK_POISON`
// at the call sites, never on the hot path.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
mod foreign_registry {
    use std::sync::Mutex;

    /// (owner_id, base, end) for each live region slab.
    static LIVE: Mutex<Vec<(u64, usize, usize)>> = Mutex::new(Vec::new());

    /// (freeing_owner, base, end) for each FREED (poisoned + leaked) region slab.
    static FREED: Mutex<Vec<(u64, usize, usize)>> = Mutex::new(Vec::new());

    /// Replace the recorded ranges for `owner` with `ranges` (called at
    /// context-in and after a GC re-installs a fresh young region).
    pub fn set_owner_ranges(owner: u64, ranges: &[(usize, usize)]) {
        let mut live = LIVE.lock().unwrap();
        live.retain(|(o, _, _)| *o != owner);
        live.extend(ranges.iter().map(|(b, e)| (owner, *b, *e)));
    }

    /// Record a freed (poisoned + leaked) slab range tagged with its freeing owner.
    pub fn record_freed(owner: u64, base: usize, end: usize) {
        FREED.lock().unwrap().push((owner, base, end));
    }

    /// `(owner, freed)` for the region containing `addr`: a real live owner
    /// (`freed=false`), the freeing owner of a freed range (`freed=true`), or
    /// `None` (off-heap / not in any registered region).
    pub fn owner_of(addr: usize) -> Option<(u64, bool)> {
        if let Some((o, _, _)) = LIVE
            .lock()
            .unwrap()
            .iter()
            .find(|(_, b, e)| addr >= *b && addr < *e)
        {
            return Some((*o, false));
        }
        if let Some((o, _, _)) = FREED
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(_, b, e)| addr >= *b && addr < *e)
        {
            return Some((*o, true));
        }
        None
    }
}

/// Sentinel "owner id" reported by [`addr_foreign_owner`] for a pointer into an
/// already-freed (poisoned + leaked) region whose freeing owner was not tagged.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
pub const FREED_OWNER: u64 = u64::MAX;

#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
thread_local! {
    /// The owner id currently tearing down a region (set by the scheduler around
    /// GC / process exit), so `record_freed_range` can tag the freed range with
    /// who freed it. C9 diagnostic only.
    static FREEING_OWNER: Cell<u64> = const { Cell::new(FREED_OWNER) };
}

/// Mark the owner whose region is about to be freed for leak diagnostics.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
pub fn set_freeing_owner(owner: u64) {
    FREEING_OWNER.with(|c| c.set(owner));
}

/// Clear the owner used to tag freed-region diagnostics.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
pub fn clear_freeing_owner() {
    FREEING_OWNER.with(|c| c.set(FREED_OWNER));
}

/// Record a freed, poisoned slab range for dangling-pointer diagnostics.
///
/// The range is tagged with the owner set by [`set_freeing_owner`].
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
pub fn record_freed_range(base: usize, end: usize) {
    let owner = FREEING_OWNER.with(|c| c.get());
    foreign_registry::record_freed(owner, base, end);
}

/// Record the live young-region slab ranges owned by `owner_id`.
///
/// This replaces any ranges previously registered for that owner.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
pub fn record_owner_ranges(owner_id: u64, ranges: &[(usize, usize)]) {
    foreign_registry::set_owner_ranges(owner_id, ranges);
}

/// Classify an address that may point into another process's region.
///
/// Returns `Some((owner, freed))` for a live foreign region or a recorded freed
/// region. Returns `None` for the caller's own live region and for addresses
/// outside the registry.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
pub fn addr_foreign_owner(addr: usize, self_id: u64) -> Option<(u64, bool)> {
    match foreign_registry::owner_of(addr) {
        // Live region owned by self: fine.
        Some((o, false)) if o == self_id => None,
        // Live region owned by another process: a live cross-process pointer.
        Some((o, false)) => Some((o, false)),
        // Freed region (by self or another): a dangling pointer either way.
        Some((o, true)) => Some((o, true)),
        None => None,
    }
}

/// `true` if `addr` falls in ANY registered young `Region` (live or freed),
/// regardless of owner -- i.e. the address is a process-collectable arena cell,
/// NOT an off-heap `Box`-RAII / literal cell.
///
/// This differs from [`addr_foreign_owner`], which excludes self-owned cells:
/// here even a self-owned arena cell counts, because the store-site off-heap
/// invariant ([`Term::first_arena_resident`]) forbids a TABLE / persistent_term
/// from holding ANY collectable arena cell, including the storing process's own.
///
/// This is meaningful only while `DREAMVM_GC_LEAK_POISON` populates the region
/// registry; otherwise the registry is empty and this returns `false`.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
pub fn addr_in_registered_region(addr: usize) -> bool {
    foreign_registry::owner_of(addr).is_some()
}

/// `true` if `addr` is a cons cell owned by the young `Region` currently installed
/// as this thread's process arena ([`current_arena_ptr`]).
///
/// This is the registry-free arm of the off-heap store checker
/// ([`Term::first_arena_resident`]): the `foreign_registry` is populated only
/// under `DREAMVM_GC_LEAK_POISON` (the scheduler calls `record_region_ranges`
/// only then), so a plain `cargo test --features unsafe-arena` run leaves it
/// empty. Reading the installed arena directly arms the boundary guard in EVERY
/// debug/test build without scheduler/GC cooperation, and it is live (no
/// captured-range staleness as slabs grow mid-slot). It answers exactly the
/// escape the guard forbids: a cell built in the running slot's young region that
/// a store site shared into long-lived state without `copy_into(off_heap())`.
///
/// `false` when no arena is installed (outside a process slot -- loader literals,
/// BIF setup, the test harness) or inside a `copy_into` scope (the dangling
/// sentinel): the cons is off-heap there, which is the invariant.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
pub fn addr_in_current_arena(addr: usize) -> bool {
    let arena = current_arena_ptr();
    if arena.is_null() || arena == copy_into_sentinel() {
        return false;
    }
    crate::arena_kernel::region_owns_addr_via_ptr(arena, addr)
}

/// Cached `DREAMVM_GC_LEAK_POISON` gate. The store-site off-heap checker
/// ([`Term::first_arena_resident`] callers) reads this once so it is a single
/// relaxed load on the hot path when the diagnostic is off -- the registry it
/// consults is only populated under the same flag, so the walk is pure overhead
/// otherwise.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
pub fn leak_poison_enabled() -> bool {
    use std::sync::OnceLock;
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("DREAMVM_GC_LEAK_POISON").is_some())
}

/// RAII guard that forces every `Term::cons` on the calling thread into
/// heap-independent off-heap storage for the guard's scope, restoring the
/// prior arena on drop.
///
/// Module literals (`convert_etf_to_term`'s cons chains, `binary_to_term` of a
/// term destined for long-lived Rust state, etc.) must NOT land in a process's
/// collectable young `Region`: they are owned by a Rust structure (the loaded
/// `DreamModule`'s literal table) that outlives -- and is never traced by -- any
/// process's GC. When lowering / decoding runs INSIDE a process slot (an
/// autoload triggered mid-execution installs that process's arena as
/// `current_arena`), a naive `Term::cons` would bump the running process's
/// region; the next collection then reclaims those cells out from under the
/// module, and a later read of the literal (e.g. the `ets:new(_, Opts)` options
/// list) dereferences a freed cell. Wrapping the literal build in an
/// `OffHeapScope` forces detached, non-moving storage, which is OTP's own
/// "literals live in a separate non-moving literal area" arrangement
/// (`erts_garbage_collect_literals`).
pub struct OffHeapScope {
    prev: *mut (),
    #[cfg(feature = "unsafe-arena")]
    prev_owner: Option<Weak<()>>,
    #[cfg(feature = "unsafe-arena")]
    prev_alloc: YoungAllocState,
    /// arc A: previous atomic-box mode, restored on drop.
    prev_atomic: bool,
}

impl OffHeapScope {
    /// Enter an off-heap literal-build scope. Every `Term::cons` until the guard
    /// drops allocates heap-independent storage. With the arena representation,
    /// cons cells and boxed payloads use atomic (`Arc`) ownership because
    /// off-heap terms such as module literals and table values can be shared
    /// across scheduler threads.
    #[inline]
    pub fn enter() -> OffHeapScope {
        let prev = CURRENT_ARENA.with(|c| c.replace(copy_into_sentinel()));
        #[cfg(feature = "unsafe-arena")]
        let prev_owner = CURRENT_ARENA_OWNER.with(|owner| owner.borrow_mut().take());
        #[cfg(feature = "unsafe-arena")]
        let prev_alloc = YoungAllocState::capture();
        #[cfg(feature = "unsafe-arena")]
        clear_young_alloc_cap();
        let prev_atomic = crate::tagged::set_alloc_atomic(true);
        OffHeapScope {
            prev,
            #[cfg(feature = "unsafe-arena")]
            prev_owner,
            #[cfg(feature = "unsafe-arena")]
            prev_alloc,
            prev_atomic,
        }
    }
}

impl Drop for OffHeapScope {
    #[inline]
    fn drop(&mut self) {
        #[cfg(feature = "unsafe-arena")]
        let previous_is_live = self
            .prev_owner
            .as_ref()
            .is_none_or(|owner| owner.strong_count() != 0);
        CURRENT_ARENA.with(|c| c.set(self.prev));
        #[cfg(feature = "unsafe-arena")]
        CURRENT_ARENA_OWNER.with(|owner| {
            *owner.borrow_mut() = if previous_is_live {
                self.prev_owner.take()
            } else {
                None
            };
        });
        #[cfg(feature = "unsafe-arena")]
        if previous_is_live {
            self.prev_alloc.restore();
        } else {
            CURRENT_ARENA.with(|arena| arena.set(std::ptr::null_mut()));
            clear_young_alloc_cap();
        }
        crate::tagged::set_alloc_atomic(self.prev_atomic);
    }
}

/// RAII guard that marks the calling thread as inside a copy-into scope and
/// restores the prior arena on drop (even on a panic during the copy), so
/// nested `copy_into` calls -- and a `copy_into` nested inside a scheduler slot
/// -- compose correctly.
struct CurrentArena {
    prev: *mut (),
    #[cfg(feature = "unsafe-arena")]
    prev_owner: Option<Weak<()>>,
    #[cfg(feature = "unsafe-arena")]
    prev_alloc: YoungAllocState,
}

impl CurrentArena {
    /// Enter a copy-into scope targeting `_dest`. Returns a guard that restores
    /// the prior arena state on drop.
    ///
    /// A region destination temporarily replaces the scheduler's current arena.
    /// A current destination preserves the installed process region, while the
    /// feature-off path uses a non-null sentinel to mark the nested scope.
    #[inline]
    fn enter(dest: &mut Arena<'_>) -> CurrentArena {
        // Decide what to install for the copy's duration:
        //
        // - A real destination region ([`Arena::for_region`], non-null `dest`):
        //   install it so `cons_alloc`
        //   inside `deep_copy_word` bumps the target process's `Region`.
        // - No explicit destination (`Arena::current`, null `dest`): under the
        //   flip, KEEP whatever arena is currently installed (the running
        //   process's region, or null -> the `Box` fallback for an out-of-slot
        //   copy). Without the arena collector, install the non-null sentinel
        //   used by the scope-restoration tests.
        #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
        let to_install = if dest.dest.is_null() {
            current_arena_ptr()
        } else {
            dest.dest
        };
        #[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
        let to_install = if dest.dest.is_null() {
            copy_into_sentinel()
        } else {
            dest.dest
        };
        let prev = CURRENT_ARENA.with(|c| c.replace(to_install));
        #[cfg(feature = "unsafe-arena")]
        let prev_owner = CURRENT_ARENA_OWNER.with(|owner| {
            let mut owner = owner.borrow_mut();
            if dest.dest.is_null() {
                owner.clone()
            } else {
                owner.take()
            }
        });
        #[cfg(feature = "unsafe-arena")]
        let prev_alloc = YoungAllocState::capture();
        #[cfg(feature = "unsafe-arena")]
        if !dest.dest.is_null() {
            clear_young_alloc_cap();
        }
        CurrentArena {
            prev,
            #[cfg(feature = "unsafe-arena")]
            prev_owner,
            #[cfg(feature = "unsafe-arena")]
            prev_alloc,
        }
    }
}

impl Drop for CurrentArena {
    #[inline]
    fn drop(&mut self) {
        #[cfg(feature = "unsafe-arena")]
        let previous_is_live = self
            .prev_owner
            .as_ref()
            .is_none_or(|owner| owner.strong_count() != 0);
        #[cfg(not(feature = "unsafe-arena"))]
        let previous_is_live = true;
        CURRENT_ARENA.with(|arena| {
            arena.set(if previous_is_live {
                self.prev
            } else {
                std::ptr::null_mut()
            })
        });
        #[cfg(feature = "unsafe-arena")]
        CURRENT_ARENA_OWNER.with(|owner| {
            *owner.borrow_mut() = if previous_is_live {
                self.prev_owner.take()
            } else {
                None
            };
        });
        #[cfg(feature = "unsafe-arena")]
        if previous_is_live {
            self.prev_alloc.restore();
        } else {
            clear_young_alloc_cap();
        }
    }
}

impl Term {
    /// Copy this term into a specified destination [`Arena`], returning the
    /// independent copy.
    ///
    /// A term crossing a process or storage boundary must not retain pointers
    /// into the source process's collectable heap. This operation is DREAM's
    /// equivalent of OTP's `copy_struct`: it copies the complete value into the
    /// selected destination while preserving immutable off-heap sharing where
    /// that is safe. Compound traversal uses an explicit worklist, so accepted
    /// term depth does not consume the native call stack.
    ///
    /// With `unsafe-arena` enabled, cons cells are copied into `dest`. Without
    /// it, terms use independently owned cells and this operation has the same
    /// observable value semantics as [`Clone::clone`]. Immediate terms are
    /// copied directly in either configuration.
    #[inline]
    pub fn copy_into(&self, dest: &mut Arena<'_>) -> Term {
        // Immediate fast path -- OTP's `is_immed(obj)` short-circuit in
        // `copy_object_x` (`erts/emulator/beam/copy.c:54`): an immediate term
        // (small int / nil / non_value -- and, in DREAM's boxed-identity layout,
        // anything that is not a heap word) copies as a bare word with NO
        // destination-arena setup and NO deep copy. Skipping `CurrentArena::enter`
        // here avoids a thread-local read+replace + RAII restore on every
        // immediate message (gen_server reply tokens, counters, the ring token),
        // which the message path pays per send. The bare-word result is
        // independent by construction (no heap payload to share), so this is
        // identical to the full path for immediates in both collector modes.
        if !crate::tagged::is_heap_word(self.raw_word()) {
            #[cfg(feature = "test-observability")]
            crate::storage_observation::record_immediate_copy_root();
            return Term::from_raw_word(self.raw_word());
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        self.pin_legacy_writables_for_escape();
        #[cfg(feature = "test-observability")]
        let _observation = {
            let (request, mode) = dest.copy_observation();
            crate::storage_observation::CopyIntoObservationGuard::enter(request, mode)
        };
        let _scope = CurrentArena::enter(dest);
        // In the independently-owned representations, Clone structurally copies
        // the complete graph. Behaviour-identical to `self.clone()`.
        #[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
        {
            self.clone()
        }
        // With the arena collector, cons `Clone` is a word
        // copy (sharing), so `copy_into` can NOT be `self.clone()` -- that would
        // share cells across the process/arena boundary (a cross-process pointer
        // into a collectable heap).
        // It must DEEP-COPY the complete compound graph into the destination
        // arena. The `CurrentArena::enter(dest)` scope installs `dest`'s
        // `Region` pointer so `cons_alloc` inside `deep_copy_word` bumps `dest`.
        #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
        {
            // arc A: a copy INTO the off-heap form is shared cross-thread, so its
            // boxes must be atomic (`Arc`); a copy into a process arena stays `Rc`.
            let src = self.raw_word();
            let copy = || Term::from_raw_word(crate::tagged::deep_copy_word(src));
            if dest.is_off_heap() {
                crate::tagged::with_shared_boxes(copy)
            } else {
                copy()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ReprView;

    /// `copy_into` is byte-identical to `clone` under RAII: same term shape,
    /// same element values, an independent spine (dropping the source leaves
    /// the copy intact).
    #[test]
    fn copy_into_equals_clone_under_raii() {
        // Build [10, 20, 30].
        let mut list = Term::nil();
        for n in [30i64, 20, 10] {
            list = Term::cons(Term::int(n), list);
        }

        let mut arena = Arena::current();
        let copied = list.copy_into(&mut arena);
        let cloned = list.clone();

        // The copy and the clone are equal to each other and to the source.
        assert_eq!(copied, cloned);
        assert_eq!(copied, list);

        // The copy is an independent spine: dropping the source leaves it whole.
        drop(list);
        let mut walk = &copied;
        let mut expect = 10i64;
        while let ReprView::Cons(h, t) = walk.view() {
            assert_eq!(h.as_int(), Some(expect));
            expect += 10;
            walk = t;
        }
        assert_eq!(expect, 40);
    }

    /// Immediates copy as a word (no allocation), matching `clone`.
    #[test]
    fn copy_into_immediate_is_word_copy() {
        let mut arena = Arena::current();
        for t in [Term::int(42), Term::nil(), Term::int(-1)] {
            assert_eq!(t.copy_into(&mut arena), t);
        }
    }

    /// Nested `copy_into` composes: the inner scope restores the outer on exit,
    /// and both produce correct copies.
    #[test]
    fn nested_copy_into_composes() {
        let inner_list = Term::cons(Term::int(1), Term::nil());
        let outer_list = Term::cons(Term::int(2), Term::nil());

        let mut outer_arena = Arena::current();
        // Inside the outer copy scope, run an inner copy.
        let outer_copy = {
            let _outer = CurrentArena::enter(&mut outer_arena);
            let mut inner_arena = Arena::current();
            let inner_copy = inner_list.copy_into(&mut inner_arena);
            assert_eq!(inner_copy, inner_list);
            // After the inner scope drops, the outer marker is still set.
            // The feature-off path installs the non-null sentinel. The arena
            // path keeps the current pointer, which is null here because this
            // test is outside a scheduler slot; the fallback still produces an
            // independent copy.
            #[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
            assert!(!current_arena_ptr().is_null());
            outer_list.clone()
        };
        // Outside all scopes the marker is clear again.
        assert!(current_arena_ptr().is_null());
        assert_eq!(outer_copy, outer_list);
    }

    /// The arena guard installs a pointer that `current_arena_ptr` reads back
    /// and restores the no-arena state when dropped.
    #[cfg(feature = "unsafe-arena")]
    #[test]
    #[allow(unsafe_code)]
    fn current_arena_guard_round_trips() {
        use crate::arena_kernel::Region;

        // No arena to start.
        assert!(current_arena_ptr().is_null());

        let mut region = Box::new(Region::new());
        let owner = ArenaOwner::new();
        let region_ptr = (&raw mut *region) as *mut ();
        // SAFETY: `region` outlives the guard.
        let guard = unsafe { enter_current_arena(region_ptr, &owner, usize::MAX) };
        assert_eq!(current_arena_ptr(), region_ptr);

        // Context-OUT: dropping restores null.
        drop(guard);
        assert!(current_arena_ptr().is_null());
        region.bulk_reclaim();
    }

    /// A `copy_into` nested inside a scheduler slot restores the slot's arena
    /// on exit -- the context arena survives a copy-into scope.
    ///
    /// The feature-unified safe-cons path does not dereference the arena, but it
    /// must preserve the same nested-scope restoration contract.
    #[cfg(all(feature = "safe-cons-box", feature = "unsafe-arena"))]
    #[test]
    #[allow(unsafe_code)]
    fn copy_into_restores_scheduler_arena() {
        use crate::arena_kernel::Region;

        let mut region = Box::new(Region::new());
        let owner = ArenaOwner::new();
        let region_ptr = (&raw mut *region) as *mut ();
        // SAFETY: `region` outlives the guard.
        let guard = unsafe { enter_current_arena(region_ptr, &owner, usize::MAX) };

        let list = Term::cons(Term::int(1), Term::nil());
        let mut dest = Arena::current();
        let _ = list.copy_into(&mut dest);

        // The copy-into scope restored the scheduler's arena, not null.
        assert_eq!(current_arena_ptr(), region_ptr);

        drop(guard);
        assert!(current_arena_ptr().is_null());
        region.bulk_reclaim();
    }

    /// Arena-collector counterpart: a real young `Region` is installed as the slot
    /// arena; `copy_into(Arena::current())` keeps it installed and bumps it, and
    /// restores it on exit. Proves the save/restore composes with a live arena.
    ///
    /// `#[cfg_attr(miri, ignore)]`: under the flip cons `Drop` is a TOTAL no-op
    /// so the heap-independent fallback cells this test allocates leak for the
    /// duration of the test. Miri
    /// validates the UB-freedom of the live-flip paths via the `dreamvm-gc`
    /// collector suite (leak-clean there); this test's intentional bounded leak
    /// is not a Miri concern, so we skip it under Miri's strict leak check.
    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[cfg_attr(miri, ignore)]
    #[test]
    #[allow(unsafe_code)]
    fn copy_into_restores_scheduler_arena() {
        use crate::arena_kernel::Region;
        let mut region = Box::new(Region::new());
        let owner = ArenaOwner::new();
        let region_ptr = (&raw mut *region) as *mut ();
        // SAFETY: `region` outlives the guard and is reclaimed after it drops.
        let guard = unsafe { enter_current_arena(region_ptr, &owner, usize::MAX) };

        let list = Term::cons(Term::int(1), Term::nil());
        let mut dest = Arena::current();
        let copy = list.copy_into(&mut dest);
        assert_eq!(copy, list);

        // The scope restored the installed (real) arena, not null.
        assert_eq!(current_arena_ptr(), region_ptr);

        // The cons cells (the original `list`'s two cells: it was built with the
        // arena installed, so they are arena-resident) live in `region`; forget
        // the terms so their no-op Drop is irrelevant and the region owns them.
        drop(guard);
        std::mem::forget(list);
        std::mem::forget(copy);
        region.bulk_reclaim();
        assert!(current_arena_ptr().is_null());
    }

    /// Repro of the trace-message shape: a tuple CONTAINING a list, built in a
    /// "sender" arena, copied into a distinct "receiver" region, read back. The
    /// receiver copy must be value-identical and independent (its interior list
    /// head must be the int, not a dangling boxed). Mirrors `push_with_token`.
    ///
    /// `#[cfg_attr(miri, ignore)]`: the `Box`-RAII tuple boxes built here leak
    /// under the flip's no-op cons `Drop` (SE-6 bounded test leak); Miri's
    /// UB-validation of the live-flip paths is carried by the leak-clean
    /// `dreamvm-gc` collector suite.
    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[cfg_attr(miri, ignore)]
    #[allow(unsafe_code)]
    #[test]
    fn copy_tuple_with_interior_list_into_receiver_region() {
        use crate::ReprView;
        use crate::arena_kernel::Region;

        // "Sender" arena: build `{1, [5]}` with the sender region installed.
        let mut sender = Box::new(Region::new());
        let owner = ArenaOwner::new();
        // SAFETY: `sender` outlives the guard and is reclaimed after it drops.
        let guard =
            unsafe { enter_current_arena((&raw mut *sender) as *mut (), &owner, usize::MAX) };
        let inner = Term::cons(Term::int(5), Term::nil());
        let tup = Term::tuple(vec![Term::int(1), inner]);

        // Copy into the RECEIVER region (the `push_with_token` seam).
        let mut recv = Box::new(Region::new());
        // SAFETY: `copy` is the only term produced in `recv`. It is inspected
        // while `recv` is live, then forgotten before `recv.bulk_reclaim()`.
        let mut dest = unsafe { Arena::for_region(&mut recv) };
        let copy = tup.copy_into(&mut dest);

        // Drop the sender region's cells out from under the original (simulate
        // the sender process exiting / GCing): reclaim the sender region. The
        // receiver copy MUST stay intact (independent).
        drop(guard);
        std::mem::forget(tup);
        let dead_sender = std::mem::replace(&mut sender, Box::new(Region::new()));
        dead_sender.bulk_reclaim();

        // Read back the receiver copy: `{1, [5]}`, interior list head is int 5.
        let ReprView::Tuple(elems) = copy.view() else {
            panic!("receiver copy must be a tuple");
        };
        assert_eq!(elems[0].as_int(), Some(1));
        let (h, t) = elems[1].as_cons().expect("interior list cons");
        assert_eq!(
            h.as_int(),
            Some(5),
            "interior list head must be int 5, not a dangling boxed"
        );
        assert!(t.is_nil());

        std::mem::forget(copy);
        recv.bulk_reclaim();
        sender.bulk_reclaim();
    }
}
