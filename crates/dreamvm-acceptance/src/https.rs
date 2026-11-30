//! HTTPS requests and WebSocket upgrades over the acceptance TLS client.
//!
//! Acceptance suites and SDK examples drive a Phoenix endpoint through these
//! helpers: one `GET` per TLS stream with a small HTTP/1.1 response parser,
//! and an HTTP-to-WebSocket upgrade returning a [`WsClient`].

use std::path::Path;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::ws::{WsClient, open_tls};

// The protocol bits are hand-rolled rather than pulled from an HTTP client
// crate: the surface is tiny (GET, WebSocket upgrade, a handful of frames),
// the client already speaks rustls, and one file keeps the dependency graph
// small.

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

/// Issue `GET path HTTP/1.1` over an established TLS stream and return the
/// response (status + headers + body). Closes the connection after read --
/// fine for probes that open a fresh stream per request.
///
/// # Errors
///
/// A description of the failed connect, write, read, or parse step, or of
/// the overall deadline expiring.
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

/// Perform an HTTP/1.1 -> WebSocket upgrade against `path` on the given
/// port. Returns the established WS client on a 101 response.
///
/// `query` is appended raw (without a leading `?`); pass `""` if none.
///
/// # Errors
///
/// A description of the failed TLS connect or of a non-101 upgrade response.
pub async fn ws_connect(
    port: u16,
    path: &str,
    query: &str,
    ca_pem: &Path,
    client_cert: &Path,
    client_key: &Path,
) -> Result<WsClient, String> {
    // One allowance covers the TCP connect, the TLS handshake and the upgrade.
    let allowance = Duration::from_secs(10);
    let attempt = async {
        let stream = open_tls(port, ca_pem, client_cert, client_key).await?;
        crate::ws::upgrade(stream, path, query, "dreamvm-acceptance/0.1", allowance).await
    };
    tokio::time::timeout(allowance, attempt)
        .await
        .map_err(|_| "timed out connecting and upgrading the WS".to_string())?
}
