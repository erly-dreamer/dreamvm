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
//!
//! // Without the `named_table` option the name atom stays unregistered: this
//! // table is anonymous and is addressed by the returned `handle` tid
//! // reference, while the name remains visible as `ets:info(T, name)`.
//! let ((table, _handle), overflow) = region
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
//! assert!(overflow.is_none());
//! assert_eq!(registry.table_count(), 1);
//!
//! let (inserted, overflow) = region
//!     .with_heap_mut(|h| {
//!         let row = h.alloc_tuple2(RawWord::small(1), RawWord::small(42));
//!         table.insert_in_heap(h, owner, None, row)
//!     })
//!     .expect("heap mut");
//! assert!(overflow.is_none());
//! inserted.expect("insert");
//!
//! let (found, overflow) = region
//!     .with_heap_mut(|h| table.lookup_in_heap(h, owner, None, RawWord::small(1)))
//!     .expect("heap mut");
//! assert!(overflow.is_none());
//! assert!(
//!     !found.expect("lookup").is_nil(),
//!     "the inserted row is found by key"
//! );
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
//! - [`CORE_ETS_BIF_TABLE`] and [`CORE_ETS_COMPAT_BIF_TABLE`]: DREAM's direct
//!   entrypoints and `#[bif]` compatibility wrappers for the `ets:*` surface
//!   (`ets:new/2`, `insert/2`, `lookup/2`, `select/2`, `match_spec_compile/1`,
//!   `info/1,2`), plus selected `ets:internal_*` and `erts_internal:*` helpers.
//! - [`bind_core_ets_registry`] and [`with_active_core_ets_registry`]: bind a
//!   VM's registry for BIF execution.
//! - [`TableType`], [`AccessMode`], [`WriteConcurrency`], and [`TableId`]:
//!   table configuration and identity types.
//!
//! See `docs/reference/otp-implementation-differences.md` for storage
//! guarantees and ordering differences.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod registry;
pub mod types;

pub use registry::*;
