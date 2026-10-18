//! Errors produced during IR lowering and module construction.

use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// IrError
// ---------------------------------------------------------------------------

/// Errors produced during IR lowering.
#[derive(Debug, thiserror::Error)]
pub enum IrError {
    /// An opcode with no complete DREAM lowering was encountered.
    #[error("unsupported opcode: {0:?}")]
    UnsupportedOpcode(erly_beam_disasm::Opcode),

    /// A complete `FunT` declaration row violates the loader contract.
    #[error("invalid FunT declaration at row {row}: {reason}")]
    InvalidLocalFunDeclaration {
        /// Zero-based source `FunT` row.
        row: usize,
        /// Exact violated declaration law.
        reason: LocalFunDeclarationError,
    },

    /// Exact-capacity storage for the validated declaration projection failed.
    #[error("could not allocate local-fun declaration storage")]
    LocalFunDeclarationStorage,

    /// Storage for the portable module term image could not be allocated.
    #[error("could not allocate portable module term image storage")]
    ModuleTermImageStorage,

    /// The complete portable module term image cannot be named by
    /// [`crate::ModuleTermIndex`].
    #[error("portable module term image exceeds the literal-index domain")]
    ModuleTermImageIndexOverflow,

    /// A resolved literal occurrence does not match its exact LitT source.
    #[error("literal occurrence at index {index} disagrees with the module LitT image")]
    LiteralProvenanceMismatch {
        /// Exact decoded LitT index.
        index: u32,
    },

    /// The decoded module defines one label in more than one function range.
    #[error("decoded label {label} has more than one function owner")]
    AmbiguousLabelOwner {
        /// Duplicate decoded label.
        label: u32,
    },

    /// A label definition is outside the `Code` header's label count.
    #[error("decoded label {label} is outside the declared label count {label_count}")]
    LabelOutsideCodeHeader {
        /// Defined label number.
        label: u32,
        /// Label count declared by the `Code` header.
        label_count: u32,
    },

    /// The decoded module defines one label more than once.
    #[error("decoded label {label} is defined more than once")]
    DuplicateLabel {
        /// Label defined by two `label` instructions.
        label: u32,
    },

    /// A decoded label operand cannot fit DREAM's label representation.
    #[error("decoded label {label} exceeds u32")]
    LabelNumberOutOfRange {
        /// Raw decoded label operand.
        label: u64,
    },

    /// An operand had the wrong shape for its opcode.
    #[error("operand shape mismatch for opcode {opcode:?}: {reason}")]
    OperandMismatch {
        /// The opcode whose operands were malformed.
        opcode: erly_beam_disasm::Opcode,
        /// Human-readable description of what was wrong.
        reason: String,
    },

    /// The disassembler returned an error.
    #[error("disasm error: {0}")]
    Disasm(#[from] erly_beam_disasm::DisasmError),

    /// A BIF MFA was encountered at lowering time that the resolver did not
    /// recognise. The BIF is not in the registered set.
    #[error("unknown BIF {module:?}:{function:?}/{arity}")]
    UnknownBif {
        /// Canonical module identity.
        module: Atom,
        /// Canonical function identity.
        function: Atom,
        /// Function arity.
        arity: u32,
    },

    /// A label reference in an instruction points to a label that was not
    /// seen during the forward pass over the instruction stream.
    #[error("label {label} is out of range (not present in label_offsets)")]
    LabelOutOfRange {
        /// The offending label value.
        label: u32,
    },

    /// Storage for the complete portable atom image was unavailable.
    #[error("could not reserve portable module atom image storage")]
    ModuleAtomImageStorage,

    /// The complete portable atom image cannot be indexed by `u32` loci.
    #[error("portable module atom image has too many entries")]
    ModuleAtomImageIndexOverflow,

    /// A serialized exact atom image repeats one canonical identity.
    #[error("portable module atom image repeats atom {0:?}")]
    DuplicateModuleAtom(String),

    /// A grouped native-entry image must contain at least one callable entry.
    #[error("native entry module {module:?} has no functions")]
    EmptyNativeEntryModule {
        /// Canonical module identity requested by the caller.
        module: Atom,
    },

    /// One member of a grouped native-entry image names another module.
    #[error("native entry module expected {expected:?}, found {actual:?}")]
    NativeEntryModuleMismatch {
        /// Canonical module identity assigned to the grouped image.
        expected: Atom,
        /// Canonical module identity carried by the conflicting member.
        actual: Atom,
    },

    /// A grouped native-entry image exceeds its label or instruction domain.
    #[error("native entry module exceeds its executable index domain")]
    NativeEntryModuleIndexOverflow,

    /// Storage for a grouped native-entry module was unavailable.
    #[error("could not reserve native entry module storage")]
    NativeEntryModuleStorage,

    /// Failure decoding a whole-chunk ETF blob (Attr or CInf). Distinct
    /// from [`IrError::OperandMismatch`] because chunk data has no
    /// owning opcode -- it lives at the module level, not at any
    /// individual instruction.
    #[error("chunk {chunk}: {reason}")]
    ChunkDecode {
        /// Chunk identifier (`"attributes"` / `"compile_info"`).
        chunk: &'static str,
        /// Human-readable description of what was wrong.
        reason: String,
    },
}

/// Exact structural failures admitted by complete `FunT` validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LocalFunDeclarationError {
    /// A row names a module other than its containing module.
    #[error("row module does not match the containing module")]
    ModuleMismatch,
    /// The decoded table ordinal disagrees with the row's retained ordinal.
    #[error("old_index does not equal the source table position")]
    TablePositionMismatch,
    /// The table position cannot enter NEW_FUN_EXT's signed legacy field.
    #[error("old_index exceeds the signed legacy field")]
    LegacyIndexOverflow,
    /// Free variables outnumber the total function arity.
    #[error("num_free exceeds total arity")]
    FreeArityExceedsTotal,
    /// Callable arity cannot fit the runtime fun representation.
    #[error("callable arity exceeds 255")]
    CallableArityOverflow,
    /// No decoded function owns the row's entry label.
    #[error("entry label does not name a decoded target")]
    MissingTarget,
    /// Another source row already names this exact target label.
    #[error("entry label is already named by an earlier FunT row")]
    DuplicateTarget,
}
