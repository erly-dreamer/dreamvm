//! `dreamvm-etf` -- the single home for DREAM-term <-> external-term-format
//! conversion and the `term_to_binary` / `binary_to_term` codec.
//!
//! # Why this crate exists
//!
//! The DREAM-Term <-> `erly_etf::Term` conversion (`dream_to_etf` /
//! `etf_to_dream`) used to live in `dreamvm-distribution` at layer 8. The
//! `erlang:term_to_binary/1,2` and `binary_to_term/1,2` BIFs live in
//! `dreamvm-bif-erlang` at layer 6 and cannot depend upward, so they had no
//! way to reach the conversion -- the BIFs were simply missing.
//!
//! `dreamvm-etf` is layer 5, below both `dreamvm-bif-erlang` (6) and
//! `dreamvm-distribution` (8). It owns the conversion once; both consumers
//! delegate to it. `dreamvm-distribution` keeps its `term_conv` module as a
//! thin error-mapping wrapper so its existing call sites and tests are
//! unchanged.
//!
//! # Surface
//!
//! - [`dream_to_etf`] / [`etf_to_dream`]: the canonical conversion.
//! - [`term_to_binary`] / [`binary_to_term`]: the 131-prefixed external-format
//!   codec built on the conversion plus erly-etf's `encode_with_prefix` /
//!   `decode_with_prefix`.
//! - [`EtfError`]: the typed error for unsupported shapes and malformed bytes.
//!
//! # Layer
//!
//! Layer 5 (see `crates/xtask/src/main.rs::layer_map`). Deps: `erly-etf` (2),
//! `erly-symbols` (identity types), `dreamvm-term` (4), `dreamvm-atom-table`
//! (5, same-layer DAG). The same-layer dep is acyclic: nothing at layer 5
//! depends back on `dreamvm-etf`.

mod codec;
mod conv;
mod decode;
mod encode;
mod error;

pub use codec::{
    DecodeLimits, binary_to_term, binary_to_term_used, binary_to_term_with_opts, intern_atoms,
    prescan_atoms_safe, term_to_binary, term_to_binary_opts,
};
pub use conv::{
    dream_to_etf, dream_to_etf_for_format, dream_to_etf_unindexed, etf_to_dream,
    etf_to_dream_unindexed,
};
/// Re-exported from `erly-etf`: the ETF `minor_version` selector for
/// [`term_to_binary_opts`].
pub use erly_etf::MinorVersion;
pub use error::EtfError;
