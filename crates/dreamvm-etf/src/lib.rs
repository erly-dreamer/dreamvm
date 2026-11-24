#![forbid(unsafe_code)]
#![warn(missing_docs)]

//! Erlang External Term Format (ETF, version `131`) wire encoding and decoding
//! directly on `dreamvm-core-heap` and `dreamvm-core-word`.
//!
//! [`term_to_binary`] and [`binary_to_term_to_heap_with_opts`] translate
//! between live or detached `RawWord` heaps and version-131 ETF byte streams
//! without allocating an intermediate AST. Optional zlib compression (`tag 80`),
//! `LOCAL_EXT` (`tag 121`) lookup2 block hashing, safe atom/pid/port/reference
//! admission, `used` byte-offset reporting, and `erts_internal:term_to_string/2`
//! size bounds are supported directly on the wire codec.
//!
//! # Example
//!
//! ```
//! use dreamvm_core_heap::etf_wire::{EtfContext, VmIdentity};
//! use dreamvm_core_heap::region::RegionOwner;
//! use dreamvm_core_word::{AtomTable, NodeIdentityTable, RawWord};
//! use dreamvm_etf::{CoreTermToBinaryOpts, binary_to_term_to_heap, term_to_binary_with_opts};
//!
//! let atoms = AtomTable::with_bootstrap();
//! let nodes = NodeIdentityTable::new();
//! let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);
//! let ctx = EtfContext {
//!     atoms: &atoms,
//!     nodes: &nodes,
//!     local_id: &local_id,
//!     cold_table: None,
//! };
//!
//! let mut owner = RegionOwner::with_capacity(1024, 256);
//! let bytes = owner
//!     .with_turn_read(RawWord::small(42), |read, root| {
//!         term_to_binary_with_opts(read, root.raw(), ctx, CoreTermToBinaryOpts::default())
//!     })
//!     .expect("turn read")
//!     .expect("encode small integer");
//! let (decoded, _) = owner
//!     .with_heap_mut(|h| binary_to_term_to_heap(&bytes, h, ctx).expect("decode small integer"))
//!     .expect("heap mut");
//! assert_eq!(decoded.root, RawWord::small(42));
//! ```

pub mod core_wire;

pub use core_wire::*;
/// Re-exported from `erly-etf`: the ETF `minor_version` selector.
pub use erly_etf::MinorVersion;
pub(crate) use erly_symbols::term_hash::SelectedBlockHash;
