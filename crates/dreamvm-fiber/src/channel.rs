//! The ambient per-poll fiber channel (the resume protocol's transport).
//!
//! The poller, which holds `&mut Process`, installs this thread-local channel
//! around each fiber poll. A suspending method reads its completion payload,
//! records its next request, and yields. The future never touches the process;
//! after a pending poll, the scheduler applies the request to process state.
//!
//! Plain `thread_local` + `RefCell`: fibers poll at slot cadence, so there
//! is no perf case for raw pointers here, and the slot is empty except
//! inside a fiber poll on the owning scheduler thread.

use std::cell::RefCell;

use dreamvm_messaging::{ReplyScope, Sig};
use dreamvm_nif::ExceptionClass;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_nif::SelectedEncodeRecipe;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTerm;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{OffHeapTerm, Term};
use dreamvm_term::{Pid, Ref};
use erly_symbols::{Atom, NodeName};

/// One scheduler-side result from a fiber multi-call.
///
/// This is the internal hand-off between the scheduler and [`Fiber`](crate::Fiber).
/// Application code receives [`MultiCallOutcome`](crate::MultiCallOutcome)
/// instead.
#[doc(hidden)]
#[derive(Debug)]
pub enum MultiCallCompletion {
    /// Scheduler-private placeholder for one pre-reserved result slot.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    Pending,
    /// The server returned this detached reply value.
    Reply(
        #[cfg(not(feature = "term-heap-kernel-migration"))] OffHeapTerm,
        #[cfg(feature = "term-heap-kernel-migration")] OwnedTerm,
    ),
    /// The server could not be monitored or exited with this exact reason.
    ServerDown(
        #[cfg(not(feature = "term-heap-kernel-migration"))] OffHeapTerm,
        #[cfg(feature = "term-heap-kernel-migration")] OwnedTerm,
    ),
    /// The shared deadline elapsed before this server answered.
    Timeout,
    /// The runtime cannot route this destination.
    Unroutable,
}

impl MultiCallCompletion {
    /// Compile-time proof that retained multi-call payloads are detached.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn assert_gc_field_contract(&self) {
        match self {
            Self::Reply(reply) | Self::ServerDown(reply) => {
                let _: &OffHeapTerm = reply;
            }
            Self::Timeout | Self::Unroutable => {}
        }
    }
}

/// The result the scheduler provides when resuming a parked fiber operation.
#[derive(Debug)]
pub enum Resume {
    /// First poll: no verb is parked; the body (or its next segment) just runs.
    Start,
    /// The exact child startup transaction committed Ready and released this
    /// fiber's cold startup park.
    StartupReleased,
    /// A mailbox await resolved: the message the scheduler's slot-entry
    /// `take_matching` removed from the inbox, already detached (the fiber
    /// tier spawns with `message_queue_data = off_heap`).
    Message(
        #[cfg(not(feature = "term-heap-kernel-migration"))] Term,
        #[cfg(feature = "term-heap-kernel-migration")] OwnedTerm,
    ),
    /// A deadline-bearing await expired with no match.
    TimedOut,
    /// A timer (`sleep`) fired.
    TimerFired,
    /// A non-value VM effect (`send`) completed: the fiber resumes and
    /// continues (the effect-surface counterpart of `Message`, carrying no
    /// payload). The effect took place scheduler-side while the fiber was
    /// parked.
    EffectDone,
    /// A destination needed BEAM resolution, but this runtime has no BEAM
    /// engine or the resolver did not return a pid.
    EffectUnroutable,
    /// A lifecycle target did not exist when the effect was applied.
    EffectNoProcess,
    /// The runtime cannot route this lifecycle effect to a remote process.
    EffectRemoteUnsupported,
    /// This runtime has no OS-signal delivery service.
    EffectSignalUnsupported,
    /// A demonitor completed; `true` means the monitor was active.
    Demonitored(bool),
    /// A timer was armed, carrying the reference the owning scheduler's wheel
    /// minted for it.
    TimerArmed(Ref),
    /// A timer read or cancel completed with its remaining milliseconds.
    TimerAccess(Option<u64>),
    /// Node monitoring was armed, with the subscribe-then-snapshot view.
    NodeSnapshot(Vec<NodeName>),
    /// A crash-isolated BEAM eval returned normally.
    EvalReturn(
        #[cfg(not(feature = "term-heap-kernel-migration"))] Term,
        #[cfg(feature = "term-heap-kernel-migration")] OwnedTerm,
    ),
    /// A crash-isolated BEAM eval raised, preserving its exception parts.
    EvalRaised {
        /// Whether the runner raised an `error`, `exit`, or `throw`.
        class: ExceptionClass,
        /// The unmodified exception reason.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        reason: Term,
        /// Exact canonical owned exception reason.
        #[cfg(feature = "term-heap-kernel-migration")]
        reason: OwnedTerm,
        /// The captured stacktrace, or `[]` when none was available.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        stacktrace: Term,
        /// Exact canonical owned stacktrace.
        #[cfg(feature = "term-heap-kernel-migration")]
        stacktrace: OwnedTerm,
    },
    /// The eval deadline elapsed and the transient runner was cancelled.
    EvalTimedOut,
    /// This runtime has no BEAM engine in which to run the requested MFA.
    EvalUnavailable,
    /// A `self_pid` query resolved: the fiber's own pid, which the poller knows
    /// (it polls by pid). Cached on the `Fiber` after the first query.
    SelfPid(Pid),
    /// A `call` failed before a reply arrived: the server was not monitorable
    /// (`noproc`) or died mid-call (a `DOWN` reason). The verb maps this to
    /// `CallError`.
    CallFailed(
        #[cfg(not(feature = "term-heap-kernel-migration"))] Term,
        #[cfg(feature = "term-heap-kernel-migration")] OwnedTerm,
    ),
    /// The runtime does not provide the routing mechanism required by the call
    /// destination (for example, a remote name in a native-only process kernel).
    CallUnroutable,
    /// A `multi_call` scatter/gather finished with one result per input server,
    /// in input order.
    MultiCallDone {
        /// The server and its complete scheduler-side result. Duplicate input
        /// pids retain distinct entries.
        outcomes: Vec<(Pid, MultiCallCompletion)>,
    },
}

impl Resume {
    /// Visit every raw term retained by a pending scheduler-to-fiber resume.
    ///
    /// This is an exhaustive ownership tripwire, not a claim that an arbitrary
    /// `Resume` is detached. The public enum accepts ordinary [`Term`] values,
    /// so an owner that retains one across process collection must either walk
    /// these slots or prove that no such owner is resident. The multi-call
    /// payload uses [`OffHeapTerm`] and is classified without traversal.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn visit_term_roots_mut(&mut self, mut visit: impl FnMut(&mut Term)) {
        match self {
            Self::Message(term) | Self::EvalReturn(term) | Self::CallFailed(term) => visit(term),
            Self::EvalRaised {
                class: _class,
                reason,
                stacktrace,
            } => {
                visit(reason);
                visit(stacktrace);
            }
            Self::MultiCallDone { outcomes } => {
                for (_pid, completion) in outcomes {
                    completion.assert_gc_field_contract();
                }
            }
            Self::Start
            | Self::StartupReleased
            | Self::TimedOut
            | Self::TimerFired
            | Self::EffectDone
            | Self::EffectUnroutable
            | Self::EffectNoProcess
            | Self::EffectRemoteUnsupported
            | Self::EffectSignalUnsupported
            | Self::Demonitored(_)
            | Self::TimerArmed(_)
            | Self::TimerAccess(_)
            | Self::NodeSnapshot(_)
            | Self::EvalTimedOut
            | Self::EvalUnavailable
            | Self::SelfPid(_)
            | Self::CallUnroutable => {}
        }
    }
}

/// When an armed timer should fire.
///
/// The two arms are OTP's `{abs, false}` (the default) and `{abs, true}` options
/// to `erlang:start_timer/4` and `erlang:send_after/4`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimerDeadline {
    /// Fire `ms` milliseconds after the scheduler applies the arm request.
    After(u64),
    /// Fire at this absolute point on the VM monotonic millisecond clock, the
    /// clock `erlang:monotonic_time(millisecond)` reports. A deadline already
    /// past fires at the next expiry sweep.
    At(u64),
}

/// What a suspending method asks the poller to arm before parking. The poller
/// applies it while holding `&mut Process`.
///
/// The two mailbox forms have intentionally different behavior:
///
/// - [`MailboxAny`](Self::MailboxAny): the plain `receive Msg -> Msg end`,
///   taking the head of the queue regardless of shape. `Inbox::try_receive`
///   provides this head-of-queue FIFO behavior.
/// - [`MailboxRefs`](Self::MailboxRefs): `recv_refs`, the gen_call reply
///   await, taking the first message carrying one of `refs` at the fixed OTP
///   reply position. This uses `MailboxAwait::take_matching`; the fiber
///   boundary unwraps its `{ok, Msg}` result.
#[derive(Debug)]
pub enum Desire {
    /// Park the scheduler-owned fiber behind its exact child startup terminal.
    ///
    /// Unlike a timer or mailbox wait, this cold construction-only park is
    /// released only by the generation-qualified child transaction. The
    /// coroutine-drop resume deliberately carries no payload back into a
    /// second fiber verb.
    #[doc(hidden)]
    StartupTerminal,
    /// Yield one source-free selected decode slice. The exact session remains
    /// on the coroutine stack and no resident process state is touched.
    #[cfg(feature = "term-heap-kernel-migration")]
    DecodeYield,
    /// Park on the mailbox until any message arrives (head of queue).
    MailboxAny {
        /// Relative timeout in monotonic milliseconds, or `None` for an
        /// `infinity` `recv`. `Some(ms)` is a `recv_timeout` resolving to
        /// [`Resume::TimedOut`].
        deadline_ms: Option<u64>,
    },
    /// Park until a message carrying one of `refs` at the fixed reply position
    /// arrives (`recv_refs`, the gen_call reply await). `deadline_ms` is a
    /// relative timeout resolving to [`Resume::TimedOut`].
    MailboxRefs {
        /// The watched refs, by equality at the fixed OTP reply positions.
        refs: Vec<Ref>,
        /// Relative timeout in monotonic milliseconds, or `None` for `infinity`.
        deadline_ms: Option<u64>,
    },
    /// Park until the timer fires (`sleep`).
    SleepMs(u64),
    /// `self_pid`: ask the poller (which knows the pid it polls by) for this
    /// fiber's own pid. Resolves to [`Resume::SelfPid`] on the next poll.
    SelfPid,
    /// `pg_monitor` setup: arm the process's PG kernel-mask bit so subsequent
    /// `{Ref, join|leave, Group, Pids}` deltas classify as
    /// `Delivery::PgJoin`/`PgLeave`. Resolves to
    /// [`Resume::EffectDone`]; the `{subscribe, ..}` gen_call rides a separate
    /// [`GenCall`](Self::GenCall) after it (so deltas from subscription onward
    /// are already recognised).
    ArmPgMask,
    /// Subscribe this process to node-up and node-down deliveries and return
    /// the connected-node snapshot observed after subscription.
    MonitorNodes,
    /// Subscribe this process to typed deliveries for one OS signal.
    TrapSignal {
        /// The signal to route to this process.
        signal: Sig,
    },
    /// Run an MFA in a crash-isolated transient BEAM process.
    Eval {
        /// Target module.
        module: Atom,
        /// Target function.
        function: Atom,
        /// Detached arguments retained across the suspension.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        args: Vec<OffHeapTerm>,
        /// Destination-owned argument recipes retained across the suspension.
        #[cfg(feature = "term-heap-kernel-migration")]
        args: Vec<SelectedEncodeRecipe>,
        /// Relative deadline in monotonic milliseconds.
        deadline_ms: u64,
    },
    /// `send`: hand a fire-and-forget message out. The poller routes `dest` (a
    /// pid, process alias, local registered-name atom, or `{Name, Node}` term)
    /// through the resident owner's normal routing and delivers `msg` under its
    /// `&mut Scheduler`, then resumes with [`Resume::EffectDone`]. Both terms
    /// are already encoded by the verb.
    Send {
        /// The destination: a pid, process alias, registered-name atom, or
        /// `{Name, Node}` term.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        dest: Term,
        /// Canonical selected destination.
        #[cfg(feature = "term-heap-kernel-migration")]
        dest: dreamvm_messaging::Dest,
        /// The already-encoded message term.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        msg: Term,
        /// Destination-owned message recipe.
        #[cfg(feature = "term-heap-kernel-migration")]
        msg: SelectedEncodeRecipe,
    },
    /// Resolve `module:whereis_name(name)` inside BEAM, then send `msg` to the
    /// returned pid. The scheduler parks the fiber until the callback runner
    /// exits and resumes it with [`Resume::EffectDone`] or
    /// [`Resume::EffectUnroutable`].
    ResolveSend {
        /// `global` or the module from a `{via, Module, Name}` destination.
        module: Atom,
        /// The owned name passed to `whereis_name/1`.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        name: OffHeapTerm,
        /// Destination-owned resolver-name recipe.
        #[cfg(feature = "term-heap-kernel-migration")]
        name: SelectedEncodeRecipe,
        /// The already-encoded message retained while the callback runs.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        msg: OffHeapTerm,
        /// Destination-owned message recipe.
        #[cfg(feature = "term-heap-kernel-migration")]
        msg: SelectedEncodeRecipe,
    },
    /// Establish a bidirectional link to a pid.
    Link {
        /// The peer pid.
        target: Pid,
    },
    /// Remove a link to a pid. This is idempotent when the link or peer
    /// no longer exists.
    Unlink {
        /// The peer pid.
        target: Pid,
    },
    /// Send a direct `exit/2` signal to a pid.
    Exit {
        /// The process receiving the signal.
        target: Pid,
        /// The already-encoded exit reason.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        reason: Term,
        /// Destination-owned exit-reason recipe.
        #[cfg(feature = "term-heap-kernel-migration")]
        reason: SelectedEncodeRecipe,
    },
    /// Establish a process monitor under an already-minted ref.
    Monitor {
        /// The target pid.
        target: Pid,
        /// The monitor ref minted by the fiber.
        ref_: Ref,
    },
    /// Remove a process monitor.
    Demonitor {
        /// The monitor ref to remove.
        ref_: Ref,
    },
    /// Arm a one-shot timer.
    ///
    /// The owning scheduler's [`TimerWheel`](dreamvm_timer::TimerWheel) mints
    /// the reference and returns it as [`Resume::TimerArmed`]. The fiber cannot
    /// mint it itself: OTP stamps the arming scheduler's one-based thread id
    /// into the reference's second id word, and only the wheel knows which
    /// scheduler it belongs to. A reference minted without that stamp reads back
    /// as "no arming home", so a `cancel_timer` or `read_timer` issued from BEAM
    /// code on a sibling scheduler would look in the wrong wheel and report the
    /// timer already gone.
    ArmTimer {
        /// Local pid or registered-name destination.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        dest: Term,
        /// Canonical selected timer destination.
        #[cfg(feature = "term-heap-kernel-migration")]
        dest: dreamvm_messaging::Dest,
        /// When the timer should fire.
        when: TimerDeadline,
        /// Already-encoded message.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        msg: Term,
        /// Destination-owned timer payload recipe.
        #[cfg(feature = "term-heap-kernel-migration")]
        msg: SelectedEncodeRecipe,
        /// Whether to deliver `{timeout, Ref, Msg}` instead of bare `Msg`.
        wrapped: bool,
    },
    /// Read or cancel a one-shot timer.
    AccessTimer {
        /// Timer identity to inspect.
        ref_: Ref,
        /// `true` cancels; `false` only reads.
        cancel: bool,
    },
    /// `call`: the gen_call client wire-out + reply await, resolved
    /// scheduler-side. The poller mints a monitor ref, monitors `server`, sends
    /// the `{'$gen_call', {self, Mref}, req}` envelope with OTP's plain-ref From,
    /// and parks the fiber
    /// on the reply/`DOWN` ref. Resolves to [`Resume::Message`] (the bare
    /// reply), [`Resume::CallFailed`] (the server died / is not monitorable), or
    /// [`Resume::TimedOut`].
    GenCall {
        /// The server: a pid, registered-name atom, or local `{Name, Node}` term.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        server: Term,
        /// Canonical selected server destination.
        #[cfg(feature = "term-heap-kernel-migration")]
        server: dreamvm_messaging::Dest,
        /// The already-encoded request term (the `Req` of the envelope).
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        req: Term,
        /// Destination-owned request recipe.
        #[cfg(feature = "term-heap-kernel-migration")]
        req: SelectedEncodeRecipe,
        /// Relative reply timeout in monotonic ms, or `None` for `infinity`.
        deadline_ms: Option<u64>,
    },
    /// Resolve `module:whereis_name(name)` inside BEAM, then start the ordinary
    /// monitored gen_call against the returned pid.
    ResolveGenCall {
        /// `global` or the module from a `{via, Module, Name}` destination.
        module: Atom,
        /// The owned name passed to `whereis_name/1`.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        name: OffHeapTerm,
        /// Destination-owned resolver-name recipe.
        #[cfg(feature = "term-heap-kernel-migration")]
        name: SelectedEncodeRecipe,
        /// The already-encoded request retained while the callback runs.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        req: OffHeapTerm,
        /// Destination-owned request recipe retained through resolution.
        #[cfg(feature = "term-heap-kernel-migration")]
        req: SelectedEncodeRecipe,
        /// Relative reply timeout. It begins after destination resolution,
        /// matching the existing fiber call contract.
        deadline_ms: Option<u64>,
    },
    /// `multi_call`: scatter the same `req` to every server (each its own
    /// gen_call wire-out) and gather all replies scheduler-side under one shared
    /// `deadline_ms`. Resolves to [`Resume::MultiCallDone`]. The gather rides the
    /// same selective mailbox machinery as `GenCall`, over the whole ref set.
    MultiCall {
        /// The servers: pid terms or registered-name atom terms.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        servers: Vec<Term>,
        /// Canonical selected server destinations.
        #[cfg(feature = "term-heap-kernel-migration")]
        servers: Vec<dreamvm_messaging::Dest>,
        /// The already-encoded request term, sent to every server.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        req: Term,
        /// Destination-owned request recipe shared by the scheduler transaction.
        #[cfg(feature = "term-heap-kernel-migration")]
        req: SelectedEncodeRecipe,
        /// Shared relative deadline in monotonic ms, or `None` for `infinity`.
        deadline_ms: Option<u64>,
    },
}

thread_local! {
    /// The per-poll slot. `None` outside a fiber poll; `Some` only between
    /// the poller's install and clear on the owning scheduler thread.
    static FIBER_CHANNEL: RefCell<Option<ChannelState>> = const { RefCell::new(None) };
}

#[derive(Debug)]
struct ChannelState {
    resume: Option<Resume>,
    desire: Option<Desire>,
    reply_scope: Option<ReplyScope>,
}

/// Poller side: install the channel with the resume payload for this poll.
///
/// Call immediately before polling a fiber-carrying trap, on the owning
/// scheduler thread.
///
/// # Panics
///
/// Panics if a channel is already installed. Nested fiber polls cannot happen
/// by construction: one scheduler thread polls one trap at a time.
pub fn install(resume: Resume) {
    install_inner(resume, None);
}

/// Poller side: install a production fiber channel bound to one VM.
#[doc(hidden)]
pub fn install_scoped(resume: Resume, reply_scope: ReplyScope) {
    install_inner(resume, Some(reply_scope));
}

fn install_inner(resume: Resume, reply_scope: Option<ReplyScope>) {
    FIBER_CHANNEL.with(|c| {
        let mut slot = c.borrow_mut();
        assert!(
            slot.is_none(),
            "fiber channel already installed: nested fiber polls are impossible \
             by construction (one scheduler thread, one trap poll at a time)"
        );
        *slot = Some(ChannelState {
            resume: Some(resume),
            desire: None,
            reply_scope,
        });
    });
}

/// Whether the current thread is polling a DREAM fiber.
///
/// Coroutine destruction resumes suspended stacks once without a scheduler
/// poll. Construction-only cleanup fences use this probe to return through
/// that terminal resume without attempting another fiber verb.
#[doc(hidden)]
#[must_use]
pub fn is_installed() -> bool {
    FIBER_CHANNEL.with(|c| c.borrow().is_some())
}

/// Verb side: clone the VM identity installed for this poll.
#[doc(hidden)]
pub fn reply_scope() -> Option<ReplyScope> {
    FIBER_CHANNEL.with(|c| {
        c.borrow()
            .as_ref()
            .and_then(|state| state.reply_scope.clone())
    })
}

/// Poller side: tear the channel down after the poll, returning the park
/// desire the verb wrote (if the poll returned `Pending`). Always call in a
/// matched pair with [`install`], including on the panic path (the caller
/// wraps the poll in `catch_unwind` and clears in both arms).
pub fn take_down() -> Option<Desire> {
    FIBER_CHANNEL.with(|c| c.borrow_mut().take().and_then(|s| s.desire))
}

/// Verb side: take this resume's completion payload.
///
/// Called inside the poll, on the coroutine stack. Public so the `Fiber`
/// handle and the crate integration tests share one surface.
///
/// # Panics
///
/// Panics outside an installed channel, or if the resume payload was already
/// taken this poll. A suspend verb running outside a fiber poll is a wiring
/// bug, never user error.
pub fn take_resume() -> Resume {
    FIBER_CHANNEL.with(|c| {
        c.borrow_mut()
            .as_mut()
            .expect("fiber verb ran outside an installed fiber channel")
            .resume
            .take()
            .expect("resume payload already taken this poll")
    })
}

/// Verb side: record the park desire for the poller to apply, then the verb
/// yields.
///
/// # Panics
///
/// Panics outside an installed channel (a wiring bug), or if a desire was
/// already recorded this poll. One park per poll by construction.
pub fn record_desire(desire: Desire) {
    FIBER_CHANNEL.with(|c| {
        let mut slot = c.borrow_mut();
        let state = slot
            .as_mut()
            .expect("fiber verb ran outside an installed fiber channel");
        assert!(
            state.desire.is_none(),
            "a park desire was already recorded this poll (one park per poll)"
        );
        state.desire = Some(desire);
    });
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;

    #[test]
    fn install_take_resume_record_desire_round_trip() {
        install(Resume::Start);
        assert!(matches!(take_resume(), Resume::Start));
        record_desire(Desire::SleepMs(5));
        let desire = take_down();
        assert!(matches!(desire, Some(Desire::SleepMs(5))));
        // The slot is empty again: a fresh install succeeds.
        install(Resume::TimerFired);
        assert!(matches!(take_resume(), Resume::TimerFired));
        assert!(take_down().is_none(), "no desire recorded => None");
    }

    #[test]
    fn a_completed_poll_leaves_no_desire() {
        install(Resume::Message(Term::int(1)));
        let _ = take_resume();
        // The body completed without parking: no desire.
        assert!(take_down().is_none());
    }

    #[test]
    #[should_panic(expected = "already installed")]
    fn nested_install_is_a_loud_bug() {
        install(Resume::Start);
        install(Resume::Start);
    }
}
