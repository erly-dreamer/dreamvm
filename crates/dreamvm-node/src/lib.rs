//! `dreamvm-node` -- per-node coordinator for DREAM.
//!
//! # What this crate is
//!
//! The v0.3 in-VM coordinator that sits between the distribution transport
//! layer (`dreamvm-distribution`) and the DREAM process model
//! (`dreamvm-process`, `dreamvm-mailbox`).
//!
//! `DreamNode` wraps `erly_node_tokio::Node` (peer-connection lifecycle) and
//! owns:
//!
//! - A per-peer connection map (one `DistClient` entry per peer at v0.3).
//! - Incoming dist signal routing: EXIT / DOWN / LINK / MONITOR -> the target
//!   process's typed `SignalQueue` via `Process::push_signal`.
//! - Incoming dist message routing: SEND / REG_SEND -> the target process's
//!   mailbox (the registered-name table that resolves REG_SEND lives in
//!   `dreamvm-process::ProcessTable`, shared with the `erlang:register/2` BIF
//!   surface; the distribution router resolves names against it directly).
//! - Outbound SEND: DREAM term -> ETF -> dist wire via `DistClient::send`.
//! - The local-process-exit hook that drives the reverse `DOP_EXIT` /
//!   `DOP_MONITOR_P_EXIT` to remote peers that linked to or monitored the
//!   dying process (`DreamNode::exit_local_process`).
//!
//! # v0.3 scope
//!
//! - Single connection per peer (multi-peer pool is a v0.5 concern).
//! - REG_SEND routing enabled (resolved against `ProcessTable`'s name table).
//!
//! # v0.5 C2: visible-node mode (EPMD registration + inbound acceptor)
//!
//! `DreamNode::listen` binds a distribution listener and registers the node
//! with EPMD (`ALIVE2_REQ`) via a `DistServer` acceptor, so peers discover
//! DREAM by name (`port_please` / `net_adm:ping` / `nodes/0`). The coordinator
//! holds the bound `DistListener` -- which owns the live EPMD registration --
//! for the node's lifetime; it is the L9 lifecycle owner of that handle.
//! `with_visibility(true)` advertises `DFLAG_PUBLISHED` (visible vs hidden).
//!
//! # v0.5 C3: unified multi-peer cluster pool + accept loop
//!
//! Inbound-accepted and outbound-dialed peers fold into ONE pool
//! (`HashMap<String, PooledPeer>`), each tagged with its [`PeerDirection`].
//! `accept_loop` continuously accepts inbound peers (over the L8 single-accept
//! primitive) into the pool; `connect` adds outbound peers to the same pool;
//! `poll_all` drives every peer in one step (collapsing C2's separate
//! `poll_all` + `poll_accepted`); `nodes` / `nodes_connected` enumerate the
//! pool (visible vs hidden per negotiated `DFLAG_PUBLISHED`); `broadcast` fans a
//! term out to all peers (the D2 cross-node hot-reload seam). The accept loop
//! lives here at L9 (the coordinator owns execution); `dreamvm-distribution`
//! (L8) stays a pure wire crate with no loop. The `poll_all` per-peer
//! close-detection is the C4 nodedown seam.
//!
//! # Deferred
//!
//! - **Node-down signal fan-out (C4)**: Engineering reason: when a peer
//!   disconnects, DREAM must deliver exit/DOWN signals to local processes
//!   linked to or monitoring remote processes on that peer. C3 structures the
//!   pool so `poll_all`'s per-peer close detection is the hook point; the
//!   fan-out itself is C4.
//! - **Cross-node monitor `{alias, demonitor}` semantics**: Engineering reason:
//!   the alias table ships with F1's deferred `monitor/3 alias` work; they
//!   land together at v0.4.
//!
//! # Differential oracle (ADR 0008)
//!
//! Distribution coordination has no separate xtask-generated oracle file.
//! The OTP distribution protocol is the oracle by construction: conformance
//! is tested via actual round-trips against a pinned OTP node (the `live_node`
//! integration test in `tests/`). This matches the policy established in
//! `dreamvm-distribution`.
//!
//! # OTP citations
//!
//! - Node identity and registration: `erts/emulator/beam/erl_node_tables.c`.
//! - Registered-name table: `erts/emulator/beam/register.c`
//!   (`erts_register_name` / `erts_whereis_name_to_id`).
//! - Signal routing: `erts/emulator/beam/dist.c` (per-opcode handlers) and
//!   `erts/emulator/beam/erl_proc_sig_queue.c` (signal enqueue path).
//! - SEND routing: `dist.c:2530-2545` (`erts_proc_lookup` + `erts_queue_message`).
//! - REG_SEND routing: `dist.c case DOP_REG_SEND` (`erts_whereis_name` + `erts_queue_message`).
//! - Reverse exit on local death: `erts_proc_sig_send_dist_link_exit` /
//!   `erts_proc_sig_send_dist_monitor_down`.
//!
//! # Layer
//!
//! Layer 9 per `crates/xtask/src/main.rs::layer_map`. Depends on:
//! `dreamvm-term` (4), `dreamvm-atom-table` (5), `dreamvm-mailbox` (5),
//! `dreamvm-error` (5), `dreamvm-process` (6), `dreamvm-distribution` (8,
//! downward), and the erly externals `erly-node-tokio`, `erly-erldist-tokio`
//! (the `DistListener` type the coordinator holds for the EPMD registration),
//! `erly-symbols`. As the L9 coordinator it owns the execution lifecycle (the
//! held EPMD registration, the accept primitives); `dreamvm-distribution` (L8)
//! stays a pure wire crate.
//!
//! See `docs/crates/dreamvm-node.md` for the canonical scope doc.

pub mod error;
pub mod node;

pub use error::NodeCoordError;
pub use node::{DreamNode, InboundAcceptor, PeerDirection, SeedDialOutcome};
