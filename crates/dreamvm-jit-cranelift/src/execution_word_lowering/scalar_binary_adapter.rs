//! Invocation-local scalar match callback state.
//!
//! The safe evaluation path is kept separate from pointer reconstruction so
//! it can be exercised without generated code. This module does not install a
//! callback target or grant entry authority.
use dreamvm_interp::{NativeLocalCallReader, NativeScalarBinaryOutcome, NativeScalarBinarySite};
use dreamvm_native_statepoint::INTEGER_RUNNING_X_WORDS;
use dreamvm_term::{ExecutionWord, execution_word_proof};
use std::any::Any;
use std::sync::atomic::Ordering;

pub(crate) enum ScalarBinaryIncident {
    Protocol,
    Panic(Box<dyn Any + Send>),
}

pub(crate) struct ScalarBinaryInvocation<'loan, 'reader, 'owner, 'effect> {
    reader: &'loan NativeLocalCallReader<'reader, 'owner, 'effect>,
    sites: &'loan [NativeScalarBinarySite],
    epoch: u64,
    incident: Option<ScalarBinaryIncident>,
    cached_input: Option<(u64, ExecutionWord)>,
    cached_context: Option<dreamvm_term::RegionSetScalarBinaryMatch<'reader>>,
}

impl<'loan, 'reader, 'owner, 'effect> ScalarBinaryInvocation<'loan, 'reader, 'owner, 'effect> {
    pub(crate) fn new(
        binding: &'loan crate::native_code_service::CodeBindingLease,
        reader: &'loan NativeLocalCallReader<'reader, 'owner, 'effect>,
        epoch: u64,
    ) -> Option<Self> {
        let sites = binding.scalar_binary_sites_for_reader(reader)?;
        Some(Self {
            reader,
            sites,
            epoch,
            incident: None,
            cached_input: None,
            cached_context: None,
        })
    }

    /// Return the closed generated-body status. A non-success scratch prefix
    /// is never observed. The first incident remains owned until settlement.
    #[inline]
    pub(crate) fn invoke(
        &mut self,
        ordinal: u64,
        input: u64,
        scratch: &mut [ExecutionWord; INTEGER_RUNNING_X_WORDS],
    ) -> u32 {
        let reader = self.reader;
        let sites = self.sites;
        let epoch = self.epoch;
        let cached_input = &mut self.cached_input;
        let cached_context = &mut self.cached_context;
        let status = contain(&mut self.incident, || {
            if reader.code_epoch().load(Ordering::Acquire) != epoch
                || !reader.argument_forwarding_observers_current()
            {
                return Ok(NativeScalarBinaryOutcome::BeforeInstruction);
            }
            let index = usize::try_from(ordinal).map_err(|_| ())?;
            let site = sites.get(index).ok_or(())?;
            #[cfg(test)]
            {
                test_fault::inject(site.source())?;
                if let Some(match_source) = site.fused_match_source() {
                    test_fault::inject(match_source)?;
                }
            }
            let word = if let Some((last_raw, last_word)) = *cached_input
                && last_raw == input
            {
                last_word
            } else {
                let proof = execution_word_proof();
                let word = proof
                    .classify_execution_storage(proof.object_word(input))
                    .map_err(|_| ())?;
                *cached_input = Some((input, word));
                word
            };
            #[cfg(all(test, feature = "test-observability"))]
            let before = reader
                .observe_scalar_binary_position_with_cache(word, cached_context)
                .ok()
                .flatten();
            let outcome = reader
                .evaluate_scalar_binary_site_with_cache(site, word, cached_context, scratch)
                .map_err(|_| ())?;
            #[cfg(all(test, feature = "test-observability"))]
            if matches!(
                outcome,
                NativeScalarBinaryOutcome::Mismatch | NativeScalarBinaryOutcome::BeforeInstruction
            ) {
                let after = reader
                    .observe_scalar_binary_position_with_cache(word, cached_context)
                    .ok()
                    .flatten();
                crate::native_code_service::execution_word_invocation::observation::record_scalar_rollback(site, outcome, before, after);
            }
            Ok(outcome)
        });
        #[cfg(test)]
        if let Some(site) = usize::try_from(ordinal)
            .ok()
            .and_then(|index| sites.get(index))
        {
            crate::native_code_service::execution_word_invocation::observation::record_scalar_binary(
                site,
                status,
                self.cached_context.is_some(),
            );
        }
        status
    }

    pub(crate) fn take_incident(&mut self) -> Option<ScalarBinaryIncident> {
        self.incident.take()
    }
}

fn contain(
    incident: &mut Option<ScalarBinaryIncident>,
    operation: impl FnOnce() -> Result<NativeScalarBinaryOutcome, ()>,
) -> u32 {
    if incident.is_some() {
        return 3;
    }
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(operation)) {
        Ok(Ok(NativeScalarBinaryOutcome::Success)) => 0,
        Ok(Ok(NativeScalarBinaryOutcome::Mismatch)) => 1,
        Ok(Ok(NativeScalarBinaryOutcome::BeforeInstruction)) => 2,
        Ok(Err(())) => {
            *incident = Some(ScalarBinaryIncident::Protocol);
            3
        }
        Err(payload) => {
            *incident = Some(ScalarBinaryIncident::Panic(payload));
            3
        }
    }
}

/// Borrowed target for one synchronous, qualified integer entry. The ABI value
/// is never retained in process state or a suspended continuation.
pub(crate) struct ScalarBinaryHelperTarget<'target, 'loan, 'reader, 'owner, 'effect> {
    abi: super::entry_adapter::ScalarBinaryTarget,
    _loans: core::marker::PhantomData<(
        &'target mut ScalarBinaryInvocation<'loan, 'reader, 'owner, 'effect>,
        &'target mut [ExecutionWord; INTEGER_RUNNING_X_WORDS],
    )>,
}

impl<'target, 'loan, 'reader, 'owner, 'effect>
    ScalarBinaryHelperTarget<'target, 'loan, 'reader, 'owner, 'effect>
{
    pub(crate) fn new(
        invocation: &'target mut ScalarBinaryInvocation<'loan, 'reader, 'owner, 'effect>,
        scratch: &'target mut [ExecutionWord; INTEGER_RUNNING_X_WORDS],
    ) -> Self {
        Self {
            abi: super::entry_adapter::ScalarBinaryTarget {
                callback: scalar_binary_callback as *const (),
                context: core::ptr::from_mut(invocation).cast(),
                scratch: scratch.as_mut_ptr().cast(),
            },
            _loans: core::marker::PhantomData,
        }
    }

    pub(crate) fn abi(&self) -> &super::entry_adapter::ScalarBinaryTarget {
        &self.abi
    }
}

/// The only pointer reconstruction in the scalar helper experiment.
///
/// The completed-body proof must establish the sole target provenance, exact
/// signature, disjoint scratch, synchronous call and every exit before this
/// callback can be installed. The target constructor retains the actual Rust
/// loans until generated code returns. No raw pointer or borrowed value escapes.
extern "C" fn scalar_binary_callback(
    context: *mut (),
    ordinal: u64,
    input: u64,
    scratch: *mut u64,
) -> u32 {
    if context.is_null() || scratch.is_null() {
        return 3;
    }
    // SAFETY: the target retains the original disjoint mutable loans. The
    // qualified body passes those exact pointers synchronously and cannot
    // retain or reenter them. The callback cannot outlive the target.
    unsafe {
        with_borrowed_target::<ScalarBinaryInvocation<'_, '_, '_, '_>>(
            context,
            scratch,
            |invocation, scratch| invocation.invoke(ordinal, input, scratch),
        )
    }
}

/// Reconstruct the two disjoint loans supplied by the target constructor.
/// The generic state lets Miri exercise this exact seam without native code.
///
/// # Safety
/// Both pointers must be aligned and live for this call, originate from
/// exclusive disjoint borrows of `C` and the exact scratch array, and neither
/// borrow may be accessed elsewhere until this call returns.
unsafe fn with_borrowed_target<C>(
    context: *mut (),
    scratch: *mut u64,
    call: impl FnOnce(&mut C, &mut [ExecutionWord; INTEGER_RUNNING_X_WORDS]) -> u32,
) -> u32 {
    // SAFETY: the caller supplies the exact exclusive, disjoint target loans.
    let (context, scratch) = unsafe {
        (
            &mut *context.cast::<C>(),
            &mut *scratch.cast::<[ExecutionWord; INTEGER_RUNNING_X_WORDS]>(),
        )
    };
    call(context, scratch)
}

/// One-shot failure at the real pre-commit reader boundary.
#[cfg(test)]
pub(crate) mod test_fault {
    use dreamvm_ir::InstructionSource;
    use std::cell::Cell;

    #[derive(Clone, Copy)]
    pub(crate) enum Fault {
        Protocol,
        Panic,
    }

    std::thread_local! {
        static ARMED: Cell<Option<(InstructionSource, Fault)>> = const { Cell::new(None) };
    }

    pub(crate) struct FaultGuard;

    impl Drop for FaultGuard {
        fn drop(&mut self) {
            ARMED.set(None);
        }
    }

    pub(crate) fn arm(source: InstructionSource, fault: Fault) -> FaultGuard {
        ARMED.set(Some((source, fault)));
        FaultGuard
    }

    pub(super) fn inject(source: InstructionSource) -> Result<(), ()> {
        let fault = ARMED.get().filter(|(selected, _)| *selected == source);
        if let Some((_, fault)) = fault {
            ARMED.set(None);
            match fault {
                Fault::Protocol => return Err(()),
                Fault::Panic => std::panic::panic_any("scalar binary injected panic"),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn borrowed_target_reconstructs_disjoint_loans_and_releases_them() {
        let mut context = 7_u32;
        let nil = execution_word_proof().nil();
        let mut scratch = [nil; INTEGER_RUNNING_X_WORDS];
        let context_ptr = core::ptr::from_mut(&mut context).cast();
        let scratch_ptr = scratch.as_mut_ptr().cast();
        // SAFETY: the pointers come from distinct live exclusive borrows, and
        // the closure returns before either owner is used again.
        let status = unsafe {
            with_borrowed_target::<u32>(context_ptr, scratch_ptr, |context, scratch| {
                *context += 1;
                scratch[0] = execution_word_proof().small(42).unwrap();
                0
            })
        };
        assert_eq!(status, 0);
        assert_eq!(context, 8);
        assert_eq!(
            execution_word_proof().classify(scratch[0]).unwrap(),
            dreamvm_term::DecodedExecutionWord::Small(42)
        );
        assert!(scratch[1..].iter().all(|word| *word == nil));
    }

    #[cfg(not(miri))]
    proptest::proptest! {
        #[test]
        fn borrowed_target_writes_only_the_selected_scalar(
            index in 0..INTEGER_RUNNING_X_WORDS,
            value in -(1_i64 << 59)..(1_i64 << 59),
        ) {
            let mut context = index;
            let nil = execution_word_proof().nil();
            let mut scratch = [nil; INTEGER_RUNNING_X_WORDS];
            let context_ptr = core::ptr::from_mut(&mut context).cast();
            let scratch_ptr = scratch.as_mut_ptr().cast();
            // SAFETY: these distinct live loans remain exclusive through the call.
            unsafe {
                with_borrowed_target::<usize>(context_ptr, scratch_ptr, |context, scratch| {
                    scratch[*context] = execution_word_proof().small(value).unwrap();
                    0
                });
            }
            for (slot, word) in scratch.iter().enumerate() {
                if slot == index {
                    proptest::prop_assert_eq!(execution_word_proof().classify(*word).unwrap(),
                        dreamvm_term::DecodedExecutionWord::Small(value));
                } else {
                    proptest::prop_assert_eq!(*word, nil);
                }
            }
        }
    }

    #[test]
    fn contained_outcomes_keep_the_first_incident() {
        let mut incident = None;
        for (outcome, status) in [
            (NativeScalarBinaryOutcome::Success, 0),
            (NativeScalarBinaryOutcome::Mismatch, 1),
            (NativeScalarBinaryOutcome::BeforeInstruction, 2),
        ] {
            assert_eq!(contain(&mut incident, || Ok(outcome)), status);
            assert!(incident.is_none());
        }
        assert_eq!(contain(&mut incident, || Err(())), 3);
        let mut retried = false;
        assert_eq!(
            contain(&mut incident, || {
                retried = true;
                Ok(NativeScalarBinaryOutcome::Success)
            }),
            3
        );
        assert!(!retried);
        assert!(matches!(
            incident.take(),
            Some(ScalarBinaryIncident::Protocol)
        ));
        assert!(incident.take().is_none());
    }

    #[test]
    fn contained_panic_preserves_its_payload_once() {
        let mut incident = None;
        assert_eq!(contain(&mut incident, || std::panic::panic_any(23_u32)), 3);
        let Some(ScalarBinaryIncident::Panic(payload)) = incident.take() else {
            panic!("panic remains distinct from protocol refusal");
        };
        assert_eq!(payload.downcast_ref::<u32>(), Some(&23));
        assert!(incident.take().is_none());
    }
}
