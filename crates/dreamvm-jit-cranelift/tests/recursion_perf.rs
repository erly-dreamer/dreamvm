//! Indicative perf sanity for the recursion JIT (increment 2 gate part 4).
//!
//! `#[ignore]` -- run explicitly in RELEASE with `--nocapture`; the orchestrator
//! does the final quiet-box A/B. This times the interpreter FIRST (no hook), then
//! registers the live JIT hook and times again, and prints the ratios. Its own
//! integration binary (separate `OnceLock`) so the pre-hook interpreter timings
//! are contamination-free. Two claims:
//!   1. Mutual recursion (ev/od) at a realistic N must BEAT the interpreter.
//!   2. `fib(30)` -- the `|S|=1` self-recursion routed through the SAME generalized
//!      code path -- must not regress (must still beat the interpreter).
#![cfg(feature = "unsafe-jit")]

use std::sync::Arc;
use std::time::Instant;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_loader::parse_beam;
use dreamvm_term::{AtomIndex, Term};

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

fn time<F: FnMut() -> Term>(iters: u32, mut f: F) -> std::time::Duration {
    // Warm.
    let _ = f();
    let t = Instant::now();
    for _ in 0..iters {
        std::hint::black_box(f());
    }
    t.elapsed() / iters
}

#[test]
#[ignore = "indicative timing; run in release with --nocapture"]
fn recursion_perf_indicative() {
    let atoms = AtomTable::default();
    let bif = Arc::new(BifTable::new());
    let mut_mod = load("rec_mutual", &atoms, &bif);
    let fib_mod = load("fib", &atoms, &bif);
    let ev = atoms.intern("ev").expect("ev");
    let fib = atoms.intern("fib").expect("fib");

    // ev(4000): deep LINEAR mutual recursion, realistic work per top-level call.
    let ev_n = [Term::int(4000)];
    // fib(30): the |S|=1 self-recursion HOLD check.
    let fib_n = [Term::int(30)];

    // Interpreter timings FIRST (before the global hook is registered).
    let ev_interp = time(50, || {
        dreamvm_interp::call_function(&mut_mod, ev.clone(), &ev_n, &bif).expect("ev")
    });
    let fib_interp = time(20, || {
        dreamvm_interp::call_function(&fib_mod, fib.clone(), &fib_n, &bif).expect("fib")
    });

    dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);

    let ev_jit = time(50, || {
        dreamvm_interp::call_function(&mut_mod, ev.clone(), &ev_n, &bif).expect("ev")
    });
    let fib_jit = time(20, || {
        dreamvm_interp::call_function(&fib_mod, fib.clone(), &fib_n, &bif).expect("fib")
    });

    let ev_ratio = ev_interp.as_secs_f64() / ev_jit.as_secs_f64();
    let fib_ratio = fib_interp.as_secs_f64() / fib_jit.as_secs_f64();
    println!(
        "\n[indicative] ev(4000) mutual: interp {ev_interp:?} -> jit {ev_jit:?}  = {ev_ratio:.2}x"
    );
    println!(
        "[indicative] fib(30) self:    interp {fib_interp:?} -> jit {fib_jit:?}  = {fib_ratio:.2}x\n"
    );

    assert!(
        ev_ratio > 1.0,
        "mutual recursion (ev) must beat the interpreter (got {ev_ratio:.2}x)"
    );
    assert!(
        fib_ratio > 1.0,
        "fib(30) via the generalized path must not regress below the interpreter \
         (got {fib_ratio:.2}x)"
    );
}
