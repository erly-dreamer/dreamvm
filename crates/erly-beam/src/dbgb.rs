//! OTP 28/29 `"DbgB"` BEAM debug-information chunk decoder (`+beam_debug_info`).
//!
//! Wire layout (`lib/compiler/src/beam_asm.erl` writes it;
//! `erts/emulator/beam/beam_file.c` reads it):
//! - Three big-endian `u32` header words: `version` (`1`; other versions return
//!   `Ok(None)` per OTP convention), `count` (number of frame-size records,
//!   i.e. debug items), and `total_num_terms` (total extra operands across
//!   the non-frame records: each non-frame record's operand count is
//!   subtracted from it, while each frame record subtracts one from
//!   `count`).
//! - A stream of compact-encoded `call/2` (opcode `4`) entries:
//!   - `entry_type == 0`: frame size (`none`, `entry`, or non-negative word count).
//!   - `entry_type == 1`: active variable mappings (`Name -> X | Y | Value`).
//!   - `entry_type == 2`: call sites (`Local`, `Remote`, or dynamic `Variable`).
//!   - `entry_type > 2`: forward-compatible skipped operands.

use std::fmt;

use erly_etf::{BigInt, Sign, Term};
use erly_symbols::Atom;

const DEBUG_CHUNK_VERSION: u32 = 1;
const DEBUG_INSTRUCTION_OPCODE: u8 = 4;

/// Decoded debug information from the `"DbgB"` chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeamDebugInfo {
    /// Decoded items in definition order (each delimited by a frame-size record).
    pub items: Vec<BeamDebugItem>,
}

/// Type alias matching runtime callers migrating from `RawDebugInfo`.
pub type RawDebugInfo = BeamDebugInfo;

/// One decoded item in `"DbgB"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeamDebugItem {
    /// Frame size for this item.
    pub frame_size: BeamFrameSize,
    /// Local variable mappings active at this item.
    pub vars: Vec<BeamVarMapping>,
    /// Call sites recorded for this item.
    pub calls: Vec<BeamDebugCall>,
}

/// Type alias for `BeamDebugItem`.
pub type RawDebugItem = BeamDebugItem;

/// Frame size recorded in a `"DbgB"` item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeamFrameSize {
    /// Atom `none` (no stack frame).
    None,
    /// Atom `entry` (function entry frame).
    Entry,
    /// Explicit frame size in words.
    Size(u32),
}

/// Type alias for `BeamFrameSize`.
pub type RawFrameSize = BeamFrameSize;

/// One variable mapping entry in `"DbgB"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeamVarMapping {
    /// Variable identifier (small integer or binary literal).
    pub name: BeamVarName,
    /// Register slot or constant value.
    pub value: BeamVarValue,
}

/// Type alias for `BeamVarMapping`.
pub type RawVarMapping = BeamVarMapping;

/// Variable name in `"DbgB"` debug info.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeamVarName {
    /// Signed integer variable identifier.
    Integer(i64),
    /// Binary literal variable identifier.
    Binary(Term),
}

/// Type alias for `BeamVarName`.
pub type RawVarName = BeamVarName;

/// Location or constant value of a variable in `"DbgB"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeamVarValue {
    /// X register index.
    X(u32),
    /// Y register index.
    Y(u32),
    /// Constant value (integer, atom, nil, or literal).
    Value(Term),
}

/// Type alias for `BeamVarValue`.
pub type RawVarValue = BeamVarValue;

/// A recorded call site in `"DbgB"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeamDebugCall {
    /// Local call `{Fun, Arity}`.
    Local {
        /// Function name atom or binary literal.
        fun: AtomOrBinary,
        /// Function arity.
        arity: u32,
    },
    /// Remote call `{Mod, Fun, Arity}`.
    Remote {
        /// Target module atom or binary literal.
        module: AtomOrBinary,
        /// Target function atom or binary literal.
        fun: AtomOrBinary,
        /// Function arity.
        arity: u32,
    },
    /// Dynamic call target held in a binary literal.
    Variable(Term),
}

/// Type alias for `BeamDebugCall`.
pub type RawCall = BeamDebugCall;

/// An atom or binary literal operand in a `"DbgB"` call target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtomOrBinary {
    /// Atom operand.
    Atom(Atom),
    /// Binary literal operand.
    Binary(Term),
}

/// Type alias for `AtomOrBinary`.
pub type RawAtomOrBinary = AtomOrBinary;

/// Structural decode failure in a `"DbgB"` chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DebugInfoChunkError {
    /// The chunk ended before a complete structure could be read.
    Truncated(usize),
    /// An integer does not fit the range required by the format.
    IntegerOutOfRange(usize),
    /// An atom operand referenced an index outside the atom table.
    AtomOutOfRange(u64),
    /// A literal operand referenced an index outside the literal table.
    LiteralOutOfRange(u64),
    /// An operand carried an unexpected tag byte.
    UnexpectedTag {
        /// Low tag bits (`byte & 0b111`) of the unexpected tag byte.
        tag: u8,
        /// Byte offset in the chunk.
        offset: usize,
    },
    /// An instruction did not start with opcode 4 (`call/2`).
    UnexpectedOpcode {
        /// Raw opcode value encountered.
        opcode: u8,
        /// Byte offset in the chunk.
        offset: usize,
    },
    /// Malformed debug item structure.
    Malformed(usize),
}

impl fmt::Display for DebugInfoChunkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated(off) => write!(f, "truncated DbgB chunk at offset {off}"),
            Self::IntegerOutOfRange(off) => {
                write!(f, "DbgB chunk integer is out of range at offset {off}")
            }
            Self::AtomOutOfRange(idx) => write!(f, "DbgB chunk atom index {idx} out of range"),
            Self::LiteralOutOfRange(idx) => {
                write!(f, "DbgB chunk literal index {idx} out of range")
            }
            Self::UnexpectedTag { tag, offset } => {
                write!(
                    f,
                    "DbgB chunk: unexpected operand tag {tag} at offset {offset}"
                )
            }
            Self::UnexpectedOpcode { opcode, offset } => {
                write!(
                    f,
                    "DbgB chunk: expected opcode 4, found {opcode} at offset {offset}"
                )
            }
            Self::Malformed(off) => write!(f, "DbgB chunk: malformed debug item at offset {off}"),
        }
    }
}

impl std::error::Error for DebugInfoChunkError {}

/// Decode a `"DbgB"` chunk into [`BeamDebugInfo`].
///
/// Records are consumed until both header counters reach zero (each
/// frame-size record decrements `count`; each non-frame record's
/// operand count decrements `total_num_terms`). Bytes remaining after
/// both counters are exhausted are ignored and never surfaced.
///
/// Returns `Ok(None)` if the chunk version is not `1` (ignored per OTP
/// `beam_file.c` forward-compatibility convention), if it contains zero
/// items, or if it is empty (OTP treats an empty debug chunk as absent).
pub fn decode_dbgb_chunk(
    bytes: &[u8],
    atoms: &[Atom],
    literals: &[Term],
) -> Result<Option<BeamDebugInfo>, DebugInfoChunkError> {
    if bytes.is_empty() {
        // OTP gates every optional chunk on `size > 0`, so an empty
        // `"DbgB"` is absent debug information, not a malformed table.
        return Ok(None);
    }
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
    if count > i32::MAX as u32 {
        return Err(DebugInfoChunkError::IntegerOutOfRange(4));
    }
    if total_num_terms > i32::MAX as u32 {
        return Err(DebugInfoChunkError::IntegerOutOfRange(8));
    }

    let mut cursor = Cursor {
        bytes: &bytes[12..],
        pos: 0,
        atoms,
        literals,
    };

    // Every item consumes at least three payload bytes (opcode, entry
    // type, frame size), so remaining bytes over three bounds the item
    // count better than the whole-chunk length does.
    let mut items = Vec::with_capacity((count as usize).min(cursor.bytes.len() / 3));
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

        let entry_type_offset = cursor.pos;
        let entry_type_u = cursor.decode_nested_u()?;
        if entry_type_u > i32::MAX as u64 {
            return Err(DebugInfoChunkError::IntegerOutOfRange(
                entry_type_offset + 12,
            ));
        }
        let entry_type = entry_type_u as usize;

        if entry_type == 0 {
            if remaining_items == 0 {
                return Err(DebugInfoChunkError::Malformed(cursor.pos + 12));
            }
            remaining_items -= 1;
            last_entry = 0;

            let frame_size = cursor.decode_frame_size()?;
            items.push(BeamDebugItem {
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
                    if !extra_args.is_multiple_of(2) {
                        return Err(DebugInfoChunkError::Malformed(cursor.pos + 12));
                    }
                    let num_vars = extra_args / 2;
                    current_item
                        .vars
                        .reserve(num_vars.min(cursor.remaining() / 2));
                    for _ in 0..num_vars {
                        let name = cursor.decode_var_name()?;
                        let value = cursor.decode_var_value()?;
                        current_item.vars.push(BeamVarMapping { name, value });
                    }
                }
                2 => {
                    let mut consumed = 0;
                    while consumed < extra_args {
                        let (call, num_consumed) =
                            cursor.decode_call_entry(extra_args - consumed)?;
                        consumed += num_consumed;
                        current_item.calls.push(call);
                    }
                }
                _ => {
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

    Ok(Some(BeamDebugInfo { items }))
}

enum Magnitude<'a> {
    Word(u64),
    Bytes(&'a [u8]),
}

/// Whether the chunk header alone selects an outcome that needs no
/// operand decoding: an unsupported version word, or version 1 with both
/// counters zero (an empty table). Callers that decode literal tables as
/// a side input can check this first and skip that unrelated work.
pub(crate) fn dbgb_header_decides_without_operands(bytes: &[u8]) -> bool {
    if bytes.len() < 4 {
        return false;
    }
    let version = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    if version != DEBUG_CHUNK_VERSION {
        return true;
    }
    if bytes.len() < 12 {
        return false;
    }
    let count = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let total_num_terms = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    count == 0 && total_num_terms == 0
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

/// A byte-payload compact integer as a term: sign-extended smalls keep the
/// integer shape, everything else converts to a bignum literal after the
/// normalization OTP's `marshal_integer` enforces (cut at most one leading
/// zero byte; more means the file is most likely corrupt).
fn integer_term(bytes: &[u8], offset: usize) -> Result<Term, DebugInfoChunkError> {
    let negative = bytes[0] & 0x80 != 0;
    if bytes.len() <= std::mem::size_of::<i64>() {
        let value = signed_payload(bytes, offset)?;
        // The 64-bit small-integer range, the same bound the structural
        // debug pass applies to a compact debug operand.
        if (-(1i64 << 59)..(1i64 << 59)).contains(&value) {
            return Ok(int_term(value));
        }
    }
    let mut magnitude = twos_complement_magnitude(bytes, negative);
    if magnitude.first() == Some(&0) {
        magnitude.remove(0);
        if magnitude.first() == Some(&0) {
            return Err(DebugInfoChunkError::Malformed(offset));
        }
    }
    let mut digits: Vec<u8> = magnitude.into_iter().rev().collect();
    while digits.len() > 1 && digits.last() == Some(&0) {
        digits.pop();
    }
    Ok(Term::BigInt(BigInt {
        sign: if negative {
            Sign::Negative
        } else {
            Sign::Positive
        },
        digits,
    }))
}

/// The magnitude of a two's-complement big-endian byte sequence.
fn twos_complement_magnitude(bytes: &[u8], negative: bool) -> Vec<u8> {
    if !negative {
        return bytes.to_vec();
    }
    let mut magnitude: Vec<u8> = bytes.iter().map(|byte| !byte).collect();
    for byte in magnitude.iter_mut().rev() {
        let (sum, carry) = byte.overflowing_add(1);
        *byte = sum;
        if !carry {
            break;
        }
    }
    magnitude
}

/// The literal term of a debug binary role. OTP admits a bitstring whose
/// final byte is whole (`is_not_bitstring(var_name) ||
/// TAIL_BITS(bitstring_size(var_name))` rejection, `beam_file.c`
/// `parse_debug_chunk_var_mappings`); ETF decodes such a literal as
/// `Term::Binary` or a byte-aligned `Term::BitBinary`. Canonicalize the
/// latter to `Term::Binary`, the heap shape ERTS gives a whole-byte
/// bitstring. `None` leaves the role unfilled.
fn debug_binary_term(term: &Term) -> Option<Term> {
    match term {
        Term::Binary(_) => Some(term.clone()),
        Term::BitBinary(bits) if bits.bits_in_last_byte() == 8 || bits.bytes().is_empty() => {
            Some(Term::Binary(bits.bytes().to_vec()))
        }
        _ => None,
    }
}

/// Two's-complement value of a compact signed integer's byte payload,
/// sign-extended from its top byte the way OTP's loader reads the same
/// encoding (`beamreader_read_tagged`, `beam_file.c`). Payloads longer
/// than a word cannot name a small integer and stay rejected here; the
/// variable-value role decodes those separately.
fn signed_payload(bytes: &[u8], offset: usize) -> Result<i64, DebugInfoChunkError> {
    if bytes.len() > std::mem::size_of::<i64>() {
        return Err(DebugInfoChunkError::IntegerOutOfRange(offset));
    }
    let mut value = if bytes[0] & 0x80 != 0 { -1 } else { 0 };
    for &byte in bytes {
        value = (value << 8) | i64::from(byte);
    }
    Ok(value)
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
        // A nested unsigned word in the `n == 7` extended-length form
        // (both mode bits set, `b >> 5 == 7`) declares a magnitude of at
        // least 9 bytes. `decode_u_magnitude` accepts at most 8 magnitude
        // bytes (a `u64`), so this form can never succeed; rejecting it
        // here also breaks the recursive
        // `read_magnitude -> decode_nested_u -> decode_u_magnitude` cycle.
        if (b & 0x18) == 0x18 && (b >> 5) == 7 {
            return Err(DebugInfoChunkError::IntegerOutOfRange(start + 12));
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

    /// Compact integer as a debug variable *value*. Small values become
    /// integer terms; wider normalized two's-complement payloads become
    /// bignum literals -- the same roles OTP's loader assigns when it
    /// marshals a tagged integer (`marshal_integer`, `beam_file.c`).
    fn decode_integer_term(&mut self, b: u8) -> Result<Term, DebugInfoChunkError> {
        let operand_offset = self.pos.saturating_sub(1) + 12;
        match self.read_magnitude(b)? {
            Magnitude::Word(val) => Ok(int_term(val as i64)),
            Magnitude::Bytes(bytes) => integer_term(bytes, operand_offset),
        }
    }

    fn decode_signed_int(&mut self, b: u8) -> Result<i64, DebugInfoChunkError> {
        let operand_offset = self.pos.saturating_sub(1) + 12;
        match self.read_magnitude(b)? {
            Magnitude::Word(val) => Ok(val as i64),
            Magnitude::Bytes(bytes) => signed_payload(bytes, operand_offset),
        }
    }

    fn decode_frame_size(&mut self) -> Result<BeamFrameSize, DebugInfoChunkError> {
        let start = self.pos;
        let b = self.next_byte()?;
        let tag = b & 0b111;
        match tag {
            0 => {
                let size = self.decode_u_magnitude(b)?;
                if size > i32::MAX as u64 {
                    return Err(DebugInfoChunkError::Malformed(start + 12));
                }
                Ok(BeamFrameSize::Size(size as u32))
            }
            2 => {
                let index = self.decode_u_magnitude(b)?;
                if index == 0 {
                    Ok(BeamFrameSize::None)
                } else {
                    let atom = self
                        .atoms
                        .get(
                            usize::try_from(index - 1)
                                .map_err(|_| DebugInfoChunkError::AtomOutOfRange(index))?,
                        )
                        .ok_or(DebugInfoChunkError::AtomOutOfRange(index))?;
                    if atom.as_str() == "entry" {
                        Ok(BeamFrameSize::Entry)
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
            7 if (b >> 4) == 1 => self.decode_nested_u(),
            _ => Err(DebugInfoChunkError::UnexpectedTag {
                tag,
                offset: start + 12,
            }),
        }
    }

    fn decode_var_name(&mut self) -> Result<BeamVarName, DebugInfoChunkError> {
        let start = self.pos;
        let b = self.next_byte()?;
        let tag = b & 0b111;
        match tag {
            1 => Ok(BeamVarName::Integer(self.decode_signed_int(b)?)),
            7 if (b >> 4) == 4 => {
                let lit_idx = self.decode_nested_u()?;
                let term = self
                    .literals
                    .get(
                        usize::try_from(lit_idx)
                            .map_err(|_| DebugInfoChunkError::LiteralOutOfRange(lit_idx))?,
                    )
                    .ok_or(DebugInfoChunkError::LiteralOutOfRange(lit_idx))?;
                let Some(term) = debug_binary_term(term) else {
                    return Err(DebugInfoChunkError::Malformed(start + 12));
                };
                Ok(BeamVarName::Binary(term))
            }
            _ => Err(DebugInfoChunkError::UnexpectedTag {
                tag,
                offset: start + 12,
            }),
        }
    }

    /// Maximum register index OTP's loader admits (`MAX_REG`,
    /// `erts/emulator/beam/erl_vm.h`); the structural executable reader
    /// applies the same bound.
    const MAX_REG: u64 = 1024;

    fn decode_var_value(&mut self) -> Result<BeamVarValue, DebugInfoChunkError> {
        let start = self.pos;
        let b = self.next_byte()?;
        let tag = b & 0b111;
        match tag {
            1 => Ok(BeamVarValue::Value(self.decode_integer_term(b)?)),
            2 => {
                let index = self.decode_u_magnitude(b)?;
                if index == 0 {
                    Ok(BeamVarValue::Value(Term::Nil))
                } else {
                    let atom = self
                        .atoms
                        .get(
                            usize::try_from(index - 1)
                                .map_err(|_| DebugInfoChunkError::AtomOutOfRange(index))?,
                        )
                        .cloned()
                        .ok_or(DebugInfoChunkError::AtomOutOfRange(index))?;
                    Ok(BeamVarValue::Value(Term::Atom(atom)))
                }
            }
            3 => {
                let reg = self.decode_u_magnitude(b)?;
                if reg >= Self::MAX_REG {
                    return Err(DebugInfoChunkError::Malformed(start + 12));
                }
                Ok(BeamVarValue::X(reg as u32))
            }
            4 => {
                let reg = self.decode_u_magnitude(b)?;
                if reg >= Self::MAX_REG {
                    return Err(DebugInfoChunkError::Malformed(start + 12));
                }
                Ok(BeamVarValue::Y(reg as u32))
            }
            7 => match b >> 4 {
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
                    Ok(BeamVarValue::Value(term))
                }
                5 => {
                    let inner_start = self.pos;
                    let inner_b = self.next_byte()?;
                    let inner_tag = inner_b & 0b111;
                    let reg = self.decode_u_magnitude(inner_b)?;
                    // The structural reader and OTP's loader admit
                    // typed-register values past the signed word; the
                    // field carries `u32`, so only a wider magnitude is
                    // rejected here.
                    let reg = u32::try_from(reg)
                        .map_err(|_| DebugInfoChunkError::Malformed(inner_start + 12))?;
                    // The type index names an entry in the module's `Type`
                    // chunk, which this standalone decoder does not receive
                    // (no `Type` table is passed in), so it is consumed and
                    // discarded here; the executable structural reader
                    // validates it against the table before materialization.
                    let _type_idx = self.decode_nested_u()?;
                    match inner_tag {
                        3 => Ok(BeamVarValue::X(reg)),
                        4 => Ok(BeamVarValue::Y(reg)),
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
            },
            _ => Err(DebugInfoChunkError::UnexpectedTag {
                tag,
                offset: start + 12,
            }),
        }
    }

    fn decode_atom_or_binary(&mut self) -> Result<AtomOrBinary, DebugInfoChunkError> {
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
                Ok(AtomOrBinary::Atom(atom))
            }
            7 if (b >> 4) == 4 => {
                let lit_idx = self.decode_nested_u()?;
                let term = self
                    .literals
                    .get(
                        usize::try_from(lit_idx)
                            .map_err(|_| DebugInfoChunkError::LiteralOutOfRange(lit_idx))?,
                    )
                    .ok_or(DebugInfoChunkError::LiteralOutOfRange(lit_idx))?;
                let Some(term) = debug_binary_term(term) else {
                    return Err(DebugInfoChunkError::Malformed(start + 12));
                };
                Ok(AtomOrBinary::Binary(term))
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
    ) -> Result<(BeamDebugCall, usize), DebugInfoChunkError> {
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
                    Ok((BeamDebugCall::Local { fun, arity }, 2))
                } else {
                    if remaining < 3 {
                        return Err(DebugInfoChunkError::Malformed(start + 12));
                    }
                    let arity = arity_val;
                    let module = self.decode_atom_or_binary()?;
                    let fun = self.decode_atom_or_binary()?;
                    Ok((BeamDebugCall::Remote { module, fun, arity }, 3))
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
                    .ok_or(DebugInfoChunkError::LiteralOutOfRange(lit_idx))?;
                let Some(term) = debug_binary_term(term) else {
                    return Err(DebugInfoChunkError::Malformed(start + 12));
                };
                Ok((BeamDebugCall::Variable(term), 1))
            }
            _ => Err(DebugInfoChunkError::UnexpectedTag {
                tag,
                offset: start + 12,
            }),
        }
    }

    /// Consume one operand of any tag without materializing it, walking
    /// the same extents the structural debug reader does: `z=2` a nested
    /// unsigned register index, `z=3` a count of kind/value pairs, `z=1`
    /// an argument list, `z=4` a nested unsigned literal index, and
    /// `z=5` an inner register operand followed by a nested unsigned
    /// type index. The legacy `z=0` float form is rejected, as OTP
    /// rejects it outright.
    fn skip_operand(&mut self) -> Result<(), DebugInfoChunkError> {
        let mut pending: usize = 1;
        let mut trailing_nested_u: Vec<usize> = Vec::new();
        loop {
            while pending > 0 {
                pending -= 1;
                let b = self.next_byte()?;
                let tag = b & 0b111;
                match tag {
                    0..=6 => {
                        let _ = self.read_magnitude(b)?;
                    }
                    7 => match b >> 4 {
                        // z=0 (legacy IEEE-754 float) is superseded and
                        // rejected by OTP's reader; there is no valid
                        // extent to skip.
                        0 => {
                            return Err(DebugInfoChunkError::Malformed(self.pos + 12));
                        }
                        1 => {
                            let count = usize::try_from(self.decode_nested_u()?)
                                .map_err(|_| DebugInfoChunkError::Malformed(self.pos + 12))?;
                            pending = pending
                                .checked_add(count)
                                .ok_or(DebugInfoChunkError::Malformed(self.pos + 12))?;
                        }
                        2 => {
                            // z=2: floating-point register (nested u).
                            let _ = self.decode_nested_u()?;
                        }
                        3 => {
                            // z=3: allocation list, a nested-u pair count,
                            // then that many (kind, count) nested-u pairs.
                            let count = usize::try_from(self.decode_nested_u()?)
                                .map_err(|_| DebugInfoChunkError::Malformed(self.pos + 12))?;
                            for _ in 0..count {
                                let _ = self.decode_nested_u()?;
                                let _ = self.decode_nested_u()?;
                            }
                        }
                        4 => {
                            let _ = self.decode_nested_u()?;
                        }
                        5 => {
                            // z=5: type-annotated register, the inner
                            // register operand, then a nested-u type index
                            // consumed after the pending operand run.
                            trailing_nested_u.push(pending);
                            pending = 1;
                        }
                        _ => {
                            let _ = self.read_magnitude(b)?;
                        }
                    },
                    _ => {}
                }
            }
            if let Some(saved_pending) = trailing_nested_u.pop() {
                let _ = self.decode_nested_u()?;
                pending = saved_pending;
            } else {
                return Ok(());
            }
        }
    }
}

/// One element of `code:get_debug_info/1`'s reply:
/// `{Line, #{frame_size => FrameSize, vars => Vars, calls => Calls}}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugInfoEntry {
    /// Source line integer term.
    pub line: Term,
    /// `entry`, `none`, or frame-size integer term.
    pub frame_size: Term,
    /// Proper list of `{Name, {x | y | value, Val}}` tuples.
    pub vars: Term,
    /// Proper list of `{Fun, Arity}` / `{Mod, Fun, Arity}` / binary call entries.
    pub calls: Term,
}

/// Materialize `code:get_debug_info/1` entries (`code_get_debug_info_1` in
/// `beam_bif_load.c`) for items referenced by an instrumented `debug_line`
/// instruction. `item_lines[i]` supplies item `i`'s 1-based line, or `None`
/// if unreferenced. An item whose index lies past the end of `item_lines`
/// is omitted from the result, so a shorter slot slice projects a prefix
/// of the items.
#[must_use]
pub fn debug_info_entries(info: &BeamDebugInfo, item_lines: &[Option<u32>]) -> Vec<DebugInfoEntry> {
    info.items
        .iter()
        .zip(item_lines)
        .filter_map(|(item, line)| Some((item, (*line)?)))
        .map(|(item, line)| {
            let frame_size = match item.frame_size {
                BeamFrameSize::Entry => Term::Atom(Atom::from_static("entry")),
                BeamFrameSize::None => Term::Atom(Atom::from_static("none")),
                BeamFrameSize::Size(n) => int_term(i64::from(n)),
            };
            let vars = item
                .vars
                .iter()
                .map(|var| {
                    let name = match &var.name {
                        BeamVarName::Integer(n) => int_term(*n),
                        BeamVarName::Binary(t) => t.clone(),
                    };
                    let (tag, value) = match &var.value {
                        BeamVarValue::X(n) => ("x", int_term(i64::from(*n))),
                        BeamVarValue::Y(n) => ("y", int_term(i64::from(*n))),
                        BeamVarValue::Value(t) => ("value", t.clone()),
                    };
                    Term::Tuple(vec![
                        name,
                        Term::Tuple(vec![Term::Atom(Atom::from_static(tag)), value]),
                    ])
                })
                .collect();
            let calls = item
                .calls
                .iter()
                .map(|call| match call {
                    BeamDebugCall::Local { fun, arity } => {
                        Term::Tuple(vec![atom_or_binary(fun), int_term(i64::from(*arity))])
                    }
                    BeamDebugCall::Remote { module, fun, arity } => Term::Tuple(vec![
                        atom_or_binary(module),
                        atom_or_binary(fun),
                        int_term(i64::from(*arity)),
                    ]),
                    BeamDebugCall::Variable(t) => t.clone(),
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

fn atom_or_binary(value: &AtomOrBinary) -> Term {
    match value {
        AtomOrBinary::Atom(a) => Term::Atom(a.clone()),
        AtomOrBinary::Binary(t) => t.clone(),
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
        Term::BigInt(BigInt {
            sign: if n < 0 {
                Sign::Negative
            } else {
                Sign::Positive
            },
            digits: digits[..len].to_vec(),
        })
    }
}
