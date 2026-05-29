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
//! - Initiator-only: DREAM connects out, does not accept inbound connections.
//!   (Visible-node mode with EPMD registration defers to v0.5.)
//! - REG_SEND routing enabled (resolved against `ProcessTable`'s name table).
//!
//! # Deferred
//!
//! - **Multi-peer connection pool**: Engineering reason: the v0.3 acceptance
//!   criterion is single-peer; pool fan-out is needed for v0.5 Phoenix
//!   LiveView clustering. `DreamNode` stores at most one `DistClient` per
//!   peer node name in a `HashMap`; the API is pool-shaped so the v0.5
//!   upgrade is additive.
//! - **Visible-node mode (EPMD server registration + inbound acceptor)**:
//!   Engineering reason: inbound connection handling requires the acceptor
//!   half of the dist handshake (`erly-erldist-tokio` async acceptor path),
//!   which has an open bug at erly v0.1. Deferred to v0.5 with the pool.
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
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends on:
//! `dreamvm-term` (4), `dreamvm-atom-table` (5), `dreamvm-mailbox` (5),
//! `dreamvm-error` (5), `dreamvm-process` (6), `dreamvm-distribution` (8,
//! same-layer DAG), `erly-node-tokio`, `erly-symbols`.
//!
//! See `docs/crates/dreamvm-node.md` for the canonical scope doc.

pub mod error;
pub mod node;

pub use error::NodeCoordError;
pub use node::DreamNode;
