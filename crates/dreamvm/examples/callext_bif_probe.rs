//! Malloc-count probe for the `call_ext` BIF-resolution lever.
//!
//! Runs `callext_bif_loop:run(N, [0])` a FIXED number of times so the
//! `LD_PRELOAD` malloc-count.so totals are deterministic across A/B (criterion
//! adapts iteration counts to runtime, which would conflate the lever's alloc
//! delta with the count delta). Host-load-immune: malloc/free counts are
//! deterministic for a given binary + workload, so this is the primary
//! attribution when the shared host is loaded and the wall-clock A/B is
//! noise-bound.
//!
//! Each `run(N, [0])` does N `call_ext erlang:++/2` BIF resolutions through
//! `dispatch_resolved_mfa`. Pre-cache, every resolution allocated two `String`s
//! to key the `BifTable` `HashMap<(String, String, u32), BifRef>`; the
//! `ExtFunc::bif_ref` cache eliminates them. The malloc delta between a
//! cache-ON and cache-OFF build is the per-call alloc saving times N*REPS.
//!
//! Usage:
//!   LD_PRELOAD=~/dreamvm-test-perf/scripts/malloc-count.so \
//!     cargo run -p dreamvm --example callext_bif_probe --release -- <N> <reps>
//! Prints nothing; the malloc-count.so shim prints the totals at exit.

use std::process::ExitCode;

use dreamvm::Vm;
use dreamvm_term::Term;

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().collect();
    let n: i64 = argv.get(1).and_then(|s| s.parse().ok()).unwrap_or(200_000);
    let reps: u32 = argv.get(2).and_then(|s| s.parse().ok()).unwrap_or(3);

    let mut vm = Vm::new();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("callext_bif_loop"))
        .expect("callext_bif_loop.beam must load");

    let args = [Term::from(n), Term::cons(Term::from(0_i64), Term::nil())];

    // Warm-up rep (not counted if you subtract; malloc-count.so counts
    // everything, so keep REPS fixed across A/B and compare totals directly).
    let mut last = Term::int(0);
    for _ in 0..reps {
        last = vm
            .call("callext_bif_loop", "run", &args)
            .expect("callext_bif_loop:run/2 must not fail");
    }
    std::hint::black_box(last);
    ExitCode::SUCCESS
}
