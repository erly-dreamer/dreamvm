//! Exact DREAM reduction and OTP-value oracle for the real bit-match fixture.
//!
//! The result anchors in this file come from executing the committed
//! `jit_bitmatch.beam` with the `mise.toml`-pinned OTP 29.0.5. Reductions have
//! a narrower comparison boundary: DREAM's interpreter and native JIT share
//! `StandardCost`, so they must charge exactly the same amount for the same
//! lowered path. OTP's reduction counter belongs to OTP's own instruction and
//! BIF cost model. Its numeric values are not a cross-runtime unit and are
//! deliberately not compared with DREAM's counts here.
//!
//! This proof covers the aligned `sum32/2` hot path and the
//! `rollback_commands/3` failure path. Other compile-admitted fixture entries
//! (`sum_bits/2`, a partial-tail `sum32_bits/2`, and `tail_lens/2`) currently
//! take a runtime deoptimization for these inputs. Their native reduction
//! behavior remains uncovered until those paths complete natively. Passing
//! `return_deopt_to_caller = true` below makes an interpreter fallback return
//! `NotCompiled`, so it cannot satisfy this native-completion oracle.
#![cfg(feature = "unsafe-jit")]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_jit_cranelift::{JitCompiler, execute_jit};
use dreamvm_loader::parse_beam;
use dreamvm_term::{AtomIndex, Pid, Term};

const REDUCTION_BUDGET: i32 = 1_000_000;
const X_REG_SLAB: usize = 1024;

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("intern must succeed")
    }
}

struct OracleCase {
    name: &'static str,
    function: AtomIndex,
    args: Vec<Term>,
    otp_value: Term,
    /// DREAM's own charge for the path, which both engines must agree on.
    ///
    /// A reduction is a call, so these count call boundaries and not
    /// bit-syntax instructions: `sum32/2` over a 40-byte binary charges 11,
    /// one per self tail call across the ten 32-bit fields plus the final
    /// `Return`, and the 42-byte subject charges the same because its
    /// two-byte tail adds no iteration. The `rollback_commands/3` failure
    /// path charges 1, its own `Return`. Under the earlier per-instruction
    /// model these read 76, 76 and 7.
    dream_reductions: i32,
}

fn load(atoms: &AtomTable, bif: &BifTable) -> DreamModule {
    let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes("jit_bitmatch"))
        .expect("parse jit_bitmatch fixture");
    lower(&repr, &TableLowerer(atoms), bif).expect("lower jit_bitmatch fixture")
}

fn interpreter_result(module: &DreamModule, case: &OracleCase, bif: &BifTable) -> (Term, i32) {
    let node = "nonode@nohost"
        .parse::<erly_symbols::Atom>()
        .expect("node atom");
    let pid = Pid::external(erly_symbols::Pid::new(node, 0, 0, 0));
    let mut process = dreamvm_interp::Process::new(pid);
    process.set_args(&case.args);
    process.ip = module
        .resolve_function(&case.function, case.args.len() as u32)
        .expect("resolve fixture function");
    process.fcalls = REDUCTION_BUDGET;

    let value = dreamvm_interp::Dispatcher::new(&mut process, module, bif, None)
        .with_preemptible(true)
        .run()
        .unwrap_or_else(|error| panic!("{} interpreter failed: {error:?}", case.name));
    (value, REDUCTION_BUDGET - process.fcalls)
}

fn native_result(module: &DreamModule, case: &OracleCase, bif: &BifTable) -> (Term, i32) {
    let arity = case.args.len() as u32;
    let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("create JIT compiler");
    let compiled = compiler
        .compile_function(module, case.function.clone(), arity)
        .unwrap_or_else(|error| panic!("{} must compile natively: {error}", case.name));
    let mut x_regs = vec![Term::nil(); X_REG_SLAB];
    x_regs[..case.args.len()].clone_from_slice(&case.args);
    let mut fcalls = REDUCTION_BUDGET;

    let outcome = execute_jit(
        compiled.code_ptr,
        case.function.clone(),
        arity,
        module,
        None,
        &mut x_regs,
        bif,
        &mut fcalls,
        true,
        false,
        None,
        None,
    );
    let value = match outcome {
        dreamvm_interp::LeafJitOutcome::Ran(result) => {
            result.unwrap_or_else(|error| panic!("{} native execution failed: {error}", case.name))
        }
        _ => panic!("{} did not complete in native code", case.name),
    };
    (value, REDUCTION_BUDGET - fcalls)
}

fn seeded_binary(len: usize) -> Term {
    Term::binary((0..len).map(|index| (index % 256) as u8).collect())
}

#[test]
fn bitmatch_paths_match_otp_values_and_charge_exact_tier_reductions() {
    let atoms = AtomTable::default();
    let bif = BifTable::new();
    let module = load(&atoms, &bif);
    let failed = atoms.intern("failed").expect("failed atom");
    let rollback_subject = Term::binary(vec![1, 2, 0]);
    let cases = [
        OracleCase {
            name: "aligned_fields_and_empty_tail",
            function: atoms.intern("sum32").expect("sum32 atom"),
            args: vec![seeded_binary(40), Term::int(0)],
            otp_value: Term::int(3_032_402_130),
            dream_reductions: 11,
        },
        OracleCase {
            name: "aligned_fields_and_short_tail",
            function: atoms.intern("sum32").expect("sum32 atom"),
            args: vec![seeded_binary(42), Term::int(0)],
            otp_value: Term::int(3_032_402_130),
            dream_reductions: 11,
        },
        OracleCase {
            name: "rollback_after_deferred_writes",
            function: atoms
                .intern("rollback_commands")
                .expect("rollback_commands atom"),
            args: vec![rollback_subject.clone(), Term::int(99), rollback_subject],
            otp_value: Term::tuple(vec![Term::atom_indexed(failed), Term::int(99)]),
            dream_reductions: 1,
        },
    ];

    for case in &cases {
        let (interpreter_value, interpreter_reductions) = interpreter_result(&module, case, &bif);
        let (native_value, native_reductions) = native_result(&module, case, &bif);

        assert_eq!(
            interpreter_value, case.otp_value,
            "{} interpreter result must match OTP 29.0.5",
            case.name
        );
        assert_eq!(
            native_value, case.otp_value,
            "{} native result must match OTP 29.0.5",
            case.name
        );
        assert_eq!(
            interpreter_reductions, case.dream_reductions,
            "{} interpreter reduction oracle changed",
            case.name
        );
        assert_eq!(
            native_reductions, case.dream_reductions,
            "{} native reductions ({native_reductions}) must exactly match the \
             interpreter oracle ({interpreter_reductions})",
            case.name
        );
    }
}
