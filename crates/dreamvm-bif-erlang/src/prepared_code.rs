//! VM-owned state behind `erlang:prepare_loading/2` handles.
//!
//! OTP exposes prepared code as an opaque reference. DREAM likewise mints a
//! canonical reference and stores the validated module image off-heap. The
//! reference generator remains process-wide identity infrastructure; the state
//! named by that reference belongs to one VM through [`PreparedCodeRegistry`].
//!
//! `finish_loading/1` consumes an entry. The selected magic payload releases
//! an abandoned image when its final strong shell drops. Same-VM external-term
//! decoding recovers only a currently live payload through a weak association.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use dreamvm_term::Ref;
use erly_symbols::Atom;

/// A prepared, validated module image awaiting `finish_loading/1`.
pub type Prepared = (Atom, Vec<u8>);

/// Prepared loader state owned by one VM and shared by its schedulers.
#[derive(Debug, Default)]
pub struct PreparedCodeRegistry {
    entries: Mutex<HashMap<Ref, Prepared>>,
    selected_handles: Mutex<HashMap<Ref, Weak<SelectedPreparedCodeHandle>>>,
}

/// The live capability behind one selected prepared-code magic reference.
///
/// The registry owns the validated bytes. This payload retains only their
/// canonical identity and releases an abandoned image with its final shell.
pub struct SelectedPreparedCodeHandle {
    registry: Weak<PreparedCodeRegistry>,
    reference: Ref,
    on_load: AtomicBool,
}

impl SelectedPreparedCodeHandle {
    /// Borrow the canonical identity checked by the magic-reference shell.
    pub fn reference(&self) -> &Ref {
        &self.reference
    }

    /// Inspect a loader handle in the VM that prepared it.
    /// Consuming the image clears its marker without changing the payload type.
    pub fn on_load_in(&self, registry: &Arc<PreparedCodeRegistry>) -> Option<bool> {
        if !self.registry.ptr_eq(&Arc::downgrade(registry)) {
            return None;
        }
        Some(self.on_load.load(Ordering::Acquire))
    }
}

impl Drop for SelectedPreparedCodeHandle {
    fn drop(&mut self) {
        if let Some(registry) = self.registry.upgrade() {
            registry
                .entries
                .lock()
                .expect("prepared-code registry is not poisoned")
                .remove(&self.reference);
            registry
                .selected_handles
                .lock()
                .expect("prepared-code recovery is not poisoned")
                .remove(&self.reference);
        }
    }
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
    // A retry restores its entries before releasing their final capabilities.
    selected_payloads: Vec<dreamvm_term::MagicPayload>,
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
        for payload in &self.selected_payloads {
            payload
                .downcast_ref::<SelectedPreparedCodeHandle>()
                .expect("a selected loader claim retains typed capabilities")
                .on_load
                .store(false, Ordering::Release);
        }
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

    /// Bind weak loader-handle recovery to the VM's canonical identity domain.
    pub fn with_identity(identity: &dreamvm_term::VmIdentityDomain) -> Arc<Self> {
        let registry = Arc::new(Self::new());
        let recovery: Arc<dyn dreamvm_term::MagicReferenceRecovery> = registry.clone();
        identity.bind_magic_reference_recovery(Arc::downgrade(&recovery));
        registry
    }

    /// Retain a validated image until its selected handle is consumed or lost.
    ///
    /// A rejected destination build drops the payload and removes the entry.
    /// The reserved image is unreachable without its typed magic capability.
    ///
    /// # Errors
    ///
    /// Returns an allocation error before publishing the registry entry.
    pub fn prepare_selected(
        self: &Arc<Self>,
        reference: Ref,
        module: Atom,
        beam: Vec<u8>,
        on_load: bool,
    ) -> Result<dreamvm_term::MagicPayload, std::collections::TryReserveError> {
        let mut entries = self
            .entries
            .lock()
            .expect("prepared-code registry is not poisoned");
        entries.try_reserve(1)?;
        let mut handles = self
            .selected_handles
            .lock()
            .expect("prepared-code recovery is not poisoned");
        handles.try_reserve(1)?;
        assert!(
            !entries.contains_key(&reference),
            "a freshly minted prepared-code identity is unique"
        );
        let handle = Arc::new(SelectedPreparedCodeHandle {
            registry: Arc::downgrade(self),
            reference: reference.clone(),
            on_load: AtomicBool::new(on_load),
        });
        handles.insert(reference.clone(), Arc::downgrade(&handle));
        entries.insert(reference, (module, beam));
        Ok(dreamvm_term::MagicPayload::new(handle))
    }

    /// Claim exact typed magic handles while retaining their finalizers.
    ///
    /// Returns `None` for a foreign, consumed, or non-loader capability.
    pub fn claim_selected_many(
        self: &Arc<Self>,
        payloads: Vec<dreamvm_term::MagicPayload>,
    ) -> Option<PreparedCodeBatchClaim> {
        let mut references = Vec::new();
        references.try_reserve_exact(payloads.len()).ok()?;
        for payload in &payloads {
            let handle = payload.downcast_ref::<SelectedPreparedCodeHandle>()?;
            handle.on_load_in(self)?;
            references.push(handle.reference.clone());
        }
        let mut claim = self.claim_many(&references)?;
        claim.selected_payloads = payloads;
        Some(claim)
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
            selected_payloads: Vec::new(),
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

impl dreamvm_term::MagicReferenceRecovery for PreparedCodeRegistry {
    fn recover_magic_reference(&self, reference: &Ref) -> Option<dreamvm_term::MagicPayload> {
        self.selected_handles
            .lock()
            .expect("prepared-code recovery is not poisoned")
            .get(reference)?
            .upgrade()
            .map(dreamvm_term::MagicPayload::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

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
    fn selected_wire_recovery_is_weak_and_exactly_vm_local() {
        let identity = dreamvm_term::VmIdentityDomain::new();
        let registry = PreparedCodeRegistry::with_identity(&identity);
        let reference = identity
            .mint_magic_ref(dreamvm_term::magic_ref_counter_words(23))
            .unwrap();
        let payload = registry
            .prepare_selected(reference.clone(), atom("module"), vec![1], false)
            .unwrap();
        let recovered = identity.recover_magic_reference(&reference).unwrap();
        assert_eq!(
            recovered
                .downcast_ref::<SelectedPreparedCodeHandle>()
                .unwrap()
                .on_load_in(&registry),
            Some(false)
        );
        assert!(
            dreamvm_term::VmIdentityDomain::new()
                .recover_magic_reference(&reference)
                .is_none()
        );
        drop(payload);
        assert_eq!(registry.len(), 1);
        drop(recovered);
        assert!(registry.is_empty());
        assert!(identity.recover_magic_reference(&reference).is_none());
    }

    #[test]
    fn selected_capability_is_vm_local_and_final_drop_releases_the_image() {
        let registry = Arc::new(PreparedCodeRegistry::new());
        let other = Arc::new(PreparedCodeRegistry::new());
        let reference = handle(17);
        let payload = registry
            .prepare_selected(reference.clone(), atom("module"), vec![1], true)
            .unwrap();
        let capability = payload
            .downcast_ref::<SelectedPreparedCodeHandle>()
            .unwrap();
        assert_eq!(capability.on_load_in(&registry), Some(true));
        assert_eq!(capability.on_load_in(&other), None);
        assert_eq!(capability.reference(), &reference);
        let retained = payload.clone();
        drop(payload);
        assert_eq!(registry.len(), 1);
        drop(retained);
        assert!(registry.is_empty());
    }

    #[test]
    fn selected_claim_retains_finalizer_through_retry_and_consumes_once() {
        let registry = Arc::new(PreparedCodeRegistry::new());
        let reference = handle(18);
        let payload = registry
            .prepare_selected(reference.clone(), atom("module"), vec![1], true)
            .unwrap();
        let retry = registry
            .claim_selected_many(vec![payload.clone(), payload.clone()])
            .unwrap();
        assert_eq!(retry.prepared().len(), 2);
        assert_eq!(
            payload
                .downcast_ref::<SelectedPreparedCodeHandle>()
                .unwrap()
                .on_load_in(&registry),
            Some(true)
        );
        assert!(registry.is_empty());
        drop(retry);
        assert_eq!(registry.len(), 1);
        let committed = registry.claim_selected_many(vec![payload.clone()]).unwrap();
        assert!(
            registry
                .claim_selected_many(vec![payload.clone()])
                .is_none()
        );
        committed.commit();
        assert_eq!(
            payload
                .downcast_ref::<SelectedPreparedCodeHandle>()
                .unwrap()
                .on_load_in(&registry),
            Some(false)
        );
        drop(payload);
        assert!(registry.is_empty());

        let abandoned = registry
            .prepare_selected(handle(19), atom("module"), vec![2], false)
            .unwrap();
        let retry = registry.claim_selected_many(vec![abandoned]).unwrap();
        drop(retry);
        assert!(
            registry.is_empty(),
            "retry releases an image whose last handle is gone"
        );
    }
}
