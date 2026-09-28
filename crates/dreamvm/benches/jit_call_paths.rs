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
//   2. `tailchain` -- `jit_tailchain:run/1`, a 2-function TAIL CYCLE (`ping`
//        tail-calls `pong`, `pong` tail-calls `ping`). This is the mutual-tail-
//        recursion workload (the `tailchain` perf-parity ledger row). The
//        `ping`/`pong` pair batch-compiles as a recursion SCC whose
//        inter-member edges are `CallOnly` (the tail-call-cycle increment);
//        before that increment it ran entirely in the interpreter. `run/1`
//        itself tail-calls into `ping` (it stays interpreter-only -- its tail
//        target's tree is cyclic -- but the interpreter's `op_call_only` routes
//        `ping` into the JIT hook, so the cycle runs native). Activation is
//        pinned by `tests/jit_tailchain_activation.rs`. Distinct from the S3b
//        SELF-tail loop.
//   3. `callext` -- `jit_callext_a:run/2`, a self-tail loop whose body makes one
//        CROSS-MODULE `call_ext` into `jit_callext_b:add/2` per iteration.
//        Isolates the S7 cross-module CallExt DEOPT path: a recursion-mode body
//        cannot coexist with a CallExt, so this loop compiles its self-tail
//        driver but each cross-module `add/2` call unwinds to the interpreter.
//        The delta is ~flat; this leg quantifies WHERE the boundary sits for the
//        loop-shape workload that CANNOT native-lower.
//   4. `callext_native` -- `jit_callext_native_drv:run/1`, a self-tail driver
//        loop that calls `jit_callext_native_a:hot/1` (cross-module) each
//        iteration. `hot/1` is an ACYCLIC head making K=4 cross-module `call_ext`s
//        into `jit_callext_b:add/2` per invocation; the driver stays on the
//        interpreter (its recursion-mode body + its own CallExt to hot cannot
//        coexist), but each `op_call_ext` into `hot/1` goes through
//        `try_jit_ext_leaf`, so hot runs natively with its 4 native cross-module
//        calls to b:add. THIS leg is the native cross-module CallExt lowering
//        (P1/P2) workload -- the delta between the interp-phase (hot runs
//        interpreted) and the jit-phase (hot runs natively) is the per-hot-
//        invocation native cross-module dispatch cost. Activation (the caller
//        actually native-lowered its CallExt sites) is pinned end-to-end by
//        `crates/dreamvm/tests/jit_callext_reload.rs`.
//   5. `slotcall` -- `jit_slot_drv:run/1`, the Gate-2 A0 dispatch-slot
//        workload: the same driver shape as `callext_native`, but the callee
//        (`jit_slot_callee:mix/2`) is a REAL multi-op leaf past the
//        `ExtRawFixnumOp` summary, so each of hot/1's K=4 sites is a genuine
//        own-frame call -- epoch guard + slot load + `call_indirect`.
//        Activation is pinned by
//        `crates/dreamvm/tests/jit_slot_dispatch_activation.rs`.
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
use dreamvm::{OwnedTerm, Vm};
use erly_etf::Term as EtfTerm;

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

fn build_callext_native_vm() -> Vm {
    let mut vm = Vm::new();
    // The driver (self-tail loop calling a:hot cross-module), the acyclic caller
    // head (hot/1 makes K=4 native cross-module CallExts to b:add), and the leaf
    // callee (b:add/2). Vm::call seeds the cross-module resolution table from
    // the loaded modules.
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
        "jit_callext_native_drv",
    ))
    .expect("jit_callext_native_drv.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("jit_callext_native_a"))
        .expect("jit_callext_native_a.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("jit_callext_b"))
        .expect("jit_callext_b.beam must load");
    vm
}

fn build_slotcall_vm() -> Vm {
    let mut vm = Vm::new();
    // The Gate-2 A0 dispatch-slot workload: a self-tail driver calling
    // `jit_slot_caller:hot/1` cross-module each iteration; hot makes K=4
    // cross-module calls into `jit_slot_callee:mix/2` -- a REAL, non-inlinable,
    // non-raw-fixnum leaf entered through its own native frame. Each site is
    // an epoch guard + slot-entry load + `call_indirect`. The interp phase is
    // the caller-stays-interpreted baseline (the whole-region-deoptimization
    // comparison arm of the A0 checkpoint -- what a non-lowerable boundary
    // falls back to). Activation is pinned by
    // `crates/dreamvm/tests/jit_slot_dispatch_activation.rs`.
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("jit_slot_drv"))
        .expect("jit_slot_drv.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("jit_slot_caller"))
        .expect("jit_slot_caller.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("jit_slot_callee"))
        .expect("jit_slot_callee.beam must load");
    vm
}

fn build_callext_bif_vm() -> (Vm, OwnedTerm) {
    let mut vm = Vm::new();
    // `callext_bif_loop:run/2` is a self-tail loop whose body makes one
    // `call_ext erlang:++/2` (a BIF, NOT a gc_bif) per iteration. This is the
    // workload that exercises the per-call BIF-resolution path the
    // `ExtFunc::bif_ref` cache targets: unlike the user-module `callext` leg
    // (which falls through the static table), here `bif_table.lookup` would HIT
    // and (pre-cache) allocate two Strings + probe the HashMap every iteration.
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("callext_bif_loop"))
        .expect("callext_bif_loop.beam must load");
    // The zero-iteration fixture arm returns Acc unchanged. Build its [0]
    // argument once outside both measured phases through the selected ETF
    // entry, then reuse the owned result in each ordinary Vm::call iteration.
    let singleton_zero = EtfTerm::List {
        elements: vec![EtfTerm::SmallInteger(0)],
        tail: Box::new(EtfTerm::Nil),
    };
    let accumulator = vm
        .run_scheduled_etf(
            "callext_bif_loop",
            "run",
            &[EtfTerm::SmallInteger(0), singleton_zero.clone()],
        )
        .expect("zero-iteration fixture returns its accumulator");
    assert_eq!(
        dreamvm_etf::owned_to_etf(accumulator.clone()).expect("portable accumulator"),
        singleton_zero,
        "zero-iteration fixture must preserve the single-cell list workload",
    );
    (vm, accumulator)
}

// ---------------------------------------------------------------------------
// Per-workload benches. `mode` is the group-id suffix ("interp" / "jit").
// ---------------------------------------------------------------------------

fn bench_recursion(c: &mut Criterion, mode: &str, vm: &Vm) {
    let mut group = c.benchmark_group(format!("jit_recursion/{mode}"));

    // Self-recursion (fib): sizes kept moderate so the exponential call volume
    // stays in fixnum range and the bench wall-time is bounded.
    for &(n, label) in &[(30_i64, "fib_n30"), (32, "fib_n32")] {
        let arg = OwnedTerm::portable_small(n).expect("fib input is a portable small integer");
        group.bench_with_input(BenchmarkId::new("fib", label), label, |b, _| {
            b.iter_batched(
                || (),
                |_| {
                    let r = vm
                        .call(black_box("fib"), black_box("fib"), black_box(slice(&arg)))
                        .expect("fib:fib/1 must not fail");
                    let _ = black_box(r);
                },
                BatchSize::SmallInput,
            );
        });
    }

    // Mutual recursion (ev/od): deep NON-tail SCC. ev(N) = N; the depth is N, so
    // n4000 exercises the burst-unwind/resume cadence many times.
    for &(n, label) in &[(1_000_i64, "ev_n1000"), (4_000, "ev_n4000")] {
        let arg = OwnedTerm::portable_small(n).expect("mutual recursion input is portable small");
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
                    let _ = black_box(r);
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
        let arg = OwnedTerm::portable_small(n).expect("tailchain input is portable small");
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
                    let _ = black_box(r);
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
        let args = [
            OwnedTerm::portable_small(n).expect("callext input is portable small"),
            OwnedTerm::portable_small(0).expect("callext accumulator is portable small"),
        ];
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
                    let _ = black_box(r);
                },
                BatchSize::SmallInput,
            );
        });
    }

    group.finish();
}

fn bench_callext_native(c: &mut Criterion, mode: &str, vm: &Vm) {
    let mut group = c.benchmark_group(format!("jit_callext_native/{mode}"));

    // run(N) loops N times; each iteration native-calls hot/1 which makes K=4
    // cross-module CallExts to b:add/2. N sweeps the per-invocation native
    // cross-module dispatch cost.
    for &(n, label) in &[(100_000_i64, "n100k"), (1_000_000, "n1m")] {
        let arg = OwnedTerm::portable_small(n).expect("native callext input is portable small");
        group.bench_with_input(BenchmarkId::new("run", label), label, |b, _| {
            b.iter_batched(
                || (),
                |_| {
                    let r = vm
                        .call(
                            black_box("jit_callext_native_drv"),
                            black_box("run"),
                            black_box(slice(&arg)),
                        )
                        .expect("jit_callext_native_drv:run/1 must not fail");
                    let _ = black_box(r);
                },
                BatchSize::SmallInput,
            );
        });
    }

    group.finish();
}

fn bench_slotcall(c: &mut Criterion, mode: &str, vm: &Vm) {
    let mut group = c.benchmark_group(format!("jit_slotcall/{mode}"));

    // run(N) loops N times; each iteration cross-module-calls hot/1, which
    // makes K=4 slot-resolved calls into the real leaf mix/2. N sweeps the
    // per-invocation dispatch cost.
    for &(n, label) in &[(100_000_i64, "n100k"), (1_000_000, "n1m")] {
        let arg = OwnedTerm::portable_small(n).expect("slotcall input is portable small");
        group.bench_with_input(BenchmarkId::new("run", label), label, |b, _| {
            b.iter_batched(
                || (),
                |_| {
                    let r = vm
                        .call(
                            black_box("jit_slot_drv"),
                            black_box("run"),
                            black_box(slice(&arg)),
                        )
                        .expect("jit_slot_drv:run/1 must not fail");
                    let _ = black_box(r);
                },
                BatchSize::SmallInput,
            );
        });
    }

    group.finish();
}

fn bench_callext_bif(c: &mut Criterion, mode: &str, vm: &Vm, accumulator: &OwnedTerm) {
    let mut group = c.benchmark_group(format!("jit_callext_bif/{mode}"));

    // run(N, [0]) loops N times; each iteration is one `call_ext erlang:++/2`
    // (a BIF resolved through the static BifTable, the path the
    // `ExtFunc::bif_ref` cache targets). The list stays single-cell
    // (`Acc ++ []` is identity), so the per-iteration cost is dominated by the
    // call_ext BIF-resolution + the trivial `++` body, not list work.
    for &(n, label) in &[(100_000_i64, "n100k"), (1_000_000, "n1m")] {
        let args = [
            OwnedTerm::portable_small(n).expect("BIF loop count is portable small"),
            accumulator.clone(),
        ];
        group.bench_with_input(BenchmarkId::new("run", label), label, |b, _| {
            b.iter_batched(
                || (),
                |_| {
                    let r = vm
                        .call(
                            black_box("callext_bif_loop"),
                            black_box("run"),
                            black_box(&args),
                        )
                        .expect("callext_bif_loop:run/2 must not fail");
                    let _ = black_box(r);
                },
                BatchSize::SmallInput,
            );
        });
    }

    group.finish();
}

// Single-arg slice helper (mirrors the fib bench's `slice::from_ref`).
fn slice(t: &OwnedTerm) -> &[OwnedTerm] {
    std::slice::from_ref(t)
}

// ---------------------------------------------------------------------------
// The A/B driver: interp phase, then register the JIT, then JIT phase.
// ---------------------------------------------------------------------------

fn bench_jit_call_paths(c: &mut Criterion) {
    let recursion_vm = build_recursion_vm();
    let tailchain_vm = build_tailchain_vm();
    let callext_vm = build_callext_vm();
    let callext_native_vm = build_callext_native_vm();
    let slotcall_vm = build_slotcall_vm();
    let (callext_bif_vm, callext_bif_accumulator) = build_callext_bif_vm();

    // ---- Phase 1: interpreter (no JIT factory registered) --------------------
    bench_recursion(c, "interp", &recursion_vm);
    bench_tailchain(c, "interp", &tailchain_vm);
    bench_callext(c, "interp", &callext_vm);
    bench_callext_native(c, "interp", &callext_native_vm);
    bench_slotcall(c, "interp", &slotcall_vm);
    bench_callext_bif(c, "interp", &callext_bif_vm, &callext_bif_accumulator);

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
    bench_callext_native(c, "jit", &callext_native_vm);
    bench_slotcall(c, "jit", &slotcall_vm);
    bench_callext_bif(c, "jit", &callext_bif_vm, &callext_bif_accumulator);
}

criterion_group!(benches, bench_jit_call_paths);
criterion_main!(benches);
