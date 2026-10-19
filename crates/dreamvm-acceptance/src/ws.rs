//! Minimal RFC 6455 WebSocket client over an established TLS stream.
//!
//! The single implementation shared by the load driver ([`crate::ws_load`]) and
//! the integration-test harness. Callers own TLS setup and the TCP connect;
//! [`upgrade`] performs the HTTP/1.1 upgrade and returns a framed [`WsClient`].

use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio_rustls::client::TlsStream;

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
    /// The payload as UTF-8, replacing invalid sequences rather than failing.
    pub fn text(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.payload)
    }
}

/// An open WebSocket over TLS.
pub struct WsClient {
    stream: BufReader<TlsStream<tokio::net::TcpStream>>,
    masked_payload: Vec<u8>,
}

impl WsClient {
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
        // The server's `Sec-WebSocket-Accept` is not validated: a 101 suffices.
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
        let status_line = header_str.split("\r\n").next().unwrap_or("");
        if !status_line.contains(" 101 ") {
            return Err(format!(
                "ws upgrade not accepted: status line {status_line:?}; headers {header_str:?}"
            ));
        }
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
