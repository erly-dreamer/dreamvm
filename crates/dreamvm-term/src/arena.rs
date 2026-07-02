//! C4 copying-collector S1 -- the copy-into-arena seam (SAFE, RAII era).
//!
//! # What this is
//!
//! This module pre-wires the destination-targeted term copy that the C4
//! copying collector needs (`docs/design/c4-copying-collector.md` section 3,
//! 5, 8 -- step S1). It introduces two things while cons is STILL RAII /
//! pool-owned:
//!
//! - [`Arena`] -- an opaque handle naming the destination a copy should land
//!   in. In the RAII era there is exactly one thread-local cons pool per
//!   scheduler thread (`cons_pool.rs`), so the destination is implicit and
//!   `Arena` is a zero-sized marker. When S3 flips cons ownership to the
//!   per-process young heap, `Arena` gains a real `&mut ProcessHeap`-shaped
//!   payload and the call sites built on it do not move.
//! - [`Term::copy_into`](crate::Term::copy_into) -- a term copy that targets a
//!   *specified* `Arena`, by setting the [`current_arena`](CurrentArena)
//!   thread-local for the duration of the copy and then performing the normal
//!   RAII `clone`. Because `cons_alloc` already routes through the
//!   thread-local pool, under RAII `copy_into` is **behaviourally identical to
//!   `clone`** -- it lands green by construction. The current-arena thread-local
//!   is the seam section 5 specifies: the place `Term::cons` will consult to
//!   pick the destination young heap once the flip lands.
//!
//! # Why a thread-local destination (not a `&mut` parameter to `cons`)
//!
//! Section 5 of the design: `Term::cons` has no `&ProcessHeap` in scope, and
//! its signature must not change (every cons site in the interpreter calls it
//! bare). The slab pool already dodged this with a thread-local pool; the
//! collector keeps the thread-local seam but carries a *destination arena*
//! handle instead of an anonymous per-thread pool. A process runs on one
//! scheduler thread at a time (`ProcessHeap` is `Send + !Sync`), so the
//! current arena is set on context-in / a copy scope and cleared on the way
//! out, and every `Term::cons` during that scope lands in the right place.
//!
//! # S1 is green by construction
//!
//! Under RAII the destination is always the calling thread's one pool, so
//! setting `current_arena` changes nothing observable: `copy_into` allocates
//! exactly where `clone` does. The cross-boundary copy sites (message send,
//! ETS store/read, cross-scheduler transient) routed through `copy_into` here
//! therefore behave byte-for-byte as the `clone()`s they replace. The value of
//! the routing is forward-looking: when S3 makes `copy_into`'s body a real
//! arena-copy and cons `Drop` a no-op, the change is to `copy_into`'s body
//! ALONE, not a hunt across the codebase for every cross-boundary copy.

use std::cell::Cell;
use std::ptr::NonNull;

use crate::term::Term;

/// A destination-arena handle: where a [`Term::copy_into`](crate::Term::copy_into)
/// should allocate the copied term's cons cells.
///
/// In the RAII / pool era (S1) there is one thread-local cons pool per
/// scheduler thread, so the destination is implicit and `Arena` carries no
/// state -- it is a zero-sized marker that names "the current thread's cons
/// arena". When the C4 flip (S3) lands, `Arena` gains the real per-process
/// young-heap payload; the call sites that take `&mut Arena` do not change
/// shape.
///
/// Obtain one with [`Arena::current`] (the calling thread's arena) at a
/// cross-boundary copy site; pass `&mut` it to `copy_into`.
#[derive(Debug, Default)]
pub struct Arena {
    /// The destination `Region` a `copy_into` targeting this `Arena` should bump
    /// (type-erased `*mut ()`; `dreamvm-term` is layer 4 and cannot name the
    /// layer-6 `Region`). Null means "the calling thread's current arena" -- the
    /// RAII-era / no-explicit-destination marker [`Arena::current`] produces.
    ///
    /// A real destination ([`Arena::for_region`]) is the C4 flip's
    /// copy-into-the-RECEIVER's-arena seam (design section 3.1 / 9.4): a message
    /// crossing into a process's mailbox is copied into THAT process's young
    /// `Region`, not the sender's, so the sender can GC independently. Under the
    /// flip-OFF builds the pointer is never dereferenced (the body is
    /// `self.clone()`), so it is inert.
    dest: *mut (),
}

impl Arena {
    /// The calling thread's current cons arena.
    ///
    /// In the RAII era this is the thread-local cons pool (there is exactly
    /// one), so the handle is a marker. Under the C4 flip it means "copy into
    /// whatever arena is installed on this thread" -- used for a copy where the
    /// destination is the running process itself (or, in the RAII fallback,
    /// where there is no per-process arena). A cross-process copy into a
    /// *specific* receiver uses [`Arena::for_region`].
    #[inline]
    pub fn current() -> Arena {
        Arena {
            dest: std::ptr::null_mut(),
        }
    }

    /// An `Arena` naming a specific destination `Region` by its type-erased
    /// pointer (from `ProcessHeap::young_region_ptr`). The C4 flip's
    /// copy-into-the-receiver seam: `push_with_token` / `ets:insert` build this
    /// from the *target* process / table arena so `copy_into` lands the
    /// independent copy in the right heap (design section 3.1, 9.4).
    ///
    /// In the flip-OFF builds the pointer is inert -- `copy_into`'s body is
    /// `self.clone()` and never reads it -- so this is behaviourally identical to
    /// [`Arena::current`] until the flip is on.
    #[inline]
    pub fn for_region(dest: *mut ()) -> Arena {
        Arena { dest }
    }

    /// An `Arena` naming the heap-independent, table-owned `Box`-RAII cons form
    /// -- NOT any process's collectable `Region`. The C4 off-heap seam (design
    /// section 3.3): ETS / persistent_term store terms here so a process GC can
    /// never relocate or reclaim them out from under the table. Under the flip
    /// this forces `cons_alloc`'s `Box` fallback even when a process arena is
    /// installed (the running process's region must NOT own a table's cells).
    /// Under flip-OFF it is `clone` (the pool/`Box` path), the current behaviour.
    #[inline]
    pub fn off_heap() -> Arena {
        Arena {
            dest: copy_into_sentinel(),
        }
    }

    /// arc A: true when this arena is the heap-independent, table-owned off-heap
    /// form ([`Arena::off_heap`]). Terms copied here are SHARED cross-thread
    /// (ETS / persistent_term / cross-scheduler transient / detach), so their boxes
    /// must be atomically (`Arc`) refcounted.
    // Only the refcounting flip's `copy_into` consults this (to choose atomic
    // vs non-atomic boxes for cross-thread-shared off-heap copies); gated to
    // that build so the RAII flip doesn't carry it as dead code.
    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[inline]
    pub(crate) fn is_off_heap(&self) -> bool {
        self.dest == copy_into_sentinel()
    }
}

thread_local! {
    /// The arena `Term::cons` will allocate into once the C4 ownership flip
    /// (S3b) lands. Holds a type-erased pointer to the running process's young
    /// `Region` (the GC owns the concrete type; `dreamvm-term` is layer 4 and
    /// cannot name it, so the pointer is opaque here). Null when no process slot
    /// is active and outside any [`Term::copy_into`](crate::Term::copy_into)
    /// scope -- the default RAII pool path.
    ///
    /// # Inert with the flip OFF (S3a)
    ///
    /// `cons_alloc` does NOT consult this pointer yet (`tagged.rs` routes every
    /// cons allocation through the thread-local slab pool). So setting it on
    /// context-in via [`set_current_arena`] is **inert** -- it changes nothing
    /// observable about where cons cells land. It exists so that WHEN S3b wires
    /// `Term::cons` to consult it, the running process's arena is already
    /// installed at every cons site in the interpreter hot path. This is the
    /// scheduler arena seam `docs/design/c4-copying-collector.md` section 5
    /// specifies and the S3-BLOCKED analysis (section 8) found was never built.
    static CURRENT_ARENA: Cell<*mut ()> = const { Cell::new(std::ptr::null_mut()) };

    /// Allocation-pressure soft cap on the running process's young cons
    /// `Region`, in cells (K3 alloc-pressure trigger). The scheduler publishes
    /// the running process's `young_limit` here at context-IN
    /// (`set_young_alloc_cap`); the arena `cons_alloc` path bumps
    /// [`YOUNG_ALLOC_COUNT`] on every in-slot cons and trips [`ALLOC_PRESSURE`]
    /// when the count reaches this cap. `0` means "no cap installed" (outside a
    /// process slot, or the snapshot collector where cons does not bump the
    /// arena) and disables the trip entirely.
    static YOUNG_ALLOC_CAP: Cell<usize> = const { Cell::new(0) };

    /// Cons cells bumped into the current process's young `Region` since the
    /// cap was last (re)installed. An O(1) running counter so the per-cons
    /// pressure test never re-walks the region's slabs. Reset to zero on
    /// context-IN and after every collection (`set_young_alloc_cap`), so it
    /// tracks the CURRENT young region's occupancy, not a lifetime total.
    static YOUNG_ALLOC_COUNT: Cell<usize> = const { Cell::new(0) };

    /// Set once the young region's cell count reaches [`YOUNG_ALLOC_CAP`]
    /// mid-slot (K3 alloc-pressure). The interpreter's dispatch loop polls
    /// [`young_alloc_pressure`] at its reduction-boundary check and forces an
    /// early yield when it is set, so the scheduler's slot-boundary GC fires
    /// immediately and bounds the young generation -- the DREAM analogue of C
    /// BEAM running `erts_garbage_collect` from the `test_heap`/`HAlloc`
    /// overflow path (`erl_gc.c`, driven by `beam_common.c`'s heap-need check)
    /// rather than waiting on the reduction budget.
    static ALLOC_PRESSURE: Cell<bool> = const { Cell::new(false) };
}

/// Publish the running process's young-generation soft cap (in cons cells) for
/// the mid-slot allocation-pressure trigger, resetting the per-slot bump count
/// and clearing any stale pressure flag (K3 alloc-pressure).
///
/// The scheduler calls this at context-IN (and the GC re-arms it after a
/// collection) with `ProcessHeap::young_limit()`. With the cap installed, the
/// arena `cons_alloc` path counts in-slot cons allocations and trips
/// [`young_alloc_pressure`] once the count reaches the cap. Passing `0`
/// disables the trip (no process slot, or the snapshot collector where cons
/// does not bump the arena).
#[inline]
pub fn set_young_alloc_cap(cap: usize) {
    YOUNG_ALLOC_CAP.with(|c| c.set(cap));
    YOUNG_ALLOC_COUNT.with(|c| c.set(0));
    ALLOC_PRESSURE.with(|c| c.set(false));
}

/// Clear the young-generation soft cap and pressure flag (context-OUT).
///
/// Restores the no-cap state so a `Term::cons` outside a process slot does not
/// trip the pressure flag. Paired with [`set_young_alloc_cap`].
#[inline]
pub fn clear_young_alloc_cap() {
    YOUNG_ALLOC_CAP.with(|c| c.set(0));
    YOUNG_ALLOC_COUNT.with(|c| c.set(0));
    ALLOC_PRESSURE.with(|c| c.set(false));
}

/// Account one in-slot arena cons allocation against the young soft cap,
/// tripping [`ALLOC_PRESSURE`] when the running count reaches the cap (K3
/// alloc-pressure). Called from `cons_alloc`'s arena branch on every in-slot
/// cons. O(1): a single counter increment and compare, no region walk.
///
/// A no-op when no cap is installed (cap `0`): outside a process slot, and
/// under the snapshot collector where cons does not bump the arena.
///
/// Gated to the arena cons path (`unsafe-arena`, no `safe-cons-box`): that is
/// its only caller, and the snapshot/box builds never bump the arena so they
/// never account against the cap.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
#[inline]
pub(crate) fn account_young_alloc() {
    let cap = YOUNG_ALLOC_CAP.with(Cell::get);
    if cap == 0 {
        return;
    }
    let count = YOUNG_ALLOC_COUNT.with(|c| {
        let n = c.get() + 1;
        c.set(n);
        n
    });
    if count >= cap {
        ALLOC_PRESSURE.with(|c| c.set(true));
    }
}

/// Whether the running process has crossed its young-generation soft cap
/// mid-slot and should yield so the slot-boundary GC bounds its young gen (K3
/// alloc-pressure). Polled by the interpreter's reduction-boundary yield check.
#[inline]
pub fn young_alloc_pressure() -> bool {
    ALLOC_PRESSURE.with(Cell::get)
}

/// A non-null sentinel used by the [`Term::copy_into`](crate::Term::copy_into)
/// scope guard when there is no real `Region` to install (the RAII era / a
/// copy with no scheduler-set arena in scope). It marks "inside a copy-into
/// scope" for the presence check without pointing at any real arena -- it is
/// never dereferenced (the flip is OFF; `cons_alloc` ignores the arena).
#[inline]
pub(crate) fn copy_into_sentinel() -> *mut () {
    NonNull::<()>::dangling().as_ptr()
}

/// Install `arena` as the calling scheduler thread's current process arena.
///
/// Called by the scheduler at context-IN (`dreamvm-sched`'s run loop) with the
/// running process's young `Region` pointer, so that every `Term::cons` during
/// the slot lands in that process's arena once the S3b flip wires
/// `cons_alloc` to consult it. Paired with [`clear_current_arena`] at
/// context-OUT.
///
/// # Inert with the flip OFF
///
/// In the S3a state the cons path does not read this, so the call is a pure
/// thread-local write with no behavioural effect -- the seam is in place,
/// dormant, exactly as the S1 `copy_into` marker is.
///
/// # Pointer discipline
///
/// `arena` is a type-erased pointer to a `Region` the *caller* owns for the
/// duration of the slot (it lives on the process's `ProcessHeap`, borrowed
/// `&mut` exclusively by this scheduler thread -- `ProcessHeap` is `Send +
/// !Sync`). The thread-local borrows it for the slot; the scheduler MUST
/// [`clear_current_arena`] before the borrow ends. The pointer is never
/// dereferenced here (the flip is OFF); S3b adds the deref behind the same
/// `Send + !Sync` exclusivity.
#[inline]
pub fn set_current_arena(arena: *mut ()) {
    CURRENT_ARENA.with(|c| c.set(arena));
}

/// Clear the calling scheduler thread's current process arena (context-OUT).
///
/// Restores the null / no-arena state so a `Term::cons` outside a process slot
/// (BIF setup, loader literals, the test harness) sees no arena -- the
/// no-arena `Box`-RAII fallback the design (section 5) specifies for S3b. In
/// the S3a state this is inert (nothing reads the arena).
#[inline]
pub fn clear_current_arena() {
    CURRENT_ARENA.with(|c| c.set(std::ptr::null_mut()));
}

/// The calling thread's current process arena pointer, or null if none is set.
///
/// Exposed for the scheduler-seam survival test (S3a) and for S3b's
/// `cons_alloc` to consult. Returns the exact pointer [`set_current_arena`]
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

/// C9 diagnostic: mark the owner id whose region is about to be freed.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
pub fn set_freeing_owner(owner: u64) {
    FREEING_OWNER.with(|c| c.set(owner));
}

/// C9 diagnostic: clear the freeing-owner tag (restore the untagged sentinel).
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
pub fn clear_freeing_owner() {
    FREEING_OWNER.with(|c| c.set(FREED_OWNER));
}

/// C9 diagnostic: record a freed (poisoned) slab `[base, end)` range, tagged with
/// the current freeing owner, so a per-op scan can attribute a pointer into it as
/// a dangling cross-process reference even after the owner exited.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
pub fn record_freed_range(base: usize, end: usize) {
    let owner = FREEING_OWNER.with(|c| c.get());
    foreign_registry::record_freed(owner, base, end);
}

/// C9 diagnostic: record the live young-region slab `ranges` owned by process
/// `owner_id` (called by the scheduler at context-in / post-GC). Replaces any
/// prior ranges for that owner. See [`addr_foreign_owner`].
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
pub fn record_owner_ranges(owner_id: u64, ranges: &[(usize, usize)]) {
    foreign_registry::set_owner_ranges(owner_id, ranges);
}

/// C9 diagnostic: classify `addr` against the region registry, relative to
/// `self_id`. Returns `Some((owner, freed))` when `addr` is a dangling cross-
/// process pointer -- either a LIVE region owned by a process other than
/// `self_id` (`freed=false`), or an already-FREED region (`freed=true`, with the
/// freeing owner's id). `None` when `addr` is owned by `self_id`'s own LIVE
/// region or is off-heap (`Box`-RAII, in no registered region).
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
/// Like the rest of the C9 registry it is meaningful only when the owner ranges
/// are populated, i.e. under `DREAMVM_GC_LEAK_POISON`; otherwise the registry is
/// empty and this is always `false`.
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

/// RAII guard that forces every `Term::cons` on the calling thread into the
/// heap-independent off-heap `Box`-RAII (immortal) form for the guard's scope,
/// restoring the prior arena on drop.
///
/// # Why this exists (C4 copying-collector flip, design section 5)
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
/// `OffHeapScope` forces the `Box`-RAII immortal form -- the OTP-faithful
/// "literals live in a separate non-moving literal area"
/// (`erts_garbage_collect_literals`) behaviour (design section 5).
///
/// Inert with the flip OFF: `cons_alloc` does not consult the arena, so this is
/// a pure thread-local write/restore with no behavioural effect.
pub struct OffHeapScope {
    prev: *mut (),
    /// arc A: previous atomic-box mode, restored on drop.
    prev_atomic: bool,
}

impl OffHeapScope {
    /// Enter an off-heap literal-build scope. Every `Term::cons` until the guard
    /// drops allocates the immortal `Box`-RAII form; arc A: every boxed PAYLOAD
    /// allocates the ATOMIC (`Arc`) form too -- off-heap terms (module literals,
    /// table storage) are SHARED cross-thread, so their non-atomic-`Rc` counterparts
    /// would race (an ASan-confirmed UAF on module literals).
    #[inline]
    pub fn enter() -> OffHeapScope {
        let prev = CURRENT_ARENA.with(|c| c.replace(copy_into_sentinel()));
        let prev_atomic = crate::tagged::set_alloc_atomic(true);
        OffHeapScope { prev, prev_atomic }
    }
}

impl Drop for OffHeapScope {
    #[inline]
    fn drop(&mut self) {
        CURRENT_ARENA.with(|c| c.set(self.prev));
        crate::tagged::set_alloc_atomic(self.prev_atomic);
    }
}

/// RAII guard that marks the calling thread as inside a copy-into scope and
/// restores the prior arena on drop (even on a panic during the copy), so
/// nested `copy_into` calls -- and a `copy_into` nested inside a scheduler slot
/// -- compose correctly.
struct CurrentArena {
    prev: *mut (),
}

impl CurrentArena {
    /// Enter a copy-into scope targeting `_dest`. Returns a guard that restores
    /// the prior arena state on drop.
    ///
    /// `_dest` is unused in the RAII era (the destination is the thread's one
    /// pool); it is threaded through so the signature is the S3b-ready shape --
    /// when `Arena` carries a real heap, this guard installs its `Region`
    /// pointer instead of the sentinel. For now it installs a non-null sentinel
    /// so the presence check is satisfied without naming a real arena.
    #[inline]
    fn enter(dest: &mut Arena) -> CurrentArena {
        // Decide what to install for the copy's duration:
        //
        // - A real destination region ([`Arena::for_region`], non-null `dest`):
        //   install it -- the C4 copy-into-the-RECEIVER seam, so `cons_alloc`
        //   inside `deep_copy_word` bumps the target process's `Region`.
        // - No explicit destination (`Arena::current`, null `dest`): under the
        //   flip, KEEP whatever arena is currently installed (the running
        //   process's region, or null -> the `Box` fallback for an out-of-slot
        //   copy); under flip-OFF, install the non-null sentinel to mark "inside
        //   a copy scope" (the S1 marker the RAII-era tests assert on).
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
        CurrentArena { prev }
    }
}

impl Drop for CurrentArena {
    #[inline]
    fn drop(&mut self) {
        CURRENT_ARENA.with(|c| c.set(self.prev));
    }
}

impl Term {
    /// Copy this term into a specified destination [`Arena`], returning the
    /// arena-resident copy.
    ///
    /// This is the C4 copying collector's cross-boundary copy primitive
    /// (`docs/design/c4-copying-collector.md` section 3.1 -- OTP's
    /// `copy_struct`): a term crossing a process / table boundary is copied
    /// into the *destination's* arena, not shared as a pointer into the
    /// source's (collectable, relocatable) heap. Message send copies into the
    /// receiver's arena; ETS copies into a table-owned arena on insert and back
    /// into the reader's arena on lookup; cross-scheduler send copies into a
    /// transient form.
    ///
    /// # S1 behaviour (RAII era)
    ///
    /// While cons is RAII / pool-owned, the destination is always the calling
    /// thread's one cons pool, so `copy_into` is **behaviourally identical to
    /// [`clone`](Clone::clone)** -- it deep-copies the cons spine into the same
    /// thread-local pool `clone` targets, with boxed payloads cloned as they
    /// are today (they are not arena-resident; section 4.4). The
    /// [`current_arena`](CURRENT_ARENA) thread-local is set for the copy's
    /// duration so the seam is in place; under RAII it changes nothing
    /// observable. When S3 flips cons ownership, this body becomes a real
    /// arena-copy that bumps `dest`'s young heap, and every call site here is
    /// already pointing at the right destination.
    #[inline]
    pub fn copy_into(&self, dest: &mut Arena) -> Term {
        // Immediate fast path -- OTP's `is_immed(obj)` short-circuit in
        // `copy_object_x` (`erts/emulator/beam/copy.c:54`): an immediate term
        // (small int / nil / non_value -- and, in DREAM's boxed-identity layout,
        // anything that is not a heap word) copies as a bare word with NO
        // destination-arena setup and NO deep copy. Skipping `CurrentArena::enter`
        // here avoids a thread-local read+replace + RAII restore on every
        // immediate message (gen_server reply tokens, counters, the ring token),
        // which the message path pays per send. The bare-word result is
        // independent by construction (no heap payload to share), so this is
        // byte-identical to the full path for immediates under BOTH flip states.
        if !crate::tagged::is_heap_word(self.raw_word()) {
            return Term::from_raw_word(self.raw_word());
        }
        let _scope = CurrentArena::enter(dest);
        // Under RAII (default / safe-cons-box) the clone routes cons allocation
        // through the thread-local pool (== `dest`'s arena, there being one per
        // thread); boxed payloads clone in place. Behaviour-identical to
        // `self.clone()`.
        #[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
        {
            self.clone()
        }
        // Under the C4 copying-collector flip (C2, SE-5) cons `Clone` is a word
        // copy (sharing), so `copy_into` can NOT be `self.clone()` -- that would
        // share cells across the process/arena boundary (a cross-process pointer
        // into a collectable heap, the exact hazard design section 3 forbids).
        // It must DEEP-COPY the cons spine into the destination arena. The
        // `CurrentArena::enter(dest)` scope installs `dest`'s `Region` pointer
        // (S3b), so `cons_alloc` inside `deep_copy_word` bumps `dest`.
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
            // Flip-OFF: `Arena::current()` installs the non-null sentinel, so the
            // marker is set. Flip-ON: `Arena::current()` keeps the (here null,
            // no-scheduler-arena) installed pointer, so it is null -- the
            // Box-fallback path, which still produces a correct independent copy.
            #[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
            assert!(!current_arena_ptr().is_null());
            outer_list.clone()
        };
        // Outside all scopes the marker is clear again.
        assert!(current_arena_ptr().is_null());
        assert_eq!(outer_copy, outer_list);
    }

    /// The scheduler arena seam (S3a): `set_current_arena` installs a pointer
    /// that `current_arena_ptr` reads back, and `clear_current_arena` restores
    /// the no-arena (null) state. This is the context-IN / context-OUT contract
    /// the scheduler relies on. The pointer is opaque and never dereferenced
    /// here (the flip is OFF), so a dangling sentinel is a valid stand-in for a
    /// real `Region` address.
    #[test]
    fn set_and_clear_current_arena_round_trips() {
        // No arena to start.
        assert!(current_arena_ptr().is_null());

        // Context-IN: install a (stand-in) arena pointer.
        let fake_arena = NonNull::<()>::dangling().as_ptr();
        set_current_arena(fake_arena);
        assert_eq!(current_arena_ptr(), fake_arena);

        // Context-OUT: cleared back to null.
        clear_current_arena();
        assert!(current_arena_ptr().is_null());
    }

    /// A `copy_into` nested inside a scheduler slot restores the slot's arena
    /// on exit -- the context arena survives a copy-into scope.
    ///
    /// Flip-OFF: a dangling stand-in arena is fine (cons never derefs it).
    /// Flip-ON: `copy_into(Arena::current())` KEEPS the installed arena and
    /// `cons_alloc` bumps it, so the installed arena must be a REAL `Region` (a
    /// dangling pointer would be a UAF). Either way the scope must restore the
    /// installed pointer on exit.
    #[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
    #[test]
    fn copy_into_restores_scheduler_arena() {
        let fake_arena = NonNull::<()>::dangling().as_ptr();
        set_current_arena(fake_arena);

        let list = Term::cons(Term::int(1), Term::nil());
        let mut dest = Arena::current();
        let _ = list.copy_into(&mut dest);

        // The copy-into scope restored the scheduler's arena, not null.
        assert_eq!(current_arena_ptr(), fake_arena);

        clear_current_arena();
        assert!(current_arena_ptr().is_null());
    }

    /// Flip-ON counterpart: a real young `Region` is installed as the slot
    /// arena; `copy_into(Arena::current())` keeps it installed and bumps it, and
    /// restores it on exit. Proves the save/restore composes with a live arena.
    ///
    /// `#[cfg_attr(miri, ignore)]`: under the flip cons `Drop` is a TOTAL no-op
    /// (SE-6), so the `Box`-RAII fallback cells this test allocates leak by
    /// design (the bounded, documented test-transient leak, section 9.3.2). Miri
    /// validates the UB-freedom of the live-flip paths via the `dreamvm-gc`
    /// collector suite (leak-clean there); this test's intentional bounded leak
    /// is not a Miri concern, so we skip it under Miri's strict leak check.
    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[cfg_attr(miri, ignore)]
    #[test]
    fn copy_into_restores_scheduler_arena() {
        use crate::arena_kernel::Region;
        let mut region = Box::new(Region::new());
        let region_ptr = (&raw mut *region) as *mut ();
        set_current_arena(region_ptr);

        let list = Term::cons(Term::int(1), Term::nil());
        let mut dest = Arena::current();
        let copy = list.copy_into(&mut dest);
        assert_eq!(copy, list);

        // The scope restored the installed (real) arena, not null.
        assert_eq!(current_arena_ptr(), region_ptr);

        // The cons cells (the original `list`'s two cells: it was built with the
        // arena installed, so they are arena-resident) live in `region`; forget
        // the terms so their no-op Drop is irrelevant and the region owns them.
        clear_current_arena();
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
    #[test]
    fn copy_tuple_with_interior_list_into_receiver_region() {
        use crate::ReprView;
        use crate::arena_kernel::Region;

        // "Sender" arena: build `{1, [5]}` with the sender region installed.
        let mut sender = Box::new(Region::new());
        set_current_arena((&raw mut *sender) as *mut ());
        let inner = Term::cons(Term::int(5), Term::nil());
        let tup = Term::tuple(vec![Term::int(1), inner]);

        // Copy into the RECEIVER region (the `push_with_token` seam).
        let mut recv = Box::new(Region::new());
        let mut dest = Arena::for_region((&raw mut *recv) as *mut ());
        let copy = tup.copy_into(&mut dest);

        // Drop the sender region's cells out from under the original (simulate
        // the sender process exiting / GCing): reclaim the sender region. The
        // receiver copy MUST stay intact (independent).
        clear_current_arena();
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
