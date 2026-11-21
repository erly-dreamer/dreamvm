//! Erlang ports: child processes, inherited descriptors, and built-in port
//! drivers for DREAM.
//!
//! [`CorePortHost`] runs OS child processes (`{spawn, Cmd}` and
//! `{spawn_executable, Path}`), inherited descriptors (`{fd, In, Out}`), and
//! built-in drivers (`ram_file_drv`) directly over
//! `dreamvm_core_actor::io_port_driver` (`PortTable`, `PortId`, `PortCell`, and
//! `PortDelivery`) and `PidSlotDirectory`.
//!
//! # Example
//!
//! ```
//! use std::sync::Arc;
//!
//! use dreamvm_core_actor::PidSlotDirectory;
//! use dreamvm_core_code::CodeServer;
//! use dreamvm_core_word::AtomTable;
//! use dreamvm_port::CorePortHost;
//!
//! let atoms = Arc::new(AtomTable::with_bootstrap());
//! let dir = PidSlotDirectory::new(
//!     2,
//!     atoms.intern("kill"),
//!     atoms.intern("killed"),
//!     atoms.intern("noproc"),
//! );
//! let code = Arc::new(CodeServer::new());
//! let host = CorePortHost::new(dir, &atoms, Arc::new(move || Arc::clone(&code)), 1024, 65_536);
//! assert!(host.live_ports().is_empty());
//! ```
//!
//! # Background: what a BEAM port is
//!
//! On the BEAM, a port is a VM-owned handle to an external resource, typically
//! a child OS process or an open file descriptor. An owning process sends bytes
//! with `port_command/2` and receives framed output as `{Port, {data, Bytes}}`
//! mailbox messages. When the child terminates, the owner receives an exit
//! signal or `{Port, {exit_status, N}}` when `exit_status` is enabled.
//!
//! # Main entry points
//!
//! - [`CorePortHost`] and [`CorePortErr`]: VM port registry, child process and
//!   descriptor I/O, framing (`stream`, `{packet, 1|2|4}`, `{line, L}`),
//!   `busy_limits_port` watermarks, links, monitors, and `Port ! Message`.
//! - [`RamFilePort`], [`RamReply`], and [`RamReplyHead`]: the in-VM
//!   `ram_file_drv` driver backing `file:open(Bin, [ram, ...])`.
//! - [`OsReadFraming`], [`PacketMode`], and [`PortMessage`]: stream, packet,
//!   and line-buffered byte framing state machine.
//! - [`errno_name`]: OTP POSIX `erl_errno_id` atom mapping.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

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
