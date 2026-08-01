//! Server-side file host for the BEAM `file` / `prim_file` protocol.
//!
//! Where `erly-file` lets a Rust tool *call out* to a remote BEAM
//! node's `file` module, this crate lets a Rust-side BEAM node *be*
//! the thing that answers `file:` / `prim_file:` requests against its
//! own local filesystem.
//!
//! ## Quick start
//!
//! The host is generic over [`erly_node_substrate::NodeSubstrate`]: you
//! construct it with your concrete substrate (blocking or tokio) and
//! drive it from your event loop.
//!
//! ```ignore
//! use erly_file_host_core::{FileHost, FileHostConfig, FileRoot};
//!
//! let root = FileRoot::new("/srv/beam".into());
//! let config = FileHostConfig::default(); // read-only
//! let mut host = FileHost::with_substrate(&mut substrate, root, config)?;
//!
//! // In the drive loop, when a file request arrives:
//! host.handle_event(&mut substrate, event)?;
//! ```
//!
//! The `blocking` and `tokio` sibling crates provide ready-made drive
//! loops. Use this core crate directly only if you have a custom
//! substrate (for example, DREAM).
//!
//! ## Background
//!
//! OTP's `file` module is fronted by a `file_server_2` process that
//! receives `{io_request, Sender, ReplyAs, Request}` messages and
//! replies with `{io_reply, ReplyAs, Result}`. Lower-level operations
//! (`prim_file`) bypass the server and call the filesystem driver
//! directly. A Rust-side BEAM node that wants its `file:consult`,
//! `file:read_file`, etc. to work must answer these requests.
//!
//! If you are coming from Rust and have not worked with BEAM: in
//! Erlang, file I/O goes through a registered process (the
//! `file_server`), not a direct syscall. When a BEAM process calls
//! `file:read_file("path")`, the file server receives the request,
//! performs the I/O, and sends back the result. This crate implements
//! the server side of that exchange against a local filesystem root.
//!
//! **Substrate-generic** means the host logic does not depend on a
//! specific runtime. The `NodeSubstrate` trait supplies the primitives
//! the host needs (send to mailbox, spawn process, apply VM function).
//! The blocking and tokio crates provide concrete substrate
//! implementations; a BYO-runtime caller implements the trait once
//! and gets the file host with no runtime porting effort.
//!
//! ## Main types
//!
//! - [`FileHost`] - the host handle. Construct via
//!   [`FileHost::with_substrate`]. Drive via
//!   [`FileHost::handle_event`] in your event loop.
//! - [`PreparedFileEvent`] / [`CompletedFileEvent`] - the split execution
//!   seam for runtime bridges that must move synchronous filesystem work to
//!   a designated worker and return to the substrate only to reply.
//! - [`FileHostConfig`] - controls whether writes are allowed and
//!   other policy. Default is read-only.
//! - [`FileRoot`] - the filesystem root that all requests are resolved
//!   against. Path traversal outside the root is rejected.
//! - [`FileHostError`] - typed errors from request handling.
//! - `fs_ops` module - the filesystem operation implementations
//!   (`read_file`, `list_dir`, path-based `read_file_info`, handle-based
//!   `read_handle_info`, etc.).
//! - `posix` module - the POSIX error code enum returned in file
//!   operations, matching OTP's `file:format_error/1`.
//!
//! ## Related crates
//!
//! - `erly-file-host-blocking` - blocking drive loop over
//!   `erly-node-blocking`.
//! - `erly-file-host-tokio` - async drive loop over `erly-node-tokio`.
//! - `erly-file` - the client-side codec (queries a *remote* BEAM
//!   node's file module).
//! - `erly-node-substrate` - the runtime abstraction this host is
//!   generic over.
//!
//! ## Runtime stance
//!
//! Substrate-generic. No direct runtime dependency; the synchronous
//! [`FileHost::handle_event`] path composes prepare, filesystem execution,
//! and substrate completion on the caller's chosen thread. Async bridges can
//! run the middle step elsewhere without moving the substrate. The only
//! audited `unsafe` is the libc FFI in `fs_ops`:
//! `gmtime_r` / `localtime_r` for reading OTP-faithful calendar tuples, and
//! `chown` / `chmod` / `utime` / `timegm` / `mktime` for the
//! `write_file_info` set path (see the `#[allow(unsafe_code)]` blocks in
//! `fs_ops`).

// `deny` (not `forbid`) so the audited libc FFI in `fs_ops` can carry
// precisely-scoped `#[allow(unsafe_code)]` blocks: `broken_down_time`
// (`gmtime_r` / `localtime_r`, reading `{time, local | universal}` calendar
// tuples) and the `write_file_info` set path (`chown` / `chmod` / `utime`, plus
// `timegm` / `mktime` for calendar-to-POSIX conversion). Every other module
// stays unsafe-free.
#![deny(unsafe_code)]
#![warn(missing_docs)]

mod config;
mod device;
mod encoding;
mod error;
pub mod fs_ops;
mod host;
pub mod posix;
mod request;

pub use config::{FileHostConfig, FileRoot};
pub use device::apply_result_message;
pub use error::FileHostError;
pub use host::{CompletedFileEvent, FileHost, PreparedFileEvent};

// Types this crate's public surface hands back or demands, re-exported so a
// consumer needs no direct dependency on the crate that defines them.
// `NodeSubstrate` / `SubstrateEvent` are the substrate contract the drive
// methods are bounded on; the `erly-file` trio is what every `fs_ops`
// signature speaks in.
//
// `NodeSubstrate` is re-exported as an *authoring* surface -- a
// bring-your-own-runtime caller writes `impl NodeSubstrate for MyNode`
// against this root -- so the vocabulary of the trait's own methods
// comes with it: `GenCallEnvelope`, `LinkTarget`, `SendTarget`,
// `SpawnOptions`, `SpawnResponse`, `TimerError`, `Atom`,
// `MonitorTarget` and `Ref`.
pub use erly_etf::Term;
pub use erly_file::{FileInfo, FileTimeFormat, PosixError};
pub use erly_node_substrate::{
    GenCallEnvelope, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions, SpawnResponse,
    SubstrateEvent, TimerError,
};
pub use erly_symbols::{Atom, MonitorTarget, Pid, Ref};
