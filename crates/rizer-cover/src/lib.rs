//! Read-only parser for OTP `cover:export/1,2` `.coverdata` files.
//!
//! `.coverdata` is a sequence of framed items written by
//! `cover.erl::write/2`. Each item carries either a
//! `{file, Module, FilePath}` declaration or a
//! `{#bump{module, function, arity, clause, line}, Count}` counter.
//! The framing is a 1-byte length prefix; blobs that compress past
//! 255 bytes use a `{'$size', N}` indirection wrapper. See the scope
//! doc at `docs/crates/rizer-cover.md` for the full format and
//! design rationale.
//!
//! Layer 3 composition crate. [`parse`] and [`parse_iter`] are
//! sans-io; [`open`] uses `std::fs` synchronously. No tokio, no
//! async-std, no salsa.
//!
//! ## Quick start
//!
//! ```no_run
//! let data = rizer_cover::open("coverage.coverdata").unwrap();
//! for (module, path) in data.modules() {
//!     println!("{module:?}: {path}");
//! }
//! let total: u64 = data.bumps().map(|b| b.count).sum();
//! println!("total bump count: {total}");
//! ```
//!
//! ## Streaming
//!
//! ```no_run
//! let bytes = std::fs::read("big.coverdata").unwrap();
//! for result in rizer_cover::parse_iter(&bytes) {
//!     match result {
//!         Ok(item) => { let _ = item; }
//!         Err(e) => panic!("decode failed: {e}"),
//!     }
//! }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod parse;
mod types;

pub use error::CoverError;
pub use parse::CoverItemIter;
pub use types::{Bump, CoverData, CoverItem};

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
