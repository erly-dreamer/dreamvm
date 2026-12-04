//! Zero-AST multi-stream QUIC distribution bridge (`inet_quic_dist`) between
//! [`CoreDistPeer`] and [`erly_dist::tokio::quic::QuicDistConnection`].
//!
//! Preserves 100% of [`CoreDistPeer`]'s link, monitor, `UNLINK_ID`, `spawn_request`,
//! `seq_trace`, and `hub_tier` state machines while routing outbound and inbound
//! traffic across [`erly_dist::tokio::quic`]'s multi-stream QUIC architecture
//! with zero intermediate `erly_etf::Term` AST decode/re-encode passes:
//! - **Stream Class 0:** Dedicated bidirectional control stream (`0x0000_0000` ticks,
//!   `GOAWAY`, and `sync_epoch` barriers).
//! - **Zero-AST Raw Causal Lanes (`0x03`, default `64`, tunable via
//!   `QuicTransportTuning`):** Persistent unidirectional
//!   streams keyed by canonical sender identity (`SenderKey`), carrying an
//!   authenticated [`QuicFrameClass`] (`Dist` vs `Hub`) byte tag so untrusted
//!   BEAM messages can never spoof hub control/routed frames, and hub-routed
//!   traffic spreads across all `L` causal lanes by routed sender key.
//! - **Zero-AST Raw Bulk Streams (`0x04`, `>=` the configured bulk threshold,
//!   default `256 KiB`):** Ephemeral unidirectional
//!   streams bound to the causal lane via `16 B` [`BulkTransferToken`] tickets.
//!   A ticket pauses its receiving lane until the payload arrives, so small
//!   RPCs queued behind it on that lane wait; bulk transfers never reorder a
//!   lane's FIFO. All stream classes also share the connection's peer-wide
//!   pending-write admission budget, so a bulk burst can defer senders across
//!   lanes until it drains.

#![forbid(unsafe_code)]

use dreamvm_core_heap::etf_wire::{EtfEncodeErr, FragmentFramer, MAX_ETF_BYTES};
use erly_dist::{Connection, DFlag, DFlags, DistMessage};

use crate::core_dist::{CoreDistErr, CoreDistPeer, SenderKey as CoreSenderKey};
use crate::topology::{DIST_HUB_META_TAG, DIST_HUB_ROUTE_TAG};

pub use erly_dist::tokio::quic::{
    BULK_TICKET_FRAME_LEN, BulkTransferToken, DEFAULT_BULK_THRESHOLD_BYTES, DEFAULT_CAUSAL_LANES,
    DEFAULT_MAX_INFLIGHT_BULK_BYTES, MAX_CAUSAL_LANES, QUIC_DIST_ALPN, QuicAcceptOptions,
    QuicClientEndpoint, QuicConnectOptions, QuicDistConnection, QuicDistError, QuicDistListener,
    QuicDistListenerNoEpmd, QuicDistStats, QuicFrameClass, QuicInboundFrame, QuicTransportTuning,
    RawEnqueueError, SenderKey as QuicSenderKey, StreamClass, bind, bind_without_epmd,
    causal_lane_for, causal_lane_for_sender, connect, connect_at, estimated_payload_bytes,
};

/// One outbound zero-AST QUIC frame drained from [`CoreDistPeer`].
#[derive(Debug)]
pub struct OutboundRawQuicFrame {
    /// Causal sender key selecting the QUIC lane (`0..L`).
    pub sender: CoreSenderKey,
    /// Authenticated wire class (`Dist` vs `Hub`).
    pub class: QuicFrameClass,
    /// Raw frame body bytes (excluding the 4-byte length prefix).
    pub body: Vec<u8>,
}

/// Maps a [`CoreSenderKey`] to an `erly_dist` [`QuicSenderKey`] for QUIC lane
/// hashing so both direct and `hub_tier`-routed traffic spread across all `L`
/// causal lanes while keeping per-sender FIFO intact.
#[inline]
#[must_use]
pub const fn to_quic_sender_key(sender: CoreSenderKey) -> QuicSenderKey<'static> {
    match sender {
        CoreSenderKey::Anonymous => QuicSenderKey::Anonymous,
        CoreSenderKey::Pid(raw) => QuicSenderKey::Hash(raw),
        CoreSenderKey::Routed {
            src_hash,
            sender_key,
        } => QuicSenderKey::Hash(src_hash ^ sender_key.rotate_left(17)),
    }
}

/// Returns `true` when `body` begins with a `hub_tier` frame prefix
/// (`[131, DIST_HUB_META_TAG | DIST_HUB_ROUTE_TAG]`).
#[inline]
#[must_use]
pub fn is_hub_frame_body(body: &[u8]) -> bool {
    body.len() >= 2 && body[0] == 131 && matches!(body[1], DIST_HUB_META_TAG | DIST_HUB_ROUTE_TAG)
}

/// Per-connection zero-AST bridge between [`CoreDistPeer`] uncached frames and
/// [`QuicDistConnection`]'s raw pass-through streams, with a lazy compatibility
/// encoder for interop with standard typed `erly-dist` QUIC peers.
#[derive(Debug)]
pub struct QuicWireBridge {
    in_flags: DFlags,
    local_creation: u32,
    peer_creation: u32,
    in_compat_encoder: Option<Connection>,
}

impl QuicWireBridge {
    /// Constructs a bridge for an established QUIC peer connection.
    #[must_use]
    pub fn new(local_creation: u32, peer_creation: u32, negotiated_dflags: DFlags) -> Self {
        let in_flags = negotiated_dflags
            .clear(DFlag::DistHdrAtomCache)
            .clear(DFlag::Fragments);
        Self {
            in_flags,
            local_creation,
            peer_creation,
            in_compat_encoder: None,
        }
    }

    /// Configures `core_peer` so outbound control/payload encoding emits
    /// self-contained uncached, unfragmented frames ready for zero-AST
    /// multi-lane QUIC transport.
    pub fn configure_peer(core_peer: &mut CoreDistPeer) {
        core_peer.disable_out_atom_cache = true;
        core_peer.framer = FragmentFramer::with_fragment_size(MAX_ETF_BYTES);
    }

    /// Drains queued outbound frames from `core_peer` into zero-AST
    /// [`OutboundRawQuicFrame`] items with authenticated [`QuicFrameClass`] and
    /// causal [`CoreSenderKey`], skipping heartbeat ticks (Stream 0 drives
    /// keepalive ticks directly).
    pub fn drain_outbound_frames(core_peer: &mut CoreDistPeer) -> Vec<OutboundRawQuicFrame> {
        let mut out = Vec::new();
        while let Some((hdr, body, sender)) = core_peer.tx_queue.pop_next_wire_parts_with_sender() {
            if hdr == [0, 0, 0, 0] && body.is_empty() {
                // `QuicDistConnection` drives Stream Class 0 keepalive ticks directly.
                continue;
            }
            let class = if is_hub_frame_body(&body) {
                QuicFrameClass::Hub
            } else {
                QuicFrameClass::Dist
            };
            out.push(OutboundRawQuicFrame {
                sender,
                class,
                body,
            });
        }
        out
    }

    /// Validates the authenticated [`QuicFrameClass`] of a zero-AST inbound raw
    /// frame and appends `[len:4][body]` onto `out_rx_buf` for direct ingestion
    /// by `CoreDistPeer`.
    ///
    /// Rejects any `QuicFrameClass::Dist` frame carrying a `[131, 'H' | 'R']`
    /// hub prefix (preventing user-plane smuggling) and any `QuicFrameClass::Hub`
    /// frame lacking that prefix.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if the class tag disagrees with the frame prefix
    /// or the length exceeds `u32::MAX`.
    pub fn append_inbound_raw_frame(
        class: QuicFrameClass,
        body: &[u8],
        out_rx_buf: &mut Vec<u8>,
    ) -> Result<(), CoreDistErr> {
        let hub_prefix = is_hub_frame_body(body);
        match (class, hub_prefix) {
            (QuicFrameClass::Hub, true) | (QuicFrameClass::Dist, false) => {}
            (QuicFrameClass::Dist, true) | (QuicFrameClass::Hub, false) => {
                return Err(CoreDistErr::Encode(EtfEncodeErr::SystemLimit));
            }
        }
        let len = u32::try_from(body.len())
            .map_err(|_| CoreDistErr::Encode(EtfEncodeErr::SystemLimit))?;
        out_rx_buf.reserve(4 + body.len());
        out_rx_buf.extend_from_slice(&len.to_be_bytes());
        out_rx_buf.extend_from_slice(body);
        Ok(())
    }

    /// Compatibility path for standard typed [`DistMessage`] frames received
    /// from non-raw `erly-dist` QUIC peers (Stream Class 1/2).
    ///
    /// Never unwraps registered-name messages into privileged hub frames:
    /// untrusted BEAM sends to any registered name always stay ordinary
    /// distribution messages.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if encoding fails.
    pub fn encode_inbound_compat_message(
        &mut self,
        msg: DistMessage,
        out_rx_buf: &mut Vec<u8>,
    ) -> Result<(), CoreDistErr> {
        let encoder = self.in_compat_encoder.get_or_insert_with(|| {
            Connection::establish(self.in_flags, self.peer_creation, self.local_creation)
        });
        let encoded = encoder
            .send(msg)
            .map_err(|_| CoreDistErr::Encode(EtfEncodeErr::SystemLimit))?;
        out_rx_buf.extend_from_slice(&encoded);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_class_validation_blocks_hub_smuggling_and_mismatched_tags() {
        let hub_meta = vec![131, DIST_HUB_META_TAG, 1, 0, 0, 0, 0, 0, 0, 0, 1];
        let hub_route = vec![131, DIST_HUB_ROUTE_TAG, 2, 0, 1, b'a'];
        let dist_frame = vec![b'p', 131, 104, 1, 97, 2];

        let mut buf = Vec::new();
        // Smuggling a hub frame under QuicFrameClass::Dist MUST be rejected.
        assert!(
            QuicWireBridge::append_inbound_raw_frame(QuicFrameClass::Dist, &hub_meta, &mut buf)
                .is_err()
        );
        assert!(
            QuicWireBridge::append_inbound_raw_frame(QuicFrameClass::Dist, &hub_route, &mut buf)
                .is_err()
        );
        // Labeling a normal dist frame as QuicFrameClass::Hub MUST be rejected.
        assert!(
            QuicWireBridge::append_inbound_raw_frame(QuicFrameClass::Hub, &dist_frame, &mut buf)
                .is_err()
        );
        assert!(buf.is_empty());

        // Matching classes succeed cleanly with zero AST round-trip.
        QuicWireBridge::append_inbound_raw_frame(QuicFrameClass::Hub, &hub_meta, &mut buf)
            .expect("authenticated hub frame");
        QuicWireBridge::append_inbound_raw_frame(QuicFrameClass::Dist, &dist_frame, &mut buf)
            .expect("normal dist frame");
        assert_eq!(buf.len(), (4 + hub_meta.len()) + (4 + dist_frame.len()));
    }

    #[test]
    fn routed_hub_sender_keys_spread_across_causal_lanes() {
        let mut lanes = std::collections::HashSet::new();
        for sender_key in 1..=256u64 {
            let k = to_quic_sender_key(CoreSenderKey::Routed {
                src_hash: 0x1234_5678_9abc_def0,
                sender_key,
            });
            lanes.insert(causal_lane_for_sender(k, DEFAULT_CAUSAL_LANES));
        }
        assert!(
            lanes.len() >= 32,
            "hub-routed sender keys must spread across QUIC causal lanes, got only {}",
            lanes.len()
        );
    }
}
