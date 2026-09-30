//! Source-free async PG client query, concurrency, timeout and closure contracts.

use std::fmt;
use std::time::Duration;
use dreamvm_bif_pg::PgScope;
use erly_erldist::EnqueueError;
use erly_erldist_tokio::{AsyncAdapter, DFlags, DistEvent, DistMessage};
use erly_etf::Term as EtfTerm;
use erly_otp_harness::mock::extract_alias;
use erly_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_pg_tokio::{PgClient, PgClientError};
use erly_symbols::{Atom as ErlAtom, Pid as ErlPid};

fn etf_atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(ErlAtom::from_utf8(name.as_bytes()).expect("test atom"))
}

fn make_erl_pid() -> ErlPid {
    let node = ErlAtom::from_utf8(b"nonode@nohost").expect("test atom");
    ErlPid::new(node, 0, 0, 1)
}

fn proper_etf_list(elems: Vec<EtfTerm>) -> EtfTerm {
    if elems.is_empty() {
        EtfTerm::Nil
    } else {
        EtfTerm::List {
            elements: elems,
            tail: Box::new(EtfTerm::Nil),
        }
    }
}

fn build_live_client(replies: Vec<EtfTerm>) -> PgClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    PgClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

#[derive(Debug)]
struct ControlledAdapterError;

impl fmt::Display for ControlledAdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("controlled adapter reply channel closed")
    }
}

impl std::error::Error for ControlledAdapterError {}

/// Adapter whose requests and replies are controlled independently by the
/// test. Unlike the canned mock, it retains every request alias so replies can
/// be delivered out of order.
struct ControlledAdapter {
    requests: tokio::sync::mpsc::UnboundedSender<DistMessage>,
    replies: tokio::sync::mpsc::UnboundedReceiver<DistEvent>,
}

impl AsyncAdapter for ControlledAdapter {
    type Error = ControlledAdapterError;

    async fn send(&mut self, message: DistMessage) -> Result<(), Self::Error> {
        self.requests
            .send(message)
            .map_err(|_| ControlledAdapterError)
    }

    /// The outbound seam is an unbounded channel, so queueing is the same
    /// operation as sending minus the await. The only failure mode is a
    /// dropped receiver, which is a dead connection rather than backpressure,
    /// so it maps to `Fatal`; `BufferFull` is unreachable for an unbounded
    /// queue.
    fn enqueue(&mut self, message: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
        self.requests
            .send(message)
            .map_err(|_| EnqueueError::Fatal(ControlledAdapterError))
    }

    /// Nothing is ever buffered: `enqueue` hands the message straight to the
    /// channel, so there is never a residual to push.
    fn try_flush(&mut self) -> Result<usize, Self::Error> {
        Ok(0)
    }

    /// Always zero, for the same reason `try_flush` always flushes nothing.
    fn pending_write_bytes(&self) -> usize {
        0
    }

    async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
        self.replies
            .recv()
            .await
            .map(|event| vec![event])
            .ok_or(ControlledAdapterError)
    }

    fn negotiated_flags(&self) -> DFlags {
        DFlags::default()
    }
}

fn controlled_adapter() -> (
    ControlledAdapter,
    tokio::sync::mpsc::UnboundedReceiver<DistMessage>,
    tokio::sync::mpsc::UnboundedSender<DistEvent>,
) {
    let (request_tx, request_rx) = tokio::sync::mpsc::unbounded_channel();
    let (reply_tx, reply_rx) = tokio::sync::mpsc::unbounded_channel();
    (
        ControlledAdapter {
            requests: request_tx,
            replies: reply_rx,
        },
        request_rx,
        reply_tx,
    )
}

fn reply_to(request: &DistMessage, reply: EtfTerm) -> DistEvent {
    let (alias, from) = extract_alias(request).expect("RPC request carries an alias reply tag");
    let tag = EtfTerm::List {
        elements: vec![etf_atom("alias")],
        tail: Box::new(EtfTerm::Reference(alias.clone())),
    };
    DistEvent::Message(Box::new(DistMessage::AliasSend {
        from,
        alias,
        message: EtfTerm::Tuple(vec![tag, reply]),
        trace_token: None,
    }))
}

/// `which_groups` round-trips through MockAsyncAdapter, returning the
/// group names as `EtfTerm` values. Mirrors the erly-pg-tokio test but
/// verifies the connection is usable from within the dreamvm-bif-pg scope.
#[tokio::test]
async fn scope_any_which_groups_empty_reply() {
    use erly_symbols::Atom as ErlAtom;
    let client = build_live_client(vec![EtfTerm::Nil]);
    let (adapter, _sent) = MockAsyncAdapter::new(vec![EtfTerm::Nil]);
    let client2 = PgClient::with_adapter(adapter, mock_rpc(), mock_peer_info());

    let scope_atom = ErlAtom::from_utf8(b"pg").expect("test atom");
    let groups = client2
        .which_groups(scope_atom)
        .await
        .expect("which_groups");
    assert!(
        groups.is_empty(),
        "empty reply should yield empty group list"
    );
    let _ = client; // drop to silence unused warning
}

/// `which_groups` with two group names returns both.
#[tokio::test]
async fn scope_any_which_groups_two_groups() {
    let reply = proper_etf_list(vec![etf_atom("workers"), etf_atom("managers")]);
    let (adapter, _sent) = MockAsyncAdapter::new(vec![reply]);
    let client = PgClient::with_adapter(adapter, mock_rpc(), mock_peer_info());

    let scope_atom = ErlAtom::from_utf8(b"pg").expect("test atom");
    let groups = client.which_groups(scope_atom).await.expect("which_groups");
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0], etf_atom("workers"));
    assert_eq!(groups[1], etf_atom("managers"));
}

/// `get_members` round-trips through MockAsyncAdapter with a single pid.
#[tokio::test]
async fn scope_any_get_members_one_pid() {
    let pid = make_erl_pid();
    let reply = proper_etf_list(vec![EtfTerm::Pid(pid.clone())]);
    let (adapter, _sent) = MockAsyncAdapter::new(vec![reply]);
    let client = PgClient::with_adapter(adapter, mock_rpc(), mock_peer_info());

    let scope_atom = ErlAtom::from_utf8(b"pg").expect("test atom");
    let group = EtfTerm::Atom(ErlAtom::from_utf8(b"workers").expect("test atom"));
    let pids = client
        .get_members(scope_atom, group)
        .await
        .expect("get_members");
    assert_eq!(pids.len(), 1);
    assert_eq!(pids[0], pid);
}

/// `get_local_members` round-trips through MockAsyncAdapter and returns empty.
#[tokio::test]
async fn scope_any_get_local_members_empty() {
    let (adapter, _sent) = MockAsyncAdapter::new(vec![EtfTerm::Nil]);
    let client = PgClient::with_adapter(adapter, mock_rpc(), mock_peer_info());

    let scope_atom = ErlAtom::from_utf8(b"pg").expect("test atom");
    let group = EtfTerm::Atom(ErlAtom::from_utf8(b"workers").expect("test atom"));
    let pids = client
        .get_local_members(scope_atom, group)
        .await
        .expect("get_local_members");
    assert!(pids.is_empty());
}

/// Sharing a scope does not serialize complete network round trips. The
/// second request reaches the adapter while the first is still unanswered,
/// and its reply can complete first.
#[tokio::test]
async fn shared_scope_allows_independent_in_flight_queries() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PgScope<ControlledAdapter>>();

    let (adapter, mut requests, replies) = controlled_adapter();
    let client = PgClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let scope = PgScope::with_adapter(client);
    let scope_atom = ErlAtom::from_utf8(b"pg").expect("test atom");

    let first_scope = scope.clone();
    let first_atom = scope_atom.clone();
    let first = tokio::spawn(async move { first_scope.which_groups(first_atom).await });
    let first_request = tokio::time::timeout(Duration::from_secs(1), requests.recv())
        .await
        .expect("first request should reach the adapter")
        .expect("request channel remains open");

    let second_scope = scope.clone();
    let second = tokio::spawn(async move { second_scope.which_groups(scope_atom).await });
    let second_request = tokio::time::timeout(Duration::from_secs(1), requests.recv())
        .await
        .expect("second request should not wait for the first reply")
        .expect("request channel remains open");

    replies
        .send(reply_to(
            &second_request,
            proper_etf_list(vec![etf_atom("second")]),
        ))
        .expect("driver remains open");
    let second_groups = tokio::time::timeout(Duration::from_secs(1), second)
        .await
        .expect("second query should complete first")
        .expect("second query task should not panic")
        .expect("second query should succeed");
    assert_eq!(second_groups, vec![etf_atom("second")]);
    assert!(
        !first.is_finished(),
        "first query must remain pending until its own reply arrives"
    );

    replies
        .send(reply_to(
            &first_request,
            proper_etf_list(vec![etf_atom("first")]),
        ))
        .expect("driver remains open");
    let first_groups = tokio::time::timeout(Duration::from_secs(1), first)
        .await
        .expect("first query should complete after its reply")
        .expect("first query task should not panic")
        .expect("first query should succeed");
    assert_eq!(first_groups, vec![etf_atom("first")]);
}

/// Wrapping the client in a shared scope preserves the client's per-call
/// timeout behavior.
#[tokio::test]
async fn shared_scope_preserves_rpc_timeout() {
    let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
    let mut client = PgClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    client.set_rpc_timeout(Duration::from_millis(20));
    let scope = PgScope::with_adapter(client);

    let err = scope
        .which_groups(ErlAtom::from_utf8(b"pg").expect("test atom"))
        .await
        .expect_err("missing reply should time out");
    assert!(
        matches!(err, PgClientError::RpcTimeout { .. }),
        "expected RpcTimeout, got {err:?}"
    );
}

/// Adapter closure still resolves an in-flight query as node-down through the
/// shared scope.
#[tokio::test]
async fn shared_scope_preserves_connection_close() {
    let (adapter, _sent) = MockAsyncAdapter::dropping_after_send();
    let client = PgClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let scope = PgScope::with_adapter(client);

    let err = scope
        .which_groups(ErlAtom::from_utf8(b"pg").expect("test atom"))
        .await
        .expect_err("closed connection should fail");
    assert!(
        matches!(err, PgClientError::NodeDown { .. }),
        "expected NodeDown, got {err:?}"
    );
}
