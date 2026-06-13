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
    /// The arena `Term::cons` allocates into for the duration of a
    /// [`Term::copy_into`](crate::Term::copy_into) scope. `None` outside any
    /// such scope (the default RAII pool path).
    ///
    /// In S1 this is a presence marker only -- `cons_alloc` already routes to
    /// the thread-local pool, so the value never changes *where* allocation
    /// lands. It exists so the seam is in place: S3 swaps the marker for a real
    /// per-process arena pointer and teaches `cons_alloc` to consult it.
    static CURRENT_ARENA: Cell<bool> = const { Cell::new(false) };
}

/// RAII guard that marks the calling thread as inside a copy-into scope and
/// clears it on drop (even on a panic during the copy). Restores the prior
/// value so nested `copy_into` calls compose correctly.
struct CurrentArena {
    prev: bool,
}

impl CurrentArena {
    /// Enter a copy-into scope targeting `_dest`. Returns a guard that restores
    /// the prior scope state on drop.
    ///
    /// `_dest` is unused in S1 (the destination is the thread's one pool); it
    /// is threaded through so the signature is the S3-ready shape -- when the
    /// arena carries a real heap, this guard installs its pointer.
    #[inline]
    fn enter(_dest: &mut Arena) -> CurrentArena {
        let prev = CURRENT_ARENA.with(|c| c.replace(true));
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
            assert!(CURRENT_ARENA.with(|c| c.get()));
            outer_list.clone()
        };
        // Outside all scopes the marker is clear again.
        assert!(!CURRENT_ARENA.with(|c| c.get()));
        assert_eq!(outer_copy, outer_list);
    }
}
