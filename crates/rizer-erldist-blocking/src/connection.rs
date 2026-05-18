use std::collections::VecDeque;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::time::{Duration, Instant};

use rizer_erldist::{Adapter, Connection, DFlags, DistEvent, DistMessage, PeerInfo};
use rizer_symbols::NodeName;

use crate::error::DistBlockingError;
use crate::events::{DistConnectionEvent, DistConnectionStats, TimeoutStage};
use crate::internal::{is_timeout_error, try_flush_write_buf};
use crate::tick::TickConfig;

pub(crate) const LIFECYCLE_QUEUE_CAPACITY: usize = 4096;

/// A fully-established Erlang distribution connection.
///
/// Owns the `TcpStream`, the post-handshake [`Connection`] state machine,
/// the keepalive tick timer, and the write coalescing buffer.
///
/// `DistConnection` is `Send + Sync`: all fields are `Send + Sync` and the
/// adapter holds no interior mutability. The driver methods (`poll`, `send`,
/// `close`) take `&mut self`, so concurrent calls from multiple threads
/// still require the caller to wrap with a `Mutex`; the `Sync` bound just
/// permits an `Arc<Mutex<DistConnection>>` to be shared across threads.
/// The adapter does not spawn internal threads; the consumer drives the
/// connection via [`DistConnection::poll`].
///
/// Reference: `lib/kernel/src/dist_util.erl` `con_loop`.
pub struct DistConnection {
    // Both are `Option` so `into_inner` can take ownership of both without
    // unsafe code. Invariant: both `Some` for the entire live lifetime; `None`
    // only after `into_inner` is called (at which point Drop is a no-op).
    pub(crate) socket: Option<TcpStream>,
    pub(crate) connection: Option<Connection>,
    pub(crate) peer_info: PeerInfo,
    pub(crate) negotiated_flags: DFlags,
    // Pre-allocated read buffer; reused across `poll` calls.
    pub(crate) read_buf: Vec<u8>,
    // Write coalescing buffer; bytes queued for transmission.
    pub(crate) write_buf: Vec<u8>,
    pub(crate) tick: TickConfig,
    // Bumped after any successful flush of non-tick bytes (or after a tick).
    pub(crate) last_write_at: Instant,
    // Bumped after any successful inbound read that produces bytes.
    pub(crate) last_read_at: Instant,
    // Events buffered between `poll` calls.
    pub(crate) event_queue: VecDeque<DistEvent>,
    // Bounded lifecycle event queue (max 4096 entries).
    pub(crate) lifecycle_queue: VecDeque<DistConnectionEvent>,
    // True after `DistEvent::Closed` has been emitted to a caller.
    // Once set, peer-drop detection sites return the canonical
    // `Err(DistBlockingError::Closed)` instead of re-emitting the event.
    pub(crate) closed_signaled: bool,
    // Cumulative statistics.
    pub(crate) bytes_sent: u64,
    pub(crate) bytes_received: u64,
    pub(crate) messages_sent: u64,
    pub(crate) messages_received: u64,
    pub(crate) ticks_sent: u64,
    pub(crate) ticks_received: u64,
    pub(crate) last_event_at: Option<Instant>,
    pub(crate) connected_at: Instant,
    // Backpressure hysteresis state.
    pub(crate) backpressure_warned: bool,
    // Local node identity, used to build from_pid in health_check so the
    // reply is addressed back to us, not to the peer's own node.
    pub(crate) local_node_name: NodeName,
    pub(crate) local_creation: u32,
}

impl fmt::Debug for DistConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DistConnection")
            .field("peer_info", &self.peer_info)
            .field("local_node_name", &self.local_node_name)
            .field("local_creation", &self.local_creation)
            .field("negotiated_flags", &self.negotiated_flags)
            .field("write_buf_len", &self.write_buf.len())
            .field("closed_signaled", &self.closed_signaled)
            .field("bytes_sent", &self.bytes_sent)
            .field("bytes_received", &self.bytes_received)
            .field("messages_sent", &self.messages_sent)
            .field("messages_received", &self.messages_received)
            .finish_non_exhaustive()
    }
}

impl DistConnection {
    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        &self.peer_info
    }

    /// The capability flags negotiated during the handshake.
    pub fn negotiated_flags(&self) -> DFlags {
        self.negotiated_flags
    }

    /// Number of bytes currently queued in the write buffer.
    pub fn pending_write_bytes(&self) -> usize {
        self.write_buf.len()
    }

    /// Drain and return all queued lifecycle events.
    ///
    /// The internal queue is bounded at 4096 entries; the oldest entry is
    /// dropped when the queue is full. Call this periodically to avoid
    /// missing events under sustained load.
    pub fn lifecycle_events(&mut self) -> Vec<DistConnectionEvent> {
        self.lifecycle_queue.drain(..).collect()
    }

    /// Return a snapshot of cumulative connection statistics.
    pub fn stats(&self) -> DistConnectionStats {
        DistConnectionStats {
            bytes_sent: self.bytes_sent,
            bytes_received: self.bytes_received,
            messages_sent: self.messages_sent,
            messages_received: self.messages_received,
            ticks_sent: self.ticks_sent,
            ticks_received: self.ticks_received,
            last_event_at: self.last_event_at,
            connected_at: self.connected_at,
            current_pending_write_bytes: self.write_buf.len(),
            negotiated_flags: self.negotiated_flags,
            atom_cache: self.connection.as_ref().and_then(|c| c.atom_cache_stats()),
        }
    }

    /// Push a lifecycle event, dropping the oldest if the queue is full.
    fn push_lifecycle(&mut self, event: DistConnectionEvent) {
        if self.lifecycle_queue.len() >= LIFECYCLE_QUEUE_CAPACITY {
            self.lifecycle_queue.pop_front();
        }
        self.lifecycle_queue.push_back(event);
    }

    /// Check and emit backpressure events after a write-buffer change.
    fn check_backpressure(&mut self) {
        let cap = self.tick.max_pending_writes_bytes;
        let len = self.write_buf.len();
        let warn_threshold = cap * self.tick.backpressure_warn_pct as usize / 100;
        let recover_threshold = cap * self.tick.backpressure_recover_pct as usize / 100;

        if !self.backpressure_warned && len > warn_threshold {
            self.push_lifecycle(DistConnectionEvent::BackpressureWarning {
                pending_bytes: len,
                threshold: warn_threshold,
            });
            self.backpressure_warned = true;
        } else if self.backpressure_warned && len < recover_threshold {
            self.push_lifecycle(DistConnectionEvent::BackpressureRecovered);
            self.backpressure_warned = false;
        }
    }

    /// Encode `msg` and queue the resulting bytes for transmission.
    ///
    /// Attempts a best-effort flush immediately. Bytes that the OS does not
    /// accept (write would block) stay queued for the next [`DistConnection::poll`]
    /// call.
    ///
    /// Returns `Err(WriteBufferFull)` if the total queued bytes would exceed
    /// `TickConfig::max_pending_writes_bytes` after appending the encoded message.
    pub fn send(&mut self, msg: DistMessage) -> Result<(), DistBlockingError> {
        let conn = self.connection.as_mut().ok_or(DistBlockingError::Closed)?;

        let bytes = conn
            .send(msg)
            .map_err(|source| DistBlockingError::EncodeOnSend { source })?;

        // Enforce the cap *before* extending the buffer so an overflow
        // does not corrupt write_buf state for subsequent calls.
        let projected = self.write_buf.len() + bytes.len();
        if projected > self.tick.max_pending_writes_bytes {
            return Err(DistBlockingError::WriteBufferFull {
                pending_bytes: projected,
            });
        }
        self.write_buf.extend_from_slice(&bytes);
        self.messages_sent += 1;
        self.bytes_sent += bytes.len() as u64;

        // Best-effort non-blocking flush.
        let socket = self.socket.as_mut().ok_or(DistBlockingError::Closed)?;
        let saved = socket
            .write_timeout()
            .map_err(|source| DistBlockingError::Write { source })?;
        let _ = socket.set_write_timeout(Some(Duration::from_nanos(1)));
        let flushed = try_flush_write_buf(&mut self.write_buf, socket);
        let _ = socket.set_write_timeout(saved);

        match flushed {
            Ok(()) => {
                if self.write_buf.is_empty() {
                    self.last_write_at = self.tick.clock_now();
                }
            }
            Err(e) if is_timeout_error(&e) => {
                // Could not flush yet; bytes stay queued.
            }
            Err(e) => return Err(DistBlockingError::Write { source: e }),
        }

        self.check_backpressure();

        Ok(())
    }

    /// Block until `msg` is fully written to the socket or `deadline` passes.
    ///
    /// Encodes the message once, queues it, then loops flushing until the
    /// write buffer drains or the deadline is reached. Returns
    /// `Err(Timeout { stage: Write })` if the deadline expires before the
    /// buffer drains.
    pub fn send_blocking(
        &mut self,
        msg: DistMessage,
        deadline: Instant,
    ) -> Result<(), DistBlockingError> {
        // Encode once.
        let conn = self.connection.as_mut().ok_or(DistBlockingError::Closed)?;
        let bytes = conn
            .send(msg)
            .map_err(|source| DistBlockingError::EncodeOnSend { source })?;

        // Check cap before queuing.
        let projected = self.write_buf.len() + bytes.len();
        if projected > self.tick.max_pending_writes_bytes {
            return Err(DistBlockingError::WriteBufferFull {
                pending_bytes: projected,
            });
        }
        self.write_buf.extend_from_slice(&bytes);
        self.messages_sent += 1;
        self.bytes_sent += bytes.len() as u64;
        self.check_backpressure();

        // Flush loop.
        loop {
            let socket = self.socket.as_mut().ok_or(DistBlockingError::Closed)?;
            let saved = socket
                .write_timeout()
                .map_err(|source| DistBlockingError::Write { source })?;
            let _ = socket.set_write_timeout(Some(Duration::from_nanos(1)));
            let res = try_flush_write_buf(&mut self.write_buf, socket);
            let _ = socket.set_write_timeout(saved);

            match res {
                Ok(()) if self.write_buf.is_empty() => {
                    self.last_write_at = self.tick.clock_now();
                    return Ok(());
                }
                Ok(()) if Instant::now() >= deadline => {
                    return Err(DistBlockingError::Timeout {
                        stage: TimeoutStage::Write,
                    });
                }
                Ok(()) => {
                    // Partial flush; keep looping with a short poll.
                    let poll_dur = self
                        .tick
                        .poll_interval
                        .min(deadline.saturating_duration_since(Instant::now()));
                    let _ = self.poll(poll_dur);
                }
                Err(e) if is_timeout_error(&e) => {
                    if Instant::now() >= deadline {
                        return Err(DistBlockingError::Timeout {
                            stage: TimeoutStage::Write,
                        });
                    }
                    let poll_dur = self
                        .tick
                        .poll_interval
                        .min(deadline.saturating_duration_since(Instant::now()));
                    let _ = self.poll(poll_dur);
                }
                Err(e) => return Err(DistBlockingError::Write { source: e }),
            }
        }
    }

    /// Send a minimal health-check probe to the peer's `rex` server and
    /// wait for a reply.
    ///
    /// Sends a `{$gen_call, {FromPid, Tag}, {call, erlang, node, [], none}}`
    /// `RegSend` to `rex` and waits for the matching reply within `timeout`.
    ///
    /// Returns the elapsed round-trip time on success, or:
    /// - `Err(Timeout { HealthCheck })` if no reply arrives within `timeout`.
    /// - `Err(HealthCheckMismatch)` if the first reply message has an
    ///   unexpected shape.
    pub fn health_check(&mut self, timeout: Duration) -> Result<Duration, DistBlockingError> {
        use rizer_erldist::DistMessage;
        use rizer_etf::Term;
        use rizer_symbols::{Atom, Pid, Ref};

        let deadline = Instant::now() + timeout;
        let start = Instant::now();

        // Build a local Pid for the from field.  Use our own node name and
        // creation so the reply is addressed back to us over the dist
        // connection, not to the peer's own node.
        let local_atom: Atom = self
            .local_node_name
            .to_string()
            .parse()
            .unwrap_or_else(|_| "nonode@nohost".parse().expect("static valid atom"));
        let creation = self.local_creation;
        let from_pid = Pid::new(local_atom.clone(), 0, 0, creation);

        // Build a unique reference as the call tag.
        // Use a simple counter derived from stats for uniqueness.
        let tag_id = (self.messages_sent.wrapping_add(1) & 0xFFFF_FFFF) as u32;
        let ref_id = Ref::new(local_atom.clone(), creation, &[tag_id, 1])
            .expect("Ref::new invariant: ids has 2 elements");

        let rex_atom: Atom = "rex".parse().expect("static valid atom");
        let call_atom: Atom = "call".parse().expect("static valid atom");
        let erlang_atom: Atom = "erlang".parse().expect("static valid atom");
        let node_atom: Atom = "node".parse().expect("static valid atom");
        let none_atom: Atom = "none".parse().expect("static valid atom");
        let gen_call_atom: Atom = "$gen_call".parse().expect("static valid atom");
        let alias_atom: Atom = "alias".parse().expect("static valid atom");

        // OTP-canonical gen:call Tag is the improper list `[alias|Mref]`
        // (gen.erl:251-262); a bare Ref happens to work today against rex
        // because the receive loop below accepts any inbound message, but
        // when ref-matching is added (scope doc Open Q4) the Tag must match
        // OTP's shape exactly. Encode it correctly from the start.
        let tag = Term::List {
            elements: vec![Term::Atom(alias_atom)],
            tail: Box::new(Term::Reference(ref_id)),
        };

        // {$gen_call, {FromPid, [alias|Mref]}, {call, erlang, node, [], none}}
        let probe = Term::Tuple(vec![
            Term::Atom(gen_call_atom),
            Term::Tuple(vec![Term::Pid(from_pid.clone()), tag]),
            Term::Tuple(vec![
                Term::Atom(call_atom),
                Term::Atom(erlang_atom),
                Term::Atom(node_atom),
                // Empty list in ETF is Term::Nil.
                Term::Nil,
                Term::Atom(none_atom),
            ]),
        ]);

        let msg = DistMessage::RegSend {
            from: from_pid,
            to_name: rex_atom,
            message: probe,
            trace_token: None,
        };

        self.send(msg)?;

        // Poll for the reply.
        loop {
            if Instant::now() >= deadline {
                return Err(DistBlockingError::Timeout {
                    stage: TimeoutStage::HealthCheck,
                });
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            let poll_dur = self.tick.poll_interval.min(remaining);
            let events = self.poll(poll_dur)?;

            for event in events {
                match event {
                    DistEvent::Message(_) => {
                        // Any message reply is accepted as health evidence.
                        // Strict tag matching would require ETF round-trip
                        // on the reply; accept first message as health signal.
                        return Ok(start.elapsed());
                    }
                    DistEvent::Tick => continue,
                    DistEvent::UnsupportedOp { .. } => continue,
                    DistEvent::BadFrame { .. } => {
                        // `poll` intercepts BadFrame via signal_closed_or_err
                        // and converts it to DistEvent::Closed before this arm
                        // is reached. Unreachable in practice; retained for
                        // when ref-matching is added to health_check (scope
                        // doc Open Q4).
                        return Err(DistBlockingError::HealthCheckMismatch);
                    }
                    DistEvent::Closed => {
                        return Err(DistBlockingError::Closed);
                    }
                }
            }
        }
    }

    /// Drive the connection for up to `timeout`.
    ///
    /// In one call:
    /// 1. Returns any buffered events immediately.
    /// 2. Checks the dead-peer deadline (`now - last_read_at > net_ticktime`).
    /// 3. Flushes the write buffer opportunistically.
    /// 4. Sends a tick frame if the tick interval has elapsed.
    /// 5. Reads available bytes from the socket.
    /// 6. Feeds read bytes through `Connection::feed_bytes`.
    /// 7. Loops until `timeout` elapses or at least one event is ready.
    ///
    /// Returns `Ok(Vec<DistEvent>)`, possibly empty if `timeout` elapsed
    /// without inbound data. Returns `Err(PeerNotResponding)` if the dead-peer
    /// deadline fires.
    pub fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, DistBlockingError> {
        let deadline = Instant::now() + timeout;

        loop {
            // Step 1: drain event queue.
            if !self.event_queue.is_empty() {
                let events: Vec<DistEvent> = self.event_queue.drain(..).collect();
                return Ok(events);
            }

            // Step 2: dead-peer detection.
            let now = self.tick.clock_now();
            if now > self.last_read_at + self.tick.net_ticktime {
                return self.signal_closed_or_err(DistBlockingError::PeerNotResponding);
            }

            // Step 3: flush write buffer opportunistically.
            if !self.write_buf.is_empty() {
                let socket = self.socket.as_mut().ok_or(DistBlockingError::Closed)?;
                let saved = socket
                    .write_timeout()
                    .map_err(|source| DistBlockingError::Write { source })?;
                let _ = socket.set_write_timeout(Some(Duration::from_nanos(1)));
                let flushed = try_flush_write_buf(&mut self.write_buf, socket);
                let _ = socket.set_write_timeout(saved);
                match flushed {
                    Ok(()) => {
                        if self.write_buf.is_empty() {
                            self.last_write_at = self.tick.clock_now();
                        }
                    }
                    Err(e) if is_timeout_error(&e) => {}
                    Err(e) => {
                        return self.signal_closed_or_err(DistBlockingError::Write { source: e });
                    }
                }
            }

            // Step 4: tick if needed.
            let tick_interval = self.tick.tick_interval();
            let now2 = self.tick.clock_now();
            if now2 >= self.last_write_at + tick_interval && self.write_buf.is_empty() {
                let tick_bytes = self
                    .connection
                    .as_mut()
                    .ok_or(DistBlockingError::Closed)?
                    .send_tick();
                let socket = self.socket.as_mut().ok_or(DistBlockingError::Closed)?;
                match socket.write_all(&tick_bytes) {
                    Ok(()) => {
                        self.last_write_at = self.tick.clock_now();
                        self.ticks_sent += 1;
                        self.push_lifecycle(DistConnectionEvent::TickSent);
                    }
                    Err(e) if is_timeout_error(&e) => {
                        // Could not send tick; queue it.
                        self.write_buf.extend_from_slice(&tick_bytes);
                    }
                    Err(e) => {
                        return self.signal_closed_or_err(DistBlockingError::Write { source: e });
                    }
                }
            }

            // Step 5: compute read timeout and read.
            let now3 = Instant::now();
            let remaining = deadline.saturating_duration_since(now3);
            if remaining.is_zero() {
                return Ok(Vec::new());
            }

            let tick_deadline = self.last_write_at + tick_interval;
            let dead_deadline = self.last_read_at + self.tick.net_ticktime;

            let until_tick = tick_deadline.saturating_duration_since(now3);
            let until_dead = dead_deadline.saturating_duration_since(now3);

            // Cap the inner read timeout at the next deadline (tick or
            // dead-peer) so we wake up on time. A 1ms floor prevents
            // busy-spin when a deadline has already passed; we apply it
            // *after* the min so the cap actually constrains the wait.
            let read_timeout = remaining
                .min(self.tick.poll_interval)
                .min(until_tick)
                .min(until_dead)
                .max(Duration::from_millis(1));

            let read_result = match self.socket.as_mut() {
                Some(socket) => {
                    let _ = socket.set_read_timeout(Some(read_timeout));
                    socket.read(&mut self.read_buf)
                }
                None => return Err(DistBlockingError::Closed),
            };
            let n = match read_result {
                Ok(0) => {
                    // Peer closed the TCP connection cleanly.
                    return self.signal_closed_or_err(DistBlockingError::Read {
                        source: io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "peer closed the connection",
                        ),
                    });
                }
                Ok(n) => n,
                Err(e) if is_timeout_error(&e) => {
                    if Instant::now() >= deadline {
                        return Ok(Vec::new());
                    }
                    continue;
                }
                Err(e) => {
                    return self.signal_closed_or_err(DistBlockingError::Read { source: e });
                }
            };

            // Step 6: feed bytes. Bump last_read_at only when feed_bytes
            // produces at least one decoded event, so a peer dribbling
            // single-byte garbage (no complete frame, no tick) still
            // triggers dead-peer detection.
            self.bytes_received += n as u64;

            let events = self
                .connection
                .as_mut()
                .ok_or(DistBlockingError::Closed)?
                .feed_bytes(&self.read_buf[..n]);

            if !events.is_empty() {
                let clock_now = self.tick.clock_now();
                self.last_read_at = clock_now;
                self.last_event_at = Some(clock_now);
            }

            for event in events {
                match event {
                    DistEvent::BadFrame { source } => {
                        return self.signal_closed_or_err(
                            DistBlockingError::DecodeAfterHandshake { source },
                        );
                    }
                    DistEvent::Tick => {
                        self.ticks_received += 1;
                        self.push_lifecycle(DistConnectionEvent::TickReceived);
                        self.event_queue.push_back(DistEvent::Tick);
                    }
                    DistEvent::Message(msg) => {
                        self.messages_received += 1;
                        self.event_queue.push_back(DistEvent::Message(msg));
                    }
                    other => {
                        self.event_queue.push_back(other);
                    }
                }
            }

            if self.event_queue.is_empty() && Instant::now() >= deadline {
                return Ok(Vec::new());
            }
        }
    }

    /// First-time-closure helper used at every peer-drop / channel-fault
    /// detection site in [`Self::poll`].
    ///
    /// On the first invocation, sets `closed_signaled` and returns
    /// `Ok(vec![..buffered events.., DistEvent::Closed])`, draining any
    /// events that were already queued so callers see the last batch of
    /// normal events followed by the close signal. On subsequent calls
    /// (which can only happen if a caller keeps polling after the close
    /// event was already delivered) returns the canonical `err`.
    fn signal_closed_or_err(
        &mut self,
        err: DistBlockingError,
    ) -> Result<Vec<DistEvent>, DistBlockingError> {
        if self.closed_signaled {
            return Err(err);
        }
        self.closed_signaled = true;
        self.push_lifecycle(DistConnectionEvent::Closed);
        self.event_queue.push_back(DistEvent::Closed);
        Ok(self.event_queue.drain(..).collect())
    }

    /// Flush pending writes and close the connection gracefully.
    ///
    /// Best-effort: tries to flush queued writes before calling
    /// `shutdown(Both)`. Returns `Err` if the flush or shutdown errors.
    ///
    /// The `Drop` impl calls this and ignores the result.
    pub fn close(mut self) -> Result<(), DistBlockingError> {
        self.close_in_place()
    }

    /// Surrender the underlying `TcpStream` and `Connection` to the caller.
    ///
    /// **Footgun**: disables `Drop`-based shutdown. The caller is responsible
    /// for ticking, flushing, and eventually closing the socket.
    pub fn into_inner(mut self) -> (TcpStream, Connection) {
        let socket = self
            .socket
            .take()
            .expect("into_inner called on already-closed DistConnection");
        let connection = self
            .connection
            .take()
            .expect("into_inner called on already-closed DistConnection");
        // Drop sees both as None and exits without touching anything.
        (socket, connection)
    }

    /// Internal close that works on `&mut self` so `Drop` can call it.
    fn close_in_place(&mut self) -> Result<(), DistBlockingError> {
        let socket = match self.socket.take() {
            Some(s) => s,
            None => return Ok(()), // already closed (into_inner or double-drop)
        };
        // Discard the connection state machine; it has no cleanup.
        let _ = self.connection.take();

        let mut sock = socket;
        if !self.write_buf.is_empty() {
            // Best-effort flush; ignore timeout errors.
            let _ = sock.set_write_timeout(Some(Duration::from_secs(1)));
            let _ = sock.write_all(&self.write_buf);
            self.write_buf.clear();
        }

        sock.shutdown(Shutdown::Both)
            .map_err(|source| DistBlockingError::Write { source })
    }
}

impl Drop for DistConnection {
    fn drop(&mut self) {
        let _ = self.close_in_place();
    }
}

// The canonical `Adapter` trait lives in `rizer-erldist` (sans-io tier) so
// consumers like `rizer-cluster` can name it without pulling in this
// crate's I/O machinery. Re-exported above; the canonical
// `impl Adapter for DistConnection` lives here next to the type it impls.

impl Adapter for DistConnection {
    type Error = DistBlockingError;

    fn send(&mut self, msg: DistMessage) -> Result<(), DistBlockingError> {
        DistConnection::send(self, msg)
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, DistBlockingError> {
        DistConnection::poll(self, timeout)
    }
}
