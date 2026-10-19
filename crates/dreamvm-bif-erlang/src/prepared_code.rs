//! VM-owned state behind `erlang:prepare_loading/2` handles.
//!
//! OTP exposes prepared code as an opaque reference. DREAM likewise mints a
//! canonical reference and retains the validated module image in its VM-owned
//! code registry. The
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
/// The boolean snapshots whether line breakpoints are enabled at preparation time.
/// The coverage mode snapshots the VM's coverage mode at preparation time.
pub type Prepared = (Atom, Vec<u8>, bool, dreamvm_term::CoverageMode);

/// Prepared loader state owned by one VM and shared by its schedulers.
#[derive(Debug, Default)]
pub struct PreparedCodeRegistry {
    entries: Mutex<PreparedCodeEntries>,
    #[cfg(test)]
    fail_next_claim_allocation: AtomicBool,
    selected_handles: Mutex<HashMap<Ref, Weak<SelectedPreparedCodeHandle>>>,
}

#[derive(Debug, Default)]
struct PreparedCodeEntries {
    images: HashMap<Ref, Prepared>,
    // Every removed image retains a seat until its claim commits or restores it.
    rollback_reserved: usize,
}

/// Rejection before a complete prepared-code batch becomes exclusively owned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreparedCodeClaimRejection {
    /// A capability is foreign, consumed, or does not name prepared code.
    InvalidHandle,
    /// Scratch storage cannot be reserved without changing the registry.
    Allocation,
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
        if !std::ptr::eq(self.registry.as_ptr(), Arc::as_ptr(registry)) {
            return None;
        }
        Some(self.on_load.load(Ordering::Acquire))
    }
}

impl Drop for SelectedPreparedCodeHandle {
    fn drop(&mut self) {
        if let Some(registry) = self.registry.upgrade() {
            let removed = registry
                .entries
                .lock()
                .expect("prepared-code registry is not poisoned")
                .images
                .remove(&self.reference);
            registry
                .selected_handles
                .lock()
                .expect("prepared-code recovery is not poisoned")
                .remove(&self.reference);
            drop(removed);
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
    order: Vec<usize>,
    committed: bool,
    // A retry restores its entries before releasing their final capabilities.
    selected_payloads: Vec<dreamvm_term::MagicPayload>,
}

impl std::fmt::Debug for PreparedCodeBatchClaim {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreparedCodeBatchClaim")
            .field("prepared", &self.order.len())
            .field("committed", &self.committed)
            .finish_non_exhaustive()
    }
}

impl PreparedCodeBatchClaim {
    /// Borrow the complete input list in caller order.
    pub fn prepared(&self) -> impl ExactSizeIterator<Item = &Prepared> {
        self.order.iter().map(|&index| &self.owned[index].1)
    }

    /// Consume the prepared handles after the exact batch reaches a durable
    /// success or pending-on-load terminal.
    ///
    /// # Panics
    ///
    /// Panics if a selected loader claim contains an untyped capability payload.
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
        let mut entries = self
            .registry
            .entries
            .lock()
            .expect("prepared-code registry is not poisoned");
        entries.rollback_reserved = entries
            .rollback_reserved
            .checked_sub(self.owned.len())
            .expect("a prepared claim retains its rollback seats");
        if self.committed {
            return;
        }
        debug_assert!(
            entries.images.capacity()
                >= entries.images.len() + entries.rollback_reserved + self.owned.len()
        );
        for (handle, prepared) in self.owned.drain(..) {
            let replaced = entries.images.insert(handle, prepared);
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
    ///
    /// # Panics
    ///
    /// Panics if the prepared-code registry lock is poisoned.
    pub fn prepare_selected(
        self: &Arc<Self>,
        reference: Ref,
        module: Atom,
        beam: Vec<u8>,
        on_load: bool,
    ) -> Result<dreamvm_term::MagicPayload, std::collections::TryReserveError> {
        dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Code, || {
            let (line_breakpoints, coverage_mode) = crate::vm_registries::try_with_current(|vm| {
                (vm.debugger_line_breakpoints_enabled(), vm.coverage_mode())
            })
            .unwrap_or((false, dreamvm_term::CoverageMode::None));
            let mut entries = self
                .entries
                .lock()
                .expect("prepared-code registry is not poisoned");
            let additional = entries.rollback_reserved.saturating_add(1);
            entries.images.try_reserve(additional)?;
            let mut handles = self
                .selected_handles
                .lock()
                .expect("prepared-code recovery is not poisoned");
            handles.try_reserve(1)?;
            assert!(
                !entries.images.contains_key(&reference),
                "a freshly minted prepared-code identity is unique"
            );
            let handle = Arc::new(SelectedPreparedCodeHandle {
                registry: Arc::downgrade(self),
                reference: reference.clone(),
                on_load: AtomicBool::new(on_load),
            });
            handles.insert(reference.clone(), Arc::downgrade(&handle));
            entries
                .images
                .insert(reference, (module, beam, line_breakpoints, coverage_mode));
            Ok(dreamvm_term::MagicPayload::new(handle))
        })
    }

    /// Claim exact typed magic handles while retaining their finalizers.
    ///
    /// The serialized code service calls this after earlier loading operations
    /// have committed or restored their handles. No image bytes are copied.
    ///
    /// # Errors
    ///
    /// Invalid capabilities reject the complete batch. Allocation rejection
    /// leaves all images and markers unchanged.
    pub fn claim_selected_many(
        self: &Arc<Self>,
        payloads: Vec<dreamvm_term::MagicPayload>,
    ) -> Result<PreparedCodeBatchClaim, PreparedCodeClaimRejection> {
        let mut references = Vec::new();
        references
            .try_reserve_exact(payloads.len())
            .map_err(|_| PreparedCodeClaimRejection::Allocation)?;
        for payload in &payloads {
            let handle = payload
                .downcast_ref::<SelectedPreparedCodeHandle>()
                .ok_or(PreparedCodeClaimRejection::InvalidHandle)?;
            handle
                .on_load_in(self)
                .ok_or(PreparedCodeClaimRejection::InvalidHandle)?;
            references.push(handle.reference.clone());
        }
        let mut claim = self.try_claim_many(&references)?;
        claim.selected_payloads = payloads;
        Ok(claim)
    }

    /// Stash a validated image under a freshly minted handle.
    ///
    /// # Panics
    ///
    /// Panics if `entries`' `Mutex` is poisoned, i.e. a prior holder of the
    /// lock panicked while holding it.
    pub fn stash(&self, handle: Ref, module: Atom, beam: Vec<u8>) {
        dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Code, || {
            let (line_breakpoints, coverage_mode) = crate::vm_registries::try_with_current(|vm| {
                (vm.debugger_line_breakpoints_enabled(), vm.coverage_mode())
            })
            .unwrap_or((false, dreamvm_term::CoverageMode::None));
            let mut entries = self
                .entries
                .lock()
                .expect("prepared-code registry is not poisoned");
            let additional = entries.rollback_reserved.saturating_add(1);
            entries.images.reserve(additional);
            entries
                .images
                .insert(handle, (module, beam, line_breakpoints, coverage_mode));
        })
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
            .images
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
            .images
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
        self.try_claim_many(handles).ok()
    }

    #[allow(
        clippy::mutable_key_type,
        reason = "canonical reference equality and hashing use immutable identity fields"
    )]
    fn try_claim_many(
        self: &Arc<Self>,
        handles: &[Ref],
    ) -> Result<PreparedCodeBatchClaim, PreparedCodeClaimRejection> {
        let mut entries = self
            .entries
            .lock()
            .expect("prepared-code registry is not poisoned");
        if handles
            .iter()
            .any(|handle| !entries.images.contains_key(handle))
        {
            return Err(PreparedCodeClaimRejection::InvalidHandle);
        }
        let mut unique = HashMap::new();
        let mut owned = Vec::new();
        let mut order = Vec::new();
        unique
            .try_reserve(handles.len())
            .map_err(|_| PreparedCodeClaimRejection::Allocation)?;
        owned
            .try_reserve_exact(handles.len())
            .map_err(|_| PreparedCodeClaimRejection::Allocation)?;
        order
            .try_reserve_exact(handles.len())
            .map_err(|_| PreparedCodeClaimRejection::Allocation)?;
        for handle in handles {
            let next_index = unique.len();
            let index = *unique.entry(handle).or_insert(next_index);
            order.push(index);
        }
        let rollback_reserved = entries
            .rollback_reserved
            .checked_add(unique.len())
            .ok_or(PreparedCodeClaimRejection::Allocation)?;
        // Deletion can retain tombstones rather than returning every bucket
        // to usable capacity. Reserve every rollback seat before removal, so
        // even that case leaves enough insertion capacity for all claims.
        entries
            .images
            .try_reserve(rollback_reserved)
            .map_err(|_| PreparedCodeClaimRejection::Allocation)?;
        #[cfg(test)]
        if self
            .fail_next_claim_allocation
            .swap(false, Ordering::Relaxed)
        {
            return Err(PreparedCodeClaimRejection::Allocation);
        }
        // All scratch allocations finish before any image is removed. The
        // admitted directory capacity covers images plus all rollback seats.
        for handle in handles {
            let index = unique[&handle];
            if index != owned.len() {
                continue;
            }
            owned.push((
                handle.clone(),
                entries
                    .images
                    .remove(handle)
                    .expect("validated prepared handle disappeared while locked"),
            ));
        }
        entries.rollback_reserved = rollback_reserved;
        drop(entries);
        Ok(PreparedCodeBatchClaim {
            registry: Arc::clone(self),
            owned,
            order,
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
            .images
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
        let vm_a = crate::VmRegistries::new().expect("qualified test VM clock");
        let vm_b = crate::VmRegistries::new().expect("qualified test VM clock");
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
        let old_vm = crate::VmRegistries::new().expect("qualified test VM clock");
        old_vm
            .prepared_code
            .stash(reference.clone(), atom("old"), vec![1]);
        drop(old_vm);

        let recreated_vm = crate::VmRegistries::new().expect("qualified test VM clock");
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
        assert_eq!(repeated.prepared().next().unwrap().0.as_str(), "first");
        assert_eq!(repeated.prepared().nth(1).unwrap().0.as_str(), "first");
        assert_eq!(registry.len(), 1);
        drop(repeated);
        assert_eq!(registry.len(), 2);

        let batch = registry.claim_many(&[first, second]).expect("valid batch");
        assert_eq!(batch.prepared().next().unwrap().0.as_str(), "first");
        assert_eq!(batch.prepared().nth(1).unwrap().0.as_str(), "second");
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
        assert!(registry.claim_selected_many(vec![payload.clone()]).is_err());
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
    #[test]
    fn rejected_claim_allocation_preserves_images_and_live_markers() {
        let registry = Arc::new(PreparedCodeRegistry::new());
        let payload = registry
            .prepare_selected(handle(31), atom("retry_module"), vec![1, 2, 3], true)
            .unwrap();
        registry
            .fail_next_claim_allocation
            .store(true, Ordering::Relaxed);
        assert!(matches!(
            registry.claim_selected_many(vec![payload.clone()]),
            Err(PreparedCodeClaimRejection::Allocation)
        ));
        assert_eq!(registry.len(), 1);
        assert_eq!(
            payload
                .downcast_ref::<SelectedPreparedCodeHandle>()
                .unwrap()
                .on_load_in(&registry),
            Some(true)
        );
        let claim = registry.claim_selected_many(vec![payload]).unwrap();
        assert_eq!(claim.prepared().next().unwrap().1, vec![1, 2, 3]);
        claim.commit();
        assert!(registry.is_empty());
    }

    #[test]
    fn preparation_cannot_spend_claimed_rollback_capacity() {
        let registry = Arc::new(PreparedCodeRegistry::new());
        let original = registry
            .prepare_selected(handle(32), atom("original"), vec![1], false)
            .unwrap();
        let claim = registry
            .claim_selected_many(vec![original.clone()])
            .unwrap();
        let producer = Arc::clone(&registry);
        let added = std::thread::spawn(move || {
            (33..65)
                .map(|id| {
                    producer
                        .prepare_selected(handle(id), atom("new_module"), vec![2], false)
                        .unwrap()
                })
                .collect::<Vec<_>>()
        })
        .join()
        .unwrap();
        let before = registry.entries.lock().unwrap().images.capacity();
        drop(claim);
        let entries = registry.entries.lock().unwrap();
        assert_eq!(
            entries.images.capacity(),
            before,
            "rollback allocates no new directory"
        );
        assert_eq!(entries.images.len(), added.len() + 1);
        assert_eq!(entries.rollback_reserved, 0);
        drop(entries);
        drop(added);
        drop(original);
        assert!(registry.is_empty());
    }
}
