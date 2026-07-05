//! R6 serving steal-ON saturation correctness gate / repro (#153).
//!
//! The +S4 saturation gate that decides whether the serving path can flip to
//! steal-on-idle. Boots a dist-less serving daemon at `+S4` with
//! `DREAM_SERVING_STEAL=on` (the opt-in the daemon exposes for exactly this
//! measurement) and drives 32 concurrent pipelined-saturation WebSocket clients.
//!
//! ## Status: `#[ignore]`d REPRO -- the flip is BLOCKED (2026-07-04)
//!
//! When executed on a quiet box this test currently FAILS gate (a): steal-on
//! serving still misroutes `gen_server:call` replies. A `{[alias|Ref], _}` reply
//! is delivered to the WRONG process (it lands in `PingChannel`'s `handle_info/2`
//! as an "unexpected message"), which cascades into `{removed_failing_handler,
//! default}` logger errors and, intermittently, a client-visible `pong-read`
//! error. Reproduced twice at +S4 (~8.3k rt/s, 2600+ migrations each). Steal-OFF
//! is clean (0 migrations, 0 misroutes). So the message + signal FIFO folds are
//! repaired but the ADR 0022 alias cross-scheduler reply-ROUTING seam is not --
//! the flip cannot land until that hop is fixed. Details + root-cause direction:
//! `docs/perf/experiments/serving-multisched-stall.md` "GATE EXECUTED".
//!
//! This test is the executable gate for the seam-repair follow-up: when the
//! alias reply-routing hop is fixed, this passes and the `#[ignore]` (plus the
//! `serving_steal_enabled()` default in `daemon_cmd.rs`) flip to steal-on. Run it
//! with:
//!
//! ```text
//! just acceptance-fixtures   # once
//! cargo build --release -p dreamvm-cli
//! DREAM_CLI_BIN=$HOME/dream-<slot>-disk/release/dreamvm \
//!   RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance \
//!   --test serving_saturation_steal_on -- --ignored --nocapture --test-threads=1
//! ```
//!
//! ## The four-part correctness gate (`docs/perf/quiet-host-measurement.md` Part C)
//!
//! 1. **0 errors** -- every request completes; NO misrouted-reply signature in
//!    the daemon log. (The current blocker.)
//! 2. **No stall** -- nonzero round-trips complete inside the load window.
//! 3. **Siblings migrate** -- the wind-down line reports a NONZERO cross-scheduler
//!    migration count (work moved off the boot scheduler; the seam was exercised).
//! 4. **Holds across repeated load** -- two saturation rounds both pass. The
//!    per-binary layout-shake (rebuild + perturb) is the manual arm of the gate.
//!
//! Correctness-only: it asserts the serving path WORKS under steal-on (no stall,
//! no misroute, migration happens), NOT a throughput ratio (the DREAM-vs-C-BEAM
//! number is a quiet-host measurement, `scripts/perf-phoenix-liveview-load.sh`).
//!
//! ## Gating
//!
//! `#![cfg(acceptance)]` + `#[ignore]`. Built via `just acceptance` (sets
//! `RUSTFLAGS=--cfg acceptance` + provisions the release binary + ebins); a plain
//! `cargo test` compiles this to an empty binary. `#[ignore]` keeps it out of the
//! default acceptance run while the flip is blocked. The starter returns a clean
//! SKIP when the acceptance ebins or release binary are absent.
#![cfg(acceptance)]

use std::time::Duration;

mod harness;

use dreamvm_acceptance::ws_load::{LoadConfig, run_saturation};
use harness::start_captured_serving_daemon_at;

/// The number of scheduler threads the gate boots the daemon with. `+S4` is the
/// canonical saturation-gate width (Part C): enough siblings for steal-on-idle
/// to migrate handlers, small enough to stay well inside a 32-core box.
const SCHEDULERS: usize = 4;

/// Concurrent saturation clients. 32 is the count that first reproduced the
/// stall at ~100% per-client trip probability on the failing binaries.
const CLIENTS: usize = 32;

/// In-flight pipelined pings per client -- the saturation depth that drives the
/// steady-state burst-delivery window where the misroute lives.
const PIPELINE: usize = 8;

/// The daemon-log signature of the ADR 0022 reply-routing seam defect: a
/// `gen_server:call` reply (`{[alias|Ref], _}`) delivered to the wrong process,
/// which logs an "unexpected message in handle_info/2".
const MISROUTE_SIGNATURE: &str = "received unexpected message in handle_info";

/// The downstream cascade of a misrouted `gen_server:call` reply: a stray reply
/// lands on the default `logger` handler, which crashes and is removed. A SECOND,
/// independent witness of the same #168 defect -- it can surface even in the rare
/// run where the `handle_info` warning is filtered, so the gate treats a nonzero
/// count of EITHER signature as a hard failure (belt-and-suspenders against a
/// vacuous pass on a partially-captured log).
const REMOVED_HANDLER_SIGNATURE: &str = "removed_failing_handler";

#[test]
#[ignore = "BLOCKED: steal-on serving still misroutes gen_call replies (ADR 0022 \
            alias reply-routing seam); repro for the seam-repair follow-up. See \
            docs/perf/experiments/serving-multisched-stall.md."]
fn serving_saturation_steal_on_no_stall_and_migrates() {
    let Some(mut captured) = start_captured_serving_daemon_at(SCHEDULERS) else {
        // Clean SKIP: acceptance ebins or the release binary are not provisioned.
        return;
    };

    let port = captured
        .single
        .daemon
        .endpoint_port
        .expect("captured serving daemon allocates an endpoint port");
    let ca_pem = captured.single.pki.ca_pem.clone();
    let (cert, key) = captured.single.https_cert();
    let cert = cert.to_path_buf();
    let key = key.to_path_buf();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime for the load driver");

    let mk_cfg = || LoadConfig {
        port,
        ca_pem: ca_pem.clone(),
        client_cert: cert.clone(),
        client_key: key.clone(),
        clients: CLIENTS,
        duration: Duration::from_millis(4000),
        // Generous per-read timeout: a stall surfaces as a `pong-read` ERROR (a
        // completed run with nonzero errors), NOT the whole test hanging.
        read_timeout: Duration::from_millis(12_000),
    };

    rt.block_on(async {
        // Settle: let the Phoenix supervision tree (endpoint + PubSub + the
        // ThousandIsland acceptors) finish starting before the burst. Matches the
        // dist-less-daemon settle used by `channels.rs`.
        tokio::time::sleep(Duration::from_secs(8)).await;

        // --- Round 1 ---
        let r1 = run_saturation(mk_cfg(), PIPELINE).await;
        assert_eq!(
            r1.errors, 0,
            "gate (a) 0 errors: steal-on serving saturation round 1 had {} errors \
             (a `pong-read` count is the delivery-misroute surfacing client-visibly); \
             {} roundtrips, {:.0} rt/s",
            r1.errors, r1.total_roundtrips, r1.throughput_per_sec
        );
        assert!(
            r1.total_roundtrips > 0,
            "gate (b) no stall: steal-on serving saturation round 1 completed ZERO \
             roundtrips (the daemon served nothing -- a deadlock/stall)"
        );

        // --- Round 2 (repeat-load arm of gate (d)) ---
        let r2 = run_saturation(mk_cfg(), PIPELINE).await;
        assert_eq!(
            r2.errors, 0,
            "gate (d) holds across repeat load: round 2 had {} errors; {} roundtrips",
            r2.errors, r2.total_roundtrips
        );
        assert!(
            r2.total_roundtrips > 0,
            "gate (d): round 2 completed ZERO roundtrips (stall on the repeat load)"
        );

        eprintln!(
            "serving-saturation gate: round1 {} rt ({:.0} rt/s), round2 {} rt ({:.0} rt/s), \
             0 client errors both rounds",
            r1.total_roundtrips, r1.throughput_per_sec, r2.total_roundtrips, r2.throughput_per_sec
        );
    });

    // Orderly SIGTERM + wait so the daemon flushes its scheduler wind-down line
    // (the migration-count diagnostic) to the captured log before we read it.
    captured.single.daemon.terminate_and_wait();

    let log = std::fs::read_to_string(&captured.log_path).unwrap_or_default();

    // Gate (a), the log arm: NO misrouted `gen_server:call` reply. This is the
    // seam defect that currently blocks the flip -- a `{[alias|Ref], _}` reply
    // delivered to the wrong process. The client-error assertion above can pass on
    // a lucky run while the daemon still misroutes internally (a stray reply the
    // waiter never needed), so the log is the authoritative correctness signal.
    let misroutes = log.matches(MISROUTE_SIGNATURE).count();
    let removed_handlers = log.matches(REMOVED_HANDLER_SIGNATURE).count();
    assert_eq!(
        misroutes + removed_handlers,
        0,
        "gate (a) NO misroute: the daemon log shows {misroutes} misrouted gen_call \
         reply(ies) (`{MISROUTE_SIGNATURE} ...`) and {removed_handlers} \
         `{REMOVED_HANDLER_SIGNATURE}` logger crash(es) -- the #168 selective-receive \
         / cross-scheduler-wakeup seam is orphaning a delivered reply under steal-on \
         serving. This is the flip blocker. Log tail:\n{}",
        log_tail(&log, 30)
    );

    // Non-vacuous-log guard: the gate's correctness assertions are only meaningful
    // if the daemon actually LOGGED at `info` (the harness sets `DREAM_LOG=info`).
    // An empty / info-suppressed log would let the `misroutes == 0` assertion pass
    // while proving nothing -- so require the log to carry the boot-note surface
    // the daemon always emits at info under this config. The wind-down line
    // (asserted below via `parse_migration_count`) is the load-bearing witness;
    // this is the early, explicit tripwire.
    assert!(
        !log.trim().is_empty(),
        "vacuous gate: the captured daemon log is EMPTY -- the misroute/migration \
         signals are `info`-level, so an empty log means logging was suppressed and \
         the gate proves nothing. Ensure the harness launches with DREAM_LOG=info."
    );

    // Gate (c): siblings actually migrated (work moved off the boot scheduler).
    let migrations = parse_migration_count(&log).unwrap_or_else(|| {
        panic!(
            "gate (c) siblings migrate: no scheduler wind-down migration line in the \
             daemon log (expected `... N cross-scheduler migrations since boot`). \
             Log tail:\n{}",
            log_tail(&log, 30)
        )
    });
    assert!(
        migrations > 0,
        "gate (c) siblings migrate: the daemon reported {migrations} cross-scheduler \
         migrations -- ZERO means no work moved off the boot scheduler, so steal-on \
         serving was never exercised (the gate proves nothing)."
    );

    eprintln!(
        "serving-saturation gate: {migrations} cross-scheduler migrations, {misroutes} misroutes"
    );
}

/// Extract the migration count from the daemon's wind-down line:
/// `dreamvm daemon: scheduler wind-down: 4 schedulers, N cross-scheduler migrations since boot`.
fn parse_migration_count(log: &str) -> Option<u64> {
    let marker = "cross-scheduler migrations since boot";
    for line in log.lines() {
        if let Some(idx) = line.find(marker) {
            // The count is the last whitespace-delimited token before the marker.
            return line[..idx].split_whitespace().last()?.parse::<u64>().ok();
        }
    }
    None
}

/// Last `n` lines of `log`, for diagnostics on a failed assertion.
fn log_tail(log: &str, n: usize) -> String {
    let lines: Vec<&str> = log.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}
