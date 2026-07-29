//! Init-continue path through the tokio bridge.
//!
//! OTP's `{ok, State, {continue, Continue}}` init return runs `handle_continue`
//! immediately after `init`, before the process handles its first mailbox
//! message (gen_server.erl:2290-2298 dispatches the `{continue, _}` step ahead
//! of the receive). These tests spawn a real hosted task via `spawn_genserver`
//! and assert the continue chain runs -- and runs to completion -- before an
//! injected mailbox message is processed.
//!
//! The `AsyncGenServer` continue surface (`init_continue`, `handle_continue`)
//! mirrors the sync `GenServer` trait; this file pins the *bridge* wiring in
//! `run_drive_loop`.

use std::net::SocketAddr;

use erly_etf::Term;
use erly_genserver_tokio::{AsyncGenServer, CallReply, CastReply, ContinueReply, InfoReply};
use erly_node_tokio::{
    GenCallEnvelope, MailboxEvent, MailboxOverflowPolicy, Node, NodeConfig, NodeMode, SendTarget,
};
use erly_symbols::{Atom, NodeName};

fn term_atom(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn test_node() -> Node {
    Node::new(NodeConfig {
        name: NodeName::parse("testcont@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
        creation: 1,
        epmd_address: "127.0.0.1:4369".parse::<SocketAddr>().expect("valid addr"),
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: std::time::Duration::from_secs(60),
        outbound_queue_capacity: 64,
        spawn_defer_timeout: None,
    })
    .expect("node builds")
}

// The ordered event log is delivered over an mpsc channel set on a thread-local
// before `spawn_genserver` (the async init is a free function, so the sink is
// handed in the same way `callback_dispatch.rs` hands in its probe sinks).
type LogSender = tokio::sync::mpsc::UnboundedSender<String>;

thread_local! {
    static LOG_SENDER: std::cell::RefCell<Option<LogSender>>
        = const { std::cell::RefCell::new(None) };
}

/// A warm-up server: `init_continue` asks to run `warmup`, which records
/// `continue:warmup` and chains `finalize` (records `continue:finalize`) before
/// settling. `handle_info` records the message it saw.
struct WarmUpServer;

struct WarmUpState {
    tx: LogSender,
}

impl AsyncGenServer for WarmUpServer {
    type State = WarmUpState;

    async fn init(_args: Term) -> Result<Self::State, Term> {
        LOG_SENDER.with(|slot| {
            let tx = slot.borrow().clone().expect("log sender set before init");
            Ok(WarmUpState { tx })
        })
    }

    fn init_continue(_state: &Self::State) -> Option<Term> {
        Some(term_atom("warmup"))
    }

    async fn handle_continue(state: Self::State, msg: Term) -> ContinueReply<Self::State> {
        match &msg {
            Term::Atom(a) if a.as_str() == "warmup" => {
                state.tx.send("continue:warmup".to_string()).ok();
                ContinueReply::Continue {
                    state,
                    cont: term_atom("finalize"),
                }
            }
            Term::Atom(a) if a.as_str() == "finalize" => {
                state.tx.send("continue:finalize".to_string()).ok();
                ContinueReply::NoReply { state }
            }
            other => ContinueReply::Stop {
                reason: Term::Tuple(vec![term_atom("bad_continue"), other.clone()]),
                state,
            },
        }
    }

    async fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: envelope.request,
            state,
        }
    }

    async fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    async fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
        state.tx.send("info:probe".to_string()).ok();
        InfoReply::Continue { state }
    }
}

/// The init continue chain runs to completion, in order, before an injected
/// mailbox message is dispatched. Pre-fix, `AsyncGenServer` had no continue
/// surface and `run_drive_loop` never dispatched a continue, so `warmup` was
/// unreachable and the first event would be `info:probe`.
#[tokio::test]
async fn init_continue_chain_runs_before_mailbox_messages() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    LOG_SENDER.with(|slot| *slot.borrow_mut() = Some(tx));

    let node = test_node();
    let name = Atom::known("warmup_server");
    let server_pid =
        erly_genserver_tokio::spawn_genserver::<WarmUpServer>(&node, name.clone(), Term::Nil)
            .await
            .expect("spawn succeeds");

    // Inject a mailbox message. The continue chain must have already run (it runs
    // at the top of the drive task before the first mailbox recv), so it lands
    // in the log ahead of this message regardless of injection timing.
    let delivered = node
        ._test_inject_mailbox_event(&server_pid, MailboxEvent::Message(term_atom("probe")))
        .await;
    assert!(delivered, "pid must have a live mailbox subscription");

    let mut events = Vec::new();
    for _ in 0..3 {
        let ev = tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv())
            .await
            .expect("event expected")
            .expect("log channel stays open");
        events.push(ev);
    }

    assert_eq!(
        events,
        vec![
            "continue:warmup".to_string(),
            "continue:finalize".to_string(),
            "info:probe".to_string(),
        ],
        "the full init continue chain must run before any mailbox message; got {events:?}"
    );

    // The server keeps running after the continue chain settles.
    assert_eq!(node.whereis(&name).await, Some(server_pid));
}

/// A server whose `init_continue` stays `None` (the default) never dispatches a
/// continue: a plain message routes straight to `handle_info`.
#[tokio::test]
async fn no_init_continue_dispatches_no_handle_continue() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    LOG_SENDER.with(|slot| *slot.borrow_mut() = Some(tx));

    struct PlainServer;

    struct PlainState {
        tx: LogSender,
    }

    impl AsyncGenServer for PlainServer {
        type State = PlainState;

        async fn init(_args: Term) -> Result<Self::State, Term> {
            LOG_SENDER.with(|slot| {
                let tx = slot.borrow().clone().expect("log sender set before init");
                Ok(PlainState { tx })
            })
        }

        async fn handle_continue(state: Self::State, _msg: Term) -> ContinueReply<Self::State> {
            state.tx.send("continue:unexpected".to_string()).ok();
            ContinueReply::NoReply { state }
        }

        async fn handle_call(
            state: Self::State,
            envelope: GenCallEnvelope,
        ) -> CallReply<Self::State> {
            CallReply::Reply {
                reply_term: envelope.request,
                state,
            }
        }

        async fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
            CastReply::Continue { state }
        }

        async fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
            state.tx.send("info:probe".to_string()).ok();
            InfoReply::Continue { state }
        }
    }

    let node = test_node();
    let name = Atom::known("plain_server");
    let server_pid =
        erly_genserver_tokio::spawn_genserver::<PlainServer>(&node, name.clone(), Term::Nil)
            .await
            .expect("spawn succeeds");

    node.send(SendTarget::LocalPid(server_pid), term_atom("probe"))
        .await
        .expect("send succeeds");

    let first = tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv())
        .await
        .expect("event expected")
        .expect("log channel stays open");
    assert_eq!(
        first, "info:probe",
        "a None init_continue must not dispatch handle_continue; got {first:?}"
    );
}
