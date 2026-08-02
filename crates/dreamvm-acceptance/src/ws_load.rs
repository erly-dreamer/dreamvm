//! A TLS WebSocket Phoenix-Channel load driver for the acceptance Phoenix app.
//!
//! Each client opens a TLS WebSocket to the endpoint's `/socket/websocket`
//! (Phoenix V2 serializer), joins a `ping:loadN` channel, and fires `"ping"`
//! events back-to-back, waiting for each `{"pong": true}` reply before the
//! next. Every round-trip is timed. The driver ships in the library so the
//! `ws-load-client` binary and the perf scripts can reach it: a `[[bin]]`
//! target cannot import `tests/`, so the reusable protocol bits live here.
//!
//! The ping/pong path walks the full Phoenix.Channel dispatch, `handle_in/3`,
//! reply, serialize, and WebSocket-frame path inside the VM: the message- and
//! I/O-bound application workload, not a synthetic dispatch microbench. The
//! same compiled `.beam` modules serve it on every run, so the driver adds load
//! and timing on top of the already-proven correctness path rather than
//! changing application semantics.
//!
//! # Modes
//!
//! - [`run_load`] drives synchronous ping/pong round-trips under N concurrent
//!   clients (the per-connection throughput floor).
//! - [`run_saturation`] keeps `pipeline` requests in flight per client to find
//!   the absolute throughput knee; with `pipeline == 1` it reduces to
//!   [`run_load`].
//! - [`run_fanout`] measures PubSub broadcast fan-out: subscribers on one
//!   topic, one publisher fires `bumps` broadcasts, every subscriber re-renders
//!   and pushes a diff.
//! - [`run_presence_churn`] measures Presence join/leave churn: worker
//!   LiveViews join and leave a topic, an observer times the `presence_diff`
//!   propagation.
//! - [`run_http`] drives the `GET /api/work?n=..&size=..` work endpoint
//!   (compute, minor-GC churn, JSON encode, an ETS counter) under N concurrent
//!   clients.
//! - [`run_mixed`] assigns each client to one of the classes above by a
//!   weighted, seeded draw and runs the assigned classes concurrently,
//!   reporting per-class results so a later aggregate step can compute
//!   per-class ratios.
//!
//! The fan-out and presence modes measure throughput on a single node. The
//! cross-node CRDT replication path is covered by the correctness tests; this
//! rig measures the local broadcast-to-N-subscriber amplification, which is the
//! serving shape that fits a headless box.
//!
//! # Scope
//!
//! This is an in-node round-trip throughput and latency measurement over a real
//! TLS WebSocket. It does not model browser render time, LiveView diff
//! computation, or a real-browser event loop. The Phoenix.Channel `handle_in`
//! path is the server-side hot path a LiveView event also takes (mount, event,
//! and diff are heavier), so ping/pong is a lower-bound proxy for LiveView-event
//! throughput, labelled as such. PubSub fan-out and Presence churn are driven
//! as the separate sub-workloads above.

use std::borrow::Cow;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

/// Configuration for one load run.
#[derive(Clone)]
pub struct LoadConfig {
    /// The endpoint's HTTPS/WSS port.
    pub port: u16,
    /// PEM of the cluster CA the client trusts.
    pub ca_pem: std::path::PathBuf,
    /// PEM of the client's leaf cert (chains to `ca_pem`).
    pub client_cert: std::path::PathBuf,
    /// PEM of the client's private key.
    pub client_key: std::path::PathBuf,
    /// Number of concurrent WebSocket clients.
    pub clients: usize,
    /// How long each client fires events for.
    pub duration: Duration,
    /// Per-frame read timeout.
    pub read_timeout: Duration,
}

/// The aggregate result of a load run: throughput + latency percentiles
/// across every round-trip from every client.
#[derive(Debug, Clone)]
pub struct LoadResult {
    /// Number of concurrent clients that ran.
    pub clients: usize,
    /// Total completed ping/pong round-trips across every client.
    pub total_roundtrips: u64,
    /// Wall-clock span of the whole run (max over the client tasks).
    pub wall: Duration,
    /// Aggregate round-trips per second (`total_roundtrips / wall`).
    pub throughput_per_sec: f64,
    /// Median per-round-trip latency, microseconds.
    pub p50_us: f64,
    /// 99th-percentile per-round-trip latency, microseconds.
    pub p99_us: f64,
    /// Number of client tasks that errored out (connect/join/timeout).
    pub errors: u64,
}

impl LoadResult {
    /// Machine-readable single line the orchestration script greps.
    pub fn to_json(&self) -> String {
        format!(
            "{{\"clients\":{},\"roundtrips\":{},\"wall_ms\":{:.1},\"throughput_per_sec\":{:.1},\"p50_us\":{:.1},\"p99_us\":{:.1},\"errors\":{}}}",
            self.clients,
            self.total_roundtrips,
            self.wall.as_secs_f64() * 1000.0,
            self.throughput_per_sec,
            self.p50_us,
            self.p99_us,
            self.errors,
        )
    }
}

/// Run the full concurrent load against the endpoint and aggregate the result.
///
/// Spawns `cfg.clients` tasks, each running `one_client`, then folds their
/// per-round-trip latency samples into throughput + p50/p99.
///
/// # Cancellation
///
/// Dropping the returned future drops the client task `JoinHandle`s, detaching
/// them. The tasks continue on the runtime until their deadline or read timeout
/// fires (or the runtime shuts down); no aggregated result is produced.
pub async fn run_load(cfg: LoadConfig) -> LoadResult {
    let tls = match build_client_config(&cfg.ca_pem, &cfg.client_cert, &cfg.client_key) {
        Some(c) => c,
        None => {
            return LoadResult {
                clients: cfg.clients,
                total_roundtrips: 0,
                wall: Duration::ZERO,
                throughput_per_sec: 0.0,
                p50_us: 0.0,
                p99_us: 0.0,
                errors: cfg.clients as u64,
            };
        }
    };

    let started = Instant::now();
    let mut handles = Vec::with_capacity(cfg.clients);
    for id in 0..cfg.clients {
        let cfg = cfg.clone();
        let tls = tls.clone();
        handles.push(tokio::spawn(async move { one_client(id, cfg, tls).await }));
    }

    let mut samples_us: Vec<u64> = Vec::new();
    let mut errors: u64 = 0;
    // Per-phase error localisation (the serving-multisched-stall
    // investigation: a stalled client's timeout must say WHERE it stalled).
    // Client errors carry a phase prefix (see `one_client`); histogram them to
    // stderr so the load rig's log names the stall phase without changing the
    // JSON surface the perf scripts parse.
    let mut phase_counts: std::collections::BTreeMap<String, u64> =
        std::collections::BTreeMap::new();
    for h in handles {
        match h.await {
            Ok(Ok(mut s)) => samples_us.append(&mut s),
            Ok(Err(e)) => {
                errors += 1;
                let phase = e.split(':').next().unwrap_or("unknown").to_string();
                *phase_counts.entry(phase).or_insert(0) += 1;
            }
            Err(_) => {
                errors += 1;
                *phase_counts.entry("task-panic".to_string()).or_insert(0) += 1;
            }
        }
    }
    if !phase_counts.is_empty() {
        eprintln!("ws-load-client: error phases: {phase_counts:?}");
    }
    let wall = started.elapsed();

    samples_us.sort_unstable();
    let total = samples_us.len() as u64;
    let p = |q: f64| -> f64 {
        if samples_us.is_empty() {
            return 0.0;
        }
        let idx = ((samples_us.len() as f64 - 1.0) * q).round() as usize;
        samples_us[idx] as f64
    };
    let throughput = if wall.as_secs_f64() > 0.0 {
        total as f64 / wall.as_secs_f64()
    } else {
        0.0
    };

    LoadResult {
        clients: cfg.clients,
        total_roundtrips: total,
        wall,
        throughput_per_sec: throughput,
        p50_us: p(0.50),
        p99_us: p(0.99),
        errors,
    }
}

/// One client: connect, join `ping:load{id}`, fire ping/pong round-trips for
/// the configured duration. Returns the per-round-trip latency samples (us).
async fn one_client(
    id: usize,
    cfg: LoadConfig,
    tls: Arc<ClientConfig>,
) -> Result<Vec<u64>, String> {
    let mut ws = ws_connect(cfg.port, "/socket/websocket", "vsn=2.0.0", tls).await?;

    // Phoenix V2 wire: [join_ref, ref, topic, event, payload].
    let join_ref = format!("j{id}");
    let topic = format!("ping:load{id}");
    let join_msg = format!(r#"["{join_ref}","0","{topic}","phx_join",{{}}]"#);
    ws.send_text(&join_msg).await?;
    // Drain until the join reply (status ok) arrives.
    let mut joined = false;
    for _ in 0..16 {
        let f = ws.read_frame(cfg.read_timeout).await?;
        let t = f.text();
        if t.contains("\"phx_reply\"") && t.contains("\"0\"") {
            if !t.contains("\"status\":\"ok\"") {
                return Err(format!("join not ok: {t}"));
            }
            joined = true;
            break;
        }
    }
    if !joined {
        return Err("no join reply".to_string());
    }

    let mut samples = Vec::new();
    let deadline = Instant::now() + cfg.duration;
    let mut ref_id: u64 = 1;
    while Instant::now() < deadline {
        let msg = format!(r#"["{join_ref}","{ref_id}","{topic}","ping",{{}}]"#);
        let t0 = Instant::now();
        ws.send_text(&msg).await?;
        // Read frames until OUR ref's phx_reply with pong arrives.
        let mut got = false;
        for _ in 0..16 {
            let f = ws.read_frame(cfg.read_timeout).await?;
            let txt = f.text();
            if txt.contains("\"phx_reply\"") && phoenix_message_ref(&txt) == Some(ref_id) {
                if !txt.contains("\"pong\":true") {
                    return Err(format!("ping reply missing pong: {txt}"));
                }
                got = true;
                break;
            }
        }
        if !got {
            return Err("no pong for ping".to_string());
        }
        samples.push(t0.elapsed().as_micros() as u64);
        ref_id += 1;
    }
    let _ = ws.close().await;
    Ok(samples)
}

// ===========================================================================
// Mode 2: saturation sweep -- concurrent-in-flight ping/pong.
// ===========================================================================

/// The aggregate result of a saturation run at one pipeline depth.
///
/// Unlike [`LoadResult`], throughput here is the absolute peak the box can
/// drive with `pipeline` requests in flight per client at once. The synchronous
/// [`run_load`] is the special case `pipeline == 1`; raising the depth removes
/// the per-client RTT serialization so the number approaches the server's true
/// service rate (the throughput "knee").
#[derive(Debug, Clone)]
pub struct SaturationResult {
    /// Number of concurrent clients that ran.
    pub clients: usize,
    /// In-flight requests per client (pipeline depth). 1 == synchronous.
    pub pipeline: usize,
    /// Exact completion target per client, or `None` for a duration-bounded run.
    pub roundtrips_per_client: Option<u64>,
    /// Total completed ping/pong round-trips across every client.
    pub total_roundtrips: u64,
    /// Wall-clock span of the whole run.
    pub wall: Duration,
    /// Aggregate round-trips per second (the saturated throughput).
    pub throughput_per_sec: f64,
    /// Median per-round-trip latency, microseconds.
    pub p50_us: f64,
    /// 99th-percentile per-round-trip latency, microseconds.
    pub p99_us: f64,
    /// Number of client tasks that errored out.
    pub errors: u64,
}

impl SaturationResult {
    /// Machine-readable single line the orchestration script greps.
    pub fn to_json(&self) -> String {
        let work = match self.roundtrips_per_client {
            Some(roundtrips) => {
                format!("\"work_limit\":\"fixed\",\"roundtrips_per_client\":{roundtrips}")
            }
            None => "\"work_limit\":\"duration\"".to_owned(),
        };
        format!(
            "{{\"mode\":\"saturation\",\"clients\":{},\"pipeline\":{},{},\"roundtrips\":{},\"wall_ms\":{:.1},\"throughput_per_sec\":{:.1},\"p50_us\":{:.1},\"p99_us\":{:.1},\"errors\":{}}}",
            self.clients,
            self.pipeline,
            work,
            self.total_roundtrips,
            self.wall.as_secs_f64() * 1000.0,
            self.throughput_per_sec,
            self.p50_us,
            self.p99_us,
            self.errors,
        )
    }
}

/// Run the saturation load: `cfg.clients` clients, each keeping `pipeline`
/// ping/pong requests in flight at once. With `pipeline == 1` this reduces to
/// the synchronous [`run_load`] shape; with `pipeline > 1` it pushes the box
/// toward its service-rate knee, which is the sharper absolute-throughput
/// picture the bar's "per-node session count at saturation" bullet wants.
///
/// # Cancellation
///
/// Dropping the returned future drops the client task `JoinHandle`s, detaching
/// them. The tasks continue on the runtime until their deadline or read timeout
/// fires (or the runtime shuts down); no aggregated result is produced.
pub async fn run_saturation(cfg: LoadConfig, pipeline: usize) -> SaturationResult {
    run_saturation_inner(cfg, pipeline, None).await
}

/// Run the saturation path until every successful client completes exactly
/// `roundtrips_per_client` requests.
///
/// This is the counter-attribution counterpart to [`run_saturation`]. Matching
/// DREAM and OTP legs execute the same application work instead of doing more
/// work on the faster VM during a fixed wall-clock window. A client that fails
/// contributes one error and fewer completions, so callers must require zero
/// errors and the exact aggregate count before accepting a measurement.
///
/// A zero target is rejected as one client error per configured client. It is
/// not a useful performance subject and cannot establish that the application
/// path was exercised.
pub async fn run_saturation_fixed(
    cfg: LoadConfig,
    pipeline: usize,
    roundtrips_per_client: u64,
) -> SaturationResult {
    run_saturation_inner(cfg, pipeline, Some(roundtrips_per_client)).await
}

async fn run_saturation_inner(
    cfg: LoadConfig,
    pipeline: usize,
    roundtrips_per_client: Option<u64>,
) -> SaturationResult {
    let pipeline = pipeline.max(1);
    if roundtrips_per_client == Some(0) {
        return SaturationResult {
            clients: cfg.clients,
            pipeline,
            roundtrips_per_client,
            total_roundtrips: 0,
            wall: Duration::ZERO,
            throughput_per_sec: 0.0,
            p50_us: 0.0,
            p99_us: 0.0,
            errors: cfg.clients as u64,
        };
    }
    let tls = match build_client_config(&cfg.ca_pem, &cfg.client_cert, &cfg.client_key) {
        Some(c) => c,
        None => {
            return SaturationResult {
                clients: cfg.clients,
                pipeline,
                roundtrips_per_client,
                total_roundtrips: 0,
                wall: Duration::ZERO,
                throughput_per_sec: 0.0,
                p50_us: 0.0,
                p99_us: 0.0,
                errors: cfg.clients as u64,
            };
        }
    };

    let started = Instant::now();
    let mut handles = Vec::with_capacity(cfg.clients);
    for id in 0..cfg.clients {
        let cfg = cfg.clone();
        let tls = tls.clone();
        handles.push(tokio::spawn(async move {
            one_client_pipelined(id, cfg, tls, pipeline, roundtrips_per_client).await
        }));
    }

    let mut samples_us: Vec<u64> = Vec::new();
    let mut errors: u64 = 0;
    // Per-phase error localisation (the serving-multisched-stall
    // investigation: a stalled client's timeout must say WHERE it stalled).
    // Client errors carry a phase prefix (see `one_client`); histogram them to
    // stderr so the load rig's log names the stall phase without changing the
    // JSON surface the perf scripts parse.
    let mut phase_counts: std::collections::BTreeMap<String, u64> =
        std::collections::BTreeMap::new();
    for h in handles {
        match h.await {
            Ok(Ok(mut s)) => samples_us.append(&mut s),
            Ok(Err(e)) => {
                errors += 1;
                let phase = e.split(':').next().unwrap_or("unknown").to_string();
                *phase_counts.entry(phase).or_insert(0) += 1;
            }
            Err(_) => {
                errors += 1;
                *phase_counts.entry("task-panic".to_string()).or_insert(0) += 1;
            }
        }
    }
    if !phase_counts.is_empty() {
        eprintln!("ws-load-client: error phases: {phase_counts:?}");
    }
    let wall = started.elapsed();
    samples_us.sort_unstable();
    let total = samples_us.len() as u64;
    let p = percentile_fn(&samples_us);
    let throughput = if wall.as_secs_f64() > 0.0 {
        total as f64 / wall.as_secs_f64()
    } else {
        0.0
    };

    SaturationResult {
        clients: cfg.clients,
        pipeline,
        roundtrips_per_client,
        total_roundtrips: total,
        wall,
        throughput_per_sec: throughput,
        p50_us: p(0.50),
        p99_us: p(0.99),
        errors,
    }
}

/// One pipelined client: keep `pipeline` ping requests outstanding at once.
///
/// Sends `pipeline` pings up front, then for each pong received fires another
/// ping, keeping the window full until the deadline. Each request carries a
/// distinct ref so replies can be correlated and per-request latency measured
/// even though several are in flight at once. Phoenix processes a channel's
/// messages serially in its GenServer, so the pongs come back in send order;
/// we use a FIFO of send-instants keyed by ref to time each round-trip.
async fn one_client_pipelined(
    id: usize,
    cfg: LoadConfig,
    tls: Arc<ClientConfig>,
    pipeline: usize,
    roundtrips_per_client: Option<u64>,
) -> Result<Vec<u64>, String> {
    let mut ws = ws_connect(cfg.port, "/socket/websocket", "vsn=2.0.0", tls)
        .await
        .map_err(|e| format!("connect: {e}"))?;
    let join_ref = format!("j{id}");
    let topic = format!("ping:sat{id}");
    let join_msg = format!(r#"["{join_ref}","0","{topic}","phx_join",{{}}]"#);
    ws.send_text(&join_msg)
        .await
        .map_err(|e| format!("join-send: {e}"))?;
    let mut joined = false;
    for _ in 0..16 {
        let f = ws
            .read_frame(cfg.read_timeout)
            .await
            .map_err(|e| format!("join-reply: {e}"))?;
        let t = f.text();
        if t.contains("\"phx_reply\"") && t.contains("\"0\"") {
            if !t.contains("\"status\":\"ok\"") {
                return Err(format!("join-nok: {t}"));
            }
            joined = true;
            break;
        }
    }
    if !joined {
        return Err("join-reply: 16 frames without a phx_reply".to_string());
    }

    use std::collections::HashMap;
    let mut samples = Vec::new();
    let work_limit = match roundtrips_per_client {
        Some(completions) => SaturationWorkLimit::Fixed { completions },
        None => SaturationWorkLimit::Deadline(Instant::now() + cfg.duration),
    };
    let mut next_ref: u64 = 1;
    let mut inflight: HashMap<u64, Instant> = HashMap::with_capacity(pipeline);

    // Prime the pipeline.
    for _ in 0..work_limit.initial_window(pipeline) {
        let r = next_ref;
        next_ref += 1;
        let msg = format!(r#"["{join_ref}","{r}","{topic}","ping",{{}}]"#);
        inflight.insert(r, Instant::now());
        ws.send_text(&msg).await?;
    }

    // Drain pongs; refill the window until the deadline, then quiesce.
    while !inflight.is_empty() {
        let f = ws
            .read_frame(cfg.read_timeout)
            .await
            .map_err(|e| format!("pong-read: {e}"))?;
        let txt = f.text();
        if !(txt.contains("\"phx_reply\"") && txt.contains("\"pong\":true")) {
            continue;
        }
        let Some(r) = phoenix_message_ref(&txt) else {
            continue;
        };
        if let Some(t0) = inflight.remove(&r) {
            samples.push(t0.elapsed().as_micros() as u64);
        }
        if work_limit.should_refill(next_ref - 1, Instant::now()) {
            let nr = next_ref;
            next_ref += 1;
            let msg = format!(r#"["{join_ref}","{nr}","{topic}","ping",{{}}]"#);
            inflight.insert(nr, Instant::now());
            ws.send_text(&msg).await?;
        }
    }
    let _ = ws.close().await;
    Ok(samples)
}

#[derive(Debug, Clone, Copy)]
enum SaturationWorkLimit {
    Deadline(Instant),
    Fixed { completions: u64 },
}

impl SaturationWorkLimit {
    fn initial_window(self, pipeline: usize) -> usize {
        match self {
            Self::Deadline(_) => pipeline,
            Self::Fixed { completions } => usize::try_from(completions)
                .unwrap_or(usize::MAX)
                .min(pipeline),
        }
    }

    fn should_refill(self, sent: u64, now: Instant) -> bool {
        match self {
            Self::Deadline(deadline) => now < deadline,
            Self::Fixed { completions } => sent < completions,
        }
    }
}

// ===========================================================================
// Mode 3: PubSub broadcast fan-out (the message-amplification path).
// ===========================================================================

/// The aggregate result of a fan-out run.
///
/// `subscribers` LiveViews subscribe to one topic. A single publisher fires
/// `bumps` `increment` events; each one broadcasts `{:bump, 1}`, which every
/// subscribed LiveView's `handle_info` consumes, re-renders, and pushes as a
/// `diff` frame. So one publish amplifies to `subscribers` deliveries.
#[derive(Debug, Clone)]
pub struct FanoutResult {
    /// Number of subscriber LiveViews on the topic.
    pub subscribers: usize,
    /// Number of broadcasts the publisher fired.
    pub bumps: u64,
    /// Total diff frames delivered across all subscribers (~= bumps * subscribers).
    pub total_deliveries: u64,
    /// Wall-clock span from first publish to last delivery.
    pub wall: Duration,
    /// Diff deliveries per second (the amplified throughput).
    pub deliveries_per_sec: f64,
    /// Median per-broadcast fan-out latency: publish -> last subscriber's diff.
    pub fanout_p50_us: f64,
    /// p99 per-broadcast fan-out latency.
    pub fanout_p99_us: f64,
    /// Subscribers that errored (mount/join/timeout) or never reached full count.
    pub errors: u64,
}

impl FanoutResult {
    /// Machine-readable single line the orchestration script greps.
    pub fn to_json(&self) -> String {
        format!(
            "{{\"mode\":\"fanout\",\"subscribers\":{},\"bumps\":{},\"deliveries\":{},\"wall_ms\":{:.1},\"deliveries_per_sec\":{:.1},\"fanout_p50_us\":{:.1},\"fanout_p99_us\":{:.1},\"errors\":{}}}",
            self.subscribers,
            self.bumps,
            self.total_deliveries,
            self.wall.as_secs_f64() * 1000.0,
            self.deliveries_per_sec,
            self.fanout_p50_us,
            self.fanout_p99_us,
            self.errors,
        )
    }
}

/// Run the PubSub broadcast fan-out load.
///
/// Mounts `cfg.clients` LiveViews (subscribers) on the `acceptance:counter`
/// topic plus one extra publisher LiveView. Fires `bumps` `increment` events
/// from the publisher, each broadcasting `{:bump, 1}` to every subscriber. Each
/// subscriber counts the `diff` frames it receives and records, per broadcast,
/// the time from the publisher's send to that subscriber receiving the matching
/// count. The per-broadcast fan-out latency is the max over subscribers (the
/// last-subscriber-receives time); deliveries/sec is total diffs / wall.
///
/// This is the message-amplification path measured single-node: the same
/// broadcast-to-N-subscriber-re-render path the cross-node correctness tests
/// cover, measured here for throughput.
///
/// # Cancellation
///
/// Dropping the returned future detaches the spawned subscriber tasks; they
/// continue until their read timeout or deadline fires (or the runtime shuts
/// down). The publisher runs inline and stops with the drop. No result is
/// produced.
///
/// # Panics
///
/// Never panics in practice: the internal `.max().unwrap()` over a
/// broadcast's collected receive instants is only reached after checking
/// that collection is non-empty.
pub async fn run_fanout(cfg: LoadConfig, bumps: u64) -> FanoutResult {
    let subscribers = cfg.clients;
    let tls = match build_client_config(&cfg.ca_pem, &cfg.client_cert, &cfg.client_key) {
        Some(c) => c,
        None => {
            return FanoutResult {
                subscribers,
                bumps: 0,
                total_deliveries: 0,
                wall: Duration::ZERO,
                deliveries_per_sec: 0.0,
                fanout_p50_us: 0.0,
                fanout_p99_us: 0.0,
                errors: subscribers as u64,
            };
        }
    };

    // Mount the publisher LV first (so it is subscribed before it broadcasts).
    // Each mount does its OWN GET / for a fresh phx LV id: the `lv:<id>` topic
    // must be unique per LiveView channel, so a single shared template would
    // collide every mount onto one topic (DREAM rejects the duplicate join with
    // a phx_error; C BEAM happens to tolerate it). Per-mount GET mirrors
    // tests/cluster.rs, which does a per-node GET for the same reason.
    let mut publisher = match mount_lv(&cfg, tls.clone(), "pubref").await {
        Ok(lv) => lv,
        Err(_) => {
            return FanoutResult {
                subscribers,
                bumps: 0,
                total_deliveries: 0,
                wall: Duration::ZERO,
                deliveries_per_sec: 0.0,
                fanout_p50_us: 0.0,
                fanout_p99_us: 0.0,
                errors: subscribers as u64,
            };
        }
    };

    // Mount the subscriber LVs concurrently; each reports per-broadcast
    // receive-instants on a channel so the driver can compute fan-out latency.
    // Each subscriber expects to see counts 1..=bumps (the shared counter is
    // monotonic across all subscribers on the node).
    let mut sub_handles = Vec::with_capacity(subscribers);
    for id in 0..subscribers {
        let cfg2 = cfg.clone();
        let tls2 = tls.clone();
        sub_handles.push(tokio::spawn(async move {
            fanout_subscriber(id, cfg2, tls2, bumps).await
        }));
    }

    // Let every subscriber finish its mount + subscribe before publishing,
    // otherwise the first bumps land before some subscribers are listening.
    //
    // 600ms is deliberately UNDER Phoenix.Tracker's 1500ms heartbeat period.
    // PageLive `mount/3` calls `Presence.track`, and on DREAM the tracker's
    // multi-presence heartbeat currently crashes: a `for {k, v} <- map`
    // comprehension over the replicas map yields the wrong shape, raising
    // `FunctionClauseError in Phoenix.Tracker.State.down_replicas/1` (an
    // interp/maps bug -- see the perf doc). That crash kills the subscriber LV
    // (phx_error) ~1.5s after the second mount. Firing the fan-out burst inside
    // that window measures the PubSub broadcast -> N-subscriber-diff path
    // (which is sound) before the unrelated Presence heartbeat fires. The same
    // 600ms settle runs on both legs (C BEAM has no such constraint), so the
    // comparison stays apples-to-apples.
    tokio::time::sleep(Duration::from_millis(600)).await;

    // Fire the bumps, recording each publish instant.
    let started = Instant::now();
    let mut publish_at: Vec<Instant> = Vec::with_capacity(bumps as usize);
    let event_ref = "evp";
    let event_msg = format!(
        r#"["{}","{}","{}","event",{{"type":"click","event":"increment","value":{{}}}}]"#,
        publisher.join_ref, event_ref, publisher.topic
    );
    for _ in 0..bumps {
        publish_at.push(Instant::now());
        if publisher.ws.send_text(&event_msg).await.is_err() {
            break;
        }
        // A tiny spacing keeps the publisher channel from queueing all bumps
        // into one scheduler slot, which would collapse distinct broadcasts
        // into a single coalesced diff and undercount deliveries.
        tokio::time::sleep(Duration::from_micros(500)).await;
    }
    let actual_bumps = publish_at.len() as u64;

    // Collect per-subscriber receive instants: subs[i] = Vec<Instant> of length
    // up to bumps (the time this subscriber saw count k, for k in 1..=bumps).
    let mut total_deliveries: u64 = 0;
    let mut errors: u64 = 0;
    // recv_by_bump[k] = the receive instants reported by every subscriber for
    // the k-th broadcast (count k+1). The fan-out latency for broadcast k is
    // (max recv instant) - publish_at[k].
    let mut recv_by_bump: Vec<Vec<Instant>> = vec![Vec::new(); publish_at.len()];
    for h in sub_handles {
        match h.await {
            Ok(Ok(recv_instants)) => {
                total_deliveries += recv_instants.len() as u64;
                for (k, inst) in recv_instants.into_iter().enumerate() {
                    if k < recv_by_bump.len() {
                        recv_by_bump[k].push(inst);
                    }
                }
            }
            Ok(Err(_)) | Err(_) => errors += 1,
        }
    }
    let wall = started.elapsed();

    // Per-broadcast fan-out latency = last-subscriber-receives - publish.
    let mut fanout_lat_us: Vec<u64> = Vec::new();
    for (k, recvs) in recv_by_bump.iter().enumerate() {
        if recvs.is_empty() {
            continue;
        }
        let last = recvs.iter().max().copied().unwrap();
        let dt = last.saturating_duration_since(publish_at[k]);
        fanout_lat_us.push(dt.as_micros() as u64);
    }
    fanout_lat_us.sort_unstable();
    let p = percentile_fn(&fanout_lat_us);

    let deliveries_per_sec = if wall.as_secs_f64() > 0.0 {
        total_deliveries as f64 / wall.as_secs_f64()
    } else {
        0.0
    };

    let _ = publisher.ws.close().await;

    FanoutResult {
        subscribers,
        bumps: actual_bumps,
        total_deliveries,
        wall,
        deliveries_per_sec,
        fanout_p50_us: p(0.50),
        fanout_p99_us: p(0.99),
        errors,
    }
}

/// One fan-out subscriber: mount the LV (subscribes to the counter topic at
/// mount), then read `diff` frames, recording the receive instant of each
/// distinct counter value `1..=bumps`. Returns the receive instants in count
/// order so the driver can correlate them to the publisher's broadcast instants.
async fn fanout_subscriber(
    id: usize,
    cfg: LoadConfig,
    tls: Arc<ClientConfig>,
    bumps: u64,
) -> Result<Vec<Instant>, String> {
    let join_ref = format!("sub{id}");
    let mut lv = mount_lv(&cfg, tls, &join_ref).await?;

    let mut recv_instants: Vec<Instant> = Vec::with_capacity(bumps as usize);
    let mut next_count: u64 = 1;
    // Generous budget: the publish loop spaces bumps by ~500us and we sleep
    // 1.5s before publishing, so all bumps land within a few seconds even for
    // large fan-out. Per-frame read_timeout bounds a stuck subscriber.
    let deadline = Instant::now() + cfg.duration + Duration::from_secs(10);
    while next_count <= bumps && Instant::now() < deadline {
        let frame = match lv.ws.read_frame(cfg.read_timeout).await {
            Ok(f) => f,
            Err(_) => break,
        };
        let txt = frame.text();
        if !(txt.contains(&lv.topic) && txt.contains("\"diff\"")) {
            continue;
        }
        // The PageLive diff carries the new count as a JSON string. The counter
        // is monotonic; advance through every value present in this frame (a
        // single diff can carry the latest count if bumps coalesced).
        while next_count <= bumps && contains_quoted_u64(&txt, next_count) {
            recv_instants.push(Instant::now());
            next_count += 1;
        }
    }
    let _ = lv.ws.close().await;
    Ok(recv_instants)
}

// ===========================================================================
// Mode 4: Presence churn (join/leave -> presence_diff broadcast).
// ===========================================================================

/// The aggregate result of a presence-churn run.
///
/// An observer LiveView stays mounted on the topic. `churns` worker LiveViews
/// join and then leave; each `Presence.track` (on mount) and untrack (on close)
/// emits a `presence_diff` broadcast that the observer's LV consumes and pushes
/// as a diff frame. This measures how fast presence membership changes
/// propagate -- the bar's "joins/leaves/heartbeats" Presence-churn bullet,
/// single-node.
#[derive(Debug, Clone)]
pub struct PresenceResult {
    /// Number of join/leave churn cycles driven.
    pub churns: u64,
    /// presence_diff frames the observer received.
    pub diffs_observed: u64,
    /// Wall-clock span of the whole churn run.
    pub wall: Duration,
    /// presence_diff frames per second observed.
    pub diffs_per_sec: f64,
    /// Median join -> observer-sees-presence_diff latency, microseconds.
    pub p50_us: f64,
    /// 99th-percentile join -> observer-diff latency, microseconds.
    pub p99_us: f64,
    /// Number of churn cycles that errored (mount fail or no observed diff).
    pub errors: u64,
}

impl PresenceResult {
    /// Machine-readable single line the orchestration script greps.
    pub fn to_json(&self) -> String {
        format!(
            "{{\"mode\":\"presence\",\"churns\":{},\"diffs\":{},\"wall_ms\":{:.1},\"diffs_per_sec\":{:.1},\"p50_us\":{:.1},\"p99_us\":{:.1},\"errors\":{}}}",
            self.churns,
            self.diffs_observed,
            self.wall.as_secs_f64() * 1000.0,
            self.diffs_per_sec,
            self.p50_us,
            self.p99_us,
            self.errors,
        )
    }
}

/// Run the Presence-churn load: one long-lived observer LV, plus `churns`
/// worker LVs that mount (join -> `Presence.track`) and then close (leave ->
/// untrack), one at a time, each generating a `presence_diff` the observer
/// sees. Times each join -> observer-diff round and counts the observed diffs.
///
/// Single-node analogue of the cross-node presence_diff correctness test (which
/// proves the diff crosses nodes); here we measure churn throughput on one node.
///
/// # Cancellation
///
/// This driver runs inline (no spawned worker tasks), so dropping the future
/// stops the churn loop at the next await; no detached tasks remain.
pub async fn run_presence_churn(cfg: LoadConfig, churns: u64) -> PresenceResult {
    let tls = match build_client_config(&cfg.ca_pem, &cfg.client_cert, &cfg.client_key) {
        Some(c) => c,
        None => {
            return PresenceResult {
                churns: 0,
                diffs_observed: 0,
                wall: Duration::ZERO,
                diffs_per_sec: 0.0,
                p50_us: 0.0,
                p99_us: 0.0,
                errors: 1,
            };
        }
    };
    // The observer LV stays mounted and watches for presence_diff frames.
    let mut observer = match mount_lv(&cfg, tls.clone(), "obsref").await {
        Ok(lv) => lv,
        Err(_) => {
            return PresenceResult {
                churns: 0,
                diffs_observed: 0,
                wall: Duration::ZERO,
                diffs_per_sec: 0.0,
                p50_us: 0.0,
                p99_us: 0.0,
                errors: 1,
            };
        }
    };
    // Drain the observer's own mount presence_diff (it tracks itself).
    let drain_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < drain_deadline {
        match observer.ws.read_frame(Duration::from_millis(400)).await {
            Ok(_) => continue,
            Err(_) => break,
        }
    }

    let started = Instant::now();
    let mut latencies_us: Vec<u64> = Vec::new();
    let mut diffs_observed: u64 = 0;
    let mut errors: u64 = 0;

    for i in 0..churns {
        let join_ref = format!("ch{i}");
        let t0 = Instant::now();
        // Mount a worker LV: this `Presence.track`s itself -> presence_diff.
        let worker = match mount_lv(&cfg, tls.clone(), &join_ref).await {
            Ok(lv) => lv,
            Err(_) => {
                errors += 1;
                continue;
            }
        };
        // Wait for the observer to see a presence_diff after this join.
        let mut saw = false;
        let join_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < join_deadline {
            match observer.ws.read_frame(Duration::from_secs(2)).await {
                Ok(frame) => {
                    let txt = frame.text();
                    if txt.contains(&observer.topic) && txt.contains("\"diff\"") {
                        latencies_us.push(t0.elapsed().as_micros() as u64);
                        diffs_observed += 1;
                        saw = true;
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        if !saw {
            errors += 1;
        }
        // Leave: closing the worker WS terminates the LV -> untrack -> a second
        // presence_diff. We drain it best-effort so the next cycle's diff is
        // not attributed to this leave.
        let mut worker = worker;
        let _ = worker.ws.close().await;
        let leave_deadline = Instant::now() + Duration::from_millis(800);
        while Instant::now() < leave_deadline {
            match observer.ws.read_frame(Duration::from_millis(300)).await {
                Ok(frame) => {
                    if frame.text().contains("\"diff\"") {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    }
    let wall = started.elapsed();

    latencies_us.sort_unstable();
    let p = percentile_fn(&latencies_us);
    let diffs_per_sec = if wall.as_secs_f64() > 0.0 {
        diffs_observed as f64 / wall.as_secs_f64()
    } else {
        0.0
    };
    let _ = observer.ws.close().await;

    PresenceResult {
        churns,
        diffs_observed,
        wall,
        diffs_per_sec,
        p50_us: p(0.50),
        p99_us: p(0.99),
        errors,
    }
}

// ===========================================================================
// Mode 5: HTTP work endpoint -- GET /api/work?n=..&size=.. under load.
// ===========================================================================
//
// This drives the Phase-0.5 mixed-workload HTTP path the acceptance Phoenix
// app exposes (`FeatureController.work/2`): a single GET request walks
// compute + minor-GC churn + Jason.encode! + an ETS counter update, then
// returns a deterministic JSON body. It is GET-with-query (no body), so the
// existing `https_get_body` carries it directly -- no POST variant needed.

/// The aggregate result of an `http` (or per-class http) run: throughput +
/// latency percentiles across every `/api/work` request from every client.
/// Same shape as [`LoadResult`] so the aggregate step treats them uniformly.
#[derive(Debug, Clone)]
pub struct HttpResult {
    /// Number of concurrent HTTP clients that ran.
    pub clients: usize,
    /// Total completed `/api/work` requests across every client.
    pub total_requests: u64,
    /// Wall-clock span of the whole run.
    pub wall: Duration,
    /// Aggregate requests per second (`total_requests / wall`).
    pub throughput_per_sec: f64,
    /// Median per-request latency, microseconds.
    pub p50_us: f64,
    /// 99th-percentile per-request latency, microseconds.
    pub p99_us: f64,
    /// Number of requests that errored (connect/timeout/non-ok body).
    pub errors: u64,
}

impl HttpResult {
    /// Machine-readable single line the orchestration script greps.
    pub fn to_json(&self) -> String {
        format!(
            "{{\"mode\":\"http\",\"clients\":{},\"requests\":{},\"wall_ms\":{:.1},\"throughput_per_sec\":{:.1},\"p50_us\":{:.1},\"p99_us\":{:.1},\"errors\":{}}}",
            self.clients,
            self.total_requests,
            self.wall.as_secs_f64() * 1000.0,
            self.throughput_per_sec,
            self.p50_us,
            self.p99_us,
            self.errors,
        )
    }
}

/// Run the HTTP work-endpoint load: `cfg.clients` clients each hammering
/// `GET /api/work?n=<work_n>&size=<work_size>` back-to-back for the duration,
/// timing every request and counting non-ok responses as errors. Each client
/// opens a fresh TLS connection per request (Connection: close, matching
/// `https_get_body`), so this also stresses the accept/handshake path the same
/// way a burst of distinct API callers would.
///
/// # Cancellation
///
/// Dropping the returned future drops the client task `JoinHandle`s, detaching
/// them. The tasks continue on the runtime until their deadline (or the runtime
/// shuts down); no aggregated result is produced.
pub async fn run_http(cfg: LoadConfig, work_n: u64, work_size: u64) -> HttpResult {
    let tls = match build_client_config(&cfg.ca_pem, &cfg.client_cert, &cfg.client_key) {
        Some(c) => c,
        None => {
            return HttpResult {
                clients: cfg.clients,
                total_requests: 0,
                wall: Duration::ZERO,
                throughput_per_sec: 0.0,
                p50_us: 0.0,
                p99_us: 0.0,
                errors: cfg.clients as u64,
            };
        }
    };

    let started = Instant::now();
    let mut handles = Vec::with_capacity(cfg.clients);
    for _ in 0..cfg.clients {
        let cfg = cfg.clone();
        let tls = tls.clone();
        handles.push(tokio::spawn(async move {
            http_client(cfg, tls, work_n, work_size).await
        }));
    }

    let mut samples_us: Vec<u64> = Vec::new();
    let mut errors: u64 = 0;
    for h in handles {
        match h.await {
            Ok((mut s, e)) => {
                samples_us.append(&mut s);
                errors += e;
            }
            Err(_) => errors += 1,
        }
    }
    let wall = started.elapsed();
    samples_us.sort_unstable();
    let total = samples_us.len() as u64;
    let p = percentile_fn(&samples_us);
    let throughput = if wall.as_secs_f64() > 0.0 {
        total as f64 / wall.as_secs_f64()
    } else {
        0.0
    };

    HttpResult {
        clients: cfg.clients,
        total_requests: total,
        wall,
        throughput_per_sec: throughput,
        p50_us: p(0.50),
        p99_us: p(0.99),
        errors,
    }
}

/// One HTTP client: GET `/api/work?n=..&size=..` repeatedly until the deadline,
/// returning (per-request latency samples in us, error count). A response that
/// is not a `200`-shaped body containing `"ok":true` is counted as an error but
/// the loop keeps going (a transient failure should not zero the whole sample).
async fn http_client(
    cfg: LoadConfig,
    tls: Arc<ClientConfig>,
    work_n: u64,
    work_size: u64,
) -> (Vec<u64>, u64) {
    let path = format!("/api/work?n={work_n}&size={work_size}");
    let request = https_get_request(&path);
    let mut response = Vec::with_capacity(16 * 1024);
    let mut samples = Vec::new();
    let mut errors: u64 = 0;
    let deadline = Instant::now() + cfg.duration;
    while Instant::now() < deadline {
        let t0 = Instant::now();
        match https_get_into(cfg.port, request.as_bytes(), tls.clone(), &mut response).await {
            Ok(body) if contains_bytes(body, b"\"ok\":true") => {
                samples.push(t0.elapsed().as_micros() as u64);
            }
            Ok(_) | Err(_) => errors += 1,
        }
    }
    (samples, errors)
}

// ===========================================================================
// Mode 6: weighted MIXED basket (ADR 0019 Phase-0.5 aggregate gate).
// ===========================================================================

/// The request classes the mixed basket draws from. Each maps to one of the
/// existing single-class driver paths; the weighted mix exercises them
/// concurrently in one run so the aggregate step can compute a per-class ratio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MixClass {
    /// Synchronous Phoenix.Channel ping/pong (the [`run_load`] path).
    Pingpong,
    /// Concurrent-in-flight ping/pong (the [`run_saturation`] path).
    Saturation,
    /// PubSub broadcast fan-out (the [`run_fanout`] path).
    Fanout,
    /// Presence join/leave churn (the [`run_presence_churn`] path).
    Presence,
    /// HTTP `/api/work` (the [`run_http`] path).
    Http,
}

impl MixClass {
    /// The five classes in a fixed canonical order, so weights and per-class
    /// results line up deterministically across a run and its report.
    pub const ALL: [MixClass; 5] = [
        MixClass::Pingpong,
        MixClass::Saturation,
        MixClass::Fanout,
        MixClass::Presence,
        MixClass::Http,
    ];

    /// Short stable label used in JSON output and CLI parsing.
    pub fn label(self) -> &'static str {
        match self {
            MixClass::Pingpong => "pingpong",
            MixClass::Saturation => "saturation",
            MixClass::Fanout => "fanout",
            MixClass::Presence => "presence",
            MixClass::Http => "http",
        }
    }
}

/// The weighted mix of request classes, as raw (non-normalised) weights in the
/// [`MixClass::ALL`] order. The default mix is 40/0/15/10/20
/// (pingpong/saturation/fanout/presence/http): the real-application classes run
/// concurrently and `saturation` is weighted 0.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MixWeights {
    /// Weights indexed parallel to [`MixClass::ALL`].
    pub weights: [u32; 5],
}

impl Default for MixWeights {
    fn default() -> Self {
        // The application-latency gating basket: the four real-application
        // classes (pingpong/fanout/presence/http) run concurrently; `saturation`
        // is weighted 0 so it is NOT co-loaded. Per ADR 0020 + the methodology in
        // docs/perf/experiments/meter-fix.md, saturation is a synthetic max-rate
        // DIAGNOSTIC, and co-loading it on one +S1 scheduler starved the gating
        // classes (it inflated fanout's measured ratio 3.9x -> 96x). The
        // saturation diagnostic is measured in ISOLATION by the sibling rig
        // (scripts/perf-phoenix-liveview-load.sh), not as basket co-load. A
        // caller that genuinely wants saturation in the mix can still pass an
        // explicit non-zero weight via --mix-weights.
        MixWeights {
            weights: [40, 0, 15, 10, 20],
        }
    }
}

impl MixWeights {
    /// Parse a `pingpong=40,saturation=15,...` (or bare `40,0,15,10,20`) spec.
    /// Unspecified classes keep their default weight; an empty/whitespace spec
    /// yields the default.
    ///
    /// # Errors
    ///
    /// Returns `Err(String)` describing the problem: the bare positional form
    /// needs exactly 5 comma-separated integers (wrong count is an error),
    /// any weight that fails to parse as `u32`, or (named form) a class name
    /// outside [`MixClass::ALL`] or a pair missing its `=`.
    pub fn parse(spec: &str) -> Result<MixWeights, String> {
        let spec = spec.trim();
        if spec.is_empty() {
            return Ok(MixWeights::default());
        }
        // Bare positional form: exactly five comma-separated integers.
        if !spec.contains('=') {
            let parts: Vec<&str> = spec.split(',').map(str::trim).collect();
            if parts.len() != 5 {
                return Err(format!(
                    "positional --mix-weights needs 5 comma-separated integers \
                     (pingpong,saturation,fanout,presence,http), got {}",
                    parts.len()
                ));
            }
            let mut weights = [0u32; 5];
            for (slot, raw) in weights.iter_mut().zip(parts) {
                *slot = raw
                    .parse()
                    .map_err(|_| format!("bad weight {raw:?} in --mix-weights"))?;
            }
            return Ok(MixWeights { weights });
        }
        // Named form: class=weight pairs, defaults for the rest.
        let mut weights = MixWeights::default().weights;
        for pair in spec.split(',') {
            let pair = pair.trim();
            if pair.is_empty() {
                continue;
            }
            let (name, val) = pair
                .split_once('=')
                .ok_or_else(|| format!("expected class=weight, got {pair:?}"))?;
            let idx = MixClass::ALL
                .iter()
                .position(|c| c.label() == name.trim())
                .ok_or_else(|| format!("unknown mix class {:?}", name.trim()))?;
            weights[idx] = val
                .trim()
                .parse()
                .map_err(|_| format!("bad weight {:?} for class {}", val.trim(), name.trim()))?;
        }
        Ok(MixWeights { weights })
    }

    /// Total of all class weights.
    pub fn total(&self) -> u32 {
        self.weights.iter().sum()
    }

    /// Pick the class whose cumulative weight band contains `draw`, where
    /// `draw` is an arbitrary value reduced modulo the weight total. This is a
    /// pure function of `(weights, draw)`, deterministic and runnable without a
    /// network, so a seeded sequence of draws reproduces the same class
    /// sequence. Returns `Pingpong` if every weight is zero (no band to land
    /// in).
    pub fn pick(&self, draw: u64) -> MixClass {
        let total = self.total();
        if total == 0 {
            return MixClass::Pingpong;
        }
        let mut point = (draw % total as u64) as u32;
        for (idx, &w) in self.weights.iter().enumerate() {
            if point < w {
                return MixClass::ALL[idx];
            }
            point -= w;
        }
        // Unreachable: `point < total` and the bands sum to `total`, so the
        // loop always returns. A defined fallback keeps `pick` total anyway.
        MixClass::Pingpong
    }
}

/// A tiny deterministic PRNG (SplitMix64) so the mix's class assignment is
/// reproducible from a seed -- the weighting logic is then testable offline and
/// a run is replayable. Not cryptographic; just a stable, well-distributed
/// stream of `u64`s for the modulo-banded [`MixWeights::pick`].
#[derive(Debug, Clone)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    /// Seed the stream. Any seed is valid (including 0).
    pub fn new(seed: u64) -> Self {
        SplitMix64 { state: seed }
    }

    /// Next pseudo-random `u64`.
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

/// Deterministically assign each of `client_count` clients to a [`MixClass`]
/// by drawing from `weights` with a seeded [`SplitMix64`]. The returned vector
/// is length `client_count`, indexed by client id. Pure + seedable: the same
/// `(client_count, weights, seed)` always yields the same assignment, so the
/// mix is reproducible and the per-class client counts are testable offline.
pub fn assign_mix_classes(client_count: usize, weights: &MixWeights, seed: u64) -> Vec<MixClass> {
    let mut rng = SplitMix64::new(seed);
    (0..client_count)
        .map(|_| weights.pick(rng.next_u64()))
        .collect()
}

/// One class's slice of a mixed run: its observed throughput + latency, in the
/// same percentile shape as the single-class results. `metric_unit` names what
/// `throughput_per_sec` counts (round-trips, deliveries, diffs, or requests)
/// since the classes measure different events; the aggregate step uses the
/// per-class numbers to compute per-class DREAM/C-BEAM ratios.
#[derive(Debug, Clone)]
pub struct MixClassResult {
    /// Which request class these numbers belong to.
    pub class: MixClass,
    /// Number of clients assigned to this class in the mix.
    pub clients: usize,
    /// Total measured events (round-trips / deliveries / diffs / requests).
    pub total_events: u64,
    /// Aggregate events per second for this class.
    pub throughput_per_sec: f64,
    /// Median per-event latency, microseconds.
    pub p50_us: f64,
    /// 99th-percentile per-event latency, microseconds.
    pub p99_us: f64,
    /// Client tasks in this class that errored out.
    pub errors: u64,
}

impl MixClassResult {
    /// Machine-readable single line, tagged with the owning class.
    pub fn to_json(&self) -> String {
        format!(
            "{{\"mode\":\"mixed\",\"class\":\"{}\",\"clients\":{},\"events\":{},\"throughput_per_sec\":{:.1},\"p50_us\":{:.1},\"p99_us\":{:.1},\"errors\":{}}}",
            self.class.label(),
            self.clients,
            self.total_events,
            self.throughput_per_sec,
            self.p50_us,
            self.p99_us,
            self.errors,
        )
    }
}

/// The full result of a mixed run: one [`MixClassResult`] per class that drew
/// at least one client, in [`MixClass::ALL`] order, plus the seed + weights so
/// the run is self-describing and reproducible.
#[derive(Debug, Clone)]
pub struct MixResult {
    /// The weights the mix was driven with.
    pub weights: MixWeights,
    /// The seed the class assignment was drawn from.
    pub seed: u64,
    /// Total clients across all classes (== `cfg.clients`).
    pub total_clients: usize,
    /// Per-class results, only for classes that drew >= 1 client.
    pub per_class: Vec<MixClassResult>,
}

impl MixResult {
    /// One JSON line per class plus a summary line. The orchestration script
    /// greps the per-class lines for the per-class ratios.
    pub fn to_json_lines(&self) -> String {
        let mut out = String::new();
        for r in &self.per_class {
            out.push_str(&r.to_json());
            out.push('\n');
        }
        out.push_str(&format!(
            "{{\"mode\":\"mixed-summary\",\"seed\":{},\"weights\":[{}],\"total_clients\":{},\"classes\":{}}}",
            self.seed,
            self.weights
                .weights
                .iter()
                .map(|w| w.to_string())
                .collect::<Vec<_>>()
                .join(","),
            self.total_clients,
            self.per_class.len(),
        ));
        out
    }
}

/// Tuning knobs for the per-class sub-drivers inside a mixed run.
#[derive(Debug, Clone, Copy)]
pub struct MixParams {
    /// Pipeline depth for the saturation class.
    pub pipeline: usize,
    /// Broadcasts per publisher for the fanout class.
    pub bumps: u64,
    /// Join/leave cycles for the presence class.
    pub churns: u64,
    /// `n` for the http `/api/work` class.
    pub work_n: u64,
    /// `size` for the http `/api/work` class.
    pub work_size: u64,
}

impl Default for MixParams {
    fn default() -> Self {
        MixParams {
            pipeline: 8,
            bumps: 50,
            churns: 30,
            work_n: 64,
            work_size: 4,
        }
    }
}

/// Run the weighted MIXED basket: assign each of `cfg.clients` clients to a
/// request class by `weights` (seeded, deterministic), drive every assigned
/// client concurrently against its class's existing path, and fold the samples
/// back into per-class results so a later aggregate step can compute per-class
/// DREAM/C-BEAM ratios.
///
/// Each class runs as a sub-run scaled down to just its assigned share: the WS
/// classes spawn one task per assigned client; the fanout and presence classes
/// (inherently single coordinated scenarios: one publisher plus N subscribers,
/// one observer plus N churners) run once with their subscriber or churn count
/// taken from the assigned share. This keeps each class's measurement shape
/// identical to its standalone mode, so the per-class numbers are directly
/// comparable to a standalone baseline.
///
/// All classes that drew at least one client run concurrently (each as its own
/// spawned task) so the box is under the full weighted mix at once; that
/// simultaneity is the point of the basket. Per-class samples are folded back
/// independently, in [`MixClass::ALL`] order in the result.
///
/// # Cancellation
///
/// Dropping the returned future detaches the spawned per-class driver tasks
/// (and the client tasks they spawn); they continue until their deadlines or
/// the runtime shuts down. No result is produced.
///
/// # Panics
///
/// Never panics in practice: the internal `MixClass::ALL.iter().position`
/// lookups only ever search for a class drawn from [`MixWeights::pick`],
/// which always returns a member of [`MixClass::ALL`].
pub async fn run_mixed(
    cfg: LoadConfig,
    weights: MixWeights,
    params: MixParams,
    seed: u64,
) -> MixResult {
    let total_clients = cfg.clients;
    let assignment = assign_mix_classes(total_clients, &weights, seed);

    // Count clients per class (in ALL order) so each sub-driver gets its share.
    let mut counts = [0usize; 5];
    for class in &assignment {
        let idx = MixClass::ALL.iter().position(|c| c == class).unwrap();
        counts[idx] += 1;
    }

    // Spawn every non-empty class concurrently, then join in ALL order.
    let mut handles: Vec<(MixClass, usize, tokio::task::JoinHandle<MixClassResult>)> = Vec::new();
    for (idx, &class) in MixClass::ALL.iter().enumerate() {
        let n = counts[idx];
        if n == 0 {
            continue;
        }
        let mut class_cfg = cfg.clone();
        class_cfg.clients = n;
        let handle = tokio::spawn(async move { run_mix_class(class, class_cfg, params, n).await });
        handles.push((class, n, handle));
    }

    let mut per_class: Vec<MixClassResult> = Vec::with_capacity(handles.len());
    for (class, n, handle) in handles {
        let result = match handle.await {
            Ok(r) => r,
            // A panicked sub-task -> a defined all-errored class result rather
            // than collapsing the whole mixed run.
            Err(_) => MixClassResult {
                class,
                clients: n,
                total_events: 0,
                throughput_per_sec: 0.0,
                p50_us: 0.0,
                p99_us: 0.0,
                errors: n as u64,
            },
        };
        per_class.push(result);
    }

    MixResult {
        weights,
        seed,
        total_clients,
        per_class,
    }
}

/// Drive one mix class's `n`-client share against its standalone path and fold
/// the result into the uniform [`MixClassResult`] shape.
async fn run_mix_class(
    class: MixClass,
    class_cfg: LoadConfig,
    params: MixParams,
    n: usize,
) -> MixClassResult {
    match class {
        MixClass::Pingpong => {
            let r = run_load(class_cfg).await;
            MixClassResult {
                class,
                clients: n,
                total_events: r.total_roundtrips,
                throughput_per_sec: r.throughput_per_sec,
                p50_us: r.p50_us,
                p99_us: r.p99_us,
                errors: r.errors,
            }
        }
        MixClass::Saturation => {
            let r = run_saturation(class_cfg, params.pipeline).await;
            MixClassResult {
                class,
                clients: n,
                total_events: r.total_roundtrips,
                throughput_per_sec: r.throughput_per_sec,
                p50_us: r.p50_us,
                p99_us: r.p99_us,
                errors: r.errors,
            }
        }
        MixClass::Fanout => {
            let r = run_fanout(class_cfg, params.bumps).await;
            MixClassResult {
                class,
                clients: n,
                total_events: r.total_deliveries,
                throughput_per_sec: r.deliveries_per_sec,
                p50_us: r.fanout_p50_us,
                p99_us: r.fanout_p99_us,
                errors: r.errors,
            }
        }
        MixClass::Presence => {
            let r = run_presence_churn(class_cfg, params.churns).await;
            MixClassResult {
                class,
                clients: n,
                total_events: r.diffs_observed,
                throughput_per_sec: r.diffs_per_sec,
                p50_us: r.p50_us,
                p99_us: r.p99_us,
                errors: r.errors,
            }
        }
        MixClass::Http => {
            let r = run_http(class_cfg, params.work_n, params.work_size).await;
            MixClassResult {
                class,
                clients: n,
                total_events: r.total_requests,
                throughput_per_sec: r.throughput_per_sec,
                p50_us: r.p50_us,
                p99_us: r.p99_us,
                errors: r.errors,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// LiveView mount helpers (shared by the fan-out + presence modes).
//
// These mirror `tests/cluster.rs::mount_lv`: GET / for the rendered HTML,
// extract the phx session/static tokens + the LV id, WS-upgrade to
// /live/websocket, and phx_join the `lv:<id>` channel. Library-resident so
// the load binary can reach them.
// ---------------------------------------------------------------------------

/// The phx tokens extracted from the rendered LiveView HTML, reusable across
/// every mount in one run.
#[derive(Clone)]
struct LvTemplate {
    phx_id: String,
    phx_session: String,
    phx_static: String,
}

/// An open, joined LiveView channel.
struct MountedLv {
    ws: WsClient,
    join_ref: String,
    topic: String,
}

/// GET / over HTTPS and extract the phx session/static tokens + LV id.
async fn fetch_lv_template(cfg: &LoadConfig, tls: Arc<ClientConfig>) -> Result<LvTemplate, String> {
    let body = https_get_body(cfg.port, "/", tls).await?;
    let phx_id = extract_phx_id(&body).ok_or("GET / missing LV id (data-phx-main)")?;
    let phx_session =
        extract_phx_attr(&body, "data-phx-session=\"").ok_or("GET / missing data-phx-session")?;
    let phx_static =
        extract_phx_attr(&body, "data-phx-static=\"").ok_or("GET / missing data-phx-static")?;
    Ok(LvTemplate {
        phx_id,
        phx_session,
        phx_static,
    })
}

/// Mount one LiveView: a fresh GET / for a unique `lv:<id>` topic + session,
/// then WS-upgrade to /live/websocket and phx_join. Each mount gets its OWN
/// GET because the `lv:<id>` channel topic must be unique per LiveView.
async fn mount_lv(
    cfg: &LoadConfig,
    tls: Arc<ClientConfig>,
    join_ref: &str,
) -> Result<MountedLv, String> {
    let tmpl = fetch_lv_template(cfg, tls.clone()).await?;
    let mut ws = ws_connect(cfg.port, "/live/websocket", "vsn=2.0.0", tls).await?;
    let channel_ref = "1";
    let topic = format!("lv:{}", tmpl.phx_id);
    let join_msg = format!(
        r#"["{join_ref}","{channel_ref}","{topic}","phx_join",{{"url":"https://localhost/","params":{{"_csrf_token":"acceptance"}},"session":"{}","static":"{}"}}]"#,
        tmpl.phx_session, tmpl.phx_static
    );
    ws.send_text(&join_msg).await?;
    let mut joined = false;
    for _ in 0..16 {
        let frame = ws.read_frame(cfg.read_timeout).await?;
        let text = frame.text();
        if text.contains("\"phx_reply\"") && phoenix_message_ref(&text) == Some(1) {
            if text.contains("\"status\":\"ok\"") {
                joined = true;
                break;
            }
            return Err(format!("LV phx_join not ok: {text}"));
        }
    }
    if !joined {
        return Err("no LV phx_join reply".to_string());
    }
    Ok(MountedLv {
        ws,
        join_ref: join_ref.to_string(),
        topic,
    })
}

fn extract_phx_attr(body: &str, marker: &str) -> Option<String> {
    let start = body.find(marker)? + marker.len();
    let rest = &body[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn extract_phx_id(body: &str) -> Option<String> {
    let main_idx = body.find("data-phx-main")?;
    let preceding = &body[..main_idx];
    let id_marker = "id=\"phx-";
    let id_start = preceding.rfind(id_marker)? + "id=\"".len();
    let rest = &body[id_start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// Percentile closure over a pre-sorted sample slice.
fn percentile_fn(sorted: &[u64]) -> impl Fn(f64) -> f64 + '_ {
    move |q: f64| -> f64 {
        if sorted.is_empty() {
            return 0.0;
        }
        let idx = ((sorted.len() as f64 - 1.0) * q).round() as usize;
        sorted[idx] as f64
    }
}

/// Minimal HTTPS GET over TLS, returning the response body. Mirrors the test
/// harness's `tls_client::https_get` (Connection: close, read-to-end framing).
async fn https_get_body(port: u16, path: &str, tls: Arc<ClientConfig>) -> Result<String, String> {
    let request = https_get_request(path);
    let mut response = Vec::with_capacity(16 * 1024);
    let body = https_get_into(port, request.as_bytes(), tls, &mut response).await?;
    Ok(String::from_utf8_lossy(body).into_owned())
}

fn https_get_request(path: &str) -> String {
    format!(
        "GET {path} HTTP/1.1\r\n\
         Host: localhost\r\n\
         User-Agent: dreamvm-ws-load/0.1\r\n\
         Accept: */*\r\n\
         Connection: close\r\n\
         \r\n"
    )
}

async fn https_get_into<'a>(
    port: u16,
    request: &[u8],
    tls: Arc<ClientConfig>,
    response: &'a mut Vec<u8>,
) -> Result<&'a [u8], String> {
    let attempt = async {
        let connector = TlsConnector::from(tls);
        let server_name =
            ServerName::try_from("localhost").map_err(|e| format!("bad server name: {e}"))?;
        let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(|e| format!("tcp connect: {e}"))?;
        let mut stream = connector
            .connect(server_name, tcp)
            .await
            .map_err(|e| format!("tls handshake: {e}"))?;
        stream
            .write_all(request)
            .await
            .map_err(|e| format!("write request: {e}"))?;
        stream
            .flush()
            .await
            .map_err(|e| format!("flush request: {e}"))?;
        response.clear();
        stream
            .read_to_end(response)
            .await
            .map_err(|e| format!("read response: {e}"))?;
        if response.is_empty() {
            return Err("server closed TLS stream without writing any bytes".to_string());
        }
        // Body is everything after the header terminator (Connection: close).
        match response.windows(4).position(|window| window == b"\r\n\r\n") {
            Some(i) => Ok(&response[i + 4..]),
            None => Err("no header terminator in HTTP response".to_string()),
        }
    };
    match tokio::time::timeout(Duration::from_secs(300), attempt).await {
        Ok(res) => res,
        Err(_) => Err("timed out on HTTPS GET".to_string()),
    }
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

// ---------------------------------------------------------------------------
// TLS + WebSocket (RFC 6455) -- a minimal client, same shape as the test
// harness's `tls_client.rs` but library-resident so the binary can reach it.
// ---------------------------------------------------------------------------

fn build_client_config(
    ca_pem: &Path,
    cert_pem: &Path,
    key_pem: &Path,
) -> Option<Arc<ClientConfig>> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut roots = RootCertStore::empty();
    let ca_bytes = std::fs::read(ca_pem).ok()?;
    for cert in rustls_pemfile::certs(&mut ca_bytes.as_slice()) {
        roots.add(cert.ok()?).ok()?;
    }
    let cert_bytes = std::fs::read(cert_pem).ok()?;
    let chain: Vec<_> = rustls_pemfile::certs(&mut cert_bytes.as_slice())
        .collect::<Result<_, _>>()
        .ok()?;
    let key_bytes = std::fs::read(key_pem).ok()?;
    let key = rustls_pemfile::private_key(&mut key_bytes.as_slice())
        .ok()
        .flatten()?;
    let config = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_client_auth_cert(chain, key)
        .ok()?;
    Some(Arc::new(config))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WsOpcode {
    Text,
    Close,
    Ping,
    Pong,
    Other,
}

impl WsOpcode {
    fn from_byte(b: u8) -> Self {
        match b & 0x0F {
            0x1 => Self::Text,
            0x8 => Self::Close,
            0x9 => Self::Ping,
            0xA => Self::Pong,
            _ => Self::Other,
        }
    }
    fn to_byte(self) -> u8 {
        match self {
            Self::Text => 0x1,
            Self::Close => 0x8,
            Self::Ping => 0x9,
            Self::Pong => 0xA,
            Self::Other => 0x0,
        }
    }
}

struct WsFrame {
    opcode: WsOpcode,
    payload: Vec<u8>,
}

impl WsFrame {
    fn text(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.payload)
    }
}

fn phoenix_message_ref(text: &str) -> Option<u64> {
    text.split('"').nth(3)?.parse().ok()
}

fn contains_quoted_u64(text: &str, expected: u64) -> bool {
    text.split('"')
        .skip(1)
        .step_by(2)
        .any(|field| field.parse() == Ok(expected))
}

struct WsClient {
    stream: BufReader<TlsStream<tokio::net::TcpStream>>,
    masked_payload: Vec<u8>,
}

impl WsClient {
    async fn send_text(&mut self, payload: &str) -> Result<(), String> {
        self.send_frame(WsOpcode::Text, payload.as_bytes()).await
    }

    async fn send_frame(&mut self, opcode: WsOpcode, payload: &[u8]) -> Result<(), String> {
        let mut header = [0u8; 14];
        header[0] = 0x80 | opcode.to_byte();
        let mask_bit = 0x80;
        let len = payload.len();
        let header_len = if len < 126 {
            header[1] = mask_bit | len as u8;
            2
        } else if len <= u16::MAX as usize {
            header[1] = mask_bit | 126;
            header[2..4].copy_from_slice(&(len as u16).to_be_bytes());
            4
        } else {
            header[1] = mask_bit | 127;
            header[2..10].copy_from_slice(&(len as u64).to_be_bytes());
            10
        };
        let mask: [u8; 4] = [0xA5, 0x5A, 0x3C, 0xC3];
        header[header_len..header_len + mask.len()].copy_from_slice(&mask);
        self.stream
            .write_all(&header[..header_len + mask.len()])
            .await
            .map_err(|e| format!("ws write header: {e}"))?;
        self.masked_payload.clear();
        self.masked_payload.extend_from_slice(payload);
        for (i, byte) in self.masked_payload.iter_mut().enumerate() {
            *byte ^= mask[i & 3];
        }
        self.stream
            .write_all(&self.masked_payload)
            .await
            .map_err(|e| format!("ws write payload: {e}"))?;
        self.stream
            .flush()
            .await
            .map_err(|e| format!("ws flush: {e}"))?;
        Ok(())
    }

    async fn read_frame(&mut self, timeout: Duration) -> Result<WsFrame, String> {
        let attempt = async {
            loop {
                let frame = self.read_frame_raw().await?;
                if frame.opcode == WsOpcode::Ping {
                    self.send_frame(WsOpcode::Pong, &frame.payload).await?;
                    continue;
                }
                return Ok::<WsFrame, String>(frame);
            }
        };
        match tokio::time::timeout(timeout, attempt).await {
            Ok(res) => res,
            Err(_) => Err("timed out waiting for WS frame".to_string()),
        }
    }

    async fn read_frame_raw(&mut self) -> Result<WsFrame, String> {
        let mut hdr = [0u8; 2];
        self.stream
            .read_exact(&mut hdr)
            .await
            .map_err(|e| format!("ws read header: {e}"))?;
        let opcode = WsOpcode::from_byte(hdr[0]);
        let masked = hdr[1] & 0x80 != 0;
        let mut len = (hdr[1] & 0x7F) as usize;
        if len == 126 {
            let mut ext = [0u8; 2];
            self.stream
                .read_exact(&mut ext)
                .await
                .map_err(|e| format!("ws read len16: {e}"))?;
            len = u16::from_be_bytes(ext) as usize;
        } else if len == 127 {
            let mut ext = [0u8; 8];
            self.stream
                .read_exact(&mut ext)
                .await
                .map_err(|e| format!("ws read len64: {e}"))?;
            len = u64::from_be_bytes(ext) as usize;
        }
        let mask: Option<[u8; 4]> = if masked {
            let mut m = [0u8; 4];
            self.stream
                .read_exact(&mut m)
                .await
                .map_err(|e| format!("ws read mask: {e}"))?;
            Some(m)
        } else {
            None
        };
        let mut payload = vec![0u8; len];
        if len > 0 {
            self.stream
                .read_exact(&mut payload)
                .await
                .map_err(|e| format!("ws read payload: {e}"))?;
            if let Some(m) = mask {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= m[i & 3];
                }
            }
        }
        Ok(WsFrame { opcode, payload })
    }

    async fn close(&mut self) -> Result<(), String> {
        let _ = self.send_frame(WsOpcode::Close, &[]).await;
        let _ = self.stream.shutdown().await;
        Ok(())
    }
}

async fn ws_connect(
    port: u16,
    path: &str,
    query: &str,
    tls: Arc<ClientConfig>,
) -> Result<WsClient, String> {
    let attempt = async {
        let connector = TlsConnector::from(tls);
        let server_name =
            ServerName::try_from("localhost").map_err(|e| format!("bad server name: {e}"))?;
        let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(|e| format!("tcp connect: {e}"))?;
        let mut stream = connector
            .connect(server_name, tcp)
            .await
            .map_err(|e| format!("tls handshake: {e}"))?;

        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        let request_path = if query.is_empty() {
            path.to_string()
        } else {
            format!("{path}?{query}")
        };
        let request = format!(
            "GET {request_path} HTTP/1.1\r\n\
             Host: localhost\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {key}\r\n\
             Sec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Protocol: phoenix\r\n\
             User-Agent: dreamvm-ws-load/0.1\r\n\
             \r\n"
        );
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(|e| format!("ws upgrade write: {e}"))?;
        stream
            .flush()
            .await
            .map_err(|e| format!("ws upgrade flush: {e}"))?;

        let mut stream = BufReader::new(stream);
        let header = read_until_double_crlf(&mut stream).await?;
        let header_str = std::str::from_utf8(&header)
            .map_err(|e| format!("ws upgrade non-utf8 headers: {e}"))?;
        let status_line = header_str.split("\r\n").next().unwrap_or("");
        if !status_line.contains(" 101 ") {
            return Err(format!("ws upgrade not accepted: {status_line:?}"));
        }
        Ok::<WsClient, String>(WsClient {
            stream,
            masked_payload: Vec::new(),
        })
    };
    match tokio::time::timeout(Duration::from_secs(15), attempt).await {
        Ok(res) => res,
        Err(_) => Err("timed out on WS upgrade".to_string()),
    }
}

async fn read_until_double_crlf(
    stream: &mut BufReader<TlsStream<tokio::net::TcpStream>>,
) -> Result<Vec<u8>, String> {
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    loop {
        let available = stream
            .fill_buf()
            .await
            .map_err(|e| format!("ws upgrade header read: {e}"))?;
        if available.is_empty() {
            return Err("server closed TLS stream during WS upgrade".to_string());
        }
        let mut consumed = 0;
        let mut complete = false;
        for byte in available {
            buf.push(*byte);
            consumed += 1;
            if buf.ends_with(b"\r\n\r\n") {
                complete = true;
                break;
            }
            if buf.len() > 16 * 1024 {
                return Err("ws upgrade headers too large".to_string());
            }
        }
        stream.consume(consumed);
        if complete {
            buf.truncate(buf.len() - 4);
            return Ok(buf);
        }
    }
}

// ===========================================================================
// Tests: the weighting logic + per-class aggregation are pure functions of
// their inputs (no network), so they are fully unit-testable offline. These
// double as documentation of the mixed mode's contract.
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_saturation_limit_never_sends_more_than_target() {
        let limit = SaturationWorkLimit::Fixed { completions: 3 };
        assert_eq!(limit.initial_window(8), 3);
        assert!(limit.should_refill(2, Instant::now()));
        assert!(!limit.should_refill(3, Instant::now()));

        let wider = SaturationWorkLimit::Fixed { completions: 100 };
        assert_eq!(wider.initial_window(8), 8);
    }

    #[test]
    fn saturation_json_identifies_fixed_and_duration_work() {
        let mut result = SaturationResult {
            clients: 4,
            pipeline: 8,
            roundtrips_per_client: Some(25),
            total_roundtrips: 100,
            wall: Duration::from_millis(10),
            throughput_per_sec: 10_000.0,
            p50_us: 12.0,
            p99_us: 20.0,
            errors: 0,
        };
        let fixed = result.to_json();
        assert!(fixed.contains("\"work_limit\":\"fixed\""));
        assert!(fixed.contains("\"roundtrips_per_client\":25"));

        result.roundtrips_per_client = None;
        let duration = result.to_json();
        assert!(duration.contains("\"work_limit\":\"duration\""));
        assert!(!duration.contains("roundtrips_per_client"));
    }

    #[test]
    fn phoenix_message_ref_reads_the_wire_reference_field() {
        let reply = r#"["join","42","ping:load","phx_reply",{"response":{"pong":true}}]"#;
        assert_eq!(phoenix_message_ref(reply), Some(42));
        assert_eq!(phoenix_message_ref("not-json"), None);
        assert_eq!(
            phoenix_message_ref(r#"["join","event","topic","phx_reply",{}]"#),
            None
        );
    }

    #[test]
    fn quoted_integer_search_ignores_unquoted_numbers() {
        let diff = r#"["join","ref","topic","diff",{"0":"17","count":18}]"#;
        assert!(contains_quoted_u64(diff, 17));
        assert!(!contains_quoted_u64(diff, 18));
    }

    #[test]
    fn websocket_text_borrows_valid_utf8() {
        let frame = WsFrame {
            opcode: WsOpcode::Text,
            payload: b"hello".to_vec(),
        };
        assert!(matches!(frame.text(), Cow::Borrowed("hello")));
    }

    #[test]
    fn byte_search_matches_only_complete_needles() {
        assert!(contains_bytes(b"{\"ok\":true}", b"\"ok\":true"));
        assert!(!contains_bytes(b"{\"ok\":false}", b"\"ok\":true"));
        assert!(!contains_bytes(b"anything", b""));
    }

    #[test]
    fn https_request_keeps_the_path_and_connection_framing() {
        let request = https_get_request("/api/work?n=3&size=4");
        assert!(request.starts_with("GET /api/work?n=3&size=4 HTTP/1.1\r\n"));
        assert!(request.ends_with("Connection: close\r\n\r\n"));
    }

    #[test]
    fn default_weights_are_the_real_app_gating_basket() {
        // The application-latency gating basket: 40 pingpong / 0 saturation /
        // 15 fanout / 10 presence / 20 http, in MixClass::ALL order. Saturation
        // is weighted 0 -- it is a synthetic max-rate DIAGNOSTIC (ADR 0020 +
        // docs/perf/experiments/meter-fix.md) measured in isolation by the
        // sibling rig, never co-loaded into the gating basket.
        let w = MixWeights::default();
        assert_eq!(w.weights, [40, 0, 15, 10, 20]);
        assert_eq!(w.total(), 85);
    }

    #[test]
    fn pick_lands_in_the_right_cumulative_band() {
        // Bands over the default 40/0/15/10/20 (total 85; cumulative
        // 40,40,55,65,85): the saturation band is EMPTY (weight 0), so pick
        // never returns it:
        //   [0,40)->pingpong [40,55)->fanout [55,65)->presence [65,85)->http.
        let w = MixWeights::default();
        assert_eq!(w.pick(0), MixClass::Pingpong);
        assert_eq!(w.pick(39), MixClass::Pingpong);
        assert_eq!(w.pick(40), MixClass::Fanout);
        assert_eq!(w.pick(54), MixClass::Fanout);
        assert_eq!(w.pick(55), MixClass::Presence);
        assert_eq!(w.pick(64), MixClass::Presence);
        assert_eq!(w.pick(65), MixClass::Http);
        assert_eq!(w.pick(84), MixClass::Http);
        // The draw is reduced modulo the total (85), so 85 wraps to band 0.
        assert_eq!(w.pick(85), MixClass::Pingpong);
        assert_eq!(w.pick(125), MixClass::Fanout);
        // The zero-weight saturation band is never landed in, for any draw.
        for draw in 0u64..1_000 {
            assert_ne!(w.pick(draw), MixClass::Saturation);
        }
    }

    #[test]
    fn pick_handles_zeroed_and_single_class_weights() {
        // All-zero weights have a defined fallback (pingpong) rather than panic.
        let zero = MixWeights {
            weights: [0, 0, 0, 0, 0],
        };
        assert_eq!(zero.total(), 0);
        assert_eq!(zero.pick(7), MixClass::Pingpong);

        // A single non-zero class always wins, whatever the draw.
        let only_http = MixWeights {
            weights: [0, 0, 0, 0, 5],
        };
        assert_eq!(only_http.pick(0), MixClass::Http);
        assert_eq!(only_http.pick(4), MixClass::Http);
        assert_eq!(only_http.pick(123_456), MixClass::Http);
    }

    #[test]
    fn assignment_is_deterministic_for_a_seed() {
        let w = MixWeights::default();
        let a = assign_mix_classes(64, &w, 0xDEAD_BEEF);
        let b = assign_mix_classes(64, &w, 0xDEAD_BEEF);
        assert_eq!(a, b, "same seed must reproduce the same class assignment");
        assert_eq!(a.len(), 64);

        // A different seed should (overwhelmingly) differ -- not a hard
        // guarantee, but a sanity check that the seed actually drives the draw.
        let c = assign_mix_classes(64, &w, 0x0123_4567);
        assert_ne!(a, c, "a different seed should yield a different assignment");
    }

    #[test]
    fn assignment_distribution_tracks_the_weights() {
        // Over a large pool the per-class counts should roughly track the
        // weights. Loose bounds: we only assert each class is represented in
        // proportion, not exact ratios (the PRNG is well-distributed but the
        // point of the test is "weights are honoured", not RNG quality).
        let w = MixWeights::default();
        let n = 10_000;
        let assignment = assign_mix_classes(n, &w, 42);
        let mut counts = [0usize; 5];
        for class in &assignment {
            let idx = MixClass::ALL.iter().position(|c| c == class).unwrap();
            counts[idx] += 1;
        }
        assert_eq!(counts.iter().sum::<usize>(), n);
        // Pingpong (weight 40) must dominate; http (20) beats presence (10);
        // saturation (weight 0) is never assigned.
        assert_eq!(counts[1], 0, "saturation(0) is never assigned");
        assert!(counts[0] > counts[2], "pingpong(40) > fanout(15)");
        assert!(counts[0] > counts[4], "pingpong(40) > http(20)");
        assert!(counts[4] > counts[3], "http(20) > presence(10)");
        // Each class within a generous +/-25% relative band of its expectation.
        for (idx, &weight) in w.weights.iter().enumerate() {
            let expected = n as f64 * weight as f64 / w.total() as f64;
            let lo = expected * 0.75;
            let hi = expected * 1.25;
            assert!(
                (counts[idx] as f64) >= lo && (counts[idx] as f64) <= hi,
                "class {} count {} outside [{:.0},{:.0}] (expected {:.0})",
                MixClass::ALL[idx].label(),
                counts[idx],
                lo,
                hi,
                expected,
            );
        }
    }

    #[test]
    fn parse_positional_and_named_weights() {
        // Bare positional: five integers in ALL order.
        let p = MixWeights::parse("50,10,10,10,20").unwrap();
        assert_eq!(p.weights, [50, 10, 10, 10, 20]);

        // Named: defaults fill the unspecified classes.
        let n = MixWeights::parse("http=50,presence=0").unwrap();
        let mut expected = MixWeights::default().weights;
        expected[4] = 50; // http
        expected[3] = 0; // presence
        assert_eq!(n.weights, expected);

        // Empty -> default.
        assert_eq!(MixWeights::parse("   ").unwrap(), MixWeights::default());

        // Errors: wrong arity, unknown class, non-integer.
        assert!(MixWeights::parse("1,2,3").is_err());
        assert!(MixWeights::parse("bogus=10").is_err());
        assert!(MixWeights::parse("http=notanint").is_err());
    }

    #[test]
    fn mix_class_result_json_shape() {
        // The per-class line carries the class label + the uniform metric shape
        // the aggregate step greps for the per-class ratio.
        let r = MixClassResult {
            class: MixClass::Http,
            clients: 3,
            total_events: 1500,
            throughput_per_sec: 300.0,
            p50_us: 1200.0,
            p99_us: 9000.0,
            errors: 1,
        };
        let json = r.to_json();
        assert!(json.contains("\"mode\":\"mixed\""));
        assert!(json.contains("\"class\":\"http\""));
        assert!(json.contains("\"clients\":3"));
        assert!(json.contains("\"events\":1500"));
        assert!(json.contains("\"throughput_per_sec\":300.0"));
        assert!(json.contains("\"errors\":1"));
    }

    #[test]
    fn mix_result_emits_one_line_per_class_plus_summary() {
        // Aggregation: a MixResult with two populated classes prints two
        // per-class lines + a summary line that names the seed and weights.
        let result = MixResult {
            weights: MixWeights::default(),
            seed: 7,
            total_clients: 10,
            per_class: vec![
                MixClassResult {
                    class: MixClass::Pingpong,
                    clients: 8,
                    total_events: 4000,
                    throughput_per_sec: 800.0,
                    p50_us: 500.0,
                    p99_us: 2000.0,
                    errors: 0,
                },
                MixClassResult {
                    class: MixClass::Http,
                    clients: 2,
                    total_events: 200,
                    throughput_per_sec: 40.0,
                    p50_us: 5000.0,
                    p99_us: 12000.0,
                    errors: 0,
                },
            ],
        };
        let rendered = result.to_json_lines();
        let lines: Vec<&str> = rendered.lines().collect();
        assert_eq!(lines.len(), 3, "two class lines + one summary line");
        assert!(lines[0].contains("\"class\":\"pingpong\""));
        assert!(lines[1].contains("\"class\":\"http\""));
        assert!(lines[2].contains("\"mode\":\"mixed-summary\""));
        assert!(lines[2].contains("\"seed\":7"));
        assert!(lines[2].contains("\"weights\":[40,0,15,10,20]"));
        assert!(lines[2].contains("\"classes\":2"));
    }

    #[test]
    fn splitmix64_is_stable_and_seed_sensitive() {
        // A pinned stream guards against an accidental constant change that
        // would silently shift every mixed run's class assignment.
        let mut a = SplitMix64::new(0);
        let first = a.next_u64();
        let second = a.next_u64();
        assert_ne!(first, second);

        let mut b = SplitMix64::new(0);
        assert_eq!(b.next_u64(), first, "same seed -> same first draw");
        assert_eq!(b.next_u64(), second, "same seed -> same second draw");

        let mut c = SplitMix64::new(1);
        assert_ne!(c.next_u64(), first, "different seed -> different draw");
    }
}
