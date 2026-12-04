#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]
#[path = "support/substrate_conformance/mod.rs"]
mod substrate_conformance;

// The gen_server receive-timeout leg, exercised over the foreign
// [`StubSubstrate`]'s deterministic wheel.
//
// OTP's `gen_server` arms a timeout by returning an integer alongside a
// `noreply` / `reply` (or from `init`): the atom `timeout` reaches
// `handle_info` iff no other message arrives first (`receive ... after Time ->
// ... timeout`, gen_server.erl:2328-2334). A sans-io substrate has no `receive
// ... after`, so the core emulates the leg with the two substrate timer ops --
// arm a wrapped self-timer on return, cancel on the next delivered message,
// drop a stale fire by ref (gen_server.erl:2373-2388).
//
// These tests drive the same three core pieces a real drive loop threads --
// [`TimeoutTimer::intercept`] -> [`dispatch_event`] -> [`apply_outcome`] +
// [`TimeoutTimer::arm`] -- over the stub's op-log substrate, advancing its
// clock by hand so a fired timer is deterministic (no wall-clock sleep; slow
// tests = slow code). A fired timer arrives as an ordinary recorded `send` of
// `{timeout, Ref, $gen_timeout}`, which the test feeds back through `intercept`
// exactly as a mailbox would.

use dreamvm_core_actor::genserver::{
    ApplyResult, CallReply, CastReply, GenServer, InfoReply, TimeoutTimer, TimerVerdict,
    apply_outcome, dispatch_event, spawn_genserver,
};
use dreamvm_core_actor::substrate::{
    GenCallEnvelope, GenCallTag, NodeSubstrate, SpawnOptions, SpawnResponse, SubstrateEvent,
};
use erly_etf::Term;
use erly_symbols::{Atom, MonitorTarget, Pid, Ref};
use substrate_conformance::{StubSubstrate, StubSubstrateOp};

const TIMEOUT_MS: u64 = 100;

fn atom(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

// ---------------------------------------------------------------------------
// A probe gen_server whose callbacks arm timeouts and count `timeout` info
// deliveries, so a test can assert the leg end to end through state.
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Probe {
    /// How many times `handle_info` saw the atom `timeout`.
    timeouts: u32,
    /// How many non-timeout messages `handle_info` saw.
    other_infos: u32,
    /// How many casts `handle_cast` saw.
    casts: u32,
}

/// `handle_cast(arm)` / `handle_call(arm)` arm a `TIMEOUT_MS` receive-timeout;
/// `handle_info(timeout)` counts the fire. `init_timeout` is overridden per
/// test via [`ArmOnInit`].
struct Probed;

impl GenServer for Probed {
    type State = Probe;

    fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(Probe::default())
    }

    fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        match &envelope.request {
            Term::Atom(a) if a.as_str() == "arm" => CallReply::ReplyTimeout {
                reply_term: atom("armed"),
                state,
                after_ms: TIMEOUT_MS,
            },
            _ => CallReply::Reply {
                reply_term: atom("ok"),
                state,
            },
        }
    }

    fn handle_cast(mut state: Self::State, msg: Term) -> CastReply<Self::State> {
        state.casts += 1;
        match &msg {
            Term::Atom(a) if a.as_str() == "arm" => CastReply::ContinueTimeout {
                state,
                after_ms: TIMEOUT_MS,
            },
            _ => CastReply::Continue { state },
        }
    }

    fn handle_info(mut state: Self::State, msg: Term) -> InfoReply<Self::State> {
        match &msg {
            Term::Atom(a) if a.as_str() == "timeout" => {
                state.timeouts += 1;
                InfoReply::Continue { state }
            }
            _ => {
                state.other_infos += 1;
                InfoReply::Continue { state }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// A minimal drive harness: the three core pieces a real drive loop runs.
// ---------------------------------------------------------------------------

/// Drive one event through the receive-timeout-aware surface exactly as a
/// concrete drive loop does: arbitrate against the pending timeout, dispatch,
/// apply, and arm whatever the outcome requested. Returns the next state, or
/// `None` if the server stopped.
fn drive<G: GenServer>(
    stub: &mut StubSubstrate,
    timer: &mut TimeoutTimer,
    pid: &Pid,
    mut event: SubstrateEvent,
    state: G::State,
) -> Option<G::State> {
    if matches!(timer.intercept(stub, pid, &mut event), TimerVerdict::Stale) {
        return Some(state);
    }
    match apply_outcome(stub, dispatch_event::<G>(event, state)) {
        ApplyResult::Continue(next) => Some(next),
        ApplyResult::ContinueTimeout {
            state: next,
            after_ms,
        } => {
            timer.arm(stub, pid, after_ms).expect("arm test timer");
            Some(next)
        }
        ApplyResult::Hibernate(next) => Some(next),
        ApplyResult::Stop { .. } | ApplyResult::StopWithReply { .. } => None,
    }
}

/// Fire every due timer on the stub's wheel, then hand back the timer-fire
/// messages it delivered as ordinary sends since the last drain, each paired
/// with its rendered recipient. A fire is a `send` of a `{timeout, Ref, _}`
/// tuple (the wrapped `start_timer` shape); the server's own callbacks never
/// send such a tuple, so filtering by shape is unambiguous. The caller asserts
/// the recipient against the server it feeds the term to.
fn take_timer_fires(stub: &mut StubSubstrate, advance_ms: u64) -> Vec<(String, Term)> {
    let before = stub.ops().len();
    stub.advance_clock(advance_ms);
    stub.ops()
        .into_iter()
        .skip(before)
        .filter_map(|op| match op {
            StubSubstrateOp::Send { target, message } => Some((target, message)),
            _ => None,
        })
        .filter(|(_, m)| {
            matches!(m, Term::Tuple(e) if e.len() == 3
                && matches!(&e[0], Term::Atom(a) if a.as_str() == "timeout"))
        })
        .collect()
}

/// The rendered stub recipient for a local pid, so a recorded timer-fire
/// target can be compared against the server that should own the fire.
fn local_pid_target(pid: &Pid) -> String {
    format!("local_pid:{pid:?}")
}

/// Spawn a `Probed` on the stub and return its pid and initial state.
/// `Probed` overrides no `init_timeout`; the init-timeout case drives
/// `spawn_genserver` itself further down.
fn spawn_probed(stub: &mut StubSubstrate, name: &str) -> (Pid, Probe) {
    let mut captured = None;
    let pid = spawn_genserver::<Probed, StubSubstrate>(
        stub,
        Atom::known(name),
        Term::Nil,
        |_mailbox, state, pid, _init_timeout| captured = Some((pid, state)),
    )
    .expect("spawn");
    let (hosted_pid, state) = captured.expect("thread_fn ran");
    assert_eq!(hosted_pid, pid);
    (pid, state)
}

fn cast(msg: &str) -> SubstrateEvent {
    SubstrateEvent::Message(Term::Tuple(vec![atom("$gen_cast"), atom(msg)]))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// A `{noreply, State, Timeout}` return arms a timer that, if no message
/// arrives, delivers the atom `timeout` to `handle_info` -- OTP's core
/// receive-timeout leg (gen_server.erl:2328-2334).
#[test]
fn noreply_timeout_fires_and_delivers_timeout_to_handle_info() {
    let mut stub = StubSubstrate::new("host@stub");
    let (pid, state) = spawn_probed(&mut stub, "probe");
    let mut timer = TimeoutTimer::new();

    // handle_cast(arm) -> ContinueTimeout arms a TIMEOUT_MS timer.
    let state = drive::<Probed>(&mut stub, &mut timer, &pid, cast("arm"), state).unwrap();
    assert!(
        timer.is_armed(),
        "a {{noreply, State, Timeout}} return arms a timer"
    );
    assert_eq!(state.timeouts, 0, "the timeout has not fired yet");

    // Nothing else arrives; cross the deadline. The wheel delivers
    // {timeout, Ref, $gen_timeout} as an ordinary message to this server.
    let fires = take_timer_fires(&mut stub, TIMEOUT_MS);
    assert_eq!(fires.len(), 1, "exactly one timer fired at the deadline");
    assert_eq!(
        fires[0].0,
        local_pid_target(&pid),
        "the fire was addressed to this server"
    );

    // Feed the fire back through the drive surface: it is recognised as this
    // server's live timeout and delivered to handle_info as the atom `timeout`.
    let state = drive::<Probed>(
        &mut stub,
        &mut timer,
        &pid,
        SubstrateEvent::Message(fires[0].1.clone()),
        state,
    )
    .unwrap();
    assert_eq!(state.timeouts, 1, "handle_info saw the atom `timeout`");
    assert!(!timer.is_armed(), "a fired timeout leaves nothing pending");
}

/// A message arriving before the deadline cancels the pending timeout: OTP's
/// `receive` returns on the message and the `after` never fires
/// (gen_server.erl:2331, decode_msg `_ -> cancel_timer`). On the substrate the
/// arriving message cancels the wheel timer, so it never delivers.
#[test]
fn message_arrival_cancels_pending_timeout() {
    let mut stub = StubSubstrate::new("host@stub");
    let (pid, state) = spawn_probed(&mut stub, "probe");
    let mut timer = TimeoutTimer::new();

    let state = drive::<Probed>(&mut stub, &mut timer, &pid, cast("arm"), state).unwrap();
    assert!(timer.is_armed());

    // A plain cast arrives before the deadline -> intercept cancels the timer.
    let state = drive::<Probed>(&mut stub, &mut timer, &pid, cast("poke"), state).unwrap();
    assert!(
        !timer.is_armed(),
        "an arriving message cancels the pending timeout"
    );
    assert_eq!(state.casts, 2, "both casts reached handle_cast");

    // Crossing the old deadline now delivers nothing.
    let fires = take_timer_fires(&mut stub, TIMEOUT_MS * 2);
    assert!(fires.is_empty(), "a cancelled timeout never fires");
    assert_eq!(state.timeouts, 0, "handle_info never saw a `timeout`");
}

/// `{reply, Reply, State, Timeout}` sends the reply *and* arms the timeout
/// (gen_server.erl:139). This test checks both effects: the recorded reply to
/// the caller, the armed timer, and the fire landing in `handle_info`.
#[test]
fn reply_timeout_sends_the_reply_and_arms_the_timer() {
    let mut stub = StubSubstrate::new("host@stub");
    let (pid, state) = spawn_probed(&mut stub, "probe");
    let mut timer = TimeoutTimer::new();

    let caller = Pid::new(Atom::known("caller@stub"), 9, 0, 1);
    let call = SubstrateEvent::GenCall {
        envelope: GenCallEnvelope {
            from_pid: caller.clone(),
            tag: GenCallTag::Mref(Ref::new(Atom::known("caller@stub"), 1, &[7, 0, 0]).unwrap()),
            request: atom("arm"),
        },
    };
    let state = drive::<Probed>(&mut stub, &mut timer, &pid, call, state).unwrap();

    // The reply was sent immediately...
    let replied = stub.ops().into_iter().any(|op| {
        matches!(op, StubSubstrateOp::GenCallReply { to, reply }
            if to == caller && reply == atom("armed"))
    });
    assert!(
        replied,
        "{{reply, Reply, State, Timeout}} sends the reply now"
    );
    // ...and the timeout is armed.
    assert!(timer.is_armed(), "and arms the receive-timeout");

    let fires = take_timer_fires(&mut stub, TIMEOUT_MS);
    assert_eq!(fires.len(), 1);
    assert_eq!(
        fires[0].0,
        local_pid_target(&pid),
        "the fire was addressed to this server"
    );
    let state = drive::<Probed>(
        &mut stub,
        &mut timer,
        &pid,
        SubstrateEvent::Message(fires[0].1.clone()),
        state,
    )
    .unwrap();
    assert_eq!(state.timeouts, 1);
}

/// `Timeout == 0` with an empty mailbox takes the timeout at once: OTP's `after
/// 0` fires immediately when nothing is queued (gen_server.erl:2331). On the
/// stub, arming a 0 ms timer and advancing the clock zero ticks fires it.
#[test]
fn timeout_zero_fires_immediately_when_mailbox_empty() {
    let mut stub = StubSubstrate::new("host@stub");
    let (pid, _state) = spawn_probed(&mut stub, "probe");
    let mut timer = TimeoutTimer::new();

    // Arm a 0 ms timeout directly (the leg a `{noreply, State, 0}` return takes).
    timer.arm(&mut stub, &pid, 0).expect("arm test timer");
    assert!(timer.is_armed());

    // The mailbox is empty; the 0 ms deadline is already reached.
    let fires = take_timer_fires(&mut stub, 0);
    assert_eq!(
        fires.len(),
        1,
        "a 0 ms timeout fires immediately when nothing is queued"
    );
    assert_eq!(
        fires[0].0,
        local_pid_target(&pid),
        "the fire was addressed to this server"
    );
}

/// `Timeout == 0` yields to a queued message: OTP's `receive` clause matches the
/// waiting message before the `after 0` clause, so the timeout is skipped. On
/// the substrate the queued message's `intercept` cancels the 0 ms timer before
/// the wheel is advanced.
#[test]
fn timeout_zero_yields_to_a_queued_message() {
    let mut stub = StubSubstrate::new("host@stub");
    let (pid, state) = spawn_probed(&mut stub, "probe");
    let mut timer = TimeoutTimer::new();

    timer.arm(&mut stub, &pid, 0).expect("arm test timer");

    // A queued message is processed first -- it cancels the 0 ms timeout.
    let state = drive::<Probed>(&mut stub, &mut timer, &pid, cast("poke"), state).unwrap();
    assert!(
        !timer.is_armed(),
        "the queued message cancelled the 0 ms timeout"
    );

    let fires = take_timer_fires(&mut stub, 1);
    assert!(
        fires.is_empty(),
        "the timeout is skipped when a message was queued"
    );
    assert_eq!(state.timeouts, 0);
}

/// A stale timer fire -- one whose timeout was already superseded, so its ref no
/// longer matches the pending timer -- is dropped, matching OTP's `{timeout,
/// _Stale, Tag} -> loop(...)` no-op (gen_server.erl:2382-2384). This is the race
/// the substrate model must absorb: a real timer can fire and enqueue its
/// message in the window before the superseding message cancels it.
#[test]
fn stale_timer_fire_is_dropped() {
    let mut stub = StubSubstrate::new("host@stub");
    let (pid, state) = spawn_probed(&mut stub, "probe");
    let mut timer = TimeoutTimer::new();

    // Arm timeout #1, then let it fire (capture its {timeout, Ref1, _}) -- but
    // do NOT yet deliver the fire. Re-arm a fresh timeout #2 by delivering a
    // cast(arm); the pending ref is now Ref2.
    timer
        .arm(&mut stub, &pid, TIMEOUT_MS)
        .expect("arm test timer");
    let stale = take_timer_fires(&mut stub, TIMEOUT_MS);
    assert_eq!(stale.len(), 1, "timeout #1 fired");
    assert_eq!(
        stale[0].0,
        local_pid_target(&pid),
        "the stale fire was addressed to this server"
    );

    let state = drive::<Probed>(&mut stub, &mut timer, &pid, cast("arm"), state).unwrap();
    assert!(
        timer.is_armed(),
        "timeout #2 is now pending (a different ref)"
    );

    // Now deliver the STALE fire from timeout #1. Its ref != the pending ref, so
    // it is dropped -- handle_info must NOT see a spurious `timeout`.
    let state = drive::<Probed>(
        &mut stub,
        &mut timer,
        &pid,
        SubstrateEvent::Message(stale[0].1.clone()),
        state,
    )
    .unwrap();
    assert_eq!(
        state.timeouts, 0,
        "a stale timer fire is dropped, not delivered"
    );
    assert!(timer.is_armed(), "and timeout #2 stays pending");
}

/// A sys message does NOT disarm a pending receive-timeout: OTP threads the
/// `Timer` through `sys:handle_system_msg` unchanged and resumes the loop with
/// it (gen_server.erl:2374-2375, `system_continue`). This fixture pins the
/// observable half of that contract: the armed timeout survives the sys call
/// and still fires at its original deadline.
#[test]
fn sys_message_leaves_the_timeout_armed() {
    let mut stub = StubSubstrate::new("host@stub");
    let (pid, state) = spawn_probed(&mut stub, "probe");
    let mut timer = TimeoutTimer::new();

    let state = drive::<Probed>(&mut stub, &mut timer, &pid, cast("arm"), state).unwrap();
    assert!(timer.is_armed());

    // Sample just before the deadline: nothing has fired, and the clock now
    // sits one tick short of the original deadline, so a cancel-and-rearm on
    // a later event cannot masquerade as preservation.
    let early = take_timer_fires(&mut stub, TIMEOUT_MS - 1);
    assert!(early.is_empty(), "no timer fires before the deadline");

    // A sys get_state arrives at that pre-deadline clock value. The default
    // handle_sys ignores it; crucially the timeout survives.
    use dreamvm_core_actor::substrate::{SpawnMfa, SpawnOpts, SpawnRequest};
    let spawn = SubstrateEvent::SpawnRequest {
        request: Box::new(SpawnRequest {
            from: pid.clone(),
            ref_: stub.local_ref(),
            group_leader: pid.clone(),
            mfa: SpawnMfa {
                module: Atom::known("mod"),
                function: Atom::known("fun"),
                arity: 0,
            },
            args: Term::Nil,
            opts: SpawnOpts::default(),
            trace_token: None,
        }),
    };
    let state = drive::<Probed>(&mut stub, &mut timer, &pid, spawn, state).unwrap();
    assert!(
        timer.is_armed(),
        "an ignored transport event preserves the timeout"
    );
    let sys = SubstrateEvent::SysCall {
        from_pid: Pid::new(Atom::known("caller@stub"), 9, 0, 1),
        tag: GenCallTag::Mref(Ref::new(Atom::known("caller@stub"), 1, &[3, 0, 0]).unwrap()),
        message: dreamvm_core_actor::substrate::SystemMessage::GetState,
    };
    let _state = drive::<Probed>(&mut stub, &mut timer, &pid, sys, state).unwrap();
    assert!(
        timer.is_armed(),
        "a sys message must not disarm a pending receive-timeout"
    );

    // Crossing the ORIGINAL deadline fires exactly once. Had the sys leg
    // cancelled and rearmed at the same manual clock value, the fresh timer
    // would sit a full TIMEOUT_MS away and miss this one-tick advance.
    let fires = take_timer_fires(&mut stub, 1);
    assert_eq!(
        fires.len(),
        1,
        "the surviving timeout kept its original deadline"
    );
    assert_eq!(
        fires[0].0,
        local_pid_target(&pid),
        "the surviving fire was addressed to this server"
    );
}

/// `init` returning `{ok, State, Timeout}` (here via [`GenServer::init_timeout`])
/// surfaces the timeout to the startup closure; the drive loop arms it on
/// entry, and the fire lands in `handle_info`.
#[test]
fn init_timeout_surfaces_to_the_drive_loop() {
    struct ArmOnInit;
    impl GenServer for ArmOnInit {
        type State = Probe;
        fn init(_args: Term) -> Result<Self::State, Term> {
            Ok(Probe::default())
        }
        fn init_timeout(_state: &Self::State) -> dreamvm_core_actor::genserver::Timeout {
            dreamvm_core_actor::genserver::Timeout::After {
                after_ms: TIMEOUT_MS,
            }
        }
        fn handle_call(state: Self::State, _e: GenCallEnvelope) -> CallReply<Self::State> {
            CallReply::Reply {
                reply_term: atom("ok"),
                state,
            }
        }
        fn handle_cast(state: Self::State, _m: Term) -> CastReply<Self::State> {
            CastReply::Continue { state }
        }
        fn handle_info(mut state: Self::State, msg: Term) -> InfoReply<Self::State> {
            if matches!(&msg, Term::Atom(a) if a.as_str() == "timeout") {
                state.timeouts += 1;
            }
            InfoReply::Continue { state }
        }
    }

    let mut stub = StubSubstrate::new("host@stub");
    let mut captured = None;
    let pid = spawn_genserver::<ArmOnInit, StubSubstrate>(
        &mut stub,
        Atom::known("armed_init"),
        Term::Nil,
        |_mailbox, state, pid, init_timeout| captured = Some((pid, state, init_timeout)),
    )
    .expect("spawn");
    let (_pid, state, init_timeout) = captured.unwrap();
    let dreamvm_core_actor::genserver::Timeout::After { after_ms } = init_timeout else {
        panic!("spawn_genserver must surface an After init timeout");
    };
    assert_eq!(
        after_ms, TIMEOUT_MS,
        "spawn_genserver surfaces the init timeout"
    );

    // Arm it, exactly as a drive loop does on entry, from the captured timeout.
    let mut timer = TimeoutTimer::new();
    timer
        .arm(&mut stub, &pid, after_ms)
        .expect("arm test timer");

    let fires = take_timer_fires(&mut stub, TIMEOUT_MS);
    assert_eq!(fires.len(), 1);
    assert_eq!(
        fires[0].0,
        local_pid_target(&pid),
        "the fire was addressed to this server"
    );
    let state = drive::<ArmOnInit>(
        &mut stub,
        &mut timer,
        &pid,
        SubstrateEvent::Message(fires[0].1.clone()),
        state,
    )
    .unwrap();
    assert_eq!(state.timeouts, 1, "the init timeout fired into handle_info");
}

/// A gen_server that returns a timeout on a substrate with **no timer engine**
/// fails LOUD at the arm rather than silently dropping the requested timeout
/// (the timer-contract's `TimerError::Unsupported` case). This test supplies a
/// local substrate with the trait's default timer ops.
#[test]
fn arm_on_timerless_substrate_returns_error() {
    // A substrate that hosts no wheel: it inherits the trait's start_timer /
    // cancel_timer `Unsupported` defaults. Only the owner pid is needed, minted
    // from a stub; every other op is unreachable on the arm path.
    struct NoWheel;
    impl NodeSubstrate for NoWheel {
        type Mailbox = ();
        type Error = substrate_conformance::StubError;
        fn local_pid(&mut self) -> Pid {
            unimplemented!()
        }
        fn local_ref(&mut self) -> Ref {
            Ref::new(Atom::known("host@stub"), 1, &[1, 0, 0]).unwrap()
        }
        fn spawn_local(&mut self, _o: SpawnOptions) -> Result<(Pid, ()), Self::Error> {
            unimplemented!()
        }
        fn spawn_local_named(
            &mut self,
            _n: Atom,
            _o: SpawnOptions,
        ) -> Result<(Pid, ()), Self::Error> {
            unimplemented!()
        }
        fn terminate_local(&mut self, _p: &Pid) {}
        fn send(
            &mut self,
            _t: dreamvm_core_actor::substrate::SendTarget,
            _m: Term,
        ) -> Result<(), Self::Error> {
            unimplemented!()
        }
        fn monitor(&mut self, _f: Pid, _t: MonitorTarget) -> Result<Ref, Self::Error> {
            unimplemented!()
        }
        fn demonitor(&mut self, _f: Pid, _r: Ref) -> Result<(), Self::Error> {
            unimplemented!()
        }
        fn link(
            &mut self,
            _f: Pid,
            _t: dreamvm_core_actor::substrate::LinkTarget,
        ) -> Result<(), Self::Error> {
            unimplemented!()
        }
        fn unlink(
            &mut self,
            _f: Pid,
            _t: dreamvm_core_actor::substrate::LinkTarget,
        ) -> Result<(), Self::Error> {
            unimplemented!()
        }
        fn exit(&mut self, _t: Pid, _r: Term) -> Result<(), Self::Error> {
            unimplemented!()
        }
        fn register(&mut self, _n: Atom, _p: Pid) -> Result<(), Self::Error> {
            unimplemented!()
        }
        fn unregister(&mut self, _n: Atom) -> Result<(), Self::Error> {
            unimplemented!()
        }
        fn whereis(&self, _n: &Atom) -> Option<Pid> {
            unimplemented!()
        }
        fn is_process_alive(&self, _p: &Pid) -> bool {
            unimplemented!()
        }
        fn is_local_pid(&self, _p: &Pid) -> bool {
            unimplemented!()
        }
        fn reply_gen_call(&mut self, _e: &GenCallEnvelope, _r: Term) -> Result<(), Self::Error> {
            unimplemented!()
        }
        fn reply_spawn_request(
            &mut self,
            _rr: &Ref,
            _req: &Pid,
            _resp: SpawnResponse,
        ) -> Result<(), Self::Error> {
            unimplemented!()
        }
        fn request_apply(
            &mut self,
            _d: Pid,
            _tok: u64,
            _m: Atom,
            _f: Atom,
            _a: Vec<Term>,
        ) -> Result<(), Self::Error> {
            unimplemented!()
        }
        // start_timer / cancel_timer: inherit the Unsupported default.
    }

    let owner = Pid::new(Atom::known("host@stub"), 1, 0, 1);
    let mut timer = TimeoutTimer::new();
    assert!(matches!(
        timer.arm(&mut NoWheel, &owner, TIMEOUT_MS),
        Err(dreamvm_core_actor::substrate::TimerError::Unsupported)
    ));
    assert!(!timer.is_armed());

    let mut stub = StubSubstrate::new("host@stub");
    timer
        .arm(&mut stub, &owner, TIMEOUT_MS)
        .expect("initial arm");
    assert!(matches!(
        timer.arm(&mut NoWheel, &owner, TIMEOUT_MS),
        Err(dreamvm_core_actor::substrate::TimerError::Unsupported)
    ));
    assert!(
        timer.is_armed(),
        "failed replacement preserves the prior timeout"
    );
}

#[test]
fn foreign_timer_message_reaches_handle_info() {
    let mut stub = StubSubstrate::new("host@stub");
    let (pid, state) = spawn_probed(&mut stub, "probe");
    let mut timer = TimeoutTimer::new();
    let state = drive::<Probed>(&mut stub, &mut timer, &pid, cast("arm"), state).unwrap();
    let other_ref = stub.local_ref();
    let foreign = Term::Tuple(vec![
        Term::Atom(Atom::known("timeout")),
        Term::Reference(other_ref),
        Term::Atom(Atom::known("$gen_timeout")),
    ]);
    let state = drive::<Probed>(
        &mut stub,
        &mut timer,
        &pid,
        SubstrateEvent::Message(foreign),
        state,
    )
    .unwrap();
    assert_eq!(state.other_infos, 1);
    assert!(!timer.is_armed());
}
