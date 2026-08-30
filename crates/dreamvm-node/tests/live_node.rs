//! Live-node integration test: `DreamNode` against a real OTP node.
//!
//! # What this proves
//!
//! This is the node-coordinator half of the distribution oracle (ADR 0008).
//! `dreamvm-distribution`'s `live_node` test proves the handshake and the
//! outbound control channel; this test proves the *coordinator* wiring:
//! `DreamNode::connect` establishes the peer connection through the pool, a
//! `DreamNode::poll_all` drives the receive loop so an inbound REG_SEND from
//! the peer reaches the runtime boundary. The default composition resolves the
//! name through `ProcessTable` and delivers to a local mailbox. The selected
//! composition retains the exact registered name and message in the typed
//! distribution FIFO for scheduler-owned resolution.
//!
//! This test exercises the full wire path against a real peer rather than a
//! constructed `DistMessage`.
//!
//! # Gating (headless-safe)
//!
//! The test self-skips (returns without failing) unless `TEST_ERL_SNAME` is
//! set, so it never fails in a headless CI without a live node.  To run it
//! against a real node:
//!
//! ```text
//! # In one terminal -- start an OTP node and register a sender:
//! erl -sname dreamtest -setcookie dreamcookie
//! % then, to drive an inbound REG_SEND to DREAM's registered `echo` process:
//! % {echo, 'dream_node_test@HOST'} ! {hello, self()}.
//!
//! # In another -- point the test at it:
//! TEST_ERL_SNAME=dreamtest \
//! TEST_ERL_COOKIE=dreamcookie \
//! TEST_ERL_HOST=$(hostname -s) \
//!   cargo test -p dreamvm-node --test live_node -- --nocapture
//! ```
//!
//! # Environment variables
//!
//! - `TEST_ERL_SNAME`  (required to run) -- the peer's short node name.
//! - `TEST_ERL_HOST`   (default `localhost`) -- the peer's host part.
//! - `TEST_ERL_COOKIE` (default `dreamcookie`) -- the shared cookie.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_distribution::apply_events_to_table;
use dreamvm_node::DreamNode;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::{ProcessTable, SpawnOpts};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::DistEvent as DreamDistEvent;
use dreamvm_resources::DistInbox;

/// Connect `DreamNode` to a live OTP node, register a local name, and drive the
/// receive loop.  Self-skips when `TEST_ERL_SNAME` is unset.
#[tokio::test]
async fn dream_node_connects_and_routes_reg_send() {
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let mut proc_table = ProcessTable::new(Arc::clone(&atom_table));

    // Register a local process under the name `echo` in the shared name table.
    // The OTP peer can target it with `{echo, 'dream_node_test@HOST'} ! Msg`.
    let local_node = format!("dream_node_test@{host}");
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let echo_pid = proc_table.spawn(SpawnOpts::default());
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let echo_name = atom_table.intern("echo").expect("intern echo");
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    proc_table
        .register_name(echo_name, echo_pid.clone())
        .expect("register echo name");

    let mut node = DreamNode::start(
        erly_symbols::NodeName::parse(&local_node).unwrap(),
        &cookie,
        Arc::clone(&atom_table),
    )
    .expect("local node name must parse");

    // Connecting drives the full EPMD port_please + dist handshake through the
    // coordinator's pool.
    let peer_node = erly_symbols::NodeName::parse(&peer_node).unwrap();
    node.connect(&peer_node)
        .await
        .unwrap_or_else(|e| panic!("handshake to {peer_node} must complete: {e}"));
    assert!(
        node.is_connected(&peer_node),
        "coordinator pool must hold a live connection after the handshake"
    );

    // Drive the receive loop. Without the peer sending anything this routes
    // zero messages. With an inbound REG_SEND to `echo`, default resolves the
    // name against ProcessTable and delivers to the mailbox while selected
    // retains the typed event for the scheduler. We poll a few times to give a
    // manually-driven peer send time to arrive, then report what landed.
    //
    // Chunk-3b: poll_all pushes to inbox; drain+apply delivers to proc_table.
    let (tx, rx) = DistInbox::new_in_domain(dreamvm_term::VmIdentityDomain::new());
    let mut routed = 0usize;
    #[cfg(feature = "term-heap-kernel-migration")]
    let mut selected_reg_sends = 0usize;
    for _ in 0..5 {
        routed += node
            .poll_all(&tx)
            .await
            .expect("poll_all must not error against a live peer");
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            apply_events_to_table(rx.drain(), &mut proc_table, &atom_table);
            if !proc_table
                .get(&echo_pid)
                .map(|p| p.inbox.message_is_empty())
                .unwrap_or(true)
            {
                break;
            }
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            while let Some(event) = rx.take_front() {
                if let DreamDistEvent::RegSend { to_name, message } = event {
                    assert_eq!(to_name, "echo");
                    drop(message);
                    selected_reg_sends += 1;
                }
            }
            if selected_reg_sends != 0 {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    eprintln!(
        "live_node: routed {routed} message(s); echo mailbox depth = {}",
        proc_table
            .get(&echo_pid)
            .map(|p| p.inbox.message_len())
            .unwrap_or(0)
    );
    #[cfg(feature = "term-heap-kernel-migration")]
    eprintln!(
        "live_node: routed {routed} message(s); typed echo REG_SEND count = \
         {selected_reg_sends}"
    );

    node.disconnect(&peer_node).await;
    assert!(
        !node.is_connected(&peer_node),
        "disconnect must drop the connection from the pool"
    );
}
