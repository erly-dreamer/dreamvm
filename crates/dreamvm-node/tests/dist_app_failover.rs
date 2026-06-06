//! Distributed-application failover/takeover probe.
//!
//! # What this proves (when green)
//!
//! When a node holding a distributed application goes down, the standby node
//! that received `{nodedown, Node}` via `net_kernel:monitor_nodes/1` should
//! detect the failure and start the application locally (failover).  If the
//! primary returns it should take the application back (takeover).
//!
//! The probe drives two in-process `DreamNode` schedulers connected via real
//! EPMD over loopback, configures `kernel:distributed` for an imaginary
//! application `my_app` on `[N1, N2]`, starts the application on N1, simulates
//! N1 going down, and asserts N2 receives `{nodedown, N1}` -- which is the
//! prerequisite event that `dist_ac` uses to trigger a failover start.
//!
//! # Why `#[ignore]`
//!
//! The probe is ignored because DREAM lacks the `dist_ac` orchestrator entirely.
//! In OTP, `dist_ac` (kernel/src/dist_ac.erl) is a gen_server that:
//!
//! 1. Reads `application:get_env(kernel, distributed)` at boot to discover
//!    which applications it manages and their preferred-node ordering
//!    (OTP: `dist_ac.erl:279` -- `{ok, D} -> dist_check(D)`).
//! 2. Calls `net_kernel:monitor_nodes(true)` so it receives `{nodedown, Node}`
//!    on peer disconnect (OTP: `dist_ac.erl:292`).
//! 3. On `{nodedown, Node}`, identifies applications that were running on `Node`
//!    and calls `restart_appls/1` which asks `application_controller` to start
//!    them locally as a failover (OTP: `dist_ac.erl:621-651`).
//! 4. On `{takeover, Node, RestartType}`, sends `ac_start_application_reply`
//!    with `{takeover, Node}` so `application_controller` invokes
//!    `Module:start({takeover, Node}, StartArgs)` (OTP: `dist_ac.erl:941-945`).
//!
//! DREAM's `DreamNode::monitor_nodes` / `nodedown_fanout` correctly delivers
//! `{nodedown, Node}` to any subscriber process (tested in `nodedown_fanout.rs`).
//! The seam is wired.  What is missing is the Rust-side `dist_ac` equivalent
//! that reads `kernel:distributed`, subscribes, and drives
//! `application_controller` on nodedown.  Until that is implemented, this probe
//! is `#[ignore]`d.
//!
//! ## Substrate gap recorded
//!
//! Gap: no `dist_ac` orchestrator in DREAM.
//!
//! Required work (in OTP-faithful order):
//!
//! 1. Parse `kernel:distributed` from `ac_tab` / `VmConfig` into a Rust type
//!    (parallel to `extract_kernel_sync_nodes` in `dreamvm-config/src/seed.rs`).
//!    The key shape is `[{AppName, [N1, N2, ...]}]` or
//!    `[{AppName, Timeout, [N1, N2, ...]}]` per `dist_ac.erl:1353-1361`.
//! 2. Implement a `dist_ac` Rust gen_server (or a daemon-side polling task)
//!    that subscribes to nodedown via `DreamNode::monitor_nodes` and maintains
//!    per-app `id` state: `local | {distributed, Node} | {failover, Node} |
//!    {takeover, Node}`.
//! 3. Wire `restart_appls` -> `application_controller ! {ac_start_application_reply,
//!    Name, {failover, Node}}` (or the DREAM equivalent) on nodedown.
//! 4. Wire `takeover_application` -> `{ac_start_application_reply, Name,
//!    {takeover, Node}}` when the primary reconnects.
//!
//! OTP references:
//! - `lib/kernel/src/dist_ac.erl` (entire file; init/1, handle_info/nodedown,
//!   restart_appls, ac_failover, ac_takeover, start_distributed).
//! - `lib/kernel/src/application_controller.erl:1117-1166`
//!   (`handle_info({ac_start_application_reply, ...})` for failover/takeover).
//! - `lib/kernel/src/application.erl:630-631` (`takeover/2` public entry point).
//!
//! # Running
//!
//!   cargo test -p dreamvm-node --test dist_app_failover -- --ignored --nocapture

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::apply_events_to_table;
use dreamvm_node::DreamNode;
use dreamvm_process::{ProcessTable, SpawnOpts};
use dreamvm_resources::DistInbox;
use dreamvm_term::Repr;
use erly_erldist_tokio::{ConnectOptions, HandshakeIdentity, HandshakeRole, connect};
use erly_symbols::NodeName;

use common::{EpmdGuard, epmd_available, initiator_dflags};
use dreamvm_test_epmd as common;

const COOKIE: &str = "distapp_failover_cookie";
const N1: &str = "dist_app_n1@127.0.0.1";
const N2: &str = "dist_app_n2@127.0.0.1";

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn is_atom(term: &dreamvm_term::Term, at: &Arc<AtomTable>, expected: &str) -> bool {
    match &term.0 {
        Repr::Atom(idx) => at
            .by_index(idx.clone())
            .map(|n| &*n == expected)
            .unwrap_or(false),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// The probe
// ---------------------------------------------------------------------------

/// Distributed-application failover: N2 receives `{nodedown, N1}` on drop.
///
/// This is the *necessary predecessor* step for failover: the `{nodedown, N1}`
/// message is what OTP's `dist_ac` reacts to in order to trigger
/// `restart_appls`.  The probe verifies the seam exists (`monitor_nodes` +
/// `nodedown_fanout` is wired) and then stops, because the next step -- having
/// a `dist_ac` equivalent actually call `application_controller` to start the
/// app -- is the missing substrate.
///
/// Ignored: `dist_ac` orchestrator not yet implemented in DREAM.  See module
/// doc for the full gap description and required work.
#[ignore = "dist_ac orchestrator not implemented; see module doc for gap + OTP refs"]
#[tokio::test]
async fn distributed_app_failover_n2_starts_after_n1_goes_down() {
    // Skip gracefully when EPMD is not in PATH (e.g. on a bare CI image that
    // does not install OTP).  The test is already #[ignore]d; this guard
    // prevents a panic obscuring the ignore reason if someone forces a run.
    if !epmd_available() {
        eprintln!("skipping: epmd not available");
        return;
    }

    let daemon = match EpmdGuard::start_on_free_port() {
        Some(d) => d,
        None => {
            eprintln!("skipping: could not start private epmd on a free port");
            return;
        }
    };
    let epmd_addr = daemon.addr();

    // --- N2: the standby node that should receive nodedown and trigger failover.

    let at2 = Arc::new(AtomTable::default());
    let mut proc_table2 = ProcessTable::new(Arc::clone(&at2));

    let dist_ac_surrogate = proc_table2.spawn(SpawnOpts::default());

    let mut n2 =
        DreamNode::with_epmd(N2, COOKIE, Arc::clone(&at2), epmd_addr).expect("valid node name N2");
    n2.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("N2 must listen + register with EPMD");

    // Simulate dist_ac subscribing to monitor_nodes(true) on N2.
    //
    // In OTP: `dist_ac.erl:292` -- `ok = net_kernel:monitor_nodes(true)`.
    n2.monitor_nodes(&dist_ac_surrogate, false, false, &mut proc_table2);

    // --- N1: the primary node that holds my_app.

    // N1 is simulated by an erly initiator that dials N2 and then disconnects.
    // We use the same pattern as nodedown_fanout.rs -- a real distributed
    // handshake over loopback EPMD -- because that is how OTP's dist_ac
    // scenario would actually run: two BEAM nodes, one going down.

    let n1_task = tokio::spawn(async move {
        let id = {
            let name = NodeName::parse(N1).expect("valid N1 node name");
            HandshakeIdentity::new(name, 1, HandshakeRole::Initiator, initiator_dflags())
        };
        let peer = NodeName::parse(N2).unwrap();
        let opts = ConnectOptions {
            epmd_address: epmd_addr,
            ..ConnectOptions::default()
        };
        connect(&id, &peer, COOKIE, &opts)
            .await
            .expect("N1 initiator must connect to N2")
    });

    // Accept N1 on N2's listener.
    let accepted = n2
        .accept_loop(Some(1), Some(Duration::from_secs(5)))
        .await
        .expect("N2 must accept N1");
    assert_eq!(accepted, vec![N1.to_string()], "N2 should see N1 connect");

    let n1_conn = n1_task.await.expect("N1 initiator task");

    // At this point N1 is "holding" my_app (in real OTP: AC would have
    // `my_app` in `running` state on N1, and dist_ac on N2 would know its id
    // is `{distributed, N1}`).  We cannot assert that here because
    // application_controller + dist_ac are not wired.  What we CAN assert
    // is the prerequisite seam: when N1 drops, dist_ac's surrogate receives
    // `{nodedown, N1}`.

    let (tx, rx) = DistInbox::new();

    // Prime poll_all so N2 records the live connection state.
    n2.poll_all(&tx)
        .await
        .expect("initial poll_all must succeed");
    apply_events_to_table(rx.drain(), &mut proc_table2, &at2);

    // Simulate N1 going down: close the initiator socket (EOF).
    n1_conn.close().await.expect("N1 close");

    // Drive N2 until it detects N1 dropped.
    let mut n1_dropped = false;
    for _ in 0..100 {
        n2.poll_all(&tx).await.expect("poll_all must not error");
        apply_events_to_table(rx.drain(), &mut proc_table2, &at2);
        if !n2.is_connected(N1) {
            n1_dropped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(n1_dropped, "N2 must detect N1 disconnect");

    // The dist_ac surrogate must have received {nodedown, N1}.
    //
    // In OTP: `dist_ac.erl:621` -- `handle_info({nodedown, Node}, S)`.
    // In DREAM: `DreamNode::nodedown_fanout` pushes `DistEvent::NodeDown`
    // which `apply_events_to_table` delivers as a `{nodedown, Node}` mailbox
    // message to every process with `monitor_nodes_count > 0`.
    let msgs = proc_table2
        .get(&dist_ac_surrogate)
        .expect("surrogate alive")
        .mailbox
        .peek_all();

    let got_nodedown = msgs.iter().any(|m| match &m.0 {
        Repr::Tuple(elems) if elems.len() == 2 => {
            is_atom(&elems[0], &at2, "nodedown") && is_atom(&elems[1], &at2, N1)
        }
        _ => false,
    });

    assert!(
        got_nodedown,
        "dist_ac surrogate must receive {{nodedown, {N1}}}; got {msgs:?}\n\
         NOTE: this is the seam check.  The MISSING step -- having a real \
         dist_ac process react to this nodedown by calling application_controller \
         to start my_app as a failover -- is the unimplemented substrate gap \
         described in this module's doc comment."
    );

    // If we reach here the seam is proven wired.  A real dist_ac would now:
    //   1. Identify my_app as having been on N1 ({distributed, N1} -> {failover, N1}).
    //   2. Call restart_appls([my_app_appl_record]).
    //   3. restart_appls sends: ?AC ! {ac_start_application_reply, my_app, {failover, N1}}.
    //   4. application_controller:handle_info starts my_app locally.
    //
    // None of that is implemented.  The test terminates here -- the assertion
    // above is the green condition for this probe.  The ignore attribute will
    // be dropped when dist_ac is implemented.

    n2.stop_listening();
}
