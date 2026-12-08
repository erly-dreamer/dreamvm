#![forbid(unsafe_code)]
#![warn(missing_docs)]

//! **Internal DREAM runtime crate for Erlang External Term Format (ETF).**<br>
//! For the public Rust SDK, use [`dreamvm`](https://docs.rs/dreamvm) (`dreamvm = "0.1"`).
//!
//! [`term_to_binary`] encodes a VM term as ETF version 131 bytes.
//! [`binary_to_term_to_heap_with_opts`] decodes those bytes directly into a
//! process heap. [`CoreTermToBinaryOpts`] controls compression and the ETF
//! minor version. [`CoreBinaryToTermOpts`] configures safe decoding, and
//! [`CoreDecodedTerm`] reports the root term and the number of bytes consumed.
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
