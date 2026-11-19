//! Per-VM storage for Erlang's `persistent_term` BIFs.
//!
//! Each VM owns a [`PersistentTermTable`]. BEAM calls use the interpreter's
//! resident request holder, which borrows that VM's table and imports results
//! into the calling process heap. The lexical registrations in [`dispatch`]
//! make the MFAs discoverable and fail closed when a call has no VM context.
//!
//! Rust integrations may seed or inspect the same table with owned values:
//!
//! ```
//! use dreamvm_persistent_term::PersistentTermTable;
//! use dreamvm_term::{OwnedTerm, VmIdentityDomain, VmIdentityRuntimeOwner};
//!
//! let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
//! let (owner, _lease) = runtime.claim_term_domain_owner().unwrap();
//! let table = PersistentTermTable::new_in_domain(owner.fragment_publication_domain());
//! table.put(OwnedTerm::portable_small(1).unwrap(),
//!           OwnedTerm::portable_small(7).unwrap()).unwrap();
//! let value = table.lookup(OwnedTerm::portable_small(1).unwrap())
//!     .unwrap().unwrap();
//! assert_eq!(value.as_portable_small(), Some(7));
//! ```
//!
//! Keep the Term owner alive while publishing new bindings. Closing it refuses
//! later writes; retained table values remain readable. A value returned by
//! lookup may be used in another write: source-qualified literals copy into
//! the destination binding, while ordinary runtime aliases keep their copy
//! semantics.
//!
//! A table publishes immutable Store versions under one exclusive lock.
//! Readers retain a version before traversal, so later writes cannot reclaim
//! a value they still hold. Point writes compare and prepare the replacement
//! before publication. The final version assignment performs no semantic
//! work and cannot fail.

#[doc(hidden)]
pub mod core_bifs;
pub mod dispatch;
mod store;

#[doc(hidden)]
pub use core_bifs::core_bif_link_anchor;
pub use dispatch::{BIF_REGISTRY, BifFn};
pub use store::{PersistentTermTable, ResidentPutNewOutcome};
