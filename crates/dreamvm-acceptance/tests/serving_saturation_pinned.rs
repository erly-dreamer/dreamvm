//! Serving saturation correctness gate under fixed scheduler residency.
//!
//! Boots a dist-less serving daemon at `+S4` and drives concurrent pipelined
//! WebSocket clients. Every physical owner continues its full run loop, but a
//! resident never transfers between owners. The gate exercises multi-owner
//! runtime saturation and checks that pinned delivery remains live without
//! misrouted replies. It does not observe the home of a particular handler.
//!
//! ## Status
//!
//! This gate preserves the nonmovement part of the former serving migration
//! stress: two saturation rounds must complete with no client error and the
//! captured log must contain no reply-misroute signature. Run it with:
//!
//! ```text
//! just acceptance-fixtures   # once
//! cargo build --release -p dreamvm-cli
//! DREAMVM_BIN=$HOME/dream-<slot>-disk/release/dreamvm \
//!   RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance \
//!   --test serving_saturation_pinned -- --nocapture --test-threads=1
//! ```
//!
//! ## Correctness gate
//!
//! 1. **0 errors:** every request completes, with no misrouted-reply signature in
//!    the daemon log.
//! 2. **No stall:** nonzero round-trips complete inside the load window.
//! 3. **Holds across repeated load:** two saturation rounds both pass.
//!
//! Correctness-only: this asserts liveness and routing, not a throughput ratio.
//!
//! ## Gating
//!
//! `#![cfg(acceptance)]`. Built via `just acceptance` (sets `RUSTFLAGS=--cfg
//! acceptance` + provisions the release binary + ebins); a plain `cargo test`
//! compiles this to an empty binary. The starter returns a clean SKIP when the
//! acceptance ebins or release binary are absent.
#![cfg(acceptance)]

use std::time::Duration;

mod harness;

use dreamvm_acceptance::ws_load::{LoadConfig, run_saturation};
use harness::start_captured_pinned_serving_daemon_at;

/// The number of scheduler threads the gate boots the daemon with. `+S4` is the
/// canonical saturation-gate width: enough physical owners to exercise the
/// multi-owner runtime, small enough to stay well inside a 32-core box.
const SCHEDULERS: usize = 4;

/// Concurrent saturation clients. 32 is the count that first reproduced the
/// stall at ~100% per-client trip probability on the failing binaries.
const CLIENTS: usize = 32;

/// In-flight pipelined pings per client. This saturation depth drives the
/// steady-state burst-delivery window where the misroute lives.
const PIPELINE: usize = 8;

/// The daemon-log signature of the ADR 0022 reply-routing seam defect: a
/// `gen_server:call` reply (`{[alias|Ref], _}`) delivered to the wrong process,
/// which logs an "unexpected message in handle_info/2".
const MISROUTE_SIGNATURE: &str = "received unexpected message in handle_info";

/// The downstream cascade of a misrouted `gen_server:call` reply: a stray reply
/// lands on the default `logger` handler, which crashes and is removed. A SECOND,
/// independent witness of the same routing defect. It can surface even in the rare
/// run where the `handle_info` warning is filtered, so the gate treats a nonzero
/// count of either signature as a hard failure, guarding against a
/// vacuous pass on a partially-captured log).
const REMOVED_HANDLER_SIGNATURE: &str = "removed_failing_handler";

#[test]
fn serving_saturation_pinned_has_no_stall_or_misroute() {
    let Some(mut captured) = start_captured_pinned_serving_daemon_at(SCHEDULERS) else {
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
        // Round 1.
        let r1 = run_saturation(mk_cfg(), PIPELINE).await;
        assert_eq!(
            r1.errors, 0,
            "gate (a) 0 errors: pinned serving saturation round 1 had {} errors \
             (a `pong-read` count is the delivery-misroute surfacing client-visibly); \
             {} roundtrips, {:.0} rt/s",
            r1.errors, r1.total_roundtrips, r1.throughput_per_sec
        );
        assert!(
            r1.total_roundtrips > 0,
            "gate (b) no stall: pinned serving saturation round 1 completed ZERO \
             roundtrips (the daemon served nothing because it deadlocked or stalled)"
        );

        // Round 2, the repeat-load arm of gate (c).
        let r2 = run_saturation(mk_cfg(), PIPELINE).await;
        assert_eq!(
            r2.errors, 0,
            "gate (c) holds across repeat load: round 2 had {} errors; {} roundtrips",
            r2.errors, r2.total_roundtrips
        );
        assert!(
            r2.total_roundtrips > 0,
            "gate (c): round 2 completed ZERO roundtrips (stall on the repeat load)"
        );

        eprintln!(
            "serving-saturation gate: round1 {} rt ({:.0} rt/s), round2 {} rt ({:.0} rt/s), \
             0 client errors both rounds",
            r1.total_roundtrips, r1.throughput_per_sec, r2.total_roundtrips, r2.throughput_per_sec
        );
    });

    // Orderly SIGTERM + wait so the daemon flushes delivery diagnostics before
    // the captured log is read.
    captured.single.daemon.terminate_and_wait();

    let log = std::fs::read_to_string(&captured.log_path).unwrap_or_default();

    // Gate (a), the log arm: NO misrouted `gen_server:call` reply. This is the
    // historical seam defect: a `{[alias|Ref], _}` reply delivered to the wrong
    // process. The client-error assertion above can pass on
    // a lucky run while the daemon still misroutes internally (a stray reply the
    // waiter never needed), so the log is the authoritative correctness signal.
    let misroutes = log.matches(MISROUTE_SIGNATURE).count();
    let removed_handlers = log.matches(REMOVED_HANDLER_SIGNATURE).count();
    assert_eq!(
        misroutes + removed_handlers,
        0,
        "gate (a) NO misroute: the daemon log shows {misroutes} misrouted gen_call \
         reply(ies) (`{MISROUTE_SIGNATURE} ...`) and {removed_handlers} \
         `{REMOVED_HANDLER_SIGNATURE}` logger crash(es), so a gen_call reply was \
         orphaned under pinned serving. Log tail:\n{}",
        log_tail(&log, 30)
    );

    // Non-vacuous-log guard: the gate's correctness assertions are only meaningful
    // if the daemon actually logged at `info` (the harness sets
    // `DREAMVM_LOG=info`). An empty or info-suppressed log would let the
    // `misroutes == 0` assertion pass while proving nothing.
    assert!(
        !log.trim().is_empty(),
        "vacuous gate: the captured daemon log is EMPTY; delivery diagnostics are \
         `info`-level, so an empty log means logging was suppressed and \
         the gate proves nothing. Ensure the harness launches with DREAMVM_LOG=info."
    );
}

/// Last `n` lines of `log`, for diagnostics on a failed assertion.
fn log_tail(log: &str, n: usize) -> String {
    let lines: Vec<&str> = log.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}
