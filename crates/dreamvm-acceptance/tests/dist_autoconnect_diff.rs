//! Auto-connect on send and on remote spawn, differentially against C BEAM.
//!
//! In OTP a message sent to a destination on a node this node is not connected
//! to does not fail: the emulator brings the connection up and then delivers.
//! `erts_dsig_prepare` takes a `connect` argument, and on an `ERTS_DE_STATE_IDLE`
//! dist entry with `connect` set it calls `erts_auto_connect` and retries, so the
//! send lands on a `ERTS_DSIG_PREP_PENDING` entry -- which shares its arm with
//! `ERTS_DSIG_PREP_CONNECTED` -- rather than an `ERTS_DSIG_PREP_NOT_CONNECTED`
//! one (`erts/emulator/beam/dist.c`). `erl_send`, which backs the `!` operator
//! and `erlang:send/2`, passes `connect = 1` unconditionally
//! (`erts/emulator/beam/bif.c`); `send_3` passes `1` unless the caller wrote
//! `[noconnect]`; and `erts_internal_dist_spawn_request_4` passes `1` with no
//! option to turn it off.
//!
//! DREAM answered as though the connection attempt had already failed: a remote
//! send was parked on `pending_dist_sends` and then dropped by the daemon flush
//! because no peer was in the pool, and a remote spawn synthesised a local
//! `{error, noconnection}` reply without ever dialling.
//!
//! # What these tests prove (when green)
//!
//! Each test boots its own lab of three nodes on a shared embedded EPMD, none
//! of which seeds any other: a DREAM daemon and a real C BEAM node, both
//! probing a third C BEAM node that starts unconnected to both. Running the
//! same probe from DREAM and from C BEAM against a real OTP target is what
//! makes this a differential rather than a pair of expectations -- and it is
//! deliberately NOT DREAM-probing-C-BEAM-probing-DREAM, because the reverse
//! direction would measure DREAM's *inbound* spawn serving instead of the
//! outbound behaviour under test.
//!
//! Every probe requires its pair to still be unconnected and says so when it is
//! not, so a lab that meshed itself fails loudly instead of passing vacuously.
//! No probe ever disconnects: each pair is used once, from a virgin lab.
//!
//! # Self-skip convention
//!
//! Same as the other cluster differentials: self-skips green when the mise OTP
//! toolchain or the `dreamvm` binary is absent, or when neither node ever
//! answers `cluster ping` (a sandboxed-loopback box where dist cannot form). A
//! one-up-one-down, or a mismatched arm, DO fail.
//!
//! Run single-threaded (binds dist sockets + a shared embedded EPMD):
//!   cargo test -p dreamvm-acceptance --test dist_autoconnect_diff \
//!       -- --ignored --test-threads=1

mod harness;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use harness::cluster_lab::{self, ClusterLab, NodeSpec};

/// The probe fixture prints through `cluster rpc`, which renders the reply term
/// with Rust's `Debug`. An atom therefore appears as `Atom { inner: "name" }`,
/// so match on the quoted name rather than the bare word -- `"connected"` alone
/// would also match `send_never_connected`.
fn says(reply: &str, atom: &str) -> bool {
    reply.contains(&format!("\"{atom}\""))
}

fn await_ping(lab: &ClusterLab, node: &str, budget: Duration) -> bool {
    let deadline = Instant::now() + budget;
    while Instant::now() < deadline {
        if lab.ping(node) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    false
}

fn drive(lab: &ClusterLab, node: &str, func: &str, args: &[&str]) -> String {
    lab.rpc(node, "autoconnect_driver", func, args)
        .unwrap_or_else(|e| panic!("autoconnect_driver:{func} on {node} failed: {e}"))
}

/// Boot a fresh 3-node lab: a DREAM daemon and a C BEAM node that will each
/// probe `target`, plus the C BEAM `target` itself. Nothing seeds anything, so
/// all three pairs start unconnected.
///
/// Returns `(lab, scratch)`; `scratch` outlives the lab because the C BEAM
/// nodes lazily load the fixture's `.beam` bytes from it for their whole life.
fn boot_lab(tag: &str, dream: &str, cbeam: &str, target: &str) -> Option<(ClusterLab, PathBuf)> {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/autoconnect/autoconnect_driver.erl");
    let scratch =
        std::env::temp_dir().join(format!("dist-autoconnect-{tag}-{}", std::process::id()));
    let driver_ebin = cluster_lab::compile_fixture(&src, &scratch.join("ebin"))?;

    let specs = [
        NodeSpec::dream(dream)
            .isolated()
            .extra_ebins([driver_ebin.clone()]),
        NodeSpec::cbeam(cbeam).extra_ebins([driver_ebin.clone()]),
        NodeSpec::cbeam(target).extra_ebins([driver_ebin.clone()]),
    ];
    let Some(lab) = ClusterLab::boot(&specs) else {
        let _ = std::fs::remove_dir_all(&scratch);
        return None;
    };

    let up: Vec<bool> = [dream, cbeam, target]
        .iter()
        .map(|n| await_ping(&lab, n, Duration::from_secs(120)))
        .collect();
    if !up.iter().any(|u| *u) {
        eprintln!(
            "SKIP dist_autoconnect_diff/{tag}: no node answered `cluster ping` \
             (cluster did not form -- likely a sandboxed-loopback environment)."
        );
        drop(lab);
        let _ = std::fs::remove_dir_all(&scratch);
        return None;
    }
    assert!(
        up.iter().all(|u| *u),
        "all three nodes must answer `cluster ping`; got {up:?} for [{dream}, {cbeam}, {target}]"
    );

    // The target hosts the registered mailbox both senders address.
    let armed = drive(&lab, target, "arm", &[]);
    assert!(
        says(&armed, "armed"),
        "autoconnect_driver:arm/0 on {target} must return `armed`; got {armed:?}"
    );

    // The probes below are only meaningful on pairs that start apart.
    for sender in [dream, cbeam] {
        let peers = drive(&lab, sender, "peers", &[]);
        assert!(
            !peers.contains(target),
            "{sender} must start unconnected to {target} (nothing seeds anything \
             in this lab); got nodes()={peers:?}"
        );
    }
    Some((lab, scratch))
}

#[test]
#[ignore = "3-node DREAM + real C BEAM daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn a_send_to_an_unconnected_node_connects_and_delivers() {
    const DREAM: &str = "acsdream@127.0.0.1";
    const CBEAM: &str = "acscbeam@127.0.0.1";
    const TARGET: &str = "acstarget@127.0.0.1";

    let Some((lab, scratch)) = boot_lab("send", DREAM, CBEAM, TARGET) else {
        return;
    };

    // `[noconnect]` first: refusing to connect is what leaves each pair virgin
    // for the send probe that follows it.
    let dream_noconnect = drive(&lab, DREAM, "noconnect_probe", &[TARGET]);
    let dream_send = drive(&lab, DREAM, "send_probe", &[TARGET]);
    let cbeam_noconnect = drive(&lab, CBEAM, "noconnect_probe", &[TARGET]);
    let cbeam_send = drive(&lab, CBEAM, "send_probe", &[TARGET]);
    let delivered = drive(&lab, TARGET, "collect", &[]);

    // Assert the oracle's OWN answer before comparing: a lab that made both
    // arms agree on the wrong thing must not read as green.
    assert!(
        says(&cbeam_noconnect, "noconnect_refused"),
        "ORACLE: `erlang:send/3` with `[noconnect]` on C BEAM must answer \
         `noconnect` without connecting. The lab is not measuring what this \
         test claims. Got {cbeam_noconnect:?}"
    );
    assert!(
        says(&cbeam_send, "send_connected"),
        "ORACLE: a send from C BEAM to an unconnected node must bring the \
         connection up. The lab is not measuring what this test claims. \
         Got {cbeam_send:?}"
    );

    // The differential proper.
    assert_eq!(
        dream_noconnect, cbeam_noconnect,
        "DREAM and C BEAM must answer the `[noconnect]` probe identically.\n\
         DREAM: {dream_noconnect}\nC BEAM (oracle): {cbeam_noconnect}"
    );
    assert_eq!(
        dream_send, cbeam_send,
        "DREAM and C BEAM must answer the auto-connect send probe identically.\n\
         DREAM: {dream_send}\nC BEAM (oracle): {cbeam_send}"
    );

    // Connecting without delivering would be its own bug, and a `[noconnect]`
    // send that arrived anyway would mean the option had stopped meaning
    // anything. One message per sender arrived; neither `hello_noconnect` did.
    let arrivals = delivered.matches("hello_autoconnect").count();
    assert_eq!(
        arrivals, 2,
        "both senders' auto-connect-sent messages must reach {TARGET} (one \
         from DREAM, one from the C BEAM oracle); got {delivered:?}"
    );
    assert!(
        !delivered.contains("hello_noconnect"),
        "a `[noconnect]` send to an unconnected node must not be delivered by \
         either arm; got {delivered:?}"
    );

    drop(lab);
    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
#[ignore = "3-node DREAM + real C BEAM daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn a_remote_spawn_on_an_unconnected_node_connects() {
    const DREAM: &str = "acpdream@127.0.0.1";
    const CBEAM: &str = "acpcbeam@127.0.0.1";
    const TARGET: &str = "acptarget@127.0.0.1";

    let Some((lab, scratch)) = boot_lab("spawn", DREAM, CBEAM, TARGET) else {
        return;
    };

    let dream_spawn = drive(&lab, DREAM, "spawn_request_probe", &[TARGET]);
    let cbeam_spawn = drive(&lab, CBEAM, "spawn_request_probe", &[TARGET]);
    // An unreachable node is the arm that must keep working now that a remote
    // spawn dials first: the request has to survive a FAILED dial and still
    // produce its `noconnection` reply rather than hanging.
    let dream_ghost = drive(&lab, DREAM, "ghost_probe", &[]);
    let cbeam_ghost = drive(&lab, CBEAM, "ghost_probe", &[]);

    assert!(
        says(&cbeam_spawn, "spawn_connected_ok"),
        "ORACLE: `spawn_request/4` from C BEAM to an unconnected but reachable \
         node must connect and reply ok. The lab is not measuring what this \
         test claims. Got {cbeam_spawn:?}"
    );
    assert!(
        says(&cbeam_ghost, "noconnection"),
        "ORACLE: `spawn_request/4` to an unreachable node must reply \
         `error, noconnection`. Got {cbeam_ghost:?}"
    );

    assert_eq!(
        dream_spawn, cbeam_spawn,
        "DREAM and C BEAM must answer the remote-spawn auto-connect probe \
         identically.\nDREAM: {dream_spawn}\nC BEAM (oracle): {cbeam_spawn}"
    );
    assert_eq!(
        dream_ghost, cbeam_ghost,
        "DREAM and C BEAM must answer a remote spawn on an unreachable node \
         identically.\nDREAM: {dream_ghost}\nC BEAM (oracle): {cbeam_ghost}"
    );

    drop(lab);
    let _ = std::fs::remove_dir_all(&scratch);
}
