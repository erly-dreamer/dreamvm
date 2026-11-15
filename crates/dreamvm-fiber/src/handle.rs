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
//! [`apply`](Fiber::apply), [`apply_fun`](Fiber::apply_fun),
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

use dreamvm_messaging::{
    Delivery, Dest, IntoDest, KernelMask, ProcessEffectError, ProcessMonitor, ReplyTo, Request,
    Sig, classify, classify_scoped,
};
use dreamvm_messaging::{
    ProcessApplyArguments, ProcessApplyResult, ProcessApplyTarget, SelectedDeliveryProgress,
};
use dreamvm_nif::imports::{
    BeamImportRegistration, FiberImportHost, ImportError, raised_import_error,
};

use dreamvm_nif::{
    BeamException, Decode, Encode, EncodeRecipe, OwnedDecodeCapacityRequest, OwnedDecodeProgress,
    OwnedDecodeRejection, OwnedDecodeSession, OwnedTerm,
};

use dreamvm_term::{Pid, Ref, VmIdentityDomain};
use erly_symbols::{Atom, AtomError, Mfa, NodeName};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crate::channel::{self, Desire, Resume, TimerDeadline};

pub use dreamvm_messaging::Timeout;
pub use dreamvm_messaging::{ProcessCallError as CallError, UnroutableDest};

/// Drop an owned value whose `Drop` may panic, on a coroutine stack that must
/// not unwind through the scheduler. A panic is contained; if the panic
/// payload's own drop panics too, that payload is leaked.
fn retire_contained<T>(value: T) {
    if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(value)))
        && let Err(later) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)))
    {
        std::mem::forget(later);
    }
}

/// A fiber verb reached while the fiber is being torn down.
///
/// Dropping a parked fiber drives cancellation outside an installed channel;
/// a verb returning a `Result` reports its refusal via this token, and a verb
/// with no refusal to return raises [`FiberCancelled`] to continue the unwind.
struct Cancelled;

/// Private unwind payload for a verb with no value to return during teardown.
struct FiberCancelled;

/// Continue the teardown unwind from a verb that cannot report a refusal.
pub(crate) fn unwind_cancelled() -> ! {
    std::panic::resume_unwind(Box::new(FiberCancelled))
}

impl From<Cancelled> for ProcessEffectError {
    fn from(Cancelled: Cancelled) -> Self {
        Self::ProcessGone
    }
}

impl From<Cancelled> for CallError {
    fn from(Cancelled: Cancelled) -> Self {
        Self::Closed
    }
}

impl From<Cancelled> for EvalError {
    fn from(Cancelled: Cancelled) -> Self {
        Self::Unavailable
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
    /// route, [`CallError::EncodeRejected`] when its source encoder rejects
    /// the request, [`CallError::EncodingUnavailable`] when admission storage
    /// is unavailable, [`CallError::ServerDown`] if the server exited,
    /// [`CallError::Decode`] if the reply did not decode into `T`, and
    /// [`CallError::InvalidResolverResult`] if a `global` or `via` resolver
    /// returned a non-pid value other than `undefined`, and
    /// [`CallError::Timeout`] if the deadline elapsed first.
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
    EncodingUnavailable,

    /// The MFA raised with canonical owned reason and stacktrace values.
    Raised {
        /// Whether the runner raised an error, exit, or throw.
        class: dreamvm_nif::ExceptionClass,
        /// Exact exception reason.
        reason: OwnedTerm,
        /// Exact stacktrace supplied by the runner.
        stacktrace: OwnedTerm,
    },
    /// The return value did not decode into the requested Rust type. The exact
    /// source remains available for inspection or another decoder.
    Decode {
        /// Exact detached eval result whose typed conversion failed.
        source: OwnedTerm,
        /// Typed shape mismatch.
        error: dreamvm_nif::ConvError,
    },
    /// The returned source could not be projected or retained by the decoder.
    DecodeRejected {
        /// Exact detached eval result whose conversion was rejected.
        source: OwnedTerm,
        /// Projection, resource, or storage rejection.
        rejection: dreamvm_nif::OwnedDecodeRejection,
    },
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

            Self::EncodingUnavailable => {
                f.write_str("eval argument encoding could not be prepared")
            }

            Self::Raised {
                class,
                reason,
                stacktrace,
            } => write!(
                f,
                "eval raised {class:?}: reason {reason:?}, stacktrace {stacktrace:?}"
            ),
            Self::Decode { error, .. } => write!(f, "eval reply decode failed: {error}"),
            Self::DecodeRejected { rejection, .. } => {
                write!(f, "eval reply decode was rejected: {rejection:?}")
            }
        }
    }
}

impl std::error::Error for EvalError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidModuleName { source, .. } | Self::InvalidFunctionName { source, .. } => {
                Some(source)
            }

            Self::Decode { error, .. } => Some(error),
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
                    required_cursor_work,
                    ..
                } => {
                    session = pending.reserve_cursor_capacity(required_cursor_work);
                    self.yield_decode_slice();
                }
                SelectedDeliveryProgress::Ready {
                    delivery,
                    retired_source,
                    ..
                } => {
                    if let Some(source) = retired_source {
                        retire_contained(source);
                    }
                    return delivery;
                }
                SelectedDeliveryProgress::RoleSelectionFailed {
                    failure,
                    draft,
                    scope,
                    ..
                } => {
                    let rejection = failure.rejection;
                    retire_contained(failure.source);
                    retire_contained((failure.paths, draft, scope));
                    panic!("selected mailbox role selection invariant failed: {rejection:?}")
                }
                SelectedDeliveryProgress::Failed { source, .. } => {
                    retire_contained(source);
                    panic!("selected mailbox decode invariant failed")
                }
            }
        }
    }

    fn check_live(&self) -> Result<(), Cancelled> {
        if !channel::is_installed() {
            if channel::step_teardown_verbs() {
                self.yielder.suspend(());
            }
            return Err(Cancelled);
        }
        Ok(())
    }

    /// Record `desire`, yield to the poller, and return its completion.
    ///
    /// Fails only while the fiber is being cancelled: a destructor running in
    /// the forced unwind calls a verb with no channel installed.
    fn park(&self, desire: Desire) -> Result<Resume, Cancelled> {
        self.check_live()?;
        channel::record_desire(desire);
        self.yielder.suspend(());
        if !channel::is_installed() {
            unwind_cancelled();
        }
        Ok(channel::take_resume())
    }

    /// [`park`](Self::park) for a verb with no refusal to return: during
    /// cancellation it continues the unwind.
    fn park_or_unwind(&self, desire: Desire) -> Resume {
        self.park(desire)
            .unwrap_or_else(|Cancelled| unwind_cancelled())
    }

    fn yield_decode_slice(&self) {
        match self.park_or_unwind(Desire::DecodeYield) {
            Resume::EffectDone => {}
            other => unreachable!("selected decode resumed with {other:?}, expected EffectDone"),
        }
    }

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
                } => match pending.reserve_cursor_capacity(required) {
                    Ok(reserved) => {
                        session = reserved;
                        self.yield_decode_slice();
                    }
                    Err(failure) => {
                        return Err(CallError::DecodeRejected {
                            source: failure.session.into_source(),
                            rejection: dreamvm_nif::OwnedDecodeRejection::Storage,
                        });
                    }
                },
                OwnedDecodeProgress::NeedCapacity {
                    session: pending, ..
                } => {
                    return Err(CallError::DecodeRejected {
                        source: pending.into_source(),
                        rejection: dreamvm_nif::OwnedDecodeRejection::Storage,
                    });
                }
                OwnedDecodeProgress::Ready { source, value, .. } => {
                    retire_contained(source);
                    return Ok(value);
                }
                OwnedDecodeProgress::Failed {
                    source, rejection, ..
                } => {
                    let result = match rejection {
                        OwnedDecodeRejection::Typed(error) => CallError::Decode { source, error },
                        rejection => CallError::DecodeRejected { source, rejection },
                    };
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
    /// The first `recv` acks init. Projection or storage refusal returns
    /// [`Delivery::DecodeRejected`] with the complete original message and
    /// terminates this decode attempt; a following receive remains usable.
    pub fn recv<T: Decode>(&mut self) -> Delivery<T> {
        self.ack_init();
        match self.park_or_unwind(Desire::MailboxAny { deadline_ms: None }) {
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
        match self.park_or_unwind(Desire::MailboxAny {
            deadline_ms: Some(0),
        }) {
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
        match self.park_or_unwind(Desire::MailboxAny {
            deadline_ms: timeout.into().as_relative_ms(),
        }) {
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
        match self.park_or_unwind(Desire::MailboxRefs {
            refs: refs.to_vec(),
            deadline_ms: timeout.into().as_relative_ms(),
        }) {
            Resume::Message(term) => Ok(self.classify(term)),
            Resume::TimedOut => Err(RecvTimeout),
            other => unreachable!("recv_refs resumed with {other:?}, expected Message | TimedOut"),
        }
    }

    /// Park for `duration` on the monotonic clock. This does not acknowledge
    /// init: a body sleeping before its receive loop is not yet "ready" (which
    /// is what makes a finite init-timeout observable).
    pub fn sleep(&mut self, duration: Duration) {
        match self.park_or_unwind(Desire::SleepMs(duration_to_relative_ms(duration))) {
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
        channel::is_installed()
    }

    /// This fiber's own pid.
    ///
    /// When the scheduler installs the fiber's owning pid into the poll
    /// channel, the first call resolves synchronously without yielding; later
    /// calls return the cached pid directly. Callers that poll without a
    /// pre-installed pid fall back to resolving through `Desire::SelfPid`.
    pub fn self_pid(&mut self) -> Pid {
        if let Some(pid) = &self.self_pid_cache {
            return pid.clone();
        }
        if let Some(pid) = channel::self_pid() {
            self.self_pid_cache = Some(pid.clone());
            return pid;
        }
        match self.park_or_unwind(Desire::SelfPid) {
            Resume::SelfPid(pid) => {
                self.self_pid_cache = Some(pid.clone());
                pid
            }
            other => unreachable!("self_pid resumed with {other:?}, expected SelfPid"),
        }
    }

    /// Send one selected destination-owned message through the common
    /// scheduler send transaction. Successful return acknowledges message
    /// publication, rather than recipient processing.
    ///
    /// `global` and `via` run their name resolver under this fiber's pid,
    /// dictionary and mailbox. The sealed message stays on the coroutine
    /// across resolution, so it may borrow local, non-Send Rust values.
    /// Direct destinations also work in a native-only VM.
    ///
    /// # Errors
    ///
    /// Returns `EncodingUnavailable` when message or name admission fails,
    /// `ProcessGone` when resolution loses the original process, or
    /// `UnroutableDestination` when resolution raises, returns no pid, or
    /// is unavailable in a native-only VM. This copyable effect result
    /// summarizes other resolver failures as `UnroutableDestination`; unlike
    /// [`Fiber::call`](Self::call), it does not retain resolver exception
    /// sources. Other scheduler routing failures retain their existing typed
    /// errors.
    pub fn send<T: Encode>(
        &mut self,
        dest: impl IntoDest,
        msg: T,
    ) -> Result<(), ProcessEffectError> {
        self.check_live()?;
        let msg = self.prepare_encode_recipe(msg)?;
        let destination = match dest.into_dest() {
            Dest::Global(name) => self.resolve_send_destination(Atom::known("global"), name)?,
            Dest::Via(module, name) => self.resolve_send_destination(module, name)?,
            destination => destination,
        };
        self.yield_send(Desire::Send {
            dest: destination,
            msg,
        })
    }

    fn resolve_send_destination(
        &mut self,
        module: Atom,
        name: EncodeRecipe,
    ) -> Result<Dest, ProcessEffectError> {
        self.resolve_name_owned(module, name)
            .map(Dest::Pid)
            .map_err(|error| {
                let refusal = match &error {
                    CallError::Resolve(dreamvm_messaging::ProcessApplyError::Closed) => {
                        ProcessEffectError::ProcessGone
                    }
                    CallError::Resolve(
                        dreamvm_messaging::ProcessApplyError::Resources
                        | dreamvm_messaging::ProcessApplyError::Arguments,
                    )
                    | CallError::EncodingUnavailable => ProcessEffectError::EncodingUnavailable,
                    _ => ProcessEffectError::UnroutableDestination,
                };
                // A send retains its routing-error contract. Retire the owned
                // resolver exception fields independently after the heap loan.
                match error {
                    CallError::Resolve(dreamvm_messaging::ProcessApplyError::Exception {
                        reason,
                        stacktrace,
                        ..
                    }) => {
                        retire_contained(reason);
                        retire_contained(stacktrace);
                    }
                    CallError::ServerDown(reason) => retire_contained(reason),
                    _ => {}
                }
                refusal
            })
    }

    /// Answer a selected gen-call through one destination-owned recipe.
    ///
    /// # Errors
    ///
    /// Returns a reply-scope rejection, encoding refusal, or scheduler routing
    /// failure.
    pub fn reply<T: Encode>(&mut self, to: ReplyTo, value: T) -> Result<(), ProcessEffectError> {
        self.check_live()?;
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
                retire_contained(failure);
                return Err(effect);
            }
        };
        let dest = match target {
            dreamvm_messaging::runtime::ReplyTarget::Pid(pid) => Dest::Pid(pid),
            dreamvm_messaging::runtime::ReplyTarget::Alias(alias) => Dest::Alias(alias),
        };
        self.yield_send(Desire::Send { dest, msg })
    }

    fn prepare_encode_recipe<T: Encode>(
        &self,
        value: T,
    ) -> Result<EncodeRecipe, ProcessEffectError> {
        EncodeRecipe::try_from_owned_in(value, self.identity_domain()).map_err(|failure| {
            retire_contained(failure);
            ProcessEffectError::EncodingUnavailable
        })
    }

    fn prepare_process_request_recipe<T: Encode>(
        &self,
        value: T,
    ) -> Result<EncodeRecipe, dreamvm_nif::EncodeRejection> {
        match EncodeRecipe::try_from_owned_in(value, self.identity_domain()) {
            Ok(recipe) => Ok(recipe),
            Err(failure) => {
                let dreamvm_nif::EncodeFailure {
                    source,
                    owned_roles,
                    rejection,
                } = failure;
                retire_contained((source, owned_roles));
                Err(rejection)
            }
        }
    }

    fn yield_send(&mut self, desire: Desire) -> Result<(), ProcessEffectError> {
        match self.park(desire)? {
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

    fn arm_timer<T: Encode>(
        &mut self,
        dest: impl IntoDest,
        when: TimerDeadline,
        msg: T,
        wrapped: bool,
    ) -> Result<Ref, ProcessEffectError> {
        self.check_live()?;
        let dest = match dest.into_dest() {
            dest @ (Dest::Pid(_) | Dest::Name(_) | Dest::NameOnNode(..)) => dest,
            Dest::Alias(_) | Dest::Global(_) | Dest::Via(..) => {
                return Err(ProcessEffectError::UnroutableDestination);
            }
        };
        let msg = self.prepare_encode_recipe(msg)?;
        match self.park(Desire::ArmTimer {
            dest,
            when,
            msg,
            wrapped,
        })? {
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
        match self.park(Desire::AccessTimer {
            ref_: timer.clone(),
            cancel,
        })? {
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
        match self.park(Desire::Link { target })? {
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
        match self.park(Desire::Unlink { target })? {
            Resume::EffectDone => Ok(()),
            Resume::EffectRemoteUnsupported => Err(ProcessEffectError::RemoteUnsupported),
            other => unreachable!("unlink resumed with {other:?}"),
        }
    }

    /// Send one selected destination-owned exit reason.
    ///
    /// # Errors
    ///
    /// Returns an encoding refusal or `RemoteUnsupported` when remote exits
    /// cannot be routed.
    pub fn exit<T: Encode>(&mut self, target: Pid, reason: T) -> Result<(), ProcessEffectError> {
        self.check_live()?;
        let reason = self.prepare_encode_recipe(reason)?;
        match self.park(Desire::Exit { target, reason })? {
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
        self.check_live()?;
        let words = dreamvm_term::ref_counter_words(dreamvm_term::next_ref_counter());
        let reference = self
            .identity_domain()
            .mint_ref(words)
            .expect("fresh process monitor ref uses valid words");
        match self.park(Desire::Monitor {
            target,
            ref_: reference.clone(),
        })? {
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
        match self.park(Desire::Demonitor {
            ref_: monitor.as_ref().clone(),
        })? {
            Resume::Demonitored(active) => Ok(active),
            Resume::EffectRemoteUnsupported => Err(ProcessEffectError::RemoteUnsupported),
            other => unreachable!("demonitor resumed with {other:?}"),
        }
    }

    /// Call a typed service from this process.
    ///
    /// `global` and `via` resolve under this pid, mailbox and dictionary before
    /// the monitored request begins. Inputs may borrow local values and need
    /// not implement `Send`. Direct destinations also work without BEAM.
    /// The reply timeout begins after resolution; [`Timeout::infinity`] keeps
    /// the existing unbounded reply wait.
    ///
    /// # Errors
    ///
    /// Returns the canonical [`dreamvm_nif::EncodeRejection`] when the request
    /// encoder refuses its value, an unroutable destination, a server-down
    /// reason, timeout, unrepresentable finite timeout, resolver error,
    /// admission refusal, or reply decoding error.
    pub fn call<R: Request>(
        &mut self,
        dest: impl IntoDest,
        req: R,
        timeout: impl Into<Timeout>,
    ) -> Result<R::Reply, CallError> {
        self.check_live()?;
        let req = self
            .prepare_process_request_recipe(req)
            .map_err(CallError::EncodeRejected)?;
        let timeout = timeout.into();
        let server = match dest.into_dest() {
            Dest::Global(name) => {
                Dest::Pid(self.resolve_name_owned(erly_symbols::Atom::known("global"), name)?)
            }
            Dest::Via(module, name) => Dest::Pid(self.resolve_name_owned(module, name)?),
            server => server,
        };
        let deadline = match timeout.deadline_from_now() {
            Ok(deadline) => deadline,
            Err(error) => {
                retire_contained(req);
                return Err(error);
            }
        };
        let result = match self.park(Desire::Request {
            server,
            req,
            deadline,
        })? {
            Resume::ProcessRequest(result) => result?,
            other => unreachable!("selected process request resumed with {other:?}"),
        };
        self.decode_owned::<R::Reply>(result)
    }

    fn resolve_name_owned(&mut self, module: Atom, name: EncodeRecipe) -> Result<Pid, CallError> {
        let result = match self.park(Desire::ResolveName { module, name })? {
            Resume::ApplyResult(Ok(result)) => result,
            Resume::ApplyResult(Err(dreamvm_messaging::ProcessApplyError::Closed)) => {
                return Err(CallError::Closed);
            }
            Resume::ApplyResult(Err(dreamvm_messaging::ProcessApplyError::Unavailable)) => {
                return Err(CallError::Unavailable);
            }
            Resume::ApplyResult(Err(error)) => return Err(CallError::Resolve(error)),
            Resume::CallUnroutable => return Err(CallError::Unavailable),
            other => unreachable!("selected resolver resumed with {other:?}"),
        };
        self.decode_owned::<Pid>(result)
            .map_err(resolve_name_decode_error)
    }

    /// Scatter `req` to every server and gather all replies under one shared
    /// timeout, following the `gen_server:multi_call` shape.
    ///
    /// Each server gets its own gen_call wire-out ([`call`](Self::call)'s
    /// machinery); the scheduler accumulates replies across polls and
    /// demonitors each server as it answers. The returned outcomes follow
    /// `servers` in input order, including duplicates. A failure retains its
    /// exact server-down reason, timeout, routing, or reply-decoding error.
    /// Scatter one selected request recipe and decode each owned reply.
    pub fn multi_call<R: Request>(
        &mut self,
        servers: &[Pid],
        req: R,
        timeout: impl Into<Timeout>,
    ) -> Vec<MultiCallOutcome<R::Reply>> {
        if self.check_live().is_err() {
            unwind_cancelled();
        }
        let req = match self.prepare_process_request_recipe(req) {
            Ok(req) => req,
            Err(rejection) => {
                return servers
                    .iter()
                    .cloned()
                    .map(|destination| MultiCallOutcome {
                        destination,
                        result: Err(CallError::EncodeRejected(rejection.clone())),
                    })
                    .collect();
            }
        };
        let deadline = match timeout.into().deadline_from_now() {
            Ok(deadline) => deadline,
            Err(CallError::DeadlineOutOfRange) => {
                retire_contained(req);
                return servers
                    .iter()
                    .cloned()
                    .map(|destination| MultiCallOutcome {
                        destination,
                        result: Err(CallError::DeadlineOutOfRange),
                    })
                    .collect();
            }
            Err(error) => unreachable!("deadline creation only rejects clock range: {error}"),
        };
        match self.park_or_unwind(Desire::Requests {
            servers: servers.to_vec(),
            req,
            deadline,
        }) {
            Resume::ProcessRequests(outcomes) => outcomes
                .into_iter()
                .map(|(destination, result)| {
                    let result = result.and_then(|reply| self.decode_owned(reply));
                    MultiCallOutcome {
                        destination,
                        result,
                    }
                })
                .collect(),
            Resume::ProcessRequestsUnavailable => servers
                .iter()
                .cloned()
                .map(|destination| MultiCallOutcome {
                    destination,
                    result: Err(CallError::EncodingUnavailable),
                })
                .collect(),
            other => unreachable!("selected process fan-out resumed with {other:?}"),
        }
    }

    /// Subscribe to typed node-up and node-down deliveries.
    ///
    /// The returned connected-node snapshot is taken after the subscription is
    /// armed. A node that connects during the operation may therefore appear
    /// both in the snapshot and as [`Delivery::NodeUp`], but it is not missed.
    pub fn monitor_nodes(&mut self) -> Vec<NodeName> {
        match self.park_or_unwind(Desire::MonitorNodes) {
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
        match self.park(Desire::TrapSignal { signal })? {
            Resume::EffectDone => {
                self.kernel_mask = self.kernel_mask.with(KernelMask::SIGNALS);
                Ok(())
            }
            Resume::EffectSignalUnsupported => Err(ProcessEffectError::SignalUnsupported),
            other => unreachable!("trap_signal resumed with {other:?}"),
        }
    }

    /// Enter an exported BEAM function as this process.
    ///
    /// The call shares this pid, mailbox, dictionary and group leader. The
    /// fiber parks cooperatively while BEAM runs and resumes on its original
    /// scheduler thread with an independently owned result. An uncaught
    /// exception terminates this process; use [`Self::apply_caught`] to inspect
    /// it and continue. [`Self::eval`] remains a separate isolated operation.
    ///
    /// # Errors
    ///
    /// Uses ordinary code loading and the process error handler. Reports an
    /// unavailable runtime, argument or storage
    /// refusal, or a closed process. Admission errors preserve the caller.
    pub fn apply(
        &mut self,
        module: Atom,
        function: Atom,
        arguments: Vec<OwnedTerm>,
    ) -> ProcessApplyResult {
        self.apply_owned(
            ProcessApplyTarget::Mfa { module, function },
            arguments,
            false,
        )
    }

    /// Enter a BEAM function and return exceptions to this fiber.
    ///
    /// Exceptions preserve their exact class, reason and BEAM stacktrace.
    /// The original mailbox and dictionary survive return or exception.
    ///
    /// # Errors
    ///
    /// Returns a caught exception or the admission errors from [`Self::apply`].
    pub fn apply_caught(
        &mut self,
        module: Atom,
        function: Atom,
        arguments: Vec<OwnedTerm>,
    ) -> ProcessApplyResult {
        self.apply_owned(
            ProcessApplyTarget::Mfa { module, function },
            arguments,
            true,
        )
    }

    /// Invoke an owned BEAM fun under this process's original identity.
    ///
    /// External targets use ordinary loading and error handling. This parks
    /// the fiber and
    /// resumes on its original scheduler thread with the same process state.
    /// An uncaught exception terminates the process and destroys the original
    /// parked coroutine on that thread, as does process or VM shutdown.
    ///
    /// # Errors
    ///
    /// Reports the admission errors from [`Self::apply`]. Invalid funs and
    /// argument counts follow ordinary BEAM exception behavior.
    pub fn apply_fun(&mut self, fun: OwnedTerm, arguments: Vec<OwnedTerm>) -> ProcessApplyResult {
        self.apply_owned(ProcessApplyTarget::Fun(fun), arguments, false)
    }

    /// Invoke an owned BEAM fun and return exceptions to this fiber.
    ///
    /// The exception retains its exact class, reason and BEAM stacktrace.
    ///
    /// # Errors
    ///
    /// Returns a caught exception or the admission errors from [`Self::apply_fun`].
    pub fn apply_fun_caught(
        &mut self,
        fun: OwnedTerm,
        arguments: Vec<OwnedTerm>,
    ) -> ProcessApplyResult {
        self.apply_owned(ProcessApplyTarget::Fun(fun), arguments, true)
    }

    fn apply_owned(
        &mut self,
        target: ProcessApplyTarget,
        arguments: Vec<OwnedTerm>,
        caught: bool,
    ) -> ProcessApplyResult {
        self.apply_arguments(target, ProcessApplyArguments::Owned(arguments), caught)
    }

    fn apply_arguments(
        &mut self,
        target: ProcessApplyTarget,
        arguments: ProcessApplyArguments,
        caught: bool,
    ) -> ProcessApplyResult {
        match self
            .park(Desire::Apply {
                target,
                arguments,
                caught,
            })
            .unwrap_or_else(|Cancelled| {
                Resume::ApplyResult(Err(dreamvm_messaging::ProcessApplyError::Closed))
            }) {
            Resume::ApplyResult(result) => result,
            _ => unreachable!("fiber apply resumes with its original application terminal"),
        }
    }

    /// Selected counterpart of [`Self::eval`] using only destination-owned
    /// argument recipes and one canonical owned result.
    ///
    /// # Errors
    ///
    /// Returns invalid target names, an encoding refusal, unavailable runtime,
    /// timeout, raised exception, or result decoding error.
    pub fn eval<T: Decode, A: Encode>(
        &mut self,
        module: &str,
        function: &str,
        args: &[A],
        timeout: Duration,
    ) -> Result<T, EvalError> {
        self.check_live()?;
        let args = args
            .iter()
            .map(|arg| {
                self.prepare_encode_recipe(arg)
                    .map_err(|_| EvalError::EncodingUnavailable)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let outcome = self.eval_raw_owned(module, function, args, timeout)?;
        self.decode_owned(outcome)
            .map_err(call_decode_to_eval_error)
    }

    /// Selected counterpart of [`Self::eval_mfa`] using destination recipes.
    ///
    /// # Errors
    ///
    /// Returns an arity mismatch, encoding refusal, unavailable runtime,
    /// timeout, raised exception, or result decoding error.
    pub fn eval_mfa<T: Decode, A: Encode>(
        &mut self,
        target: &Mfa,
        args: &[A],
        timeout: Duration,
    ) -> Result<T, EvalError> {
        self.check_live()?;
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
        self.decode_owned(outcome)
            .map_err(call_decode_to_eval_error)
    }

    /// Selected open-term eval using canonical owners as recipe roles.
    ///
    /// # Errors
    ///
    /// Returns invalid target names, an encoding refusal, unavailable runtime,
    /// timeout, or raised exception.
    pub fn eval_terms(
        &mut self,
        module: &str,
        function: &str,
        args: Vec<OwnedTerm>,
        timeout: Duration,
    ) -> Result<OwnedTerm, EvalError> {
        self.check_live()?;
        let args = args
            .into_iter()
            .map(|arg| {
                self.prepare_encode_recipe(arg)
                    .map_err(|_| EvalError::EncodingUnavailable)
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.eval_raw_owned(module, function, args, timeout)
    }

    /// Selected open-term eval for a prevalidated MFA.
    ///
    /// # Errors
    ///
    /// Returns an arity mismatch, encoding refusal, unavailable runtime,
    /// timeout, or raised exception.
    pub fn eval_terms_mfa(
        &mut self,
        target: &Mfa,
        args: Vec<OwnedTerm>,
        timeout: Duration,
    ) -> Result<OwnedTerm, EvalError> {
        self.check_live()?;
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

    fn eval_raw_owned(
        &mut self,
        module: &str,
        function: &str,
        args: Vec<EncodeRecipe>,
        timeout: Duration,
    ) -> Result<OwnedTerm, EvalError> {
        let (module, function) = eval_mfa_atoms(module, function)?;
        self.eval_atoms_owned(module, function, args, timeout)
    }

    fn eval_atoms_owned(
        &mut self,
        module: Atom,
        function: Atom,
        args: Vec<EncodeRecipe>,
        timeout: Duration,
    ) -> Result<OwnedTerm, EvalError> {
        match self.park(Desire::Eval {
            module,
            function,
            args,
            deadline_ms: duration_to_relative_ms(timeout),
        })? {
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

    /// Selected pg subscription over a destination recipe and typed owned
    /// snapshot decode.
    ///
    /// # Errors
    ///
    /// Returns an unroutable subscription (including encoding refusal), server-
    /// down reason, timeout, or snapshot decoding error.
    pub fn pg_monitor(
        &mut self,
        scope: erly_symbols::Atom,
        group: impl Encode,
        timeout: impl Into<Timeout>,
    ) -> Result<(Ref, Vec<Pid>), CallError> {
        self.check_live()?;
        self.arm_pg_mask();
        let request = self
            .prepare_process_request_recipe((
                erly_symbols::Atom::known("subscribe"),
                (erly_symbols::Atom::known("group"), group),
            ))
            .map_err(CallError::EncodeRejected)?;
        let deadline = match timeout.into().deadline_from_now() {
            Ok(deadline) => deadline,
            Err(error) => {
                retire_contained(request);
                return Err(error);
            }
        };
        let reply = match self.park(Desire::Request {
            server: Dest::Name(scope),
            req: request,
            deadline,
        })? {
            Resume::ProcessRequest(result) => result?,
            other => unreachable!("selected PG request resumed with {other:?}"),
        };
        self.decode_owned(reply)
    }

    /// Arm the PG kernel-mask bit for this fiber (parks one slot). Private:
    /// [`pg_monitor`](Self::pg_monitor) is the only arming path today.
    fn arm_pg_mask(&mut self) {
        match self.park_or_unwind(Desire::ArmPgMask) {
            Resume::EffectDone => self.kernel_mask = self.kernel_mask.with(KernelMask::PG),
            other => unreachable!("arm_pg_mask resumed with {other:?}, expected EffectDone"),
        }
    }
}

fn resolve_name_decode_error(error: CallError) -> CallError {
    match error {
        CallError::Decode { source, .. }
            if source
                .as_portable_atom()
                .is_some_and(|atom| atom.as_str() == "undefined") =>
        {
            retire_contained(source);
            CallError::ServerDown(OwnedTerm::portable_atom(Atom::known("noproc")))
        }
        CallError::Decode { source, .. } => CallError::InvalidResolverResult(source),
        error => error,
    }
}

impl FiberImportHost for Fiber<'_> {
    fn invoke_import_fiber(
        &mut self,
        reg: &BeamImportRegistration,
        args: Vec<EncodeRecipe>,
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
                EvalError::Decode { source, error } => ImportError::Decode { source, error },
                EvalError::DecodeRejected { source, rejection } => {
                    ImportError::DecodeRejected { source, rejection }
                }
            })
    }
}

fn call_decode_to_eval_error(error: CallError) -> EvalError {
    match error {
        CallError::Decode { source, error } => EvalError::Decode { source, error },
        CallError::DecodeRejected { source, rejection } => {
            EvalError::DecodeRejected { source, rejection }
        }
        _ => unreachable!("owned result decoding returns only decode failures"),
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

impl dreamvm_nif::imports::PrepareProcessImportHost for Fiber<'_> {
    fn prepare_process_import<A: dreamvm_nif::imports::ProcessImportArguments>(
        &mut self,
        registration: &BeamImportRegistration,
        arguments: A,
    ) -> Result<dreamvm_nif::EncodeRecipeTransfer, ImportError> {
        use dreamvm_nif::imports::ProcessImportPreparationError as Failure;
        let failure = match dreamvm_nif::imports::prepare_process_import_arguments(
            arguments,
            Some(self.identity_domain()),
        ) {
            Ok(recipe) => return Ok(recipe),
            Err(Failure::Unavailable) => dreamvm_messaging::ProcessApplyError::Unavailable,
            Err(Failure::Arguments) => dreamvm_messaging::ProcessApplyError::Arguments,
            Err(Failure::Resources) => dreamvm_messaging::ProcessApplyError::Resources,
            Err(Failure::Incident(incident)) => {
                dreamvm_nif::imports::retire_process_import_value(incident);
                channel::record_desire(Desire::SystemLimit);
                self.yielder.suspend(());
                unreachable!("a selected original source terminal never resumes its coroutine")
            }
        };
        Err(dreamvm_messaging::process_import_failure(
            failure,
            registration,
        ))
    }
}

impl dreamvm_nif::imports::FiberProcessImportHost for Fiber<'_> {
    fn invoke_process_import(
        &mut self,
        registration: &BeamImportRegistration,
        arguments: dreamvm_nif::EncodeRecipeTransfer,
    ) -> Result<OwnedTerm, ImportError> {
        self.apply_arguments(
            ProcessApplyTarget::Mfa {
                module: Atom::known(registration.module),
                function: Atom::known(registration.function),
            },
            ProcessApplyArguments::Prepared {
                arity: registration.arity as usize,
                recipe: Box::new(arguments),
            },
            true,
        )
        .map_err(|failure| dreamvm_messaging::process_import_failure(failure, registration))
    }
}

#[cfg(test)]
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
        fn encode<'build>(
            &self,
            _context: &mut dreamvm_nif::EncodeContext<'build, '_>,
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
    fn resolver_decode_refusal_keeps_source_and_cause() {
        let source = OwnedTerm::portable_atom(Atom::known("resolver_value"));
        let error = resolve_name_decode_error(CallError::DecodeRejected {
            source,
            rejection: OwnedDecodeRejection::Storage,
        });
        let CallError::DecodeRejected {
            source,
            rejection: OwnedDecodeRejection::Storage,
        } = error
        else {
            panic!("storage refusal must not become noproc")
        };
        assert_eq!(
            source.as_portable_atom().map(Atom::as_str),
            Some("resolver_value")
        );
    }

    #[test]
    fn resolver_typed_pid_mismatch_retains_returned_source() {
        let source = OwnedTerm::portable_atom(Atom::known("not_a_pid"));
        let error = resolve_name_decode_error(CallError::Decode {
            source,
            error: dreamvm_nif::ConvError::wrong_type("pid", "atom"),
        });
        let CallError::InvalidResolverResult(source) = error else {
            panic!("typed non-pid registry result must retain its source")
        };
        assert_eq!(
            source.as_portable_atom().map(Atom::as_str),
            Some("not_a_pid")
        );
    }

    #[test]
    fn resolver_undefined_keeps_noproc_semantics() {
        let source = OwnedTerm::portable_atom(Atom::known("undefined"));
        let error = resolve_name_decode_error(CallError::Decode {
            source,
            error: dreamvm_nif::ConvError::wrong_type("pid", "atom"),
        });
        let CallError::ServerDown(reason) = error else {
            panic!("undefined registry target must remain noproc")
        };
        assert_eq!(reason.as_portable_atom().map(Atom::as_str), Some("noproc"));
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
                Err(CallError::EncodeRejected(
                    dreamvm_nif::EncodeRejection::Plan(
                        dreamvm_nif::__private::RegionSetTermBuildRejection::Capacity,
                    ),
                ))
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
    fn selected_pg_monitor_arms_before_publishing_the_process_request() {
        let domain = VmIdentityDomain::new();
        let scope = erly_symbols::Atom::known("pg");
        let expected_scope = scope.clone();
        let group = erly_symbols::Atom::known("workers");
        let mut future = FiberFuture::from_body(build("selected-pg-monitor"), move |fiber| {
            assert!(matches!(
                fiber.pg_monitor(scope, group, Timeout::infinity()),
                Err(CallError::Unavailable)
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
        let Some(Desire::Request {
            server,
            req,
            deadline,
        }) = desire
        else {
            panic!("PG setup must publish exactly one selected process request")
        };
        assert!(matches!(server, Dest::Name(name) if name == expected_scope));
        assert_eq!(deadline, None);
        let (roles, _plan) = req.into_parts();
        assert!(
            roles.is_empty(),
            "the atom-only PG request must not retain an owned role"
        );

        let (poll, desire) = poll_once(
            &mut future,
            Resume::ProcessRequest(Err(CallError::Unavailable)),
        );
        assert!(matches!(poll, Poll::Ready(TrapCompletion::Resume(_))));
        assert!(desire.is_none());
    }

    #[test]
    fn self_pid_resolves_synchronously_with_zero_yields_when_installed_in_channel() {
        let domain = VmIdentityDomain::new();
        let expected_pid = domain.mint_pid(1, 0).unwrap();
        let mut future = FiberFuture::from_body(build("self-pid-zero-yield"), {
            let expected = expected_pid.clone();
            move |fiber| {
                assert_eq!(fiber.self_pid(), expected);
                assert_eq!(fiber.self_pid(), expected);
                selected_normal_completion()
            }
        })
        .unwrap();
        future.identity_domain_setter()(domain.clone());

        let scope = dreamvm_messaging::ReplyScope::from_domain(domain);
        channel::install_scoped_with_pid(Resume::Start, scope, expected_pid);
        let mut cx = Context::from_waker(futures_util::task::noop_waker_ref());
        let poll = Pin::new(&mut future).poll(&mut cx);
        let desire = channel::take_down();
        assert!(matches!(poll, Poll::Ready(TrapCompletion::Resume(_))));
        assert!(
            desire.is_none(),
            "self_pid must not yield a Desire when installed"
        );
    }
}
