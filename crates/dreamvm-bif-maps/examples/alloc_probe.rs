//! Allocation-count probe for the maps iteration BIFs.
//!
//! Runs each BIF a FIXED number of times so the LD_PRELOAD malloc-count.so
//! totals are deterministic across A/B (criterion adapts iteration counts to
//! runtime, which would conflate the lever's alloc delta with the count
//! delta). Host-load-immune: malloc/free counts are deterministic for a given
//! binary + workload, so this is the primary attribution when the shared host
//! is loaded.
//!
//! Usage:
//!   LD_PRELOAD=~/dreamvm-test-perf/scripts/malloc-count.so \
//!     cargo run -p dreamvm-bif-maps --example alloc_probe --release -- <bif> <n> <iters>
//!
//! Prints nothing; the malloc-count.so shim prints the totals at exit.

use std::hint::black_box;
use std::process::ExitCode;

use dreamvm_bif_maps::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::Term;
use erly_symbols::Atom;

fn int_map(n: usize) -> Term {
    let pairs: Vec<(Term, Term)> = (0..n as i64)
        .map(|i| (Term::int(i), Term::int(i * 10)))
        .collect();
    Term::map_from_pairs(pairs)
}

fn kv_tuple_list(n: usize) -> Term {
    let mut tail = Term::nil();
    for i in (0..n as i64).rev() {
        tail = Term::cons(Term::tuple(vec![Term::int(i), Term::int(i * 10)]), tail);
    }
    tail
}

fn dispatch(bif: &BifTable, module: &str, name: &str, arity: u32, args: &[Term]) -> Term {
    let r = bif
        .lookup(module, name, arity)
        .unwrap_or_else(|| panic!("{module}:{name}/{arity} missing"));
    match bif.dispatch(r, args) {
        Ok(NativeOutcome::Return(t)) => t,
        other => panic!("unexpected outcome {other:?}"),
    }
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().collect();
    let bif = argv
        .get(1)
        .cloned()
        .unwrap_or_else(|| "to_list".to_string());
    let n: usize = argv.get(2).and_then(|s| s.parse().ok()).unwrap_or(1000);
    let iters: usize = argv.get(3).and_then(|s| s.parse().ok()).unwrap_or(1000);

    let table = BifTable::new();
    let map = int_map(n);
    let list = kv_tuple_list(n);
    let mode_iter = Term::atom(Atom::from_utf8(b"iterator").expect("valid"));
    let mode_list = Term::nil();

    // Args are cloned per dispatch (production per-call cost); reuse the same
    // slice so the bench measures the BIF body, not arg rebuild.
    let args: Vec<Term> = match bif.as_str() {
        "keys" | "values" | "to_list" => vec![map.clone()],
        "from_list" => vec![list.clone()],
        "map_next_iter" => vec![Term::int(0), map.clone(), mode_iter],
        "map_next_list" => vec![Term::int(0), map.clone(), mode_list],
        other => {
            eprintln!("unknown bif: {other}");
            return ExitCode::from(2);
        }
    };

    let (module, name, arity) = match bif.as_str() {
        "keys" => ("maps", "keys", 1u32),
        "values" => ("maps", "values", 1),
        "to_list" => ("maps", "to_list", 1),
        "from_list" => ("maps", "from_list", 1),
        "map_next_iter" | "map_next_list" => ("erts_internal", "map_next", 3),
        _ => unreachable!(),
    };

    // Warmup: prime any OnceLock atoms (badmap/etc.) outside the measured
    // window so they don't pollute the first-iteration count. The shim counts
    // from process start, so this only helps if a cold path fires once; the
    // steady-state per-iteration delta is what matters.
    black_box(dispatch(&table, module, name, arity, &args));

    for _ in 0..iters {
        black_box(dispatch(&table, module, name, arity, black_box(&args)));
    }

    // Suppress unused warnings for shapes not selected.
    let _ = (&table, &list);
    ExitCode::SUCCESS
}
