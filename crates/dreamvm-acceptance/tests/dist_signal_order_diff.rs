//! Outbound remote-signal order, differentially against C BEAM.
//!
//! OTP appends every remote signal to one per-connection queue inside the
//! calling BIF (`erts_dsig_send`, `erts/emulator/beam/dist.c`), so the signals
//! one process sends a peer reach it in program order. The reference manual
//! guarantees exactly that much: if A sends S1 and later S2 to B, S1 does not
//! arrive after S2 (`system/doc/reference_manual/ref_man_processes.md`).
//!
//! DREAM parks each kind of remote signal on its own queue and used to drain
//! them in a fixed category order, so two signals one process sent in a single
//! slice could swap on the wire. `exit(R, first), R ! second` delivered
//! `second` before the exit signal; `unlink(R), link(R)` delivered LINK before
//! UNLINK_ID, so the peer dropped the link the sender still believed in; and a
//! process that unlinked a peer and then died still sent it a link-death EXIT.
//!
//! # What these tests prove (when green)
//!
//! Each test boots a lab of three nodes on a shared embedded EPMD, none of
//! which seeds any other: a DREAM daemon and a real C BEAM node that both play
//! the SENDER, and a third C BEAM node that plays the RECEIVER. The identical
//! driver function runs on both senders against that receiver, so what is
//! compared is the order DREAM puts its signals on the wire, read back from a
//! real OTP receiver's mailbox. It is deliberately not DREAM-receiving: that
//! would measure DREAM's inbound handling instead of the outbound order under
//! test.
//!
//! Every scenario asserts the C BEAM answer first (ORACLE) so a lab that made
//! both arms agree on the wrong thing cannot read as green.
//!
//! # Self-skip convention
//!
//! Same as the other cluster differentials: self-skips green when the mise OTP
//! toolchain or the `dreamvm` binary is absent, or when no node ever answers
//! `cluster ping` (a sandboxed-loopback box where dist cannot form).
//!
//! Run single-threaded (binds dist sockets + a shared embedded EPMD):
//!   cargo test -p dreamvm-acceptance --test dist_signal_order_diff \
//!       -- --ignored --test-threads=1

mod harness;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use harness::cluster_lab::{self, ClusterLab, NodeSpec};

const DREAM: &str = "sodream@127.0.0.1";
const CBEAM: &str = "socbeam@127.0.0.1";
const TARGET: &str = "sotarget@127.0.0.1";

/// The probes print through `cluster rpc`, which renders the reply term with
/// Rust's `Debug`: an atom appears as `Atom { inner: "name" }`. Match on the
/// quoted text so a fragment of one observation cannot satisfy another.
fn says(reply: &str, observation: &str) -> bool {
    reply.contains(&format!("\"{observation}\""))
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
    lab.rpc(node, "signal_order_driver", func, args)
        .unwrap_or_else(|e| panic!("signal_order_driver:{func} on {node} failed: {e}"))
}

/// Boot the three-node lab. Returns `(lab, scratch)`; `scratch` outlives the
/// lab because the C BEAM nodes lazily load the driver's `.beam` bytes from it.
fn boot_lab(tag: &str) -> Option<(ClusterLab, PathBuf)> {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/signal_order/signal_order_driver.erl");
    let scratch =
        std::env::temp_dir().join(format!("dist-signal-order-{tag}-{}", std::process::id()));
    let driver_ebin = cluster_lab::compile_fixture(&src, &scratch.join("ebin"))?;

    let specs = [
        NodeSpec::dream(DREAM)
            .isolated()
            .extra_ebins([driver_ebin.clone()]),
        NodeSpec::cbeam(CBEAM).extra_ebins([driver_ebin.clone()]),
        NodeSpec::cbeam(TARGET).extra_ebins([driver_ebin.clone()]),
    ];
    let Some(lab) = ClusterLab::boot(&specs) else {
        let _ = std::fs::remove_dir_all(&scratch);
        return None;
    };

    let up: Vec<bool> = [DREAM, CBEAM, TARGET]
        .iter()
        .map(|n| await_ping(&lab, n, Duration::from_secs(120)))
        .collect();
    if !up.iter().any(|u| *u) {
        eprintln!(
            "SKIP dist_signal_order_diff/{tag}: no node answered `cluster ping` \
             (cluster did not form -- likely a sandboxed-loopback environment)."
        );
        drop(lab);
        let _ = std::fs::remove_dir_all(&scratch);
        return None;
    }
    assert!(
        up.iter().all(|u| *u),
        "all three nodes must answer `cluster ping`; got {up:?} for [{DREAM}, {CBEAM}, {TARGET}]"
    );
    Some((lab, scratch))
}

/// Run one scenario from DREAM and from C BEAM against the C BEAM receiver,
/// assert the oracle's own answer, then require DREAM to match it.
fn scenario(function: &str, expected: &str) {
    let Some((lab, scratch)) = boot_lab(function) else {
        return;
    };
    let dream_tag = format!("{function}_dream");
    let cbeam_tag = format!("{function}_cbeam");
    for tag in [&dream_tag, &cbeam_tag] {
        let armed = drive(&lab, TARGET, "arm", &[tag]);
        assert!(
            says(&armed, "armed"),
            "signal_order_driver:arm/1 on {TARGET} must return `armed`; got {armed:?}"
        );
    }

    let cbeam = drive(&lab, CBEAM, function, &[TARGET, &cbeam_tag]);
    let dream = drive(&lab, DREAM, function, &[TARGET, &dream_tag]);

    assert!(
        says(&cbeam, expected),
        "ORACLE: {function} from C BEAM must observe {expected:?}. The lab is not \
         measuring what this test claims. Got {cbeam:?}"
    );
    assert_eq!(
        dream, cbeam,
        "DREAM and C BEAM must put {function}'s signals on the wire in the same \
         order.\nDREAM: {dream}\nC BEAM (oracle): {cbeam}"
    );

    drop(lab);
    let _ = std::fs::remove_dir_all(&scratch);
}

/// `exit(R, first), R ! second` to a trapping `R`: the exit signal is first.
#[test]
#[ignore = "3-node DREAM + real C BEAM daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn exit_then_send_arrives_exit_first() {
    scenario("exit_then_send", "[{exit,first},second]");
}

#[test]
#[ignore = "3-node DREAM + real C BEAM daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn send_then_exit_arrives_send_first() {
    scenario("send_then_exit", "[first,{exit,second}]");
}

/// `unlink(R), link(R)`: the second link must survive, so `R`'s death reaches
/// the sender.
#[test]
#[ignore = "3-node DREAM + real C BEAM daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn unlink_then_link_keeps_the_link() {
    scenario("unlink_then_link", "exit_seen");
}

/// A process that unlinked a peer and then died sends it no link-death EXIT;
/// the peer's monitor still fires.
#[test]
#[ignore = "3-node DREAM + real C BEAM daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn unlink_then_exit_sends_no_link_exit() {
    scenario("unlink_then_exit", "[{down,boom}]");
}

/// A process that links a peer and dies in the same slice still sends the LINK
/// before its link-death EXIT.
#[test]
#[ignore = "3-node DREAM + real C BEAM daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn link_then_exit_delivers_the_exit() {
    scenario("link_then_exit", "[{exit,boom}]");
}

#[test]
#[ignore = "3-node DREAM + real C BEAM daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn group_leader_then_send_delivers_the_new_leader_first() {
    scenario("group_leader_then_send", "leader_is_new");
}

/// The same inversion through the segmented prepared-send path (1 MiB).
#[test]
#[ignore = "3-node DREAM + real C BEAM daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn exit_then_large_send_arrives_exit_first() {
    scenario("exit_then_large_send", "[{exit,first},{bin,1048576}]");
}

#[test]
#[ignore = "3-node DREAM + real C BEAM daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn large_send_then_exit_arrives_send_first() {
    scenario("large_send_then_exit", "[{bin,1048576},{exit,second}]");
}
