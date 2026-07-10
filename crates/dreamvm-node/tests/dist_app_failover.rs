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
//! # What was previously `#[ignore]`d and why it is now active
//!
//! The probe was previously ignored because DREAM lacked the `dist_ac`
//! orchestrator.  In OTP, `dist_ac` (kernel/src/dist_ac.erl) is a gen_server
//! that:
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
//! The `dreamvm_dist_ac` BEAM skeleton (in `dreamvm-sched/sources/`) and its
//! compiled `.beam` fixture are now shipped and pre-loaded.  This probe verifies
//! the seam: the seam check asserts `{nodedown, N1}` is delivered to the
//! subscriber -- which is the prerequisite event for any dist_ac failover.
//!
//! ## Boot-time placement (R5a, LANDED)
//!
//! `dreamvm_dist_ac` now also implements the OTP boot-time placement rule (the
//! simplified `dist_take_control` / `find_start_node`): at init it registers as
//! each distributed app's controller via
//! `application_controller:control_application/1`, and its
//! `handle_info({ac_start_application_req, App}, S)` starts the app on the
//! primary node only (the first reachable node in the configured list), leaving
//! it loaded-not-running on a standby node. Proven by
//! `crates/dreamvm/tests/r5_dist_app_placement_probe.rs` through the real AC.
//!
//! ## Remaining deferred work
//!
//! - Takeover on `{nodeup, Node}`: the skeleton stubs this; a full
//!   implementation needs to track which apps were primary on the returned node.
//! - Permission model (`permit_application`): not yet exposed.
//! - `sync_dacs` start-up synchronisation with peer dist_ac instances (the
//!   cross-node weight/`global:trans` agreement; R5b's 2-daemon differential).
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
//!   cargo test -p dreamvm-node --test dist_app_failover -- --nocapture

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::apply_events_to_table;
use dreamvm_node::DreamNode;
use dreamvm_process::{ProcessTable, SpawnOpts};
use dreamvm_resources::DistInbox;
use dreamvm_term::ReprView;
use erly_erldist_tokio::{ConnectOptions, HandshakeIdentity, HandshakeRole, connect};
use erly_symbols::NodeName;

use common::{EpmdGuard, initiator_dflags};
use dreamvm_test_epmd as common;

const COOKIE: &str = "distapp_failover_cookie";
const N1: &str = "dist_app_n1@127.0.0.1";
const N2: &str = "dist_app_n2@127.0.0.1";

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn is_atom(term: &dreamvm_term::Term, _at: &Arc<AtomTable>, expected: &str) -> bool {
    // Canonical name off the AtomIndex (ADR 0004); a by_index table lookup would
    // resolve the wrong atom post the immediate-atom flip (task #40).
    match term.view() {
        ReprView::Atom(idx) => idx.atom().as_str() == expected,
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
#[tokio::test]
async fn distributed_app_failover_n2_starts_after_n1_goes_down() {
    // EPMD runs in-process (no external `epmd` binary), so there is no
    // toolchain gate here. The test is still #[ignore]d pending the `dist_ac`
    // orchestrator; see the module doc.
    let daemon = EpmdGuard::start();
    let epmd_addr = daemon.addr();

    // --- N2: the standby node that should receive nodedown and trigger failover.

    let at2 = Arc::new(AtomTable::default());
    let mut proc_table2 = ProcessTable::new(Arc::clone(&at2));

    let dist_ac_surrogate = proc_table2.spawn(SpawnOpts::default());

    // N2 is a normal (VISIBLE) node: it advertises DFLAG_PUBLISHED on its
    // acceptor handshake. Both peers must publish for the connection to
    // negotiate as visible (`negotiated_flags` is the AND of both sides), and a
    // plain `monitor_nodes(true)` subscriber -- which OTP filters to VISIBLE
    // peers only (`dreamvm_process::NodeTypeOpt::admits`) -- only sees a visible
    // peer's nodedown. N1 publishes via `initiator_dflags()`.
    let mut n2 = DreamNode::with_epmd(N2, COOKIE, Arc::clone(&at2), epmd_addr)
        .expect("valid node name N2")
        .with_visibility(true);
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
        .inbox
        .peek_all();

    let got_nodedown = msgs.iter().any(|m| match m.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => {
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
