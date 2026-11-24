//! dist_storm -- a bounded distribution message/RPC storm driver.
//!
//! The load driver behind `scripts/perf-dist-throughput.sh` (the Class-3
//! distribution-throughput rig specified in
//! `docs/design/testing/remaining-perf-rigs.md`). It is the C-BEAM-relative analogue
//! of the in-process `perf-throughput.sh` workloads, but over the real dist
//! wire: it brings up a transient *hidden* prober node (the same shape
//! `cluster status` uses), dials a peer over the production EPMD + dist
//! handshake, and issues a BOUNDED storm of `rpc:call`s, timing each
//! round-trip in-process.
//!
//! Why an example, not a `cluster` subcommand: this is a measurement tool for
//! the release-readiness walk, not an operator surface. It lives next to the
//! cli crate so it reuses the exact `erly-rpc-tokio` / `erly-erldist-tokio`
//! connect + RPC machinery `cluster_cmd.rs` uses, but it does not bloat the
//! shipped `dreamvm-cli` command set.
//!
//! ## What it measures (per the design's three bar bullets)
//!
//! Each workload issues `rpc:call(Peer, erlang, byte_size, [Payload])` -- a
//! real BIF present identically on DREAM and C BEAM. `byte_size/1` forces the
//! full binary payload across the wire (encode on the prober, decode + BIF on
//! the peer) and returns its size, which doubles as a CHEAP CORRECTNESS GUARD:
//! the reply must equal the payload length, or the round-trip corrupted the
//! term. No `.beam` fixture is needed -- the workload term is a binary the
//! driver constructs, and the MFA is a core BIF.
//!
//! - `small` -- raw small-message throughput + RTT. `COUNT` round-trips of a
//!   short (`--payload`-byte, default 8) binary. Reports msgs/sec, bytes/sec,
//!   and RTT p50/p95/p99.
//! - `large` -- large-message + fragmentation throughput. Fewer, much bigger
//!   binaries (default 256 KiB, well past the ~64 KiB dist fragmentation
//!   threshold), so the fragmentation path is on the hot path. Reports the
//!   same metrics; bytes/sec is the headline.
//! - `erpc` -- `:erpc`-style RTT. Sequential single round-trips (latency, not
//!   throughput) so the percentiles are the pure dist round-trip latency.
//!
//! All three are the SAME rex/rpc round-trip over dist; the modes differ only
//! in payload size and reporting emphasis. (The dedicated `gen_rpc`/spawn
//! `erpc_call` path is exercised by `dreamvm-distribution`'s
//! `erpc_spawn_reply_roundtrip` correctness test; here the rex `rpc:call`
//! round-trip is the portable lever that works identically against an `erl`
//! peer for the C-BEAM ratio.)
//!
//! ## Bounds (no-runaway discipline -- design Section 1.5 / 4.2)
//!
//! - BOUNDED COUNT, never open-ended duration (`--count`, a fixed constant).
//! - PER-CALL timeout (`run_rpc_with_timeout`) and a GLOBAL wall-clock
//!   deadline (`--deadline-secs`); on either, the driver fails fast and
//!   reports partial results rather than hanging.
//! - The prober connection is dropped on exit (kill-on-drop teardown).
//!
//! This process is itself spawned UNDER the script's OS-level resource guard
//! (`systemd-run --user MemoryMax/RuntimeMaxSec`, or the `ulimit -v` + timeout
//! fallback) -- the defense-in-depth backstop the design mandates.
//!
//! ## Output (parsed by the script)
//!
//! `KEY: value` lines on stdout, matching the `perf-throughput.sh` convention:
//!
//! ```text
//! mode: small
//! count: 10000
//! payload_bytes: 8
//! ok: 10000
//! mismatch: 0
//! elapsed_us: 412345
//! msgs_per_sec: 24250.11
//! bytes_per_sec: 194000.9
//! rtt_p50_us: 38
//! rtt_p95_us: 71
//! rtt_p99_us: 130
//! ```
//!
//! Exit 0 on a completed run with zero mismatches; exit 1 on a connect
//! failure, a timeout/deadline, or a correctness mismatch.
//!
//! ## Usage
//!
//! ```text
//! cargo run -p dreamvm-cli --example dist_storm -- \
//!   --peer n2@127.0.0.1 --cookie COOKIE \
//!   --mode small --count 10000 --payload 8 \
//!   --self-name dream_storm@127.0.0.1 \
//!   --epmd 127.0.0.1:NNNN --deadline-secs 120
//! ```

use std::time::{Duration, Instant};

use erly_dist::rpc::{LocalCaller, Rpc, RpcEnvelope};
use erly_dist::tokio::rpc::{AsyncClient, DriveError};
use erly_dist::tokio::{ConnectOptions, DFlag, DFlags, HandshakeIdentity, HandshakeRole};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName};

// ---------------------------------------------------------------------------
// Tiny hand-rolled arg parser (no clap dep needed for an example).
// ---------------------------------------------------------------------------

struct Args {
    peer: String,
    cookie: String,
    self_name: String,
    mode: String,
    count: u64,
    payload: usize,
    epmd: Option<String>,
    call_timeout: Duration,
    deadline: Duration,
}

fn parse_args() -> Result<Args, String> {
    let mut peer = None;
    let mut cookie = String::new();
    let mut self_name = "dream_storm@127.0.0.1".to_string();
    let mut mode = "small".to_string();
    let mut count: u64 = 10_000;
    let mut payload: usize = 8;
    let mut epmd = None;
    let mut call_timeout = Duration::from_secs(10);
    let mut deadline = Duration::from_secs(120);

    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut next = || it.next().ok_or_else(|| format!("missing value for {flag}"));
        match flag.as_str() {
            "--peer" => peer = Some(next()?),
            "--cookie" => cookie = next()?,
            "--self-name" => self_name = next()?,
            "--mode" => mode = next()?,
            "--count" => count = next()?.parse().map_err(|e| format!("--count: {e}"))?,
            "--payload" => payload = next()?.parse().map_err(|e| format!("--payload: {e}"))?,
            "--epmd" => epmd = Some(next()?),
            "--call-timeout-secs" => {
                call_timeout = Duration::from_secs(
                    next()?
                        .parse()
                        .map_err(|e| format!("--call-timeout: {e}"))?,
                )
            }
            "--deadline-secs" => {
                deadline =
                    Duration::from_secs(next()?.parse().map_err(|e| format!("--deadline: {e}"))?)
            }
            "-h" | "--help" => return Err("help".to_string()),
            other => return Err(format!("unknown flag: {other}")),
        }
    }

    Ok(Args {
        peer: peer.ok_or("--peer is required")?,
        cookie,
        self_name,
        mode,
        count,
        payload,
        epmd,
        call_timeout,
        deadline,
    })
}

#[derive(Debug, thiserror::Error)]
enum StormError {
    #[error("rpc round-trip timed out for {call}")]
    Timeout { call: &'static str },
    #[error("dist channel went down before {call} completed")]
    NodeDown { call: &'static str },
    #[error("async driver task ended unexpectedly during {call}")]
    DriverGone { call: &'static str },
    #[error("adapter error: {0}")]
    Adapter(Box<dyn std::error::Error + Send + Sync>),
}

impl<E: std::error::Error + Send + Sync + 'static> From<DriveError<E>> for StormError {
    fn from(e: DriveError<E>) -> Self {
        match e {
            DriveError::Timeout { label, .. } => Self::Timeout { call: label },
            DriveError::NodeDown { label, .. } => Self::NodeDown { call: label },
            DriveError::Adapter(e) => Self::Adapter(Box::new(e)),
            DriveError::DriverGone { label } => Self::DriverGone { call: label },
            // Unreachable while the erpc mode drives the rex path. When it
            // adopts AsyncClient::erpc_call, promote this to a typed variant
            // (a peer without DFLAG_SPAWN is a real, reportable condition).
            DriveError::SpawnNotNegotiated { label } => Self::DriverGone { call: label },
        }
    }
}

fn main() -> std::process::ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            if msg == "help" {
                eprintln!("{}", include_str!("dist_storm_help.txt"));
                return std::process::ExitCode::SUCCESS;
            }
            eprintln!("dist_storm: {msg}");
            return std::process::ExitCode::from(2);
        }
    };

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("dist_storm: failed to build tokio runtime: {e}");
            return std::process::ExitCode::from(2);
        }
    };

    match runtime.block_on(run(args)) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("dist_storm: {e}");
            std::process::ExitCode::from(1)
        }
    }
}

async fn run(args: Args) -> Result<(), String> {
    let local_name =
        NodeName::parse(&args.self_name).map_err(|e| format!("bad --self-name: {e}"))?;
    let peer_name = NodeName::parse(&args.peer).map_err(|e| format!("bad --peer: {e}"))?;

    // Hidden prober node (no Published flag) so we do not pollute the peer's
    // nodes/0. Plaintext dist -- matches the daemon's default (no TLS unless
    // configured); the script's daemons run plaintext for this rig.
    let dflags = DFlags::default();
    let identity = HandshakeIdentity::new(local_name, 1, HandshakeRole::Initiator, dflags);

    // Point the prober at the rig's private EPMD (the daemons register there,
    // not the well-known 4369) so port_please resolves the peer's dist port.
    let mut opts = ConnectOptions::default();
    if let Some(addr) = &args.epmd {
        let resolved: std::net::SocketAddr = addr
            .parse()
            .map_err(|e| format!("bad --epmd {addr:?}: {e}"))?;
        opts.epmd_address = resolved;
    }

    let conn = match erly_dist::tokio::connect(&identity, &peer_name, &args.cookie, &opts).await {
        Ok(c) => c,
        Err(e) => return Err(format!("could not connect to {}: {e}", args.peer)),
    };

    let creation = conn.local_creation();
    let local_for_rpc = LocalCaller::try_from_raw(conn.local_node_name().clone(), creation)
        .or_else(|| LocalCaller::try_from_raw(conn.local_node_name().clone(), 1))
        .ok_or("could not build LocalCaller")?;
    let spawn_negotiated = conn.negotiated_flags().contains(DFlag::Spawn);
    let rpc = Rpc::new(local_for_rpc, spawn_negotiated);
    let client: AsyncClient<erly_dist::tokio::DistConnection, StormError> =
        AsyncClient::spawn(conn, rpc);

    // The workload payload: a binary of `--payload` bytes. byte_size/1 returns
    // its length, which is the correctness oracle.
    let payload: Vec<u8> = vec![0x5au8; args.payload];
    let expected_size = args.payload as i64;
    let byte_size = Atom::from_utf8(b"byte_size").expect("byte_size atom");
    let erlang = Atom::from_utf8(b"erlang").expect("erlang atom");

    // One warm-up round-trip (discarded) so the first sample doesn't carry
    // connection-setup jitter.
    let _ = one_call(&client, &erlang, &byte_size, &payload, args.call_timeout).await;

    let global_deadline = Instant::now() + args.deadline;
    let mut rtts_us: Vec<u128> = Vec::with_capacity(args.count as usize);
    let mut ok: u64 = 0;
    let mut mismatch: u64 = 0;

    let start = Instant::now();
    for _ in 0..args.count {
        if Instant::now() >= global_deadline {
            // Hit the global wall-clock cap: record it as the finding (the
            // design treats a cap-hit as a result, not a retry-bigger).
            report_capped(&args, ok, mismatch, &rtts_us, start.elapsed());
            return Err(format!(
                "GLOBAL DEADLINE hit after {} of {} calls ({} s cap) -- recorded as the finding",
                ok + mismatch,
                args.count,
                args.deadline.as_secs()
            ));
        }
        let t0 = Instant::now();
        let reply = one_call(&client, &erlang, &byte_size, &payload, args.call_timeout).await;
        let dt = t0.elapsed();
        match reply {
            Ok(term) => {
                rtts_us.push(dt.as_micros());
                if term_as_int(&term) == Some(expected_size) {
                    ok += 1;
                } else {
                    mismatch += 1;
                }
            }
            Err(e) => {
                // Per-call timeout / nodedown: fail fast, report partials.
                report_capped(&args, ok, mismatch, &rtts_us, start.elapsed());
                return Err(format!(
                    "round-trip failed at call {}: {e}",
                    ok + mismatch + 1
                ));
            }
        }
    }
    let elapsed = start.elapsed();

    report(&args, ok, mismatch, &rtts_us, elapsed);

    if mismatch > 0 {
        return Err(format!(
            "{mismatch} correctness mismatch(es): a round-trip returned the wrong byte_size"
        ));
    }
    Ok(())
}

async fn one_call(
    client: &AsyncClient<erly_dist::tokio::DistConnection, StormError>,
    module: &Atom,
    function: &Atom,
    payload: &[u8],
    timeout: Duration,
) -> Result<Term, StormError> {
    let env = RpcEnvelope {
        module: module.clone(),
        function: function.clone(),
        args: Term::List {
            elements: vec![Term::Binary(payload.to_vec())],
            tail: Box::new(Term::Nil),
        },
        label: "erlang:byte_size/1",
    };
    client.run_rpc_with_timeout(env, timeout).await
}

fn term_as_int(t: &Term) -> Option<i64> {
    match t {
        // ETF small-int (a single byte, SMALL_INTEGER_EXT) and the 32-bit
        // INTEGER_EXT cover every byte_size result up to ~2 GiB -- well past
        // any payload this rig sends.
        Term::SmallInteger(v) => Some(*v as i64),
        Term::Integer(v) => Some(*v as i64),
        _ => None,
    }
}

fn percentile(sorted_us: &[u128], pct: f64) -> u128 {
    if sorted_us.is_empty() {
        return 0;
    }
    // Nearest-rank percentile.
    let rank = (pct / 100.0 * sorted_us.len() as f64).ceil() as usize;
    let idx = rank.saturating_sub(1).min(sorted_us.len() - 1);
    sorted_us[idx]
}

fn report(args: &Args, ok: u64, mismatch: u64, rtts_us: &[u128], elapsed: Duration) {
    emit(args, ok, mismatch, rtts_us, elapsed, false);
}

fn report_capped(args: &Args, ok: u64, mismatch: u64, rtts_us: &[u128], elapsed: Duration) {
    emit(args, ok, mismatch, rtts_us, elapsed, true);
}

fn emit(args: &Args, ok: u64, mismatch: u64, rtts_us: &[u128], elapsed: Duration, capped: bool) {
    let done = ok + mismatch;
    let elapsed_us = elapsed.as_micros().max(1);
    let secs = elapsed.as_secs_f64().max(1e-9);
    let msgs_per_sec = done as f64 / secs;
    let bytes_per_sec = (done as f64 * args.payload as f64) / secs;

    let mut sorted = rtts_us.to_vec();
    sorted.sort_unstable();

    println!("mode: {}", args.mode);
    println!("capped: {}", if capped { "true" } else { "false" });
    println!("count: {}", args.count);
    println!("completed: {done}");
    println!("payload_bytes: {}", args.payload);
    println!("ok: {ok}");
    println!("mismatch: {mismatch}");
    println!("elapsed_us: {elapsed_us}");
    println!("msgs_per_sec: {msgs_per_sec:.2}");
    println!("bytes_per_sec: {bytes_per_sec:.2}");
    println!("rtt_p50_us: {}", percentile(&sorted, 50.0));
    println!("rtt_p95_us: {}", percentile(&sorted, 95.0));
    println!("rtt_p99_us: {}", percentile(&sorted, 99.0));
}
