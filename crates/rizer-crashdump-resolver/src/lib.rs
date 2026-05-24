//! Heap-pointer resolver over a parsed OTP crash dump.
//!
//! Consumes an already-parsed [`rizer_crashdump::CrashDump`] (with term
//! sections materialised via [`rizer_crashdump::CrashDump::load_all_terms`]
//! or per-section `parse_*` calls) and follows
//! [`rizer_crashdump::types::TermValue::HeapPointer`] references through the
//! dump's global address space, producing fully-materialised [`ResolvedTerm`]
//! values.
//!
//! Five outcome markers distinguish resolution failures from each other:
//! - [`ResolvedTerm::Cycle`]: the pointer was reached again during this
//!   traversal (genuine structural cycle).
//! - [`ResolvedTerm::NonexistingBinary`]: RefcBinary (`Yc` tag) whose
//!   backing `=binary:` section was never registered in the dump. OTP
//!   renders this as `#CDVNonexistingBinary`.
//! - [`ResolvedTerm::IncompleteHeap`]: SubBinary (`Ys` tag) deref failure
//!   or general heap-pointer miss (address not in addr map). OTP renders
//!   the Ys case as `#CDVIncompleteHeap`.
//! - [`ResolvedTerm::Truncated`]: a binary-bearing entry was found, but
//!   the cited `offset + size` slices past the available byte span (the
//!   `=binary` section was truncated).
//! - [`ResolvedTerm::DepthCut`]: resolution stopped at the configured
//!   maximum depth.
//!
//! See `docs/crates/rizer-crashdump-resolver.md` for the full scope,
//! design rationale, and open questions.
//!
//! Layer 4 per ADR 0001 (depends on `rizer-symbols` layer 1 and
//! `rizer-crashdump` layer 3). View crate per ADR 0010. Sans-io per
//! ADR 0002. Optional serde per ADR 0014.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod options;
mod resolved;
mod resolver;

pub use options::ResolveOptions;
pub use resolved::ResolvedTerm;
pub use resolver::{HeapResolver, OwnerOf};
