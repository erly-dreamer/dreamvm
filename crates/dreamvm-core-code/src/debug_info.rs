//! Debug information decoding for the `"DbgB"` chunk.
//!
//! # What this is
//!
//! A module compiled with `erlc +beam_debug_info` carries a `"DbgB"` chunk
//! containing compiler-generated debug information (frame sizes, local
//! variable allocations, and call sites). The chunk header contains three
//! big-endian `u32` words:
//!
//! - `version`: format version (currently 1). Other versions are ignored.
//! - `count`: number of debug items (each delimited by a frame-size entry).
//! - `total_num_terms`: total number of operand terms across all items.
//!
//! This is followed by a sequence of BEAM compact-encoded `call/2` instructions
//! (opcode 4):
//!
//! - `entry_type == 0`: frame size (`none`, `entry`, or non-negative integer).
//! - `entry_type == 1`: variable mappings (`[{Name, Value}]`).
//! - `entry_type == 2`: call sites (`[MFA | {Fun, Arity} | Binary]`).
//! - `entry_type > 2`: unknown entry type (skipped).

use erly_etf::Term;
use erly_symbols::Atom;

const DEBUG_CHUNK_VERSION: u32 = 1;
const DEBUG_INSTRUCTION_OPCODE: u8 = 4;

/// Decoded debug information from the `"DbgB"` chunk.
#[derive(Debug, Clone, PartialEq)]
pub struct RawDebugInfo {
    /// Decoded items in definition order (each corresponds to one frame-size record).
    pub items: Vec<RawDebugItem>,
}

/// One decoded item in `"DbgB"`.
#[derive(Debug, Clone, PartialEq)]
pub struct RawDebugItem {
    /// Frame size for this item.
    pub frame_size: RawFrameSize,
    /// Local variable mappings active at this item.
    pub vars: Vec<RawVarMapping>,
    /// Call sites recorded for this item.
    pub calls: Vec<RawCall>,
}

/// Frame size recorded in a `"DbgB"` item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawFrameSize {
    /// Atom `none` (no frame).
    None,
    /// Atom `entry` (function entry frame).
    Entry,
    /// Explicit frame size in words.
    Size(u32),
}

/// One variable mapping entry.
#[derive(Debug, Clone, PartialEq)]
pub struct RawVarMapping {
    /// The variable name: small integer or binary literal.
    pub name: RawVarName,
    /// Location or value of the variable.
    pub value: RawVarValue,
}

/// Variable name in debug info.
#[derive(Debug, Clone, PartialEq)]
pub enum RawVarName {
    /// Small integer variable identifier.
    Integer(i64),
    /// Binary literal variable identifier.
    Binary(Term),
}

/// Location or immediate value of a variable.
#[derive(Debug, Clone, PartialEq)]
pub enum RawVarValue {
    /// X register index.
    X(u32),
    /// Y register index.
    Y(u32),
    /// Constant value (integer, atom, nil, or literal).
    Value(Term),
}

/// A recorded call site.
#[derive(Debug, Clone, PartialEq)]
pub enum RawCall {
    /// Local call `{Fun, Arity}`.
    Local {
        /// Function name or binary literal.
        fun: RawAtomOrBinary,
        /// Function arity.
        arity: u32,
    },
    /// Remote call `{Mod, Fun, Arity}`.
    Remote {
        /// Target module name or binary literal.
        module: RawAtomOrBinary,
        /// Target function name or binary literal.
        fun: RawAtomOrBinary,
        /// Function arity.
        arity: u32,
    },
    /// Dynamic call to a variable / literal binary.
    Variable(Term),
}

/// An atom or binary literal argument in a call target.
#[derive(Debug, Clone, PartialEq)]
pub enum RawAtomOrBinary {
    /// Atom operand.
    Atom(Atom),
    /// Binary literal operand.
    Binary(Term),
}

/// A malformed `"DbgB"` chunk.
#[derive(Debug, thiserror::Error)]
pub enum DebugInfoChunkError {
    /// The chunk ended before a complete structure could be read.
    #[error("truncated DbgB chunk at offset {0}")]
    Truncated(usize),
    /// An integer does not fit the range required by the format.
    #[error("DbgB chunk integer is out of range at offset {0}")]
    IntegerOutOfRange(usize),
    /// An atom operand referenced an index outside the atom table.
    #[error("DbgB chunk atom index {0} out of range")]
    AtomOutOfRange(u64),
    /// A literal operand referenced an index outside the literal table.
    #[error("DbgB chunk literal index {0} out of range")]
    LiteralOutOfRange(u64),
    /// An operand carried an unexpected tag byte.
    #[error("DbgB chunk: unexpected operand tag {tag} at offset {offset}")]
    UnexpectedTag {
        /// The raw tag value encountered.
        tag: u8,
        /// Byte offset in the chunk.
        offset: usize,
    },
    /// An instruction did not start with opcode 4 (`call/2`).
    #[error("DbgB chunk: expected opcode 4, found {opcode} at offset {offset}")]
    UnexpectedOpcode {
        /// The raw opcode value encountered.
        opcode: u8,
        /// Byte offset in the chunk.
        offset: usize,
    },
    /// Malformed debug item structure.
    #[error("DbgB chunk: malformed debug item at offset {0}")]
    Malformed(usize),
}

/// Decode the `"DbgB"` chunk into [`RawDebugInfo`].
///
/// Returns `Ok(None)` if the chunk version is not 1 (ignored per OTP convention).
pub fn decode_dbgb_chunk(
    bytes: &[u8],
    atoms: &[Atom],
    literals: &[Term],
) -> Result<Option<RawDebugInfo>, DebugInfoChunkError> {
    if bytes.len() < 4 {
        return Err(DebugInfoChunkError::Truncated(bytes.len()));
    }
    let version = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    if version != DEBUG_CHUNK_VERSION {
        return Ok(None);
    }
    if bytes.len() < 12 {
        return Err(DebugInfoChunkError::Truncated(bytes.len()));
    }
    let count = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let total_num_terms = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if count > i32::MAX as u32 || total_num_terms > i32::MAX as u32 {
        return Err(DebugInfoChunkError::IntegerOutOfRange(4));
    }

    let mut cursor = Cursor {
        bytes: &bytes[12..],
        pos: 0,
        atoms,
        literals,
    };

    let mut items = Vec::with_capacity(count as usize);
    let mut remaining_items = count as usize;
    let mut remaining_terms = total_num_terms as usize;
    let mut last_entry = usize::MAX;

    while remaining_items > 0 || remaining_terms > 0 {
        if cursor.remaining() == 0 {
            return Err(DebugInfoChunkError::Truncated(cursor.pos + 12));
        }
        let opcode_offset = cursor.pos;
        let opcode = cursor.next_byte()?;
        if opcode != DEBUG_INSTRUCTION_OPCODE {
            return Err(DebugInfoChunkError::UnexpectedOpcode {
                opcode,
                offset: opcode_offset + 12,
            });
        }

        let entry_type_u = cursor.decode_nested_u()?;
        if entry_type_u > i32::MAX as u64 {
            return Err(DebugInfoChunkError::IntegerOutOfRange(cursor.pos + 12));
        }
        let entry_type = entry_type_u as usize;

        if entry_type == 0 {
            // Frame size delimits items.
            if remaining_items == 0 {
                return Err(DebugInfoChunkError::Malformed(cursor.pos + 12));
            }
            remaining_items -= 1;
            last_entry = 0;

            let frame_size = cursor.decode_frame_size()?;
            items.push(RawDebugItem {
                frame_size,
                vars: Vec::new(),
                calls: Vec::new(),
            });
        } else {
            if items.is_empty() || entry_type < last_entry {
                return Err(DebugInfoChunkError::Malformed(cursor.pos + 12));
            }
            last_entry = entry_type;

            let extra_args_u = cursor.decode_list_or_u_count()?;
            if extra_args_u > remaining_terms as u64 {
                return Err(DebugInfoChunkError::Malformed(cursor.pos + 12));
            }
            let extra_args = extra_args_u as usize;
            remaining_terms -= extra_args;

            let current_item = items.last_mut().expect("items is non-empty");

            match entry_type {
                1 => {
                    // Variable mappings: must be even count of arguments.
                    if !extra_args.is_multiple_of(2) {
                        return Err(DebugInfoChunkError::Malformed(cursor.pos + 12));
                    }
                    let num_vars = extra_args / 2;
                    current_item.vars.reserve(num_vars);
                    for _ in 0..num_vars {
                        let name = cursor.decode_var_name()?;
                        let value = cursor.decode_var_value()?;
                        current_item.vars.push(RawVarMapping { name, value });
                    }
                }
                2 => {
                    // Call sites.
                    let mut consumed = 0;
                    while consumed < extra_args {
                        let (call, num_consumed) =
                            cursor.decode_call_entry(extra_args - consumed)?;
                        consumed += num_consumed;
                        current_item.calls.push(call);
                    }
                }
                _ => {
                    // Unknown entry type: skip operands.
                    for _ in 0..extra_args {
                        cursor.skip_operand()?;
                    }
                }
            }
        }
    }

    if items.is_empty() {
        return Ok(None);
    }

    Ok(Some(RawDebugInfo { items }))
}

enum Magnitude<'a> {
    Word(u64),
    Bytes(&'a [u8]),
}

fn unsigned_word(bytes: &[u8]) -> Option<u64> {
    if bytes.len() > std::mem::size_of::<u64>() {
        return None;
    }
    let value = bytes
        .iter()
        .fold(0u64, |value, &byte| (value << 8) | u64::from(byte));
    (value <= i64::MAX as u64).then_some(value)
}

fn signed_word(negative: bool, magnitude: u64) -> Option<i64> {
    if negative {
        (magnitude <= i64::MIN.unsigned_abs()).then(|| (magnitude as i64).wrapping_neg())
    } else {
        (magnitude <= i64::MAX as u64).then_some(magnitude as i64)
    }
}

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
    atoms: &'a [Atom],
    literals: &'a [Term],
}

impl<'a> Cursor<'a> {
    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn next_byte(&mut self) -> Result<u8, DebugInfoChunkError> {
        let b = *self
            .bytes
            .get(self.pos)
            .ok_or(DebugInfoChunkError::Truncated(self.pos + 12))?;
        self.pos += 1;
        Ok(b)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], DebugInfoChunkError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or(DebugInfoChunkError::Truncated(self.pos + 12))?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or(DebugInfoChunkError::Truncated(self.pos + 12))?;
        self.pos = end;
        Ok(slice)
    }

    fn read_magnitude(&mut self, b: u8) -> Result<Magnitude<'a>, DebugInfoChunkError> {
        let operand_offset = self.pos.saturating_sub(1);
        if b & 0x08 == 0 {
            return Ok(Magnitude::Word((b >> 4) as u64));
        }
        if b & 0x10 == 0 {
            let next = self.next_byte()?;
            return Ok(Magnitude::Word((((b & 0xE0) as u64) << 3) | next as u64));
        }
        let n = (b >> 5) as usize;
        let len = if n < 7 {
            n + 2
        } else {
            let nested = self.decode_nested_u()?;
            usize::try_from(nested)
                .map_err(|_| DebugInfoChunkError::IntegerOutOfRange(operand_offset + 12))?
                .checked_add(9)
                .ok_or(DebugInfoChunkError::IntegerOutOfRange(operand_offset + 12))?
        };
        Ok(Magnitude::Bytes(self.take(len)?))
    }

    fn decode_nested_u(&mut self) -> Result<u64, DebugInfoChunkError> {
        let start = self.pos;
        let b = self.next_byte()?;
        if b & 0b111 != 0 {
            return Err(DebugInfoChunkError::UnexpectedTag {
                tag: b & 0b111,
                offset: start + 12,
            });
        }
        self.decode_u_magnitude(b)
    }

    fn decode_u_magnitude(&mut self, b: u8) -> Result<u64, DebugInfoChunkError> {
        let operand_offset = self.pos.saturating_sub(1);
        match self.read_magnitude(b)? {
            Magnitude::Word(val) => Ok(val),
            Magnitude::Bytes(bytes) => unsigned_word(bytes)
                .ok_or(DebugInfoChunkError::IntegerOutOfRange(operand_offset + 12)),
        }
    }

    fn decode_signed_int(&mut self, b: u8) -> Result<i64, DebugInfoChunkError> {
        let operand_offset = self.pos.saturating_sub(1);
        match self.read_magnitude(b)? {
            Magnitude::Word(val) => Ok(val as i64),
            Magnitude::Bytes(bytes) => {
                let negative = (bytes[0] & 0x80) != 0;
                let val = unsigned_word(bytes)
                    .ok_or(DebugInfoChunkError::IntegerOutOfRange(operand_offset + 12))?;
                signed_word(negative, val)
                    .ok_or(DebugInfoChunkError::IntegerOutOfRange(operand_offset + 12))
            }
        }
    }

    fn decode_frame_size(&mut self) -> Result<RawFrameSize, DebugInfoChunkError> {
        let start = self.pos;
        let b = self.next_byte()?;
        let tag = b & 0b111;
        match tag {
            0 => {
                // TAG_u: size
                let size = self.decode_u_magnitude(b)?;
                if size > i32::MAX as u64 {
                    return Err(DebugInfoChunkError::Malformed(start + 12));
                }
                Ok(RawFrameSize::Size(size as u32))
            }
            2 => {
                // TAG_a: atom. Index 0 is nil (am_none); index with "entry" is am_entry.
                let index = self.decode_u_magnitude(b)?;
                if index == 0 {
                    Ok(RawFrameSize::None)
                } else {
                    let atom = self
                        .atoms
                        .get(
                            usize::try_from(index - 1)
                                .map_err(|_| DebugInfoChunkError::AtomOutOfRange(index))?,
                        )
                        .ok_or(DebugInfoChunkError::AtomOutOfRange(index))?;
                    if atom.as_str() == "entry" {
                        Ok(RawFrameSize::Entry)
                    } else {
                        Err(DebugInfoChunkError::Malformed(start + 12))
                    }
                }
            }
            _ => Err(DebugInfoChunkError::UnexpectedTag {
                tag,
                offset: start + 12,
            }),
        }
    }

    fn decode_list_or_u_count(&mut self) -> Result<u64, DebugInfoChunkError> {
        let start = self.pos;
        let b = self.next_byte()?;
        let tag = b & 0b111;
        match tag {
            0 => self.decode_u_magnitude(b),
            7 => {
                let sub = b >> 4;
                if sub == 1 {
                    // z=1: list of operands, followed by nested u count
                    self.decode_nested_u()
                } else {
                    Err(DebugInfoChunkError::UnexpectedTag {
                        tag,
                        offset: start + 12,
                    })
                }
            }
            _ => Err(DebugInfoChunkError::UnexpectedTag {
                tag,
                offset: start + 12,
            }),
        }
    }

    fn decode_var_name(&mut self) -> Result<RawVarName, DebugInfoChunkError> {
        let start = self.pos;
        let b = self.next_byte()?;
        let tag = b & 0b111;
        match tag {
            1 => {
                let val = self.decode_signed_int(b)?;
                Ok(RawVarName::Integer(val))
            }
            7 if (b >> 4) == 4 => {
                let lit_idx = self.decode_nested_u()?;
                let term = self
                    .literals
                    .get(
                        usize::try_from(lit_idx)
                            .map_err(|_| DebugInfoChunkError::LiteralOutOfRange(lit_idx))?,
                    )
                    .cloned()
                    .ok_or(DebugInfoChunkError::LiteralOutOfRange(lit_idx))?;
                if !matches!(term, Term::Binary(_)) {
                    return Err(DebugInfoChunkError::Malformed(start + 12));
                }
                Ok(RawVarName::Binary(term))
            }
            _ => Err(DebugInfoChunkError::UnexpectedTag {
                tag,
                offset: start + 12,
            }),
        }
    }

    fn decode_var_value(&mut self) -> Result<RawVarValue, DebugInfoChunkError> {
        let start = self.pos;
        let b = self.next_byte()?;
        let tag = b & 0b111;
        match tag {
            1 => {
                let val = self.decode_signed_int(b)?;
                let term = match i32::try_from(val) {
                    Ok(v) => Term::Integer(v),
                    Err(_) => {
                        let sign = if val < 0 {
                            erly_etf::Sign::Negative
                        } else {
                            erly_etf::Sign::Positive
                        };
                        let mut mag = val.unsigned_abs();
                        let mut digits = Vec::new();
                        while mag > 0 {
                            digits.push((mag & 0xff) as u8);
                            mag >>= 8;
                        }
                        Term::BigInt(erly_etf::BigInt { sign, digits })
                    }
                };
                Ok(RawVarValue::Value(term))
            }
            2 => {
                let index = self.decode_u_magnitude(b)?;
                if index == 0 {
                    Ok(RawVarValue::Value(Term::Nil))
                } else {
                    let atom = self
                        .atoms
                        .get(
                            usize::try_from(index - 1)
                                .map_err(|_| DebugInfoChunkError::AtomOutOfRange(index))?,
                        )
                        .cloned()
                        .ok_or(DebugInfoChunkError::AtomOutOfRange(index))?;
                    Ok(RawVarValue::Value(Term::Atom(atom)))
                }
            }
            3 => {
                // TAG_x
                let reg = self.decode_u_magnitude(b)?;
                if reg > i32::MAX as u64 {
                    return Err(DebugInfoChunkError::Malformed(start + 12));
                }
                Ok(RawVarValue::X(reg as u32))
            }
            4 => {
                // TAG_y
                let reg = self.decode_u_magnitude(b)?;
                if reg > i32::MAX as u64 {
                    return Err(DebugInfoChunkError::Malformed(start + 12));
                }
                Ok(RawVarValue::Y(reg as u32))
            }
            7 => {
                let sub = b >> 4;
                match sub {
                    4 => {
                        let lit_idx = self.decode_nested_u()?;
                        let term = self
                            .literals
                            .get(
                                usize::try_from(lit_idx)
                                    .map_err(|_| DebugInfoChunkError::LiteralOutOfRange(lit_idx))?,
                            )
                            .cloned()
                            .ok_or(DebugInfoChunkError::LiteralOutOfRange(lit_idx))?;
                        Ok(RawVarValue::Value(term))
                    }
                    5 => {
                        // Typed register: inner is TAG_x or TAG_y, followed by TAG_u type index
                        let inner_start = self.pos;
                        let inner_b = self.next_byte()?;
                        let inner_tag = inner_b & 0b111;
                        let reg = self.decode_u_magnitude(inner_b)?;
                        if reg > i32::MAX as u64 {
                            return Err(DebugInfoChunkError::Malformed(inner_start + 12));
                        }
                        // Consume type index operand (TAG_u)
                        let _type_idx = self.decode_nested_u()?;
                        match inner_tag {
                            3 => Ok(RawVarValue::X(reg as u32)),
                            4 => Ok(RawVarValue::Y(reg as u32)),
                            _ => Err(DebugInfoChunkError::UnexpectedTag {
                                tag: inner_tag,
                                offset: inner_start + 12,
                            }),
                        }
                    }
                    _ => Err(DebugInfoChunkError::UnexpectedTag {
                        tag,
                        offset: start + 12,
                    }),
                }
            }
            _ => Err(DebugInfoChunkError::UnexpectedTag {
                tag,
                offset: start + 12,
            }),
        }
    }

    fn decode_atom_or_binary(&mut self) -> Result<RawAtomOrBinary, DebugInfoChunkError> {
        let start = self.pos;
        let b = self.next_byte()?;
        let tag = b & 0b111;
        match tag {
            2 => {
                let index = self.decode_u_magnitude(b)?;
                if index == 0 {
                    return Err(DebugInfoChunkError::Malformed(start + 12));
                }
                let atom = self
                    .atoms
                    .get(
                        usize::try_from(index - 1)
                            .map_err(|_| DebugInfoChunkError::AtomOutOfRange(index))?,
                    )
                    .cloned()
                    .ok_or(DebugInfoChunkError::AtomOutOfRange(index))?;
                Ok(RawAtomOrBinary::Atom(atom))
            }
            7 if (b >> 4) == 4 => {
                let lit_idx = self.decode_nested_u()?;
                let term = self
                    .literals
                    .get(
                        usize::try_from(lit_idx)
                            .map_err(|_| DebugInfoChunkError::LiteralOutOfRange(lit_idx))?,
                    )
                    .cloned()
                    .ok_or(DebugInfoChunkError::LiteralOutOfRange(lit_idx))?;
                if !matches!(term, Term::Binary(_)) {
                    return Err(DebugInfoChunkError::Malformed(start + 12));
                }
                Ok(RawAtomOrBinary::Binary(term))
            }
            _ => Err(DebugInfoChunkError::UnexpectedTag {
                tag,
                offset: start + 12,
            }),
        }
    }

    fn decode_call_entry(
        &mut self,
        remaining: usize,
    ) -> Result<(RawCall, usize), DebugInfoChunkError> {
        let start = self.pos;
        let b = self.next_byte()?;
        let tag = b & 0b111;
        match tag {
            0 => {
                let arity_raw = self.decode_u_magnitude(b)?;
                if arity_raw > 511 {
                    return Err(DebugInfoChunkError::Malformed(start + 12));
                }
                let arity_val = arity_raw as u32;
                if arity_val > 255 {
                    if remaining < 2 {
                        return Err(DebugInfoChunkError::Malformed(start + 12));
                    }
                    let arity = arity_val - 256;
                    let fun = self.decode_atom_or_binary()?;
                    Ok((RawCall::Local { fun, arity }, 2))
                } else {
                    if remaining < 3 {
                        return Err(DebugInfoChunkError::Malformed(start + 12));
                    }
                    let arity = arity_val;
                    let module = self.decode_atom_or_binary()?;
                    let fun = self.decode_atom_or_binary()?;
                    Ok((RawCall::Remote { module, fun, arity }, 3))
                }
            }
            7 if (b >> 4) == 4 => {
                let lit_idx = self.decode_nested_u()?;
                let term = self
                    .literals
                    .get(
                        usize::try_from(lit_idx)
                            .map_err(|_| DebugInfoChunkError::LiteralOutOfRange(lit_idx))?,
                    )
                    .cloned()
                    .ok_or(DebugInfoChunkError::LiteralOutOfRange(lit_idx))?;
                if !matches!(term, Term::Binary(_)) {
                    return Err(DebugInfoChunkError::Malformed(start + 12));
                }
                Ok((RawCall::Variable(term), 1))
            }
            _ => Err(DebugInfoChunkError::UnexpectedTag {
                tag,
                offset: start + 12,
            }),
        }
    }

    fn skip_operand(&mut self) -> Result<(), DebugInfoChunkError> {
        let b = self.next_byte()?;
        let tag = b & 0b111;
        match tag {
            0..=6 => {
                let _ = self.read_magnitude(b)?;
                Ok(())
            }
            7 => {
                let sub = b >> 4;
                match sub {
                    1 => {
                        let count = self.decode_nested_u()?;
                        for _ in 0..count {
                            self.skip_operand()?;
                        }
                        Ok(())
                    }
                    4 => {
                        let _ = self.decode_nested_u()?;
                        Ok(())
                    }
                    5 => {
                        self.skip_operand()?;
                        let _ = self.decode_nested_u()?;
                        Ok(())
                    }
                    _ => {
                        let _ = self.read_magnitude(b)?;
                        Ok(())
                    }
                }
            }
            _ => Ok(()),
        }
    }
}

/// One element of `code:get_debug_info/1`'s answer,
/// `{Line, #{frame_size => FrameSize, vars => Vars, calls => Calls}}`.
pub struct DebugInfoEntry {
    pub line: Term,
    pub frame_size: Term,
    pub vars: Term,
    pub calls: Term,
}

/// `code:get_debug_info/1`'s entries for a module loaded with line-breakpoint
/// instrumentation (`code_get_debug_info_1` in `beam_bif_load.c`), in item
/// order, over the items an instrumented `debug_line` located. `item_lines[i]`
/// is item `i`'s line; an item no `debug_line` names is left out.
pub fn debug_info_entries(info: &RawDebugInfo, item_lines: &[Option<u32>]) -> Vec<DebugInfoEntry> {
    info.items
        .iter()
        .zip(item_lines)
        .filter_map(|(item, line)| Some((item, (*line)?)))
        .map(|(item, line)| {
            let frame_size = match item.frame_size {
                RawFrameSize::Entry => Term::Atom(Atom::known("entry")),
                RawFrameSize::None => Term::Atom(Atom::known("none")),
                RawFrameSize::Size(n) => int_term(i64::from(n)),
            };
            let vars = item
                .vars
                .iter()
                .map(|var| {
                    let name = match &var.name {
                        RawVarName::Integer(n) => int_term(*n),
                        RawVarName::Binary(t) => t.clone(),
                    };
                    let (tag, value) = match &var.value {
                        RawVarValue::X(n) => ("x", int_term(i64::from(*n))),
                        RawVarValue::Y(n) => ("y", int_term(i64::from(*n))),
                        RawVarValue::Value(t) => ("value", t.clone()),
                    };
                    Term::Tuple(vec![
                        name,
                        Term::Tuple(vec![Term::Atom(Atom::known(tag)), value]),
                    ])
                })
                .collect();
            let calls = item
                .calls
                .iter()
                .map(|call| match call {
                    RawCall::Local { fun, arity } => {
                        Term::Tuple(vec![atom_or_binary(fun), int_term(i64::from(*arity))])
                    }
                    RawCall::Remote { module, fun, arity } => Term::Tuple(vec![
                        atom_or_binary(module),
                        atom_or_binary(fun),
                        int_term(i64::from(*arity)),
                    ]),
                    RawCall::Variable(t) => t.clone(),
                })
                .collect();
            DebugInfoEntry {
                line: int_term(i64::from(line)),
                frame_size,
                vars: proper_list(vars),
                calls: proper_list(calls),
            }
        })
        .collect()
}

fn atom_or_binary(value: &RawAtomOrBinary) -> Term {
    match value {
        RawAtomOrBinary::Atom(a) => Term::Atom(a.clone()),
        RawAtomOrBinary::Binary(t) => t.clone(),
    }
}

fn proper_list(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

fn int_term(n: i64) -> Term {
    if let Ok(small) = u8::try_from(n) {
        Term::SmallInteger(small)
    } else if let Ok(int) = i32::try_from(n) {
        Term::Integer(int)
    } else {
        let digits = n.unsigned_abs().to_le_bytes();
        let len = digits.iter().rposition(|&d| d != 0).map_or(1, |i| i + 1);
        Term::BigInt(erly_etf::BigInt {
            sign: if n < 0 {
                erly_etf::Sign::Negative
            } else {
                erly_etf::Sign::Positive
            },
            digits: digits[..len].to_vec(),
        })
    }
}
