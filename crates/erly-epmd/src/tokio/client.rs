//! Async EPMD client over `tokio::net::TcpStream`.
//!
//! Drives the `erly-epmd` sans-io codec with async I/O. Each one-shot
//! transaction (`port_please`, `names`, `kill`) opens a fresh connection,
//! sends the request, reads until EOF or a fixed count, decodes the reply,
//! then closes. The `register` transaction holds the connection alive for
//! the node's lifetime; EPMD treats connection-close as deregistration.
//!
//! Reference: `lib/kernel/src/erl_epmd.erl`.

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use ::tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use ::tokio::net::TcpStream;
use ::tokio::time::timeout;

use crate::decode::{decode_names_body, register_reply_len};
use crate::{
    KillResponse, MAX_NAMES_BODY, MAX_PORT_REPLY, NamesResponse, PortResponse, RegisterRequest,
    RegisterResponse, append_reply_bytes, decode_kill_response, decode_port_response,
    decode_register_response, encode_kill, encode_names, encode_port_please, encode_register,
};

use crate::tokio::error::{CloseStage, EpmdTokioError, TimeoutStage};

/// Default deadline for each connect, request write, and complete reply.
///
/// Uses the duration of OTP's registration and initial lookup reply waits
/// in `erl_epmd.erl`.
const DEFAULT_STAGE_TIMEOUT: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------
// Internal async I/O helpers
// ---------------------------------------------------------------------------

/// Write all bytes in `buf` to `stream`.
async fn write_all(
    stream: &mut (impl AsyncWrite + Unpin),
    buf: &[u8],
    deadline: Duration,
) -> Result<(), EpmdTokioError> {
    timeout(deadline, stream.write_all(buf))
        .await
        .map_err(|_| EpmdTokioError::Timeout {
            stage: TimeoutStage::Write,
        })?
        .map_err(|source| EpmdTokioError::Write { source })
}

async fn read_reply<T>(
    deadline: Duration,
    reply: impl Future<Output = Result<T, EpmdTokioError>>,
) -> Result<T, EpmdTokioError> {
    timeout(deadline, reply)
        .await
        .map_err(|_| EpmdTokioError::Timeout {
            stage: TimeoutStage::Read,
        })?
}

async fn read_reply_exact(
    stream: &mut (impl AsyncRead + Unpin),
    mut buf: &mut [u8],
    mut stage: CloseStage,
) -> Result<(), EpmdTokioError> {
    while !buf.is_empty() {
        match stream.read(buf).await {
            Ok(0) => return Err(EpmdTokioError::Closed { stage }),
            Ok(k) => {
                buf = &mut buf[k..];
                stage = CloseStage::MidReply;
            }
            Err(source) if source.kind() == io::ErrorKind::ConnectionReset => {
                return Err(EpmdTokioError::Closed { stage });
            }
            Err(source) => return Err(EpmdTokioError::Read { source }),
        }
    }
    Ok(())
}

/// Read a bounded reply body to EOF. `stage` accounts for a fixed header.
async fn read_to_eof(
    stream: &mut (impl AsyncRead + Unpin),
    limit: usize,
    mut stage: CloseStage,
) -> Result<Vec<u8>, EpmdTokioError> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        match stream.read(&mut tmp).await {
            Ok(0) if stage == CloseStage::BeforeReply => {
                return Err(EpmdTokioError::Closed { stage });
            }
            Ok(0) => return Ok(buf),
            Ok(k) => {
                append_reply_bytes(&mut buf, &tmp[..k], limit)
                    .map_err(|source| EpmdTokioError::Read { source })?;
                stage = CloseStage::MidReply;
            }
            Err(source) if source.kind() == io::ErrorKind::ConnectionReset => {
                return Err(EpmdTokioError::Closed { stage });
            }
            Err(source) => return Err(EpmdTokioError::Read { source }),
        }
    }
}

// ---------------------------------------------------------------------------
// EpmdRegistration
// ---------------------------------------------------------------------------

/// A live EPMD registration handle.
///
/// Owns the TCP socket that keeps the node registered with the daemon. The
/// daemon unregisters the node when this socket closes. On drop, the
/// handle converts the socket with `into_std` and shuts down both halves
/// with `std::net::TcpStream::shutdown`.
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
    /// Calling this disables `Drop`-based unregistration. The caller becomes
    /// responsible for closing the socket when done with the registration.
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
/// Each operation applies the configured duration separately to the TCP
/// connect, the request write, and the complete reply. The default is
/// 10 seconds per stage.
///
/// Reference: `lib/kernel/src/erl_epmd.erl`.
#[derive(Debug, Clone)]
pub struct EpmdClient {
    addr: SocketAddr,
    stage_timeout: Duration,
}

impl EpmdClient {
    /// Connect to the EPMD daemon at `addr`.
    ///
    /// This constructor does not open a connection; it captures the address
    /// for subsequent method calls. Each operation stage has a 10-second
    /// deadline.
    pub fn new(addr: SocketAddr) -> Self {
        Self {
            addr,
            stage_timeout: DEFAULT_STAGE_TIMEOUT,
        }
    }

    /// Construct an `EpmdClient` with a custom duration for each stage.
    ///
    /// The duration applies separately to connect, request write, and the
    /// complete reply read.
    pub fn with_timeout(addr: SocketAddr, stage_timeout: Duration) -> Self {
        Self {
            addr,
            stage_timeout,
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
    /// response. Replies larger than the maximum PORT2 wire extent fail
    /// with an `InvalidData` read error.
    ///
    /// Times out after the configured reply deadline if the daemon does not
    /// reply.
    ///
    /// Cancellation-safe.
    pub async fn port_please(&self, name: &str) -> Result<PortResponse, EpmdTokioError> {
        let frame = encode_port_please(name).map_err(EpmdTokioError::Encode)?;

        let mut stream = self.connect().await?;
        write_all(&mut stream, &frame, self.stage_timeout).await?;
        let reply = read_reply(
            self.stage_timeout,
            read_to_eof(&mut stream, MAX_PORT_REPLY, CloseStage::BeforeReply),
        )
        .await?;
        decode_port_response(&reply).map_err(EpmdTokioError::Decode)
    }

    // -----------------------------------------------------------------------
    // names
    // -----------------------------------------------------------------------

    /// List all nodes registered with the EPMD daemon.
    ///
    /// Opens a fresh connection, sends `NAMES_REQ`, reads until EOF, and
    /// decodes the response. A body larger than 2 MiB fails with an
    /// `InvalidData` read error.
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
        write_all(&mut stream, &frame, self.stage_timeout).await?;
        read_names_response(&mut stream, self.addr.port(), self.stage_timeout).await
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
        write_all(&mut stream, &frame, self.stage_timeout).await?;
        let mut reply = [0; 2];
        read_reply(
            self.stage_timeout,
            read_reply_exact(&mut stream, &mut reply, CloseStage::BeforeReply),
        )
        .await?;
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
        write_all(&mut stream, &frame, self.stage_timeout).await?;

        let mut reply = [0; 6];
        let len = read_reply(self.stage_timeout, async {
            read_reply_exact(&mut stream, &mut reply[..1], CloseStage::BeforeReply).await?;
            let len = register_reply_len(reply[0]).map_err(EpmdTokioError::Decode)?;
            read_reply_exact(&mut stream, &mut reply[1..len], CloseStage::MidReply).await?;
            Ok(len)
        })
        .await?;
        let resp = decode_register_response(&reply[..len]).map_err(EpmdTokioError::Decode)?;
        finish_register(stream, resp, request)
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    async fn connect(&self) -> Result<TcpStream, EpmdTokioError> {
        match timeout(self.stage_timeout, TcpStream::connect(self.addr)).await {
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

async fn read_names_response(
    stream: &mut (impl AsyncRead + Unpin),
    expected: u16,
    deadline: Duration,
) -> Result<NamesResponse, EpmdTokioError> {
    let (epmd_port, body) = read_reply(deadline, async {
        let mut header = [0; 4];
        read_reply_exact(stream, &mut header, CloseStage::BeforeReply).await?;
        let epmd_port = u32::from_be_bytes(header);
        if epmd_port != u32::from(expected) {
            return Err(EpmdTokioError::EpmdPortMismatch {
                got: epmd_port,
                expected,
            });
        }
        let body = read_to_eof(stream, MAX_NAMES_BODY, CloseStage::MidReply).await?;
        Ok((epmd_port, body))
    })
    .await?;
    decode_names_body(epmd_port, &body).map_err(EpmdTokioError::Decode)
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

#[cfg(test)]
mod tests {
    use super::*;
    use ::tokio::io::{ReadBuf, duplex, repeat};
    use std::{
        pin::Pin,
        task::{Context, Poll},
    };

    #[tokio::test]
    async fn names_reply_enforces_extent_and_distinguishes_reset() {
        struct Reset;
        impl AsyncRead for Reset {
            fn poll_read(
                self: Pin<&mut Self>,
                _: &mut Context<'_>,
                _: &mut ReadBuf<'_>,
            ) -> Poll<io::Result<()>> {
                Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()))
            }
        }

        let header = 4369u32.to_be_bytes();
        let deadline = Duration::from_secs(2);
        let empty = read_names_response(&mut header.as_slice(), 4369, deadline)
            .await
            .unwrap();
        assert!(empty.entries.is_empty());
        for body in [b"".as_slice(), b"name x at port 123\n"] {
            let mut stream = header.as_slice().chain(body).chain(Reset);
            assert!(matches!(
                read_names_response(&mut stream, 4369, deadline).await,
                Err(EpmdTokioError::Closed {
                    stage: CloseStage::MidReply
                })
            ));
        }

        let body = repeat(b'x').take(MAX_NAMES_BODY as u64 + 1);
        let mut stream = header.as_slice().chain(body);
        assert!(matches!(
            read_names_response(&mut stream, 4369, deadline).await,
            Err(EpmdTokioError::Read { source }) if source.kind() == io::ErrorKind::InvalidData
        ));
    }

    #[tokio::test]
    async fn names_header_and_body_share_one_deadline() {
        let (mut client, mut server) = duplex(4);
        let send = async move {
            ::tokio::time::sleep(Duration::from_millis(250)).await;
            server.write_all(&4369u32.to_be_bytes()).await.unwrap();
            ::tokio::time::sleep(Duration::from_millis(250)).await;
        };
        let (result, ()) = ::tokio::join!(
            read_names_response(&mut client, 4369, Duration::from_millis(400)),
            send,
        );
        assert!(matches!(
            result,
            Err(EpmdTokioError::Timeout {
                stage: TimeoutStage::Read
            })
        ));
    }

    #[tokio::test]
    async fn request_write_times_out_without_socket_progress() {
        let (mut client, _server) = duplex(1);
        let write = write_all(&mut client, b"request", Duration::from_millis(15));
        let result = timeout(Duration::from_millis(500), write).await.unwrap();
        assert!(matches!(
            result,
            Err(EpmdTokioError::Timeout {
                stage: TimeoutStage::Write
            })
        ));
    }
}
