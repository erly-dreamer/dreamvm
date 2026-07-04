//! `dreamvm-distribution` -- Erlang distribution wire layer (initiator + acceptor).
//!
//! # What this crate is
//!
//! The distribution layer for DREAM.  Provides:
//!
//! - **EPMD client**: resolve a remote node's distribution port via
//!   `erly-epmd-tokio`.
//! - **Dist handshake** (both roles): complete the OTP-26+ distribution
//!   handshake via `erly-erldist-tokio`, advertising mandatory flags
//!   (`DFLAG_BIG_CREATION`, `DFLAG_MANDATORY_25_DIGEST`, `DFLAG_V4_NC`,
//!   `DFLAG_UNLINK_ID`) per `erts/emulator/beam/erl_dflags.h`.  The initiator
//!   side (`DistClient`) dials out; the acceptor side (`DistServer`) binds a
//!   listener, registers with EPMD (v0.5 C2 `ALIVE2_REQ`), and runs the
//!   receiver-side handshake for inbound connections, validating the peer's
//!   challenge-reply digest against the cookie.
//! - **Connection lifecycle**: `DistClient::connect` dials a named node and
//!   stores the live `DistConnection`; `DistServer::accept_one` accepts an
//!   inbound connection and stores the equivalent `DistConnection`.  An accepted
//!   peer reuses the exact inbound router path as a dialed peer.
//! - **Outgoing SEND**: encodes a DREAM `Term` into ETF and dispatches a
//!   `DOP_SEND` (or `DOP_SEND_SENDER`) control message.
//! - **Incoming control-message routing**: SEND / SEND_SENDER -> mailbox;
//!   REG_SEND -> registered-name lookup -> mailbox; EXIT / PAYLOAD_EXIT ->
//!   `Signal::Exit { link_exit: true }`; EXIT2 / PAYLOAD_EXIT2 ->
//!   `Signal::Exit { link_exit: false }`; LINK -> `Signal::Link`; UNLINK_ID ->
//!   `Signal::Unlink` + UNLINK_ID_ACK reply; MONITOR_P (pid) ->
//!   `Signal::Monitor`; MONITOR_P_EXIT / PAYLOAD_MONITOR_P_EXIT ->
//!   `Signal::Down`.  All via `router::route_message`.
//! - **Per-connection dist link/monitor tables** (`DistLinkTable`,
//!   `DistMonitorTable`): record the `(local, remote)` link and
//!   `(ref, local, watcher)` monitor pairs so the node coordinator can send the
//!   reverse `DOP_EXIT` / `DOP_MONITOR_P_EXIT` when a local process exits.
//! - **Atom cache**: handled automatically by `erly-erldist-tokio`'s codec.
//!
//! # Deferred (with engineering reasons)
//!
//! - Node-side accept-loop / multi-peer pool: `DistServer::bind` registers with
//!   EPMD (v0.5 C2 `ALIVE2_REQ`) and returns a `DistListener` that *holds* the
//!   registration for its lifetime; visible-node mode is
//!   `DistServer::with_visibility(true)`. The accept *loop* + unified pool live
//!   in the node coordinator (v0.5 C3, `dreamvm-node`) -- a layer-8 wire crate
//!   gets no execution loop or upward deps. C3 added the *primitives* this crate
//!   exposes for the coordinator to compose into a unified pool:
//!   `DistServer::accept_peer[_with_timeout]` and `DistClient::connect_peer`
//!   return an established `PeerConnection` *without* storing it (the coordinator
//!   owns the single pool); `PeerConnection::{poll, send_term, send_reg,
//!   notify_local_exit}` are the per-peer drive/send primitives; and
//!   `DistClient::set_visibility` flips the dialer's `DFLAG_PUBLISHED` so a
//!   visible node dials out visible. `PeerConnection` is re-exported at the crate
//!   root.
//! - Auto-reconnect on net_tick timeout: v0.4; no production workload forces
//!   this at v0.3.
//! - `nodes/0` / `node()` BIFs: no stable local name in client-only mode;
//!   land with visible-node mode.
//! - `:erpc` integration (`erly-rpc-tokio`): consumed at C2.
//! - Cross-node monitor with alias demonitor: needs the alias-table from F1's
//!   deferred `monitor/3 alias` work; lands together at v0.4.
//!
//! # Differential oracle (ADR 0008)
//!
//! The OTP distribution protocol is the oracle by construction: conformance is
//! tested via the actual round-trip against a pinned OTP node.  There is no
//! separate xtask-generated oracle file for this crate; the live round-trip is
//! the authoritative test.  `tests/live_node.rs` drives DREAM's initiator
//! against an `erl -sname` node (env-gated); `tests/loopback_acceptor.rs` drives
//! an initiator against DREAM's acceptor over localhost (runs everywhere).
//!
//! # Layer
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`.  Depends on:
//! `dreamvm-term` (4), `dreamvm-atom-table` (5), `dreamvm-mailbox` (5),
//! `dreamvm-error` (5), `dreamvm-process` (6), `erly-erldist-tokio`,
//! `erly-epmd-tokio`, `erly-symbols`.
//!
//! See `docs/crates/dreamvm-distribution.md` for the canonical scope doc.

pub mod client;
pub mod cn_san_verifier;
pub mod dist_link_table;
pub mod dist_out_queue;
pub mod error;
pub mod local_identity;
pub mod router;
pub mod server;
pub mod term_conv;
pub mod tls_config;
pub mod transport;

pub use client::{DistClient, NodeDownCause, PeerConnection, PollOutcome};
pub use dist_link_table::{DistLinkTable, DistLocalMonitorTable, DistMonitorTable};
pub use dist_out_queue::{DEFAULT_DIST_BUF_BUSY_LIMIT, DistOutQueue, DistOutQueueShared};
pub use error::DistError;
pub use local_identity::LocalNodeIdentity;
pub use router::{
    ApplyOutcome, RouteOutcome, apply_events_to_table, collect_dist_events, route_message,
};
pub use server::DistServer;
pub use tls_config::{DistTlsConfig, PeerVerifyMode};
pub use transport::{DistListenerHandle, DistTransport};
