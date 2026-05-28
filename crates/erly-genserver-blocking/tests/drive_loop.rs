//! Drive-loop integration tests against a real `erly-node-blocking` Node.
//!
//! These tests exercise `run_drive_loop`'s post-dispatch handling on the real
//! wire: a peer connects over an in-process dist handshake, drives the hosted
//! gen_server, and the assertions read back what the drive loop actually sent
//! (or what reason reached `terminate`). No mock adapter -- the Node, the
//! mailbox, and the dist connection are the genuine implementations, so the
//! tests catch reply-shaping and exit-reason bugs that pure-callback unit
//! tests cannot see (`callback_dispatch.rs` covers the callbacks in isolation).

use std::time::Duration;

use erly_etf::Term;
use erly_genserver_blocking::{CallReply, CastReply, GenServer, InfoReply, run_drive_loop};
use erly_node_blocking::{
    GlobalStrategy, MailboxOptions, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig,
    NodeMode, SendTarget,
};
use erly_symbols::{Atom, NodeName};

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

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
        epmd: erly_epmd_blocking::ConnectOptions::default(),
        spawn_handler: None,
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: None,
    }
}

// ---------------------------------------------------------------------------
// Test servers
// ---------------------------------------------------------------------------

// Captures the reason passed to `terminate`. The drive loop calls the static
// `terminate`, so the sink is shared via a thread-local set at test start.
thread_local! {
    static TERMINATE_REASON: std::cell::RefCell<Option<Term>> = const { std::cell::RefCell::new(None) };
}

struct ReasonCapturingServer;

impl GenServer for ReasonCapturingServer {
    type State = ();

    fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(())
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
        InfoReply::Continue { state }
    }

    fn terminate(reason: Term, _state: Self::State) {
        TERMINATE_REASON.with(|slot| *slot.borrow_mut() = Some(reason));
    }
}

// ---------------------------------------------------------------------------
// F-0001: kill reason reaches terminate verbatim
// ---------------------------------------------------------------------------

/// A `KillSubscription`-dead-lettered mailbox forwards its configured exit
/// reason (`shutdown`) to `terminate`, not a synthesised `normal`. OTP's
/// gen_server passes the parent EXIT's actual reason verbatim
/// (gen_server.erl:2377-2379). Pre-fix the drive loop discarded the reason and
/// called `terminate(normal, _)`; this asserts the real reason arrives.
#[test]
fn killed_mailbox_forwards_real_reason_to_terminate() {
    TERMINATE_REASON.with(|slot| *slot.borrow_mut() = None);

    let mut node =
        Node::start_no_epmd(make_config("kill@127.0.0.1", "kill_cookie")).expect("start");

    let name = atom("kill_server");
    let options = MailboxOptions {
        // max=1 means the slot is dead-lettered once len exceeds 1.
        policy: MailboxOverflowPolicy::KillSubscription {
            max: 1,
            reason: Term::Atom(atom("shutdown")),
        },
        trap_exit: false,
    };

    let (pid, mailbox) = node
        .spawn_local_named(name.clone(), options)
        .expect("spawn");
    let _ = pid;

    // Trip the kill: send 2 messages to the local name so the slot overflows.
    node.send(SendTarget::LocalName(name.clone()), Term::Atom(atom("m1")))
        .expect("send 1");
    node.send(SendTarget::LocalName(name.clone()), Term::Atom(atom("m2")))
        .expect("send 2");

    let mut mailbox = mailbox;
    run_drive_loop::<ReasonCapturingServer>(&mut node, &mut mailbox, ());

    let captured = TERMINATE_REASON.with(|slot| slot.borrow().clone());
    assert_eq!(
        captured,
        Some(Term::Atom(atom("shutdown"))),
        "terminate must receive the killed mailbox's real reason (shutdown), \
         not a synthesised normal; got {captured:?}"
    );

    node.shutdown().unwrap();
}
