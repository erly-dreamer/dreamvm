//! ERTS beamfile_read structure, independent of Code instruction admission.

use crate::ParsedBeam;
use erly_etf::Term;

use super::error::DisasmError;
use super::operand::{Cursor, DebugOperand};
use super::types::{self, TypeTable};

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes(bytes[offset..offset + 4].try_into().expect("checked word"))
}

pub(crate) fn executable_code_header(code: &[u8]) -> Result<(usize, u32), DisasmError> {
    if code.len() < 20 {
        return Err(DisasmError::CodeHeaderTruncated { len: code.len() });
    }
    let declared = word(code, 0);
    let end = usize::try_from(declared)
        .ok()
        .and_then(|size| size.checked_add(4));
    let Some(end) =
        end.filter(|end| declared >= 16 && declared <= i32::MAX as u32 && *end <= code.len())
    else {
        return Err(DisasmError::InvalidCodeHeaderSize {
            declared,
            available: code.len(),
        });
    };
    let version = word(code, 4);
    if version != 0 {
        return Err(DisasmError::UnsupportedInstructionSet { found: version });
    }
    Ok((end, word(code, 12)))
}

/// Validate executable structural tables without walking Code instructions.
///
/// The input must come from [`ParsedBeam::parse_executable`]. `literals` must
/// be decoded from that same selected index. Code's declared header, FunT,
/// supported Type versions and versioned DbgB records are checked, while raw
/// compile metadata and Code instructions remain for later loading phases.
/// Tooling disassembly does not use this entry point.
///
/// # Errors
///
/// Returns [`DisasmError`] for malformed headers, tables or debug operands.
pub fn validate_executable_structure(
    beam: &ParsedBeam,
    literals: &[Term],
) -> Result<(), DisasmError> {
    let code = beam
        .chunk(b"Code")
        .ok_or(DisasmError::CodeHeaderTruncated { len: 0 })?
        .data;
    let (_, labels) = executable_code_header(code)?;
    if let Some(chunk) = beam.chunk(b"FunT").filter(|chunk| !chunk.data.is_empty()) {
        validate_lambdas(chunk.data, beam.atoms().len(), labels)?;
    }
    let type_data = beam
        .chunk(b"Type")
        .filter(|chunk| !chunk.data.is_empty())
        .map(|chunk| chunk.data);
    let types = types::validate_executable_type_table(type_data)?;
    if let Some(chunk) = beam.chunk(b"DbgB").filter(|chunk| !chunk.data.is_empty()) {
        validate_debug(beam, literals, labels, types, chunk.data)?;
    }
    Ok(())
}

fn validate_lambdas(bytes: &[u8], atoms: usize, labels: u32) -> Result<(), DisasmError> {
    let bad = || DisasmError::MalformedFunT {
        what: "invalid executable lambda table",
    };
    if bytes.len() < 4 {
        return Err(bad());
    }
    let count = word(bytes, 0);
    let body = &bytes[4..];
    // The parser walks declared rows; the checksum consumes all complete rows.
    // ERTS accepts complete unused rows but refuses a partial trailing row.
    if count > i32::MAX as u32 || count as usize > body.len() / 24 || !body.len().is_multiple_of(24)
    {
        return Err(bad());
    }
    for row in body.as_chunks::<24>().0.iter().take(count as usize) {
        let name = word(row, 0);
        let label = word(row, 8);
        if name as usize > atoms || label == 0 || label >= labels {
            return Err(bad());
        }
    }
    Ok(())
}

fn debug_error(what: &'static str, offset: usize) -> DisasmError {
    DisasmError::MalformedDebugChunk { what, offset }
}

fn validate_debug(
    beam: &ParsedBeam,
    literals: &[Term],
    labels: u32,
    types: Option<u32>,
    bytes: &[u8],
) -> Result<(), DisasmError> {
    if bytes.len() < 4 {
        return Err(debug_error("missing version", 0));
    }
    if word(bytes, 0) != 1 {
        return Ok(());
    }
    if bytes.len() < 12 {
        return Err(debug_error("missing record counts", 4));
    }
    let mut frames = word(bytes, 4);
    let mut terms = word(bytes, 8);
    if frames > i32::MAX as u32 || terms > i32::MAX as u32 {
        return Err(debug_error("negative record count", 4));
    }
    let mut cursor = Cursor::new(bytes, beam.atoms(), literals, TypeTable::Any);
    cursor.take(12)?;
    let mut last = i32::MAX as u64;
    while frames > 0 || terms > 0 {
        let (opcode, at) = cursor.read_opcode()?;
        if opcode != 4 {
            return Err(debug_error("record is not call/2", at));
        }
        let DebugOperand::U(kind) = cursor.decode_debug_operand(labels, types)? else {
            return Err(debug_error("invalid record kind", at));
        };
        if kind > i32::MAX as u64 {
            return Err(debug_error("record kind exceeds signed word", at));
        }
        let value = cursor.decode_debug_operand(labels, types)?;
        if kind == 0 {
            // A list extension is first decoded by the ordinary instruction
            // reader. Its count becomes the frame-size operand; any expanded
            // operands are structurally checked but have no frame role.
            let value = if let DebugOperand::List(count) = value {
                let mut remaining = count;
                while remaining > 0 {
                    read_debug_argument(&mut cursor, &mut remaining, labels, types, at)?;
                }
                DebugOperand::U(count)
            } else {
                value
            };
            if frames == 0 {
                return Err(debug_error("excess frame record", at));
            }
            match value {
                DebugOperand::U(size) if size <= i32::MAX as u64 => {}
                DebugOperand::Atom(None) => {}
                DebugOperand::Atom(Some(atom)) if atom.as_str() == "entry" => {}
                _ => return Err(debug_error("invalid frame size", at)),
            }
            frames -= 1;
            last = 0;
            continue;
        }
        if kind < last {
            return Err(debug_error("record kinds out of order", at));
        }
        last = kind;
        let (count, expanded) = match value {
            DebugOperand::List(count) => (count, true),
            DebugOperand::U(count) => (count, false),
            _ => return Err(debug_error("invalid record argument count", at)),
        };
        if count > u64::from(terms) {
            return Err(debug_error("record exceeds term count", at));
        }
        // A plain count has no encoded trailing operands in a call/2. It is
        // useful only for zero terms; nonempty records use the list extension.
        if count > 0 && !expanded {
            return Err(debug_error("missing record operands", at));
        }
        terms -= count as u32;
        if kind == 1 && count % 2 != 0 {
            return Err(debug_error("unpaired variable mapping", at));
        }
        let mut expected = 0_u64;
        let mut remaining = count;
        let mut index = 0;
        while remaining > 0 {
            let operand = read_debug_argument(&mut cursor, &mut remaining, labels, types, at)?;
            if index < count {
                match kind {
                    1 => validate_variable(operand, index % 2 == 0, at)?,
                    2 => match operand {
                        DebugOperand::U(arity) if expected == 0 && arity <= 511 => {
                            expected = if arity > 255 { 1 } else { 2 };
                        }
                        DebugOperand::Atom(Some(_)) if expected > 0 => expected -= 1,
                        DebugOperand::Literal { binary: true } => {
                            expected = expected.saturating_sub(1)
                        }
                        _ => return Err(debug_error("invalid call record", at)),
                    },
                    _ => {}
                }
            }
            index += 1;
        }
        if kind == 2 && expected != 0 {
            return Err(debug_error("incomplete call record", at));
        }
    }
    // Like ERTS, consumed declared records do not require chunk exhaustion.
    Ok(())
}

// Mirror the instruction reader's final-argument extension without building
// its argument array. The caller consumes each original compact operand once.
fn read_debug_argument<'a>(
    cursor: &mut Cursor<'a>,
    remaining: &mut u64,
    labels: u32,
    types: Option<u32>,
    at: usize,
) -> Result<DebugOperand<'a>, DisasmError> {
    let operand = cursor.decode_debug_operand(labels, types)?;
    *remaining -= 1;
    if let DebugOperand::List(extra) = operand {
        if *remaining != 0 {
            return Err(debug_error("nonfinal operand list", at));
        }
        *remaining = extra;
        Ok(DebugOperand::U(extra))
    } else {
        Ok(operand)
    }
}

fn validate_variable(operand: DebugOperand<'_>, name: bool, at: usize) -> Result<(), DisasmError> {
    let valid = if name {
        matches!(
            operand,
            DebugOperand::Integer | DebugOperand::Literal { binary: true }
        )
    } else {
        matches!(
            operand,
            DebugOperand::Integer
                | DebugOperand::Atom(_)
                | DebugOperand::Register
                | DebugOperand::Literal { .. }
        )
    };
    if valid {
        Ok(())
    } else {
        Err(debug_error("invalid variable mapping", at))
    }
}
