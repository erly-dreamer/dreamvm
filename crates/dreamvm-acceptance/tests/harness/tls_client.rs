//! Real TLS client helpers for the harness.
//!
//! Two uses:
//!
//! 1. **Dist-TLS liveness** (`dist_tls_handshake_ok`): bring up a real DREAM
//!    TLS *initiator* (`DistClient::with_tls`) and dial a daemon by its
//!    EPMD-registered node name over mutual TLS. DREAM's acceptor performs the
//!    TLS handshake and the Erlang dist handshake as one atomic operation, so
//!    only a genuine DREAM (or OTP) initiator can complete it -- a raw TLS-only
//!    socket cannot. A successful `connect_peer` therefore proves the daemon is
//!    serving `-proto_dist inet_tls` end to end into the real process: EPMD
//!    `port_please` -> TLS handshake (mutual-auth, cert chains to the shared CA)
//!    -> dist handshake. This is C5's `tls_mutual_auth_roundtrip` pattern,
//!    carried across an OS-process boundary into the spawned daemon.
//!
//! 2. **Client-facing HTTPS connectivity** (`https_connect`): the G1b seam.
//!    A raw `tokio-rustls` client that opens a TLS connection to a node's
//!    client-facing HTTPS port (the Phoenix endpoint, once B1b boots it). Today
//!    the endpoint runs `server: false`, so nothing listens -- `https_connect`
//!    returns the connect error and the G1b test treats that as the documented
//!    "endpoint not yet serving" pending state rather than faking a mount.
//!
//! Both paths use the `ring` rustls provider (matching the dist-TLS stack) so
//! the harness and the VM agree on the crypto backend.

use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::{DistClient, DistTlsConfig};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

/// Dial `peer_node` (an EPMD-registered daemon) as a real DREAM TLS initiator,
/// over mutual TLS configured against the shared CA. Returns `true` if the full
/// TLS + dist handshake completed -- the proof the daemon serves TLS dist.
///
/// `cert_pem` / `key_pem` are this initiator's client identity (any leaf that
/// chains to `ca_pem`; the harness reuses a node dist leaf). The initiator's
/// own node name is `dream_tls_probe@127.0.0.1`, a transient hidden node.
/// `epmd_port` is the harness's private EPMD port (#53), so the initiator's
/// `port_please` lookup hits the same daemon the nodes registered with.
pub async fn dist_tls_handshake_ok(
    peer_node: &str,
    epmd_port: u16,
    ca_pem: &Path,
    cert_pem: &Path,
    key_pem: &Path,
) -> bool {
    let tls = DistTlsConfig::mutual_auth(cert_pem, key_pem, ca_pem);
    let epmd = std::net::SocketAddr::from(([127, 0, 0, 1], epmd_port));
    let client = match DistClient::with_epmd(
        "dream_tls_probe@127.0.0.1",
        super::COOKIE,
        Arc::new(AtomTable::default()),
        epmd,
    ) {
        Ok(c) => c.with_tls(tls),
        Err(e) => {
            eprintln!("dist_tls_handshake_ok: building initiator failed: {e}");
            return false;
        }
    };
    let peer_name = match erly_symbols::NodeName::parse(peer_node) {
        Ok(name) => name,
        Err(e) => {
            eprintln!("dist_tls_handshake_ok: invalid peer node {peer_node:?}: {e}");
            return false;
        }
    };

    // The daemon's accept loop budgets a short window per tick for the whole
    // handshake, so a single dial may race the window. Retry a few times before
    // concluding the node is unreachable; a dead node fails every attempt
    // (EPMD `port_please` returns "not registered"), so retries do not mask a
    // genuine crash.
    let attempt = async {
        for i in 0..8u32 {
            match client.connect_peer(&peer_name).await {
                Ok(peer) => {
                    let _ = peer.close().await;
                    return true;
                }
                Err(e) => {
                    if i + 1 == 8 {
                        eprintln!("dist_tls_handshake_ok: dialing {peer_node} failed: {e}");
                    }
                    tokio::time::sleep(Duration::from_millis(120)).await;
                }
            }
        }
        false
    };
    // 30s window so a parallel cluster test (the G1a Phase 6.1
    // endpoint-listens variant boots the full Phoenix supervision
    // tree on three daemons, dominating CPU + EPMD churn) does not
    // starve this dialer past the prior 15s budget. The dial itself
    // is fast under no load (sub-second); the budget protects against
    // contention, not steady-state latency.
    match tokio::time::timeout(Duration::from_secs(30), attempt).await {
        Ok(ok) => ok,
        Err(_) => {
            eprintln!("dist_tls_handshake_ok: dialing {peer_node} timed out");
            false
        }
    }
}

// ---------------------------------------------------------------------------
// G1b client-facing HTTPS seam
// ---------------------------------------------------------------------------

/// Build a mutual-capable `ClientConfig`: trust `ca_pem`, present `cert_pem` +
/// `key_pem`. Returns `None` on any PEM/parse error.
type HttpsClientConfigKey = (PathBuf, PathBuf, PathBuf);

static HTTPS_CLIENT_CONFIGS: OnceLock<Mutex<HashMap<HttpsClientConfigKey, Arc<ClientConfig>>>> =
    OnceLock::new();

pub(crate) fn https_client_config(
    ca_pem: &Path,
    cert_pem: &Path,
    key_pem: &Path,
) -> Option<Arc<ClientConfig>> {
    let cache_key = (
        ca_pem.to_path_buf(),
        cert_pem.to_path_buf(),
        key_pem.to_path_buf(),
    );
    let configs = HTTPS_CLIENT_CONFIGS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(config) = configs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&cache_key)
        .cloned()
    {
        return Some(config);
    }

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
    let config = Arc::new(config);
    configs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(cache_key, Arc::clone(&config));
    Some(config)
}

/// G1b seam: attempt to open a TLS connection to a node's client-facing HTTPS
/// port. Returns `Ok(())` if the TLS handshake completed (the Phoenix endpoint
/// is serving over HTTPS), or `Err(reason)` otherwise.
///
/// Until B1b boots the Phoenix app, the endpoint runs `server: false` and
/// nothing listens on the HTTPS port, so this returns `Err`. The G1b test
/// records that as the documented pending state -- it does NOT fake a response.
/// Once B1b lands, flip the endpoint to `server: true`, fill the `https:` cert
/// block, and this helper begins returning `Ok`, at which point the HTTP /
/// WebSocket request leg can be layered on top of the established TLS stream.
pub async fn https_connect(
    port: u16,
    ca_pem: &Path,
    client_cert: &Path,
    client_key: &Path,
) -> Result<(), String> {
    let Some(config) = https_client_config(ca_pem, client_cert, client_key) else {
        return Err("could not build TLS client config".to_string());
    };
    let connector = TlsConnector::from(config);
    let server_name =
        ServerName::try_from("localhost").map_err(|e| format!("bad server name: {e}"))?;
    let attempt = async {
        let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(|e| format!("tcp connect: {e}"))?;
        connector
            .connect(server_name, tcp)
            .await
            .map_err(|e| format!("tls handshake: {e}"))?;
        Ok::<(), String>(())
    };
    match tokio::time::timeout(Duration::from_secs(5), attempt).await {
        Ok(res) => res,
        Err(_) => Err("timed out connecting to HTTPS port".to_string()),
    }
}

/// Open a TLS connection to the daemon's HTTPS port offering an ALPN list, and
/// return the protocol the *server* selected (rustls `alpn_protocol()` on the
/// established connection). `None` means no ALPN protocol was negotiated.
///
/// This drives the server-side ALPN selection path end to end: the rustls
/// client offers `offer` (e.g. `["h2", "http/1.1"]`), DREAM's `ssl:listen`
/// (with `{alpn_preferred_protocols, [...]}` supplied by Bandit) selects the
/// first match, and the selected protocol comes back on the client socket.
/// A returned `Some(b"h2")` proves DREAM negotiated HTTP/2 over TLS.
pub async fn negotiated_alpn(
    port: u16,
    offer: &[&[u8]],
    ca_pem: &Path,
    client_cert: &Path,
    client_key: &Path,
) -> Result<Option<Vec<u8>>, String> {
    let Some(base) = https_client_config(ca_pem, client_cert, client_key) else {
        return Err("could not build TLS client config".to_string());
    };
    // Clone the established config and graft the ALPN offer on. `ClientConfig`
    // does not expose a post-build mutator for `alpn_protocols` except via the
    // public field, so rebuild from the same roots/identity is unnecessary --
    // the field is `pub`.
    let mut config = (*base).clone();
    config.alpn_protocols = offer.iter().map(|p| p.to_vec()).collect();
    let connector = TlsConnector::from(Arc::new(config));
    let server_name =
        ServerName::try_from("localhost").map_err(|e| format!("bad server name: {e}"))?;
    let attempt = async {
        let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(|e| format!("tcp connect: {e}"))?;
        let tls = connector
            .connect(server_name, tcp)
            .await
            .map_err(|e| format!("tls handshake: {e}"))?;
        let (_, conn) = tls.get_ref();
        Ok::<Option<Vec<u8>>, String>(conn.alpn_protocol().map(|p| p.to_vec()))
    };
    match tokio::time::timeout(Duration::from_secs(5), attempt).await {
        Ok(res) => res,
        Err(_) => Err("timed out negotiating ALPN over HTTPS port".to_string()),
    }
}

// ---------------------------------------------------------------------------
// HTTP/1.1 + WebSocket over the established TLS stream
// ---------------------------------------------------------------------------
//
// The G1b assertions need to drive HTTP requests and WebSocket frames against
// the daemon's bound Phoenix endpoint. We hand-roll the protocol bits rather
// than pulling in a heavyweight HTTP client crate: the surface we need is
// tiny (GET /, WS upgrade, send + receive a handful of frames), the harness
// already speaks rustls, and a one-file implementation keeps the dependency
// graph honest. See bandit + thousand_island for the server side.

/// A minimal HTTP response: status code + headers + body bytes.
#[derive(Debug)]
pub struct HttpResponse {
    /// The status code from the response line.
    pub status: u16,
    /// Header name/value pairs in the order the server sent them. Names keep
    /// the server's casing; look them up through [`HttpResponse::header`].
    pub headers: Vec<(String, String)>,
    /// The body bytes, undecoded.
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// The first header matching `name`, compared case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The body as UTF-8, replacing invalid sequences rather than failing.
    pub fn body_string(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Open a TLS connection to `127.0.0.1:port` with the cluster's CA / client
/// cert+key. Returns the established stream the caller drives further.
pub async fn open_tls(
    port: u16,
    ca_pem: &Path,
    client_cert: &Path,
    client_key: &Path,
) -> Result<TlsStream<tokio::net::TcpStream>, String> {
    let Some(config) = https_client_config(ca_pem, client_cert, client_key) else {
        return Err("could not build TLS client config".to_string());
    };
    let connector = TlsConnector::from(config);
    let server_name =
        ServerName::try_from("localhost").map_err(|e| format!("bad server name: {e}"))?;
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .map_err(|e| format!("tcp connect: {e}"))?;
    connector
        .connect(server_name, tcp)
        .await
        .map_err(|e| format!("tls handshake: {e}"))
}

/// Issue `GET path HTTP/1.1` over an established TLS stream and return the
/// response (status + headers + body). Closes the connection after read --
/// fine for the G1b probes which open a fresh stream per request.
pub async fn https_get(
    port: u16,
    path: &str,
    ca_pem: &Path,
    client_cert: &Path,
    client_key: &Path,
) -> Result<HttpResponse, String> {
    let attempt = async {
        let mut stream = open_tls(port, ca_pem, client_cert, client_key).await?;
        let request = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: localhost\r\n\
             User-Agent: dreamvm-acceptance/0.1\r\n\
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
        let mut buf = Vec::with_capacity(8192);
        stream
            .read_to_end(&mut buf)
            .await
            .map_err(|e| format!("read response: {e}"))?;
        parse_http_response(&buf)
    };
    // 60s budget: a cold cluster + 5-acceptor pool + first-request module
    // autoloads can take ~10-30s to produce the first response while the
    // request walks the Plug pipeline + autoloads its dependency closure
    // (Phoenix.LiveView.Static, Plug.Crypto, etc.). Once warm, subsequent
    // requests are sub-second.
    match tokio::time::timeout(Duration::from_secs(300), attempt).await {
        Ok(res) => res,
        Err(_) => Err("timed out issuing HTTPS GET".to_string()),
    }
}

/// Parse an HTTP/1.1 response from a raw byte buffer. Handles
/// `Content-Length` framing and `Transfer-Encoding: chunked`; if neither
/// header is present, assumes the body is everything after `\r\n\r\n` (the
/// `Connection: close` request we issue makes this safe).
fn parse_http_response(buf: &[u8]) -> Result<HttpResponse, String> {
    if buf.is_empty() {
        return Err(
            "server closed TLS stream without writing any bytes (handshake completed, \
             no HTTP response written -- the daemon's Bandit acceptor accepted the \
             connection but its handler never produced output; see backlog *Known issues \
             (latent)* `3-daemon GET flakiness`)"
                .to_string(),
        );
    }
    let header_end = find_subslice(buf, b"\r\n\r\n").ok_or_else(|| {
        format!(
            "no header terminator (\\r\\n\\r\\n) in {}-byte response; head: {:?}",
            buf.len(),
            String::from_utf8_lossy(&buf[..buf.len().min(200)])
        )
    })?;
    let header_bytes = &buf[..header_end];
    let body_start = header_end + 4;
    let header_str =
        std::str::from_utf8(header_bytes).map_err(|e| format!("non-utf8 headers: {e}"))?;
    let mut lines = header_str.split("\r\n");
    let status_line = lines.next().ok_or_else(|| "empty response".to_string())?;
    let mut parts = status_line.splitn(3, ' ');
    let _version = parts.next().ok_or_else(|| "no HTTP version".to_string())?;
    let status_str = parts.next().ok_or_else(|| "no status code".to_string())?;
    let status: u16 = status_str
        .parse()
        .map_err(|e| format!("bad status {status_str}: {e}"))?;

    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }

    // Body framing: prefer Content-Length, then Transfer-Encoding: chunked,
    // then read-to-close. The harness always sends `Connection: close` so the
    // server may pick read-to-close, which is fine here.
    let chunked = headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("Transfer-Encoding") && v.eq_ignore_ascii_case("chunked")
    });
    let content_len: Option<usize> = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("Content-Length"))
        .and_then(|(_, v)| v.parse().ok());

    let body_buf = &buf[body_start..];
    let body = if chunked {
        dechunk(body_buf)?
    } else if let Some(len) = content_len {
        let take = len.min(body_buf.len());
        body_buf[..take].to_vec()
    } else {
        body_buf.to_vec()
    };

    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Decode an HTTP/1.1 chunked body. Stops at the 0-sized terminator.
fn dechunk(buf: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(buf.len());
    let mut pos = 0;
    while pos < buf.len() {
        // Read the size line up to \r\n.
        let line_end = find_subslice(&buf[pos..], b"\r\n")
            .ok_or_else(|| "chunked: missing size CRLF".to_string())?;
        let size_str = std::str::from_utf8(&buf[pos..pos + line_end])
            .map_err(|e| format!("chunked: bad size utf8: {e}"))?;
        // Drop any chunk extension after `;`.
        let size_str = size_str.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|e| format!("chunked: bad size {size_str}: {e}"))?;
        pos += line_end + 2;
        if size == 0 {
            break;
        }
        if pos + size > buf.len() {
            return Err("chunked: truncated chunk body".to_string());
        }
        out.extend_from_slice(&buf[pos..pos + size]);
        pos += size;
        if pos + 2 > buf.len() || &buf[pos..pos + 2] != b"\r\n" {
            return Err("chunked: missing trailing CRLF".to_string());
        }
        pos += 2;
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// WebSocket (RFC 6455) over TLS
// ---------------------------------------------------------------------------

/// A WebSocket frame opcode (text/binary/close/ping/pong + continuation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsOpcode {
    Continuation,
    Text,
    Binary,
    Close,
    Ping,
    Pong,
}

impl WsOpcode {
    fn from_byte(b: u8) -> Option<Self> {
        match b & 0x0F {
            0x0 => Some(Self::Continuation),
            0x1 => Some(Self::Text),
            0x2 => Some(Self::Binary),
            0x8 => Some(Self::Close),
            0x9 => Some(Self::Ping),
            0xA => Some(Self::Pong),
            _ => None,
        }
    }
    fn to_byte(self) -> u8 {
        match self {
            Self::Continuation => 0x0,
            Self::Text => 0x1,
            Self::Binary => 0x2,
            Self::Close => 0x8,
            Self::Ping => 0x9,
            Self::Pong => 0xA,
        }
    }
}

/// One received WebSocket frame, already unmasked and reassembled.
#[derive(Debug)]
pub struct WsFrame {
    /// The frame's opcode.
    pub opcode: WsOpcode,
    /// The frame's payload bytes.
    pub payload: Vec<u8>,
}

impl WsFrame {
    /// The payload as UTF-8, replacing invalid sequences rather than failing.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.payload).into_owned()
    }
}

/// An open WebSocket over TLS. The harness owns the stream and exposes
/// send_text / read_frame so the LiveView protocol can be driven directly.
pub struct WsClient {
    stream: BufReader<TlsStream<tokio::net::TcpStream>>,
}

impl WsClient {
    /// Send a TEXT frame with the given payload. Client frames are masked
    /// per RFC 6455 (a fixed mask is fine for the harness).
    pub async fn send_text(&mut self, payload: &str) -> Result<(), String> {
        self.send_frame(WsOpcode::Text, payload.as_bytes()).await
    }

    /// Send one FIN frame with the given opcode and payload. Client frames are
    /// masked per RFC 6455; [`WsClient::send_text`] is the usual entry point.
    pub async fn send_frame(&mut self, opcode: WsOpcode, payload: &[u8]) -> Result<(), String> {
        let mut header: Vec<u8> = Vec::with_capacity(14);
        header.push(0x80 | opcode.to_byte()); // FIN + opcode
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
        // Static mask: the value does not matter as long as it XORs both ways.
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

    /// Read one frame. Auto-responds to PING with PONG (so the server's
    /// keepalive does not disrupt a long wait).
    pub async fn read_frame(&mut self, timeout: Duration) -> Result<WsFrame, String> {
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
        let _fin = hdr[0] & 0x80 != 0;
        let opcode = WsOpcode::from_byte(hdr[0])
            .ok_or_else(|| format!("ws unknown opcode {:#x}", hdr[0]))?;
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

    /// Send a CLOSE frame and shut the TLS stream down. Both steps are
    /// best-effort: a peer that has already gone away is not an error here.
    pub async fn close(&mut self) -> Result<(), String> {
        let _ = self.send_frame(WsOpcode::Close, &[]).await;
        let _ = self.stream.shutdown().await;
        Ok(())
    }
}

/// Perform an HTTP/1.1 -> WebSocket upgrade against `path` on the given
/// port. Returns the established WS client on a 101 response.
///
/// `query` is appended raw (without a leading `?`); pass `""` if none.
pub async fn ws_connect(
    port: u16,
    path: &str,
    query: &str,
    ca_pem: &Path,
    client_cert: &Path,
    client_key: &Path,
) -> Result<WsClient, String> {
    let attempt = async {
        let mut stream = open_tls(port, ca_pem, client_cert, client_key).await?;
        // A static base64-encoded 16-byte client nonce (RFC 6455 §4.1).
        // The server's `Sec-WebSocket-Accept` is the SHA1 of this + magic,
        // base64-encoded; we don't validate it here -- a 101 is sufficient.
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
             User-Agent: dreamvm-acceptance/0.1\r\n\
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

        // Read the response headers (up to and including \r\n\r\n).
        let mut stream = BufReader::new(stream);
        let header_end = read_until_double_crlf(&mut stream).await?;
        let header_str = std::str::from_utf8(&header_end)
            .map_err(|e| format!("ws upgrade non-utf8 headers: {e}"))?;
        let mut lines = header_str.split("\r\n");
        let status_line = lines.next().unwrap_or("");
        if !status_line.contains(" 101 ") {
            return Err(format!(
                "ws upgrade not accepted: status line {status_line:?}; headers {header_str:?}"
            ));
        }
        Ok::<WsClient, String>(WsClient { stream })
    };
    match tokio::time::timeout(Duration::from_secs(10), attempt).await {
        Ok(res) => res,
        Err(_) => Err("timed out on WS upgrade".to_string()),
    }
}

/// Read through `\r\n\r\n`, returning the preceding bytes while retaining any
/// buffered WebSocket frame bytes. Bounded so a misbehaving peer cannot exhaust
/// memory.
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
