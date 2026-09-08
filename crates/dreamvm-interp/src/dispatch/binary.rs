//! Binary opcode handlers: the match/consume side and the construct/produce
//! side.
//!
//! Match side: `bs_start_match3` / `bs_start_match4`, the `bs_match` combined
//! command interpreter, `bs_get_tail`, and `bs_get_position` /
//! `bs_set_position`.
//!
//! Construct side: `bs_create_bin` (the OTP 25+ combined construction opcode),
//! which assembles a binary from a typed segment list via
//! [`dreamvm_term::BinaryBuilder`]. OTP 28 emits *only* `bs_create_bin` for
//! construction -- the legacy `bs_init*` / `bs_put_*` family does not appear
//! in OTP 28 `.beam` output, so it is not implemented.
//!
//! # Match model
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
//! OTP source: `erl_bits.c` (`erts_bs_start_match_3`,
//! `erts_bs_get_integer_2`, `erts_bs_get_binary_2`),
//! `ops.tab` (`bs_match`), and
//! `erl_bits.c` (`erts_bs_put_integer` et al.) for the
//! construction side.

use dreamvm_ir::{
    BsConstructSegment, BsFieldFlags, BsMatchCommand, BsStartMode, Label, Operand, Register,
};
use dreamvm_term::{
    BinaryBuilder, BinaryMatchContext, BitExtractError, BuildError, BuildFlags, FieldFlags,
    ReprOwned, ReprView, Term, ValueFail,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    OtpUtfSizingRole, OwnedBitstringBytes, RegionSetBinarySizeInteger, RegionSetNumber,
    RegionSetTermRef, RegionSetWritableAppendMode, SelectedBinaryBuilderReservationFailure,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{WritableAppendMode, WritableAppendRejection};
use smallvec::SmallVec;

use crate::ActiveExecutionModule as DreamModule;

#[cfg(feature = "test-observability")]
use std::cell::Cell;

/// Exact caller-thread counters for one focused `bs_match` measurement.
///
/// This surface exists only with `test-observability`. Normal builds compile
/// out both the storage and every recording call on the binary-match hot path.
#[cfg(feature = "test-observability")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BsMatchObservability {
    /// Interpreter or native-shim `bs_match` dispatch entries.
    pub match_attempts: u64,
    /// Entries into the shared command-semantics helper.
    pub helper_core_entries: u64,
    /// Attempts that projected a uniquely owned context for in-place work.
    pub unique_projections: u64,
    /// Attempts that cloned a shared context before running the helper.
    pub shared_fallbacks: u64,
    /// Successful helpers whose advanced cursor became observable.
    pub cursor_commits: u64,
    /// Mismatching helpers that restored the saved cursor.
    pub mismatch_rollbacks: u64,
}

/// One focused binary-match event recorded by interpreter or JIT dispatch.
#[cfg(feature = "test-observability")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BsMatchObservabilityEvent {
    /// A `bs_match` handler or native shim was entered.
    MatchAttempt,
    /// The shared command helper was entered.
    HelperCoreEntry,
    /// A unique context was projected for in-place mutation.
    UniqueProjection,
    /// A shared context required the clone-and-commit fallback.
    SharedFallback,
    /// A successful command list committed its advanced cursor.
    CursorCommit,
    /// A command mismatch restored the saved cursor.
    MismatchRollback,
}

#[cfg(feature = "test-observability")]
struct BsMatchObservabilityCells {
    match_attempts: Cell<u64>,
    helper_core_entries: Cell<u64>,
    unique_projections: Cell<u64>,
    shared_fallbacks: Cell<u64>,
    cursor_commits: Cell<u64>,
    mismatch_rollbacks: Cell<u64>,
}

#[cfg(feature = "test-observability")]
thread_local! {
    static BS_MATCH_OBSERVABILITY: BsMatchObservabilityCells =
        const { BsMatchObservabilityCells {
            match_attempts: Cell::new(0),
            helper_core_entries: Cell::new(0),
            unique_projections: Cell::new(0),
            shared_fallbacks: Cell::new(0),
            cursor_commits: Cell::new(0),
            mismatch_rollbacks: Cell::new(0),
        } };
}

/// Record one caller-thread event for the focused binary-match probe.
///
/// The JIT shim calls this same surface so interpreter and native execution
/// use one event vocabulary. It is absent when `test-observability` is off.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
#[inline]
pub fn record_bs_match_observability(event: BsMatchObservabilityEvent) {
    BS_MATCH_OBSERVABILITY.with(|counters| {
        let counter = match event {
            BsMatchObservabilityEvent::MatchAttempt => &counters.match_attempts,
            BsMatchObservabilityEvent::HelperCoreEntry => &counters.helper_core_entries,
            BsMatchObservabilityEvent::UniqueProjection => &counters.unique_projections,
            BsMatchObservabilityEvent::SharedFallback => &counters.shared_fallbacks,
            BsMatchObservabilityEvent::CursorCommit => &counters.cursor_commits,
            BsMatchObservabilityEvent::MismatchRollback => &counters.mismatch_rollbacks,
        };
        counter.set(counter.get().wrapping_add(1));
    });
}

/// Read the focused binary-match counters for the calling thread.
#[cfg(feature = "test-observability")]
#[inline]
pub fn bs_match_observability_snapshot() -> BsMatchObservability {
    BS_MATCH_OBSERVABILITY.with(|counters| BsMatchObservability {
        match_attempts: counters.match_attempts.get(),
        helper_core_entries: counters.helper_core_entries.get(),
        unique_projections: counters.unique_projections.get(),
        shared_fallbacks: counters.shared_fallbacks.get(),
        cursor_commits: counters.cursor_commits.get(),
        mismatch_rollbacks: counters.mismatch_rollbacks.get(),
    })
}

/// Reset the focused binary-match counters for the calling thread.
#[cfg(feature = "test-observability")]
#[inline]
pub fn reset_bs_match_observability() {
    BS_MATCH_OBSERVABILITY.with(|counters| {
        counters.match_attempts.set(0);
        counters.helper_core_entries.set(0);
        counters.unique_projections.set(0);
        counters.shared_fallbacks.set(0);
        counters.cursor_commits.set(0);
        counters.mismatch_rollbacks.set(0);
    });
}

/// Deferred `bs_match` register writes, applied only on full match success.
///
/// A single match rarely binds more than a handful of fields (a `<<F:32,
/// Rest/binary>>` walk binds one integer per step), so the writes stay inline
/// on the stack -- no per-`bs_match` heap allocation on the binary-parse hot
/// path. A match that binds more than four fields spills to the heap once,
/// which is correct and rare.
///
/// Public so the JIT `shim_bs_match` can apply the same extracted-write set the
/// interpreter produces (both drive [`run_bs_match_commands`]).
pub type MatchWrites = SmallVec<[(Register, Term); 4]>;

use crate::{InterpError, ProcessImpl, SchedulingPolicy, resolve_label};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::{eval_operand, register_slot_mut, store_register};

/// Map `dreamvm_ir::BsFieldFlags` onto `dreamvm_term::FieldFlags`.
fn term_flags(f: BsFieldFlags) -> FieldFlags {
    FieldFlags {
        little: f.little,
        signed: f.signed,
        native: f.native,
    }
}

/// Map `dreamvm_ir::BsFieldFlags` onto the construction-side
/// `dreamvm_term::BuildFlags` (drops `signed`, which does not affect layout).
fn build_flags(f: BsFieldFlags) -> BuildFlags {
    BuildFlags {
        little: f.little,
        native: f.native,
    }
}

/// The register backing an operand, or an error if the operand is a literal.
///
/// `bs_start_match*` and `bs_match` always target a register for the match
/// context; a literal there is a corrupt-bytecode invariant violation.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ctx_register(op: &Operand) -> Result<Register, InterpError> {
    match op {
        Operand::Register(reg) => Ok(*reg),
        Operand::Literal(_) => Err(InterpError::UnsupportedInstruction {
            opcode: 0, // internal: shared guard across multiple bs_* opcodes
            name: "bs_* context operand was a literal, expected a register",
        }),
    }
}

/// Branch to `fail`, or -- when `fail` is [`Label::NO_FAIL`] -- surface
/// [`InterpError::GuardFailedNoBranch`]. A `no_fail`/`resume` start-match
/// hint means the compiler proved the value was a bitstring, so reaching the
/// no-branch path on a non-bitstring is a bytecode invariant violation.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
/// `Resume` only reuses or moves the supplied context. The other modes build a
/// fresh context from a bitstring and either branch or fail without a target.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn start_match<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    mode: BsStartMode,
    src: &Operand,
    dst: Register,
) -> Result<(), InterpError> {
    if mode == BsStartMode::Resume {
        if matches!(src, Operand::Register(register) if *register == dst) {
            process.ip += 1;
            return Ok(());
        }
        let context = eval_operand(src, process, module)?;
        store_register(dst, context, process)?;
        process.ip += 1;
        return Ok(());
    }

    let value = eval_operand(src, process, module)?;

    // OTP's internal match context is itself a bitstring. Starting again from
    // one allocates a fresh context at the current cursor; only the explicit
    // `resume` mode above performs an allocation-free move.
    if let Some(ctx) = value.as_match_context() {
        store_register(dst, Term::match_context(ctx.clone()), process)?;
        process.ip += 1;
        Ok(())
    } else if let Some(ctx) = value.binary_match_context() {
        // Whole binaries and large sub-binaries share their backing allocation.
        // The context preserves a sub-binary's byte offset without exposing it.
        store_register(dst, Term::match_context(ctx), process)?;
        process.ip += 1;
        Ok(())
    } else if let Some(bb) = value.as_bit_binary() {
        let ctx = BinaryMatchContext::from_bitstring(bb);
        store_register(dst, Term::match_context(ctx), process)?;
        process.ip += 1;
        Ok(())
    } else {
        match mode {
            BsStartMode::Branch(fail) => branch_fail(process, module, fail),
            BsStartMode::NoFail => Err(InterpError::GuardFailedNoBranch),
            BsStartMode::Resume => unreachable!("resume returns before context construction"),
        }
    }
}

/// `bs_match` -- run a command list against the match context in `ctx`.
///
/// Commands execute left-to-right; on full success the advanced context and all
/// extracted register values are committed and the IP advances. On any mismatch
/// the handler branches to `fail`, leaving the context register at its pre-match
/// position.
///
/// # Two paths, one semantics
///
/// The context register almost always *uniquely* owns its boxed match context
/// (the compiler threads it linearly: `bs_start_match3 x -> x`, `bs_match x`,
/// then a tail call carrying `x`). In that case the commands advance the
/// context IN PLACE -- no per-field clone of the context, no fresh box for the
/// advanced copy, no drop of the previous one. This is the binary-parse hot
/// path: a `<<F:32, Rest/binary>>` walk over a 1 MiB binary is 262144 field
/// extractions per pass, and the clone-and-rebox churn dominated it (`bs_match`
/// + boxed-term drop/alloc were ~54% of the row's instructions).
///
/// The only state a command mutates on the context is `bit_pos` (`base` and
/// `bit_end` are invariant across a match), so saving `bit_pos` before the
/// command list and restoring it on a mismatch reproduces BEAM's
/// commit-nothing-on-failure contract exactly -- byte-for-byte the same
/// observable result as the clone-and-writeback path.
///
/// When the context is *shared* (a compiler-emitted register copy bumped the
/// box's refcount) the in-place borrow is unsafe (it would alias the mutation
/// into the sibling), so [`Term::match_context_mut_unique`] returns `None` and
/// we fall back to the clone path -- always correct, just not allocation-free.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn bs_match<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    ctx: &Operand,
    commands: &[BsMatchCommand],
) -> Result<(), InterpError> {
    #[cfg(feature = "test-observability")]
    record_bs_match_observability(BsMatchObservabilityEvent::MatchAttempt);

    let ctx_reg = ctx_register(ctx)?;

    // Fast path: advance a uniquely-owned context in place (no clone / re-box).
    match run_match_in_place(process, ctx_reg, commands)? {
        InPlaceOutcome::Committed => {
            process.ip += 1;
            return Ok(());
        }
        InPlaceOutcome::Failed => return branch_fail(process, module, fail),
        InPlaceOutcome::NotApplicable => {}
    }

    // Slow path: the context is shared (or the register does not hold a unique
    // boxed match context). Run the commands against a CLONE, committing the
    // advanced context + extracted values back only on full success.
    let value = eval_operand(ctx, process, module)?;
    let mut working = match value.as_match_context() {
        Some(c) => {
            #[cfg(feature = "test-observability")]
            record_bs_match_observability(BsMatchObservabilityEvent::SharedFallback);
            c.clone()
        }
        None => {
            // The ctx register did not hold a match context. The compiler
            // always pairs bs_match with a preceding bs_start_match, so this
            // is a bytecode invariant violation rather than a match failure.
            return Err(InterpError::UnsupportedInstruction {
                opcode: 182, // bs_match
                name: "bs_match: context register did not hold a match context",
            });
        }
    };

    let writes = match run_bs_match_commands(&mut working, commands)? {
        Some(writes) => writes,
        None => return branch_fail(process, module, fail),
    };

    // Commit: advanced context back to its register, then extracted values.
    store_register(ctx_reg, Term::match_context(working), process)?;
    for (reg, term) in writes {
        store_register(reg, term, process)?;
    }
    process.ip += 1;
    Ok(())
}

/// Outcome of the in-place `bs_match` attempt ([`run_match_in_place`]).
#[cfg(not(feature = "term-heap-kernel-migration"))]
enum InPlaceOutcome {
    /// The command list matched; the context is advanced in its register and the
    /// extracted values are written. The caller advances IP.
    Committed,
    /// A command mismatched; the context position was rolled back and no
    /// register write was applied. The caller branches to `fail`.
    Failed,
    /// The register does not *uniquely* own a boxed match context, so the
    /// in-place borrow is not safe. The caller uses the clone path.
    NotApplicable,
}

/// Try to run `commands` by advancing the context in `ctx_reg` IN PLACE.
///
/// Precondition for the in-place borrow: the register must uniquely own its
/// boxed match context ([`Term::match_context_mut_unique`] enforces this and
/// returns `None` otherwise -> [`InPlaceOutcome::NotApplicable`]). The context
/// position (`bit_pos`) is saved before the loop and restored on a mismatch, so
/// a failed match leaves the register exactly as BEAM does -- unchanged.
///
/// The extracted register writes are buffered and applied only after the
/// context borrow ends (so `store_register` can re-borrow `process`), and only
/// on full success -- a failed match discards them, writing nothing, matching
/// the clone path's ordering (context committed, then extracted values).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn run_match_in_place<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    ctx_reg: Register,
    commands: &[BsMatchCommand],
) -> Result<InPlaceOutcome, InterpError> {
    // The context borrow is confined to this block; `store_register` below
    // re-borrows `process` after it ends.
    let writes = {
        let slot = match register_slot_mut(ctx_reg, process)? {
            Some(s) => s,
            None => return Ok(InPlaceOutcome::NotApplicable),
        };
        let mctx = match slot.match_context_mut_unique() {
            Some(c) => c,
            None => return Ok(InPlaceOutcome::NotApplicable),
        };
        #[cfg(feature = "test-observability")]
        record_bs_match_observability(BsMatchObservabilityEvent::UniqueProjection);
        match run_bs_match_commands(mctx, commands)? {
            Some(writes) => writes,
            None => return Ok(InPlaceOutcome::Failed),
        }
    };

    for (reg, term) in writes {
        store_register(reg, term, process)?;
    }
    Ok(InPlaceOutcome::Committed)
}

/// Run a `bs_match` command list against `ctx`, advancing it in place.
///
/// Saves the context position before the command list and restores it on any
/// command mismatch, so a failed match leaves the context exactly where BEAM
/// does (commit-nothing-on-failure). Returns `Ok(Some(writes))` on a full match
/// -- the context is advanced and `writes` are the extracted register bindings
/// the caller must apply -- or `Ok(None)` on a mismatch (position rolled back,
/// nothing to write).
///
/// This is the single source of `bs_match` command semantics: the interpreter's
/// in-place fast path (`run_match_in_place`) and the JIT `shim_bs_match` both
/// call it, so a native bit-syntax field walk decodes byte-identically to the
/// interpreter. Only `bit_pos` is mutated on `ctx` (`base`/`bit_end` are
/// invariant across a match), which is what makes the save/restore rollback
/// exact.
///
/// # Errors
///
/// The `Result` return type matches `run_command`'s per-command shape, but
/// no current `BsMatchCommand` variant's handler returns `Err`: every
/// command distinguishes a genuine bit-syntax mismatch from an actual
/// interpreter fault by returning `Ok(CommandOutcome::Fail)` (rolled back
/// here) rather than propagating an error, and the remaining
/// `BitExtractError` variants each command cannot produce are asserted
/// `unreachable!` rather than mapped to `Err`.
///
/// # Panics
///
/// Never in practice: the rollback path calls
/// [`BinaryMatchContext::set_bit_pos`] with `saved_pos`, a value this same
/// context returned from `bit_pos()` moments earlier, so it can never
/// exceed the context's own `bit_end`, the only condition
/// `set_bit_pos` rejects.
pub fn run_bs_match_commands(
    ctx: &mut BinaryMatchContext,
    commands: &[BsMatchCommand],
) -> Result<Option<MatchWrites>, InterpError> {
    #[cfg(feature = "test-observability")]
    record_bs_match_observability(BsMatchObservabilityEvent::HelperCoreEntry);

    let saved_pos = ctx.bit_pos();
    let mut writes = MatchWrites::new();
    for cmd in commands {
        match run_command(ctx, cmd, &mut writes)? {
            CommandOutcome::Continue => {}
            CommandOutcome::Fail => {
                // Roll back the sole mutated state (position); base/bit_end
                // never moved. Nothing is committed.
                ctx.set_bit_pos(saved_pos)
                    .expect("saved cursor position came from this context");
                #[cfg(feature = "test-observability")]
                record_bs_match_observability(BsMatchObservabilityEvent::MismatchRollback);
                return Ok(None);
            }
        }
    }
    #[cfg(feature = "test-observability")]
    record_bs_match_observability(BsMatchObservabilityEvent::CursorCommit);
    Ok(Some(writes))
}

/// Whether a command matched (continue) or failed (branch to `fail`).
enum CommandOutcome {
    Continue,
    Fail,
}

/// Resolve a fixed combined-command field width without truncation.
///
/// Lowered BEAM commands have already passed this bound. The checked runtime
/// path also keeps hand-built IR and decoded internal artifacts from turning
/// an impossible positive field into a debug panic or a wrapped release read.
fn fixed_bs_match_field_bits(size: u64, unit: u32) -> Option<usize> {
    usize::try_from(u128::from(size) * u128::from(unit)).ok()
}

/// Execute a single `bs_match` command against the working context.
///
/// `NotEnoughBits` maps to a match failure (branch). A non-byte-aligned
/// binary/tail result is no longer an error: `slice_bits` returns a
/// sub-byte `Repr::BitBinary` for it (demoting a byte-aligned result back to
/// `Repr::Binary`), so the only remaining bit-extraction failure here is the
/// length shortfall.
fn run_command(
    ctx: &mut BinaryMatchContext,
    cmd: &BsMatchCommand,
    writes: &mut MatchWrites,
) -> Result<CommandOutcome, InterpError> {
    match cmd {
        // The loader proved this encoded bit count cannot be satisfied by any
        // representable bitstring. OTP rewrites the corresponding TAG_o tail
        // test directly to the failure jump.
        BsMatchCommand::NeverMatches => Ok(CommandOutcome::Fail),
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
            let Some(num_bits) = fixed_bs_match_field_bits(*size, *unit) else {
                return Ok(CommandOutcome::Fail);
            };
            match ctx.get_integer(num_bits, term_flags(*flags)) {
                Ok(term) => {
                    writes.push((*dst, term));
                    Ok(CommandOutcome::Continue)
                }
                Err(BitExtractError::NotEnoughBits) => Ok(CommandOutcome::Fail),
                Err(BitExtractError::InvalidUtf8) => {
                    unreachable!("get_integer never returns InvalidUtf8")
                }
                Err(BitExtractError::InvalidFloatSize) | Err(BitExtractError::NonFiniteFloat) => {
                    unreachable!("get_integer never returns a float-only error")
                }
            }
        }
        // binary: extract size*unit bits (or all remaining) as a sub-binary.
        BsMatchCommand::Binary {
            size, unit, dst, ..
        } => {
            let result = match size {
                Some(s) => {
                    let Some(num_bits) = fixed_bs_match_field_bits(*s, *unit) else {
                        return Ok(CommandOutcome::Fail);
                    };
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
                Err(BitExtractError::InvalidUtf8) => {
                    unreachable!("get_binary never returns InvalidUtf8")
                }
                Err(BitExtractError::InvalidFloatSize) | Err(BitExtractError::NonFiniteFloat) => {
                    unreachable!("get_binary never returns a float-only error")
                }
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
        // utf8: decode one UTF-8 code point and store in dst.
        //
        // Mirrors the standalone bs_get_utf8 opcode path (`get_utf8` above)
        // but operates on the BinaryMatchContext directly within run_command.
        // OTP 29 emits bs_get_utf8 as a standalone opcode; this arm handles
        // the command-list form for forward-compat.
        BsMatchCommand::Utf8 { dst, .. } => match ctx.get_utf8() {
            Ok(cp) => {
                writes.push((*dst, cp));
                Ok(CommandOutcome::Continue)
            }
            Err(BitExtractError::NotEnoughBits) | Err(BitExtractError::InvalidUtf8) => {
                Ok(CommandOutcome::Fail)
            }
            Err(BitExtractError::InvalidFloatSize) | Err(BitExtractError::NonFiniteFloat) => {
                unreachable!("get_utf8 never returns a float-only error")
            }
        },
        // utf16: decode one UTF-16 code point.
        BsMatchCommand::Utf16 { flags, dst, .. } => match ctx.get_utf16(term_flags(*flags)) {
            Ok(cp) => {
                writes.push((*dst, cp));
                Ok(CommandOutcome::Continue)
            }
            Err(BitExtractError::NotEnoughBits) | Err(BitExtractError::InvalidUtf8) => {
                Ok(CommandOutcome::Fail)
            }
            Err(BitExtractError::InvalidFloatSize) | Err(BitExtractError::NonFiniteFloat) => {
                unreachable!("get_utf16 never returns a float-only error")
            }
        },
        // utf32: read 32 bits and validate as a Unicode scalar value.
        BsMatchCommand::Utf32 { flags, dst, .. } => match ctx.get_utf32(term_flags(*flags)) {
            Ok(cp) => {
                writes.push((*dst, cp));
                Ok(CommandOutcome::Continue)
            }
            Err(BitExtractError::NotEnoughBits) | Err(BitExtractError::InvalidUtf8) => {
                Ok(CommandOutcome::Fail)
            }
            Err(BitExtractError::InvalidFloatSize) | Err(BitExtractError::NonFiniteFloat) => {
                unreachable!("get_utf32 never returns a float-only error")
            }
        },
        // get_tail: bind the remaining bits as a sub-binary into dst WITHOUT
        // advancing the context position. OTP's `get_tail` `bs_match` command
        // builds the tail from `start..end` and never mutates `start`
        // (`erts_build_sub_bitstring`), so a later read of the SAME committed
        // context -- e.g. Elixir `URI.unpercent/3`, which binds the tail and
        // then continues reading the two hex bytes via a follow-on
        // `bs_get_integer2` -- still observes the unconsumed bits. Advancing
        // here committed an end-of-binary position and made every `%XX`
        // escape decode fail; the standalone `bs_get_tail` opcode already
        // mirrored OTP (see `get_tail` below), this command form did not.
        BsMatchCommand::GetTail { unit, dst, .. } => {
            // The tail length must be a multiple of unit (BEAM checks this via
            // an ensure command before get_tail, but verify defensively).
            if *unit > 1 && !ctx.bits_remaining().is_multiple_of(*unit as usize) {
                return Ok(CommandOutcome::Fail);
            }
            writes.push((*dst, ctx.tail_binary()));
            Ok(CommandOutcome::Continue)
        }
    }
}

/// `bs_get_tail` -- standalone tail extraction (not folded into bs_match).
///
/// OTP's `bs_get_tail` builds the tail sub-bitstring from `sb->start..sb->end`
/// and writes ONLY `$Dst`; it never mutates `sb->start` and never writes the
/// context register back (`erts/emulator/beam/emu/bs_instrs.tab`, the
/// `bs_get_tail.execute` body). DREAM must mirror that: the context's position
/// is left exactly where it was, so a later read of the same context register
/// -- e.g. `byte_size(Ctx)`, which OTP computes as `NBYTES(sb->end -
/// sb->start)` -- observes the unconsumed length.
///
/// This is the P0 HTTP/2 fix. A failable sub-byte function-clause pattern
/// lowers to `bs_get_position` (save start) -> `bs_match` -> `bs_set_position`
/// (restore start on the fail label) -> `bs_get_tail`. The fall-through clause
/// then reads `byte_size(Ctx)` on the SAME context register, so `bs_get_tail`
/// must leave that register's position untouched. Two pitfalls combine here:
///
/// 1. Writing the advanced context back to `src` (the obvious bug).
/// 2. The `unsafe-arena` flip (default-ON) makes a boxed `Term`
///    clone an `Arc<Boxed>` strong-count bump that SHARES the payload
///    (`tagged.rs::clone_word`). So advancing the context behind a mut borrow
///    of an `eval_operand` clone mutates the *register's* context IN PLACE,
///    corrupting it even without a write-back. (Flip-OFF clones deep-copy the
///    box, so the aliasing does not occur there, but the fix must be correct
///    in both states.)
///
/// We therefore take an INDEPENDENT owned context via `into_repr_owned`
/// (flip-ON: deep-clones the still-shared payload in `boxed_take`; flip-OFF:
/// moves the sole-owned deep copy out), advance THAT, and write only `$Dst`.
/// The source register is never read mutably and never written, so its
/// position is preserved exactly as OTP leaves `sb->start`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn get_tail<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    src: &Operand,
    dst: Register,
) -> Result<(), InterpError> {
    let value = eval_operand(src, process, module)?;
    // Own an independent context so advancing it cannot touch the register's
    // (possibly Arc-shared) copy under the unsafe-arena flip.
    let mut owned = match value.into_repr_owned() {
        ReprOwned::MatchContext(c) => c,
        _ => {
            return Err(InterpError::UnsupportedInstruction {
                opcode: 165, // bs_get_tail
                name: "bs_get_tail: source register did not hold a match context",
            });
        }
    };
    let term = {
        let ctx = &mut owned;
        match ctx.get_tail() {
            Ok(t) => t,
            Err(BitExtractError::NotEnoughBits) => unreachable!("get_tail consumes all remaining"),
            Err(BitExtractError::InvalidUtf8) => unreachable!("get_tail never returns InvalidUtf8"),
            Err(BitExtractError::InvalidFloatSize) | Err(BitExtractError::NonFiniteFloat) => {
                unreachable!("get_tail never returns InvalidFloatSize")
            }
        }
    };
    // Write ONLY the tail; the context register keeps its original position
    // (OTP's bs_get_tail does not write `$Src`).
    store_register(dst, term, process)?;
    process.ip += 1;
    Ok(())
}

/// `bs_get_position` -- save the current bit position into `dst` as an integer.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn get_position<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    ctx: &Operand,
    dst: Register,
) -> Result<(), InterpError> {
    let value = eval_operand(ctx, process, module)?;
    let pos = value
        .as_match_context()
        .ok_or_else(|| InterpError::UnsupportedInstruction {
            opcode: 167, // bs_get_position
            name: "bs_get_position: register did not hold a match context",
        })?
        .bit_pos();
    store_register(dst, Term::int(pos as i64), process)?;
    process.ip += 1;
    Ok(())
}

/// `bs_set_position` -- restore a saved bit position into the match context.
///
/// Guards against both negative positions (invalid; would wrap to a huge
/// `usize` and silently corrupt `bits_remaining()`) and positions beyond
/// the context end (also invalid; same underflow hazard on the next read).
/// Positions equal to the end are valid: they represent an exhausted
/// context (zero bits remaining), and `bs_get_position` produces them when
/// called on a fully consumed context.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn set_position<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    ctx: &Operand,
    pos: &Operand,
) -> Result<(), InterpError> {
    let ctx_reg = ctx_register(ctx)?;
    let pos_value = eval_operand(pos, process, module)?;
    let new_pos = i64::try_from(pos_value).map_err(|_| InterpError::UnsupportedInstruction {
        opcode: 168, // bs_set_position
        name: "bs_set_position: position operand was not an integer",
    })?;
    if new_pos < 0 {
        return Err(InterpError::UnsupportedInstruction {
            opcode: 168, // bs_set_position
            name: "bs_set_position: position is negative",
        });
    }
    let new_pos = new_pos as usize;
    let mut value = eval_operand(ctx, process, module)?;
    {
        let context =
            value
                .as_match_context_mut()
                .ok_or_else(|| InterpError::UnsupportedInstruction {
                    opcode: 168, // bs_set_position
                    name: "bs_set_position: register did not hold a match context",
                })?;
        context
            .set_bit_pos(new_pos)
            .map_err(|_| InterpError::UnsupportedInstruction {
                opcode: 168, // bs_set_position
                name: "bs_set_position: position exceeds binary length",
            })?;
    }
    store_register(ctx_reg, value, process)?;
    process.ip += 1;
    Ok(())
}

// ---------------------------------------------------------------------------
// Construction (bs_create_bin)
// ---------------------------------------------------------------------------

/// Frozen OTP ptab geometry used only by the UTF-16 sizing pass.
///
/// OTP's JIT compares an unvalidated UTF-16 operand's unsigned `Eterm` word
/// while it sizes the whole construction. Internal pid and port immediates
/// therefore depend on the configured process and port table geometry. The
/// dispatcher snapshots both limits before entering the opcode so this helper
/// never reaches back into scheduler authority during construction. UTF-8 is
/// different: the JIT validates its operand during sizing and can fail before
/// the leading append takes effect.
#[derive(Clone, Copy)]
pub(crate) struct OtpUtfSizingContext {
    process: OtpPtabSizingGeometry,
    port: OtpPtabSizingGeometry,
}

impl OtpUtfSizingContext {
    pub(crate) fn from_limits(process_limit: u32, port_limit: u32) -> Self {
        Self {
            process: OtpPtabSizingGeometry::new(process_limit),
            port: OtpPtabSizingGeometry::new(port_limit),
        }
    }

    pub(crate) fn otp_defaults() -> Self {
        Self::from_limits(
            dreamvm_process::ProcessTable::DEFAULT_MAX_PROCESSES,
            dreamvm_port::PortTable::DEFAULT_MAX_PORTS,
        )
    }

    /// Encode the sizing-pass word used by OTP's UTF construction
    /// instructions.
    ///
    /// DREAM's physical tags are deliberately different, so this projects the
    /// corresponding OTP lexical role instead of inspecting
    /// [`Term::raw_word`]. External identities and heap roles sort above every
    /// relevant threshold.
    fn word(self, value: &Term) -> u64 {
        match value.view() {
            ReprView::Int(value) if (OTP_SMALL_MIN..=OTP_SMALL_MAX).contains(&value) => {
                otp_small_word(value)
            }
            ReprView::Atom(atom) => (u64::from(atom.index()) << 6) | 0x0b,
            ReprView::Nil => 0x3b,
            ReprView::Pid(pid) if pid.is_internal() => {
                let data = (u64::from(pid.serial()) << 28) | u64::from(pid.id());
                self.process.word(data, 0x03)
            }
            ReprView::Port(port) if port.is_internal() => self.port.word(port.id(), 0x07),
            _ => u64::MAX,
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_small_word(self, value: i64) -> u64 {
        if (OTP_SMALL_MIN..=OTP_SMALL_MAX).contains(&value) {
            otp_small_word(value)
        } else {
            u64::MAX
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_atom_word(self, index: u32) -> u64 {
        (u64::from(index) << 6) | 0x0b
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_pid_data_word(self, id: u32, serial: u32) -> u64 {
        self.process
            .word((u64::from(serial) << 28) | u64::from(id), 0x03)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_port_data_word(self, id: u64) -> u64 {
        self.port.word(id, 0x07)
    }
}

const OTP_SMALL_MIN: i64 = -(1_i64 << 59);
const OTP_SMALL_MAX: i64 = (1_i64 << 59) - 1;

/// OTP's 64-bit `ErtsPTab` cache-line permutation for one configured table.
#[derive(Clone, Copy)]
struct OtpPtabSizingGeometry {
    bits: u32,
}

impl OtpPtabSizingGeometry {
    const MAX_SIZE: u32 = 1 << 27;
    const DATA_MASK: u64 = (1_u64 << 60) - 1;

    fn new(configured_limit: u32) -> Self {
        let normalized = configured_limit
            .max(8)
            .checked_next_power_of_two()
            .unwrap_or(Self::MAX_SIZE)
            .min(Self::MAX_SIZE);
        Self {
            bits: normalized.ilog2(),
        }
    }

    fn word(self, data: u64, tag: u64) -> u64 {
        // Pinned OTP 29 is 64-bit with 64-byte cache lines and 8-byte atomic
        // table entries. Eight indices occupy one cache line, so ptab_init
        // rotates the configured-width low field by three bits.
        let data = data & Self::DATA_MASK;
        let cache_line_index_bits = self.bits - 3;
        let cache_line_mask = (1_u64 << cache_line_index_bits) - 1;
        let index_mask = (1_u64 << self.bits) - 1;
        let physical_index =
            ((data & cache_line_mask) << 3) | ((data >> cache_line_index_bits) & 0x07);
        let physical_data = (data & !index_mask) | physical_index;
        (physical_data << 4) | tag
    }
}

/// `bs_create_bin` -- build a binary by appending each segment, store in `dst`.
///
/// Segments are appended left-to-right into a [`BinaryBuilder`]. A bad segment
/// value (`badarg`) or an over-large size (`system_limit`) branches to `fail`
/// or, when `fail == Label::NO_FAIL`, raises the corresponding exception. A
/// genuinely non-byte-aligned result (e.g. `<<1:1>>`) now materialises as a
/// `Repr::BitBinary`; a byte-aligned result demotes to `Repr::Binary`
/// (see [`BinaryBuilder::finish`]).
///
/// OTP source: `erts/emulator/beam/erl_bits.c` `erts_bs_put_integer:1019`,
/// `erts_new_bs_put_binary`, `erts_bs_put_utf8:1330`, `erts_bs_put_utf16`,
/// `erts_bs_put_float`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn create_bin<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    dst: Register,
    segments: &[BsConstructSegment],
    utf_sizing: OtpUtfSizingContext,
) -> Result<(), InterpError> {
    #[cfg(feature = "test-observability")]
    {
        create_bin_inner(process, module, fail, dst, segments, utf_sizing, None)
    }
    #[cfg(not(feature = "test-observability"))]
    {
        create_bin_inner(process, module, fail, dst, segments, utf_sizing)
    }
}

#[cfg(all(
    test,
    feature = "test-observability",
    not(feature = "term-heap-kernel-migration")
))]
fn create_bin_with_writable_limit_for_test<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    dst: Register,
    segments: &[BsConstructSegment],
    utf_sizing: OtpUtfSizingContext,
    writable_limit: u64,
) -> Result<(), InterpError> {
    create_bin_inner(
        process,
        module,
        fail,
        dst,
        segments,
        utf_sizing,
        Some(writable_limit),
    )
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn create_bin_inner<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    dst: Register,
    segments: &[BsConstructSegment],
    utf_sizing: OtpUtfSizingContext,
    #[cfg(feature = "test-observability")] writable_limit: Option<u64>,
) -> Result<(), InterpError> {
    let (append, rest) = match segments.first() {
        Some(first @ BsConstructSegment::Append { .. }) => (Some(first), &segments[1..]),
        _ => (None, segments),
    };

    // OTP first resolves only segment extents. Value validators that do not
    // affect sizing run after a leading append has already changed the source
    // BinRef's capacity and writer state.
    let sizing = match size_create_bin_tail(process, module, rest, utf_sizing)? {
        Ok(sizing) => sizing,
        Err((segment, rejection)) => {
            return finish_build_error(process, module, fail, segment, rejection);
        }
    };
    let mut builder = match BinaryBuilder::try_with_bit_capacity(sizing.bits) {
        Ok(builder) => builder,
        Err(BuildError::SystemLimit) => {
            return finish_build_error(
                process,
                module,
                fail,
                sizing.reserve_segment,
                SegmentFail::SystemLimit {
                    type_atom: sizing.reserve_type_atom,
                    value: sizing.reserve_value,
                },
            );
        }
        Err(BuildError::Badarg(_)) => {
            unreachable!("reserving a known bit extent has no value validator")
        }
    };

    let mut staged = if let Some(append) = append {
        let BsConstructSegment::Append {
            value,
            unit,
            private,
            ..
        } = append
        else {
            unreachable!()
        };
        let source = match read_append_accumulator(process, module, value, *unit)? {
            Ok(source) => source,
            Err(rejection) => {
                return finish_build_error(process, module, fail, append.seg() as usize, rejection);
            }
        };
        let mode = if *private {
            WritableAppendMode::Private
        } else {
            WritableAppendMode::Checked
        };
        #[cfg(feature = "test-observability")]
        let result = match writable_limit {
            Some(limit) => {
                source.stage_writable_bitstring_with_limit_for_test(sizing.bits as u64, mode, limit)
            }
            None => source.stage_writable_bitstring(sizing.bits as u64, mode),
        };
        #[cfg(not(feature = "test-observability"))]
        let result = source.stage_writable_bitstring(sizing.bits as u64, mode);
        let staged = match result {
            Ok(staged) => staged,
            Err(failure) => {
                let rejection = match failure.rejection {
                    WritableAppendRejection::SystemLimit => SegmentFail::SystemLimit {
                        type_atom: "binary",
                        value: failure.source,
                    },
                    WritableAppendRejection::NotBitstring => {
                        unreachable!("the append segment classified its source before construction")
                    }
                };
                return finish_build_error(process, module, fail, append.seg() as usize, rejection);
            }
        };
        // Phase 1 is irreversible. Charge it before any later put can fail or
        // enter destination-owned exception materialization.
        charge_copy_reductions(process, staged.copied_bits());
        Some(staged)
    } else {
        None
    };

    for segment in rest {
        match apply_segment(process, module, &mut builder, segment)? {
            Ok(copied_bits) => charge_copy_reductions(process, copied_bits),
            Err(rejection) => {
                // Dropping `staged` retires its exact current writer. Capacity,
                // apparent extent, earlier copy charges, source registers, and
                // the untouched destination remain observable exactly as OTP.
                drop(staged.take());
                return finish_build_error(
                    process,
                    module,
                    fail,
                    segment.seg() as usize,
                    rejection,
                );
            }
        }
    }

    let term = match staged {
        Some(staged) => {
            let (tail, tail_bits) = builder.finish_bits();
            staged.finish(&tail, tail_bits).term
        }
        None => builder.finish(),
    };
    store_register(dst, term, process)?;
    process.ip += 1;
    Ok(())
}

/// How many bits of bitstring payload one reduction buys.
///
/// OTP's `ERL_BITS_PER_REDUCTION` (`erts/emulator/beam/erl_bits.h`): 8 KiB of
/// bits, i.e. 1 KiB of data per reduction. Every OTP path that copies
/// bitstring payload during construction charges at exactly this rate. The
/// `erts_bs_put_binary`, `erts_bs_put_binary_all`, and copying append paths
/// `erts_bs_append_checked` / `erts_bs_private_append_checked` all end in
/// `BUMP_REDS(p, bits / ERL_BITS_PER_REDUCTION)`.
const BITS_PER_REDUCTION: u64 = 8 * 1024;

/// The accumulator allocation `bs_init_writable` takes when its size operand is
/// not a usable hint. OTP's `erts_bs_init_writable` starts from `Uint bin_size
/// = 1024` and only overrides it for a non-negative small.
const DEFAULT_WRITABLE_BYTES: usize = 1024;

/// Select the initial accumulator allocation from OTP's exact small-integer
/// domain.
///
/// DREAM can encode one more magnitude bit directly than OTP. Values in that
/// wider immediate-only band are boxed integers on OTP and therefore take the
/// 1024-byte fallback rather than becoming an allocation hint.
#[must_use]
pub(crate) const fn writable_initial_capacity(small: Option<i64>) -> usize {
    match small {
        Some(value) if value >= 0 && value <= OTP_SMALL_MAX => value as usize,
        _ => DEFAULT_WRITABLE_BYTES,
    }
}

/// Whether a byte hint fits the selected and raw binary construction bound.
#[must_use]
pub(crate) fn writable_initial_capacity_within_system_limit(capacity: usize) -> bool {
    u64::try_from(capacity)
        .ok()
        .and_then(|bytes| bytes.checked_mul(8))
        .is_some_and(BinaryBuilder::bit_capacity_within_system_limit)
}

#[cfg(test)]
mod writable_initial_capacity_tests {
    use super::{
        DEFAULT_WRITABLE_BYTES, OTP_SMALL_MAX, writable_initial_capacity,
        writable_initial_capacity_within_system_limit,
    };

    #[test]
    fn accepts_only_nonnegative_otp_i60_hints() {
        assert_eq!(writable_initial_capacity(Some(0)), 0);
        assert_eq!(
            writable_initial_capacity(Some(OTP_SMALL_MAX)),
            usize::try_from(OTP_SMALL_MAX).expect("OTP small max fits usize")
        );
        assert_eq!(writable_initial_capacity(Some(-1)), DEFAULT_WRITABLE_BYTES);
        assert_eq!(
            writable_initial_capacity(Some(OTP_SMALL_MAX + 1)),
            DEFAULT_WRITABLE_BYTES
        );
        assert_eq!(writable_initial_capacity(None), DEFAULT_WRITABLE_BYTES);
        assert!(writable_initial_capacity_within_system_limit(
            DEFAULT_WRITABLE_BYTES
        ));
        assert!(!writable_initial_capacity_within_system_limit(
            (1_usize << 45) + 1
        ));
    }
}

/// Charge a `bs_create_bin` for the bitstring payload it copied.
///
/// Without this a process could copy an unbounded number of megabytes inside a
/// single reduction and never yield: `<<Big/binary, Big/binary>>` cost one
/// reduction regardless of how large `Big` was, so a process building large
/// binaries held its scheduler far past its slot. That is a scheduling-fairness
/// defect as much as a parity one, and `bs_construct_SUITE:reductions` is the
/// upstream assertion that pins it (it demands at least 2000 reductions for a
/// 2 MB copy; DREAM charged 14 for the whole four-copy battery).
///
/// Only payload copied OUT OF a bitstring source is charged, matching OTP:
/// integer, float, string, and utf segments have no `BUMP_REDS` in
/// `erl_bits.c`, and neither does a `private_append` that merely re-seeds the
/// accumulator without moving its bytes.
pub(crate) fn charge_selected_writable_copy_reductions<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    copied_bits: u64,
) {
    let reds = copied_bits / BITS_PER_REDUCTION;
    if reds > 0 {
        process.charge_reductions(u32::try_from(reds).unwrap_or(u32::MAX));
    }
}

fn charge_copy_reductions<P: SchedulingPolicy>(process: &mut ProcessImpl<P>, copied_bits: u64) {
    charge_selected_writable_copy_reductions(process, copied_bits);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct LegacyCreateBinSizing {
    bits: usize,
    reserve_segment: usize,
    reserve_type_atom: &'static str,
    reserve_value: Term,
}

/// Perform OTP's `i_bs_create_bin` sizing pass without running later puts.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn size_create_bin_tail<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    segments: &[BsConstructSegment],
    utf_sizing: OtpUtfSizingContext,
) -> Result<Result<LegacyCreateBinSizing, (usize, SegmentFail)>, InterpError> {
    let mut total = 0usize;
    let mut reserve_segment = 0usize;
    let mut reserve_type_atom = "binary";
    let mut reserve_value = Term::int(0);

    for segment in segments {
        let type_atom = segment_type_atom(segment);
        let sized = match size_create_bin_segment(process, module, segment, utf_sizing)? {
            Ok(sized) => sized,
            Err(rejection) => return Ok(Err((segment.seg() as usize, rejection))),
        };
        total = match total.checked_add(sized.0) {
            Some(total) => total,
            None => {
                return Ok(Err((
                    segment.seg() as usize,
                    SegmentFail::SystemLimit {
                        type_atom,
                        value: sized.1,
                    },
                )));
            }
        };
        reserve_segment = segment.seg() as usize;
        reserve_type_atom = type_atom;
        reserve_value = sized.1;
    }

    Ok(Ok(LegacyCreateBinSizing {
        bits: total,
        reserve_segment,
        reserve_type_atom,
        reserve_value,
    }))
}

/// Return one segment's sizing-pass extent and its size-failure operand.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn size_create_bin_segment<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    segment: &BsConstructSegment,
    utf_sizing: OtpUtfSizingContext,
) -> Result<Result<(usize, Term), SegmentFail>, InterpError> {
    let type_atom = segment_type_atom(segment);
    let sized = match segment {
        BsConstructSegment::Integer { size, unit, .. }
        | BsConstructSegment::Float { size, unit, .. }
        | BsConstructSegment::Binary {
            size: Some(size),
            unit,
            ..
        } => match segment_bits(process, module, size, *unit)? {
            Ok(size) => (size.bits, size.term),
            Err(rejection) => return Ok(Err(rejection.into_fail(type_atom))),
        },
        BsConstructSegment::Binary {
            size: None, value, ..
        } => {
            let value = eval_operand(value, process, module)?;
            let Some(bits) = value.bit_size() else {
                return Ok(Err(SegmentFail::from_value_fail(
                    ValueFail::Type,
                    type_atom,
                    value,
                )));
            };
            let bits = match usize::try_from(bits) {
                Ok(bits) => bits,
                Err(_) => {
                    return Ok(Err(SegmentFail::SystemLimit { type_atom, value }));
                }
            };
            (bits, value)
        }
        BsConstructSegment::Utf8 { value, .. } => {
            let value = eval_operand(value, process, module)?;
            // OTP 29's JIT validates UTF-8 during the sizing pass, before a
            // leading append can retire or grow its source. This intentionally
            // differs from the emulator loop, which computes a nonsense width
            // from the raw Eterm word and defers validation to the put pass.
            let Some(bytes) = otp_jit_utf8_sizing_bytes(&value) else {
                return Ok(Err(SegmentFail::from_value_fail(
                    ValueFail::Type,
                    type_atom,
                    value,
                )));
            };
            (bytes * 8, value)
        }
        BsConstructSegment::Utf16 { value, .. } => {
            let value = eval_operand(value, process, module)?;
            let bytes = otp_utf16_sizing_bytes(utf_sizing.word(&value));
            (bytes * 8, value)
        }
        BsConstructSegment::Utf32 { value, .. } => {
            let value = eval_operand(value, process, module)?;
            let valid = matches!(value.as_int(), Some(cp)
                if (0..=0x10_ffff).contains(&cp)
                    && !(0xd800..=0xdfff).contains(&cp));
            if !valid {
                return Ok(Err(SegmentFail::from_value_fail(
                    ValueFail::Type,
                    type_atom,
                    value,
                )));
            }
            (32, value)
        }
        BsConstructSegment::String { bytes, .. } => {
            let bits = match bytes.len().checked_mul(8) {
                Some(bits) => bits,
                None => {
                    return Ok(Err(SegmentFail::SystemLimit {
                        type_atom,
                        value: Term::int(i64::MAX),
                    }));
                }
            };
            (bits, Term::int(bytes.len().min(i64::MAX as usize) as i64))
        }
        BsConstructSegment::Append { .. } => (0, Term::int(0)),
    };
    Ok(Ok(sized))
}

const fn otp_small_word(value: i64) -> u64 {
    ((value as u64) << 4) | 0x0f
}

fn otp_jit_utf8_sizing_bytes(value: &Term) -> Option<usize> {
    let codepoint = value.as_int()?;
    if !(0..=0x10_ffff).contains(&codepoint) || (0xd800..=0xdfff).contains(&codepoint) {
        return None;
    }
    Some(if codepoint < 0x80 {
        1
    } else if codepoint < 0x800 {
        2
    } else if codepoint < 0x1_0000 {
        3
    } else {
        4
    })
}

const fn otp_utf16_sizing_bytes(word: u64) -> usize {
    if word < otp_small_word(0x1_0000) {
        2
    } else {
        4
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedWritableTermRef<'term> {
    Resident(RegionSetTermRef<'term>),
    Activated(dreamvm_term::ActivatedModuleLiteralTermRef<'term>),
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedWritableTermRef<'_> {
    fn number(
        &self,
    ) -> Result<Option<RegionSetNumber>, dreamvm_term::RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => term.as_number(),
            Self::Activated(term) => term.as_number(),
        }
    }

    fn bitstring_bit_len(
        &self,
    ) -> Result<Option<u64>, dreamvm_term::RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => term.bitstring_bit_len(),
            Self::Activated(term) => term.bitstring_bit_len(),
        }
    }

    fn small(&self) -> Result<Option<i64>, dreamvm_term::RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => Ok(term.as_small()),
            Self::Activated(term) => term.as_small(),
        }
    }

    fn otp_utf_sizing_role(
        &self,
    ) -> Result<OtpUtfSizingRole, dreamvm_term::RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => term.otp_utf_sizing_role(),
            Self::Activated(term) => term.otp_utf_sizing_role(),
        }
    }

    fn resident_atom_index(&self) -> Option<u32> {
        match self {
            Self::Resident(term) => term.atom_registry_index(),
            Self::Activated(_) => None,
        }
    }

    fn push_bitstring_into(
        &self,
        builder: &mut BinaryBuilder,
        size_bits: Option<usize>,
        unit: u32,
    ) -> Result<Result<u64, BuildError>, dreamvm_term::RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => term.push_bitstring_into(builder, size_bits, unit),
            Self::Activated(term) => term.push_bitstring_into(builder, size_bits, unit),
        }
    }

    fn push_integer_into(
        &self,
        builder: &mut BinaryBuilder,
        bits: usize,
        flags: BuildFlags,
    ) -> Result<Result<(), BuildError>, dreamvm_term::RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => term.push_integer_into(builder, bits, flags),
            Self::Activated(term) => term.push_integer_into(builder, bits, flags),
        }
    }

    fn push_float_into(
        &self,
        builder: &mut BinaryBuilder,
        bits: usize,
        flags: BuildFlags,
    ) -> Result<Result<(), BuildError>, dreamvm_term::RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => term.push_float_into(builder, bits, flags),
            Self::Activated(term) => term.push_float_into(builder, bits, flags),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_projection_failure(
    rejection: dreamvm_term::RegionSetTermProjectionRejection,
) -> crate::WritableConstructionSettlementFailure {
    match rejection {
        dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
            crate::WritableConstructionSettlementFailure::Allocation
        }
        _ => crate::WritableConstructionSettlementFailure::HeapInstall,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn with_selected_writable_operand<R>(
    holder: &crate::ResidentWritableConstructionHolder,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    operand_index: usize,
    coordinate: &Operand,
    read: impl for<'term> FnOnce(
        SelectedWritableTermRef<'term>,
    ) -> Result<R, dreamvm_term::RegionSetTermProjectionRejection>,
) -> Result<R, crate::WritableConstructionSettlementFailure> {
    let locus = holder
        .operands
        .get(operand_index)
        .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?;
    match (locus, coordinate) {
        (crate::ResidentWritableOperandLocus::Resident(root_ordinal), Operand::Register(_)) => {
            let word = holder
                .roots
                .get(*root_ordinal)
                .copied()
                .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?;
            let mut output = None;
            let mut read = Some(read);
            terms
                .with_term_ref(word, &mut |term| {
                    let read = read
                        .take()
                        .expect("one resident operand invokes one lexical projection");
                    output = Some(read(SelectedWritableTermRef::Resident(term)));
                })
                .map_err(|_| crate::WritableConstructionSettlementFailure::HeapInstall)?;
            output
                .ok_or(crate::WritableConstructionSettlementFailure::HeapInstall)?
                .map_err(selected_projection_failure)
        }
        (crate::ResidentWritableOperandLocus::Activated, Operand::Literal(value)) => holder
            .owner
            .activated_module()
            .operand(value)
            .map_err(|_| crate::WritableConstructionSettlementFailure::HeapInstall)?
            .with_term_ref(|term| read(SelectedWritableTermRef::Activated(term)))
            .map_err(selected_projection_failure)?
            .map_err(selected_projection_failure),
        _ => Err(crate::WritableConstructionSettlementFailure::StaleRequest),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_number(
    holder: &crate::ResidentWritableConstructionHolder,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    operand_index: usize,
    coordinate: &Operand,
) -> Result<Option<RegionSetNumber>, crate::WritableConstructionSettlementFailure> {
    with_selected_writable_operand(holder, terms, operand_index, coordinate, |term| {
        term.number()
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_activated_bitstring(
    holder: &crate::ResidentWritableConstructionHolder,
    operand_index: usize,
    coordinate: &Operand,
) -> Result<Option<OwnedBitstringBytes>, crate::WritableConstructionSettlementFailure> {
    let Some(crate::ResidentWritableOperandLocus::Activated) = holder.operands.get(operand_index)
    else {
        return Err(crate::WritableConstructionSettlementFailure::StaleRequest);
    };
    let Operand::Literal(value) = coordinate else {
        return Err(crate::WritableConstructionSettlementFailure::StaleRequest);
    };
    holder
        .owner
        .activated_module()
        .operand(value)
        .map_err(|_| crate::WritableConstructionSettlementFailure::HeapInstall)?
        .with_term_ref(|term| term.owned_bitstring_bytes())
        .map_err(selected_projection_failure)?
        .map_err(selected_projection_failure)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_bitstring_bit_len(
    holder: &crate::ResidentWritableConstructionHolder,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    operand_index: usize,
    coordinate: &Operand,
) -> Result<Option<u64>, crate::WritableConstructionSettlementFailure> {
    with_selected_writable_operand(holder, terms, operand_index, coordinate, |term| {
        term.bitstring_bit_len()
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_push_bitstring(
    holder: &crate::ResidentWritableConstructionHolder,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    operand_index: usize,
    coordinate: &Operand,
    builder: &mut BinaryBuilder,
    size_bits: Option<usize>,
    unit: u32,
) -> Result<Result<u64, BuildError>, crate::WritableConstructionSettlementFailure> {
    with_selected_writable_operand(holder, terms, operand_index, coordinate, |term| {
        term.push_bitstring_into(builder, size_bits, unit)
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_push_integer(
    holder: &crate::ResidentWritableConstructionHolder,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    operand_index: usize,
    coordinate: &Operand,
    builder: &mut BinaryBuilder,
    bits: usize,
    flags: BuildFlags,
) -> Result<Result<(), BuildError>, crate::WritableConstructionSettlementFailure> {
    with_selected_writable_operand(holder, terms, operand_index, coordinate, |term| {
        term.push_integer_into(builder, bits, flags)
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_push_float(
    holder: &crate::ResidentWritableConstructionHolder,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    operand_index: usize,
    coordinate: &Operand,
    builder: &mut BinaryBuilder,
    bits: usize,
    flags: BuildFlags,
) -> Result<Result<(), BuildError>, crate::WritableConstructionSettlementFailure> {
    if !matches!(bits, 16 | 32 | 64) {
        return Ok(Err(BuildError::Badarg(ValueFail::Invalid)));
    }
    with_selected_writable_operand(holder, terms, operand_index, coordinate, |term| {
        term.push_float_into(builder, bits, flags)
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_small(
    holder: &crate::ResidentWritableConstructionHolder,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    operand_index: usize,
    coordinate: &Operand,
) -> Result<Option<i64>, crate::WritableConstructionSettlementFailure> {
    with_selected_writable_operand(holder, terms, operand_index, coordinate, |term| {
        term.small()
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_utf16_word(
    holder: &crate::ResidentWritableConstructionHolder,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    operand_index: usize,
    coordinate: &Operand,
    sizing: OtpUtfSizingContext,
) -> Result<u64, crate::WritableConstructionSettlementFailure> {
    if let (Some(crate::ResidentWritableOperandLocus::Activated), Operand::Literal(value)) =
        (holder.operands.get(operand_index), coordinate)
        && let dreamvm_ir::ModuleValue::Atom(index) = value.as_ref()
    {
        return Ok(sizing.selected_atom_word(holder.owner.atom(*index).index()));
    }
    let atom_index =
        with_selected_writable_operand(holder, terms, operand_index, coordinate, |term| {
            Ok(term.resident_atom_index())
        })?;
    if let Some(index) = atom_index {
        return Ok(sizing.selected_atom_word(index));
    }
    let role = with_selected_writable_operand(holder, terms, operand_index, coordinate, |term| {
        term.otp_utf_sizing_role()
    })?;
    Ok(match role {
        OtpUtfSizingRole::Small(value) => sizing.selected_small_word(value),
        OtpUtfSizingRole::Atom(_) => {
            return Err(crate::WritableConstructionSettlementFailure::HeapInstall);
        }
        OtpUtfSizingRole::Nil => 0x3b,
        OtpUtfSizingRole::InternalPid { id, serial } => sizing.selected_pid_data_word(id, serial),
        OtpUtfSizingRole::InternalPort { id } => sizing.selected_port_data_word(id),
        OtpUtfSizingRole::High => u64::MAX,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_failure(
    segment: usize,
    type_atom: &'static str,
    error_atom: &'static str,
    offender: crate::ResidentWritableFailureOffender,
    system_limit: bool,
) -> crate::ResidentWritableBuildFailure {
    crate::ResidentWritableBuildFailure {
        segment,
        type_atom,
        error_atom,
        offender,
        system_limit,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_size_bits(
    holder: &crate::ResidentWritableConstructionHolder,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    operand_index: usize,
    coordinate: &Operand,
    unit: u32,
    segment: usize,
    type_atom: &'static str,
) -> Result<
    Result<usize, crate::ResidentWritableBuildFailure>,
    crate::WritableConstructionSettlementFailure,
> {
    let Some(number) = selected_writable_number(holder, terms, operand_index, coordinate)? else {
        return Ok(Err(selected_writable_failure(
            segment,
            type_atom,
            "size",
            crate::ResidentWritableFailureOffender::Operand(operand_index),
            false,
        )));
    };
    let magnitude = match number.binary_size_integer() {
        RegionSetBinarySizeInteger::Nonnegative(value)
            if value <= u64::try_from(OTP_SMALL_MAX).expect("OTP small max is positive") =>
        {
            value
        }
        RegionSetBinarySizeInteger::Nonnegative(_)
        | RegionSetBinarySizeInteger::PositiveOverflow => {
            return Ok(Err(selected_writable_failure(
                segment,
                type_atom,
                "size",
                crate::ResidentWritableFailureOffender::Operand(operand_index),
                true,
            )));
        }
        RegionSetBinarySizeInteger::Negative | RegionSetBinarySizeInteger::NotInteger => {
            return Ok(Err(selected_writable_failure(
                segment,
                type_atom,
                "size",
                crate::ResidentWritableFailureOffender::Operand(operand_index),
                false,
            )));
        }
    };
    let Some(bits) = magnitude.checked_mul(u64::from(unit)) else {
        return Ok(Err(selected_writable_failure(
            segment,
            type_atom,
            "size",
            crate::ResidentWritableFailureOffender::Operand(operand_index),
            true,
        )));
    };
    if bits >> 63 != 0 {
        return Ok(Err(selected_writable_failure(
            segment,
            type_atom,
            "size",
            crate::ResidentWritableFailureOffender::Operand(operand_index),
            true,
        )));
    }
    Ok(match usize::try_from(bits) {
        Ok(bits) => Ok(bits),
        Err(_) => Err(selected_writable_failure(
            segment,
            type_atom,
            "size",
            crate::ResidentWritableFailureOffender::Operand(operand_index),
            true,
        )),
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_build_failure(
    segment: usize,
    type_atom: &'static str,
    offender: crate::ResidentWritableFailureOffender,
    error: BuildError,
) -> crate::ResidentWritableBuildFailure {
    match error {
        BuildError::Badarg(value) => {
            selected_writable_failure(segment, type_atom, value_fail_atom(value), offender, false)
        }
        BuildError::SystemLimit => {
            selected_writable_failure(segment, type_atom, "size", offender, true)
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_zero_payload(
    bits: usize,
) -> Result<OwnedBitstringBytes, crate::WritableConstructionSettlementFailure> {
    let byte_len = bits.div_ceil(8);
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(byte_len)
        .map_err(|_| crate::WritableConstructionSettlementFailure::Allocation)?;
    if bytes.capacity() != byte_len {
        return Err(crate::WritableConstructionSettlementFailure::Allocation);
    }
    bytes.resize(byte_len, 0);
    OwnedBitstringBytes::try_from_vec(
        bytes,
        u64::try_from(bits)
            .map_err(|_| crate::WritableConstructionSettlementFailure::Allocation)?,
    )
    .map_err(|_| crate::WritableConstructionSettlementFailure::HeapInstall)
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn prepare_selected_writable_construction<P: crate::SchedulingPolicy>(
    process: &mut crate::ProcessImpl<P>,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    request: &crate::WritableConstructionSettlementRequest,
) -> Result<crate::WritableConstructionPreparation, crate::WritableConstructionSettlementFailure> {
    let holder = process
        .resident_writable_construction
        .as_ref()
        .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?;
    if holder.generation != request.generation
        || holder.resume_ip != request.resume_ip
        || holder.live != request.live
        || process.ip != request.resume_ip
    {
        return Err(crate::WritableConstructionSettlementFailure::StaleRequest);
    }
    if matches!(
        holder.stage,
        crate::ResidentWritableConstructionStage::SizedReady {
            placeholder: Some(_),
            ..
        }
    ) {
        return Ok(crate::WritableConstructionPreparation::Ready);
    }
    if matches!(
        holder.stage,
        crate::ResidentWritableConstructionStage::PreAppendFailure { .. }
    ) {
        return Ok(crate::WritableConstructionPreparation::SemanticFailure);
    }
    if !matches!(
        holder.stage,
        crate::ResidentWritableConstructionStage::Admitted
    ) {
        return Err(crate::WritableConstructionSettlementFailure::StaleRequest);
    }
    let dreamvm_ir::Instruction::BsCreateBin {
        fail,
        live,
        dst,
        segments,
        ..
    } = holder
        .owner
        .module()
        .instructions
        .get(holder.resume_ip)
        .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?
    else {
        return Err(crate::WritableConstructionSettlementFailure::StaleRequest);
    };
    if *fail != holder.fail
        || usize::try_from(*live).ok() != Some(holder.live)
        || *dst != holder.destination
        || !process.prepared_operand_destination_matches(*dst, holder.dst)
    {
        return Err(crate::WritableConstructionSettlementFailure::StaleRequest);
    }

    let (append, rest) = match segments.first() {
        Some(first @ BsConstructSegment::Append { .. }) => (Some(first), &segments[1..]),
        _ => (None, segments.as_slice()),
    };
    if rest
        .iter()
        .any(|segment| matches!(segment, BsConstructSegment::Append { .. }))
    {
        return Err(crate::WritableConstructionSettlementFailure::HeapInstall);
    }

    let mut operand_index = usize::from(append.is_some());
    let mut total_bits = 0usize;
    let mut resolved_bits = Vec::new();
    resolved_bits
        .try_reserve_exact(segments.len())
        .map_err(|_| crate::WritableConstructionSettlementFailure::Allocation)?;
    if append.is_some() {
        resolved_bits.push(None);
    }
    let mut reserve_failure = selected_writable_failure(
        0,
        "binary",
        "size",
        crate::ResidentWritableFailureOffender::ResolvedSmall(0),
        true,
    );
    let mut append_source_bits = 0u64;
    let mut append_source_root = None;
    let mut activated_append_source = None;
    let mut append_mode = RegionSetWritableAppendMode::Checked;
    for segment in rest {
        let type_atom = segment_type_atom(segment);
        let segment_number = segment.seg() as usize;
        let (bits, offender) = match segment {
            BsConstructSegment::Integer { size, unit, .. }
            | BsConstructSegment::Float { size, unit, .. }
            | BsConstructSegment::Binary {
                size: Some(size),
                unit,
                ..
            } => {
                let size_index = operand_index;
                let bits = match selected_writable_size_bits(
                    holder,
                    terms,
                    size_index,
                    size,
                    *unit,
                    segment_number,
                    type_atom,
                )? {
                    Ok(bits) => bits,
                    Err(failure) => {
                        process
                            .resident_writable_construction
                            .as_mut()
                            .expect("validated writable holder remains present")
                            .stage =
                            crate::ResidentWritableConstructionStage::PreAppendFailure { failure };
                        return Ok(crate::WritableConstructionPreparation::SemanticFailure);
                    }
                };
                (
                    bits,
                    crate::ResidentWritableFailureOffender::Operand(size_index),
                )
            }
            BsConstructSegment::Binary {
                size: None, value, ..
            } => {
                let value_index = operand_index;
                let Some(bit_len) =
                    selected_writable_bitstring_bit_len(holder, terms, value_index, value)?
                else {
                    process
                        .resident_writable_construction
                        .as_mut()
                        .expect("validated writable holder remains present")
                        .stage = crate::ResidentWritableConstructionStage::PreAppendFailure {
                        failure: selected_writable_failure(
                            segment_number,
                            type_atom,
                            "type",
                            crate::ResidentWritableFailureOffender::Operand(value_index),
                            false,
                        ),
                    };
                    return Ok(crate::WritableConstructionPreparation::SemanticFailure);
                };
                (
                    usize::try_from(bit_len)
                        .map_err(|_| crate::WritableConstructionSettlementFailure::Allocation)?,
                    crate::ResidentWritableFailureOffender::Operand(value_index),
                )
            }
            BsConstructSegment::Utf8 { value, .. } => {
                let value_index = operand_index;
                let Some(value) = selected_writable_small(holder, terms, value_index, value)?
                else {
                    process
                        .resident_writable_construction
                        .as_mut()
                        .expect("validated writable holder remains present")
                        .stage = crate::ResidentWritableConstructionStage::PreAppendFailure {
                        failure: selected_writable_failure(
                            segment_number,
                            type_atom,
                            "type",
                            crate::ResidentWritableFailureOffender::Operand(value_index),
                            false,
                        ),
                    };
                    return Ok(crate::WritableConstructionPreparation::SemanticFailure);
                };
                let bytes = if (0..0x80).contains(&value) {
                    Some(1)
                } else if (0x80..0x800).contains(&value) {
                    Some(2)
                } else if (0x800..0x1_0000).contains(&value) && !(0xd800..=0xdfff).contains(&value)
                {
                    Some(3)
                } else if (0x1_0000..=0x10_ffff).contains(&value) {
                    Some(4)
                } else {
                    None
                };
                let Some(bytes) = bytes else {
                    process
                        .resident_writable_construction
                        .as_mut()
                        .expect("validated writable holder remains present")
                        .stage = crate::ResidentWritableConstructionStage::PreAppendFailure {
                        failure: selected_writable_failure(
                            segment_number,
                            type_atom,
                            "type",
                            crate::ResidentWritableFailureOffender::Operand(value_index),
                            false,
                        ),
                    };
                    return Ok(crate::WritableConstructionPreparation::SemanticFailure);
                };
                (
                    bytes * 8,
                    crate::ResidentWritableFailureOffender::Operand(value_index),
                )
            }
            BsConstructSegment::Utf16 { value, .. } => {
                let value_index = operand_index;
                let word = selected_writable_utf16_word(
                    holder,
                    terms,
                    value_index,
                    value,
                    holder.utf_sizing,
                )?;
                (
                    otp_utf16_sizing_bytes(word) * 8,
                    crate::ResidentWritableFailureOffender::Operand(value_index),
                )
            }
            BsConstructSegment::Utf32 { value, .. } => {
                let value_index = operand_index;
                let valid = selected_writable_small(holder, terms, value_index, value)?
                    .is_some_and(|value| {
                        (0..=0x10_ffff).contains(&value) && !(0xd800..=0xdfff).contains(&value)
                    });
                if !valid {
                    process
                        .resident_writable_construction
                        .as_mut()
                        .expect("validated writable holder remains present")
                        .stage = crate::ResidentWritableConstructionStage::PreAppendFailure {
                        failure: selected_writable_failure(
                            segment_number,
                            type_atom,
                            "type",
                            crate::ResidentWritableFailureOffender::Operand(value_index),
                            false,
                        ),
                    };
                    return Ok(crate::WritableConstructionPreparation::SemanticFailure);
                }
                (
                    32,
                    crate::ResidentWritableFailureOffender::Operand(value_index),
                )
            }
            BsConstructSegment::String { bytes, .. } => (
                bytes
                    .len()
                    .checked_mul(8)
                    .ok_or(crate::WritableConstructionSettlementFailure::Allocation)?,
                crate::ResidentWritableFailureOffender::ResolvedSmall(
                    i64::try_from(bytes.len()).unwrap_or(i64::MAX),
                ),
            ),
            BsConstructSegment::Append { .. } => unreachable!(),
        };
        total_bits = match total_bits.checked_add(bits) {
            Some(total) => total,
            None => {
                process
                    .resident_writable_construction
                    .as_mut()
                    .expect("validated writable holder remains present")
                    .stage = crate::ResidentWritableConstructionStage::PreAppendFailure {
                    failure: selected_writable_failure(
                        segment_number,
                        type_atom,
                        "size",
                        offender,
                        true,
                    ),
                };
                return Ok(crate::WritableConstructionPreparation::SemanticFailure);
            }
        };
        resolved_bits.push(match segment {
            BsConstructSegment::Integer { .. }
            | BsConstructSegment::Float { .. }
            | BsConstructSegment::Binary { size: Some(_), .. } => Some(bits),
            BsConstructSegment::Binary { size: None, .. }
            | BsConstructSegment::Utf8 { .. }
            | BsConstructSegment::Utf16 { .. }
            | BsConstructSegment::Utf32 { .. }
            | BsConstructSegment::String { .. } => None,
            BsConstructSegment::Append { .. } => unreachable!(),
        });
        reserve_failure =
            selected_writable_failure(segment_number, type_atom, "size", offender, true);
        operand_index += match segment {
            BsConstructSegment::Integer { .. } | BsConstructSegment::Float { .. } => 2,
            BsConstructSegment::Binary { size, .. } => 1 + usize::from(size.is_some()),
            BsConstructSegment::Utf8 { .. }
            | BsConstructSegment::Utf16 { .. }
            | BsConstructSegment::Utf32 { .. } => 1,
            BsConstructSegment::String { .. } | BsConstructSegment::Append { .. } => 0,
        };
    }
    if operand_index != holder.operands.len() || resolved_bits.len() != segments.len() {
        return Err(crate::WritableConstructionSettlementFailure::StaleRequest);
    }

    // OTP completes the full sizing pass before it examines the leading
    // append source. A later dynamic-size or UTF sizing failure therefore
    // wins over an invalid append source without committing append effects.
    if let Some(BsConstructSegment::Append {
        seg,
        value,
        unit,
        private,
    }) = append
    {
        let source_index = 0;
        let Some(source_bits) =
            selected_writable_bitstring_bit_len(holder, terms, source_index, value)?
        else {
            let stage = crate::ResidentWritableConstructionStage::PreAppendFailure {
                failure: selected_writable_failure(
                    *seg as usize,
                    "binary",
                    "type",
                    crate::ResidentWritableFailureOffender::Operand(source_index),
                    false,
                ),
            };
            process
                .resident_writable_construction
                .as_mut()
                .expect("validated writable holder remains present")
                .stage = stage;
            return Ok(crate::WritableConstructionPreparation::SemanticFailure);
        };
        if !bitstring_fits_unit(source_bits, *unit) {
            let stage = crate::ResidentWritableConstructionStage::PreAppendFailure {
                failure: selected_writable_failure(
                    *seg as usize,
                    "binary",
                    "unit",
                    crate::ResidentWritableFailureOffender::Operand(source_index),
                    false,
                ),
            };
            process
                .resident_writable_construction
                .as_mut()
                .expect("validated writable holder remains present")
                .stage = stage;
            return Ok(crate::WritableConstructionPreparation::SemanticFailure);
        }
        append_source_bits = source_bits;
        append_mode = if *private {
            RegionSetWritableAppendMode::Private
        } else {
            RegionSetWritableAppendMode::Checked
        };
        let append_failure = selected_writable_failure(
            *seg as usize,
            "binary",
            "size",
            crate::ResidentWritableFailureOffender::Operand(source_index),
            true,
        );
        let full_bits = u64::try_from(total_bits)
            .ok()
            .and_then(|tail_bits| source_bits.checked_add(tail_bits));
        if !full_bits.is_some_and(BinaryBuilder::bit_capacity_within_system_limit) {
            process
                .resident_writable_construction
                .as_mut()
                .expect("validated writable holder remains present")
                .stage = crate::ResidentWritableConstructionStage::PreAppendFailure {
                failure: append_failure,
            };
            return Ok(crate::WritableConstructionPreparation::SemanticFailure);
        }
        match holder.operands.get(source_index) {
            Some(crate::ResidentWritableOperandLocus::Resident(root)) => {
                append_source_root = Some(*root);
            }
            Some(crate::ResidentWritableOperandLocus::Activated) => {
                // Checked append with an empty tail returns the exact source
                // before OTP copies payload bytes or charges reductions. Keep
                // only the activated owner locus for that terminal. Private
                // append and nonempty checked append need one reversible
                // immutable prefix copy for fresh active-writer construction.
                if append_mode == RegionSetWritableAppendMode::Private || total_bits != 0 {
                    let Some(source) =
                        selected_writable_activated_bitstring(holder, source_index, value)?
                    else {
                        return Err(crate::WritableConstructionSettlementFailure::HeapInstall);
                    };
                    if source.bit_len() != source_bits {
                        return Err(crate::WritableConstructionSettlementFailure::HeapInstall);
                    }
                    activated_append_source = Some(source);
                }
            }
            None => return Err(crate::WritableConstructionSettlementFailure::StaleRequest),
        }
        if rest.is_empty() {
            reserve_failure = append_failure;
        }
    }

    let builder = match BinaryBuilder::try_with_selected_bit_capacity(total_bits) {
        Ok(builder) => builder,
        Err(SelectedBinaryBuilderReservationFailure::SystemLimit) => {
            process
                .resident_writable_construction
                .as_mut()
                .expect("validated writable holder remains present")
                .stage = crate::ResidentWritableConstructionStage::PreAppendFailure {
                failure: reserve_failure,
            };
            return Ok(crate::WritableConstructionPreparation::SemanticFailure);
        }
        Err(SelectedBinaryBuilderReservationFailure::Allocation) => {
            return Err(crate::WritableConstructionSettlementFailure::Allocation);
        }
    };
    let phase_one_copied_bits = activated_append_source
        .as_ref()
        .map_or(0, OwnedBitstringBytes::bit_len);
    let placeholder = if let Some(source) = activated_append_source.as_ref() {
        let full_bits = usize::try_from(
            source
                .bit_len()
                .checked_add(u64::try_from(total_bits).map_err(|_| {
                    crate::WritableConstructionSettlementFailure::PostcommitInvariant
                })?)
                .ok_or(crate::WritableConstructionSettlementFailure::PostcommitInvariant)?,
        )
        .map_err(|_| crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
        let mut prefix =
            BinaryBuilder::try_with_selected_bit_capacity(full_bits).map_err(|failure| {
                match failure {
                    SelectedBinaryBuilderReservationFailure::Allocation => {
                        crate::WritableConstructionSettlementFailure::Allocation
                    }
                    SelectedBinaryBuilderReservationFailure::SystemLimit => {
                        crate::WritableConstructionSettlementFailure::PostcommitInvariant
                    }
                }
            })?;
        prefix
            .push_owned_bitstring(source, None, 1)
            .map_err(|_| crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
        let (mut bytes, observed_source_bits) = prefix.finish_bits();
        if observed_source_bits != source.bit_len() {
            return Err(crate::WritableConstructionSettlementFailure::PostcommitInvariant);
        }
        bytes.resize(full_bits.div_ceil(8), 0);
        OwnedBitstringBytes::try_from_vec(
            bytes,
            u64::try_from(full_bits)
                .map_err(|_| crate::WritableConstructionSettlementFailure::Allocation)?,
        )
        .map_err(|_| crate::WritableConstructionSettlementFailure::PostcommitInvariant)?
    } else {
        selected_writable_zero_payload(total_bits)?
    };
    let (next_segment, next_operand) = if append.is_some() { (1, 1) } else { (0, 0) };
    let leading_append = match (append, append_source_root) {
        (None, None) => crate::WritableConstructionLeadingAppend::None,
        (Some(_), Some(source_root_ordinal)) => {
            crate::WritableConstructionLeadingAppend::Resident {
                source_root_ordinal,
                mode: append_mode,
            }
        }
        (Some(_), None) => {
            crate::WritableConstructionLeadingAppend::Activated { mode: append_mode }
        }
        (None, Some(_)) => {
            return Err(crate::WritableConstructionSettlementFailure::PostcommitInvariant);
        }
    };
    let stage = crate::ResidentWritableConstructionStage::SizedReady {
        leading_append,
        source_bits: append_source_bits,
        tail_bits: u64::try_from(total_bits)
            .map_err(|_| crate::WritableConstructionSettlementFailure::Allocation)?,
        placeholder: Some(placeholder),
        builder,
        resolved_bits,
        next_segment,
        next_operand,
        phase_one_copied_bits,
    };
    process
        .resident_writable_construction
        .as_mut()
        .expect("validated writable holder remains present")
        .stage = stage;
    Ok(crate::WritableConstructionPreparation::Ready)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn settle_selected_writable_failure<P: crate::SchedulingPolicy>(
    process: &mut crate::ProcessImpl<P>,
    request: &crate::WritableConstructionSettlementRequest,
) -> Result<
    crate::WritableConstructionPostAppendOutcome,
    crate::WritableConstructionSettlementFailure,
> {
    let holder = process
        .resident_writable_construction
        .as_ref()
        .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?;
    if holder.generation != request.generation
        || holder.resume_ip != request.resume_ip
        || holder.live != request.live
        || process.ip != request.resume_ip
        || !matches!(
            holder.stage,
            crate::ResidentWritableConstructionStage::PreAppendFailure { .. }
                | crate::ResidentWritableConstructionStage::PostAppendFailure { .. }
        )
    {
        return Err(crate::WritableConstructionSettlementFailure::StaleRequest);
    }
    if holder.fail == Label::NO_FAIL {
        return Ok(crate::WritableConstructionPostAppendOutcome::ExceptionRequired);
    }
    let branch_ip = resolve_label(holder.owner.module(), holder.fail)
        .map_err(|_| crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
    let holder = process
        .resident_writable_construction
        .take()
        .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?;
    let restored = holder
        .roots
        .get(holder.destination_root_ordinal)
        .copied()
        .ok_or(crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
    *process.prepared_operand_destination_slot(holder.dst) = restored;
    process.ip = branch_ip;
    Ok(crate::WritableConstructionPostAppendOutcome::Branched)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_postappend_failure(
    segment: usize,
    type_atom: &'static str,
    offender: crate::ResidentWritableFailureOffender,
    error: BuildError,
) -> crate::ResidentWritableBuildFailure {
    match error {
        BuildError::Badarg(error) => crate::ResidentWritableBuildFailure {
            segment,
            type_atom,
            error_atom: value_fail_atom(error),
            offender,
            system_limit: false,
        },
        BuildError::SystemLimit => crate::ResidentWritableBuildFailure {
            segment,
            type_atom,
            error_atom: "size",
            offender,
            system_limit: true,
        },
    }
}

/// Stream the ordered put phase into its exact pre-reserved tail.
///
/// Phase one has already committed the unpublished writer and charged its
/// copy work. This pass performs no allocation or scheduler-visible retry.
/// Every successful binary put charges before the next put, while failure is
/// retained as one durable terminal and never replays the walker.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn finish_selected_writable_construction<P: crate::SchedulingPolicy>(
    process: &mut crate::ProcessImpl<P>,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    request: &crate::WritableConstructionSettlementRequest,
) -> Result<
    crate::WritableConstructionPostAppendOutcome,
    crate::WritableConstructionSettlementFailure,
> {
    let holder = process
        .resident_writable_construction
        .as_ref()
        .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?;
    if holder.generation != request.generation
        || holder.resume_ip != request.resume_ip
        || holder.live != request.live
        || process.ip != request.resume_ip
    {
        return Err(crate::WritableConstructionSettlementFailure::StaleRequest);
    }
    if matches!(
        holder.stage,
        crate::ResidentWritableConstructionStage::PreAppendFailure { .. }
            | crate::ResidentWritableConstructionStage::PostAppendFailure { .. }
    ) {
        return settle_selected_writable_failure(process, request);
    }

    let stage = {
        let holder = process
            .resident_writable_construction
            .as_mut()
            .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?;
        core::mem::replace(
            &mut holder.stage,
            crate::ResidentWritableConstructionStage::Admitted,
        )
    };
    let crate::ResidentWritableConstructionStage::PostAppend {
        source_bits,
        tail_bits,
        mut builder,
        resolved_bits,
        mut next_segment,
        mut next_operand,
        finish,
        retirement_incident,
    } = stage
    else {
        return Err(crate::WritableConstructionSettlementFailure::StaleRequest);
    };
    if retirement_incident {
        return Err(crate::WritableConstructionSettlementFailure::PostcommitInvariant);
    }

    loop {
        let attempt = {
            let holder = process
                .resident_writable_construction
                .as_ref()
                .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?;
            let dreamvm_ir::Instruction::BsCreateBin { segments, .. } = holder
                .owner
                .module()
                .instructions
                .get(holder.resume_ip)
                .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?
            else {
                return Err(crate::WritableConstructionSettlementFailure::StaleRequest);
            };
            let Some(segment) = segments.get(next_segment) else {
                break;
            };
            let bits = resolved_bits
                .get(next_segment)
                .copied()
                .ok_or(crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
            let segment_number = segment.seg() as usize;
            let type_atom = segment_type_atom(segment);
            match segment {
                BsConstructSegment::Integer { flags, value, .. } => {
                    let bits = bits
                        .ok_or(crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
                    let value_index = next_operand
                        .checked_add(1)
                        .ok_or(crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
                    (
                        selected_writable_push_integer(
                            holder,
                            terms,
                            value_index,
                            value,
                            &mut builder,
                            bits,
                            build_flags(*flags),
                        )?
                        .map(|()| 0),
                        2,
                        crate::ResidentWritableFailureOffender::Operand(value_index),
                        None,
                        segment_number,
                        type_atom,
                    )
                }
                BsConstructSegment::Binary {
                    size, unit, value, ..
                } => {
                    let value_index = next_operand
                        .checked_add(usize::from(size.is_some()))
                        .ok_or(crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
                    (
                        selected_writable_push_bitstring(
                            holder,
                            terms,
                            value_index,
                            value,
                            &mut builder,
                            bits,
                            *unit,
                        )?,
                        1 + usize::from(size.is_some()),
                        crate::ResidentWritableFailureOffender::Operand(value_index),
                        None,
                        segment_number,
                        type_atom,
                    )
                }
                BsConstructSegment::Float { flags, value, .. } => {
                    let bits = bits
                        .ok_or(crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
                    let value_index = next_operand
                        .checked_add(1)
                        .ok_or(crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
                    (
                        selected_writable_push_float(
                            holder,
                            terms,
                            value_index,
                            value,
                            &mut builder,
                            bits,
                            build_flags(*flags),
                        )?
                        .map(|()| 0),
                        2,
                        crate::ResidentWritableFailureOffender::Operand(value_index),
                        Some(crate::ResidentWritableFailureOffender::ResolvedSmall(
                            i64::try_from(bits).unwrap_or(i64::MAX),
                        )),
                        segment_number,
                        type_atom,
                    )
                }
                BsConstructSegment::Utf8 { value, .. } => {
                    let value_index = next_operand;
                    let value = selected_writable_small(holder, terms, value_index, value)?;
                    (
                        value
                            .map_or(Err(BuildError::Badarg(ValueFail::Type)), |value| {
                                builder.push_utf8_small(value)
                            })
                            .map(|()| 0),
                        1,
                        crate::ResidentWritableFailureOffender::Operand(value_index),
                        None,
                        segment_number,
                        type_atom,
                    )
                }
                BsConstructSegment::Utf16 { flags, value, .. } => {
                    let value_index = next_operand;
                    let value = selected_writable_small(holder, terms, value_index, value)?;
                    (
                        value
                            .map_or(Err(BuildError::Badarg(ValueFail::Type)), |value| {
                                builder.push_utf16_small(value, build_flags(*flags))
                            })
                            .map(|()| 0),
                        1,
                        crate::ResidentWritableFailureOffender::Operand(value_index),
                        None,
                        segment_number,
                        type_atom,
                    )
                }
                BsConstructSegment::Utf32 { flags, value, .. } => {
                    let value_index = next_operand;
                    let value = selected_writable_small(holder, terms, value_index, value)?;
                    (
                        value
                            .map_or(Err(BuildError::Badarg(ValueFail::Type)), |value| {
                                builder.push_utf32_small(value, build_flags(*flags))
                            })
                            .map(|()| 0),
                        1,
                        crate::ResidentWritableFailureOffender::Operand(value_index),
                        None,
                        segment_number,
                        type_atom,
                    )
                }
                BsConstructSegment::String { bytes, .. } => (
                    builder.push_selected_bytes(bytes).map(|()| 0),
                    0,
                    crate::ResidentWritableFailureOffender::ResolvedSmall(
                        i64::try_from(bytes.len()).unwrap_or(i64::MAX),
                    ),
                    None,
                    segment_number,
                    type_atom,
                ),
                BsConstructSegment::Append { .. } => {
                    return Err(crate::WritableConstructionSettlementFailure::PostcommitInvariant);
                }
            }
        };

        let (result, operand_advance, offender, invalid_offender, segment, type_atom) = attempt;
        match result {
            Ok(copied_bits) => {
                charge_selected_writable_copy_reductions(process, copied_bits);
                next_segment = next_segment
                    .checked_add(1)
                    .ok_or(crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
                next_operand = next_operand
                    .checked_add(operand_advance)
                    .ok_or(crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
            }
            Err(error) => {
                let offender = if matches!(error, BuildError::Badarg(ValueFail::Invalid)) {
                    invalid_offender.unwrap_or(offender)
                } else {
                    offender
                };
                let failure = selected_postappend_failure(segment, type_atom, offender, error);
                process
                    .resident_writable_construction
                    .as_mut()
                    .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?
                    .stage =
                    crate::ResidentWritableConstructionStage::PostAppendFailure { failure };
                return settle_selected_writable_failure(process, request);
            }
        }
    }

    let (bytes, observed_tail_bits) = builder.finish_bits();
    if observed_tail_bits != tail_bits {
        return Err(crate::WritableConstructionSettlementFailure::PostcommitInvariant);
    }
    let tail = OwnedBitstringBytes::try_from_vec(bytes, observed_tail_bits)
        .map_err(|_| crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
    let writer = process
        .resident_writable_construction
        .as_ref()
        .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?
        .phase_one_writer;
    match finish {
        crate::WritableConstructionFinishDisposition::CheckedZeroIdentity => {
            if source_bits == 0 && tail_bits != 0 || tail_bits != 0 {
                return Err(crate::WritableConstructionSettlementFailure::PostcommitInvariant);
            }
        }
        crate::WritableConstructionFinishDisposition::ActiveWriter => terms
            .finish_active_writable_tail(writer, source_bits, tail)
            .map_err(|_| crate::WritableConstructionSettlementFailure::PostcommitInvariant)?,
        crate::WritableConstructionFinishDisposition::FreshOrdinary => {
            if source_bits != 0 {
                return Err(crate::WritableConstructionSettlementFailure::PostcommitInvariant);
            }
            terms
                .finish_active_writable_tail(writer, 0, tail)
                .map_err(|_| crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
            terms
                .finalize_fresh_writable_binary(writer)
                .map_err(|_| crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
        }
    }
    let holder = process
        .resident_writable_construction
        .take()
        .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?;
    *process.prepared_operand_destination_slot(holder.dst) = holder.phase_one_writer;
    process.ip = process
        .ip
        .checked_add(1)
        .ok_or(crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
    Ok(crate::WritableConstructionPostAppendOutcome::Installed)
}

/// Resolve a match instruction's dynamic `size * unit` operand.
///
/// OTP 29's 64-bit `BS_GET_FIELD_SIZE` branches to the instruction's fail
/// label when `size` is not an OTP small integer, is negative, or when
/// `BS_SAFE_MUL` cannot represent the product in one unsigned machine word.
/// DREAM's tagged word deliberately has an i61 immediate range, one value bit
/// wider than OTP's i60 range, so [`Term::as_int`] alone is not enough to
/// reproduce OTP's `is_small` guard.
///
/// This classifier belongs only to matching. Binary construction accepts
/// bignum sizes and distinguishes `badarg` from `system_limit` through
/// [`segment_bits`].
#[doc(hidden)]
#[inline]
pub fn match_field_size_bits(size: &Term, unit: u32) -> Option<usize> {
    // OTP `erl_term.h`: SMALL_BITS = 64 - 4, leaving 59 value bits plus sign.
    const OTP_64_MAX_SMALL: i64 = (1_i64 << 59) - 1;

    let size = size.as_int()?;
    if !(0..=OTP_64_MAX_SMALL).contains(&size) {
        return None;
    }
    usize::try_from(size)
        .ok()?
        .checked_mul(usize::try_from(unit).ok()?)
}

/// `bs_get_binary2 {fail, ms, live, size, unit, flags, dst}` -- extract a
/// fixed-size (or all-remaining) sub-binary from the match context in `ms`.
///
/// On `size_all` the entire remaining tail is bound, subject to the unit
/// alignment check; otherwise `size` must be a non-negative OTP small integer
/// whose `size * unit` product fits one word. On a length shortfall the handler
/// branches to `fail` with the context register left at its prior position
/// -- the BEAM convention is "commit on success only," and we mirror it by
/// working against a mutable borrow and writing the advanced context back
/// only after the read succeeds.
///
/// `flags` is carried for completeness; a binary segment has no signed or
/// endianness interpretation (only integer/float segments do), so the flags
/// have no observable effect on the extracted bytes. A non-byte-aligned size
/// or offset now yields a sub-byte `Repr::BitBinary` rather than an
/// error.
#[allow(clippy::too_many_arguments)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn get_binary2<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    ms: &Operand,
    size: &Operand,
    size_all: bool,
    unit: u32,
    dst: Register,
) -> Result<(), InterpError> {
    let ms_reg = ctx_register(ms)?;

    // Resolve the requested bit-count up-front so a bad size operand fails
    // before any context mutation.
    let num_bits: Option<usize> = if size_all {
        None
    } else {
        let value = eval_operand(size, process, module)?;
        match match_field_size_bits(&value, unit) {
            Some(bits) => Some(bits),
            None => return branch_fail(process, module, fail),
        }
    };

    // Work against the context held in the register. `eval_operand` returns
    // a clone, but a successful read advances the position, so we write the
    // advanced context back -- mirroring the `bs_match` Binary command path.
    let mut ctx_term = eval_operand(ms, process, module)?;
    let ctx =
        ctx_term
            .as_match_context_mut()
            .ok_or_else(|| InterpError::UnsupportedInstruction {
                opcode: 119, // bs_get_binary2
                name: "bs_get_binary2: source register did not hold a match context",
            })?;

    let result = match num_bits {
        Some(bits) => ctx.get_binary(bits),
        None => {
            // i_bs_get_binary_all2: the remaining length must be a multiple
            // of unit; otherwise branch to fail.
            if unit > 1 && !ctx.bits_remaining().is_multiple_of(unit as usize) {
                return branch_fail(process, module, fail);
            }
            ctx.get_tail()
        }
    };

    match result {
        Ok(term) => {
            // Commit: advanced context, then the extracted binary.
            store_register(ms_reg, ctx_term, process)?;
            store_register(dst, term, process)?;
            process.ip += 1;
            Ok(())
        }
        Err(BitExtractError::NotEnoughBits) => branch_fail(process, module, fail),
        Err(BitExtractError::InvalidUtf8) => {
            unreachable!("get_binary/get_tail never return InvalidUtf8")
        }
        Err(BitExtractError::InvalidFloatSize) | Err(BitExtractError::NonFiniteFloat) => {
            unreachable!("get_binary/get_tail never return InvalidFloatSize")
        }
    }
}

/// `bs_get_integer2 {fail, ms, size, unit, flags, dst}` -- extract
/// `size * unit` bits as an integer from the match context in `ms`.
///
/// Mirrors `get_binary2`'s commit-on-success discipline: the advanced
/// context is written back to its register only after a successful read.
/// On a length shortfall or invalid-size operand control branches to
/// `fail`. Elixir.URI.beam surfaced this.
#[allow(clippy::too_many_arguments)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn get_integer2<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    ms: &Operand,
    size: &Operand,
    unit: u32,
    flags: BsFieldFlags,
    dst: Register,
) -> Result<(), InterpError> {
    let ms_reg = ctx_register(ms)?;

    let size_value = eval_operand(size, process, module)?;
    let Some(num_bits) = match_field_size_bits(&size_value, unit) else {
        return branch_fail(process, module, fail);
    };

    let mut ctx_term = eval_operand(ms, process, module)?;
    let ctx =
        ctx_term
            .as_match_context_mut()
            .ok_or_else(|| InterpError::UnsupportedInstruction {
                opcode: 117, // bs_get_integer2
                name: "bs_get_integer2: source register did not hold a match context",
            })?;

    match ctx.get_integer(num_bits, term_flags(flags)) {
        Ok(term) => {
            store_register(ms_reg, ctx_term, process)?;
            store_register(dst, term, process)?;
            process.ip += 1;
            Ok(())
        }
        Err(BitExtractError::NotEnoughBits) => branch_fail(process, module, fail),
        Err(BitExtractError::InvalidUtf8) => unreachable!("get_integer never returns InvalidUtf8"),
        Err(BitExtractError::InvalidFloatSize) | Err(BitExtractError::NonFiniteFloat) => {
            unreachable!("get_integer never returns InvalidFloatSize")
        }
    }
}

/// `bs_get_float2 {fail, ms, size, unit, flags, dst}` -- extract `size * unit`
/// bits as an IEEE-754 float from the match context in `ms`. The bit count
/// must be 0, 16, 32, or 64; other sizes branch to `fail`. Mirrors
/// `get_binary2`/`get_integer2`'s commit-on-success discipline.
#[allow(clippy::too_many_arguments)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn get_float2<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    ms: &Operand,
    size: &Operand,
    unit: u32,
    flags: BsFieldFlags,
    dst: Register,
) -> Result<(), InterpError> {
    let ms_reg = ctx_register(ms)?;

    let size_value = eval_operand(size, process, module)?;
    let Some(num_bits) = match_field_size_bits(&size_value, unit) else {
        return branch_fail(process, module, fail);
    };

    let mut ctx_term = eval_operand(ms, process, module)?;
    let ctx =
        ctx_term
            .as_match_context_mut()
            .ok_or_else(|| InterpError::UnsupportedInstruction {
                opcode: 118, // bs_get_float2
                name: "bs_get_float2: source register did not hold a match context",
            })?;

    match ctx.get_float(num_bits, term_flags(flags)) {
        Ok(term) => {
            store_register(ms_reg, ctx_term, process)?;
            store_register(dst, term, process)?;
            process.ip += 1;
            Ok(())
        }
        // NonFiniteFloat: OTP rejects a decoded NaN / +/-inf as a match
        // failure (erts_bs_get_float_2's ERTS_FP_ERROR_THOROUGH path), so it
        // branches to `fail` like a length shortfall, not an exception.
        Err(BitExtractError::NotEnoughBits)
        | Err(BitExtractError::InvalidFloatSize)
        | Err(BitExtractError::NonFiniteFloat) => branch_fail(process, module, fail),
        Err(BitExtractError::InvalidUtf8) => unreachable!("get_float never returns InvalidUtf8"),
    }
}

/// `bs_skip_bits2 {fail, ms, size, unit}` -- advance the match context in
/// `ms` by `size * unit` bits.
///
/// `size` resolves to a non-negative OTP small integer at runtime. An invalid
/// value, a product overflow, or a length shortfall branches to `fail`
/// (mirrors OTP's `BS_GET_FIELD_SIZE` + the `new_offset <= sb->end` guard in
/// `i_bs_skip_bits2.execute`). The advanced context is written back to its
/// register only on success -- same commit-on-success discipline as
/// `bs_get_binary2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn skip_bits2<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    ms: &Operand,
    size: &Operand,
    unit: u32,
) -> Result<(), InterpError> {
    let ms_reg = ctx_register(ms)?;

    // Resolve the requested bit-count before touching the context so a
    // bad size operand fails atomically.
    let size_value = eval_operand(size, process, module)?;
    let Some(num_bits) = match_field_size_bits(&size_value, unit) else {
        return branch_fail(process, module, fail);
    };

    let mut ctx_term = eval_operand(ms, process, module)?;
    let ctx =
        ctx_term
            .as_match_context_mut()
            .ok_or_else(|| InterpError::UnsupportedInstruction {
                opcode: 120, // bs_skip_bits2
                name: "bs_skip_bits2: source register did not hold a match context",
            })?;

    match ctx.skip(num_bits) {
        Ok(()) => {
            store_register(ms_reg, ctx_term, process)?;
            process.ip += 1;
            Ok(())
        }
        Err(_) => branch_fail(process, module, fail),
    }
}

/// `bs_test_tail2 {fail, ms, bits}` -- assert exactly `bits` bits remain in
/// the match context; branch to `fail` if not.
///
/// The pre-OTP-25 standalone tail-size assertion (opcode 121). OTP 25+
/// compilers fold this into the `ensure_exactly` command inside a `bs_match`
/// command list; DREAM handles the standalone form for backward compat with
/// `.beam` files compiled by OTP <= 24.
///
/// Semantics (from `emit_bs_test_tail2` in OTP's x86 JIT,
/// `instr_bs.cpp`):
///   if bits_remaining(ms) != bits { jump fail } else { fall through }
///
/// The context position is unchanged on both paths -- this is a pure read.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn test_tail2<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    ms: &Operand,
    bits: u64,
) -> Result<(), InterpError> {
    let value = eval_operand(ms, process, module)?;
    let ctx = value
        .as_match_context()
        .ok_or_else(|| InterpError::UnsupportedInstruction {
            opcode: 121, // bs_test_tail2
            name: "bs_test_tail2: source register did not hold a match context",
        })?;
    if ctx.bits_remaining() != bits as usize {
        branch_fail(process, module, fail)
    } else {
        process.ip += 1;
        Ok(())
    }
}

/// `bs_match_string {fail, ms, bits, string}` -- match a literal byte
/// string against the head of the match context.
///
/// Reads `bits` bits from the match context starting at its current
/// position and compares against the leading `bits` of `string` (per
/// OTP's MSB-first packing). On match, advances the position; on
/// mismatch or insufficient bits, branches to `fail`.
///
/// `Elixir.Phoenix.Controller`'s Accept-header
/// parser uses bit-string matching.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn match_string<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    ms: &Operand,
    bits: u32,
    string: &[u8],
) -> Result<(), InterpError> {
    let ms_reg = ctx_register(ms)?;

    let mut ctx_term = eval_operand(ms, process, module)?;
    let ctx =
        ctx_term
            .as_match_context_mut()
            .ok_or_else(|| InterpError::UnsupportedInstruction {
                opcode: 132, // bs_match_string
                name: "bs_match_string: source register did not hold a match context",
            })?;

    match ctx.match_bytes(bits as usize, string) {
        Ok(true) => {
            store_register(ms_reg, ctx_term, process)?;
            process.ip += 1;
            Ok(())
        }
        Ok(false) | Err(_) => branch_fail(process, module, fail),
    }
}

/// `bs_get_utf8 {fail, ms, dst}` -- decode one UTF-8 code point from the
/// match context in `ms` and bind it as a small integer in `dst`.
///
/// Failure shape mirrors OTP's `i_bs_get_utf8`
/// (`bs_instrs.tab`, body in `erts_bs_get_utf8` in
/// `erl_bits.c`): a truncated buffer or a malformed sequence (bad lead,
/// bad continuation, overlong, surrogate, or > 0x10FFFF) branches to `fail`
/// without committing -- the advanced context is written back only when the
/// decode succeeds.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn get_utf8<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    ms: &Operand,
    dst: Register,
) -> Result<(), InterpError> {
    let ms_reg = ctx_register(ms)?;

    let mut ctx_term = eval_operand(ms, process, module)?;
    let ctx =
        ctx_term
            .as_match_context_mut()
            .ok_or_else(|| InterpError::UnsupportedInstruction {
                opcode: 138, // bs_get_utf8
                name: "bs_get_utf8: source register did not hold a match context",
            })?;

    match ctx.get_utf8() {
        Ok(cp) => {
            store_register(ms_reg, ctx_term, process)?;
            store_register(dst, cp, process)?;
            process.ip += 1;
            Ok(())
        }
        Err(BitExtractError::NotEnoughBits) | Err(BitExtractError::InvalidUtf8) => {
            branch_fail(process, module, fail)
        }
        Err(BitExtractError::InvalidFloatSize) | Err(BitExtractError::NonFiniteFloat) => {
            unreachable!("get_utf8 never returns InvalidFloatSize")
        }
    }
}

/// `bs_skip_utf8 {fail, ms}` -- decode and discard one UTF-8 code point from
/// the match context in `ms`. The decoded value is dropped; on success the
/// advanced context is written back to its register, on truncation or a
/// malformed sequence control branches to `fail` without committing.
///
/// Mirrors `get_utf8` but does not store a destination -- the
/// `bs_skip_utf*` family discards the decoded code point per OTP's
/// `bs_instrs.tab` (which routes through `i_bs_get_utf8` with the
/// scratch X register as the destination).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn skip_utf8<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    ms: &Operand,
) -> Result<(), InterpError> {
    let ms_reg = ctx_register(ms)?;

    let mut ctx_term = eval_operand(ms, process, module)?;
    let ctx =
        ctx_term
            .as_match_context_mut()
            .ok_or_else(|| InterpError::UnsupportedInstruction {
                opcode: 139, // bs_skip_utf8
                name: "bs_skip_utf8: source register did not hold a match context",
            })?;

    match ctx.get_utf8() {
        Ok(_cp) => {
            store_register(ms_reg, ctx_term, process)?;
            process.ip += 1;
            Ok(())
        }
        Err(BitExtractError::NotEnoughBits) | Err(BitExtractError::InvalidUtf8) => {
            branch_fail(process, module, fail)
        }
        Err(BitExtractError::InvalidFloatSize) | Err(BitExtractError::NonFiniteFloat) => {
            unreachable!("skip_utf8 never returns InvalidFloatSize")
        }
    }
}

/// `bs_skip_utf16 {fail, ms, flags}` -- decode and discard one UTF-16 code
/// point from the match context in `ms`. The decoded value is dropped; on
/// success the advanced context is written back to its register, on truncation
/// or an invalid sequence control branches to `fail` without committing.
///
/// Mirrors `get_utf16` but does not store a destination -- the OTP rewrite
/// at `ops.tab` is `bs_get_utf16 Fail Ms Unit Flags x` (scratch X
/// destination). Endianness comes from `flags.little`/`native`.
///
/// OTP source: `ops.tab` and the
/// `erts_bs_get_utf16` body in `erl_bits.c`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn skip_utf16<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    ms: &Operand,
    flags: BsFieldFlags,
) -> Result<(), InterpError> {
    let ms_reg = ctx_register(ms)?;
    let mut ctx_term = eval_operand(ms, process, module)?;
    let ctx =
        ctx_term
            .as_match_context_mut()
            .ok_or_else(|| InterpError::UnsupportedInstruction {
                opcode: 141, // bs_skip_utf16
                name: "bs_skip_utf16: source register did not hold a match context",
            })?;

    match ctx.get_utf16(term_flags(flags)) {
        Ok(_cp) => {
            store_register(ms_reg, ctx_term, process)?;
            process.ip += 1;
            Ok(())
        }
        Err(BitExtractError::NotEnoughBits) | Err(BitExtractError::InvalidUtf8) => {
            branch_fail(process, module, fail)
        }
        Err(BitExtractError::InvalidFloatSize) | Err(BitExtractError::NonFiniteFloat) => {
            unreachable!("skip_utf16 never returns InvalidFloatSize")
        }
    }
}

/// `bs_skip_utf32 {fail, ms, flags}` -- decode and discard one UTF-32 code
/// point from the match context in `ms`. The decoded value is dropped; on
/// success the advanced context is written back to its register, on truncation
/// or an invalid codepoint control branches to `fail` without committing.
///
/// Mirrors `get_utf32` but does not store a destination -- the OTP rewrite
/// at `ops.tab` is a two-step `bs_get_integer2 + i_bs_validate_unicode_retract`
/// pair. DREAM folds read + validate into one commit-on-success step (same
/// as `BsGetUtf32`). Endianness comes from `flags.little`/`native`.
///
/// OTP source: `ops.tab` and the
/// `erts_bs_get_utf32`/`validate_unicode_retract` bodies at
/// `erts/emulator/beam/erl_bits.c`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn skip_utf32<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    ms: &Operand,
    flags: BsFieldFlags,
) -> Result<(), InterpError> {
    let ms_reg = ctx_register(ms)?;
    let mut ctx_term = eval_operand(ms, process, module)?;
    let ctx =
        ctx_term
            .as_match_context_mut()
            .ok_or_else(|| InterpError::UnsupportedInstruction {
                opcode: 143, // bs_skip_utf32
                name: "bs_skip_utf32: source register did not hold a match context",
            })?;

    match ctx.get_utf32(term_flags(flags)) {
        Ok(_cp) => {
            store_register(ms_reg, ctx_term, process)?;
            process.ip += 1;
            Ok(())
        }
        Err(BitExtractError::NotEnoughBits) | Err(BitExtractError::InvalidUtf8) => {
            branch_fail(process, module, fail)
        }
        Err(BitExtractError::InvalidFloatSize) | Err(BitExtractError::NonFiniteFloat) => {
            unreachable!("skip_utf32 never returns InvalidFloatSize")
        }
    }
}

/// `bs_get_utf16 {fail, ms, flags, dst}` -- decode one UTF-16 code point
/// (one 16-bit code unit, or a surrogate pair) and bind it as a small
/// integer in `dst`. The endianness comes from `flags.little`/`native`.
///
/// Failure shape mirrors OTP's `erts_bs_get_utf16`
/// (`erl_bits.c`): truncated input, an isolated low surrogate as the
/// lead word, or a high surrogate not followed by a valid low surrogate
/// branches to `fail` without committing.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn get_utf16<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    ms: &Operand,
    flags: BsFieldFlags,
    dst: Register,
) -> Result<(), InterpError> {
    let ms_reg = ctx_register(ms)?;
    let mut ctx_term = eval_operand(ms, process, module)?;
    let ctx =
        ctx_term
            .as_match_context_mut()
            .ok_or_else(|| InterpError::UnsupportedInstruction {
                opcode: 140, // bs_get_utf16
                name: "bs_get_utf16: source register did not hold a match context",
            })?;

    match ctx.get_utf16(term_flags(flags)) {
        Ok(cp) => {
            store_register(ms_reg, ctx_term, process)?;
            store_register(dst, cp, process)?;
            process.ip += 1;
            Ok(())
        }
        Err(BitExtractError::NotEnoughBits) | Err(BitExtractError::InvalidUtf8) => {
            branch_fail(process, module, fail)
        }
        Err(BitExtractError::InvalidFloatSize) | Err(BitExtractError::NonFiniteFloat) => {
            unreachable!("get_utf16 never returns InvalidFloatSize")
        }
    }
}

/// `bs_get_utf32 {fail, ms, flags, dst}` -- read one 32-bit Unicode code
/// point, validate against the codepoint range, and bind as a small integer
/// in `dst`. Endianness comes from `flags.little`/`native`.
///
/// OTP composes this opcode from `bs_get_integer2` + `validate_unicode_retract`
/// (`ops.tab`); DREAM does it in one pass with commit-on-success on the
/// match-context register. Truncation or a value outside `0..=0x10FFFF` or
/// in the surrogate range `0xD800..=0xDFFF` branches to `fail`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn get_utf32<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    ms: &Operand,
    flags: BsFieldFlags,
    dst: Register,
) -> Result<(), InterpError> {
    let ms_reg = ctx_register(ms)?;
    let mut ctx_term = eval_operand(ms, process, module)?;
    let ctx =
        ctx_term
            .as_match_context_mut()
            .ok_or_else(|| InterpError::UnsupportedInstruction {
                opcode: 142, // bs_get_utf32
                name: "bs_get_utf32: source register did not hold a match context",
            })?;

    match ctx.get_utf32(term_flags(flags)) {
        Ok(cp) => {
            store_register(ms_reg, ctx_term, process)?;
            store_register(dst, cp, process)?;
            process.ip += 1;
            Ok(())
        }
        Err(BitExtractError::NotEnoughBits) | Err(BitExtractError::InvalidUtf8) => {
            branch_fail(process, module, fail)
        }
        Err(BitExtractError::InvalidFloatSize) | Err(BitExtractError::NonFiniteFloat) => {
            unreachable!("get_utf32 never returns InvalidFloatSize")
        }
    }
}

/// `bs_init_writable` -- replace X(0) with an empty binary accumulator.
///
/// The value is `<<>>`, but the allocation behind it is already the size the
/// compiler hinted at in X(0), so the `private_append` segments that follow
/// fill it in rather than building a right-sized binary each time. That is
/// what makes a `<<Acc/binary, Chunk>>` loop linear.
///
/// The allocation is observable: `binary:referenced_byte_size/1` reports it,
/// so an accumulator seeded by this opcode reports the hint rather than zero,
/// exactly as C BEAM's `erts_bs_init_writable` does.
///
/// OTP source: `ops.tab` (`bs_init_writable`),
/// `bs_instrs.tab` (emulator body, `erts_bs_init_writable`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn init_writable<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
) -> Result<(), InterpError> {
    // Read the capacity hint from X(0) before overwriting it. OTP takes a
    // non-negative small as the allocation size and falls back to 1024 for
    // anything else (`erts_bs_init_writable`).
    let hint = writable_initial_capacity(
        process
            .x_regs
            .first()
            .and_then(|t| i64::try_from(t.clone()).ok()),
    );
    if !writable_initial_capacity_within_system_limit(hint) {
        return Err(InterpError::Exception(
            dreamvm_error::Exception::system_limit_no_interner(),
        ));
    }
    store_register(Register::X(0), Term::writable_binary(hint), process)?;
    process.ip += 1;
    Ok(())
}

/// Clone and classify the legacy append source without changing its register.
///
/// Phase 1 can be observable even when a later put fails. Keeping the original
/// register word in place preserves source and destination aliasing while the
/// shared lifecycle records the irreversible capacity and writer transition.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn read_append_accumulator<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    value: &Operand,
    unit: u32,
) -> Result<Result<Term, SegmentFail>, InterpError> {
    let source = eval_operand(value, process, module)?;
    let rejection = match source.view() {
        ReprView::Binary(bytes) if bitstring_fits_unit((bytes.len() as u64) * 8, unit) => {
            return Ok(Ok(source));
        }
        ReprView::BitBinary(bitstring) if bitstring_fits_unit(bitstring.bit_len(), unit) => {
            return Ok(Ok(source));
        }
        ReprView::Binary(_) | ReprView::BitBinary(_) => ValueFail::Unit,
        _ => ValueFail::Type,
    };
    Ok(Err(SegmentFail::from_value_fail(
        rejection, "binary", source,
    )))
}

/// Whether a sub-byte source of `bit_len` bits may seed an `append` segment of
/// the given `unit`. OTP's `erts_bs_append` requires the source bit length to
/// be a multiple of the unit (`erl_bits.c`); a unit of 0 or 1 imposes no
/// constraint (`<<Acc/bitstring, ...>>`). Mirrors the `EnsureAtLeast` /
/// `put_binary_all` unit checks elsewhere in this module.
fn bitstring_fits_unit(bit_len: u64, unit: u32) -> bool {
    unit <= 1 || bit_len.is_multiple_of(u64::from(unit))
}

/// Append one construction segment to `builder`.
///
/// Returns `Ok(Ok(bits))` on success -- where `bits` counts only the payload
/// COPIED out of a bitstring source, the quantity OTP charges reductions for
/// -- `Ok(Err(err))` on a BEAM-level build failure, and `Err` only for a true
/// interpreter error from operand evaluation.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn apply_segment<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    builder: &mut BinaryBuilder,
    seg: &BsConstructSegment,
) -> Result<Result<u64, SegmentFail>, InterpError> {
    // The segment's OTP `Type` atom for the EEP-54 `cause` tuple. A `:size`
    // failure (bad size operand) keeps the segment's own type atom -- e.g.
    // `<<X::binary-size(N)>>` with a bad `N` reports `{_, binary, size, N}`.
    let type_atom = segment_type_atom(seg);
    let outcome = match seg {
        BsConstructSegment::Integer {
            seg: _,
            flags,
            size,
            unit,
            value,
        } => {
            let size = match segment_bits(process, module, size, *unit)? {
                Ok(s) => s,
                Err(e) => return Ok(Err(e.into_fail(type_atom))),
            };
            let value = eval_operand(value, process, module)?;
            builder
                .push_integer(&value, size.bits, build_flags(*flags))
                .map(|()| 0)
                .map_err(|e| SegmentFail::from_build_error(e, type_atom, value, size.term))
        }
        BsConstructSegment::Binary {
            seg: _,
            size,
            unit,
            value,
        } => {
            let size = match size {
                None => None,
                Some(s) => match segment_bits(process, module, s, *unit)? {
                    Ok(s) => Some(s),
                    Err(e) => return Ok(Err(e.into_fail(type_atom))),
                },
            };
            let (size_bits, size_term) = match size {
                Some(SegmentSize { bits, term }) => (Some(bits), Some(term)),
                None => (None, None),
            };
            let value = eval_operand(value, process, module)?;
            // Payload copied out of a bitstring source: what OTP's
            // `erts_bs_put_binary` / `erts_bs_put_binary_all` charge for.
            let before = builder.bit_len() as u64;
            builder
                .push_binary(&value, size_bits, *unit)
                .map(|()| builder.bit_len() as u64 - before)
                .map_err(|e| {
                    // `<<X/binary>>` has no size operand; the value is the only
                    // term OTP could name, and on 64-bit it has no size-derived
                    // `system_limit` path at all (`bs_instrs.tab` guards
                    // `BSC_BINARY_ALL` under `#ifndef ARCH_64`).
                    let size_value = size_term.unwrap_or_else(|| value.clone());
                    SegmentFail::from_build_error(e, type_atom, value, size_value)
                })
        }
        BsConstructSegment::Utf8 { seg: _, value } => {
            let value = eval_operand(value, process, module)?;
            builder
                .push_utf8(&value)
                .map(|()| 0)
                .map_err(|e| SegmentFail::from_build_error(e, type_atom, value.clone(), value))
        }
        BsConstructSegment::Utf16 {
            seg: _,
            flags,
            value,
        } => {
            let value = eval_operand(value, process, module)?;
            builder
                .push_utf16(&value, build_flags(*flags))
                .map(|()| 0)
                .map_err(|e| SegmentFail::from_build_error(e, type_atom, value.clone(), value))
        }
        BsConstructSegment::Utf32 {
            seg: _,
            flags,
            value,
        } => {
            let value = eval_operand(value, process, module)?;
            builder
                .push_utf32(&value, build_flags(*flags))
                .map(|()| 0)
                .map_err(|e| SegmentFail::from_build_error(e, type_atom, value.clone(), value))
        }
        BsConstructSegment::Float {
            seg: _,
            flags,
            size,
            unit,
            value,
        } => {
            let size = match segment_bits(process, module, size, *unit)? {
                Ok(s) => s,
                Err(e) => return Ok(Err(e.into_fail(type_atom))),
            };
            let bits = size.bits;
            // OTP rejects an unsupported float width before inspecting the
            // value operand. Keep the resolved width as the EEP54 offender.
            if !matches!(bits, 16 | 32 | 64) {
                return Ok(Err(SegmentFail::Badarg {
                    type_atom,
                    error_atom: "invalid",
                    value: Term::int(bits as i64),
                }));
            }
            let value = eval_operand(value, process, module)?;
            builder
                .push_float(&value, bits, build_flags(*flags))
                .map(|()| 0)
                .map_err(|e| match e {
                    // `invalid` is the one cause whose value is neither the
                    // segment value nor the size operand: OTP returns
                    // `make_small(num_bits)`, so `<<42.0:(id(1))/float>>`
                    // reports `{1,float,invalid,1}`. The resolved WIDTH, which
                    // for a non-unit-1 segment is not the size operand either.
                    BuildError::Badarg(ValueFail::Invalid) => SegmentFail::Badarg {
                        type_atom,
                        error_atom: "invalid",
                        value: Term::int(bits as i64),
                    },
                    other => SegmentFail::from_build_error(other, type_atom, value, size.term),
                })
        }
        BsConstructSegment::String { seg: _, bytes } => {
            // A literal string is compile-time data, not a copy out of a
            // runtime bitstring, so it charges no reductions -- matching
            // `erts_bs_put_string`, the one copying primitive in `erl_bits.c`
            // with no `BUMP_REDS`.
            builder.push_string(bytes).map(|()| 0).map_err(|e| {
                // A literal-string segment is byte-aligned bytes; it never
                // fails in practice, but keep the cause well-formed.
                let literal = Term::binary(bytes.to_vec());
                SegmentFail::from_build_error(e, type_atom, literal.clone(), literal)
            })
        }
        BsConstructSegment::Append {
            seg: _,
            value,
            unit,
            private: _,
        } => {
            // `create_bin` peels a LEADING append segment off and routes it
            // through the accumulator's own allocation, which is where OTP puts
            // it and the only position OTP's compiler ever emits. An append
            // reaching here is therefore a later segment: seed the builder from
            // a copy, which is correct but discards whatever the earlier
            // segments contributed, exactly as before.
            //
            // A sub-byte source (`Repr::BitBinary`) is valid only when its bit
            // length is a multiple of the segment unit, and so is a whole-byte
            // one: byte alignment implies divisibility only for a unit that
            // divides 8, and a unit may be anything up to 256, so
            // `<<Bin/binary-unit:16, 0:1>>` with a one-byte `Bin` is 8 bits
            // against unit 16 and must raise `badarg`.
            let value = eval_operand(value, process, module)?;
            match value.view() {
                ReprView::Binary(bytes) if bitstring_fits_unit((bytes.len() as u64) * 8, *unit) => {
                    *builder = BinaryBuilder::from_prefix(bytes);
                    Ok(builder.bit_len() as u64)
                }
                ReprView::BitBinary(bb) if bitstring_fits_unit(bb.bit_len(), *unit) => {
                    *builder = BinaryBuilder::from_bitstring(bb);
                    Ok(builder.bit_len() as u64)
                }
                ReprView::Binary(_) | ReprView::BitBinary(_) => Err(SegmentFail::from_value_fail(
                    ValueFail::Unit,
                    type_atom,
                    value,
                )),
                _ => Err(SegmentFail::from_value_fail(
                    ValueFail::Type,
                    type_atom,
                    value,
                )),
            }
        }
    };
    Ok(outcome)
}

/// A binary-construction failure with the detail OTP's `format_bs_fail/2`
/// needs to render "construction of binary failed: segment N of type 'T': ...".
///
/// The dispatch loop stamps the 1-based segment number; this struct carries the
/// per-segment cause: the `Type` atom (`integer`/`binary`/`float`/`utf8`/...),
/// the `Error` atom (`type`/`size`/`unit`/`short`), and the offending term.
/// `SystemLimit` is a separate kind only in the exception class it raises: OTP
/// stamps the SAME `cause` tuple on it, because
/// `erts_prepare_bs_construct_fail_info` (`beam/emu/beam_emu.c`) builds the map
/// before it ORs `EXF_HAS_EXT_INFO` into whichever reason it was handed.
enum SegmentFail {
    /// A value-level `badarg`. Carries the EEP-54 `cause` detail.
    Badarg {
        /// The `Type` atom for the segment (`integer`, `binary`, `float`,
        /// `utf8`, `utf16`, `utf32`).
        type_atom: &'static str,
        /// The `Error` atom (`type`, `size`, `unit`, `short`).
        error_atom: &'static str,
        /// The offending term: the bad segment value, or the bad size operand.
        value: Term,
    },
    /// A size that exceeds what a binary can hold: `error:system_limit`.
    ///
    /// The `Error` atom is always `size`. Sizing-loop failures name the size
    /// operand, while cumulative append overflow names the exact accumulator
    /// source, matching `erts_bs_append_checked` and private append.
    SystemLimit {
        /// The `Type` atom for the segment.
        type_atom: &'static str,
        /// The value OTP names in the failure cause. For ordinary size failures
        /// this is the size operand. For cumulative append overflow it is the
        /// original accumulator source.
        value: Term,
    },
}

impl SegmentFail {
    /// Build a value-level failure from a [`ValueFail`] classification.
    fn from_value_fail(fail: ValueFail, type_atom: &'static str, value: Term) -> Self {
        SegmentFail::Badarg {
            type_atom,
            error_atom: value_fail_atom(fail),
            value,
        }
    }

    /// Build a failure from a builder [`BuildError`] plus the segment's type,
    /// offending value, and size operand.
    ///
    /// The two terms differ because OTP's `cause` names different things for
    /// the two reasons: a `badarg` names the value that was wrong, a
    /// `system_limit` names the size that could not be honoured.
    fn from_build_error(
        err: BuildError,
        type_atom: &'static str,
        value: Term,
        size_value: Term,
    ) -> Self {
        match err {
            BuildError::Badarg(fail) => SegmentFail::from_value_fail(fail, type_atom, value),
            BuildError::SystemLimit => SegmentFail::SystemLimit {
                type_atom,
                value: size_value,
            },
        }
    }
}

/// OTP's `Error` atom for a value-level [`ValueFail`].
fn value_fail_atom(fail: ValueFail) -> &'static str {
    match fail {
        ValueFail::Type => "type",
        ValueFail::Unit => "unit",
        ValueFail::Short => "short",
        ValueFail::Invalid => "invalid",
        ValueFail::NoFloat => "no_float",
    }
}

/// The OTP `Type` atom a segment reports in its `cause` tuple.
fn segment_type_atom(seg: &BsConstructSegment) -> &'static str {
    match seg {
        BsConstructSegment::Integer { .. } => "integer",
        // `binary`, `string`, and `append` segments all report `binary`:
        // `string` is a literal binary, `append` (`<<Acc/binary, ...>>`) is a
        // binary source (`erts_bs_append`).
        BsConstructSegment::Binary { .. }
        | BsConstructSegment::String { .. }
        | BsConstructSegment::Append { .. } => "binary",
        BsConstructSegment::Float { .. } => "float",
        BsConstructSegment::Utf8 { .. } => "utf8",
        BsConstructSegment::Utf16 { .. } => "utf16",
        BsConstructSegment::Utf32 { .. } => "utf32",
    }
}

/// A size-resolution failure: a bad size operand (`badarg`, carrying the
/// offending size term) or an over-large `size * unit` product (`system_limit`).
enum SizeOutcome {
    BadSize(Term),
    SystemLimit(Term),
}

impl SizeOutcome {
    /// Promote a size failure to a [`SegmentFail`] for the segment's type. Both
    /// report `{_, Type, size, SizeValue}`; they differ only in the exception
    /// class, exactly as `bs_instrs.tab` does when it picks between `BADARG`
    /// and `SYSTEM_LIMIT` while passing `am_size` and `Size` to both.
    fn into_fail(self, type_atom: &'static str) -> SegmentFail {
        match self {
            SizeOutcome::BadSize(value) => SegmentFail::Badarg {
                type_atom,
                error_atom: "size",
                value,
            },
            SizeOutcome::SystemLimit(value) => SegmentFail::SystemLimit { type_atom, value },
        }
    }
}

/// A resolved segment size: the bit count to build, and the size operand it
/// came from.
///
/// The operand is kept rather than dropped because a `system_limit` raised
/// LATER (by the builder, once the accumulated length overflows) still names
/// this segment's size in its EEP-54 `cause`.
struct SegmentSize {
    /// `size * unit`, in bits.
    bits: usize,
    /// The evaluated size operand, as OTP's `cause` tuple reports it.
    term: Term,
}

/// Resolve a segment's `size * unit` to a bit count.
///
/// `size` is a literal integer or a register holding one. A non-integer or
/// NEGATIVE size is `badarg` (OTP raises `badarg` for a bad size operand, with
/// the offending size term in the `cause`). A non-negative size too large to
/// be a bitstring length -- including one that does not fit an `i64` -- is
/// `system_limit`, as is an overflowing `size * unit` product. The outer `Result` carries
/// a true interpreter error from operand eval.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn segment_bits<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    size: &Operand,
    unit: u32,
) -> Result<Result<SegmentSize, SizeOutcome>, InterpError> {
    let size_val = eval_operand(size, process, module)?;
    let n = match i64::try_from(size_val.clone()) {
        Ok(n) if n >= 0 => n,
        Ok(_) => return Ok(Err(SizeOutcome::BadSize(size_val))),
        // Does not fit an i64. A NON-NEGATIVE integer that large is not a bad
        // argument -- it is a size no bitstring can have, which OTP reports as
        // `system_limit`. Only a negative or non-integer size is `badarg`
        // (`bs_construct_SUITE:system_limit` asserts both:
        // `<<0:(1 bsl 67)>>` is system_limit while `<<42:(-1)>>` is badarg).
        // Treating "will not fit i64" as a bad argument collapsed the two.
        Err(_) => {
            let negative = match size_val.view() {
                dreamvm_term::ReprView::BigInt(big) => {
                    // Sign, not magnitude: the only question is whether an
                    // out-of-i64 size is negative.
                    big.sign() == dreamvm_nif::BigInt::from(-1).sign()
                }
                // Not an integer at all -- `badarg`, like a negative size.
                _ => true,
            };
            return Ok(Err(if negative {
                SizeOutcome::BadSize(size_val)
            } else {
                SizeOutcome::SystemLimit(size_val)
            }));
        }
    };
    let bits = match (n as u64).checked_mul(u64::from(unit)) {
        Some(b) => b,
        None => return Ok(Err(SizeOutcome::SystemLimit(size_val))),
    };
    // The SIGNED bit count has to fit in a word. `bs_instrs.tab` raises
    // `system_limit` when `size >> (sizeof(Uint) * 8 - 1) != 0`, so any product
    // with bit 63 set is over the limit even though it is a perfectly good
    // `u64`. `usize::try_from` alone is a weaker bound on a 64-bit host and let
    // `<<Bin:((1 bsl 59)-1)/binary-unit:32>>` (`2^64 - 32` bits) reach the
    // builder, which then reported the SOURCE as too short -- a `badarg` where
    // C BEAM raises `system_limit`.
    if bits >> 63 != 0 {
        return Ok(Err(SizeOutcome::SystemLimit(size_val)));
    }
    match usize::try_from(bits) {
        Ok(bits) => Ok(Ok(SegmentSize {
            bits,
            term: size_val,
        })),
        Err(_) => Ok(Err(SizeOutcome::SystemLimit(size_val))),
    }
}

/// Convert a [`SegmentFail`] into the right control-flow outcome.
///
/// A value-level `badarg` raises `error:badarg` with an EEP-54 `error_info`
/// map (`#{cause => {Segment, Type, Error, Value}, function => format_bs_fail,
/// module => erl_erts_errors}`) stamped on the top stack frame, so OTP's
/// `erl_erts_errors:format_bs_fail/2` renders the
/// "construction of binary failed: segment N of type 'T': ..." message
/// byte-for-byte with C BEAM. `SystemLimit` raises `error:system_limit` and
/// carries the SAME map with `size` as its `Error` atom -- OTP builds the map
/// unconditionally in `erts_prepare_bs_construct_fail_info` and ORs
/// `EXF_HAS_EXT_INFO` into whichever reason it was handed, so a bare
/// `system_limit` with no `error_info` is a divergence, not a simplification.
/// Both branch to `fail` when `fail != NO_FAIL`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn finish_build_error<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    segment: usize,
    err: SegmentFail,
) -> Result<(), InterpError> {
    match err {
        SegmentFail::Badarg {
            type_atom,
            error_atom,
            value,
        } => {
            let exc = dreamvm_error::Exception::badarg_no_interner().with_top_frame_error_info(
                bs_fail_error_info(segment, type_atom, error_atom, value),
            );
            raise_or_branch(process, module, fail, exc)
        }
        SegmentFail::SystemLimit { type_atom, value } => {
            let exc = dreamvm_error::Exception::system_limit_no_interner()
                .with_top_frame_error_info(bs_fail_error_info(segment, type_atom, "size", value));
            raise_or_branch(process, module, fail, exc)
        }
    }
}

/// Build OTP's EEP-54 binary-construction `error_info` map:
/// `#{cause => {Segment, Type, Error, Value}, function => format_bs_fail,
/// module => erl_erts_errors}` (`erl_erts_errors:format_bs_fail/2`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn bs_fail_error_info(
    segment: usize,
    type_atom: &'static str,
    error_atom: &'static str,
    value: Term,
) -> Term {
    let atom =
        |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom"));
    let cause = Term::tuple(vec![
        Term::int(segment as i64),
        atom(type_atom),
        atom(error_atom),
        value,
    ]);
    Term::map_from_pairs(vec![
        (atom("cause"), cause),
        (atom("function"), atom("format_bs_fail")),
        (atom("module"), atom("erl_erts_errors")),
    ])
}

/// Branch to `fail`, or raise `exc` directly when `fail == Label::NO_FAIL`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn raise_or_branch<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    exc: dreamvm_error::Exception,
) -> Result<(), InterpError> {
    if fail == Label::NO_FAIL {
        Err(InterpError::Exception(exc))
    } else {
        process.ip = resolve_label(module, fail)?;
        Ok(())
    }
}

#[cfg(test)]
mod field_size_tests {
    use proptest::prelude::*;

    use super::match_field_size_bits;
    use dreamvm_term::Term;

    const OTP_64_MAX_SMALL: i64 = (1_i64 << 59) - 1;

    #[test]
    fn match_field_size_rejects_every_otp_failure_class() {
        let noninteger = Term::atom("not_integer".parse().expect("atom"));

        assert_eq!(match_field_size_bits(&noninteger, 64), None);
        assert_eq!(match_field_size_bits(&Term::int(-1), 64), None);
        // This value is still an immediate in DREAM's wider i61 layout, but
        // OTP 29 boxes it and BS_GET_FIELD_SIZE rejects it.
        assert_eq!(
            match_field_size_bits(&Term::int(OTP_64_MAX_SMALL + 1), 1),
            None
        );
        assert_eq!(match_field_size_bits(&Term::int(1_i64 << 58), 64), None);
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn match_field_size_accepts_the_full_unsigned_word_boundary() {
        let max_size = (usize::MAX / 64) as i64;

        assert_eq!(
            match_field_size_bits(&Term::int(max_size), 64),
            Some(usize::MAX - 63)
        );
        assert_eq!(match_field_size_bits(&Term::int(max_size + 1), 64), None);
        // Match sizing uses an unsigned word. Construction deliberately has
        // a stricter signed-word system_limit boundary in segment_bits.
        assert!(match_field_size_bits(&Term::int(max_size), 64).unwrap() > i64::MAX as usize);
    }

    proptest! {
        #[test]
        fn match_field_size_matches_the_otp_64_rule(size in any::<i64>(), unit in any::<u32>()) {
            let expected = if (0..=OTP_64_MAX_SMALL).contains(&size) {
                (size as u64)
                    .checked_mul(u64::from(unit))
                    .and_then(|bits| usize::try_from(bits).ok())
            } else {
                None
            };

            prop_assert_eq!(
                match_field_size_bits(&Term::int(size), unit),
                expected
            );
        }
    }
}

#[cfg(all(
    test,
    feature = "test-observability",
    not(feature = "term-heap-kernel-migration")
))]
mod observability_tests {
    use std::sync::Arc;

    use dreamvm_ir::{
        BsConstructSegment, BsFieldFlags, BsMatchCommand, DreamModule, Label, Operand, Register,
    };
    use dreamvm_term::{Arena, AtomIndex, BinaryMatchContext, ReprView, Term};

    use super::{
        BsMatchObservability, BsMatchObservabilityEvent, OTP_SMALL_MAX, OTP_SMALL_MIN,
        OtpPtabSizingGeometry, OtpUtfSizingContext, bs_fail_error_info,
        bs_match_observability_snapshot, create_bin, create_bin_with_writable_limit_for_test,
        otp_jit_utf8_sizing_bytes, otp_small_word, otp_utf16_sizing_bytes,
        record_bs_match_observability, reset_bs_match_observability, run_bs_match_commands,
    };
    use crate::{InterpError, Process};

    fn process() -> Process {
        let pid = dreamvm_term::VmIdentityDomain::new()
            .mint_pid(0, 0)
            .expect("test pid");
        Process::new(pid)
    }

    fn module() -> DreamModule {
        let name = AtomIndex::pack("binary_dispatch_test".parse().unwrap(), 0, 0);
        DreamModule::with_defaults(
            name,
            Vec::new(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        )
    }

    fn binary_root_id(term: &Term) -> usize {
        let mut roots = Vec::new();
        term.for_each_refc_binary(|root| roots.push(root));
        assert_eq!(roots.len(), 1);
        roots[0].id
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn utf_sizing_matches_jit_validation_and_otp_ptab_geometry() {
        let context = OtpUtfSizingContext::otp_defaults();
        let utf16_width = |value: &Term| otp_utf16_sizing_bytes(context.word(value));

        for (name, value, utf8_expected, utf16_expected) in [
            ("negative small", Term::int(-1), None, 4),
            ("surrogate", Term::int(0xd800), None, 2),
            ("past Unicode", Term::int(0x11_0000), None, 4),
            ("nil", Term::nil(), None, 2),
            ("float", Term::float(1.0), None, 4),
            (
                "bignum",
                Term::bigint(num_bigint::BigInt::from(1_u8) << 100),
                None,
                4,
            ),
            (
                "tuple",
                Term::tuple(vec![Term::int(1), Term::int(2)]),
                None,
                4,
            ),
            ("list", Term::cons(Term::int(1), Term::nil()), None, 4),
            ("binary", Term::binary(vec![1]), None, 4),
        ] {
            assert_eq!(otp_jit_utf8_sizing_bytes(&value), utf8_expected, "{name}");
            assert_eq!(utf16_width(&value), utf16_expected, "{name}");
        }

        for (codepoint, bytes) in [(0x7f, 1), (0x7ff, 2), (0xffff, 3), (0x10_ffff, 4)] {
            assert_eq!(
                otp_jit_utf8_sizing_bytes(&Term::int(codepoint)),
                Some(bytes)
            );
        }

        let atom = Term::atom("false".parse().expect("test atom"));
        let atom_index = atom.as_atom().expect("atom").index();
        let atom_word = (u64::from(atom_index) << 6) | 0x0b;
        assert_eq!(context.word(&atom), atom_word);
        assert_eq!(otp_jit_utf8_sizing_bytes(&atom), None);
        assert_eq!(utf16_width(&atom), otp_utf16_sizing_bytes(atom_word));

        let domain = dreamvm_term::VmIdentityDomain::new();
        let pid = Term::pid(domain.mint_pid(1, 0).expect("internal pid"));
        let port = Term::port(domain.mint_port(1).expect("internal port"));
        assert_eq!(context.word(&pid), 0x83);
        assert_eq!(context.word(&port), 0x87);
        assert_eq!(otp_jit_utf8_sizing_bytes(&pid), None);
        assert_eq!(otp_jit_utf8_sizing_bytes(&port), None);
        assert_eq!(utf16_width(&pid), 2);
        assert_eq!(utf16_width(&port), 2);

        assert_eq!(
            context.word(&Term::int(OTP_SMALL_MIN)),
            otp_small_word(OTP_SMALL_MIN)
        );
        assert_eq!(
            context.word(&Term::int(OTP_SMALL_MAX)),
            otp_small_word(OTP_SMALL_MAX)
        );
        assert_eq!(context.word(&Term::int(OTP_SMALL_MIN - 1)), u64::MAX);
        assert_eq!(context.word(&Term::int(OTP_SMALL_MAX + 1)), u64::MAX);
        assert_eq!(utf16_width(&Term::int(OTP_SMALL_MIN - 1)), 4);
        assert_eq!(utf16_width(&Term::int(OTP_SMALL_MAX + 1)), 4);

        assert_eq!(
            OtpPtabSizingGeometry::new((1 << 19) + 1).word(1, 0x03),
            OtpPtabSizingGeometry::new(1 << 20).word(1, 0x03),
            "OTP rounds each configured ptab size up to a power of two"
        );
    }

    #[test]
    fn one_field_records_one_commit_then_one_rollback() {
        reset_bs_match_observability();
        let mut context = BinaryMatchContext::from_bytes(Arc::from([0_u8, 0, 0, 7]));
        let commands = [BsMatchCommand::Integer {
            live: 0,
            flags: BsFieldFlags::default(),
            size: 32,
            unit: 1,
            dst: Register::X(0),
        }];

        for expected_match in [true, false] {
            record_bs_match_observability(BsMatchObservabilityEvent::MatchAttempt);
            record_bs_match_observability(BsMatchObservabilityEvent::UniqueProjection);
            assert_eq!(
                run_bs_match_commands(&mut context, &commands)
                    .expect("command core must stay infallible")
                    .is_some(),
                expected_match,
            );
        }

        assert_eq!(
            bs_match_observability_snapshot(),
            BsMatchObservability {
                match_attempts: 2,
                helper_core_entries: 2,
                unique_projections: 2,
                shared_fallbacks: 0,
                cursor_commits: 1,
                mismatch_rollbacks: 1,
            }
        );
        reset_bs_match_observability();
        assert_eq!(
            bs_match_observability_snapshot(),
            BsMatchObservability::default()
        );
    }

    #[test]
    fn hand_built_fixed_commands_fail_when_the_bit_product_is_unrepresentable() {
        let commands = [
            BsMatchCommand::Integer {
                live: 0,
                flags: BsFieldFlags::default(),
                size: 1_u64 << 63,
                unit: 2,
                dst: Register::X(0),
            },
            BsMatchCommand::Binary {
                live: 0,
                flags: BsFieldFlags::default(),
                size: Some(1_u64 << 63),
                unit: 2,
                dst: Register::X(0),
            },
            BsMatchCommand::Integer {
                live: 0,
                flags: BsFieldFlags::default(),
                size: u64::MAX,
                unit: 2,
                dst: Register::X(0),
            },
            BsMatchCommand::Binary {
                live: 0,
                flags: BsFieldFlags::default(),
                size: Some(u64::MAX),
                unit: 2,
                dst: Register::X(0),
            },
        ];

        for command in commands {
            let mut context = BinaryMatchContext::from_bytes(Arc::from([]));
            assert!(
                run_bs_match_commands(&mut context, &[command])
                    .expect("an unrepresentable positive field is a mismatch")
                    .is_none()
            );
            assert_eq!(context.bit_pos(), 0);
        }
    }

    #[test]
    fn fixed_integer_command_multiplies_a_representable_field_unit() {
        let mut context = BinaryMatchContext::from_bytes(Arc::from([0x12_u8, 0x34, 0x56, 0x78]));
        let commands = [BsMatchCommand::Integer {
            live: 0,
            flags: BsFieldFlags::default(),
            size: 2,
            unit: 8,
            dst: Register::X(0),
        }];

        let writes = run_bs_match_commands(&mut context, &commands)
            .expect("the fixed command core remains infallible")
            .expect("two eight-bit units fit the context");
        assert_eq!(writes.as_slice(), [(Register::X(0), Term::int(0x1234))]);
        assert_eq!(context.bit_pos(), 16);
    }

    #[test]
    fn append_mode_routes_private_zero_and_checked_zero_distinctly() {
        for (private, expected_shared_size) in [(false, 256), (true, 0)] {
            let mut process = process();
            let source = Term::writable_binary(256);
            let source_id = binary_root_id(&source);
            process.x_regs[0] = source;
            let segments = [BsConstructSegment::Append {
                seg: 9,
                value: Operand::Register(Register::X(0)),
                unit: 8,
                private,
            }];

            create_bin(
                &mut process,
                &module(),
                Label::NO_FAIL,
                Register::X(0),
                &segments,
                OtpUtfSizingContext::otp_defaults(),
            )
            .expect("zero append succeeds");

            assert_eq!(binary_root_id(&process.x_regs[0]), source_id);
            let observed = process.x_regs[0].copy_into(&mut Arena::off_heap());
            let mut roots = Vec::new();
            observed.for_each_refc_binary(|root| roots.push(root));
            assert_eq!(roots[0].size, expected_shared_size);
        }
    }

    #[test]
    fn append_system_limit_restores_source_destination_and_exact_cause() {
        let mut process = process();
        let source = Term::writable_binary(256)
            .append_writable_bitstring(&[0xa5], 8, dreamvm_term::WritableAppendMode::Private)
            .unwrap()
            .term;
        let source_id = binary_root_id(&source);
        let source_value = source.clone();
        let destination = Term::tuple(vec![Term::int(4), Term::int(2)]);
        process.x_regs[0] = source;
        process.x_regs[1] = destination.clone();
        let segments = [
            BsConstructSegment::Append {
                seg: 7,
                value: Operand::Register(Register::X(0)),
                unit: 8,
                private: true,
            },
            BsConstructSegment::String {
                seg: 11,
                bytes: vec![0xff],
            },
        ];

        let error = create_bin_with_writable_limit_for_test(
            &mut process,
            &module(),
            Label::NO_FAIL,
            Register::X(1),
            &segments,
            OtpUtfSizingContext::otp_defaults(),
            8,
        )
        .expect_err("source plus tail exceeds the test construction limit");

        assert_eq!(process.x_regs[0], source_value);
        assert_eq!(binary_root_id(&process.x_regs[0]), source_id);
        assert_eq!(process.x_regs[1], destination);
        let InterpError::Exception(exception) = error else {
            panic!("append limit must raise a BEAM exception");
        };
        assert!(
            matches!(exception.value.view(), ReprView::Atom(atom) if atom.atom().as_str() == "system_limit")
        );
        assert_eq!(
            exception.top_frame_error_info.as_deref(),
            Some(&bs_fail_error_info(7, "binary", "size", source_value))
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn late_put_failure_keeps_phase_one_capacity_and_destination_unchanged() {
        let mut process = process();
        let source = Term::writable_binary(600)
            .append_writable_bitstring(&[0x5a; 300], 300 * 8, WritableAppendMode::Private)
            .unwrap()
            .term;
        let cohort_id = binary_root_id(&source);
        let destination = Term::tuple(vec![Term::int(4), Term::int(2)]);
        process.x_regs[0] = source;
        process.x_regs[1] = Term::atom("not_integer".parse().unwrap());
        process.x_regs[2] = destination.clone();
        process.x_regs[3] = Term::int(8);
        let segments = [
            BsConstructSegment::Append {
                seg: 1,
                value: Operand::Register(Register::X(0)),
                unit: 8,
                private: false,
            },
            BsConstructSegment::String {
                seg: 2,
                bytes: vec![0; 625],
            },
            BsConstructSegment::Integer {
                seg: 3,
                flags: BsFieldFlags::default(),
                size: Operand::Register(Register::X(3)),
                unit: 1,
                value: Operand::Register(Register::X(1)),
            },
        ];

        let error = create_bin(
            &mut process,
            &module(),
            Label::NO_FAIL,
            Register::X(2),
            &segments,
            OtpUtfSizingContext::otp_defaults(),
        )
        .expect_err("the later integer put rejects its atom");

        assert_eq!(process.x_regs[2], destination);
        assert_eq!(process.x_regs[0].as_binary().unwrap().len(), 300);
        assert_eq!(process.x_regs[0].binary_referenced_byte_size(), Some(1_852));
        assert_eq!(binary_root_id(&process.x_regs[0]), cohort_id);
        let InterpError::Exception(exception) = error else {
            panic!("a NO_FAIL put rejection raises a BEAM exception");
        };
        assert_eq!(
            exception.top_frame_error_info.as_deref(),
            Some(&bs_fail_error_info(
                3,
                "integer",
                "type",
                process.x_regs[1].clone(),
            ))
        );

        let replacement = process.x_regs[0]
            .clone()
            .append_writable_bitstring(&[0xa5], 8, WritableAppendMode::Private)
            .expect("the failed phase-one writer was retired");
        assert_eq!(replacement.copied_bits, 300 * 8);
        assert_ne!(binary_root_id(&replacement.term), cohort_id);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn late_put_failure_charges_phase_one_copy_before_exception() {
        let mut process = process();
        process.x_regs[0] = Term::writable_binary(4_096)
            .append_writable_bitstring(&[0x5a; 2_048], 2_048 * 8, WritableAppendMode::Private)
            .unwrap()
            .term;
        process.x_regs[1] = Term::atom("not_integer".parse().unwrap());
        let destination = Term::tuple(vec![Term::int(7)]);
        process.x_regs[2] = destination.clone();
        process.x_regs[3] = Term::int(8);
        let initial_fcalls = process.fcalls;
        let segments = [
            BsConstructSegment::Append {
                seg: 1,
                value: Operand::Register(Register::X(0)),
                unit: 8,
                private: false,
            },
            BsConstructSegment::String {
                seg: 2,
                bytes: vec![0; 3_000],
            },
            BsConstructSegment::Integer {
                seg: 3,
                flags: BsFieldFlags::default(),
                size: Operand::Register(Register::X(3)),
                unit: 1,
                value: Operand::Register(Register::X(1)),
            },
        ];

        let _ = create_bin(
            &mut process,
            &module(),
            Label::NO_FAIL,
            Register::X(2),
            &segments,
            OtpUtfSizingContext::otp_defaults(),
        )
        .expect_err("the later integer put rejects its atom");

        assert_eq!(process.fcalls, initial_fcalls - 2);
        assert_eq!(process.x_regs[2], destination);
        assert_eq!(
            process.x_regs[0].binary_referenced_byte_size(),
            Some(10_098)
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn zero_append_still_runs_every_later_zero_width_validator() {
        for private in [false, true] {
            for invalid_kind in 0..3 {
                let mut process = process();
                let source = Term::writable_binary(256);
                let cohort_id = binary_root_id(&source);
                process.x_regs[0] = source;
                process.x_regs[1] = if invalid_kind == 2 {
                    Term::float(1.0)
                } else {
                    Term::atom("invalid_zero_value".parse().unwrap())
                };
                process.x_regs[3] = Term::int(0);
                let invalid = match invalid_kind {
                    0 => BsConstructSegment::Integer {
                        seg: 3,
                        flags: BsFieldFlags::default(),
                        size: Operand::Register(Register::X(3)),
                        unit: 1,
                        value: Operand::Register(Register::X(1)),
                    },
                    1 => BsConstructSegment::Binary {
                        seg: 4,
                        size: Some(Operand::Register(Register::X(3))),
                        unit: 1,
                        value: Operand::Register(Register::X(1)),
                    },
                    2 => BsConstructSegment::Float {
                        seg: 5,
                        flags: BsFieldFlags::default(),
                        size: Operand::Register(Register::X(3)),
                        unit: 1,
                        value: Operand::Register(Register::X(1)),
                    },
                    _ => unreachable!(),
                };
                let segments = vec![
                    BsConstructSegment::Append {
                        seg: 1,
                        value: Operand::Register(Register::X(0)),
                        unit: 8,
                        private,
                    },
                    BsConstructSegment::String {
                        seg: 2,
                        bytes: Vec::new(),
                    },
                    invalid,
                ];

                create_bin(
                    &mut process,
                    &module(),
                    Label::NO_FAIL,
                    Register::X(0),
                    &segments,
                    OtpUtfSizingContext::otp_defaults(),
                )
                .expect_err("zero-width puts still validate their values");

                assert_eq!(process.x_regs[0].as_binary(), Some(&[][..]));
                assert_eq!(
                    process.x_regs[0].binary_referenced_byte_size(),
                    Some(if private { 0 } else { 256 })
                );
                let replacement = process.x_regs[0]
                    .clone()
                    .append_writable_bitstring(&[0x80], 1, WritableAppendMode::Private)
                    .expect("the surviving source remains a valid bitstring");
                if private {
                    assert_ne!(binary_root_id(&replacement.term), cohort_id);
                } else {
                    assert_eq!(binary_root_id(&replacement.term), cohort_id);
                }
            }
        }
    }
}
