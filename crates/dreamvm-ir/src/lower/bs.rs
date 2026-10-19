//! Lowering of the binary-match (bs_*) instruction families.

use erly_beam_disasm::{Opcode, Operand as DisasmOperand};

use crate::{
    BsConstructSegment, BsFieldFlags, BsMatchCommand, BsStartMode, IrError, Label, Operand,
    Register,
};

use super::context::ModuleLoweringContext;
use super::operand::{get_arg, lower_operand_val, mismatch, operand_to_register};

// ---------------------------------------------------------------------------
// Binary-match lowering helpers
// ---------------------------------------------------------------------------

/// Lower the exact source mode of a `bs_start_match*` instruction.
pub(super) fn lower_bs_start_mode(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
) -> Result<BsStartMode, IrError> {
    match get_arg(op, args, pos, "fail")? {
        DisasmOperand::Label(n) => Ok(BsStartMode::Branch(Label(*n))),
        DisasmOperand::Atom(Some(atom)) if atom.as_str() == "no_fail" => Ok(BsStartMode::NoFail),
        DisasmOperand::Atom(Some(atom)) if atom.as_str() == "resume" => Ok(BsStartMode::Resume),
        DisasmOperand::Atom(Some(atom)) => Err(mismatch(
            op,
            "fail",
            &format!(
                "expected no_fail or resume atom for bs_start_match mode, got {}",
                atom.as_str()
            ),
        )),
        other => Err(mismatch(
            op,
            "fail",
            &format!(
                "expected Label, no_fail, or resume for bs_start_match mode, got {:?}",
                std::mem::discriminant(other)
            ),
        )),
    }
}

/// Decode the flat `bs_match` command list into typed [`BsMatchCommand`]s.
///
/// The list is a flat operand sequence; each command begins with an atom
/// selector that determines how many of the following operands it consumes.
pub(super) fn lower_bs_match_commands(
    op: Opcode,
    items: &[DisasmOperand],
) -> Result<Vec<BsMatchCommand>, IrError> {
    let mut cmds = Vec::new();
    let mut i = 0;
    while i < items.len() {
        let selector = match &items[i] {
            DisasmOperand::Atom(Some(a)) => a.as_str(),
            other => {
                return Err(mismatch(
                    op,
                    "bs_match command",
                    &format!(
                        "expected atom selector, got {:?}",
                        std::mem::discriminant(other)
                    ),
                ));
            }
        };
        i += 1;
        match selector {
            // {ensure_at_least, Size, Unit}
            "ensure_at_least" => {
                let size = bs_bit_count(op, items, i, "ensure_at_least size")?;
                let unit = bs_u32(op, items, i + 1, "ensure_at_least unit")?;
                i += 2;
                cmds.push(match size {
                    BsBitCount::Fits(size) => BsMatchCommand::EnsureAtLeast { size, unit },
                    BsBitCount::Unsatisfiable => BsMatchCommand::NeverMatches,
                });
            }
            // {ensure_exactly, Stride}
            "ensure_exactly" => {
                let stride = bs_bit_count(op, items, i, "ensure_exactly stride")?;
                i += 1;
                cmds.push(match stride {
                    BsBitCount::Fits(stride) => BsMatchCommand::EnsureExactly { stride },
                    BsBitCount::Unsatisfiable => BsMatchCommand::NeverMatches,
                });
            }
            // {integer, Live, Flags, Size, Unit, Dst}
            "integer" => {
                let live = bs_u32(op, items, i, "integer live")?;
                let flags = bs_flags(op, items, i + 1, "integer flags")?;
                let size = bs_bit_count(op, items, i + 2, "integer size")?;
                let unit = bs_u32(op, items, i + 3, "integer unit")?;
                let dst = bs_reg(op, items, i + 4, "integer dst")?;
                i += 5;
                cmds.push(match bs_fixed_field_size(size, unit) {
                    BsBitCount::Fits(size) => BsMatchCommand::Integer {
                        live,
                        flags,
                        size,
                        unit,
                        dst,
                    },
                    BsBitCount::Unsatisfiable => BsMatchCommand::NeverMatches,
                });
            }
            // {binary, Live, Flags, Size, Unit, Dst}; Size may be `all` (atom).
            "binary" => {
                let live = bs_u32(op, items, i, "binary live")?;
                let flags = bs_flags(op, items, i + 1, "binary flags")?;
                let size = bs_size_or_all(op, items, i + 2, "binary size")?;
                let unit = bs_u32(op, items, i + 3, "binary unit")?;
                let dst = bs_reg(op, items, i + 4, "binary dst")?;
                i += 5;
                cmds.push(match size {
                    BsSizeOrAll::All => BsMatchCommand::Binary {
                        live,
                        flags,
                        size: None,
                        unit,
                        dst,
                    },
                    BsSizeOrAll::Fits(size) => {
                        match bs_fixed_field_size(BsBitCount::Fits(size), unit) {
                            BsBitCount::Fits(size) => BsMatchCommand::Binary {
                                live,
                                flags,
                                size: Some(size),
                                unit,
                                dst,
                            },
                            BsBitCount::Unsatisfiable => BsMatchCommand::NeverMatches,
                        }
                    }
                    BsSizeOrAll::Unsatisfiable => BsMatchCommand::NeverMatches,
                });
            }
            // {'=:=', nil, Bits, Value}
            "=:=" => {
                bs_nil(op, items, i, "=:= live placeholder")?;
                let bits = bs_bit_count(op, items, i + 1, "=:= bits")?;
                let value = bs_i64(op, items, i + 2, "=:= value")?;
                i += 3;
                cmds.push(match bits {
                    BsBitCount::Fits(bits) => BsMatchCommand::Eq { bits, value },
                    BsBitCount::Unsatisfiable => BsMatchCommand::NeverMatches,
                });
            }
            // {skip, Stride}
            "skip" => {
                let stride = bs_bit_count(op, items, i, "skip stride")?;
                i += 1;
                cmds.push(match stride {
                    BsBitCount::Fits(stride) => BsMatchCommand::Skip { stride },
                    BsBitCount::Unsatisfiable => BsMatchCommand::NeverMatches,
                });
            }
            // {get_tail, Live, Unit, Dst}
            "get_tail" => {
                let live = bs_u32(op, items, i, "get_tail live")?;
                let unit = bs_u32(op, items, i + 1, "get_tail unit")?;
                let dst = bs_reg(op, items, i + 2, "get_tail dst")?;
                i += 3;
                cmds.push(BsMatchCommand::GetTail { live, unit, dst });
            }
            // {utf8, Live, Flags, Dst} -- decode one UTF-8 code point.
            // OTP 29 emits standalone bs_get_utf8 instead; this arm is
            // present for forward-compat with compilers that fold utf8
            // into a bs_match command list.
            "utf8" => {
                let live = bs_u32(op, items, i, "utf8 live")?;
                let flags = bs_flags(op, items, i + 1, "utf8 flags")?;
                let dst = bs_reg(op, items, i + 2, "utf8 dst")?;
                i += 3;
                cmds.push(BsMatchCommand::Utf8 { live, flags, dst });
            }
            // {utf16, Live, Flags, Dst} -- decode one UTF-16 code point.
            "utf16" => {
                let live = bs_u32(op, items, i, "utf16 live")?;
                let flags = bs_flags(op, items, i + 1, "utf16 flags")?;
                let dst = bs_reg(op, items, i + 2, "utf16 dst")?;
                i += 3;
                cmds.push(BsMatchCommand::Utf16 { live, flags, dst });
            }
            // {utf32, Live, Flags, Dst} -- read 32 bits as a Unicode scalar.
            "utf32" => {
                let live = bs_u32(op, items, i, "utf32 live")?;
                let flags = bs_flags(op, items, i + 1, "utf32 flags")?;
                let dst = bs_reg(op, items, i + 2, "utf32 dst")?;
                i += 3;
                cmds.push(BsMatchCommand::Utf32 { live, flags, dst });
            }
            other => {
                return Err(mismatch(
                    op,
                    "bs_match command",
                    &format!("unsupported bs_match command `{other}`"),
                ));
            }
        }
    }
    Ok(cmds)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BsBitCount {
    Fits(u64),
    Unsatisfiable,
}

/// Classify the final width of a fixed integer or binary command.
///
/// OTP's `bs_match` generator multiplies the encoded size by its field unit
/// before issuing the fixed read. Compiler-produced commands are bounded to a
/// much smaller width, but a structurally valid hand-assembled command can
/// carry any unsigned-word pair. DREAM match contexts represent bit positions
/// with `usize`, so a positive product outside that domain cannot match any
/// representable context and lowers to [`BsBitCount::Unsatisfiable`].
fn bs_fixed_field_size(size: BsBitCount, unit: u32) -> BsBitCount {
    let BsBitCount::Fits(size) = size else {
        return BsBitCount::Unsatisfiable;
    };
    let bits = u128::from(size) * u128::from(unit);
    if usize::try_from(bits).is_ok() {
        BsBitCount::Fits(size)
    } else {
        BsBitCount::Unsatisfiable
    }
}

/// Read a non-negative bs_match bit count without truncating wide integers.
///
/// A positive value past `u64` is a valid compact-term operand whose match is
/// semantically impossible in DREAM's bounded bitstring representation. A
/// negative value is malformed at a size position and remains a typed loader
/// error. This classifier is deliberately local to combined bs_match command
/// lists; standalone dynamic field sizes keep their existing lowering path.
fn bs_bit_count(
    op: Opcode,
    items: &[DisasmOperand],
    idx: usize,
    what: &'static str,
) -> Result<BsBitCount, IrError> {
    match items.get(idx) {
        Some(DisasmOperand::U(n)) => Ok(BsBitCount::Fits(*n)),
        Some(DisasmOperand::Integer(n)) => u64::try_from(*n)
            .map(BsBitCount::Fits)
            .map_err(|_| mismatch(op, what, "negative integer where bit count expected")),
        Some(DisasmOperand::UOverflow(value)) => {
            if value.sign == erly_etf::Sign::Negative {
                return Err(mismatch(
                    op,
                    what,
                    "negative UOverflow where bit count expected",
                ));
            }
            Ok(BsBitCount::Unsatisfiable)
        }
        Some(DisasmOperand::BigInteger(value)) => {
            if value.sign == erly_etf::Sign::Negative {
                return Err(mismatch(
                    op,
                    what,
                    "negative big integer where bit count expected",
                ));
            }
            Ok(erly_etf::bigint_to_u64(value)
                .map(BsBitCount::Fits)
                .unwrap_or(BsBitCount::Unsatisfiable))
        }
        Some(other) => Err(mismatch(
            op,
            what,
            &format!(
                "expected U/Integer/UOverflow/BigInteger, got {:?}",
                std::mem::discriminant(other)
            ),
        )),
        None => Err(mismatch(op, what, "command list truncated")),
    }
}

/// Read a `U`/`Integer` operand from a bs_match command list as `u64`.
fn bs_u64(
    op: Opcode,
    items: &[DisasmOperand],
    idx: usize,
    what: &'static str,
) -> Result<u64, IrError> {
    match items.get(idx) {
        Some(DisasmOperand::U(n)) => Ok(*n),
        Some(DisasmOperand::Integer(n)) => {
            u64::try_from(*n).map_err(|_| mismatch(op, what, "negative integer where u64 expected"))
        }
        Some(DisasmOperand::UOverflow(_)) => Err(mismatch(
            op,
            what,
            "UOverflow value exceeds the required u64 operand",
        )),
        Some(DisasmOperand::BigInteger(value)) if value.sign == erly_etf::Sign::Negative => Err(
            mismatch(op, what, "negative big integer where u64 expected"),
        ),
        Some(DisasmOperand::BigInteger(value)) => erly_etf::bigint_to_u64(value)
            .ok_or_else(|| mismatch(op, what, "BigInteger value exceeds u64")),
        Some(other) => Err(mismatch(
            op,
            what,
            &format!(
                "expected U/Integer, got {:?}",
                std::mem::discriminant(other)
            ),
        )),
        None => Err(mismatch(op, what, "command list truncated")),
    }
}

/// Require the nil placeholder used by the bs_match equality command.
fn bs_nil(
    op: Opcode,
    items: &[DisasmOperand],
    idx: usize,
    what: &'static str,
) -> Result<(), IrError> {
    match items.get(idx) {
        Some(DisasmOperand::Atom(None)) => Ok(()),
        Some(other) => Err(mismatch(
            op,
            what,
            &format!("expected nil, got {:?}", std::mem::discriminant(other)),
        )),
        None => Err(mismatch(op, what, "command list truncated")),
    }
}

/// Read a `U`/`Integer` operand from a bs_match command list as `u32`.
fn bs_u32(
    op: Opcode,
    items: &[DisasmOperand],
    idx: usize,
    what: &'static str,
) -> Result<u32, IrError> {
    let n = bs_u64(op, items, idx, what)?;
    u32::try_from(n).map_err(|_| mismatch(op, what, "value exceeds u32"))
}

/// Read a signed `Integer`/`U` operand from a bs_match command list as `i64`.
fn bs_i64(
    op: Opcode,
    items: &[DisasmOperand],
    idx: usize,
    what: &'static str,
) -> Result<i64, IrError> {
    match items.get(idx) {
        Some(DisasmOperand::Integer(n)) => Ok(*n),
        Some(DisasmOperand::U(n)) => {
            i64::try_from(*n).map_err(|_| mismatch(op, what, "U value overflows i64"))
        }
        Some(other) => Err(mismatch(
            op,
            what,
            &format!(
                "expected Integer/U, got {:?}",
                std::mem::discriminant(other)
            ),
        )),
        None => Err(mismatch(op, what, "command list truncated")),
    }
}

/// Read a destination register from a bs_match command list.
fn bs_reg(
    op: Opcode,
    items: &[DisasmOperand],
    idx: usize,
    what: &'static str,
) -> Result<Register, IrError> {
    match items.get(idx) {
        Some(raw) => operand_to_register(op, raw, what),
        None => Err(mismatch(op, what, "command list truncated")),
    }
}

/// Read a binary-segment size: either a `U`/`Integer` count of units, or the
/// `all` atom (extract the remaining bits), which maps to `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BsSizeOrAll {
    All,
    Fits(u64),
    Unsatisfiable,
}

fn bs_size_or_all(
    op: Opcode,
    items: &[DisasmOperand],
    idx: usize,
    what: &'static str,
) -> Result<BsSizeOrAll, IrError> {
    match items.get(idx) {
        Some(DisasmOperand::Atom(Some(a))) if a.as_str() == "all" => Ok(BsSizeOrAll::All),
        Some(
            DisasmOperand::U(_)
            | DisasmOperand::Integer(_)
            | DisasmOperand::UOverflow(_)
            | DisasmOperand::BigInteger(_),
        ) => Ok(match bs_bit_count(op, items, idx, what)? {
            BsBitCount::Fits(size) => BsSizeOrAll::Fits(size),
            BsBitCount::Unsatisfiable => BsSizeOrAll::Unsatisfiable,
        }),
        Some(other) => Err(mismatch(
            op,
            what,
            &format!(
                "expected U/Integer/all, got {:?}",
                std::mem::discriminant(other)
            ),
        )),
        None => Err(mismatch(op, what, "command list truncated")),
    }
}

/// Decode a bs_match field-flags operand into [`BsFieldFlags`].
///
/// The flags arrive as a literal list of flag atoms (`[signed]`, `[little]`,
/// ...) or `[]` / nil for the default.
pub(super) fn bs_flags(
    op: Opcode,
    items: &[DisasmOperand],
    idx: usize,
    what: &'static str,
) -> Result<BsFieldFlags, IrError> {
    let mut flags = BsFieldFlags::default();
    let elements: &[erly_etf::Term] = match items.get(idx) {
        // Empty flag set: nil atom or an empty literal list.
        Some(DisasmOperand::Atom(None)) => &[],
        Some(DisasmOperand::Literal {
            value: erly_etf::Term::List { elements, .. },
            ..
        }) => elements,
        Some(DisasmOperand::Literal { .. }) => &[],
        // A bare U bitfield (some encodings carry the raw BSF_* bits).
        Some(DisasmOperand::U(bits)) => return Ok(BsFieldFlags::from_bits(*bits)),
        Some(other) => {
            return Err(mismatch(
                op,
                what,
                &format!(
                    "expected flag list/nil/U, got {:?}",
                    std::mem::discriminant(other)
                ),
            ));
        }
        None => return Err(mismatch(op, what, "command list truncated")),
    };
    for element in elements {
        let erly_etf::Term::Atom(atom) = element else {
            continue;
        };
        match atom.as_str() {
            "little" => flags.little = true,
            "signed" => flags.signed = true,
            "native" => flags.native = true,
            // `big`/`unsigned`/`aligned` are the defaults / non-semantic hints.
            "big" | "unsigned" | "aligned" => {}
            _ => {}
        }
    }
    Ok(flags)
}

/// Decode the flat `bs_create_bin` op-list into typed [`BsConstructSegment`]s.
///
/// The list is a flat sequence of 6-operand segment groups
/// `[Type, Seg, Unit, Flags, Val, Size]`. `Type` is an atom selecting the
/// segment kind; `Seg` is a JIT-only segment index (ignored); `Unit` is the
/// bits-per-unit; `Flags` is `nil` or a literal flag list; `Val` is the value
/// operand (already upgraded to `Operand::String` for `string` segments by
/// the erly resolve pass); `Size` is a unit count, a register, or the atom
/// `all` / `undefined`.
pub(super) fn lower_bs_create_bin_segments(
    op: Opcode,
    items: &[DisasmOperand],
    atom_table: &ModuleLoweringContext<'_>,
) -> Result<Vec<BsConstructSegment>, IrError> {
    const GROUP: usize = 6;
    let mut segments = Vec::new();
    let mut base = 0;
    while base < items.len() {
        if base + GROUP > items.len() {
            return Err(mismatch(
                op,
                "bs_create_bin segment",
                "op-list not a multiple of 6 operands",
            ));
        }
        let type_name = match &items[base] {
            DisasmOperand::Atom(Some(a)) => a.as_str(),
            other => {
                return Err(mismatch(
                    op,
                    "bs_create_bin segment type",
                    &format!("expected atom, got {:?}", std::mem::discriminant(other)),
                ));
            }
        };
        // items[base + 1] = Seg, the source-level segment number the compiler
        // bakes in. OTP reports it verbatim in the `format_bs_fail` `cause`
        // tuple, so it is preserved (not discarded) for byte-faithful
        // binary-construction error messages.
        let seg = bs_u32(op, items, base + 1, "segment number")?;
        let unit = bs_u32(op, items, base + 2, "segment unit")?;
        let flags = bs_flags(op, items, base + 3, "segment flags")?;
        let segment = if type_name == "string" {
            let bytes = match &items[base + 4] {
                DisasmOperand::String(b) => b.clone(),
                other => {
                    return Err(mismatch(
                        op,
                        "string segment value",
                        &format!(
                            "expected resolved String, got {:?}",
                            std::mem::discriminant(other)
                        ),
                    ));
                }
            };
            BsConstructSegment::String { seg, bytes }
        } else {
            let value = lower_operand_val(op, &items[base + 4], "segment value", atom_table)?;
            // items[base + 5] = Size (a unit count, a register, or `all`/`undefined`).

            match type_name {
                "integer" => BsConstructSegment::Integer {
                    seg,
                    flags,
                    size: lower_operand_val(op, &items[base + 5], "integer size", atom_table)?,
                    unit,
                    value,
                },
                "binary" | "bytes" => BsConstructSegment::Binary {
                    seg,
                    size: bs_construct_size_or_all(op, items, base + 5, atom_table)?,
                    unit,
                    value,
                },
                "utf8" => BsConstructSegment::Utf8 { seg, value },
                "utf16" => BsConstructSegment::Utf16 { seg, flags, value },
                "utf32" => BsConstructSegment::Utf32 { seg, flags, value },
                "float" => BsConstructSegment::Float {
                    seg,
                    flags,
                    size: lower_operand_val(op, &items[base + 5], "float size", atom_table)?,
                    unit,
                    value,
                },
                "private_append" => BsConstructSegment::Append {
                    seg,
                    value,
                    unit,
                    private: true,
                },
                "append" => BsConstructSegment::Append {
                    seg,
                    value,
                    unit,
                    private: false,
                },
                other => {
                    return Err(mismatch(
                        op,
                        "bs_create_bin segment",
                        &format!("unsupported segment type `{other}`"),
                    ));
                }
            }
        };
        segments.push(segment);
        base += GROUP;
    }
    Ok(segments)
}

/// Read a `bs_create_bin` binary-segment size: a register/literal unit count,
/// or the `all` atom (the whole source binary), which maps to `None`.
fn bs_construct_size_or_all(
    op: Opcode,
    items: &[DisasmOperand],
    idx: usize,
    atom_table: &ModuleLoweringContext<'_>,
) -> Result<Option<Operand>, IrError> {
    match &items[idx] {
        DisasmOperand::Atom(Some(a)) if a.as_str() == "all" => Ok(None),
        other => Ok(Some(lower_operand_val(
            op,
            other,
            "binary size",
            atom_table,
        )?)),
    }
}
