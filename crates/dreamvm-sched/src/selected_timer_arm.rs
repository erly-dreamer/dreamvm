//! Selected native fiber timer source and pending arm ownership shared by
//! BEAM and native-only scheduler builds.

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum PendingNativeResidentSendSource {
    Encode(dreamvm_nif::SelectedEncodeRecipe),
    Build {
        owned: Vec<dreamvm_term::OwnedTerm>,
        plan: dreamvm_term::PreparedTermBuildPlan,
    },
    Owned(dreamvm_term::OwnedTerm),
}

/// One bounded selected fiber timer arm transaction.
///
/// The destination, deadline, and reference are scalar and frozen at ingress.
/// The source advances at most one owner-build stage per scheduler pass. No
/// wheel entry becomes visible until the final canonical payload is ready and
/// exact host storage has been reserved for an allocation-free commit.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct PendingResidentFiberTimerArm {
    destination: Option<dreamvm_timer::SelectedTimerDestination>,
    deadline: u64,
    timer_ref: dreamvm_term::Ref,
    kind: dreamvm_timer::DeliveryKind,
    source: Option<PendingResidentFiberTimerSource>,
}

/// Move-only timer payload source retained across bounded build passes.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum PendingResidentFiberTimerSource {
    /// The application payload has not yet become a canonical owner.
    Payload(PendingNativeResidentSendSource),
    /// A wrapped timer has built its message but not its timeout envelope.
    Wrap(dreamvm_term::OwnedTerm),
    /// The bare payload or wrapped envelope is the final wheel payload.
    Final(PendingNativeResidentSendSource),
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PendingResidentFiberTimerArm {
    pub(crate) fn new(
        destination: dreamvm_timer::SelectedTimerDestination,
        deadline: u64,
        timer_ref: dreamvm_term::Ref,
        kind: dreamvm_timer::DeliveryKind,
        recipe: dreamvm_nif::SelectedEncodeRecipe,
    ) -> Self {
        debug_assert!(matches!(
            kind,
            dreamvm_timer::DeliveryKind::Wrapped | dreamvm_timer::DeliveryKind::Bare
        ));
        Self {
            destination: Some(destination),
            deadline,
            timer_ref,
            kind,
            source: Some(PendingResidentFiberTimerSource::Payload(
                PendingNativeResidentSendSource::Encode(recipe),
            )),
        }
    }

    pub(crate) fn from_parts(
        destination: dreamvm_timer::SelectedTimerDestination,
        deadline: u64,
        timer_ref: dreamvm_term::Ref,
        kind: dreamvm_timer::DeliveryKind,
        source: PendingResidentFiberTimerSource,
    ) -> Self {
        Self {
            destination: Some(destination),
            deadline,
            timer_ref,
            kind,
            source: Some(source),
        }
    }

    pub(crate) fn into_parts(
        mut self,
    ) -> (
        dreamvm_timer::SelectedTimerDestination,
        u64,
        dreamvm_term::Ref,
        dreamvm_timer::DeliveryKind,
        PendingResidentFiberTimerSource,
    ) {
        (
            self.destination
                .take()
                .expect("a pending timer retains its exact destination"),
            self.deadline,
            self.timer_ref.clone(),
            self.kind,
            self.source
                .take()
                .expect("a pending timer retains its exact payload source"),
        )
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for PendingResidentFiberTimerArm {
    fn drop(&mut self) {
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(self.source.take());
        })) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}
