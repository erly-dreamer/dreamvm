//! Async EPMD client over `tokio::net::TcpStream`.
//!
//! Mirrors the `erly-epmd-blocking` public surface with async I/O.
//! The wire protocol is driven by the `erly-epmd` sans-io codec;
//! only the I/O layer differs.
//!
//! Each one-shot transaction (`port_please`, `names`, `kill`) opens a fresh
//! connection, sends the request, reads until EOF or a fixed count, decodes
//! the reply, then closes. The `register` transaction holds the connection
//! alive for the node's lifetime; EPMD treats connection-close as
//! deregistration.
//!
//! Reference: `lib/kernel/src/erl_epmd.erl`.

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

use erly_epmd::{
    KillResponse, NamesResponse, PortResponse, RegisterRequest, RegisterResponse,
    decode_kill_response, decode_names_response, decode_port_response, decode_register_response,
    encode_kill, encode_names, encode_port_please, encode_register,
};

use crate::error::{CloseStage, EpmdTokioError, TimeoutStage};

/// Default per-reply deadline applied to all connect and read operations.
///
/// For `port_please`, `kill`, and `register` this matches OTP's 10-second
/// `after` clause: `wait_for_reg_reply` (line 514), `wait_for_port_reply`
/// (line 563), `wait_for_port_reply_cont` (line 586). The `names` path is
/// a defensive addition: OTP's `do_get_names`/`names_loop`
/// (`erl_epmd.erl` ~660-689) uses bare `receive` with no `after` clause.
const DEFAULT_REPLY_TIMEOUT: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------
// Internal async I/O helpers
// ---------------------------------------------------------------------------

/// Write all bytes in `buf` to `stream`.
async fn write_all(stream: &mut TcpStream, buf: &[u8]) -> Result<(), EpmdTokioError> {
    stream.write_all(buf).await.map_err(EpmdTokioError::Write)
}

/// Read exactly `n` bytes from `stream` into a new `Vec`.
///
/// Returns `Closed { BeforeReply }` if EOF arrives before any bytes,
/// `Closed { MidReply }` if it arrives after some bytes but before `n`.
/// Returns `Timeout { Read }` if `reply_timeout` elapses.
async fn read_exact_n(
    stream: &mut TcpStream,
    n: usize,
    reply_timeout: Duration,
) -> Result<Vec<u8>, EpmdTokioError> {
    match timeout(reply_timeout, read_exact_n_inner(stream, n)).await {
        Err(_elapsed) => Err(EpmdTokioError::Timeout {
            stage: TimeoutStage::Read,
        }),
        Ok(inner) => inner,
    }
}

async fn read_exact_n_inner(stream: &mut TcpStream, n: usize) -> Result<Vec<u8>, EpmdTokioError> {
    let mut buf = vec![0u8; n];
    let mut total = 0usize;
    while total < n {
        match stream.read(&mut buf[total..]).await {
            Ok(0) => {
                return Err(EpmdTokioError::Closed {
                    stage: if total == 0 {
                        CloseStage::BeforeReply
                    } else {
                        CloseStage::MidReply
                    },
                });
            }
            Ok(k) => total += k,
            // Peer reset surfaces as ConnectionReset on async reads; mirror
            // the blocking sibling's mapping to Closed { stage } so consumers
            // see the same typed shape regardless of substrate.
            Err(source) if source.kind() == io::ErrorKind::ConnectionReset => {
                return Err(EpmdTokioError::Closed {
                    stage: if total == 0 {
                        CloseStage::BeforeReply
                    } else {
                        CloseStage::MidReply
                    },
                });
            }
            Err(source) => return Err(EpmdTokioError::Read(source)),
        }
    }
    Ok(buf)
}

/// Read until EOF, accumulating all bytes.
///
/// Returns `Closed { BeforeReply }` if the first read returns 0 bytes.
/// Returns `Timeout { Read }` if `reply_timeout` elapses.
async fn read_to_eof(
    stream: &mut TcpStream,
    reply_timeout: Duration,
) -> Result<Vec<u8>, EpmdTokioError> {
    match timeout(reply_timeout, read_to_eof_inner(stream)).await {
        Err(_elapsed) => Err(EpmdTokioError::Timeout {
            stage: TimeoutStage::Read,
        }),
        Ok(inner) => inner,
    }
}

async fn read_to_eof_inner(stream: &mut TcpStream) -> Result<Vec<u8>, EpmdTokioError> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        match stream.read(&mut tmp).await {
            Ok(0) => {
                if buf.is_empty() {
                    return Err(EpmdTokioError::Closed {
                        stage: CloseStage::BeforeReply,
                    });
                }
                return Ok(buf);
            }
            Ok(k) => buf.extend_from_slice(&tmp[..k]),
            // Peer reset is EOF for an unframed read-to-EOF body: any bytes
            // accumulated so far are the complete reply. With no bytes yet,
            // the reset is observed as a clean close before any reply, so
            // surface Closed { BeforeReply }. Mirrors the blocking sibling.
            Err(source) if source.kind() == io::ErrorKind::ConnectionReset => {
                if buf.is_empty() {
                    return Err(EpmdTokioError::Closed {
                        stage: CloseStage::BeforeReply,
                    });
                }
                return Ok(buf);
            }
            Err(source) => return Err(EpmdTokioError::Read(source)),
        }
    }
}

// ---------------------------------------------------------------------------
// EpmdRegistration
// ---------------------------------------------------------------------------

/// A live EPMD registration handle.
///
/// Owns the TCP socket that keeps the node registered with the daemon. The
/// daemon unregisters the node as soon as this socket closes; `Drop` calls
/// `tokio::net::TcpStream::shutdown` via a synchronous wrapper using
/// `into_std`.
///
/// Two handles are equal when their `creation`, `name`, and `listen_port`
/// fields match. The socket is not comparable, so equality ignores it.
///
/// Reference: `erl_epmd.erl`'s gen_server state record `#state.socket`.
#[derive(Debug)]
pub struct EpmdRegistration {
    // Option so `into_inner` can take ownership without `unsafe`.
    // Invariant: `Some` for the entire lifetime of a live registration;
    // `None` only after `into_inner` is called, at which point `Drop` is a
    // no-op (the caller owns the stream).
    stream: Option<TcpStream>,
    creation: u32,
    name: String,
    listen_port: u16,
}

impl EpmdRegistration {
    /// The creation value assigned by the daemon for this registration.
    pub fn creation(&self) -> u32 {
        self.creation
    }

    /// The short node name that was registered.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The distribution listen port that was registered.
    pub fn listen_port(&self) -> u16 {
        self.listen_port
    }

    /// Consume the handle, returning the raw `TcpStream`.
    ///
    /// **Footgun:** calling this disables `Drop`-based unregistration. The
    /// caller is responsible for closing the socket when they are done with
    /// the registration.
    pub fn into_inner(mut self) -> TcpStream {
        self.stream.take().expect("into_inner called twice")
    }
}

impl Drop for EpmdRegistration {
    fn drop(&mut self) {
        if let Some(stream) = self.stream.take() {
            // Convert to std and shut down synchronously. This is the only
            // viable drop-time path: tokio shutdown is async, but Drop is not.
            // into_std() succeeds unless the runtime is already gone; if so,
            // the kernel will close the fd on process exit anyway.
            if let Ok(std_stream) = stream.into_std() {
                use std::net::Shutdown;
                let _ = std_stream.shutdown(Shutdown::Both);
            }
        }
        // If stream is None, into_inner was called; the caller owns the socket.
    }
}

impl PartialEq for EpmdRegistration {
    fn eq(&self, other: &Self) -> bool {
        self.creation == other.creation
            && self.name == other.name
            && self.listen_port == other.listen_port
    }
}

impl Eq for EpmdRegistration {}

// ---------------------------------------------------------------------------
// EpmdClient
// ---------------------------------------------------------------------------

/// Async EPMD client.
///
/// Stateless: each method opens a fresh TCP connection to the daemon,
/// performs the transaction, and closes. The `register` call is the
/// exception: it returns an [`EpmdRegistration`] that holds the connection
/// alive.
///
/// All methods are cancellation-safe: dropping the future before it
/// completes leaves no background tasks and does not corrupt protocol state,
/// because each method owns its connection end-to-end.
///
/// Every method enforces a per-reply deadline (10 seconds by default) on both
/// the TCP connect and all reply reads, matching OTP's `after 10000` guards in
/// `erl_epmd.erl`.
///
/// Reference: `lib/kernel/src/erl_epmd.erl`.
#[derive(Debug, Clone)]
pub struct EpmdClient {
    addr: SocketAddr,
    port: u16,
    reply_timeout: Duration,
}

impl EpmdClient {
    /// Connect to the EPMD daemon at `addr`.
    ///
    /// This constructor does not open a connection; it captures the address
    /// for subsequent method calls. The per-reply deadline defaults to 10
    /// seconds, matching OTP's `after 10000` guards.
    pub fn new(addr: SocketAddr) -> Self {
        let port = addr.port();
        Self {
            addr,
            port,
            reply_timeout: DEFAULT_REPLY_TIMEOUT,
        }
    }

    /// Construct an `EpmdClient` with a custom per-reply deadline.
    ///
    /// Test-only hook for exercising the timeout error path under a small
    /// deadline without waiting the full 10-second default. Not intended for
    /// production use; the default produced by [`EpmdClient::new`] mirrors
    /// OTP's `after 10000` guards in `erl_epmd.erl`.
    #[doc(hidden)]
    pub fn with_reply_timeout(addr: SocketAddr, reply_timeout: Duration) -> Self {
        let port = addr.port();
        Self {
            addr,
            port,
            reply_timeout,
        }
    }

    /// The EPMD daemon address this client targets.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    // -----------------------------------------------------------------------
    // port_please
    // -----------------------------------------------------------------------

    /// Look up a node's distribution port by name.
    ///
    /// Opens a fresh connection to the daemon, sends `PORT_PLEASE2_REQ`,
    /// reads until EOF (the daemon closes after replying), and decodes the
    /// response.
    ///
    /// Times out after the configured reply deadline if the daemon does not
    /// reply.
    ///
    /// Cancellation-safe.
    pub async fn port_please(&self, name: &str) -> Result<PortResponse, EpmdTokioError> {
        let frame = encode_port_please(name).map_err(EpmdTokioError::Encode)?;

        let mut stream = self.connect().await?;
        write_all(&mut stream, &frame).await?;
        let reply = read_to_eof(&mut stream, self.reply_timeout).await?;
        decode_port_response(&reply).map_err(EpmdTokioError::Decode)
    }

    // -----------------------------------------------------------------------
    // names
    // -----------------------------------------------------------------------

    /// List all nodes registered with the EPMD daemon.
    ///
    /// Opens a fresh connection, sends `NAMES_REQ`, reads until EOF, and
    /// decodes the response.
    ///
    /// Returns `EpmdTokioError::EpmdPortMismatch` if the port field in the
    /// `NAMES_RESP` header does not match the port this client was constructed
    /// with. Mirrors OTP's `get_epmd_port()` cross-check in
    /// `erl_epmd.erl:664-671`.
    ///
    /// Times out after the configured reply deadline if the daemon does not
    /// reply.
    ///
    /// Cancellation-safe.
    pub async fn names(&self) -> Result<NamesResponse, EpmdTokioError> {
        let frame = encode_names();

        let mut stream = self.connect().await?;
        write_all(&mut stream, &frame).await?;

        // Read only the 4-byte EPMD port header first and cross-check it
        // against the port we actually connected to. OTP does the same in
        // erl_epmd.erl (do_get_names + names_loop): the get_epmd_port() value
        // is compared and the socket is closed immediately on mismatch,
        // never reading the body. Matching that shape avoids draining a
        // potentially large body from a wrong-instance reply.
        let header = read_exact_n(&mut stream, 4, self.reply_timeout).await?;
        let epmd_port = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        if epmd_port != u32::from(self.port) {
            // Drop the stream: closes the socket without reading the body.
            drop(stream);
            return Err(EpmdTokioError::EpmdPortMismatch {
                got: epmd_port,
                expected: self.port,
            });
        }

        // Header matches; drain the body and hand the full buffer to the
        // decoder.
        let body = match read_to_eof(&mut stream, self.reply_timeout).await {
            Ok(body) => body,
            // An empty NAMES_RESP body (zero registered nodes) is legal: the
            // daemon closes immediately after the 4-byte header. read_to_eof
            // returns Closed { BeforeReply } in that case; treat as empty
            // body.
            Err(EpmdTokioError::Closed {
                stage: CloseStage::BeforeReply,
            }) => Vec::new(),
            Err(e) => return Err(e),
        };
        let mut reply = header;
        reply.extend_from_slice(&body);
        decode_names_response(&reply).map_err(EpmdTokioError::Decode)
    }

    // -----------------------------------------------------------------------
    // kill
    // -----------------------------------------------------------------------

    /// Send a `KILL_REQ` to the EPMD daemon.
    ///
    /// Opens a fresh connection, writes the kill request, reads exactly 2
    /// bytes, and decodes the response. The daemon replies `b"OK"` when it
    /// accepts the kill (no nodes registered) or `b"NO"` otherwise.
    ///
    /// Times out after the configured reply deadline if the daemon does not
    /// reply.
    ///
    /// Cancellation-safe.
    pub async fn kill(&self) -> Result<KillResponse, EpmdTokioError> {
        let frame = encode_kill();

        let mut stream = self.connect().await?;
        write_all(&mut stream, &frame).await?;
        let reply = read_exact_n(&mut stream, 2, self.reply_timeout).await?;
        decode_kill_response(&reply).map_err(EpmdTokioError::Decode)
    }

    // -----------------------------------------------------------------------
    // register
    // -----------------------------------------------------------------------

    /// Register a node with the local EPMD daemon and return a live handle.
    ///
    /// Always connects to `self.addr`. For OTP-compatible registration the
    /// addr should be loopback (127.0.0.1 or ::1); the daemon only accepts
    /// registrations from localhost per `epmd_srv.c`'s origin check.
    ///
    /// The returned [`EpmdRegistration`] keeps the TCP socket open. The daemon
    /// unregisters the node when the socket closes; `Drop` triggers that.
    ///
    /// Returns `EpmdTokioError::RegistrationRejected` if the daemon refuses
    /// the name (typically a duplicate node name).
    ///
    /// Times out after the configured reply deadline if the daemon does not
    /// reply.
    ///
    /// Cancellation-safe.
    pub async fn register(
        &self,
        request: &RegisterRequest,
    ) -> Result<EpmdRegistration, EpmdTokioError> {
        let frame = encode_register(request).map_err(EpmdTokioError::Encode)?;

        let mut stream = self.connect().await?;
        write_all(&mut stream, &frame).await?;

        // Read the fixed-size reply under a single shared deadline, mirroring
        // OTP's `wait_for_reg_reply` which uses one `after 10000` for the
        // entire reply receive (`erl_epmd.erl` ~489-517). Both the tag byte
        // and the remainder share this budget so the total block cannot exceed
        // the configured reply deadline regardless of how the daemon
        // fragments the reply.
        let reply = match timeout(self.reply_timeout, async {
            // Peek at the first byte to determine which variant to expect:
            // ALIVE2_X_RESP (tag 118) or ALIVE2_RESP (tag 121).
            let tag_byte = read_exact_n_inner(&mut stream, 1).await?;
            let total = match tag_byte[0] {
                118 => 6usize, // ALIVE2_X_RESP: tag(1) + result(1) + creation(4)
                121 => 4usize, // ALIVE2_RESP:   tag(1) + result(1) + creation(2)
                got => {
                    return Err(EpmdTokioError::Decode(
                        erly_epmd::EpmdError::BadResponseTag {
                            expected: &[118, 121],
                            got,
                        },
                    ));
                }
            };

            let mut reply = tag_byte;
            // The tag byte was already received; if the daemon closes while
            // we read the remainder, BeforeReply (from read_exact_n_inner's
            // perspective) must be mapped to MidReply (from register's
            // perspective: 1 byte already sent).
            let rest = read_exact_n_inner(&mut stream, total - 1)
                .await
                .map_err(|e| match e {
                    EpmdTokioError::Closed {
                        stage: CloseStage::BeforeReply,
                    } => EpmdTokioError::Closed {
                        stage: CloseStage::MidReply,
                    },
                    other => other,
                })?;
            reply.extend_from_slice(&rest);
            Ok(reply)
        })
        .await
        {
            Err(_elapsed) => Err(EpmdTokioError::Timeout {
                stage: TimeoutStage::Read,
            }),
            Ok(inner) => inner,
        }?;

        let resp = decode_register_response(&reply).map_err(EpmdTokioError::Decode)?;
        finish_register(stream, resp, request)
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    async fn connect(&self) -> Result<TcpStream, EpmdTokioError> {
        match timeout(self.reply_timeout, TcpStream::connect(self.addr)).await {
            Err(_elapsed) => Err(EpmdTokioError::Timeout {
                stage: TimeoutStage::Connect,
            }),
            Ok(Err(source)) => Err(EpmdTokioError::Connect {
                addr: self.addr,
                source,
            }),
            Ok(Ok(stream)) => Ok(stream),
        }
    }
}

/// Complete a register call once the `RegisterResponse` is decoded.
fn finish_register(
    stream: TcpStream,
    resp: RegisterResponse,
    request: &RegisterRequest,
) -> Result<EpmdRegistration, EpmdTokioError> {
    if !resp.accepted() {
        return Err(EpmdTokioError::RegistrationRejected {
            raw_result: resp.raw_result,
        });
    }
    Ok(EpmdRegistration {
        stream: Some(stream),
        creation: resp.creation,
        name: request.name.clone(),
        listen_port: request.port,
    })
}
