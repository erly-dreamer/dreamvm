//! Typed live wrapper over `erlang:process_info/1,2` and
//! `erlang:processes/0`.
//!
//! A tool builder calls [`ProcessInfoLive::info`] or
//! [`ProcessInfoLive::info_items`] and gets back an [`Option<ProcessInfo>`]
//! with optional fields per requested item -- without hand-assembling RPC
//! envelopes or per-key term decoding.
//!
//! See `docs/crates/rizer-process-info.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-blocking` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use rizer_process_info::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//!     Item, ProcessInfoLive,
//! };
//! use rizer_symbols::NodeName;
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("rizer@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let mut live = ProcessInfoLive::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default()
//! ).unwrap();
//!
//! // Enumerate all live processes.
//! let pids = live.list_processes().unwrap();
//! println!("processes: {}", pids.len());
//!
//! if let Some(pid) = pids.first() {
//!     // Query the default 17-item set.
//!     if let Some(info) = live.info(pid).unwrap() {
//!         println!("status: {:?}", info.status);
//!     }
//!
//!     // Query a specific subset.
//!     let items = &[Item::Memory, Item::Reductions, Item::MessageQueueLen];
//!     if let Some(info) = live.info_items(pid, items).unwrap() {
//!         println!("memory: {:?}", info.memory);
//!     }
//! }
//!
//! live.close();
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]
// `ProcessInfoLiveError::DecodeItem` contains an `Item` which can hold an
// arbitrary Term via the `DictionaryKey(Term)` variant. Boxing the Item
// would change the public API shape and complicate every match site. The
// error type is only ever stored ephemerally (not in hot-path collections),
// so the size is acceptable. The lint is suppressed crate-wide.
#![allow(clippy::result_large_err)]

mod client;
mod decoding;
mod encoding;
mod error;
mod items;
mod types;

pub use client::ProcessInfoLive;
pub use error::{ProcessInfoLiveError, TermDescription};
pub use items::Item;
pub use rizer_erldist_blocking::Adapter;
pub use types::{
    BinaryRef, DictionaryEntry, GarbageCollection, LastCalls, LinkTarget, MaxHeapSize,
    MessageQueueData, Mfa, MfaLocation, MonitorBy, MonitorTarget, ProcessInfo, ProcessPriority,
    ProcessStatus, StackFrame, StackFrameArity, Suspending,
};

// Re-export upstream dist / connection types consumers compose with.
pub use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_blocking::ConnectOptions;

/// Internal encoding helpers, exposed for tests only.
///
/// Production consumers should not depend on this module: shape and
/// signatures may change without notice. The integration tests under
/// `tests/encoding.rs` exercise the encoders here.
#[doc(hidden)]
pub mod _internals {
    pub use crate::encoding::{
        RpcEnvelope, encode_process_info_call, encode_process_info_items_call,
        encode_processes_call,
    };
}
