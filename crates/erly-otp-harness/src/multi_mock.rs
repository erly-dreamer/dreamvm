//! Multi-peer mock factory for pool-consumer tests.
//!
//! [`MultiMockAdapter`] builds N peer-distinct [`MockAdapter`] instances
//! in one call, each with its own independent recording buffer and scripting
//! modes. A parallel `HashMap<PeerInfo, Rc<RefCell<Vec<DistMessage>>>>` index
//! lets tests look up per-peer sends by peer identity rather than by Vec slot.
//!
//! Intended consumer: `erly-dist-pool-blocking`'s pool tests, which need to
//! drive N peers in one test, each scriptable independently, and inspect per-
//! peer traffic by peer name after the test runs.
//!
//! ## Design
//!
//! Each yielded `MockAdapter` owns its own `sent` buffer (the existing per-
//! adapter recording path is unchanged). `MultiMockAdapter` keeps a parallel
//! `HashMap` whose values are `Rc` clones pointing at the same buffers.
//! `sent_for(&peer)` looks up the map and returns a clone of the `Rc`, so the
//! caller can inspect the buffer without indexing into the `adapters` vec.
//!
//! Individual adapters default to `MockAdapter::new(vec![])` (record sends,
//! no canned replies). To script a specific shape for one peer, call the
//! regular `MockAdapter` constructor methods directly and swap the adapter in
//! `self.adapters[i]` -- the replacement must share the same `Rc` that was
//! inserted into `sent_by_peer` at construction, or the keyed lookup will
//! point at a stale buffer.
//!
//! The simpler pattern for scripted-mode peers is to build a
//! `MockAdapter::closing()` / `MockAdapter::ticking()` / etc. separately and
//! give it to `MultiMockAdapter` via its constructor; future extensions can
//! add a `from_specs` constructor if the per-peer customisation use case
//! materialises.

use std::cell::RefCell;
use std::rc::Rc;

use erly_erldist::{DistMessage, PeerInfo};

use crate::mock::MockAdapter;

// ---------------------------------------------------------------------------
// MultiMockAdapter
// ---------------------------------------------------------------------------

/// Multi-peer mock factory for `erly-dist-pool-blocking` pool consumer tests.
///
/// Constructs N peer-distinct [`MockAdapter`] instances, one per [`PeerInfo`]
/// in the supplied list, plus a keyed index so tests can look up each peer's
/// recorded sends by identity rather than by Vec position.
///
/// Each adapter defaults to `MockAdapter::new(vec![])`: it records sends and
/// returns no canned replies. Tests that need a scripted shape (closing,
/// ticking, etc.) for a specific peer should replace that slot's adapter
/// after construction -- preserving the original `Rc` buffer, or accepting
/// that `sent_for` will point at the original (empty) buffer.
///
/// The simplest pool test flow:
///
/// ```ignore
/// use erly_otp_harness::mock::{MultiMockAdapter, mock_peer_info};
/// use erly_erldist::PeerInfo;
/// use erly_symbols::NodeName;
///
/// let peer_a = PeerInfo { name: NodeName::parse("a@host").unwrap(), creation: 1 };
/// let peer_b = PeerInfo { name: NodeName::parse("b@host").unwrap(), creation: 2 };
/// let multi = MultiMockAdapter::new(vec![peer_a.clone(), peer_b.clone()]);
///
/// // Drive each adapter independently via multi.adapters[i].
/// // After driving, inspect per-peer traffic:
/// let sent_a = multi.sent_for(&peer_a).unwrap();
/// let sent_b = multi.sent_for(&peer_b).unwrap();
/// ```
pub struct MultiMockAdapter {
    /// One adapter per peer, in the same order as the `peers` vec supplied
    /// to [`MultiMockAdapter::new`].
    pub adapters: Vec<MockAdapter>,
    /// Keyed index: `(PeerInfo, Rc<RefCell<Vec<DistMessage>>>)` pairs.
    ///
    /// `PeerInfo` does not implement `Hash`, so this is a `Vec` with
    /// linear-scan lookup via `PartialEq`. For the test-code sizes
    /// (typically 2-10 peers) this is negligible overhead.
    ///
    /// Each `Rc` points at the same buffer the corresponding adapter in
    /// `adapters` writes into on each `send` call.
    pub sent_by_peer: Vec<(PeerInfo, Rc<RefCell<Vec<DistMessage>>>)>,
}

impl MultiMockAdapter {
    /// Build N peer-distinct [`MockAdapter`] instances.
    ///
    /// For each [`PeerInfo`] in `peers`, constructs a
    /// `MockAdapter::new(vec![])` and inserts the peer's `sent` buffer
    /// into the keyed index. The resulting adapter vec is in the same
    /// order as `peers`.
    ///
    /// Duplicate peers (same `PeerInfo`) result in multiple entries in
    /// `sent_by_peer`; `sent_for` returns the first match. Each adapter
    /// in `adapters` still has its own independent buffer. Callers should
    /// supply distinct peers to avoid ambiguity.
    pub fn new(peers: Vec<PeerInfo>) -> Self {
        let mut adapters = Vec::with_capacity(peers.len());
        let mut sent_by_peer = Vec::with_capacity(peers.len());
        for peer in peers {
            let (adapter, sent) = MockAdapter::new(vec![]);
            sent_by_peer.push((peer, sent));
            adapters.push(adapter);
        }
        Self {
            adapters,
            sent_by_peer,
        }
    }

    /// Return a clone of the recording-buffer `Rc` for `peer`, or `None`
    /// if `peer` was not in the original `peers` list.
    ///
    /// The returned `Rc<RefCell<Vec<DistMessage>>>` points at the same
    /// buffer the corresponding adapter writes into on each `send` call.
    /// Callers can `borrow()` the inner `Vec` to inspect recorded messages
    /// after driving the test.
    pub fn sent_for(&self, peer: &PeerInfo) -> Option<Rc<RefCell<Vec<DistMessage>>>> {
        self.sent_by_peer
            .iter()
            .find(|(p, _)| p == peer)
            .map(|(_, rc)| rc.clone())
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use erly_erldist::{DistMessage, PeerInfo};
    use erly_erldist_blocking::Adapter;
    use erly_etf::Term;
    use erly_symbols::NodeName;

    use crate::mock::atom;

    use super::MultiMockAdapter;

    const NO_WAIT: Duration = Duration::ZERO;

    fn make_peer(name: &str, creation: u32) -> PeerInfo {
        PeerInfo {
            name: NodeName::parse(name).expect("valid node name"),
            creation,
        }
    }

    /// Build a simple `DistMessage::RegSend` with a given atom payload for
    /// sending through a MockAdapter. Uses `atom("unused_from")` as the
    /// sender; the recording path does not inspect the from field.
    fn reg_send_msg(payload_atom: &str) -> DistMessage {
        DistMessage::RegSend {
            from: erly_symbols::Pid::new(atom("nonode@nohost"), 0, 0, 1),
            to_name: atom("server"),
            message: Term::Atom(atom(payload_atom)),
            trace_token: None,
        }
    }

    // -----------------------------------------------------------------------
    // Per-peer recording
    // -----------------------------------------------------------------------

    #[test]
    fn each_peer_adapter_records_its_own_sends_independently() {
        let peer_a = make_peer("a@127.0.0.1", 1);
        let peer_b = make_peer("b@127.0.0.1", 2);
        let peer_c = make_peer("c@127.0.0.1", 3);

        let mut multi = MultiMockAdapter::new(vec![peer_a.clone(), peer_b.clone(), peer_c.clone()]);

        // Send a distinct message through each adapter.
        let msg_a = reg_send_msg("from_a");
        let msg_b = reg_send_msg("from_b");
        let msg_c = reg_send_msg("from_c");
        multi.adapters[0].send(msg_a).expect("send to peer_a ok");
        multi.adapters[1].send(msg_b).expect("send to peer_b ok");
        multi.adapters[2].send(msg_c).expect("send to peer_c ok");

        // Each peer's buffer holds exactly one message.
        let buf_a = multi.sent_for(&peer_a).expect("peer_a in index");
        let buf_b = multi.sent_for(&peer_b).expect("peer_b in index");
        let buf_c = multi.sent_for(&peer_c).expect("peer_c in index");

        assert_eq!(
            buf_a.borrow().len(),
            1,
            "peer_a should have 1 recorded send"
        );
        assert_eq!(
            buf_b.borrow().len(),
            1,
            "peer_b should have 1 recorded send"
        );
        assert_eq!(
            buf_c.borrow().len(),
            1,
            "peer_c should have 1 recorded send"
        );

        // The message payloads are the right ones.
        match &buf_a.borrow()[0] {
            DistMessage::RegSend { message, .. } => {
                assert_eq!(
                    *message,
                    Term::Atom(atom("from_a")),
                    "peer_a message mismatch"
                );
            }
            other => panic!("expected RegSend for peer_a, got {other:?}"),
        }
        match &buf_b.borrow()[0] {
            DistMessage::RegSend { message, .. } => {
                assert_eq!(
                    *message,
                    Term::Atom(atom("from_b")),
                    "peer_b message mismatch"
                );
            }
            other => panic!("expected RegSend for peer_b, got {other:?}"),
        }
        match &buf_c.borrow()[0] {
            DistMessage::RegSend { message, .. } => {
                assert_eq!(
                    *message,
                    Term::Atom(atom("from_c")),
                    "peer_c message mismatch"
                );
            }
            other => panic!("expected RegSend for peer_c, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // Cross-peer isolation
    // -----------------------------------------------------------------------

    #[test]
    fn sends_to_one_peer_do_not_appear_in_other_peer_buffers() {
        let peer_a = make_peer("a@127.0.0.1", 1);
        let peer_b = make_peer("b@127.0.0.1", 2);

        let mut multi = MultiMockAdapter::new(vec![peer_a.clone(), peer_b.clone()]);

        // Send two messages through peer_a's adapter, none through peer_b's.
        multi.adapters[0]
            .send(reg_send_msg("msg1"))
            .expect("send ok");
        multi.adapters[0]
            .send(reg_send_msg("msg2"))
            .expect("send ok");

        let buf_a = multi.sent_for(&peer_a).expect("peer_a in index");
        let buf_b = multi.sent_for(&peer_b).expect("peer_b in index");

        assert_eq!(
            buf_a.borrow().len(),
            2,
            "peer_a should have 2 recorded sends"
        );
        assert_eq!(
            buf_b.borrow().len(),
            0,
            "peer_b should have 0 recorded sends"
        );
    }

    // -----------------------------------------------------------------------
    // Unknown peer returns None
    // -----------------------------------------------------------------------

    #[test]
    fn sent_for_unknown_peer_returns_none() {
        let peer_a = make_peer("a@127.0.0.1", 1);
        let unknown = make_peer("unknown@127.0.0.1", 99);

        let multi = MultiMockAdapter::new(vec![peer_a]);

        assert!(
            multi.sent_for(&unknown).is_none(),
            "sent_for an unknown peer should return None"
        );
    }

    // -----------------------------------------------------------------------
    // Default adapter mode
    // -----------------------------------------------------------------------

    #[test]
    fn default_adapters_record_sends_and_return_no_replies() {
        let peer = make_peer("p@127.0.0.1", 5);
        let mut multi = MultiMockAdapter::new(vec![peer.clone()]);

        multi.adapters[0]
            .send(reg_send_msg("req"))
            .expect("send ok");
        // Default mode: no canned replies, so poll returns empty.
        let events = multi.adapters[0].poll(NO_WAIT).expect("poll ok");
        assert!(
            events.is_empty(),
            "default MockAdapter should return no events, got {events:?}"
        );

        // But the send was recorded.
        let buf = multi.sent_for(&peer).expect("peer in index");
        assert_eq!(buf.borrow().len(), 1, "expected one recorded send");
    }

    // -----------------------------------------------------------------------
    // Empty peer list
    // -----------------------------------------------------------------------

    #[test]
    fn empty_peer_list_produces_no_adapters() {
        let multi = MultiMockAdapter::new(vec![]);
        assert!(multi.adapters.is_empty(), "expected empty adapters vec");
        assert!(
            multi.sent_by_peer.is_empty(),
            "expected empty sent_by_peer map"
        );
    }
}
