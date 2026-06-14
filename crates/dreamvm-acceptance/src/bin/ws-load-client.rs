//! `ws-load-client` -- the Phoenix-Channel WebSocket load driver binary.
//!
//! Drives N concurrent TLS WebSocket clients through the Phoenix.Channel
//! ping/pong round-trip against an already-running endpoint, prints a single
//! JSON result line, and exits. The orchestration script
//! `scripts/perf-phoenix-liveview-load.sh` runs it twice -- once against a
//! DREAM daemon, once against a C BEAM `erl`-booted node serving the same
//! compiled app -- and computes the DREAM/C-BEAM ratio against the 1.5x bar.
//!
//! See `crates/dreamvm-acceptance/src/ws_load.rs` for what the load path
//! exercises and its honest scope (server-side channel round-trip; a lower
//! bound proxy for LiveView-event throughput, not browser render).
//!
//! ## Usage
//!
//! ```text
//! ws-load-client \
//!   --port 4001 \
//!   --ca   /tmp/ca.pem \
//!   --cert /tmp/client.pem \
//!   --key  /tmp/client.key \
//!   --clients 32 \
//!   --duration-ms 5000
//! ```
//!
//! All flags are required except `--clients` (default 16), `--duration-ms`
//! (default 5000), and `--read-timeout-ms` (default 15000). Exit status is 0
//! on a completed run (even with some per-client errors -- the JSON reports
//! `errors`), 2 on a usage/arg error.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use dreamvm_acceptance::ws_load::{LoadConfig, run_load};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let mut port: Option<u16> = None;
    let mut ca: Option<PathBuf> = None;
    let mut cert: Option<PathBuf> = None;
    let mut key: Option<PathBuf> = None;
    let mut clients: usize = 16;
    let mut duration_ms: u64 = 5000;
    let mut read_timeout_ms: u64 = 15000;

    let mut i = 1;
    while i < args.len() {
        let flag = args[i].as_str();
        let val = || args.get(i + 1).cloned();
        match flag {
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
                 usage: ws-load-client --port P --ca CA --cert C --key K \
                 [--clients N] [--duration-ms MS] [--read-timeout-ms MS]"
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

    let result = rt.block_on(run_load(cfg));
    // Human-readable to stderr, machine-readable JSON to stdout (the script
    // greps stdout for the single JSON line).
    eprintln!(
        "ws-load-client: {} clients, {} roundtrips in {:.1}ms => {:.0} rt/s, \
         p50 {:.0}us p99 {:.0}us, {} errors",
        result.clients,
        result.total_roundtrips,
        result.wall.as_secs_f64() * 1000.0,
        result.throughput_per_sec,
        result.p50_us,
        result.p99_us,
        result.errors,
    );
    println!("{}", result.to_json());
    ExitCode::SUCCESS
}
