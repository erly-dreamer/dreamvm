//! The `NodeSubstrate` seam (ADR 0034).
//!
//! A single **sans-io** trait, [`NodeSubstrate`], that erly's OTP-service host
//! crates (supervisor, gen_server, pg, global, code, io, net_kernel, erpc)
//! target instead of a concrete `&mut Node`. It is *sans-io applied to the
//! process substrate*: the trait exposes only the **non-blocking** operations
//! the host logic performs (spawn, send, monitor, link, exit, register,
//! reply); **all waiting is driver-supplied**. The consumer polls its own
//! substrate and feeds the resulting [`SubstrateEvent`]s into the host. The
//! trait carries no `recv`, no `poll(timeout)`, no `await`.
//!
//! Three runtime shapes implement it from one synchronous definition:
//!
//! - `erly-node-blocking` -- the driver blocks on `node.poll(timeout)`; trait
//!   ops are direct `NodeCore` (`Rc<RefCell<…>>`) mutations.
//! - `erly-node-tokio` -- the driver `await`s its async mailbox / accept loop;
//!   trait ops mutate the actor / `Arc<Mutex<NodeCore>>` state. The `await`
//!   lives in the consumer's loop, not behind a trait method, so the sync
//!   trait suffices.
//! - A bring-your-own cooperative scheduler (DREAM) -- the VM's scheduler runs
//!   the host logic on the owning thread and yields at reduction boundaries;
//!   trait ops map onto the VM's process table, and the impl charges
//!   reductions / yields inside itself, invisible to the host.
//!
//! See `docs/decisions/0034-node-substrate-seam.md` for the design rationale
//! and `docs/crates/erly-node-substrate.md` for the scope doc.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod event;
mod events;
mod options;
mod spawn;
mod substrate;
mod system;
mod value_types;

pub use event::{MonitorDownTarget, SubstrateEvent, try_from_down_object};
pub use events::{NodeDownCause, PeerDirection, node_down_reason_term};
pub use options::SpawnOptions;
pub use spawn::{SpawnMfa, SpawnOpts, SpawnRequest, SpawnResponse};
pub use substrate::NodeSubstrate;
pub use system::{
    DebugCmd, LogCmd, LogToFileCmd, StatsCmd, SystemMessage, SystemMessageEnvelope,
    classify_system_message, try_decode_system_message,
};
pub use value_types::{
    GenCallEnvelope, GenCallTag, LinkTarget, SendTarget, monitor_target_to_down_target,
    monitor_target_to_term, try_strip_gen_cast,
};
