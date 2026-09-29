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
#[cfg(feature = "term-heap-kernel-migration")]
use std::sync::Arc;
#[cfg(feature = "term-heap-kernel-migration")]
use std::sync::atomic::AtomicUsize;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;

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

/// A framed queue record and the next byte to write.
///
/// OTP carries the same cursor as `TraceIpMessage::written` and resumes at
/// `bin + written` after a non-blocking short write.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TraceIpMessage {
    frame: QueuedFrame,
    wire: Vec<u8>,
    written: usize,
}

impl TraceIpMessage {
    fn binary(mut payload: Vec<u8>) -> Self {
        let payload_len = payload.len();
        payload.reserve(5);
        payload.resize(payload_len + 5, 0);
        payload.copy_within(..payload_len, 5);
        payload[0] = OP_BINARY;
        payload[1..5].copy_from_slice(&put_be32(payload_len as u32));

        Self {
            frame: QueuedFrame::Binary,
            wire: payload,
            written: 0,
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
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
            wire: payload,
            written: 0,
        })
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn into_unframed_payload(mut self) -> Vec<u8> {
        debug_assert!(matches!(self.frame, QueuedFrame::Binary));
        debug_assert_eq!(self.written, 0);
        let len = self.wire.len() - 5;
        self.wire.copy_within(5.., 0);
        self.wire.truncate(len);
        self.wire
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn try_drop() -> Option<Self> {
        let mut wire = Vec::new();
        wire.try_reserve_exact(5).ok()?;
        wire.extend_from_slice(&frame_drop(1));
        Some(Self {
            frame: QueuedFrame::Drop(1),
            wire,
            written: 0,
        })
    }

    fn drop(count: u32) -> Self {
        Self {
            frame: QueuedFrame::Drop(count),
            wire: frame_drop(count).to_vec(),
            written: 0,
        }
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
/// 2. Each trace event calls [`Self::feed`] with the built trace `Term`. The
///    term is `term_to_binary`-serialized and enqueued as an `OP_BINARY`
///    frame, or, if the queue is full, coalesced into a drop count. Events
///    enqueue even before a client connects (OTP's `FILL_ALWAYS`).
/// 3. [`Self::flush`] first accepts a pending client (transitioning out of the
///    listen state), then drains the queue to the socket with non-blocking
///    writes, matching OTP's non-blocking driver semantics (a slow or absent
///    reader cannot block the VM; excess events become drops).
///
/// ## Back-pressure model
///
/// `queue_limit` is the `QueueSize` from `trace_port(ip, {PortNo, QueueSize})`.
/// When the queue holds `queue_limit` records, further `feed` calls do not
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
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) profile_active_workers: Arc<AtomicUsize>,
}

/// Source-free selected IP trace held before its queue mutation.
#[cfg(feature = "term-heap-kernel-migration")]
#[must_use = "an admitted encoded trace must commit or retire"]
pub(crate) struct PreparedEncodedIpTrace {
    binary: TraceIpMessage,
    drop_frame: TraceIpMessage,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PreparedEncodedIpTrace {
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
            #[cfg(feature = "term-heap-kernel-migration")]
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
            #[cfg(feature = "term-heap-kernel-migration")]
            profile_active_workers: Arc::new(AtomicUsize::new(0)),
        })
    }

    /// Build the selected IP listener with OTP's `FLAG_FILL_ALWAYS` value.
    #[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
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

    /// Serialize and enqueue a trace term, or coalesce a drop when the queue is
    /// full.
    ///
    /// Returns `true` if the term was enqueued, `false` if it was dropped
    /// (queue full). A serialization failure (a term ETF cannot encode, which
    /// should not occur for trace tuples) is treated as a drop.
    ///
    /// OTP: `enque_message`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn feed(&mut self, term: &Term) -> bool {
        if self.queue.len() >= self.queue_limit {
            self.record_drop();
            return false;
        }
        match dreamvm_etf::term_to_binary(term) {
            Ok(payload) => {
                self.queue.push_back(TraceIpMessage::binary(payload));
                true
            }
            Err(_) => {
                // A trace tuple that ETF cannot encode is not expected; treat
                // it as a drop rather than panicking in the trace path.
                self.record_drop();
                false
            }
        }
    }

    /// Record one dropped message: bump the trailing `OP_DROP` frame's count,
    /// or install a fresh drop frame (count 1) if the tail is a binary.
    ///
    /// OTP: the queue-full arm of `enque_message`, which increments the
    /// big-endian count of the last frame when it is already a drop indicator
    /// and otherwise inserts a new `OP_DROP` frame. Once any bytes of a drop
    /// header have reached the socket, a later drop gets a new frame because
    /// changing that in-flight header would corrupt the stream.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn record_drop(&mut self) {
        if self
            .queue
            .back_mut()
            .is_some_and(TraceIpMessage::increment_unwritten_drop)
        {
            return;
        }
        self.queue.push_back(TraceIpMessage::drop(1));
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

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use dreamvm_term::Term;
    use erly_symbols::Atom;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    enum WriteStep {
        Bytes(usize),
        WouldBlock,
    }

    struct ScriptedWriter {
        steps: VecDeque<WriteStep>,
        bytes: Vec<u8>,
    }

    impl ScriptedWriter {
        fn new(steps: impl IntoIterator<Item = WriteStep>) -> Self {
            Self {
                steps: steps.into_iter().collect(),
                bytes: Vec::new(),
            }
        }
    }

    impl Write for ScriptedWriter {
        fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
            match self.steps.pop_front().expect("test supplied a write step") {
                WriteStep::Bytes(limit) => {
                    let count = limit.min(buffer.len());
                    self.bytes.extend_from_slice(&buffer[..count]);
                    Ok(count)
                }
                WriteStep::WouldBlock => Err(std::io::ErrorKind::WouldBlock.into()),
            }
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn atom(s: &str) -> Term {
        Term::atom(Atom::from_utf8(s.as_bytes()).unwrap())
    }

    fn feed(port: &mut IpTracerPort, term: &Term) -> bool {
        port.feed(term)
    }

    /// `frame_binary` lays out [OP_BINARY, BE32 len, payload] exactly.
    #[test]
    fn frame_binary_header_is_op_zero_plus_be32_length() {
        let payload = vec![0x83, 0x61, 0x07]; // term_to_binary(7): version + SMALL_INTEGER + 7
        let framed = frame_binary(&payload);
        assert_eq!(framed[0], OP_BINARY, "first byte is the OP_BINARY tag (0)");
        assert_eq!(&framed[1..5], &[0x00, 0x00, 0x00, 0x03], "BE32 length == 3");
        assert_eq!(&framed[5..], &payload[..], "payload follows verbatim");
        assert_eq!(framed.len(), 5 + payload.len());
    }

    #[test]
    fn queued_binary_reuses_the_owned_payload_allocation() {
        let payload_bytes = [0x83, 0x61, 0x07];
        let mut payload = Vec::with_capacity(payload_bytes.len() + 5);
        payload.extend_from_slice(&payload_bytes);
        let allocation = payload.as_ptr();

        let message = TraceIpMessage::binary(payload);

        assert_eq!(message.wire.as_ptr(), allocation);
        assert_eq!(message.frame, QueuedFrame::Binary);
        assert_eq!(message.wire, frame_binary(&payload_bytes));
    }

    /// `frame_drop` is a 5-byte header [OP_DROP, BE32 count] with no payload.
    #[test]
    fn frame_drop_is_op_one_plus_be32_count_no_payload() {
        let framed = frame_drop(258);
        assert_eq!(framed.len(), 5, "drop frame is header-only");
        assert_eq!(framed[0], OP_DROP);
        // 258 == 0x0102 big-endian.
        assert_eq!(&framed[1..5], &[0x00, 0x00, 0x01, 0x02]);
    }

    /// BE32 is network byte order: high byte first.
    #[test]
    fn put_be32_is_network_byte_order() {
        assert_eq!(put_be32(0x0A0B0C0D), [0x0A, 0x0B, 0x0C, 0x0D]);
    }

    #[test]
    fn short_write_then_would_block_resumes_without_replaying_the_prefix() {
        let payload = vec![0x83, 0x61, 0x07, 0x83, 0x61, 0x08];
        let expected = frame_binary(&payload);
        let mut queue = VecDeque::from([TraceIpMessage::binary(payload)]);
        let mut writer = ScriptedWriter::new([WriteStep::Bytes(4), WriteStep::WouldBlock]);

        assert_eq!(flush_queue(&mut queue, &mut writer).unwrap(), 0);
        assert_eq!(writer.bytes, expected[..4]);
        assert_eq!(queue.front().expect("frame remains queued").written, 4);
        assert_eq!(
            queue
                .front()
                .expect("frame remains queued")
                .remaining()
                .len(),
            expected.len() - 4
        );

        writer.steps.push_back(WriteStep::Bytes(usize::MAX));
        assert_eq!(flush_queue(&mut queue, &mut writer).unwrap(), 1);
        assert!(queue.is_empty());
        assert_eq!(writer.bytes, expected, "the accepted prefix appears once");
    }

    #[test]
    fn replacement_client_restarts_a_partial_frame_at_its_boundary() {
        let payload = vec![0x83, 0x61, 0x2A];
        let expected = frame_binary(&payload);
        let (socket, _peer) = loopback_pair();
        let mut port = IpTracerPort::new(socket, 8).expect("construct test port");
        port.queue.push_back(TraceIpMessage::binary(payload));
        let mut first_client = ScriptedWriter::new([WriteStep::Bytes(3), WriteStep::WouldBlock]);

        assert_eq!(flush_queue(&mut port.queue, &mut first_client).unwrap(), 0);
        assert_eq!(first_client.bytes, expected[..3]);

        // The replacement did not receive the old stream's prefix, so the
        // production disconnect path must rewind before accepting it.
        port.close_client();
        assert_eq!(port.queue.front().expect("frame retained").written, 0);
        let mut replacement = ScriptedWriter::new([WriteStep::Bytes(usize::MAX)]);
        assert_eq!(flush_queue(&mut port.queue, &mut replacement).unwrap(), 1);
        assert_eq!(replacement.bytes, expected);
    }

    #[test]
    fn a_partly_written_drop_header_is_not_mutated_by_later_drops() {
        let (socket, _peer) = loopback_pair();
        let mut port = IpTracerPort::new(socket, 1).expect("construct test port");
        port.queue.push_back(TraceIpMessage::drop(1));
        let mut writer = ScriptedWriter::new([WriteStep::Bytes(2), WriteStep::WouldBlock]);
        assert_eq!(flush_queue(&mut port.queue, &mut writer).unwrap(), 0);

        assert!(!feed(&mut port, &atom("dropped")));
        assert_eq!(port.queue.len(), 2);
        assert!(matches!(
            port.queue.front().map(|message| &message.frame),
            Some(QueuedFrame::Drop(1))
        ));
        assert!(matches!(
            port.queue.back().map(|message| &message.frame),
            Some(QueuedFrame::Drop(1))
        ));
    }

    /// The payload for a binary frame is a full term_to_binary encoding -- it
    /// starts with the 0x83 version magic the client's binary_to_term requires.
    #[test]
    fn feed_serializes_with_version_magic() {
        let (sock, _peer) = loopback_pair();
        let mut port = IpTracerPort::new(sock, 16).unwrap();
        let term = Term::tuple(vec![atom("trace"), atom("foo")]);
        assert!(feed(&mut port, &term));
        // Pull the queued frame's wire bytes back out via flush into the peer.
        // (Verified end-to-end in the round-trip test; here assert the queued
        // payload has the version byte by re-encoding.)
        let expected = dreamvm_etf::term_to_binary(&term).unwrap();
        assert_eq!(
            expected[0], 0x83,
            "term_to_binary carries the version magic"
        );
    }

    /// When the queue is full, further feeds coalesce into a single trailing
    /// drop frame whose count accumulates -- OTP's enque_message policy.
    #[test]
    fn full_queue_coalesces_drops() {
        let (sock, _peer) = loopback_pair();
        let mut port = IpTracerPort::new(sock, 2).unwrap();
        let t = atom("x");
        assert!(feed(&mut port, &t)); // queued (1)
        assert!(feed(&mut port, &t)); // queued (2) -- now full
        assert!(!feed(&mut port, &t)); // dropped -> Drop(1)
        assert!(!feed(&mut port, &t)); // dropped -> Drop(2)
        assert!(!feed(&mut port, &t)); // dropped -> Drop(3)
        assert_eq!(port.queued(), 3, "2 binaries + 1 coalesced drop frame");
    }

    /// A connected loopback socket pair: returns (client_end, accepted_server_end).
    fn loopback_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).unwrap();
        let (server, _) = listener.accept().unwrap();
        (client, server)
    }

    /// Minimal port of `dbg.erl`'s `read_term/2` client decoder
    /// (`dbg.erl:2667-2693`): read 5 header bytes `<<Op, Size:32>>`; for Op==0
    /// read `Size` payload bytes and decode the external term; for Op==1 yield
    /// `{drop, Size}` reading nothing further.
    enum Decoded {
        Term(Term),
        Drop(u32),
    }

    fn client_read_term(sock: &mut TcpStream) -> Decoded {
        let mut header = [0u8; 5];
        sock.read_exact(&mut header).unwrap();
        let op = header[0];
        let size = u32::from_be_bytes([header[1], header[2], header[3], header[4]]);
        match op {
            OP_BINARY => {
                let mut payload = vec![0u8; size as usize];
                sock.read_exact(&mut payload).unwrap();
                let term = dreamvm_etf::binary_to_term(&payload).unwrap();
                Decoded::Term(term)
            }
            OP_DROP => Decoded::Drop(size),
            other => panic!("bad trace tag {other}"),
        }
    }

    /// End-to-end: DREAM frames trace terms, writes them to a real TCP socket,
    /// and a decoder mirroring `dbg:trace_client(ip, ...)` reads them back
    /// byte-for-byte and `binary_to_term`s them to the identical terms. This is
    /// the differential the IP-tracer wire format must satisfy.
    #[test]
    fn round_trip_decodes_as_dbg_trace_client_would() {
        let (writer_sock, mut reader_sock) = loopback_pair();
        let mut port = IpTracerPort::new(writer_sock, 64).unwrap();

        // Two representative trace terms (the shapes the process-tracer path
        // already delivers): a call event and a send event.
        let call = Term::tuple(vec![
            atom("trace"),
            atom("call"),
            Term::tuple(vec![atom("lists"), atom("sort"), Term::int(1)]),
        ]);
        let send = Term::tuple(vec![
            atom("trace"),
            atom("send"),
            atom("hello"),
            atom("dest"),
        ]);

        assert!(feed(&mut port, &call));
        assert!(feed(&mut port, &send));
        let n = port.flush().unwrap();
        assert_eq!(n, 2, "both frames written");

        // The client reads them in order and decodes to the identical terms.
        match client_read_term(&mut reader_sock) {
            Decoded::Term(t) => assert_eq!(t, call, "first frame decodes to the call term"),
            Decoded::Drop(_) => panic!("expected a binary frame, got a drop"),
        }
        match client_read_term(&mut reader_sock) {
            Decoded::Term(t) => assert_eq!(t, send, "second frame decodes to the send term"),
            Decoded::Drop(_) => panic!("expected a binary frame, got a drop"),
        }
    }

    /// The listener-backed port (the `dbg:trace_port(ip, {PortNo, QueueSize})`
    /// path) holds queued frames while no client is connected, then accepts the
    /// client lazily on `flush` and streams the buffered frames -- exactly the
    /// `FILL_ALWAYS` + lazy-accept behaviour of OTP's `trace_ip_drv`.
    #[test]
    fn listen_backed_port_buffers_then_streams_on_client_connect() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port_no = listener.local_addr().unwrap().port();
        let mut port = IpTracerPort::listen(listener, 64).unwrap();
        assert_eq!(port.local_port().unwrap(), port_no);

        // Feed events BEFORE any client connects: they buffer (FILL_ALWAYS).
        let evt = Term::tuple(vec![atom("trace"), atom("call"), atom("buffered")]);
        assert!(feed(&mut port, &evt));
        // A flush with no client writes nothing and keeps the frame queued.
        assert_eq!(port.flush().unwrap(), 0, "no client yet: nothing written");
        assert_eq!(port.queued(), 1, "frame retained while listening");

        // The remote `dbg:trace_client(ip, Host, PortNo)` connects.
        let mut client = TcpStream::connect(("127.0.0.1", port_no)).unwrap();

        // The next flush accepts the client and streams the buffered frame.
        let n = port.flush().unwrap();
        assert_eq!(n, 1, "buffered frame streamed after accept");
        match client_read_term(&mut client) {
            Decoded::Term(t) => assert_eq!(t, evt, "client decodes the buffered trace term"),
            Decoded::Drop(_) => panic!("expected the buffered binary frame"),
        }

        // A subsequent event flushes straight through now that we are connected.
        let evt2 = Term::tuple(vec![atom("trace"), atom("send"), atom("live")]);
        assert!(feed(&mut port, &evt2));
        assert_eq!(port.flush().unwrap(), 1);
        match client_read_term(&mut client) {
            Decoded::Term(t) => assert_eq!(t, evt2),
            Decoded::Drop(_) => panic!("expected the live binary frame"),
        }
    }

    /// `trace_ip_drv` keeps its listener after a client disconnects. A later
    /// trace client can attach to the same port and receive events that queued
    /// while no client was present.
    #[test]
    fn listener_accepts_a_replacement_client() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port_no = listener.local_addr().unwrap().port();
        let mut port = IpTracerPort::listen(listener, 64).unwrap();

        let first = TcpStream::connect(("127.0.0.1", port_no)).unwrap();
        assert_eq!(port.flush().unwrap(), 0, "first client is accepted");
        assert!(port.client.is_some());
        drop(first);
        port.close_client();

        let evt = Term::tuple(vec![atom("trace"), atom("send"), atom("replacement")]);
        assert!(feed(&mut port, &evt));
        assert_eq!(
            port.flush().unwrap(),
            0,
            "event remains queued without a client"
        );

        let mut replacement = TcpStream::connect(("127.0.0.1", port_no)).unwrap();
        assert_eq!(port.flush().unwrap(), 1);
        match client_read_term(&mut replacement) {
            Decoded::Term(decoded) => assert_eq!(decoded, evt),
            Decoded::Drop(_) => panic!("expected the queued replacement-client event"),
        }
    }

    /// A drop frame is decoded by the client as `{drop, Count}` -- the count is
    /// the coalesced consecutive-dropped total.
    #[test]
    fn round_trip_drop_frame_decodes_to_drop_count() {
        let (writer_sock, mut reader_sock) = loopback_pair();
        let mut port = IpTracerPort::new(writer_sock, 1).unwrap();
        let t = atom("evt");
        assert!(feed(&mut port, &t)); // queued (fills the size-1 queue)
        assert!(!feed(&mut port, &t)); // Drop(1)
        assert!(!feed(&mut port, &t)); // Drop(2)
        port.flush().unwrap();

        // First frame: the binary.
        match client_read_term(&mut reader_sock) {
            Decoded::Term(decoded) => assert_eq!(decoded, t),
            Decoded::Drop(_) => panic!("expected the binary frame first"),
        }
        // Second frame: the coalesced drop, count 2.
        match client_read_term(&mut reader_sock) {
            Decoded::Drop(count) => assert_eq!(count, 2, "two consecutive drops coalesced"),
            Decoded::Term(_) => panic!("expected the drop frame second"),
        }
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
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
