//! Reply-shape unwrapping tests for the async trace client.
//!
//! Exercises the control-plane RPC reply paths (setup RPCs and the cleanup
//! RPC) via `MockAsyncAdapter`. The tracer data stream (TCP) requires a
//! real network port, so stream-reading tests are in `realotp.rs`
//! (not built here -- deferred to the realotp gate).
//!
//! What stays here:
//! - `dbg:trace_port` `{badrpc, _}` -> `BadRpc`.
//! - `dbg:tracer` `{error, Reason}` -> `RemoteRefused`.
//! - `dbg:tracer` `{badrpc, _}` -> `BadRpc`.
//! - `dbg:tracer` unexpected shape -> `UnexpectedReply`.
//! - `NodeDown` (adapter send error in async tier drains wakers).
//! - Error type unit tests.

use erly_etf::Term;
use erly_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_symbols::Atom;
use erly_trace_tokio::{
    Limits, Pattern, PatternAction, PatternScope, ProcessFlags, ProcessSelector, Recipe,
    TraceTokioClient, TraceTokioClientError,
};

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

fn minimal_recipe() -> Recipe {
    Recipe {
        patterns: vec![],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(),
        limits: Limits {
            max_events: Some(1),
            max_duration: None,
            read_timeout: None,
        },
    }
}

fn build_live(replies: Vec<Term>) -> TraceTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    TraceTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> TraceTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::failing();
    TraceTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

#[tokio::test]
async fn probe_returns_remote_node_atom() {
    let expected = Atom::known("peer@127.0.0.1");
    let mut live = build_live(vec![Term::Atom(expected.clone())]);

    let actual = live.probe().await.expect("probe should succeed");

    assert_eq!(actual, expected);
}

#[tokio::test]
async fn probe_surfaces_badrpc() {
    let mut live = build_live(vec![badrpc(atom_term("nodedown"))]);

    let error = live.probe().await.unwrap_err();

    assert!(matches!(
        error,
        TraceTokioClientError::BadRpc {
            call: "erlang:node",
            ..
        }
    ));
}

#[tokio::test]
async fn probe_rejects_non_atom_reply() {
    let mut live = build_live(vec![Term::SmallInteger(7)]);

    let error = live.probe().await.unwrap_err();

    assert!(matches!(
        error,
        TraceTokioClientError::UnexpectedReply {
            call: "erlang:node",
            ..
        }
    ));
}

// Utility: run trace() and extract the error, panicking with a message if Ok.
// We can't use .unwrap_err() because TraceTokioSession doesn't implement Debug.
async fn trace_err(
    client: &mut TraceTokioClient<MockAsyncAdapter>,
    recipe: &Recipe,
) -> TraceTokioClientError {
    match client.trace(recipe).await {
        Err(e) => e,
        Ok(_session) => panic!("expected Err from trace(), got Ok(session)"),
    }
}

// ---------------------------------------------------------------------------
// dbg:tracer reply paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn trace_port_badrpc_surfaces_badrpc() {
    let trace_port_reply = badrpc(atom_term("nodedown"));
    let mut live = build_live(vec![trace_port_reply]);
    let err = trace_err(&mut live, &minimal_recipe()).await;
    assert!(
        matches!(
            err,
            TraceTokioClientError::BadRpc {
                call: "dbg:trace_port",
                ..
            }
        ),
        "expected BadRpc for dbg:trace_port, got {err:?}"
    );
}

#[tokio::test]
async fn tracer_refused_surfaces_remote_refused() {
    // trace_port_spec -> port_fun placeholder, tracer -> {error, already_started}
    let port_fun = atom_term("fun_placeholder");
    let tracer_refused = Term::Tuple(vec![atom_term("error"), atom_term("already_started")]);
    let mut live = build_live(vec![port_fun, tracer_refused]);
    let err = trace_err(&mut live, &minimal_recipe()).await;
    assert!(
        matches!(
            err,
            TraceTokioClientError::RemoteRefused {
                call: "dbg:tracer",
                ..
            }
        ),
        "expected RemoteRefused for dbg:tracer, got {err:?}"
    );
}

#[tokio::test]
async fn tracer_badrpc_surfaces_badrpc() {
    let port_fun = atom_term("fun_placeholder");
    let tracer_reply = badrpc(atom_term("nodedown"));
    let mut live = build_live(vec![port_fun, tracer_reply]);
    let err = trace_err(&mut live, &minimal_recipe()).await;
    assert!(
        matches!(
            err,
            TraceTokioClientError::BadRpc {
                call: "dbg:tracer",
                ..
            }
        ),
        "expected BadRpc for dbg:tracer, got {err:?}"
    );
}

#[tokio::test]
async fn tracer_unexpected_shape_surfaces_unexpected_reply() {
    let port_fun = atom_term("fun_placeholder");
    let tracer_reply = atom_term("nope");
    let mut live = build_live(vec![port_fun, tracer_reply]);
    let err = trace_err(&mut live, &minimal_recipe()).await;
    assert!(
        matches!(
            err,
            TraceTokioClientError::UnexpectedReply {
                call: "dbg:tracer",
                ..
            }
        ),
        "expected UnexpectedReply for dbg:tracer, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// NodeDown -- adapter send error drains wakers
// ---------------------------------------------------------------------------

#[tokio::test]
async fn node_down_surfaces_node_down() {
    let mut live = build_failing_live();
    let err = trace_err(&mut live, &minimal_recipe()).await;
    assert!(
        matches!(err, TraceTokioClientError::NodeDown { .. }),
        "expected NodeDown on adapter send failure, got {err:?}"
    );
}

#[tokio::test]
async fn trace_rejects_empty_pid_selector_before_sending() {
    let (adapter, sent) = MockAsyncAdapter::new(Vec::new());
    let mut live = TraceTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let recipe = Recipe {
        patterns: vec![],
        processes: ProcessSelector::Pids(Vec::new()),
        flags: ProcessFlags::default(),
        limits: Limits::default(),
    };

    let error = trace_err(&mut live, &recipe).await;
    assert!(matches!(
        error,
        TraceTokioClientError::InvalidRecipe("ProcessSelector::Pids must not be empty")
    ));
    assert!(sent.lock().expect("sent lock").is_empty());
}

#[tokio::test]
async fn trace_rejects_invalid_mfa_arity_before_sending() {
    let (adapter, sent) = MockAsyncAdapter::new(Vec::new());
    let mut live = TraceTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let recipe = Recipe {
        patterns: vec![Pattern::Mfa {
            module: Atom::known("lists"),
            function: Atom::known("seq"),
            arity: 256,
            action: PatternAction::Default,
            scope: PatternScope::Exported,
        }],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(),
        limits: Limits::default(),
    };

    let error = trace_err(&mut live, &recipe).await;
    assert!(matches!(
        error,
        TraceTokioClientError::InvalidRecipe(
            "Pattern::Mfa arity must be 0..=255 (OTP function arity cap)"
        )
    ));
    assert!(sent.lock().expect("sent lock").is_empty());
}
