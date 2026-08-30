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
    ReprOwned, ReprView, Term, ValueFail, WritableAppendMode, WritableAppendRejection,
};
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

use crate::{
    InterpError, ProcessImpl, SchedulingPolicy, eval_operand, register_slot_mut, resolve_label,
    store_register,
};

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
pub(crate) fn create_bin<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    dst: Register,
    segments: &[BsConstructSegment],
) -> Result<(), InterpError> {
    #[cfg(feature = "test-observability")]
    {
        create_bin_inner(process, module, fail, dst, segments, None)
    }
    #[cfg(not(feature = "test-observability"))]
    {
        create_bin_inner(process, module, fail, dst, segments)
    }
}

#[cfg(all(test, feature = "test-observability"))]
fn create_bin_with_writable_limit_for_test<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    dst: Register,
    segments: &[BsConstructSegment],
    writable_limit: u64,
) -> Result<(), InterpError> {
    create_bin_inner(process, module, fail, dst, segments, Some(writable_limit))
}

fn create_bin_inner<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    dst: Register,
    segments: &[BsConstructSegment],
    #[cfg(feature = "test-observability")] writable_limit: Option<u64>,
) -> Result<(), InterpError> {
    let mut builder = BinaryBuilder::new();
    let mut copied_bits: u64 = 0;

    // The accumulator is always OTP's FIRST segment. Lifting it out of the loop
    // keeps the remaining segments in a fresh builder, so the finished
    // construction can be appended to the accumulator's own allocation instead
    // of the accumulator being copied into a new buffer. That is what makes
    // `<<Acc/binary, Chunk>>` in a loop linear rather than quadratic.
    let (mut accumulator, moved_from, append_private, append_segment, rest) = match segments.first()
    {
        Some(
            first @ BsConstructSegment::Append {
                value,
                unit,
                private,
                ..
            },
        ) => match take_append_accumulator(
            process,
            module,
            dst,
            &segments[1..],
            value,
            *private,
            *unit,
        )? {
            Ok((term, moved_from)) => (
                Some(term),
                moved_from,
                *private,
                first.seg() as usize,
                &segments[1..],
            ),
            Err(build_err) => {
                return finish_build_error(process, module, fail, first.seg() as usize, build_err);
            }
        },
        _ => (None, None, false, 0, segments),
    };

    for seg in rest {
        // `Ok(Ok(bits))` => segment appended, having copied `bits` bits out of
        // a bitstring source; `Ok(Err(e))` => a BEAM-level build failure
        // (badarg/system_limit/unaligned); `Err` => a true interpreter
        // error (e.g. a register out of bounds). The `Segment` field of OTP's
        // `format_bs_fail` `cause` tuple is the compiler-baked source-level
        // segment number (`seg.seg()`), NOT a position computed from the
        // post-merge segment list -- adjacent literals merge, so a positional
        // count would under-report (`<<"a", 1, X::binary>>` reports segment 3
        // for a bad `X`, but the merged list has only 2 segments).
        match apply_segment(process, module, &mut builder, seg)? {
            Ok(bits) => copied_bits = copied_bits.saturating_add(bits),
            Err(build_err) => {
                // This instruction is not going to write its destination, so
                // put the accumulator back where it was read from.
                if let (Some(reg), Some(source)) = (moved_from, accumulator.take()) {
                    store_register(reg, source, process)?;
                }
                return finish_build_error(process, module, fail, seg.seg() as usize, build_err);
            }
        }
    }

    // `finish` is infallible now: a sub-byte result becomes a Repr::BitBinary,
    // a byte-aligned result demotes to Repr::Binary (chunk 3).
    let term = match accumulator {
        None => builder.finish(),
        Some(accumulator) => {
            let (tail, tail_bits) = builder.finish_bits();
            let append_mode = if append_private {
                WritableAppendMode::Private
            } else {
                WritableAppendMode::Checked
            };
            #[cfg(feature = "test-observability")]
            let append_result = match writable_limit {
                Some(limit) => accumulator.append_writable_bitstring_with_limit_for_test(
                    &tail,
                    tail_bits,
                    append_mode,
                    limit,
                ),
                None => accumulator.append_writable_bitstring(&tail, tail_bits, append_mode),
            };
            #[cfg(not(feature = "test-observability"))]
            let append_result =
                accumulator.append_writable_bitstring(&tail, tail_bits, append_mode);
            let appended = match append_result {
                Ok(appended) => appended,
                Err(failure) => {
                    let rejection_kind = failure.rejection;
                    let source = failure.source;
                    let cause = if let Some(reg) = moved_from {
                        let cause = source.clone();
                        store_register(reg, source, process)?;
                        cause
                    } else {
                        source
                    };
                    let rejection = match rejection_kind {
                        WritableAppendRejection::SystemLimit => SegmentFail::SystemLimit {
                            type_atom: "binary",
                            value: cause,
                        },
                        WritableAppendRejection::NotBitstring => unreachable!(
                            "the append segment classified its source before construction"
                        ),
                    };
                    return finish_build_error(process, module, fail, append_segment, rejection);
                }
            };
            // OTP charges only for the accumulated payload it had to move to a
            // larger allocation (`BUMP_REDS(p, position / ERL_BITS_PER_REDUCTION)`
            // guarded by the realloc in `erts_bs_private_append_checked`), not
            // for every append. Charging the accumulator's length each time
            // would make a linear build report quadratic reduction cost.
            copied_bits = copied_bits.saturating_add(appended.copied_bits);
            appended.term
        }
    };
    store_register(dst, term, process)?;
    charge_copy_reductions(process, copied_bits);
    process.ip += 1;
    Ok(())
}

/// How many bits of bitstring payload one reduction buys.
///
/// OTP's `ERL_BITS_PER_REDUCTION` (`erts/emulator/beam/erl_bits.h`): 8 KiB of
/// bits, i.e. 1 KiB of data per reduction. Every OTP path that copies
/// bitstring payload during construction charges at exactly this rate --
/// `erts_bs_put_binary`, `erts_bs_put_binary_all`, and the copying branches of
/// `erts_bs_append_checked` / `erts_bs_private_append_checked` all end in
/// `BUMP_REDS(p, bits / ERL_BITS_PER_REDUCTION)`.
const BITS_PER_REDUCTION: u64 = 8 * 1024;

/// The accumulator allocation `bs_init_writable` takes when its size operand is
/// not a usable hint. OTP's `erts_bs_init_writable` starts from `Uint bin_size
/// = 1024` and only overrides it for a non-negative small.
const DEFAULT_WRITABLE_BYTES: usize = 1024;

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
fn charge_copy_reductions<P: SchedulingPolicy>(process: &mut ProcessImpl<P>, copied_bits: u64) {
    let reds = copied_bits / BITS_PER_REDUCTION;
    if reds > 0 {
        process.charge_reductions(u32::try_from(reds).unwrap_or(u32::MAX));
    }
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
pub(crate) fn init_writable<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
) -> Result<(), InterpError> {
    // Read the capacity hint from X(0) before overwriting it. OTP takes a
    // non-negative small as the allocation size and falls back to 1024 for
    // anything else (`erts_bs_init_writable`).
    let hint: usize = process
        .x_regs
        .first()
        .and_then(|t| i64::try_from(t.clone()).ok())
        .filter(|n| *n >= 0)
        .map_or(DEFAULT_WRITABLE_BYTES, |n| n as usize);
    store_register(Register::X(0), Term::writable_binary(hint), process)?;
    process.ip += 1;
    Ok(())
}

/// Move the current value out of `reg`, leaving an immediate nil sentinel.
///
/// Used by the `private_append` fast path: the OTP compiler has proven that
/// `reg` holds the only live reference to the binary and that the source dies
/// at this instruction, so it is safe to destructively consume the value.
///
/// On success, `create_bin` overwrites the destination before another
/// instruction runs. A later segment or cumulative-size failure restores this
/// exact value before branching or raising, so a failed instruction cannot
/// leave the moved register holding the temporary nil sentinel. OTP emits
/// `private_append` only when alias/liveness analysis proves that the source
/// dies here and does not appear in a later segment (`beam_ssa_alias.erl`,
/// `first_fragment_dies`); the restoration is still required by the
/// instruction's no-destination-write failure law.
fn take_register<P: SchedulingPolicy>(
    reg: Register,
    process: &mut ProcessImpl<P>,
) -> Result<Term, InterpError> {
    let placeholder = Term::nil();
    match reg {
        Register::X(idx) => {
            let idx = idx as usize;
            if idx >= process.x_regs.len() {
                return Err(InterpError::RegisterOutOfBounds { reg });
            }
            Ok(std::mem::replace(&mut process.x_regs[idx], placeholder))
        }
        Register::Y(idx) => {
            let idx = idx as usize;
            let y_top = process.y_top;
            if idx >= y_top {
                return Err(InterpError::RegisterOutOfBounds { reg });
            }
            Ok(std::mem::replace(
                &mut process.y_stack[y_top - 1 - idx],
                placeholder,
            ))
        }
    }
}

/// Resolve the accumulator an `append` / `private_append` segment builds on.
///
/// The value is MOVED out of its register whenever moving it cannot be
/// observed, because an accumulator that is still reachable from somewhere else
/// cannot have bits written into the room after its end -- that room may be
/// inside an allocation another value is reading. A register qualifies when
/// nothing later in this same construction reads it, since
/// `<<Acc/binary, Acc:N/binary>>` names one register twice, AND either
///
/// * the segment is `private_append`, where OTP's alias and liveness analysis
///   has already proven the source dies at this instruction
///   (`beam_ssa_alias.erl`, `first_fragment_dies`); or
/// * the source register IS the destination register, the shape every
///   accumulator loop compiles to. The instruction overwrites that register on
///   the way out, so nothing can read the moved-from value.
///
/// Any other operand is read by value, which leaves the accumulator reachable
/// and sends the append down OTP's copying branch. Moving from a register never
/// disturbs other holders of the same value: each holds its own reference, and
/// a still-shared accumulator is exactly what makes the append copy.
///
/// A rejected source goes back where it came from, as does an accumulator whose
/// construction then fails on a later segment: an instruction that does not
/// write its destination must not have consumed its source either.
fn take_append_accumulator<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    dst: Register,
    rest: &[BsConstructSegment],
    value: &Operand,
    private: bool,
    unit: u32,
) -> Result<Result<(Term, Option<Register>), SegmentFail>, InterpError> {
    let moved_from = match value {
        Operand::Register(reg)
            if (private || *reg == dst) && !rest.iter().any(|seg| segment_reads(seg, *reg)) =>
        {
            Some(*reg)
        }
        _ => None,
    };
    let source = match moved_from {
        Some(reg) => take_register(reg, process)?,
        None => eval_operand(value, process, module)?,
    };

    // Classify before consuming, so the EEP-54 cause carries the accumulator
    // OTP would have named. A `unit`-violating bitstring source is OTP's
    // `unit`; any other non-bitstring source is `type`.
    let fail = match source.view() {
        ReprView::Binary(bytes) if bitstring_fits_unit((bytes.len() as u64) * 8, unit) => {
            return Ok(Ok((source, moved_from)));
        }
        ReprView::BitBinary(bb) if bitstring_fits_unit(bb.bit_len(), unit) => {
            return Ok(Ok((source, moved_from)));
        }
        ReprView::Binary(_) | ReprView::BitBinary(_) => ValueFail::Unit,
        _ => ValueFail::Type,
    };
    if let Some(reg) = moved_from {
        store_register(reg, source.clone(), process)?;
    }
    Ok(Err(SegmentFail::from_value_fail(fail, "binary", source)))
}

/// Whether `seg` reads `reg` for either its value or its size.
///
/// `<<Acc/binary, Acc:N/binary>>` names the same register twice in one
/// construction, so an accumulator that looks dead from the destination
/// register alone can still be needed by a later segment.
fn segment_reads(seg: &BsConstructSegment, reg: Register) -> bool {
    let reads = |operand: &Operand| matches!(operand, Operand::Register(r) if *r == reg);
    match seg {
        BsConstructSegment::Integer { size, value, .. }
        | BsConstructSegment::Float { size, value, .. } => reads(size) || reads(value),
        BsConstructSegment::Binary { size, value, .. } => {
            size.as_ref().is_some_and(&reads) || reads(value)
        }
        BsConstructSegment::Utf8 { value, .. }
        | BsConstructSegment::Utf16 { value, .. }
        | BsConstructSegment::Utf32 { value, .. }
        | BsConstructSegment::Append { value, .. } => reads(value),
        BsConstructSegment::String { .. } => false,
    }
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
            let value = eval_operand(value, process, module)?;
            let bits = size.bits;
            builder
                .push_float(&value, bits, build_flags(*flags))
                .map(|()| 0)
                .map_err(|e| match e {
                    // `invalid` is the one cause whose value is neither the
                    // segment value nor the size operand: OTP returns
                    // `make_small(num_bits)`, so `<<42.0:(id(1))/float>>`
                    // reports `{1,float,invalid,1}` -- the resolved WIDTH, which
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

#[cfg(all(test, feature = "test-observability"))]
mod observability_tests {
    use std::sync::Arc;

    use dreamvm_ir::{
        BsConstructSegment, BsFieldFlags, BsMatchCommand, DreamModule, Label, Operand, Register,
    };
    use dreamvm_term::{Arena, AtomIndex, BinaryMatchContext, ReprView, Term};

    use super::{
        BsMatchObservability, BsMatchObservabilityEvent, bs_fail_error_info,
        bs_match_observability_snapshot, create_bin, create_bin_with_writable_limit_for_test,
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
}
