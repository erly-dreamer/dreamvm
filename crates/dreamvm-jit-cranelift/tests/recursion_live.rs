//! Shape-1 recursion-unwind validation UNDER THE LIVE HOOK.
//!
//! `tests/compile_and_run.rs` drives recursion through `run_or_interpret`
//! (standalone): a mid-flight unwind there re-runs in the interpreter and never
//! reaches the interpreter's stack-reconstruction arms. THIS file registers the
//! real `LeafJitHook` and drives the recursion through the full interpreter
//! (`call_function` -> `op_call` -> `try_call` -> `Unwound` ->
//! `reconstruct_unwind_and_resume`), so a deep recursion actually UNWINDS the
//! native stack thousands of times and the interpreter rebuilds + resumes its
//! call stack from the spill buffer. A wrong reconstruction shows up as a wrong
//! result, a wrong exception, or a crash.
//!
//! Registering the per-thread JIT factory is process-global (a `OnceLock`), so
//! once set every `call_function` in this binary is hook-backed. To keep a
//! genuine JIT-vs-interpreter differential, the ONE test here computes every pure
//! interpreter reference FIRST and registers the factory only afterwards -- a
//! single test has no internal parallelism, so the references are contamination
//! free.
#![cfg(feature = "unsafe-jit")]

use std::collections::HashMap;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::{DreamModule, ExtFunc, FunctionIr, Instruction, Label, LabelOffsets, lower};
use dreamvm_loader::parse_beam;
use dreamvm_term::{AtomIndex, Term};

mod support;
use support::{activate, activated_atom, activated_function, portable_atom_image_from_indices};

fn load(name: &str, bif: &BifTable) -> Arc<ActivatedExecutionModule> {
    let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).expect("parse_beam");
    activate(lower(&repr, bif).expect("lower"))
}

/// The whole live-hook recursion gate in one test: references first (pure
/// interpreter), then register the JIT hook, then re-run everything hook-backed
/// and assert identical results / exceptions / heap survival.
#[test]
fn shape1_recursion_matches_interpreter_under_the_live_hook() {
    let atoms = AtomTable::default();
    let bif = Arc::new(BifTable::new());

    let fib_mod = load("fib", &bif);
    let fib = activated_function(&fib_mod, "fib", 1);
    let fact_mod = load("factorial", &bif);
    let fact = activated_function(&fact_mod, "fact", 1);
    let raise_mod = load("rec_raise", &bif);
    let r = activated_function(&raise_mod, "r", 2);
    let hold_mod = load("rec_hold", &bif);
    let hold = activated_function(&hold_mod, "hold", 2);

    // Saved-Y get_list/put_list: `copy/1` saves the list head in a Y slot across
    // the recursive call and re-conses it. Deep inputs unwind + reconstruct the
    // saved-Y frame thousands of times; a lost/miswritten Y slot shows up as a
    // wrong copied list.
    let copy_mod = load("rec_saved_y", &bif);
    let copy = activated_function(&copy_mod, "copy", 1);
    // Lengths spanning native-complete (<= cap) and deep-unwind-and-reconstruct.
    let copy_lens: [i64; 7] = [0, 1, 2, 7, 100, 800, 3000];
    let copy_inputs: Vec<Term> = copy_lens.iter().map(|&len| int_list(1..=len)).collect();

    // Sieve: saved-Y cons and a non-member native call-out to the
    // list-comprehension helper. The ordinary inputs cover a small native run
    // and deep outer recursion. The compact boundary input makes one filter
    // scan past the former 8,192-cell limit without running a full sieve to
    // 10,000; the shim unit tests cover the deopt backstop independently.
    let sieve_mod = load("sieve", &bif);
    let sieve = activated_function(&sieve_mod, "sieve", 1);
    let sieve_cases = [
        ("small candidate list", int_list(2..=50)),
        ("deep recursion", int_list(2..=4000)),
        ("former filter backstop", long_filter_sieve_input()),
    ];

    // Increment 2: mutual-recursion SCCs (all in one module).
    let mut_mod = load("rec_mutual", &bif);
    let ev = activated_function(&mut_mod, "ev", 1);
    let od = activated_function(&mut_mod, "od", 1);
    let ta = activated_function(&mut_mod, "ta", 1);
    let mf = activated_function(&mut_mod, "mf", 1);
    let hev = activated_function(&mut_mod, "hev", 2);
    let mrev = activated_function(&mut_mod, "rev", 2);
    // Depths spanning native-complete and deep-unwind-and-reconstruct.
    let ev_depths: [i64; 6] = [0, 1, 2, 7, 60, 150];
    let ta_depths: [i64; 5] = [0, 1, 5, 40, 111];
    let mf_depths: [i64; 4] = [0, 1, 10, 26];

    let not_num = Term::atom_indexed(atoms.intern("not_a_number").expect("atom"));
    let raise_args = [Term::int(40), not_num.clone()];
    // A heap term that must survive spill + reconstruction across every unwind.
    let heap = Term::tuple(vec![
        Term::atom_indexed(atoms.intern("held").expect("held")),
        Term::cons(Term::int(1), Term::cons(Term::int(2), Term::nil())),
    ]);
    let hold_args = [Term::int(200), heap.clone()];
    // Heap term held across every mutual cross-call in BOTH members.
    let mut_heap = Term::tuple(vec![
        Term::atom_indexed(atoms.intern("mheld").expect("mheld")),
        Term::cons(Term::int(3), Term::cons(Term::int(9), Term::nil())),
    ]);
    let hev_args = [Term::int(180), mut_heap.clone()];
    let mrev_args = [Term::int(40), not_num.clone()];

    // --- PURE interpreter references (BEFORE registering the hook) ---
    // Each selected depth represents a distinct execution shape. Testing every
    // integer through 32 repeats the same exponential tree and obscures the
    // structural regressions this test is meant to catch.
    let fib_depths: [i64; 5] = [0, 1, 2, 7, 20];
    let fib_refs: Vec<Term> = fib_depths
        .iter()
        .map(|&n| {
            dreamvm_interp::call_function(&fib_mod, fib.clone(), &[Term::int(n)], &bif)
                .unwrap_or_else(|e| panic!("interp fib({n}): {e:?}"))
        })
        .collect();
    let deep_fib_ref = fib_refs.last().expect("deep fib reference").clone();
    let fact_ref = dreamvm_interp::call_function(&fact_mod, fact.clone(), &[Term::int(20)], &bif)
        .expect("interp fact(20)");
    let raise_ref = dreamvm_interp::call_function(&raise_mod, r.clone(), &raise_args, &bif);
    assert!(
        raise_ref.is_err(),
        "the reference raise must be an exception"
    );
    let hold_ref = dreamvm_interp::call_function(&hold_mod, hold.clone(), &hold_args, &bif)
        .expect("interp hold");

    // Mutual-recursion references (still pre-hook).
    let ev_refs: Vec<Term> = ev_depths
        .iter()
        .map(|&n| {
            dreamvm_interp::call_function(&mut_mod, ev.clone(), &[Term::int(n)], &bif)
                .unwrap_or_else(|e| panic!("interp ev({n}): {e:?}"))
        })
        .collect();
    let od_ref = dreamvm_interp::call_function(&mut_mod, od.clone(), &[Term::int(61)], &bif)
        .expect("interp od(61)");
    let ta_refs: Vec<Term> = ta_depths
        .iter()
        .map(|&n| {
            dreamvm_interp::call_function(&mut_mod, ta.clone(), &[Term::int(n)], &bif)
                .unwrap_or_else(|e| panic!("interp ta({n}): {e:?}"))
        })
        .collect();
    let mf_refs: Vec<Term> = mf_depths
        .iter()
        .map(|&n| {
            dreamvm_interp::call_function(&mut_mod, mf.clone(), &[Term::int(n)], &bif)
                .unwrap_or_else(|e| panic!("interp mf({n}): {e:?}"))
        })
        .collect();
    let hev_ref =
        dreamvm_interp::call_function(&mut_mod, hev.clone(), &hev_args, &bif).expect("interp hev");
    let mrev_ref = dreamvm_interp::call_function(&mut_mod, mrev.clone(), &mrev_args, &bif);
    assert!(mrev_ref.is_err(), "the mutual raise reference must raise");

    let copy_refs: Vec<Term> = copy_inputs
        .iter()
        .map(|input| {
            dreamvm_interp::call_function(
                &copy_mod,
                copy.clone(),
                std::slice::from_ref(input),
                &bif,
            )
            .expect("interp copy")
        })
        .collect();

    let sieve_refs: Vec<Term> = sieve_cases
        .iter()
        .map(|(_, input)| {
            dreamvm_interp::call_function(
                &sieve_mod,
                sieve.clone(),
                std::slice::from_ref(input),
                &bif,
            )
            .expect("interp sieve")
        })
        .collect();

    // --- Register the live JIT hook (process-global; hook-backed hereafter) ---
    dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);

    // The deep representative forces thousands of native unwinds and
    // reconstructions; the base and shallow representatives cover both clauses.
    for (&n, want) in fib_depths.iter().zip(&fib_refs) {
        let got = dreamvm_interp::call_function(&fib_mod, fib.clone(), &[Term::int(n)], &bif)
            .unwrap_or_else(|e| panic!("JIT fib({n}) under live hook: {e:?}"));
        assert_eq!(&got, want, "live-hook fib({n}) must match the interpreter");
    }

    // Non-tail bignum recursion.
    let fact_got = dreamvm_interp::call_function(&fact_mod, fact.clone(), &[Term::int(20)], &bif)
        .expect("JIT fact(20) under live hook");
    assert_eq!(
        fact_got, fact_ref,
        "live-hook fact(20) must match interpreter"
    );

    // Deep RAISE: the reconstructed interpreter stack must re-raise the identical
    // exception class + reason AND stacktrace as the pure interpreter.
    let raise_got = dreamvm_interp::call_function(&raise_mod, r.clone(), &raise_args, &bif);
    match (&raise_ref, &raise_got) {
        (Err(re), Err(ge)) => assert_eq!(
            format!("{re:?}"),
            format!("{ge:?}"),
            "the live-hook deep raise must match the interpreter exception + stacktrace"
        ),
        other => panic!("both deep-raise runs must be exceptions; got {other:?}"),
    }

    // Deep HEAP-in-Y recursion: the tuple held in a Y slot across 200 non-tail
    // self-calls must survive every spill + reconstruction and come back intact.
    let hold_got = dreamvm_interp::call_function(&hold_mod, hold.clone(), &hold_args, &bif)
        .expect("JIT hold under live hook");
    assert_eq!(hold_got, heap, "the held heap term must survive intact");
    assert_eq!(hold_got, hold_ref, "live-hook hold must match interpreter");

    // Cross-module reconstruction (`op_call_ext`): a driver module calls
    // `fib:fib(N)` NON-tail via `call_ext`, so the OUTERMOST fib activation is
    // entered cross-module. A deep fib unwinds all the way to that `call_ext`,
    // exercising the `UnwindEntry::CallExt` arm (switch `cur_module` to fib +
    // `return_module = Some(driver)` on the entry frame). The result must still
    // equal the deep interpreter reference.
    let drv_name = atoms.intern("recdrv").expect("recdrv");
    let go = atoms.intern("go").expect("go");
    let fib_module_name = activated_atom(&fib_mod, fib_mod.module().name);
    let (driver_image, [drv_name_locus, go_locus, fib_module_locus, fib_locus]) =
        portable_atom_image_from_indices([&drv_name, &go, &fib_module_name, &fib]);
    let drv_instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: drv_name_locus,
            function: go_locus,
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::CallExt {
            arity: 1,
            dest: ExtFunc {
                module: fib_module_locus,
                function: fib_locus,
                arity: 1,
                bif_slot: None,
            },
        },
        Instruction::Return,
    ];
    let mut off = LabelOffsets::new();
    off.insert(Label(1), 0);
    off.insert(Label(2), 2);
    let drv_mod = DreamModule::with_defaults(
        driver_image,
        drv_name_locus,
        vec![FunctionIr {
            name: go_locus,
            arity: 1,
            entry: Label(2),
        }],
        drv_instrs,
        off,
    );
    let drv_mod = activate(drv_mod);
    let drv_name = activated_atom(&drv_mod, drv_name_locus);
    let go = activated_atom(&drv_mod, go_locus);
    let mut mt: HashMap<AtomIndex, Arc<ActivatedExecutionModule>> = HashMap::new();
    mt.insert(fib_module_name, Arc::clone(&fib_mod));
    mt.insert(drv_name, Arc::clone(&drv_mod));
    let cross = dreamvm_interp::call_function_with_modules::<dreamvm_interp::LatencyPolicy>(
        &drv_mod,
        go.clone(),
        &[Term::int(*fib_depths.last().expect("deep fib depth"))],
        &bif,
        Arc::new(mt),
    )
    .expect("cross-module deep fib");
    assert_eq!(
        cross, deep_fib_ref,
        "cross-module (call_ext) recursion must reconstruct + match the interpreter"
    );

    // --- Increment 2: MUTUAL recursion under the live hook ---
    // Each cross-member native call unwinds + reconstructs an interleaved
    // multi-member interpreter stack. A wrong reconstruction (wrong resume ip,
    // wrong member, lost Y frame) shows up as a wrong result / exception / crash.

    // ev/od pure-cross SCC: deep N alternates ev and od activations in the
    // reconstructed chain. Every depth must match the interpreter.
    for (i, &n) in ev_depths.iter().enumerate() {
        let got = dreamvm_interp::call_function(&mut_mod, ev.clone(), &[Term::int(n)], &bif)
            .unwrap_or_else(|e| panic!("JIT ev({n}) under live hook: {e:?}"));
        assert_eq!(
            &got, &ev_refs[i],
            "live-hook ev({n}) must match interpreter"
        );
    }
    // A direct call to the NON-head member `od` (registered by the ev compile)
    // runs native + reconstructs correctly too.
    let od_got = dreamvm_interp::call_function(&mut_mod, od.clone(), &[Term::int(61)], &bif)
        .expect("JIT od(61) under live hook");
    assert_eq!(
        od_got, od_ref,
        "live-hook od(61) (sibling entry) must match"
    );

    // 3-function cycle ta -> tb -> tc -> ta.
    for (i, &n) in ta_depths.iter().enumerate() {
        let got = dreamvm_interp::call_function(&mut_mod, ta.clone(), &[Term::int(n)], &bif)
            .unwrap_or_else(|e| panic!("JIT ta({n}) under live hook: {e:?}"));
        assert_eq!(&got, &ta_refs[i], "live-hook ta({n}) (3-cycle) must match");
    }

    // Mixed self + cross SCC (fib-like): both members self- AND cross-call.
    for (i, &n) in mf_depths.iter().enumerate() {
        let got = dreamvm_interp::call_function(&mut_mod, mf.clone(), &[Term::int(n)], &bif)
            .unwrap_or_else(|e| panic!("JIT mf({n}) under live hook: {e:?}"));
        assert_eq!(&got, &mf_refs[i], "live-hook mf({n}) (mixed) must match");
    }

    // Deep MUTUAL raise: the reconstructed stack must interleave rev/rod frames
    // exactly as the interpreter, re-raising the identical exception + stacktrace.
    let mrev_got = dreamvm_interp::call_function(&mut_mod, mrev.clone(), &mrev_args, &bif);
    match (&mrev_ref, &mrev_got) {
        (Err(re), Err(ge)) => assert_eq!(
            format!("{re:?}"),
            format!("{ge:?}"),
            "the live-hook mutual raise must match the interpreter exception + stacktrace"
        ),
        other => panic!("both mutual-raise runs must be exceptions; got {other:?}"),
    }

    // Heap-in-Y MUTUAL recursion: a term held in BOTH members' Y frames across
    // 180 cross-calls must survive every spill + reconstruction.
    let hev_got = dreamvm_interp::call_function(&mut_mod, hev.clone(), &hev_args, &bif)
        .expect("JIT hev under live hook");
    assert_eq!(
        hev_got, mut_heap,
        "the mutual-held heap term must survive intact"
    );
    assert_eq!(hev_got, hev_ref, "live-hook hev must match interpreter");

    // Saved-Y get_list/put_list under the live hook: `copy(List)` runs native +
    // unwinds/reconstructs the saved-Y frame. Each length's copied list must
    // equal the interpreter's (and, since copy is identity, the input).
    for (i, input) in copy_inputs.iter().enumerate() {
        let got = dreamvm_interp::call_function(
            &copy_mod,
            copy.clone(),
            std::slice::from_ref(input),
            &bif,
        )
        .unwrap_or_else(|e| panic!("JIT copy(len={}) under live hook: {e:?}", copy_lens[i]));
        assert_eq!(
            &got, &copy_refs[i],
            "live-hook copy(len={}) must match interpreter",
            copy_lens[i]
        );
        assert_eq!(
            got, *input,
            "copy(len={}) is identity: the saved-Y cons must rebuild the input",
            copy_lens[i]
        );
    }

    // Sieve under the live hook: the outer recursion runs native and unwinds;
    // the compact boundary case keeps its long helper call-out native. Every
    // result must equal the interpreter's.
    for (i, (case, input)) in sieve_cases.iter().enumerate() {
        let got = dreamvm_interp::call_function(
            &sieve_mod,
            sieve.clone(),
            std::slice::from_ref(input),
            &bif,
        )
        .unwrap_or_else(|e| panic!("JIT sieve ({case}) under live hook: {e:?}"));
        assert_eq!(
            &got, &sieve_refs[i],
            "live-hook sieve ({case}) must match interpreter"
        );
    }
}

/// Build a proper Erlang list `[lo, lo+1, ..., hi]` (empty when `hi < lo`).
fn int_list(range: std::ops::RangeInclusive<i64>) -> Term {
    range
        .rev()
        .fold(Term::nil(), |acc, n| Term::cons(Term::int(n), acc))
}

/// Build a compact sieve input whose first filter scans more than 8,192 cells.
/// See the standalone recursion test for why this shape matters.
fn long_filter_sieve_input() -> Term {
    const FORMER_FILTER_MAX_CELLS: i64 = 8_192;
    let last = FORMER_FILTER_MAX_CELLS + 2;
    let long_tail = (2..=last)
        .rev()
        .fold(Term::nil(), |tail, n| Term::cons(Term::int(n), tail));
    Term::cons(Term::int(1), long_tail)
}
