//! `dreamvm-port`: Erlang Port driver mechanism for DREAM.
//!
//! ## What this crate is
//!
//! Implements the Erlang Port mechanism: an OS-process or pipe wrapper exposed
//! to Erlang code as a Pid-like identifier. Implements `open_port/2` for the
//! `{spawn, Cmd}` and `{spawn_executable, Path}` port types, plus
//! `port_command/2`, `port_close/1`, and `port_info/1-2`.
//!
//! ## OTP citations
//!
//! - `open_port/2`: `erts/preloaded/src/erlang.erl` line 7960.
//! - Port message shapes `{Port, {data, Data}}`, `{Port, eof}`,
//!   `{Port, closed}`, `{Port, {exit_status, N}}`:
//!   `erts/emulator/beam/io.c` `deliver_read_message` line 3353.
//! - `port_command/2`: `erts/preloaded/src/erlang.erl` line 11944.
//! - `port_close/1`: `erts/preloaded/src/erlang.erl` line 12105.
//! - `port_info/1-2`: `erts/preloaded/src/erlang.erl` line 12248.
//!
//! ## Scope doc
//!
//! `docs/crates/dreamvm-port.md`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod dispatch;
pub mod io_accounting;
pub mod ip_tracer;
pub mod ops;
mod port;
mod port_id;
pub mod ram_file;
mod table;

pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};
pub use ip_tracer::{IpTracerPort, OP_BINARY, OP_DROP, frame_binary, frame_drop};
pub use ops::{BangOpResult, dispatch_bang_op, port_connected_message};
pub use port::{PacketMode, Port, PortConfig, PortMessage};
pub use port_id::PortIdGenerator;
pub use ram_file::{RamFilePort, RamReply};
pub use table::{PortSnapshot, PortTable};
