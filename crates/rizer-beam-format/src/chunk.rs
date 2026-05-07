//! Structural chunk decoders.
//!
//! Public types declared here are the surface the scope doc commits
//! to; the bodies of the decoders land in phase 2 item 7. See
//! `docs/crates/rizer-beam-format.md` for what each decoder covers.

use rizer_etf::Term;
use rizer_symbols::Atom;

/// One entry in the `ExpT` (export table) chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Export {
    /// Exported function name.
    pub name: Atom,
    /// Exported function arity.
    pub arity: u32,
    /// Bytecode label.
    pub label: u32,
}

/// One entry in the `ImpT` (import table) chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Import {
    /// Module the symbol is imported from.
    pub module: Atom,
    /// Imported function name.
    pub name: Atom,
    /// Imported function arity.
    pub arity: u32,
}

/// One entry in the `LocT` (local function table) chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Local {
    /// Local function name.
    pub name: Atom,
    /// Local function arity.
    pub arity: u32,
    /// Bytecode label.
    pub label: u32,
}

/// One entry in the `Line` chunk's line-number table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineEntry {
    /// Index into [`LineTable::files`].
    pub file_index: u32,
    /// 1-based line number within that file.
    pub line: u32,
}

/// Decoded `Line` chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineTable {
    /// Line-table layout version (`0`, `1`, or `2` per OTP).
    pub version: u32,
    /// Layout-specific flag bits.
    pub flags: u32,
    /// Number of bytecode instructions covered by the table.
    pub num_instr: u32,
    /// Source file names referenced by [`LineEntry::file_index`].
    pub files: Vec<String>,
    /// One entry per covered instruction.
    pub entries: Vec<LineEntry>,
}

/// Decoded `Dbgi` chunk.
///
/// Backend selection is structural; this crate does not call into
/// the named backend module. Encrypted debug info is surfaced as
/// the [`DebugInfo::Encrypted`] variant; key handling and
/// decryption are user-side per the scope doc.
#[derive(Debug, Clone)]
pub enum DebugInfo {
    /// `Backend = erl_abstract_code`. `Data = {AbstractCode,
    /// CompileOpts}`.
    Erlang {
        /// Abstract code form list.
        abstract_code: Term,
        /// Compile-option keyword list.
        compile_opts: Term,
    },
    /// `Backend = :elixir_erl`. `Data = {:elixir_v1, Map, Specs}`.
    Elixir {
        /// Module metadata.
        metadata: Term,
        /// Type / callback list.
        specs: Term,
    },
    /// Backend we don't have a structural decoder for. Caller can
    /// introspect the raw `data` term.
    Other {
        /// Backend module name.
        backend: String,
        /// Raw payload term.
        data: Term,
    },
    /// Encrypted debug info: leading 1-byte zero marker, 1-byte
    /// mode-name length `N`, `N` raw UTF-8 bytes of the mode name,
    /// ciphertext. Decryption is out of scope for this crate.
    Encrypted {
        /// Mode-name string as found on the wire.
        mode: String,
        /// Ciphertext bytes.
        payload: Vec<u8>,
    },
    /// Empty `Dbgi` chunk -- compiled with `+strip` or without
    /// `debug_info`.
    Empty,
}
