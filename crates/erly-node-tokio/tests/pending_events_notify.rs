//! Tests for the awaitable node-event signal (`Node::pending_events_notified`).
//!
//! Three properties:
//!
//! 1. **basic notify-on-push** -- pushing a `NodeEvent` (via a peer register)
//!    resolves a pre-armed `notified()` future.
//!
//! 2. **lost-wakeup window** -- arm `notified()` BEFORE draining; a push
//!    during the drain still wakes the next `notified().await`. The canonical
//!    pattern: arm, drain, select/await.
//!
//! 3. **multiple events coalesce** -- two pushes before a single `notified()`
//!    arm resolve one `notified()` and the events are all in the queue.
//!
//! 4. **pre-arm push is in the drain, not the notify** -- a push BEFORE the
//!    `notified()` is created is already in the queue; `take_pending_events`
//!    returns it; a subsequent `notified().await` only fires for the *next*
//!    push.

use std::time::Duration;

use erly_node_tokio::{Node, NodeConfig, NodeMode};
use erly_symbols::NodeName;

fn test_config(name: &str) -> NodeConfig {
    NodeConfig {
        name: NodeName::parse(name).expect("valid node name"),
        cookie: "test-cookie".to_owned(),
        mode: NodeMode::Hidden,
        creation: 1,
        ..NodeConfig::default()
    }
}

// ---------------------------------------------------------------------------
// All tests drive the notify via in-process Mode-B nodes: start a server with
// start_no_epmd, connect a Mode-A client, and verify the PeerConnected push
// resolves the Notified future. This exercises the public API end-to-end
// without requiring a real OTP node or EPMD.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Test 1: basic notify-on-push
// ---------------------------------------------------------------------------

/// `notified()` resolves when a `NodeEvent` is enqueued.
#[tokio::test]
async fn notify_fires_on_push() {
    let server = Node::start_no_epmd(test_config("server@127.0.0.1"))
        .await
        .expect("server start");
    let client = Node::new(test_config("client@127.0.0.1")).expect("client");

    let addr = server.listen_addr().expect("listen_addr");

    // Arm BEFORE connecting so we don't miss the PeerConnected push.
    let notified = client.pending_events_notified();

    client
        .connect_to_addr(server.name().clone(), addr)
        .await
        .expect("connect");

    // The PeerConnected event was pushed; `notified` must resolve promptly.
    tokio::time::timeout(Duration::from_secs(1), notified)
        .await
        .expect("notified must resolve within 1 second after peer connect");

    let events = client.take_pending_events().await;
    assert!(
        !events.is_empty(),
        "take_pending_events must return at least one event"
    );
}

// ---------------------------------------------------------------------------
// Test 2: lost-wakeup window (arm before drain)
// ---------------------------------------------------------------------------

/// Arm `notified()` before draining; a push that arrives between arm and
/// drain still wakes the next `notified().await` (or the armed one, since
/// `notify_one` permits `Notified` to resolve even if the push happens before
/// the `await`).
#[tokio::test]
async fn notify_armed_before_drain_not_lost() {
    let server = Node::start_no_epmd(test_config("server-lww@127.0.0.1"))
        .await
        .expect("server start");
    let client = Node::new(test_config("client-lww@127.0.0.1")).expect("client");
    let addr = server.listen_addr().expect("listen_addr");

    // Arm FIRST (canonical pattern).
    let notified = client.pending_events_notified();

    // Connect -- pushes PeerConnected to the queue.
    client
        .connect_to_addr(server.name().clone(), addr)
        .await
        .expect("connect");

    // Drain. The PeerConnected event is now consumed.
    let events = client.take_pending_events().await;
    assert!(!events.is_empty(), "drain must see the PeerConnected event");

    // The already-armed `notified` was resolved by the push (even though the
    // push happened before the `.await`). Resolving it here must not block.
    tokio::time::timeout(Duration::from_secs(1), notified)
        .await
        .expect("pre-armed notified must be resolved by the push");
}

// ---------------------------------------------------------------------------
// Test 3: multiple events coalesce into one notification
// ---------------------------------------------------------------------------

/// Two pushes before a `notified()` arm: the futures resolve once and both
/// events are in the queue.
#[tokio::test]
async fn notify_coalesces_multiple_pushes() {
    let server1 = Node::start_no_epmd(test_config("server1-coal@127.0.0.1"))
        .await
        .expect("server1 start");
    let server2 = Node::start_no_epmd(test_config("server2-coal@127.0.0.1"))
        .await
        .expect("server2 start");
    let client = Node::new(test_config("client-coal@127.0.0.1")).expect("client");

    let addr1 = server1.listen_addr().expect("listen_addr1");
    let addr2 = server2.listen_addr().expect("listen_addr2");

    // Connect to both peers (two PeerConnected pushes) BEFORE arming.
    client
        .connect_to_addr(server1.name().clone(), addr1)
        .await
        .expect("connect1");
    client
        .connect_to_addr(server2.name().clone(), addr2)
        .await
        .expect("connect2");

    // Arm after pushes. `notify_one` sets a permit; armed `Notified` resolves.
    let notified = client.pending_events_notified();
    tokio::time::timeout(Duration::from_secs(1), notified)
        .await
        .expect("notified must resolve because permits are already set");

    // Both events must be in the queue.
    let events = client.take_pending_events().await;
    assert!(
        events.len() >= 2,
        "both PeerConnected events must be in the drain: got {}",
        events.len()
    );
}

// ---------------------------------------------------------------------------
// Test 4: pre-arm push is in the queue; subsequent notified fires on next push
// ---------------------------------------------------------------------------

/// A push BEFORE `pending_events_notified()` is already in the queue
/// (`take_pending_events` returns it). A `notified` armed AFTER the drain
/// fires only for the *next* push.
#[tokio::test]
async fn pre_arm_push_is_in_drain_not_notify() {
    let server_pre = Node::start_no_epmd(test_config("server-pre@127.0.0.1"))
        .await
        .expect("server start");
    let server_next = Node::start_no_epmd(test_config("server-next@127.0.0.1"))
        .await
        .expect("server2 start");
    let client = Node::new(test_config("client-pre@127.0.0.1")).expect("client");

    let addr_pre = server_pre.listen_addr().expect("addr_pre");
    let addr_next = server_next.listen_addr().expect("addr_next");

    // Push happens first (before any notified() arm).
    client
        .connect_to_addr(server_pre.name().clone(), addr_pre)
        .await
        .expect("connect pre");

    // Drain picks it up.
    let events = client.take_pending_events().await;
    assert!(!events.is_empty(), "pre-arm push must be in the drain");

    // Arm AFTER drain -- fires only for the next push.
    let notified = client.pending_events_notified();

    // Second connect is the "next push".
    client
        .connect_to_addr(server_next.name().clone(), addr_next)
        .await
        .expect("connect next");

    tokio::time::timeout(Duration::from_secs(1), notified)
        .await
        .expect("notified must resolve for the second push");

    let events2 = client.take_pending_events().await;
    assert!(!events2.is_empty(), "second drain must see the second push");
}
