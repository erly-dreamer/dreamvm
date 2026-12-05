//! Disassembler errors.
//!
//! Every malformed or truncated `Code` byte surfaces as a typed
//! variant here, never a panic and never a fabricated operand. Most
//! variants carry byte-level context (byte offset, opcode number,
//! out-of-range index) to locate the fault; the structural variants
//! (`MalformedFunctionStructure`, `MalformedFunT`,
//! `MalformedDebugChunk`, `MalformedCompileInfo`) describe the fault
//! in words instead; `MalformedDebugChunk` adds the payload offset.

use std::fmt;

use crate::BeamError;
use erly_etf::TermDescription;

/// Errors returned by the tooling and executable instruction entry points.
///
/// Not `PartialEq` / `Eq`: the [`DisasmError::ChunkDecode`] variant
/// carries a typed [`BeamError`] source, which is not itself
/// comparable (its `Decompress` variant wraps a non-`Eq`
/// `io::Error`). Match variants with `matches!` rather than `==`.
#[derive(Debug, Clone)]
pub enum DisasmError {
    /// The `Code` chunk was shorter than the 20-byte sub-header.
    CodeHeaderTruncated {
        /// Bytes present in the `Code` chunk.
        len: usize,
    },
    /// An executable Code header does not contain the known fields or extends
    /// beyond its payload.
    InvalidCodeHeaderSize {
        /// Declared bytes after the size word.
        declared: u32,
        /// Bytes present in the complete Code payload.
        available: usize,
    },
    /// `InstructionSet` (`BEAM_FORMAT_NUMBER`) in the sub-header was
    /// not 0. A non-zero value means a BEAM format this decoder does
    /// not understand.
    UnsupportedInstructionSet {
        /// The `InstructionSet` word read from the sub-header.
        found: u32,
    },
    /// The opcode stream ended in the middle of an operand or a
    /// multi-byte length; `needed` further bytes were expected at
    /// `offset`, relative to the slice the reader started on: the opcode
    /// stream for `Code`, the whole payload for `DbgB`.
    Truncated {
        /// Byte offset into the opcode stream where the truncated
        /// read started.
        offset: usize,
        /// Bytes needed beyond what remained.
        needed: usize,
    },
    /// An opcode byte was 0 or above the supported table range
    /// (1-191 today). Surfaced as a typed error, not a panic, so a
    /// future `.beam` fails clean.
    UnknownOpcode {
        /// The opcode byte read from the stream.
        num: u8,
        /// Byte offset of the opcode in the stream.
        offset: usize,
    },
    /// A compact-term operand carried an extended-tag (`z`) sub-type
    /// outside the known range 0-5.
    InvalidExtendedTag {
        /// The sub-type nibble read from the first operand byte.
        sub: u8,
        /// Byte offset of the operand in the stream.
        offset: usize,
    },
    /// A nested operand position that the encoding guarantees to be an
    /// unsigned (`u`) tag carried a different tag instead.
    NestedTagMismatch {
        /// The low tag bits of the byte that was not `u`.
        tag: u8,
        /// Byte offset of the operand in the stream.
        offset: usize,
    },
    /// A `z=3` allocation-list entry carried a kind outside the known
    /// range 0-2 (`words`, `floats`, `funs`).
    InvalidAllocKind {
        /// The kind value as read from the wire.
        kind: u64,
        /// Byte offset of the entry in the stream.
        offset: usize,
    },
    /// Compact operands nested past the decoder's descent budget (each
    /// operand-list or nested-unsigned level costs one). Real compiler
    /// output nests at most a few levels; anything deeper is corrupt
    /// input whose only further effect would be unbounded recursion.
    OperandNestingTooDeep {
        /// Byte offset of the operand that crossed the budget.
        offset: usize,
    },
    /// A `z`-tagged operand's first byte set bit 3 (signalling a
    /// multi-byte form); the extended tags are single-byte markers,
    /// so this is a malformed operand.
    MalformedExtendedTag {
        /// The first operand byte.
        byte: u8,
        /// Byte offset of the operand in the stream.
        offset: usize,
    },
    /// An operand's value did not fit the representation the *position*
    /// it occupies requires: an atom-table index, a register number, a
    /// label, a codepoint, or one of the nested lengths and table
    /// indices inside an extended (`z`) tag. None of those legitimately
    /// exceed their width, so a value this wide is corrupt input;
    /// truncating would fabricate a value, so it is a typed error.
    ///
    /// The error names the position rather than the decoder, because the
    /// decoder itself is arbitrary precision: both value-carrying tags
    /// decode any width the compact-term format can express. The `i`
    /// (inline signed integer) tag spills to
    /// [`Operand::BigInteger`](crate::disasm::Operand::BigInteger) past [`i64`],
    /// and the `u` tag spills to
    /// [`Operand::UOverflow`](crate::disasm::Operand::UOverflow) past [`u64`]
    /// (the compiler emits both: inline bignums in arithmetic-BIF
    /// operands, and bit sizes past `u64` in `bs_match` command lists).
    /// Only the positions listed above reject.
    IntegerTooWide {
        /// What the operand names at this position, e.g. `"X register
        /// number"` or `"atom-table index"`.
        position: &'static str,
        /// Width, in bits, that the position can represent.
        width_bits: u32,
        /// Byte offset of the operand in the stream.
        offset: usize,
    },
    /// The opcode stream did not contain a `func_info` after the
    /// leading module-level labels, or a `func_info` was not followed
    /// by its entry `label`. Mirrors `beam_disasm`'s
    /// `no_func_info_in_code_segment` / chunking invariants.
    MalformedFunctionStructure {
        /// Human-readable description of the structural fault.
        what: &'static str,
    },
    /// An atom-table reference (`a` tag) named an index past the end
    /// of the module's atom table.
    AtomIndexOutOfRange {
        /// The 1-based atom index referenced.
        index: u64,
    },
    /// A `z=4` literal operand named an index past the end of the
    /// `LitT` table (or the module has no `LitT` chunk).
    LiteralIndexOutOfRange {
        /// The literal index referenced.
        index: u64,
    },
    /// An external-call / bif operand named an import index past the
    /// end of the `ImpT` table.
    ImportIndexOutOfRange {
        /// The import index referenced.
        index: u64,
    },
    /// A `bs_put_string` / `bs_match_string` operand or a `bs_create_bin`
    /// `string` segment named a `StrT` slice (`offset..offset+len`)
    /// that ran past the end of the string table or whose end is not
    /// representable as a byte offset.
    StringRangeOutOfRange {
        /// Start offset into `StrT`.
        offset: u64,
        /// Byte length of the slice.
        len: u64,
        /// Total bytes available in `StrT`.
        available: usize,
    },
    /// A `make_fun*` / `call_fun2` operand named a lambda index past
    /// the end of the `FunT` table.
    LambdaIndexOutOfRange {
        /// The lambda index referenced.
        index: u64,
    },
    /// A `make_fun*` / integer-form `call_fun2` operand carried a
    /// `u`-tagged lambda index wider than [`u64`]. `FunT` ordinals
    /// originate as [`u32`], so the value cannot name an entry.
    LambdaIndexTooWide {
        /// Bytes in the canonical unsigned magnitude. Values above
        /// eight bytes are represented by `Operand::UOverflow`.
        magnitude_bytes: usize,
    },
    /// A `z=5` typed-register operand named a Type-table index past
    /// the end of the `Type` chunk.
    TypeIndexOutOfRange {
        /// The Type-table index referenced.
        index: u32,
    },
    /// The `FunT` chunk was present but its byte layout was malformed.
    /// Tooling resolution rejects a short count word and a body length
    /// that is not a multiple of the 24-byte entry stride; executable
    /// validation additionally bounds the declared row count by the
    /// complete-row total and checks each row's name index and entry
    /// label against the atom and label tables.
    MalformedFunT {
        /// Human-readable description of the layout fault.
        what: &'static str,
    },
    /// An executable DbgB chunk violates its versioned record grammar.
    MalformedDebugChunk {
        /// Description of the rejected record or operand.
        what: &'static str,
        /// Byte offset in the DbgB payload where the rejected record,
        /// operand or header field starts.
        offset: usize,
    },
    /// The `Type` chunk was present with a version this decoder does
    /// not understand.
    UnsupportedTypeChunkVersion {
        /// Version word from the `Type` chunk.
        version: u32,
    },
    /// The `Type` chunk was present but malformed.
    MalformedTypeChunk {
        /// Human-readable description of the layout fault.
        what: &'static str,
    },
    /// A sibling-chunk decoder in `erly-beam` failed (`LitT`, `ImpT`,
    /// `Line`, or `CInf`), or the mandatory `Code` chunk was absent.
    /// The underlying typed
    /// [`BeamError`] is preserved as the error source so callers can
    /// inspect or downcast it; the resolution step here cannot proceed
    /// without the sibling table.
    ChunkDecode {
        /// Which sibling table failed to decode.
        table: &'static str,
        /// The underlying typed `erly-beam` decode error.
        source: BeamError,
    },
    /// The `CInf` chunk decoded as ETF but did not have the shape the
    /// resolve pass needs to name module-source line locations: either
    /// the payload was not a proper list, or the `source` key was
    /// present with a value that is not an Erlang string.
    ///
    /// An *absent* `CInf` chunk, or a `CInf` proplist with no `source`
    /// key, is not an error -- `beam_disasm.erl` defaults that case to
    /// `""` (`proplists:get_value(source, CompInfo, "")`) and so do we.
    /// A present-but-malformed value is: substituting `""` would
    /// fabricate an empty [`crate::disasm::SourceLocation::file`] for every line
    /// in the module, and OTP makes no such substitution either --
    /// `filename:basename/1` is liberal about what chardata it flattens
    /// but raises `function_clause` on a value it cannot.
    MalformedCompileInfo {
        /// Which part of the chunk was wrong.
        what: &'static str,
        /// Shape of the offending term.
        got: TermDescription,
    },
}

impl DisasmError {
    pub(crate) fn chunk_decode(table: &'static str, err: BeamError) -> Self {
        DisasmError::ChunkDecode { table, source: err }
    }
}

impl fmt::Display for DisasmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DisasmError::CodeHeaderTruncated { len } => write!(
                f,
                "Code chunk is {len} bytes; needs at least the 20-byte sub-header"
            ),
            DisasmError::InvalidCodeHeaderSize {
                declared,
                available,
            } => write!(
                f,
                "invalid executable Code header size {declared} in {available} bytes"
            ),
            DisasmError::UnsupportedInstructionSet { found } => write!(
                f,
                "unsupported BEAM instruction set {found} (expected 0 = BEAM_FORMAT_NUMBER)"
            ),
            DisasmError::Truncated { offset, needed } => write!(
                f,
                "opcode stream truncated at offset {offset}: needed {needed} more byte(s)"
            ),
            DisasmError::UnknownOpcode { num, offset } => write!(
                f,
                "unknown opcode {num} at offset {offset} (supported range 1-{})",
                super::opcodes::MAX_OPCODE
            ),
            DisasmError::InvalidExtendedTag { sub, offset } => write!(
                f,
                "invalid extended (z) tag sub-type {sub} at offset {offset} (known range 0-5)"
            ),
            DisasmError::NestedTagMismatch { tag, offset } => write!(
                f,
                "nested operand at offset {offset} must carry the unsigned (u) tag, found tag {tag}"
            ),
            DisasmError::InvalidAllocKind { kind, offset } => write!(
                f,
                "allocation-list entry at offset {offset} carries unknown kind {kind} (known range 0-2)"
            ),
            DisasmError::OperandNestingTooDeep { offset } => write!(
                f,
                "operand at offset {offset} nests past the decoder's descent budget"
            ),
            DisasmError::MalformedExtendedTag { byte, offset } => write!(
                f,
                "malformed extended (z) tag byte {byte:#04x} at offset {offset} (bit 3 set on a single-byte marker)"
            ),
            DisasmError::IntegerTooWide {
                position,
                width_bits,
                offset,
            } => write!(
                f,
                "operand at offset {offset} names a {position}, whose value does not fit the {width_bits}-bit representation that position requires"
            ),
            DisasmError::MalformedFunctionStructure { what } => {
                write!(f, "malformed function structure: {what}")
            }
            DisasmError::AtomIndexOutOfRange { index } => {
                write!(f, "atom index {index} out of range")
            }
            DisasmError::LiteralIndexOutOfRange { index } => {
                write!(f, "literal index {index} out of range")
            }
            DisasmError::ImportIndexOutOfRange { index } => {
                write!(f, "import index {index} out of range")
            }
            DisasmError::StringRangeOutOfRange {
                offset,
                len,
                available,
            } => write!(
                f,
                "string slice {offset}+{len} out of range (StrT has {available} bytes)"
            ),
            DisasmError::LambdaIndexOutOfRange { index } => {
                write!(f, "lambda index {index} out of range")
            }
            DisasmError::LambdaIndexTooWide { magnitude_bytes } => {
                write!(
                    f,
                    "lambda index needs {magnitude_bytes} magnitude bytes and cannot name a FunT entry"
                )
            }
            DisasmError::TypeIndexOutOfRange { index } => {
                write!(f, "type index {index} out of range")
            }
            DisasmError::MalformedDebugChunk { what, offset } => {
                write!(f, "malformed DbgB chunk: {what} at offset {offset}")
            }
            DisasmError::MalformedFunT { what } => write!(f, "malformed FunT chunk: {what}"),
            DisasmError::UnsupportedTypeChunkVersion { version } => {
                write!(f, "unsupported Type chunk version {version}")
            }
            DisasmError::MalformedTypeChunk { what } => {
                write!(f, "malformed Type chunk: {what}")
            }
            DisasmError::ChunkDecode { table, source } => {
                write!(f, "{table} chunk decode failed: {source}")
            }
            DisasmError::MalformedCompileInfo { what, got } => {
                write!(f, "malformed CInf chunk: {what}; got {got}")
            }
        }
    }
}

impl std::error::Error for DisasmError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            DisasmError::ChunkDecode { source, .. } => Some(source),
            _ => None,
        }
    }
}
