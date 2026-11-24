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
/// synchronously from `feed_bytes` / `send`, once per complete wire frame,
/// in wire order. `bytes` is the full length-prefixed frame as it appears on
/// the wire (the 4-byte length prefix included), so a recorder can replay it
/// verbatim.
///
/// `Send + Sync` because a `Connection` may be moved across threads and a
/// recorder typically shares its buffer with a reader elsewhere; wrap an
/// observer in `Arc` to share it.
pub trait TrafficObserver: Send + Sync {
    /// An inbound frame was decoded. `bytes` is the complete wire frame
    /// (length prefix included); `event` is what it decoded to -- a control
    /// [`DistMessage`] (via [`DistEvent::Message`]), a tick, an unsupported
    /// opcode, or a decode error.
    fn on_inbound(&self, bytes: &[u8], event: &DistEvent);

    /// An outbound frame was encoded. `bytes` is the complete wire frame
    /// (length prefix included); `message` is the control message that was
    /// encoded.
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

// NB: a frame rejected for exceeding `MAX_FRAME_LEN` is *not* delivered to the
// observer -- only the 4-byte length prefix has been read at that point, so
// there is no frame body to hand over. A recorder reasoning "I see every
// BadFrame" should know this one decode-error shape is the exception.
