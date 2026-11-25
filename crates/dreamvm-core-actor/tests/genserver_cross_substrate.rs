#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]
#[path = "support/substrate_conformance/mod.rs"]
mod substrate_conformance;

// The gen_server callback model runs on a FOREIGN substrate (ADR 0034).
//
// This is the real payoff of the seam: the same `dispatch_event` +
// `apply_outcome` surface that `run_drive_loop` drives over a concrete
// `erly-node-blocking` `Node` runs unchanged over the spike's in-memory
// `StubSubstrate` -- the DREAM shape in miniature. No `Node`, no real I/O; the
// stub records the reply op the gen_server callback produced, and the test
// asserts it landed.

use dreamvm_core_actor::genserver::{
    ApplyResult, CallReply, CastReply, GenServer, GenServerError, InfoReply, apply_outcome,
    dispatch_event, spawn_genserver,
};
use dreamvm_core_actor::substrate::{GenCallEnvelope, GenCallTag, NodeSubstrate, SubstrateEvent};
use erly_etf::Term;
use erly_symbols::{Atom, Pid, Ref};
use substrate_conformance::{StubSubstrate, StubSubstrateOp};

fn caller_pid() -> Pid {
    Pid::new(Atom::known("caller@stub"), 9, 0, 1)
}

fn tag_ref() -> Ref {
    Ref::new(Atom::known("caller@stub"), 1, &[42, 0, 0]).expect("valid ref")
}

/// A minimal counting gen_server: `handle_call({add, N})` adds `N`, replies the
/// running total, and continues. `{get}` replies the total. Casts of `reset`
/// zero the state.
struct Counter;

impl GenServer for Counter {
    type State = i64;

    fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(0)
    }

    fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        let next = match &envelope.request {
            Term::Tuple(els) if els.len() == 2 => match (&els[0], &els[1]) {
                (Term::Atom(a), Term::SmallInteger(n)) if a.as_str() == "add" => {
                    state + i64::from(*n)
                }
                _ => state,
            },
            _ => state,
        };
        CallReply::Reply {
            reply_term: Term::SmallInteger(next as u8),
            state: next,
        }
    }

    fn handle_cast(state: Self::State, msg: Term) -> CastReply<Self::State> {
        let next = match &msg {
            Term::Atom(a) if a.as_str() == "reset" => 0,
            _ => state,
        };
        CastReply::Continue { state: next }
    }

    fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

#[test]
fn exit_trapping_is_explicit_opt_in() {
    struct Trapping;

    impl GenServer for Trapping {
        type State = ();

        fn init(_args: Term) -> Result<Self::State, Term> {
            Ok(())
        }

        fn trap_exit() -> bool {
            true
        }

        fn handle_call(state: Self::State, _envelope: GenCallEnvelope) -> CallReply<Self::State> {
            CallReply::Reply {
                reply_term: Term::Nil,
                state,
            }
        }

        fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
            CastReply::Continue { state }
        }

        fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
            InfoReply::Continue { state }
        }
    }

    assert!(
        !Counter::trap_exit(),
        "the default must match OTP's non-trapping gen_server process"
    );
    assert!(Trapping::trap_exit(), "callbacks can opt in explicitly");
}

/// Build a `'$gen_call'` envelope carrying `request`, tagged so the stub can
/// record the reply target.
fn gen_call(request: Term) -> SubstrateEvent {
    SubstrateEvent::GenCall {
        envelope: GenCallEnvelope {
            from_pid: caller_pid(),
            tag: GenCallTag::Mref(tag_ref()),
            request,
        },
    }
}

/// Drive one event through the generic surface, returning the next state.
fn step<S: NodeSubstrate>(substrate: &mut S, event: SubstrateEvent, state: i64) -> i64 {
    let outcome = dispatch_event::<Counter>(event, state);
    match apply_outcome(substrate, outcome) {
        ApplyResult::Continue(next) => next,
        // Counter never returns a timeout; unreachable here. This helper drives
        // no TimeoutTimer, so just thread the state through.
        ApplyResult::ContinueTimeout { state, .. } => state,
        ApplyResult::Hibernate(state) => state,
        ApplyResult::Stop { state, .. } => state,
        // Counter::handle_call never returns CallReply::Stop, so this is
        // unreachable in practice. Return the state to stay exhaustive.
        ApplyResult::StopWithReply { state, .. } => state,
    }
}

/// The whole point: the gen_server callback model (`spawn_genserver` ->
/// `dispatch_event` + `apply_outcome`) runs over the foreign `StubSubstrate`,
/// and the reply the callback produced is recorded by the stub.
#[test]
fn counter_runs_on_foreign_stub_substrate() {
    let mut stub = StubSubstrate::new("host@stub");

    // Run the OTP-faithful spawn+init sequence on the foreign substrate (no
    // Node, no I/O). thread_fn hands back the post-init state and the hosted
    // pid; here the test drives the loop itself afterwards.
    let mut captured: Option<(i64, Pid)> = None;
    let pid = spawn_genserver::<Counter, StubSubstrate>(
        &mut stub,
        Atom::known("counter"),
        Term::Nil,
        |_mailbox, state, pid, _init_timeout| captured = Some((state, pid)),
    )
    .expect("spawn");
    let (mut state, hosted_pid) = captured.expect("thread_fn ran with the initial state");
    assert_eq!(hosted_pid, pid);
    assert!(stub.is_live(&pid), "the hosted process is in the table");

    // Feed driver events through the generic dispatch + apply path.
    state = step(&mut stub, gen_call(add(5)), state);
    state = step(&mut stub, gen_call(add(3)), state);
    // A cast (reset) -- delivered as a {'$gen_cast', reset} Message.
    state = step(&mut stub, cast(Term::Atom(Atom::known("reset"))), state);
    state = step(&mut stub, gen_call(add(7)), state);

    assert_eq!(state, 7, "state threads through the foreign substrate run");

    // The stub recorded each reply_gen_call the callback model emitted.
    let replies: Vec<Term> = stub
        .ops()
        .into_iter()
        .filter_map(|op| match op {
            StubSubstrateOp::GenCallReply { to, reply } if to == caller_pid() => Some(reply),
            _ => None,
        })
        .collect();

    assert_eq!(
        replies,
        vec![
            Term::SmallInteger(5u8),
            Term::SmallInteger(8u8),
            Term::SmallInteger(7u8),
        ],
        "the foreign substrate received the running totals the callback replied"
    );

    // terminate_local is callable on the foreign substrate and frees the slot.
    stub.terminate_local(&pid);
    assert!(
        !stub.is_live(&pid),
        "terminate_local removes the hosted process from the foreign table"
    );
}

/// `spawn_genserver` runs the OTP-faithful init-failure teardown over a foreign
/// substrate too: on `G::init` -> `Err`, it calls
/// `NodeSubstrate::terminate_local`, which frees the stub's process slot. This
/// proves the restored teardown is substrate-neutral, not Node-specific.
#[test]
fn failing_init_frees_slot_on_foreign_substrate() {
    struct Doomed;
    impl GenServer for Doomed {
        type State = ();
        fn init(_args: Term) -> Result<Self::State, Term> {
            Err(Term::Atom(Atom::known("no_config")))
        }
        fn handle_call(state: Self::State, _e: GenCallEnvelope) -> CallReply<Self::State> {
            CallReply::Reply {
                reply_term: Term::Nil,
                state,
            }
        }
        fn handle_cast(state: Self::State, _m: Term) -> CastReply<Self::State> {
            CastReply::Continue { state }
        }
        fn handle_info(state: Self::State, _m: Term) -> InfoReply<Self::State> {
            InfoReply::Continue { state }
        }
    }

    let mut stub = StubSubstrate::new("host@stub");
    let baseline = stub.live_count();

    let result = spawn_genserver::<Doomed, StubSubstrate>(
        &mut stub,
        Atom::known("doomed"),
        Term::Nil,
        |_mailbox, _state, _pid, _init_timeout| panic!("thread_fn must not run when init fails"),
    );

    assert!(
        matches!(&result, Err(GenServerError::InitFailed { reason }) if *reason == Term::Atom(Atom::known("no_config"))),
        "init failure surfaces as InitFailed; got {result:?}"
    );
    assert_eq!(
        stub.live_count(),
        baseline,
        "spawn_genserver freed the foreign substrate's process slot on init failure"
    );
    assert_eq!(
        stub.whereis(&Atom::known("doomed")),
        None,
        "spawn_genserver left the name unregistered on the foreign substrate"
    );
}

/// `apply_outcome` must NOT send the gen_call reply for `Outcome::StopWithReply`.
///
/// OTP's gen_server guarantees terminate runs first; the reply fires after in
/// the `after` clause (gen_server.erl:2511-2516). The drive loop -- not
/// `apply_outcome` -- is responsible for calling `G::terminate` and then
/// sending the reply. `apply_outcome` must therefore return
/// `ApplyResult::StopWithReply { .. }` without touching `reply_gen_call`.
///
/// This test fails with the old code (which calls `reply_gen_call` inside
/// `apply_outcome` before returning `ApplyResult::Stop`).
#[test]
fn stop_with_reply_outcome_does_not_send_reply_inside_apply_outcome() {
    use dreamvm_core_actor::genserver::{ApplyResult, Outcome};
    use dreamvm_core_actor::substrate::{GenCallEnvelope, GenCallTag};

    let mut stub = StubSubstrate::new("host@stub");

    let caller = Pid::new(Atom::known("caller@stub"), 9, 0, 1);
    let ref_ = Ref::new(Atom::known("caller@stub"), 1, &[42, 0, 0]).expect("valid ref");
    let envelope = GenCallEnvelope {
        from_pid: caller.clone(),
        tag: GenCallTag::Mref(ref_),
        request: Term::Atom(Atom::known("stop")),
    };

    let outcome = Outcome::<()>::StopWithReply {
        envelope,
        reply_term: Term::Atom(Atom::known("ok")),
        reason: Term::Atom(Atom::known("normal")),
        state: (),
    };

    let result = apply_outcome(&mut stub, outcome);

    // The reply must NOT have been sent inside apply_outcome.
    let ops_after_apply = stub.ops();
    let reply_ops: Vec<_> = ops_after_apply
        .iter()
        .filter(|op| matches!(op, StubSubstrateOp::GenCallReply { to, .. } if to == &caller))
        .collect();
    assert!(
        reply_ops.is_empty(),
        "apply_outcome must not send the gen_call reply for StopWithReply; \
         the drive loop owns the terminate-before-reply ordering. \
         Got ops: {ops_after_apply:?}"
    );

    // The result must be the new StopWithReply variant carrying the envelope
    // and reply term so the drive loop can send the reply after terminate.
    assert!(
        matches!(&result, ApplyResult::StopWithReply { .. }),
        "apply_outcome(Outcome::StopWithReply) must return ApplyResult::StopWithReply; \
         got a different variant"
    );
}

/// A drive loop applying `StopWithReply` must call `G::terminate` before
/// sending the reply via `reply_gen_call`.
///
/// OTP citation: `gen_server.erl:2511-2516` --
/// `try terminate(...) after reply(...) end`.
/// Terminate runs first; the reply fires in the `after` clause.
///
/// The test simulates a minimal drive loop that handles
/// `ApplyResult::StopWithReply` correctly (terminate-before-reply), and
/// verifies the substrate op log records `Terminate` before `GenCallReply`.
/// This fires on a drive loop that sends the reply before terminate.
#[test]
fn stop_with_reply_drive_loop_terminate_before_reply() {
    use dreamvm_core_actor::genserver::{ApplyResult, CallReply, CastReply, GenServer, InfoReply};
    use dreamvm_core_actor::substrate::{GenCallEnvelope, GenCallTag, NodeSubstrate};

    // A gen_server that stops with an 'ok' reply on every call.
    struct StopOnCallServer;

    // The terminate event log: shared between the gen_server's terminate impl
    // and the drive loop harness so both record into the same sequence.
    thread_local! {
        static EVENTS: std::cell::RefCell<Vec<&'static str>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    impl GenServer for StopOnCallServer {
        type State = ();

        fn init(_args: Term) -> Result<Self::State, Term> {
            Ok(())
        }

        fn handle_call(state: Self::State, _env: GenCallEnvelope) -> CallReply<Self::State> {
            CallReply::Stop {
                reply_term: Term::Atom(Atom::known("ok")),
                reason: Term::Atom(Atom::known("normal")),
                state,
            }
        }

        fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
            CastReply::Continue { state }
        }

        fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
            InfoReply::Continue { state }
        }

        fn terminate(_reason: Term, _state: Self::State) {
            EVENTS.with(|log| log.borrow_mut().push("terminate"));
        }
    }

    // A substrate that records "reply" to the event log when reply_gen_call fires.
    // Wraps StubSubstrate for the op log; overrides reply_gen_call to append
    // "reply" into the shared event sequence before delegating.
    struct OrderingSubstrate {
        inner: StubSubstrate,
    }

    impl NodeSubstrate for OrderingSubstrate {
        type Mailbox = ();
        type Error = substrate_conformance::StubError;

        fn local_pid(&mut self) -> Pid {
            self.inner.local_pid()
        }
        fn local_ref(&mut self) -> erly_symbols::Ref {
            self.inner.local_ref()
        }
        fn spawn_local(
            &mut self,
            opts: dreamvm_core_actor::substrate::SpawnOptions,
        ) -> Result<(Pid, ()), Self::Error> {
            self.inner.spawn_local(opts)
        }
        fn spawn_local_named(
            &mut self,
            name: Atom,
            opts: dreamvm_core_actor::substrate::SpawnOptions,
        ) -> Result<(Pid, ()), Self::Error> {
            self.inner.spawn_local_named(name, opts)
        }
        fn terminate_local(&mut self, pid: &Pid) {
            self.inner.terminate_local(pid);
        }
        fn send(
            &mut self,
            target: dreamvm_core_actor::substrate::SendTarget,
            message: Term,
        ) -> Result<(), Self::Error> {
            self.inner.send(target, message)
        }
        fn monitor(
            &mut self,
            from: Pid,
            target: erly_symbols::MonitorTarget,
        ) -> Result<erly_symbols::Ref, Self::Error> {
            self.inner.monitor(from, target)
        }
        fn demonitor(&mut self, from: Pid, ref_: erly_symbols::Ref) -> Result<(), Self::Error> {
            self.inner.demonitor(from, ref_)
        }
        fn link(
            &mut self,
            from: Pid,
            to: dreamvm_core_actor::substrate::LinkTarget,
        ) -> Result<(), Self::Error> {
            self.inner.link(from, to)
        }
        fn unlink(
            &mut self,
            from: Pid,
            to: dreamvm_core_actor::substrate::LinkTarget,
        ) -> Result<(), Self::Error> {
            self.inner.unlink(from, to)
        }
        fn exit(&mut self, to: Pid, reason: Term) -> Result<(), Self::Error> {
            self.inner.exit(to, reason)
        }
        fn register(&mut self, name: Atom, pid: Pid) -> Result<(), Self::Error> {
            self.inner.register(name, pid)
        }
        fn unregister(&mut self, name: Atom) -> Result<(), Self::Error> {
            self.inner.unregister(name)
        }
        fn whereis(&self, name: &Atom) -> Option<Pid> {
            self.inner.whereis(name)
        }
        fn is_process_alive(&self, pid: &Pid) -> bool {
            self.inner.is_process_alive(pid)
        }
        fn is_local_pid(&self, pid: &Pid) -> bool {
            self.inner.is_local_pid(pid)
        }
        fn reply_gen_call(
            &mut self,
            envelope: &GenCallEnvelope,
            reply: Term,
        ) -> Result<(), Self::Error> {
            // Record the reply event FIRST, then delegate to the inner stub.
            EVENTS.with(|log| log.borrow_mut().push("reply"));
            self.inner.reply_gen_call(envelope, reply)
        }
        fn reply_spawn_request(
            &mut self,
            request_ref: &erly_symbols::Ref,
            requester: &erly_symbols::Pid,
            response: dreamvm_core_actor::substrate::SpawnResponse,
        ) -> Result<(), Self::Error> {
            self.inner
                .reply_spawn_request(request_ref, requester, response)
        }

        fn request_apply(
            &mut self,
            device: Pid,
            token: u64,
            module: Atom,
            function: Atom,
            args: Vec<Term>,
        ) -> Result<(), Self::Error> {
            // Not exercised by the cross-substrate ordering tests; delegate to
            // the inner recording stub for completeness.
            self.inner
                .request_apply(device, token, module, function, args)
        }
    }

    EVENTS.with(|log| log.borrow_mut().clear());

    let inner = StubSubstrate::new("host@stub");
    let mut substrate = OrderingSubstrate { inner };

    let caller = Pid::new(Atom::known("caller@stub"), 9, 0, 1);
    let ref_ = Ref::new(Atom::known("caller@stub"), 1, &[99, 0, 0]).expect("valid ref");
    let envelope = GenCallEnvelope {
        from_pid: caller,
        tag: GenCallTag::Mref(ref_),
        request: Term::Atom(Atom::known("go")),
    };
    let event = SubstrateEvent::GenCall { envelope };

    // Simulate the drive loop: dispatch -> apply -> handle ApplyResult.
    let outcome = dispatch_event::<StopOnCallServer>(event, ());
    let applied = apply_outcome(&mut substrate, outcome);

    match applied {
        // OTP gen_server.erl:2511-2516: terminate before reply.
        ApplyResult::StopWithReply {
            envelope,
            reply_term,
            reason,
            state,
        } => {
            StopOnCallServer::terminate(reason, state);
            let _ = substrate.reply_gen_call(&envelope, reply_term);
        }
        ApplyResult::Continue(_)
        | ApplyResult::ContinueTimeout { .. }
        | ApplyResult::Hibernate(_)
        | ApplyResult::Stop { .. } => {
            panic!("expected StopWithReply from a CallReply::Stop; got wrong variant");
        }
    }

    let events = EVENTS.with(|log| log.borrow().clone());
    assert_eq!(
        events,
        vec!["terminate", "reply"],
        "terminate must run before the reply is sent; \
         OTP gen_server.erl:2511-2516: `try terminate(...) after reply(...) end`. \
         Got: {events:?}"
    );
}

/// `{add, N}` request term.
fn add(n: u8) -> Term {
    Term::Tuple(vec![Term::Atom(Atom::known("add")), Term::SmallInteger(n)])
}

/// A `{'$gen_cast', Msg}` envelope wrapped as a `Message` event.
fn cast(msg: Term) -> SubstrateEvent {
    SubstrateEvent::Message(Term::Tuple(vec![Term::Atom(Atom::known("$gen_cast")), msg]))
}

#[test]
fn startup_callback_unwind_frees_registration_and_slot() {
    struct PanicAtStartup;
    impl GenServer for PanicAtStartup {
        type State = ();
        fn init(args: Term) -> Result<Self::State, Term> {
            assert_ne!(args, Term::Nil, "init unwind");
            Ok(())
        }
        fn init_timeout(_state: &Self::State) -> dreamvm_core_actor::genserver::Timeout {
            panic!("init_timeout unwind");
        }
        fn handle_call(state: Self::State, _e: GenCallEnvelope) -> CallReply<Self::State> {
            CallReply::Reply {
                reply_term: Term::Nil,
                state,
            }
        }
        fn handle_cast(state: Self::State, _m: Term) -> CastReply<Self::State> {
            CastReply::Continue { state }
        }
        fn handle_info(state: Self::State, _m: Term) -> InfoReply<Self::State> {
            InfoReply::Continue { state }
        }
    }
    let mut stub = StubSubstrate::new("host@stub");
    let name = Atom::known("doomed");
    let baseline = stub.live_count();
    for args in [Term::Nil, Term::SmallInteger(1)] {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            spawn_genserver::<PanicAtStartup, _>(&mut stub, name.clone(), args, |_, _, _, _| {
                panic!("unexpected driver")
            })
        }));
        assert!(result.is_err());
        assert_eq!(stub.live_count(), baseline);
        assert_eq!(stub.whereis(&name), None);
    }
}
