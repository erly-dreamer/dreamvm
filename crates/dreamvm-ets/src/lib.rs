//! **Internal DREAM runtime crate for Erlang Term Storage (ETS).**<br>
//! For the public Rust SDK, use [`dreamvm`](https://docs.rs/dreamvm) (`dreamvm = "0.1"`).
//!
//! A [`CoreEtsRegistry`] holds a VM's named and anonymous tables. Each
//! [`CoreEtsTable`] stores rows outside the owning process's heap, so other
//! processes can read or write them according to the table's [`AccessMode`].
//! When the owner exits, the registry transfers the table to its heir if
//! one is available, or removes it.
//!
//! [`TableType`] selects a set, ordered set, bag, or duplicate bag.
//! [`TableId`] identifies a table and [`WriteConcurrency`] configures
//! concurrent writes. The runtime binds the registry with [`bind_core_ets_registry`]
//! and selects it for a call with [`with_active_core_ets_registry`].
//! [`CORE_ETS_BIF_TABLE`] and [`CORE_ETS_COMPAT_BIF_TABLE`] expose the
//! built-in functions that OTP's `ets` module calls.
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

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod registry;
pub mod types;

pub use registry::*;
