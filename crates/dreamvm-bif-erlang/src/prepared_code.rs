//! VM-owned state behind `erlang:prepare_loading/2` handles.
//!
//! OTP exposes prepared code as an opaque reference. DREAM likewise mints a
//! canonical reference and stores the validated module image off-heap. The
//! reference generator remains process-wide identity infrastructure; the state
//! named by that reference belongs to one VM through [`PreparedCodeRegistry`].
//!
//! `finish_loading/1` consumes an entry. An abandoned entry is reclaimed when
//! its VM drops. Within a live VM, DREAM still has no reference finalizer, so an
//! entry whose handle becomes unreachable without `finish_loading/1` remains
//! until VM teardown.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_term::Ref;
use erly_symbols::Atom;

/// A prepared, validated module image awaiting `finish_loading/1`.
pub type Prepared = (Atom, Vec<u8>);

/// Prepared loader state owned by one VM and shared by its schedulers.
#[derive(Debug, Default)]
pub struct PreparedCodeRegistry {
    entries: Mutex<HashMap<Ref, Prepared>>,
}

/// Exclusive ownership of one validated `finish_loading/1` input batch.
///
/// A claim removes each distinct handle from the registry while the scheduler
/// runs the serialized code-load transaction. Dropping an uncommitted claim
/// restores every handle. Committing it invalidates the handles after the
/// exact batch has either published or entered OTP's pending-on-load state.
/// Repeated handles retain repeated prepared inputs while owning the one
/// underlying registry entry exactly once.
pub struct PreparedCodeBatchClaim {
    registry: Arc<PreparedCodeRegistry>,
    owned: Vec<(Ref, Prepared)>,
    prepared: Vec<Prepared>,
    committed: bool,
}

impl std::fmt::Debug for PreparedCodeBatchClaim {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreparedCodeBatchClaim")
            .field("prepared", &self.prepared.len())
            .field("committed", &self.committed)
            .finish_non_exhaustive()
    }
}

impl PreparedCodeBatchClaim {
    /// Borrow the complete input list in caller order.
    pub fn prepared(&self) -> &[Prepared] {
        &self.prepared
    }

    /// Consume the prepared handles after the exact batch reaches a durable
    /// success or pending-on-load terminal.
    pub fn commit(mut self) {
        self.committed = true;
    }
}

impl Drop for PreparedCodeBatchClaim {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let mut entries = self
            .registry
            .entries
            .lock()
            .expect("prepared-code registry is not poisoned");
        for (handle, prepared) in self.owned.drain(..) {
            let replaced = entries.insert(handle, prepared);
            assert!(
                replaced.is_none(),
                "an exclusively claimed prepared handle cannot be replaced"
            );
        }
    }
}

impl PreparedCodeRegistry {
    /// Construct an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Stash a validated image under a freshly minted handle.
    ///
    /// # Panics
    ///
    /// Panics if `entries`' `Mutex` is poisoned, i.e. a prior holder of the
    /// lock panicked while holding it.
    pub fn stash(&self, handle: Ref, module: Atom, beam: Vec<u8>) {
        self.entries
            .lock()
            .expect("prepared-code registry is not poisoned")
            .insert(handle, (module, beam));
    }

    /// Read a stashed image without consuming it.
    ///
    /// # Panics
    ///
    /// Panics if `entries`' `Mutex` is poisoned, i.e. a prior holder of the
    /// lock panicked while holding it.
    pub fn peek(&self, handle: &Ref) -> Option<Prepared> {
        self.entries
            .lock()
            .expect("prepared-code registry is not poisoned")
            .get(handle)
            .cloned()
    }

    /// Consume a stashed image.
    ///
    /// # Panics
    ///
    /// Panics if `entries`' `Mutex` is poisoned, i.e. a prior holder of the
    /// lock panicked while holding it.
    pub fn take(&self, handle: &Ref) -> Option<Prepared> {
        self.entries
            .lock()
            .expect("prepared-code registry is not poisoned")
            .remove(handle)
    }

    /// Claim a complete handle batch atomically.
    ///
    /// Missing handles or a handle already owned by another transaction leave
    /// the registry unchanged. Repeated handles are valid input and yield
    /// repeated prepared images, allowing `finish_loading/1` to report OTP's
    /// `{duplicated, Modules}` result. The claim restores all distinct handles
    /// unless its exact transaction commits.
    ///
    /// # Panics
    ///
    /// Panics if `entries`' `Mutex` is poisoned, i.e. a prior holder of the
    /// lock panicked while holding it. Also panics (as an internal invariant
    /// violation, not a reachable input error) if a handle already confirmed
    /// present via `contains_key` disappears before the subsequent `remove`.
    /// The single `entries` lock held for the whole call makes that impossible.
    pub fn claim_many(self: &Arc<Self>, handles: &[Ref]) -> Option<PreparedCodeBatchClaim> {
        let mut entries = self
            .entries
            .lock()
            .expect("prepared-code registry is not poisoned");
        if handles.iter().any(|handle| !entries.contains_key(handle)) {
            return None;
        }
        let prepared = handles
            .iter()
            .map(|handle| {
                entries
                    .get(handle)
                    .expect("validated prepared handle disappeared while locked")
                    .clone()
            })
            .collect();
        let mut owned = Vec::new();
        for handle in handles {
            if owned.iter().any(|(owned_handle, _)| owned_handle == handle) {
                continue;
            }
            owned.push((
                handle.clone(),
                entries
                    .remove(handle)
                    .expect("validated prepared handle disappeared while locked"),
            ));
        }
        drop(entries);
        Some(PreparedCodeBatchClaim {
            registry: Arc::clone(self),
            owned,
            prepared,
            committed: false,
        })
    }

    /// Number of prepared images retained by this VM.
    ///
    /// # Panics
    ///
    /// Panics if `entries`' `Mutex` is poisoned, i.e. a prior holder of the
    /// lock panicked while holding it.
    pub fn len(&self) -> usize {
        self.entries
            .lock()
            .expect("prepared-code registry is not poisoned")
            .len()
    }

    /// Whether the registry is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use dreamvm_term::Term;

    fn atom(name: &str) -> Atom {
        Atom::from_utf8(name.as_bytes()).unwrap()
    }

    fn handle(id: u32) -> Ref {
        dreamvm_term::VmIdentityDomain::new()
            .mint_ref([id, 0, 0])
            .unwrap()
    }

    #[test]
    fn alternating_vms_with_the_same_nonode_handle_are_isolated() {
        let vm_a = crate::VmRegistries::new();
        let vm_b = crate::VmRegistries::new();
        let reference = handle(7);
        vm_a.prepared_code
            .stash(reference.clone(), atom("alpha"), vec![1]);
        vm_b.prepared_code
            .stash(reference.clone(), atom("beta"), vec![2]);

        assert_eq!(vm_a.prepared_code.peek(&reference).unwrap().1, vec![1]);
        assert_eq!(vm_b.prepared_code.peek(&reference).unwrap().1, vec![2]);
        assert_eq!(vm_a.prepared_code.take(&reference).unwrap().1, vec![1]);
        assert!(vm_a.prepared_code.peek(&reference).is_none());
        assert_eq!(vm_b.prepared_code.take(&reference).unwrap().1, vec![2]);
    }

    #[test]
    fn recreated_registry_starts_empty() {
        let reference = handle(9);
        let old_vm = crate::VmRegistries::new();
        old_vm
            .prepared_code
            .stash(reference.clone(), atom("old"), vec![1]);
        drop(old_vm);

        let recreated_vm = crate::VmRegistries::new();
        assert!(recreated_vm.prepared_code.peek(&reference).is_none());
    }

    #[test]
    fn claim_many_is_atomic_and_repeats_inputs_without_splitting_ownership() {
        let registry = Arc::new(PreparedCodeRegistry::new());
        let first = handle(11);
        let second = handle(12);
        registry.stash(first.clone(), atom("first"), vec![1]);
        registry.stash(second.clone(), atom("second"), vec![2]);

        assert!(registry.claim_many(&[first.clone(), handle(13)]).is_none());
        assert_eq!(registry.len(), 2);

        let repeated = registry
            .claim_many(&[first.clone(), first.clone()])
            .expect("repeated live handles are valid input");
        assert_eq!(repeated.prepared().len(), 2);
        assert_eq!(repeated.prepared()[0].0.as_str(), "first");
        assert_eq!(repeated.prepared()[1].0.as_str(), "first");
        assert_eq!(registry.len(), 1);
        drop(repeated);
        assert_eq!(registry.len(), 2);

        let batch = registry.claim_many(&[first, second]).expect("valid batch");
        assert_eq!(batch.prepared()[0].0.as_str(), "first");
        assert_eq!(batch.prepared()[1].0.as_str(), "second");
        batch.commit();
        assert!(registry.is_empty());
    }

    #[test]
    fn prepared_handle_is_visible_only_in_the_vm_that_created_it() {
        fn in_vm<R>(vm: Arc<crate::VmRegistries>, f: impl FnOnce() -> R) -> R {
            crate::vm_registries::set_current_vm(vm);
            let result = f();
            crate::vm_registries::clear_current_vm();
            result
        }

        let vm_a = Arc::new(crate::VmRegistries::new());
        let vm_b = Arc::new(crate::VmRegistries::new());
        let module = Term::atom(atom("factorial"));
        let beam = Term::binary(dreamvm_test_fixtures::fixture_bytes("factorial").to_vec());
        let prepared = in_vm(Arc::clone(&vm_a), || {
            crate::stdlib::with_test_reference_env(|env| {
                crate::stdlib::prepare_loading_impl(env, &module, &beam).unwrap()
            })
        });

        assert!(in_vm(Arc::clone(&vm_b), || {
            crate::stdlib::bif_has_prepared_code_on_load_inner(prepared.clone()).is_err()
        }));
        assert_eq!(
            in_vm(vm_a, || {
                crate::stdlib::bif_has_prepared_code_on_load_inner(prepared).unwrap()
            }),
            Term::atom(atom("false")),
        );
    }
}
