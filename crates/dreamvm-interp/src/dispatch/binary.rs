//! Binary pattern-matching opcode handlers (the consume/match side).
//!
//! Implements `bs_start_match3` / `bs_start_match4`, the `bs_match` combined
//! command interpreter, `bs_get_tail`, and `bs_get_position` /
//! `bs_set_position`. Binary *construction* (`bs_create_bin`) is a separate
//! chunk and is not handled here.
//!
//! # Model
//!
//! A match context is `dreamvm_term::BinaryMatchContext`, carried in a
//! register as `Term::match_context(..)`. `bs_start_match*` builds one from a
//! binary; `bs_match` threads it through a command list; `bs_get_tail` binds
//! the remainder.
//!
//! On a match failure (not enough bits, a literal `=:=` mismatch, an
//! `ensure_*` shortfall) the handler branches to the opcode's `fail` label
//! and the context register is left at its pre-match position -- matching
//! BEAM, where the leading `ensure_*` command guarantees length before any
//! position advance, so a failed match commits nothing. We achieve the same
//! by running the command list against a *clone* of the context and only
//! writing it back (plus the extracted register values) on full success.
//!
//! OTP source: `erts/emulator/beam/erl_bits.c` (`erts_bs_start_match_3:81`,
//! `erts_bs_get_integer_2:170`, `erts_bs_get_binary_2:401`) and
//! `erts/emulator/beam/emu/ops.tab:1102` (`bs_match`).

use dreamvm_ir::{BsFieldFlags, BsMatchCommand, DreamModule, Label, Operand, Register};
use dreamvm_term::{BinaryMatchContext, BitExtractError, FieldFlags, Term};

use crate::{
    InterpError, ProcessImpl, SchedulingPolicy, eval_operand, resolve_label, store_register,
};

/// Map `dreamvm_ir::BsFieldFlags` onto `dreamvm_term::FieldFlags`.
fn term_flags(f: BsFieldFlags) -> FieldFlags {
    FieldFlags {
        little: f.little,
        signed: f.signed,
        native: f.native,
    }
}

/// The register backing an operand, or an error if the operand is a literal.
///
/// `bs_start_match*` and `bs_match` always target a register for the match
/// context; a literal there is a corrupt-bytecode invariant violation.
fn ctx_register(op: &Operand) -> Result<Register, InterpError> {
    match op {
        Operand::Register(reg) => Ok(*reg),
        Operand::Literal(_) => Err(InterpError::UnsupportedInstruction {
            name: "bs_* context operand was a literal, expected a register",
        }),
    }
}

/// Branch to `fail`, or -- when `fail` is [`Label::NO_FAIL`] -- surface
/// [`InterpError::GuardFailedNoBranch`]. A `no_fail`/`resume` start-match
/// hint means the compiler proved the value was a bitstring, so reaching the
/// no-branch path on a non-bitstring is a bytecode invariant violation.
fn branch_fail<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
) -> Result<(), InterpError> {
    if fail == Label::NO_FAIL {
        Err(InterpError::GuardFailedNoBranch)
    } else {
        process.ip = resolve_label(module, fail)?;
        Ok(())
    }
}

/// `bs_start_match3` / `bs_start_match4` -- build a match context from `src`.
///
/// If `src` is already a match context, reuse it (the `resume` case). If it is
/// a binary, build a fresh context. Otherwise branch to `fail`.
pub(crate) fn start_match<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
    dst: Register,
) -> Result<(), InterpError> {
    let value = eval_operand(src, process)?;

    // Already a match context (resume): reuse as-is.
    if value.as_match_context().is_some() {
        store_register(dst, value, process)?;
        process.ip += 1;
        return Ok(());
    }

    match value.as_binary() {
        Some(bytes) => {
            let ctx = BinaryMatchContext::from_bytes(std::sync::Arc::from(bytes.to_vec()));
            store_register(dst, Term::match_context(ctx), process)?;
            process.ip += 1;
            Ok(())
        }
        None => branch_fail(process, module, fail),
    }
}

/// `bs_match` -- run a command list against the match context in `ctx`.
///
/// Commands execute left-to-right against a clone of the context; on full
/// success the advanced context and all extracted register values are
/// committed and the IP advances. On any mismatch the handler branches to
/// `fail`, leaving the context register untouched.
pub(crate) fn bs_match<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    ctx: &Operand,
    commands: &[BsMatchCommand],
) -> Result<(), InterpError> {
    let ctx_reg = ctx_register(ctx)?;
    let value = eval_operand(ctx, process)?;
    let mut working = match value.as_match_context() {
        Some(c) => c.clone(),
        None => {
            // The ctx register did not hold a match context. The compiler
            // always pairs bs_match with a preceding bs_start_match, so this
            // is a bytecode invariant violation rather than a match failure.
            return Err(InterpError::UnsupportedInstruction {
                name: "bs_match: context register did not hold a match context",
            });
        }
    };

    // Pending register writes; applied only on full success.
    let mut writes: Vec<(Register, Term)> = Vec::new();

    for cmd in commands {
        match run_command(&mut working, cmd, &mut writes)? {
            CommandOutcome::Continue => {}
            CommandOutcome::Fail => {
                return branch_fail(process, module, fail);
            }
        }
    }

    // Commit: advanced context back to its register, then extracted values.
    store_register(ctx_reg, Term::match_context(working), process)?;
    for (reg, term) in writes {
        store_register(reg, term, process)?;
    }
    process.ip += 1;
    Ok(())
}

/// Whether a command matched (continue) or failed (branch to `fail`).
enum CommandOutcome {
    Continue,
    Fail,
}

/// Execute a single `bs_match` command against the working context.
///
/// `NotEnoughBits` maps to a match failure (branch). `Unaligned` (a
/// non-byte-aligned binary/tail result that DREAM's byte-granular
/// `Repr::Binary` cannot represent) surfaces as an `UnsupportedInstruction`
/// error rather than silently returning wrong bytes -- a documented deferral
/// pending the bit-level binary representation.
fn run_command(
    ctx: &mut BinaryMatchContext,
    cmd: &BsMatchCommand,
    writes: &mut Vec<(Register, Term)>,
) -> Result<CommandOutcome, InterpError> {
    match cmd {
        // ensure_at_least: require `size` bits, a multiple of `unit`.
        BsMatchCommand::EnsureAtLeast { size, unit } => {
            let size = *size as usize;
            if ctx.bits_remaining() < size {
                return Ok(CommandOutcome::Fail);
            }
            // The remaining length beyond the fixed part must be a multiple of
            // unit (BEAM's i_bs_ensure_bits_unit). A unit of 0 or 1 imposes no
            // residue constraint.
            if *unit > 1 && !(ctx.bits_remaining() - size).is_multiple_of(*unit as usize) {
                return Ok(CommandOutcome::Fail);
            }
            Ok(CommandOutcome::Continue)
        }
        // ensure_exactly: require exactly `stride` bits remaining.
        BsMatchCommand::EnsureExactly { stride } => {
            if ctx.bits_remaining() != *stride as usize {
                return Ok(CommandOutcome::Fail);
            }
            Ok(CommandOutcome::Continue)
        }
        // integer: extract size*unit bits as an integer into dst.
        BsMatchCommand::Integer {
            flags,
            size,
            unit,
            dst,
            ..
        } => {
            let num_bits = (*size as usize) * (*unit as usize);
            match ctx.get_integer(num_bits, term_flags(*flags)) {
                Ok(term) => {
                    writes.push((*dst, term));
                    Ok(CommandOutcome::Continue)
                }
                Err(BitExtractError::NotEnoughBits) => Ok(CommandOutcome::Fail),
                Err(BitExtractError::Unaligned) => unreachable!("integers are never byte-sliced"),
            }
        }
        // binary: extract size*unit bits (or all remaining) as a sub-binary.
        BsMatchCommand::Binary {
            size, unit, dst, ..
        } => {
            let result = match size {
                Some(s) => {
                    let num_bits = (*s as usize) * (*unit as usize);
                    ctx.get_binary(num_bits)
                }
                None => ctx.get_tail(),
            };
            match result {
                Ok(term) => {
                    writes.push((*dst, term));
                    Ok(CommandOutcome::Continue)
                }
                Err(BitExtractError::NotEnoughBits) => Ok(CommandOutcome::Fail),
                Err(BitExtractError::Unaligned) => Err(InterpError::UnsupportedInstruction {
                    name: "bs_match binary: non-byte-aligned sub-binary (bitstring deferred)",
                }),
            }
        }
        // =:= : read `bits` bits and require they equal the literal value.
        BsMatchCommand::Eq { bits, value } => match ctx.match_eq(*bits as usize, *value) {
            Ok(true) => Ok(CommandOutcome::Continue),
            Ok(false) => Ok(CommandOutcome::Fail),
            Err(_) => Ok(CommandOutcome::Fail),
        },
        // skip: advance by `stride` bits.
        BsMatchCommand::Skip { stride } => match ctx.skip(*stride as usize) {
            Ok(()) => Ok(CommandOutcome::Continue),
            Err(_) => Ok(CommandOutcome::Fail),
        },
        // get_tail: bind the remaining bits as a sub-binary into dst.
        BsMatchCommand::GetTail { unit, dst, .. } => {
            // The tail length must be a multiple of unit (BEAM checks this via
            // an ensure command before get_tail, but verify defensively).
            if *unit > 1 && !ctx.bits_remaining().is_multiple_of(*unit as usize) {
                return Ok(CommandOutcome::Fail);
            }
            match ctx.get_tail() {
                Ok(term) => {
                    writes.push((*dst, term));
                    Ok(CommandOutcome::Continue)
                }
                Err(BitExtractError::NotEnoughBits) => Ok(CommandOutcome::Fail),
                Err(BitExtractError::Unaligned) => Err(InterpError::UnsupportedInstruction {
                    name: "bs_match get_tail: non-byte-aligned tail (bitstring deferred)",
                }),
            }
        }
    }
}

/// `bs_get_tail` -- standalone tail extraction (not folded into bs_match).
pub(crate) fn get_tail<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    src: &Operand,
    dst: Register,
) -> Result<(), InterpError> {
    let src_reg = ctx_register(src)?;
    let mut value = eval_operand(src, process)?;
    let term = {
        let ctx = value
            .as_match_context_mut()
            .ok_or(InterpError::UnsupportedInstruction {
                name: "bs_get_tail: source register did not hold a match context",
            })?;
        match ctx.get_tail() {
            Ok(t) => t,
            Err(BitExtractError::Unaligned) => {
                return Err(InterpError::UnsupportedInstruction {
                    name: "bs_get_tail: non-byte-aligned tail (bitstring deferred)",
                });
            }
            Err(BitExtractError::NotEnoughBits) => unreachable!("get_tail consumes all remaining"),
        }
    };
    // Write the advanced context back, then the tail.
    store_register(src_reg, value, process)?;
    store_register(dst, term, process)?;
    process.ip += 1;
    Ok(())
}

/// `bs_get_position` -- save the current bit position into `dst` as an integer.
pub(crate) fn get_position<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    ctx: &Operand,
    dst: Register,
) -> Result<(), InterpError> {
    let value = eval_operand(ctx, process)?;
    let pos = value
        .as_match_context()
        .ok_or(InterpError::UnsupportedInstruction {
            name: "bs_get_position: register did not hold a match context",
        })?
        .bit_pos();
    store_register(dst, Term::int(pos as i64), process)?;
    process.ip += 1;
    Ok(())
}

/// `bs_set_position` -- restore a saved bit position into the match context.
pub(crate) fn set_position<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    ctx: &Operand,
    pos: &Operand,
) -> Result<(), InterpError> {
    let ctx_reg = ctx_register(ctx)?;
    let pos_value = eval_operand(pos, process)?;
    let new_pos = i64::try_from(pos_value).map_err(|_| InterpError::UnsupportedInstruction {
        name: "bs_set_position: position operand was not an integer",
    })?;
    let mut value = eval_operand(ctx, process)?;
    {
        let context = value
            .as_match_context_mut()
            .ok_or(InterpError::UnsupportedInstruction {
                name: "bs_set_position: register did not hold a match context",
            })?;
        context.set_bit_pos(new_pos as usize);
    }
    store_register(ctx_reg, value, process)?;
    process.ip += 1;
    Ok(())
}
