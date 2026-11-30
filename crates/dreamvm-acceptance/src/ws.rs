//! Minimal RFC 6455 WebSocket client over an established TLS stream.
//!
//! The single implementation shared by the load driver ([`crate::ws_load`]) and
//! the integration-test harness. Callers own TLS setup and the TCP connect;
//! [`upgrade`] performs the HTTP/1.1 upgrade and returns a framed [`WsClient`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

type HttpsClientConfigKey = (PathBuf, PathBuf, PathBuf);
type HttpsClientConfigMap = HashMap<HttpsClientConfigKey, Arc<ClientConfig>>;

static HTTPS_CLIENT_CONFIGS: OnceLock<Mutex<HttpsClientConfigMap>> = OnceLock::new();

/// Cached TLS client configuration for `(ca_pem, cert_pem, key_pem)`.
pub fn https_client_config(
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

/// Open a TLS connection to `127.0.0.1:port` with a pre-built `ClientConfig`.
///
/// # Errors
///
/// Returns an error string if the TCP connection or TLS handshake fails.
pub async fn open_tls_with_config(
    port: u16,
    config: Arc<ClientConfig>,
) -> Result<TlsStream<tokio::net::TcpStream>, String> {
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

/// Open a TLS connection to `127.0.0.1:port` with the cluster's CA / client cert+key.
///
/// # Errors
///
/// Returns an error string if the TLS client config cannot be built or the
/// connection/handshake fails.
pub async fn open_tls(
    port: u16,
    ca_pem: &Path,
    client_cert: &Path,
    client_key: &Path,
) -> Result<TlsStream<tokio::net::TcpStream>, String> {
    let Some(config) = https_client_config(ca_pem, client_cert, client_key) else {
        return Err("could not build TLS client config".to_string());
    };
    open_tls_with_config(port, config).await
}

/// Tokens scraped from a Phoenix LiveView dead-rendered page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LvTokens {
    /// The container id (e.g. `phx-F...`).
    pub id: String,
    /// The signed session token (`data-phx-session`).
    pub session: String,
    /// The signed static token (`data-phx-static`).
    pub static_token: String,
}

/// Scrape LiveView tokens from dead-rendered HTML.
pub fn scrape_lv_tokens_from_html(html: &str) -> Option<LvTokens> {
    fn extract_attr(html: &str, attr: &str) -> Option<String> {
        let needle = format!("{attr}=\"");
        let start = html.find(&needle)? + needle.len();
        let rest = &html[start..];
        let end = rest.find('"')?;
        Some(rest[..end].to_string())
    }

    let id = if let Some(main_idx) = html.find("data-phx-main") {
        let preceding = &html[..main_idx];
        let id_marker = "id=\"phx-";
        if let Some(pos) = preceding.rfind(id_marker) {
            let start = pos + "id=\"".len();
            let rest = &preceding[start..];
            let end = rest.find('"')?;
            Some(rest[..end].to_string())
        } else {
            extract_attr(html, "id").filter(|v| v.starts_with("phx-"))
        }
    } else {
        extract_attr(html, "id").filter(|v| v.starts_with("phx-"))
    }?;

    let session = extract_attr(html, "data-phx-session")?;
    let static_token = extract_attr(html, "data-phx-static")?;
    Some(LvTokens {
        id,
        session,
        static_token,
    })
}

/// Issue GET to `path` on `port` and scrape the LiveView tokens from the response.
///
/// # Errors
///
/// Returns an error string if the TLS connection, HTTP request/response I/O, or
/// LiveView token scraping fails.
pub async fn scrape_lv_tokens(
    port: u16,
    path: &str,
    ca_pem: &Path,
    cert: &Path,
    key: &Path,
) -> Result<LvTokens, String> {
    let mut stream = open_tls(port, ca_pem, cert, key).await?;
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
    let body_str = String::from_utf8_lossy(&buf);
    scrape_lv_tokens_from_html(&body_str)
        .ok_or_else(|| format!("failed to scrape LiveView tokens from GET {path}"))
}

/// A WebSocket frame opcode (text/binary/close/ping/pong + continuation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsOpcode {
    /// Continuation of a fragmented message.
    Continuation,
    /// UTF-8 text payload.
    Text,
    /// Binary payload.
    Binary,
    /// Connection close.
    Close,
    /// Keepalive ping.
    Ping,
    /// Keepalive pong.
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

/// One received WebSocket frame, already unmasked.
#[derive(Debug)]
pub struct WsFrame {
    /// The frame's opcode.
    pub opcode: WsOpcode,
    /// The frame's payload bytes.
    pub payload: Vec<u8>,
}

impl WsFrame {
    /// Decode this frame as a Phoenix v2 message. Only a Text frame whose
    /// payload is strictly valid UTF-8 can carry one.
    ///
    /// # Errors
    ///
    /// Returns a message for any other opcode, invalid UTF-8 or a bad envelope.
    pub fn phx(&self) -> Result<PhxMsg, String> {
        if self.opcode != WsOpcode::Text {
            return Err(format!("not a text frame: {:?}", self.opcode));
        }
        let text = std::str::from_utf8(&self.payload).map_err(|e| format!("not UTF-8: {e}"))?;
        PhxMsg::decode(text)
    }

    /// The payload as UTF-8, replacing invalid sequences rather than failing.
    pub fn text(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.payload)
    }
}

/// Wall-clock allowance for one frame search ([`WsClient::read_until`] and
/// friends), shared by every read in the search.
pub const SEARCH_DEADLINE: Duration = Duration::from_secs(30);

/// A decoded Phoenix v2 JSON message: `[join_ref, ref, topic, event, payload]`.
#[derive(Debug, Clone, PartialEq)]
pub struct PhxMsg {
    /// The join reference, or `None` when the wire carries `null`.
    pub join_ref: Option<String>,
    /// The message reference, or `None` for a server-initiated push.
    pub msg_ref: Option<String>,
    /// The channel topic.
    pub topic: String,
    /// The event name.
    pub event: String,
    /// The payload value.
    pub payload: serde_json::Value,
}

impl PhxMsg {
    /// Decode one text frame as a Phoenix v2 envelope.
    ///
    /// # Errors
    ///
    /// Returns a message when the text is not a five-element array of the
    /// expected shapes.
    pub fn decode(text: &str) -> Result<Self, String> {
        let value: serde_json::Value =
            serde_json::from_str(text).map_err(|e| format!("not JSON ({e}): {text}"))?;
        let [join_ref, msg_ref, topic, event, payload] = value
            .as_array()
            .map(Vec::as_slice)
            .and_then(|items| <&[serde_json::Value; 5]>::try_from(items).ok())
            .ok_or_else(|| format!("not a five-element Phoenix envelope: {text}"))?
            .clone();
        let opt = |v: &serde_json::Value| match v {
            serde_json::Value::Null => Ok(None),
            serde_json::Value::String(s) => Ok(Some(s.clone())),
            other => Err(format!("ref is neither string nor null: {other}")),
        };
        let string = |v: &serde_json::Value, what: &str| {
            v.as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("{what} is not a string in: {text}"))
        };
        Ok(Self {
            join_ref: opt(&join_ref)?,
            msg_ref: opt(&msg_ref)?,
            topic: string(&topic, "topic")?,
            event: string(&event, "event")?,
            payload,
        })
    }

    /// Whether this is the `phx_reply` for request `msg_ref` on `topic`.
    pub fn is_reply_to(&self, topic: &str, msg_ref: &str) -> bool {
        self.event == "phx_reply" && self.topic == topic && self.msg_ref.as_deref() == Some(msg_ref)
    }

    /// Whether this is the successful `pong` reply to ping `msg_ref` sent on
    /// `topic` under `join_ref`.
    pub fn is_pong_for(&self, topic: &str, join_ref: &str, msg_ref: &str) -> bool {
        self.is_reply_to(topic, msg_ref)
            && self.join_ref.as_deref() == Some(join_ref)
            && self
                .ok_response()
                .is_ok_and(|response| response["pong"] == true)
    }

    /// The reply's `response` when its status is `ok`.
    ///
    /// # Errors
    ///
    /// Returns the message when it is not a reply or its status is not `ok`.
    pub fn ok_response(&self) -> Result<&serde_json::Value, String> {
        if self.event != "phx_reply" {
            return Err(format!("not a phx_reply: {self:?}"));
        }
        match (self.payload.get("status"), self.payload.get("response")) {
            (Some(serde_json::Value::String(status)), Some(response)) if status == "ok" => {
                Ok(response)
            }
            _ => Err(format!("phx_reply is not status ok: {self:?}")),
        }
    }
}

/// An open WebSocket over TLS.
pub struct WsClient {
    stream: BufReader<TlsStream<tokio::net::TcpStream>>,
    masked_payload: Vec<u8>,
}

impl WsClient {
    /// Observe peer transport closure without responding to protocol frames.
    /// Reads buffered data too, with one timeout and an 8 KiB drain ceiling.
    ///
    /// # Errors
    ///
    /// Returns an error for a timeout, excess trailing data, or an I/O failure
    /// that does not establish EOF or a closed/reset connection.
    pub async fn wait_for_peer_close(&mut self, timeout: Duration) -> Result<(), String> {
        let drain = async {
            let mut received = 0;
            let mut bytes = [0; 1024];
            loop {
                match self.stream.read(&mut bytes).await {
                    Ok(0) => return Ok(()),
                    Ok(count) => {
                        received += count;
                        if received >= 8192 {
                            return Err("peer close exceeded 8 KiB trailing data".into());
                        }
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::UnexpectedEof
                                | std::io::ErrorKind::ConnectionReset
                                | std::io::ErrorKind::ConnectionAborted
                        ) =>
                    {
                        return Ok(());
                    }
                    Err(error) => return Err(format!("peer close read: {error}")),
                }
            }
        };
        tokio::time::timeout(timeout, drain)
            .await
            .map_err(|_| "timed out waiting for peer close".to_owned())?
    }

    /// Send a TEXT frame with the given payload.
    ///
    /// # Errors
    ///
    /// Returns the failing I/O step as a string.
    pub async fn send_text(&mut self, payload: &str) -> Result<(), String> {
        self.send_frame(WsOpcode::Text, payload.as_bytes()).await
    }

    /// Send one FIN frame with the given opcode and payload. Client frames are
    /// masked per RFC 6455 with a fixed mask: the value does not matter as long
    /// as it XORs both ways.
    ///
    /// # Errors
    ///
    /// Returns the failing I/O step as a string.
    pub async fn send_frame(&mut self, opcode: WsOpcode, payload: &[u8]) -> Result<(), String> {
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
        let header_total = header_len + mask.len();
        self.masked_payload.clear();
        self.masked_payload
            .extend_from_slice(&header[..header_total]);
        let payload_offset = self.masked_payload.len();
        self.masked_payload.extend_from_slice(payload);
        for (i, byte) in self.masked_payload[payload_offset..].iter_mut().enumerate() {
            *byte ^= mask[i & 3];
        }
        self.stream
            .write_all(&self.masked_payload)
            .await
            .map_err(|e| format!("ws write frame: {e}"))?;
        self.stream
            .flush()
            .await
            .map_err(|e| format!("ws flush: {e}"))?;
        Ok(())
    }

    /// Read one frame. Auto-responds to PING with PONG (so the server's
    /// keepalive does not disrupt a long wait).
    ///
    /// # Errors
    ///
    /// Returns the failing I/O step as a string, or a timeout message.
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

    /// Read text frames until `pred` returns true (other frames are skipped). The whole search, not each read,
    /// shares one [`SEARCH_DEADLINE`]; it also stops after `budget` frames.
    ///
    /// # Errors
    ///
    /// Returns the failing I/O step, or a message naming the exhausted frame
    /// budget or deadline.
    pub async fn read_until(
        &mut self,
        budget: usize,
        label: &str,
        pred: impl Fn(&str) -> bool,
    ) -> Result<String, String> {
        let deadline = Instant::now() + SEARCH_DEADLINE;
        for _ in 0..budget {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let frame = self
                .read_frame(remaining)
                .await
                .map_err(|e| format!("{label}: {e}"))?;
            // Only a text data frame with strictly valid UTF-8 can match.
            if frame.opcode != WsOpcode::Text {
                continue;
            }
            if let Ok(text) = std::str::from_utf8(&frame.payload)
                && pred(text)
            {
                return Ok(text.to_owned());
            }
        }
        Err(format!(
            "{label}: no matching frame within {budget}-frame budget"
        ))
    }

    /// Read Phoenix frames until one decodes to a message `pred` accepts.
    /// Frames that are not Phoenix v2 envelopes are skipped. The search shares
    /// one [`SEARCH_DEADLINE`] and stops after `budget` frames.
    ///
    /// # Errors
    ///
    /// Returns the failing I/O step, or a message naming the exhausted frame
    /// budget or deadline.
    pub async fn read_phx_until(
        &mut self,
        budget: usize,
        label: &str,
        pred: impl Fn(&PhxMsg) -> bool,
    ) -> Result<PhxMsg, String> {
        let deadline = Instant::now() + SEARCH_DEADLINE;
        for _ in 0..budget {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let frame = self
                .read_frame(remaining)
                .await
                .map_err(|e| format!("{label}: {e}"))?;
            if let Ok(msg) = frame.phx()
                && pred(&msg)
            {
                return Ok(msg);
            }
        }
        Err(format!(
            "{label}: no matching message within {budget}-frame budget"
        ))
    }

    /// Wait for the `phx_reply` answering request `msg_ref` on `topic`.
    ///
    /// # Errors
    ///
    /// As [`read_phx_until`](Self::read_phx_until).
    pub async fn read_reply(
        &mut self,
        budget: usize,
        label: &str,
        topic: &str,
        msg_ref: &str,
    ) -> Result<PhxMsg, String> {
        self.read_phx_until(budget, label, |m| m.is_reply_to(topic, msg_ref))
            .await
    }

    /// Send a CLOSE frame and shut the TLS stream down. Both steps are
    /// best-effort: a peer that has already gone away is not an error here.
    ///
    /// # Errors
    ///
    /// Never fails; the `Result` keeps call sites uniform with the other verbs.
    pub async fn close(&mut self) -> Result<(), String> {
        let _ = self.send_frame(WsOpcode::Close, &[]).await;
        let _ = self.stream.shutdown().await;
        Ok(())
    }
}

/// Perform the HTTP/1.1 -> WebSocket upgrade for `path` over an established
/// TLS stream, offering the `phoenix` subprotocol. Returns the framed client on
/// a 101 response.
///
/// `query` is appended raw (without a leading `?`); pass `""` if none.
///
/// # Errors
///
/// Returns a message when the request cannot be written, the server closes
/// early, the response is not a 101, or `timeout` elapses.
pub async fn upgrade(
    mut stream: TlsStream<tokio::net::TcpStream>,
    path: &str,
    query: &str,
    user_agent: &str,
    timeout: Duration,
) -> Result<WsClient, String> {
    let attempt = async {
        // A static base64-encoded 16-byte client nonce (RFC 6455 section 4.1).
        // The server must answer with the RFC 6455 accept digest of this key.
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
             User-Agent: {user_agent}\r\n\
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
        check_upgrade_response(header_str)?;
        Ok::<WsClient, String>(WsClient {
            stream,
            masked_payload: Vec::new(),
        })
    };
    match tokio::time::timeout(timeout, attempt).await {
        Ok(res) => res,
        Err(_) => Err("timed out on WS upgrade".to_string()),
    }
}

/// The `Sec-WebSocket-Accept` value RFC 6455 section 1.3 derives from the
/// fixed request key sent by [`upgrade`].
const EXPECTED_ACCEPT: &str = "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";

/// Require a `101 Switching Protocols` response carrying the websocket
/// upgrade, connection and accept headers for the fixed request key.
fn check_upgrade_response(header_str: &str) -> Result<(), String> {
    let mut lines = header_str.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let mut parts = status_line.split(' ');
    let version_ok = matches!(parts.next(), Some("HTTP/1.1"));
    if !version_ok || parts.next() != Some("101") {
        return Err(format!(
            "ws upgrade not accepted: status line {status_line:?}; headers {header_str:?}"
        ));
    }
    let header = |name: &str| {
        lines
            .clone()
            .filter_map(|l| l.split_once(':'))
            .find(|(k, _)| k.trim().eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim().to_owned())
    };
    let upgrade_ok = header("upgrade").is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
    let connection_ok = header("connection").is_some_and(|v| {
        v.split(',')
            .any(|t| t.trim().eq_ignore_ascii_case("upgrade"))
    });
    let accept_ok = header("sec-websocket-accept").as_deref() == Some(EXPECTED_ACCEPT);
    if upgrade_ok && connection_ok && accept_ok {
        Ok(())
    } else {
        Err(format!(
            "ws upgrade response lacks a valid upgrade/connection/accept header: {header_str:?}"
        ))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pki::ClusterPki;

    #[test]
    fn repeated_identity_lookup_reuses_parsed_client_config() {
        let pki = ClusterPki::generate("tls-client-cache", 1);
        let first = https_client_config(&pki.ca_pem, &pki.https.cert_pem, &pki.https.key_pem)
            .expect("generated PKI builds a client config");
        let second = https_client_config(&pki.ca_pem, &pki.https.cert_pem, &pki.https.key_pem)
            .expect("cached PKI builds a client config");

        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn scrape_lv_tokens_from_html_extracts_tokens() {
        let html = r#"<div id="phx-F123" data-phx-main="true" data-phx-session="sess-abc" data-phx-static="stat-xyz"></div>"#;
        let tokens = scrape_lv_tokens_from_html(html).expect("tokens extracted");
        assert_eq!(tokens.id, "phx-F123");
        assert_eq!(tokens.session, "sess-abc");
        assert_eq!(tokens.static_token, "stat-xyz");
    }

    #[test]
    fn phoenix_envelope_decodes_each_position() {
        let reply =
            r#"["j1","7","ping:test","phx_reply",{"response":{"joined":true},"status":"ok"}]"#;
        let msg = PhxMsg::decode(reply).expect("decodes");
        assert_eq!(msg.join_ref.as_deref(), Some("j1"));
        assert!(msg.is_reply_to("ping:test", "7"));
        assert!(!msg.is_reply_to("ping:test", "8"));
        assert!(!msg.is_reply_to("other", "7"));
        assert_eq!(msg.ok_response().unwrap()["joined"], true);

        let push = PhxMsg::decode(r#"["j1",null,"lv:x","diff",{"e":[]}]"#).unwrap();
        assert_eq!(push.msg_ref, None);
        assert_eq!(push.event, "diff");
    }

    #[test]
    fn markers_outside_their_envelope_fields_do_not_match() {
        // The ref and event spellings appear only inside the payload.
        let decoy = r#"["j1","9","t","diff",{"event":"phx_reply","ref":"7"}]"#;
        let msg = PhxMsg::decode(decoy).unwrap();
        assert!(!msg.is_reply_to("t", "7"));
        assert!(msg.ok_response().is_err());
        let error = r#"["j1","7","t","phx_reply",{"response":{"status":"ok"},"status":"error"}]"#;
        assert!(PhxMsg::decode(error).unwrap().ok_response().is_err());
        assert!(PhxMsg::decode("[1,2,3]").is_err());
        assert!(PhxMsg::decode("nope").is_err());
    }

    #[test]
    fn pong_needs_topic_both_refs_event_status_and_pong() {
        let pong = r#"["j0","1","ping:load","phx_reply",{"response":{"pong":true},"status":"ok"}]"#;
        let is = |text: &str| {
            PhxMsg::decode(text)
                .unwrap()
                .is_pong_for("ping:load", "j0", "1")
        };
        assert!(is(pong));
        // The pong spelling and event name appear only inside a decoy payload.
        assert!(!is(
            r#"["j0","1","other","diff",{"event":"phx_reply","pong":true}]"#
        ));
        assert!(!is(&pong.replace("ping:load\"", "other\"")));
        assert!(!is(&pong.replace("\"j0\"", "\"j9\"")));
        assert!(!is(&pong.replace("\"1\"", "\"2\"")));
        assert!(!is(&pong.replace("\"ok\"", "\"error\"")));
        assert!(!is(&pong.replace("true", "false")));
    }

    #[test]
    fn only_strict_utf8_text_frames_decode() {
        let json = br#"["j","1","t","phx_reply",{}]"#.to_vec();
        let frame = |opcode, payload: Vec<u8>| WsFrame { opcode, payload };
        assert!(frame(WsOpcode::Text, json.clone()).phx().is_ok());
        assert!(frame(WsOpcode::Binary, json.clone()).phx().is_err());
        let mut bad = json;
        bad.insert(2, 0xff);
        assert!(frame(WsOpcode::Text, bad).phx().is_err());
    }

    #[test]
    fn upgrade_response_must_carry_the_handshake() {
        let good = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
                    Connection: Upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";
        assert!(check_upgrade_response(good).is_ok());
        let lowercase = good.to_lowercase().replace("s3ppl", "s3pPL");
        assert!(
            check_upgrade_response(&lowercase).is_err(),
            "accept is case-sensitive"
        );
        assert!(check_upgrade_response(&good.replace("101", "200")).is_err());
        assert!(
            check_upgrade_response(&good.replace("s3pPLMBiTxaQ9kYGzzhZRbK+xOo=", "x")).is_err()
        );
        assert!(check_upgrade_response(&good.replace("Upgrade: websocket\r\n", "")).is_err());
        // A "101" outside the status field does not count.
        assert!(
            check_upgrade_response("HTTP/1.1 400 Bad Request 101 \r\nUpgrade: websocket").is_err()
        );
    }
}
