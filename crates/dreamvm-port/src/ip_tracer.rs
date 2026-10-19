//! IP-tracer port driver: stream trace events to a remote `:dbg` client.
//!
//! ## What this is
//!
//! OTP's `dbg:trace_port(ip, {PortNo, QueueSize})` installs a port (not a
//! process) as a process's tracer. On every trace event the emulator hands the
//! built trace term to the port driver, which `term_to_binary`-serializes it
//! and writes a framed record to a TCP socket. A remote
//! `dbg:trace_client(ip, Host, PortNo)` connects to that socket, reads the
//! frames, `binary_to_term`s the payloads, and feeds the decoded trace terms to
//! a handler.
//!
//! This module is the DREAM side: the framing engine, the bounded
//! drop-coalescing queue, and the non-blocking socket writer that produces a
//! byte-stream a real OTP `dbg:trace_client(ip, ...)` decodes unchanged.
//!
//! ## The wire framing
//!
//! Every record on the socket is a 5-byte header optionally followed by an
//! external-format term payload (OTP `trace_ip_drv`):
//!
//! ```text
//! +----+------------------+-------------------------------+
//! | Op | Size (32-bit BE) | Payload (external term / none)|
//! +----+------------------+-------------------------------+
//!  1 B   4 B network order   Size bytes (absent when Op == OP_DROP)
//! ```
//!
//! - `Op` is one byte: [`OP_BINARY`] (`0`) for a trace term, [`OP_DROP`] (`1`)
//!   for a dropped-message indicator.
//! - `Size` is a 32-bit big-endian integer (`put_be32`). For `OP_BINARY` it is
//!   the payload byte length; for `OP_DROP` it is the count of consecutive
//!   dropped messages and there is no payload.
//! - The payload (when present) is a full external-format term including the
//!   `0x83` version magic (`term_to_binary(TraceTerm)`). The client decodes it
//!   with `binary_to_term/1`, which requires the version byte.
//!
//! The client decoder reads exactly 5 header bytes, matches `<<Op, Size:32>>`
//! (Erlang bit-syntax big-endian), then for `Op == 0` reads `Size` further
//! bytes and `binary_to_term`s them; for `Op == 1` it yields `{drop, Size}`
//! and reads nothing further.
//!
//! ## Drop coalescing
//!
//! `QueueSize` (from `trace_port(ip, {PortNo, QueueSize})`) bounds the number
//! of queued records. When the queue saturates the driver does not enqueue a
//! new binary; it instead records a drop. If the trailing queued record is
//! already an unsent `OP_DROP` frame it increments that frame's big-endian
//! count in place; otherwise it installs a fresh `OP_DROP` frame with count 1.
//! A partly written header is immutable because bytes already accepted by the
//! socket cannot be changed (`enque_message`). The count is therefore the
//! number of consecutive messages dropped since the last delivered frame, not
//! a lifetime total.
//!
//! ## Trace-term envelope
//!
//! The port adds no envelope of its own: it serializes exactly the trace term
//! the emulator built: `{trace, Pid, What, ...}` (or `{trace_ts, ...,
//! Timestamp}` when a timestamp flag is set). The shapes are the same ones the
//! process-tracer path already delivers.

use std::collections::VecDeque;
use std::io::Write;
use std::net::{TcpListener, TcpStream};

use std::sync::Arc;

use std::sync::atomic::AtomicUsize;

// ---------------------------------------------------------------------------
// Wire constants + primitives
// ---------------------------------------------------------------------------

/// Frame opcode: a trace term in external format follows the header.
///
/// OTP: `OP_BINARY` (`#define OP_BINARY 0`).
pub const OP_BINARY: u8 = 0;

/// Frame opcode: a dropped-message indicator. `Size` carries the dropped count
/// and there is no payload.
///
/// OTP: `OP_DROP` (`#define OP_DROP 1`).
pub const OP_DROP: u8 = 1;

/// Encode a 32-bit value big-endian (network byte order) into 4 bytes.
///
/// OTP: `put_be32`.
#[inline]
fn put_be32(n: u32) -> [u8; 4] {
    n.to_be_bytes()
}

/// Build a complete `OP_BINARY` frame for an already-serialized external term:
/// the 5-byte header (`OP_BINARY` + BE32 payload length) followed by the
/// payload bytes.
///
/// `payload` must be a full `term_to_binary` encoding (it starts with the
/// `0x83` version magic). The remote `dbg:trace_client` reads the 5-byte
/// header, then `Size` payload bytes, then `binary_to_term`s them.
///
/// OTP: `trywrite` / `make_buffer`.
pub fn frame_binary(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(OP_BINARY);
    out.extend_from_slice(&put_be32(payload.len() as u32));
    out.extend_from_slice(payload);
    out
}

/// Build a standalone `OP_DROP` frame: the 5-byte header (`OP_DROP` + BE32
/// dropped count) with no payload.
///
/// OTP: `make_buffer(0, OP_DROP, count)`.
pub fn frame_drop(count: u32) -> [u8; 5] {
    let mut out = [0u8; 5];
    out[0] = OP_DROP;
    out[1..5].copy_from_slice(&put_be32(count));
    out
}

// ---------------------------------------------------------------------------
// Queued frame
// ---------------------------------------------------------------------------

/// One record sitting in the IP-tracer's send queue: either a binary trace
/// frame or a drop indicator. Kept structured so the drop path can increment a
/// trailing drop count in place, mirroring OTP's `enque_message`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum QueuedFrame {
    /// A trace term held in the message's framed wire buffer.
    Binary,
    /// A dropped-message indicator carrying the consecutive dropped count.
    Drop(u32),
}

/// Wire bytes for a queued trace message, either heap-allocated for arbitrary
/// binary payloads or inline for fixed 5-byte drop notifications.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TraceWire {
    Heap(Vec<u8>),
    Inline([u8; 5]),
}

impl TraceWire {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Heap(bytes) => bytes.as_slice(),
            Self::Inline(bytes) => bytes.as_slice(),
        }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        match self {
            Self::Heap(bytes) => bytes.as_mut_slice(),
            Self::Inline(bytes) => bytes.as_mut_slice(),
        }
    }
}

impl std::ops::Deref for TraceWire {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl std::ops::DerefMut for TraceWire {
    fn deref_mut(&mut self) -> &mut [u8] {
        self.as_mut_slice()
    }
}

impl PartialEq<[u8]> for TraceWire {
    fn eq(&self, other: &[u8]) -> bool {
        self.as_slice() == other
    }
}

impl PartialEq<[u8; 5]> for TraceWire {
    fn eq(&self, other: &[u8; 5]) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl PartialEq<Vec<u8>> for TraceWire {
    fn eq(&self, other: &Vec<u8>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

/// A framed queue record and the next byte to write.
///
/// OTP carries the same cursor as `TraceIpMessage::written` and resumes at
/// `bin + written` after a non-blocking short write.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TraceIpMessage {
    frame: QueuedFrame,
    wire: TraceWire,
    written: usize,
}

impl TraceIpMessage {
    fn try_binary(mut payload: Vec<u8>) -> Result<Self, Vec<u8>> {
        let payload_len = payload.len();
        if payload_len > u32::MAX as usize || payload.try_reserve_exact(5).is_err() {
            return Err(payload);
        }
        payload.resize(payload_len + 5, 0);
        payload.copy_within(..payload_len, 5);
        payload[0] = OP_BINARY;
        payload[1..5].copy_from_slice(&put_be32(payload_len as u32));
        Ok(Self {
            frame: QueuedFrame::Binary,
            wire: TraceWire::Heap(payload),
            written: 0,
        })
    }

    fn into_unframed_payload(self) -> Vec<u8> {
        debug_assert!(matches!(self.frame, QueuedFrame::Binary));
        debug_assert_eq!(self.written, 0);
        let TraceWire::Heap(mut wire) = self.wire else {
            unreachable!();
        };
        let len = wire.len() - 5;
        wire.copy_within(5.., 0);
        wire.truncate(len);
        wire
    }

    fn try_drop() -> Option<Self> {
        Some(Self {
            frame: QueuedFrame::Drop(1),
            wire: TraceWire::Inline(frame_drop(1)),
            written: 0,
        })
    }

    fn remaining(&self) -> &[u8] {
        &self.wire[self.written..]
    }

    fn advance(&mut self, bytes: usize) {
        debug_assert!(bytes <= self.remaining().len());
        self.written += bytes;
    }

    fn is_complete(&self) -> bool {
        self.written == self.wire.len()
    }

    fn rewind(&mut self) {
        self.written = 0;
    }

    fn increment_unwritten_drop(&mut self) -> bool {
        if self.written != 0 {
            return false;
        }
        let QueuedFrame::Drop(count) = &mut self.frame else {
            return false;
        };
        *count = count.saturating_add(1);
        self.wire[1..5].copy_from_slice(&put_be32(*count));
        true
    }
}

#[derive(Debug)]
struct QueueFlushError {
    completed: usize,
    error: std::io::Error,
}

/// Write queued frames until the writer blocks, the queue drains, or a hard
/// error occurs. A short write advances the front message's cursor before the
/// next `write`, so a later call cannot replay the accepted prefix.
fn flush_queue<W: Write>(
    queue: &mut VecDeque<TraceIpMessage>,
    writer: &mut W,
) -> Result<usize, QueueFlushError> {
    let mut completed = 0;
    while let Some(message) = queue.front_mut() {
        match writer.write(message.remaining()) {
            Ok(0) => {
                return Err(QueueFlushError {
                    completed,
                    error: std::io::Error::new(
                        std::io::ErrorKind::WriteZero,
                        "IP trace client accepted no bytes",
                    ),
                });
            }
            Ok(bytes) => {
                message.advance(bytes);
                if message.is_complete() {
                    queue.pop_front();
                    completed += 1;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(error) => return Err(QueueFlushError { completed, error }),
        }
    }
    Ok(completed)
}

fn rewind_queue(queue: &mut VecDeque<TraceIpMessage>) {
    for message in queue {
        message.rewind();
    }
}

// ---------------------------------------------------------------------------
// IpTracerPort
// ---------------------------------------------------------------------------

/// An IP-tracer port: the framing engine, bounded drop-coalescing queue, and
/// non-blocking socket writer behind `dbg:trace_port(ip, ...)`.
///
/// ## Lifecycle
///
/// 1. The port is created over a bound TCP listener ([`Self::listen`], the
///    `dbg:trace_port(ip, {PortNo, QueueSize})` path) or, in tests, directly
///    over an already-connected socket ([`Self::new`]). In a live node the
///    listener accepts the socket from the remote `dbg:trace_client(ip, Host,
///    PortNo)` connect on the first [`Self::flush`] that finds a pending
///    connection.
/// 2. The destination owner serializes each admitted trace event as ETF. The
///    prepared payload is enqueued as an `OP_BINARY` frame, or, if the queue
///    is full, coalesced into a drop count. Events
///    enqueue even before a client connects (OTP's `FILL_ALWAYS`).
/// 3. [`Self::flush`] first accepts a pending client (transitioning out of the
///    listen state), then drains the queue to the socket with non-blocking
///    writes, matching OTP's non-blocking driver semantics (a slow or absent
///    reader cannot block the VM; excess events become drops).
///
/// ## Back-pressure model
///
/// `queue_limit` is the `QueueSize` from `trace_port(ip, {PortNo, QueueSize})`.
/// When the queue holds `queue_limit` records, further trace publications do not
/// enqueue a binary; they bump a trailing `OP_DROP` frame's count (installing
/// one if the tail is a binary). This is OTP's `enque_message` policy.
pub struct IpTracerPort {
    /// Listener kept for the port's lifetime. OTP returns to it when a trace
    /// client disconnects so a replacement client can attach. Direct-connected
    /// test ports do not have one.
    listener: Option<TcpListener>,
    /// Current trace client, if one is attached. The stream is non-blocking so
    /// a stalled reader cannot block the scheduler thread.
    client: Option<TcpStream>,
    /// Pending frames awaiting a socket write.
    queue: VecDeque<TraceIpMessage>,
    /// Maximum number of queued records (`QueueSize`). Zero means "unbounded"
    /// is NOT permitted -- OTP requires a positive queue size; the BIF surface
    /// validates this before construction.
    queue_limit: usize,
    fill_always: bool,

    pub(crate) profile_active_workers: Arc<AtomicUsize>,
}

/// Source-free selected IP trace held before its queue mutation.
#[must_use = "an admitted encoded trace must commit or retire"]
pub(crate) struct PreparedEncodedIpTrace {
    binary: TraceIpMessage,
    drop_frame: TraceIpMessage,
}

impl PreparedEncodedIpTrace {
    pub(crate) fn complete_trace_suffix(&mut self, original_len: usize, suffix: &[u8]) -> bool {
        let TraceWire::Heap(wire) = &mut self.binary.wire else {
            unreachable!();
        };
        let prefix = wire.len() - original_len;
        let length = prefix
            .checked_add(suffix.len())
            .expect("admitted trace length")
            - 5;
        let Ok(length) = u32::try_from(length) else {
            return false;
        };
        assert_eq!(
            self.binary.written, 0,
            "the original trace has not been published"
        );
        assert!(
            prefix + suffix.len() <= wire.capacity(),
            "clock capacity precedes the effect"
        );
        wire.truncate(prefix);
        wire.extend_from_slice(suffix);
        wire[1..5].copy_from_slice(&put_be32(length));
        true
    }

    /// Recover the exact versioned payload before any queue publication.
    pub(crate) fn into_payload(self) -> Vec<u8> {
        self.binary.into_unframed_payload()
    }

    /// Publish one complete frame or one coalesced drop without allocation.
    pub(crate) fn commit(self, tracer: &mut IpTracerPort) -> bool {
        let Self { binary, drop_frame } = self;
        if tracer.client.is_none() && !tracer.fill_always {
            return false;
        }
        if tracer.queue.len() >= tracer.queue_limit {
            if !tracer
                .queue
                .back_mut()
                .is_some_and(TraceIpMessage::increment_unwritten_drop)
            {
                tracer.queue.push_back(drop_frame);
            }
            return false;
        }
        tracer.queue.push_back(binary);
        true
    }
}

impl IpTracerPort {
    /// Build an IP-tracer port over an already-connected socket.
    ///
    /// `queue_limit` is the `QueueSize` argument from `trace_port(ip, {PortNo,
    /// QueueSize})`. The socket is switched to non-blocking so a stalled remote
    /// reader cannot block the VM; backed-up events are dropped (and signalled
    /// via `OP_DROP` frames) instead.
    ///
    /// # Errors
    ///
    /// Returns `std::io::Error` if the socket cannot be switched to
    /// non-blocking mode.
    pub fn new(sock: TcpStream, queue_limit: usize) -> std::io::Result<Self> {
        sock.set_nonblocking(true)?;
        Ok(Self {
            listener: None,
            client: Some(sock),
            queue: VecDeque::new(),
            queue_limit: queue_limit.max(1),
            fill_always: true,

            profile_active_workers: Arc::new(AtomicUsize::new(0)),
        })
    }

    /// Build an IP-tracer port over a bound, listening TCP socket: the
    /// live-node `dbg:trace_port(ip, {PortNo, QueueSize})` path.
    ///
    /// `listener` is already bound to `PortNo` (0 = ephemeral) and put in
    /// listening mode by the caller; this constructor switches it to
    /// non-blocking so the lazy accept in [`Self::flush`] never blocks the
    /// scheduler thread. Trace events enqueue immediately (OTP's `FILL_ALWAYS`)
    /// and stream once the remote `dbg:trace_client` connects.
    ///
    /// OTP: `trace_ip_drv` `start` binds and listens.
    ///
    /// # Errors
    ///
    /// Returns `std::io::Error` if the listener cannot be switched to
    /// non-blocking mode.
    pub fn listen(listener: TcpListener, queue_limit: usize) -> std::io::Result<Self> {
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener: Some(listener),
            client: None,
            queue: VecDeque::new(),
            queue_limit: queue_limit.max(1),
            fill_always: true,

            profile_active_workers: Arc::new(AtomicUsize::new(0)),
        })
    }

    /// Build the selected IP listener with OTP's `FLAG_FILL_ALWAYS` value.
    pub(crate) fn listen_selected(
        listener: TcpListener,
        queue_limit: usize,
        fill_always: bool,
    ) -> std::io::Result<Self> {
        let mut tracer = Self::listen(listener, queue_limit)?;
        tracer.fill_always = fill_always;
        Ok(tracer)
    }

    /// Reserve a complete source-free ETF frame and possible drop notice.
    ///
    /// Failure returns the original encoded bytes unchanged for retry.
    pub(crate) fn prepare_encoded(
        &mut self,
        payload: Vec<u8>,
    ) -> Result<PreparedEncodedIpTrace, Vec<u8>> {
        if payload.first() != Some(&131) {
            return Err(payload);
        }
        self.prepare_output(payload)
    }

    /// Prepare arbitrary direct `port_command` bytes for the same driver
    /// callback. Only trace fanout imposes the external-term version byte.
    pub(crate) fn prepare_output(
        &mut self,
        payload: Vec<u8>,
    ) -> Result<PreparedEncodedIpTrace, Vec<u8>> {
        if self.queue.try_reserve(1).is_err() {
            return Err(payload);
        }
        let Some(drop_frame) = TraceIpMessage::try_drop() else {
            return Err(payload);
        };
        let binary = TraceIpMessage::try_binary(payload)?;
        Ok(PreparedEncodedIpTrace { binary, drop_frame })
    }

    /// Reserve all queue slots needed by one frozen trace fanout.
    pub(crate) fn reserve_encoded_batch(&mut self, count: usize) -> Result<(), ()> {
        self.queue.try_reserve(count).map_err(|_| ())
    }

    #[cfg(test)]
    pub(crate) fn queued_record_count(&self) -> usize {
        self.queue.len()
    }

    /// The TCP port the listener (or connected socket's local end) is bound to.
    ///
    /// For the ephemeral (`PortNo == 0`) case this is the OS-assigned port the
    /// remote `dbg:trace_client(ip, Host, PortNo)` must connect to.
    ///
    /// # Errors
    ///
    /// Returns `std::io::Error` if neither a listener nor a client is bound, or
    /// the socket address cannot be read.
    pub fn local_port(&self) -> std::io::Result<u16> {
        let addr = if let Some(listener) = &self.listener {
            listener.local_addr()?
        } else if let Some(client) = &self.client {
            client.local_addr()?
        } else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "IP trace port has neither a listener nor a client",
            ));
        };
        Ok(addr.port())
    }

    /// Number of records currently queued (test/introspection aid).
    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    /// Bytes currently waiting in the driver's output queue.
    pub fn queued_bytes(&self) -> usize {
        self.queue
            .iter()
            .map(|message| message.remaining().len())
            .sum()
    }

    /// Accept a pending `dbg:trace_client` connection when no client is attached.
    ///
    /// Non-blocking: a `WouldBlock` (no client yet) leaves the port listening
    /// and is not an error. OTP: the listen socket's readiness triggers
    /// `my_accept` and clears `FLAG_LISTEN_PORT` (`trace_ip_drv.c:419-432`).
    fn try_accept(&mut self) -> std::io::Result<()> {
        if self.client.is_none()
            && let Some(listener) = &self.listener
        {
            match listener.accept() {
                Ok((sock, _peer)) => {
                    if sock.set_nonblocking(true).is_ok() {
                        self.client = Some(sock);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    // No client connected yet; stay in listen mode.
                }
                // OTP's `my_accept` failure leaves the driver listening and
                // retries on the next readiness event.
                Err(_) => {}
            }
        }
        Ok(())
    }

    /// Drain the queue to the socket with non-blocking writes.
    ///
    /// First accepts a pending `dbg:trace_client` connection (the lazy accept,
    /// mirroring OTP's listen-socket readiness handler). While no client is
    /// connected the queued frames are retained (OTP's `FILL_ALWAYS`) and
    /// nothing is written.
    ///
    /// Returns the number of records written. A `WouldBlock` (the remote reader
    /// is not keeping up) stops the drain and leaves the remaining records
    /// queued. A hard client error drops that client and returns the live port
    /// to its listener, matching `trace_ip_drv`'s `close_client`; a
    /// direct-connected test port without a listener surfaces the error.
    ///
    /// OTP: `trywrite` and the queued-write drain.
    ///
    /// # Errors
    ///
    /// For a listener-backed port, client errors drop the client and return
    /// `Ok(completed_so_far)`. For a direct-connected port (no listener), the
    /// underlying I/O error is returned.
    pub fn flush(&mut self) -> std::io::Result<usize> {
        self.try_accept()?;
        let Some(sock) = &mut self.client else {
            // Still listening, no client yet: hold the queued frames.
            return Ok(0);
        };
        match flush_queue(&mut self.queue, sock) {
            Ok(written) => Ok(written),
            Err(failure) => {
                self.close_client();
                if self.listener.is_some() {
                    Ok(failure.completed)
                } else {
                    Err(failure.error)
                }
            }
        }
    }

    /// Drop the current client while retaining the listener and queued frames.
    ///
    /// OTP: `trace_ip_drv.c::close_client` switches the driver back to
    /// `FLAG_LISTEN_PORT`; it does not terminate the Erlang port.
    fn close_client(&mut self) {
        self.client = None;
        // A replacement client starts a new byte stream and did not receive a
        // prior client's prefix. Retain FILL_ALWAYS frames, but restart each
        // one at its framing boundary.
        rewind_queue(&mut self.queue);
    }
}

#[cfg(test)]
mod selected_tests {
    use super::*;

    fn loopback_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("loopback listener");
        let client = TcpStream::connect(listener.local_addr().expect("listener address"))
            .expect("loopback client");
        let (server, _) = listener.accept().expect("loopback accept");
        (server, client)
    }

    #[test]
    fn selected_encoded_trace_preserves_refusal_and_drop_count() {
        let (socket, _peer) = loopback_pair();
        let mut tracer = IpTracerPort::new(socket, 1).expect("selected tracer");
        let encoded = vec![131, 97, 7];

        drop(
            tracer
                .prepare_encoded(encoded.clone())
                .expect("reserve frame"),
        );
        assert_eq!(
            tracer.queued(),
            0,
            "abandoned preparation publishes nothing"
        );

        assert!(
            tracer
                .prepare_encoded(encoded.clone())
                .unwrap()
                .commit(&mut tracer)
        );
        assert!(
            !tracer
                .prepare_encoded(encoded.clone())
                .unwrap()
                .commit(&mut tracer)
        );
        assert!(!tracer.prepare_encoded(encoded).unwrap().commit(&mut tracer));
        assert_eq!(tracer.queued(), 2);
        assert_eq!(tracer.queue[0].wire, frame_binary(&[131, 97, 7]));
        assert_eq!(tracer.queue[1].wire, frame_drop(2));
    }
}
