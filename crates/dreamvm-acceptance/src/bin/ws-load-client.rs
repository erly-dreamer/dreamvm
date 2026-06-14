//! `ws-load-client` -- the Phoenix-Channel / LiveView WebSocket load driver.
//!
//! Drives load against an already-running Phoenix endpoint over real TLS
//! WebSockets, prints a single JSON result line, and exits. The orchestration
//! script `scripts/perf-phoenix-liveview-load.sh` runs it twice per mode --
//! once against a DREAM daemon, once against a C BEAM `erl`-booted node serving
//! the same compiled app -- and computes the DREAM/C-BEAM ratio against the
//! 1.5x bar.
//!
//! See `crates/dreamvm-acceptance/src/ws_load.rs` for what each mode exercises
//! and its honest scope.
//!
//! ## Modes (`--mode`)
//!
//! - `pingpong`   (default) -- synchronous Phoenix.Channel ping/pong round-trip
//!   under N concurrent clients. The Class-1 floor. JSON: `throughput_per_sec`,
//!   `p50_us`, `p99_us`.
//! - `saturation` -- concurrent-in-flight ping/pong (pipeline depth `--pipeline`
//!   per client) for the absolute throughput knee. JSON adds `pipeline`.
//! - `fanout`     -- PubSub broadcast fan-out: N subscriber LiveViews on one
//!   topic, one publisher fires `--bumps` broadcasts, every subscriber
//!   re-renders + pushes a diff. JSON: `deliveries_per_sec`, `fanout_p50_us`,
//!   `fanout_p99_us`.
//! - `presence`   -- Presence join/leave churn: `--churns` LVs join/leave a
//!   topic, an observer LV times the presence_diff propagation. JSON:
//!   `diffs_per_sec`, `p50_us`, `p99_us`.
//!
//! ## Usage
//!
//! ```text
//! ws-load-client --mode pingpong \
//!   --port 4001 --ca ca.pem --cert client.pem --key client.key \
//!   --clients 32 --duration-ms 5000
//! ```
//!
//! `--port`, `--ca`, `--cert`, `--key` are required. `--clients` (default 16),
//! `--duration-ms` (default 5000), `--read-timeout-ms` (default 15000),
//! `--pipeline` (default 8, saturation only), `--bumps` (default 50, fanout
//! only), `--churns` (default 30, presence only) are optional. Exit status 0
//! on a completed run, 2 on a usage/arg error.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use dreamvm_acceptance::ws_load::{
    LoadConfig, run_fanout, run_load, run_presence_churn, run_saturation,
};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let mut mode = String::from("pingpong");
    let mut port: Option<u16> = None;
    let mut ca: Option<PathBuf> = None;
    let mut cert: Option<PathBuf> = None;
    let mut key: Option<PathBuf> = None;
    let mut clients: usize = 16;
    let mut duration_ms: u64 = 5000;
    let mut read_timeout_ms: u64 = 15000;
    let mut pipeline: usize = 8;
    let mut bumps: u64 = 50;
    let mut churns: u64 = 30;

    let mut i = 1;
    while i < args.len() {
        let flag = args[i].as_str();
        let val = || args.get(i + 1).cloned();
        match flag {
            "--mode" => {
                if let Some(v) = val() {
                    mode = v;
                }
            }
            "--port" => port = val().and_then(|v| v.parse().ok()),
            "--ca" => ca = val().map(PathBuf::from),
            "--cert" => cert = val().map(PathBuf::from),
            "--key" => key = val().map(PathBuf::from),
            "--clients" => {
                if let Some(v) = val().and_then(|v| v.parse().ok()) {
                    clients = v;
                }
            }
            "--duration-ms" => {
                if let Some(v) = val().and_then(|v| v.parse().ok()) {
                    duration_ms = v;
                }
            }
            "--read-timeout-ms" => {
                if let Some(v) = val().and_then(|v| v.parse().ok()) {
                    read_timeout_ms = v;
                }
            }
            "--pipeline" => {
                if let Some(v) = val().and_then(|v| v.parse().ok()) {
                    pipeline = v;
                }
            }
            "--bumps" => {
                if let Some(v) = val().and_then(|v| v.parse().ok()) {
                    bumps = v;
                }
            }
            "--churns" => {
                if let Some(v) = val().and_then(|v| v.parse().ok()) {
                    churns = v;
                }
            }
            other => {
                eprintln!("ws-load-client: unknown flag {other}");
                return ExitCode::from(2);
            }
        }
        i += 2;
    }

    let (port, ca, cert, key) = match (port, ca, cert, key) {
        (Some(p), Some(ca), Some(c), Some(k)) => (p, ca, c, k),
        _ => {
            eprintln!(
                "ws-load-client: --port, --ca, --cert, --key are required\n\
                 usage: ws-load-client [--mode pingpong|saturation|fanout|presence] \
                 --port P --ca CA --cert C --key K \
                 [--clients N] [--duration-ms MS] [--read-timeout-ms MS] \
                 [--pipeline D] [--bumps K] [--churns N]"
            );
            return ExitCode::from(2);
        }
    };

    let cfg = LoadConfig {
        port,
        ca_pem: ca,
        client_cert: cert,
        client_key: key,
        clients,
        duration: Duration::from_millis(duration_ms),
        read_timeout: Duration::from_millis(read_timeout_ms),
    };

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("ws-load-client: failed to build tokio runtime: {e}");
            return ExitCode::from(2);
        }
    };

    match mode.as_str() {
        "pingpong" => {
            let r = rt.block_on(run_load(cfg));
            eprintln!(
                "ws-load-client[pingpong]: {} clients, {} roundtrips in {:.1}ms => \
                 {:.0} rt/s, p50 {:.0}us p99 {:.0}us, {} errors",
                r.clients,
                r.total_roundtrips,
                r.wall.as_secs_f64() * 1000.0,
                r.throughput_per_sec,
                r.p50_us,
                r.p99_us,
                r.errors,
            );
            println!("{}", r.to_json());
        }
        "saturation" => {
            let r = rt.block_on(run_saturation(cfg, pipeline));
            eprintln!(
                "ws-load-client[saturation]: {} clients x pipeline {}, {} roundtrips in \
                 {:.1}ms => {:.0} rt/s, p50 {:.0}us p99 {:.0}us, {} errors",
                r.clients,
                r.pipeline,
                r.total_roundtrips,
                r.wall.as_secs_f64() * 1000.0,
                r.throughput_per_sec,
                r.p50_us,
                r.p99_us,
                r.errors,
            );
            println!("{}", r.to_json());
        }
        "fanout" => {
            let r = rt.block_on(run_fanout(cfg, bumps));
            eprintln!(
                "ws-load-client[fanout]: {} subscribers, {} bumps => {} deliveries in \
                 {:.1}ms => {:.0} deliveries/s, fanout p50 {:.0}us p99 {:.0}us, {} errors",
                r.subscribers,
                r.bumps,
                r.total_deliveries,
                r.wall.as_secs_f64() * 1000.0,
                r.deliveries_per_sec,
                r.fanout_p50_us,
                r.fanout_p99_us,
                r.errors,
            );
            println!("{}", r.to_json());
        }
        "presence" => {
            let r = rt.block_on(run_presence_churn(cfg, churns));
            eprintln!(
                "ws-load-client[presence]: {} churns => {} diffs in {:.1}ms => \
                 {:.0} diffs/s, p50 {:.0}us p99 {:.0}us, {} errors",
                r.churns,
                r.diffs_observed,
                r.wall.as_secs_f64() * 1000.0,
                r.diffs_per_sec,
                r.p50_us,
                r.p99_us,
                r.errors,
            );
            println!("{}", r.to_json());
        }
        other => {
            eprintln!(
                "ws-load-client: unknown --mode {other} \
                 (expected pingpong|saturation|fanout|presence)"
            );
            return ExitCode::from(2);
        }
    }

    ExitCode::SUCCESS
}
