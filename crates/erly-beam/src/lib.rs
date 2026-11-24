//! Read and write BEAM files: the IFF container format that holds
//! compiled Erlang, Elixir, and Gleam modules.
//!
//! Parse a `.beam` file into typed chunks, walk the atom table,
//! exports, imports, locals, line table, literals, and debug info,
//! and re-emit the bytes. The decoder matches `beam_lib` from OTP;
//! the encoder produces bytes that `beam_lib` accepts on load.
//!
//! ## Quick start
//!
//! ```
//! use erly_beam::{probe, ParsedBeam};
//!
//! // A minimal valid BEAM file: FOR1 header, BEAM tag, and the five
//! // mandatory chunks (AtU8 with a zero atom count, then Code, ExpT,
//! // ImpT, StrT with empty payloads).
//! let beam: &[u8] = b"FOR1\x00\x00\x00\x30BEAM\
//!     AtU8\x00\x00\x00\x04\x00\x00\x00\x00\
//!     Code\x00\x00\x00\x00\
//!     ExpT\x00\x00\x00\x00\
//!     ImpT\x00\x00\x00\x00\
//!     StrT\x00\x00\x00\x00";
//!
//! assert!(probe(beam));
//!
//! let parsed = ParsedBeam::parse(beam).unwrap();
//! assert_eq!(parsed.atoms().len(), 0);
//! assert_eq!(parsed.chunks().len(), 5);
//!
//! // Round-trip back to identical bytes.
//! let reencoded = parsed.encode().unwrap();
//! assert_eq!(reencoded.as_slice(), beam);
//! ```
//!
//! ## Background
//!
//! A `.beam` file is an EA IFF 1985 form: a leading `FOR1` magic
//! word, a 32-bit big-endian form size, a `BEAM` type tag, then a
//! sequence of chunks. Each chunk has a 4-byte ASCII id (`AtU8`,
//! `Code`, `ExpT`, ...), a 32-bit payload size, the payload bytes,
//! and zero to three pad bytes to align the next chunk on a 4-byte
//! boundary. `beam_asm.erl` writes the container; `beam_lib.erl`
//! reads it back.
//!
//! If you are coming from Rust and have not worked with the BEAM
//! before: a `.beam` file is the compiled output of an Erlang,
//! Elixir, or Gleam module, analogous to a `.class` file for the
//! JVM or a `.o` object for a native toolchain. Several chunk types
//! (`Attr`, `CInf`, `Dbgi`, `Docs`, `LitT`) carry payloads encoded
//! with Erlang's external term format; those are decoded through
//! [`erly_etf`].
//!
//! ## Main entry points
//!
//! - [`ParsedBeam`] - the parsed container, borrowed from the input
//!   bytes. Call its accessors to reach each decoded chunk.
//! - [`probe`] - cheap byte-level check for the `FOR1`/`BEAM` magic.
//!   Use it to route bytes to this parser when a tool handles several
//!   BEAM-adjacent formats.
//! - [`module_md5_from_chunks`] - compute the module identity digest
//!   matching `beam_lib:md5/1`, with the `FunT` `OldUniq` field
//!   zeroed as OTP does before hashing.
//! - [`BeamError`] / [`EncodeError`] - typed errors for every
//!   malformed-input shape (truncation, bad magic, out-of-range atom
//!   indices, malformed version-0 Line tables, decompression failure,
//!   unexpected term shape in an ETF-bearing chunk).
//!
//! ## Related crates
//!
//! - [`erly_etf`] - decodes the ETF payloads carried by the `Attr`,
//!   `CInf`, `Docs`, `Dbgi`, and `LitT` chunks.
//! - [`erly_symbols`] - the [`Atom`] type used in
//!   the atom table, exports, imports, and locals.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: no sockets, no runtime, no threads, no logging. The
//! parser borrows from the input buffer; call [`ParsedBeam::encode`]
//! to obtain owned bytes.
//!
//! `LitT` decompression uses the pure-Rust `zlib-rs` `flate2` backend (no
//! system libz). Encrypted `Dbgi` payloads are surfaced as the
//! [`DebugInfo::Encrypted`] variant; decryption is out of scope.
//! Enable `feature = "disasm"` for `Code` chunk instruction disassembly
//! (`disasm`), `feature = "companion"` for the bundled companion BEAM matrix
//! (`companion`), and `feature = "ez"` for `.ez` archive reading (`ez`).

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
