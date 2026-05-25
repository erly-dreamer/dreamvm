//! Async `DistConnection` -- post-handshake tokio distribution connection.
//!
//! Owns `tokio::net::TcpStream` and drives the sans-io `Connection` state
//! machine from `rizer-erldist` via async reads and writes. Implements
//! `rizer_erldist::AsyncAdapter`.
//!
//! Reference: `lib/kernel/src/dist_util.erl` `con_loop`.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use bytes::BytesMut;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::time;

use rizer_erldist::{
    AsyncAdapter, AtomCacheStats, DFlags, DistEvent, DistMessage, NodeDownReason, PeerInfo,
    TrafficObserver,
};
use rizer_symbols::NodeName;

use crate::error::DistTokioError;
use crate::events::{DistConnectionEvent, DistConnectionStats};
use crate::transport::{AsyncDistState, flush_write_buf};

// ---------------------------------------------------------------------------
// DistConnection
// ---------------------------------------------------------------------------

/// A fully-established async Erlang distribution connection.
///
/// Owns the `tokio::net::TcpStream` and delegates all post-handshake protocol
/// logic to the shared `AsyncDistState` which wraps the `rizer-erldist`
/// sans-io `Connection` state machine.
///
/// `DistConnection` is `Send`: all fields are `Send`. It does **not** implement
/// `Sync` because `AsyncDistState` contains `VecDeque` and other non-`Sync`
/// fields; wrap with `tokio::sync::Mutex` for multi-task sharing.
///
/// Cancellation safety: `poll().await` is NOT cancellation-safe in the
/// strong sense (partial reads from the OS may be silently discarded if the
/// future is dropped mid-read). Use `select!` with a dedicated task or
/// `tokio::sync::oneshot` to interrupt; see scope doc for the recommended
/// pattern.
pub struct DistConnection {
    // `Option` so we can take ownership on `close()` / drop without unsafe.
    // Invariant: `Some` for the entire live lifetime.
    pub(crate) socket: Option<TcpStream>,
    pub(crate) state: AsyncDistState,
}

impl fmt::Debug for DistConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DistConnection")
            .field("peer_info", &self.state.peer_info)
            .field("local_node_name", &self.state.local_node_name)
            .field("local_creation", &self.state.local_creation)
            .field("negotiated_flags", &self.state.negotiated_flags)
            .field("write_buf_len", &self.state.write_buf.len())
            .field("closed_signaled", &self.state.closed_signaled)
            .field("bytes_sent", &self.state.bytes_sent)
            .field("bytes_received", &self.state.bytes_received)
            .field("messages_sent", &self.state.messages_sent)
            .field("messages_received", &self.state.messages_received)
            .finish_non_exhaustive()
    }
}

impl DistConnection {
    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        self.state.peer_info()
    }

    /// The capability flags negotiated during the handshake.
    pub fn negotiated_flags(&self) -> DFlags {
        self.state.negotiated_flags()
    }

    /// Atom-cache statistics for this connection, or `None` when atom caching
    /// was not negotiated or the connection has been torn down.
    pub fn atom_cache_stats(&self) -> Option<AtomCacheStats> {
        self.state.atom_cache_stats()
    }

    /// This node's name as established by the handshake.
    pub fn local_node_name(&self) -> &NodeName {
        self.state.local_node_name()
    }

    /// This node's creation as established by the handshake.
    pub fn local_creation(&self) -> u32 {
        self.state.local_creation()
    }

    /// Register a [`TrafficObserver`] to observe every frame this connection
    /// decodes or encodes.
    pub fn set_traffic_observer(&mut self, observer: Arc<dyn TrafficObserver>) {
        self.state.set_traffic_observer(observer);
    }

    /// Remove any registered traffic observer.
    pub fn clear_traffic_observer(&mut self) {
        self.state.clear_traffic_observer();
    }

    /// Number of bytes currently queued in the write buffer.
    pub fn pending_write_bytes(&self) -> usize {
        self.state.write_buf_len()
    }

    /// Drain and return all queued lifecycle events.
    pub fn lifecycle_events(&mut self) -> Vec<DistConnectionEvent> {
        self.state.drain_lifecycle_events()
    }

    /// Return a snapshot of cumulative connection statistics.
    pub fn stats(&self) -> DistConnectionStats {
        self.state.stats()
    }

    /// Check that the connection is still alive by verifying the peer is
    /// responsive.
    ///
    /// Sends an OTP tick frame and polls for any inbound event within
    /// `timeout`. A response (including a tick echo) confirms the peer is
    /// alive. Returns `Ok(())` if alive, `Err(HealthCheckMismatch)` on
    /// timeout, `Err(Closed)` if already closed.
    ///
    /// For a full round-trip RPC health check, use [`rizer_rpc_blocking`] or
    /// compose your own probe via [`AsyncAdapter::send`].
    pub async fn health_check(&mut self) -> Result<(), DistTokioError> {
        if self.state.closed_signaled {
            return Err(DistTokioError::Closed);
        }
        // Send a tick to prompt a reply.
        self.state.enqueue_tick()?;
        let stream = self.socket.as_mut().ok_or(DistTokioError::Closed)?;
        flush_write_buf(stream, &mut self.state).await?;

        // Poll for up to 5 s; any response confirms liveness.
        let events = time::timeout(Duration::from_secs(5), self.poll())
            .await
            .map_err(|_| DistTokioError::HealthCheckMismatch)?
            .map_err(|_| DistTokioError::HealthCheckMismatch)?;

        // An empty vec means a clean timeout slice -- the peer did not reply.
        if events.is_empty() {
            Err(DistTokioError::HealthCheckMismatch)
        } else {
            Ok(())
        }
    }

    /// Flush pending writes and close the connection gracefully.
    pub async fn close(mut self) -> Result<(), DistTokioError> {
        self.close_in_place().await
    }

    async fn close_in_place(&mut self) -> Result<(), DistTokioError> {
        let stream = match self.socket.as_mut() {
            Some(s) => s,
            None => return Ok(()),
        };

        // Best-effort flush.
        if !self.state.write_buf.is_empty() {
            let _ = flush_write_buf(stream, &mut self.state).await;
        }

        // Half-close the write side.
        let _ = stream.shutdown().await;

        // Take the socket so Drop is a no-op.
        self.socket.take();
        Ok(())
    }
}

impl Drop for DistConnection {
    fn drop(&mut self) {
        // Synchronous drop: just take the socket and let the OS close it.
        // We cannot await here, so we skip the graceful shutdown flush.
        // Consumers that want a clean close should call `.close().await`.
        self.socket.take();
    }
}

// ---------------------------------------------------------------------------
// AsyncAdapter impl
// ---------------------------------------------------------------------------

impl AsyncAdapter for DistConnection {
    type Error = DistTokioError;

    async fn send(&mut self, msg: DistMessage) -> Result<(), DistTokioError> {
        if self.state.closed_signaled {
            return Err(DistTokioError::Closed);
        }
        // Encode and queue.
        self.state.enqueue_message(msg)?;

        // Flush to the socket.
        let stream = self.socket.as_mut().ok_or(DistTokioError::Closed)?;
        flush_write_buf(stream, &mut self.state).await
    }

    /// Receive available events, waiting until at least one arrives.
    ///
    /// Drives the connection loop: sends pending ticks, reads inbound bytes,
    /// feeds the codec, and returns any decoded events. Returns the empty vec
    /// on a clean timeout slice (no data); returns `DistEvent::Closed` exactly
    /// once when the transport closes.
    ///
    /// Cancellation: dropping this future mid-read is safe for the socket but
    /// may lose bytes already received from the OS. Consumers should drive
    /// `poll()` from a dedicated task.
    async fn poll(&mut self) -> Result<Vec<DistEvent>, DistTokioError> {
        if self.state.closed_signaled {
            return Err(DistTokioError::Closed);
        }

        // Return any already-buffered events.
        if !self.state.event_queue.is_empty() {
            return Ok(self.state.event_queue.drain(..).collect());
        }

        let stream = self.socket.as_mut().ok_or(DistTokioError::Closed)?;

        // Check dead-peer deadline first.
        if self.state.is_peer_not_responding() {
            let events = self
                .state
                .signal_closed(NodeDownReason::NetTickTimeout, vec![]);
            return Ok(events);
        }

        // Send a tick if overdue.
        if self.state.should_send_tick() {
            self.state.enqueue_tick()?;
        }

        // Flush any pending writes.
        if !self.state.write_buf.is_empty() {
            flush_write_buf(stream, &mut self.state).await?;
        }

        // Read with a timeout = tick_interval, so we can service ticks
        // even when the peer is quiet.
        let read_timeout = self.state.tick_interval;
        let mut buf = BytesMut::with_capacity(4096);

        let n = match time::timeout(read_timeout, async {
            use tokio::io::AsyncReadExt;
            stream.read_buf(&mut buf).await
        })
        .await
        {
            Ok(Ok(n)) => n,
            Ok(Err(e)) => return Err(DistTokioError::Read(e)),
            Err(_elapsed) => {
                // Timeout: return empty (no data in this slice).
                return Ok(vec![]);
            }
        };

        if n == 0 {
            // EOF: peer closed.
            let events = self
                .state
                .signal_closed(NodeDownReason::ConnectionClosed, vec![]);
            return Ok(events);
        }

        // Feed bytes into the codec.
        let raw_events = self.state.feed_bytes(&buf[..n]);

        let mut out = Vec::with_capacity(raw_events.len());
        for event in raw_events {
            match event {
                DistEvent::BadFrame { source } => {
                    return Err(self.state.signal_bad_frame(source));
                }
                DistEvent::Tick => {
                    self.state.ticks_received += 1;
                    self.state.push_lifecycle(DistConnectionEvent::TickReceived);
                    // Ticks are not surfaced to the consumer.
                }
                other => {
                    if matches!(other, DistEvent::Closed { .. }) {
                        // The codec itself emitted Closed (shouldn't happen
                        // post-handshake, but handle defensively).
                        self.state.closed_signaled = true;
                    } else {
                        self.state.messages_received += 1;
                    }
                    out.push(other);
                }
            }
        }

        Ok(out)
    }
}
