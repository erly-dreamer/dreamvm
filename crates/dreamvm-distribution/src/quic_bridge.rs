//! Multi-stream QUIC distribution bridge (`inet_quic_dist`) between [`CoreDistPeer`]
//! and [`erly_dist::tokio::quic::QuicDistConnection`].
//!
//! Preserves 100% of [`CoreDistPeer`]'s link, monitor, `UNLINK_ID`, `spawn_request`,
//! `seq_trace`, and `hub_tier` state machines while routing outbound and inbound
//! traffic across [`erly_dist::tokio::quic`]'s 3-class QUIC stream architecture:
//! - **Stream Class 0:** Dedicated bidirectional control stream (`0x0000_0000` ticks,
//!   `GOAWAY`, and `sync_epoch` barriers).
//! - **Stream Class 1 (`64` causal lanes):** Persistent unidirectional streams keyed
//!   by receiver `Pid` (`causal_lane_for`) with isolated per-lane `AtomCache` state.
//! - **Stream Class 2 (`>= 256 KiB` bulk offload):** Ephemeral unidirectional streams
//!   bound to the causal lane via `16 B` [`BulkTransferToken`] tickets so large binary
//!   transfers never stall small RPCs on other lanes.

#![forbid(unsafe_code)]

use dreamvm_core_heap::etf_wire::{EtfEncodeErr, FragmentFramer, MAX_ETF_BYTES};
use erly_dist::{Atom, Connection, DFlag, DFlags, DistEvent, DistMessage, Pid, Term};
use erly_symbols::NodeName;

use crate::core_dist::{CoreDistErr, CoreDistPeer};
use crate::topology::{DIST_HUB_META_TAG, DIST_HUB_ROUTE_TAG};

pub use erly_dist::tokio::quic::{
    BULK_TICKET_FRAME_LEN, BulkTransferToken, DEFAULT_BULK_THRESHOLD_BYTES, DEFAULT_CAUSAL_LANES,
    DEFAULT_MAX_INFLIGHT_BULK_BYTES, MAX_CAUSAL_LANES, QUIC_DIST_ALPN, QuicAcceptOptions,
    QuicClientEndpoint, QuicConnectOptions, QuicDistConnection, QuicDistError, QuicDistListener,
    QuicDistListenerNoEpmd, QuicDistStats, QuicTransportTuning, StreamClass, bind,
    bind_without_epmd, causal_lane_for, connect, connect_at, estimated_payload_bytes,
};

/// Internal synthetic registered target carrying raw `hub_tier` metadata and routed
/// envelopes (`[131, 'H' | 'R', ...]`) across multi-stream QUIC links.
const QUIC_HUB_RAW_REG_NAME: &str = "__dreamvm_quic_hub__";

/// Per-connection codec adapter translating between [`CoreDistPeer`] uncached frames
/// and [`erly_dist::tokio::quic::QuicDistConnection`]'s multi-lane [`DistMessage`] engine.
#[derive(Debug)]
pub struct QuicWireBridge {
    synthetic_local_pid: Pid,
    hub_reg_atom: Atom,
    out_decoder: Connection,
    in_encoder: Connection,
    scratch: Vec<u8>,
}

impl QuicWireBridge {
    /// Constructs a bridge for an established QUIC peer connection.
    #[must_use]
    pub fn new(
        local_node: &NodeName,
        local_creation: u32,
        peer_creation: u32,
        negotiated_dflags: DFlags,
    ) -> Self {
        let synthetic_local_pid = Pid::new(local_node.as_atom().clone(), 0, 0, local_creation);
        let hub_reg_atom = Atom::from_static(QUIC_HUB_RAW_REG_NAME);
        let out_flags = negotiated_dflags
            .clear(DFlag::Fragments)
            .set(DFlag::DistHdrAtomCache);
        let in_flags = negotiated_dflags
            .clear(DFlag::DistHdrAtomCache)
            .clear(DFlag::Fragments);
        Self {
            synthetic_local_pid,
            hub_reg_atom,
            out_decoder: Connection::establish(out_flags, peer_creation, local_creation),
            in_encoder: Connection::establish(in_flags, peer_creation, local_creation),
            scratch: Vec::with_capacity(1024),
        }
    }

    /// Configures `core_peer` so outbound control/payload encoding emits uncached,
    /// unfragmented frames ready for [`QuicDistConnection`]'s per-lane `AtomCache`
    /// and ephemeral bulk stream scheduler.
    pub fn configure_peer(core_peer: &mut CoreDistPeer) {
        core_peer.disable_out_atom_cache = true;
        core_peer.framer = FragmentFramer::with_fragment_size(MAX_ETF_BYTES);
    }

    /// Drains queued outbound frames from `core_peer` into typed `(DistMessage, wire_bytes)`
    /// items ready for [`erly_dist::AsyncAdapter::enqueue`] on [`QuicDistConnection`].
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if an outbound frame fails protocol validation.
    pub fn drain_outbound_messages(
        &mut self,
        core_peer: &mut CoreDistPeer,
    ) -> Result<Vec<(DistMessage, usize)>, CoreDistErr> {
        let mut out = Vec::new();
        while let Some((hdr, body)) = core_peer.tx_queue.pop_next_wire_parts() {
            if hdr == [0, 0, 0, 0] && body.is_empty() {
                // `QuicDistConnection` drives Stream Class 0 keepalive ticks directly.
                continue;
            }
            let wire_len = 4 + body.len();
            if body.len() >= 2
                && body.first() == Some(&131)
                && matches!(
                    body.get(1).copied(),
                    Some(DIST_HUB_META_TAG | DIST_HUB_ROUTE_TAG)
                )
            {
                out.push((
                    DistMessage::RegSend {
                        from: self.synthetic_local_pid.clone(),
                        to_name: self.hub_reg_atom.clone(),
                        message: Term::Binary(body),
                        trace_token: None,
                    },
                    wire_len,
                ));
                continue;
            }
            self.scratch.clear();
            self.scratch.reserve(wire_len);
            self.scratch.extend_from_slice(&hdr);
            self.scratch.extend_from_slice(&body);
            for ev in self.out_decoder.feed_bytes(&self.scratch) {
                match ev {
                    DistEvent::Message(msg) => out.push((*msg, wire_len)),
                    DistEvent::BadFrame { .. } => {
                        return Err(CoreDistErr::Encode(EtfEncodeErr::SystemLimit));
                    }
                    DistEvent::Tick
                    | DistEvent::Closed { .. }
                    | DistEvent::FragmentFrame { .. } => {}
                }
            }
        }
        Ok(out)
    }

    /// Appends a decoded inbound [`DistMessage`] from [`QuicDistConnection`] onto
    /// `out_rx_buf` as a pass-through frame (`'p'` or raw `hub_tier` envelope) for
    /// zero-AST `SPACE_DETACHED` ingestion by `CoreDistPeer`.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if the message exceeds wire frame bounds.
    pub fn encode_inbound_message(
        &mut self,
        msg: DistMessage,
        out_rx_buf: &mut Vec<u8>,
    ) -> Result<(), CoreDistErr> {
        if let DistMessage::RegSend {
            ref to_name,
            message: Term::Binary(ref raw_body),
            trace_token: None,
            ..
        } = msg
            && to_name.as_str() == QUIC_HUB_RAW_REG_NAME
        {
            let len = u32::try_from(raw_body.len())
                .map_err(|_| CoreDistErr::Encode(EtfEncodeErr::SystemLimit))?;
            out_rx_buf.reserve(4 + raw_body.len());
            out_rx_buf.extend_from_slice(&len.to_be_bytes());
            out_rx_buf.extend_from_slice(raw_body);
            return Ok(());
        }
        let encoded = self
            .in_encoder
            .send(msg)
            .map_err(|_| CoreDistErr::Encode(EtfEncodeErr::SystemLimit))?;
        out_rx_buf.extend_from_slice(&encoded);
        Ok(())
    }
}
