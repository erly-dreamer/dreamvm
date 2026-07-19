//! Safe, call-scoped stable roots behind the Rustler `Term<'call>` bridge.
//!
//! The arena remains a private implementation substrate: public NIFs use
//! `Term<'call>` and `Env<'call>`, while generated glue owns rooting and return
//! promotion. Remaining codec and term-producing consumers extend that glue
//! without exposing arena mechanics as Rustler API.

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::OnceLock;

const ROOTS_PER_CHUNK: usize = 8;

struct Chunk<T> {
    roots: [OnceLock<T>; ROOTS_PER_CHUNK],
    next: OnceLock<Box<Chunk<T>>>,
}

impl<T> Chunk<T> {
    fn new() -> Self {
        Self {
            roots: std::array::from_fn(|_| OnceLock::new()),
            next: OnceLock::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RootLocation {
    chunk: usize,
    slot: usize,
}

// Non-zero-sized so two simultaneously live call identities have distinct
// addresses. Identity is deliberately local rather than process-global.
struct CallIdentity(#[allow(dead_code)] u8);

struct StableRootArena<T> {
    identity: CallIdentity,
    head: Chunk<T>,
    next_root: Cell<usize>,
    badarg: Cell<bool>,
    // A raw DREAM term is scheduler-local. Keep the generic foundation local
    // too, even when a test payload happens to implement Send + Sync.
    _not_send_sync: PhantomData<Rc<()>>,
}

impl<T> StableRootArena<T> {
    fn new() -> Self {
        Self {
            identity: CallIdentity(0),
            head: Chunk::new(),
            next_root: Cell::new(0),
            badarg: Cell::new(false),
            _not_send_sync: PhantomData,
        }
    }

    fn root(&self, value: T) -> (&T, RootLocation) {
        let index = self.next_root.get();
        let location = RootLocation {
            chunk: index / ROOTS_PER_CHUNK,
            slot: index % ROOTS_PER_CHUNK,
        };
        let mut chunk = &self.head;

        for _ in 0..location.chunk {
            chunk = chunk.next.get_or_init(|| Box::new(Chunk::new()));
        }

        let root = &chunk.roots[location.slot];
        root.set(value)
            .unwrap_or_else(|_| panic!("append-only root slot was already initialized"));
        self.next_root.set(
            index
                .checked_add(1)
                .expect("one call cannot allocate more than usize::MAX roots"),
        );
        (
            root.get().expect("root was initialized immediately above"),
            location,
        )
    }

    fn into_root(self, location: RootLocation) -> T {
        let mut chunk = self.head;

        for _ in 0..location.chunk {
            let Chunk { roots, next } = chunk;
            drop(roots);
            chunk = *next.into_inner().expect("recorded root chunk must exist");
        }

        let Chunk { roots, .. } = chunk;
        roots
            .into_iter()
            .nth(location.slot)
            .and_then(OnceLock::into_inner)
            .expect("recorded root slot must be initialized")
    }

    fn get(&self, location: RootLocation) -> &T {
        let mut chunk = &self.head;
        for _ in 0..location.chunk {
            chunk = chunk
                .next
                .get()
                .expect("a branded handle must name an initialized chunk");
        }
        chunk.roots[location.slot]
            .get()
            .expect("a branded handle must name an initialized root")
    }
}

/// A copyable view of one stable root under a single call brand.
pub(crate) struct RootHandle<'call, T> {
    #[allow(dead_code)] // Read by the representation proofs; promotion uses its slot.
    root: &'call T,
    call_id: &'call CallIdentity,
    location: RootLocation,
    // Invariant in the call lifetime, matching upstream Rustler's Env brand.
    _brand: PhantomData<fn(&'call ()) -> &'call ()>,
    _not_send_sync: PhantomData<Rc<()>>,
}

impl<T> Copy for RootHandle<'_, T> {}

impl<T> Clone for RootHandle<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<'call, T> RootHandle<'call, T> {
    #[allow(dead_code)] // Public-consumer code promotes/rebrands; tests prove stability.
    pub(crate) fn get(self) -> &'call T {
        self.root
    }
}

/// The branded root-creation capability for one call.
pub(crate) struct CallScope<'call, T> {
    arena: &'call StableRootArena<T>,
    _brand: PhantomData<fn(&'call ()) -> &'call ()>,
    _not_send_sync: PhantomData<Rc<()>>,
}

impl<T> Copy for CallScope<'_, T> {}

impl<T> Clone for CallScope<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<'call, T> CallScope<'call, T> {
    pub(crate) fn root(self, value: T) -> RootHandle<'call, T> {
        let (root, location) = self.arena.root(value);
        RootHandle {
            root,
            call_id: &self.arena.identity,
            location,
            _brand: PhantomData,
            _not_send_sync: PhantomData,
        }
    }

    pub(crate) fn same_call(self, other: CallScope<'_, T>) -> bool {
        std::ptr::eq(&self.arena.identity, &other.arena.identity)
    }

    /// Record the sticky exception raised by OTP's `enif_make_badarg`.
    pub(crate) fn mark_badarg(self) {
        self.arena.badarg.set(true);
    }

    /// Whether any encoder raised `badarg` while constructing this call's term.
    pub(crate) fn badarg_marked(self) -> bool {
        self.arena.badarg.get()
    }

    /// Rebrand a handle only when `self` names the same arena.
    ///
    /// This is the safe equivalent of Rustler's same-environment `Term::in_env`
    /// fast path: the target scope supplies the lifetime of the returned
    /// reference, while the source handle contributes only its checked slot.
    pub(crate) fn rebrand(self, handle: RootHandle<'_, T>) -> Option<RootHandle<'call, T>> {
        if !std::ptr::eq(&self.arena.identity, handle.call_id) {
            return None;
        }
        Some(RootHandle {
            root: self.arena.get(handle.location),
            call_id: &self.arena.identity,
            location: handle.location,
            _brand: PhantomData,
            _not_send_sync: PhantomData,
        })
    }
}

/// Selecting more than one return root is a generated-glue invariant error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AlreadyCompleted;

/// A branded sink that selects the root moved out after the call scope closes.
pub(crate) struct Completion<'call, T> {
    call_id: &'call CallIdentity,
    selected: &'call Cell<Option<RootLocation>>,
    _value: PhantomData<fn() -> T>,
    _brand: PhantomData<fn(&'call ()) -> &'call ()>,
    _not_send_sync: PhantomData<Rc<()>>,
}

impl<'call, T> Completion<'call, T> {
    pub(crate) fn promote(&self, handle: RootHandle<'call, T>) -> Result<(), AlreadyCompleted> {
        // Safe construction and the invariant brand make another call's
        // handle unnameable here. Retain the identity check as a local proof
        // assertion in case this private API is refactored later.
        assert!(
            std::ptr::eq(self.call_id, handle.call_id),
            "completion received a root from another call"
        );
        if self.selected.get().is_some() {
            return Err(AlreadyCompleted);
        }
        self.selected.set(Some(handle.location));
        Ok(())
    }
}

/// The lifetime-independent pieces that may leave a completed call scope.
pub(crate) struct ScopeOutcome<R, T> {
    pub(crate) body: R,
    pub(crate) promoted: Option<T>,
}

/// Run one fresh branded call scope.
///
/// `R` is outside the higher-ranked binder, so it cannot contain a handle or
/// borrow tied to `'call`. The completion sink is the only route for a rooted
/// value to leave: after the body returns, the arena consumes itself and moves
/// that selected root into `ScopeOutcome`.
#[allow(dead_code)] // Also imported directly by the compile-fail fixtures.
pub(crate) fn with_call_scope<T, R>(
    body: impl for<'call> FnOnce(CallScope<'call, T>, Completion<'call, T>) -> R,
) -> ScopeOutcome<R, T> {
    let arena = StableRootArena::new();
    let selected = Cell::new(None);
    let body = body(
        CallScope {
            arena: &arena,
            _brand: PhantomData,
            _not_send_sync: PhantomData,
        },
        Completion {
            call_id: &arena.identity,
            selected: &selected,
            _value: PhantomData,
            _brand: PhantomData,
            _not_send_sync: PhantomData,
        },
    );
    let promoted = selected.get().map(|location| arena.into_root(location));
    ScopeOutcome { body, promoted }
}

/// Run one fresh branded call scope while reborrowing an outer call
/// capability under the same brand.
///
/// The explicit capability argument lets `Env<'call>` tie its arena and live
/// process capability to one lifetime without requiring that capability to be
/// `'static`.
pub(crate) fn with_call_scope_and<C: ?Sized, T, R>(
    capability: &C,
    body: impl for<'call> FnOnce(&'call C, CallScope<'call, T>, Completion<'call, T>) -> R,
) -> ScopeOutcome<R, T> {
    let arena = StableRootArena::new();
    let selected = Cell::new(None);
    let body = body(
        capability,
        CallScope {
            arena: &arena,
            _brand: PhantomData,
            _not_send_sync: PhantomData,
        },
        Completion {
            call_id: &arena.identity,
            selected: &selected,
            _value: PhantomData,
            _brand: PhantomData,
            _not_send_sync: PhantomData,
        },
    );
    let promoted = selected.get().map(|location| arena.into_root(location));
    ScopeOutcome { body, promoted }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use dreamvm_term::{ReprView, Term};

    use super::*;

    #[test]
    fn references_stay_stable_across_multiple_chunks() {
        with_call_scope::<String, _>(|scope, _| {
            let first = scope.root("first".to_owned());
            let first_address = std::ptr::from_ref(first.get());
            let mut handles = vec![first];

            for index in 1..(ROOTS_PER_CHUNK * 4 + 3) {
                handles.push(scope.root(format!("root-{index}")));
            }

            assert_eq!(std::ptr::from_ref(first.get()), first_address);
            assert_eq!(first.get(), "first");
            for (index, handle) in handles.iter().copied().enumerate().skip(1) {
                assert_eq!(handle.get().as_str(), format!("root-{index}"));
            }
        });
    }

    #[test]
    fn cloned_scope_keeps_identity_and_a_fresh_scope_does_not() {
        with_call_scope::<usize, _>(|scope, _| {
            let cloned = scope;
            assert!(scope.same_call(cloned));

            with_call_scope::<usize, _>(|fresh, _| {
                assert!(!scope.same_call(fresh));
            });
        });
    }

    #[test]
    fn a_handle_rebrands_only_through_the_same_call_scope() {
        with_call_scope::<String, _>(|scope, _| {
            let rooted = scope.root("same call".to_owned());
            let rebranded = scope.rebrand(rooted).expect("same call");
            assert_eq!(rebranded.get(), "same call");

            with_call_scope::<String, _>(|fresh, _| {
                assert!(fresh.rebrand(rooted).is_none());
            });
        });
    }

    fn backing_address(term: &Term) -> *const () {
        match term.view() {
            ReprView::Binary(bytes) => bytes.as_ptr().cast(),
            ReprView::Cons(head, _) => std::ptr::from_ref(head).cast(),
            ReprView::Map(map) => std::ptr::from_ref(map).cast(),
            other => panic!("test expected a backed term, got {other:?}"),
        }
    }

    fn assert_root_and_promotion_preserve_backing(term: Term) {
        let before = backing_address(&term);
        let outcome = with_call_scope::<Term, _>(move |scope, completion| {
            let rooted = scope.root(term);
            assert_eq!(backing_address(rooted.get()), before);
            completion.promote(rooted).unwrap();
        });
        let promoted = outcome.promoted.expect("selected root must be promoted");
        assert_eq!(backing_address(&promoted), before);
    }

    #[test]
    fn rooting_and_promotion_move_owned_term_graphs_without_rebuilding_them() {
        assert_root_and_promotion_preserve_backing(Term::binary(vec![1, 2, 3, 4]));
        assert_root_and_promotion_preserve_backing(Term::cons(Term::int(1), Term::nil()));
        assert_root_and_promotion_preserve_backing(Term::map_from_pairs(vec![(
            Term::int(1),
            Term::binary(vec![2, 3]),
        )]));
    }

    struct DropProbe(Arc<AtomicUsize>);

    impl Drop for DropProbe {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn promotion_moves_only_the_selected_root_out_of_the_arena() {
        let drops = Arc::new(AtomicUsize::new(0));
        let outcome = with_call_scope::<DropProbe, _>(|scope, completion| {
            let selected = scope.root(DropProbe(Arc::clone(&drops)));
            scope.root(DropProbe(Arc::clone(&drops)));
            scope.root(DropProbe(Arc::clone(&drops)));
            completion.promote(selected).unwrap();
            17
        });

        assert_eq!(outcome.body, 17);
        assert_eq!(drops.load(Ordering::SeqCst), 2);
        drop(outcome);
        assert_eq!(drops.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn panic_drops_every_initialized_root() {
        let drops = Arc::new(AtomicUsize::new(0));
        let result = catch_unwind(AssertUnwindSafe(|| {
            with_call_scope::<DropProbe, _>(|scope, _| {
                for _ in 0..(ROOTS_PER_CHUNK * 3 + 1) {
                    scope.root(DropProbe(Arc::clone(&drops)));
                }
                panic!("body panic");
            });
        }));

        assert!(result.is_err());
        assert_eq!(drops.load(Ordering::SeqCst), ROOTS_PER_CHUNK * 3 + 1);
    }

    #[test]
    fn completion_accepts_one_root() {
        let outcome = with_call_scope::<usize, _>(|scope, completion| {
            let first = scope.root(1);
            let second = scope.root(2);
            completion.promote(first).unwrap();
            assert_eq!(completion.promote(second), Err(AlreadyCompleted));
        });
        assert_eq!(outcome.promoted, Some(1));
    }
}
