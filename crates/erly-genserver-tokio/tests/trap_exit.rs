//! `trap_exit` wiring through the tokio bridge.
//!
//! `spawn_genserver` reads [`AsyncGenServer::trap_exit`] at spawn time and sets
//! the hosted mailbox's `trap_exit` flag. The node then decides, per that flag,
//! whether an inbound EXIT signal becomes a `MailboxEvent::Exit` (trapped ->
//! `{'EXIT', From, Reason}` to `handle_info`, the process survives) or a
//! `MailboxEvent::Killed` (untrapped -> the drive loop terminates with the
//! reason). Pre-fix, the tokio `spawn_genserver` hardcoded `trap_exit: false`,
//! so a server that overrode `trap_exit` to `true` was still killed by a linked
//! EXIT (`node.exit` -> `MailboxEvent::Killed`).
//!
//! OTP reference: a `gen_server` that runs `process_flag(trap_exit, true)`
//! receives `{'EXIT', From, Reason}` in `handle_info`; the exit-signal split is
//! `erl_proc_sig_queue.c` (trap arm before the non-trapping kill arm).

use std::net::SocketAddr;
use std::sync::Arc;

use erly_etf::Term;
use erly_genserver_tokio::{AsyncGenServer, CallReply, CastReply, InfoReply};
use erly_node_tokio::{GenCallEnvelope, MailboxOverflowPolicy, Node, NodeConfig, NodeMode};
use erly_symbols::{Atom, NodeName};
use tokio::sync::Mutex as AsyncMutex;

fn term_atom(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn test_node() -> Node {
    Node::new(NodeConfig {
        name: NodeName::parse("testtrap@127.0.0.1").expect("valid node name"),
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

// Observation sinks, handed to the server via thread-locals set before
// `spawn_genserver` (mirrors `callback_dispatch.rs`). `info` collects
// handle_info terms; `terminate` records the terminate reason.
type InfoSink = Arc<AsyncMutex<Vec<Term>>>;
type TerminateSink = Arc<AsyncMutex<Option<Term>>>;

thread_local! {
    static INFO_SINK: std::cell::RefCell<Option<InfoSink>>
        = const { std::cell::RefCell::new(None) };
    static TERMINATE_SINK: std::cell::RefCell<Option<TerminateSink>>
        = const { std::cell::RefCell::new(None) };
}

struct Sinks {
    info: InfoSink,
    terminate: TerminateSink,
}

fn snapshot_sinks() -> Sinks {
    let info = INFO_SINK.with(|s| s.borrow().clone().expect("info sink set before init"));
    let terminate =
        TERMINATE_SINK.with(|s| s.borrow().clone().expect("terminate sink set before init"));
    Sinks { info, terminate }
}

// A server that traps exits: an EXIT arrives as `{'EXIT', From, Reason}` in
// handle_info; the process survives.
struct TrappingServer;

impl AsyncGenServer for TrappingServer {
    type State = Sinks;

    async fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(snapshot_sinks())
    }

    fn trap_exit() -> bool {
        true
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

    async fn handle_info(state: Self::State, msg: Term) -> InfoReply<Self::State> {
        state.info.lock().await.push(msg);
        InfoReply::Continue { state }
    }

    async fn terminate(reason: Term, state: Self::State) {
        *state.terminate.lock().await = Some(reason);
    }
}

// A server using the default `trap_exit` (false): an EXIT kills it, and the
// reason reaches terminate.
struct NonTrappingServer;

impl AsyncGenServer for NonTrappingServer {
    type State = Sinks;

    async fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(snapshot_sinks())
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

    async fn handle_info(state: Self::State, msg: Term) -> InfoReply<Self::State> {
        state.info.lock().await.push(msg);
        InfoReply::Continue { state }
    }

    async fn terminate(reason: Term, state: Self::State) {
        *state.terminate.lock().await = Some(reason);
    }
}

fn install_sinks() -> (InfoSink, TerminateSink) {
    let info: InfoSink = Arc::new(AsyncMutex::new(Vec::new()));
    let terminate: TerminateSink = Arc::new(AsyncMutex::new(None));
    INFO_SINK.with(|s| *s.borrow_mut() = Some(info.clone()));
    TERMINATE_SINK.with(|s| *s.borrow_mut() = Some(terminate.clone()));
    (info, terminate)
}

/// `trap_exit() == true`: `node.exit` delivers a trapped EXIT as
/// `{'EXIT', From, Reason}` to handle_info, and the server keeps running. This
/// is the wiring that was missing: without `spawn_genserver` reading
/// `G::trap_exit()`, the mailbox stays non-trapping and the same exit kills the
/// server instead.
#[tokio::test]
async fn trap_exit_true_delivers_exit_as_message() {
    let (info, terminate) = install_sinks();

    let node = test_node();
    let name = Atom::known("trapping_server");
    let server_pid =
        erly_genserver_tokio::spawn_genserver::<TrappingServer>(&node, name.clone(), Term::Nil)
            .await
            .expect("spawn succeeds");

    node.exit(server_pid.clone(), term_atom("crash"))
        .await
        .expect("exit succeeds");

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let msgs = info.lock().await.clone();
    assert_eq!(
        msgs.len(),
        1,
        "a trapped EXIT must reach handle_info exactly once; got {msgs:?}"
    );
    match &msgs[0] {
        Term::Tuple(els) if els.len() == 3 => {
            assert_eq!(els[0], term_atom("EXIT"), "tag must be 'EXIT'");
            assert_eq!(
                els[2],
                term_atom("crash"),
                "reason must be carried verbatim"
            );
            assert!(
                matches!(els[1], Term::Pid(_)),
                "second element is the From pid"
            );
        }
        other => panic!("expected {{'EXIT', From, Reason}}, got {other:?}"),
    }
    assert_eq!(
        node.whereis(&name).await,
        Some(server_pid),
        "a trapping server must survive a linked EXIT"
    );
    assert!(
        terminate.lock().await.is_none(),
        "a trapping server must not terminate on a trapped EXIT"
    );
}

/// `trap_exit() == false` (default): `node.exit` kills the server; the drive
/// loop's Killed arm runs terminate with the exit reason and no `{'EXIT', ...}`
/// message reaches handle_info. Contrast partner to the trapping case above.
#[tokio::test]
async fn trap_exit_false_kills_the_server() {
    let (info, terminate) = install_sinks();

    let node = test_node();
    let name = Atom::known("non_trapping_server");
    let server_pid =
        erly_genserver_tokio::spawn_genserver::<NonTrappingServer>(&node, name.clone(), Term::Nil)
            .await
            .expect("spawn succeeds");

    node.exit(server_pid, term_atom("crash"))
        .await
        .expect("exit succeeds");

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    assert!(
        info.lock().await.is_empty(),
        "a non-trapping EXIT must NOT reach handle_info"
    );
    assert_eq!(
        terminate.lock().await.clone(),
        Some(term_atom("crash")),
        "a non-trapping EXIT must terminate the server with the exit reason"
    );
}
