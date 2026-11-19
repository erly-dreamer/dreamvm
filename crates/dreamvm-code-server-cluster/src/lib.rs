#![forbid(unsafe_code)]

//! Coordinate cluster-wide hot code reloads as a two-phase commit (2PC).
//!
//! DREAM's single-node hot reload swaps a new module version into the
//! two-generation [`dreamvm_core_code::CodeServer`] registry and drives the
//! `code_change/3` callback chain on affected processes. This crate turns that
//! per-node atomic swap into a cluster-wide coordinated transaction so every
//! participating node commits the same generation.
//!
//! This is `code:load_file`-style reload, not relup or `release_handler`.
//!
//! # Quick start
//!
//! [`CoreClusterReload`] (aliased as [`ClusterReload`]) is a pure state
//! machine: feed it events and execute the actions it returns.
//!
//! ```
//! use dreamvm_code_server_cluster::{
//!     ClusterReload, ClusterReloadAction, ClusterReloadConfig, CoreClusterReloadMsg,
//! };
//!
//! let mut coord = ClusterReload::new("a@host", ClusterReloadConfig::default());
//! let bytecode = vec![1, 2, 3];
//! let actions = coord
//!     .submit(1, "my_mod", bytecode, None, vec!["b@host".to_string()])
//!     .unwrap();
//! assert!(matches!(
//!     actions.as_slice(),
//!     [ClusterReloadAction::Broadcast {
//!         msg: CoreClusterReloadMsg::Prepare { .. }
//!     }]
//! ));
//! ```
//!
//! # Main entry points
//!
//! - [`CoreClusterReload`] / [`ClusterReload`]: sans-I/O 2PC state machine for
//!   coordinator and participant roles, including canary pins and rollback.
//! - [`encode_core_reload_wire`] and [`decode_core_reload_wire`]: zero-AST
//!   ETF v131 wire codec over `dreamvm-core-heap::etf_wire`.
//! - [`ClusterReloadMsg`], [`encode_message`], and [`decode_message`]:
//!   source-erased `erly_etf::Term` codec for transport adapters.
//!
//! # Related crates
//!
//! - `dreamvm-core-code` owns `.beam` bytecode validation (`beam_loader`) and
//!   the two-generation [`CodeServer`](dreamvm_core_code::CodeServer).
//! - `dreamvm-node` owns the distributed node transport and `nodedown` signals.
//!
//! # Runtime stance
//!
//! Pure sans-I/O: no async, no filesystem reads, and no sockets. Prepare-side
//! validation decodes candidate bytecode through `dreamvm-core-code` so
//! malformed modules are rejected before staging.

pub mod codec;
pub mod core_cluster_reload;

pub use codec::*;
pub use core_cluster_reload::*;

/// Primary alias for [`CoreClusterReload`].
pub type ClusterReload = CoreClusterReload;
/// Primary alias for [`CoreClusterReloadAction`].
pub type ClusterReloadAction = CoreClusterReloadAction;
/// Primary alias for [`CoreClusterReloadConfig`].
pub type ClusterReloadConfig = CoreClusterReloadConfig;
/// Primary alias for [`CoreClusterReloadError`].
pub type ClusterReloadError = CoreClusterReloadError;
/// Primary alias for [`CoreCodeChangeDirection`].
pub type CodeChangeDirection = CoreCodeChangeDirection;
/// Primary alias for [`CoreReloadRole`].
pub type Role = CoreReloadRole;
/// Primary alias for [`CoreSlotStatus`].
pub type SlotStatus = CoreSlotStatus;
/// Primary alias for [`CoreUpdateId`].
pub type UpdateId = CoreUpdateId;
