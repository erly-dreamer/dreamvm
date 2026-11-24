//! Init-continue path through the blocking bridge.
//!
//! OTP's `{ok, State, {continue, Continue}}` init return runs
//! `handle_continue` immediately after `init`, before the process handles its
//! first mailbox message (gen_server.erl:2290-2298 dispatches the `{continue,
//! _}` step ahead of the receive). These tests drive `run_drive_loop` against a
//! real `erly-node-blocking` Node and assert the continue chain runs -- and runs
//! to completion -- before a pre-queued mailbox message is processed.
//!
//! `erly-genserver-core::tests::handle_continue` pins the pure `dispatch_continue`
//! step; this file pins the *bridge* wiring: that `run_drive_loop` actually
//! calls `init_continue` + `dispatch_continue` and honours the ordering.

use std::time::Duration;

use erly_etf::Term;
use erly_genserver_blocking::{
    CallReply, CastReply, ContinueReply, GenServer, InfoReply, Timeout, run_drive_loop,
};
use erly_node_blocking::{
    GlobalStrategy, MailboxOptions, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig,
    NodeMode, SendTarget,
};
use erly_symbols::{Atom, NodeName};

fn node_name(s: &str) -> NodeName {
    NodeName::parse(s).expect("valid node name")
}

fn make_config(name: &str, cookie: &str) -> NodeConfig {
    NodeConfig {
        name: node_name(name),
        cookie: cookie.to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse().unwrap(),
        creation: 3,
        epmd: erly_epmd::blocking::ConnectOptions::default(),
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: None,
        spawn_defer_timeout: None,
    }
}

// An ordered log of callback events so a test can assert the continue chain ran
// before any mailbox message reached handle_info.
thread_local! {
    static EVENT_LOG: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn log(s: &str) {
    EVENT_LOG.with(|v| v.borrow_mut().push(s.to_string()));
}

/// A warm-up server: `init_continue` asks to run `warmup`, which loads a table
/// (records `continue:warmup`) and chains `finalize` (records
/// `continue:finalize`) before settling. `handle_info` records the message it
/// saw and stops on `stop`.
struct WarmUpServer;

impl GenServer for WarmUpServer {
    type State = ();

    fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(())
    }

    fn init_continue(_state: &Self::State) -> Option<Term> {
        Some(Term::Atom(Atom::known("warmup")))
    }

    fn handle_continue(state: Self::State, msg: Term) -> ContinueReply<Self::State> {
        match &msg {
            Term::Atom(a) if a.as_str() == "warmup" => {
                log("continue:warmup");
                ContinueReply::Continue {
                    state,
                    cont: Term::Atom(Atom::known("finalize")),
                }
            }
            Term::Atom(a) if a.as_str() == "finalize" => {
                log("continue:finalize");
                ContinueReply::NoReply { state }
            }
            other => ContinueReply::Stop {
                reason: Term::Tuple(vec![Term::Atom(Atom::known("bad_continue")), other.clone()]),
                state,
            },
        }
    }

    fn handle_call(
        state: Self::State,
        envelope: erly_node_blocking::GenCallEnvelope,
    ) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: envelope.request,
            state,
        }
    }

    fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, msg: Term) -> InfoReply<Self::State> {
        if matches!(&msg, Term::Atom(a) if a.as_str() == "stop") {
            log("info:stop");
            InfoReply::Stop {
                reason: Term::Atom(Atom::known("normal")),
                state,
            }
        } else {
            log("info:probe");
            InfoReply::Continue { state }
        }
    }
}

/// The init continue chain runs to completion, in order, before any pre-queued
/// mailbox message is dispatched. Pre-fix, `run_drive_loop` never called
/// `init_continue` / `dispatch_continue`, so `handle_continue` was unreachable
/// and the log would start straight at `info:probe`.
#[test]
fn init_continue_chain_runs_before_mailbox_messages() {
    EVENT_LOG.with(|v| v.borrow_mut().clear());

    let mut node =
        Node::start_no_epmd(make_config("cont@127.0.0.1", "cont_cookie")).expect("start");

    let name = Atom::known("warmup_server");
    let options = MailboxOptions {
        policy: MailboxOverflowPolicy::Unbounded,
        trap_exit: false,
    };
    let (pid, mut mailbox) = node
        .spawn_local_named(name.clone(), options)
        .expect("spawn local");

    // Pre-queue two messages BEFORE the drive loop starts. The continue chain
    // must run before either is handled.
    node.send(
        SendTarget::LocalName(name.clone()),
        Term::Atom(Atom::known("probe")),
    )
    .expect("send probe");
    node.send(
        SendTarget::LocalName(name.clone()),
        Term::Atom(Atom::known("stop")),
    )
    .expect("send stop");

    // `WarmUpServer::State` is `()`; pass it directly (the crate's own
    // drive_loop.rs tests use the same idiom rather than binding the unit init).
    run_drive_loop::<WarmUpServer>(&mut node, pid, &mut mailbox, (), Timeout::Infinity);

    let events = EVENT_LOG.with(|v| v.borrow().clone());
    assert_eq!(
        events,
        vec![
            "continue:warmup".to_string(),
            "continue:finalize".to_string(),
            "info:probe".to_string(),
            "info:stop".to_string(),
        ],
        "the full init continue chain must run before any mailbox message; got {events:?}"
    );

    node.shutdown().unwrap();
}

/// A server whose `init_continue` stays `None` (the default) never dispatches a
/// continue: the first recorded event is the pre-queued mailbox message. Guards
/// against the bridge spuriously running `handle_continue` when init asked for
/// no continue.
#[test]
fn no_init_continue_dispatches_no_handle_continue() {
    EVENT_LOG.with(|v| v.borrow_mut().clear());

    struct PlainServer;

    impl GenServer for PlainServer {
        type State = ();

        fn init(_args: Term) -> Result<Self::State, Term> {
            Ok(())
        }

        fn handle_continue(state: Self::State, _msg: Term) -> ContinueReply<Self::State> {
            log("continue:unexpected");
            ContinueReply::NoReply { state }
        }

        fn handle_call(
            state: Self::State,
            envelope: erly_node_blocking::GenCallEnvelope,
        ) -> CallReply<Self::State> {
            CallReply::Reply {
                reply_term: envelope.request,
                state,
            }
        }

        fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
            CastReply::Continue { state }
        }

        fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
            log("info:stop");
            InfoReply::Stop {
                reason: Term::Atom(Atom::known("normal")),
                state,
            }
        }
    }

    let mut node =
        Node::start_no_epmd(make_config("nocont@127.0.0.1", "nocont_cookie")).expect("start");

    let name = Atom::known("plain_server");
    let options = MailboxOptions {
        policy: MailboxOverflowPolicy::Unbounded,
        trap_exit: false,
    };
    let (pid, mut mailbox) = node
        .spawn_local_named(name.clone(), options)
        .expect("spawn local");

    node.send(
        SendTarget::LocalName(name.clone()),
        Term::Atom(Atom::known("stop")),
    )
    .expect("send stop");

    run_drive_loop::<PlainServer>(&mut node, pid, &mut mailbox, (), Timeout::Infinity);

    let events = EVENT_LOG.with(|v| v.borrow().clone());
    assert_eq!(
        events,
        vec!["info:stop".to_string()],
        "a None init_continue must not dispatch handle_continue; got {events:?}"
    );

    node.shutdown().unwrap();
}
