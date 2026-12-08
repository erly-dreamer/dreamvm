//! Inspect a compiled Erlang, Elixir, or Gleam module from Rust. A `.beam`
//! file stores bytecode alongside named sections called chunks. Like Erlang's
//! `beam_lib`, [`ParsedBeam`] lets you read the module's public functions,
//! imports, and debug information without loading the module into a VM.
//!
//! # Quick start
//!
//! ```toml
//! [dependencies]
//! erly-beam = "0.1"
//! ```
//!
//! List the exports of a compiled module. Save this as `src/main.rs` and
//! run `cargo run -- path/to/module.beam` with a file from your build.
//!
//! ```no_run
//! use erly_beam::ParsedBeam;
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let path = std::env::args_os().nth(1).ok_or("supply a .beam file")?;
//!     let bytes = std::fs::read(path)?;
//!     let module = ParsedBeam::parse(&bytes)?;
//!     for export in module.exports()? {
//!         println!("{}/{}", export.name, export.arity);
//!     }
//!     Ok(())
//! }
//! ```
//!
//! Each line gives a function name and its argument count, so `start/0` and
//! `start/1` identify different entry points. The list comes from the compiled
//! file and works even when the source is unavailable.
//!
//! # Working with chunks
//!
//! - [`probe`] recognizes an uncompressed BEAM header. [`ParsedBeam::parse`]
//!   checks the container and decodes its atom table (the module's names).
//! - [`ParsedBeam::imports`] lists calls into other modules. [`ParsedBeam::dbgi`]
//!   reads optional debug information and identifies encrypted payloads.
//! - To edit metadata, take owned chunks with [`ParsedBeam::to_chunks`], then
//!   write them back with [`encode_chunks`]. [`ParsedBeam::module_md5`] computes
//!   the module identity used by Erlang's `beam_lib:md5/1`.
//!
//! # Feature flags
//!
//! - `deflate` (default) reads gzip-wrapped modules and compressed literal
//!   tables using a Rust decompressor.
//! - `disasm` decodes bytecode instructions. `ez` reads Erlang application
//!   archives, and `companion` provides bundled companion modules.
//! - `serde` enables Serde support on the shared symbol and term types.

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]

mod chunk;
#[cfg(feature = "companion")]
pub mod companion;
mod dbgb;
#[cfg(feature = "disasm")]
pub mod disasm;
mod error;
#[cfg(feature = "ez")]
pub mod ez;
mod iff;
mod recs;
pub mod stub_synth;

// Foreign types this crate's own surface hands back:
// `DebugInfo::Erlang.abstract_code` is a `Term`, `BeamError::EtfDecode`
// sources a `DecodeError`, every function / module name is an `Atom`,
// and `BeamError::BadAtomConstruction` sources an `AtomError`.
pub use erly_etf::{DecodeError, Term};
pub use erly_symbols::{Atom, AtomError};

pub use chunk::{DebugInfo, Export, Import, LineEntry, LineFile, LineTable, Local};
pub use dbgb::{
    AtomOrBinary, BeamDebugCall, BeamDebugInfo, BeamDebugItem, BeamFrameSize, BeamVarMapping,
    BeamVarName, BeamVarValue, DebugInfoChunkError, DebugInfoEntry, RawAtomOrBinary, RawCall,
    RawDebugInfo, RawDebugItem, RawFrameSize, RawVarMapping, RawVarName, RawVarValue,
    debug_info_entries, decode_dbgb_chunk,
};
pub use error::{BeamError, EncodeError};
pub use iff::{
    AtomEncoding, Chunk, ChunkId, MAX_DECOMPRESSED_BEAM_BYTES, ParsedBeam, RawChunk,
    decompress_beam, encode_chunks, module_md5_from_chunks,
};
pub use recs::{
    NativeRecordDef, NativeRecordDefault, NativeRecordField, RecsChunkError, decode_recs_chunk,
};
pub use stub_synth::{
    CompanionFnStub, CompanionStubSpec, CompanionSynthError, is_spec_verified, stamp_spec_verified,
    synthesize_companion_stub,
};

/// Return `true` if `bytes` looks like a BEAM IFF container.
///
/// Checks `bytes[0..4] == b"FOR1"` and `bytes[8..12] == b"BEAM"`,
/// length-guarded (minimum probe length: 12 bytes). These are the
/// two mandatory magic fields in the EA IFF 1985 form header:
/// `FOR1` at offsets 0-3 and `BEAM` at offsets 8-11 (after the
/// 4-byte big-endian declared form size at offsets 4-7).
///
/// The check is byte-level and never allocates; it reuses the same
/// two-field guard that [`ParsedBeam::parse`] performs at step 1.
/// False positives are bugs; false negatives on inputs shorter than
/// 12 bytes are acceptable.
///
/// Reference: `lib/compiler/src/beam_asm.erl::build_chunks/1` and
/// `lib/stdlib/src/beam_lib.erl` in the OTP source tree.
///
/// This function never panics, even on empty input.
pub fn probe(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[0..4] == b"FOR1" && &bytes[8..12] == b"BEAM"
}
