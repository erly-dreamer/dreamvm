//! Process-rooted socket metadata ownership and final publication.

use super::{Arc, Atom, Pid, Slot, SockState};
use dreamvm_bif_traits::NativeOutcome;
use dreamvm_error::{YieldingBifContinuation, YieldingBifSeed, YieldingBifStart,
    YieldingBifStep, YieldingMapSnapshotId, YieldingResumeContext,
    YieldingResumeFailure, YieldingRootId, YieldingRootSeed};
use dreamvm_term::OwnedTerm;

pub(super) fn start_set<'call>(slot: Arc<Slot>, caller: Pid) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(MetaSeed { slot, caller: Some(caller) }))
}

pub(super) fn start_get<'call>(slot: Arc<Slot>) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(MetaSeed { slot, caller: None }))
}

struct MetaSeed { slot: Arc<Slot>, caller: Option<Pid> }

impl YieldingBifSeed for MetaSeed {
    fn root_seed_count(&self) -> usize { usize::from(self.caller.is_some()) }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (self.caller.is_some() && index == 0).then_some(YieldingRootSeed::Argument(3))
    }
    fn bind(self: Box<Self>, roots: &[YieldingRootId], snapshots: &[YieldingMapSnapshotId])
        -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if roots.len() != self.root_seed_count() || !snapshots.is_empty() {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        Ok(Box::new(MetaContinuation {
            slot: self.slot, caller: self.caller, root: roots.first().copied(), value: None,
        }))
    }
}

struct MetaContinuation {
    slot: Arc<Slot>,
    caller: Option<Pid>,
    root: Option<YieldingRootId>,
    value: Option<OwnedTerm>,
}

/// Retire each move-only graph outside socket locks, including cancellation.
/// The panic payload is also contained because it can own a hostile destructor.
pub(super) fn retire(value: Option<OwnedTerm>) -> bool {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(value))) {
        Ok(()) => false,
        Err(payload) => { std::mem::forget(payload); true }
    }
}

/// Release metadata when a descriptor conversion ends in the terminal Closed
/// state. Declare this before the conversion's state lock so that lock retires
/// first; a temporary Closed state restored before return keeps its metadata.
pub(super) struct ClosedMetadataRetirement<'slot>(pub(super) &'slot Slot);

impl Drop for ClosedMetadataRetirement<'_> {
    fn drop(&mut self) {
        let value = {
            let state = self.0.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if !matches!(&*state, SockState::Closed) { return; }
            self.0.otp.lock().unwrap_or_else(std::sync::PoisonError::into_inner).meta.take()
        };
        let _ = retire(value);
    }
}

impl Drop for MetaContinuation {
    fn drop(&mut self) { let _ = retire(self.value.take()); }
}

fn return_error(context: &mut YieldingResumeContext<'_>, reason: &'static str)
    -> Result<YieldingBifStep, YieldingResumeFailure> {
    context.return_term(&[], |builder, _| {
        let error = builder.atom(Atom::known("error"))?;
        let reason = builder.atom(Atom::known(reason))?;
        let result = builder.tuple(&[error, reason])?;
        builder.select_result(result)
    })?;
    Ok(YieldingBifStep::Complete { reductions: 1 })
}

fn return_not_owner(context: &mut YieldingResumeContext<'_>)
    -> Result<YieldingBifStep, YieldingResumeFailure> {
    context.return_term(&[], |builder, _| {
        let error = builder.atom(Atom::known("error"))?;
        let invalid = builder.atom(Atom::known("invalid"))?;
        let not_owner = builder.atom(Atom::known("not_owner"))?;
        let reason = builder.tuple(&[invalid, not_owner])?;
        let result = builder.tuple(&[error, reason])?;
        builder.select_result(result)
    })?;
    Ok(YieldingBifStep::Complete { reductions: 1 })
}

impl YieldingBifContinuation for MetaContinuation {
    fn resume(&mut self, context: &mut YieldingResumeContext<'_>)
        -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.caller.is_some() && self.value.is_none() {
            {
                let state = self.slot.state.lock().expect("socket slot poisoned");
                if matches!(&*state, SockState::Closed) { return return_error(context, "closed"); }
                let owner = self.slot.owner.lock().expect("socket owner poisoned");
                if owner.as_ref() != self.caller.as_ref() { return return_not_owner(context); }
            }
            let root = self.root.ok_or(YieldingResumeFailure::BackendInvariant)?;
            let mut values = context.take_owned_roots(&[root])?;
            if values.len() != 1 { return Err(YieldingResumeFailure::BackendInvariant); }
            self.value = values.pop();
            self.root = None;
        }
        let state = self.slot.state.lock().expect("socket slot poisoned");
        if matches!(&*state, SockState::Closed) {
            return return_error(context, "closed");
        }
        if let Some(caller) = &self.caller {
            let owner = self.slot.owner.lock().expect("socket owner poisoned");
            if owner.as_ref() != Some(caller) { return return_not_owner(context); }
            context.return_term(&[], |builder, _| {
                let ok = builder.atom(Atom::known("ok"))?;
                builder.select_result(ok)
            })?;
            let old = self.slot.otp.lock().expect("socket otp options poisoned")
                .meta.replace(self.value.take().expect("setter retains its detached value"));
            drop(owner);
            drop(state);
            let _ = retire(old);
        } else {
            if self.value.is_none() {
                self.value = Some(self.slot.otp.lock().expect("socket otp options poisoned")
                    .meta.as_ref().cloned().unwrap_or_else(|| OwnedTerm::portable_atom(Atom::known("undefined"))));
            }
            // Keep the open-state lock through result admission, as OTP does.
            context.return_owned_term_build(self.value.as_ref().expect("getter retains its snapshot").clone(), |builder, roots| {
                let ok = builder.atom(Atom::known("ok"))?;
                let value = builder.existing(roots.get(0).ok_or(
                    dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                )?)?;
                let result = builder.tuple(&[ok, value])?;
                builder.select_result(result)
            })?;
        }
        Ok(YieldingBifStep::Complete { reductions: 1 })
    }
}
