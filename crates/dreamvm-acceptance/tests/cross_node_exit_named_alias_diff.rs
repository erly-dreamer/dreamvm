//! Cross-node `exit/2` (DOP_EXIT2) 2-node differential against a real C BEAM
//! peer (OTP 29.0.5), over the [`ClusterLab`] [`NodeKind::CBeam`] path -- NAMED
//! and ALIASED exit targets, in BOTH directions (DREAM->C and C->DREAM).
//!
//! One real `dreamvm-cli daemon` (DREAM) and one real `erl -name` C BEAM node
//! (the pinned mise OTP 29.0.5 `erl`) boot on a shared embedded EPMD. `cluster
//! rpc` then drives a committed driver module (`xnode_exit_driver.erl`, on both
//! nodes' code paths) on EITHER node over the real dist wire and compares
//! DREAM's observable result to the genuine C BEAM oracle's. The probes return
//! only atoms / booleans, so the two renders are directly comparable.
//!
//! # What it drives
//!
//! Two legs, each a remote `erlang:exit/2`, and a priority `kill` test:
//!
//!   - `exit_named_probe`: the exiting node does `exit(Child, custom_named_reason)`
//!     at a trap_exit process spawned + name-registered on the peer. The remote
//!     target traps `{'EXIT', From, custom_named_reason}` and reports whether
//!     `From` is the genuine remote caller (the cross-node `From`-pid identity
//!     round-trip in the DOP_EXIT2 signal) and the reason.
//!   - `exit_alias_probe`: the exiting node does `exit(Alias, custom_alias_reason)`
//!     at a process ALIAS minted on the peer. The aliased target traps the exit
//!     and reports the same two observables. (`exit/2` accepts a process alias
//!     as its target in OTP 24+; a `{Name, Node}` tuple instead raises badarg --
//!     verified against OTP 29.0.5 -- which is why the "named" leg resolves the
//!     name to a pid rather than passing a name tuple to exit/2.)
//!
//!   - `cross_node_priority_kill_matches_cbeam`: the exiting node does
//!     `exit_signal(Target, kill, [priority])` at a trapping pid, a non-trapping
//!     pid and a trapping priority alias on the peer, each linked to a watcher.
//!     From an OTP node this is a `DOP_ALTACT_SIG_SEND` exit; `kill` stays
//!     untrappable and the watcher sees `killed`.
//!
//! Each leg runs with host = DREAM (peer = C BEAM) AND host = C BEAM (peer =
//! DREAM), and DREAM's result is asserted EQUAL to the C BEAM oracle in both
//! directions. The C BEAM oracle is additionally pinned to the recorded OTP
//! 29.0.5 shape so a broken-both-ways match cannot pass silently.
//!
//! OTP 29.0.5 oracle (both directions):
//!   - `{exit_named_probe, true, custom_named_reason}`
//!   - `{exit_alias_probe, true, custom_alias_reason}`
//!
//! # The divergences it caught (now fixed)
//!
//! The NAMED legs round-trip a this-node pid (the exit signal's `From`) through
//! a real C BEAM peer. The exact-current wire value must be classified back
//! into the source VM's Internal wrapper before local routing, the same
//! provenance boundary covered by `cross_node_alias_demonitor_diff`.
//!
//! The ALIAS leg surfaced a BIF bug: DREAM's `erlang:exit/2` raised `badarg` on
//! a remote process-alias (ref) target. OTP 24+ accepts a process alias as an
//! `exit/2` target (`bif.c::send_exit_signal_bif`: the `is_external_ref(id)` arm
//! routes through `erts_dsig_send_exit2`, which under `DFLAG_ALTACT_SIG` emits a
//! `DOP_ALTACT_SIG_SEND` exit whose `To` is the alias ref). Fixed by accepting a
//! ref target in `exit/2` / `exit_signal/2,3` and routing it via the alias (a
//! local alias resolves through the alias table; a remote alias parks a
//! `DistExitTarget::Alias` that the daemon flushes as an ALTACT exit). All four
//! legs are now GREEN.
//!
//! # Gating (headless-safe)
//!
//! Self-skips green (like `cross_node_alias_demonitor_diff` / `mnesia_dist`)
//! only when the mise OTP toolchain is absent (a strict run fails instead). A missing
//! `dreamvm-cli` binary or a 2-node cluster that never forms FAILS, as does a FORMED cluster
//! with a wrong result.

mod harness;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use harness::cluster_lab::{self, ClusterLab, NodeSpec};

const DREAM_NODE: &str = "xnexdream@127.0.0.1";
const CBEAM_NODE: &str = "xnexcbeam@127.0.0.1";

/// Drive `xnode_exit_driver:Fun(Args)` on `node` and return the printed reply
/// term, retrying only TRANSPORT failures (a failed one-shot dial / stalled
/// handshake under parallel load) on a scaled-up backoff -- the same de-flake
/// the sibling differentials use. A genuinely wedged node fails every attempt
/// and still aborts loud; a wrong/stale RETURNED value is never retried away
/// (the caller asserts it).
fn drive(lab: &ClusterLab, node: &str, fun: &str, args: &[&str]) -> String {
    const MAX_ATTEMPTS: u32 = 6;
    let mut last_err = String::new();
    for attempt in 1..=MAX_ATTEMPTS {
        match lab.rpc(node, "xnode_exit_driver", fun, args) {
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
        "xnode_exit_driver:{fun} on {node} did not return after {MAX_ATTEMPTS} prober \
         attempts (a wedged node or a genuine cross-node signal hang, NOT a transient dial \
         stall -- that would have cleared on retry). last err: {last_err}"
    )
}

/// Materialise the driver onto a temp ebin via the pinned mise erlc and boot the
/// 2-node lab (1 DREAM + 1 C BEAM) with the driver on BOTH nodes' code paths.
/// Returns `(lab, scratch_dir)` on success, or `None` (the caller self-skips green) when the
/// OTP toolchain is unavailable; a cluster that never forms panics. `scratch` is owned by the
/// caller (NOT the lab) because the C BEAM node lazily loads `.beam` bytes from
/// it for its whole life, so it must outlive `lab`.
fn boot_lab() -> Option<(ClusterLab, PathBuf)> {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/xnode_exit/xnode_exit_driver.erl");
    let scratch = std::env::temp_dir().join(format!(
        "xnode-exit-{}-{:?}",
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
    let (dream_up, cbeam_up) = lab.await_both_up(DREAM_NODE, CBEAM_NODE, Duration::from_secs(120));
    if !dream_up && !cbeam_up {
        panic!("cross_node_exit_named_alias: neither node answered `cluster ping`");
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
    // connect_all mesh and be silently dropped (NoConnection). Driving
    // `net_adm:ping/1` from the real OTP node actively dials DREAM, which
    // accepts; the connection is then usable in both directions. Poll until each
    // node's connection set lists the other so the probes run on a formed
    // 2-node cluster.
    let connect_deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let _ = lab.rpc(
            CBEAM_NODE,
            "xnode_exit_driver",
            "connect_peer",
            &[DREAM_NODE],
        );
        let dream_sees_cbeam = lab.peer_connected(DREAM_NODE, CBEAM_NODE);
        let cbeam_sees_dream = lab.peer_connected(CBEAM_NODE, DREAM_NODE);
        if dream_sees_cbeam && cbeam_sees_dream {
            break;
        }
        if Instant::now() >= connect_deadline {
            panic!(
                "cross_node_exit_named_alias: DREAM<->C-BEAM connection never \
                 formed (dream_sees_cbeam={dream_sees_cbeam}, \
                 cbeam_sees_dream={cbeam_sees_dream})."
            );
        }
        std::thread::sleep(Duration::from_millis(500));
    }

    Some((lab, scratch))
}

/// The cross-node `exit/2` NAMED + ALIASED differential against a real C BEAM
/// peer, both directions. Gated via `just acceptance` (daemon-spawn, like its
/// siblings).
///
/// Asserts the CORRECT expectation: DREAM must match the C BEAM oracle exactly
/// in every direction. GREEN once the NAMED path's provenance-aware identity
/// round-trip and the ALIASED path's `exit/2` ref-target acceptance (route
/// `exit(Alias, Reason)` via the alias, including the remote
/// `DOP_ALTACT_SIG_SEND` exit form) both landed.
#[test]
#[ignore = "2-node DREAM + real C BEAM peer daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn cross_node_exit_named_alias_matches_cbeam() {
    let Some((lab, scratch)) = boot_lab() else {
        return;
    };

    // Gather all four directions first so a failure message shows the full
    // picture (which directions match vs diverge), not just the first mismatch.
    let dream_named = drive(&lab, DREAM_NODE, "exit_named_probe", &[CBEAM_NODE]);
    let cbeam_named = drive(&lab, CBEAM_NODE, "exit_named_probe", &[DREAM_NODE]);
    let dream_alias = drive(&lab, DREAM_NODE, "exit_alias_probe", &[CBEAM_NODE]);
    let cbeam_alias = drive(&lab, CBEAM_NODE, "exit_alias_probe", &[DREAM_NODE]);

    println!(
        "cross_node_exit_named_alias results:\n  \
         named  DREAM-exits/C-target  = {dream_named}\n  \
         named  C-exits/DREAM-target  = {cbeam_named}\n  \
         alias  DREAM-exits/C-target  = {dream_alias}\n  \
         alias  C-exits/DREAM-target  = {cbeam_alias}"
    );

    // The C BEAM node IS the oracle: pin its results to the recorded OTP 29.0.5
    // shape so a broken-both-ways match cannot pass silently.
    assert!(
        cbeam_named.contains("exit_named_probe")
            && cbeam_named.contains("true")
            && cbeam_named.contains("custom_named_reason"),
        "C BEAM named-exit oracle must be {{exit_named_probe, true, custom_named_reason}}; \
         got {cbeam_named:?}"
    );
    assert!(
        cbeam_alias.contains("exit_alias_probe")
            && cbeam_alias.contains("true")
            && cbeam_alias.contains("custom_alias_reason"),
        "C BEAM alias-exit oracle must be {{exit_alias_probe, true, custom_alias_reason}}; \
         got {cbeam_alias:?}"
    );

    // The differential: DREAM must match the C BEAM oracle exactly in both
    // directions for both legs.
    assert_eq!(
        dream_named, cbeam_named,
        "DREAM's cross-node exit/2 to a remote NAMED target must match the C BEAM oracle \
         exactly (the DOP_EXIT2 From-pid identity round-trip + reason). \
         DREAM={dream_named:?} CBEAM={cbeam_named:?}"
    );
    assert_eq!(
        dream_alias, cbeam_alias,
        "DREAM's cross-node exit/2 to a remote ALIAS must match the C BEAM oracle exactly \
         (the DOP_EXIT2 routed through the alias + From-pid identity round-trip + reason). \
         DREAM={dream_alias:?} CBEAM={cbeam_alias:?}"
    );

    drop(lab);
    let _ = std::fs::remove_dir_all(&scratch);
}

/// Cross-node `exit_signal(Target, kill, [priority])`, both directions: from an
/// OTP node this is a `DOP_ALTACT_SIG_SEND` exit (`erts_dsig_send_exit2`), and
/// `kill` stays untrappable through it. A trapping and a non-trapping pid and a
/// trapping priority alias each die with `killed`, which the process linked to
/// the victim sees.
///
/// OTP 29.0.5 oracle: `{kill_probe, Trap, Via, killed}` for every leg.
#[test]
#[ignore = "2-node DREAM + real C BEAM peer daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn cross_node_priority_kill_matches_cbeam() {
    let Some((lab, scratch)) = boot_lab() else {
        return;
    };

    let legs = [
        ("kill_pid_trap_probe", "true", "pid"),
        ("kill_pid_notrap_probe", "false", "pid"),
        ("kill_alias_trap_probe", "true", "alias"),
    ];
    let mut results = Vec::new();
    for (fun, trap, via) in legs {
        let dream_host = drive(&lab, DREAM_NODE, fun, &[CBEAM_NODE]);
        let cbeam_host = drive(&lab, CBEAM_NODE, fun, &[DREAM_NODE]);
        println!("{fun}: DREAM-exits/C-target = {dream_host}; C-exits/DREAM-target = {cbeam_host}");
        let oracle = format!(
            "Tuple([{}])",
            ["kill_probe", trap, via, "killed"]
                .map(|atom| format!("Atom(Atom {{ inner: \"{atom}\" }})"))
                .join(", ")
        );
        results.push((fun, oracle, dream_host, cbeam_host));
    }
    for (fun, oracle, dream_host, cbeam_host) in &results {
        assert_eq!(
            dream_host, oracle,
            "{fun} with the C BEAM victim (the oracle) must die with `killed`"
        );
        assert_eq!(
            cbeam_host, dream_host,
            "{fun}: a DREAM victim of an OTP node's `exit_signal(_, kill, [priority])` must \
             match the C BEAM victim exactly"
        );
    }

    drop(lab);
    let _ = std::fs::remove_dir_all(&scratch);
}
