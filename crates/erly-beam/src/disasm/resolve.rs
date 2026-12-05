//! The resolve pass: positional operand upgrades that need opcode
//! knowledge, plus `FunT` decode and `line` location attachment.
//!
//! The operand decoder already decoded the inline forms (floats,
//! fp-registers, alloc-lists, lists) and resolved the opcode-independent
//! table lookups (atoms, literals, type annotations). What remains needs
//! to know *which operand position* of *which opcode*
//! carries an import / string / lambda index. Those positions follow
//! `beam_disasm.erl`'s `resolve_inst` clauses.

use std::sync::Arc;

use crate::{Import, LineFile, LineTable, ParsedBeam};
use erly_symbols::Atom;

use super::decode::{Function, FunctionChunk, Instruction, RawInstruction, SourceLocation};
use super::error::DisasmError;
use super::operand::{Lambda, Operand};

/// The per-module tables the positional resolve pass consults.
pub(crate) struct FunctionTable<'a> {
    pub(crate) imports: &'a [Import],
    pub(crate) strt: &'a [u8],
    pub(crate) lambdas: &'a [Lambda],
    pub(crate) lines: Option<&'a LineTable>,
    /// The implicit filename for [`LineFile::Source`] entries (wire index 0).
    /// Tooling uses the basenamed CInf source projection or an empty string;
    /// executable decoding uses ERTS's module name plus `.erl`.
    pub(crate) source: &'a Arc<str>,
    pub(crate) line_files: &'a [Arc<str>],
}

/// Decode the `FunT` (lambda) chunk and resolve each entry's name atom
/// and module. Layout (`beam_dict.erl` `lambdas`,
/// `beam_disasm.erl` `disasm_lambdas`):
/// `<<Count:32, [<<NameAtomIdx:32, Arity:32, Label:32, Index:32,
/// NumFree:32, OldUniq:32>>]>>` big-endian. The module is the module
/// being disassembled.
///
/// Tooling resolution mirrors `beam_disasm_lambdas`: the declared count
/// word is unread and every complete 24-byte row in the body resolves
/// in order, with the row index supplying `old_index`. Executable
/// resolution matches `beam_file.c`, which reads only the declared row
/// count, so complete rows beyond it stay unresolved. A partial
/// trailing row is a malformed table in both modes.
pub(crate) fn decode_funt(
    beam: &ParsedBeam,
    module: &Atom,
    executable: bool,
) -> Result<Vec<Lambda>, DisasmError> {
    let data = match beam.chunk(b"FunT") {
        Some(c) => c.data,
        None => return Ok(Vec::new()),
    };
    if data.len() < 4 {
        return Err(DisasmError::MalformedFunT {
            what: "chunk shorter than the 4-byte count word",
        });
    }
    let body = &data[4..];
    // Each entry is six 32-bit words = 24 bytes.
    const ENTRY: usize = 24;
    if !body.len().is_multiple_of(ENTRY) {
        return Err(DisasmError::MalformedFunT {
            what: "body length is not a multiple of the 24-byte entry stride",
        });
    }
    let complete_rows = body.len() / ENTRY;
    let rows = if executable {
        // The executable structural gate has already bounded the
        // declared count by the complete-row total; resolve exactly the
        // declared rows and leave unread rows behind.
        let declared = be_u32(data, 0) as usize;
        declared.min(complete_rows)
    } else {
        complete_rows
    };
    let atoms = beam.atoms();
    let mut out = Vec::with_capacity(rows);
    for (i, row) in body.as_chunks::<ENTRY>().0.iter().take(rows).enumerate() {
        let old_index = u32::try_from(i).expect("FunT row count originates as u32");
        let name_idx = be_u32(row, 0);
        let arity = be_u32(row, 4);
        let label = be_u32(row, 8);
        let index = be_u32(row, 12);
        let num_free = be_u32(row, 16);
        let old_uniq = be_u32(row, 20);
        // disasm_lambdas does `lookup(F, Atoms)`: 1-based atom index.
        let function = atom_at(atoms, name_idx)?;
        out.push(Lambda {
            module: module.clone(),
            function,
            arity,
            label,
            index,
            old_index,
            num_free,
            old_uniq,
        });
    }
    Ok(out)
}

/// Resolve one function chunk's instructions.
pub(crate) fn resolve_function(
    chunk: FunctionChunk,
    table: &FunctionTable,
) -> Result<Function, DisasmError> {
    let instructions = chunk
        .instructions
        .into_iter()
        .map(|instr| resolve_instruction(instr, table))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Function {
        name: chunk.name,
        arity: chunk.arity,
        entry: chunk.entry,
        instructions,
    })
}

fn resolve_instruction(
    instr: RawInstruction,
    table: &FunctionTable,
) -> Result<Instruction, DisasmError> {
    let RawInstruction { op, mut args } = instr;
    let mut location = None;

    // Positional upgrades keyed on the opcode name. Operand positions
    // verified against beam_disasm.erl resolve_inst (line numbers are
    // for the pinned OTP source).
    match op.name {
        // call_ext/2: [N, MFAix]. resolve_inst line 880.
        // call_ext_last/3: [N, MFAix, X]. line 882.
        // call_ext_only/2: [N, MFAix]. line 1029.
        "call_ext" | "call_ext_last" | "call_ext_only" => {
            upgrade_import(&mut args, 1, table)?;
        }
        // bif0/2: [Bif, Reg]. resolve_inst line 884.
        "bif0" => upgrade_import(&mut args, 0, table)?,
        // bif1/4: [F, Bif, A1, Reg]. line 888.
        // bif2/5: [F, Bif, A1, A2, Reg]. line 892.
        // bif3/6: [F, Bif, A1, A2, A3, Reg]. line 896.
        "bif1" | "bif2" | "bif3" => upgrade_import(&mut args, 1, table)?,
        // gc_bif1/5: [F, Live, Bif, A1, Reg]. line 1157.
        // gc_bif2/6: [F, Live, Bif, A1, A2, Reg]. line 1161.
        // gc_bif3/7: [F, Live, Bif, A1, A2, A3, Reg]. line 1169.
        "gc_bif1" | "gc_bif2" | "gc_bif3" => upgrade_import(&mut args, 2, table)?,
        // bs_put_string/2: [Len, Off]. resolve_inst line 1043.
        // Len is a byte count; slice StrT[Off..Off+Len].
        "bs_put_string" => {
            upgrade_string(&mut args, 0, 1, StringLen::Bytes, table)?;
        }
        // bs_match_string/4: [F, Ms, Bits, Off]. resolve_inst line 1189.
        // Bits is a *bit* count; Len = (Bits + 7) div 8.
        "bs_match_string" => {
            upgrade_string(&mut args, 2, 3, StringLen::Bits, table)?;
        }
        // bs_create_bin/6: [Fail, Alloc, Live, Unit, Dst, OpList]. The
        // OpList (operand 5, a z=1 list) is a flat sequence of 6-operand
        // segment groups [Type, Seg, Unit, Flags, Val, Size]
        // (resolve_bs_create_bin_list, beam_disasm.erl ~1444). For a
        // {atom,string} segment, Val is a StrT byte offset and Size the
        // byte length; resolve it to the bytes (matching {string,Bin}).
        "bs_create_bin" => upgrade_bs_create_bin(&mut args, table)?,
        // make_fun2/1: [OldIndex]. resolve_inst line 833.
        // make_fun3/3: [Fun, Dst, EnvList]. line 838 (Fun is the index).
        "make_fun2" | "make_fun3" => upgrade_lambda(&mut args, 0, table)?,
        // call_fun2/3: [Tag, Arity, Func]. resolve_inst line 846. The
        // Tag is a lambda index when it is a `u` operand; otherwise it
        // is a register and is left alone. An over-wide `u` is still an
        // integer-form tag, but cannot name a FunT entry.
        "call_fun2" => upgrade_lambda(&mut args, 0, table)?,
        // line/1: [Index]. resolve_inst line 826. Index 0 means no
        // location; otherwise array index Index-1.
        "line" => {
            if let Some(Operand::U(index)) = args.first() {
                location = resolve_location(*index, table.lines, table.source, table.line_files);
            }
        }
        _ => {}
    }

    Ok(Instruction {
        op: *op,
        args,
        location,
    })
}

/// Whether the string length operand is a byte count or a bit count.
enum StringLen {
    Bytes,
    Bits,
}

fn upgrade_import(
    args: &mut [Operand],
    pos: usize,
    table: &FunctionTable,
) -> Result<(), DisasmError> {
    let index = match args.get(pos) {
        Some(Operand::U(i)) => *i,
        // Already upgraded or not a `u` here: leave it. A malformed
        // shape surfaces downstream; we do not fabricate.
        _ => return Ok(()),
    };
    let entry = usize::try_from(index)
        .ok()
        .and_then(|i| table.imports.get(i))
        .ok_or(DisasmError::ImportIndexOutOfRange { index })?;
    args[pos] = Operand::ExtFunc {
        module: entry.module.clone(),
        function: entry.name.clone(),
        arity: entry.arity,
    };
    Ok(())
}

fn upgrade_string(
    args: &mut [Operand],
    len_pos: usize,
    off_pos: usize,
    len_kind: StringLen,
    table: &FunctionTable,
) -> Result<(), DisasmError> {
    let raw_len = match args.get(len_pos) {
        Some(Operand::U(v)) => *v,
        _ => return Ok(()),
    };
    let offset = match args.get(off_pos) {
        Some(Operand::U(v)) => *v,
        _ => return Ok(()),
    };
    let byte_len = match len_kind {
        StringLen::Bytes => raw_len,
        // (Bits + 7) div 8.
        StringLen::Bits => raw_len.div_ceil(8),
    };
    let bytes = slice_strt(table.strt, offset, byte_len)?;
    // beam_disasm puts the resolved string in place of the length
    // operand and drops the offset; we keep the faithful wire-order
    // list and only upgrade the offset operand to the resolved bytes,
    // leaving the length operand as-is (it remains meaningful: byte
    // count for bs_put_string, bit count for bs_match_string).
    args[off_pos] = Operand::String(bytes);
    Ok(())
}

/// Resolve `{atom,string}` segments in a `bs_create_bin` op-list.
/// Operand 5 is the op-list (a `z=1` list); its elements are a flat
/// sequence of 6-operand segment groups `[Type, Seg, Unit, Flags, Val,
/// Size]`. Where `Type` is the atom `string`, `Val` is a StrT byte
/// offset and `Size` the byte length; replace `Val` with the resolved
/// bytes so the segment reads `[string, Seg, Unit, Flags, <bytes>,
/// Size]`, the same shape `beam_disasm` produces via `{string,Bin}`.
/// Non-string segments and any malformed group shape are left untouched
/// (no fabrication); a real divergence then surfaces in the oracle.
fn upgrade_bs_create_bin(args: &mut [Operand], table: &FunctionTable) -> Result<(), DisasmError> {
    let Some(Operand::List(items)) = args.get_mut(5) else {
        return Ok(());
    };
    const GROUP: usize = 6;
    let mut base = 0;
    while base + GROUP <= items.len() {
        let is_string = matches!(&items[base], Operand::Atom(Some(a)) if a.as_str() == "string");
        if is_string
            && let (Some(offset), Some(len)) =
                (operand_u64(&items[base + 4]), operand_u64(&items[base + 5]))
        {
            let bytes = slice_strt(table.strt, offset, len)?;
            items[base + 4] = Operand::String(bytes);
        }
        base += GROUP;
    }
    Ok(())
}

/// A non-negative integer carried by a `u` or `i` operand, or `None`.
fn operand_u64(op: &Operand) -> Option<u64> {
    match op {
        Operand::U(n) => Some(*n),
        Operand::Integer(n) if *n >= 0 => Some(*n as u64),
        _ => None,
    }
}

fn upgrade_lambda(
    args: &mut [Operand],
    pos: usize,
    table: &FunctionTable,
) -> Result<(), DisasmError> {
    let index = match args.get(pos) {
        Some(Operand::U(i)) => *i,
        Some(Operand::UOverflow(index)) => {
            return Err(DisasmError::LambdaIndexTooWide {
                magnitude_bytes: index.digits.len(),
            });
        }
        _ => return Ok(()),
    };
    let lambda = usize::try_from(index)
        .ok()
        .and_then(|i| table.lambdas.get(i))
        .ok_or(DisasmError::LambdaIndexOutOfRange { index })?;
    args[pos] = Operand::Lambda(lambda.clone());
    Ok(())
}

/// Resolve a `line` index against the `Line` table. Index 0 is the
/// "no location" sentinel; otherwise `entries[index - 1]` gives the
/// entry (mirroring `array:get(Index-1, Array)`). The entry's file is
/// either the implicit source ([`LineFile::Source`], the tooling CInf source
/// or executable module name plus `.erl`) or a [`LineFile::Named`] index into
/// the `Line` chunk's own `files`. If the source name is unavailable
/// for a `Source` entry, the line number is still returned with an
/// empty file string rather than dropping the location.
fn resolve_location(
    index: u64,
    lines: Option<&LineTable>,
    source: &Arc<str>,
    line_files: &[Arc<str>],
) -> Option<SourceLocation> {
    if index == 0 {
        return None;
    }
    let table = lines?;
    let row = usize::try_from(index - 1).ok()?;
    let entry = table.entries.get(row)?;
    let file = match &entry.file {
        LineFile::Source => Arc::clone(source),
        LineFile::Named(i) => Arc::clone(line_files.get(*i as usize)?),
    };
    Some(SourceLocation {
        file,
        line: entry.line,
    })
}

fn slice_strt(strt: &[u8], offset: u64, len: u64) -> Result<Vec<u8>, DisasmError> {
    if len == 0 {
        return Ok(Vec::new());
    }
    let start = usize::try_from(offset).ok();
    let end = start.and_then(|s| s.checked_add(usize::try_from(len).ok()?));
    match (start, end) {
        (Some(s), Some(e)) if e <= strt.len() => Ok(strt[s..e].to_vec()),
        _ => Err(DisasmError::StringRangeOutOfRange {
            offset,
            len,
            available: strt.len(),
        }),
    }
}

/// 1-based atom lookup mirroring `lookup(I, Atoms)`.
fn atom_at(atoms: &[Atom], index: u32) -> Result<Atom, DisasmError> {
    if index == 0 {
        return Err(DisasmError::AtomIndexOutOfRange {
            index: u64::from(index),
        });
    }
    atoms
        .get((index - 1) as usize)
        .cloned()
        .ok_or(DisasmError::AtomIndexOutOfRange {
            index: u64::from(index),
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
