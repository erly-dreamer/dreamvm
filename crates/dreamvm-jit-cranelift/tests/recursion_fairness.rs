//! Shape-1 recursion-unwind FAIRNESS + across-slot survival.
//!
//! A deep native recursion must not monopolise a scheduler slot: on a small
//! reduction budget it must YIELD (the reconstruction returns
//! `InterpError::Yielded` when the process budget is spent) and RESUME across
//! many slots to the correct final result. This test drives a real preemptible
//! `Dispatcher` slot loop (the scheduler's per-slot contract) over a tiny budget,
//! so a deep recursion unwinds, reconstructs, yields, and is re-dispatched dozens
//! of times before completing. A heap-holding recursion additionally proves its
//! reconstructed Y roots survive intact across every yield/resume slot boundary
//! (the y_stack is exactly the rootset a slot-boundary GC scans, and the
//! reconstruction roots every spilled term there before returning to the
//! dispatch loop).
//!
//! Its own integration binary (separate `OnceLock`) so registering the global
//! JIT factory here never contaminates the pure-interpreter references in
//! `tests/recursion_live.rs`.
#![cfg(feature = "unsafe-jit")]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_loader::parse_beam;
use dreamvm_term::{AtomIndex, Pid, Term};

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("intern must succeed")
    }
}

fn load(name: &str, atoms: &AtomTable, bif: &BifTable) -> DreamModule {
    let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).expect("parse_beam");
    lower(&repr, &TableLowerer(atoms), bif).expect("lower")
}

/// Drive `func(args)` through a real preemptible `Dispatcher` slot loop with a
/// per-slot reduction budget of `slot_budget`, resetting the budget and
/// re-dispatching on every yield. Returns the final result and the number of
/// yields (slots - 1).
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
                assert!(
                    yields < 5_000_000,
                    "runaway yields -- the recursion is not making progress"
                );
            }
            Err(e) => panic!("unexpected error driving preemptible slot: {e:?}"),
        }
    }
}

#[test]
fn shape1_recursion_yields_and_resumes_to_the_correct_result() {
    let atoms = AtomTable::default();
    let bif = Arc::new(BifTable::new());

    let fib_mod = load("fib", &atoms, &bif);
    let fib = atoms.intern("fib").expect("fib");
    let hold_mod = load("rec_hold", &atoms, &bif);
    let hold = atoms.intern("hold").expect("hold");
    // The SELF-TAIL loop (S3b) -- the other unbounded JIT shape. `gc_stress:run/2`
    // is a self-tail accumulator loop; under the live hook it JIT-compiles to a
    // native loop whose backedge yields (`LeafJitOutcome::Yielded`) when the slot
    // budget is spent, and the seam translates that to `InterpError::Yielded`.
    let loop_mod = load("gc_stress", &atoms, &bif);
    let looper = atoms.intern("run").expect("run");
    // Increment 2: mutual recursion (deep linear ev/od + heap-holding hev/hod).
    let mut_mod = load("rec_mutual", &atoms, &bif);
    let ev = atoms.intern("ev").expect("ev");
    let hev = atoms.intern("hev").expect("hev");

    // Heap term to hold across every self-call + every yield/resume boundary.
    let heap = Term::tuple(vec![
        Term::atom_indexed(atoms.intern("carried").expect("carried")),
        Term::cons(Term::int(7), Term::cons(Term::int(8), Term::nil())),
    ]);
    let hold_args = [Term::int(150), heap.clone()];
    // Heap term to hold across every mutual cross-call + yield/resume boundary.
    let mut_heap = Term::tuple(vec![
        Term::atom_indexed(atoms.intern("mcarried").expect("mcarried")),
        Term::cons(Term::int(4), Term::cons(Term::int(5), Term::nil())),
    ]);
    let hev_args = [Term::int(150), mut_heap.clone()];

    // Pure-interpreter references BEFORE registering the hook (single test, no
    // internal parallelism, so these are contamination free).
    let fib_ref = dreamvm_interp::call_function(&fib_mod, fib.clone(), &[Term::int(26)], &bif)
        .expect("interp fib(26)");
    let hold_ref = dreamvm_interp::call_function(&hold_mod, hold.clone(), &hold_args, &bif)
        .expect("interp hold");
    // Self-tail-loop reference (many thousand iterations), pre-hook.
    let loop_n: i64 = 5_000;
    let loop_args = [Term::int(loop_n), Term::int(0)];
    let loop_ref = dreamvm_interp::call_function(&loop_mod, looper.clone(), &loop_args, &bif)
        .expect("interp gc_stress:run/2");
    let ev_ref = dreamvm_interp::call_function(&mut_mod, ev.clone(), &[Term::int(300)], &bif)
        .expect("interp ev(300)");
    let hev_ref =
        dreamvm_interp::call_function(&mut_mod, hev.clone(), &hev_args, &bif).expect("interp hev");

    dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);

    // A tiny per-slot budget forces the deep fib recursion to yield MANY times
    // (each yield = a native unwind + reconstruction that hit the spent budget)
    // and resume to the exact result across those slots.
    let (fib_got, fib_yields) = drive_preemptible(&fib_mod, &fib, &[Term::int(26)], &bif, 200);
    assert_eq!(
        fib_got, fib_ref,
        "preemptible fib(26) must match the interpreter"
    );
    assert!(
        fib_yields > 20,
        "a deep recursion on a tiny budget must yield across many slots, not run to \
         completion in one (got {fib_yields} yields) -- the fairness property"
    );

    // SELF-TAIL LOOP fairness (S3b): the self-tail loop is the other unbounded JIT
    // shape. On a tiny per-slot budget the JIT'd native loop must yield at its
    // backedge across MANY slots (the seam turns each `LeafJitOutcome::Yielded`
    // into an `InterpError::Yielded`, re-dispatching from the live x_regs) and
    // resume to the exact interpreter result -- a self-tail loop never monopolises
    // a slot. If the backedge reduction-yield were absent the loop would run to
    // completion in one slot (`loop_yields == 0`), failing the fairness assertion.
    let (loop_got, loop_yields) = drive_preemptible(&loop_mod, &looper, &loop_args, &bif, 200);
    assert_eq!(
        loop_got, loop_ref,
        "preemptible self-tail loop must resume to the interpreter result"
    );
    assert!(
        loop_yields > 20,
        "a long self-tail loop on a tiny budget must yield across many slots, not \
         monopolise one (got {loop_yields} yields) -- the S3b mid-run-preemption \
         fairness property"
    );

    // Heap-holding recursion under the same tiny budget: the tuple held in Y must
    // survive spill + reconstruction across every yield/resume slot boundary.
    // Budget 24, not 64: `hold/2` at depth 150 crosses 150 calls and 150
    // returns, so its whole run costs a few hundred reductions rather than the
    // few thousand a per-instruction charge would have made it. A 64-reduction
    // slot now covers a quarter of the recursion and yields only four times,
    // which says nothing about fairness; 24 keeps the slot small relative to the
    // work, which is the property under test.
    let (hold_got, hold_yields) = drive_preemptible(&hold_mod, &hold, &hold_args, &bif, 24);
    assert_eq!(
        hold_got, heap,
        "the held heap term must survive intact across many yield/resume slots"
    );
    assert_eq!(
        hold_got, hold_ref,
        "preemptible hold must match the interpreter"
    );
    assert!(
        hold_yields > 5,
        "deep hold on a tiny budget must yield across slots (got {hold_yields})"
    );

    // --- Increment 2: deep MUTUAL recursion under the same preemptible loop ---
    // ev(300) is 300 non-tail cross-calls deep; a tiny budget forces the
    // alternating ev/od native chain to unwind, reconstruct, YIELD, and resume
    // across many slots to the exact result -- the mutual-recursion fairness
    // property (a deep mutual recursion never monopolises a slot).
    // Budget 40, not 200: 300 cross-calls plus their returns is a few hundred
    // reductions now that only calls charge, so a 200-reduction slot would swallow
    // most of the chain and yield three times.
    let (ev_got, ev_yields) = drive_preemptible(&mut_mod, &ev, &[Term::int(300)], &bif, 40);
    assert_eq!(
        ev_got, ev_ref,
        "preemptible ev(300) must match the interpreter"
    );
    assert!(
        ev_yields > 10,
        "deep mutual recursion on a tiny budget must yield across many slots \
         (got {ev_yields})"
    );

    // Heap-holding MUTUAL recursion: the term held in both members' Y frames must
    // survive spill + reconstruction across every yield/resume slot boundary.
    let (hev_got, hev_yields) = drive_preemptible(&mut_mod, &hev, &hev_args, &bif, 24);
    assert_eq!(
        hev_got, mut_heap,
        "the mutual-held heap term must survive across many yield/resume slots"
    );
    assert_eq!(
        hev_got, hev_ref,
        "preemptible hev must match the interpreter"
    );
    assert!(
        hev_yields > 5,
        "deep mutual hev on a tiny budget must yield across slots (got {hev_yields})"
    );
}
