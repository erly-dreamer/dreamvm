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
//! - PubSub fan-out and Presence churn are separate sub-workloads; this
//!   driver measures the per-connection event round-trip. Fan-out is left to
//!   a follow-on driver mode (documented in the perf doc's gap section).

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
