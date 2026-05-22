//! Unit tests for the shared `LiveClient` over a recording mock adapter.

use std::error::Error as StdError;

use rizer_erldist_blocking::DistBlockingError;
use rizer_etf::Term;
use rizer_otp_harness::mock::{MockAdapter, atom, mock_peer_info, mock_rpc};
use rizer_rpc::RpcEnvelope;
use rizer_rpc_live::{DEFAULT_RPC_TIMEOUT, LiveClient, LiveError};

/// A minimal wrapper error implementing the trait, mirroring the four-variant
/// shape every real `-live` error carries.
#[derive(Debug)]
enum TestError {
    Connect(#[allow(dead_code)] DistBlockingError),
    Adapter(#[allow(dead_code)] Box<dyn StdError + Send + Sync>),
    RpcTimeout(&'static str),
    NodeDown(&'static str),
}

impl LiveError for TestError {
    fn from_connect(err: DistBlockingError) -> Self {
        Self::Connect(err)
    }
    fn from_adapter(err: Box<dyn StdError + Send + Sync>) -> Self {
        Self::Adapter(err)
    }
    fn from_rpc_timeout(call: &'static str) -> Self {
        Self::RpcTimeout(call)
    }
    fn from_node_down(call: &'static str) -> Self {
        Self::NodeDown(call)
    }
}

fn build(replies: Vec<Term>) -> LiveClient<MockAdapter, TestError> {
    let (adapter, _sent) = MockAdapter::new(replies);
    LiveClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn call(label: &'static str) -> RpcEnvelope {
    RpcEnvelope {
        module: atom("erlang"),
        function: atom("node"),
        args: Term::Nil,
        label,
    }
}

#[test]
fn run_rpc_returns_the_correlated_reply() {
    let reply = Term::Atom(atom("peer@host"));
    let mut client = build(vec![reply.clone()]);
    assert_eq!(client.run_rpc(call("erlang:node")).ok(), Some(reply));
}

#[test]
fn default_timeout_until_overridden() {
    let mut client = build(vec![Term::Nil]);
    assert_eq!(client.rpc_timeout(), DEFAULT_RPC_TIMEOUT);
    client.set_rpc_timeout(std::time::Duration::from_millis(250));
    assert_eq!(client.rpc_timeout(), std::time::Duration::from_millis(250));
}

#[test]
fn peer_is_exposed() {
    let client = build(vec![Term::Nil]);
    assert_eq!(client.peer(), &mock_peer_info());
}

#[test]
fn adapter_send_failure_maps_to_from_adapter() {
    let (adapter, _sent) = MockAdapter::failing();
    let mut client: LiveClient<MockAdapter, TestError> =
        LiveClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    assert!(matches!(
        client.run_rpc(call("erlang:node")),
        Err(TestError::Adapter(_))
    ));
}

#[test]
fn channel_close_before_reply_maps_to_node_down() {
    let (adapter, _sent) = MockAdapter::closing();
    let mut client: LiveClient<MockAdapter, TestError> =
        LiveClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    assert!(matches!(
        client.run_rpc(call("erlang:node")),
        Err(TestError::NodeDown("erlang:node"))
    ));
}

#[test]
fn run_rpc_with_timeout_overrides_the_client_default() {
    // The client default is 5s, but the per-call timeout wins: a ticking
    // (never-replying) adapter trips the short per-call deadline.
    let (adapter, _sent) = MockAdapter::ticking();
    let mut client: LiveClient<MockAdapter, TestError> =
        LiveClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    assert_eq!(client.rpc_timeout(), DEFAULT_RPC_TIMEOUT);
    let r = client.run_rpc_with_timeout(call("erlang:node"), std::time::Duration::from_millis(50));
    assert!(matches!(r, Err(TestError::RpcTimeout("erlang:node"))));
}

#[test]
fn set_default_gleader_is_a_callable_passthrough() {
    // The gleader configuration must not disturb a normal round-trip.
    let reply = Term::Atom(atom("peer@host"));
    let mut client = build(vec![reply.clone()]);
    client.set_default_gleader(Some(rizer_symbols::Pid::new(atom("n@h"), 1, 0, 1)));
    assert_eq!(client.run_rpc(call("erlang:node")).ok(), Some(reply));
}

#[test]
fn no_reply_within_deadline_maps_to_rpc_timeout() {
    // `ticking()` keeps the channel alive but never replies; with a short
    // timeout the drive loop returns Timeout.
    let (adapter, _sent) = MockAdapter::ticking();
    let mut client: LiveClient<MockAdapter, TestError> =
        LiveClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    client.set_rpc_timeout(std::time::Duration::from_millis(50));
    assert!(matches!(
        client.run_rpc(call("erlang:node")),
        Err(TestError::RpcTimeout("erlang:node"))
    ));
}
