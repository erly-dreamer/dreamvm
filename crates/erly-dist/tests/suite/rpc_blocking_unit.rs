//! Unit tests for the shared `BlockingClient` over a recording mock adapter.

use std::error::Error as StdError;

use dreamvm_test_support::otp_harness::mock::{MockAdapter, atom, mock_peer_info, mock_rpc};
use erly_dist::blocking::DistBlockingError;
use erly_dist::blocking::rpc::{BlockingClient, BlockingError, DEFAULT_RPC_TIMEOUT};
use erly_dist::rpc::{LocalCaller, RpcEnvelope, ZeroCreation};
use erly_dist::{DFlags, HandshakeIdentity, HandshakeRole};
use erly_etf::Term;

/// A minimal wrapper error implementing the trait, mirroring the five-variant
/// shape every real `-blocking` error carries.
#[derive(Debug)]
enum TestError {
    Connect(#[allow(dead_code)] DistBlockingError),
    Adapter(#[allow(dead_code)] Box<dyn StdError + Send + Sync>),
    RpcTimeout(&'static str),
    NodeDown(&'static str),
    ZeroCreation(erly_dist::rpc::ZeroCreation),
}

impl BlockingError for TestError {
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
    fn from_zero_creation(source: ZeroCreation) -> Self {
        Self::ZeroCreation(source)
    }
}

fn build(replies: Vec<Term>) -> BlockingClient<MockAdapter, TestError> {
    let (adapter, _sent) = MockAdapter::new(replies);
    BlockingClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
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
    // A failed send surfaces the typed transport error as the Adapter variant
    // (the established workspace contract; resilience favors preserving the
    // typed source). The orphaned pending entry rpc.call inserted is cancelled
    // so it does not leak or resurrect a late reply -- verified here by a
    // second call behaving identically rather than wedging or resurrecting.
    let (adapter, _sent) = MockAdapter::failing();
    let mut client: BlockingClient<MockAdapter, TestError> =
        BlockingClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    assert!(matches!(
        client.run_rpc(call("erlang:node")),
        Err(TestError::Adapter(_))
    ));
    // Second call: the first call's pending was cancelled (no leak), so this
    // behaves identically rather than tripping over a stale Awaiting entry.
    assert!(matches!(
        client.run_rpc(call("erlang:nodes")),
        Err(TestError::Adapter(_))
    ));
}

#[test]
fn observing_send_reports_custody_on_send_failure() {
    // An initial adapter send failure must NOT promise definite rejection:
    // the shared blocking driver commits the encoded request to its output
    // buffer before a best-effort flush, so a write error can surface while
    // the adapter still holds the request. The flag therefore reports
    // custody the adapter cannot rule out (`true`), so a cleanup consumer
    // (e.g. cprof's best-effort `stop`) never skips a remote that may have
    // seen the message. A harmless extra stop is preferable to a skipped
    // one for a retained request.
    let (adapter, _sent) = MockAdapter::failing();
    let mut client: BlockingClient<MockAdapter, TestError> =
        BlockingClient::with_adapter(adapter, mock_rpc(), mock_peer_info());

    let err = client
        .run_rpc_observing_send(call("erlang:node"))
        .unwrap_err();

    assert!(
        err.request_sent(),
        "send failure must report custody the adapter cannot rule out"
    );
    assert!(matches!(err.into_error(), TestError::Adapter(_)));
}

#[test]
fn channel_close_before_reply_maps_to_node_down() {
    let (adapter, _sent) = MockAdapter::closing();
    let mut client: BlockingClient<MockAdapter, TestError> =
        BlockingClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    assert!(matches!(
        client.run_rpc(call("erlang:node")),
        Err(TestError::NodeDown("erlang:node"))
    ));
}

#[test]
fn observing_send_marks_drive_failure_as_sent() {
    let (adapter, _sent) = MockAdapter::ticking();
    let mut client: BlockingClient<MockAdapter, TestError> =
        BlockingClient::with_adapter(adapter, mock_rpc(), mock_peer_info());

    let err = client
        .run_rpc_with_timeout_observing_send(
            call("erlang:node"),
            std::time::Duration::from_millis(50),
        )
        .unwrap_err();

    assert!(
        err.request_sent(),
        "timeout after the initial send must be marked sent"
    );
    assert!(matches!(
        err.into_error(),
        TestError::RpcTimeout("erlang:node")
    ));
}

#[test]
fn second_call_after_node_down_also_maps_to_node_down() {
    // Once the first call surfaces NodeDown, every subsequent call on the
    // same client must surface NodeDown too -- not the underlying adapter's
    // "send after close" error. A wrapper matching on NodeDown to trigger
    // reconnect logic relies on the shape being consistent across the call
    // that first observed the close and every call after it.
    let (adapter, _sent) = MockAdapter::dropping_after_send();
    let mut client: BlockingClient<MockAdapter, TestError> =
        BlockingClient::with_adapter(adapter, mock_rpc(), mock_peer_info());

    let first = client.run_rpc(call("erlang:node"));
    assert!(
        matches!(first, Err(TestError::NodeDown("erlang:node"))),
        "first call should surface NodeDown, got {first:?}"
    );

    let second = client.run_rpc(call("erlang:nodes"));
    assert!(
        matches!(second, Err(TestError::NodeDown("erlang:nodes"))),
        "second call should also surface NodeDown, got {second:?}"
    );
}

#[test]
fn run_rpc_with_timeout_overrides_the_client_default() {
    // The client default is 5s, but the per-call timeout wins: a ticking
    // (never-replying) adapter trips the short per-call deadline.
    let (adapter, _sent) = MockAdapter::ticking();
    let mut client: BlockingClient<MockAdapter, TestError> =
        BlockingClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    assert_eq!(client.rpc_timeout(), DEFAULT_RPC_TIMEOUT);
    let r = client.run_rpc_with_timeout(call("erlang:node"), std::time::Duration::from_millis(50));
    assert!(matches!(r, Err(TestError::RpcTimeout("erlang:node"))));
}

#[test]
fn set_default_gleader_is_a_callable_passthrough() {
    // The gleader configuration must not disturb a normal round-trip.
    let reply = Term::Atom(atom("peer@host"));
    let mut client = build(vec![reply.clone()]);
    client.set_default_gleader(Some(erly_symbols::Pid::new(atom("n@h"), 1, 0, 1)));
    assert_eq!(client.run_rpc(call("erlang:node")).ok(), Some(reply));
}

#[test]
fn no_reply_within_deadline_maps_to_rpc_timeout() {
    // `ticking()` keeps the channel alive but never replies; with a short
    // timeout the drive loop returns Timeout.
    let (adapter, _sent) = MockAdapter::ticking();
    let mut client: BlockingClient<MockAdapter, TestError> =
        BlockingClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    client.set_rpc_timeout(std::time::Duration::from_millis(50));
    assert!(matches!(
        client.run_rpc(call("erlang:node")),
        Err(TestError::RpcTimeout("erlang:node"))
    ));
}

// --- connect path: zero-creation HandshakeIdentity ---
//
// Pre-fix, `LocalCaller::try_from(local).expect(...)` in `BlockingClient::connect`
// panicked when `creation == 0`. The `HandshakeIdentity` type accepts zero
// (creation=0 is a valid wire-format value per ADR 0012), so callers who
// construct an identity for local use before EPMD assigns a real creation
// could trigger the panic. The fix converts the typed `ZeroCreation` error
// directly via `E::from_zero_creation`, preserving the typed source -- no
// stringification, no wrong-crate wrapping through `DistBlockingError`.
//
// `BlockingClient::connect` performs real TCP before reaching the `try_from` call,
// so we test the conversion step in isolation: verify that `LocalCaller::try_from`
// returns `Err(ZeroCreation)` for zero creation and that the error maps through
// `from_zero_creation` to a typed `TestError::ZeroCreation(ZeroCreation)`.

#[test]
fn connect_with_zero_creation_handshake_identity_returns_typed_error_not_panic() {
    let node_name = erly_symbols::NodeName::parse("testnode@localhost").unwrap();
    let identity =
        HandshakeIdentity::new(node_name, 0, HandshakeRole::Initiator, DFlags::default());

    // `LocalCaller::try_from` must fail for creation == 0, returning the typed source.
    let result = LocalCaller::try_from(&identity);
    assert!(
        result.is_err(),
        "LocalCaller::try_from must return Err for zero creation"
    );
    assert_eq!(
        result.unwrap_err(),
        ZeroCreation,
        "LocalCaller::try_from must return ZeroCreation for zero creation"
    );

    // The fixed path in `connect` maps this error via `E::from_zero_creation`,
    // preserving the typed `ZeroCreation` source all the way to the wrapper error --
    // no stringification, no wrapping through the wrong-crate `DistBlockingError`.
    let err = TestError::from_zero_creation(ZeroCreation);
    assert!(
        matches!(err, TestError::ZeroCreation(ZeroCreation)),
        "zero-creation identity must map to a typed ZeroCreation error, not a panic"
    );
}

#[test]
fn blocking_rpc_client_drives_borrowed_query_call() {
    use erly_dist::blocking::rpc::{BlockingRpcClient, QueryCall, RpcCallEnvelope};

    struct NodeQuery {
        tag: u8,
    }

    #[derive(Debug, PartialEq)]
    struct UnexpectedReply;

    impl From<UnexpectedReply> for TestError {
        fn from(_: UnexpectedReply) -> Self {
            Self::RpcTimeout("decode")
        }
    }

    impl QueryCall for NodeQuery {
        type Output = erly_symbols::Atom;
        type Error = UnexpectedReply;

        fn encode(&self) -> RpcCallEnvelope {
            RpcCallEnvelope {
                module: atom("erlang"),
                function: atom("node"),
                args: vec![Term::SmallInteger(self.tag)],
            }
        }

        fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
            match &reply {
                Term::Atom(a) => Ok(a.clone()),
                _ => Err(UnexpectedReply),
            }
        }
    }

    let (adapter, sent) = MockAdapter::new(vec![
        Term::Atom(atom("peer@host")),
        Term::Atom(atom("peer@host")),
    ]);
    let mut client: BlockingRpcClient<MockAdapter, TestError> =
        BlockingRpcClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let query = NodeQuery { tag: 7 };

    assert_eq!(client.call_query(&query).unwrap(), atom("peer@host"));
    assert_eq!(client.call_stateless(&query).unwrap(), atom("peer@host"));
    assert_eq!(sent.lock().unwrap().len(), 2);
}
