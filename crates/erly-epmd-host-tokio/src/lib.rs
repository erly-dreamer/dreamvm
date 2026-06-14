//! Tokio TCP listener driving the `erly-epmd-host-core` EPMD daemon.
//!
//! Binds the EPMD port (4369 by default), accepts connections, and drives
//! the sans-io [`EpmdDaemon`] state machine: each connection reads
//! length-prefixed request frames, the daemon turns them into responses
//! plus a [`ConnDirective`], and the listener honours the directive --
//! including EPMD's defining behaviour, **unregistering a node when its
//! connection closes** (`epmd_srv.c:615-635` -> `node_unreg_sock`).
//!
//! The daemon state is shared across connection tasks behind a
//! `tokio::sync::Mutex`. A per-connection close channel lets a `STOP_REQ`
//! force-close another node's connection (`ConnDirective::CloseAlso`), and
//! a shutdown notifier lets an honoured `KILL_REQ` stop the whole server
//! (`ConnDirective::StopDaemon`).
//!
//! Reference: `erts/epmd/src/epmd_srv.c`. See
//! `docs/crates/erly-epmd-host-tokio.md` for scope and lifecycle.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, Notify, mpsc};

use erly_epmd_host_core::{
    ConnDirective, ConnId, CreationClock, EPMD_PORT, EpmdDaemon, Request, decode_request,
};

pub use error::EpmdHostError;

/// Wall-clock creation seed, matching OTP's `current_time(g)` seed for a
/// brand-new node's creation counter (`epmd_srv.c:1475`). Unix time in
/// seconds, truncated to `u32` (the field width).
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
}

impl EpmdHost {
    /// Bind the EPMD host to `addr`. Use `([127, 0, 0, 1], EPMD_PORT)` for
    /// the stock loopback EPMD; tests bind port 0 for an ephemeral port.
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
        })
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
    /// when [`ConnDirective::StopDaemon`] fires; dropping the returned
    /// future also stops accepting.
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
                    tokio::spawn(handle_connection(stream, conn, local_peer, shared));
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
) {
    // Register a close channel so a STOP_REQ from elsewhere can evict us.
    let (close_tx, mut close_rx) = mpsc::channel::<()>(1);
    shared.closers.lock().await.insert(conn, close_tx);

    loop {
        tokio::select! {
            // A STOP_REQ targeting our node closes this connection.
            _ = close_rx.recv() => break,
            frame = read_frame(&mut stream) => {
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
/// length, then that many body bytes (tag + payload). Returns `Ok(None)`
/// on clean EOF before a full frame is available.
async fn read_frame(stream: &mut TcpStream) -> io::Result<Option<Vec<u8>>> {
    let mut len_buf = [0u8; 2];
    if !read_exact_or_eof(stream, &mut len_buf).await? {
        return Ok(None);
    }
    let len = u16::from_be_bytes(len_buf) as usize;
    if len == 0 {
        // A zero-length frame has no tag byte; treat as a malformed close.
        return Ok(Some(Vec::new()));
    }
    let mut body = vec![0u8; len];
    if !read_exact_or_eof(stream, &mut body).await? {
        return Ok(None);
    }
    Ok(Some(body))
}

/// Fill `buf` exactly, returning `Ok(false)` on EOF before it is full.
async fn read_exact_or_eof(stream: &mut TcpStream, buf: &mut [u8]) -> io::Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        match stream.read(&mut buf[filled..]).await {
            Ok(0) => return Ok(false),
            Ok(n) => filled += n,
            Err(source) => return Err(source),
        }
    }
    Ok(true)
}
