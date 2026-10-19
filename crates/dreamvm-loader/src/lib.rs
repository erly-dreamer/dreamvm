//! Parse `.beam` files into the validated module definitions DREAM lowers for
//! execution.
//!
//! [`parse_beam`] decodes an in-memory `.beam` byte slice into a
//! [`ModuleRepr`]; [`load_beam`] adds the filesystem read. Container and
//! structural-chunk decoding come from `erly-beam-format`; instruction decoding
//! comes from `erly-beam-disasm`. The result is the gate that admits bytecode
//! for execution: malformed input is rejected with a typed [`LoaderError`]
//! rather than lowered.
//!
//! # Quick start
//!
//! ```no_run
//! # fn main() -> Result<(), dreamvm_loader::LoaderError> {
//! use dreamvm_loader::load_beam;
//!
//! let module = load_beam("factorial.beam")?;
//! assert!(!module.functions.is_empty());
//! # Ok(())
//! # }
//! ```
//!
//! # Background: the BEAM file format
//!
//! A `.beam` file is an IFF container of typed chunks: an `AtU8` atom table,
//! `Code` bytecode, `ExpT` exports, `ImpT` imports, `LitT` literals, and
//! several optional chunks. The loader validates each chunk it reads and
//! rejects malformed bytecode. A truncated container, a corrupt instruction
//! stream, or a chunk whose declared counts disagree with its bytes all
//! surface as a typed error. It also matches the reference runtime's policy of
//! rejecting modules compiled with the pre-OTP-20 latin-1-only `Atom` table.
//!
//! # Executable input
//!
//! Loading accepts ordinary IFF containers and compiler-produced gzip streams.
//! Decompression retains the declared FORM and validates the complete stream,
//! including trailing members. Storage growth is fallible; no extra default
//! byte quota is imposed.
//!
//! Final chunk occurrences supply executable tables. Empty optional tables are
//! absent; an unused string table may be omitted. Bytecode starts after the
//! checked declared Code header. Type versions 3 and 4 are validated; absent or
//! incompatible versions use the executable any-type fallback. References to
//! required table entries remain checked. Compile metadata is preserved as its
//! raw decoded term, independently of executable source locations.
//! Static local record creation requires its named `Recs` definition at load
//! time. Dynamic or external creation retains runtime record validation.
//!
//! # Main entry points
//!
//! - [`parse_beam`] decodes an in-memory byte slice.
//! - [`load_beam`] reads a file from disk, then delegates to [`parse_beam`].
//! - [`beamfile_module_md5`] validates raw executable structure for a digest
//!   query, without admitting instructions or interpreting compile metadata.
//! - [`ModuleRepr`] owns the decoded module tables, function bodies, and
//!   identity digests.
//! - [`LoadedModuleInfo`] is the small projection code ownership retains after
//!   lowering.
//! - [`RawBeamSha256`] is the exact source identity used for artifact and cache
//!   validation.
//!
//! # Related crates
//!
//! - `dreamvm-ir` lowers a [`ModuleRepr`] into executable code.
//! - `dreamvm-code-server` owns code-path lookup, module lifetime, and the
//!   async loading path that calls [`parse_beam`].
//! - `erly-beam-format` and `erly-beam-disasm` provide the sans-io chunk and
//!   instruction decoders this crate assembles.
//!
//! # Runtime stance
//!
//! Synchronous, deterministic, and free of an async runtime. [`load_beam`]
//! performs one `std::fs::read`; [`parse_beam`] is a pure in-memory
//! transformation. Callers that need non-blocking filesystem access read the
//! bytes in their own runtime and call [`parse_beam`], as
//! `dreamvm-code-server`'s async loader does. The crate has no dependency on
//! another DREAM runtime crate.

mod records;
pub use records::{RawRecordDef, RawRecordDefault, RawRecordField, RecordChunkError};

mod debug_info;
pub use debug_info::{
    DebugInfoChunkError, RawAtomOrBinary, RawCall, RawDebugInfo, RawDebugItem, RawFrameSize,
    RawVarMapping, RawVarName, RawVarValue,
};

use std::fmt;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use erly_beam_disasm::{Disassembly, ExecutableTables, Function, Lambda};
use erly_beam_format::{AtomEncoding, Export, Import, LineTable, Local, ParsedBeam};
use erly_etf::Term;
use erly_symbols::{Atom, Mfa};
use sha2::{Digest, Sha256};
use thiserror::Error;

// Re-export disassembler types that appear in the public API so callers
// don't need a direct erly-beam-disasm dependency to inspect function bodies.
pub use erly_beam_disasm::{Instruction, LiteralIndex, Opcode, Operand, SourceLocation};

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// SHA-256 of the exact complete byte slice accepted by [`parse_beam`].
///
/// This is deliberately distinct from OTP's module MD5. The OTP digest covers
/// a selected set of semantically significant chunks; this digest identifies
/// every input byte for build artifacts and cache validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RawBeamSha256([u8; 32]);

impl RawBeamSha256 {
    /// Hash one exact raw BEAM byte stream for persistent-artifact admission.
    ///
    /// Ordinary loading should continue to obtain this identity from
    /// [`parse_beam`], which only returns it after the BEAM file is accepted.
    /// Artifact admission is different: it compares the selected raw bytes
    /// with a previously validated source before deciding whether parsing is
    /// necessary for fallback.
    pub fn digest(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }

    /// Construct an identity from a previously computed canonical digest.
    ///
    /// Persistent artifact decoders use this after their own integrity and
    /// provenance checks. Ordinary BEAM parsing should continue to obtain the
    /// value from [`parse_beam`].
    pub const fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Borrow the canonical 32-byte digest.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Return the canonical 32-byte digest.
    pub const fn into_bytes(self) -> [u8; 32] {
        self.0
    }
}

impl fmt::Display for RawBeamSha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// Provenance of one executable module's source representation.
///
/// Modules produced by [`parse_beam`] are [`Self::RawBeam`]. Modules built by
/// hand or by an internal synthetic producer use [`Self::Synthetic`] rather
/// than inventing a digest for bytes that never existed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BeamSourceIdentity {
    /// Exact identity of a successfully parsed complete `.beam` byte stream.
    RawBeam(RawBeamSha256),
    /// No raw `.beam` byte stream exists for this module.
    #[default]
    Synthetic,
}

/// Durable format metadata retained for one installed module generation.
///
/// The full [`ModuleRepr`] is a transient lowering input. Code ownership only
/// needs this small projection after lowering: a canonical module identity,
/// OTP's module MD5, and the optional arity-zero entry marked by the compiler
/// for `-on_load` execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedModuleInfo {
    /// Canonical module atom from the BEAM atom table.
    pub name: Atom,
    /// Module identity digest per `beam_lib:md5/1`.
    pub md5: [u8; 16],
    /// Compiler-emitted `-on_load` entry, when present.
    pub on_load: Option<Mfa>,
}

/// Portable LitT roots retained before a runtime VM identity exists.
///
/// Source order is the root namespace. Equal values at distinct table
/// positions remain distinct roots, and decoded instruction and record
/// occurrences name them with [`LiteralIndex`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortableModuleLiteralImage {
    roots: Arc<[Term]>,
}

impl PortableModuleLiteralImage {
    /// Retain one exact decoded LitT table in wire order.
    #[must_use]
    pub fn new(roots: Vec<Term>) -> Self {
        Self {
            roots: roots.into(),
        }
    }

    /// Number of exact LitT roots.
    #[must_use]
    pub fn len(&self) -> usize {
        self.roots.len()
    }

    /// Whether the image contains no LitT roots.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    /// Borrow the exact root named by one decoded occurrence.
    #[must_use]
    pub fn get(&self, index: LiteralIndex) -> Option<&Term> {
        let index = usize::try_from(index.get()).ok()?;
        self.roots.get(index)
    }

    /// Iterate exact roots in source order.
    pub fn iter(&self) -> std::slice::Iter<'_, Term> {
        self.roots.iter()
    }

    pub(crate) fn as_slice(&self) -> &[Term] {
        &self.roots
    }
}

/// In-memory representation of a loaded BEAM module.
///
/// Produced by [`load_beam`] or [`parse_beam`] and consumed by `dreamvm-ir`.
#[derive(Debug, Clone)]
pub struct ModuleRepr {
    /// Identity of the exact source representation.
    ///
    /// [`parse_beam`] always sets this to [`BeamSourceIdentity::RawBeam`].
    /// Hand-built representations used by focused tests are synthetic.
    pub source_identity: BeamSourceIdentity,
    /// The module's name (atom-table index 1 per OTP convention).
    pub name: Atom,
    /// Full atom table, stored 0-based (wire indices are 1-based;
    /// `atoms[i - 1]` returns the atom at wire index `i`).
    pub atoms: Vec<Atom>,
    /// Exports: name / arity / code-label triples from the `ExpT` chunk.
    pub exports: Vec<Export>,
    /// Imports: module / name / arity triples from the `ImpT` chunk.
    pub imports: Vec<Import>,
    /// Local function table from the `LocT` chunk; empty when absent.
    pub locals: Vec<Local>,
    /// Label count declared by the `Code` chunk header.
    ///
    /// Every `label` definition must satisfy `0 < n < label_count`, as in
    /// OTP (`emu_load.c` "invalid label num", `beam_file.c` `LoadAssert(label > 0
    /// && label < label_count)`). Synthetic representations declare their own.
    pub label_count: u32,
    /// Decoded function bodies in code order.
    ///
    /// Each [`Function`] carries the name, arity, entry label, and
    /// instruction list. IR lowering is `dreamvm-ir`'s job; this crate
    /// exposes the decoded instructions verbatim from `erly-beam-disasm`.
    pub functions: Vec<Function>,
    /// Complete ordered `FunT` declaration table.
    ///
    /// Unreferenced and duplicate rows remain present in source order. IR
    /// lowering validates and canonicalizes the table before publishing any
    /// executable instruction.
    pub lambdas: Vec<Lambda>,
    /// The `Type` chunk's format version, or `None` when the module carries no
    /// `Type` chunk. Passed verbatim from `erly-beam-disasm`; `dreamvm-ir`
    /// uses it when deciding whether compiler-proven operand types are safe to
    /// consume. An absent version contributes no type facts.
    pub type_chunk_version: Option<u32>,
    /// Exact portable literal image from `LitT`.
    pub literal_image: PortableModuleLiteralImage,
    /// Source line table from the `Line` chunk; `None` when absent (for
    /// example, compiled with `+slim`) or when the chunk uses an unknown
    /// version that OTP accepts without line information.
    pub line_table: Option<LineTable>,
    /// Module attributes from the `Attr` chunk; `None` when stripped.
    pub attributes: Option<Term>,
    /// Compile info from the `CInf` chunk; `None` when stripped.
    ///
    /// This is the raw ETF term emitted by the compiler. IR lowering converts
    /// it to the runtime term used by `erlang:get_module_info/2`.
    pub compile_info: Option<Term>,
    /// Module identity digest per `beam_lib:md5/1`.
    ///
    /// Covers the standard set of significant chunks in the order that
    /// OTP's `beam_lib:md5_chunks/0` specifies. Matches what
    /// `code:module_md5/1` returns for the same file.
    pub md5: [u8; 16],
    /// Native-record definitions from the `"Recs"` chunk (OTP 29 typed
    /// records); empty when the module defines none. Inline defaults retain
    /// their portable values. LitT-backed defaults retain their exact source
    /// index and resolved value.
    pub records: Vec<RawRecordDef>,
    /// Decoded debug information from the `"DbgB"` chunk (`+beam_debug_info`).
    pub debug_info: Option<RawDebugInfo>,
}

impl ModuleRepr {
    /// Project the metadata that remains necessary after IR lowering.
    ///
    /// OTP's compiler removes the source `on_load` attribute and inserts an
    /// `on_load` instruction at the declared function's entry. This preserves
    /// DREAM's existing detection semantics: the enclosing function supplies
    /// the name and the invoked callback is always arity zero.
    pub fn loaded_info(&self) -> LoadedModuleInfo {
        let on_load = self
            .functions
            .iter()
            .find(|function| {
                function
                    .instructions
                    .iter()
                    .any(|instruction| instruction.op.name == "on_load")
            })
            .map(|function| Mfa::new(self.name.clone(), function.name.clone(), 0));
        LoadedModuleInfo {
            name: self.name.clone(),
            md5: self.md5,
            on_load,
        }
    }
}

/// Errors produced during `.beam` loading or parsing.
#[derive(Debug, Error)]
pub enum LoaderError {
    /// Filesystem read failed.
    #[error("I/O error reading .beam file: {0}")]
    Io(#[from] std::io::Error),

    /// Whole-file gzip decoding failed, including its checksum or trailer.
    #[error("gzip BEAM decoding failed: {0}")]
    Gzip(std::io::Error),

    /// Storage for the declared decoded FORM could not be reserved.
    #[error("cannot reserve decoded BEAM storage: {0}")]
    DecodedCapacity(std::collections::TryReserveError),

    /// The `.beam` file failed IFF / chunk parsing (from `erly-beam-format`).
    #[error("BEAM format error: {0}")]
    BeamFormat(#[from] erly_beam_format::BeamError),

    /// The `Code` chunk failed bytecode decode (from `erly-beam-disasm`).
    #[error("disassembly error: {0}")]
    Disasm(#[from] erly_beam_disasm::DisasmError),

    /// The `.beam` carries only the obsolete latin-1 `Atom` chunk (no
    /// modern UTF-8 `AtU8`), so it was compiled by OTP 20 or earlier.
    ///
    /// C BEAM rejects these: when the `AtU8` chunk is absent and the obsolete
    /// `Atom` chunk is present, `beamfile_read` sets
    /// `BEAMFILE_READ_OBSOLETE_ATOM_TABLE`, which `beam_load` turns into the
    /// `PLEASE_RECOMPILE` load error. DREAM matches that obsolete-table
    /// rejection.
    #[error(
        "please re-compile this module with a modern Erlang/OTP compiler \
         or update your Erlang/OTP version (obsolete latin-1 atom table; \
         no AtU8 chunk)"
    )]
    ObsoleteAtomTable,

    /// The native-record `"Recs"` chunk (OTP 29 typed records) was malformed.
    #[error("native-record chunk error: {0}")]
    RecordChunk(#[from] RecordChunkError),

    /// The debug-information `"DbgB"` chunk was malformed.
    #[error("debug info chunk error: {0}")]
    DebugInfoChunk(#[from] DebugInfoChunkError),

    /// Static local record creation names a definition absent from `Recs`.
    #[error("missing local native-record definition: {name}")]
    MissingLocalRecordDefinition {
        /// The local record name referenced by executable code.
        name: Atom,
    },
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Load a `.beam` file from disk and produce a [`ModuleRepr`].
///
/// Performs one synchronous `std::fs::read` then delegates to
/// [`parse_beam`] for parsing.
///
/// # Errors
///
/// Returns [`LoaderError::Io`] when the file cannot be read. Parsing and
/// validation errors are returned by [`parse_beam`].
pub fn load_beam(path: impl AsRef<Path>) -> Result<ModuleRepr, LoaderError> {
    let bytes = std::fs::read(path)?;
    parse_beam(&bytes)
}

/// Parse a `.beam` from a byte slice and produce a [`ModuleRepr`].
///
/// This is the core entry point for embedded modules and callers that already
/// own the bytes. [`load_beam`] adds the filesystem read.
///
/// Compiler-produced gzip streams are decoded and fully validated before the
/// IFF parser runs. The raw source digest still covers the original bytes.
///
/// All chunk decoding happens here. Required: an atom table
/// (`AtU8`/`Atom`) plus `Code`, `ExpT`, and `ImpT`, enforced by the
/// executable parser. DREAM rejects an obsolete `Atom`-only table after the
/// container has been parsed. Optional chunks represented here include
/// `LocT`, `LitT`, `Line`, `Attr`, `CInf`, `Type`, and `Recs`.
///
/// # Errors
///
/// Returns a [`LoaderError`] when the IFF container, a structural chunk, the
/// instruction stream, gzip stream, or native-record definitions are malformed,
/// or decoded FORM storage cannot be reserved.
pub fn parse_beam(bytes: &[u8]) -> Result<ModuleRepr, LoaderError> {
    let decoded;
    let container = if bytes.starts_with(b"\x1f\x8b") {
        decoded = decode_gzip_form(bytes)?;
        decoded.as_slice()
    } else {
        bytes
    };
    let beam = ParsedBeam::parse_executable(container)?;

    // BEAM-compat: reject a file whose only atom table is the obsolete
    // latin-1 `Atom` chunk (no `AtU8`). erly decodes both chunks but stays
    // mechanism-not-policy, reporting which one was present; matching C BEAM
    // is the loader's job. C BEAM rejects an `Atom`-only file with
    // `BEAMFILE_READ_OBSOLETE_ATOM_TABLE` -> `PLEASE_RECOMPILE`. A file that
    // carries `AtU8` is reported `Utf8` even if it also has a legacy `Atom`
    // chunk (erly checks `AtU8` first, mirroring C BEAM's precedence), so
    // this never over-rejects a loadable file.
    if beam.atom_encoding() == AtomEncoding::Latin1Obsolete {
        return Err(LoaderError::ObsoleteAtomTable);
    }

    build_module_repr(&beam, bytes)
}

/// Return an executable module digest after structural admission only.
///
/// Accepts raw IFF bytes, as `erts_internal:beamfile_module_md5/1` does. The
/// public `code:module_md5/1` wrapper owns gzip decoding. This validates the
/// selected structural tables without decoding Code instructions, compile
/// metadata ETF or constructing a [`ModuleRepr`].
///
/// # Errors
///
/// Returns [`LoaderError`] for malformed executable framing or structural
/// tables, including debug records and obsolete-only atom tables.
pub fn beamfile_module_md5(bytes: &[u8]) -> Result<[u8; 16], LoaderError> {
    let beam = ParsedBeam::parse_executable(bytes)?;
    if beam.atom_encoding() == AtomEncoding::Latin1Obsolete {
        return Err(LoaderError::ObsoleteAtomTable);
    }
    let literals = beam.literals().transpose()?.unwrap_or_default();
    beam.lines().transpose()?;
    erly_beam_disasm::validate_executable_structure(&beam, &literals)?;
    if let Some(chunk) = beam.chunk(b"Recs") {
        records::decode_recs_chunk(chunk.data, beam.atoms(), &literals)
            .map_err(LoaderError::RecordChunk)?;
    }
    if let Some(chunk) = beam.chunk(b"DbgB") {
        debug_info::decode_dbgb_chunk(chunk.data, beam.atoms(), &literals)
            .map_err(LoaderError::DebugInfoChunk)?;
    }
    Ok(beam.module_md5())
}

// OTP prepare_loading/2 gunzips before iff_init selects the declared FORM.
// Validate later members too, without retaining their decoded trailing bytes.
fn decode_gzip_form(bytes: &[u8]) -> Result<Vec<u8>, LoaderError> {
    let mut decoder = flate2::read::MultiGzDecoder::new(bytes);
    let mut header = [0; 12];
    decoder.read_exact(&mut header).map_err(LoaderError::Gzip)?;
    if &header[..4] != b"FOR1" || &header[8..] != b"BEAM" {
        return Err(erly_beam_format::BeamError::InvalidMagic.into());
    }
    let declared = u32::from_be_bytes([header[4], header[5], header[6], header[7]]) as usize;
    let length = declared
        .checked_add(8)
        .filter(|length| *length >= header.len() && declared <= i32::MAX as usize)
        .ok_or(erly_beam_format::BeamError::BadFormSize {
            declared,
            actual: header.len(),
        })?;
    let mut form = Vec::new();
    form.try_reserve_exact(header.len())
        .map_err(LoaderError::DecodedCapacity)?;
    form.extend_from_slice(&header);
    let mut scratch = [0; 8192];
    while form.len() < length {
        let count = scratch.len().min(length - form.len());
        decoder
            .read_exact(&mut scratch[..count])
            .map_err(LoaderError::Gzip)?;
        form.try_reserve_exact(count)
            .map_err(LoaderError::DecodedCapacity)?;
        form.extend_from_slice(&scratch[..count]);
    }
    loop {
        if decoder.read(&mut scratch).map_err(LoaderError::Gzip)? == 0 {
            break;
        }
    }
    Ok(form)
}

// ---------------------------------------------------------------------------
// Internal assembly
// ---------------------------------------------------------------------------

/// Assemble a [`ModuleRepr`] from an already-parsed [`ParsedBeam`].
///
/// Drives the chunk decoders in `erly-beam-format` for the structural
/// chunks, then drives `erly-beam-disasm::disassemble` for the `Code`
/// chunk. Errors from either layer propagate through the matching
/// `LoaderError` variant.
fn build_module_repr(beam: &ParsedBeam, complete_input: &[u8]) -> Result<ModuleRepr, LoaderError> {
    // Atom table (pre-decoded by ParsedBeam::parse; we just take the slice).
    let atoms: Vec<Atom> = beam.atoms().to_vec();

    // Module name: atom-table index 1 per OTP convention.
    // `atoms` is 0-based; index 1 on the wire is `atoms[0]`.
    // `ParsedBeam::parse` enforces the atom table exists, and
    // `disassemble` would fail on an empty table, so the first atom is
    // always present for any valid BEAM.
    let name = atoms
        .first()
        .cloned()
        .ok_or(erly_beam_format::BeamError::AtomTableMissing)?;

    // Mandatory structural chunks -- decode errors surface as BeamFormat.
    let exports = beam.exports()?;
    let imports = beam.imports()?;

    // Optional structural chunks.
    let locals = beam.locals()?;
    let literals = match beam.literals() {
        Some(result) => result?,
        None => Vec::new(),
    };
    erly_beam_disasm::validate_executable_structure(beam, &literals)?;
    // `validate_executable_structure` proved the Code chunk exists and its
    // header is complete; NumLabels is the big-endian word at offset 12.
    let label_count = beam
        .chunk(b"Code")
        .and_then(|chunk| chunk.data.get(12..16))
        .map(|word| u32::from_be_bytes([word[0], word[1], word[2], word[3]]))
        .expect("validated executable structure retains the Code header");
    let line_table = match beam.lines() {
        Some(result) => Some(result?),
        None => None,
    };
    let attributes = match beam.attributes() {
        Some(result) => Some(result?),
        None => None,
    };
    let compile_info = match beam.compile_info() {
        Some(result) => Some(result?),
        None => None,
    };

    // MD5 identity digest.
    let md5 = beam.module_md5();

    // Disassemble the Code chunk. This covers all instruction decoding;
    // IR lowering is dreamvm-ir's job.
    let disasm: Disassembly = erly_beam_disasm::disassemble_executable(
        beam,
        ExecutableTables {
            imports: &imports,
            literals: &literals,
            lines: line_table.as_ref(),
        },
    )?;
    let type_chunk_version = disasm.type_chunk_version;
    let functions: Vec<Function> = disasm.functions;
    let lambdas: Vec<Lambda> = disasm.lambdas;

    // Native-record definitions ("Recs" chunk, OTP 29). Absent for any module
    // that defines no native records -- the common case.
    let literal_image = PortableModuleLiteralImage::new(literals);
    let records = match beam.chunk(b"Recs") {
        Some(chunk) => records::decode_recs_chunk(chunk.data, &atoms, literal_image.as_slice())
            .map_err(LoaderError::RecordChunk)?,
        None => Vec::new(),
    };
    let debug_info = match beam.chunk(b"DbgB") {
        Some(chunk) => debug_info::decode_dbgb_chunk(chunk.data, &atoms, literal_image.as_slice())
            .map_err(LoaderError::DebugInfoChunk)?,
        None => None,
    };

    // OTP's create_local_record transformation resolves only direct local
    // atom creation (nil source) during loading. Dynamic/external creation
    // and record updates keep their ordinary runtime validation.
    for instruction in functions.iter().flat_map(|function| &function.instructions) {
        if instruction.op.name != "put_record" {
            continue;
        }
        let (
            Some(erly_beam_disasm::Operand::Atom(Some(name))),
            Some(erly_beam_disasm::Operand::Atom(None)),
        ) = (instruction.args.get(1), instruction.args.get(2))
        else {
            continue;
        };
        if !records.iter().any(|record| record.name == *name) {
            return Err(LoaderError::MissingLocalRecordDefinition { name: name.clone() });
        }
    }

    // Compute the raw identity only after every fallible decode above has
    // succeeded. Hash the caller's complete accepted slice, including the IFF
    // header and padding, rather than a selected chunk set; artifact identity
    // must change when any supplied byte changes. This is separate from
    // `module_md5()`.
    let source_identity = BeamSourceIdentity::RawBeam(RawBeamSha256::digest(complete_input));

    Ok(ModuleRepr {
        source_identity,
        name,
        atoms,
        exports,
        imports,
        locals,
        label_count,
        functions,
        lambdas,
        type_chunk_version,
        literal_image,
        line_table,
        attributes,
        compile_info,
        md5,
        records,
        debug_info,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Append a well-formed unknown IFF chunk and update the enclosing form
    /// length. BEAM readers ignore unknown chunks, while the exact input bytes
    /// (and therefore raw source identity) change.
    fn with_ignored_chunk(source: &[u8], id: [u8; 4], payload: &[u8]) -> Vec<u8> {
        assert_eq!(&source[..4], b"FOR1");
        let mut out = source.to_vec();
        out.extend_from_slice(&id);
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(payload);
        out.extend(std::iter::repeat_n(0, (4 - payload.len() % 4) % 4));
        let form_size = u32::try_from(out.len() - 8).expect("test BEAM fits IFF length");
        out[4..8].copy_from_slice(&form_size.to_be_bytes());
        out
    }

    /// Locate one chunk's payload inside a real IFF BEAM fixture.
    fn find_chunk_payload(bytes: &[u8], wanted: &[u8; 4]) -> (usize, usize) {
        let mut pos = 12usize;
        while pos + 8 <= bytes.len() {
            let id = &bytes[pos..pos + 4];
            let size = u32::from_be_bytes([
                bytes[pos + 4],
                bytes[pos + 5],
                bytes[pos + 6],
                bytes[pos + 7],
            ]) as usize;
            let payload = pos + 8;
            if id == wanted {
                return (payload, size);
            }
            let pad = (4 - size % 4) % 4;
            pos += 8 + size + pad;
        }
        panic!(
            "{} chunk not found in BEAM bytes",
            String::from_utf8_lossy(wanted)
        );
    }

    // -----------------------------------------------------------------------
    // Real-fixture tests
    // -----------------------------------------------------------------------

    #[test]
    fn missing_local_record_definition_is_rejected_before_module_construction() {
        let original = ParsedBeam::parse(dreamvm_test_fixtures::fixture_bytes("native_records"))
            .expect("real compiler record fixture");
        let mut chunks = original.to_chunks();
        chunks.retain(|chunk| &chunk.id != b"Recs");
        let bytes = erly_beam_format::encode_chunks(&chunks).expect("remove only Recs");
        assert!(matches!(
            parse_beam(&bytes),
            Err(LoaderError::MissingLocalRecordDefinition { name }) if name.as_str() == "point"
        ));
        assert!(
            beamfile_module_md5(&bytes).is_ok(),
            "structural query does not admit instructions"
        );
    }

    #[test]
    fn factorial_module_name_is_factorial() {
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let module = parse_beam(bytes).expect("factorial.beam must parse cleanly");
        assert_eq!(module.name.as_str(), "factorial");
    }

    #[test]
    fn loaded_info_projects_real_beam_identity_without_on_load() {
        let module = parse_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
            .expect("factorial.beam must parse cleanly");
        let info = module.loaded_info();

        assert_eq!(info.name, module.name);
        assert_eq!(info.md5, module.md5);
        assert_eq!(info.on_load, None);
    }

    #[test]
    fn loaded_info_finds_compiler_emitted_on_load_mfa() {
        let module = parse_beam(dreamvm_test_fixtures::fixture_bytes("on_load_ok"))
            .expect("on_load_ok.beam must parse cleanly");
        let info = module.loaded_info();

        assert_eq!(info.name.as_str(), "on_load_ok");
        assert_eq!(info.md5, module.md5);
        assert_eq!(
            info.on_load.as_ref().map(|mfa| (
                mfa.module.as_str(),
                mfa.function.as_str(),
                mfa.arity,
            )),
            Some(("on_load_ok", "init", 0))
        );
    }

    #[test]
    fn factorial_raw_source_identity_pins_complete_fixture_bytes() {
        let module = parse_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
            .expect("factorial.beam must parse cleanly");
        let BeamSourceIdentity::RawBeam(digest) = module.source_identity else {
            panic!("parse_beam must never label accepted raw bytes synthetic");
        };
        assert_eq!(
            digest.to_string(),
            "28ba8494c35a3e9d9be93ddc2d2ef6e1ea5f6444e3f6999ff1235ebfe6e24dbe"
        );
        assert_eq!(
            RawBeamSha256::new(digest.into_bytes()),
            digest,
            "validated artifact bytes reconstruct the canonical identity"
        );
        assert_eq!(
            RawBeamSha256::digest(dreamvm_test_fixtures::fixture_bytes("factorial")),
            digest,
            "artifact admission hashes the exact same complete bytes"
        );
    }

    #[test]
    fn raw_identity_distinguishes_bytes_that_share_otp_module_md5() {
        let source = dreamvm_test_fixtures::fixture_bytes("factorial");
        let variant = with_ignored_chunk(source, *b"DvID", b"raw-source-identity");

        let original = parse_beam(source).expect("original factorial fixture parses");
        let modified = parse_beam(&variant).expect("ignored-chunk variant remains valid BEAM");

        assert_eq!(
            original.md5, modified.md5,
            "OTP module MD5 deliberately excludes an unknown chunk"
        );
        assert_ne!(
            original.source_identity, modified.source_identity,
            "exact source identity must cover ignored chunks and all other input bytes"
        );
    }

    #[test]
    fn factorial_exports_fact_arity_1() {
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let module = parse_beam(bytes).expect("factorial.beam must parse cleanly");
        let has_fact_1 = module
            .exports
            .iter()
            .any(|e| e.name.as_str() == "fact" && e.arity == 1);
        assert!(
            has_fact_1,
            "factorial module must export fact/1; got exports: {:?}",
            module
                .exports
                .iter()
                .map(|e| format!("{}/{}", e.name.as_str(), e.arity))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn factorial_functions_is_non_empty() {
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let module = parse_beam(bytes).expect("factorial.beam must parse cleanly");
        assert!(
            !module.functions.is_empty(),
            "factorial module must have at least one decoded function"
        );
    }

    #[test]
    fn factorial_atoms_populated_from_atu8_chunk() {
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let module = parse_beam(bytes).expect("factorial.beam must parse cleanly");
        assert!(
            !module.atoms.is_empty(),
            "factorial module atom table must be non-empty"
        );
        // First atom (wire index 1, stored at index 0) is the module name.
        assert_eq!(
            module.atoms[0].as_str(),
            "factorial",
            "atom[0] must equal the module name"
        );
    }

    #[test]
    fn factorial_contains_fact_function_body() {
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let module = parse_beam(bytes).expect("factorial.beam must parse cleanly");
        let fact_fns: Vec<_> = module
            .functions
            .iter()
            .filter(|f| f.name.as_str() == "fact" && f.arity == 1)
            .collect();
        assert!(
            !fact_fns.is_empty(),
            "factorial module must contain at least one fact/1 function body"
        );
        for f in &fact_fns {
            assert!(
                !f.instructions.is_empty(),
                "fact/1 function body must have at least one instruction"
            );
        }
    }

    #[test]
    fn factorial_export_label_matches_function_entry() {
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let module = parse_beam(bytes).expect("factorial.beam must parse cleanly");

        // The export's label should match the entry label of the corresponding function.
        let fact_export = module
            .exports
            .iter()
            .find(|e| e.name.as_str() == "fact" && e.arity == 1)
            .expect("fact/1 export must exist");

        let matching_fn = module
            .functions
            .iter()
            .find(|f| f.name.as_str() == "fact" && f.arity == 1 && f.entry == fact_export.label);
        assert!(
            matching_fn.is_some(),
            "must find a fact/1 function with entry label {} matching the export",
            fact_export.label
        );
    }

    #[test]
    fn all_five_fixtures_load_cleanly_with_expected_module_names() {
        let fixtures = [
            ("arith", "arith"),
            ("compare", "compare"),
            ("exceptions", "exceptions"),
            ("factorial", "factorial"),
            ("guards", "guards"),
        ];
        for (fixture_name, expected_module) in fixtures {
            let bytes = dreamvm_test_fixtures::fixture_bytes(fixture_name);
            let module = parse_beam(bytes)
                .unwrap_or_else(|e| panic!("{fixture_name}.beam must parse cleanly: {e}"));
            assert_eq!(
                module.name.as_str(),
                expected_module,
                "{fixture_name}.beam: expected module name {expected_module:?}, got {:?}",
                module.name.as_str()
            );
        }
    }

    #[test]
    fn factorial_populates_all_decoded_chunk_fields() {
        // The happy-path tests above only assert name/exports/functions/
        // atoms/md5. The remaining ModuleRepr fields (imports, line_table,
        // attributes, compile_info) carry real chunk data the runtime
        // consumes -- compile_info in particular feeds
        // `erlang:get_module_info(M, compile)`, so a regression that
        // silently dropped the CInf chunk would be a BEAM-compat divergence
        // invisible to the other loader tests. Assert each populated field
        // against the factorial fixture compiled by the pinned OTP.
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let module = parse_beam(bytes).expect("factorial.beam must parse cleanly");

        // factorial calls erlang BIFs, so the ImpT chunk is non-empty.
        assert!(
            !module.imports.is_empty(),
            "factorial imports BIFs; ImpT chunk must decode to a non-empty table"
        );
        // Compiled with default flags (not +slim), so the Line chunk is present.
        assert!(
            module.line_table.is_some(),
            "factorial compiled with line info; line_table must be Some"
        );
        // Every OTP-compiled module carries module attributes (the `vsn`
        // attribute at minimum) in the Attr chunk.
        assert!(
            module.attributes.is_some(),
            "factorial carries module attributes; attributes must be Some"
        );
        // Every OTP-compiled module carries a CInf chunk. This is the field
        // that backs `module_info(compile)`.
        assert!(
            module.compile_info.is_some(),
            "factorial carries a CInf chunk; compile_info must be Some"
        );
    }

    #[test]
    fn unknown_line_version_loads_without_line_information_like_otp() {
        let source = dreamvm_test_fixtures::fixture_bytes("factorial");
        let mut future = source.to_vec();
        let (line, size) = find_chunk_payload(source, b"Line");
        assert!(size >= 20, "real fixture must carry a complete Line header");
        future[line..line + 4].copy_from_slice(&1u32.to_be_bytes());

        let module = parse_beam(&future)
            .expect("OTP accepts unknown Line versions and discards their information");
        assert_eq!(module.name.as_str(), "factorial");
        assert!(!module.functions.is_empty());
        assert!(
            module.line_table.is_none(),
            "an unknown layout must not be decoded as version 0"
        );
    }

    #[test]
    fn malformed_version_zero_line_table_remains_an_error() {
        let source = dreamvm_test_fixtures::fixture_bytes("factorial");
        let mut malformed = source.to_vec();
        let (line, size) = find_chunk_payload(source, b"Line");
        assert!(size >= 20, "real fixture must carry a complete Line header");
        // Version stays zero, but the declared line-item count cannot fit in
        // the existing payload. Unlike an unknown version, OTP parses this
        // known layout and rejects the malformed structure.
        malformed[line + 12..line + 16].copy_from_slice(&u32::MAX.to_be_bytes());

        assert!(matches!(
            parse_beam(&malformed),
            Err(LoaderError::BeamFormat(_))
        ));
    }

    #[test]
    fn native_records_fixture_decodes_record_definitions() {
        let module = parse_beam(dreamvm_test_fixtures::fixture_bytes("native_records"))
            .expect("native_records.beam must parse cleanly");

        let names: Vec<_> = module
            .records
            .iter()
            .map(|record| record.name.as_str())
            .collect();
        assert_eq!(names, ["point", "withdef", "pt3", "mand"]);
        assert_eq!(
            module
                .records
                .iter()
                .map(|record| record.fields.len())
                .sum::<usize>(),
            11
        );
        assert!(!module.records[0].is_exported);
        assert!(module.records[2].is_exported);
        assert!(module.records[3].fields[0].default.is_none());
    }

    // OTP 29.0.5 loads and executes this compiler-compressed fixture through
    // code:load_binary/3 and code:load_abs/1, returning 120 on both paths.
    // beam_lib:md5/1 reports the significant decoded chunks, not gzip bytes.
    fn assert_compressed_fixture(module: ModuleRepr) {
        assert_eq!(module.name.as_str(), "compressed_loader");
        assert_eq!(
            module.md5,
            [
                8, 127, 117, 115, 194, 15, 112, 126, 182, 145, 207, 51, 126, 15, 204, 0
            ]
        );
        assert_eq!(
            module.source_identity,
            BeamSourceIdentity::RawBeam(RawBeamSha256::digest(
                dreamvm_test_fixtures::fixture_bytes("compressed_loader")
            ))
        );
        assert!(
            module
                .exports
                .iter()
                .any(|export| export.name.as_str() == "run" && export.arity == 0)
        );
    }

    #[test]
    fn compiler_compressed_beam_loads_from_bytes() {
        let bytes = dreamvm_test_fixtures::fixture_bytes("compressed_loader");
        assert_eq!(&bytes[..2], &[0x1f, 0x8b]);
        assert_compressed_fixture(parse_beam(bytes).expect("compiler gzip BEAM must load"));
    }

    #[test]
    fn gzip_form_validates_members_and_trailers_beyond_retained_form() {
        use std::io::Write;
        fn gzip(bytes: &[u8]) -> Vec<u8> {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(bytes).expect("test gzip input");
            encoder.finish().expect("test gzip trailer")
        }
        let original = dreamvm_test_fixtures::fixture_bytes("compressed_loader");
        let form = decode_gzip_form(original).expect("compiler gzip");
        let expected = parse_beam(&form).expect("decoded IFF");
        let mut decoded_tail = form.clone();
        decoded_tail.extend_from_slice(b"ignored decoded tail");
        let mut second_member = original.to_vec();
        second_member.extend(gzip(b"ignored decoded tail"));
        for input in [gzip(&decoded_tail), second_member.clone()] {
            let module =
                parse_beam(&input).expect("OTP accepts decoded tail and concatenated members");
            assert_eq!(module.md5, expected.md5);
            assert_eq!(
                module.source_identity,
                BeamSourceIdentity::RawBeam(RawBeamSha256::digest(&input))
            );
        }
        let mut bad_crc = second_member.clone();
        let crc = bad_crc.len() - 8;
        bad_crc[crc] ^= 1;
        let mut raw_tail = original.to_vec();
        raw_tail.extend_from_slice(b"invalid raw suffix");
        for input in [
            bad_crc,
            second_member[..second_member.len() - 1].to_vec(),
            raw_tail,
        ] {
            assert!(matches!(parse_beam(&input), Err(LoaderError::Gzip(_))));
        }
        for size in [0_u32, 4, u32::MAX] {
            let mut invalid = form.clone();
            invalid[4..8].copy_from_slice(&size.to_be_bytes());
            assert!(parse_beam(&gzip(&invalid)).is_err());
        }
        let mut oversized = form.clone();
        oversized[4..8].copy_from_slice(&(form.len() as u32 + 100).to_be_bytes());
        assert!(matches!(
            parse_beam(&gzip(&oversized)),
            Err(LoaderError::Gzip(_))
        ));
    }

    #[test]
    fn compiler_compressed_beam_loads_from_file() {
        assert_compressed_fixture(
            load_beam(dreamvm_test_fixtures::fixture_path("compressed_loader"))
                .expect("compiler gzip BEAM file must load"),
        );
    }

    #[test]
    fn load_beam_via_filesystem_path_matches_parse_beam_bytes() {
        let path = dreamvm_test_fixtures::fixture_path("factorial");
        let from_path = load_beam(&path).expect("load_beam(factorial.beam) must succeed");
        let from_bytes = parse_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
            .expect("parse_beam(factorial) must succeed");
        assert_eq!(from_path.name.as_str(), from_bytes.name.as_str());
        assert_eq!(from_path.exports.len(), from_bytes.exports.len());
        assert_eq!(from_path.functions.len(), from_bytes.functions.len());
    }

    // -----------------------------------------------------------------------
    // Error-path tests: constructed inputs
    // -----------------------------------------------------------------------

    #[test]
    fn truncated_header_produces_beam_format_error() {
        // A 4-byte input is shorter than the minimum 12-byte IFF header.
        let truncated = b"FOR1";
        let err = parse_beam(truncated).expect_err("truncated header must fail");
        assert!(
            matches!(err, LoaderError::BeamFormat(_)),
            "expected BeamFormat error, got: {err}"
        );
    }

    #[test]
    fn invalid_magic_produces_beam_format_error() {
        // 12 bytes of plausible length but wrong magic.
        let not_beam = b"NOTB12345678";
        let err = parse_beam(not_beam).expect_err("non-BEAM bytes must fail");
        assert!(
            matches!(err, LoaderError::BeamFormat(_)),
            "expected BeamFormat error, got: {err}"
        );
    }

    #[test]
    fn empty_input_produces_beam_format_error() {
        let err = parse_beam(&[]).expect_err("empty input must fail");
        assert!(
            matches!(err, LoaderError::BeamFormat(_)),
            "expected BeamFormat error, got: {err}"
        );
    }

    #[test]
    fn io_error_on_nonexistent_path_produces_io_error() {
        let missing = dreamvm_test_fixtures::fixture_path("factorial")
            .with_file_name("dreamvm-loader-intentionally-missing.beam");
        let err = load_beam(missing).expect_err("nonexistent path must fail");
        assert!(
            matches!(err, LoaderError::Io(_)),
            "expected Io error, got: {err}"
        );
    }

    #[test]
    fn loader_error_display_is_non_empty() {
        // Smoke-test that Display is implemented and produces something readable.
        let io_err = LoaderError::Io(std::io::Error::new(std::io::ErrorKind::NotFound, "no file"));
        assert!(!io_err.to_string().is_empty());

        let bytes = b"NOTB12345678";
        let fmt_err = parse_beam(bytes).unwrap_err();
        assert!(!fmt_err.to_string().is_empty());
    }

    // -----------------------------------------------------------------------
    // Disasm error path
    // -----------------------------------------------------------------------

    /// Locate the `Code` chunk in an IFF BEAM: returns
    /// `(header_offset, payload_offset, payload_len)`.
    fn find_code_chunk(bytes: &[u8]) -> (usize, usize, usize) {
        let mut pos = 12usize;
        while pos + 8 <= bytes.len() {
            let id = &bytes[pos..pos + 4];
            let size = u32::from_be_bytes([
                bytes[pos + 4],
                bytes[pos + 5],
                bytes[pos + 6],
                bytes[pos + 7],
            ]) as usize;
            if id == b"Code" {
                return (pos, pos + 8, size);
            }
            let pad = (4 - size % 4) % 4;
            pos += 8 + size + pad;
        }
        panic!("Code chunk not found in BEAM bytes");
    }

    /// Rebuild a BEAM with the `Code` chunk payload replaced by `new_payload`.
    /// Fixes the chunk size word, the IFF form size, and 4-byte pad so
    /// `ParsedBeam::parse` still accepts the container.
    fn with_code_payload(source: &[u8], new_payload: &[u8]) -> Vec<u8> {
        let (hdr, payload_start, old_len) = find_code_chunk(source);
        let old_pad = (4 - old_len % 4) % 4;
        let new_pad = (4 - new_payload.len() % 4) % 4;

        let mut out = Vec::new();
        out.extend_from_slice(&source[..hdr + 4]);
        out.extend_from_slice(&(new_payload.len() as u32).to_be_bytes());
        out.extend_from_slice(new_payload);
        out.extend(std::iter::repeat_n(0u8, new_pad));
        let rest_start = payload_start + old_len + old_pad;
        out.extend_from_slice(&source[rest_start..]);

        // Fix the IFF form size at offset 4..8.
        let form_size = (out.len() - 8) as u32;
        out[4..8].copy_from_slice(&form_size.to_be_bytes());
        out
    }

    #[test]
    fn disasm_error_on_corrupted_code_chunk() {
        // A Code chunk whose sub-header claims InstructionSet != 0 is
        // structurally valid at the IFF level but rejected by the
        // disassembler. Build a minimal 20-byte Code sub-header with
        // InstructionSet = 1 to force a DisasmError.
        let source = dreamvm_test_fixtures::fixture_bytes("factorial");
        let mut payload = Vec::new();
        payload.extend_from_slice(&16u32.to_be_bytes()); // SubSize
        payload.extend_from_slice(&1u32.to_be_bytes()); // InstructionSet = 1 (invalid)
        payload.extend_from_slice(&0u32.to_be_bytes()); // OpcodeMax
        payload.extend_from_slice(&0u32.to_be_bytes()); // NumLabels
        payload.extend_from_slice(&0u32.to_be_bytes()); // NumFunctions

        let patched = with_code_payload(source, &payload);
        let err = parse_beam(&patched).expect_err("corrupted Code chunk must fail");
        assert!(
            matches!(err, LoaderError::Disasm(_)),
            "expected Disasm error for corrupted Code chunk, got: {err}"
        );
    }

    // -----------------------------------------------------------------------
    // Obsolete atom-table rejection (BEAM-compat with C BEAM)
    // -----------------------------------------------------------------------
    //
    // C BEAM rejects a `.beam` whose only atom table is the obsolete latin-1
    // `Atom` chunk (compiled by OTP 20-or-earlier, no `AtU8`):
    // `beamfile_read` sets `BEAMFILE_READ_OBSOLETE_ATOM_TABLE` and
    // `beam_load.c` turns that into `PLEASE_RECOMPILE`. The committed `.beam`
    // fixtures are all modern OTP output (AtU8), so the reject case has no
    // real-fixture analogue; these tests build minimal IFF containers, the
    // same approach `erly-beam-format`'s own decode tests use for the legacy
    // `Atom` chunk. The accept case (AtU8) is still exercised by the real
    // fixtures above; here we assert the constructed AtU8 container loads too
    // so the precedence guarantee (AtU8 present -> accept) is pinned beside
    // the rejection.

    /// Build a minimal IFF BEAM container from `(chunk_id, payload)` pairs.
    /// Mirrors `erly-beam-format`'s `build_beam` test helper: per-chunk
    /// 4-byte id + big-endian size + payload + 4-byte zero pad, wrapped in a
    /// `FOR1`/`BEAM` form with a corrected form size.
    fn build_iff_beam(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut chunk_bytes: Vec<u8> = Vec::new();
        for (id, payload) in chunks {
            chunk_bytes.extend_from_slice(*id);
            chunk_bytes.extend_from_slice(&(payload.len() as u32).to_be_bytes());
            chunk_bytes.extend_from_slice(payload);
            let pad = (4 - (payload.len() % 4)) % 4;
            chunk_bytes.extend(std::iter::repeat_n(0u8, pad));
        }
        let form_size = (4 + chunk_bytes.len()) as u32;
        let mut out = Vec::new();
        out.extend_from_slice(b"FOR1");
        out.extend_from_slice(&form_size.to_be_bytes());
        out.extend_from_slice(b"BEAM");
        out.extend_from_slice(&chunk_bytes);
        out
    }

    /// Build an atom-table payload (shared wire shape for `AtU8` and the
    /// legacy `Atom` chunk): u32 count, then `<<Len:8, Name/binary>>` per
    /// atom. The chunk id (`AtU8` vs `Atom`) decides the encoding tag.
    fn build_atom_payload(names: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(names.len() as u32).to_be_bytes());
        for name in names {
            out.push(name.len() as u8);
            out.extend_from_slice(name);
        }
        out
    }

    #[test]
    fn obsolete_atom_only_beam_is_rejected_with_obsolete_atom_table_error() {
        // Preserve real compiler Code/import/export payloads so the only
        // admission fault is the obsolete atom table, not an empty required
        // chunk. The classic atom payload preserves every original index.
        let original = ParsedBeam::parse(dreamvm_test_fixtures::fixture_bytes("factorial"))
            .expect("real fixture for obsolete-table mutation");
        let names: Vec<_> = original
            .atoms()
            .iter()
            .map(|atom| atom.as_str().as_bytes())
            .collect();
        let mut chunks = original.to_chunks();
        let atoms = chunks
            .iter_mut()
            .find(|chunk| &chunk.id == b"AtU8")
            .expect("modern compiler atoms");
        atoms.id = *b"Atom";
        atoms.data = build_atom_payload(&names);
        let chunks: Vec<_> = chunks
            .iter()
            .map(|chunk| (&chunk.id, chunk.data.as_slice()))
            .collect();
        let beam = build_iff_beam(&chunks);
        let err = parse_beam(&beam).expect_err("obsolete Atom-only file must be rejected");
        assert!(
            matches!(err, LoaderError::ObsoleteAtomTable),
            "expected ObsoleteAtomTable, got: {err}"
        );
        // The message must clearly be the recompile rejection, not a generic
        // parse error -- C BEAM's PLEASE_RECOMPILE text shape.
        assert!(
            err.to_string().contains("re-compile"),
            "rejection message must mention re-compiling: {err}"
        );
    }

    #[test]
    fn modern_atu8_beam_is_accepted_by_obsolete_check() {
        // A modern table must not receive the obsolete-table rejection.
        // Other deliberately empty required chunks still fail admission.
        let atu8_payload = build_atom_payload(&[b"mymod", b"hello"]);
        let beam = build_iff_beam(&[
            (b"AtU8", &atu8_payload),
            (b"Code", &[]),
            (b"ExpT", &[]),
            (b"ImpT", &[]),
            (b"StrT", &[]),
        ]);
        let result = parse_beam(&beam);
        assert!(
            !matches!(result, Err(LoaderError::ObsoleteAtomTable)),
            "an AtU8 file must not be rejected as an obsolete atom table"
        );
    }

    #[test]
    fn real_atu8_fixture_clears_obsolete_atom_table_gate() {
        // A real modern fixture (AtU8) loads cleanly all the way through --
        // the obsolete-atom gate never trips on current OTP output.
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let module = parse_beam(bytes).expect("modern AtU8 fixture must load");
        assert_eq!(module.name.as_str(), "factorial");
    }

    // -----------------------------------------------------------------------
    // MD5 stability
    // -----------------------------------------------------------------------

    #[test]
    fn factorial_md5_is_non_zero_and_deterministic() {
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let md5_a = parse_beam(bytes).unwrap().md5;
        let md5_b = parse_beam(bytes).unwrap().md5;
        assert_ne!(md5_a, [0u8; 16], "md5 must not be all-zeros");
        assert_eq!(md5_a, md5_b, "md5 must be deterministic across parses");
    }
}
