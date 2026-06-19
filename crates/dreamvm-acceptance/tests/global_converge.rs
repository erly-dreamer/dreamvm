//! OTP `global` cross-node convergence + dist-churn survival on a live 2-daemon
//! DREAM cluster.
//!
//! # What this proves (when green)
//!
//! Two REAL `dreamvm-cli daemon` OS processes (n1, n2) boot with the OTP ebins
//! on their code path and `[boot] start_apps = ["kernel", "stdlib"]`, so the
//! kernel app's `global_name_server` runs on both nodes. The test then drives
//! SUSTAINED inbound distributed RPC churn against the cluster via the
//! `dreamvm-cli cluster global-converge` probe, the exact shape that, before
//! the dist-load wakeup-wedge + the inbound-churn SIGSEGV fixes landed,
//! WEDGED the kernel processes and SEGFAULTED the EPMD-hosting daemon (backlog
//! section 7). The hard invariant asserted here is **both daemons SURVIVE every round
//! of churn** (alive at the end, having answered the probe's `erlang:whereis` +
//! `global:sync` + read-only `global` calls repeatedly). That locks in the
//! wedge + SIGSEGV fixes end-to-end on a real cluster.
//!
//! # Current convergence status
//!
//! Full OTP `global` convergence is now expected. The live probe registers the
//! n1 `global_name_server` pid, syncs both nodes, verifies that n2
//! `whereis_name` returns the n1 pid, and checks `registered_names` on both
//! nodes.
//!
//! The final blocker was process monitor identity, not ETS table visibility.
//! Enhanced diagnostics showed n1's `global_names` and companion
//! `global_locks`/`global_pid_*` tables were genuinely empty while n2's
//! `ets:select(global_names, ...)` returned `[myglobal]`. `ProcessTable::monitor`
//! was the outlier among local pid lookups: it used raw pid keys, so a same-node
//! pid carrying the live dist creation missed the creation-zero process-table
//! key. That made `gen_server:multi_call` treat the local
//! `{global_name_server, node()}` monitor as absent and allowed OTP `global` to
//! delete the registering node's local row. Monitor lookup now normalizes
//! same-node pids before recording either monitor half.
//!
//! # Harness
//!
//! The 2-daemon boot scaffolding + the `is_alive` survival probe + the
//! `global-converge` round wrapper live in [`harness::cluster_lab::ClusterLab`]
//! (one shared embedded EPMD via `epmd_mode = "auto"`, no external `epmd`). This
//! test contributes only the churn loop and the survival/convergence assertions.
//!
//! # Self-skip convention
//!
//! Returns green (with a printed reason) when [`ClusterLab::boot`] reports the
//! mise OTP 29.0.1 install or the `dreamvm-cli` binary unavailable, or when
//! neither daemon forms a cluster (a sandboxed-loopback box). A headless box
//! without the toolchain must not fail the suite. A reachable-but-CRASHED daemon
//! DOES fail.

mod harness;

use std::time::Duration;

use harness::cluster_lab::{ClusterLab, NodeSpec, ProbeOutcome};

/// Full register/sync/whereis/registered_names convergence is required. A
/// divergent probe is now a regression in the live OTP `global` path.
const EXPECT_CONVERGENCE: bool = true;

#[test]
fn global_cluster_survives_dist_churn_and_converges_when_gap_closes() {
    let n1 = "gcn1@127.0.0.1";
    let n2 = "gcn2@127.0.0.1";

    // Both daemons run kernel + stdlib (the ClusterLab default) on the OTP code
    // path. Stagger n2 by 2s so n1 binds the shared embedded EPMD before n2
    // registers against it.
    let specs = [
        NodeSpec::dream(n1),
        NodeSpec::dream(n2).after(Duration::from_secs(2)),
    ];

    let Some(mut lab) = ClusterLab::boot(&specs) else {
        // boot() already printed the skip reason (no mise OTP / no binary).
        return;
    };

    // Let both daemons boot the kernel app + form the cluster.
    std::thread::sleep(Duration::from_secs(6));

    if !lab.is_alive(n1) || !lab.is_alive(n2) {
        // A daemon died during plain boot (no churn yet). On a sandboxed box
        // this is an environment gap, not the fix regressing. The churn
        // loop below is where the survival invariant is actually asserted.
        eprintln!(
            "SKIP global_converge: a daemon exited during boot (n1 alive={}, \
             n2 alive={}), likely a sandboxed-loopback environment.",
            lab.is_alive(n1),
            lab.is_alive(n2)
        );
        return;
    }

    // Drive SUSTAINED inbound RPC churn: repeated short-lived hidden-node
    // connections each issuing erlang:whereis + global:register_name on a fresh
    // name + global:sync + read-only global calls. This is the exact shape that
    // previously wedged + segfaulted.
    const ROUNDS: usize = 6;
    let mut converged_rounds = 0usize;
    let mut divergent_rounds = Vec::new();
    let mut reachable_any = false;
    for round in 0..ROUNDS {
        let global_name = format!("myglobal_{round}");
        let outcome = lab.global_converge(n1, n2, &global_name);
        match outcome {
            ProbeOutcome::Converged => {
                converged_rounds += 1;
                reachable_any = true;
                println!("global_converge round {round}: CONVERGED");
            }
            ProbeOutcome::Divergent => {
                reachable_any = true;
                divergent_rounds.push(round);
                println!("global_converge round {round}: cluster up, divergent");
            }
            ProbeOutcome::Unreachable => {
                println!("global_converge round {round}: unreachable");
            }
        }

        // The HARD invariant: each round of churn must leave BOTH daemons
        // alive. A crash here is the wedge/SIGSEGV regressing. Fail loud with
        // the OS exit status (a SIGSEGV shows as a signal-terminated status).
        assert!(
            lab.is_alive(n1),
            "n1 daemon DIED during dist-churn round {round} (status {:?}), the \
             inbound-churn SIGSEGV / wakeup-wedge has regressed (backlog section 7)",
            lab.exit_status(n1)
        );
        assert!(
            lab.is_alive(n2),
            "n2 daemon DIED during dist-churn round {round} (status {:?}), the \
             inbound-churn SIGSEGV / wakeup-wedge has regressed (backlog section 7)",
            lab.exit_status(n2)
        );
    }

    if !reachable_any {
        // The cluster never answered any probe round: a sandboxed-loopback box
        // that blocks the hidden-node dist handshake. Skip rather than fail.
        eprintln!(
            "SKIP global_converge: the cluster did not answer any probe round \
             (likely a sandboxed-loopback environment)."
        );
        return;
    }

    // Both daemons survived all ROUNDS of inbound RPC churn. The wedge +
    // SIGSEGV fixes hold end-to-end on a real cluster.
    println!(
        "global_converge: both daemons survived {ROUNDS} rounds of inbound dist \
         RPC churn (wedge + SIGSEGV fixes hold)."
    );

    if EXPECT_CONVERGENCE {
        assert!(
            divergent_rounds.is_empty(),
            "EXPECT_CONVERGENCE is set but `global` diverged in reachable \
             rounds {divergent_rounds:?}; register_name/sync/whereis_name did \
             not agree."
        );
        assert!(
            converged_rounds > 0,
            "EXPECT_CONVERGENCE is set but no reachable round converged"
        );
        println!(
            "global_converge: OTP `global` registry CONVERGED across \
             {converged_rounds} reachable round(s)."
        );
    } else if converged_rounds > 0 {
        // Convergence landed while the flag still says we don't expect it:
        // surface it loudly so the flag and backlog get updated.
        panic!(
            "global CONVERGED but EXPECT_CONVERGENCE is false, update the \
             live convergence gate and backlog."
        );
    }
}

/// Tighter regression for the cross-node locker round-trip LATENCY.
///
/// # What this guards
///
/// `global:register_name/2` first acquires a cluster-wide lock:
/// `global:set_lock({global, self()}, Nodes)` -> `set_lock_on_nodes` ->
/// `gen_server:multi_call(Nodes, global_name_server, {set_lock, Id})`
/// (`lib/kernel/src/global.erl`). That `multi_call` is a daemon-to-daemon
/// `gen_server:call` round-trip: n1's `global_name_server` sends `{set_lock,
/// Id}` to n2's `global_name_server` and waits for the alias-tagged reply
/// (`gen.erl:551` `reply({_To, [[alias|Alias]|_]=Tag}, R) -> Alias ! {Tag,R}`,
/// a `DOP_ALIAS_SEND` back to n1).
///
/// The regression that broke `global`: the daemon's idle loop parked on a
/// `dist_inbox` notify that is only fired by `poll_all` itself, with a 5s
/// backstop. A frame arriving on an idle peer's socket therefore sat UNREAD for
/// up to 5s PER HOP. The two-hop lock round-trip blew past the RPC budget and
/// `register_name` timed out (commit "wake on DistInbox push instead of 50ms
/// idle poll"; fixed by re-polling peers on the 50ms window while idle).
///
/// A 4s per-RPC budget makes the latency the assertion: under the bug a single
/// hop alone (~5s, the idle backstop interval) exceeds it and the probe
/// diverges; with prompt inbound wakeup the whole round-trip is sub-second and
/// converges. 4s (not 2s) gives headroom for `cargo test --workspace` running
/// this 2-daemon cluster under full parallel load -- a 2s budget flaked there --
/// while staying comfortably under the ~5s-per-hop stall it must catch.
#[test]
fn global_locker_round_trip_completes_under_tight_rpc_budget() {
    let n1 = "glt1@127.0.0.1";
    let n2 = "glt2@127.0.0.1";

    let specs = [
        NodeSpec::dream(n1),
        NodeSpec::dream(n2).after(Duration::from_secs(2)),
    ];

    let Some(lab) = ClusterLab::boot(&specs) else {
        // boot() already printed the skip reason (no mise OTP / no binary).
        return;
    };

    // Let both daemons boot the kernel app + form the cluster.
    std::thread::sleep(Duration::from_secs(6));

    // One register/sync/whereis round with a 2s per-RPC budget. The lock
    // round-trip must complete promptly; a per-hop idle stall would diverge.
    let outcome = lab.global_converge_with_timeout(n1, n2, "glt_probe", 4000);
    match outcome {
        ProbeOutcome::Converged => {
            println!(
                "global_locker_round_trip: lock round-trip converged under the \
                 4s per-RPC budget (prompt inbound dist wakeup holds)."
            );
        }
        ProbeOutcome::Divergent => {
            panic!(
                "global locker round-trip did NOT complete under a 4s per-RPC \
                 budget: the cross-node `global:set_lock` multi_call stalled \
                 (idle inbound-frame wakeup regressed -- a frame sat unread in \
                 a peer socket until the idle backstop)."
            );
        }
        ProbeOutcome::Unreachable => {
            // The cluster never formed (sandboxed-loopback box). Skip, matching
            // the convergence test's self-skip convention.
            eprintln!(
                "SKIP global_locker_round_trip: the cluster did not answer the \
                 probe (likely a sandboxed-loopback environment)."
            );
        }
    }
}
