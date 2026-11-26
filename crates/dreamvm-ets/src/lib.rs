//! Process-independent Erlang Term Storage (ETS) for DREAM.
//!
//! [`CoreEtsRegistry`] owns a VM's named and anonymous ETS tables, access
//! policies, owner-exit heir transfers, `safe_fixtable/2` anchors, pagination
//! continuations, and compiled match specifications. Table rows live in
//! `SPACE_DETACHED` slabs backed by `dreamvm-core-heap::ets_full` and accounted
//! under `OriginAlloc<Ets>`, keeping storage independent of individual process
//! heaps.
//!
//! # Example
//!
//! ```
//! use dreamvm_core_heap::region::RegionOwner;
//! use dreamvm_core_word::{AtomTable, RawWord};
//! use dreamvm_ets::{AccessMode, CoreEtsCreateOptions, CoreEtsRegistry, TableType};
//!
//! let atoms = AtomTable::with_bootstrap();
//! let registry = CoreEtsRegistry::new();
//! let owner = RawWord::pid(1, 0);
//! let mut region = RegionOwner::with_capacity(1024, 256);
//! let _ = region
//!     .with_heap_mut(|h| {
//!         registry
//!             .create_table(
//!                 h,
//!                 &atoms,
//!                 owner,
//!                 atoms.intern("cache"),
//!                 CoreEtsCreateOptions {
//!                     table_type: TableType::Set,
//!                     access: AccessMode::Public,
//!                     ..CoreEtsCreateOptions::default()
//!                 },
//!                 None,
//!             )
//!             .expect("create table")
//!     })
//!     .expect("heap mut");
//! assert_eq!(registry.table_count(), 1);
//! ```
//!
//! # Background: ETS for a Rust reader
//!
//! In BEAM applications, ETS provides concurrent in-memory key-value and bag
//! tables (`set`, `ordered_set`, `bag`, and `duplicate_bag`) owned by a
//! spawning process rather than stored inside a single actor's garbage-collected
//! heap. A named table is addressed by an atom; an anonymous table is addressed
//! by an opaque reference (`tid`). When the owning process exits, the table is
//! either transferred to a configured `heir` process or removed from the
//! directory immediately, reclaiming its storage once the last [`CoreEtsTable`]
//! handle drops.
//!
//! # Main entry points
//!
//! - [`CoreEtsRegistry`] and [`CoreEtsTable`]: VM-wide table directory, access
//!   checks, heir handoff, `give_away/3`, and `safe_fixtable/2`.
//! - [`CORE_ETS_BIF_TABLE`] and [`CORE_ETS_COMPAT_BIF_TABLE`]: complete OTP
//!   `ets:*` BIF surface (`ets:new/2`, `insert/2`, `lookup/2`, `select/2`,
//!   `match_spec_compile/1`, `info/1,2`, and internal `stdlib` helpers).
//! - [`bind_core_ets_registry`] and [`with_active_core_ets_registry`]: bind a
//!   VM's registry for BIF execution.
//! - [`TableType`], [`AccessMode`], [`WriteConcurrency`], and [`TableId`]:
//!   table configuration and identity types.
//!
//! See `docs/reference/otp-implementation-differences.md` for storage
//! guarantees and ordering differences.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod core_rehost;
pub mod types;

pub use core_rehost::*;
