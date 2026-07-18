//! Erlang ports for child processes, inherited descriptors, and DREAM's
//! built-in port drivers.
//!
//! [`PortTable`] is the scheduler-owned runtime state. It coordinates canonical
//! port identities, asynchronous child I/O, owner cleanup, port data, limits,
//! and introspection. [`Port`] represents an OS-backed port; [`RamFilePort`] and
//! [`IpTracerPort`] provide the linked-in drivers required by OTP applications.
//!
//! Live port BIFs need scheduler context and are dispatched by the interpreter.
//! [`BIF_REGISTRY`] keeps their MFAs available to workspace inventory and
//! resolution tooling.
//!
//! See `docs/crates/dreamvm-port.md` for supported operations, runtime behavior,
//! and compatibility limits.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod dispatch;
pub mod ip_tracer;
pub mod ops;
mod port;
mod port_id;
pub mod ram_file;
mod table;

pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};
pub use ip_tracer::{IpTracerPort, OP_BINARY, OP_DROP, frame_binary, frame_drop};
pub use ops::{BangOpResult, dispatch_bang_op, port_connected_message};
pub use port::{PacketMode, Port, PortConfig, PortMessage, SpawnIo};
pub use port_id::PortIdGenerator;
pub use ram_file::{RamFilePort, RamReply};
pub use table::{PortDownObject, PortMonitor, PortMonitorDown, PortSnapshot, PortTable};
