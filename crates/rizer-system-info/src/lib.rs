//! Typed live wrapper over `erlang:system_info/1`, `erlang:system_flag/2`,
//! `erlang:statistics/1`, `erlang:memory/0,1`, and `erlang:nodes/0,1,2`.
//!
//! A tool builder calls [`SystemInfoLive::system_info`],
//! [`SystemInfoLive::statistics`], [`SystemInfoLive::memory`], or
//! [`SystemInfoLive::nodes`] and gets back typed values -- without
//! hand-assembling RPC envelopes or per-key term decoding.
//!
//! See `docs/crates/rizer-system-info.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-blocking` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use rizer_system_info::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//!     SystemInfoKey, SystemInfoLive,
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
//! let mut live = SystemInfoLive::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default()
//! ).unwrap();
//!
//! let schedulers = live.schedulers_online().unwrap();
//! println!("schedulers online: {schedulers}");
//!
//! let mem = live.memory().unwrap();
//! println!("total memory: {:?}", mem.total);
//!
//! live.close();
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod decoding;
mod encoding;
mod error;
mod keys;
mod types;

pub use client::SystemInfoLive;
pub use error::{SystemInfoLiveError, TermDescription};
pub use keys::{
    MemoryType, MicrostateAccountingAction, MultiSchedulingBlockState, MultiSchedulingState,
    NodeFilter, NodesInfoOptions, StatisticsKey, SystemFlag, SystemFlagPrevious, SystemInfoKey,
};
pub use rizer_erldist_blocking::Adapter;
pub use types::{
    BuildKind, EmuFlavor, MemorySnapshot, NodeInfo, NodeTypeInfo, SchedulerWallTime,
    StatisticsValue, SystemInfo, SystemInfoValue, TimeOffset, TimeWarpMode,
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
        RpcEnvelope, encode_memory_call, encode_memory_one_call, encode_nodes_call,
        encode_nodes_filtered_call, encode_nodes_with_info_call, encode_statistics_call,
        encode_system_flag_call, encode_system_info_call,
    };
}
