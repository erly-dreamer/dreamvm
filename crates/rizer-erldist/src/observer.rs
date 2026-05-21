//! Inflight traffic observation.
//!
//! [`TrafficObserver`] is a consumer-supplied hook that sees every
//! distribution frame a [`crate::Connection`] decodes or encodes, together
//! with the raw wire bytes. It exists for diagnostic tooling -- agents that
//! record or replay connection conversations, protocol tracers, forensic
//! capture -- that want the frame-aligned byte stream the post-handshake
//! parser already reconstructs (including the `'D'` distribution-header
//! framing the consumer cannot trivially re-derive from a raw socket read).
//!
//! The observer is a pure side-channel: it is handed borrowed views and
//! returns nothing. It must not block the caller for long, and it owns its
//! own buffering -- on a saturated connection the consumer decides whether to
//! drop, bound, or buffer without limit. The `Connection` never buffers on the
//! observer's behalf.

use crate::{DistEvent, DistMessage};

/// A consumer hook that observes distribution traffic frame by frame.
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
}
