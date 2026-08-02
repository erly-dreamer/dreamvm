//! `ws-load-client`, the Phoenix-Channel / LiveView WebSocket load driver.
//!
//! Drives load against an already-running Phoenix endpoint over real TLS
//! WebSockets, prints a single JSON result line, and exits. The orchestration
//! script runs it twice per mode (once against a DREAM daemon, once against a C
//! BEAM `erl`-booted node serving the same compiled app) and compares the two
//! throughput and latency numbers.
//!
//! See the `ws_load` module for what each mode exercises and its scope.
//!
//! ## Modes (`--mode`)
//!
//! - `pingpong` (default): synchronous Phoenix.Channel ping/pong round-trip
//!   under N concurrent clients. JSON: `throughput_per_sec`, `p50_us`,
//!   `p99_us`.
//! - `saturation`: concurrent-in-flight ping/pong (pipeline depth `--pipeline`
//!   per client) for the absolute throughput knee. Pass
//!   `--roundtrips-per-client` for identical fixed work on two VMs; otherwise
//!   the run uses `--duration-ms`. JSON names the selected work limit.
//! - `fanout`: PubSub broadcast fan-out. N subscriber LiveViews on one topic,
//!   one publisher fires `--bumps` broadcasts, every subscriber re-renders and
//!   pushes a diff. JSON: `deliveries_per_sec`, `fanout_p50_us`,
//!   `fanout_p99_us`.
//! - `presence`: Presence join/leave churn. `--churns` LiveViews join and leave
//!   a topic, an observer times the `presence_diff` propagation. JSON:
//!   `diffs_per_sec`, `p50_us`, `p99_us`.
//! - `http`: the `GET /api/work?n=..&size=..` work endpoint (compute, GC, JSON,
//!   ETS) under N concurrent clients. JSON: `requests`, `throughput_per_sec`,
//!   `p50_us`, `p99_us`.
//! - `mixed`: the weighted basket. Each client is assigned to one of the
//!   classes above by `--mix-weights` (default `40,0,15,10,20`: the four
//!   real-application classes; `saturation` is weighted 0, a synthetic
//!   diagnostic measured in isolation, not co-loaded). All assigned classes run
//!   concurrently. Prints one JSON line per populated class
//!   (`"mode":"mixed"`, tagged `"class"`) plus a `"mode":"mixed-summary"` line,
//!   so the aggregate step computes per-class ratios.
//!
//! ## Usage
//!
//! ```text
//! ws-load-client --mode pingpong \
//!   --port 4001 --ca ca.pem --cert client.pem --key client.key \
//!   --clients 32 --duration-ms 5000
//!
//! ws-load-client --mode mixed \
//!   --port 4001 --ca ca.pem --cert client.pem --key client.key \
//!   --clients 64 --duration-ms 10000 \
//!   --mix-weights 40,0,15,10,20 --work-n 64 --work-size 4 --mix-seed 1
//! ```
//!
//! `--port`, `--ca`, `--cert`, `--key` are required. `--clients` (default 16),
//! `--duration-ms` (default 5000), `--read-timeout-ms` (default 15000),
//! `--pipeline` (default 8, saturation/mixed), `--roundtrips-per-client`
//! (optional positive integer, saturation only), `--bumps` (default 50,
//! fanout/mixed), `--churns` (default 30, presence/mixed), `--work-n`
//! (default 64, http/mixed), `--work-size` (default 4, http/mixed),
//! `--mix-weights` (default `40,0,15,10,20`; positional `a,b,c,d,e` or named
//! `pingpong=..,http=..`), `--mix-seed` (default 1, mixed only) are optional.
//! Exit status 0 on a completed run, 2 on a usage or arg error.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use dreamvm_acceptance::ws_load::{
    LoadConfig, MixParams, MixWeights, run_fanout, run_http, run_load, run_mixed,
    run_presence_churn, run_saturation, run_saturation_fixed,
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
    let mut roundtrips_per_client: Option<u64> = None;
    let mut bumps: u64 = 50;
    let mut churns: u64 = 30;
    let mut work_n: u64 = 64;
    let mut work_size: u64 = 4;
    let mut mix_weights_spec: Option<String> = None;
    let mut mix_seed: u64 = 1;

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
            "--roundtrips-per-client" => {
                roundtrips_per_client = match val().and_then(|v| v.parse().ok()) {
                    Some(value @ 1..) => Some(value),
                    _ => {
                        eprintln!(
                            "ws-load-client: --roundtrips-per-client must be a positive integer"
                        );
                        return ExitCode::from(2);
                    }
                };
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
            "--work-n" => {
                if let Some(v) = val().and_then(|v| v.parse().ok()) {
                    work_n = v;
                }
            }
            "--work-size" => {
                if let Some(v) = val().and_then(|v| v.parse().ok()) {
                    work_size = v;
                }
            }
            "--mix-weights" => mix_weights_spec = val(),
            "--mix-seed" => {
                if let Some(v) = val().and_then(|v| v.parse().ok()) {
                    mix_seed = v;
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
                 usage: ws-load-client [--mode pingpong|saturation|fanout|presence|http|mixed] \
                 --port P --ca CA --cert C --key K \
                 [--clients N] [--duration-ms MS] [--read-timeout-ms MS] \
                 [--pipeline D] [--roundtrips-per-client N] [--bumps K] [--churns N] \
                 [--work-n N] [--work-size K] \
                 [--mix-weights a,b,c,d,e] [--mix-seed S]"
            );
            return ExitCode::from(2);
        }
    };
    if roundtrips_per_client.is_some() && mode != "saturation" {
        eprintln!("ws-load-client: --roundtrips-per-client is only valid with --mode saturation");
        return ExitCode::from(2);
    }
    if roundtrips_per_client.is_some() && clients == 0 {
        eprintln!("ws-load-client: fixed-work saturation requires at least one client");
        return ExitCode::from(2);
    }

    // Parse the mix weights up front so a bad spec fails fast (before booting
    // the runtime or touching the network).
    let mix_weights = match mix_weights_spec.as_deref() {
        Some(spec) => match MixWeights::parse(spec) {
            Ok(w) => w,
            Err(e) => {
                eprintln!("ws-load-client: --mix-weights: {e}");
                return ExitCode::from(2);
            }
        },
        None => MixWeights::default(),
    };
    let mix_params = MixParams {
        pipeline,
        bumps,
        churns,
        work_n,
        work_size,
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
            let r = match roundtrips_per_client {
                Some(roundtrips) => rt.block_on(run_saturation_fixed(cfg, pipeline, roundtrips)),
                None => rt.block_on(run_saturation(cfg, pipeline)),
            };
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
        "http" => {
            let r = rt.block_on(run_http(cfg, work_n, work_size));
            eprintln!(
                "ws-load-client[http]: {} clients, {} requests (n={} size={}) in {:.1}ms => \
                 {:.0} req/s, p50 {:.0}us p99 {:.0}us, {} errors",
                r.clients,
                r.total_requests,
                work_n,
                work_size,
                r.wall.as_secs_f64() * 1000.0,
                r.throughput_per_sec,
                r.p50_us,
                r.p99_us,
                r.errors,
            );
            println!("{}", r.to_json());
        }
        "mixed" => {
            let r = rt.block_on(run_mixed(cfg, mix_weights, mix_params, mix_seed));
            eprintln!(
                "ws-load-client[mixed]: {} clients across {} classes, weights {:?} seed {}",
                r.total_clients,
                r.per_class.len(),
                r.weights.weights,
                r.seed,
            );
            for c in &r.per_class {
                eprintln!(
                    "  [{}] {} clients => {} events, {:.0}/s, p50 {:.0}us p99 {:.0}us, {} errors",
                    c.class.label(),
                    c.clients,
                    c.total_events,
                    c.throughput_per_sec,
                    c.p50_us,
                    c.p99_us,
                    c.errors,
                );
            }
            // One machine-readable line per class + a summary line.
            println!("{}", r.to_json_lines());
        }
        other => {
            eprintln!(
                "ws-load-client: unknown --mode {other} \
                 (expected pingpong|saturation|fanout|presence|http|mixed)"
            );
            return ExitCode::from(2);
        }
    }

    ExitCode::SUCCESS
}
