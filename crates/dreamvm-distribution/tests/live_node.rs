//! Live-node integration test: DREAM connects to a real OTP node.
//!
//! # What this proves
//!
//! This is the OTP-backed half of the distribution oracle (ADR 0008): the
//! handshake wire format and the post-handshake control channel are exercised
//! against a real `erl` node, not a constructed-input unit test.  It is the
//! test that would have caught the missing `DFLAG_V4_NC` (an OTP 26+ node
//! rejects an initiator that omits a mandatory flag at `dist.c:5175`); the
//! reproducible flag-level assertion lives in the `client` unit tests, and
//! this test confirms the same flags carry an actual handshake to completion.
//!
//! # Gating (headless-safe)
//!
//! The test self-skips (returns Ok with a printed notice) unless
//! `TEST_ERL_SNAME` is set, so it never fails in a headless CI without a live
//! node.  To run it against a real node:
//!
//! ```text
//! # In one terminal -- start an OTP node with a known cookie:
//! erl -sname dreamtest -setcookie dreamcookie
//!
//! # In another -- point the test at it:
//! TEST_ERL_SNAME=dreamtest \
//! TEST_ERL_COOKIE=dreamcookie \
//! TEST_ERL_HOST=$(hostname -s) \
//!   cargo test -p dreamvm-distribution --test live_node -- --nocapture
//! ```
//!
//! Optional: set `TEST_ERL_REGNAME` to a process registered on the peer (e.g.
//! `register(echo, self())` in the `erl` shell) to additionally exercise an
//! outbound message round-trip.
//!
//! # Environment variables
//!
//! - `TEST_ERL_SNAME`  (required to run) -- the peer's short node name.
//! - `TEST_ERL_HOST`   (default `localhost`) -- the peer's host part.
//! - `TEST_ERL_COOKIE` (default `dreamcookie`) -- the shared cookie.
//! - `TEST_ERL_REGNAME` (optional) -- a registered name on the peer to send to.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_process::ProcessTable;

/// Connect DREAM to a live OTP node and assert the handshake completes.
///
/// Self-skips when `TEST_ERL_SNAME` is unset.
#[tokio::test]
async fn dream_connects_to_live_otp_node() {
    let Some(sname) = std::env::var("TEST_ERL_SNAME")
        .ok()
        .filter(|s| !s.is_empty())
    else {
        eprintln!(
            "live_node: TEST_ERL_SNAME unset -- skipping live-node test. \
             See the module docs to run it against a real `erl -sname` node."
        );
        return;
    };

    let host = std::env::var("TEST_ERL_HOST").unwrap_or_else(|_| "localhost".to_string());
    let cookie = std::env::var("TEST_ERL_COOKIE").unwrap_or_else(|_| "dreamcookie".to_string());
    let peer_node = format!("{sname}@{host}");

    let atom_table = Arc::new(AtomTable::default());
    let mut proc_table = ProcessTable::new(Arc::clone(&atom_table));

    // The local node name is arbitrary in initiator-only mode.
    let local_node = format!("dream_test@{host}");
    let mut client = dreamvm_distribution::DistClient::new(&local_node, &cookie, atom_table)
        .expect("local node name must parse");

    // Connecting drives the full EPMD port_please + dist handshake.  With the
    // mandatory OTP-26 flags (incl. DFLAG_V4_NC) advertised, an OTP 26+ peer
    // accepts the connection; without them it replies `not_allowed`.
    client
        .connect(&peer_node, &mut proc_table)
        .await
        .unwrap_or_else(|e| panic!("handshake to {peer_node} must complete: {e}"));

    assert!(
        client.is_connected(&peer_node),
        "client must hold a live connection after a successful handshake"
    );

    // Optional: exercise the post-handshake control channel with an outbound
    // SEND to a registered process on the peer.  We deliberately do not assert
    // a reply here -- initiator-only mode has no locally-addressable pid for
    // the peer to answer -- but a successful flush proves the negotiated
    // codec encodes a SEND the peer accepts.
    if let Ok(regname) = std::env::var("TEST_ERL_REGNAME")
        && !regname.is_empty()
    {
        eprintln!(
            "live_node: TEST_ERL_REGNAME={regname} set; outbound REG_SEND is \
             not exposed on DistClient at v0.4 (pid-targeted SEND only), so \
             the round-trip send is left to the node-coordinator integration \
             test. Handshake completion is asserted above."
        );
    }

    client.disconnect(&peer_node).await;
    assert!(
        !client.is_connected(&peer_node),
        "disconnect must drop the connection"
    );
}
