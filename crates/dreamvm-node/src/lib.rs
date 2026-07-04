//! `dreamvm-node` -- per-node coordinator for DREAM.
//!
//! # What this crate is
//!
//! The in-VM coordinator that sits between the distribution transport
//! layer (`dreamvm-distribution`) and the DREAM process model
//! (`dreamvm-process`, `dreamvm-mailbox`).
//!
//! `DreamNode` wraps `erly_node_tokio::Node` (peer-connection lifecycle) and
//! owns:
//!
//! - A unified multi-peer connection pool (`HashMap<String, PooledPeer>`, one
//!   entry per peer, tagged with its [`PeerDirection`]).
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
//! # Core routing scope
//!
//! - Unified multi-peer pool (inbound-accepted + outbound-dialed peers in one
//!   pool keyed by node name).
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
//! # v0.5 C4: node-down signal fan-out (peer disconnect)
//!
//! On peer disconnect, `poll_all` runs `nodedown_fanout` before dropping the
//! pool entry: `Signal::Exit { reason: noconnection }` to every local process
//! linked across the dead peer, `Signal::Down { reason: noconnection }` to every
//! local process monitoring a remote pid on it (the `local_monitors` table), and
//! `{nodedown, Node}` to `monitor_nodes` subscribers. The symmetric twin of the
//! `exit_local_process` reverse-exit hook.
//!
//! # Deferred
//!
//! - **Cross-node monitor `{alias, demonitor}` semantics**: Engineering reason:
//!   needs the alias table from the deferred `monitor/3 alias` work. v0.6-IN.
//!
//! # Differential oracle (ADR 0008)
//!
//! Distribution coordination has no separate xtask-generated oracle file.
//! The OTP distribution protocol is the oracle by construction: conformance is
//! tested via actual round-trips against a pinned OTP node and live private-EPMD
//! peers. Beyond the `live_node` coordinator round-trip, the suite covers
//! EPMD-visible registration (`epmd_visible_node`), the unified multi-peer pool
//! (`multi_peer_pool`), concurrent drive (`concurrent_drive`), nodedown fan-out
//! (`nodedown_fanout`), wire-identity resolution (`local_pid_wire_identity`),
//! and pg host wiring + cross-node convergence (`pg_host_wiring`,
//! `pg_cross_node_convergence`). This matches the policy established in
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

pub mod epmd_dispatch;
pub mod error;
pub mod node;

pub use error::NodeCoordError;
pub use node::{DreamNode, InboundAcceptor, PeerDirection, SeedDialOutcome};
