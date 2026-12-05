//! Decode Gleam per-module type cache (`.cache`) files into typed Rust
//! values.
//!
//! Each Gleam module compiled with type information produces a `.cache`
//! file under `build/<target>/<package>/_gleam_artefacts/<mod>.cache`.
//! This crate reads those bytes into an owned [`ModuleInterface`] covering
//! the module's type signatures, value constructors, record accessors,
//! source spans, cross-module references, and replayed warnings.
//! [`encode`] writes them back.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_syntax::gleam_cache::parse;
//!
//! let bytes = std::fs::read(
//!     "build/dev/erlang/my_package/_gleam_artefacts/my_mod.cache",
//! )
//! .expect("read cache file");
//!
//! let module = parse(&bytes).expect("decode cache");
//! println!("{} (package {})", module.name, module.package);
//! ```
//!
//! ## Background
//!
//! A `.cache` file holds the typed interface of a compiled Gleam module.
//! The compiler writes it so downstream modules -- and language-server
//! queries -- can reason about a dependency's types and values without
//! re-parsing its source. If you are coming from Rust and have not worked
//! with Gleam before: `.cache` plays a role analogous to `.class` metadata
//! or a generated `.pb.rs`, but for the Gleam type system.
//!
//! The bytes are `bitcode`'s serde encoding (`bitcode::serialize` /
//! `bitcode::deserialize`) of the compiler's own `ModuleInterface` struct.
//! That encoding is **positional**: no field name or variant name reaches
//! the wire, only declaration order, variant index, and value width. So the
//! types in [`types`] are not a convenient re-modelling of Gleam's data,
//! they are a field-for-field mirror, and a reordered field or a widened
//! integer is a silent corruption or decode error. The [`types`] module
//! docs tabulate every place erly's spelling differs from Gleam's, and the
//! `gleam-core` differential test in `tests/differential.rs` is what keeps
//! the mirror honest.
//!
//! ## Supported Gleam versions
//!
//! **Gleam 1.19.2 and compatible releases in the 1.19+ `bitcode` series.**
//! Gleam 1.19.0 replaced `bincode` with `bitcode` and reshaped
//! `ModuleInterface` (removing cached `inline_functions`, generalising
//! constant binary operators, adding variant deprecation, and widening
//! label references to cover function arguments), so caches from 1.18 and
//! earlier (`bincode` in 1.16..=1.18, Cap'n Proto in 1.15 and earlier) are
//! different formats and this crate rejects them.
//!
//! There is no compatibility window to maintain across that boundary: the
//! Gleam build directory is stamped with a fingerprint of the compiler
//! version plus build-impacting flags, and the build directory selected for
//! the current target and mode is deleted whenever the fingerprint changes
//! (`compiler-core/src/build/project_compiler.rs`,
//! `check_gleam_version_and_build_configuration`). Build directories for
//! other targets and modes are left in place.
//!
//! `ModuleInterface` is compiler-internal and carries no stability
//! guarantee, so a future Gleam release may reshape it. A cache this crate
//! cannot model surfaces as [`GleamCacheError::Decode`] (including when
//! unconsumed trailing bytes remain), never as silently wrong data. See
//! `erly-syntax` docs for the version-support policy.
//!
//! ## Main entry points
//!
//! - [`parse`] -- decode the raw bytes of a `.cache` file into an owned
//!   [`ModuleInterface`]. The usual starting point.
//! - [`encode`] -- the inverse.
//! - [`probe`] -- cheap byte-level check for the cache framing. Use it to
//!   route bytes to this parser when a tool handles several
//!   compiler-artifact formats.
//! - [`ModuleInterface`] -- the decoded module.
//! - [`GleamCacheError`] -- typed decode and encode failures.
//!
//! ## Related crates
//!
//! - `erly-beam` -- reads the `.beam` container Gleam also emits;
//!   use it for bytecode-level inspection where this crate covers the
//!   type-level metadata.
//! - `erly-etf` -- decodes Erlang external term format payloads carried by
//!   `.beam` chunks and Gleam 1.19+ `.abstr` files.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: no sockets, no runtime, no threads, no logging. The decoder
//! depends only on `serde`, `bitcode`, and `thiserror` (plus `std`); the
//! decoded [`ModuleInterface`] is fully owned (`Send + Sync + 'static`)
//! with no borrows into the input slice. No `unsafe`, no panics on user
//! input.
//!
//! Input is bounded up front by [`MAX_CACHE_BYTES`], and `bitcode` claims
//! backing slices out of the remaining input before allocating decoded
//! strings and containers, so a corrupt length prefix fails cleanly rather
//! than reserving the memory it claims to need. Nesting depth is not
//! bounded -- see `CONTRIBUTING.md`.

#![deny(clippy::unwrap_used, clippy::panic)]

pub mod bigint;
pub mod error;
pub mod types;
pub mod version;

pub(crate) mod parse;
pub(crate) mod probe;

pub use bigint::{BigInt, Sign};
pub use error::GleamCacheError;
pub use parse::{MAX_CACHE_BYTES, encode, parse};
pub use probe::{MAX_PROBE_NAME_LEN, probe};
pub use types::ModuleInterface;
pub use version::{Identifier, Version, VersionParseError};
