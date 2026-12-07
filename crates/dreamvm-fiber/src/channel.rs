//! Ambient per-step fiber channel between a stackful [`Fiber`](crate::Fiber) body
//! and its scheduler-pinned host driver.

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_nif::imports::ImportArgPack;

use crate::handle::{FiberApplyError, FiberCallError, FiberDest, FiberSendError, ReplyTo};

/// Maximum number of checked fiber operations (parked verbs and timer calls)
/// permitted while no channel is installed during a teardown unwind if user
/// code catches cancellation in a loop.
pub const MAX_TEARDOWN_VERBS: usize = 32;

/// Request recorded by a suspending [`Fiber`](crate::Fiber) method before
/// yielding to the scheduler driver.
pub enum FiberDesire {
    /// Wait for the next mailbox message, optionally bounded by `deadline`.
    Recv {
        /// Monotonic wall-clock deadline, or `None` for an unbounded wait.
        deadline: Option<Instant>,
    },
    /// Non-blocking mailbox poll returning `FiberResume::MaybeMessage`.
    TryRecv,
    /// Cooperative timer park for `delay_ms` milliseconds on the shard's timer wheel
    /// (`0` yields once without arming a timer).
    Sleep {
        /// Relative sleep duration in milliseconds (`0` yields once).
        delay_ms: u64,
    },
    /// Fire-and-forget message send.
    Send {
        /// Target process or local registered name.
        dest: FiberDest,
        /// Detached encoded message payload.
        payload: Box<DetachedTermSlab>,
    },
    /// Fire-and-forget OTP `{'$gen_cast', Msg}` send.
    Cast {
        /// Target process or local registered name.
        dest: FiberDest,
        /// Detached encoded cast payload.
        payload: Box<DetachedTermSlab>,
    },
    /// Reply to a received `$gen_call` envelope.
    Reply {
        /// Caller routing tag from [`Delivery::Call`](crate::Delivery::Call).
        to: ReplyTo,
        /// Detached encoded reply payload.
        payload: Box<DetachedTermSlab>,
    },
    /// Synchronous-style cooperative OTP `$gen_call` request.
    Call {
        /// Target server process or local registered name.
        dest: FiberDest,
        /// Detached encoded request payload.
        req: Box<DetachedTermSlab>,
        /// Monotonic deadline covering encoding, resolution, send, and reply wait (`None` = infinity).
        deadline: Option<Instant>,
    },
    /// Synchronous-style cooperative OTP `$gen_call` request with a relative timer-wheel timeout
    /// (`None` = infinity), compatible with virtual-clock sandboxes.
    CallRelative {
        /// Target server process or local registered name.
        dest: FiberDest,
        /// Detached encoded request payload.
        req: Box<DetachedTermSlab>,
        /// Relative timeout in milliseconds on the shard's timer wheel (`None` = infinity).
        timeout_ms: Option<u64>,
    },
    /// Reads, or with `value` replaces, any compound key in this fiber's process dictionary
    /// using BEAM exact equality (`=:=`).
    PdictExact {
        /// Detached encoded key term.
        key: Box<DetachedTermSlab>,
        /// Optional replacement value (`None` performs `get/1`; `Some` performs `put/2`).
        value: Option<Box<DetachedTermSlab>>,
    },
    /// Bidirectional process link.
    Link {
        /// The process to link.
        target: erly_symbols::Pid,
    },
    /// Remove a bidirectional process link.
    Unlink {
        /// The linked process.
        target: erly_symbols::Pid,
    },
    /// Establish a unidirectional process monitor.
    Monitor {
        /// The process to monitor.
        target: erly_symbols::Pid,
    },
    /// Remove a process monitor.
    Demonitor {
        /// The monitor `Fiber::monitor` returned.
        monitor: crate::effects::ProcessMonitor,
    },
    /// Send a direct exit signal to `dest`.
    Exit {
        /// Target process.
        target: erly_symbols::Pid,
        /// Exit reason.
        reason: Box<DetachedTermSlab>,
    },
    /// Terminate this fiber itself with an arbitrary encoded exit reason term.
    ExitSelf {
        /// Exact detached exit reason term.
        reason: Box<DetachedTermSlab>,
    },
    /// Enable or disable `trap_exit` on this fiber's own process.
    TrapExit {
        /// Whether linked and non-`kill` direct exit signals arrive as `Delivery::Exit` messages.
        enabled: bool,
    },
    /// Register a local process name for this fiber's own PID.
    Register {
        /// Local process name.
        name: String,
    },
    /// Execute a `.beam` `M:F(Args)` on this fiber's **own** PID (`ParkedNativeActivation`).
    ApplyBeam {
        /// Target module name.
        module: String,
        /// Target function name.
        function: String,
        /// Packed argument bundle.
        args: ImportArgPack,
        /// Whether BEAM exceptions return as `Err(FiberApplyError::Caught)` rather than exiting.
        catch_exceptions: bool,
    },
    /// Execute a `.beam` `M:F(Args)` on a crash-isolated runner actor with `timeout`.
    EvalIsolated {
        /// Target module name.
        module: String,
        /// Target function name.
        function: String,
        /// Packed argument bundle.
        args: ImportArgPack,
        /// Bounded execution timeout.
        timeout: Duration,
    },
}

impl std::fmt::Debug for FiberDesire {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Recv { deadline } => f.debug_struct("Recv").field("deadline", deadline).finish(),
            Self::TryRecv => f.write_str("TryRecv"),
            Self::Sleep { delay_ms } => {
                f.debug_struct("Sleep").field("delay_ms", delay_ms).finish()
            }
            Self::Send { dest, .. } => f.debug_struct("Send").field("dest", dest).finish(),
            Self::Cast { dest, .. } => f.debug_struct("Cast").field("dest", dest).finish(),
            Self::Reply { to, .. } => f.debug_struct("Reply").field("to", to).finish(),
            Self::Call { dest, deadline, .. } => f
                .debug_struct("Call")
                .field("dest", dest)
                .field("deadline", deadline)
                .finish(),
            Self::CallRelative {
                dest, timeout_ms, ..
            } => f
                .debug_struct("CallRelative")
                .field("dest", dest)
                .field("timeout_ms", timeout_ms)
                .finish(),
            Self::PdictExact { value, .. } => f
                .debug_struct("PdictExact")
                .field("is_put", &value.is_some())
                .finish(),
            Self::Link { target } => f.debug_struct("Link").field("target", target).finish(),
            Self::Unlink { target } => f.debug_struct("Unlink").field("target", target).finish(),
            Self::Monitor { target } => f.debug_struct("Monitor").field("target", target).finish(),
            Self::Demonitor { monitor } => f
                .debug_struct("Demonitor")
                .field("monitor", monitor)
                .finish(),
            Self::Exit { target, .. } => f
                .debug_struct("Exit")
                .field("target", target)
                .finish_non_exhaustive(),
            Self::ExitSelf { .. } => f.debug_struct("ExitSelf").finish_non_exhaustive(),
            Self::TrapExit { enabled } => f
                .debug_struct("TrapExit")
                .field("enabled", enabled)
                .finish(),
            Self::Register { name } => f.debug_struct("Register").field("name", name).finish(),
            Self::ApplyBeam {
                module,
                function,
                args,
                catch_exceptions,
            } => f
                .debug_struct("ApplyBeam")
                .field("module", module)
                .field("function", function)
                .field("arity", &args.len())
                .field("catch_exceptions", catch_exceptions)
                .finish(),
            Self::EvalIsolated {
                module,
                function,
                args,
                timeout,
            } => f
                .debug_struct("EvalIsolated")
                .field("module", module)
                .field("function", function)
                .field("arity", &args.len())
                .field("timeout", timeout)
                .finish(),
        }
    }
}

/// Completion payload supplied by the scheduler driver when resuming a parked fiber.
pub enum FiberResume {
    /// Initial coroutine entry before any verb has parked.
    Start,
    /// Mailbox message popped from the actor's inbox.
    Message(Box<DetachedTermSlab>),
    /// Result of a non-blocking `TryRecv` check.
    MaybeMessage(Option<Box<DetachedTermSlab>>),
    /// Finite `recv_timeout` deadline elapsed with no message.
    TimedOut,
    /// `sleep` deadline elapsed.
    Slept,
    /// Completion of `Send`, `Cast`, or `Reply`.
    SendResult(Result<(), FiberSendError>),
    /// Completion of `Link`, `Unlink`, `Demonitor`, or `Exit`.
    EffectResult(Result<(), crate::effects::ProcessEffectError>),
    /// Completion of a cooperative `$gen_call`.
    CallResult(Result<Box<DetachedTermSlab>, FiberCallError>),
    /// Completion of `Monitor`.
    Monitored(Result<crate::effects::ProcessMonitor, crate::effects::ProcessEffectError>),
    /// Completion of a unit effect (`TrapExit`).
    EffectDone,
    /// Completion of `Register`.
    Registered(Result<(), String>),
    /// Completion of `ApplyBeam` or `EvalIsolated`.
    ApplyResult(Result<Box<DetachedTermSlab>, FiberApplyError>),
    /// Previous value returned by `PdictExact` (`None` when the key was absent).
    PdictValue(Option<Box<DetachedTermSlab>>),
}

impl std::fmt::Debug for FiberResume {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Start => f.write_str("Start"),
            Self::Message(_) => f.write_str("Message(..)"),
            Self::MaybeMessage(Some(_)) => f.write_str("MaybeMessage(Some(..))"),
            Self::MaybeMessage(None) => f.write_str("MaybeMessage(None)"),
            Self::TimedOut => f.write_str("TimedOut"),
            Self::Slept => f.write_str("Slept"),
            Self::SendResult(r) => f.debug_tuple("SendResult").field(r).finish(),
            Self::EffectResult(r) => f.debug_tuple("EffectResult").field(r).finish(),
            Self::CallResult(Ok(_)) => f.write_str("CallResult(Ok(..))"),
            Self::CallResult(Err(e)) => {
                f.debug_tuple("CallResult").field(&Err::<(), _>(e)).finish()
            }
            Self::Monitored(r) => f.debug_tuple("Monitored").field(r).finish(),
            Self::EffectDone => f.write_str("EffectDone"),
            Self::Registered(r) => f.debug_tuple("Registered").field(r).finish(),
            Self::ApplyResult(Ok(_)) => f.write_str("ApplyResult(Ok(..))"),
            Self::ApplyResult(Err(e)) => f
                .debug_tuple("ApplyResult")
                .field(&Err::<(), _>(e))
                .finish(),
            Self::PdictValue(Some(_)) => f.write_str("PdictValue(Some(..))"),
            Self::PdictValue(None) => f.write_str("PdictValue(None)"),
        }
    }
}

struct ChannelState {
    resume: Option<FiberResume>,
    desire: Option<FiberDesire>,
}

thread_local! {
    static FIBER_CHANNEL: RefCell<Option<ChannelState>> = const { RefCell::new(None) };
    static TEARDOWN_VERB_COUNT: Cell<usize> = const { Cell::new(0) };
}

/// Install the per-step channel with `resume` on the owning scheduler thread.
///
/// # Panics
///
/// Panics if a fiber channel is already installed on the current thread.
pub fn install(resume: FiberResume) {
    FIBER_CHANNEL.with(|c| {
        let mut slot = c.borrow_mut();
        assert!(
            slot.is_none(),
            "fiber channel already installed on current scheduler thread"
        );
        *slot = Some(ChannelState {
            resume: Some(resume),
            desire: None,
        });
    });
}

/// Tear down the channel after one coroutine step, returning any recorded [`FiberDesire`].
#[must_use]
pub fn take_down() -> Option<FiberDesire> {
    FIBER_CHANNEL.with(|c| c.borrow_mut().take().and_then(|s| s.desire))
}

/// Returns `true` when the current thread is inside an active fiber step.
#[must_use]
pub fn is_installed() -> bool {
    FIBER_CHANNEL.with(|c| c.borrow().is_some())
}

/// Take the current step's [`FiberResume`] payload from inside the coroutine.
///
/// # Panics
///
/// Panics if called outside an installed channel or more than once per step.
pub fn take_resume() -> FiberResume {
    FIBER_CHANNEL.with(|c| {
        c.borrow_mut()
            .as_mut()
            .expect("take_resume called outside an installed fiber channel")
            .resume
            .take()
            .expect("fiber resume payload already taken")
    })
}

/// Record the [`FiberDesire`] for the current step before suspending the coroutine.
///
/// # Panics
///
/// Panics if called outside an installed channel or if a desire was already recorded.
pub fn record_desire(desire: FiberDesire) {
    FIBER_CHANNEL.with(|c| {
        let mut borrow = c.borrow_mut();
        let state = borrow
            .as_mut()
            .expect("record_desire called outside an installed fiber channel");
        assert!(
            state.desire.is_none(),
            "fiber recorded more than one desire in a single step"
        );
        state.desire = Some(desire);
    });
}

pub(crate) struct TeardownGuard {
    saved_channel: Option<ChannelState>,
    saved_verbs: usize,
}

impl Drop for TeardownGuard {
    fn drop(&mut self) {
        TEARDOWN_VERB_COUNT.with(|count| count.set(self.saved_verbs));
        FIBER_CHANNEL.with(|c| {
            *c.borrow_mut() = self.saved_channel.take();
        });
    }
}

pub(crate) fn enter_teardown() -> TeardownGuard {
    let saved_channel = FIBER_CHANNEL.with(|c| c.borrow_mut().take());
    let saved_verbs = TEARDOWN_VERB_COUNT.with(|count| count.replace(0));
    TeardownGuard {
        saved_channel,
        saved_verbs,
    }
}

pub(crate) fn step_teardown_verbs() -> bool {
    TEARDOWN_VERB_COUNT.with(|count| {
        let next = count.get().saturating_add(1);
        count.set(next);
        next > MAX_TEARDOWN_VERBS
    })
}
