//! `dreamvm-term`: the foundational data model for DREAM.
//!
//! # What this crate is
//!
//! Defines `Term` -- the universal value currency across every
//! BEAM-facing surface in DREAM (BIFs, interpreter, mailbox,
//! distribution) -- and the in-VM identity wrappers (`AtomIndex`,
//! `Pid`, `Ref`, `Port`, `NodeName`) that appear inside `Term`'s
//! `Repr` variants, plus `BifRef` (an IR operand handle; NOT a
//! `Repr` variant -- see `bif_ref` module).
//!
//! # What this crate owns
//!
//! - The `Term(Repr)` newtype and the `Repr` enum.
//! - In-VM identity wrappers that carry DREAM's packed layout while
//!   delegating identity semantics to `erly-symbols` (per ADR 0004).
//! - `PartialEq` / `Eq` / `PartialOrd` / `Ord` / `Hash` on `Term`
//!   matching BEAM's term ordering.
//! - Conversion helpers (`From`/`Into`) between `Term`, `Repr`, and
//!   the underlying identity types.
//!
//! # What this crate does not own
//!
//! - Atom interning and table management (`dreamvm-atom-table`).
//! - Exception machinery (`dreamvm-error`).
//! - BIF dispatch table population (`dreamvm-bif-erlang` and family).
//! - ETF encode / decode (`erly-etf`).
//! - Map and binary heap layout -- deferred to v0.2 with `dreamvm-gc`.
//! - Bigint arithmetic -- deferred to v0.2 with the allocator subsystem.
//!
//! # Layer
//!
//! Layer 4 (foundation). Depends only on `erly-symbols`. No DREAM
//! crate dependencies. Pure data + algorithms; no async, no I/O.
//!
//! # BEAM term ordering
//!
//! `PartialOrd` / `Ord` on `Term` implement BEAM's total ordering:
//!
//! ```text
//! number < atom < ref < fun < port < pid < tuple < map < nil < list < binary
//! ```
//!
//! Fun and binary are absent in v0.1; the rank slots are reserved in
//! the ordering code. See `term::term_rank` for the mapping.

mod atom_index;
mod bif_ref;
pub mod binary_builder;
mod float_fmt;
mod identity;
pub mod match_context;
pub mod resource;
mod term;

pub use atom_index::AtomIndex;
pub use bif_ref::{BifRef, BifResolver};
pub use binary_builder::{BinaryBuilder, BuildError, BuildFlags};
pub use float_fmt::format_float;
pub use identity::{NodeName, Pid, Port, Ref, next_ref_counter, ref_counter_words};
pub use match_context::{BinaryMatchContext, BitExtractError, FieldFlags};
pub use resource::{ErasedResource, ResourceRef};
pub use term::{FunClosure, FunKind, Repr, SortedMap, Term, UNTABLED_GEN};
