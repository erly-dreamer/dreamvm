//! The disassembly orchestrator: header, instruction loop, function
//! chunking, and the call into the resolve pass.
//!
//! Mirrors `beam_disasm.erl`'s `beam_disasm_code` / `disasm_code` /
//! `get_function_chunks` / `resolve_names` pipeline.

use std::sync::Arc;

use crate::{BeamError, Import, LineTable, ParsedBeam};
use erly_etf::{Term, decode_string, describe_term};
use erly_symbols::Atom;

use super::error::DisasmError;
use super::opcodes::{self, Opcode};
use super::operand::{Cursor, Lambda, Operand};
use super::resolve::{self, FunctionTable};
use super::types;

/// A fully decoded and resolved module disassembly.
#[derive(Debug, Clone, PartialEq)]
pub struct Disassembly {
    /// The module being disassembled (atom-table index 1).
    pub module: Atom,
    /// `InstructionSet` from the `Code` sub-header. Always 0
    /// (`BEAM_FORMAT_NUMBER`); validated on decode.
    pub instruction_set: u32,
    /// `OpcodeMax` from the `Code` sub-header.
    pub opcode_max: u32,
    /// The `Type` chunk's format version, or `None` when the module carries no
    /// `Type` chunk. Lets a caller mirror OTP's trust posture over the proven
    /// operand types (trust v3/v4, discard v2) without re-parsing the chunk.
    /// Read from the chunk's 4-byte version header (`types::type_chunk_version`).
    pub type_chunk_version: Option<u32>,
    /// Every entry in the module's `FunT` chunk, in table order.
    ///
    /// This includes entries that no decoded instruction references. Each
    /// [`Lambda`] retains its zero-based table position as `old_index` and its
    /// independently encoded compiler `index` word.
    pub lambdas: Vec<Lambda>,
    /// One entry per function in the module, in code order.
    pub functions: Vec<Function>,
}

/// One function's decoded instructions.
#[derive(Debug, Clone, PartialEq)]
pub struct Function {
    /// Function name (from the `func_info` instruction).
    pub name: Atom,
    /// Function arity.
    pub arity: u32,
    /// Entry label (the `label` immediately following `func_info`).
    pub entry: u32,
    /// The function body, including the leading `func_info` and entry
    /// `label`, mirroring `beam_disasm`'s `#function.code`.
    pub instructions: Vec<Instruction>,
}

/// One decoded instruction.
#[derive(Debug, Clone, PartialEq)]
pub struct Instruction {
    /// The opcode (name + arity + deprecation), from `genop.tab`.
    pub op: Opcode,
    /// Operands in wire order. Semantic roles (which operand is the
    /// fail label, which is the destination) follow from the opcode;
    /// this crate does not regroup them the way `beam_disasm` does.
    pub args: Vec<Operand>,
    /// Source location, present only on `line` instructions whose `u`
    /// index resolves against a `Line` chunk. `beam_disasm` rewrites
    /// `{line,[{u,Index}]}` to `{line,[{location,File,Line}]}`; we
    /// keep the raw operand in `args` and surface the resolved
    /// location here so the operand list stays lossless.
    /// `None` when the module has no `Line` chunk or the index is the
    /// zero sentinel.
    pub location: Option<SourceLocation>,
}

/// A resolved source location for a `line` instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceLocation {
    /// Source file name, shared by every instruction that resolves to the
    /// same module source or Line-table file entry.
    pub file: Arc<str>,
    /// 1-based line number.
    pub line: u32,
}

/// A flat decoded instruction before function chunking and resolution.
pub(crate) struct RawInstruction {
    pub(crate) op: &'static Opcode,
    pub(crate) args: Vec<Operand>,
}

/// Borrowed sibling tables decoded from the same executable chunk index.
///
/// Use [`ParsedBeam::parse_executable`] before decoding these tables. The
/// caller retains their storage for this synchronous instruction decode.
#[derive(Clone, Copy)]
pub struct ExecutableTables<'a> {
    /// The selected import table.
    pub imports: &'a [Import],
    /// The selected literal table, or an empty slice when absent.
    pub literals: &'a [Term],
    /// The selected supported line table, if present.
    pub lines: Option<&'a LineTable>,
}

/// Decode instructions for executable admission using already decoded tables.
///
/// Shares the tooling instruction decoder while honoring the declared Code
/// header and ERTS type-table fallback. Implicit line filenames use the module
/// name plus `.erl`; compile metadata is not interpreted as a source path.
///
/// # Errors
///
/// Returns [`DisasmError`] for malformed headers, instruction bytes, supported
/// type tables or referenced sibling-table indices.
pub fn disassemble_executable(
    beam: &ParsedBeam,
    tables: ExecutableTables<'_>,
) -> Result<Disassembly, DisasmError> {
    disassemble_inner(beam, Some(tables))
}

/// Disassemble the `Code` chunk of an already-parsed module.
///
/// Resolves operands against the module's atom / import / literal /
/// string / lambda / line tables. The whole module is required (not
/// just the `Code` bytes) because resolution is the product: a bare
/// operand index is not a disassembly.
///
/// # Errors
///
/// Returns [`DisasmError`] for any malformed byte in the `Code` chunk
/// or a referenced sibling table: a truncated sub-header, an unknown
/// opcode, a compact-term operand with an unsupported tag, or a table
/// index that runs past the end of its chunk. A *missing* location is
/// not an error: source locations are optional, so a `line` operand
/// with no resolvable entry (no `Line` table, an out-of-range entry,
/// or a named file past the file table) leaves
/// [`Instruction::location`] as `None` instead of failing.
pub fn disassemble(beam: &ParsedBeam) -> Result<Disassembly, DisasmError> {
    disassemble_inner(beam, None)
}

fn disassemble_inner(
    beam: &ParsedBeam,
    tables: Option<ExecutableTables<'_>>,
) -> Result<Disassembly, DisasmError> {
    let code = beam
        .chunk(b"Code")
        .ok_or_else(|| {
            // `Code` is a mandatory chunk in `erly-beam`'s parse
            // gate, so a real ParsedBeam always has it; surface a typed
            // error rather than panicking if a future caller hands us a
            // hand-built value without one.
            DisasmError::chunk_decode("Code", BeamError::MandatoryChunkMissing { id: *b"Code" })
        })?
        .data;

    // --- Sub-header (20 bytes) -------------------------------------------
    if code.len() < 20 {
        return Err(DisasmError::CodeHeaderTruncated { len: code.len() });
    }
    let instruction_set = be_u32(code, 4);
    if instruction_set != 0 {
        return Err(DisasmError::UnsupportedInstructionSet {
            found: instruction_set,
        });
    }
    let opcode_max = be_u32(code, 8);
    // Bytes 0..4 SubSize, 12..16 NumLabels, 16..20 NumFunctions are
    // skipped exactly as beam_disasm_code does (it binds them with `_`).
    let stream_start = if tables.is_some() {
        super::structure::executable_code_header(code)?.0
    } else {
        20
    };
    let stream = &code[stream_start..];

    // --- Tables for the table-only resolutions ---------------------------
    let atoms = beam.atoms();
    let owned_literals;
    let literals = if let Some(tables) = &tables {
        tables.literals
    } else {
        owned_literals = match beam.literals() {
            Some(Ok(lits)) => lits,
            Some(Err(error)) => return Err(DisasmError::chunk_decode("LitT", error)),
            None => Vec::new(),
        };
        &owned_literals
    };
    let type_chunk = beam.chunk(b"Type").map(|c| c.data);
    let type_chunk_version = types::type_chunk_version(type_chunk);
    let owned_types;
    let type_table = if tables.is_some() {
        if !matches!(type_chunk_version, Some(3 | 4)) {
            if type_chunk.is_some_and(|raw| raw.len() < 4) {
                return Err(DisasmError::MalformedTypeChunk {
                    what: "version shorter than 4 bytes",
                });
            }
            types::TypeTable::Any
        } else {
            owned_types = types::decode_executable_type_table(
                type_chunk.expect("version implies a Type chunk"),
            )?;
            types::TypeTable::Checked(&owned_types)
        }
    } else {
        owned_types = types::decode_type_table(type_chunk)?;
        types::TypeTable::Checked(&owned_types)
    };

    // --- Flat instruction decode -----------------------------------------
    let raw = decode_stream(stream, atoms, literals, type_table)?;

    // --- Function chunking -----------------------------------------------
    let chunks = chunk_functions(raw)?;

    // --- Resolve pass ----------------------------------------------------
    let module = module_atom(beam)?;
    let owned_imports;
    let imports = if let Some(tables) = &tables {
        tables.imports
    } else {
        owned_imports = beam
            .imports()
            .map_err(|error| DisasmError::chunk_decode("ImpT", error))?;
        &owned_imports
    };
    let strt = beam.chunk(b"StrT").map(|c| c.data).unwrap_or(&[]);
    // Tooling resolution walks every complete FunT row; executable
    // resolution reads only the declared row count (`beam_file.c`).
    let lambdas = resolve::decode_funt(beam, &module, tables.is_some())?;
    let owned_lines;
    let lines = if let Some(tables) = &tables {
        tables.lines
    } else {
        owned_lines = match beam.lines() {
            Some(Ok(table)) => Some(table),
            Some(Err(error)) => return Err(DisasmError::chunk_decode("Line", error)),
            None => None,
        };
        owned_lines.as_ref()
    };
    let source = if tables.is_some() {
        Arc::<str>::from(format!("{}.erl", module.as_str()))
    } else {
        // beam_disasm names line locations with
        // `filename:basename(proplists:get_value(source, CompInfo, ""))`,
        // so the tooling projection basenames the CInf source too.
        let full = cinf_source(beam)?.unwrap_or_default();
        let base = std::path::Path::new(&full)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&full);
        Arc::<str>::from(base)
    };
    let line_files: Vec<Arc<str>> = lines
        .as_ref()
        .map(|table| {
            table
                .files
                .iter()
                .map(|file| Arc::<str>::from(file.as_str()))
                .collect()
        })
        .unwrap_or_default();
    let table = FunctionTable {
        imports,
        strt,
        lambdas: &lambdas,
        lines,
        source: &source,
        line_files: &line_files,
    };

    let functions = chunks
        .into_iter()
        .map(|chunk| resolve::resolve_function(chunk, &table))
        .collect::<Result<Vec<_>, _>>()?;

    Ok(Disassembly {
        module,
        instruction_set,
        opcode_max,
        type_chunk_version,
        lambdas,
        functions,
    })
}

/// Extract the module's own source path from the `CInf` chunk's
/// `source` compile-info key, the same value `beam_disasm` uses to
/// name line locations in the module source. `CInf` is
/// `term_to_binary([{version,_},{options,_} | CompileInfo])`, a proplist
/// of `{atom, value}` tuples. Used only to name
/// [`crate::LineFile::Source`] line entries.
///
/// `Ok(None)` covers the two absences `beam_disasm.erl` also tolerates:
/// no `CInf` chunk (`optional_chunk(F, "CInf") -> none` gives `[]`) and
/// a `CInf` proplist with no `source` key
/// (`proplists:get_value(source, CompInfo, "")`). Both leave the module
/// source unnamed, and the caller substitutes `""`.
///
/// Every other fault is a typed error rather than a silent `""`.
/// Returning `None` for a malformed `CInf` would fabricate an empty
/// `SourceLocation.file` for every line in the module -- the "fallback
/// to unknown" shape DREAM's resilience discipline rules out. OTP
/// makes no such substitution: `binary_to_term/1` raises `badarg` on a
/// non-ETF payload and `proplists:get_value/3` raises `function_clause`
/// on a non-list. `filename:basename/1` is liberal about the chardata
/// it will flatten (it passes an out-of-range code point straight
/// through and flattens an atom list tail), so it is not the validator
/// here; `erly_etf::decode_string` is, and its rejection is surfaced
/// rather than swallowed.
fn cinf_source(beam: &ParsedBeam) -> Result<Option<String>, DisasmError> {
    let Some(info) = beam.compile_info() else {
        return Ok(None);
    };
    let info = info.map_err(|e| DisasmError::chunk_decode("CInf", e))?;
    let elements: &[Term] = match &info {
        Term::Nil => &[],
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => elements,
        other => {
            return Err(DisasmError::MalformedCompileInfo {
                what: "payload is not a proper list",
                got: describe_term(other),
            });
        }
    };
    // Selection is local: only a `{source, Value}` two-element tuple
    // is accepted, and any other element (a non-pair, a `source`
    // tuple of another arity, a bare `source` atom) is skipped rather
    // than rejected. `proplists:get_value/3` differs there: it stops
    // on a bare matching atom and on a matching-key tuple of any
    // arity, so a `{source, _, _}` element would end its search. The
    // compiler emits only two-element pairs in `CInf`, so the walk
    // past such elements is safe for this optional metadata.
    let Some(value) = elements.iter().find_map(|item| match item {
        Term::Tuple(kv) => match kv.as_slice() {
            [Term::Atom(key), value] if key.as_str() == "source" => Some(value),
            _ => None,
        },
        _ => None,
    }) else {
        return Ok(None);
    };
    decode_string(value)
        .map(Some)
        .map_err(|got| DisasmError::MalformedCompileInfo {
            what: "`source` value is not a string",
            got,
        })
}

fn be_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

/// The module name is atom-table index 1 (the BEAM convention; the
/// compiler always emits the module name as the first atom).
fn module_atom(beam: &ParsedBeam) -> Result<Atom, DisasmError> {
    beam.atoms()
        .first()
        .cloned()
        .ok_or(DisasmError::AtomIndexOutOfRange { index: 1 })
}

/// Decode the flat instruction stream. Mirrors `disasm_code`: read an
/// opcode, then `arity` operands, until the bytes run out.
fn decode_stream(
    stream: &[u8],
    atoms: &[Atom],
    literals: &[Term],
    types: types::TypeTable<'_>,
) -> Result<Vec<RawInstruction>, DisasmError> {
    let mut cursor = Cursor::new(stream, atoms, literals, types);
    let mut out = Vec::with_capacity(stream.len() / 4);
    while !cursor.is_empty() {
        let (num, offset) = cursor.read_opcode()?;
        let op = opcodes::lookup(num).ok_or(DisasmError::UnknownOpcode { num, offset })?;
        let mut args = Vec::with_capacity(op.arity as usize);
        for _ in 0..op.arity {
            args.push(cursor.decode_operand()?);
        }
        out.push(RawInstruction { op, args });
    }
    Ok(out)
}

/// A function chunk: the leading module-level labels, the `func_info`,
/// the entry label, and the body up to the next function's leading
/// labels. Carries the decoded MFA so the resolve pass needn't
/// re-read the `func_info` operands.
pub(crate) struct FunctionChunk {
    pub(crate) name: Atom,
    pub(crate) arity: u32,
    pub(crate) entry: u32,
    pub(crate) instructions: Vec<RawInstruction>,
}

/// Split the flat stream into per-function chunks. Mirrors
/// `get_function_chunks` / `get_funs` / `get_fun`:
///
/// - Leading `label`/`line` instructions before a `func_info` are
///   prepended to that function (the redundant pre-R8 labels OTP keeps).
/// - Each function body runs from its `func_info` until just before
///   the *leading labels of the next* `func_info`. A module-level
///   `int_code_end` after the last body is dropped (it belongs to no
///   function); it is not otherwise treated as a boundary.
///
/// `get_fun` accumulates the body, and when it reaches the next
/// `func_info` it peels the trailing `label`/`line` run back off as the
/// next function's leading labels. We implement that by scanning a
/// `Vec` with indices: find each `func_info`, then back up over the
/// labels/lines that immediately precede the *next* `func_info`.
fn chunk_functions(raw: Vec<RawInstruction>) -> Result<Vec<FunctionChunk>, DisasmError> {
    if raw.is_empty() {
        return Err(DisasmError::MalformedFunctionStructure {
            what: "empty code segment",
        });
    }

    // Drop a trailing module-level int_code_end; it belongs to no
    // function (get_fun stops on it without emitting it into a body).
    let mut instrs = raw;
    if instrs.last().map(|i| i.op.name) == Some("int_code_end") {
        instrs.pop();
    }

    // Index of every func_info. The last function's body simply
    // extends to the end of the instruction list (no sentinel is
    // appended).
    let func_info_idx: Vec<usize> = instrs
        .iter()
        .enumerate()
        .filter(|(_, i)| i.op.name == "func_info")
        .map(|(idx, _)| idx)
        .collect();

    if func_info_idx.is_empty() {
        return Err(DisasmError::MalformedFunctionStructure {
            what: "no func_info in code segment",
        });
    }

    // Only module-level labels/lines may precede the first func_info
    // (they lead the first function, per get_funs). Anything else is a
    // malformed stream -- fail loud rather than sweeping it into the
    // first function's body.
    if instrs[..func_info_idx[0]].iter().any(|i| !is_leading(i)) {
        return Err(DisasmError::MalformedFunctionStructure {
            what: "non-label/line instruction before the first func_info",
        });
    }

    // Each function starts at the leading-label run before its
    // func_info and ends where the next function's leading-label run
    // begins. The first function's leading labels start at index 0.
    let mut starts: Vec<usize> = Vec::with_capacity(func_info_idx.len());
    starts.push(0);
    for &fi in &func_info_idx[1..] {
        // Back up over labels/lines immediately preceding this
        // func_info; they lead this function, not the previous body.
        let mut start = fi;
        while start > 0 && is_leading(&instrs[start - 1]) {
            start -= 1;
        }
        starts.push(start);
    }

    // Boundaries: function i spans starts[i]..starts[i+1] (last to end).
    let total = instrs.len();
    let bounds: Vec<(usize, usize)> = starts
        .iter()
        .enumerate()
        .map(|(i, &s)| (s, starts.get(i + 1).copied().unwrap_or(total)))
        .collect();

    // Distribute instructions into per-function bodies. The bounds are
    // contiguous and ascending (function i is starts[i]..starts[i+1],
    // covering 0..total), so a single forward cursor assigns each
    // instruction in one pass rather than rescanning the bounds.
    let mut bodies: Vec<Vec<RawInstruction>> = bounds
        .iter()
        .map(|&(start, end)| Vec::with_capacity(end - start))
        .collect();
    let mut which = 0usize;
    for (idx, instr) in instrs.into_iter().enumerate() {
        while idx >= bounds[which].1 {
            which += 1;
        }
        bodies[which].push(instr);
    }

    let mut chunks = Vec::with_capacity(bodies.len());
    for (i, body) in bodies.into_iter().enumerate() {
        let fi_offset = func_info_idx[i] - bounds[i].0;
        let func_info = &body[fi_offset];
        let (name, arity) = func_info_mfa(func_info)?;
        let entry = match body.get(fi_offset + 1) {
            Some(next) if next.op.name == "label" => label_value(next)?,
            _ => {
                return Err(DisasmError::MalformedFunctionStructure {
                    what: "func_info not followed by entry label",
                });
            }
        };
        chunks.push(FunctionChunk {
            name,
            arity,
            entry,
            instructions: body,
        });
    }

    Ok(chunks)
}

/// A leading instruction in `get_fun`'s sense: `label` or `line`
/// (`labels_r` walks both off the front of the next function).
fn is_leading(instr: &RawInstruction) -> bool {
    matches!(instr.op.name, "label" | "line")
}

/// Extract `(name, arity)` from a `func_info/3` instruction. Operands
/// are `[ModuleAtom, FunctionAtom, ArityU]` in wire order; the module
/// operand must be a resolved atom like the function name (its value is
/// not used here -- module identity comes from the atom table).
fn func_info_mfa(instr: &RawInstruction) -> Result<(Atom, u32), DisasmError> {
    match instr.args.as_slice() {
        [
            Operand::Atom(Some(_)),
            Operand::Atom(Some(name)),
            Operand::U(arity),
        ] => Ok((
            name.clone(),
            u32::try_from(*arity).map_err(|_| DisasmError::MalformedFunctionStructure {
                what: "func_info arity out of range",
            })?,
        )),
        _ => Err(DisasmError::MalformedFunctionStructure {
            what: "func_info operands not {atom, atom, arity}",
        }),
    }
}

/// Extract the `u`-tagged label value from a `label/1` instruction.
fn label_value(instr: &RawInstruction) -> Result<u32, DisasmError> {
    match instr.args.as_slice() {
        [Operand::U(label)] => {
            u32::try_from(*label).map_err(|_| DisasmError::MalformedFunctionStructure {
                what: "label value out of range",
            })
        }
        _ => Err(DisasmError::MalformedFunctionStructure {
            what: "label operand not a u value",
        }),
    }
}
