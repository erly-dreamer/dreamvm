//! The compact-term operand decoder.
//!
//! BEAM operands use a self-describing compact encoding (see
//! `beam_disasm.erl` `decode_arg` / `decode_int` / `decode_z_tagged`).
//! This module decodes one operand at a time from a byte cursor; the
//! instruction layer just asks for `arity` operands in a row.
//!
//! The decoder carries the module's atom and literal tables so the
//! table-only resolutions (`a`-tag atoms, `z=4` literals, `z=0`
//! floats, fp-registers, alloc-lists, inline lists) complete in this
//! one pass. The *positional* resolutions that need opcode knowledge
//! (import / string / lambda indices) stay [`Operand::U`] here and are
//! upgraded by the per-opcode resolve pass (see `resolve.rs`).
//!
//! Tag numbering (`beam_opcodes.hrl`): u=0, i=1, a=2, x=3, y=4, f=5,
//! h=6, z=7.

use erly_etf::{BigInt, Sign, Term};
use erly_symbols::Atom;

use crate::error::DisasmError;
use crate::types::BeamType;

/// One decoded BEAM operand.
///
/// Variants map to the compact-term tags plus the resolve-pass
/// upgrades. This is the wire-order representation, not
/// `beam_disasm`'s per-instruction tuple regrouping.
#[derive(Debug, Clone, PartialEq)]
pub enum Operand {
    /// `u` tag: untagged unsigned (counts, arities, flags, and raw
    /// indices the opcode interprets). Import / string / lambda
    /// positions are upgraded to the variants below by the resolve
    /// pass; everything else stays `U`.
    U(u64),
    /// `i` tag: inline signed integer literal that fits [`i64`].
    Integer(i64),
    /// `i` tag: inline signed integer literal whose full-precision value
    /// exceeds [`i64`]. The compact-term `i` encoding is arbitrary
    /// precision (`beam_asm:encode/2` emits any integer inline via
    /// `to_bytes` / `negative_to_bytes`; `beam_disasm:decode_int`
    /// reconstructs it via `build_arg` / `decode_negative`), so a value
    /// beyond `i64` is a legitimate operand, not corruption. It is
    /// carried as the canonical [`BigInt`] wire shape (sign + little-
    /// endian base-256 digits) rather than truncated. Values that fit
    /// `i64` always stay [`Operand::Integer`]; this variant only appears
    /// past that range, so callers can match `Integer` for the common
    /// case and `BigInteger` for the spill.
    BigInteger(BigInt),
    /// `a` tag: atom-table reference, resolved to its [`Atom`].
    /// `None` is the nil atom (index 0).
    Atom(Option<Atom>),
    /// `x` tag: X register.
    XReg(u32),
    /// `y` tag: Y register.
    YReg(u32),
    /// `f` tag: code label. 0 is the "no fail label" sentinel.
    Label(u32),
    /// `h` tag: character (Unicode codepoint).
    Char(u32),
    /// `z=0`: IEEE-754 float (legacy; modern code uses `LitT`).
    Float(f64),
    /// `z=1`: operand list (select_val pairs, map K/V lists,
    /// init_yregs, bs_create_bin op-lists, bs_match command-lists).
    List(Vec<Operand>),
    /// `z=2`: floating-point register.
    FloatReg(u32),
    /// `z=3`: stack/heap allocation list.
    AllocList(Vec<Alloc>),
    /// `z=4`: literal-table reference, resolved to its [`Term`].
    Literal(Term),
    /// `z=5`: type-annotated register. The annotation is resolved
    /// through the `Type` chunk while retaining the raw table index.
    TypedReg {
        /// The annotated register (an `x`/`y`/`fr` operand).
        reg: Box<Operand>,
        /// Raw index into the `Type` chunk.
        type_index: u32,
        /// Resolved external type-table entry.
        typ: BeamType,
    },
    /// Resolve-pass upgrade of a `u` operand in an external-call / bif
    /// position, via `ImpT`.
    ExtFunc {
        /// Module the call targets.
        module: Atom,
        /// Function name.
        function: Atom,
        /// Function arity.
        arity: u32,
    },
    /// Resolve-pass upgrade of a `u` offset+length pair in a
    /// `bs_put_string` / `bs_match_string` position, via `StrT`.
    String(Vec<u8>),
    /// Resolve-pass upgrade of a `u` lambda index in a
    /// `make_fun2/3` / `call_fun2` position, via `FunT`.
    Lambda(Lambda),
}

/// The kind of a single allocation-list entry (`z=3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllocKind {
    /// Heap words (`decode_alloc_list` kind 0).
    Words,
    /// Floats (kind 1).
    Floats,
    /// Funs (kind 2).
    Funs,
}

/// One entry in a `z=3` allocation list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Alloc {
    /// What the entry allocates.
    pub kind: AllocKind,
    /// How many of that kind.
    pub value: u64,
}

/// A `FunT` lambda entry, resolved against the module's atom table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lambda {
    /// The defining module (the module being disassembled).
    pub module: Atom,
    /// The fun's name atom (compiler-generated, e.g. `-f/0-fun-0-`).
    pub function: Atom,
    /// The fun's arity.
    pub arity: u32,
    /// Entry label.
    pub label: u32,
    /// Lambda index (matches the table position).
    pub index: u32,
    /// Number of free variables captured.
    pub num_free: u32,
    /// Compiler-assigned uniqueness tag (`OldUniq`).
    pub old_uniq: u32,
}

/// A forward cursor over the opcode byte stream, carrying the tables
/// the table-only resolutions need.
///
/// Offsets are relative to the start of the opcode stream (byte 20 of
/// the `Code` chunk), so error offsets point at the operand the way a
/// reader counting from the first instruction would.
pub(crate) struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
    atoms: &'a [Atom],
    literals: &'a [Term],
    types: &'a [BeamType],
}

impl<'a> Cursor<'a> {
    pub(crate) fn new(
        bytes: &'a [u8],
        atoms: &'a [Atom],
        literals: &'a [Term],
        types: &'a [BeamType],
    ) -> Self {
        Cursor {
            bytes,
            pos: 0,
            atoms,
            literals,
            types,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn next_byte(&mut self) -> Result<u8, DisasmError> {
        let b = *self.bytes.get(self.pos).ok_or(DisasmError::Truncated {
            offset: self.pos,
            needed: 1,
        })?;
        self.pos += 1;
        Ok(b)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], DisasmError> {
        let end = self.pos.checked_add(n).ok_or(DisasmError::Truncated {
            offset: self.pos,
            needed: n,
        })?;
        if end > self.bytes.len() {
            return Err(DisasmError::Truncated {
                offset: self.pos,
                needed: end - self.bytes.len(),
            });
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    /// Read the opcode byte that begins the next instruction, returning
    /// it with its stream offset.
    pub(crate) fn read_opcode(&mut self) -> Result<(u8, usize), DisasmError> {
        let offset = self.pos;
        Ok((self.next_byte()?, offset))
    }

    /// Decode one operand. Mirrors `decode_arg`; `a`-tag and `z=4`
    /// resolve against the carried tables in this pass.
    pub(crate) fn decode_operand(&mut self) -> Result<Operand, DisasmError> {
        let start = self.pos;
        let b = self.next_byte()?;
        let tag = b & 0b111;
        match tag {
            7 => self.decode_z_tagged(b, start),
            _ => {
                let raw = self.decode_int(tag, b, start)?;
                self.tag_to_operand(tag, raw, start)
            }
        }
    }

    /// Convert a decoded `(tag, magnitude)` into the typed operand.
    fn tag_to_operand(
        &self,
        tag: u8,
        raw: IntValue<'_>,
        offset: usize,
    ) -> Result<Operand, DisasmError> {
        match tag {
            0 => Ok(Operand::U(raw.into_u64(offset)?)),
            1 => Ok(raw.into_integer_operand()),
            2 => self.resolve_atom(raw.into_u64(offset)?),
            3 => Ok(Operand::XReg(raw.into_u32(offset)?)),
            4 => Ok(Operand::YReg(raw.into_u32(offset)?)),
            5 => Ok(Operand::Label(raw.into_u32(offset)?)),
            6 => Ok(Operand::Char(raw.into_u32(offset)?)),
            _ => unreachable!("tag_to_operand received z or out-of-range tag {tag}"),
        }
    }

    /// Resolve an `a`-tag atom index. Index 0 is the nil atom; nonzero
    /// indexes the 1-based atom table. Mirrors the `{a,0} -> nil` /
    /// `{a,I} -> {atom, lookup(I)}` split in `beam_disasm.erl`.
    fn resolve_atom(&self, index: u64) -> Result<Operand, DisasmError> {
        if index == 0 {
            return Ok(Operand::Atom(None));
        }
        let one_based = usize::try_from(index)
            .ok()
            .filter(|&i| i <= self.atoms.len())
            .ok_or(DisasmError::AtomIndexOutOfRange {
                index: index as u32,
            })?;
        Ok(Operand::Atom(Some(self.atoms[one_based - 1].clone())))
    }

    fn decode_z_tagged(&mut self, b: u8, start: usize) -> Result<Operand, DisasmError> {
        // The extended tags are single-byte markers: bit 3 (0x08) must
        // be clear (decode_z_tagged's first clause guards on this).
        if b & 0x08 != 0 {
            return Err(DisasmError::MalformedExtendedTag {
                byte: b,
                offset: start,
            });
        }
        let sub = b >> 4;
        match sub {
            // z=0: 8-byte IEEE-754 BE float.
            0 => {
                let bytes = self.take(8)?;
                let mut arr = [0u8; 8];
                arr.copy_from_slice(bytes);
                Ok(Operand::Float(f64::from_be_bytes(arr)))
            }
            // z=1: list. A nested `u` count, then that many operands.
            //
            // OTP's `decode_z_tagged` returns a bare `{z,1}` marker and
            // the count+list are read by the instruction handler
            // (disasm_select_inst, disasm_init_yregs, ...). We consume
            // the count+list here instead: every list-bearing
            // instruction emits exactly `{z,1},{u,Len},Args...` at this
            // position, and our decoder always carries full context
            // (OTP's `decode_arg/1` does not, which is the only reason
            // it defers to the instruction layer). The wire is consumed
            // identically; the difference is purely where the loop
            // lives. See beam_disasm.erl decode_z_tagged (N==1) and the
            // disasm_*_inst handlers.
            1 => {
                let count = self.decode_nested_u()?;
                let mut items = Vec::with_capacity(count.min(64) as usize);
                for _ in 0..count {
                    items.push(self.decode_operand()?);
                }
                Ok(Operand::List(items))
            }
            // z=2: fp register (nested `u`). decode_fr.
            2 => {
                let raw = self.decode_nested_u()?;
                let reg = u32::try_from(raw).map_err(|_| DisasmError::IntegerTooWide {
                    byte_len: 8,
                    offset: start,
                })?;
                Ok(Operand::FloatReg(reg))
            }
            // z=3: allocation list. decode_alloc_list.
            3 => self.decode_alloc_list(),
            // z=4: literal index (nested `u`), resolved against LitT.
            4 => {
                let index = self.decode_nested_u()?;
                self.resolve_literal(index)
            }
            // z=5: type-annotated register. decode_tr: a nested register
            // operand, then a nested `u` type index resolved via Type.
            5 => {
                let reg = self.decode_operand()?;
                let raw = self.decode_nested_u()?;
                let type_index = u32::try_from(raw).map_err(|_| DisasmError::IntegerTooWide {
                    byte_len: 8,
                    offset: start,
                })?;
                let typ = self
                    .types
                    .get(type_index as usize)
                    .cloned()
                    .ok_or(DisasmError::TypeIndexOutOfRange { index: type_index })?;
                Ok(Operand::TypedReg {
                    reg: Box::new(reg),
                    type_index,
                    typ,
                })
            }
            other => Err(DisasmError::InvalidExtendedTag {
                sub: other,
                offset: start,
            }),
        }
    }

    /// Resolve a `z=4` literal index against the `LitT` table.
    fn resolve_literal(&self, index: u64) -> Result<Operand, DisasmError> {
        let idx = usize::try_from(index)
            .ok()
            .filter(|&i| i < self.literals.len())
            .ok_or(DisasmError::LiteralIndexOutOfRange { index })?;
        Ok(Operand::Literal(self.literals[idx].clone()))
    }

    fn decode_alloc_list(&mut self) -> Result<Operand, DisasmError> {
        let n = self.decode_nested_u()?;
        let mut entries = Vec::with_capacity(n.min(64) as usize);
        for _ in 0..n {
            let offset = self.pos;
            let kind_raw = self.decode_nested_u()?;
            let value = self.decode_nested_u()?;
            let kind = match kind_raw {
                0 => AllocKind::Words,
                1 => AllocKind::Floats,
                2 => AllocKind::Funs,
                other => {
                    return Err(DisasmError::InvalidExtendedTag {
                        sub: u8::try_from(other).unwrap_or(u8::MAX),
                        offset,
                    });
                }
            };
            entries.push(Alloc { kind, value });
        }
        Ok(Operand::AllocList(entries))
    }

    /// Decode a nested operand that the encoding guarantees is a `u`
    /// tag, returning its value. Mirrors the `{u,N}` matches in
    /// `beam_disasm.erl` (`decode_fr`, `decode_alloc_list`, the
    /// `z=1`/`z=4`/`z=5` sub-decoders, and `decode_int_length`). A
    /// non-`u` tag here is a malformed stream.
    fn decode_nested_u(&mut self) -> Result<u64, DisasmError> {
        let start = self.pos;
        let b = self.next_byte()?;
        let tag = b & 0b111;
        if tag != 0 {
            return Err(DisasmError::InvalidExtendedTag {
                sub: tag,
                offset: start,
            });
        }
        self.decode_int(0, b, start)?.into_u64(start)
    }

    /// Decode the integer magnitude that follows a tag byte. Mirrors
    /// `decode_int` / `decode_int_length`. `tag` selects sign handling
    /// (`i` may be two's-complement negative).
    fn decode_int(&mut self, tag: u8, b: u8, start: usize) -> Result<IntValue<'a>, DisasmError> {
        if b & 0x08 == 0 {
            // 4-bit value in the high nibble: NNNN:0:TTT.
            return Ok(IntValue::Small((b >> 4) as u64));
        }
        if b & 0x10 == 0 {
            // 11-bit value: NNN:01:TTT, NNNNNNNN.
            let next = self.next_byte()?;
            let val = (((b & 0xE0) as u64) << 3) | next as u64;
            return Ok(IntValue::Small(val));
        }
        // Multi-byte. `n = b >> 5`; n<7 => n+2 value bytes follow,
        // n==7 => a nested `u` gives len, then len+9 value bytes.
        let n = (b >> 5) as usize;
        let byte_len = if n < 7 {
            n + 2
        } else {
            let extra = self.decode_nested_u()?;
            usize::try_from(extra)
                .ok()
                .and_then(|e| e.checked_add(9))
                .ok_or(DisasmError::IntegerTooWide {
                    byte_len: usize::MAX,
                    offset: start,
                })?
        };
        let value_bytes = self.take(byte_len)?;
        let negative = tag == 1 && (value_bytes[0] & 0x80) != 0;
        Ok(IntValue::Wide {
            bytes: value_bytes,
            negative,
        })
    }
}

/// An intermediate integer magnitude that may exceed the inline range.
enum IntValue<'a> {
    Small(u64),
    Wide { bytes: &'a [u8], negative: bool },
}

impl IntValue<'_> {
    /// `u`-tag magnitude as `u64`, erroring when it cannot fit.
    ///
    /// `u` operands name counts / arities / table indices, which never
    /// legitimately exceed `u64`; truncating would fabricate a value, so
    /// an over-wide `u` is a typed error (unlike the `i` tag, which
    /// spills to [`Operand::BigInteger`]).
    fn magnitude_u64(bytes: &[u8], offset: usize) -> Result<u64, DisasmError> {
        Self::be_magnitude_to_u64(bytes).ok_or(DisasmError::IntegerTooWide {
            byte_len: bytes.len(),
            offset,
        })
    }

    fn into_u64(self, offset: usize) -> Result<u64, DisasmError> {
        match self {
            IntValue::Small(v) => Ok(v),
            IntValue::Wide { bytes, .. } => Self::magnitude_u64(bytes, offset),
        }
    }

    fn into_u32(self, offset: usize) -> Result<u32, DisasmError> {
        let v = self.into_u64(offset)?;
        u32::try_from(v).map_err(|_| DisasmError::IntegerTooWide {
            byte_len: 8,
            offset,
        })
    }

    /// Convert an `i`-tag magnitude into the typed integer operand.
    ///
    /// The compact-term `i` encoding is arbitrary precision: `beam_asm:
    /// encode/2` emits any integer inline (`to_bytes` /
    /// `negative_to_bytes`) and `beam_disasm:decode_int` reconstructs it
    /// (`build_arg` / `decode_negative`), so a value beyond `i64` is a
    /// legitimate operand, not corruption. Values inside `i64` stay
    /// [`Operand::Integer`]; the spill becomes [`Operand::BigInteger`]
    /// carrying the canonical [`BigInt`] wire shape. Never errors: the
    /// value is always representable, in one variant or the other.
    fn into_integer_operand(self) -> Operand {
        match self {
            // 4-bit / 11-bit encodings cap at 2047, always positive and
            // inside i64.
            IntValue::Small(v) => Operand::Integer(v as i64),
            // Positive `i`: the value bytes are the big-endian magnitude
            // (possibly with leading zero padding from the n==7 path).
            IntValue::Wide {
                bytes,
                negative: false,
            } => match Self::be_magnitude_to_u64(bytes) {
                Some(v) if v <= i64::MAX as u64 => Operand::Integer(v as i64),
                _ => Operand::BigInteger(be_bytes_to_bigint(Sign::Positive, bytes)),
            },
            // Negative `i`: two's complement over the *full* declared byte
            // width (`decode_negative(N, Len)` in beam_disasm.erl uses the
            // declared Len, since the high bytes are 0xFF sign extension,
            // not zero padding). The absolute value is `2^(8*len) - N`,
            // which equals the two's-complement negation `(~N) + 1`. The
            // variant is chosen by the *magnitude*, not the byte width: a
            // redundantly-wide encoding of a small negative (e.g. 9 bytes
            // of 0xFF == -1) still fits `i64` and must stay `Integer`, so
            // it matches the actual integer `beam_disasm` reconstructs.
            IntValue::Wide {
                bytes,
                negative: true,
            } => match Self::be_twos_complement_to_i64(bytes) {
                Some(value) => Operand::Integer(value),
                None => {
                    let magnitude = twos_complement_magnitude_be(bytes);
                    Operand::BigInteger(be_bytes_to_bigint(Sign::Negative, &magnitude))
                }
            },
        }
    }

    /// Interpret big-endian `bytes` as an unsigned magnitude, returning
    /// `None` when the *significant* bytes exceed `u64`.
    ///
    /// The `n==7` encoding path always emits at least 9 bytes, but the
    /// high bytes may be zero padding (a 9-byte encoding of a value that
    /// fits `u64`), so leading zeros are skipped before the width check.
    fn be_magnitude_to_u64(bytes: &[u8]) -> Option<u64> {
        let significant = bytes.iter().skip_while(|&&b| b == 0).count();
        if significant > 8 {
            return None;
        }
        let mut v: u64 = 0;
        for &byte in bytes.iter().skip(bytes.len() - significant) {
            v = (v << 8) | byte as u64;
        }
        Some(v)
    }

    /// Interpret a negative big-endian two's-complement value as `i64`.
    ///
    /// Redundant `0xff` sign-extension bytes are ignored, so wide encodings
    /// of small negatives stay on the scalar path.
    fn be_twos_complement_to_i64(mut bytes: &[u8]) -> Option<i64> {
        while bytes.len() > 1 && bytes[0] == 0xff && bytes[1] & 0x80 != 0 {
            bytes = &bytes[1..];
        }
        if bytes.len() > 8 {
            return None;
        }
        let mut value = u64::MAX;
        for &byte in bytes {
            value = (value << 8) | u64::from(byte);
        }
        Some(value as i64)
    }
}

/// Build the canonical [`BigInt`] wire shape from a big-endian magnitude.
///
/// `erly-etf`'s `BigInt::digits` are little-endian base-256, so the
/// big-endian wire bytes are reversed; leading-zero (i.e. trailing,
/// post-reversal) digits are trimmed so the value is canonical.
fn be_bytes_to_bigint(sign: Sign, be_magnitude: &[u8]) -> BigInt {
    let mut digits: Vec<u8> = be_magnitude.iter().rev().copied().collect();
    while digits.last() == Some(&0) {
        digits.pop();
    }
    BigInt { sign, digits }
}

/// Magnitude of a negative two's-complement big-endian integer.
///
/// Given the declared-width value bytes of a negative `i` operand
/// (`F > 127`), the absolute value is `2^(8*len) - N`, which equals the
/// two's-complement negation `(~N) + 1`. Returns the big-endian
/// magnitude bytes.
fn twos_complement_magnitude_be(be_bytes: &[u8]) -> Vec<u8> {
    let mut mag: Vec<u8> = be_bytes.iter().map(|&b| !b).collect();
    // Add one, propagating carry from the least-significant (last) byte.
    for byte in mag.iter_mut().rev() {
        let (next, carry) = byte.overflowing_add(1);
        *byte = next;
        if !carry {
            break;
        }
    }
    mag
}

#[cfg(test)]
mod tests {
    //! White-box tests for the compact-term operand decoder. The size
    //! encodings and extended tags are exercised on constructed bytes;
    //! the real-`.beam` smoke test and the (separate) differential
    //! oracle pin them against an actual compiler.
    //!
    //! Encoding reference (`decode_int` in beam_disasm.erl):
    //!   - 4-bit:    `NNNN:0:TTT`         (one byte)
    //!   - 11-bit:   `NNN:01:TTT, B1`     (two bytes)
    //!   - n+2 byte: `nnn:11:TTT, B...`   (n = 0..6, nnn>>5)
    //!   - nested:   `111:11:TTT, <u len>, B...`
    //!
    //! The binary literals here are grouped to mirror the BEAM bit
    //! layout (e.g. `0b0001_0_111` = sub-tag 1, bit-3 clear, tag z),
    //! which reads against `beam_disasm.erl` better than uniform
    //! 4-bit groups; the byte-grouping lint is suppressed for that.
    #![allow(clippy::unusual_byte_groupings)]

    use super::*;
    use std::str::FromStr;

    fn cursor<'a>(bytes: &'a [u8], atoms: &'a [Atom], lits: &'a [Term]) -> Cursor<'a> {
        Cursor::new(bytes, atoms, lits, &[])
    }

    fn integer_type() -> BeamType {
        BeamType {
            kinds: vec![crate::types::BeamTypeKind::Integer],
            numeric_range: None,
            bitstring_unit: None,
        }
    }

    fn decode_one(bytes: &[u8]) -> Operand {
        let mut c = cursor(bytes, &[], &[]);
        c.decode_operand().expect("operand should decode")
    }

    // Build a tag byte for a 4-bit value: NNNN:0:TTT.
    fn tag4(tag: u8, val: u8) -> u8 {
        (val << 4) | tag
    }

    #[test]
    fn four_bit_u_value_is_one_byte() {
        // u=0, value 5: 0101_0_000.
        assert_eq!(decode_one(&[tag4(0, 5)]), Operand::U(5));
    }

    #[test]
    fn four_bit_x_register() {
        // x=3, value 0: {x,0}.
        assert_eq!(decode_one(&[tag4(3, 0)]), Operand::XReg(0));
    }

    #[test]
    fn four_bit_label_zero_is_no_fail_sentinel() {
        // f=5, value 0.
        assert_eq!(decode_one(&[tag4(5, 0)]), Operand::Label(0));
    }

    #[test]
    fn eleven_bit_u_value_is_two_bytes() {
        // u=0, value 1000 = beam_asm:encode(1,1000) shape [105,232]
        // but for tag u: first byte NNN:01:000 with next byte.
        // 1000 = 0b011_1110_1000. High 3 bits (0b011) go into bits 5-7,
        // low 8 bits (0xE8) into the next byte.
        let b0 = ((0b011u8) << 5) | 0b0_1000; // NNN=011, 01, TTT=000
        let b1 = 0xE8;
        assert_eq!(decode_one(&[b0, b1]), Operand::U(1000));
    }

    #[test]
    fn eleven_bit_boundary_2047() {
        // Max 11-bit value.
        let val: u64 = 2047;
        let b0 = (((val >> 8) as u8) << 5) | 0b0_1000;
        let b1 = (val & 0xFF) as u8;
        assert_eq!(decode_one(&[b0, b1]), Operand::U(2047));
    }

    #[test]
    fn multi_byte_n_less_than_7() {
        // u=0, n=0 => n+2 = 2 value bytes follow. First byte: nnn=000,
        // bits 3+4 set => 0b000_11_000.
        let b0 = 0b000_11_000;
        // value 0x0102 = 258 over 2 bytes big-endian.
        assert_eq!(decode_one(&[b0, 0x01, 0x02]), Operand::U(258));
    }

    #[test]
    fn multi_byte_n_equals_7_nested_length() {
        // u=0, n=7 => read a nested `u` giving len, then len+9 bytes.
        // First byte: nnn=111, bits 3+4 set => 0b111_11_000.
        let b0 = 0b111_11_000;
        // Nested u length 0 (4-bit u value 0): tag byte 0x00 => len 0,
        // so 0+9 = 9 value bytes follow. Encode 9-byte value 1.
        let nested_len = tag4(0, 0); // u, value 0
        let mut bytes = vec![b0, nested_len];
        bytes.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 1]); // 9 bytes = 1
        assert_eq!(decode_one(&bytes), Operand::U(1));
    }

    #[test]
    fn negative_inline_integer_two_complement() {
        // i=1, multi-byte n=0 (2 bytes), value 0xFFFF with high bit set
        // => -1 over two bytes (0xFFFF - 0x10000).
        let b0 = 0b000_11_001; // tag i=1, n=0, bits 3+4 set
        assert_eq!(decode_one(&[b0, 0xFF, 0xFF]), Operand::Integer(-1));
    }

    #[test]
    fn positive_inline_integer() {
        // i=1, 4-bit value 7.
        assert_eq!(decode_one(&[tag4(1, 7)]), Operand::Integer(7));
    }

    #[test]
    fn positive_inline_integer_beyond_i64_is_bigint() {
        // i=1, multi-byte n=7 nested length 0 => 9 value bytes. Encode
        // 2^64 = 0x01 followed by eight 0x00, which exceeds i64 (and
        // u64). Expect a positive BigInt, not a typed error.
        let b0 = 0b111_11_001; // tag i=1, n=7
        let nested_len = tag4(0, 0); // u, value 0 => 0+9 = 9 bytes
        let mut bytes = vec![b0, nested_len];
        bytes.extend_from_slice(&[0x01, 0, 0, 0, 0, 0, 0, 0, 0]); // 2^64
        assert_eq!(
            decode_one(&bytes),
            Operand::BigInteger(BigInt {
                sign: Sign::Positive,
                // 2^64 little-endian: eight zero digits then 0x01.
                digits: vec![0, 0, 0, 0, 0, 0, 0, 0, 1],
            })
        );
    }

    #[test]
    fn positive_inline_integer_at_i64_max_stays_integer() {
        // i=1, n=7, 9 value bytes encoding i64::MAX (0x7FFF...FF over the
        // low 8 bytes, high byte 0). Must stay Operand::Integer, not spill
        // to BigInteger -- the variant boundary is exactly i64::MAX.
        let b0 = 0b111_11_001;
        let nested_len = tag4(0, 0);
        let mut bytes = vec![b0, nested_len, 0x00];
        bytes.extend_from_slice(&i64::MAX.to_be_bytes());
        assert_eq!(decode_one(&bytes), Operand::Integer(i64::MAX));
    }

    #[test]
    fn redundantly_wide_negative_minus_one_stays_integer() {
        // i=1, n=7, 9 value bytes all 0xFF: a wastefully-wide encoding of
        // -1. The variant is chosen by magnitude, not byte width, so this
        // must stay Operand::Integer(-1) -- matching the integer
        // beam_disasm reconstructs -- not spill to a BigInteger.
        let b0 = 0b111_11_001;
        let nested_len = tag4(0, 0);
        let mut bytes = vec![b0, nested_len];
        bytes.extend_from_slice(&[0xFF; 9]);
        assert_eq!(decode_one(&bytes), Operand::Integer(-1));
    }

    #[test]
    fn negative_i64_min_stays_integer() {
        // i=1, n=7, 9 value bytes: 0xFF (sign extension) then 0x80,0*7 =
        // i64::MIN. The magnitude is exactly 2^63 (== i64::MIN.abs()), the
        // boundary that still fits i64.
        let b0 = 0b111_11_001;
        let nested_len = tag4(0, 0);
        let mut bytes = vec![b0, nested_len, 0xFF, 0x80];
        bytes.extend_from_slice(&[0; 7]);
        assert_eq!(decode_one(&bytes), Operand::Integer(i64::MIN));
    }

    #[test]
    fn negative_inline_integer_beyond_i64_is_bigint() {
        // i=1, n=7, 9 value bytes, all 0xFF except a leading 0x80 sign
        // byte: two's complement of a value whose magnitude is 2^71 (well
        // beyond i64). High bit set => negative. Expect a negative
        // BigInt carrying the magnitude, not a typed error.
        //
        // Bytes 0x80,0x00*8 as a 9-byte two's-complement integer:
        // magnitude = 2^72 - 0x80<<64 = 2^72 - 2^71 = 2^71.
        let b0 = 0b111_11_001;
        let nested_len = tag4(0, 0);
        let mut bytes = vec![b0, nested_len, 0x80];
        bytes.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]); // eight zero bytes
        // 2^71 little-endian base-256: digit index 8 (byte 8*8=64 .. ) ->
        // 2^71 = 0x80 << 64, i.e. digits[8] = 0x80.
        assert_eq!(
            decode_one(&bytes),
            Operand::BigInteger(BigInt {
                sign: Sign::Negative,
                digits: vec![0, 0, 0, 0, 0, 0, 0, 0, 0x80],
            })
        );
    }

    #[test]
    fn atom_index_zero_is_nil() {
        // a=2, value 0 => nil atom.
        assert_eq!(decode_one(&[tag4(2, 0)]), Operand::Atom(None));
    }

    #[test]
    fn atom_index_resolves_against_table() {
        let atoms = vec![
            Atom::from_str("first").unwrap(),
            Atom::from_str("second").unwrap(),
        ];
        // a=2, value 2 => 1-based index 2 => "second".
        let bytes = [tag4(2, 2)];
        let mut c = cursor(&bytes, &atoms, &[]);
        assert_eq!(
            c.decode_operand().unwrap(),
            Operand::Atom(Some(Atom::from_str("second").unwrap()))
        );
    }

    #[test]
    fn extended_float_eight_bytes() {
        // z=7 tag, sub=0 (float): 0b0000_0_111. Then 8 BE bytes of 1.5.
        let b0 = 0b0000_0_111;
        let mut bytes = vec![b0];
        bytes.extend_from_slice(&1.5f64.to_be_bytes());
        assert_eq!(decode_one(&bytes), Operand::Float(1.5));
    }

    #[test]
    fn extended_fp_register() {
        // z sub=2 (fr): 0b0010_0_111. Then nested u value 3.
        let b0 = 0b0010_0_111;
        assert_eq!(decode_one(&[b0, tag4(0, 3)]), Operand::FloatReg(3));
    }

    #[test]
    fn extended_list_consumes_count_and_elements() {
        // z sub=1 (list): 0b0001_0_111. Then nested u count 2, then two
        // u operands. This is the inline-list handling that mirrors
        // beam_disasm's instruction-level {z,1},{u,Len},Args read.
        let b0 = 0b0001_0_111;
        let bytes = [b0, tag4(0, 2), tag4(0, 9), tag4(0, 8)];
        assert_eq!(
            decode_one(&bytes),
            Operand::List(vec![Operand::U(9), Operand::U(8)])
        );
    }

    #[test]
    fn extended_alloc_list() {
        // z sub=3 (alloc list): 0b0011_0_111. Nested u count 1, then a
        // (kind=0 words, value=5) pair.
        let b0 = 0b0011_0_111;
        let bytes = [b0, tag4(0, 1), tag4(0, 0), tag4(0, 5)];
        assert_eq!(
            decode_one(&bytes),
            Operand::AllocList(vec![Alloc {
                kind: AllocKind::Words,
                value: 5
            }])
        );
    }

    #[test]
    fn extended_literal_resolves_against_table() {
        let lits = vec![Term::SmallInteger(42), Term::Nil];
        // z sub=4 (literal): 0b0100_0_111. Nested u index 1 => Term::Nil.
        let b0 = 0b0100_0_111;
        let bytes = [b0, tag4(0, 1)];
        let mut c = cursor(&bytes, &[], &lits);
        assert_eq!(c.decode_operand().unwrap(), Operand::Literal(Term::Nil));
    }

    #[test]
    fn extended_typed_register_carries_raw_index() {
        // z sub=5 (typed reg): 0b0101_0_111. Nested register (x,0) then
        // nested u type index 0.
        let b0 = 0b0101_0_111;
        let bytes = [b0, tag4(3, 0), tag4(0, 0)];
        let types = vec![integer_type()];
        let mut c = Cursor::new(&bytes, &[], &[], &types);
        assert_eq!(
            c.decode_operand().unwrap(),
            Operand::TypedReg {
                reg: Box::new(Operand::XReg(0)),
                type_index: 0,
                typ: integer_type(),
            }
        );
    }

    #[test]
    fn extended_typed_register_index_out_of_range_is_typed_error() {
        let b0 = 0b0101_0_111;
        let bytes = [b0, tag4(3, 0), tag4(0, 0)];
        let mut c = cursor(&bytes, &[], &[]);
        assert!(matches!(
            c.decode_operand(),
            Err(DisasmError::TypeIndexOutOfRange { index: 0 })
        ));
    }

    #[test]
    fn invalid_extended_tag_is_typed_error() {
        // z sub=6: 0b0110_0_111. Unknown extended tag.
        let b0 = 0b0110_0_111;
        let bytes = [b0];
        let mut c = cursor(&bytes, &[], &[]);
        assert!(matches!(
            c.decode_operand(),
            Err(DisasmError::InvalidExtendedTag { sub: 6, .. })
        ));
    }

    #[test]
    fn malformed_extended_tag_bit3_set() {
        // z tag with bit 3 (0x08) set: the extended tags are single-byte
        // markers, so this is malformed. 0b0000_1_111.
        let b0 = 0b0000_1_111;
        let bytes = [b0];
        let mut c = cursor(&bytes, &[], &[]);
        assert!(matches!(
            c.decode_operand(),
            Err(DisasmError::MalformedExtendedTag { .. })
        ));
    }

    #[test]
    fn truncated_mid_operand_is_typed_error() {
        // 11-bit form promised a second byte that is missing.
        let b0 = ((0b011u8) << 5) | 0b0_1000;
        let bytes = [b0];
        let mut c = cursor(&bytes, &[], &[]);
        assert!(matches!(
            c.decode_operand(),
            Err(DisasmError::Truncated { .. })
        ));
    }

    #[test]
    fn integer_wider_than_64_bits_is_typed_error() {
        // u=0, n=7 nested length giving 0 => 9 value bytes; but supply a
        // 9-byte magnitude that overflows u64 (more than 8 nonzero
        // bytes). 9 bytes all 0xFF is > u64::MAX.
        let b0 = 0b111_11_000;
        let mut bytes = vec![b0, tag4(0, 0)];
        bytes.extend_from_slice(&[0xFF; 9]);
        let mut c = cursor(&bytes, &[], &[]);
        assert!(matches!(
            c.decode_operand(),
            Err(DisasmError::IntegerTooWide { .. })
        ));
    }

    #[test]
    fn atom_index_out_of_range_is_typed_error() {
        // a=2, value 5, but the atom table has only 1 entry.
        let atoms = vec![Atom::from_str("only").unwrap()];
        let bytes = [tag4(2, 5)];
        let mut c = cursor(&bytes, &atoms, &[]);
        assert!(matches!(
            c.decode_operand(),
            Err(DisasmError::AtomIndexOutOfRange { index: 5 })
        ));
    }

    #[test]
    fn literal_index_out_of_range_is_typed_error() {
        let lits = vec![Term::Nil];
        let b0 = 0b0100_0_111; // z sub=4 literal
        let bytes = [b0, tag4(0, 5)];
        let mut c = cursor(&bytes, &[], &lits);
        assert!(matches!(
            c.decode_operand(),
            Err(DisasmError::LiteralIndexOutOfRange { index: 5 })
        ));
    }
}
