//! Serve the Erlang Port Mapper Daemon (EPMD) protocol from a tokio TCP
//! listener.
//!
//! Bind the EPMD port, accept connections, and drive the sans-io daemon
//! from [`erly_epmd_host_core`]: each connection reads length-prefixed
//! request frames, the daemon turns them into reply bytes plus a
//! connection directive, and this crate honours the directive. That
//! includes EPMD's defining behaviour: **a node stays registered only for
//! as long as its registration connection stays open, and closing that
//! connection unregisters the node.**
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_epmd_host_tokio::EpmdHost;
//! use std::net::{Ipv4Addr, SocketAddr};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! // Bind the stock loopback EPMD port.
//! let host = EpmdHost::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 4369))).await?;
//! let _addr = host.local_addr()?;
//!
//! // Drive the accept loop on a task. `serve` returns when an honoured
//! // KILL_REQ stops the daemon, or when the returned future is dropped.
//! tokio::spawn(async move {
//!     let _ = host.serve().await;
//! });
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! EPMD is the Erlang Port Mapper Daemon: a small name service every BEAM
//! node registers with on startup, telling it the node name, distribution
//! listen port, and protocol version. When one node wants to talk to
//! another, it asks EPMD for the target's port, the same role DNS plays
//! for hostnames but for Erlang node names. OTP ships an `epmd` binary
//! that does this job; this crate is its Rust-side equivalent, so a tool
//! that embeds a BEAM node can run an EPMD in-process instead of relying
//! on a system-installed daemon.
//!
//! The protocol's defining rule is connection liveness: a registration is
//! tied to the TCP connection it arrived on, and the node is
//! unregistered automatically when that connection closes. [`EpmdHost`]
//! honours that rule by tracking each connection and evicting its node(s)
//! on close.
//!
//! The daemon logic (request decoding, the registration table, reply
//! encoding) lives in [`erly_epmd_host_core`] and is runtime-neutral.
//! This crate is the tokio I/O driver that frames requests, shares the
//! daemon across connection tasks behind a mutex, and enforces EPMD's
//! local-peer rules: registration, stop, and kill requests are served
//! only to loopback peers, while port-please and names are served to any
//! peer.
//!
//! ## Main entry points
//!
//! - [`EpmdHost`] - a bound, ready-to-serve EPMD host. Construct with
//!   [`EpmdHost::bind`], resolve the bound address with
//!   [`EpmdHost::local_addr`], then run the accept loop with
//!   [`EpmdHost::serve`]. [`EpmdHost::with_packet_timeout`] adjusts how
//!   long an unregistered connection may sit idle before it is dropped.
//! - [`WallClock`] - the wall-clock seed for a new node's creation
//!   counter, matching OTP's use of the current time.
//! - [`EpmdHostError`] - typed errors for bind and accept failures.
//!
//! ## Related crates
//!
//! - `erly-epmd-host-core` - the sans-io daemon this crate drives. Use it
//!   directly if you own the transport.
//! - `erly-epmd-tokio` - the async EPMD *client*: register a node, look
//!   up a peer, list the table, ask the daemon to stop.
//! - `erly-epmd` - the sans-io EPMD client codec.
//!
//! ## Runtime stance and limitations
//!
//! Tokio. The listener and every connection run on tokio tasks; the
//! daemon state is shared across them behind a `tokio::sync::Mutex`.
//! Dropping the [`EpmdHost::serve`] future stops accepting and leaves the
//! daemon state consistent.
//!
//! A connection the daemon has not asked to keep is dropped once it goes
//! `PACKET_TIMEOUT` (60 seconds, OTP's `CLOSE_TIMEOUT`) without sending a
//! byte, so a peer that opens a socket and stalls -- before or midway
//! through a frame -- cannot hold a task and its read buffer
//! indefinitely. A registered node's connection is exempt, since staying
//! idle is exactly what its registration means.
//!
//! This crate is purely the I/O driver: it adds no protocol of its own.
//! It inherits `erly-epmd-host-core`'s out-of-scope set, so it does not
//! serve `DUMP_REQ`, does not support TLS, and does not implement OTP's
//! brutal-kill relaxed mode.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, Notify, mpsc};

use erly_epmd_host_core::{
    ConnDirective, ConnId, CreationClock, EPMD_PORT, EpmdDaemon, MAX_REQUEST_BODY, PACKET_TIMEOUT,
    Request, decode_request,
};

pub use error::EpmdHostError;

/// Wall-clock creation seed for a new node's creation counter, matching
/// OTP's use of the current time. Unix seconds, truncated to `u32` (the
/// creation field width).
#[derive(Debug, Default, Clone, Copy)]
pub struct WallClock;

impl CreationClock for WallClock {
    fn seed(&mut self) -> u32 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as u32)
            .unwrap_or(0)
    }
}

/// Shared daemon state plus the per-connection close registry and the
/// shutdown notifier.
struct Shared {
    daemon: Mutex<EpmdDaemon<WallClock>>,
    /// Close-signal senders keyed by connection id, so a `STOP_REQ` can
    /// force-close another node's connection.
    closers: Mutex<HashMap<ConnId, mpsc::Sender<()>>>,
    /// Signalled when an honoured `KILL_REQ` should stop the server.
    shutdown: Notify,
}

/// A running EPMD host.
///
/// Construct with [`EpmdHost::bind`], then call [`EpmdHost::serve`] to run
/// the accept loop until an honoured `KILL_REQ` (or the future is
/// dropped).
pub struct EpmdHost {
    listener: TcpListener,
    shared: Arc<Shared>,
    next_conn: u64,
    packet_timeout: Duration,
}

impl EpmdHost {
    /// Bind the EPMD host to `addr`. Use `127.0.0.1:4369` for the stock
    /// loopback EPMD; bind port 0 to let the OS choose an ephemeral port.
    pub async fn bind(addr: SocketAddr) -> Result<Self, EpmdHostError> {
        let listener = TcpListener::bind(addr)
            .await
            .map_err(|source| EpmdHostError::Bind { addr, source })?;
        // The daemon echoes its own listen port in NAMES_RESP; use the
        // actually-bound port (matters for the ephemeral-port test case).
        let listen_port = listener.local_addr().map(|a| a.port()).unwrap_or(EPMD_PORT);
        let shared = Arc::new(Shared {
            daemon: Mutex::new(EpmdDaemon::new(listen_port, WallClock)),
            closers: Mutex::new(HashMap::new()),
            shutdown: Notify::new(),
        });
        Ok(Self {
            listener,
            shared,
            next_conn: 1,
            packet_timeout: PACKET_TIMEOUT,
        })
    }

    /// Override how long a connection the daemon has not asked to keep may
    /// sit idle before it is closed. Defaults to
    /// [`erly_epmd_host_core::PACKET_TIMEOUT`], OTP's 60-second
    /// `CLOSE_TIMEOUT`; this is the equivalent of OTP's
    /// `epmd -packet_timeout Seconds`.
    ///
    /// The clock restarts on every byte received, so the timeout bounds
    /// *silence*, not the time a slow peer is allowed to spend delivering a
    /// frame. A registered node's connection is exempt: staying idle is what
    /// its registration means.
    #[must_use]
    pub fn with_packet_timeout(mut self, timeout: Duration) -> Self {
        self.packet_timeout = timeout;
        self
    }

    /// The address the host is actually bound to (useful when binding port
    /// 0 for an ephemeral port).
    pub fn local_addr(&self) -> Result<SocketAddr, EpmdHostError> {
        self.listener
            .local_addr()
            .map_err(|source| EpmdHostError::Accept { source })
    }

    /// Run the accept loop until an honoured `KILL_REQ` stops the server.
    ///
    /// Each accepted connection is handled on its own task. The loop ends
    /// when the daemon signals a stop (an honoured kill request); dropping
    /// the returned future also stops accepting.
    pub async fn serve(mut self) -> Result<(), EpmdHostError> {
        loop {
            tokio::select! {
                () = self.shared.shutdown.notified() => return Ok(()),
                accepted = self.listener.accept() => {
                    let (stream, peer) = accepted
                        .map_err(|source| EpmdHostError::Accept { source })?;
                    let conn = ConnId(self.next_conn);
                    self.next_conn += 1;
                    let shared = Arc::clone(&self.shared);
                    let local_peer = peer.ip().is_loopback();
                    tokio::spawn(handle_connection(
                        stream,
                        conn,
                        local_peer,
                        shared,
                        self.packet_timeout,
                    ));
                }
            }
        }
    }
}

/// Drive one connection: read length-framed requests, run the daemon,
/// write replies, honour directives, and unregister on close.
async fn handle_connection(
    mut stream: TcpStream,
    conn: ConnId,
    local_peer: bool,
    shared: Arc<Shared>,
    packet_timeout: Duration,
) {
    // Register a close channel so a STOP_REQ from elsewhere can evict us.
    let (close_tx, mut close_rx) = mpsc::channel::<()>(1);
    shared.closers.lock().await.insert(conn, close_tx);

    // OTP's `s->keep`: false until the daemon asks us to hold the connection
    // open. While it is false the idle timeout applies, because a connection
    // that has not registered anything has no reason to be silent.
    let mut keep = false;

    loop {
        tokio::select! {
            // A STOP_REQ targeting our node closes this connection.
            _ = close_rx.recv() => break,
            frame = read_frame(&mut stream, (!keep).then_some(packet_timeout)) => {
                let body = match frame {
                    Ok(Some(body)) => body,
                    Ok(None) => break, // Clean EOF: connection closed.
                    Err(_source) => break, // Read error: close this connection.
                };
                // A request frame arriving on a kept (registered) connection
                // is, in OTP, treated as a reason to drop the registration
                // (epmd_srv.c:627-635 "got more than expected on ALIVE
                // socket"). We decode-and-serve instead, which is the more
                // useful superset: a registered node simply never sends more
                // after ALIVE2_REQ, so this path only fires for one-shot
                // clients reusing a fresh connection -- the common case.
                let request = match decode_request(&body) {
                    Ok(req) => req,
                    // Malformed frame: OTP's do_request returns without
                    // replying. Mirror that -- drop the connection silently.
                    Err(_) => break,
                };

                // Local-peer gate: OTP serves ALIVE2 / STOP / KILL only to
                // local addresses (epmd_srv.c:762,1019,1041), dropping a
                // non-local request without a reply. PORT_PLEASE2 / NAMES are
                // served to any peer.
                if !local_peer
                    && matches!(request, Request::Alive2(_) | Request::Stop { .. } | Request::Kill)
                {
                    break;
                }

                let outcome = {
                    let mut daemon = shared.daemon.lock().await;
                    daemon.handle(conn, request)
                };

                if let Some(reply) = outcome.reply
                    && stream.write_all(&reply).await.is_err()
                {
                    // Write failed: OTP unregisters the node it just
                    // registered (epmd_srv.c:832-834 node_unreg on send
                    // failure). The close path below handles eviction.
                    break;
                }

                match outcome.directive {
                    ConnDirective::Keep => {
                        // Hold the connection open; loop to detect its close.
                        // OTP's `s->keep = EPMD_TRUE` after a successful
                        // ALIVE2 reply -- the idle sweep skips it from here on.
                        keep = true;
                    }
                    ConnDirective::Close => break,
                    ConnDirective::CloseAlso(other) => {
                        // Close the stopped node's connection, then ours.
                        if let Some(tx) = shared.closers.lock().await.get(&other) {
                            let _ = tx.try_send(());
                        }
                        break;
                    }
                    ConnDirective::StopDaemon => {
                        shared.shutdown.notify_waiters();
                        break;
                    }
                }
            }
        }
    }

    // Connection liveness model: dropping this connection unregisters any
    // node bound to it (epmd_srv.c:615-635 -> node_unreg_sock).
    shared.closers.lock().await.remove(&conn);
    shared.daemon.lock().await.connection_closed(conn);
}

/// Read one length-prefixed EPMD request frame: a 2-byte big-endian
/// length, then that many body bytes (tag + payload).
///
/// `idle_timeout` bounds how long the peer may go silent mid-frame;
/// `None` waits indefinitely, which is what a kept (registered)
/// connection wants.
///
/// Returns `Ok(None)` in the three cases that all mean "close this
/// connection", which is what OTP's `epmd_conn_close` does:
///
/// - clean EOF before a full frame is available;
/// - a declared length OTP would refuse -- its epmd gates the length
///   against its fixed input buffer before reading the body and closes the
///   connection on a bad size (`epmd_srv.c:673-682`; see
///   [`MAX_REQUEST_BODY`]). Gating here rather than after the read is what
///   keeps a 16-bit length prefix from turning into a 64 KiB allocation
///   per frame for any client that can complete a TCP handshake;
/// - the peer falling silent past `idle_timeout`, so a client that sends a
///   length prefix and then nothing cannot hold this task and its buffer
///   forever.
async fn read_frame(
    stream: &mut TcpStream,
    idle_timeout: Option<Duration>,
) -> io::Result<Option<Vec<u8>>> {
    let mut len_buf = [0u8; 2];
    if !read_exact_or_close(stream, &mut len_buf, idle_timeout).await? {
        return Ok(None);
    }
    let len = u16::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_REQUEST_BODY {
        return Ok(None);
    }
    let mut body = vec![0u8; len];
    if !read_exact_or_close(stream, &mut body, idle_timeout).await? {
        return Ok(None);
    }
    Ok(Some(body))
}

/// Fill `buf` exactly. Returns `Ok(false)` when the peer closes, or goes
/// `idle_timeout` without sending anything, before the buffer is full --
/// both leave the caller with no frame to serve.
///
/// The deadline is per read, not per frame: every byte received restarts
/// it, mirroring the `s->mod_time = current_time(g); /* Note activity */`
/// that OTP's `do_read` performs on each pass. A slow peer that keeps
/// sending is therefore never dropped; only a silent one is.
async fn read_exact_or_close(
    stream: &mut TcpStream,
    buf: &mut [u8],
    idle_timeout: Option<Duration>,
) -> io::Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        let read = match idle_timeout {
            Some(limit) => match tokio::time::timeout(limit, stream.read(&mut buf[filled..])).await
            {
                Ok(read) => read,
                Err(_elapsed) => return Ok(false),
            },
            None => stream.read(&mut buf[filled..]).await,
        };
        match read {
            Ok(0) => return Ok(false),
            Ok(n) => filled += n,
            Err(source) => return Err(source),
        }
    }
    Ok(true)
}
