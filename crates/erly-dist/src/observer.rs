//! Inflight traffic observation.
//!
//! [`TrafficObserver`] is a caller-supplied hook that sees every
//! distribution frame a [`crate::Connection`] decodes or encodes, together
//! with the raw wire bytes. It exists for diagnostic tooling -- agents that
//! record or replay connection conversations, protocol tracers, forensic
//! capture -- that want the frame-aligned byte stream the post-handshake
//! parser already reconstructs (including the `'D'` distribution-header
//! framing the caller cannot trivially re-derive from a raw socket read).
//!
//! The observer is a pure side-channel: it is handed borrowed views and
//! returns nothing. It must not block the caller for long, and it owns its
//! own buffering -- on a saturated connection the caller decides whether to
//! drop, bound, or buffer without limit. The `Connection` never buffers on the
//! observer's behalf.

use crate::{DistEvent, DistMessage, PreparedDistFrame};

/// A caller hook that observes distribution traffic frame by frame.
///
/// Register an observer on a [`crate::Connection`] via
/// [`crate::Connection::set_traffic_observer`]. Both methods are called
/// synchronously from `feed_bytes` / `send`, in wire order. For unfragmented
/// frames, `bytes` is the full length-prefixed frame as it appears on the
/// wire (the 4-byte length prefix included); see `# Observation unit` below
/// for how fragmented messages and prepared output are delivered.
///
/// # Observation unit
///
/// The unit is the *complete* wire frame, with two fragmentation edges a
/// recorder must know about:
///
/// - Inbound fragmented messages are observed once, at reassembly
///   completion: the callback carries the final physical fragment frame's
///   bytes and the reassembled logical event. The earlier fragment frames
///   buffered during reassembly are not observed individually, so a
///   verbatim recording of a fragmented inbound conversation is missing
///   those intermediate frames; a recorder that needs every physical
///   inbound frame captures them at the transport layer instead.
/// - Outbound fragmented sends deliver all physical fragment frames in one
///   [`Self::on_outbound`] call, `bytes` being the concatenated frames in
///   order. Writing that blob verbatim replays the conversation faithfully.
///
/// Prepared output is separately documented on
/// [`Self::on_outbound_prepared`] and remains segmented there.
///
/// # Length-cap exclusion
///
/// A frame rejected for exceeding `MAX_FRAME_LEN` is *not* delivered to the
/// observer: its declared frame length is rejected at the header check before
/// the body is parsed. A recorder reasoning "I see every BadFrame" should know
/// this one decode-error shape is the exception.
///
/// # Callback panic policy
///
/// A panicking observer is a caller bug. `on_inbound` runs directly in the
/// `feed_bytes` call stack, `on_outbound` in `send`, and `on_outbound_tick`
/// in `send_tick`, so a panic from them propagates to that caller, and the
/// unwind may lose
/// data: the rest of the inbound batch being decoded (already-consumed frames
/// are gone) and the encoded outbound frame are dropped with it. On a
/// decode-error publication the connection's terminal failed state is settled
/// before the callback runs, so the state the caller unwinds out of is
/// consistent; on other paths the callback must not panic. Observers that can
/// fail should catch their own errors. `on_outbound_prepared` runs at the
/// adapter's frame-admission boundary instead, and its unwinding is contained
/// there: the frame and the connection are unaffected, and later callbacks
/// still fire.
///
/// `Send + Sync` because a `Connection` may be moved across threads and a
/// recorder typically shares its buffer with a reader elsewhere; wrap an
/// observer in `Arc` to share it.
pub trait TrafficObserver: Send + Sync {
    /// An inbound event was decoded. For unfragmented frames (and decode
    /// errors with a body), `bytes` is the complete wire frame (4-byte length
    /// prefix included); for fragmented messages, `bytes` is the final
    /// physical fragment frame that completed reassembly (see the trait-level
    /// `# Observation unit` section). `event` is what it decoded to -- a
    /// control [`DistMessage`] (via [`DistEvent::Message`]), a tick, an
    /// unsupported opcode, or a decode error.
    fn on_inbound(&self, bytes: &[u8], event: &DistEvent);

    /// An outbound message was encoded. `bytes` is the complete wire frame
    /// (4-byte length prefix included), or the concatenated physical fragment
    /// frames in order when the message was fragmented; `message` is the
    /// control message that was encoded.
    fn on_outbound(&self, bytes: &[u8], message: &DistMessage);

    /// A prepared, already encoded outbound frame was admitted.
    ///
    /// The frame remains segmented. Observers that record this integration
    /// path copy each chunk in iteration order. Default: ignore.
    fn on_outbound_prepared(&self, frame: &PreparedDistFrame) {
        let _ = frame;
    }

    /// An outbound keepalive tick was emitted (`Connection::send_tick`).
    ///
    /// A tick carries no control message, so it has its own method rather than
    /// an awkward `Option<&DistMessage>` on [`Self::on_outbound`]. Inbound
    /// ticks arrive through [`Self::on_inbound`] as [`DistEvent::Tick`]; this
    /// is the outbound counterpart, so a conversation recorder observing both
    /// directions captures a complete trace. Default: ignore.
    ///
    /// `bytes` is the 4 zero bytes of the tick frame.
    fn on_outbound_tick(&self, bytes: &[u8]) {
        let _ = bytes;
    }
}
