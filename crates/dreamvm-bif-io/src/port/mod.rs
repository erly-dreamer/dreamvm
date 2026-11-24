//! Erlang ports: child processes, inherited descriptors, and built-in port
//! drivers for DREAM (`#![forbid(unsafe_code)]`).

#![forbid(unsafe_code)]

pub mod core_port_host;
pub mod errno;
mod inet;
pub mod ram_file;
pub mod read_framing;
pub mod trace_file;
pub mod trace_ip;

pub use core_port_host::*;
pub use errno::errno_name;
pub use inet::{CodeServerSource, InetHost, InetProto};
pub use ram_file::{RamFilePort, RamFilePrepareError, RamReply, RamReplyHead};
pub use read_framing::{OsReadFraming, PacketMode, PortMessage, PreparedReadStep};
pub use trace_file::{TraceFileDriver, TraceFileStartError};
pub use trace_ip::{TraceIpDriver, TraceIpStartError};
