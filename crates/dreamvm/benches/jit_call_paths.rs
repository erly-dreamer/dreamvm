// Criterion benchmark: JIT call-path A/B -- the v0.7 dispatch-cliff levers.
//
// WHAT THIS IS
//   Three compute workloads, each shaped to ISOLATE one JIT call-path lever,
//   run TWICE in one process: first through the pure interpreter, then through
//   the type-specialising Cranelift leaf-JIT. The delta between the two legs is
//   the quantity the v0.7 perf-parity program is closing.
//
//   1. `recursion` -- non-tail recursion.
//        * `fib/1`           -- doubly-recursive SELF-recursion (S3a inline +
//                               S3d native recursion, the Shape-1 unwind-to-interp
//                               path). fib is the documented recursion-cliff
//                               workload (`experiments/jit-recursion-deopt.md`).
//        * `rec_mutual:ev/1` -- a 2-function MUTUAL (SCC) recursion, ev/od
//                               (increment-2 native recursion, deep + non-tail).
//   2. `tailchain` -- `jit_tailchain:run/1`, a GENERAL (non-self) tail-call
//        chain (ping tail-calls pong tail-calls ping). Isolates the S3e general
//        tail-call lever, distinct from the S3b SELF-tail loop.
//   3. `callext` -- `jit_callext_a:run/2`, a self-tail loop whose body makes one
//        CROSS-MODULE `call_ext` into `jit_callext_b:add/2` per iteration.
//        Isolates the S7 cross-module CallExt lever. NOTE: as of authoring the
//        JIT keeps cross-module CallExt on DEOPT (a hot-swap-correct native
//        cross-module call needs a code-reload invalidation substrate that does
//        not exist yet -- see `docs/crates/dreamvm-jit-cranelift.md`). So JIT-on,
//        this leg's per-iteration CallExt unwinds to the interpreter and the
//        delta is ~flat TODAY; when S7 lands the SAME bench reports the win.
//
// HOW THE A/B WORKS (the `live_jit` precedent)
//   The leaf-JIT factory is process-wide + permanent (a `OnceLock`), so both
//   legs cannot run under a per-group toggle. Instead the whole INTERP phase
//   runs to completion FIRST (no factory registered -> the `LeafJitHook` seam is
//   a no-op -> pure interpreter), THEN `register_leaf_jit_factory` installs the
//   Cranelift hook, THEN the whole JIT phase runs. Criterion executes
//   `bench_with_input` synchronously in registration order, so the phase
//   ordering holds. Group ids are suffixed `/interp` vs `/jit`.
//
// FEATURE GATING (why a default build's `/jit` groups are meaningless)
//   The JIT wiring is behind `--features unsafe-jit` (the `dreamvm` crate must
//   not depend on the JIT crate in its runtime graph -- the factory is a DEV-dep
//   edge, exactly as `tests/jit_reload_invalidation.rs` uses it). Without the
//   feature the registration line is compiled out, so BOTH phases run the
//   interpreter and the `/interp` vs `/jit` ratio is ~1x -- the default build is
//   a COMPILE check only. The real A/B needs the feature build:
//
//       cargo bench -p dreamvm --features unsafe-jit --bench jit_call_paths
//
//   The OTP C-BEAM comparison for these same workloads lives in
//   `scripts/perf-throughput.sh` (the DREAM-vs-OTP ratio that feeds the
//   compute-microbench table in `docs/perf/status.md`). Full runbook +
//   quiet-host command list: `docs/perf/quiet-host-measurement.md`.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group, criterion_main};
use dreamvm::Vm;
use dreamvm_term::Term;

// ---------------------------------------------------------------------------
// Vm setup (outside the timed region). One Vm per workload; both the interp and
// the JIT phase reuse the same loaded Vm (the JIT hook is registered
// process-wide, so a Vm built before registration still JITs once it fires).
// ---------------------------------------------------------------------------

fn build_recursion_vm() -> Vm {
    let mut vm = Vm::new();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("fib"))
        .expect("fib.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("rec_mutual"))
        .expect("rec_mutual.beam must load");
    vm
}

fn build_tailchain_vm() -> Vm {
    let mut vm = Vm::new();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("jit_tailchain"))
        .expect("jit_tailchain.beam must load");
    vm
}

fn build_callext_vm() -> Vm {
    let mut vm = Vm::new();
    // Both halves: run/2 (module A) makes a cross-module call_ext into add/2
    // (module B). Vm::call seeds the cross-module resolution table from the
    // loaded modules, so loading both is sufficient.
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("jit_callext_a"))
        .expect("jit_callext_a.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("jit_callext_b"))
        .expect("jit_callext_b.beam must load");
    vm
}

// ---------------------------------------------------------------------------
// Per-workload benches. `mode` is the group-id suffix ("interp" / "jit").
// ---------------------------------------------------------------------------

fn bench_recursion(c: &mut Criterion, mode: &str, vm: &Vm) {
    let mut group = c.benchmark_group(format!("jit_recursion/{mode}"));

    // Self-recursion (fib): sizes kept moderate so the exponential call volume
    // stays in fixnum range and the bench wall-time is bounded.
    for &(n, label) in &[(30_i64, "fib_n30"), (32, "fib_n32")] {
        let arg = Term::from(n);
        group.bench_with_input(BenchmarkId::new("fib", label), label, |b, _| {
            b.iter_batched(
                || (),
                |_| {
                    let r = vm
                        .call(black_box("fib"), black_box("fib"), black_box(slice(&arg)))
                        .expect("fib:fib/1 must not fail");
                    black_box(r);
                },
                BatchSize::SmallInput,
            );
        });
    }

    // Mutual recursion (ev/od): deep NON-tail SCC. ev(N) = N; the depth is N, so
    // n4000 exercises the burst-unwind/resume cadence many times.
    for &(n, label) in &[(1_000_i64, "ev_n1000"), (4_000, "ev_n4000")] {
        let arg = Term::from(n);
        group.bench_with_input(BenchmarkId::new("mutual_ev", label), label, |b, _| {
            b.iter_batched(
                || (),
                |_| {
                    let r = vm
                        .call(
                            black_box("rec_mutual"),
                            black_box("ev"),
                            black_box(slice(&arg)),
                        )
                        .expect("rec_mutual:ev/1 must not fail");
                    black_box(r);
                },
                BatchSize::SmallInput,
            );
        });
    }

    group.finish();
}

fn bench_tailchain(c: &mut Criterion, mode: &str, vm: &Vm) {
    let mut group = c.benchmark_group(format!("jit_tailchain/{mode}"));

    for &(n, label) in &[(100_000_i64, "n100k"), (1_000_000, "n1m")] {
        let arg = Term::from(n);
        group.bench_with_input(BenchmarkId::new("run", label), label, |b, _| {
            b.iter_batched(
                || (),
                |_| {
                    let r = vm
                        .call(
                            black_box("jit_tailchain"),
                            black_box("run"),
                            black_box(slice(&arg)),
                        )
                        .expect("jit_tailchain:run/1 must not fail");
                    black_box(r);
                },
                BatchSize::SmallInput,
            );
        });
    }

    group.finish();
}

fn bench_callext(c: &mut Criterion, mode: &str, vm: &Vm) {
    let mut group = c.benchmark_group(format!("jit_callext/{mode}"));

    // run(N, 0) = sum(1..N); each iteration is one cross-module call_ext.
    for &(n, label) in &[(100_000_i64, "n100k"), (1_000_000, "n1m")] {
        let args = [Term::from(n), Term::from(0_i64)];
        group.bench_with_input(BenchmarkId::new("run", label), label, |b, _| {
            b.iter_batched(
                || (),
                |_| {
                    let r = vm
                        .call(
                            black_box("jit_callext_a"),
                            black_box("run"),
                            black_box(&args),
                        )
                        .expect("jit_callext_a:run/2 must not fail");
                    black_box(r);
                },
                BatchSize::SmallInput,
            );
        });
    }

    group.finish();
}

// Single-arg slice helper (mirrors the fib bench's `slice::from_ref`).
fn slice(t: &Term) -> &[Term] {
    std::slice::from_ref(t)
}

// ---------------------------------------------------------------------------
// The A/B driver: interp phase, then register the JIT, then JIT phase.
// ---------------------------------------------------------------------------

fn bench_jit_call_paths(c: &mut Criterion) {
    let recursion_vm = build_recursion_vm();
    let tailchain_vm = build_tailchain_vm();
    let callext_vm = build_callext_vm();

    // ---- Phase 1: interpreter (no JIT factory registered) --------------------
    bench_recursion(c, "interp", &recursion_vm);
    bench_tailchain(c, "interp", &tailchain_vm);
    bench_callext(c, "interp", &callext_vm);

    // ---- Register the process-wide Cranelift leaf-JIT (permanent) ------------
    // Only under `--features unsafe-jit`; without it the JIT phase re-runs the
    // interpreter (see the header note) and the `/jit` groups are a compile
    // artefact, not a measurement.
    #[cfg(feature = "unsafe-jit")]
    dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);

    // ---- Phase 2: JIT --------------------------------------------------------
    bench_recursion(c, "jit", &recursion_vm);
    bench_tailchain(c, "jit", &tailchain_vm);
    bench_callext(c, "jit", &callext_vm);
}

criterion_group!(benches, bench_jit_call_paths);
criterion_main!(benches);
