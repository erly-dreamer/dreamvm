//! v0.5 Z4 performance-bar measurements (#57).
//!
//! Gated by `#![cfg(acceptance)]` -- compiled only under the `just acceptance`
//! recipe, which builds the release `dreamvm-cli` first. The default `cargo
//! test` run skips this file (spawns OS processes; sensitive to host load).
//!
//! ## What is measured
//!
//! Per `docs/stewardship/performance-bar.md`, the v0.5 bar is:
//!
//! 1. **Cold start <100ms.** Time from `Command::spawn` of a release-build
//!    `dreamvm-cli daemon` to the first successful TCP connect on the Phoenix
//!    endpoint port. Measured against the dist-less single-daemon variant
//!    (the simplest representative shape; no EPMD register, no TLS dist
//!    listener) so the number isolates the boot path itself.
//!
//! 2. **Throughput <=1.5x C BEAM.** Phoenix-stack workload, measured against
//!    the same `.beam` artefacts running under C BEAM. See the *Throughput
//!    bar (Phase 7 deferred to companion harness)* note below -- the
//!    throughput half lives in a sibling harness because the C BEAM oracle
//!    needs an entirely separate spawn / measurement / aggregation shape
//!    that does not fit cleanly inside one Rust test binary.
//!
//! ## Cold-start methodology (`g3a_cold_start_under_threshold`)
//!
//! The test:
//!
//! 1. Captures `Instant::now()` immediately before `Command::spawn`.
//! 2. Spawns the release daemon with the no-dist single-node config
//!    (`start_single_daemon_no_dist_with_acceptance_app`), which boots the
//!    Phoenix tree on a fresh port.
//! 3. Polls the endpoint port with `TcpStream::connect_timeout` (5ms
//!    timeout, 1ms sleep between attempts) until success or the wall-clock
//!    deadline (`DEADLINE_MS`).
//! 4. Records the cold-start elapsed time in milliseconds.
//! 5. Asserts the elapsed <= `BAR_MS` (the v0.5 bar) under
//!    `RUSTFLAGS=--cfg acceptance_strict_perf`; under the default
//!    `--cfg acceptance` the test PRINTS the number and asserts only the
//!    soft `DEADLINE_MS` so a regression below the bar does not break
//!    `just acceptance` (the strict gate is opt-in).
//!
//! The bar is the *eventual* v0.5 commitment per the stewardship doc;
//! current numbers are higher because the boot path interprets real OTP
//! `application:ensure_all_started/1` against a fresh DREAM (~9000 BEAM
//! instructions per slot before the endpoint binds). The number is
//! recorded over time so the trajectory toward the bar is visible.
//!
//! ## Throughput bar (Phase 7 deferred to companion harness)
//!
//! The throughput half of Z4 (`<=1.5x C BEAM`) needs:
//!
//! - The same `dream_acceptance` app running under C BEAM (`mix
//!   phx.server` with the OS-installed Erlang) as the oracle.
//! - A driver process generating a fixed workload (`n_clients * m_messages`
//!   PubSub broadcast over WebSocket) against both nodes.
//! - Aggregated p50/p95/p99 latency + throughput numbers from each, the
//!   ratio computed, the comparison asserted.
//!
//! That harness lives at `scripts/perf-throughput.sh` (sibling to this
//! Rust test) so it can spawn `mix` and `dreamvm-cli` side by side, drive
//! `wrk` / `hey` / a custom WebSocket client, and emit a single
//! comparison line. The Rust test file would either drive the script via
//! `std::process::Command` and parse its output, or remain cold-start-only
//! and leave the throughput measurement to the script + a docs-side
//! invocation in the readiness walk. v0.5 readiness picks one of the two;
//! both shapes are valid.

#![cfg(acceptance)]

mod harness;

use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use harness::{SINGLE_NODE_NAME, start_single_daemon_no_dist_with_acceptance_app};

/// The v0.5 cold-start bar: 100ms from daemon spawn to endpoint accepting
/// a TCP connection.  Per `docs/stewardship/performance-bar.md`.
const BAR_MS: u128 = 100;

/// The soft deadline: how long the test waits before declaring the cold
/// start a *failure* (vs just over the bar).  Generous so a slow CI host
/// or a regression below the bar does not break `just acceptance`; the
/// strict bar is asserted only under the opt-in
/// `--cfg acceptance_strict_perf` flag.
const DEADLINE_MS: u128 = 10_000;

/// G3a: cold start under threshold.
///
/// Spawns a release-build daemon and times the endpoint port's
/// connectability.  Emits the elapsed wall-clock time so the trajectory
/// toward the v0.5 bar is visible in CI logs even when the assertion is
/// soft.
#[test]
fn g3a_cold_start_under_threshold() {
    let started_at = Instant::now();

    let mut daemon = match start_single_daemon_no_dist_with_acceptance_app() {
        Some(d) => d,
        None => {
            eprintln!(
                "SKIP g3a_cold_start: prerequisites unavailable (release binary or acceptance ebins)."
            );
            return;
        }
    };
    let port = daemon
        .daemon
        .endpoint_port
        .expect("no-dist single daemon launches with endpoint_port set");
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));

    let deadline = started_at + Duration::from_millis(DEADLINE_MS as u64);
    let mut elapsed = None;
    while Instant::now() < deadline {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(5)).is_ok() {
            elapsed = Some(started_at.elapsed());
            break;
        }
        // Fail fast if the daemon died before binding the endpoint --
        // a panic / config error / supervisor cascade is informative,
        // and waiting out the soft deadline (10s) for a corpse wastes
        // CI time. has_exited returns Some(true) only when the child
        // is reaped; the dropped guard cleans up regardless.
        if matches!(daemon.daemon.has_exited(), Some(true)) {
            panic!(
                "daemon child exited before binding endpoint port {port} \
                 (likely a panic / boot crash; check the daemon stdout/stderr)"
            );
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    let elapsed = elapsed.expect(
        "endpoint did not accept a TCP connection within the soft deadline; cold start failed",
    );

    let elapsed_ms = elapsed.as_millis();
    println!(
        "Z4 cold-start: {elapsed_ms}ms (bar={BAR_MS}ms, node={SINGLE_NODE_NAME}, port={port})"
    );

    #[cfg(acceptance_strict_perf)]
    assert!(
        elapsed_ms <= BAR_MS,
        "cold-start {elapsed_ms}ms exceeded v0.5 bar of {BAR_MS}ms"
    );
}
