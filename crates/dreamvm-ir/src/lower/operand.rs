//! Operand lowering: portable value construction, shape accessors, and validation helpers.

use dreamvm_term::{BifRef, BifResolver};
use erly_beam_disasm::{Lambda, Opcode, Operand as DisasmOperand};
use erly_symbols::Atom;

use crate::{
    ExtFunc, FReg, IrError, Label, LocalFunDeclarations, ModuleTermIndex, ModuleValue, Operand,
    PortableModuleTerm, Register,
};

use super::context::ModuleLoweringContext;

// ---------------------------------------------------------------------------
// Operand lowering helpers
// ---------------------------------------------------------------------------

pub(super) fn portable_operand(value: ModuleValue) -> Operand {
    Operand::Literal(Box::new(value))
}

pub(super) fn portable_atom_value(
    atom_table: &ModuleLoweringContext<'_>,
    atom: &Atom,
) -> Result<ModuleValue, IrError> {
    atom_table.intern_atom(atom).map(ModuleValue::Atom)
}

fn append_etf_value(
    atom_table: &ModuleLoweringContext<'_>,
    value: erly_etf::Term,
) -> Result<ModuleValue, IrError> {
    atom_table
        .append_portable_term(PortableModuleTerm::Etf(value))
        .map(ModuleValue::Image)
}

fn portable_integer(
    atom_table: &ModuleLoweringContext<'_>,
    value: i64,
) -> Result<ModuleValue, IrError> {
    if (dreamvm_term::fixnum::FIXNUM_MIN..=dreamvm_term::fixnum::FIXNUM_MAX).contains(&value) {
        return Ok(ModuleValue::Small(value));
    }
    let sign = if value.is_negative() {
        erly_etf::Sign::Negative
    } else {
        erly_etf::Sign::Positive
    };
    let mut digits = value.unsigned_abs().to_le_bytes().to_vec();
    while digits.last() == Some(&0) {
        digits.pop();
    }
    append_etf_value(
        atom_table,
        erly_etf::Term::BigInt(erly_etf::BigInt { sign, digits }),
    )
}

pub(super) fn portable_inline_etf(
    atom_table: &ModuleLoweringContext<'_>,
    value: &erly_etf::Term,
) -> Result<ModuleValue, IrError> {
    match value {
        erly_etf::Term::SmallInteger(value) => Ok(ModuleValue::Small(i64::from(*value))),
        erly_etf::Term::Integer(value) => portable_integer(atom_table, i64::from(*value)),
        erly_etf::Term::Atom(atom) => portable_atom_value(atom_table, atom),
        erly_etf::Term::Nil => Ok(ModuleValue::Nil),
        _ => append_etf_value(atom_table, value.clone()),
    }
}

pub(super) fn lower_lambda_literal(
    op: Opcode,
    lambda: &Lambda,
    source_lambdas: &[Lambda],
    local_funs: &LocalFunDeclarations,
    portable_roots: &[Option<ModuleTermIndex>],
) -> Result<Operand, IrError> {
    let ordinal = usize::try_from(lambda.old_index)
        .map_err(|_| mismatch(op, "old_index", "FunT table position does not fit usize"))?;
    if source_lambdas.get(ordinal) != Some(lambda) {
        return Err(mismatch(
            op,
            "lambda",
            "operand lambda does not equal its complete FunT row",
        ));
    }
    let source = &local_funs.rows()[ordinal];
    if source.num_free != 0 {
        return Err(mismatch(
            op,
            "lambda",
            "literal lambda carries free variables without an environment",
        ));
    }
    local_funs
        .canonical_projection(source.index, source.callable_arity)
        .expect("validated FunT row has one canonical projection");
    let root = portable_roots
        .get(ordinal)
        .copied()
        .flatten()
        .expect("zero-environment FunT row was preseeded once");
    Ok(Operand::Literal(Box::new(ModuleValue::Image(root))))
}

/// Lower one disasm operand at position `pos` into a DREAM `Operand`.
///
/// Handles `XReg`, `YReg`, `Atom`, `Integer`, `Literal`, `Nil`, `Char`,
/// and `TypedReg` (stripped to the inner register). Everything else is
/// an `OperandMismatch`.
pub(super) fn lower_operand(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    name: &'static str,
    atom_table: &ModuleLoweringContext<'_>,
) -> Result<Operand, IrError> {
    let raw = get_arg(op, args, pos, name)?;
    lower_operand_val(op, raw, name, atom_table)
}

/// Convert a single `DisasmOperand` reference to a DREAM `Operand`.
pub(super) fn lower_operand_val(
    op: Opcode,
    raw: &DisasmOperand,
    name: &'static str,
    atom_table: &ModuleLoweringContext<'_>,
) -> Result<Operand, IrError> {
    match raw {
        DisasmOperand::XReg(n) => {
            let idx = u16::try_from(*n).map_err(|_| mismatch(op, name, "XReg index > u16"))?;
            Ok(Operand::Register(Register::X(idx)))
        }
        DisasmOperand::YReg(n) => {
            let idx = u16::try_from(*n).map_err(|_| mismatch(op, name, "YReg index > u16"))?;
            Ok(Operand::Register(Register::Y(idx)))
        }
        DisasmOperand::Atom(Some(atom)) => {
            Ok(portable_operand(portable_atom_value(atom_table, atom)?))
        }
        DisasmOperand::Atom(None) => {
            // Nil atom -- maps to Term::Nil (the empty list, per BEAM convention).
            Ok(portable_operand(ModuleValue::Nil))
        }
        DisasmOperand::Integer(n) => Ok(portable_operand(portable_integer(atom_table, *n)?)),
        DisasmOperand::BigInteger(b) => Ok(portable_operand(append_etf_value(
            atom_table,
            erly_etf::Term::BigInt(b.clone()),
        )?)),
        DisasmOperand::Float(v) => {
            let value = erly_etf::EtfFloat::try_from(*v)
                .map_err(|_| mismatch(op, name, "non-finite float literal"))?;
            Ok(portable_operand(append_etf_value(
                atom_table,
                erly_etf::Term::Float(value),
            )?))
        }
        DisasmOperand::U(n) => {
            // Bare unsigned integer in operand position: treat as integer literal.
            // (Rare in real code but valid for some opcodes like `line`.)
            let signed =
                i64::try_from(*n).map_err(|_| mismatch(op, name, "U value overflows i64"))?;
            Ok(portable_operand(portable_integer(atom_table, signed)?))
        }
        DisasmOperand::Literal { index, value } => Ok(portable_operand(
            atom_table.exact_source_literal(*index, value)?,
        )),
        DisasmOperand::TypedReg { reg, .. } => {
            // Strip the type annotation; the underlying register is what matters.
            lower_operand_val(op, reg, name, atom_table)
        }
        DisasmOperand::Char(cp) => {
            // Character codepoint: represent as integer (BEAM uses small-int).
            let n = i64::from(*cp);
            Ok(portable_operand(ModuleValue::Small(n)))
        }
        DisasmOperand::String(bytes) => {
            // Inline binary string (from bs_put_string / move of a binary literal).
            // Represented as a Binary term.
            Ok(portable_operand(append_etf_value(
                atom_table,
                erly_etf::Term::Binary(bytes.clone()),
            )?))
        }
        DisasmOperand::Lambda(_) => Err(mismatch(
            op,
            name,
            "Lambda bypassed complete FunT canonicalization",
        )),
        other => Err(mismatch(
            op,
            name,
            &format!("unexpected operand tag {:?}", std::mem::discriminant(other)),
        )),
    }
}

// ---------------------------------------------------------------------------
// Operand accessors for specific shapes
// ---------------------------------------------------------------------------

/// Require a `Label(n)` operand at `pos`.
pub(super) fn require_label(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    name: &'static str,
) -> Result<Label, IrError> {
    match get_arg(op, args, pos, name)? {
        DisasmOperand::Label(n) => Ok(Label(*n)),
        other => Err(mismatch(
            op,
            name,
            &format!("expected Label, got {:?}", std::mem::discriminant(other)),
        )),
    }
}

/// Require a `U(n)` operand at `pos` and convert to `u32`.
pub(super) fn require_u(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    name: &'static str,
) -> Result<u32, IrError> {
    match get_arg(op, args, pos, name)? {
        DisasmOperand::U(n) => {
            u32::try_from(*n).map_err(|_| mismatch(op, name, "U value exceeds u32"))
        }
        other => Err(mismatch(
            op,
            name,
            &format!("expected U, got {:?}", std::mem::discriminant(other)),
        )),
    }
}

/// Accept either a plain `U(n)` or an `AllocList` at `pos`; for the AllocList
/// case the entry values are summed (OTP's `get_alloc` semantics: each entry
/// contributes its word/float/fun count to the heap hint) within OTP's loader
/// limits. `test_heap` and
/// `bs_create_bin` both encounter this shape.
pub(super) fn require_u_or_alloc_words(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    name: &'static str,
) -> Result<u32, IrError> {
    match get_arg(op, args, pos, name)? {
        DisasmOperand::U(n) => {
            u32::try_from(*n).map_err(|_| mismatch(op, name, "U value exceeds u32"))
        }
        DisasmOperand::AllocList(allocs) => {
            // OTP's `marshal_allocation_list` accepts at most three entries
            // whose running sum stays within `ERTS_SINT32_MAX`.
            if allocs.len() > 3 {
                return Err(mismatch(op, name, "AllocList has more than 3 entries"));
            }
            allocs
                .iter()
                .try_fold(0u64, |sum, alloc| sum.checked_add(alloc.value))
                .and_then(|sum| i32::try_from(sum).ok())
                .and_then(|sum| u32::try_from(sum).ok())
                .ok_or_else(|| mismatch(op, name, "AllocList sum exceeds the i32 range"))
        }
        other => Err(mismatch(
            op,
            name,
            &format!(
                "expected U or AllocList, got {:?}",
                std::mem::discriminant(other)
            ),
        )),
    }
}

/// Require a `U(n)` operand at `pos` and convert to `u16`.
pub(super) fn require_u_as_u16(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    name: &'static str,
) -> Result<u16, IrError> {
    let n = require_u(op, args, pos, name)?;
    u16::try_from(n).map_err(|_| mismatch(op, name, "U value exceeds u16"))
}

/// Require an `Atom(Some(_))` operand at `pos` and return the `Atom`.
pub(super) fn require_atom<'a>(
    op: Opcode,
    args: &'a [DisasmOperand],
    pos: usize,
    name: &'static str,
) -> Result<&'a Atom, IrError> {
    match get_arg(op, args, pos, name)? {
        DisasmOperand::Atom(Some(atom)) => Ok(atom),
        DisasmOperand::Atom(None) => Err(mismatch(op, name, "nil atom where named atom required")),
        other => Err(mismatch(
            op,
            name,
            &format!("expected Atom, got {:?}", std::mem::discriminant(other)),
        )),
    }
}

/// Returns `true` iff `raw` is a float register (`{fr,N}`), unwrapping a
/// `TypedReg` annotation if present.
pub(super) fn is_float_reg(raw: &DisasmOperand) -> bool {
    match raw {
        DisasmOperand::FloatReg(_) => true,
        DisasmOperand::TypedReg { reg, .. } => is_float_reg(reg),
        _ => false,
    }
}

/// Require a `FloatReg(n)` operand at `pos` and return it as an [`FReg`].
///
/// Used by the float-arithmetic family (`fconv`/`fmove`/`fadd`/`fsub`/`fmul`/
/// `fdiv`/`fnegate`), whose float-register operands address BEAM's separate
/// float-register bank rather than the X/Y register files.
pub(super) fn require_freg(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    name: &'static str,
) -> Result<FReg, IrError> {
    match get_arg(op, args, pos, name)? {
        DisasmOperand::FloatReg(n) => Ok(FReg(*n)),
        DisasmOperand::TypedReg { reg, .. } => {
            if let DisasmOperand::FloatReg(n) = reg.as_ref() {
                Ok(FReg(*n))
            } else {
                Err(mismatch(op, name, "expected FloatReg inside TypedReg"))
            }
        }
        other => Err(mismatch(
            op,
            name,
            &format!("expected FloatReg, got {:?}", std::mem::discriminant(other)),
        )),
    }
}

/// Require a destination register (XReg or YReg, or TypedReg wrapping one).
pub(super) fn require_dst_reg(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    name: &'static str,
) -> Result<Register, IrError> {
    let raw = get_arg(op, args, pos, name)?;
    operand_to_register(op, raw, name)
}

/// Require a `YReg(n)` operand at `pos` and return the index as `u16`.
///
/// Used by `catch`, `catch_end`, `try`, `try_case`, and `try_end` which
/// operate on a specific Y-register slot.
pub(super) fn require_y_reg(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    name: &'static str,
) -> Result<u16, IrError> {
    match get_arg(op, args, pos, name)? {
        DisasmOperand::YReg(n) => {
            u16::try_from(*n).map_err(|_| mismatch(op, name, "YReg index > u16"))
        }
        DisasmOperand::TypedReg { reg, .. } => {
            if let DisasmOperand::YReg(n) = reg.as_ref() {
                u16::try_from(*n).map_err(|_| mismatch(op, name, "YReg index > u16"))
            } else {
                Err(mismatch(
                    op,
                    name,
                    "expected YReg, got XReg inside TypedReg",
                ))
            }
        }
        other => Err(mismatch(
            op,
            name,
            &format!("expected YReg, got {:?}", std::mem::discriminant(other)),
        )),
    }
}

/// Extract a `Register` from a raw operand (handles TypedReg stripping).
pub(super) fn operand_to_register(
    op: Opcode,
    raw: &DisasmOperand,
    name: &'static str,
) -> Result<Register, IrError> {
    match raw {
        DisasmOperand::XReg(n) => {
            let idx = u16::try_from(*n).map_err(|_| mismatch(op, name, "XReg index > u16"))?;
            Ok(Register::X(idx))
        }
        DisasmOperand::YReg(n) => {
            let idx = u16::try_from(*n).map_err(|_| mismatch(op, name, "YReg index > u16"))?;
            Ok(Register::Y(idx))
        }
        DisasmOperand::TypedReg { reg, .. } => operand_to_register(op, reg, name),
        other => Err(mismatch(
            op,
            name,
            &format!(
                "expected XReg/YReg, got {:?}",
                std::mem::discriminant(other)
            ),
        )),
    }
}

/// Require an `ExtFunc` operand at `pos` and lower to `ExtFunc`.
///
/// The static-BIF resolution is cached on the returned [`ExtFunc::bif_ref`]
/// via `bif_resolver`, so the interpreter's per-call `call_ext` path is a
/// bare index read instead of a `String`-allocating `HashMap` lookup. The
/// resolver runs once per call site (cold lower-time path), not per call.
pub(super) fn require_ext_func(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    name: &'static str,
    atom_table: &ModuleLoweringContext<'_>,
    bif_resolver: &dyn BifResolver,
) -> Result<ExtFunc, IrError> {
    match get_arg(op, args, pos, name)? {
        DisasmOperand::ExtFunc {
            module,
            function,
            arity,
        } => {
            let bif_ref = bif_resolver.resolve_static_bif(module, function, *arity);
            let mut ext = ExtFunc::new(
                atom_table.intern_atom(module)?,
                atom_table.intern_atom(function)?,
                *arity,
            );
            if let Some(bif_ref) = bif_ref {
                ext.set_bif_ref(bif_ref);
            } else if let Some(process_index) =
                bif_resolver.resolve_process_bif_index(module, function, *arity)
            {
                ext.set_process_bif(process_index);
            }
            Ok(ext)
        }
        other => Err(mismatch(
            op,
            name,
            &format!("expected ExtFunc, got {:?}", std::mem::discriminant(other)),
        )),
    }
}

/// Require one of the two MFAs OTP's loader admits for the `bif0` opcode.
///
/// The generated OTP operation table specializes only `erlang:self/0` and
/// `erlang:node/0` to `bif0`. Accepting an arbitrary import here would erase
/// that proof and incorrectly let semantic consumers treat a trapping or
/// raising runtime call as infallible.
pub(super) fn require_bif0_target(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    atom_table: &ModuleLoweringContext<'_>,
    bif_resolver: &dyn BifResolver,
) -> Result<ExtFunc, IrError> {
    let valid = matches!(
        get_arg(op, args, pos, "dest")?,
        DisasmOperand::ExtFunc {
            module,
            function,
            arity: 0,
        } if module.as_str() == "erlang"
            && matches!(function.as_str(), "self" | "node")
    );
    if !valid {
        return Err(mismatch(
            op,
            "dest",
            "bif0 target must be erlang:self/0 or erlang:node/0",
        ));
    }
    require_ext_func(op, args, pos, "dest", atom_table, bif_resolver)
}

/// Require a BIF reference at `pos`, resolving via `ExtFunc` MFA to a
/// `BifRef` index using the provided resolver.
///
/// `bif_resolver` maps the MFA to the sequential array index used by
/// `dreamvm-bif-erlang::BifTable`. If the MFA is not registered,
/// `IrError::UnknownBif` is returned.
pub(super) fn require_bif(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    name: &'static str,
    atom_table: &ModuleLoweringContext<'_>,
    bif_resolver: &dyn BifResolver,
) -> Result<BifRef, IrError> {
    match get_arg(op, args, pos, name)? {
        DisasmOperand::ExtFunc {
            module,
            function,
            arity,
        } => {
            // A BifRef is only a live dispatch handle. Retain admission of
            // its canonical MFA atoms even on the successful path so a
            // relocatable producer can replace that handle with the stable
            // `{module, function, arity}` identity. The same bound values
            // label an UnknownBif error without a second admission attempt.
            atom_table.intern_atom(module)?;
            atom_table.intern_atom(function)?;
            match bif_resolver.resolve_bif(module, function, *arity) {
                Some(bif) => Ok(bif),
                None => Err(IrError::UnknownBif {
                    module: module.clone(),
                    function: function.clone(),
                    arity: *arity,
                }),
            }
        }
        other => Err(mismatch(
            op,
            name,
            &format!(
                "expected ExtFunc (BIF MFA), got {:?}",
                std::mem::discriminant(other)
            ),
        )),
    }
}

/// Lower a `{list, [key_operand, val_operand, ...]}` pair list for
/// `put_map_assoc` / `put_map_exact`.
///
/// Returns a `Vec<(Operand, Operand)>` with one pair per map update.
pub(super) fn lower_map_pair_list(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    atom_table: &ModuleLoweringContext<'_>,
) -> Result<Vec<(Operand, Operand)>, IrError> {
    let items = require_pair_list(op, args, pos, "pairs", "map pair list")?;
    let mut pairs = Vec::with_capacity(items.len() / 2);
    for chunk in items.as_chunks::<2>().0 {
        let key = lower_operand_val(op, &chunk[0], "key", atom_table)?;
        let val = lower_operand_val(op, &chunk[1], "val", atom_table)?;
        pairs.push((key, val));
    }
    Ok(pairs)
}

/// Lower the case list for `select_val`.
///
/// The third operand of `select_val` is a `List` containing alternating
/// value / label pairs: `[v1, l1, v2, l2, ...]`.
pub(super) fn lower_select_list(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    atom_table: &ModuleLoweringContext<'_>,
) -> Result<Vec<(ModuleValue, Label)>, IrError> {
    let items = require_pair_list(op, args, pos, "cases", "select_val cases")?;

    let mut cases = Vec::with_capacity(items.len() / 2);
    for pair in items.as_chunks::<2>().0 {
        let val_op = &pair[0];
        let lbl_op = &pair[1];
        let value = lower_to_module_value(op, val_op, "case value", atom_table)?;
        let label = match lbl_op {
            DisasmOperand::Label(n) => Label(*n),
            other => {
                return Err(mismatch(
                    op,
                    "case label",
                    &format!(
                        "expected Label in select_val list, got {:?}",
                        std::mem::discriminant(other)
                    ),
                ));
            }
        };
        cases.push((value, label));
    }
    Ok(cases)
}

/// Convert a `DisasmOperand` to one portable value (for literal positions like
/// `select_val` case values).
fn lower_to_module_value(
    op: Opcode,
    raw: &DisasmOperand,
    name: &'static str,
    atom_table: &ModuleLoweringContext<'_>,
) -> Result<ModuleValue, IrError> {
    match raw {
        DisasmOperand::Integer(n) => portable_integer(atom_table, *n),
        DisasmOperand::BigInteger(b) => {
            append_etf_value(atom_table, erly_etf::Term::BigInt(b.clone()))
        }
        DisasmOperand::U(n) => {
            let signed =
                i64::try_from(*n).map_err(|_| mismatch(op, name, "U value overflows i64"))?;
            portable_integer(atom_table, signed)
        }
        DisasmOperand::Atom(Some(atom)) => portable_atom_value(atom_table, atom),
        DisasmOperand::Atom(None) => Ok(ModuleValue::Nil),
        DisasmOperand::Literal { index, value } => atom_table.exact_source_literal(*index, value),
        DisasmOperand::Char(cp) => Ok(ModuleValue::Small(i64::from(*cp))),
        other => Err(mismatch(
            op,
            name,
            &format!(
                "expected value operand, got {:?}",
                std::mem::discriminant(other)
            ),
        )),
    }
}

// ---------------------------------------------------------------------------
// Validation helpers
// ---------------------------------------------------------------------------

/// Check that `args` has exactly `expected` elements.
pub(super) fn expect_arg_count(
    op: Opcode,
    args: &[DisasmOperand],
    expected: usize,
) -> Result<(), IrError> {
    if args.len() != expected {
        return Err(IrError::OperandMismatch {
            opcode: op,
            reason: format!("expected {} operands, got {}", expected, args.len()),
        });
    }
    Ok(())
}

/// Get argument at `pos`, returning `OperandMismatch` if out of range.
pub(super) fn get_arg<'a>(
    op: Opcode,
    args: &'a [DisasmOperand],
    pos: usize,
    name: &'static str,
) -> Result<&'a DisasmOperand, IrError> {
    args.get(pos).ok_or_else(|| IrError::OperandMismatch {
        opcode: op,
        reason: format!("missing operand {pos} ({name})"),
    })
}

/// Fetch operand `pos` as a `List`, naming `what` in the mismatch error.
pub(super) fn require_list<'a>(
    op: Opcode,
    args: &'a [DisasmOperand],
    pos: usize,
    field: &'static str,
    what: &str,
) -> Result<&'a [DisasmOperand], IrError> {
    match get_arg(op, args, pos, field)? {
        DisasmOperand::List(items) => Ok(items),
        other => Err(mismatch(
            op,
            field,
            &format!(
                "expected List for {what}, got {:?}",
                std::mem::discriminant(other)
            ),
        )),
    }
}

/// Like [`require_list`], for lists of adjacent pairs (`chunks_exact(2)`).
pub(super) fn require_pair_list<'a>(
    op: Opcode,
    args: &'a [DisasmOperand],
    pos: usize,
    field: &'static str,
    what: &str,
) -> Result<&'a [DisasmOperand], IrError> {
    let items = require_list(op, args, pos, field, what)?;
    if items.len() % 2 != 0 {
        return Err(mismatch(
            op,
            field,
            &format!("{what} must have an even number of elements"),
        ));
    }
    Ok(items)
}

/// Construct an `OperandMismatch` error.
pub(super) fn mismatch(op: Opcode, name: &'static str, reason: &str) -> IrError {
    IrError::OperandMismatch {
        opcode: op,
        reason: format!("operand {name}: {reason}"),
    }
}
