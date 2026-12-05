//! The compact-term operand decoder.
//!
//! BEAM operands use a self-describing compact encoding (see
//! `beam_disasm.erl` `decode_arg` / `decode_int` / `decode_z_tagged`).
//! This module decodes one operand at a time from a byte cursor; the
//! instruction layer just asks for `arity` operands in a row.
//!
//! Inline forms (integers, registers, labels, `z=0` floats,
//! fp-registers, alloc-lists, operand lists) decode directly from the
//! byte stream. The decoder also carries the module's atom, literal and
//! type tables, so the table lookups that need no opcode knowledge
//! (`a`-tag atoms, `z=4` literals, `z=5` type annotations) complete in
//! this same pass. The *positional* resolutions that need opcode
//! knowledge (import / string / lambda indices) stay [`Operand::U`]
//! here and are upgraded by the per-opcode resolve pass (see
//! `resolve.rs`).
//!
//! Tag numbering (`beam_opcodes.hrl`): u=0, i=1, a=2, x=3, y=4, f=5,
//! h=6, z=7.

use erly_etf::{BigInt, Sign, Term};
use erly_symbols::Atom;

use super::error::DisasmError;
use super::types::{BeamType, TypeTable};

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
    /// `u` tag: untagged unsigned whose value exceeds [`u64`].
    ///
    /// The compact-term `u` encoding is arbitrary precision, and the OTP
    /// compiler does emit values past a machine word: a bit size in a
    /// `bs_match` command list comes straight from the source pattern, so
    /// `<<_:8, _:16#1_0000_0000_0000_0000>>` yields
    /// `{ensure_exactly, 2^64 + 8}` (`bs_match_tail_SUITE:huge_tail_3/1`).
    ///
    /// C BEAM handles this by retagging such an operand `TAG_o`
    /// ("overflow", `beam_file.c` `beamreader_read_tagged`: "Integers
    /// (TAG_i) are the only values allowed to be negative or larger than
    /// a word"), carrying it valueless through
    /// `beamcodereader_read_next`, and letting the opcode transformation
    /// decide -- `bs_test_tail2 Fail=f _Ms=xy o => jump Fail` in
    /// `ops.tab` turns an unsatisfiable tail size into an unconditional
    /// branch to the fail label. `beam_disasm.erl` keeps the number
    /// instead, printing `{ensure_exactly, 18446744073709551624}`.
    ///
    /// This variant follows `beam_disasm.erl` and keeps the value, as the
    /// canonical [`BigInt`] wire shape; consumers that need a machine
    /// word match `U` for the common case and decide for themselves what
    /// an out-of-word value means at the position they are reading.
    /// Rejecting the operand here would make a module C BEAM loads
    /// unloadable.
    UOverflow(BigInt),
    /// `i` tag: inline signed integer literal that fits [`i64`].
    Integer(i64),
    /// `i` tag: inline signed integer literal whose full-precision value
    /// exceeds [`i64`]. The compact-term `i` encoding can carry any
    /// precision (`beam_asm:encode/2` writes it via `to_bytes` /
    /// `negative_to_bytes`; `beam_disasm:decode_int` reconstructs it via
    /// `build_arg` / `decode_negative`). The current compiler emits
    /// integers inline only while their magnitude is below `2^128` and
    /// moves larger ones to the literal table (`beam_asm:encode_arg/2`),
    /// so values in `i64..2^128` occur in compiler output, and a value
    /// beyond that is still a legitimate encoding, not corruption. It is
    /// carried as the canonical [`BigInt`] wire shape (sign + little-
    /// endian base-256 digits) rather than truncated. Values that fit
    /// `i64` always stay [`Operand::Integer`]; this variant only appears
    /// past that range, so callers can match `Integer` for the common
    /// case and `BigInteger` for the spill.
    BigInteger(BigInt),
    /// `a` tag: atom-table reference, resolved to its [`Atom`].
    /// `None` is index 0, which names no atom: the compiler encodes the
    /// empty list `[]` (nil) this way.
    Atom(Option<Atom>),
    /// `x` tag: X register.
    XReg(u32),
    /// `y` tag: Y register.
    YReg(u32),
    /// `f` tag: code label. 0 is the "no fail label" sentinel.
    Label(u32),
    /// `h` tag: character operand, carried as the raw unsigned value.
    /// Not checked to be a Unicode scalar value.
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
    /// `z=4`: literal-table reference, retaining its exact table index
    /// alongside the resolved [`Term`].
    Literal {
        /// Zero-based index into the module's `LitT` table.
        index: LiteralIndex,
        /// Term resolved from the indexed `LitT` entry.
        value: Term,
    },
    /// `z=5`: type-annotated register. The annotation is resolved
    /// through the `Type` chunk while retaining the raw table index.
    TypedReg {
        /// The annotated register as decoded. The compiler emits an
        /// `x` or `y` register here, and the OTP loader accepts only
        /// those; this tooling view does not enforce that.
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

/// Module-relative zero-based index into a `LitT` table.
///
/// The index identifies the source table entry independently of the resolved
/// term's value. Two equal terms at different positions therefore retain
/// distinct indices. It carries no module identity on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LiteralIndex(u32);

impl LiteralIndex {
    /// Construct an index from a decoded `LitT` ordinal.
    ///
    /// This does not validate that the index belongs to a particular table.
    /// [`disassemble`](crate::disasm::disassemble) performs that membership check
    /// before constructing decoded operands.
    pub const fn new(index: u32) -> Self {
        Self(index)
    }

    /// Return the zero-based `LitT` ordinal.
    pub const fn get(self) -> u32 {
        self.0
    }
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
    /// Compiler-assigned lambda index stored in the `FunT` entry.
    pub index: u32,
    /// Zero-based position of this entry in the `FunT` table.
    pub old_index: u32,
    /// Number of free variables captured.
    pub num_free: u32,
    /// Compiler-assigned uniqueness tag (`OldUniq`).
    pub old_uniq: u32,
}

/// A forward cursor over the opcode byte stream, carrying the tables
/// the table-only resolutions need.
///
/// Offsets are relative to the start of the slice the caller passes to
/// [`Cursor::new`]. For `Code` that is the opcode stream after the
/// sub-header, so error offsets count from the first instruction; other
/// callers (such as the `DbgB` validator) pass their own payload slice.
pub(crate) struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
    atoms: &'a [Atom],
    literals: &'a [Term],
    types: TypeTable<'a>,
    /// Current operand nesting depth, charged once per recursive
    /// operand decode (`decode_operand`) and per nested-unsigned read
    /// (`decode_nested_u`).
    depth: u32,
}

/// Maximum operand nesting the decoder descends through. Compiler
/// output nests operands at most a handful of levels (operand lists
/// inside typed registers inside lists); anything past this bound is
/// corrupt input whose only remaining effect would be unbounded
/// recursion.
const MAX_OPERAND_NESTING: u32 = 128;

/// A borrowed executable debug operand. Lists expose their count so the
/// record validator consumes each operand once without constructing an AST.
#[derive(Clone, Copy)]
pub(crate) enum DebugOperand<'a> {
    U(u64),
    Integer,
    Atom(Option<&'a Atom>),
    Register,
    Literal { binary: bool },
    List(u64),
    Other,
}

impl<'a> Cursor<'a> {
    pub(crate) fn new(
        bytes: &'a [u8],
        atoms: &'a [Atom],
        literals: &'a [Term],
        types: TypeTable<'a>,
    ) -> Self {
        Cursor {
            bytes,
            pos: 0,
            atoms,
            literals,
            types,
            depth: 0,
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

    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8], DisasmError> {
        let remaining = self.bytes.len() - self.pos;
        if n > remaining {
            return Err(DisasmError::Truncated {
                offset: self.pos,
                needed: n - remaining,
            });
        }
        let slice = &self.bytes[self.pos..self.pos + n];
        self.pos += n;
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
        self.depth += 1;
        if self.depth > MAX_OPERAND_NESTING {
            return Err(DisasmError::OperandNestingTooDeep { offset: self.pos });
        }
        let start = self.pos;
        let b = self.next_byte()?;
        let tag = b & 0b111;
        let operand = match tag {
            7 => self.decode_z_tagged(b, start),
            _ => self
                .decode_int(tag, b, start)
                .and_then(|raw| self.tag_to_operand(tag, raw, start)),
        };
        self.depth -= 1;
        operand
    }

    /// Read one ERTS debug argument using the same compact integer reader.
    /// `labels` and `types` belong to the already validated selected module.
    pub(crate) fn decode_debug_operand(
        &mut self,
        labels: u32,
        types: Option<u32>,
    ) -> Result<DebugOperand<'a>, DisasmError> {
        let start = self.pos;
        let bad = || DisasmError::MalformedDebugChunk {
            what: "invalid compact debug operand",
            offset: start,
        };
        let byte = self.next_byte()?;
        let tag = byte & 7;
        if tag != 7 {
            let raw = self.decode_int(tag, byte, start)?;
            if tag == 1 {
                let small = match raw {
                    IntValue::Small(_) => true,
                    IntValue::Wide { bytes, negative } if bytes.len() <= 8 => {
                        let mut value = if negative { -1_i64 } else { 0 };
                        for b in bytes {
                            value = value.wrapping_shl(8) | i64::from(*b);
                        }
                        (-(1_i64 << 59)..(1_i64 << 59)).contains(&value)
                    }
                    _ => false,
                };
                if !small && let IntValue::Wide { bytes, negative } = raw {
                    // marshal_integer rejects a nonnormalized magnitude. For
                    // negatives, inspect the two leading magnitude bytes after
                    // two's-complement negation without allocating a bignum.
                    let mut carry = u16::from(negative);
                    let mut leading = [0_u8; 2];
                    for byte in bytes.iter().rev() {
                        let value = if negative {
                            u16::from(!byte) + carry
                        } else {
                            u16::from(*byte)
                        };
                        carry = value >> 8;
                        leading = [leading[1], value as u8];
                    }
                    if leading == [0, 0] {
                        return Err(bad());
                    }
                }
                return Ok(if small {
                    DebugOperand::Integer
                } else {
                    DebugOperand::Literal { binary: false }
                });
            }
            // ERTS keeps overflowing noninteger operands as TAG_o. They may
            // occur in an ignored record, but cannot satisfy a known role.
            let value = match raw.into_u64("debug operand", start) {
                Ok(value) if value <= i64::MAX as u64 => value,
                _ => return Ok(DebugOperand::Other),
            };
            return match tag {
                0 => Ok(DebugOperand::U(value)),
                2 if value == 0 => Ok(DebugOperand::Atom(None)),
                2 => usize::try_from(value - 1)
                    .ok()
                    .and_then(|index| self.atoms.get(index))
                    .map(|atom| DebugOperand::Atom(Some(atom)))
                    .ok_or_else(bad),
                3 | 4 if value < 1024 => Ok(DebugOperand::Register),
                5 if value == 0 || value < u64::from(labels) => Ok(DebugOperand::Other),
                _ => Err(bad()),
            };
        }
        let sub = self
            .decode_int(tag, byte, start)?
            .into_u64("debug extended tag", start)?;
        match sub {
            1 => Ok(DebugOperand::List(
                self.decode_debug_u("debug argument count")?,
            )),
            2 => {
                let register = self.decode_debug_u("debug floating register")?;
                if register >= 1024 {
                    return Err(bad());
                }
                Ok(DebugOperand::Other)
            }
            3 => {
                let count = self.decode_debug_u("debug allocation count")?;
                if count > 3 {
                    return Err(bad());
                }
                let mut words = 0_u64;
                for _ in 0..count {
                    let kind = self.decode_debug_u("debug allocation kind")?;
                    let number = self.decode_debug_u("debug allocation size")?;
                    // OTP's allocation-list fields have signed 32-bit bounds.
                    if kind > 2 || number > i32::MAX as u64 / 3 {
                        return Err(bad());
                    }
                    let factor = match kind {
                        0 => 1,
                        _ => 2,
                    };
                    words = words
                        .checked_add(number * factor)
                        .filter(|sum| *sum <= i32::MAX as u64)
                        .ok_or_else(bad)?;
                }
                Ok(DebugOperand::U(words))
            }
            4 => {
                let index = self.decode_debug_u("debug literal index")?;
                let literal = self
                    .literals
                    .get(usize::try_from(index).map_err(|_| bad())?)
                    .ok_or_else(bad)?;
                Ok(DebugOperand::Literal {
                    binary: matches!(literal, Term::Binary(_))
                        || matches!(literal, Term::BitBinary(bits) if bits.bits_in_last_byte() == 8),
                })
            }
            5 => {
                let register = self.next_byte()?;
                let tag = register & 7;
                if !matches!(tag, 3 | 4) {
                    return Err(bad());
                }
                let register = self
                    .decode_int(tag, register, start)?
                    .into_u64("debug typed register", start)?;
                let index = self.decode_debug_u("debug type index")?;
                if register > i64::MAX as u64
                    || types.is_some_and(|count| index >= u64::from(count))
                {
                    return Err(bad());
                }
                Ok(DebugOperand::Register)
            }
            _ => Err(bad()),
        }
    }

    fn decode_debug_u(&mut self, position: &'static str) -> Result<u64, DisasmError> {
        let start = self.pos;
        let value = self.decode_nested_u(position)?;
        if value > i64::MAX as u64 {
            return Err(DisasmError::MalformedDebugChunk {
                what: "overflowing unsigned operand",
                offset: start,
            });
        }
        Ok(value)
    }

    /// Convert a decoded `(tag, magnitude)` into the typed operand.
    fn tag_to_operand(
        &self,
        tag: u8,
        raw: IntValue<'_>,
        offset: usize,
    ) -> Result<Operand, DisasmError> {
        match tag {
            0 => Ok(raw.into_untagged_operand()),
            1 => Ok(raw.into_integer_operand()),
            2 => self.resolve_atom(raw.into_u64("atom-table index", offset)?),
            3 => Ok(Operand::XReg(raw.into_u32("X register number", offset)?)),
            4 => Ok(Operand::YReg(raw.into_u32("Y register number", offset)?)),
            5 => Ok(Operand::Label(raw.into_u32("label number", offset)?)),
            6 => Ok(Operand::Char(raw.into_u32("character codepoint", offset)?)),
            _ => unreachable!("tag_to_operand received z or out-of-range tag {tag}"),
        }
    }

    /// Resolve an `a`-tag atom index. Index 0 names no atom (the empty-list
    /// sentinel); nonzero indexes the 1-based atom table. Mirrors the
    /// `{a,0} -> nil` /
    /// `{a,I} -> {atom, lookup(I)}` split in `beam_disasm.erl`.
    fn resolve_atom(&self, index: u64) -> Result<Operand, DisasmError> {
        if index == 0 {
            return Ok(Operand::Atom(None));
        }
        let one_based = usize::try_from(index)
            .ok()
            .filter(|&i| i <= self.atoms.len())
            .ok_or(DisasmError::AtomIndexOutOfRange { index })?;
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
                let count = self.decode_nested_u("operand-list length")?;
                let mut items = Vec::with_capacity(count.min(64) as usize);
                for _ in 0..count {
                    items.push(self.decode_operand()?);
                }
                Ok(Operand::List(items))
            }
            // z=2: fp register (nested `u`). decode_fr.
            2 => {
                let raw = self.decode_nested_u("floating-point register number")?;
                let reg = narrow_u32(raw, "floating-point register number", start)?;
                Ok(Operand::FloatReg(reg))
            }
            // z=3: allocation list. decode_alloc_list.
            3 => self.decode_alloc_list(),
            // z=4: literal index (nested `u`), resolved against LitT.
            4 => {
                let index = self.decode_nested_u("literal-table index")?;
                self.resolve_literal(index)
            }
            // z=5: type-annotated register. decode_tr: a nested register
            // operand, then a nested `u` type index resolved via Type.
            5 => {
                let reg = self.decode_operand()?;
                let raw = self.decode_nested_u("type-table index")?;
                let type_index = narrow_u32(raw, "type-table index", start)?;
                let typ = self
                    .types
                    .get(type_index)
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
        let literal_index = u32::try_from(index)
            .map(LiteralIndex::new)
            .map_err(|_| DisasmError::LiteralIndexOutOfRange { index })?;
        Ok(Operand::Literal {
            index: literal_index,
            value: self.literals[idx].clone(),
        })
    }

    fn decode_alloc_list(&mut self) -> Result<Operand, DisasmError> {
        let n = self.decode_nested_u("allocation-list length")?;
        let mut entries = Vec::with_capacity(n.min(64) as usize);
        for _ in 0..n {
            let offset = self.pos;
            let kind_raw = self.decode_nested_u("allocation-list entry kind")?;
            let value = self.decode_nested_u("allocation-list entry count")?;
            let kind = match kind_raw {
                0 => AllocKind::Words,
                1 => AllocKind::Floats,
                2 => AllocKind::Funs,
                other => {
                    return Err(DisasmError::InvalidAllocKind {
                        kind: other,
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
    ///
    /// Unlike a top-level `u` operand, a nested one always names a
    /// length, a table index, or a register number, so a value past
    /// [`u64`] is corruption rather than a legitimate wide operand:
    /// `position` names what the value was going to be used for so the
    /// error points at that, not at the decoder.
    fn decode_nested_u(&mut self, position: &'static str) -> Result<u64, DisasmError> {
        // Charge the shared nesting budget: this covers both the operand
        // recursion above and the extended-integer length cycle here
        // (`decode_int` n==7 re-enters this reader for its length).
        self.depth += 1;
        if self.depth > MAX_OPERAND_NESTING {
            return Err(DisasmError::OperandNestingTooDeep { offset: self.pos });
        }
        let start = self.pos;
        let b = self.next_byte()?;
        let tag = b & 0b111;
        let out = if tag != 0 {
            Err(DisasmError::NestedTagMismatch { tag, offset: start })
        } else {
            self.decode_int(0, b, start)
                .and_then(|raw| raw.into_u64(position, start))
        };
        self.depth -= 1;
        out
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
            let extra = self.decode_nested_u("extended-integer length")?;
            usize::try_from(extra)
                .ok()
                .and_then(|e| e.checked_add(9))
                .ok_or(DisasmError::IntegerTooWide {
                    position: "extended-integer length",
                    width_bits: usize::BITS,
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
#[derive(Clone, Copy)]
enum IntValue<'a> {
    Small(u64),
    Wide { bytes: &'a [u8], negative: bool },
}

impl IntValue<'_> {
    /// Magnitude as `u64` for a position that can only hold a machine
    /// word: an atom-table index, a register number, a label, or one of
    /// the nested lengths and indices inside an extended tag. Truncating
    /// would fabricate a value, so an over-wide value is a typed error
    /// naming `position`.
    ///
    /// A top-level `u` operand does *not* come here -- it goes through
    /// [`IntValue::into_untagged_operand`], which spills past `u64` the
    /// same way the `i` tag spills past `i64`.
    fn into_u64(self, position: &'static str, offset: usize) -> Result<u64, DisasmError> {
        match self {
            IntValue::Small(v) => Ok(v),
            IntValue::Wide { bytes, .. } => {
                Self::be_magnitude_to_u64(bytes).ok_or(DisasmError::IntegerTooWide {
                    position,
                    width_bits: u64::BITS,
                    offset,
                })
            }
        }
    }

    fn into_u32(self, position: &'static str, offset: usize) -> Result<u32, DisasmError> {
        let v = self.into_u64(position, offset)?;
        narrow_u32(v, position, offset)
    }

    /// Convert a `u`-tag magnitude into the typed untagged operand.
    ///
    /// The compact-term `u` encoding is arbitrary precision, and the OTP
    /// compiler emits values past a machine word in `bs_match` bit-size
    /// positions, so a wide `u` is a legitimate operand rather than
    /// corruption. Values inside `u64` stay [`Operand::U`]; the spill
    /// becomes [`Operand::UOverflow`] carrying the canonical [`BigInt`]
    /// wire shape. Never errors: the value is always representable, in
    /// one variant or the other. See [`Operand::UOverflow`] for how C
    /// BEAM handles the same operand.
    fn into_untagged_operand(self) -> Operand {
        match self {
            // 4-bit / 11-bit encodings cap at 2047.
            IntValue::Small(v) => Operand::U(v),
            // `u` is unsigned, so `negative` is never set for this tag;
            // the value bytes are the big-endian magnitude (possibly with
            // leading zero padding from the n==7 path).
            IntValue::Wide { bytes, .. } => match Self::be_magnitude_to_u64(bytes) {
                Some(v) => Operand::U(v),
                None => Operand::UOverflow(be_bytes_to_bigint(Sign::Positive, bytes)),
            },
        }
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
            } => {
                let bytes = trim_sign_extension(bytes);
                match Self::be_twos_complement_to_i64(bytes) {
                    Some(value) => Operand::Integer(value),
                    None => Operand::BigInteger(negative_be_bytes_to_bigint(bytes)),
                }
            }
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

    /// Interpret a negative big-endian two's-complement value, already
    /// trimmed by [`trim_sign_extension`], as `i64`.
    fn be_twos_complement_to_i64(bytes: &[u8]) -> Option<i64> {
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

/// Narrow an already-decoded `u64` to the `u32` a register / label /
/// table-index position holds, naming the position when it does not fit.
fn narrow_u32(value: u64, position: &'static str, offset: usize) -> Result<u32, DisasmError> {
    u32::try_from(value).map_err(|_| DisasmError::IntegerTooWide {
        position,
        width_bits: u32::BITS,
        offset,
    })
}

/// Build the canonical [`BigInt`] wire shape from a big-endian magnitude.
///
/// `erly-etf`'s `BigInt::digits` are little-endian base-256, so the
/// big-endian wire bytes are reversed after skipping leading zero bytes,
/// which keeps the value canonical.
fn be_bytes_to_bigint(sign: Sign, be_magnitude: &[u8]) -> BigInt {
    let significant = be_magnitude
        .iter()
        .position(|&b| b != 0)
        .unwrap_or(be_magnitude.len());
    let digits = be_magnitude[significant..].iter().rev().copied().collect();
    BigInt { sign, digits }
}

/// Drop redundant leading `0xff` sign-extension bytes from a big-endian
/// two's-complement value, so wide encodings of small negatives stay on the
/// scalar path and wider ones never build digits for the padding.
fn trim_sign_extension(mut bytes: &[u8]) -> &[u8] {
    while bytes.len() > 1 && bytes[0] == 0xff && bytes[1] & 0x80 != 0 {
        bytes = &bytes[1..];
    }
    bytes
}

/// Build the canonical negative [`BigInt`] from the declared-width bytes
/// of a negative `i` operand (big-endian two's complement).
///
/// The absolute value is `2^(8*len) - N`, the two's-complement negation
/// `(~N) + 1`. It is computed least-significant byte first, straight into
/// the little-endian digit order; the high digits that come from `0xFF`
/// sign extension end up zero and are trimmed.
fn negative_be_bytes_to_bigint(be_bytes: &[u8]) -> BigInt {
    let mut carry = true;
    let mut digits: Vec<u8> = be_bytes
        .iter()
        .rev()
        .map(|&byte| {
            let (digit, overflow) = (!byte).overflowing_add(u8::from(carry));
            carry = overflow;
            digit
        })
        .collect();
    while digits.last() == Some(&0) {
        digits.pop();
    }
    BigInt {
        sign: Sign::Negative,
        digits,
    }
}

#[cfg(test)]
#[allow(clippy::unusual_byte_groupings)]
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

    use super::*;
    use std::str::FromStr;

    fn cursor<'a>(bytes: &'a [u8], atoms: &'a [Atom], lits: &'a [Term]) -> Cursor<'a> {
        Cursor::new(bytes, atoms, lits, TypeTable::Checked(&[]))
    }

    fn integer_type() -> BeamType {
        BeamType {
            kinds: vec![crate::disasm::types::BeamTypeKind::Integer],
            numeric_range: None,
            bitstring_unit: None,
        }
    }

    /// Decode exactly one operand that spans all of `bytes`.
    fn decode_one(bytes: &[u8]) -> Operand {
        let mut c = cursor(bytes, &[], &[]);
        let operand = c.decode_operand().expect("operand should decode");
        assert!(
            c.is_empty(),
            "operand left {} trailing byte(s)",
            bytes.len() - c.pos
        );
        operand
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
        // u=0, value 1000 in the 11-bit form NNN:01:000, B1 (bytes
        // [0x68, 0xE8]). 1000 = 0b011_1110_1000: the high 3 bits (0b011)
        // go into bits 5-7 of the first byte, the low 8 bits (0xE8) into
        // the next byte.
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
        // i=1, n=7, 9 value bytes: a leading 0x80 sign byte followed by
        // eight 0x00 bytes, the two's complement of a value whose
        // magnitude is 2^71 (well beyond i64). High bit set => negative.
        // Expect a negative BigInt carrying the magnitude, not a typed
        // error.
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
    fn atom_index_zero_is_empty_list_sentinel() {
        // a=2, value 0 => index 0, which names no atom.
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
        assert_eq!(
            c.decode_operand().unwrap(),
            Operand::Literal {
                index: LiteralIndex::new(1),
                value: Term::Nil,
            }
        );
    }

    #[test]
    fn nested_literals_preserve_distinct_equal_value_indices() {
        let lits = vec![Term::Nil, Term::Nil];
        // z sub=1 (list), count 2, then z=4 references to equal-valued
        // LitT entries 0 and 1.
        let bytes = [
            0b0001_0_111,
            tag4(0, 2),
            0b0100_0_111,
            tag4(0, 0),
            0b0100_0_111,
            tag4(0, 1),
        ];
        let mut c = cursor(&bytes, &[], &lits);
        assert_eq!(
            c.decode_operand().unwrap(),
            Operand::List(vec![
                Operand::Literal {
                    index: LiteralIndex::new(0),
                    value: Term::Nil,
                },
                Operand::Literal {
                    index: LiteralIndex::new(1),
                    value: Term::Nil,
                },
            ])
        );
    }

    #[test]
    fn extended_typed_register_carries_raw_index() {
        // z sub=5 (typed reg): 0b0101_0_111. Nested register (x,0) then
        // nested u type index 0.
        let b0 = 0b0101_0_111;
        let bytes = [b0, tag4(3, 0), tag4(0, 0)];
        let types = vec![integer_type()];
        let mut c = Cursor::new(&bytes, &[], &[], TypeTable::Checked(&types));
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
    fn executable_type_fallback_preserves_raw_index_without_table_lookup() {
        let bytes = [0b0101_0_111, tag4(3, 0), tag4(0, 15)];
        let mut cursor = Cursor::new(&bytes, &[], &[], TypeTable::Any);
        let Operand::TypedReg {
            reg,
            type_index,
            typ,
        } = cursor.decode_operand().expect("fallback typed register")
        else {
            panic!("typed register")
        };
        use crate::disasm::types::BeamTypeKind::*;
        assert_eq!(*reg, Operand::XReg(0));
        assert_eq!(type_index, 15);
        // The fallback is the unconstrained `any` type: every kind once,
        // no numeric range, and the tooling unit of a multi-kind type.
        assert_eq!(
            typ,
            BeamType {
                kinds: vec![
                    Atom,
                    Bitstring,
                    Cons,
                    Float,
                    Fun,
                    Integer,
                    Map,
                    Nil,
                    Pid,
                    Port,
                    Reference,
                    Tuple,
                    NativeRecord,
                ],
                numeric_range: None,
                bitstring_unit: Some(1),
            }
        );
        let mut checked = Cursor::new(&bytes, &[], &[], TypeTable::Checked(&[]));
        assert!(matches!(
            checked.decode_operand(),
            Err(DisasmError::TypeIndexOutOfRange { index: 15 })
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
            Err(DisasmError::Truncated {
                offset: 1,
                needed: 1
            })
        ));
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn truncated_huge_declared_width_reports_missing_bytes() {
        // u=0, n=7 with a nested length of `usize::MAX - 9`, so the value
        // claims `usize::MAX` bytes: its end offset is not representable.
        // Two bytes remain after the length, so the shortfall is still
        // reported in missing bytes, as for any other truncation.
        let mut bytes = vec![0b111_11_000, 0b110_11_000];
        bytes.extend_from_slice(&(usize::MAX as u64 - 9).to_be_bytes());
        bytes.extend_from_slice(&[0, 0]);
        let mut c = cursor(&bytes, &[], &[]);
        let needed = usize::MAX - 2;
        assert!(matches!(
            c.decode_operand(),
            Err(DisasmError::Truncated { offset: 10, needed: n }) if n == needed
        ));
    }

    #[test]
    fn truncated_fixed_width_read_reports_missing_bytes() {
        // z=0 float promises 8 bytes; only 3 follow the tag byte, so
        // the read starting at offset 1 is 5 bytes short.
        let bytes = [0b0000_0_111, 0, 0, 0];
        let mut c = cursor(&bytes, &[], &[]);
        assert!(matches!(
            c.decode_operand(),
            Err(DisasmError::Truncated {
                offset: 1,
                needed: 5
            })
        ));
    }

    #[test]
    fn untagged_wider_than_64_bits_spills_to_uoverflow() {
        // u=0, n=7 nested length giving 0 => 9 value bytes; supply a
        // 9-byte magnitude that overflows u64 (more than 8 nonzero
        // bytes). 9 bytes all 0xFF is > u64::MAX.
        //
        // The `u` tag is arbitrary precision on the wire and the OTP
        // compiler emits values past a word (bs_match bit sizes), so
        // this is a legitimate operand, not corruption: it must decode
        // to the full-precision value rather than error.
        let b0 = 0b111_11_000;
        let mut bytes = vec![b0, tag4(0, 0)];
        bytes.extend_from_slice(&[0xFF; 9]);
        let mut c = cursor(&bytes, &[], &[]);
        assert_eq!(
            c.decode_operand().expect("wide u must decode, not error"),
            Operand::UOverflow(BigInt {
                sign: Sign::Positive,
                digits: vec![0xFF; 9],
            })
        );
    }

    #[test]
    fn untagged_padded_to_nine_bytes_stays_u() {
        // The n==7 path always emits at least 9 value bytes, so a value
        // that fits u64 arrives zero-padded. Leading zeros must not push
        // it onto the spill variant.
        let b0 = 0b111_11_000;
        let mut bytes = vec![b0, tag4(0, 0)];
        bytes.extend_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        let mut c = cursor(&bytes, &[], &[]);
        assert_eq!(c.decode_operand().unwrap(), Operand::U(u64::MAX));
    }

    #[test]
    fn atom_index_wider_than_64_bits_is_typed_error() {
        // The same 9-byte magnitude under the `a` tag names an
        // atom-table index, which has no arbitrary-precision meaning:
        // reject at the position, naming it.
        let b0 = 0b111_11_010; // n=7, tag=2 (a)
        let mut bytes = vec![b0, tag4(0, 0)];
        bytes.extend_from_slice(&[0xFF; 9]);
        let mut c = cursor(&bytes, &[], &[]);
        assert!(matches!(
            c.decode_operand(),
            Err(DisasmError::IntegerTooWide {
                position: "atom-table index",
                ..
            })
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
    fn atom_index_above_u32_is_reported_in_full() {
        // An ordinal past u32::MAX (2^32 + 5, five-byte magnitude) must
        // reach the diagnostic untruncated; the old `index as u32` cast
        // reported 5 instead.
        let atoms = vec![Atom::from_str("only").unwrap()];
        let bytes = [0x7A, 0x01, 0x00, 0x00, 0x00, 0x05]; // a-tag, 5-byte form
        let mut c = cursor(&bytes, &atoms, &[]);
        assert!(matches!(
            c.decode_operand(),
            Err(DisasmError::AtomIndexOutOfRange {
                index: 4_294_967_301
            })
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

    #[test]
    fn deeply_nested_lists_hit_the_descent_budget() {
        // 200 one-element nested lists: each level costs one budget unit,
        // so past MAX_OPERAND_NESTING the decoder reports the depth
        // instead of recursing without bound.
        let mut bytes = Vec::new();
        for _ in 0..200 {
            // z sub=1 (list) marker, then a nested-u count of 1.
            bytes.extend_from_slice(&[0b0001_0_111, tag4(0, 1)]);
        }
        bytes.push(tag4(0, 0)); // innermost element
        let mut c = cursor(&bytes, &[], &[]);
        assert!(matches!(
            c.decode_operand(),
            Err(DisasmError::OperandNestingTooDeep { .. })
        ));
    }

    #[test]
    fn nested_u_with_a_nonzero_tag_names_the_nested_tag() {
        // z sub=4 (literal) whose nested index byte carries tag `a` (2)
        // instead of `u`: the error is a nested-tag mismatch, not an
        // invalid extended z sub-type.
        let bytes = [0b0100_0_111, tag4(2, 2)];
        let mut c = cursor(&bytes, &[], &[]);
        assert!(matches!(
            c.decode_operand(),
            Err(DisasmError::NestedTagMismatch { tag: 2, .. })
        ));
    }

    #[test]
    fn alloc_list_unknown_kind_reports_the_kind() {
        // z sub=3 (alloc list) with one entry of kind 5: the error
        // carries the wire kind value, not a saturated u8 recast.
        let bytes = [0b0011_0_111, tag4(0, 1), tag4(0, 5), tag4(0, 1)];
        let mut c = cursor(&bytes, &[], &[]);
        assert!(matches!(
            c.decode_operand(),
            Err(DisasmError::InvalidAllocKind { kind: 5, .. })
        ));
    }

    #[test]
    fn extended_integer_length_cycle_is_budget_bounded() {
        // A chain of `n == 7` extended-integer length forms (each byte
        // 0b11111_000) re-enters decode_nested_u once per byte; the
        // shared budget bounds the cycle.
        let mut bytes = vec![0b111_11_000; 200];
        bytes.push(tag4(0, 0));
        let mut c = cursor(&bytes, &[], &[]);
        assert!(matches!(
            c.decode_operand(),
            Err(DisasmError::OperandNestingTooDeep { .. })
        ));
    }
}
