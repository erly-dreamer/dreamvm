//! Magic-reference payloads -- the opaque program a compiled object hangs off a
//! real `reference()`.
//!
//! OTP's `ets:match_spec_compile/1`, `re:compile/1`, and
//! `binary:compile_pattern/1` return MAGIC REFERENCES: terms for which
//! `is_reference/1` is `true`, that order/compare/print as ordinary refs, but
//! carry a NIF-internal program (a compiled match-spec, a compiled regex, a
//! compiled Aho-Corasick pattern). OTP implements them as a `_TAG_HEADER_REF`
//! ref plus an associated magic binary (`erts_mk_magic_ref`,
//! `erts/emulator/beam/erl_db.c` / `erl_bif_binary.c`).
//!
//! DREAM models the association directly: a magic ref is a boxed `Ref` whose
//! payload also carries an `Arc<dyn Any + Send + Sync>` -- the compiled program.
//! The ref's `erly_symbols::Ref` identity drives every observable (is_reference,
//! ordering, hashing, printing, ETF encode); the program rides along, opaque,
//! and is dropped with the term unless that payload explicitly publishes a
//! weak same-VM recovery association. The consumer BIF downcasts the payload
//! back to its concrete program type.
//!
//! Per ADR 0013 section 3 (magic refs folded into the narrow-`Term` redesign).
//! The in-term payload slot is chosen over the ADR's alternative `Ref ->
//! program` side table because the opaque program reaches final destruction
//! when its last owning `Arc` edge drops and needs no foundation-tier global
//! mutable state. Weak observers do not retain the program. A hostile program
//! destructor remains subject to the terminal containment and
//! incomplete-resource-release limitation documented on [`MagicPayload`].
//! Most compiled-program payloads therefore become ordinary, payloadless
//! references after an ETF, textual, or cross-VM transfer boundary. Same-VM
//! transfer preserves the exact payload. Foreign transfer publishes the
//! payload's optional weak source-recovery association only after the complete
//! destination candidate validates, then sends an ordinary reference. Sending
//! that reference back through ETF may recover the payload while the original
//! source allocation remains live. Direct inbound transfer deliberately keeps
//! an already External reference External and does not perform recovery.
//! Rustler resource payloads are the deliberate recoverable exception: their
//! owning VM supplies the weak service, so encoded bytes and foreign terms
//! never become owners.

use std::any::Any;
use std::fmt;
use std::sync::Arc;

use crate::Ref;

/// Failure while exposing a magic reference through a representation from
/// which this VM may later recover its opaque payload.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MagicReferenceSaveError {
    /// The payload was paired with a reference other than its stable identity.
    IdentityMismatch,
    /// Another live payload already owns the same reference identity.
    IdentityCollision,
}

impl fmt::Display for MagicReferenceSaveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IdentityMismatch => {
                formatter.write_str("magic payload does not own this reference identity")
            }
            Self::IdentityCollision => {
                formatter.write_str("magic reference identity is already owned")
            }
        }
    }
}

impl std::error::Error for MagicReferenceSaveError {}

/// VM-owned weak recovery service for payload-bearing references.
///
/// The identity domain retains only a [`Weak`] trait object. Consequently,
/// serialized reference bytes never retain either the service or its payload.
#[doc(hidden)]
pub trait MagicReferenceRecovery: Send + Sync {
    /// Recover a currently live payload for this exact VM-local reference.
    fn recover_magic_reference(&self, reference: &Ref) -> Option<MagicPayload>;
}

type MagicReferenceSaveHook =
    fn(&Arc<dyn Any + Send + Sync>, &Ref) -> Result<(), MagicReferenceSaveError>;

/// The opaque compiled program a magic reference carries.
///
/// A type-erased `Arc` over the concrete program (`CompiledRegex`,
/// `CompiledPattern`, a compiled match-spec, ...). `Send + Sync` so a magic ref
/// is as movable across schedulers as any other `Term`. Cloning is an `Arc`
/// refcount bump; the opaque program reaches final destruction when its last
/// owning `Arc` edge drops. Weak observers do not retain the program.
///
/// Final retirement of the `Arc` edge owned by this payload is contained. A
/// hostile program destructor therefore cannot unwind through a `Term` or a
/// VM owner that contains one. Catching that unwind makes no destructor retry
/// or completion promise, so program-owned resources from the unfinished
/// destructor may remain unreleased. An `Arc<T>` independently returned by
/// [`Self::downcast_arc`] has ordinary Rust ownership and its final drop may
/// still unwind.
pub struct MagicPayload {
    opaque: Option<Arc<dyn Any + Send + Sync>>,
    save_hook: Option<MagicReferenceSaveHook>,
}

impl Clone for MagicPayload {
    fn clone(&self) -> Self {
        Self {
            opaque: Some(Arc::clone(self.opaque())),
            save_hook: self.save_hook,
        }
    }
}

impl MagicPayload {
    /// Wrap a concrete compiled program as an opaque magic payload.
    pub fn new<T: Any + Send + Sync>(program: Arc<T>) -> Self {
        Self {
            opaque: Some(program),
            save_hook: None,
        }
    }

    /// Wrap a payload that must publish a weak same-VM recovery association
    /// when its reference identity is serialized.
    #[doc(hidden)]
    pub fn with_save_hook<T: Any + Send + Sync>(
        program: Arc<T>,
        save_hook: MagicReferenceSaveHook,
    ) -> Self {
        Self {
            opaque: Some(program),
            save_hook: Some(save_hook),
        }
    }

    fn opaque(&self) -> &Arc<dyn Any + Send + Sync> {
        self.opaque
            .as_ref()
            .expect("a live magic payload retains its opaque program")
    }

    /// Publish this payload's weak recovery association, when it has one.
    #[doc(hidden)]
    pub fn save_reference(&self, reference: &Ref) -> Result<(), MagicReferenceSaveError> {
        match self.save_hook {
            Some(save) => save(self.opaque(), reference),
            None => Ok(()),
        }
    }

    /// Whether two payload shells retain the exact same program and save hook.
    ///
    /// Transfer uses this only as a release-build invariant that its borrowed
    /// preparation census and consuming traversal paired the same magic locus.
    pub(crate) fn same_shell(&self, other: &Self) -> bool {
        Arc::ptr_eq(self.opaque(), other.opaque())
            && match (self.save_hook, other.save_hook) {
                (None, None) => true,
                (Some(left), Some(right)) => std::ptr::fn_addr_eq(left, right),
                _ => false,
            }
    }

    /// Borrow the program as `&T`, or `None` if it is not a `T`.
    pub fn downcast_ref<T: Any>(&self) -> Option<&T> {
        self.opaque().downcast_ref::<T>()
    }

    /// Clone out the program's `Arc<T>`, or `None` if it is not a `T`. The clone
    /// is an `Arc` refcount bump; the returned handle keeps the program alive
    /// independent of the magic ref it came from.
    pub fn downcast_arc<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        Arc::clone(self.opaque()).downcast::<T>().ok()
    }
}

impl Drop for MagicPayload {
    fn drop(&mut self) {
        let Some(opaque) = self.opaque.take() else {
            return;
        };
        if let Err(panic_payload) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(opaque)))
        {
            core::mem::forget(panic_payload);
        }
    }
}

impl fmt::Debug for MagicPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The program is opaque (a NIF-internal handle in OTP terms); never try
        // to render it.
        f.write_str("MagicPayload(<opaque>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{OffHeapTerm, Term, VmIdentityDomain};
    use std::sync::Weak;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TrackedProgram {
        drops: Arc<AtomicUsize>,
        saves: Arc<AtomicUsize>,
    }

    impl Drop for TrackedProgram {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn track_save(
        opaque: &Arc<dyn Any + Send + Sync>,
        _reference: &Ref,
    ) -> Result<(), MagicReferenceSaveError> {
        opaque
            .downcast_ref::<TrackedProgram>()
            .expect("the test save hook retains its exact program")
            .saves
            .fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    struct HostileProgram {
        drops: Arc<AtomicUsize>,
        panic_payload_drops: Arc<AtomicUsize>,
    }

    struct HostilePanicPayload(Arc<AtomicUsize>);

    impl Drop for HostilePanicPayload {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl Drop for HostileProgram {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
            std::panic::panic_any(HostilePanicPayload(Arc::clone(&self.panic_payload_drops)));
        }
    }

    fn hostile_payload(
        drops: &Arc<AtomicUsize>,
        panic_payload_drops: &Arc<AtomicUsize>,
    ) -> (MagicPayload, Weak<HostileProgram>) {
        let program = Arc::new(HostileProgram {
            drops: Arc::clone(drops),
            panic_payload_drops: Arc::clone(panic_payload_drops),
        });
        let weak = Arc::downgrade(&program);
        (MagicPayload::new(program), weak)
    }

    #[test]
    fn magic_payload_preserves_layout_clone_shell_save_and_downcasts() {
        assert_eq!(core::mem::size_of::<MagicPayload>(), 24);
        assert_eq!(core::mem::align_of::<MagicPayload>(), 8);

        let drops = Arc::new(AtomicUsize::new(0));
        let saves = Arc::new(AtomicUsize::new(0));
        let program = Arc::new(TrackedProgram {
            drops: Arc::clone(&drops),
            saves: Arc::clone(&saves),
        });
        let weak = Arc::downgrade(&program);
        let payload = MagicPayload::with_save_hook(program, track_save);
        let cloned = payload.clone();
        assert!(payload.same_shell(&cloned));
        assert!(payload.downcast_ref::<TrackedProgram>().is_some());
        let downcast = payload
            .downcast_arc::<TrackedProgram>()
            .expect("the exact concrete program downcasts");
        let reference = VmIdentityDomain::new().mint_ref_words(&[1]).unwrap();
        payload.save_reference(&reference).unwrap();
        assert_eq!(saves.load(Ordering::SeqCst), 1);
        drop(payload);
        drop(cloned);
        assert!(weak.upgrade().is_some());
        drop(downcast);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn magic_payload_contains_sole_hostile_final_edge_and_forgets_panic_payload() {
        let drops = Arc::new(AtomicUsize::new(0));
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let (payload, weak) = hostile_payload(&drops, &panic_payload_drops);
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload))).is_ok());
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn independently_downcast_arc_keeps_ordinary_rust_drop_behavior() {
        let drops = Arc::new(AtomicUsize::new(0));
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let (payload, weak) = hostile_payload(&drops, &panic_payload_drops);
        let downcast = payload
            .downcast_arc::<HostileProgram>()
            .expect("the exact hostile program downcasts");
        drop(payload);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert!(weak.upgrade().is_some());

        let panic_payload =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(downcast)))
                .expect_err("an independent Arc has ordinary Rust final-drop behavior");
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
        assert!(weak.upgrade().is_none());
        drop(panic_payload);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn nested_terms_and_off_heap_terms_retire_every_hostile_program() {
        let first_drops = Arc::new(AtomicUsize::new(0));
        let second_drops = Arc::new(AtomicUsize::new(0));
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let (first, first_weak) = hostile_payload(&first_drops, &panic_payload_drops);
        let (second, second_weak) = hostile_payload(&second_drops, &panic_payload_drops);
        let vm = VmIdentityDomain::new();
        let nested = Term::tuple(vec![
            Term::cons(
                Term::magic_reference(vm.mint_ref_words(&[2]).unwrap(), first),
                Term::nil(),
            ),
            Term::map_from_pairs(vec![(
                Term::int(1),
                Term::magic_reference(vm.mint_ref_words(&[3]).unwrap(), second),
            )]),
        ]);
        let detached = OffHeapTerm::detach(&nested);
        drop(nested);
        assert_eq!(first_drops.load(Ordering::SeqCst), 0);
        assert_eq!(second_drops.load(Ordering::SeqCst), 0);
        drop(detached);
        assert_eq!(first_drops.load(Ordering::SeqCst), 1);
        assert_eq!(second_drops.load(Ordering::SeqCst), 1);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
        assert!(first_weak.upgrade().is_none());
        assert!(second_weak.upgrade().is_none());
    }

    #[test]
    fn cross_thread_final_edge_and_outer_unwind_do_not_double_panic() {
        let thread_drops = Arc::new(AtomicUsize::new(0));
        let nested_drops = Arc::new(AtomicUsize::new(0));
        let magic_panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let (thread_payload, thread_weak) =
            hostile_payload(&thread_drops, &magic_panic_payload_drops);
        std::thread::spawn(move || drop(thread_payload))
            .join()
            .expect("the central payload firewall contains the final unwind");
        assert_eq!(thread_drops.load(Ordering::SeqCst), 1);
        assert!(thread_weak.upgrade().is_none());

        struct Outer {
            _term: Term,
            panic_payload_drops: Arc<AtomicUsize>,
        }

        impl Drop for Outer {
            fn drop(&mut self) {
                std::panic::panic_any(HostilePanicPayload(Arc::clone(&self.panic_payload_drops)));
            }
        }

        let outer_panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let (payload, weak) = hostile_payload(&nested_drops, &magic_panic_payload_drops);
        let term = Term::magic_reference(
            VmIdentityDomain::new().mint_ref_words(&[4]).unwrap(),
            payload,
        );
        let panic_payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(Outer {
                _term: term,
                panic_payload_drops: Arc::clone(&outer_panic_payload_drops),
            });
        }))
        .expect_err("the independent outer destructor still unwinds");
        assert_eq!(nested_drops.load(Ordering::SeqCst), 1);
        assert_eq!(magic_panic_payload_drops.load(Ordering::SeqCst), 0);
        assert!(weak.upgrade().is_none());
        drop(panic_payload);
        assert_eq!(outer_panic_payload_drops.load(Ordering::SeqCst), 1);
    }
}
