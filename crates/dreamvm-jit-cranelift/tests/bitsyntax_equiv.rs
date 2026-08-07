//! Interpreter-vs-JIT differential for the JIT'd bit-syntax match
//! (`bs_start_match3` + `bs_match`).
//!
//! The `jit_bitmatch` fixture is a set of self-recursive bit-syntax field walks
//! -- the shape the JIT admits: a match context threaded linearly through
//! `bs_start_match3 x -> x` (resume in place), `bs_match x` (extract one field),
//! and a self tail call carrying the context. The oracle is JIT-output ==
//! interpreter-output (per `equivalence.rs`: the interpreter already carries the
//! C-BEAM differential, so a JIT that matches the interpreter transitively
//! matches C BEAM). A real `.beam` fixture (not constructed IR) drives real
//! bytecode through both paths.
//!
//! Coverage:
//! - `sum32/2`  -- aligned 32-bit integer fields (the binary_parse hot shape),
//!   plus the fail branch for whole-byte tails.
//! - `sum32_bits/2` -- an aligned field followed by a partial-bit tail carried
//!   through a self-tail backedge to the final match failure.
//! - `sum_bits/2` -- unaligned sub-byte integer fields (3 + 5 bits), a
//!   multi-extract `bs_match` command list.
//! - `rollback_commands/3` -- integer commands succeed before a later literal
//!   mismatch; native failure restores the cursor and commits none of the
//!   deferred destination writes.
//! - an internally shared context passed to `sum32/2`: interpreter and JIT
//!   both take clone-and-commit once while leaving the retained alias at its
//!   original cursor.
//! - a bignum accumulator passed to `sum32/2`: one native field match commits
//!   before the arithmetic specialization deoptimizes with entry args restored.
//! - `tail_lens/2` -- a register-sized sub-binary extract (`Chunk:Len/binary`)
//!   compiles to a standalone `bs_get_binary2`, which the JIT NOW admits (the
//!   bs-decode-inline increment): the function is JIT-compiled and byte-identical
//!   to the interpreter over both the extract path and the length-shortfall fail
//!   branch (`Len` exceeds the remaining bytes -> base clause).
//! - a large-binary `sum32` run under a real preemptible `Dispatcher` on a tiny
//!   slot budget: the native loop yields across many slots and a slot-boundary
//!   GC runs mid-walk; the result must still be byte-identical to the interp.
#![cfg(feature = "unsafe-jit")]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, BsMatchCommand, DreamModule, Instruction, Operand, Register, lower};
use dreamvm_jit_cranelift::{JitCache, JitCompiler, execute_jit, run_or_interpret};
use dreamvm_loader::parse_beam;
#[cfg(all(feature = "unsafe-arena", feature = "test-observability"))]
use dreamvm_term::BinaryMatchContext;
use dreamvm_term::{AtomIndex, Pid, Term};

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("intern must succeed")
    }
}

fn load(atoms: &AtomTable, bif: &BifTable) -> DreamModule {
    let repr =
        parse_beam(dreamvm_test_fixtures::fixture_bytes("jit_bitmatch")).expect("parse_beam");
    lower(&repr, &TableLowerer(atoms), bif).expect("lower")
}

/// Run `func(args)` through both `call_function` (interpreter) and
/// `run_or_interpret` (JIT under `unsafe-jit`), assert the results match, and --
/// when `expect_compiled` -- assert the JIT actually compiled the function
/// (so the differential is JIT-vs-interp, not interp-vs-interp). Returns the
/// (identical) result.
fn assert_equiv(
    module: &DreamModule,
    func: &AtomIndex,
    args: &[Term],
    bif: &BifTable,
    expect_compiled: bool,
) -> Term {
    let arity = args.len() as u32;
    let interp = dreamvm_interp::call_function(module, func.clone(), args, bif)
        .expect("interpreter must produce a result");

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("create JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        module,
        func.clone(),
        arity,
        args,
        bif,
    )
    .expect("run_or_interpret must produce a result");

    assert_eq!(
        jit, interp,
        "JIT result must equal interpreter result for {func:?}({args:?})"
    );

    if expect_compiled {
        assert!(
            cache.get_compiled(module, func, arity).is_some()
                && !cache.is_interpreter_only(module, func, arity),
            "{func:?}/{arity} must be JIT-compiled (not interpreter-only): the \
             differential is only meaningful when the JIT side compiled"
        );
    } else {
        assert!(
            cache.is_interpreter_only(module, func, arity),
            "{func:?}/{arity} must be rejected (interpreter-only): it carries an \
             opcode the JIT does not admit, so it must deopt cleanly"
        );
    }
    jit
}

/// Drive `func(args)` through a real preemptible `Dispatcher` slot loop on a
/// per-slot reduction budget of `slot_budget`, resetting the budget and
/// re-dispatching on every yield. Returns the final result and the yield count.
fn drive_preemptible(
    module: &DreamModule,
    func: &AtomIndex,
    args: &[Term],
    bif: &BifTable,
    slot_budget: i32,
) -> (Term, usize) {
    let node = "nonode@nohost"
        .parse::<erly_symbols::Atom>()
        .expect("node atom");
    let pid = Pid::external(erly_symbols::Pid::new(node, 0, 0, 0));
    let mut process = dreamvm_interp::Process::new(pid);
    process.set_args(args);
    process.ip = module
        .resolve_function(func, args.len() as u32)
        .expect("resolve entry");

    let mut yields = 0usize;
    loop {
        process.fcalls = slot_budget;
        let step = dreamvm_interp::Dispatcher::new(&mut process, module, bif, None)
            .with_preemptible(true)
            .run();
        match step {
            Ok(t) => return (t, yields),
            Err(dreamvm_interp::InterpError::Yielded { .. }) => {
                yields += 1;
                assert!(yields < 5_000_000, "runaway yields -- no progress");
            }
            Err(e) => panic!("unexpected error driving preemptible slot: {e:?}"),
        }
    }
}

/// One big-endian 32-bit field per 4 bytes, seeded deterministically.
fn seed_bytes(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i % 256) as u8).collect()
}

#[cfg(all(feature = "unsafe-arena", feature = "test-observability"))]
#[test]
fn shared_match_context_falls_back_without_mutating_its_alias() {
    let atoms = AtomTable::default();
    let bif = Arc::new(BifTable::new());
    let module = load(&atoms, &bif);
    let sum32 = atoms.intern("sum32").expect("sum32");
    let context = Term::match_context(BinaryMatchContext::from_bytes(Arc::from([
        0, 0, 0, 5, 0, 0, 0, 7,
    ])));
    let alias = context.clone();
    let node = "nonode@nohost"
        .parse::<erly_symbols::Atom>()
        .expect("node atom");
    let pid = Pid::external(erly_symbols::Pid::new(node, 0, 0, 0));
    let mut process = dreamvm_interp::Process::new(pid);
    process.x_regs[0] = context;
    process.x_regs[1] = Term::int(0);
    process.ip = module.resolve_function(&sum32, 2).expect("resolve sum32/2");

    dreamvm_interp::reset_bs_match_observability();
    let interpreted = dreamvm_interp::Dispatcher::new(&mut process, &module, &bif, None)
        .run()
        .expect("interpreter must consume the in-process shared context");
    let interp_events = dreamvm_interp::bs_match_observability_snapshot();
    assert_eq!(interpreted, Term::int(12));
    let expected_events = dreamvm_interp::BsMatchObservability {
        match_attempts: 3,
        helper_core_entries: 3,
        unique_projections: 2,
        shared_fallbacks: 1,
        cursor_commits: 2,
        mismatch_rollbacks: 1,
    };
    assert_eq!(interp_events, expected_events);
    assert_eq!(alias.as_match_context().unwrap().bit_pos(), 0);

    let args = [alias.clone(), Term::int(0)];
    let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("create JitCompiler");
    let compiled = compiler
        .compile_function(&module, sum32.clone(), 2)
        .expect("sum32/2 must compile");
    let mut x_regs = vec![Term::nil(); 1024];
    x_regs[0] = args[0].clone();
    x_regs[1] = args[1].clone();
    let mut fcalls = 4_000;
    dreamvm_interp::reset_bs_match_observability();
    let outcome = execute_jit(
        compiled.code_ptr,
        sum32,
        2,
        &module,
        None,
        &mut x_regs,
        &bif,
        &mut fcalls,
        true,
        false,
        None,
        None,
    );
    let native_events = dreamvm_interp::bs_match_observability_snapshot();
    let native = match outcome {
        dreamvm_interp::LeafJitOutcome::Ran(result) => {
            result.expect("native sum32/2 must consume the shared context")
        }
        _ => panic!("shared sum32/2 must complete in native code"),
    };

    assert_eq!(native, interpreted);
    assert_eq!(native_events, expected_events);
    assert_eq!(alias.as_match_context().unwrap().bit_pos(), 0);
    assert_eq!(args[0].as_match_context().unwrap().bit_pos(), 0);
}

#[test]
fn bitmatch_bignum_guard_miss_deopts_with_entry_arguments_restored() {
    let atoms = AtomTable::default();
    let bif = Arc::new(BifTable::new());
    let module = load(&atoms, &bif);
    let sum32 = atoms.intern("sum32").expect("sum32");
    let subject = Term::binary(vec![0, 0, 0, 5]);
    let accumulator = Term::int(1_i64 << 60);
    let args = [subject.clone(), accumulator.clone()];
    let interpreted = dreamvm_interp::call_function(&module, sum32.clone(), &args, &bif)
        .expect("interpreter must accept the bignum accumulator");
    assert_eq!(interpreted, Term::int(5));

    let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("create JitCompiler");
    let compiled = compiler
        .compile_function(&module, sum32.clone(), 2)
        .expect("sum32/2 must compile before its runtime type miss");
    let mut x_regs = vec![Term::nil(); 1024];
    x_regs[0] = subject.clone();
    x_regs[1] = accumulator.clone();
    let mut fcalls = 4_000;
    #[cfg(feature = "test-observability")]
    dreamvm_interp::reset_bs_match_observability();
    let outcome = execute_jit(
        compiled.code_ptr,
        sum32.clone(),
        2,
        &module,
        None,
        &mut x_regs,
        &bif,
        &mut fcalls,
        true,
        false,
        None,
        None,
    );
    #[cfg(feature = "test-observability")]
    let native_events = dreamvm_interp::bs_match_observability_snapshot();

    assert!(
        matches!(outcome, dreamvm_interp::LeafJitOutcome::NotCompiled),
        "the bignum add guard must explicitly deopt to the live interpreter"
    );
    assert_eq!(x_regs[0], subject, "deopt restores the binary entry arg");
    assert_eq!(
        x_regs[1], accumulator,
        "deopt restores the bignum entry arg"
    );
    #[cfg(feature = "test-observability")]
    assert_eq!(
        native_events,
        dreamvm_interp::BsMatchObservability {
            match_attempts: 1,
            helper_core_entries: 1,
            unique_projections: 1,
            shared_fallbacks: 0,
            cursor_commits: 1,
            mismatch_rollbacks: 0,
        },
        "the field match must complete natively before the add guard deopts"
    );
    let replayed = dreamvm_interp::call_function(&module, sum32, &x_regs[..2], &bif)
        .expect("restored arguments must replay in the interpreter");
    assert_eq!(replayed, interpreted);
}

#[test]
fn jit_bitsyntax_matches_interpreter() {
    let atoms = AtomTable::default();
    let bif = Arc::new(BifTable::new());
    let module = load(&atoms, &bif);

    let sum32 = atoms.intern("sum32").expect("sum32");
    let sum32_bits = atoms.intern("sum32_bits").expect("sum32_bits");
    let sum_bits = atoms.intern("sum_bits").expect("sum_bits");
    let tail_lens = atoms.intern("tail_lens").expect("tail_lens");
    let rollback_commands = atoms
        .intern("rollback_commands")
        .expect("rollback_commands");

    // --- sum32: aligned 32-bit walk (the hot shape) ---
    // Empty subject: the bs_match on <<>> fails immediately -> base clause
    // returns the accumulator unchanged.
    assert_eq!(
        assert_equiv(
            &module,
            &sum32,
            &[Term::binary(vec![]), Term::int(7)],
            &bif,
            true
        ),
        Term::int(7)
    );
    // Aligned subject (multiple of 4 bytes): every field extracts, the walk
    // runs to the empty-tail fail branch.
    assert_equiv(
        &module,
        &sum32,
        &[Term::binary(seed_bytes(40)), Term::int(0)],
        &bif,
        true,
    );
    // Non-multiple-of-4 subject: the last bs_match fails mid-walk (fewer than 32
    // bits remain) -> base clause. Exercises the fail branch after real work.
    assert_equiv(
        &module,
        &sum32,
        &[Term::binary(seed_bytes(42)), Term::int(0)],
        &bif,
        true,
    );
    // --- sum32_bits: one aligned field followed by a partial-bit tail ---
    // The 34-bit subject carries a two-bit BitBinary through the self-tail
    // backedge. The next native bs_match must fail without rounding the tail
    // up to a byte. The fixture's partial_tail_case/0 wrapper pins the same
    // call to OTP 29.0.5 in the committed interpreter oracle.
    assert_eq!(
        assert_equiv(
            &module,
            &sum32_bits,
            &[
                Term::bitstring(Arc::from([0, 0, 0, 5, 0b1000_0000].as_slice()), 0, 34),
                Term::int(0),
            ],
            &bif,
            true,
        ),
        Term::int(5)
    );

    // --- sum_bits: unaligned 3+5-bit fields, a multi-extract command list ---
    assert_equiv(
        &module,
        &sum_bits,
        &[Term::binary(seed_bytes(16)), Term::int(0)],
        &bif,
        true,
    );
    assert_equiv(
        &module,
        &sum_bits,
        &[Term::binary(vec![]), Term::int(3)],
        &bif,
        true,
    );

    // --- rollback_commands: extractions succeed, later literal fails ---
    // Pin the register allocation emitted by the real OTP compiler. The
    // failure-only assertion below is meaningful only while x3 and x4 are the
    // pending integer destinations and a later command can reject the match.
    let rollback_start = module
        .resolve_function(&rollback_commands, 3)
        .expect("resolve rollback_commands/3");
    let rollback_end = module
        .functions
        .iter()
        .filter_map(|function| module.label_offsets.get(&function.entry).copied())
        .filter(|start| *start > rollback_start)
        .min()
        .unwrap_or(module.instructions.len());
    let rollback_match = module.instructions[rollback_start..rollback_end]
        .iter()
        .find_map(|instruction| match instruction {
            Instruction::BsMatch {
                ctx: Operand::Register(Register::X(2)),
                commands,
                ..
            } => Some(commands.as_slice()),
            _ => None,
        })
        .expect("rollback_commands/3 must match through the retained x2 context");
    assert!(
        matches!(
            rollback_match,
            [
                BsMatchCommand::EnsureAtLeast { size: 19, unit: 1 },
                BsMatchCommand::Integer {
                    size: 8,
                    unit: 1,
                    dst: Register::X(3),
                    ..
                },
                BsMatchCommand::Integer {
                    size: 8,
                    unit: 1,
                    dst: Register::X(4),
                    ..
                },
                BsMatchCommand::Eq { bits: 3, value: 7 }
            ]
        ),
        "the OTP fixture must extract into x3 and x4 before a later command fails: \
         {rollback_match:?}"
    );

    let failed = atoms.intern("failed").expect("failed");
    let failure_subject = Term::binary(vec![1, 2, 0]);
    let failure_args = [failure_subject.clone(), Term::int(99), failure_subject];
    let expected_failure = Term::tuple(vec![Term::atom_indexed(failed), Term::int(99)]);
    assert_eq!(
        assert_equiv(&module, &rollback_commands, &failure_args, &bif, true,),
        expected_failure
    );

    // Execute the compiled entry over a visible register slab. x3 and x4 start
    // with sentinels distinct from the extracted bytes. The retained x2 match
    // context exposes its cursor directly after native return, while both
    // destinations prove that successful integer commands remained deferred
    // when the literal command failed.
    let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("create JitCompiler");
    let compiled = compiler
        .compile_function(&module, rollback_commands.clone(), 3)
        .expect("rollback_commands/3 must compile");
    let first_destination_sentinel = Term::int(0x5a5a);
    let second_destination_sentinel = Term::int(0x6b6b);
    let mut x_regs = vec![Term::nil(); 1024];
    x_regs[0] = failure_args[0].clone();
    x_regs[1] = failure_args[1].clone();
    x_regs[2] = failure_args[2].clone();
    x_regs[3] = first_destination_sentinel.clone();
    x_regs[4] = second_destination_sentinel.clone();
    let mut fcalls = 4_000;
    let native = execute_jit(
        compiled.code_ptr,
        rollback_commands.clone(),
        3,
        &module,
        None,
        &mut x_regs,
        &bif,
        &mut fcalls,
        false,
        false,
        None,
        None,
    );
    let native_value = match native {
        dreamvm_interp::LeafJitOutcome::Ran(result) => {
            result.expect("native rollback_commands/3 result")
        }
        _ => panic!("rollback_commands/3 must complete in native code"),
    };
    assert_eq!(native_value, expected_failure);
    let retained_context = x_regs[2]
        .as_match_context()
        .expect("failed native bs_match must retain the x2 match context");
    assert_eq!(
        retained_context.bit_pos(),
        0,
        "a failed bs_match must restore the original context cursor"
    );
    assert_eq!(
        retained_context.bits_remaining(),
        24,
        "the restored context must expose the complete three-byte subject"
    );
    assert_eq!(
        x_regs[3], first_destination_sentinel,
        "a failed bs_match must not commit the first integer extraction"
    );
    assert_eq!(
        x_regs[4], second_destination_sentinel,
        "a failed bs_match must not commit the second integer extraction"
    );

    // --- tail_lens: register-sized sub-binary -> standalone bs_get_binary2,
    // NOW admitted; JIT-compiled and byte-identical to the interpreter. ---
    // <<2, 10, 20, 1, 30>>: chunks of length 2 then 1, sum of sizes = 3.
    assert_eq!(
        assert_equiv(
            &module,
            &tail_lens,
            &[Term::binary(vec![2, 10, 20, 1, 30]), Term::int(0)],
            &bif,
            true,
        ),
        Term::int(3)
    );
    // Empty subject: the leading bs_match on <<>> fails -> base clause (Acc=9).
    assert_eq!(
        assert_equiv(
            &module,
            &tail_lens,
            &[Term::binary(vec![]), Term::int(9)],
            &bif,
            true
        ),
        Term::int(9)
    );
    // Length-shortfall: <<5, 1, 2>> asks for a 5-byte chunk with only 2 bytes
    // left, so bs_get_binary2 fails -> base clause. Exercises the fail branch
    // after Len is extracted (the ret==1 arm).
    assert_eq!(
        assert_equiv(
            &module,
            &tail_lens,
            &[Term::binary(vec![5, 1, 2]), Term::int(0)],
            &bif,
            true,
        ),
        Term::int(0)
    );

    // --- GC-survival: a large aligned walk under a real preemptible Dispatcher
    // on a tiny slot budget. The native loop yields across many slots and a
    // slot-boundary GC runs mid-walk; the result must stay byte-identical. ---
    let big = Term::binary(seed_bytes(16_000)); // 4000 fields
    let big_args = [big, Term::int(0)];
    // Pure-interpreter reference: drive preemptibly BEFORE registering the JIT
    // factory (the 4000-field walk exceeds a single slot budget, so a plain
    // `call_function` would itself yield). This is the interp oracle.
    let (interp_ref, _) = drive_preemptible(&module, &sum32, &big_args, &bif, 200);
    dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);
    let (jit_got, yields) = drive_preemptible(&module, &sum32, &big_args, &bif, 200);
    assert_eq!(
        jit_got, interp_ref,
        "preemptible JIT sum32 over a large binary must match the interpreter"
    );
    assert!(
        yields > 5,
        "a 4000-field walk on a tiny slot budget must yield across many slots \
         (got {yields}) -- so a mid-walk slot-boundary GC is exercised"
    );
}
