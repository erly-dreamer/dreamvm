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
    // Zero-sized in S1. A private unit field keeps `Arena` non-constructible
    // outside this crate except through the named constructors, so the future
    // S3 payload can be added without it ever having been a public tuple/unit
    // struct callers pattern-matched on.
    _private: (),
}

impl Arena {
    /// The calling thread's current cons arena.
    ///
    /// In S1 this is the thread-local cons pool (there is exactly one), so the
    /// handle is a marker. A cross-boundary copy site that has no explicit
    /// destination heap in scope (which is every site in the RAII era) uses
    /// this to name "copy into wherever this thread allocates".
    #[inline]
    pub fn current() -> Arena {
        Arena { _private: () }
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
}

/// A non-null sentinel used by the [`Term::copy_into`](crate::Term::copy_into)
/// scope guard when there is no real `Region` to install (the RAII era / a
/// copy with no scheduler-set arena in scope). It marks "inside a copy-into
/// scope" for the presence check without pointing at any real arena -- it is
/// never dereferenced (the flip is OFF; `cons_alloc` ignores the arena).
#[inline]
fn copy_into_sentinel() -> *mut () {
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
    fn enter(_dest: &mut Arena) -> CurrentArena {
        let prev = CURRENT_ARENA.with(|c| c.replace(copy_into_sentinel()));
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
        let _scope = CurrentArena::enter(dest);
        // Under RAII the clone routes cons allocation through the thread-local
        // pool (== `dest`'s arena, there being one per thread); boxed payloads
        // clone in place. Behaviour-identical to `self.clone()`.
        self.clone()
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
    /// on exit -- the context arena survives a copy-into scope. (Inert with the
    /// flip OFF, but the save/restore discipline must hold for S3b.)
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
}
