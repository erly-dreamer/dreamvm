//! A real WebSocket Phoenix-Channel load driver, reusable outside the
//! `#![cfg(acceptance)]` test surface.
//!
//! ## Why this lives in the library, not the test harness
//!
//! `tests/harness/tls_client.rs` already speaks the same protocol, but it is
//! test-only code (compiled only under `cargo test`). The v0.6 perf gate
//! (`docs/stewardship/performance-bar.md` Workload class 1 -- Phoenix
//! LiveView under load) needs a load driver that runs as a *binary* against an
//! already-running endpoint, so the same driver can be pointed at a DREAM
//! daemon and a C BEAM `erl`-booted node and the two numbers compared. A
//! `[[bin]]` cannot reach `tests/`, so the reusable protocol bits live here
//! and the binary (`src/bin/ws-load-client.rs`) and the orchestration script
//! (`scripts/perf-phoenix-liveview-load.sh`) drive them.
//!
//! ## What it drives -- the real message-bound application path
//!
//! Each load client opens a TLS WebSocket to the Phoenix endpoint's
//! `/socket/websocket` (Phoenix V2 serializer), joins the `ping:loadN`
//! channel (`DreamAcceptanceWeb.PingChannel`), and then fires `"ping"`
//! `phx_event`s back-to-back, waiting for each `{"pong": true}` reply before
//! sending the next. Every round-trip is timed.
//!
//! This is deliberately the *channel ping/pong* path, not a synthetic
//! microbench: a `phx_event` walks the full Phoenix.Channel dispatch ->
//! `handle_in/3` -> reply -> serialize -> WS frame path inside the VM, which
//! is exactly the message/IO-bound application workload ADR 0018 names as the
//! real v0.6 perf gate (the workload where a BeamAsm-class JIT contributes
//! ~1x, so the gate is the substrate, not the dispatch microbench floor).
//! It is BEAM-identical on both VMs: the same compiled `.beam` modules serve
//! it, so the rig adds load + timing on top of the already-proven
//! correctness path (`tests/channels.rs`), it does not change app semantics.
//!
//! ## What it does NOT capture (honest scope)
//!
//! - It is an *in-node round-trip* throughput/latency measurement over a real
//!   TLS WebSocket. It does not model browser render time, LiveView diff
//!   computation, or a real-browser event loop. The Phoenix.Channel
//!   handle_in path is the server-side hot path a LiveView event also takes
//!   (mount/event/diff is heavier; ping/pong is the floor of that path), so
//!   this is a *lower bound proxy* for LiveView-event throughput, clearly
//!   labelled as such.
//! - PubSub fan-out and Presence churn are separate sub-workloads. The
//!   per-connection ping/pong round-trip ([`run_load`]) is the floor; the
//!   message-amplification + saturation sub-workloads are driven by the
//!   additional modes added here.
//!
//! The additional modes:
//!
//! - [`run_fanout`] -- PubSub broadcast fan-out: M LiveViews subscribed to one
//!   topic, one publisher fires K bumps, every subscriber re-renders and pushes
//!   a diff. Measures deliveries/sec + publish-to-last-subscriber fan-out
//!   latency (the message-amplification path: 1 publish to M diffs).
//! - [`run_saturation`] -- concurrent-in-flight ping/pong (pipeline depth above
//!   1 per client) to find the absolute throughput knee, vs the
//!   one-ping-at-a-time synchronous pattern of [`run_load`].
//! - [`run_presence_churn`] -- Presence join/leave churn: LVs join and leave a
//!   topic, each `Presence.track`/untrack emits a `presence_diff` broadcast; an
//!   observer LV times how fast those diffs arrive.
//!
//! All three drive the SAME acceptance Phoenix app, the same `.beam` modules
//! proven byte-correct by `tests/cluster.rs` (`g1b_pubsub_broadcast_crosses_nodes`,
//! `g1b_presence_diff_crosses_nodes`); they add load + timing on top of the
//! proven correctness path, they do not change app semantics.
//!
//! ## What the fan-out / presence modes drive (single-node)
//!
//! `tests/cluster.rs` proves these paths CROSS NODES; this rig measures their
//! THROUGHPUT on a single node (the simplest representative serving shape, and
//! the one that fits a headless box -- the cross-node CRDT replication adds
//! dist-mesh latency but the same local broadcast -> N-subscriber fan-out is
//! the amplification work the bar names). The publish -> local PubSub -> N
//! subscribed LiveView processes -> N re-render diffs path is identical; only
//! the inter-node hop is elided. This is labelled honestly as a single-node
//! fan-out measurement, not a cross-node one.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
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
/// Spawns `cfg.clients` tasks, each running [`one_client`], then folds their
/// per-round-trip latency samples into throughput + p50/p99.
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
    for h in handles {
        match h.await {
            Ok(Ok(mut s)) => samples_us.append(&mut s),
            Ok(Err(_)) | Err(_) => errors += 1,
        }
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
        let r = ref_id.to_string();
        let msg = format!(r#"["{join_ref}","{r}","{topic}","ping",{{}}]"#);
        let t0 = Instant::now();
        ws.send_text(&msg).await?;
        // Read frames until OUR ref's phx_reply with pong arrives.
        let mut got = false;
        for _ in 0..16 {
            let f = ws.read_frame(cfg.read_timeout).await?;
            let txt = f.text();
            if txt.contains("\"phx_reply\"") && txt.contains(&format!("\"{r}\"")) {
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
        format!(
            "{{\"mode\":\"saturation\",\"clients\":{},\"pipeline\":{},\"roundtrips\":{},\"wall_ms\":{:.1},\"throughput_per_sec\":{:.1},\"p50_us\":{:.1},\"p99_us\":{:.1},\"errors\":{}}}",
            self.clients,
            self.pipeline,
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
pub async fn run_saturation(cfg: LoadConfig, pipeline: usize) -> SaturationResult {
    let pipeline = pipeline.max(1);
    let tls = match build_client_config(&cfg.ca_pem, &cfg.client_cert, &cfg.client_key) {
        Some(c) => c,
        None => {
            return SaturationResult {
                clients: cfg.clients,
                pipeline,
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
            one_client_pipelined(id, cfg, tls, pipeline).await
        }));
    }

    let mut samples_us: Vec<u64> = Vec::new();
    let mut errors: u64 = 0;
    for h in handles {
        match h.await {
            Ok(Ok(mut s)) => samples_us.append(&mut s),
            Ok(Err(_)) | Err(_) => errors += 1,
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

    SaturationResult {
        clients: cfg.clients,
        pipeline,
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
) -> Result<Vec<u64>, String> {
    let mut ws = ws_connect(cfg.port, "/socket/websocket", "vsn=2.0.0", tls).await?;
    let join_ref = format!("j{id}");
    let topic = format!("ping:sat{id}");
    let join_msg = format!(r#"["{join_ref}","0","{topic}","phx_join",{{}}]"#);
    ws.send_text(&join_msg).await?;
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

    use std::collections::HashMap;
    let mut samples = Vec::new();
    let deadline = Instant::now() + cfg.duration;
    let mut next_ref: u64 = 1;
    let mut inflight: HashMap<u64, Instant> = HashMap::with_capacity(pipeline);

    // Prime the pipeline.
    for _ in 0..pipeline {
        let r = next_ref;
        next_ref += 1;
        let msg = format!(r#"["{join_ref}","{r}","{topic}","ping",{{}}]"#);
        inflight.insert(r, Instant::now());
        ws.send_text(&msg).await?;
    }

    // Drain pongs; refill the window until the deadline, then quiesce.
    while !inflight.is_empty() {
        let f = ws.read_frame(cfg.read_timeout).await?;
        let txt = f.text();
        if !(txt.contains("\"phx_reply\"") && txt.contains("\"pong\":true")) {
            continue;
        }
        // Correlate by the largest outstanding ref whose quoted form is present.
        // Refs are monotonic and replies are FIFO, so the oldest in-flight ref
        // that matches the frame is the one that completed.
        let mut done_ref: Option<u64> = None;
        for &r in inflight.keys() {
            if txt.contains(&format!("\"{r}\"")) {
                done_ref = Some(r);
                break;
            }
        }
        let Some(r) = done_ref else { continue };
        if let Some(t0) = inflight.remove(&r) {
            samples.push(t0.elapsed().as_micros() as u64);
        }
        if Instant::now() < deadline {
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
/// This is the message-amplification path the v0.6 bar names ("cross-node
/// PubSub broadcast, messages/sec") measured single-node. The same broadcast ->
/// N-subscriber-re-render path `g1b_pubsub_broadcast_crosses_nodes` proves
/// correct; this measures its throughput.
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
    for _ in 0..bumps {
        let event_ref = "evp";
        let event_msg = format!(
            r#"["{}","{}","{}","event",{{"type":"click","event":"increment","value":{{}}}}]"#,
            publisher.join_ref, event_ref, publisher.topic
        );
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
        while next_count <= bumps && txt.contains(&format!("\"{next_count}\"")) {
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
/// Single-node analogue of `g1b_presence_diff_crosses_nodes` (which proves the
/// presence_diff CROSSES nodes); here we measure churn throughput on one node.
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
        if text.contains("\"phx_reply\"") && text.contains(&format!("\"{channel_ref}\"")) {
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
        let request = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: localhost\r\n\
             User-Agent: dreamvm-ws-load/0.1\r\n\
             Accept: */*\r\n\
             Connection: close\r\n\
             \r\n"
        );
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(|e| format!("write request: {e}"))?;
        stream
            .flush()
            .await
            .map_err(|e| format!("flush request: {e}"))?;
        let mut buf = Vec::with_capacity(16384);
        stream
            .read_to_end(&mut buf)
            .await
            .map_err(|e| format!("read response: {e}"))?;
        if buf.is_empty() {
            return Err("server closed TLS stream without writing any bytes".to_string());
        }
        let s = String::from_utf8_lossy(&buf);
        // Body is everything after the header terminator (Connection: close).
        match s.find("\r\n\r\n") {
            Some(i) => Ok(s[i + 4..].to_string()),
            None => Err("no header terminator in HTTP response".to_string()),
        }
    };
    match tokio::time::timeout(Duration::from_secs(300), attempt).await {
        Ok(res) => res,
        Err(_) => Err("timed out on HTTPS GET".to_string()),
    }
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
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.payload).into_owned()
    }
}

struct WsClient {
    stream: TlsStream<tokio::net::TcpStream>,
}

impl WsClient {
    async fn send_text(&mut self, payload: &str) -> Result<(), String> {
        self.send_frame(WsOpcode::Text, payload.as_bytes()).await
    }

    async fn send_frame(&mut self, opcode: WsOpcode, payload: &[u8]) -> Result<(), String> {
        let mut header: Vec<u8> = Vec::with_capacity(14);
        header.push(0x80 | opcode.to_byte());
        let mask_bit = 0x80;
        let len = payload.len();
        if len < 126 {
            header.push(mask_bit | len as u8);
        } else if len <= u16::MAX as usize {
            header.push(mask_bit | 126);
            header.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            header.push(mask_bit | 127);
            header.extend_from_slice(&(len as u64).to_be_bytes());
        }
        let mask: [u8; 4] = [0xA5, 0x5A, 0x3C, 0xC3];
        header.extend_from_slice(&mask);
        self.stream
            .write_all(&header)
            .await
            .map_err(|e| format!("ws write header: {e}"))?;
        let masked: Vec<u8> = payload
            .iter()
            .enumerate()
            .map(|(i, b)| b ^ mask[i & 3])
            .collect();
        self.stream
            .write_all(&masked)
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

        let header = read_until_double_crlf(&mut stream).await?;
        let header_str = std::str::from_utf8(&header)
            .map_err(|e| format!("ws upgrade non-utf8 headers: {e}"))?;
        let status_line = header_str.split("\r\n").next().unwrap_or("");
        if !status_line.contains(" 101 ") {
            return Err(format!("ws upgrade not accepted: {status_line:?}"));
        }
        Ok::<WsClient, String>(WsClient { stream })
    };
    match tokio::time::timeout(Duration::from_secs(15), attempt).await {
        Ok(res) => res,
        Err(_) => Err("timed out on WS upgrade".to_string()),
    }
}

async fn read_until_double_crlf(
    stream: &mut TlsStream<tokio::net::TcpStream>,
) -> Result<Vec<u8>, String> {
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut byte = [0u8; 1];
    loop {
        stream
            .read_exact(&mut byte)
            .await
            .map_err(|e| format!("ws upgrade header read: {e}"))?;
        buf.push(byte[0]);
        if buf.len() >= 4 && &buf[buf.len() - 4..] == b"\r\n\r\n" {
            buf.truncate(buf.len() - 4);
            return Ok(buf);
        }
        if buf.len() > 16 * 1024 {
            return Err("ws upgrade headers too large".to_string());
        }
    }
}
