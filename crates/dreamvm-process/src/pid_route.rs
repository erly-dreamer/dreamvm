//! Observational exact-route comparison and PID-targeted transport binding.
//!
//! This module deliberately grants no arrival, resident, wake, or movement
//! authority. A route relation describes two coherent observations, and a
//! routed signal only proves that its payload names the PID in its observation.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::sync::Arc;

use dreamvm_resources::cross_sched::CrossSchedSignal;
use dreamvm_term::Pid;

use crate::pid_directory::{PidMigrationError, ResolvedPidRoute, ResolvedPidRouteState};

/// Relationship between an observed PID route and one fresh coherent read.
///
/// Every route observation pins its exact generation cell, but every variant
/// remains observational. In particular, [`Self::Current`] grants no admission
/// or resident access, and the `current` resolution carried by
/// [`Self::Superseded`] may itself become stale immediately. A consumer must
/// reject an old observation before it retries with that newer resolution.
#[doc(hidden)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PidRouteRelation {
    /// The exact key, phase, home, and producer still match.
    Current,
    /// The same generation and producer advanced through a valid transition.
    Superseded {
        /// Fresh coherent resolution that may be used for a bounded retry.
        current: ResolvedPidRoute,
    },
    /// The observed PID no longer has a live routed publication.
    NotLive,
    /// The PID now names another directory generation.
    StaleGeneration,
    /// A forged or corrupt observation presents another stable arrival authority.
    StaleProducer,
    /// The observation carries an epoch newer than the directory's current one.
    FutureEpoch,
    /// The two observations imply a lifecycle or route transition that is invalid.
    CorruptTransition,
    /// Either observation exposes `Moving`, which production routing has not adopted.
    UnexpectedMoving,
}

/// Failure to bind a scheduler transport record to one resolved PID route.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RoutedPidSignalError {
    /// The record is scheduler control rather than PID-targeted work.
    NotPidTargeted,
    /// Either side lacks a VM-local identity key or the exact keys differ.
    TargetMismatch,
}

/// A PID-targeted scheduler record bound to one exact route observation.
///
/// Construction proves only that the signal and route name the same PID. The
/// value does not reserve arrival admission, keep the route current, authorize
/// resident mutation, or make the record deliverable. A receiver must
/// re-resolve the route and classify the result before acting.
#[doc(hidden)]
#[must_use = "a routed PID signal must be re-resolved or terminally classified"]
#[derive(Debug)]
pub struct RoutedPidSignal {
    route: ResolvedPidRoute,
    signal: CrossSchedSignal,
}

impl RoutedPidSignal {
    /// Bind one PID-targeted signal to a route observation of that exact PID.
    ///
    /// # Errors
    ///
    /// Returns [`RoutedPidSignalError::NotPidTargeted`] for scheduler controls
    /// and [`RoutedPidSignalError::TargetMismatch`] when either side lacks a
    /// VM-local identity key or the exact keys differ.
    pub fn new(
        route: ResolvedPidRoute,
        signal: CrossSchedSignal,
    ) -> Result<Self, RoutedPidSignalError> {
        let Some(target) = pid_target(&signal) else {
            return Err(RoutedPidSignalError::NotPidTargeted);
        };
        if !same_exact_local_pid(target, route.key().pid()) {
            return Err(RoutedPidSignalError::TargetMismatch);
        }
        Ok(Self { route, signal })
    }

    /// Optimistic route observation bound to this signal.
    #[must_use]
    pub const fn route(&self) -> &ResolvedPidRoute {
        &self.route
    }

    /// PID-targeted scheduler record carried by this envelope.
    #[must_use]
    pub const fn signal(&self) -> &CrossSchedSignal {
        &self.signal
    }

    /// Exact PID named by both the route and signal.
    #[must_use]
    pub fn target(&self) -> &Pid {
        self.route.key().pid()
    }

    /// Consume the envelope and recover its observational route and record.
    #[must_use]
    pub fn into_parts(self) -> (ResolvedPidRoute, CrossSchedSignal) {
        (self.route, self.signal)
    }
}

pub(crate) fn classify_re_resolution(
    observed: &ResolvedPidRoute,
    current: Result<ResolvedPidRoute, PidMigrationError>,
) -> PidRouteRelation {
    let current = match current {
        Ok(current) => current,
        Err(PidMigrationError::NotLive) => return PidRouteRelation::NotLive,
        Err(
            PidMigrationError::ForeignPid
            | PidMigrationError::RoutesDisabled
            | PidMigrationError::MissingRoute
            | PidMigrationError::NotActive
            | PidMigrationError::StaleGeneration
            | PidMigrationError::StaleEpoch
            | PidMigrationError::StaleSource
            | PidMigrationError::StaleDestination
            | PidMigrationError::SameDestination
            | PidMigrationError::HomeOutOfRange
            | PidMigrationError::RouteEpochExhausted
            | PidMigrationError::CorruptState,
        ) => return PidRouteRelation::CorruptTransition,
        #[cfg(feature = "term-heap-kernel-migration")]
        Err(PidMigrationError::ArrivalIngressInstalled) => {
            return PidRouteRelation::CorruptTransition;
        }
    };

    if !same_exact_local_pid(observed.key().pid(), current.key().pid()) {
        return PidRouteRelation::CorruptTransition;
    }
    if observed.key().directory_generation() != current.key().directory_generation() {
        return PidRouteRelation::StaleGeneration;
    }
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    if !Arc::ptr_eq(observed.producer(), current.producer()) {
        return PidRouteRelation::StaleProducer;
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    if !observed.same_arrival_cell(&current) {
        return PidRouteRelation::StaleProducer;
    }
    if matches!(observed.state(), ResolvedPidRouteState::Moving { .. })
        || matches!(current.state(), ResolvedPidRouteState::Moving { .. })
    {
        return PidRouteRelation::UnexpectedMoving;
    }

    let observed_epoch = observed.key().route_epoch().get();
    let current_epoch = current.key().route_epoch().get();
    if observed_epoch > current_epoch {
        return PidRouteRelation::FutureEpoch;
    }
    if observed_epoch == current_epoch {
        if observed.state() == current.state() {
            return PidRouteRelation::Current;
        }
        if valid_same_epoch_activation(observed.state(), current.state()) {
            return PidRouteRelation::Superseded { current };
        }
        return PidRouteRelation::CorruptTransition;
    }
    if valid_later_epoch_transition(observed.state(), current.state()) {
        PidRouteRelation::Superseded { current }
    } else {
        PidRouteRelation::CorruptTransition
    }
}

fn same_exact_local_pid(left: &Pid, right: &Pid) -> bool {
    let (Some(left), Some(right)) = (
        left.exact_local_identity_key(),
        right.exact_local_identity_key(),
    ) else {
        return false;
    };
    left == right
}

fn valid_same_epoch_activation(
    observed: ResolvedPidRouteState,
    current: ResolvedPidRouteState,
) -> bool {
    matches!(
        (observed, current),
        (
            ResolvedPidRouteState::PendingSpawn { home: observed_home },
            ResolvedPidRouteState::Active { home: current_home },
        ) if observed_home == current_home
    )
}

fn valid_later_epoch_transition(
    observed: ResolvedPidRouteState,
    current: ResolvedPidRouteState,
) -> bool {
    matches!(
        (observed, current),
        (
            ResolvedPidRouteState::PendingSpawn { .. } | ResolvedPidRouteState::Active { .. },
            ResolvedPidRouteState::Active { .. },
        )
    )
}

fn pid_target(signal: &CrossSchedSignal) -> Option<&Pid> {
    match signal {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        CrossSchedSignal::IntrospectRequest { target, .. }
        | CrossSchedSignal::CheckProcessCode { target, .. } => Some(target),
        CrossSchedSignal::Send { target, .. }
        | CrossSchedSignal::Link { target, .. }
        | CrossSchedSignal::Unlink { target, .. }
        | CrossSchedSignal::UnlinkAck { target, .. }
        | CrossSchedSignal::Monitor { target, .. }
        | CrossSchedSignal::Demonitor { target, .. }
        | CrossSchedSignal::MonitorDown { target, .. }
        | CrossSchedSignal::Exit { target, .. }
        | CrossSchedSignal::GroupLeader { target, .. }
        | CrossSchedSignal::SystemTask { target, .. }
        | CrossSchedSignal::IntrospectReply { target, .. }
        | CrossSchedSignal::SuspendProcess { target, .. }
        | CrossSchedSignal::ResumeProcess { target, .. }
        | CrossSchedSignal::ReleaseSuspend { target, .. }
        | CrossSchedSignal::SetTraceFlags { target, .. } => Some(target),
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        CrossSchedSignal::Wake { target } => Some(target),
        #[cfg(feature = "term-heap-kernel-migration")]
        CrossSchedSignal::AutoloadReady { target } => Some(target),
        #[cfg(feature = "term-heap-kernel-migration")]
        CrossSchedSignal::PortMonitorDown(down) => Some(down.target()),
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        CrossSchedSignal::AccessTimer { .. } => None,
    }
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use std::sync::Arc;

    use dreamvm_term::VmIdentityDomain;

    use crate::inbox::Inbox;
    use crate::live_set::PublicationPhase;
    use crate::{PidDirectory, PidGenerator};

    fn directory() -> (Arc<PidDirectory>, VmIdentityDomain) {
        let domain = VmIdentityDomain::new();
        (
            PidDirectory::new(domain.clone(), Arc::new(PidGenerator::new()), 4),
            domain,
        )
    }

    fn publish(directory: &Arc<PidDirectory>) -> ResolvedPidRoute {
        directory.enable_inbox_routes();
        let mut reservation = directory.reserve_fresh().expect("fresh PID");
        let pid = reservation.pid().clone();
        let producer = Inbox::new().producer();
        reservation
            .prepare_publication(Some((0, producer)), PublicationPhase::Active)
            .expect("active route");
        reservation.publish();
        directory.resolve_route(&pid).expect("resolved route")
    }

    #[test]
    fn routed_signal_binds_and_recovers_the_exact_target() {
        let (directory, _) = directory();
        let route = publish(&directory);
        let target = route.key().pid().clone();
        let envelope = RoutedPidSignal::new(
            route.clone(),
            CrossSchedSignal::Wake {
                target: target.clone(),
            },
        )
        .expect("matching PID signal");

        assert_eq!(envelope.target(), &target);
        assert_eq!(envelope.route(), &route);
        assert!(matches!(
            envelope.signal(),
            CrossSchedSignal::Wake { target: wake_target } if wake_target == &target
        ));
        let (recovered_route, recovered_signal) = envelope.into_parts();
        assert_eq!(recovered_route, route);
        assert!(matches!(
            recovered_signal,
            CrossSchedSignal::Wake { target: wake_target } if wake_target == target
        ));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn routed_signal_rejects_another_pid_and_scheduler_control() {
        let (directory, domain) = directory();
        let route = publish(&directory);
        let other = publish(&directory).key().pid().clone();
        assert_eq!(
            RoutedPidSignal::new(route.clone(), CrossSchedSignal::Wake { target: other },)
                .unwrap_err(),
            RoutedPidSignalError::TargetMismatch
        );

        let target = route.key().pid().clone();
        let timer_ref = domain.mint_ref([1, 0, 0]).expect("local timer ref");
        let req_ref = domain.mint_ref([2, 0, 0]).expect("local request ref");
        assert_eq!(
            RoutedPidSignal::new(
                route,
                CrossSchedSignal::AccessTimer {
                    arming_home: 0,
                    timer_ref,
                    requester: target,
                    req_ref,
                    cancel: false,
                    async_mode: false,
                    info: true,
                },
            )
            .unwrap_err(),
            RoutedPidSignalError::NotPidTargeted
        );
    }

    #[test]
    fn routed_signal_rejects_beam_equal_pids_without_exact_local_provenance() {
        let (directory, _) = directory();
        let route = publish(&directory);
        let local = route.key().pid().clone();
        let foreign_domain = VmIdentityDomain::new();
        let foreign = foreign_domain
            .mint_pid(local.id(), local.serial())
            .expect("visible-equal foreign PID");
        assert_eq!(foreign, local, "BEAM values intentionally compare equal");
        assert!(
            foreign.exact_local_identity_key() != local.exact_local_identity_key(),
            "independent VM domains retain distinct exact identity keys"
        );
        assert_eq!(
            RoutedPidSignal::new(route.clone(), CrossSchedSignal::Wake { target: foreign },)
                .unwrap_err(),
            RoutedPidSignalError::TargetMismatch
        );

        let external = Pid::external(local.to_erly());
        assert_eq!(external, local, "the external projection is BEAM-equal");
        assert!(external.exact_local_identity_key().is_none());
        assert_eq!(
            RoutedPidSignal::new(route, CrossSchedSignal::Wake { target: external }).unwrap_err(),
            RoutedPidSignalError::TargetMismatch
        );
    }
}
