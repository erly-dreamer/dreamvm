//! Selected classic-inet controlling-process transaction vocabulary.
//!
//! The concrete TCP and UDP resources live in `dreamvm-bif-inet`, while the
//! process-aware BIF effect and scheduler transaction live above this crate.
//! These purpose-specific traits let those layers exchange one socket
//! authority without exposing a provider resource type, process word, or
//! owning BEAM term.

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
};

use dreamvm_term::{Pid, RegionSetTermProjectionRejection, RegionSetTermRef, ResourceRef};

use crate::socket_delivery::ActiveMode;

/// Classic inet protocol whose controlling process is changing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectedInetControlProtocol {
    /// Use the called TCP wrapper's queued-message grammar.
    ///
    /// Admission may resolve any live classic TCP, listener, or UDP resource;
    /// this value selects wrapper semantics rather than provider kind.
    Tcp,
    /// Use the called UDP wrapper's queued-message grammar.
    ///
    /// Admission may resolve any live classic TCP, listener, or UDP resource.
    /// This grammar also recognizes OTP's queued SCTP tuple shape, without
    /// activating a direct selected `gen_sctp:controlling_process/2` route.
    Udp,
}

/// Observable reason returned by a failed controlling-process operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectedInetControlError {
    /// The target PID cannot become the descriptor owner.
    Badarg,
    /// The classic socket handle was already closed.
    Closed,
    /// The descriptor disappeared or rejected the owner transition.
    Einval,
    /// The caller ceased to be the controlling process before the cutoff.
    NotOwner,
}

/// Final selected controlling-process result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectedInetControlResult {
    /// Ownership transfer, or TCP's closed-message short circuit, completed.
    Ok,
    /// OTP-compatible returned error tuple reason.
    Error(SelectedInetControlError),
}

/// Selected mailbox action for one controlling-process sweep candidate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectedInetMailboxDisposition {
    /// The message is unrelated or is an excluded socket notification.
    Keep,
    /// Forward the message to the new owner and continue the ordered scan.
    Forward,
    /// Forward TCP's closed notification and remember not to retarget.
    ///
    /// OTP keeps scanning after `{tcp_closed, Socket}` so a later matching
    /// message already in the old owner's mailbox is forwarded too. The
    /// latched closed state is consumed only after the scan reaches empty.
    ForwardAndLatchClosed,
}

/// Provider-owned classic socket authority before its reader is quiesced.
///
/// Starting the pause consumes the authority. The returned future completes
/// only after the active reader can no longer publish an old-owner delivery.
/// Cancellation before the registry cutoff restores the sampled reader mode
/// under the old owner. Cancellation after the cutoff is represented by the
/// paused authority below and deliberately leaves the resource passive.
pub trait SelectedInetControlSource: Send {
    /// Exact socket identity used by the mailbox sweep predicate.
    fn socket(&self) -> &ResourceRef;

    /// TCP or UDP forwarding grammar.
    fn protocol(&self) -> SelectedInetControlProtocol;

    /// Current provider owner, when the live resource records one.
    fn owner(&self) -> Option<Pid>;

    /// Make the provider reader passive and wait for it to quiesce.
    ///
    /// The delivery registry deliberately remains active during this wait, so
    /// the scheduler can drain every message the reader published before the
    /// quiescence acknowledgement into the old owner's mailbox.
    #[allow(
        clippy::type_complexity,
        reason = "the future returns the exact quiesced provider or its terminal control result"
    )]
    fn begin_quiesce(
        self: Box<Self>,
    ) -> Pin<
        Box<
            dyn Future<
                    Output = Result<
                        Box<dyn SelectedQuiescedInetControlSource>,
                        SelectedInetControlResult,
                    >,
                > + Send,
        >,
    >;
}

/// Provider reader quiescence retained before the registry cutoff.
///
/// The scheduler must drain both its retained socket-delivery FIFO and the
/// still-active registry for this socket before calling [`Self::pause_registry`].
pub trait SelectedQuiescedInetControlSource: Send {
    /// Exact socket identity used to drain the old-owner delivery prefix.
    fn socket(&self) -> &ResourceRef;

    /// TCP or UDP forwarding grammar.
    fn protocol(&self) -> SelectedInetControlProtocol;

    /// Owner validated before reader quiescence began.
    fn old_owner(&self) -> &Pid;

    /// Establish the atomic registry cutoff after the scheduler drained I/O.
    ///
    /// # Errors
    ///
    /// Returns the provider's terminal control result if the cutoff cannot be
    /// established. The consumed provider retains its cancellation semantics.
    fn pause_registry(
        self: Box<Self>,
    ) -> Result<Box<dyn SelectedPausedInetControlSource>, SelectedInetControlResult>;
}

/// One preadmitted canonical classic owner-link replacement.
///
/// The original port graph retains the only link membership authority.
#[doc(hidden)]
pub trait SelectedInetOwnerLinkTransfer: Send {
    /// Commit the provider owner and its link replacement under the same graph
    /// loan. A false provider result leaves the graph unchanged.
    fn commit_with_owner(&mut self, set_owner: &mut dyn FnMut() -> bool) -> bool;
}

// The fallibly admitted one-element owner seat converts to a boxed array
// without another allocation before entering the original grant.
impl<T: SelectedInetOwnerLinkTransfer> SelectedInetOwnerLinkTransfer for [T; 1] {
    fn commit_with_owner(&mut self, set_owner: &mut dyn FnMut() -> bool) -> bool {
        self[0].commit_with_owner(set_owner)
    }
}

/// Provider-owned socket after the active reader and registry are passive.
///
/// Mailbox forwarding happens while this token is retained. Dropping it keeps
/// the old owner and passive mode, matching OTP after a failed `port_connect`
/// or a cancellation beyond the pause cutoff.
pub trait SelectedPausedInetControlSource: Send {
    /// Original canonical port, absent for native resource APIs.
    fn canonical_port(&self) -> Option<&dreamvm_term::Port> {
        None
    }

    /// Retarget with the original admitted canonical graph credit.
    fn retarget_with_link(
        self: Box<Self>,
        new_owner: Pid,
        transfer: Option<Box<dyn SelectedInetOwnerLinkTransfer>>,
    ) -> SelectedInetControlResult {
        if transfer.is_some() {
            self.finish_passive(SelectedInetControlResult::Error(
                SelectedInetControlError::Badarg,
            ))
        } else {
            self.retarget(new_owner)
        }
    }

    /// Exact socket identity retained across the pause.
    fn socket(&self) -> &ResourceRef;

    /// Protocol whose mailbox predicate was selected.
    fn protocol(&self) -> SelectedInetControlProtocol;

    /// Owner validated immediately before the pause.
    fn old_owner(&self) -> &Pid;

    /// Active state sampled before the forced passive transition.
    fn prior_active(&self) -> ActiveMode;

    /// Classify one old-owner mailbox value under its exact resident borrow.
    ///
    /// This is a pure lexical read. It never clones the message owner and does
    /// not advance receive or send trace state; the scheduler performs those
    /// adjacent transitions only after it has detached the selected message.
    ///
    /// # Errors
    ///
    /// Returns the resident term projection rejection if the message cannot be
    /// inspected under its supplied lexical borrow.
    fn classify_message(
        &self,
        message: &RegionSetTermRef<'_>,
    ) -> Result<SelectedInetMailboxDisposition, RegionSetTermProjectionRejection>;

    /// Atomically select the new owner, then restore the sampled active mode.
    fn retarget(self: Box<Self>, new_owner: Pid) -> SelectedInetControlResult;

    /// Complete without changing owner or restoring active delivery.
    ///
    /// This is TCP's queued-closed short circuit and the failed-target partial
    /// effect. The supplied result is returned unchanged.
    fn finish_passive(
        self: Box<Self>,
        result: SelectedInetControlResult,
    ) -> SelectedInetControlResult;
}

/// Move-only target-side authority for one selected owner grant.
///
/// The old owner creates this only after forwarding the complete matching
/// mailbox prefix. Admission to the proposed new owner's ordered signal queue
/// is the liveness decision: service commits the provider owner while that
/// target remains resident, while rejection or target exit drops the grant and
/// leaves the provider old-owned and passive with a `badarg` result.
#[must_use = "an inet owner grant must commit or fail closed"]
pub struct SelectedInetControlGrant {
    source: Option<Box<dyn SelectedPausedInetControlSource>>,
    ack: Option<SelectedInetControlAck>,
    owner_link: Option<Box<dyn SelectedInetOwnerLinkTransfer>>,
}

impl SelectedInetControlGrant {
    /// Bind the exact passive provider authority to its caller completion.
    pub fn new(
        source: Box<dyn SelectedPausedInetControlSource>,
        ack: SelectedInetControlAck,
    ) -> Self {
        Self {
            source: Some(source),
            ack: Some(ack),
            owner_link: None,
        }
    }

    /// Retain the original preadmitted graph replacement in this grant.
    pub fn with_owner_link(
        mut self,
        transfer: Option<Box<dyn SelectedInetOwnerLinkTransfer>>,
    ) -> Self {
        self.owner_link = transfer;
        self
    }

    /// Commit the new owner while its ordered target signal is being served.
    ///
    /// # Panics
    ///
    /// Panics if an unconsumed grant has lost its passive source or caller
    /// completion, violating its unique ownership invariant.
    pub fn commit(mut self, new_owner: Pid) {
        let source = self
            .source
            .take()
            .expect("one inet owner grant retains its passive source");
        let result = source.retarget_with_link(new_owner, self.owner_link.take());
        self.ack
            .take()
            .expect("one inet owner grant retains its caller completion")
            .complete(result);
    }

    /// Finish an already-decided passive terminal without changing owner.
    ///
    /// # Panics
    ///
    /// Panics if an unconsumed grant has lost its passive source or caller
    /// completion, violating its unique ownership invariant.
    pub fn finish_passive(mut self, result: SelectedInetControlResult) {
        let source = self
            .source
            .take()
            .expect("one inet owner grant retains its passive source");
        let result = source.finish_passive(result);
        self.ack
            .take()
            .expect("one inet owner grant retains its caller completion")
            .complete(result);
    }

    /// Recover the exact passive provider and caller acknowledgement before
    /// the grant enters a target signal queue.
    ///
    /// # Panics
    ///
    /// Panics if an unconsumed grant has lost its passive source or caller
    /// completion, violating its unique ownership invariant.
    pub fn into_parts(
        mut self,
    ) -> (
        Box<dyn SelectedPausedInetControlSource>,
        SelectedInetControlAck,
    ) {
        let source = self
            .source
            .take()
            .expect("one inet owner grant retains its passive source");
        let ack = self
            .ack
            .take()
            .expect("one inet owner grant retains its caller completion");
        (source, ack)
    }
}

impl Drop for SelectedInetControlGrant {
    fn drop(&mut self) {
        let result = SelectedInetControlResult::Error(SelectedInetControlError::Badarg);
        if let Some(source) = self.source.take()
            && let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                source.finish_passive(result)
            }))
        {
            // A hostile panic payload can itself panic on drop. The provider
            // boundary is already being retired, so leaking that diagnostic
            // owner is safer than unwinding through a signal-queue destructor.
            std::mem::forget(payload);
        }
        if let Some(ack) = self.ack.take() {
            ack.complete(result);
        }
    }
}

impl std::fmt::Debug for SelectedInetControlGrant {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedInetControlGrant")
            .field("source", &self.source.is_some())
            .field("ack", &self.ack.is_some())
            .finish()
    }
}

/// Original source-free primitive port-connect effect served at the target.
#[doc(hidden)]
pub trait SelectedPrimitivePortConnectEffect: Send {
    /// Qualify the serving target and commit the original provider/graph effect.
    fn serve(
        &mut self,
        target: &Pid,
        deliveries: &Arc<crate::socket_delivery::SocketDeliveryRegistry>,
    ) -> SelectedPrimitivePortConnectOutcome;
}
impl<T: SelectedPrimitivePortConnectEffect> SelectedPrimitivePortConnectEffect for [T; 1] {
    fn serve(
        &mut self,
        target: &Pid,
        deliveries: &Arc<crate::socket_delivery::SocketDeliveryRegistry>,
    ) -> SelectedPrimitivePortConnectOutcome {
        self[0].serve(target, deliveries)
    }
}

/// Target-ordered primitive connect using the existing scalar completion cell.
#[doc(hidden)]
#[must_use = "a primitive connect grant must be served or rejected"]
pub struct SelectedPrimitivePortConnectGrant {
    effect: Box<dyn SelectedPrimitivePortConnectEffect>,
    ack: Option<SelectedPrimitivePortConnectAck>,
}
impl SelectedPrimitivePortConnectGrant {
    /// Bind the admitted source-free effect to the original caller completion.
    pub fn new(
        effect: Box<dyn SelectedPrimitivePortConnectEffect>,
        ack: SelectedPrimitivePortConnectAck,
    ) -> Self {
        Self {
            effect,
            ack: Some(ack),
        }
    }
    /// Commit only while the exact proposed target serves its ordered signal.
    pub fn serve(
        mut self,
        target: &Pid,
        deliveries: &Arc<crate::socket_delivery::SocketDeliveryRegistry>,
    ) {
        let result = self.effect.serve(target, deliveries);
        if let Some(ack) = self.ack.take() {
            ack.complete(result);
        }
    }
}
impl std::fmt::Debug for SelectedPrimitivePortConnectGrant {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedPrimitivePortConnectGrant")
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct SelectedInetControlCompletionState {
    result: Option<SelectedInetControlResult>,
    waker: Option<Waker>,
}

fn settle(
    state: &Arc<Mutex<SelectedInetControlCompletionState>>,
    result: SelectedInetControlResult,
) -> Option<Waker> {
    let mut state = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if state.result.is_some() {
        return None;
    }
    state.result = Some(result);
    state.waker.take()
}

/// Unique scheduler-side producer for one controlling-process result.
#[must_use = "an admitted controlling-process trap must settle or retire"]
pub struct SelectedInetControlAck {
    state: Arc<Mutex<SelectedInetControlCompletionState>>,
    armed: bool,
}

impl SelectedInetControlAck {
    /// Create one unique producer and its caller-side wait future.
    pub fn channel() -> (Self, SelectedInetControlWait) {
        let state = Arc::new(Mutex::new(SelectedInetControlCompletionState::default()));
        (
            Self {
                state: Arc::clone(&state),
                armed: true,
            },
            SelectedInetControlWait { state },
        )
    }

    /// Publish the final result exactly once.
    pub fn complete(mut self, result: SelectedInetControlResult) {
        self.armed = false;
        if let Some(waker) = settle(&self.state, result) {
            waker.wake();
        }
    }
}

impl Drop for SelectedInetControlAck {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(waker) = settle(
            &self.state,
            SelectedInetControlResult::Error(SelectedInetControlError::Einval),
        ) {
            waker.wake();
        }
    }
}

impl std::fmt::Debug for SelectedInetControlAck {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedInetControlAck")
            .field("armed", &self.armed)
            .finish_non_exhaustive()
    }
}

/// Caller-side future for one controlling-process result.
pub struct SelectedInetControlWait {
    state: Arc<Mutex<SelectedInetControlCompletionState>>,
}

impl Future for SelectedInetControlWait {
    type Output = SelectedInetControlResult;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(result) = state.result.take() {
            return Poll::Ready(result);
        }
        if state
            .waker
            .as_ref()
            .is_none_or(|registered| !registered.will_wake(context.waker()))
        {
            state.waker = Some(context.waker().clone());
        }
        Poll::Pending
    }
}

/// Scalar terminal of one target-served primitive connect.
#[derive(Default)]
#[doc(hidden)]
pub struct SelectedPrimitivePortConnectOutcome {
    /// The target served the original owner/link effect.
    pub accepted: bool,
    /// The original graph mutation inserted a previously absent endpoint.
    pub linked: bool,
    /// Its actual callback recorded a runnable profile edge.
    pub profiled: bool,
    /// Original observer incident after the accepted owner/link effect.
    pub incident: Option<Box<dyn std::any::Any + Send>>,
}

impl SelectedPrimitivePortConnectOutcome {
    /// Consume the original observer incident only after owner loans end.
    #[doc(hidden)]
    pub fn retire(mut self) -> std::thread::Result<()> {
        self.incident.take().map_or(Ok(()), Err)
    }
}

impl std::fmt::Debug for SelectedPrimitivePortConnectOutcome {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedPrimitivePortConnectOutcome")
            .field("accepted", &self.accepted)
            .field("linked", &self.linked)
            .field("profiled", &self.profiled)
            .field("incident", &self.incident.is_some())
            .finish()
    }
}

#[derive(Default)]
struct SelectedPrimitivePortConnectCompletionState {
    result: Option<SelectedPrimitivePortConnectOutcome>,
    waker: Option<Waker>,
}

fn settle_primitive_connect(
    state: &Arc<Mutex<SelectedPrimitivePortConnectCompletionState>>,
    result: SelectedPrimitivePortConnectOutcome,
) -> Option<Waker> {
    let mut state = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if state.result.is_some() {
        return None;
    }
    state.result = Some(result);
    state.waker.take()
}

/// Unique scheduler-side producer for one controlling-process result.
#[must_use = "an admitted controlling-process trap must settle or retire"]
pub struct SelectedPrimitivePortConnectAck {
    state: Arc<Mutex<SelectedPrimitivePortConnectCompletionState>>,
    armed: bool,
}

impl SelectedPrimitivePortConnectAck {
    /// Create one unique producer and its caller-side wait future.
    pub fn channel() -> (Self, SelectedPrimitivePortConnectWait) {
        let state = Arc::new(Mutex::new(
            SelectedPrimitivePortConnectCompletionState::default(),
        ));
        (
            Self {
                state: Arc::clone(&state),
                armed: true,
            },
            SelectedPrimitivePortConnectWait { state },
        )
    }

    /// Publish the final result exactly once.
    pub fn complete(mut self, result: SelectedPrimitivePortConnectOutcome) {
        self.armed = false;
        if let Some(waker) = settle_primitive_connect(&self.state, result) {
            waker.wake();
        }
    }
}

impl Drop for SelectedPrimitivePortConnectAck {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(waker) =
            settle_primitive_connect(&self.state, SelectedPrimitivePortConnectOutcome::default())
        {
            waker.wake();
        }
    }
}

impl std::fmt::Debug for SelectedPrimitivePortConnectAck {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedPrimitivePortConnectAck")
            .field("armed", &self.armed)
            .finish_non_exhaustive()
    }
}

/// Caller-side future for one controlling-process result.
pub struct SelectedPrimitivePortConnectWait {
    state: Arc<Mutex<SelectedPrimitivePortConnectCompletionState>>,
}

impl Future for SelectedPrimitivePortConnectWait {
    type Output = SelectedPrimitivePortConnectOutcome;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(result) = state.result.take() {
            return Poll::Ready(result);
        }
        if state
            .waker
            .as_ref()
            .is_none_or(|registered| !registered.will_wake(context.waker()))
        {
            state.waker = Some(context.waker().clone());
        }
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Eq, PartialEq)]
    enum MockProviderState {
        Passive(Pid),
        Owned(Pid),
    }

    struct MockPausedSource {
        socket: ResourceRef,
        old_owner: Pid,
        state: Arc<Mutex<MockProviderState>>,
    }

    impl SelectedPausedInetControlSource for MockPausedSource {
        fn socket(&self) -> &ResourceRef {
            &self.socket
        }

        fn protocol(&self) -> SelectedInetControlProtocol {
            SelectedInetControlProtocol::Tcp
        }

        fn old_owner(&self) -> &Pid {
            &self.old_owner
        }

        fn prior_active(&self) -> ActiveMode {
            ActiveMode::True
        }

        fn classify_message(
            &self,
            _message: &RegionSetTermRef<'_>,
        ) -> Result<SelectedInetMailboxDisposition, RegionSetTermProjectionRejection> {
            Ok(SelectedInetMailboxDisposition::Keep)
        }

        fn retarget(self: Box<Self>, new_owner: Pid) -> SelectedInetControlResult {
            *self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                MockProviderState::Owned(new_owner);
            SelectedInetControlResult::Ok
        }

        fn finish_passive(
            self: Box<Self>,
            result: SelectedInetControlResult,
        ) -> SelectedInetControlResult {
            *self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                MockProviderState::Passive(self.old_owner.clone());
            result
        }
    }

    fn mock_grant() -> (
        SelectedInetControlGrant,
        SelectedInetControlWait,
        Pid,
        Pid,
        Arc<Mutex<MockProviderState>>,
    ) {
        let identity = dreamvm_term::VmIdentityDomain::new();
        let old_owner = identity.mint_pid(1, 0).expect("old owner");
        let new_owner = identity.mint_pid(2, 0).expect("new owner");
        let state = Arc::new(Mutex::new(MockProviderState::Passive(old_owner.clone())));
        let source = Box::new(MockPausedSource {
            socket: crate::Resource::new_unregistered(()).as_resource_ref(),
            old_owner: old_owner.clone(),
            state: Arc::clone(&state),
        });
        let (ack, wait) = SelectedInetControlAck::channel();
        (
            SelectedInetControlGrant::new(source, ack),
            wait,
            old_owner,
            new_owner,
            state,
        )
    }

    #[test]
    fn dropped_ack_fails_closed() {
        let (ack, mut wait) = SelectedInetControlAck::channel();
        drop(ack);
        let mut context = Context::from_waker(Waker::noop());
        assert_eq!(
            Pin::new(&mut wait).poll(&mut context),
            Poll::Ready(SelectedInetControlResult::Error(
                SelectedInetControlError::Einval
            ))
        );
    }

    #[test]
    fn completion_is_published_once() {
        let (ack, mut wait) = SelectedInetControlAck::channel();
        ack.complete(SelectedInetControlResult::Ok);
        let mut context = Context::from_waker(Waker::noop());
        assert_eq!(
            Pin::new(&mut wait).poll(&mut context),
            Poll::Ready(SelectedInetControlResult::Ok)
        );
    }

    #[test]
    fn served_owner_grant_retargets_before_acknowledgement() {
        let (grant, mut wait, _old_owner, new_owner, state) = mock_grant();
        grant.commit(new_owner.clone());
        assert_eq!(
            *state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            MockProviderState::Owned(new_owner)
        );
        let mut context = Context::from_waker(Waker::noop());
        assert_eq!(
            Pin::new(&mut wait).poll(&mut context),
            Poll::Ready(SelectedInetControlResult::Ok)
        );
    }

    #[test]
    fn retired_owner_grant_stays_passive_and_reports_badarg() {
        let (grant, mut wait, old_owner, _new_owner, state) = mock_grant();
        drop(grant);
        assert_eq!(
            *state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            MockProviderState::Passive(old_owner)
        );
        let mut context = Context::from_waker(Waker::noop());
        assert_eq!(
            Pin::new(&mut wait).poll(&mut context),
            Poll::Ready(SelectedInetControlResult::Error(
                SelectedInetControlError::Badarg
            ))
        );
    }
}
