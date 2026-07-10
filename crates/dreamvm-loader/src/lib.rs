//! `dreamvm-loader`: load `.beam` files into in-memory `ModuleRepr`; module registry.
//!
//! # What this crate is
//!
//! The `.beam` file reader for DREAM. Accepts a path (or bytes) for a `.beam`
//! file, drives [`erly_beam_format::ParsedBeam`] to parse the IFF container and
//! decode structural chunks, drives [`erly_beam_disasm::disassemble`] to decode
//! the `Code` chunk into typed functions, then assembles a [`ModuleRepr`] ready
//! for `dreamvm-ir` to lower into DREAM IR.
//!
//! Also owns a [`ModuleRegistry`] that maps module-name atoms to their loaded
//! [`ModuleRepr`], covering the access pattern the interpreter needs
//! (`lookup by atom -> reference to instructions`).
//!
//! # What this crate does not own
//!
//! - Bytecode interpretation (`dreamvm-interp`).
//! - IR lowering (`dreamvm-ir`).
//! - Code-path management (`dreamvm-code-server`, v0.3+).
//! - ETF encode / decode (`erly-etf`).
//!
//! # Layer
//!
//! Layer 4 (foundation). Depends only on erly crates. No DREAM crate
//! dependencies. Sans-io per ADR 0002: `load_beam` performs one synchronous
//! `std::fs::read` then pure in-memory transformation.

mod registry;

pub use registry::ModuleRegistry;

mod records;
pub use records::{RawRecordDef, RawRecordField, RecordChunkError};

use std::path::Path;

use erly_beam_disasm::{Disassembly, Function};
use erly_beam_format::{AtomEncoding, Export, Import, LineTable, Local, ParsedBeam};
use erly_etf::Term;
use erly_symbols::Atom;
use thiserror::Error;

// Re-export disassembler types that appear in the public API so callers
// don't need a direct erly-beam-disasm dependency to inspect function bodies.
pub use erly_beam_disasm::{Instruction, Opcode, Operand, SourceLocation};

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// In-memory representation of a loaded BEAM module.
///
/// Produced by [`load_beam`] or [`parse_beam`]. Carries the chunks that
/// `dreamvm-ir` and `dreamvm-interp` consume, including `CInf` (surfaced
/// as [`ModuleRepr::compile_info`]); deferred chunks (`Dbgi`, `FunT`,
/// `Docs`) are documented in the scope doc.
#[derive(Debug, Clone)]
pub struct ModuleRepr {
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
    /// Decoded function bodies in code order.
    ///
    /// Each [`Function`] carries the name, arity, entry label, and
    /// instruction list. IR lowering is `dreamvm-ir`'s job; this crate
    /// exposes the decoded instructions verbatim from `erly-beam-disasm`.
    pub functions: Vec<Function>,
    /// The `Type` chunk's format version, or `None` when the module carries no
    /// `Type` chunk. Passed verbatim from `erly-beam-disasm`; `dreamvm-ir`
    /// consults it to decide whether to TRUST the compiler-proven operand types
    /// for JIT guard/overflow elision (OTP trusts v3/v4, discards v2 wholesale).
    /// An unknown/absent version degrades to no facts, never to wrong elision.
    pub type_chunk_version: Option<u32>,
    /// Literal table from `LitT`; empty when the module has no literals.
    pub literals: Vec<Term>,
    /// Source line table from the `Line` chunk; `None` when absent
    /// (e.g. compiled with `+slim`).
    pub line_table: Option<LineTable>,
    /// Module attributes from the `Attr` chunk; `None` when stripped.
    pub attributes: Option<Term>,
    /// Compile info from the `CInf` chunk; `None` when stripped.
    ///
    /// Carries the OTP compile-time proplist (source, options, version,
    /// time) that the compiler emits for every module. Consumed by
    /// `erlang:get_module_info(M, compile)` -- the auto-generated
    /// `module_info/{0,1}` bodies route there. The shape is the raw
    /// `erly_etf::Term` from the chunk; `dreamvm-ir` lowering converts
    /// it to `dreamvm_term::Term` at load time so the runtime can
    /// return it verbatim without re-walking ETF on each call.
    ///
    /// Lifted from `ParsedBeam::compile_info()` (formerly deferred per
    /// the loader scope doc) once a runtime consumer landed: BEAM-
    /// compat for the compile key in `get_module_info` requires the
    /// real chunk value, since an empty list is a possible-but-rare
    /// real OTP answer and our empty-list placeholder was a silent
    /// divergence on every other module.
    pub compile_info: Option<Term>,
    /// Module identity digest per `beam_lib:md5/1`.
    ///
    /// Covers the standard set of significant chunks in the order that
    /// OTP's `beam_lib:md5_chunks/0` specifies. Matches what
    /// `code:module_md5/1` returns for the same file.
    pub md5: [u8; 16],
    /// Native-record definitions from the `"Recs"` chunk (OTP 29 typed
    /// records); empty when the module defines none. Defaults are carried as
    /// raw `erly_etf::Term` literals; `dreamvm-ir` converts them to
    /// `dreamvm_term::Term` and registers them per-VM at load time.
    pub records: Vec<RawRecordDef>,
}

impl ModuleRepr {
    /// Returns the atom at the given 1-based wire index (the index used in
    /// `.beam` bytecode operands), or `None` if out of range.
    ///
    /// Wire index 0 is reserved by BEAM and never points to an atom;
    /// `atom_at(0)` returns `None`.
    pub fn atom_at(&self, wire_idx: u32) -> Option<&Atom> {
        if wire_idx == 0 {
            return None;
        }
        self.atoms.get((wire_idx - 1) as usize)
    }
}

/// Errors produced during `.beam` loading or parsing.
#[derive(Debug, Error)]
pub enum LoaderError {
    /// Filesystem read failed.
    #[error("I/O error reading .beam file: {0}")]
    Io(#[from] std::io::Error),

    /// The `.beam` file failed IFF / chunk parsing (from `erly-beam-format`).
    #[error("BEAM format error: {0}")]
    BeamFormat(#[from] erly_beam_format::BeamError),

    /// The `Code` chunk failed bytecode decode (from `erly-beam-disasm`).
    #[error("disassembly error: {0}")]
    Disasm(#[from] erly_beam_disasm::DisasmError),

    /// The `.beam` carries only the obsolete latin-1 `Atom` chunk (no
    /// modern UTF-8 `AtU8`), so it was compiled by OTP 20-or-earlier.
    ///
    /// C BEAM rejects these in `beamfile_read`: when the `AtU8` chunk is
    /// absent and the obsolete `Atom` chunk is present it sets
    /// `BEAMFILE_READ_OBSOLETE_ATOM_TABLE`, which `beam_load.c` turns into
    /// the `PLEASE_RECOMPILE` load error. DREAM matches that rejection so
    /// the loader's accept/reject behaviour is identical to C BEAM's.
    /// Reference: `erts/emulator/beam/beam_file.c` (`beamfile_read`,
    /// lines ~1650-1656) and `erts/emulator/beam/beam_load.c`
    /// (`BEAMFILE_READ_OBSOLETE_ATOM_TABLE` -> `PLEASE_RECOMPILE`, lines
    /// ~52 and ~149-150), confirmed against the pinned OTP.
    #[error(
        "please re-compile this module with a modern Erlang/OTP compiler \
         or update your Erlang/OTP version (obsolete latin-1 atom table; \
         no AtU8 chunk)"
    )]
    ObsoleteAtomTable,

    /// The native-record `"Recs"` chunk (OTP 29 typed records) was malformed.
    #[error("native-record chunk error: {0}")]
    RecordChunk(#[from] RecordChunkError),
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Load a `.beam` file from disk and produce a [`ModuleRepr`].
///
/// Performs one synchronous `std::fs::read` then delegates to
/// [`parse_beam`] for all further processing. Sans-io beyond the
/// single read call.
pub fn load_beam(path: impl AsRef<Path>) -> Result<ModuleRepr, LoaderError> {
    let bytes = std::fs::read(path)?;
    parse_beam(&bytes)
}

/// Parse a `.beam` from a byte slice and produce a [`ModuleRepr`].
///
/// This is the core entry point; [`load_beam`] reads bytes from disk
/// and calls this. Useful for tests and for callers that already hold
/// bytes in memory (pre-loaded modules, network-fetched code, etc.).
///
/// All chunk decoding happens here. Required: an atom table
/// (`AtU8`/`Atom`) plus `Code`, `ExpT`, `ImpT`, `StrT` -- the OTP
/// mandatory set per `beam_lib:mandatory_chunks/0`, enforced by
/// `ParsedBeam::parse`. Optional: `LocT`, `LitT`, `Line`, `Attr`,
/// `CInf`.
pub fn parse_beam(bytes: &[u8]) -> Result<ModuleRepr, LoaderError> {
    let beam = ParsedBeam::parse(bytes)?;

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

    build_module_repr(&beam)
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
fn build_module_repr(beam: &ParsedBeam) -> Result<ModuleRepr, LoaderError> {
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
    let disasm: Disassembly = erly_beam_disasm::disassemble(beam)?;
    let type_chunk_version = disasm.type_chunk_version;
    let functions: Vec<Function> = disasm.functions;

    // Native-record definitions ("Recs" chunk, OTP 29). Absent for any module
    // that defines no native records -- the common case.
    let records = match beam.chunk(b"Recs") {
        Some(chunk) => records::decode_recs_chunk(chunk.data, &atoms, &literals)
            .map_err(LoaderError::RecordChunk)?,
        None => Vec::new(),
    };

    Ok(ModuleRepr {
        name,
        atoms,
        exports,
        imports,
        locals,
        functions,
        type_chunk_version,
        literals,
        line_table,
        attributes,
        compile_info,
        md5,
        records,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::str::FromStr as _;

    use super::*;

    // -----------------------------------------------------------------------
    // Real-fixture tests
    // -----------------------------------------------------------------------

    #[test]
    fn factorial_module_name_is_factorial() {
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let module = parse_beam(bytes).expect("factorial.beam must parse cleanly");
        assert_eq!(module.name.as_str(), "factorial");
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
        // that backs `module_info(compile)`; an empty/absent compile_info was
        // the silent divergence the field was lifted to fix.
        assert!(
            module.compile_info.is_some(),
            "factorial carries a CInf chunk; compile_info must be Some"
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
        let err = load_beam("/tmp/nonexistent-dream-test-file.beam")
            .expect_err("nonexistent path must fail");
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
    // ModuleRegistry tests
    // -----------------------------------------------------------------------

    #[test]
    fn registry_register_returns_none_on_first_insert() {
        let mut reg = ModuleRegistry::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let module = parse_beam(bytes).unwrap();
        let prev = reg.register(module);
        assert!(
            prev.is_none(),
            "first register must return None (no previous entry)"
        );
    }

    #[test]
    fn registry_register_returns_previous_on_replace() {
        let mut reg = ModuleRegistry::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let module1 = parse_beam(bytes).unwrap();
        let module2 = parse_beam(bytes).unwrap();

        reg.register(module1);
        let prev = reg.register(module2);
        assert!(
            prev.is_some(),
            "second register for same module must return Some(previous)"
        );
        assert_eq!(prev.unwrap().name.as_str(), "factorial");
    }

    #[test]
    fn registry_lookup_returns_registered_module() {
        let mut reg = ModuleRegistry::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let module = parse_beam(bytes).unwrap();
        let name = module.name.clone();
        reg.register(module);

        let found = reg.lookup(&name);
        assert!(found.is_some(), "lookup(factorial) must return Some");
        assert_eq!(found.unwrap().name.as_str(), "factorial");
    }

    #[test]
    fn registry_lookup_returns_none_for_unregistered() {
        let reg = ModuleRegistry::new();
        let name = erly_symbols::Atom::from_str("no_such_module").unwrap();
        assert!(
            reg.lookup(&name).is_none(),
            "lookup of unregistered module must return None"
        );
    }

    #[test]
    fn registry_len_and_is_empty_track_registration() {
        let mut reg = ModuleRegistry::new();
        assert!(reg.is_empty());
        assert_eq!(reg.len(), 0);

        let factorial_bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        reg.register(parse_beam(factorial_bytes).unwrap());
        assert!(!reg.is_empty());
        assert_eq!(reg.len(), 1);

        let arith_bytes = dreamvm_test_fixtures::fixture_bytes("arith");
        reg.register(parse_beam(arith_bytes).unwrap());
        assert_eq!(reg.len(), 2);
    }

    #[test]
    fn registry_iter_is_deterministic_and_complete() {
        let mut reg = ModuleRegistry::new();
        for &name in dreamvm_test_fixtures::list_fixtures() {
            let bytes = dreamvm_test_fixtures::fixture_bytes(name);
            reg.register(parse_beam(bytes).unwrap());
        }

        // Collect two iterations; the order must be identical both times.
        let run1: Vec<String> = reg.iter().map(|(a, _)| a.as_str().to_owned()).collect();
        let run2: Vec<String> = reg.iter().map(|(a, _)| a.as_str().to_owned()).collect();
        assert_eq!(run1, run2, "iter order must be deterministic across runs");

        // The registry must register every fixture from `list_fixtures()`
        // exactly once. Assert against the list length rather than a hardcoded
        // count -- the magic number rotted and merge-conflicted on every
        // fixture-adding chunk (A3/D1/B1). All fixture module names are
        // distinct, so the registry size equals the fixture count; a dropped
        // registration or a duplicate-name collision would make this fail.
        assert_eq!(
            run1.len(),
            dreamvm_test_fixtures::list_fixtures().len(),
            "registry must register every fixture from list_fixtures() exactly once",
        );
    }

    #[test]
    fn registry_lookup_two_distinct_modules_returns_correct_repr() {
        let mut reg = ModuleRegistry::new();
        let factorial_bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let arith_bytes = dreamvm_test_fixtures::fixture_bytes("arith");

        reg.register(parse_beam(factorial_bytes).unwrap());
        reg.register(parse_beam(arith_bytes).unwrap());

        let factorial_name = erly_symbols::Atom::from_str("factorial").unwrap();
        let arith_name = erly_symbols::Atom::from_str("arith").unwrap();

        assert_eq!(
            reg.lookup(&factorial_name).unwrap().name.as_str(),
            "factorial"
        );
        assert_eq!(reg.lookup(&arith_name).unwrap().name.as_str(), "arith");
    }

    // -----------------------------------------------------------------------
    // ModuleRepr::atom_at tests
    // -----------------------------------------------------------------------

    #[test]
    fn atom_at_zero_returns_none() {
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let module = parse_beam(bytes).expect("factorial.beam must parse cleanly");
        assert!(
            module.atom_at(0).is_none(),
            "wire index 0 is reserved and must return None"
        );
    }

    #[test]
    fn atom_at_one_returns_module_name() {
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let module = parse_beam(bytes).expect("factorial.beam must parse cleanly");
        let atom = module.atom_at(1).expect("wire index 1 must be present");
        assert_eq!(
            atom.as_str(),
            "factorial",
            "atom at wire index 1 must be the module name"
        );
    }

    #[test]
    fn atom_at_out_of_range_returns_none() {
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let module = parse_beam(bytes).expect("factorial.beam must parse cleanly");
        let out_of_range = module.atoms.len() as u32 + 1;
        assert!(
            module.atom_at(out_of_range).is_none(),
            "out-of-range wire index must return None"
        );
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
        // A structurally-valid file carrying ONLY the legacy latin-1 `Atom`
        // chunk -- no `AtU8`. erly accepts it (mechanism-not-policy); the
        // DREAM loader must reject it to match C BEAM's
        // BEAMFILE_READ_OBSOLETE_ATOM_TABLE -> PLEASE_RECOMPILE.
        let atom_payload = build_atom_payload(&[b"mymod", b"hello"]);
        let beam = build_iff_beam(&[
            (b"Atom", &atom_payload),
            (b"Code", &[]),
            (b"ExpT", &[]),
            (b"ImpT", &[]),
            (b"StrT", &[]),
        ]);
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
        // The mirror of the reject case: an `AtU8`-bearing container is the
        // accept case C BEAM loads without complaint. It must clear the
        // obsolete-atom-table gate. (build_module_repr then fails on the
        // empty Code chunk -- expected; the point is the failure is NOT
        // ObsoleteAtomTable.)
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
