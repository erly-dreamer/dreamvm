//! Serve the Erlang Port Mapper Daemon (EPMD) protocol from a tokio TCP
//! listener.
//!
//! Bind the EPMD port, accept connections, and drive the sans-io daemon
//! from [`crate::host`]: each connection reads length-prefixed
//! request frames, the daemon turns them into reply bytes plus a
//! connection directive, and this module honours the directive. That
//! includes EPMD's defining behaviour: **a node stays registered only for
//! as long as its registration connection stays open, and closing that
//! connection unregisters the node.**
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_epmd::tokio::EpmdHost;
//! use std::net::{Ipv4Addr, SocketAddr};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! // Bind the stock loopback EPMD port.
//! let host = EpmdHost::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 4369))).await?;
//! let _addr = host.local_addr()?;
//!
//! // Drive the accept loop on a task and keep the handle.
//! let server = ::tokio::spawn(host.serve());
//!
//! // On shutdown, join the task: an accept failure surfaces here,
//! // and an honoured KILL_REQ makes `serve` return `Ok`.
//! server.await??;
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
//! that does this job; this module is its Rust-side equivalent, so a tool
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
//! encoding) lives in [`crate::host`] and is runtime-neutral.
//! This module is the tokio I/O driver that frames requests, shares the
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
//! ## Related modules and crates
//!
//! - [`crate::host`] (`feature = "host"`) - the sans-io daemon this
//!   module drives. Use it directly if you own the transport.
//! - [`crate::tokio::EpmdClient`] (`feature = "tokio"`) - the async EPMD
//!   *client*: register a node, look up a peer, list the table, ask the
//!   daemon to stop.
//! - `blocking` (`feature = "blocking"`) - the synchronous client over
//!   `std::net` TCP.
//!
//! ## Runtime stance and limitations
//!
//! Tokio. The listener and every connection run on tokio tasks; the
//! daemon state is shared across them behind a `::tokio::sync::Mutex`.
//! The [`EpmdHost::serve`] future owns the listener and every accepted
//! connection task through a task set: completing it (an honoured
//! `KILL_REQ`) shuts the workers down, and dropping it aborts them,
//! which closes their sockets. Either way the accepted sockets close
//! and the daemon state dies with the serving future. A transient
//! accept failure (a connection aborted before `accept`, an
//! interrupted call, or the process briefly out of file descriptors)
//! is skipped and retried, as OTP's epmd does, instead of ending the
//! service.
//!
//! A connection the daemon has not asked to keep is dropped once it goes
//! `PACKET_TIMEOUT` (60 seconds, OTP's `CLOSE_TIMEOUT`) without sending a
//! byte, so a peer that opens a socket and stalls -- before or midway
//! through a frame -- cannot hold a task and its read buffer
//! indefinitely. A registered node's connection is exempt, since staying
//! idle is exactly what its registration means; input on it, its close,
//! or an error end the registration instead, as OTP's kept-socket
//! handling does.
//!
//! This module is purely the I/O driver: it adds no protocol of its own.
//! It inherits the sans-io daemon's out-of-scope set ([`crate::host`]), so
//! it does not serve `DUMP_REQ`, does not support TLS, and does not
//! implement OTP's brutal-kill relaxed mode.

use std::collections::HashMap;
use std::io;
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ::tokio::io::{AsyncReadExt, AsyncWriteExt};
use ::tokio::net::{TcpListener, TcpStream};
use ::tokio::sync::{Mutex, Notify, mpsc};

use crate::host::{
    ConnDirective, ConnId, CreationClock, EpmdDaemon, MAX_REQUEST_BODY, PACKET_TIMEOUT, Request,
    decode_request,
};

pub use super::host_error::EpmdHostError;

/// How long the accept loop waits before retrying after the process ran
/// out of file descriptors. Held connections free descriptors over time;
/// the backoff keeps the loop from spinning while they do.
const FD_EXHAUSTION_BACKOFF: Duration = Duration::from_millis(10);

/// What the accept loop should do with an accept error, mirroring OTP's
/// tolerant set (`epmd_srv.c:745-756`: `EAGAIN`, `ECONNABORTED`, `EINTR`,
/// `EMFILE`, `ENFILE` are logged and skipped; anything else ends the
/// daemon).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AcceptErrorClass {
    /// Retry immediately (a connection aborted or reset before `accept`
    /// could complete, an interrupted call, a spurious would-block).
    Transient,
    /// Retry after a brief backoff: the process is out of file
    /// descriptors (`EMFILE` / `ENFILE`), and held connections free
    /// them over time.
    Exhausted,
    /// End the service; something is wrong with the listener itself.
    Fatal,
}

/// Classify one accept error. A pure function so the classification is
/// testable without coaxing an OS error out of a real listener.
fn classify_accept_error(error: &io::Error) -> AcceptErrorClass {
    match error.kind() {
        ErrorKind::ConnectionAborted | ErrorKind::Interrupted | ErrorKind::WouldBlock => {
            AcceptErrorClass::Transient
        }
        _ => match error.raw_os_error() {
            // EMFILE (24) and ENFILE (23) on the Unix targets. Windows
            // socket failures surface their own WSA codes, which do not
            // collide with these two.
            Some(23) | Some(24) => AcceptErrorClass::Exhausted,
            _ => AcceptErrorClass::Fatal,
        },
    }
}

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
/// committed shutdown intent.
struct Shared {
    daemon: Mutex<EpmdDaemon<WallClock>>,
    /// Close-signal senders keyed by connection id, so a `STOP_REQ` can
    /// force-close another node's connection.
    closers: Mutex<HashMap<ConnId, mpsc::Sender<()>>>,
    /// Committed shutdown intent. Set *before* the notify: a bare
    /// `Notify` has no memory (`notify_waiters` wakes only its current
    /// waiters), so the flag makes an already-committed stop visible to
    /// observers that register after the broadcast.
    stopping: AtomicBool,
    /// Wakes the waiters parked on a not-yet-committed stop.
    shutdown: Notify,
}

impl Shared {
    /// Publish the committed shutdown (idempotent).
    fn begin_shutdown(&self) {
        self.stopping.store(true, Ordering::Release);
        self.shutdown.notify_waiters();
    }

    /// Resolve once shutdown is committed, including a commit that
    /// happened before this observer registered: the future registers
    /// with the notify first, then checks the flag, so there is no
    /// lost-wakeup window.
    async fn shutdown_wait(&self) {
        let notified = self.shutdown.notified();
        if self.stopping.load(Ordering::Acquire) {
            return;
        }
        notified.await;
    }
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
        // The daemon echoes its own listen port in NAMES_RESP; the
        // actually-bound port is the only authority (matters for the
        // ephemeral-port case). A failed address query is a failure to
        // know what we are serving, not a fallback situation.
        let listen_port = listener
            .local_addr()
            .map_err(|source| EpmdHostError::LocalAddress { source })?
            .port();
        let shared = Arc::new(Shared {
            daemon: Mutex::new(EpmdDaemon::new(listen_port, WallClock)),
            closers: Mutex::new(HashMap::new()),
            stopping: AtomicBool::new(false),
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
    /// [`crate::host::PACKET_TIMEOUT`], OTP's 60-second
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
            .map_err(|source| EpmdHostError::LocalAddress { source })
    }

    /// Run the accept loop until an honoured `KILL_REQ` stops the server.
    ///
    /// Each accepted connection is handled on its own task, tracked by a
    /// local [`::tokio::task::JoinSet`]. On completion the workers are
    /// shut down, so completion is bounded; dropping the future drops
    /// the set, which aborts the workers, which closes their sockets --
    /// so a caller that races `serve` against its own shutdown signal
    /// and cancels the loser still retires everything accepted. The
    /// registration table dies with the shared state: `serve` consumes
    /// the host, so nothing outlives it to observe a stale table.
    pub async fn serve(mut self) -> Result<(), EpmdHostError> {
        let mut workers = ::tokio::task::JoinSet::new();
        let outcome = loop {
            ::tokio::select! {
                _ = self.shared.shutdown_wait() => break Ok(()),
                accepted = self.listener.accept() => {
                    let (stream, peer) = match accepted {
                        Ok(accepted) => accepted,
                        // A transient accept failure is not a reason to
                        // take the whole embedded daemon down: OTP's epmd
                        // logs these and keeps serving
                        // (`epmd_srv.c:745-756`).
                        Err(source) => match classify_accept_error(&source) {
                            AcceptErrorClass::Transient => continue,
                            AcceptErrorClass::Exhausted => {
                                ::tokio::time::sleep(FD_EXHAUSTION_BACKOFF).await;
                                continue;
                            }
                            AcceptErrorClass::Fatal => {
                                break Err(EpmdHostError::Accept { source })
                            }
                        },
                    };
                    let conn = ConnId(self.next_conn);
                    self.next_conn += 1;
                    let shared = Arc::clone(&self.shared);
                    let local_peer = peer.ip().is_loopback();
                    let packet_timeout = self.packet_timeout;
                    workers.spawn(handle_connection(
                        stream,
                        conn,
                        local_peer,
                        shared,
                        packet_timeout,
                    ));
                    // Prune finished workers so the set does not grow
                    // without bound over a long service life.
                    while workers.try_join_next().is_some() {}
                }
            }
        };
        // Every exit retires what was accepted: aborting the workers
        // closes their sockets, and the daemon state dies with the
        // shared state `serve` owns.
        workers.shutdown().await;
        outcome
    }
}

/// Drive one connection: read length-framed requests, run the daemon,
/// write replies, honour directives, and unregister on close.
///
/// The connection has two phases, mirroring OTP's `s->keep` flag:
/// unregistered (framed requests under the idle timeout), then -- once
/// the daemon accepts a registration -- kept, where the socket is a
/// pure liveness channel.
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

    // Phase 1: no registration on this connection. Serve one request:
    // every directive ends the connection except `Keep`, which hands the
    // socket to the kept phase.
    let kept = 'request: {
        ::tokio::select! {
            // A STOP_REQ targeting our node closes this connection.
            _ = close_rx.recv() => false,
            frame = read_frame(&mut stream, packet_timeout) => {
                let body = match frame {
                    Ok(Some(body)) => body,
                    // Clean EOF or read error: close this connection.
                    _ => break 'request false,
                };
                let request = match decode_request(&body) {
                    Ok(request) => request,
                    // Malformed frame: OTP's `do_request` returns without
                    // replying and the caller closes the socket. Mirror
                    // that: drop the connection silently.
                    Err(_) => break 'request false,
                };

                // Local-peer gate: OTP serves ALIVE2 / STOP / KILL only to
                // local addresses (epmd_srv.c:762,1019,1041), dropping a
                // non-local request without a reply. PORT_PLEASE2 / NAMES
                // are served to any peer.
                if !local_peer
                    && matches!(request, Request::Alive2(_) | Request::Stop { .. } | Request::Kill)
                {
                    break 'request false;
                }

                let outcome = {
                    let mut daemon = shared.daemon.lock().await;
                    daemon.handle(conn, request)
                };

                match outcome.directive {
                    ConnDirective::Keep => {
                        if deliver_reply(&mut stream, outcome.reply).await {
                            // OTP's `s->keep = EPMD_TRUE` after a successful
                            // ALIVE2 reply: the idle sweep skips it from
                            // here on.
                            true
                        } else {
                            // OTP unregisters the node it just registered
                            // when the reply fails (epmd_srv.c:832-834,
                            // node_unreg on send failure); the cleanup
                            // below is that eviction.
                            break 'request false;
                        }
                    }
                    ConnDirective::Close => {
                        deliver_reply(&mut stream, outcome.reply).await;
                        break 'request false;
                    }
                    ConnDirective::CloseAlso(other) => {
                        // OTP closes the stopped node's connection before
                        // writing the STOPPED reply (`conn_close_fd`,
                        // epmd_srv.c:1068-1077). The removal committed
                        // under the daemon lock, so retirement happens
                        // before -- and independently of -- whether our
                        // reply lands.
                        if let Some(tx) = shared.closers.lock().await.get(&other) {
                            let _ = tx.try_send(());
                        }
                        deliver_reply(&mut stream, outcome.reply).await;
                        break 'request false;
                    }
                    ConnDirective::StopDaemon => {
                        // OTP writes "OK" and then exits whether or not
                        // the reply lands (epmd_srv.c:1031-1036): the
                        // committed stop must survive a failed reply.
                        deliver_reply(&mut stream, outcome.reply).await;
                        shared.begin_shutdown();
                        break 'request false;
                    }
                }
            }
        }
    };

    // Phase 2: a kept (registered) connection. Staying silent *is* the
    // registration; OTP sweeps a kept socket only on input, close, or
    // error, and any of the three unregisters the node (`do_read`'s
    // `s->keep == EPMD_TRUE` arm, epmd_srv.c:627-635, node_unreg_sock +
    // epmd_conn_close). A registration socket is a liveness channel,
    // not a request channel, so no request is decoded here.
    if kept {
        let mut probe = [0u8; 1];
        ::tokio::select! {
            _ = close_rx.recv() => {}
            // Input, EOF, or error: the registration is over.
            read = stream.read(&mut probe) => {
                let _ = read;
            }
        }
    }

    // Connection liveness model: dropping this connection unregisters any
    // node bound to it (epmd_srv.c:615-635 -> node_unreg_sock).
    shared.closers.lock().await.remove(&conn);
    shared.daemon.lock().await.connection_closed(conn);
}

/// Best-effort reply delivery. A failed reply retires this connection
/// (the `Keep` arm observes the return) but never skips a directive:
/// STOP's target retirement and the kill's shutdown are committed by
/// their removal under the daemon lock, not by the write. `None`
/// replies count as delivered (OTP's no-reply path).
async fn deliver_reply(stream: &mut TcpStream, reply: Option<Vec<u8>>) -> bool {
    match reply {
        Some(reply) => stream.write_all(&reply).await.is_ok(),
        None => true,
    }
}

/// Read one length-prefixed EPMD request frame: a 2-byte big-endian
/// length, then that many body bytes (tag + payload).
///
/// `idle_timeout` bounds how long the peer may go silent mid-frame.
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
async fn read_frame(stream: &mut TcpStream, idle_timeout: Duration) -> io::Result<Option<Vec<u8>>> {
    let mut len_buf = [0u8; 2];
    if !read_exact_or_close(stream, &mut len_buf, Some(idle_timeout)).await? {
        return Ok(None);
    }
    let len = u16::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_REQUEST_BODY {
        return Ok(None);
    }
    let mut body = vec![0u8; len];
    if !read_exact_or_close(stream, &mut body, Some(idle_timeout)).await? {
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
            Some(limit) => {
                match ::tokio::time::timeout(limit, stream.read(&mut buf[filled..])).await {
                    Ok(read) => read,
                    Err(_elapsed) => return Ok(false),
                }
            }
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

#[cfg(test)]
mod accept_tests {
    use super::*;

    /// The accept loop mirrors OTP's tolerant error set
    /// (`epmd_srv.c:745-756`): EAGAIN / ECONNABORTED / EINTR are
    /// retried immediately, EMFILE / ENFILE are retried after a
    /// backoff, and anything else ends the service.
    #[test]
    fn accept_errors_are_classified_like_otp() {
        let transient = [
            io::Error::from(ErrorKind::ConnectionAborted),
            io::Error::from(ErrorKind::Interrupted),
            io::Error::from(ErrorKind::WouldBlock),
            // ECONNABORTED (Linux) surfaces with its raw code attached.
            io::Error::from_raw_os_error(103),
        ];
        for error in &transient {
            assert_eq!(
                classify_accept_error(error),
                AcceptErrorClass::Transient,
                "{error} should be transient"
            );
        }

        // EMFILE (24) / ENFILE (23): out of descriptors, retry with a
        // backoff rather than taking the daemon down.
        assert_eq!(
            classify_accept_error(&io::Error::from_raw_os_error(24)),
            AcceptErrorClass::Exhausted
        );
        assert_eq!(
            classify_accept_error(&io::Error::from_raw_os_error(23)),
            AcceptErrorClass::Exhausted
        );

        // Anything else is fatal to the service.
        let fatal = [
            io::Error::from(ErrorKind::PermissionDenied),
            io::Error::from(ErrorKind::ConnectionReset),
            io::Error::from_raw_os_error(9), // EBADF
        ];
        for error in &fatal {
            assert_eq!(
                classify_accept_error(error),
                AcceptErrorClass::Fatal,
                "{error} should be fatal"
            );
        }
    }
}
