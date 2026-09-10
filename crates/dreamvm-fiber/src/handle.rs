//! [`Fiber`] is the fiber body's handle for mailbox operations and VM effects.
//!
//! A `ProcessSpec::fiber` body receives `&mut Fiber`. The handle provides
//! [`recv`](Fiber::recv),
//! [`try_recv`](Fiber::try_recv), [`recv_timeout`](Fiber::recv_timeout),
//! [`recv_refs`](Fiber::recv_refs), and [`sleep`](Fiber::sleep). Each verb
//! records a [`Desire`] on the per-poll channel, yields the coroutine, and reads
//! the scheduler's result when it resumes.
//!
//! # Effects resolved by the scheduler
//!
//! A fiber does not hold or dereference to an `Env`. The coroutine has no
//! direct process-table access: each effect method records a [`Desire`] and
//! yields, then the scheduler performs the effect while it owns the process.
//! The current surface provides [`self_pid`](Fiber::self_pid),
//! [`resource_owner`](Fiber::resource_owner),
//! [`send`](Fiber::send), [`reply`](Fiber::reply), [`link`](Fiber::link),
//! [`unlink`](Fiber::unlink), [`exit`](Fiber::exit),
//! [`monitor`](Fiber::monitor), [`demonitor`](Fiber::demonitor),
//! [`start_timer`](Fiber::start_timer), [`send_after`](Fiber::send_after),
//! [`read_timer`](Fiber::read_timer), [`cancel_timer`](Fiber::cancel_timer),
//! [`call`](Fiber::call), [`multi_call`](Fiber::multi_call),
//! [`monitor_nodes`](Fiber::monitor_nodes), [`trap_signal`](Fiber::trap_signal),
//! [`eval`](Fiber::eval), and
//! [`pg_monitor`](Fiber::pg_monitor).
//!
//! Receive methods classify with this fiber's kernel-event mask. Once
//! [`pg_monitor`](Fiber::pg_monitor) arms
//! `KernelMask::PG` a `{Ref, join|leave, Group, Pids}` delta becomes
//! [`Delivery::PgJoin`]/`PgLeave` rather than `Foreign`. The mask is mirrored
//! fiber-local (only this fiber's own verbs arm it).
//!
//! `send` and the first `self_pid` query park the fiber for a scheduler slot
//! so the poller can perform them. Treat every effect method as a cooperative
//! scheduling point rather than depending on its current poll count.

use corosensei::Yielder;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_messaging::ReplyScopeError;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_messaging::SelectedDeliveryProgress;
use dreamvm_messaging::{
    Delivery, Dest, IntoDest, KernelMask, ProcessEffectError, ProcessMonitor, ReplyTo, Request,
    Sig, classify, classify_scoped,
};
use dreamvm_nif::imports::{
    BeamImportRegistration, FiberImportHost, ImportError, raised_import_error,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_nif::{
    BeamException, Decode, Encode, OwnedDecodeCapacityRequest, OwnedDecodeProgress,
    OwnedDecodeRejection, OwnedDecodeSession, OwnedTerm, SelectedEncodeRecipe,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_nif::{
    BeamException, Decode, Encode, OwnedTerm, TermRef, encode_owned_to_term, encode_to_term,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{OffHeapTerm, ReprView, Term};
use dreamvm_term::{Pid, Ref, VmIdentityDomain};
use erly_symbols::{Atom, AtomError, Mfa, NodeName};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crate::channel::{self, Desire, MultiCallCompletion, Resume, TimerDeadline};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::future::FiberOutcome;

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn node_name_atom(node: &NodeName) -> Atom {
    node.as_str()
        .parse()
        .expect("a validated node name always fits in a BEAM atom")
}

/// How long a fiber operation may wait.
///
/// Pass a [`Duration`] directly for a finite timeout. Use
/// [`Timeout::infinity`] when the operation should wait without a deadline.
/// Finite sub-millisecond values round up to the scheduler's next millisecond
/// so the wait never ends earlier than requested. Durations beyond the
/// scheduler clock's range saturate at its latest deadline rather than
/// overflowing into an immediate timeout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeout(Option<Duration>);

impl Timeout {
    /// Never time out (`infinity`).
    pub const fn infinity() -> Self {
        Self(None)
    }

    /// The relative timeout in ms, or `None` for `infinity`: the shape the
    /// [`Desire`] carries.
    fn as_relative_ms(self) -> Option<u64> {
        self.0.map(duration_to_relative_ms)
    }
}

impl From<Duration> for Timeout {
    fn from(duration: Duration) -> Self {
        Self(Some(duration))
    }
}

/// Lower a Rust duration to the scheduler's relative millisecond clock.
///
/// Zero stays zero. Any nonzero fractional millisecond rounds up so the
/// operation cannot fire before the requested duration, and values beyond the
/// scheduler representation saturate.
fn duration_to_relative_ms(duration: Duration) -> u64 {
    if duration.is_zero() {
        return 0;
    }
    let millis = duration.as_nanos().div_ceil(1_000_000);
    u64::try_from(millis).unwrap_or(u64::MAX)
}

/// The deadline of a [`Fiber::recv_timeout`] / [`Fiber::recv_refs`] elapsed
/// with no matching message. A fiber's mailbox never "closes" (the fiber is
/// the process), so a timeout is the only non-delivery outcome, unlike the
/// channel-backed async/thread tiers whose `RecvTimeout` also carries `Closed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecvTimeout;

impl std::fmt::Display for RecvTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("receive timed out")
    }
}

impl std::error::Error for RecvTimeout {}

/// A [`Fiber::call`] destination could not be routed by its scheduler-side
/// effect surface.
///
/// Calls accept local and remote pids, locally registered names, and
/// `{name, node}` destinations. A native-only runtime reports remote
/// destinations as unroutable because it has no distribution driver. It also
/// reports `global` and `via` as unroutable because their resolver contracts
/// require a BEAM engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnroutableDest;

impl std::fmt::Display for UnroutableDest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("destination is not routable from a fiber")
    }
}

impl std::error::Error for UnroutableDest {}

/// Why a [`Fiber::call`] did not return a reply.
#[derive(Debug)]
pub enum CallError {
    /// The destination is not supported by the fiber call path.
    Unroutable(UnroutableDest),
    /// The selected request could not be sealed as a destination-owned recipe.
    #[cfg(feature = "term-heap-kernel-migration")]
    EncodingUnavailable,
    /// The server could not be monitored (`noproc` or `noconnection`), or it
    /// exited mid-call carrying `reason` (the gen_call `DOWN`).
    ServerDown(OwnedTerm),
    /// The reply arrived but did not decode into `R::Reply`: a protocol
    /// mismatch where the server answered a shape the caller does not expect.
    Decode(dreamvm_nif::ConvError),
    /// The reply did not have the protocol shape required by the operation.
    InvalidReply,
    /// The reply deadline elapsed with no reply and no `DOWN`.
    Timeout,
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unroutable(error) => write!(f, "call destination is not routable: {error}"),
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::EncodingUnavailable => f.write_str("call request encoding could not be prepared"),
            Self::ServerDown(reason) => write!(f, "call server exited: {reason:?}"),
            Self::Decode(error) => write!(f, "call reply decode failed: {error}"),
            Self::InvalidReply => f.write_str("call reply had an invalid protocol shape"),
            Self::Timeout => f.write_str("call timed out"),
        }
    }
}

impl std::error::Error for CallError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Unroutable(error) => Some(error),
            Self::Decode(error) => Some(error),
            _ => None,
        }
    }
}

/// One server's result from [`Fiber::multi_call`].
///
/// Multi-call returns one outcome per input pid in the same order, including
/// repeated pids. Each failure keeps the same [`CallError`] information as an
/// individual [`Fiber::call`].
#[derive(Debug)]
pub struct MultiCallOutcome<T> {
    destination: Pid,
    result: Result<T, CallError>,
}

impl<T> MultiCallOutcome<T> {
    /// The server this outcome belongs to.
    pub fn destination(&self) -> &Pid {
        &self.destination
    }

    /// Borrow the decoded reply or its complete call failure.
    ///
    /// # Errors
    ///
    /// Borrows the [`CallError`] this outcome's originating
    /// [`Fiber::multi_call`] recorded for [`destination`](Self::destination):
    /// [`CallError::Unroutable`] for a destination the call path cannot
    /// route, selected `CallError::EncodingUnavailable` when the request
    /// recipe could not be prepared, [`CallError::ServerDown`] if the server was unreachable or
    /// exited mid-call, [`CallError::Decode`] if the reply did not decode
    /// into `T`, [`CallError::InvalidReply`] if it lacked the expected reply
    /// shape, and [`CallError::Timeout`] if the deadline elapsed first.
    pub fn result(&self) -> Result<&T, &CallError> {
        self.result.as_ref()
    }

    /// Consume the outcome into its server pid and reply result.
    pub fn into_parts(self) -> (Pid, Result<T, CallError>) {
        (self.destination, self.result)
    }
}

/// Why a crash-isolated [`Fiber::eval`] did not produce a decoded value.
#[derive(Debug)]
pub enum EvalError {
    /// The module name could not be represented as a BEAM atom.
    InvalidModuleName {
        /// The module name supplied by the caller.
        name: String,
        /// Why atom construction failed.
        source: AtomError,
    },
    /// The function name could not be represented as a BEAM atom.
    InvalidFunctionName {
        /// The function name supplied by the caller.
        name: String,
        /// Why atom construction failed.
        source: AtomError,
    },
    /// A typed MFA's arity did not match the supplied argument count.
    ArityMismatch {
        /// The target supplied by the caller.
        target: Mfa,
        /// The number of arguments supplied for this eval.
        argument_count: usize,
    },
    /// This runtime was built without a BEAM engine.
    Unavailable,
    /// The caller-supplied deadline elapsed and the runner was cancelled.
    Timeout,
    /// One argument could not be prepared for destination-owned encoding.
    #[cfg(feature = "term-heap-kernel-migration")]
    EncodingUnavailable,
    /// The MFA raised. Class, reason, and stacktrace are preserved as detached
    /// BEAM values.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Raised(BeamException),
    /// The MFA raised with canonical owned reason and stacktrace values.
    #[cfg(feature = "term-heap-kernel-migration")]
    Raised {
        /// Whether the runner raised an error, exit, or throw.
        class: dreamvm_nif::ExceptionClass,
        /// Exact exception reason.
        reason: OwnedTerm,
        /// Exact stacktrace supplied by the runner.
        stacktrace: OwnedTerm,
    },
    /// The return value did not decode into the requested Rust type.
    Decode(dreamvm_nif::ConvError),
}

impl std::fmt::Display for EvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidModuleName { name, source } => {
                write!(f, "invalid eval module name {name:?}: {source}")
            }
            Self::InvalidFunctionName { name, source } => {
                write!(f, "invalid eval function name {name:?}: {source}")
            }
            Self::ArityMismatch {
                target,
                argument_count,
            } => write!(
                f,
                "eval target {target} expects {} argument(s), received {argument_count}",
                target.arity
            ),
            Self::Unavailable => f.write_str("eval requires a BEAM-enabled runtime"),
            Self::Timeout => f.write_str("eval timed out (runner cancelled)"),
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::EncodingUnavailable => {
                f.write_str("eval argument encoding could not be prepared")
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::Raised(exception) => write!(f, "eval raised {exception}"),
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::Raised {
                class,
                reason,
                stacktrace,
            } => write!(
                f,
                "eval raised {class:?}: reason {reason:?}, stacktrace {stacktrace:?}"
            ),
            Self::Decode(error) => write!(f, "eval reply decode failed: {error}"),
        }
    }
}

impl std::error::Error for EvalError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidModuleName { source, .. } | Self::InvalidFunctionName { source, .. } => {
                Some(source)
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::Raised(exception) => Some(exception),
            Self::Decode(error) => Some(error),
            _ => None,
        }
    }
}

/// The fiber body's handle: its mailbox verbs.
///
/// Borrows the coroutine's [`Yielder`] for the body's whole life (the verbs
/// park by yielding through it). Not `Send`, not `'static`: a `Fiber` lives
/// only inside the coroutine stack, on the pinned scheduler thread.
pub struct Fiber<'y> {
    /// The coroutine yield handle: a suspend verb parks by `yielder.suspend(())`.
    yielder: &'y Yielder<(), ()>,
    /// Fired once, at the first receive verb: the init-handshake ack. `None`
    /// for a fiber spawned without a handshake. A `sleep` does not fire it,
    /// because a body sleeping during initialization is not yet "ready", which
    /// is what lets a finite init-timeout be observed.
    on_init_ack: Option<Box<dyn FnOnce() + Send>>,
    /// The fiber's own pid, cached after the first [`self_pid`](Fiber::self_pid)
    /// query (the poller resolves it once; subsequent queries are free).
    self_pid_cache: Option<Pid>,
    /// This fiber's kernel-event subscription mask, mirrored fiber-local (the
    /// poller sets the matching bit on `ProcessFlags` when the arming desire
    /// resolves). The receive verbs classify with it, so a `{Ref, join, Group,
    /// Pids}` pg delta becomes [`Delivery::PgJoin`] once
    /// [`pg_monitor`](Fiber::pg_monitor) armed [`KernelMask::PG`], not
    /// `Foreign`. Only fiber verbs arm this fiber's mask, so the local mirror
    /// is authoritative for classification.
    kernel_mask: KernelMask,
    /// Installed by the scheduler after it mints this fiber's pid and before
    /// the first poll enters the body.
    resource_owner: Arc<OnceLock<dreamvm_resources::ResourceOwner>>,
    /// The VM authority used to mint timer and monitor references.
    ///
    /// Runtime assembly installs this independently of `self_pid`, so exposing
    /// the process identity never exposes the VM's minting capability.
    identity_domain: Arc<OnceLock<VmIdentityDomain>>,
}

impl<'y> Fiber<'y> {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn classify<T: Decode>(&self, term: Term) -> Delivery<T> {
        let term = OwnedTerm::from_raw(&term);
        match channel::reply_scope() {
            Some(scope) => classify_scoped(term, self.kernel_mask, &scope),
            None => classify(term, self.kernel_mask),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn classify<T: Decode>(&mut self, term: OwnedTerm) -> Delivery<T> {
        let mut session = match channel::reply_scope() {
            Some(scope) => classify_scoped(term, self.kernel_mask, &scope),
            None => classify(term, self.kernel_mask),
        };
        loop {
            match session.resume(64) {
                SelectedDeliveryProgress::Pending {
                    session: pending, ..
                } => {
                    session = pending;
                    self.yield_decode_slice();
                }
                SelectedDeliveryProgress::NeedCapacity {
                    session: pending,
                    request: OwnedDecodeCapacityRequest::CursorWork(required),
                    ..
                } => {
                    session = pending.reserve_cursor_capacity(required);
                    self.yield_decode_slice();
                }
                SelectedDeliveryProgress::NeedCapacity {
                    session: pending, ..
                } => {
                    session = pending;
                    self.yield_decode_slice();
                }
                SelectedDeliveryProgress::Ready {
                    delivery,
                    retired_source,
                    ..
                } => {
                    if let Some(source) = retired_source {
                        let _ =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)));
                    }
                    return delivery;
                }
                progress @ SelectedDeliveryProgress::RoleSelectionFailed { .. } => {
                    let mut progress = progress;
                    loop {
                        let rejection = match &progress {
                            SelectedDeliveryProgress::RoleSelectionFailed { failure, .. } => {
                                failure.rejection
                            }
                            _ => unreachable!("selected role retry state"),
                        };
                        if rejection != dreamvm_term::OwnedTermRoleSelectionRejection::Storage {
                            let SelectedDeliveryProgress::RoleSelectionFailed { failure, .. } =
                                progress
                            else {
                                unreachable!("selected role retry state")
                            };
                            let source = failure.source;
                            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                drop(source)
                            }));
                            panic!("selected mailbox role selection invariant failed")
                        }
                        self.yield_decode_slice();
                        progress = progress.retry_role_selection();
                        match progress {
                            SelectedDeliveryProgress::Ready {
                                delivery,
                                retired_source,
                                ..
                            } => {
                                if let Some(source) = retired_source {
                                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                                        || drop(source),
                                    ));
                                }
                                return delivery;
                            }
                            failed @ SelectedDeliveryProgress::RoleSelectionFailed { .. } => {
                                progress = failed;
                            }
                            _ => unreachable!("role retry produces ready or exact failure"),
                        }
                    }
                }
                SelectedDeliveryProgress::Failed { source, .. } => {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)));
                    panic!("selected mailbox decode invariant failed")
                }
            }
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn yield_decode_slice(&self) {
        channel::record_desire(Desire::DecodeYield);
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::EffectDone => {}
            other => unreachable!("selected decode resumed with {other:?}, expected EffectDone"),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn decode_owned<T: Decode>(&mut self, source: OwnedTerm) -> Result<T, CallError> {
        let mut session = OwnedDecodeSession::<T>::new(source);
        loop {
            match session.resume(64) {
                OwnedDecodeProgress::Pending {
                    session: pending, ..
                } => {
                    session = pending;
                    self.yield_decode_slice();
                }
                OwnedDecodeProgress::NeedCapacity {
                    session: pending,
                    request: OwnedDecodeCapacityRequest::CursorWork(required),
                    ..
                } => {
                    session = pending
                        .reserve_cursor_capacity(required)
                        .unwrap_or_else(|failure| failure.session);
                    self.yield_decode_slice();
                }
                OwnedDecodeProgress::NeedCapacity {
                    session: pending, ..
                } => {
                    session = pending;
                    self.yield_decode_slice();
                }
                OwnedDecodeProgress::Ready { source, value, .. } => {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)));
                    return Ok(value);
                }
                OwnedDecodeProgress::Failed {
                    source, rejection, ..
                } => {
                    let result = match rejection {
                        OwnedDecodeRejection::Typed(error) => CallError::Decode(error),
                        _ => CallError::InvalidReply,
                    };
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)));
                    return Err(result);
                }
            }
        }
    }

    /// Wrap a coroutine yield handle as a `Fiber`. `on_init_ack` fires at the
    /// first receive verb (the init-done ack); pass `None` for a fiber with no
    /// init handshake. Called by [`FiberFuture::from_body`](crate::FiberFuture::from_body)
    /// inside the coroutine, never by author code.
    pub(crate) fn new(
        yielder: &'y Yielder<(), ()>,
        on_init_ack: Option<Box<dyn FnOnce() + Send>>,
        resource_owner: Arc<OnceLock<dreamvm_resources::ResourceOwner>>,
        identity_domain: Arc<OnceLock<VmIdentityDomain>>,
    ) -> Self {
        Self {
            yielder,
            on_init_ack,
            self_pid_cache: None,
            kernel_mask: KernelMask::EMPTY,
            resource_owner,
            identity_domain,
        }
    }

    fn identity_domain(&self) -> &VmIdentityDomain {
        self.identity_domain
            .get()
            .expect("fiber identity domain must be installed before first poll")
    }

    /// Borrow the VM-scoped resource owner for this process.
    ///
    /// Pass this capability to `Resource::new_owned` or `track_owner`. The
    /// scheduler mints it while the fiber's pid is live and revokes it during
    /// process exit, so a clone retained by detached work cannot register a
    /// resource behind cleanup.
    ///
    /// # Panics
    ///
    /// Panics if no owner is installed. Process bodies created with
    /// `ProcessSpec::fiber` always have one; a runtime integration that
    /// constructs [`FiberFuture`](crate::FiberFuture) directly must install it
    /// through the future's hidden runtime seam before polling.
    pub fn resource_owner(&self) -> &dreamvm_resources::ResourceOwner {
        self.resource_owner
            .get()
            .expect("fiber resource owner must be installed before first poll")
    }

    /// Fire the init-ack once, on the first receive verb.
    #[inline]
    fn ack_init(&mut self) {
        if let Some(ack) = self.on_init_ack.take() {
            ack();
        }
    }

    /// Park until the next message and classify it into a typed [`Delivery`]
    /// (`infinity` receive-any from the head of the mailbox queue).
    /// The first `recv` acks init.
    pub fn recv<T: Decode>(&mut self) -> Delivery<T> {
        self.ack_init();
        channel::record_desire(Desire::MailboxAny { deadline_ms: None });
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::Message(term) => self.classify(term),
            other => unreachable!("recv resumed with {other:?}, expected Message"),
        }
    }

    /// Take the head-of-queue message if one is available WITHOUT blocking for a
    /// new one, else `None`. The first `try_recv` acks init.
    ///
    /// "Without blocking" is resolved at the next scheduler poll (the fiber
    /// yields once so the poller can inspect the mailbox on its behalf, since
    /// the body has no direct mailbox access): a zero-length deadline that
    /// resolves to the head message if one is queued, or `None` otherwise. It
    /// never waits for a message that is not already there.
    pub fn try_recv<T: Decode>(&mut self) -> Option<Delivery<T>> {
        self.ack_init();
        channel::record_desire(Desire::MailboxAny {
            deadline_ms: Some(0),
        });
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::Message(term) => Some(self.classify(term)),
            Resume::TimedOut => None,
            other => unreachable!("try_recv resumed with {other:?}, expected Message | TimedOut"),
        }
    }

    /// Park for at most `timeout` for the next message (the native
    /// `receive .. after`), classified into a typed [`Delivery`], or
    /// `Err(RecvTimeout)` if the timeout elapses first. The first `recv_timeout`
    /// acks init.
    ///
    /// # Errors
    ///
    /// Returns [`RecvTimeout`] if `timeout` elapses before any message
    /// arrives.
    pub fn recv_timeout<T: Decode>(
        &mut self,
        timeout: impl Into<Timeout>,
    ) -> Result<Delivery<T>, RecvTimeout> {
        self.ack_init();
        channel::record_desire(Desire::MailboxAny {
            deadline_ms: timeout.into().as_relative_ms(),
        });
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::Message(term) => Ok(self.classify(term)),
            Resume::TimedOut => Err(RecvTimeout),
            other => {
                unreachable!("recv_timeout resumed with {other:?}, expected Message | TimedOut")
            }
        }
    }

    /// Selective receive by reference equality: park until a message carrying
    /// one of `refs` at a fixed OTP reply position arrives (gen_call reply refs,
    /// monitor refs, or timer refs), removing that message
    /// only, or `Err(RecvTimeout)` on timeout. The gather half of a
    /// scatter-gather. The first `recv_refs` acks init.
    ///
    /// The scheduler unwraps its internal `{ok, Msg}` result, so the delivered
    /// term is the matched message itself.
    ///
    /// # Errors
    ///
    /// Returns [`RecvTimeout`] if `timeout` elapses before a message
    /// carrying one of `refs` arrives.
    pub fn recv_refs<T: Decode>(
        &mut self,
        refs: &[Ref],
        timeout: impl Into<Timeout>,
    ) -> Result<Delivery<T>, RecvTimeout> {
        self.ack_init();
        channel::record_desire(Desire::MailboxRefs {
            refs: refs.to_vec(),
            deadline_ms: timeout.into().as_relative_ms(),
        });
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::Message(term) => Ok(self.classify(term)),
            Resume::TimedOut => Err(RecvTimeout),
            other => unreachable!("recv_refs resumed with {other:?}, expected Message | TimedOut"),
        }
    }

    /// Park for `duration` on the monotonic clock. This does not acknowledge
    /// init: a body sleeping before its receive loop is not yet "ready" (which
    /// is what makes a finite init-timeout observable).
    pub fn sleep(&mut self, duration: Duration) {
        channel::record_desire(Desire::SleepMs(duration_to_relative_ms(duration)));
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::TimerFired => {}
            other => unreachable!("sleep resumed with {other:?}, expected TimerFired"),
        }
    }

    /// Park behind the exact child startup transaction.
    ///
    /// This construction-only seam intentionally does not inspect the resume
    /// channel after suspension. Normal release is proved by the caller's
    /// startup terminal, while coroutine destruction resumes the stack once
    /// so it can observe Closing without issuing another fiber verb outside
    /// an installed scheduler channel.
    #[doc(hidden)]
    pub fn park_startup_terminal(&mut self) -> bool {
        if !channel::is_installed() {
            return false;
        }
        channel::record_desire(Desire::StartupTerminal);
        self.yielder.suspend(());
        true
    }

    /// This fiber's own pid.
    ///
    /// The coroutine body has no direct process access, so the scheduler
    /// resolves the pid and caches it. The first call parks one slot; later
    /// calls are free.
    pub fn self_pid(&mut self) -> Pid {
        if let Some(pid) = &self.self_pid_cache {
            return pid.clone();
        }
        channel::record_desire(Desire::SelfPid);
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::SelfPid(pid) => {
                self.self_pid_cache = Some(pid.clone());
                pid
            }
            other => unreachable!("self_pid resumed with {other:?}, expected SelfPid"),
        }
    }

    /// Send `msg` to `dest` with OTP `!` semantics.
    ///
    /// Fire-and-forget: sending to a dead pid succeeds silently (BEAM
    /// semantics). The effect is resolved scheduler-side under the poller's
    /// `&mut Scheduler`, so the fiber currently parks one slot while it
    /// happens. Local and remote pids plus `{name, node}` use the scheduler's
    /// normal send routing; remote registered names become distribution
    /// `REG_SEND` operations. `global` and `via` run their documented
    /// `whereis_name/1` callback in BEAM before routing to the returned pid.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::UnroutableDestination`] if the scheduler
    /// could not resolve `dest` to a routable target -- for a `global`/`via`
    /// destination, the `whereis_name/1` callback found no live pid.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn send(
        &mut self,
        dest: impl IntoDest,
        msg: impl Encode,
    ) -> Result<(), ProcessEffectError> {
        let msg = encode_owned_to_term(msg);
        let desire = match dest.into_dest() {
            Dest::Global(name) => Desire::ResolveSend {
                module: erly_symbols::Atom::known("global"),
                name: name.into_off_heap(),
                msg: OffHeapTerm::detach(&msg),
            },
            Dest::Via(module, name) => Desire::ResolveSend {
                module,
                name: name.into_off_heap(),
                msg: OffHeapTerm::detach(&msg),
            },
            dest => Desire::Send {
                dest: self.send_dest_to_term(dest)?,
                msg,
            },
        };
        self.yield_send(desire)
    }

    /// Send one selected destination-owned message through the common
    /// scheduler send transaction.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send<T: Encode>(
        &mut self,
        dest: impl IntoDest,
        msg: T,
    ) -> Result<(), ProcessEffectError> {
        let msg = self.prepare_encode_recipe(msg)?;
        let desire = match dest.into_dest() {
            Dest::Global(name) => Desire::ResolveSend {
                module: erly_symbols::Atom::known("global"),
                name,
                msg,
            },
            Dest::Via(module, name) => Desire::ResolveSend { module, name, msg },
            dest => Desire::Send { dest, msg },
        };
        self.yield_send(desire)
    }

    /// Answer a received gen call as this fiber process.
    ///
    /// The reply follows the caller's pid or alias route and has ordinary OTP
    /// send semantics. A caller that has exited or cancelled its alias drops a
    /// late reply silently. The capability is consumed, preventing a second
    /// reply through the same value.
    ///
    /// The fiber parks while its scheduler applies the send effect.
    ///
    /// # Errors
    ///
    /// A `ReplyTo` returned by this fiber's receive methods must belong to the
    /// same VM. A VM-bound capability used through an unscoped test poll is
    /// rejected as [`ReplyScopeError::Unbound`]. The result uses the shared
    /// process-effect error type so reply code composes the same way across all
    /// process homes.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn reply(&mut self, to: ReplyTo, value: impl Encode) -> Result<(), ProcessEffectError> {
        let (dest, msg) = match channel::reply_scope() {
            Some(scope) => to
                .into_reply_message_for(&scope, value)
                .map_err(ProcessEffectError::ReplyScope)?,
            None => to
                .into_unscoped_reply_message(value)
                .map_err(|_| ProcessEffectError::ReplyScope(ReplyScopeError::Unbound))?,
        };
        self.yield_send(Desire::Send { dest, msg })
    }

    /// Answer a selected gen-call through one destination-owned recipe.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn reply<T: Encode>(&mut self, to: ReplyTo, value: T) -> Result<(), ProcessEffectError> {
        let result = match channel::reply_scope() {
            Some(scope) => dreamvm_messaging::runtime::into_scoped_reply_parts(to, &scope, value),
            None => to.into_unscoped_reply_recipe(value),
        };
        let (target, msg) = match result {
            Ok(parts) => parts,
            Err(failure) => {
                let effect = match &failure {
                    dreamvm_messaging::SelectedReplyFailure::Scope { error, .. } => {
                        ProcessEffectError::ReplyScope(*error)
                    }
                    dreamvm_messaging::SelectedReplyFailure::Encode { .. } => {
                        ProcessEffectError::EncodingUnavailable
                    }
                };
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(failure)));
                return Err(effect);
            }
        };
        let dest = match target {
            dreamvm_messaging::runtime::ReplyTarget::Pid(pid) => Dest::Pid(pid),
            dreamvm_messaging::runtime::ReplyTarget::Alias(alias) => Dest::Alias(alias),
        };
        self.yield_send(Desire::Send { dest, msg })
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn prepare_encode_recipe<T: Encode>(
        &self,
        value: T,
    ) -> Result<SelectedEncodeRecipe, ProcessEffectError> {
        SelectedEncodeRecipe::try_from_owned(value).map_err(|failure| {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(failure)));
            ProcessEffectError::EncodingUnavailable
        })
    }

    fn yield_send(&mut self, desire: Desire) -> Result<(), ProcessEffectError> {
        channel::record_desire(desire);
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::EffectDone => Ok(()),
            Resume::EffectUnroutable => Err(ProcessEffectError::UnroutableDestination),
            other => {
                unreachable!("send resumed with {other:?}, expected EffectDone | EffectUnroutable")
            }
        }
    }

    /// Arm a one-shot timer that delivers `{timeout, Ref, msg}`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::UnroutableDestination`] for a
    /// `global`/`via` destination (timers cannot run a `whereis_name/1`
    /// resolver at fire time) and [`ProcessEffectError::RemoteUnsupported`]
    /// if `dest` names a remote pid or node and this runtime cannot arm a
    /// remote-delivering timer.
    pub fn start_timer(
        &mut self,
        dest: impl IntoDest,
        delay: Duration,
        msg: impl Encode,
    ) -> Result<Ref, ProcessEffectError> {
        self.arm_timer(
            dest,
            TimerDeadline::After(duration_to_relative_ms(delay)),
            msg,
            true,
        )
    }

    /// Arm a one-shot timer that delivers the bare encoded message.
    ///
    /// # Errors
    ///
    /// Same conditions as [`start_timer`](Self::start_timer):
    /// [`ProcessEffectError::UnroutableDestination`] for a `global`/`via`
    /// destination, [`ProcessEffectError::RemoteUnsupported`] for a remote
    /// destination this runtime cannot arm.
    pub fn send_after(
        &mut self,
        dest: impl IntoDest,
        delay: Duration,
        msg: impl Encode,
    ) -> Result<Ref, ProcessEffectError> {
        self.arm_timer(
            dest,
            TimerDeadline::After(duration_to_relative_ms(delay)),
            msg,
            false,
        )
    }

    /// The VM monotonic clock in milliseconds, the reading
    /// `erlang:monotonic_time(millisecond)` returns.
    ///
    /// This is the clock [`start_timer_at`](Self::start_timer_at) and
    /// [`send_after_at`](Self::send_after_at) take their deadlines on. It
    /// follows a test VM's virtual clock, so a frozen or compressed test clock
    /// moves fiber deadlines with it.
    ///
    /// Reading it does not park the fiber.
    #[must_use]
    pub fn monotonic_time_ms(&self) -> u64 {
        dreamvm_timer::now_ms()
    }

    /// Arm a one-shot timer that delivers `{timeout, Ref, msg}` at an ABSOLUTE
    /// deadline on the [`monotonic_time_ms`](Self::monotonic_time_ms) clock.
    ///
    /// The counterpart of `erlang:start_timer(Deadline, Dest, Msg, [{abs,
    /// true}])`. Prefer it over recomputing a delay when the deadline is fixed:
    /// a periodic body that re-arms `deadline += period` does not accumulate the
    /// drift a fresh `now + period` collects on every iteration, and no time
    /// passes between reading the clock and arming.
    ///
    /// A deadline already in the past fires at the next expiry sweep.
    ///
    /// # Errors
    ///
    /// Same conditions as [`start_timer`](Self::start_timer):
    /// [`ProcessEffectError::UnroutableDestination`] for a `global`/`via`
    /// destination, [`ProcessEffectError::RemoteUnsupported`] for a remote
    /// destination this runtime cannot arm.
    pub fn start_timer_at(
        &mut self,
        dest: impl IntoDest,
        deadline_ms: u64,
        msg: impl Encode,
    ) -> Result<Ref, ProcessEffectError> {
        self.arm_timer(dest, TimerDeadline::At(deadline_ms), msg, true)
    }

    /// Arm a one-shot timer that delivers the bare encoded message at an
    /// ABSOLUTE deadline on the [`monotonic_time_ms`](Self::monotonic_time_ms)
    /// clock.
    ///
    /// The counterpart of `erlang:send_after(Deadline, Dest, Msg, [{abs,
    /// true}])`. See [`start_timer_at`](Self::start_timer_at) for when to
    /// prefer an absolute deadline.
    ///
    /// # Errors
    ///
    /// Same conditions as [`start_timer`](Self::start_timer):
    /// [`ProcessEffectError::UnroutableDestination`] for a `global`/`via`
    /// destination, [`ProcessEffectError::RemoteUnsupported`] for a remote
    /// destination this runtime cannot arm.
    pub fn send_after_at(
        &mut self,
        dest: impl IntoDest,
        deadline_ms: u64,
        msg: impl Encode,
    ) -> Result<Ref, ProcessEffectError> {
        self.arm_timer(dest, TimerDeadline::At(deadline_ms), msg, false)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn arm_timer(
        &mut self,
        dest: impl IntoDest,
        when: TimerDeadline,
        msg: impl Encode,
        wrapped: bool,
    ) -> Result<Ref, ProcessEffectError> {
        let dest = self.timer_dest_to_term(dest.into_dest())?;
        // The scheduler's wheel mints the reference: it is the only party that
        // knows which scheduler is arming, and OTP encodes that in the
        // reference so a cross-scheduler `cancel_timer` can find the right
        // wheel. See `Desire::ArmTimer`.
        channel::record_desire(Desire::ArmTimer {
            dest,
            when,
            msg: encode_owned_to_term(msg),
            wrapped,
        });
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::TimerArmed(reference) => Ok(reference),
            Resume::EffectRemoteUnsupported => Err(ProcessEffectError::RemoteUnsupported),
            other => unreachable!(
                "arm timer resumed with {other:?}, expected TimerArmed | EffectRemoteUnsupported"
            ),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn arm_timer<T: Encode>(
        &mut self,
        dest: impl IntoDest,
        when: TimerDeadline,
        msg: T,
        wrapped: bool,
    ) -> Result<Ref, ProcessEffectError> {
        let dest = match dest.into_dest() {
            dest @ (Dest::Pid(_) | Dest::Name(_) | Dest::NameOnNode(..)) => dest,
            Dest::Alias(_) | Dest::Global(_) | Dest::Via(..) => {
                return Err(ProcessEffectError::UnroutableDestination);
            }
        };
        let msg = self.prepare_encode_recipe(msg)?;
        channel::record_desire(Desire::ArmTimer {
            dest,
            when,
            msg,
            wrapped,
        });
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::TimerArmed(reference) => Ok(reference),
            Resume::EffectRemoteUnsupported => Err(ProcessEffectError::RemoteUnsupported),
            other => unreachable!("selected arm timer resumed with {other:?}"),
        }
    }

    /// Cancel a timer and return how long it had left.
    ///
    /// # Errors
    ///
    /// In the current scheduler, timer access cannot fail: an unknown or
    /// already-fired `timer` resolves to `Ok(None)` rather than an error.
    /// The `Result` return type keeps this call's signature consistent with
    /// the other process effects, which do have live
    /// [`ProcessEffectError`] cases.
    pub fn cancel_timer(&mut self, timer: &Ref) -> Result<Option<Duration>, ProcessEffectError> {
        self.access_timer(timer, true)
    }

    /// Read a timer's remaining duration without cancelling it.
    ///
    /// # Errors
    ///
    /// Same as [`cancel_timer`](Self::cancel_timer): cannot fail in the
    /// current scheduler.
    pub fn read_timer(&mut self, timer: &Ref) -> Result<Option<Duration>, ProcessEffectError> {
        self.access_timer(timer, false)
    }

    fn access_timer(
        &mut self,
        timer: &Ref,
        cancel: bool,
    ) -> Result<Option<Duration>, ProcessEffectError> {
        channel::record_desire(Desire::AccessTimer {
            ref_: timer.clone(),
            cancel,
        });
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::TimerAccess(remaining) => Ok(remaining.map(Duration::from_millis)),
            other => unreachable!("timer access resumed with {other:?}"),
        }
    }

    /// Establish a bidirectional link to a process.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::NoProcess`] if `target` does not exist,
    /// and [`ProcessEffectError::RemoteUnsupported`] if `target` is a remote
    /// pid and this runtime cannot route a remote link.
    pub fn link(&mut self, target: Pid) -> Result<(), ProcessEffectError> {
        channel::record_desire(Desire::Link { target });
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::EffectDone => Ok(()),
            Resume::EffectNoProcess => Err(ProcessEffectError::NoProcess),
            Resume::EffectRemoteUnsupported => Err(ProcessEffectError::RemoteUnsupported),
            other => unreachable!("link resumed with {other:?}"),
        }
    }

    /// Remove a link to a process.
    ///
    /// Like BEAM's `unlink/1`, this is idempotent: an absent link or a target
    /// that has already exited still succeeds.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::RemoteUnsupported`] if `target` is a
    /// remote pid and this runtime cannot route a remote unlink.
    pub fn unlink(&mut self, target: Pid) -> Result<(), ProcessEffectError> {
        channel::record_desire(Desire::Unlink { target });
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::EffectDone => Ok(()),
            Resume::EffectRemoteUnsupported => Err(ProcessEffectError::RemoteUnsupported),
            other => unreachable!("unlink resumed with {other:?}"),
        }
    }

    /// Send an `exit/2`-style signal to `target` with an arbitrary BEAM reason.
    ///
    /// A missing local pid is a successful no-op, matching BEAM. `normal` is
    /// ignored by a different non-trapping process, `kill` is untrappable, and
    /// a process trapping exits receives [`Delivery::Exit`]. A remote pid uses
    /// Erlang distribution when available; a native-only runtime returns
    /// [`ProcessEffectError::RemoteUnsupported`].
    ///
    /// This method is a scheduling point. A fatal self-exit tears the fiber
    /// down at that boundary, so the call does not return to the body.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::RemoteUnsupported`] if `target` is a
    /// remote pid and this runtime cannot route a remote exit signal.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn exit(&mut self, target: Pid, reason: impl Encode) -> Result<(), ProcessEffectError> {
        channel::record_desire(Desire::Exit {
            target,
            reason: encode_owned_to_term(reason),
        });
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::EffectDone => Ok(()),
            Resume::EffectRemoteUnsupported => Err(ProcessEffectError::RemoteUnsupported),
            other => unreachable!("exit resumed with {other:?}"),
        }
    }

    /// Send one selected destination-owned exit reason.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn exit<T: Encode>(&mut self, target: Pid, reason: T) -> Result<(), ProcessEffectError> {
        let reason = self.prepare_encode_recipe(reason)?;
        channel::record_desire(Desire::Exit { target, reason });
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::EffectDone => Ok(()),
            Resume::EffectRemoteUnsupported => Err(ProcessEffectError::RemoteUnsupported),
            other => unreachable!("selected exit resumed with {other:?}"),
        }
    }

    /// Monitor a process. A dead local target produces an immediate
    /// `Delivery::Down` with reason `noproc`; an unreachable remote target
    /// produces `noconnection` through the distribution driver.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::RemoteUnsupported`] if `target` is a
    /// remote pid and this runtime cannot route a remote monitor.
    ///
    /// # Panics
    ///
    /// The internal `expect` on the minted reference's words is an internal
    /// invariant, not a condition reachable through public-API misuse:
    /// `words` comes from [`dreamvm_term::ref_counter_words`] applied to a
    /// freshly-allocated counter value, which always produces a valid word
    /// count for [`VmIdentityDomain::mint_ref`].
    pub fn monitor(&mut self, target: Pid) -> Result<ProcessMonitor, ProcessEffectError> {
        let words = dreamvm_term::ref_counter_words(dreamvm_term::next_ref_counter());
        let reference = self
            .identity_domain()
            .mint_ref(words)
            .expect("fresh process monitor ref uses valid words");
        channel::record_desire(Desire::Monitor {
            target,
            ref_: reference.clone(),
        });
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::EffectDone => Ok(ProcessMonitor::new(reference)),
            Resume::EffectRemoteUnsupported => Err(ProcessEffectError::RemoteUnsupported),
            other => unreachable!("monitor resumed with {other:?}"),
        }
    }

    /// Remove a monitor, returning whether it was still active.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::RemoteUnsupported`] if the monitor
    /// targets a remote pid and this runtime cannot route a remote
    /// demonitor.
    pub fn demonitor(&mut self, monitor: &ProcessMonitor) -> Result<bool, ProcessEffectError> {
        channel::record_desire(Desire::Demonitor {
            ref_: monitor.as_ref().clone(),
        });
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::Demonitored(active) => Ok(active),
            Resume::EffectRemoteUnsupported => Err(ProcessEffectError::RemoteUnsupported),
            other => unreachable!("demonitor resumed with {other:?}"),
        }
    }

    /// Issue a typed gen_call to `dest` and park for the typed reply. This is
    /// the fiber counterpart of `gen_server:call`.
    ///
    /// The gen_call wire-out (mint the correlation ref, monitor the server, and
    /// send the `{'$gen_call', {self, Mref}, Req}` envelope using OTP's
    /// local-infinity plain-ref From) and the reply await both resolve
    /// scheduler-side on the same selective mailbox machinery as `recv_refs`.
    /// A local `{name, node}` resolves through the same registry as a bare
    /// local name. Remote registered-name calls use a name-target
    /// distribution monitor.
    ///
    /// # Errors
    ///
    /// Returns [`CallError::Unroutable`] if `dest` cannot be routed at all --
    /// e.g. a `global`/`via`/registered-name destination on a native-only
    /// runtime with no distribution driver. Returns
    /// [`CallError::ServerDown`] if the server is dead or unmonitorable (via
    /// the monitor `DOWN`, not a hang); for a remote pid, `noconnection` and
    /// the remote exit reason are preserved in `ServerDown`.
    /// [`CallError::Timeout`] if `timeout` elapses with no reply and no
    /// `DOWN`. [`CallError::InvalidReply`] if the reply lacked the expected
    /// gen_call protocol shape. [`CallError::Decode`] if the reply decoded
    /// but not into `R::Reply`.
    ///
    /// # Cancellation
    ///
    /// If the containing fiber is dropped while parked, an unflushed monitor
    /// and request are removed together. After distribution has accepted the
    /// call, ordinary process-exit cleanup sends the remote demonitor.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn call<R: Request>(
        &mut self,
        dest: impl IntoDest,
        req: R,
        timeout: impl Into<Timeout>,
    ) -> Result<R::Reply, CallError> {
        let timeout = timeout.into();
        let req = encode_owned_to_term(req);
        let reply = match dest.into_dest() {
            Dest::Global(name) => self.resolved_gen_call_raw(
                erly_symbols::Atom::known("global"),
                name.into_off_heap(),
                req,
                timeout,
            )?,
            Dest::Via(module, name) => {
                self.resolved_gen_call_raw(module, name.into_off_heap(), req, timeout)?
            }
            dest => {
                let server = self
                    .call_dest_to_term(dest)
                    .map_err(CallError::Unroutable)?;
                self.gen_call_raw(server, req, timeout)?
            }
        };
        TermRef::new(&reply)
            .decode::<R::Reply>()
            .map_err(CallError::Decode)
    }

    /// Issue one selected typed gen-call through the common send transaction.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn call<R: Request>(
        &mut self,
        dest: impl IntoDest,
        req: R,
        timeout: impl Into<Timeout>,
    ) -> Result<R::Reply, CallError> {
        let req = self
            .prepare_encode_recipe(req)
            .map_err(|_| CallError::EncodingUnavailable)?;
        let timeout = timeout.into();
        let reply = match dest.into_dest() {
            Dest::Global(name) => self.resolved_gen_call_owned(
                erly_symbols::Atom::known("global"),
                name,
                req,
                timeout,
            )?,
            Dest::Via(module, name) => self.resolved_gen_call_owned(module, name, req, timeout)?,
            server => self.gen_call_owned(server, req, timeout)?,
        };
        self.decode_owned::<R::Reply>(reply).map_err(|error| error)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn resolved_gen_call_raw(
        &mut self,
        module: erly_symbols::Atom,
        name: OffHeapTerm,
        req: Term,
        timeout: Timeout,
    ) -> Result<Term, CallError> {
        channel::record_desire(Desire::ResolveGenCall {
            module,
            name,
            req: OffHeapTerm::detach(&req),
            deadline_ms: timeout.as_relative_ms(),
        });
        self.yielder.suspend(());
        self.gen_call_resume()
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn resolved_gen_call_owned(
        &mut self,
        module: erly_symbols::Atom,
        name: SelectedEncodeRecipe,
        req: SelectedEncodeRecipe,
        timeout: Timeout,
    ) -> Result<OwnedTerm, CallError> {
        channel::record_desire(Desire::ResolveGenCall {
            module,
            name,
            req,
            deadline_ms: timeout.as_relative_ms(),
        });
        self.yielder.suspend(());
        self.gen_call_resume_owned()
    }

    /// The raw gen_call: wire out to `server` (a pid, registered-name atom, or
    /// `{Name, Node}` term) and park for the reply term (the
    /// `{Mref, Reply}` unwrap already done scheduler-side). Shared by
    /// [`call`](Self::call) (which decodes it) and [`pg_monitor`](Self::pg_monitor)
    /// (which inspects the `{Ref, [Pids]}` snapshot). `server`/`req` are already
    /// lowered to terms.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn gen_call_raw(
        &mut self,
        server: Term,
        req: Term,
        timeout: Timeout,
    ) -> Result<Term, CallError> {
        channel::record_desire(Desire::GenCall {
            server,
            req,
            deadline_ms: timeout.as_relative_ms(),
        });
        self.yielder.suspend(());
        self.gen_call_resume()
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn gen_call_owned(
        &mut self,
        server: Dest,
        req: SelectedEncodeRecipe,
        timeout: Timeout,
    ) -> Result<OwnedTerm, CallError> {
        channel::record_desire(Desire::GenCall {
            server,
            req,
            deadline_ms: timeout.as_relative_ms(),
        });
        self.yielder.suspend(());
        self.gen_call_resume_owned()
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn gen_call_resume(&mut self) -> Result<Term, CallError> {
        match channel::take_resume() {
            Resume::Message(reply) => Ok(reply),
            Resume::CallFailed(reason) => Err(CallError::ServerDown(OwnedTerm::from_raw(&reason))),
            Resume::CallUnroutable => Err(CallError::Unroutable(UnroutableDest)),
            Resume::TimedOut => Err(CallError::Timeout),
            other => unreachable!(
                "call resumed with {other:?}, expected Message | CallFailed | CallUnroutable | TimedOut"
            ),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn gen_call_resume_owned(&mut self) -> Result<OwnedTerm, CallError> {
        match channel::take_resume() {
            Resume::Message(reply) => Ok(reply),
            Resume::CallFailed(reason) => Err(CallError::ServerDown(reason)),
            Resume::CallUnroutable => Err(CallError::Unroutable(UnroutableDest)),
            Resume::TimedOut => Err(CallError::Timeout),
            other => unreachable!("selected call resumed with {other:?}"),
        }
    }

    /// Scatter `req` to every server and gather all replies under one shared
    /// timeout, following the `gen_server:multi_call` shape.
    ///
    /// Each server gets its own gen_call wire-out ([`call`](Self::call)'s
    /// machinery); the scheduler accumulates replies across polls and
    /// demonitors each server as it answers. The returned outcomes follow
    /// `servers` in input order, including duplicates. A failure retains its
    /// exact server-down reason, timeout, routing, or reply-decoding error.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn multi_call<R: Request>(
        &mut self,
        servers: &[Pid],
        req: R,
        timeout: impl Into<Timeout>,
    ) -> Vec<MultiCallOutcome<R::Reply>> {
        let servers = servers.iter().map(|pid| Term::pid(pid.clone())).collect();
        let req = encode_owned_to_term(req);
        channel::record_desire(Desire::MultiCall {
            servers,
            req,
            deadline_ms: timeout.into().as_relative_ms(),
        });
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::MultiCallDone { outcomes } => outcomes
                .into_iter()
                .map(|(pid, completion)| {
                    let result = match completion {
                        MultiCallCompletion::Reply(reply) => TermRef::new(reply.as_term())
                            .decode::<R::Reply>()
                            .map_err(CallError::Decode),
                        MultiCallCompletion::ServerDown(reason) => {
                            Err(CallError::ServerDown(OwnedTerm::from_raw(reason.as_term())))
                        }
                        MultiCallCompletion::Timeout => Err(CallError::Timeout),
                        MultiCallCompletion::Unroutable => {
                            Err(CallError::Unroutable(UnroutableDest))
                        }
                    };
                    MultiCallOutcome {
                        destination: pid,
                        result,
                    }
                })
                .collect(),
            other => unreachable!("multi_call resumed with {other:?}, expected MultiCallDone"),
        }
    }

    /// Scatter one selected request recipe and decode each owned reply.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn multi_call<R: Request>(
        &mut self,
        servers: &[Pid],
        req: R,
        timeout: impl Into<Timeout>,
    ) -> Vec<MultiCallOutcome<R::Reply>> {
        let req = match self.prepare_encode_recipe(req) {
            Ok(req) => req,
            Err(_) => {
                return servers
                    .iter()
                    .cloned()
                    .map(|destination| MultiCallOutcome {
                        destination,
                        result: Err(CallError::EncodingUnavailable),
                    })
                    .collect();
            }
        };
        channel::record_desire(Desire::MultiCall {
            servers: servers.iter().cloned().map(Dest::Pid).collect(),
            req,
            deadline_ms: timeout.into().as_relative_ms(),
        });
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::MultiCallDone { outcomes } => outcomes
                .into_iter()
                .map(|(destination, completion)| {
                    let result = match completion {
                        MultiCallCompletion::Reply(reply) => self.decode_owned(reply),
                        MultiCallCompletion::ServerDown(reason) => {
                            Err(CallError::ServerDown(reason))
                        }
                        MultiCallCompletion::Timeout => Err(CallError::Timeout),
                        MultiCallCompletion::Unroutable => {
                            Err(CallError::Unroutable(UnroutableDest))
                        }
                        MultiCallCompletion::Pending => {
                            unreachable!(
                                "a selected multi_call resumes only after every slot settles"
                            )
                        }
                    };
                    MultiCallOutcome {
                        destination,
                        result,
                    }
                })
                .collect(),
            other => unreachable!("selected multi_call resumed with {other:?}"),
        }
    }

    /// Subscribe to typed node-up and node-down deliveries.
    ///
    /// The returned connected-node snapshot is taken after the subscription is
    /// armed. A node that connects during the operation may therefore appear
    /// both in the snapshot and as [`Delivery::NodeUp`], but it is not missed.
    pub fn monitor_nodes(&mut self) -> Vec<NodeName> {
        channel::record_desire(Desire::MonitorNodes);
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::NodeSnapshot(nodes) => {
                self.kernel_mask = self.kernel_mask.with(KernelMask::NODES);
                nodes
            }
            other => unreachable!("monitor_nodes resumed with {other:?}"),
        }
    }

    /// Subscribe this process to typed deliveries for `signal`.
    ///
    /// Each occurrence arrives as [`Delivery::Signal`]. The subscription lasts
    /// until the process exits. Multiple calls for the same signal are
    /// idempotent.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::SignalUnsupported`] on a native-only
    /// runtime with no OS-signal delivery.
    pub fn trap_signal(&mut self, signal: Sig) -> Result<(), ProcessEffectError> {
        channel::record_desire(Desire::TrapSignal { signal });
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::EffectDone => {
                self.kernel_mask = self.kernel_mask.with(KernelMask::SIGNALS);
                Ok(())
            }
            Resume::EffectSignalUnsupported => Err(ProcessEffectError::SignalUnsupported),
            other => unreachable!("trap_signal resumed with {other:?}"),
        }
    }

    /// Run `module:function(args)` in a fresh crash-isolated BEAM process and
    /// decode its return value as `T`.
    ///
    /// The fiber parks while the scheduler owns the transient runner. One
    /// deadline covers execution and reply delivery. A timeout cancels the
    /// runner; a raised BEAM exception is returned without taking down the
    /// calling fiber. Module and function names are validated as BEAM atoms;
    /// invalid names are returned without parking the fiber.
    ///
    /// # Errors
    ///
    /// Returns [`EvalError::InvalidModuleName`] / [`EvalError::InvalidFunctionName`]
    /// if `module` / `function` do not parse as BEAM atoms.
    /// [`EvalError::Unavailable`] on a native-only runtime with no BEAM
    /// engine. [`EvalError::Timeout`] if `timeout` elapses before the runner
    /// finishes. [`EvalError::Raised`] if the MFA raised a BEAM exception.
    /// [`EvalError::Decode`] if the return value did not decode into `T`.
    ///
    /// # Cancellation
    ///
    /// If the containing fiber is dropped while parked, the transient runner is
    /// killed, so its abandoned work does not survive the owner.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn eval<T: Decode, A: Encode>(
        &mut self,
        module: &str,
        function: &str,
        args: &[A],
        timeout: Duration,
    ) -> Result<T, EvalError> {
        let outcome = self.eval_raw(
            module,
            function,
            args.iter()
                .map(|arg| OffHeapTerm::detach(&encode_to_term(arg)))
                .collect(),
            timeout,
        )?;
        TermRef::new(&outcome)
            .decode::<T>()
            .map_err(EvalError::Decode)
    }

    /// Selected counterpart of [`Self::eval`] using only destination-owned
    /// argument recipes and one canonical owned result.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn eval<T: Decode, A: Encode>(
        &mut self,
        module: &str,
        function: &str,
        args: &[A],
        timeout: Duration,
    ) -> Result<T, EvalError> {
        let args = args
            .iter()
            .map(|arg| {
                self.prepare_encode_recipe(arg)
                    .map_err(|_| EvalError::EncodingUnavailable)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let outcome = self.eval_raw_owned(module, function, args, timeout)?;
        self.decode_owned(outcome).map_err(|error| match error {
            CallError::Decode(error) => EvalError::Decode(error),
            _ => EvalError::Decode(dreamvm_nif::ConvError::wrong_type(
                "typed eval result",
                "undecodable selected term",
            )),
        })
    }

    /// Run a pre-built [`Mfa`] and decode the result as `T`.
    ///
    /// This form avoids reparsing a target that is stored or shared across
    /// call sites. The MFA's arity must match `args.len()`; a mismatch returns
    /// immediately without parking the fiber.
    ///
    /// # Errors
    ///
    /// Returns [`EvalError::ArityMismatch`] if `target.arity` does not equal
    /// `args.len()`. Otherwise the same conditions as [`Self::eval`]:
    /// [`EvalError::Unavailable`], [`EvalError::Timeout`],
    /// [`EvalError::Raised`], [`EvalError::Decode`].
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn eval_mfa<T: Decode, A: Encode>(
        &mut self,
        target: &Mfa,
        args: &[A],
        timeout: Duration,
    ) -> Result<T, EvalError> {
        validate_mfa_arity(target, args.len())?;
        let outcome = self.eval_atoms(
            target.module.clone(),
            target.function.clone(),
            args.iter()
                .map(|arg| OffHeapTerm::detach(&encode_to_term(arg)))
                .collect(),
            timeout,
        )?;
        TermRef::new(&outcome)
            .decode::<T>()
            .map_err(EvalError::Decode)
    }

    /// Selected counterpart of [`Self::eval_mfa`] using destination recipes.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn eval_mfa<T: Decode, A: Encode>(
        &mut self,
        target: &Mfa,
        args: &[A],
        timeout: Duration,
    ) -> Result<T, EvalError> {
        validate_mfa_arity(target, args.len())?;
        let args = args
            .iter()
            .map(|arg| {
                self.prepare_encode_recipe(arg)
                    .map_err(|_| EvalError::EncodingUnavailable)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let outcome = self.eval_atoms_owned(
            target.module.clone(),
            target.function.clone(),
            args,
            timeout,
        )?;
        self.decode_owned(outcome).map_err(|error| match error {
            CallError::Decode(error) => EvalError::Decode(error),
            _ => EvalError::Decode(dreamvm_nif::ConvError::wrong_type(
                "typed eval result",
                "undecodable selected term",
            )),
        })
    }

    /// Evaluate an MFA with heterogeneous owned term arguments.
    ///
    /// This is the open-term twin of [`Self::eval`]. It consumes the detached
    /// arguments and returns a detached result with the same timeout,
    /// exception, and cancellation behavior.
    ///
    /// # Errors
    ///
    /// Same conditions as [`Self::eval`]: [`EvalError::InvalidModuleName`] /
    /// [`EvalError::InvalidFunctionName`], [`EvalError::Unavailable`],
    /// [`EvalError::Timeout`], [`EvalError::Raised`].
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn eval_terms(
        &mut self,
        module: &str,
        function: &str,
        args: Vec<OwnedTerm>,
        timeout: Duration,
    ) -> Result<OwnedTerm, EvalError> {
        let args = args
            .into_iter()
            .map(|arg| OffHeapTerm::detach(&arg.into_raw()))
            .collect();
        self.eval_raw(module, function, args, timeout)
            .map(|term| OwnedTerm::from_raw(&term))
    }

    /// Selected open-term eval using canonical owners as recipe roles.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn eval_terms(
        &mut self,
        module: &str,
        function: &str,
        args: Vec<OwnedTerm>,
        timeout: Duration,
    ) -> Result<OwnedTerm, EvalError> {
        let args = args
            .into_iter()
            .map(|arg| {
                self.prepare_encode_recipe(arg)
                    .map_err(|_| EvalError::EncodingUnavailable)
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.eval_raw_owned(module, function, args, timeout)
    }

    /// Run a pre-built [`Mfa`] with heterogeneous owned term arguments.
    ///
    /// This combines [`Self::eval_mfa`]'s reusable target with
    /// [`Self::eval_terms`]'s open-ended argument and return values.
    ///
    /// # Errors
    ///
    /// Returns [`EvalError::ArityMismatch`] if `target.arity` does not equal
    /// `args.len()`. Otherwise the same conditions as [`Self::eval_terms`]:
    /// [`EvalError::Unavailable`], [`EvalError::Timeout`],
    /// [`EvalError::Raised`].
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn eval_terms_mfa(
        &mut self,
        target: &Mfa,
        args: Vec<OwnedTerm>,
        timeout: Duration,
    ) -> Result<OwnedTerm, EvalError> {
        validate_mfa_arity(target, args.len())?;
        let args = args
            .into_iter()
            .map(|arg| OffHeapTerm::detach(&arg.into_raw()))
            .collect();
        self.eval_atoms(
            target.module.clone(),
            target.function.clone(),
            args,
            timeout,
        )
        .map(|term| OwnedTerm::from_raw(&term))
    }

    /// Selected open-term eval for a prevalidated MFA.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn eval_terms_mfa(
        &mut self,
        target: &Mfa,
        args: Vec<OwnedTerm>,
        timeout: Duration,
    ) -> Result<OwnedTerm, EvalError> {
        validate_mfa_arity(target, args.len())?;
        let args = args
            .into_iter()
            .map(|arg| {
                self.prepare_encode_recipe(arg)
                    .map_err(|_| EvalError::EncodingUnavailable)
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.eval_atoms_owned(
            target.module.clone(),
            target.function.clone(),
            args,
            timeout,
        )
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn eval_raw(
        &mut self,
        module: &str,
        function: &str,
        args: Vec<OffHeapTerm>,
        timeout: Duration,
    ) -> Result<Term, EvalError> {
        let (module, function) = eval_mfa_atoms(module, function)?;
        self.eval_atoms(module, function, args, timeout)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn eval_atoms(
        &mut self,
        module: Atom,
        function: Atom,
        args: Vec<OffHeapTerm>,
        timeout: Duration,
    ) -> Result<Term, EvalError> {
        let deadline_ms = duration_to_relative_ms(timeout);
        channel::record_desire(Desire::Eval {
            module,
            function,
            args,
            deadline_ms,
        });
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::EvalReturn(term) => Ok(term),
            Resume::EvalRaised {
                class,
                reason,
                stacktrace,
            } => Err(EvalError::Raised(BeamException {
                class,
                reason: OwnedTerm::from_raw(&reason),
                stacktrace: OwnedTerm::from_raw(&stacktrace),
            })),
            Resume::EvalTimedOut => Err(EvalError::Timeout),
            Resume::EvalUnavailable => Err(EvalError::Unavailable),
            other => unreachable!("eval resumed with {other:?}"),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn eval_raw_owned(
        &mut self,
        module: &str,
        function: &str,
        args: Vec<SelectedEncodeRecipe>,
        timeout: Duration,
    ) -> Result<OwnedTerm, EvalError> {
        let (module, function) = eval_mfa_atoms(module, function)?;
        self.eval_atoms_owned(module, function, args, timeout)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn eval_atoms_owned(
        &mut self,
        module: Atom,
        function: Atom,
        args: Vec<SelectedEncodeRecipe>,
        timeout: Duration,
    ) -> Result<OwnedTerm, EvalError> {
        channel::record_desire(Desire::Eval {
            module,
            function,
            args,
            deadline_ms: duration_to_relative_ms(timeout),
        });
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::EvalReturn(term) => Ok(term),
            Resume::EvalRaised {
                class,
                reason,
                stacktrace,
            } => Err(EvalError::Raised {
                class,
                reason,
                stacktrace,
            }),
            Resume::EvalTimedOut => Err(EvalError::Timeout),
            Resume::EvalUnavailable => Err(EvalError::Unavailable),
            other => unreachable!("selected eval resumed with {other:?}"),
        }
    }

    /// Subscribe to pg group membership (`pg:monitor(Scope, Group)`). Returns
    /// the subscription `Ref`, which correlates the delta stream, and the
    /// group's current members.
    ///
    /// Arms this fiber's PG kernel-mask bit first, so subsequent
    /// `{Ref, join|leave, Group, Pids}` deltas classify as
    /// [`Delivery::PgJoin`] /
    /// `PgLeave`, then gen_calls the
    /// registered `scope` process with OTP-29's real protocol and returns its
    /// snapshot.
    ///
    /// The call uses OTP 29's `{subscribe, {group, Group}}` protocol. The
    /// returned reference also tags subsequent
    /// `{Ref, join|leave, Group, Pids}` deliveries.
    ///
    /// # Errors
    ///
    /// Propagates [`CallError`] from the underlying gen_call to `scope`
    /// (see [`Self::call`]: [`CallError::Unroutable`],
    /// [`CallError::ServerDown`], [`CallError::Timeout`]). Returns
    /// [`CallError::InvalidReply`] if the reply did not have pg's
    /// `{Ref, [Pids]}` subscribe-snapshot shape.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn pg_monitor(
        &mut self,
        scope: erly_symbols::Atom,
        group: impl Encode,
        timeout: impl Into<Timeout>,
    ) -> Result<(Ref, Vec<Pid>), CallError> {
        self.arm_pg_mask();
        // {subscribe, {group, Group}}
        let subscribe = Term::atom(erly_symbols::Atom::known("subscribe"));
        let group_tag = Term::atom(erly_symbols::Atom::known("group"));
        let req = Term::tuple2(
            subscribe,
            Term::tuple2(group_tag, encode_owned_to_term(group)),
        );
        let reply = self.gen_call_raw(Term::atom(scope), req, timeout.into())?;
        pg_snapshot(&reply).ok_or(CallError::InvalidReply)
    }

    /// Selected pg subscription over a destination recipe and typed owned
    /// snapshot decode.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn pg_monitor(
        &mut self,
        scope: erly_symbols::Atom,
        group: impl Encode,
        timeout: impl Into<Timeout>,
    ) -> Result<(Ref, Vec<Pid>), CallError> {
        self.arm_pg_mask();
        let request = self
            .prepare_encode_recipe((
                erly_symbols::Atom::known("subscribe"),
                (erly_symbols::Atom::known("group"), group),
            ))
            .map_err(|_| CallError::Unroutable(UnroutableDest))?;
        let reply = self.gen_call_owned(Dest::Name(scope), request, timeout.into())?;
        self.decode_owned(reply)
    }

    /// Arm the PG kernel-mask bit for this fiber (parks one slot). Private:
    /// [`pg_monitor`](Self::pg_monitor) is the only arming path today.
    fn arm_pg_mask(&mut self) {
        channel::record_desire(Desire::ArmPgMask);
        self.yielder.suspend(());
        match channel::take_resume() {
            Resume::EffectDone => self.kernel_mask = self.kernel_mask.with(KernelMask::PG),
            other => unreachable!("arm_pg_mask resumed with {other:?}, expected EffectDone"),
        }
    }

    /// Lower a destination the fiber scheduler can route through the canonical
    /// send path today.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn send_dest_to_term(&self, dest: Dest) -> Result<Term, ProcessEffectError> {
        match dest {
            Dest::Pid(pid) => Ok(Term::pid(pid)),
            Dest::Name(name) => Ok(Term::atom(name)),
            Dest::NameOnNode(name, node) => Ok(Term::tuple2(
                Term::atom(name),
                Term::atom(node_name_atom(&node)),
            )),
            Dest::Global(_) | Dest::Via(..) => unreachable!("resolver destinations split above"),
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn timer_dest_to_term(&self, dest: Dest) -> Result<Term, ProcessEffectError> {
        match dest {
            Dest::Pid(pid) => Ok(Term::pid(pid)),
            Dest::Name(name) => Ok(Term::atom(name)),
            Dest::NameOnNode(name, node) => Ok(Term::tuple2(
                Term::atom(name),
                Term::atom(node_name_atom(&node)),
            )),
            Dest::Global(_) | Dest::Via(..) => Err(ProcessEffectError::UnroutableDestination),
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn call_dest_to_term(&self, dest: Dest) -> Result<Term, UnroutableDest> {
        match dest {
            Dest::Pid(pid) => Ok(Term::pid(pid)),
            Dest::Name(name) => Ok(Term::atom(name)),
            Dest::NameOnNode(name, node) => Ok(Term::tuple2(
                Term::atom(name),
                Term::atom(node_name_atom(&node)),
            )),
            Dest::Global(_) | Dest::Via(..) => unreachable!("resolver destinations split above"),
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl FiberImportHost for Fiber<'_> {
    fn invoke_import_fiber(
        &mut self,
        reg: &BeamImportRegistration,
        args: Vec<OwnedTerm>,
        timeout: Duration,
    ) -> Result<OwnedTerm, ImportError> {
        self.eval_terms(reg.module, reg.function, args, timeout)
            .map_err(|error| match error {
                error @ (EvalError::InvalidModuleName { .. }
                | EvalError::InvalidFunctionName { .. }
                | EvalError::ArityMismatch { .. }) => ImportError::Dispatch {
                    source: Box::new(error),
                },
                EvalError::Unavailable => ImportError::Unavailable,
                EvalError::Timeout => ImportError::Timeout,
                EvalError::Raised(exception) => raised_import_error(exception, reg),
                EvalError::Decode(error) => ImportError::Decode(error),
            })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl FiberImportHost for Fiber<'_> {
    fn invoke_import_fiber(
        &mut self,
        reg: &BeamImportRegistration,
        args: Vec<SelectedEncodeRecipe>,
        timeout: Duration,
    ) -> Result<OwnedTerm, ImportError> {
        self.eval_raw_owned(reg.module, reg.function, args, timeout)
            .map_err(|error| match error {
                error @ (EvalError::InvalidModuleName { .. }
                | EvalError::InvalidFunctionName { .. }
                | EvalError::ArityMismatch { .. }) => ImportError::Dispatch {
                    source: Box::new(error),
                },
                EvalError::Unavailable => ImportError::Unavailable,
                EvalError::Timeout => ImportError::Timeout,
                EvalError::EncodingUnavailable => ImportError::EncodingUnavailable,
                EvalError::Raised {
                    class,
                    reason,
                    stacktrace,
                } => raised_import_error(
                    BeamException {
                        class,
                        reason,
                        stacktrace,
                    },
                    reg,
                ),
                EvalError::Decode(error) => ImportError::Decode(error),
            })
    }
}

/// Validate a dynamic eval target before the fiber records a scheduler desire.
fn eval_mfa_atoms(module: &str, function: &str) -> Result<(Atom, Atom), EvalError> {
    let module = module
        .parse::<Atom>()
        .map_err(|source| EvalError::InvalidModuleName {
            name: module.to_owned(),
            source,
        })?;
    let function = function
        .parse::<Atom>()
        .map_err(|source| EvalError::InvalidFunctionName {
            name: function.to_owned(),
            source,
        })?;
    Ok((module, function))
}

fn validate_mfa_arity(target: &Mfa, argument_count: usize) -> Result<(), EvalError> {
    if u64::from(target.arity) == argument_count as u64 {
        Ok(())
    } else {
        Err(EvalError::ArityMismatch {
            target: target.clone(),
            argument_count,
        })
    }
}

/// Extract pg's `{Ref, [Pids]}` subscribe snapshot into the subscription ref +
/// the member pids. `None` on any unexpected shape (routes to
/// [`CallError::InvalidReply`]).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn pg_snapshot(reply: &Term) -> Option<(Ref, Vec<Pid>)> {
    let ReprView::Tuple(elems) = reply.view() else {
        return None;
    };
    if elems.len() != 2 {
        return None;
    }
    let ReprView::Ref(sub) = elems[0].view() else {
        return None;
    };
    let mut members = Vec::new();
    let mut cursor = elems[1].clone();
    loop {
        match cursor.view() {
            ReprView::Nil => break,
            ReprView::Cons(head, tail) => {
                let ReprView::Pid(p) = head.view() else {
                    return None;
                };
                members.push(p.clone());
                cursor = tail.clone();
            }
            _ => return None,
        }
    }
    Some((sub.clone(), members))
}

/// The normal-exit result term a fiber body's `Ok(())` maps to. A fiber's exit
/// reason is `normal` regardless of the `X[0]` value the trap resolves to (a
/// bytecode `Return` is a normal exit); this is the cosmetic placeholder.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn normal_result_term() -> Term {
    Term::atom(erly_symbols::Atom::known("normal"))
}

/// The abnormal-exit [`FiberOutcome`] a `sync` body's `Err(reason)` maps to:
/// `Err(Exception::exit(reason_term))`. `reason_term` is the exit reason as a
/// term (the host tier maps its `ExitReason` to a term, since `ExitReason`
/// lives above this layer). This is an `exit`-class exception, so the reason
/// propagates directly (the
/// supervisor/link-propagation shape), where an `error`-class exception would
/// wrap it in a stacktrace tuple.
///
/// # Errors
///
/// Always returns `Err(Exception::exit(reason_term))`: this is a
/// [`FiberOutcome`] constructor for the abnormal-exit case, not a fallible
/// operation.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn exit_outcome(reason_term: Term) -> FiberOutcome {
    Err(Exception::exit(reason_term))
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    //! The verbs, driven through the SAME channel protocol the scheduler poll
    //! wrap uses: install a resume, poll the future (which runs the coroutine
    //! and the verb), read the park desire back out. A `FiberBuild` wraps each
    //! body into a `FiberFuture`, so these prove the verb -> channel wiring end
    //! to end without a scheduler.

    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll};

    use futures_util::task::noop_waker_ref;

    use super::*;
    use crate::future::{
        DEFAULT_STACK_BYTES, FiberBuild, FiberFuture, FiberFutureOutput, FiberOutcome,
    };

    /// Install `resume`, poll the future once, and return `(poll, desire)` --
    /// mirrors the scheduler's `poll_fiber_trap` around a single poll.
    fn poll_once(
        fut: &mut FiberFuture,
        resume: Resume,
    ) -> (Poll<FiberFutureOutput>, Option<Desire>) {
        channel::install(resume);
        let mut cx = Context::from_waker(noop_waker_ref());
        let polled = Pin::new(fut).poll(&mut cx);
        (polled, channel::take_down())
    }

    fn ready_completion(polled: &Poll<FiberFutureOutput>) -> bool {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            matches!(polled, Poll::Ready(Ok(_)))
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            matches!(
                polled,
                Poll::Ready(dreamvm_error::TrapCompletion::Resume(_))
            )
        }
    }

    fn build(label: &str, on_init_ack: Option<Box<dyn FnOnce() + Send>>) -> FiberBuild {
        FiberBuild {
            label: label.to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack,
            on_pre_ack_fault: None,
        }
    }

    #[test]
    fn duration_lowering_never_shortens_a_finite_wait() {
        assert_eq!(duration_to_relative_ms(Duration::ZERO), 0);
        assert_eq!(duration_to_relative_ms(Duration::from_nanos(1)), 1);
        assert_eq!(duration_to_relative_ms(Duration::from_micros(999)), 1);
        assert_eq!(duration_to_relative_ms(Duration::from_millis(1)), 1);
        assert_eq!(
            duration_to_relative_ms(Duration::from_millis(1) + Duration::from_nanos(1)),
            2
        );
        assert_eq!(
            duration_to_relative_ms(Duration::new(u64::MAX, 999_999_999)),
            u64::MAX
        );
    }

    #[test]
    fn timeout_distinguishes_finite_zero_from_infinity() {
        assert_eq!(Timeout::from(Duration::ZERO).as_relative_ms(), Some(0));
        assert_eq!(Timeout::infinity().as_relative_ms(), None);
    }

    #[test]
    fn eval_rejects_an_invalid_function_name_without_parking() {
        let function = "f".repeat(256);
        let expected = function.clone();
        let mut fut = FiberFuture::from_body(build("invalid-eval", None), move |fiber| {
            let outcome: Result<i64, EvalError> =
                fiber.eval("erlang", &function, &[] as &[i64], Duration::from_secs(1));
            assert!(matches!(
                outcome,
                Err(EvalError::InvalidFunctionName {
                    name,
                    source: AtomError::TooLong,
                }) if name == expected
            ));
            Ok(normal_result_term())
        })
        .expect("stack alloc");

        let (poll, desire) = poll_once(&mut fut, Resume::Start);
        assert!(ready_completion(&poll));
        assert!(
            desire.is_none(),
            "invalid eval must not reach the scheduler"
        );
    }

    #[test]
    fn eval_mfa_rejects_wrong_arity_without_parking() {
        let target: Mfa = "erlang:abs/1".parse().expect("valid MFA");
        let expected = target.clone();
        let mut fut = FiberFuture::from_body(build("invalid-mfa-arity", None), move |fiber| {
            let outcome: Result<i64, EvalError> =
                fiber.eval_mfa(&target, &[] as &[i64], Duration::from_secs(1));
            assert!(matches!(
                outcome,
                Err(EvalError::ArityMismatch {
                    target: rejected,
                    argument_count: 0,
                }) if rejected == expected
            ));
            Ok(normal_result_term())
        })
        .expect("stack alloc");

        let (poll, desire) = poll_once(&mut fut, Resume::Start);
        assert!(ready_completion(&poll));
        assert!(
            desire.is_none(),
            "arity mismatch must not reach the scheduler"
        );
    }

    /// The GC-roots invariant (`03`): everything a suspended fiber's stack holds
    /// across a suspend is owned (a detached `Delivery`/`OwnedTerm`), never a
    /// collectable heap reference. Here a `Delivery` recv'd BEFORE a sleep is
    /// borrowed AFTER the resume -- its detached backing is intact across the
    /// park, which is the invariant's directly observable form (a moving
    /// collector would have invalidated a heap-rooted term).
    #[test]
    fn an_owned_delivery_survives_a_suspend() {
        use dreamvm_term::ReprView;
        let kept = || Term::atom(erly_symbols::Atom::known("kept"));
        let mut fut = FiberFuture::from_body(build("survivor", None), |fib| -> FiberOutcome {
            // A bare atom does not decode as i64 -> the owned Foreign arm.
            let held = fib.recv::<i64>();
            // SUSPEND while still holding `held` on the stack.
            fib.sleep(Duration::from_millis(1));
            // After the resume, the owned Delivery is still valid.
            match held {
                Delivery::Foreign(t) => {
                    assert!(
                        matches!(t.borrow().raw().view(), ReprView::Atom(a) if a.atom().as_str() == "kept"),
                        "the held Foreign delivery must survive the suspend intact"
                    );
                    Ok(normal_result_term())
                }
                _ => panic!("a bare atom must classify as Foreign for T=i64"),
            }
        })
        .expect("stack alloc");

        let (p1, _) = poll_once(&mut fut, Resume::Start);
        assert!(matches!(p1, Poll::Pending), "parks on recv");
        // Deliver the atom; recv returns the owned Foreign, then the body sleeps.
        let (p2, d2) = poll_once(&mut fut, Resume::Message(kept()));
        assert!(
            matches!(p2, Poll::Pending),
            "parks on the sleep, holding `held`"
        );
        assert!(matches!(d2, Some(Desire::SleepMs(1))));
        // Timer fires; the body borrows `held` AFTER the resume and completes.
        let (p3, _) = poll_once(&mut fut, Resume::TimerFired);
        assert!(ready_completion(&p3));
    }

    #[test]
    fn recv_parks_on_mailbox_any_fires_init_ack_and_classifies() {
        let acked = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&acked);
        let mut fut = FiberFuture::from_body(
            build(
                "recv",
                Some(Box::new(move || flag.store(true, Ordering::SeqCst))),
            ),
            |fib| -> FiberOutcome {
                match fib.recv::<i64>() {
                    Delivery::Info(7) => Ok(normal_result_term()),
                    _other => panic!("expected Info(7)"),
                }
            },
        )
        .expect("stack alloc");

        // First poll: the body runs to `recv`, which fires the ack and parks on
        // MailboxAny (infinity).
        let (p1, d1) = poll_once(&mut fut, Resume::Start);
        assert!(matches!(p1, Poll::Pending));
        assert!(matches!(d1, Some(Desire::MailboxAny { deadline_ms: None })));
        assert!(acked.load(Ordering::SeqCst), "the first recv must ack init");

        // Deliver a bare `7`: it classifies as Info and the body completes.
        let (p2, d2) = poll_once(&mut fut, Resume::Message(Term::int(7)));
        assert!(ready_completion(&p2));
        assert!(d2.is_none());
    }

    #[test]
    fn try_recv_maps_timeout_to_none_and_message_to_some() {
        // Empty mailbox: the zero-deadline probe times out -> None.
        let mut empty = FiberFuture::from_body(build("try_empty", None), |fib| -> FiberOutcome {
            assert!(fib.try_recv::<i64>().is_none(), "empty try_recv is None");
            Ok(normal_result_term())
        })
        .expect("stack alloc");
        let (p1, d1) = poll_once(&mut empty, Resume::Start);
        assert!(matches!(p1, Poll::Pending));
        assert!(matches!(
            d1,
            Some(Desire::MailboxAny {
                deadline_ms: Some(0)
            })
        ));
        let (p2, _) = poll_once(&mut empty, Resume::TimedOut);
        assert!(ready_completion(&p2));

        // A queued message: try_recv yields Some.
        let mut ready = FiberFuture::from_body(build("try_ready", None), |fib| -> FiberOutcome {
            match fib.try_recv::<i64>() {
                Some(Delivery::Info(9)) => Ok(normal_result_term()),
                _other => panic!("expected Some(Info(9))"),
            }
        })
        .expect("stack alloc");
        let (r1, _) = poll_once(&mut ready, Resume::Start);
        assert!(matches!(r1, Poll::Pending));
        let (r2, _) = poll_once(&mut ready, Resume::Message(Term::int(9)));
        assert!(ready_completion(&r2));
    }

    #[test]
    fn recv_timeout_maps_the_deadline_arm_to_err_recv_timeout() {
        let mut fut = FiberFuture::from_body(build("recv_timeout", None), |fib| -> FiberOutcome {
            match fib.recv_timeout::<i64>(Duration::from_millis(50)) {
                Err(RecvTimeout) => Ok(normal_result_term()),
                Ok(_) => panic!("expected a timeout"),
            }
        })
        .expect("stack alloc");
        let (p1, d1) = poll_once(&mut fut, Resume::Start);
        assert!(matches!(p1, Poll::Pending));
        assert!(matches!(
            d1,
            Some(Desire::MailboxAny {
                deadline_ms: Some(50)
            })
        ));
        let (p2, _) = poll_once(&mut fut, Resume::TimedOut);
        assert!(ready_completion(&p2));
    }

    #[test]
    fn recv_refs_records_the_watched_set_and_delivers_the_bare_match() {
        let watched = Ref::external(
            erly_symbols::Ref::new(erly_symbols::Atom::known("nonode@nohost"), 0, &[7])
                .expect("valid ref"),
        );
        let for_body = watched.clone();
        let mut fut =
            FiberFuture::from_body(build("recv_refs", None), move |fib| -> FiberOutcome {
                match fib
                    .recv_refs::<i64>(std::slice::from_ref(&for_body), Duration::from_millis(500))
                {
                    Ok(Delivery::Info(42)) => Ok(normal_result_term()),
                    _other => panic!("expected Info(42)"),
                }
            })
            .expect("stack alloc");
        let (p1, d1) = poll_once(&mut fut, Resume::Start);
        assert!(matches!(p1, Poll::Pending));
        match d1 {
            Some(Desire::MailboxRefs {
                refs,
                deadline_ms: Some(500),
            }) => assert_eq!(refs, vec![watched]),
            other => panic!("expected a MailboxRefs desire, got {other:?}"),
        }
        // The scheduler delivers the BARE reply (the {ok, _} A5 wrap already
        // stripped): here a plain `42`.
        let (p2, _) = poll_once(&mut fut, Resume::Message(Term::int(42)));
        assert!(ready_completion(&p2));
    }

    #[test]
    fn remote_pid_records_a_send_desire_for_the_scheduler() {
        let remote_pid = Pid::external(erly_symbols::Pid::new(
            erly_symbols::Atom::known("remote@host"),
            2,
            0,
            1,
        ));
        let expected = remote_pid.to_erly();
        let mut fut = FiberFuture::from_body(build("remote_send", None), move |fib| {
            fib.send(remote_pid, 42_u64)
                .expect("remote pid is routable");
            Ok(normal_result_term())
        })
        .expect("stack alloc");

        let (p1, d1) = poll_once(&mut fut, Resume::Start);
        assert!(matches!(p1, Poll::Pending));
        match d1 {
            Some(Desire::Send { dest, msg }) => {
                assert_eq!(dest.as_pid().map(Pid::to_erly), Some(expected));
                assert!(matches!(msg.view(), ReprView::Int(42)));
            }
            other => panic!("expected a remote Send desire, got {other:?}"),
        }

        let (p2, _) = poll_once(&mut fut, Resume::EffectDone);
        assert!(ready_completion(&p2));
    }

    #[test]
    fn unscoped_poll_rejects_a_vm_bound_reply_without_panicking() {
        let domain = VmIdentityDomain::new();
        let scope = dreamvm_messaging::ReplyScope::from_domain(domain.clone());
        let caller = domain.mint_pid(7, 0).expect("valid local caller");
        let reference = domain.mint_ref([9, 0, 0]).expect("valid local ref");
        let from = Term::tuple2(Term::pid(caller), Term::reference(reference));
        let envelope = Term::tuple3(Term::atom(Atom::known("$gen_call")), from, Term::int(1));
        let reply_to =
            match classify_scoped::<i64>(OwnedTerm::from_raw(&envelope), KernelMask::EMPTY, &scope)
            {
                Delivery::Call { from, .. } => from,
                other => panic!("expected a scoped call delivery, got {other:?}"),
            };
        let mut future = FiberFuture::from_body(build("unscoped-reply", None), move |fiber| {
            assert!(matches!(
                fiber.reply(reply_to, 42_i64),
                Err(ProcessEffectError::ReplyScope(ReplyScopeError::Unbound))
            ));
            Ok(normal_result_term())
        })
        .expect("stack alloc");

        // The low-level test poll deliberately has no VM scope. A scoped
        // capability must return a typed error before recording a send.
        let (poll, desire) = poll_once(&mut future, Resume::Start);
        assert!(ready_completion(&poll));
        assert!(desire.is_none());
    }

    #[test]
    fn sleep_parks_on_the_timer_and_does_not_ack_init() {
        let acked = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&acked);
        let mut fut = FiberFuture::from_body(
            build(
                "sleeper",
                Some(Box::new(move || flag.store(true, Ordering::SeqCst))),
            ),
            |fib| -> FiberOutcome {
                fib.sleep(Duration::from_millis(5));
                Ok(normal_result_term())
            },
        )
        .expect("stack alloc");
        let (p1, d1) = poll_once(&mut fut, Resume::Start);
        assert!(matches!(p1, Poll::Pending));
        assert!(matches!(d1, Some(Desire::SleepMs(5))));
        assert!(
            !acked.load(Ordering::SeqCst),
            "a sleep must NOT ack init (init is not done while sleeping)"
        );
        let (p2, _) = poll_once(&mut fut, Resume::TimerFired);
        assert!(ready_completion(&p2));
    }

    #[test]
    fn submillisecond_sleep_rounds_up_at_the_fiber_boundary() {
        let mut future = FiberFuture::from_body(build("sub-ms-sleeper", None), |fiber| {
            fiber.sleep(Duration::from_nanos(1));
            Ok(normal_result_term())
        })
        .expect("stack alloc");

        let (poll, desire) = poll_once(&mut future, Resume::Start);
        assert!(matches!(poll, Poll::Pending));
        assert!(matches!(desire, Some(Desire::SleepMs(1))));
        let (poll, _) = poll_once(&mut future, Resume::TimerFired);
        assert!(ready_completion(&poll));
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use dreamvm_error::TrapCompletion;
    use futures_util::task::noop_waker_ref;

    use super::*;
    use crate::future::{
        DEFAULT_STACK_BYTES, FiberBuild, FiberFuture, FiberFutureOutput, selected_normal_completion,
    };

    struct RejectingRequest;

    impl Encode for RejectingRequest {
        fn encode_selected<'build>(
            &self,
            _context: &mut dreamvm_nif::SelectedEncodeContext<'build, '_>,
        ) -> Result<
            dreamvm_nif::__private::BuiltTerm<'build>,
            dreamvm_nif::__private::RegionSetTermBuildRejection,
        > {
            Err(dreamvm_nif::__private::RegionSetTermBuildRejection::Capacity)
        }
    }

    impl Request for RejectingRequest {
        type Reply = i64;
    }

    fn build(label: &str) -> FiberBuild {
        FiberBuild {
            label: label.to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        }
    }

    fn poll_once(
        future: &mut FiberFuture,
        resume: Resume,
    ) -> (Poll<FiberFutureOutput>, Option<Desire>) {
        channel::install(resume);
        let mut context = Context::from_waker(noop_waker_ref());
        let polled = Pin::new(future).poll(&mut context);
        (polled, channel::take_down())
    }

    #[test]
    fn selected_send_parks_with_only_a_destination_recipe() {
        let domain = VmIdentityDomain::new();
        let target = domain.mint_pid(71, 0).unwrap();
        let expected = target.clone();
        let mut future = FiberFuture::from_body(build("selected-send"), move |fiber| {
            assert_eq!(fiber.send(target, 73_i64), Ok(()));
            selected_normal_completion()
        })
        .unwrap();
        future.identity_domain_setter()(domain);

        let (poll, desire) = poll_once(&mut future, Resume::Start);
        assert!(matches!(poll, Poll::Pending));
        let Some(Desire::Send { dest, msg }) = desire else {
            panic!("selected send must park with its semantic recipe")
        };
        assert!(matches!(dest, Dest::Pid(pid) if pid == expected));
        let (roles, _plan) = msg.into_parts();
        assert!(roles.is_empty());

        let (poll, desire) = poll_once(&mut future, Resume::EffectDone);
        assert!(matches!(poll, Poll::Ready(TrapCompletion::Resume(_))));
        assert!(desire.is_none());
    }

    #[test]
    fn selected_alias_send_retains_the_exact_alias_and_recipe() {
        let domain = VmIdentityDomain::new();
        let alias = domain.mint_ref([71, 0, 0]).expect("valid local alias");
        let expected = alias.clone();
        let mut future = FiberFuture::from_body(build("selected-alias-send"), move |fiber| {
            assert_eq!(fiber.send(Dest::Alias(alias), 73_i64), Ok(()));
            selected_normal_completion()
        })
        .unwrap();
        future.identity_domain_setter()(domain);

        let (poll, desire) = poll_once(&mut future, Resume::Start);
        assert!(matches!(poll, Poll::Pending));
        let Some(Desire::Send { dest, msg }) = desire else {
            panic!("selected alias send must park with its semantic recipe")
        };
        assert!(matches!(dest, Dest::Alias(alias) if alias == expected));
        let (roles, _plan) = msg.into_parts();
        assert!(roles.is_empty());

        let (poll, desire) = poll_once(&mut future, Resume::EffectDone);
        assert!(matches!(poll, Poll::Ready(TrapCompletion::Resume(_))));
        assert!(desire.is_none());
    }

    #[test]
    fn selected_reply_to_alias_uses_the_same_send_desire() {
        let domain = VmIdentityDomain::new();
        let caller = domain.mint_pid(72, 0).expect("valid local caller");
        let alias = domain.mint_ref([72, 0, 0]).expect("valid local alias");
        let expected = alias.clone();
        let reply = ReplyTo::from_selected_parts(
            caller,
            alias,
            OwnedTerm::portable_atom(Atom::known("reply_tag")),
            true,
        );
        let mut future = FiberFuture::from_body(build("selected-alias-reply"), move |fiber| {
            assert_eq!(fiber.reply(reply, 74_i64), Ok(()));
            selected_normal_completion()
        })
        .unwrap();
        future.identity_domain_setter()(domain);

        let (poll, desire) = poll_once(&mut future, Resume::Start);
        assert!(matches!(poll, Poll::Pending));
        let Some(Desire::Send { dest, msg }) = desire else {
            panic!("selected alias reply must enter the ordinary send desire")
        };
        assert!(matches!(dest, Dest::Alias(alias) if alias == expected));
        let (roles, _plan) = msg.into_parts();
        assert_eq!(roles.len(), 1, "the reply tag remains one exact owned role");

        let (poll, desire) = poll_once(&mut future, Resume::EffectDone);
        assert!(matches!(poll, Poll::Ready(TrapCompletion::Resume(_))));
        assert!(desire.is_none());
    }

    #[test]
    fn selected_registered_send_retains_the_name_and_recipe() {
        let domain = VmIdentityDomain::new();
        let name = Atom::known("selected_registered_send");
        let expected = name.clone();
        let mut future = FiberFuture::from_body(build("selected-registered-send"), move |fiber| {
            assert_eq!(fiber.send(name, 75_i64), Ok(()));
            selected_normal_completion()
        })
        .unwrap();
        future.identity_domain_setter()(domain);

        let (poll, desire) = poll_once(&mut future, Resume::Start);
        assert!(matches!(poll, Poll::Pending));
        let Some(Desire::Send { dest, msg }) = desire else {
            panic!("selected registered send must retain its semantic recipe")
        };
        assert!(matches!(dest, Dest::Name(name) if name == expected));
        let (roles, _plan) = msg.into_parts();
        assert!(roles.is_empty());

        let (poll, desire) = poll_once(&mut future, Resume::EffectDone);
        assert!(matches!(poll, Poll::Ready(TrapCompletion::Resume(_))));
        assert!(desire.is_none());
    }

    #[test]
    fn selected_call_reports_recipe_rejection_without_publishing_a_desire() {
        let domain = VmIdentityDomain::new();
        let target = domain.mint_pid(72, 0).unwrap();
        let mut future = FiberFuture::from_body(build("selected-call-rejection"), move |fiber| {
            assert!(matches!(
                fiber.call(target, RejectingRequest, Timeout::infinity()),
                Err(CallError::EncodingUnavailable)
            ));
            selected_normal_completion()
        })
        .unwrap();
        future.identity_domain_setter()(domain);

        let (poll, desire) = poll_once(&mut future, Resume::Start);
        assert!(matches!(poll, Poll::Ready(TrapCompletion::Resume(_))));
        assert!(desire.is_none());
    }

    #[test]
    fn selected_receive_decodes_one_canonical_owner_after_resume() {
        let domain = VmIdentityDomain::new();
        let mut future = FiberFuture::from_body(build("selected-receive"), move |fiber| {
            assert!(matches!(fiber.recv::<i64>(), Delivery::Info(79)));
            selected_normal_completion()
        })
        .unwrap();
        future.identity_domain_setter()(domain);

        let (poll, desire) = poll_once(&mut future, Resume::Start);
        assert!(matches!(poll, Poll::Pending));
        assert!(matches!(
            desire,
            Some(Desire::MailboxAny { deadline_ms: None })
        ));

        let source = OwnedTerm::portable_small(79).unwrap();
        let (mut poll, mut desire) = poll_once(&mut future, Resume::Message(source));
        let mut decode_yields = 0;
        while matches!(poll, Poll::Pending) {
            assert!(matches!(desire, Some(Desire::DecodeYield)));
            decode_yields += 1;
            (poll, desire) = poll_once(&mut future, Resume::EffectDone);
        }
        assert!(decode_yields > 0);
        assert!(matches!(poll, Poll::Ready(TrapCompletion::Resume(_))));
        assert!(desire.is_none());
    }

    #[test]
    fn selected_eval_parks_with_recipes_and_decodes_one_owned_return() {
        let domain = VmIdentityDomain::new();
        let target: Mfa = "node_eval_probe:add/2".parse().expect("valid eval MFA");
        let mut future = FiberFuture::from_body(build("selected-eval-return"), move |fiber| {
            let result: i64 = fiber
                .eval_mfa(&target, &[19_i64, 23], Duration::from_secs(5))
                .expect("selected eval return");
            assert_eq!(result, 42);
            selected_normal_completion()
        })
        .unwrap();
        future.identity_domain_setter()(domain);

        let (poll, desire) = poll_once(&mut future, Resume::Start);
        assert!(matches!(poll, Poll::Pending));
        let Some(Desire::Eval {
            module,
            function,
            args,
            deadline_ms,
        }) = desire
        else {
            panic!("selected eval must park with one exact Eval request")
        };
        assert_eq!(module.as_str(), "node_eval_probe");
        assert_eq!(function.as_str(), "add");
        assert_eq!(deadline_ms, 5_000);
        assert_eq!(args.len(), 2);
        for recipe in args {
            let (roles, _plan) = recipe.into_parts();
            assert!(
                roles.is_empty(),
                "small eval arguments require no retained owned roles"
            );
        }

        let source = OwnedTerm::portable_small(42).unwrap();
        let (mut poll, mut desire) = poll_once(&mut future, Resume::EvalReturn(source));
        let mut decode_yields = 0;
        while matches!(poll, Poll::Pending) {
            assert!(matches!(desire, Some(Desire::DecodeYield)));
            decode_yields += 1;
            (poll, desire) = poll_once(&mut future, Resume::EffectDone);
        }
        assert!(decode_yields > 0);
        assert!(matches!(poll, Poll::Ready(TrapCompletion::Resume(_))));
        assert!(desire.is_none());
    }

    #[test]
    fn selected_eval_preserves_owned_exception_roles() {
        let domain = VmIdentityDomain::new();
        let mut future = FiberFuture::from_body(build("selected-eval-raised"), move |fiber| {
            let outcome: Result<i64, EvalError> = fiber.eval(
                "node_eval_probe",
                "boom",
                &[] as &[i64],
                Duration::from_secs(5),
            );
            let Err(EvalError::Raised {
                class,
                reason,
                stacktrace,
            }) = outcome
            else {
                panic!("selected eval must preserve the raised outcome")
            };
            assert_eq!(class, dreamvm_nif::ExceptionClass::Error);
            assert_eq!(
                reason
                    .select_same_backing_roles(
                        vec![dreamvm_term::OwnedTermRolePath::root()].into_boxed_slice()
                    )
                    .expect("reason remains an exact owner")
                    .into_roles()
                    .len(),
                1
            );
            assert_eq!(
                stacktrace
                    .select_same_backing_roles(
                        vec![dreamvm_term::OwnedTermRolePath::root()].into_boxed_slice()
                    )
                    .expect("stacktrace remains an exact owner")
                    .into_roles()
                    .len(),
                1
            );
            selected_normal_completion()
        })
        .unwrap();
        future.identity_domain_setter()(domain);

        let (poll, desire) = poll_once(&mut future, Resume::Start);
        assert!(matches!(poll, Poll::Pending));
        let Some(Desire::Eval { args, .. }) = desire else {
            panic!("selected raised eval must first publish an Eval request")
        };
        assert!(args.is_empty());

        let reason = OwnedTerm::portable_atom(erly_symbols::Atom::known("byebye"));
        let stacktrace = OwnedTerm::portable_nil();
        let (poll, desire) = poll_once(
            &mut future,
            Resume::EvalRaised {
                class: dreamvm_nif::ExceptionClass::Error,
                reason,
                stacktrace,
            },
        );
        assert!(matches!(poll, Poll::Ready(TrapCompletion::Resume(_))));
        assert!(desire.is_none());
    }

    #[test]
    fn selected_eval_recipe_rejection_never_publishes_a_desire() {
        let domain = VmIdentityDomain::new();
        let mut future = FiberFuture::from_body(build("selected-eval-rejection"), move |fiber| {
            let outcome: Result<i64, EvalError> = fiber.eval(
                "node_eval_probe",
                "pair",
                &[RejectingRequest],
                Duration::from_secs(5),
            );
            assert!(matches!(outcome, Err(EvalError::EncodingUnavailable)));
            selected_normal_completion()
        })
        .unwrap();
        future.identity_domain_setter()(domain);

        let (poll, desire) = poll_once(&mut future, Resume::Start);
        assert!(matches!(poll, Poll::Ready(TrapCompletion::Resume(_))));
        assert!(desire.is_none());
    }

    #[test]
    fn selected_pg_monitor_arms_before_publishing_the_gen_call_recipe() {
        let domain = VmIdentityDomain::new();
        let scope = erly_symbols::Atom::known("pg");
        let expected_scope = scope.clone();
        let group = erly_symbols::Atom::known("workers");
        let mut future = FiberFuture::from_body(build("selected-pg-monitor"), move |fiber| {
            assert!(matches!(
                fiber.pg_monitor(scope, group, Timeout::infinity()),
                Err(CallError::Unroutable(_))
            ));
            selected_normal_completion()
        })
        .unwrap();
        future.identity_domain_setter()(domain);

        let (poll, desire) = poll_once(&mut future, Resume::Start);
        assert!(matches!(poll, Poll::Pending));
        assert!(matches!(desire, Some(Desire::ArmPgMask)));

        let (poll, desire) = poll_once(&mut future, Resume::EffectDone);
        assert!(matches!(poll, Poll::Pending));
        let Some(Desire::GenCall {
            server,
            req,
            deadline_ms,
        }) = desire
        else {
            panic!("PG setup must publish exactly one selected gen_call recipe")
        };
        assert!(matches!(server, Dest::Name(name) if name == expected_scope));
        assert_eq!(deadline_ms, None);
        let (roles, _plan) = req.into_parts();
        assert!(
            roles.is_empty(),
            "the atom-only PG request must not retain an owned role"
        );

        let (poll, desire) = poll_once(&mut future, Resume::CallUnroutable);
        assert!(matches!(poll, Poll::Ready(TrapCompletion::Resume(_))));
        assert!(desire.is_none());
    }
}
