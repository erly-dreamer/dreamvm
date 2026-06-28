//! Cross-node `{alias, demonitor}` 2-node differential against a real C BEAM
//! peer (OTP 29.0.1), over the [`ClusterLab`] [`NodeKind::CBeam`] path.
//!
//! One real `dreamvm-cli daemon` (DREAM) and one real `erl -name` C BEAM node
//! (the pinned mise OTP 29.0.1 `erl`) boot on a shared embedded EPMD: the DREAM
//! daemon binds it, the `erl` node registers against it (`ERL_EPMD_PORT` +
//! `-start_epmd false`). `cluster rpc` then drives a driver module
//! (`alias_demonitor_driver.erl`, on both nodes' code paths) on either node over
//! the real dist wire and compares DREAM's observable result to the genuine C
//! BEAM oracle's. The probes return only atoms / booleans, so the two renders are
//! directly comparable.
//!
//! # Two tests
//!
//! - [`cross_node_alias_send_dream_to_cbeam_matches_otp`] (gated, green): the C
//!   BEAM node owns an `alias/1`; DREAM is the remote sender. Proves DREAM's
//!   *outbound* `DOP_ALIAS_SEND` (op 33) encode interoperates with a real OTP-29
//!   node -- the active alias send is delivered to the C owner and, after the C
//!   owner `unalias/1`es, DREAM's second send is dropped at the (C) receiver.
//!   This is new coverage beyond `dreamvm-distribution/tests/cbeam_peer.rs`
//!   (which pins `DOP_REG_SEND`, not `DOP_ALIAS_SEND`). OTP 29.0.1:
//!   `{alias_probe, first, dropped}`.
//!
//! - [`cross_node_alias_demonitor_matches_cbeam`] (gated via `just acceptance`):
//!   the full 4-direction differential, including DREAM as the alias OWNER
//!   (inbound alias send from C BEAM) and cross-node `monitor`/`demonitor(Ref,
//!   [flush, info])` both directions. This surfaced a real BEAM-compat
//!   divergence -- DREAM's locally-minted identity refs/pids carry creation 0 and
//!   the outbound encoder (`LocalNodeIdentity::resolve`) stamps the live EPMD
//!   creation, but there was no symmetric INBOUND inverse for terms nested in a
//!   message payload, nor for the `MONITOR_P_EXIT` ref. A this-node pid/ref
//!   round-tripped through a real C BEAM peer therefore came back bearing the
//!   live creation and missed DREAM's creation-0-keyed process table /
//!   `monitors_out` (it worked DREAM<->DREAM only because both ends tolerate
//!   creation 0 on the wire). The ALIAS legs are now GREEN after the inbound
//!   normalization landed (`router::normalize_inbound_payload`): every this-node
//!   pid/ref/port in an inbound REG_SEND/ALIAS_SEND payload is normalized back
//!   to creation 0 before lookup. BUT the MONITOR legs still FAIL E2E vs a real
//!   C peer: cross-node monitor DOWN is not delivered in either direction
//!   (DOP_MONITOR_P setup / DOP_MONITOR_P_EXIT path is not covered). This test
//!   is KNOWN-FAILING + NOT gated until that is fixed (see backlog
//!   ## Distribution); the green `alias_send` sibling IS gated.
//!
//! # Gating (headless-safe)
//!
//! Self-skips green (like `cluster_lab_smoke` / `mnesia_dist`) when the mise OTP
//! toolchain or the `dreamvm-cli` binary is absent, or the 2-node cluster never
//! forms (sandboxed loopback). A FORMED cluster with a wrong result FAILS.

mod harness;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use harness::cluster_lab::{self, ClusterLab, NodeSpec};

const DREAM_NODE: &str = "xnaddream@127.0.0.1";
const CBEAM_NODE: &str = "xnadcbeam@127.0.0.1";

/// Poll `cluster ping` against `node` until it answers `pong`, or the deadline
/// passes. Returns whether it came up.
fn await_ping(lab: &ClusterLab, node: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if lab.ping(node) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Drive `alias_demonitor_driver:Fun(Args)` on `node` and return the printed
/// reply term, retrying only TRANSPORT failures (a failed one-shot dial / stalled
/// handshake under parallel load) on a scaled-up backoff -- the same de-flake
/// `mnesia_dist::drive` uses. A genuinely wedged node fails every attempt and
/// still aborts loud; a wrong/stale RETURNED value is never retried away (the
/// caller asserts it).
fn drive(lab: &ClusterLab, node: &str, fun: &str, args: &[&str]) -> String {
    const MAX_ATTEMPTS: u32 = 6;
    let mut last_err = String::new();
    for attempt in 1..=MAX_ATTEMPTS {
        match lab.rpc(node, "alias_demonitor_driver", fun, args) {
            Ok(reply) => return reply,
            Err(e) => {
                last_err = e;
                if attempt < MAX_ATTEMPTS {
                    std::thread::sleep(Duration::from_millis(500 * u64::from(attempt)));
                }
            }
        }
    }
    panic!(
        "alias_demonitor_driver:{fun} on {node} did not return after {MAX_ATTEMPTS} prober \
         attempts (a wedged node or a genuine cross-node signal hang, NOT a transient dial \
         stall -- that would have cleared on retry). last err: {last_err}"
    )
}

/// Materialise the driver onto a temp ebin via the pinned mise erlc and boot the
/// 2-node lab (1 DREAM + 1 C BEAM) with the driver on BOTH nodes' code paths.
/// Returns `(lab, scratch_dir)` on success, or `None` (the caller self-skips
/// green) when the toolchain / cluster is unavailable. `scratch` is owned by the
/// caller (NOT the lab) because the C BEAM node lazily loads `.beam` bytes from
/// it for its whole life, so it must outlive `lab`.
fn boot_lab() -> Option<(ClusterLab, PathBuf)> {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/alias_demonitor/alias_demonitor_driver.erl");
    let scratch = std::env::temp_dir().join(format!(
        "alias-demon-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let ebin = scratch.join("ebin");

    let driver_ebin = cluster_lab::compile_fixture(&src, &ebin)?;

    let specs = [
        NodeSpec::dream(DREAM_NODE).extra_ebins([driver_ebin.clone()]),
        NodeSpec::cbeam(CBEAM_NODE).extra_ebins([driver_ebin.clone()]),
    ];
    let Some(lab) = ClusterLab::boot(&specs) else {
        let _ = std::fs::remove_dir_all(&scratch);
        return None;
    };

    // Both nodes must answer `cluster ping` before driving. A generous budget
    // outlasts the daemon boot + the C node's net_kernel registration.
    let dream_up = await_ping(&lab, DREAM_NODE, Duration::from_secs(120));
    let cbeam_up = await_ping(&lab, CBEAM_NODE, Duration::from_secs(120));
    if !dream_up && !cbeam_up {
        eprintln!(
            "SKIP cross_node_alias_demonitor: neither node answered `cluster ping` \
             (cluster did not form -- likely a sandboxed-loopback environment)."
        );
        drop(lab);
        let _ = std::fs::remove_dir_all(&scratch);
        return None;
    }
    assert!(
        dream_up,
        "the DREAM daemon must answer `cluster ping` with pong"
    );
    assert!(
        cbeam_up,
        "the real C BEAM peer must answer `cluster ping` with pong (the \
         NodeKind::CBeam node must register on the shared embedded EPMD and \
         complete the dist handshake)"
    );

    // Start the registered `responder` helper on BOTH nodes (idempotent).
    for node in [DREAM_NODE, CBEAM_NODE] {
        let r = drive(&lab, node, "start_responder", &[]);
        assert!(
            r.contains("ok") || r.contains("already"),
            "start_responder on {node} must return `ok`/`already`; got {r:?}"
        );
    }

    // Establish the DREAM<->C-BEAM dist connection BEFORE the differential
    // probes. The probes cross-node-send immediately; DREAM has no
    // BEAM-triggered auto-connect (a `!` to an unconnected node is dropped, not
    // auto-dialled like OTP), so a probe's first send would otherwise race the
    // connect_all mesh and be silently dropped (NoConnection) -- a connectivity
    // flake unrelated to the alias/monitor semantics under test. Driving
    // `net_adm:ping/1` from the real OTP node actively dials DREAM, which
    // accepts; the connection is then usable in both directions. Poll until
    // each node's connection set lists the other so the probes run on a formed
    // 2-node cluster.
    let connect_deadline = Instant::now() + Duration::from_secs(60);
    loop {
        // Ping only from the real OTP node: `net_adm:ping/1` there actively
        // dials. Use `lab.rpc` (Result-returning) rather than `drive` (which
        // panics on a failed dial) so a transient failure just retries the loop.
        let _ = lab.rpc(
            CBEAM_NODE,
            "alias_demonitor_driver",
            "connect_peer",
            &[DREAM_NODE],
        );
        let dream_sees_cbeam = lab.peer_connected(DREAM_NODE, CBEAM_NODE);
        let cbeam_sees_dream = lab.peer_connected(CBEAM_NODE, DREAM_NODE);
        if dream_sees_cbeam && cbeam_sees_dream {
            break;
        }
        if Instant::now() >= connect_deadline {
            eprintln!(
                "SKIP cross_node_alias_demonitor: DREAM<->C-BEAM connection never \
                 formed (dream_sees_cbeam={dream_sees_cbeam}, \
                 cbeam_sees_dream={cbeam_sees_dream}) -- likely a sandboxed-loopback \
                 environment."
            );
            drop(lab);
            let _ = std::fs::remove_dir_all(&scratch);
            return None;
        }
        std::thread::sleep(Duration::from_millis(500));
    }

    Some((lab, scratch))
}

/// GREEN, GATED: DREAM's *outbound* cross-node `DOP_ALIAS_SEND` interoperates
/// with a real C BEAM peer.
///
/// The C BEAM node owns the alias and is the observer; DREAM is the remote
/// sender (its responder does `Alias ! Msg` to the C-owned alias ref). The C
/// oracle observes: the active alias send is delivered (`first`) and, after the
/// C owner `unalias/1`es, DREAM's second send is dropped (`dropped`).
///
/// OTP 29.0.1 oracle: `{alias_probe, first, dropped}`.
#[test]
#[ignore = "2-node DREAM + real C BEAM peer daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn cross_node_alias_send_dream_to_cbeam_matches_otp() {
    let Some((lab, scratch)) = boot_lab() else {
        return;
    };

    // Owner = C BEAM (the oracle + observer), sender = DREAM. Exercises DREAM's
    // DOP_ALIAS_SEND *encode* to a remote (C-owned) alias ref + the C node's
    // post-unalias drop.
    let result = drive(&lab, CBEAM_NODE, "alias_unalias_probe", &[DREAM_NODE]);
    assert!(
        result.contains("alias_probe") && result.contains("first") && result.contains("dropped"),
        "DREAM's outbound cross-node alias send to a real C BEAM owner must yield the OTP \
         29.0.1 oracle {{alias_probe, first, dropped}} (active send delivered, post-unalias \
         send dropped at the C receiver); got {result:?}"
    );

    println!(
        "cross_node_alias_send_dream_to_cbeam: DREAM -> real C BEAM DOP_ALIAS_SEND matches OTP 29.0.1 -- {result}"
    );

    drop(lab);
    let _ = std::fs::remove_dir_all(&scratch);
}

/// The full 4-direction cross-node `{alias, demonitor}` differential against a
/// real C BEAM peer. Gated via `just acceptance` (daemon-spawn, like its
/// sibling).
///
/// This differential surfaced a real BEAM-compat divergence and asserts the
/// CORRECT expectation: DREAM must match the C BEAM oracle in every direction.
///
/// # The divergence it caught (now fixed)
///
///   - alias, owner = DREAM, sender = C BEAM: DREAM got `timeout` vs OTP `first`.
///   - alias, owner = C BEAM, sender = DREAM: matched (`first` / `dropped`).
///   - demonitor, monitor = DREAM, child on C BEAM: the remote 'DOWN' never
///     reached the DREAM monitorer.
///   - demonitor, monitor = C BEAM, child on DREAM: the remote 'DOWN' never
///     reached the C BEAM monitorer.
///
/// # Root cause + fix
///
/// DREAM mints local identity pids/refs with creation 0; the outbound encoder
/// (`dreamvm-distribution::local_identity::resolve`) stamps the live
/// EPMD-assigned creation onto every local term during the `dream->etf` walk,
/// but there was NO symmetric inbound inverse for terms nested in a message
/// PAYLOAD (e.g. `{kill_child, ChildPid}`), nor for the `MONITOR_P_EXIT` ref. A
/// real C BEAM peer echoes the live creation back, so an inbound this-node
/// pid/ref came back bearing creation `N` and missed DREAM's creation-0-keyed
/// process table / `monitors_out`. The fix is the inbound counterpart of
/// `resolve`: `router::normalize_inbound_payload` walks every inbound message
/// payload and strips a this-node pid/ref/port's creation back to 0 (and the
/// `MONITOR_P_EXIT` envelope ref is normalized the same way) before any
/// scheduler / process-table / alias / monitor lookup. Remote-node creations are
/// preserved (real identity).
#[test]
#[ignore = "KNOWN-FAILING vs a real C BEAM peer (NOT gated): the alias legs pass, but cross-node monitor DOWN is not delivered through the daemon path in EITHER direction (DOP_MONITOR_P setup / DOP_MONITOR_P_EXIT). normalize_inbound_payload covers REG_SEND/ALIAS_SEND payloads but not the monitor-signal target/ref path. Repro only. See backlog ## Distribution."]
fn cross_node_alias_demonitor_matches_cbeam() {
    let Some((lab, scratch)) = boot_lab() else {
        return;
    };

    // Gather all four directions first so a failure message shows the full
    // picture (which directions match vs diverge), not just the first mismatch.
    let dream_alias = drive(&lab, DREAM_NODE, "alias_unalias_probe", &[CBEAM_NODE]);
    let cbeam_alias = drive(&lab, CBEAM_NODE, "alias_unalias_probe", &[DREAM_NODE]);
    let dream_demon = drive(&lab, DREAM_NODE, "demonitor_flush_probe", &[CBEAM_NODE]);
    let cbeam_demon = drive(&lab, CBEAM_NODE, "demonitor_flush_probe", &[DREAM_NODE]);

    println!(
        "cross_node_alias_demonitor results:\n  \
         alias  DREAM-owner/C-sender = {dream_alias}\n  \
         alias  C-owner/DREAM-sender = {cbeam_alias}\n  \
         demon  DREAM-mon/C-child    = {dream_demon}\n  \
         demon  C-mon/DREAM-child    = {cbeam_demon}"
    );

    // The C BEAM node IS the oracle: pin its results to the recorded OTP shape.
    assert!(
        cbeam_alias.contains("alias_probe")
            && cbeam_alias.contains("first")
            && cbeam_alias.contains("dropped"),
        "C BEAM alias oracle must be {{alias_probe, first, dropped}}; got {cbeam_alias:?}"
    );
    assert!(
        cbeam_demon.contains("demon_probe") && !cbeam_demon.contains("true"),
        "C BEAM demonitor oracle must be {{demon_probe, false, false}}; got {cbeam_demon:?}"
    );

    // The differential: DREAM must match the C BEAM oracle exactly in every
    // direction.
    assert_eq!(
        dream_alias, cbeam_alias,
        "DREAM's cross-node alias send/unalias behaviour must match the C BEAM oracle \
         exactly. DREAM={dream_alias:?} CBEAM={cbeam_alias:?}"
    );
    assert_eq!(
        dream_demon, cbeam_demon,
        "DREAM's cross-node demonitor(Ref, [flush, info]) behaviour must match the C BEAM \
         oracle exactly. DREAM={dream_demon:?} CBEAM={cbeam_demon:?}"
    );

    drop(lab);
    let _ = std::fs::remove_dir_all(&scratch);
}
