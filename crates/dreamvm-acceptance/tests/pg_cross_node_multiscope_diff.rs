//! Cross-node, MULTI-SCOPE `pg` differential against a real C BEAM peer
//! (OTP 29.0.5), over the [`ClusterLab`] [`NodeKind::CBeam`] path.
//!
//! One real `dreamvm-cli daemon` (DREAM) and one real `erl -name` C BEAM node
//! boot on a shared embedded EPMD. Both run the REAL OTP `pg.beam`: DREAM serves
//! `pg` as loaded bytecode (the native `PgHostBifDispatch` substrate is
//! deliberately unwired -- wiring it would shadow the working bytecode), so this
//! drives DREAM's LIVE `pg` path and asserts it interoperates, per scope, with a
//! genuine OTP-29 `pg` node over the real dist wire.
//!
//! # Why this test exists (the backlog item it settles)
//!
//! `docs/process/backlog.md` carried, under `### BEAM-compat divergences`, a
//! "pg per-scope host isolation -- cross-node multi-scope routing" residual.
//! That residual described a limitation of a retired native single-wrapper
//! substrate (only the default scope got a registered host and `CapturedSend`
//! carried no scope tag), which had no live consumer. DREAM's default pg is
//! bytecode. This test pins the OBSERVABLE that matters: on the live bytecode
//! path, does per-scope membership converge and stay isolated across two nodes,
//! byte-matching what a genuine OTP peer produces? It also guards `pg`'s
//! reliance on cross-node `nodeup` delivery reaching a bytecode process that
//! called `net_kernel:monitor_nodes(true)` -- a real seam with no prior
//! bytecode-level cross-node coverage (`pg_cross_node_convergence` exercises the
//! native host, not bytecode).
//!
//! # The topology (two scopes, isolation + convergence in one shot)
//!
//! Both nodes start scopes `alpha` and `beta`. The C BEAM node joins a local
//! member to `{alpha, g}`; the DREAM node joins a local member to `{beta, g}`.
//! After the discover/local_data/update exchange:
//!
//!   - convergence: DREAM's `pg:get_members(alpha, g)` converges to
//!     `[CBEAM_NODE]` (it learns C's member remotely); C's
//!     `pg:get_members(beta, g)` converges to `[DREAM_NODE]`.
//!   - same-observable equality: `pg:get_members(alpha, g)` queried on BOTH
//!     hosts renders identically (`[CBEAM_NODE]`) -- a literal DREAM-vs-OTP
//!     equality on one observable.
//!   - isolation: `alpha`'s member never appears in `{beta, g}` on either node,
//!     and vice versa. Per-scope routing is structural in OTP `pg` (each scope
//!     is an independent `gen_server`); DREAM must reproduce it exactly.
//!
//! Probes return `node(P)` per member (a stable node-name atom), never the pid,
//! so the two hosts' `{term:?}` renders match whenever membership agrees.
//!
//! # Gating (headless-safe)
//!
//! Self-skips green (like `cross_node_alias_demonitor_diff` / `cluster_lab_smoke`)
//! when the mise OTP toolchain or the `dreamvm-cli` binary is absent, or the
//! 2-node cluster never forms (sandboxed loopback). A FORMED cluster with a
//! wrong result FAILS. `#[ignore]`d for the same reason its sibling is: it
//! daemon-spawns and flakes under parallel `cargo test` load; run via
//! `cargo test -- --ignored` or `just acceptance`.

mod harness;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use harness::cluster_lab::{self, ClusterLab, NodeSpec};

const DREAM_NODE: &str = "pgmsdream@127.0.0.1";
const CBEAM_NODE: &str = "pgmscbeam@127.0.0.1";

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

/// Drive `pg_scope_driver:Fun(Args)` on `node`, retrying only TRANSPORT
/// failures (a failed one-shot dial / stalled handshake under parallel load) on
/// a scaled-up backoff -- the same de-flake `cross_node_alias_demonitor` uses. A
/// genuinely wedged node fails every attempt and still aborts loud; a
/// wrong/stale RETURNED value is never retried away (the caller asserts it).
fn drive(lab: &ClusterLab, node: &str, fun: &str, args: &[&str]) -> String {
    const MAX_ATTEMPTS: u32 = 6;
    let mut last_err = String::new();
    for attempt in 1..=MAX_ATTEMPTS {
        match lab.rpc(node, "pg_scope_driver", fun, args) {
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
        "pg_scope_driver:{fun} on {node} did not return after {MAX_ATTEMPTS} prober \
         attempts (a wedged node or a genuine cross-node hang, NOT a transient dial \
         stall -- that would have cleared on retry). last err: {last_err}"
    )
}

/// Poll `pg_scope_driver:member_nodes(Scope, Group)` on `node` until its render
/// satisfies `pred`, or the deadline passes. Returns the last render seen.
fn poll_members(
    lab: &ClusterLab,
    node: &str,
    scope: &str,
    group: &str,
    timeout: Duration,
    pred: impl Fn(&str) -> bool,
) -> String {
    let deadline = Instant::now() + timeout;
    loop {
        let last = drive(lab, node, "member_nodes", &[scope, group]);
        if pred(&last) {
            return last;
        }
        if Instant::now() >= deadline {
            return last;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Materialise the driver onto a temp ebin via the pinned mise erlc and boot the
/// 2-node lab (1 DREAM + 1 C BEAM) with the driver on BOTH nodes' code paths.
/// Returns `(lab, scratch_dir)` on success, or `None` (the caller self-skips
/// green) when the toolchain / cluster is unavailable. `scratch` is owned by the
/// caller (NOT the lab) because the C BEAM node lazily loads `.beam` bytes from
/// it for its whole life, so it must outlive `lab`.
fn boot_lab() -> Option<(ClusterLab, PathBuf)> {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/pg_scope/pg_scope_driver.erl");
    let scratch = std::env::temp_dir().join(format!(
        "pg-multiscope-{}-{:?}",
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

    let dream_up = await_ping(&lab, DREAM_NODE, Duration::from_secs(120));
    let cbeam_up = await_ping(&lab, CBEAM_NODE, Duration::from_secs(120));
    if !dream_up && !cbeam_up {
        eprintln!(
            "SKIP pg_cross_node_multiscope: neither node answered `cluster ping` \
             (cluster did not form -- likely a sandboxed-loopback environment)."
        );
        drop(lab);
        let _ = std::fs::remove_dir_all(&scratch);
        return None;
    }
    assert!(dream_up, "the DREAM daemon must answer `cluster ping`");
    assert!(
        cbeam_up,
        "the real C BEAM peer must answer `cluster ping` (it must register on the \
         shared embedded EPMD and complete the dist handshake)"
    );

    // Start scopes `alpha` and `beta` on BOTH nodes before connecting, so each
    // scope process is up to run its `nodeup` discover exchange when the link
    // forms.
    for node in [DREAM_NODE, CBEAM_NODE] {
        for scope in ["alpha", "beta"] {
            let r = drive(&lab, node, "start_scope", &[scope]);
            assert!(
                r.contains("ok") || r.contains("already"),
                "start_scope({scope}) on {node} must return ok/already; got {r:?}"
            );
        }
    }

    // Establish the DREAM<->C-BEAM dist connection BEFORE the join/convergence
    // probes: DREAM has no BEAM-triggered auto-connect, so drive `net_adm:ping`
    // from the real OTP node (which actively dials DREAM). `pg`'s `nodeup`
    // handler then runs the discover/local_data exchange.
    let connect_deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let _ = lab.rpc(CBEAM_NODE, "pg_scope_driver", "connect_peer", &[DREAM_NODE]);
        if lab.peer_connected(DREAM_NODE, CBEAM_NODE) && lab.peer_connected(CBEAM_NODE, DREAM_NODE)
        {
            break;
        }
        if Instant::now() >= connect_deadline {
            eprintln!(
                "SKIP pg_cross_node_multiscope: DREAM<->C-BEAM connection never formed \
                 -- likely a sandboxed-loopback environment."
            );
            drop(lab);
            let _ = std::fs::remove_dir_all(&scratch);
            return None;
        }
        std::thread::sleep(Duration::from_millis(500));
    }

    Some((lab, scratch))
}

/// GATED: DREAM's live (bytecode) `pg` converges per-scope membership with a
/// real C BEAM peer over the wire, and keeps scopes isolated.
///
/// The C node joins `{alpha, g}`; DREAM joins `{beta, g}`. DREAM must learn C's
/// `alpha` member and C must learn DREAM's `beta` member (convergence), the same
/// `alpha` observable must render identically on both hosts (DREAM-vs-OTP
/// equality), and neither member may leak into the other scope (isolation).
///
/// If DREAM's bytecode `pg` failed to deliver `nodeup` to the scope process, or
/// mis-routed a cross-scope send, one of these legs would go red where OTP is
/// green -- catching exactly the "per-scope host isolation -- cross-node
/// multi-scope routing" divergence the backlog flagged.
#[test]
#[ignore = "2-node DREAM + real C BEAM peer daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn pg_multiscope_converges_and_isolates_vs_cbeam() {
    let Some((lab, scratch)) = boot_lab() else {
        return;
    };

    // C joins alpha/g; DREAM joins beta/g.
    let r = drive(&lab, CBEAM_NODE, "join_local", &["alpha", "g"]);
    assert!(r.contains("ok"), "C join alpha/g must return ok; got {r:?}");
    let r = drive(&lab, DREAM_NODE, "join_local", &["beta", "g"]);
    assert!(
        r.contains("ok"),
        "DREAM join beta/g must return ok; got {r:?}"
    );

    let budget = Duration::from_secs(30);

    // Convergence, direction 1: DREAM learns C's alpha member over the wire.
    let dream_alpha = poll_members(&lab, DREAM_NODE, "alpha", "g", budget, |r| {
        r.contains(CBEAM_NODE)
    });
    assert!(
        dream_alpha.contains(CBEAM_NODE),
        "DREAM's pg:get_members(alpha, g) must converge to include the C BEAM node's \
         member (cross-node, live bytecode pg). DREAM sees: {dream_alpha}"
    );

    // Convergence, direction 2: C learns DREAM's beta member over the wire.
    let cbeam_beta = poll_members(&lab, CBEAM_NODE, "beta", "g", budget, |r| {
        r.contains(DREAM_NODE)
    });
    assert!(
        cbeam_beta.contains(DREAM_NODE),
        "the C BEAM node's pg:get_members(beta, g) must converge to include DREAM's \
         member (DREAM's outbound update/local_data interoperates with OTP pg). C sees: \
         {cbeam_beta}"
    );

    // Same-observable equality: alpha/g queried on BOTH hosts renders identically.
    // Give C a beat to settle to the same overlay, then compare byte-for-byte.
    let cbeam_alpha = poll_members(&lab, CBEAM_NODE, "alpha", "g", budget, |r| {
        r.contains(CBEAM_NODE)
    });
    assert_eq!(
        dream_alpha, cbeam_alpha,
        "pg:get_members(alpha, g) must render identically on DREAM and on the real C \
         BEAM node (both = the converged [{CBEAM_NODE}] overlay). \
         dream={dream_alpha} cbeam={cbeam_alpha}"
    );

    // Isolation: alpha's member must NOT appear in beta on either node, and
    // beta's member must NOT appear in alpha.
    let dream_beta = drive(&lab, DREAM_NODE, "member_nodes", &["beta", "g"]);
    assert!(
        dream_beta.contains(DREAM_NODE) && !dream_beta.contains(CBEAM_NODE),
        "scope isolation: DREAM's beta/g overlay must hold its OWN member and NOT the \
         C node's alpha member. DREAM beta sees: {dream_beta}"
    );
    let cbeam_alpha_only = drive(&lab, CBEAM_NODE, "member_nodes", &["alpha", "g"]);
    assert!(
        !cbeam_alpha_only.contains(DREAM_NODE),
        "scope isolation: the C node's alpha/g overlay must NOT contain DREAM's beta \
         member. C alpha sees: {cbeam_alpha_only}"
    );

    println!(
        "pg_cross_node_multiscope: DREAM<->real C BEAM per-scope convergence + isolation \
         matches OTP 29.0.5 -- alpha={dream_alpha} beta(cbeam)={cbeam_beta}"
    );

    drop(lab);
    let _ = std::fs::remove_dir_all(&scratch);
}
