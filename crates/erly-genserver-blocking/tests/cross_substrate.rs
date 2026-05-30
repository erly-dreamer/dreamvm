//! The gen_server callback model runs on a FOREIGN substrate (ADR 0034).
//!
//! This is the real payoff of the seam: the same `dispatch_event` +
//! `apply_outcome` surface that `run_drive_loop` drives over a concrete
//! `erly-node-blocking` `Node` runs unchanged over the spike's in-memory
//! `StubSubstrate` -- the DREAM shape in miniature. No `Node`, no real I/O; the
//! stub records the reply op the gen_server callback produced, and the test
//! asserts it landed.

use erly_etf::Term;
use erly_genserver_blocking::{
    ApplyResult, CallReply, CastReply, GenServer, GenServerError, InfoReply, apply_outcome,
    dispatch_event, spawn_genserver,
};
use erly_node_substrate::{GenCallEnvelope, GenCallTag, NodeSubstrate, SubstrateEvent};
use erly_node_substrate_conformance::{StubSubstrate, StubSubstrateOp};
use erly_symbols::{Atom, Pid, Ref};

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn caller_pid() -> Pid {
    Pid::new(atom("caller@stub"), 9, 0, 1)
}

fn tag_ref() -> Ref {
    Ref::new(atom("caller@stub"), 1, &[42, 0, 0]).expect("valid ref")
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
    match apply_outcome::<Counter, S>(substrate, outcome) {
        ApplyResult::Continue(next) => next,
        ApplyResult::Stop { state, .. } => state,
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
        atom("counter"),
        Term::Nil,
        |_mailbox, state, pid| captured = Some((state, pid)),
    )
    .expect("spawn");
    let (mut state, hosted_pid) = captured.expect("thread_fn ran with the initial state");
    assert_eq!(hosted_pid, pid);
    assert!(stub.is_live(&pid), "the hosted process is in the table");

    // Feed driver events through the generic dispatch + apply path.
    state = step(&mut stub, gen_call(add(5)), state);
    state = step(&mut stub, gen_call(add(3)), state);
    // A cast (reset) -- delivered as a {'$gen_cast', reset} Message.
    state = step(&mut stub, cast(Term::Atom(atom("reset"))), state);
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
            Err(Term::Atom(atom("no_config")))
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
        atom("doomed"),
        Term::Nil,
        |_mailbox, _state, _pid| panic!("thread_fn must not run when init fails"),
    );

    assert!(
        matches!(&result, Err(GenServerError::InitFailed { reason }) if *reason == Term::Atom(atom("no_config"))),
        "init failure surfaces as InitFailed; got {result:?}"
    );
    assert_eq!(
        stub.live_count(),
        baseline,
        "spawn_genserver freed the foreign substrate's process slot on init failure"
    );
    assert_eq!(
        stub.whereis(&atom("doomed")),
        None,
        "spawn_genserver left the name unregistered on the foreign substrate"
    );
}

/// `{add, N}` request term.
fn add(n: u8) -> Term {
    Term::Tuple(vec![Term::Atom(atom("add")), Term::SmallInteger(n)])
}

/// A `{'$gen_cast', Msg}` envelope wrapped as a `Message` event.
fn cast(msg: Term) -> SubstrateEvent {
    SubstrateEvent::Message(Term::Tuple(vec![Term::Atom(atom("$gen_cast")), msg]))
}
