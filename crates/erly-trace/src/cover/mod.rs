//! Read OTP `cover:export/1,2` `.coverdata` files into typed file
//! declarations and bump counters.
//!
//! `.coverdata` is the on-disk format Erlang's `cover` tool writes
//! when you call `cover:export/2`. Each framed item is either a
//! `{file, Module, FilePath}` declaration naming the source file for
//! a module, or a `{#bump{module, function, arity, clause, line},
//! Count}` counter recording how many times an executable line fired
//! during the coverage run. This crate turns those bytes into a typed
//! [`CoverData`] you can walk, filter, and aggregate.
//!
//! ## Quick start
//!
//! Build a single `{file, Module, FilePath}` frame from bytes and
//! read it back:
//!
//! ```
//! use erly_trace::cover::{parse, CoverItem};
//! use erly_etf::{encode_with_prefix, Term};
//! use erly_symbols::Atom;
//!
//! // .coverdata framing: a 1-byte length prefix, then the
//! // term_to_binary(item) payload.
//! let item = Term::Tuple(vec![
//!     Term::Atom(Atom::known("file")),
//!     Term::Atom(Atom::known("mymod")),
//!     Term::List {
//!         elements: b"src/mymod.erl"
//!             .iter()
//!             .map(|b| Term::SmallInteger(*b))
//!             .collect(),
//!         tail: Box::new(Term::Nil),
//!     },
//! ]);
//! let payload = encode_with_prefix(&item);
//! let mut frame = Vec::new();
//! frame.push(payload.len() as u8);
//! frame.extend_from_slice(&payload);
//!
//! let data = parse(&frame).unwrap();
//! match &data.items()[..] {
//!     [CoverItem::FileDecl { module, source_path }] => {
//!         assert_eq!(module.as_str(), "mymod");
//!         assert_eq!(source_path, "src/mymod.erl");
//!     }
//!     other => panic!("unexpected items: {other:?}"),
//! }
//! ```
//!
//! ## Background
//!
//! Erlang's `cover` tool instruments compiled bytecode to count how
//! many times each executable expression runs, then writes the
//! accumulated counts with `cover:export/2`. The resulting
//! `.coverdata` file is a sequence of length-framed Erlang external
//! term format (ETF) blobs: each frame holds either a file
//! declaration or a bump counter for one line of one clause of one
//! function. `cover:import/1` reads the same format back; this crate
//! exposes the parse path to Rust tooling.
//!
//! If you are coming from Rust and have not used `cover` before: think
//! of `.coverdata` as a coverage output, analogous to the `lcov`
//! tracefiles emitted by `llvm-cov` or `tarpaulin`, but framed with
//! Erlang's term format rather than record-per-line text.
//!
//! ## Main entry points
//!
//! - [`CoverData`] - the parsed file: a flat list of [`CoverItem`]s
//!   in file order, with [`modules`](CoverData::modules) and
//!   [`bumps`](CoverData::bumps) filters for the two common walks.
//! - [`CoverItem`] - one framed item: a `FileDecl` (module-to-source
//!   mapping) or a [`Bump`] counter.
//! - [`Bump`] - one line counter: module, function, arity, clause,
//!   line, and the fire count.
//! - [`parse`] - parse a byte slice into a [`CoverData`], sans-io.
//! - [`parse_iter`] - stream items one frame at a time without
//!   materialising the whole file.
//! - [`open`] - convenience wrapper around [`parse`] that reads the
//!   bytes from disk.
//! - [`CoverError`] - typed errors for every malformed-input shape
//!   (framing truncation, ETF decode failure, unexpected term shape,
//!   out-of-range integer).
//!
//! ## Related crates
//!
//! - [`erly_etf`] - decodes each frame's payload (the bytes produced
//!   by Erlang's `term_to_binary/1`).
//! - [`erly_symbols`] - the [`Atom`] type used for module and function
//!   names, re-exported here.
//!
//! ## Runtime stance and limitations
//!
//! Read-only. There is no encoder: this crate does not produce
//! `.coverdata` bytes for `cover:import/1` to consume.
//!
//! [`parse`] and [`parse_iter`] are sans-io: no sockets, no runtime,
//! no threads. [`open`] uses `std::fs` synchronously; if you need an
//! async read, read the bytes yourself and hand them to [`parse`].
//!
//! The `serde` feature (off by default) adds `Serialize` and
//! `Deserialize` derives on [`CoverData`], [`CoverItem`], and [`Bump`]
//! for tool builders that want to render or cache analyses.
//!
//! OTP 26 wrote a third on-disk shape (`{Module, Clauses}` clause
//! data) alongside file declarations and bumps; OTP 27 removed both
//! the write and the `cover:import/1` case that read it. This crate
//! matches OTP 27 and surfaces the legacy shape as
//! [`CoverError::Otp26ClauseDataNotSupported`] rather than parsing it.


pub mod model;
mod error;
mod parse;
mod types;

pub use error::CoverError;
pub use model::{
    BranchCoverage, BranchKind, BranchLabel, ClauseCoverage, CoverPath, CoverageMode,
    CoverageSnapshot, FunctionCoverage, LineCoverage, ModuleCoverage,
};
pub use parse::CoverItemIter;
pub use types::{Bump, CoverData, CoverItem};

// Re-export the types carried by public fields and error variants
// (`CoverEvent::FileDecl { module }`, `CoverError::Etf`) so callers need
// no direct `erly-etf` / `erly-symbols` dependency.
pub use erly_etf::DecodeError;
pub use erly_symbols::Atom;

use std::path::Path;

/// Open a `.coverdata` file. Reads bytes, parses every item, and
/// returns a fully-materialised [`CoverData`].
///
/// Never panics on user input. All structural problems surface as
/// typed [`CoverError`] variants.
pub fn open(path: impl AsRef<Path>) -> Result<CoverData, CoverError> {
    let path = path.as_ref().to_path_buf();
    let bytes = std::fs::read(&path).map_err(|source| CoverError::Io {
        path: path.clone(),
        source,
    })?;
    let mut data = parse(&bytes)?;
    data.path = Some(path);
    Ok(data)
}

/// Parse `.coverdata` bytes (sans-io). Same parse path [`open`] uses.
pub fn parse(bytes: &[u8]) -> Result<CoverData, CoverError> {
    parse::parse_bytes(bytes)
}

/// Streaming iterator over framed items. Yields one item per
/// iteration in file order; returns `None` at clean EOF. Once an
/// error is yielded the iterator stops.
///
/// Suitable for very large exports where the caller folds over items
/// rather than materialising the full [`CoverData`].
pub fn parse_iter(bytes: &[u8]) -> CoverItemIter<'_> {
    parse::parse_iter_bytes(bytes)
}
