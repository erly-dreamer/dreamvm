//! Structural chunk decoders.
//!
//! Public types declared here are the surface the scope doc commits
//! to. See `docs/crates/rizer-beam-format.md` for what each decoder
//! covers.
//!
//! Index-table wire format (ExpT / ImpT / LocT):
//!   <<NumEntries:32, [<<I1:32, I2:32, I3:32>> || _ <- 1..NumEntries]>>
//! Atom indices are 1-based; index 0 and out-of-range -> AtomTableMalformed.

use crate::error::BeamError;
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

// ---------------------------------------------------------------------------
// Index-table decoders (ExpT / ImpT / LocT)
// ---------------------------------------------------------------------------

/// Decode an `ExpT` or `LocT` payload into a list of `(name_idx, arity, label)`
/// triples, then resolve atoms.
///
/// Wire format: `<<Count:32, [<<I1:32, I2:32, I3:32>>]>>`.
/// Atom indices are 1-based; 0 or out-of-range -> `AtomTableMalformed`.
pub(crate) fn decode_expt(data: &[u8], atoms: &[Atom]) -> Result<Vec<Export>, BeamError> {
    let (count, entries) = read_index_table(data)?;
    let mut out = Vec::with_capacity(count);
    for (i1, i2, i3) in entries {
        let name = lookup_atom(atoms, i1)?;
        out.push(Export {
            name,
            arity: i2,
            label: i3,
        });
    }
    Ok(out)
}

/// Decode an `ImpT` payload into a list of `Import` values.
pub(crate) fn decode_impt(data: &[u8], atoms: &[Atom]) -> Result<Vec<Import>, BeamError> {
    let (count, entries) = read_index_table(data)?;
    let mut out = Vec::with_capacity(count);
    for (i1, i2, i3) in entries {
        let module = lookup_atom(atoms, i1)?;
        let name = lookup_atom(atoms, i2)?;
        out.push(Import {
            module,
            name,
            arity: i3,
        });
    }
    Ok(out)
}

/// Decode a `LocT` payload into a list of `Local` values.
pub(crate) fn decode_loct(data: &[u8], atoms: &[Atom]) -> Result<Vec<Local>, BeamError> {
    let (count, entries) = read_index_table(data)?;
    let mut out = Vec::with_capacity(count);
    for (i1, i2, i3) in entries {
        let name = lookup_atom(atoms, i1)?;
        out.push(Local {
            name,
            arity: i2,
            label: i3,
        });
    }
    Ok(out)
}

/// Parse the common `<<Count:32, [<<I1:32, I2:32, I3:32>>...]>>` layout.
///
/// Returns `(count, vec_of_triples)`. Uses a pre-allocation cap so a
/// hostile count word cannot force a huge allocation before we detect
/// truncation in the per-entry loop.
#[allow(clippy::type_complexity)]
fn read_index_table(data: &[u8]) -> Result<(usize, Vec<(u32, u32, u32)>), BeamError> {
    if data.len() < 4 {
        return Err(BeamError::AtomTableMalformed);
    }
    let count = u32::from_be_bytes(data[0..4].try_into().unwrap()) as usize;
    // Each entry is 12 bytes; cap pre-alloc defensively.
    let cap = count.min(data.len() / 12);
    let mut entries = Vec::with_capacity(cap);
    for i in 0..count {
        let base = 4 + i * 12;
        // Each entry is 3 × u32 = 12 bytes.
        let end = base.checked_add(12).ok_or(BeamError::AtomTableMalformed)?;
        if end > data.len() {
            return Err(BeamError::AtomTableMalformed);
        }
        let i1 = u32::from_be_bytes(data[base..base + 4].try_into().unwrap());
        let i2 = u32::from_be_bytes(data[base + 4..base + 8].try_into().unwrap());
        let i3 = u32::from_be_bytes(data[base + 8..base + 12].try_into().unwrap());
        entries.push((i1, i2, i3));
    }
    Ok((count, entries))
}

/// Resolve a 1-based atom index against the pre-decoded atom table.
///
/// Index 0 and indices beyond the table length both surface as
/// `AtomTableMalformed`. No separate variant is warranted until the scope
/// doc introduces one.
fn lookup_atom(atoms: &[Atom], idx: u32) -> Result<Atom, BeamError> {
    if idx == 0 || idx as usize > atoms.len() {
        return Err(BeamError::AtomTableMalformed);
    }
    Ok(atoms[idx as usize - 1].clone())
}

// ---------------------------------------------------------------------------
// ETF-blob chunk decoder
// ---------------------------------------------------------------------------

/// Decode a single ETF-encoded chunk payload (Attr, CInf, Docs).
///
/// The payload is a `term_to_binary/1` blob with the leading version byte
/// 131. Decodes via `rizer_etf::decode_with_prefix`; wraps failures into
/// `BeamError::EtfDecode { chunk, source }`.
pub(crate) fn decode_etf_blob(chunk_id: [u8; 4], data: &[u8]) -> Result<Term, BeamError> {
    rizer_etf::decode_with_prefix(data).map_err(|source| BeamError::EtfDecode {
        chunk: chunk_id,
        source,
    })
}

// ---------------------------------------------------------------------------
// Dbgi chunk decoder
// ---------------------------------------------------------------------------

/// Decode a `Dbgi` chunk payload into a [`DebugInfo`] value.
///
/// Decision tree:
///
/// 1. Empty payload -> [`DebugInfo::Empty`] (compiled with `+strip`).
/// 2. `data[0] == 0` -> encrypted form; next byte is mode-name length.
/// 3. Otherwise -> ETF tuple `{debug_info_v1, Backend, Data}`.
///
/// Wire layout for the encrypted form (verified against
/// `lib/stdlib/src/beam_lib.erl`):
/// ```text
/// <0:8, ModeNameLen:8, ModeName:ModeNameLen/binary, Ciphertext/binary>
/// ```
pub(crate) fn decode_dbgi(data: &[u8]) -> Result<DebugInfo, BeamError> {
    // --- 1. Empty payload ---------------------------------------------------
    if data.is_empty() {
        return Ok(DebugInfo::Empty);
    }

    // --- 2. Encrypted form --------------------------------------------------
    if data[0] == 0 {
        // Need at least 2 bytes for the zero marker and the mode-name length.
        if data.len() < 2 {
            return Err(BeamError::UnexpectedTermShape {
                chunk: *b"Dbgi",
                detail: "encrypted Dbgi: payload too short for mode-name length byte".to_string(),
            });
        }
        let mode_len = data[1] as usize;
        let mode_end = 2 + mode_len;
        if mode_end > data.len() {
            return Err(BeamError::UnexpectedTermShape {
                chunk: *b"Dbgi",
                detail: format!(
                    "encrypted Dbgi: mode-name length {mode_len} exceeds remaining payload"
                ),
            });
        }
        let mode = std::str::from_utf8(&data[2..mode_end])
            .map_err(|_| BeamError::UnexpectedTermShape {
                chunk: *b"Dbgi",
                detail: "encrypted Dbgi: mode name is not valid UTF-8".to_string(),
            })?
            .to_string();
        let payload = data[mode_end..].to_vec();
        return Ok(DebugInfo::Encrypted { mode, payload });
    }

    // --- 3. ETF tuple form --------------------------------------------------
    let term = rizer_etf::decode_with_prefix(data).map_err(|source| BeamError::EtfDecode {
        chunk: *b"Dbgi",
        source,
    })?;

    // Top-level must be a 3-tuple {debug_info_v1, Backend, Data}.
    let elems = match &term {
        Term::Tuple(elems) => elems,
        _ => {
            return Err(BeamError::UnexpectedTermShape {
                chunk: *b"Dbgi",
                detail: format!("expected tuple, got {term:?}"),
            });
        }
    };

    if elems.len() != 3 {
        return Err(BeamError::UnexpectedTermShape {
            chunk: *b"Dbgi",
            detail: format!("expected 3-tuple, got {}-tuple", elems.len()),
        });
    }

    // Position 0: atom `debug_info_v1`.
    match &elems[0] {
        Term::Atom(a) if a.as_str() == "debug_info_v1" => {}
        _ => {
            return Err(BeamError::UnexpectedTermShape {
                chunk: *b"Dbgi",
                detail: format!(
                    "expected atom debug_info_v1 at position 0, got {:?}",
                    elems[0]
                ),
            });
        }
    }

    // Position 1: backend atom.
    let backend_atom = match &elems[1] {
        Term::Atom(a) => a.clone(),
        _ => {
            return Err(BeamError::UnexpectedTermShape {
                chunk: *b"Dbgi",
                detail: format!("expected atom backend at position 1, got {:?}", elems[1]),
            });
        }
    };

    // Borrow `elems[2]` rather than cloning the whole subtree up front:
    // the dispatch arms only keep the leaf sub-terms, so cloning the
    // entire data term and then extracting from the clone copies the
    // tree twice. For a 100KB Dbgi blob with a deeply nested abstract
    // code tree this matters.
    let data_term = &elems[2];

    match backend_atom.as_str() {
        "erl_abstract_code" => {
            // Data should be a 2-tuple {AbstractCode, CompileOpts}.
            match data_term {
                Term::Tuple(inner) if inner.len() == 2 => Ok(DebugInfo::Erlang {
                    abstract_code: inner[0].clone(),
                    compile_opts: inner[1].clone(),
                }),
                _ => Err(BeamError::UnexpectedTermShape {
                    chunk: *b"Dbgi",
                    detail: format!(
                        "erl_abstract_code: expected 2-tuple {{AbstractCode, CompileOpts}}, got {data_term:?}"
                    ),
                }),
            }
        }
        "elixir_erl" => {
            // Data should be a 3-tuple {:elixir_v1, Map, Specs}.
            match data_term {
                Term::Tuple(inner) if inner.len() == 3 => {
                    match &inner[0] {
                        Term::Atom(a) if a.as_str() == "elixir_v1" => {}
                        _ => {
                            return Err(BeamError::UnexpectedTermShape {
                                chunk: *b"Dbgi",
                                detail: format!(
                                    "elixir_erl: expected atom elixir_v1 at position 0, got {:?}",
                                    inner[0]
                                ),
                            });
                        }
                    }
                    Ok(DebugInfo::Elixir {
                        metadata: inner[1].clone(),
                        specs: inner[2].clone(),
                    })
                }
                _ => Err(BeamError::UnexpectedTermShape {
                    chunk: *b"Dbgi",
                    detail: format!(
                        "elixir_erl: expected 3-tuple {{elixir_v1, Map, Specs}}, got {data_term:?}"
                    ),
                }),
            }
        }
        other => Ok(DebugInfo::Other {
            backend: other.to_string(),
            data: data_term.clone(),
        }),
    }
}
