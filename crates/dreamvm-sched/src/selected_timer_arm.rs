//! Selected native fiber timer source and pending arm ownership shared by
//! BEAM and native-only scheduler builds.

pub(crate) enum PendingNativeResidentSendSource {
    Encode(dreamvm_nif::SelectedEncodeRecipe),
    Build {
        owned: Vec<dreamvm_term::OwnedTerm>,
        plan: dreamvm_term::PreparedTermBuildPlan,
    },
    #[cfg(feature = "beam")]
    Owned(dreamvm_term::OwnedTerm),
}

/// One bounded selected fiber timer arm transaction.
///
/// The destination, deadline, and reference are scalar and frozen at ingress.
/// The source advances at most one owner-build stage per scheduler pass. No
/// wheel entry becomes visible until the final canonical payload is ready and
/// exact host storage has been reserved for an allocation-free commit.
pub(crate) struct PendingResidentFiberTimerArm {
    destination: Option<dreamvm_timer::SelectedTimerDestination>,
    deadline: u64,
    timer_ref: dreamvm_term::Ref,
    kind: dreamvm_timer::DeliveryKind,
    source: Option<PendingResidentFiberTimerSource>,
}

/// Move-only timer payload source retained across bounded build passes.
pub(crate) enum PendingResidentFiberTimerSource {
    /// The application payload has not yet become a canonical owner.
    Payload(PendingNativeResidentSendSource),
    /// A wrapped timer has built its message but not its timeout envelope.
    Wrap(dreamvm_term::OwnedTerm),
    /// The bare payload or wrapped envelope is the final wheel payload.
    Final(PendingNativeResidentSendSource),
}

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

impl Drop for PendingResidentFiberTimerArm {
    fn drop(&mut self) {
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(self.source.take());
        })) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}
#[cfg(feature = "beam")]
pub(crate) enum PendingNativeResidentSendSourceFlight {
    Encode(dreamvm_nif::SelectedEncodeRecipeTransfer),
    Build {
        owned: Vec<dreamvm_term::OwnedTerm>,
        plan: dreamvm_term::PreparedTermBuildPlanTransfer,
    },
    Owned(dreamvm_term::OwnedTerm),
}
#[cfg(feature = "beam")]
impl PendingNativeResidentSendSource {
    pub(crate) fn into_owner_transfer(self) -> PendingNativeResidentSendSourceFlight {
        match self {
            Self::Encode(value) => {
                PendingNativeResidentSendSourceFlight::Encode(value.into_transfer())
            }
            Self::Build { owned, plan } => {
                let plan = plan.into_transfer();
                PendingNativeResidentSendSourceFlight::Build { owned, plan }
            }
            Self::Owned(value) => PendingNativeResidentSendSourceFlight::Owned(value),
        }
    }
}
#[cfg(feature = "beam")]
impl PendingNativeResidentSendSourceFlight {
    pub(crate) fn restore(self) -> PendingNativeResidentSendSource {
        match self {
            Self::Encode(value) => PendingNativeResidentSendSource::Encode(value.restore()),
            Self::Build { owned, plan } => {
                let plan = plan.restore();
                PendingNativeResidentSendSource::Build { owned, plan }
            }
            Self::Owned(value) => PendingNativeResidentSendSource::Owned(value),
        }
    }
}
#[cfg(feature = "beam")]
pub(crate) enum PendingResidentFiberTimerSourceFlight {
    Payload(PendingNativeResidentSendSourceFlight),
    Wrap(dreamvm_term::OwnedTerm),
    Final(PendingNativeResidentSendSourceFlight),
}
#[cfg(feature = "beam")]
impl PendingResidentFiberTimerSource {
    pub(crate) fn into_owner_transfer(self) -> PendingResidentFiberTimerSourceFlight {
        match self {
            Self::Payload(value) => {
                let value = value.into_owner_transfer();
                PendingResidentFiberTimerSourceFlight::Payload(value)
            }
            Self::Wrap(value) => PendingResidentFiberTimerSourceFlight::Wrap(value),
            Self::Final(value) => {
                let value = value.into_owner_transfer();
                PendingResidentFiberTimerSourceFlight::Final(value)
            }
        }
    }
}
#[cfg(feature = "beam")]
impl PendingResidentFiberTimerSourceFlight {
    pub(crate) fn restore(self) -> PendingResidentFiberTimerSource {
        match self {
            Self::Payload(value) => {
                let value = value.restore();
                PendingResidentFiberTimerSource::Payload(value)
            }
            Self::Wrap(value) => PendingResidentFiberTimerSource::Wrap(value),
            Self::Final(value) => {
                let value = value.restore();
                PendingResidentFiberTimerSource::Final(value)
            }
        }
    }
}
#[cfg(feature = "beam")]
pub(crate) struct PendingResidentFiberTimerArmFlight {
    destination: Option<dreamvm_timer::SelectedTimerDestination>,
    deadline: u64,
    timer_ref: dreamvm_term::Ref,
    kind: dreamvm_timer::DeliveryKind,
    source: Option<PendingResidentFiberTimerSourceFlight>,
}
#[cfg(feature = "beam")]
impl PendingResidentFiberTimerArm {
    pub(crate) fn into_owner_transfer(mut self) -> PendingResidentFiberTimerArmFlight {
        let destination = self.destination.take();
        let deadline = self.deadline;
        let timer_ref = self.timer_ref.clone();
        let kind = self.kind;
        let source = self.source.take();
        let source = source.map(PendingResidentFiberTimerSource::into_owner_transfer);
        PendingResidentFiberTimerArmFlight {
            destination,
            deadline,
            timer_ref,
            kind,
            source,
        }
    }
}
#[cfg(feature = "beam")]
impl PendingResidentFiberTimerArmFlight {
    pub(crate) fn restore(mut self) -> PendingResidentFiberTimerArm {
        let destination = self.destination.take();
        let deadline = self.deadline;
        let timer_ref = self.timer_ref.clone();
        let kind = self.kind;
        let source = self.source.take();
        let source = source.map(PendingResidentFiberTimerSourceFlight::restore);
        PendingResidentFiberTimerArm {
            destination,
            deadline,
            timer_ref,
            kind,
            source,
        }
    }
}

#[cfg(feature = "beam")]
impl Drop for PendingResidentFiberTimerArmFlight {
    fn drop(&mut self) {
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(self.source.take());
        })) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}
