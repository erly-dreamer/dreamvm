//! Weak recovery of compiled regex capabilities within one VM.
//!
//! Serialized reference bytes are observers, never owners of a program. The
//! typed payload retains the program until the last term or running operation
//! releases it; the VM registry retains only its weak recovery association.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use dreamvm_term::{MagicPayload, MagicReferenceRecovery, Ref, VmIdentityDomain};

use crate::re::CompiledRegex;

pub(crate) struct RegexRegistry {
    handles: Mutex<HashMap<Ref, Weak<SelectedRegexHandle>>>,
}

pub(crate) struct SelectedRegexHandle {
    registry: Weak<RegexRegistry>,
    reference: Ref,
    program: Arc<CompiledRegex>,
}

impl RegexRegistry {
    pub(crate) fn with_identity(identity: &VmIdentityDomain) -> Arc<Self> {
        let registry = Arc::new(Self {
            handles: Mutex::new(HashMap::new()),
        });
        let recovery: Arc<dyn MagicReferenceRecovery> = registry.clone();
        identity.bind_magic_reference_recovery(Arc::downgrade(&recovery));
        registry
    }

    /// Publish a weak observer of one freshly minted compiled capability.
    ///
    /// Capacity rejection leaves the registry unchanged. A rejected resident
    /// destination drops the returned payload and removes its weak observer.
    pub(crate) fn prepare_selected(
        self: &Arc<Self>,
        reference: Ref,
        program: Arc<CompiledRegex>,
    ) -> Result<MagicPayload, std::collections::TryReserveError> {
        let mut handles = self
            .handles
            .lock()
            .expect("regex recovery registry is not poisoned");
        handles.try_reserve(1)?;
        assert!(
            !handles.contains_key(&reference),
            "a freshly minted regex identity is unique"
        );
        let handle = Arc::new(SelectedRegexHandle {
            registry: Arc::downgrade(self),
            reference: reference.clone(),
            program,
        });
        handles.insert(reference, Arc::downgrade(&handle));
        // No strong payload is retired while the finalizer's mutex is held.
        drop(handles);
        Ok(MagicPayload::new(handle))
    }
}

impl SelectedRegexHandle {
    pub(crate) fn reference(&self) -> &Ref {
        &self.reference
    }

    pub(crate) fn program_in(&self, registry: &Arc<RegexRegistry>) -> Option<&CompiledRegex> {
        std::ptr::eq(self.registry.as_ptr(), Arc::as_ptr(registry)).then_some(&self.program)
    }
}

impl MagicReferenceRecovery for RegexRegistry {
    fn recover_magic_reference(&self, reference: &Ref) -> Option<MagicPayload> {
        let handle = self
            .handles
            .lock()
            .expect("regex recovery registry is not poisoned")
            .get(reference)?
            .upgrade()?;
        Some(MagicPayload::new(handle))
    }
}

impl Drop for SelectedRegexHandle {
    fn drop(&mut self) {
        if let Some(registry) = self.registry.upgrade() {
            registry
                .handles
                .lock()
                .expect("regex recovery registry is not poisoned")
                .remove(&self.reference);
        }
        // Fields retire after this body, outside the recovery lock. In
        // particular, engine and cached-variant destruction cannot reenter it.
    }
}
