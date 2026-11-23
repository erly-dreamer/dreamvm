//! Zero-AST Erlang distribution wire engine and TLS certificate verification
//! for DREAM nodes.
//!
//! [`CoreDistPeer`] encodes and decodes OTP distribution frames (`DIST_HEADER`,
//! `DIST_FRAG_HEADER`, `DIST_FRAG_CONT`, atom-cache updates, 64 KiB
//! fragmentation, and all OTP 28/29 control opcodes) directly between byte
//! slices and `dreamvm-core-heap` / `dreamvm-core-actor` (`PidSlotDirectory`,
//! `SignalEnvelope`, and `DetachedTerm`), without intermediate AST allocation.
//!
//! Most application authors do not use this crate directly. `dreamvm-node`
//! composes [`CoreDistPeer`] with EPMD registration, TCP/TLS handshakes, peer
//! pools, and `net_kernel` node monitoring.
//!
//! # Example
//!
//! ```
//! use dreamvm_core_heap::etf_wire::VmIdentity;
//! use dreamvm_core_word::{AtomTable, NodeIdentityTable};
//! use dreamvm_distribution::CoreDistPeer;
//! use erly_erldist::DFlags;
//!
//! let atoms = AtomTable::with_bootstrap();
//! let nodes = NodeIdentityTable::new();
//! let local_id = VmIdentity::new(&atoms, "dream@127.0.0.1", 1);
//! let peer = CoreDistPeer::new(
//!     local_id,
//!     "peer@127.0.0.1",
//!     1,
//!     DFlags::default(),
//!     &atoms,
//!     &nodes,
//! );
//! assert_eq!(peer.inflight_fragment_bytes(), 0);
//! ```
//!
//! # Main entry points
//!
//! - [`CoreDistPeer`], [`CoreDistEvent`], and [`CoreDistErr`]: per-connection
//!   atom caches, fragmentation, ordered outbound queue, link/monitor
//!   tables, and direct `PidSlotDirectory` signal delivery.
//! - [`DistTlsConfig`] and [`PeerVerifyMode`]: PEM certificate loading and
//!   mutual/one-way TLS configuration for `-proto_dist inet_tls`.
//! - [`cn_san_verifier::verify_node_name_pin`]: X.509 CN and SAN DNS/IP
//!   verification against expected Erlang `NodeName` identities.
//! - [`DistError`]: transport, EPMD, cookie, and TLS configuration errors.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod cn_san_verifier;
pub mod core_dist;
pub mod error;
pub mod stream_decode;
pub mod tls_config;
pub mod topology;

pub use core_dist::*;
pub use error::DistError;
pub use stream_decode::{
    EtfStreamDecoder, PreFilterDecision, StreamCompletedFrame, StreamFragTable, StreamTermStep,
};
pub use tls_config::{DistTlsConfig, PeerVerifyMode};
pub use topology::{
    DEFAULT_WORKER_FANOUT_K, DIST_HUB_META_TAG, DIST_HUB_ROUTE_TAG, HubMembershipSnapshot, HubRole,
    HubRoutedEnvelope, MAX_HUB_ROUTE_TTL, TopologyPolicy, decode_hub_membership_body,
    decode_hub_routed_body, decrement_hub_routed_body_ttl, encode_hub_membership_body,
    encode_hub_routed_body, select_hub_relay, select_worker_core_uplinks,
};
