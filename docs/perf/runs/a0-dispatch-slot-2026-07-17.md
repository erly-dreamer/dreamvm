# Gate-2 A0 checkpoint, versioned dispatch slots: measurement + corpus verdict

For affinity examples, set and export `WORK_CPU` to one allowed logical CPU
and `WORK_CPUS` to the required set of distinct cores, chosen from verified
local CPU topology. Keep work and orchestration cores separate.

2026-07-17, agent lane (pool slot 4). The A0 increment of
`docs/design/archive/gate2-jit-program.md`: one versioned per-MFA dispatch slot, one
interpreter trampoline, one hot compiled caller over a real non-inlinable
callee through its own frame, reload/purge correctness, and this interleaved
performance + corpus-coverage verdict.

## What was built (ABI/slot design decisions)

- **Slot**: `DispatchSlot { entry: AtomicU64, generation: AtomicU64 }`,
  `repr(C)`, entry at offset 0. Address-stable, owned by a `DispatchTable`
  inside the per-hook `JitCache`; slots are created on first reference and
  NEVER removed, only reset: generated code bakes slot addresses as
  immediates, and the hook's `JITModule` machine code outlives every logical
  invalidation, so table-owns-slots-for-hook-lifetime replaces any per-caller
  retention scheme. Direct analog of BeamAsm's
  `Export.dispatch.addresses[active_code_ix]`
  (`beamasm-architecture-study.md` section 5).
- **Trampoline**: ONE process-wide `extern "C" fn(frame, ctx) -> i64` with
  the generated-function ABI, returning `JITFRAME_DEOPT` (plus a diagnostic
  hit counter). DREAM has no nested-interpreter entry from native code, so
  the JIT->interpreter route IS the caller's existing whole-region deopt:
  args restored, live interpreter re-runs the pure region and resolves the
  callee through the module table. The interpreter's own hotness path then
  compiles the callee, upgrading the slot in place: warm-order converges
  because the callee warms (threshold 8) inside the caller's deopt-demotion
  budget (16).
- **Call site**: per-site epoch guard (unchanged, it bounds the
  cross-thread reload observation window) + slot-entry load + `call_indirect`
  (the first indirect call in lowering), replacing `declare_func_in_func` +
  direct call. No per-call generation check is emitted: the hook only
  installs entries at the generation it synced to, and a caller can only be
  entered at that generation, so the epoch guard subsumes slot staleness;
  `generation` is the auditable install/reset record, asserted by tests.
- **Admission relaxation (the "one boundary")**: under the default
  `ExtDispatchMode::Slot`, `plan_ext_caller` neither defers on an uncompiled
  callee nor rejects on a non-`ext_callable` one: every plain head-level
  `CallExt`/`CallExtOnly` lowers through its slot. `ext_callable` still gates
  what is INSTALLED (callee-shape lifting is A1). Raw-fixnum ext density
  lowering and recursion-mode call-outs keep their shipped behaviour; the
  pre-A0 baked scheme survives behind `DREAM_JIT_EXT_DISPATCH=baked` STRICTLY
  as the measurement control until this verdict is adjudicated.

Correctness pinned by `crates/dreamvm-jit-cranelift/tests/dispatch_slot.rs`
(trampoline routing, in-place upgrade both call shapes, retire-to-trampoline,
generation movement across an epoch clear, baked-mode preservation), the
existing equivalence/epoch-guard suites (now running through slots), the
real-`.beam` reload integration test (`jit_callext_reload.rs`, green through
slots), and the heap-shortfall test (allocation bound across the call:
callee `JITFRAME_UNWIND` -> caller deopt, args restored, young-gen request
pending, unchanged through the slot).

## Measurement

Workload: `jit_slot_drv:run/1 5_000_000` -> `jit_slot_caller:hot/1` (K=4
cross-module sites) -> `jit_slot_callee:mix/2`, a real multi-op leaf past the
`ExtRawFixnumOp` summary, so every boundary is a genuine own-frame call
(20M crossings per run). Committed fixtures; result differentially verified
against the mise-pinned OTP 29.0.1 (`41053735360` on both VMs, and identical
across all three measured configs). The driver loop stays interpreted in
every leg by design, so the deltas below UNDERSTATE the per-boundary effect.

Host: LOADED (parallel agent lanes), hybrid P/E cores. Discipline per
`docs/perf/quiet-host-measurement.md`: `taskset -c "$WORK_CPUS"` (P-cores), perf-stat
CSV with hybrid PMU rows summed, per-binary boot-run subtracted, 7 reps
interleaved slot/baked/interp. `instructions:u` is the verdict signal
(measured spread 0.00-0.11% across reps); cycles and task-clock are COLOR
(task-clock spread up to ~11% under load, treat as smoke).

Release `dreamvm-cli`; slot/baked legs are one binary switched by
`DREAM_JIT_EXT_DISPATCH`; interp leg is the no-JIT build
(`--no-default-features --features unsafe-arena,embedded-otp,embedded-elixir`).

Medians over 7 interleaved reps, boot-subtracted:

| config | instructions:u | cycles:u (color) | task-clock ms (color) |
|---|---|---|---|
| slot (A0, default) | 3.7017e10 | 7.685e9 | 1567 |
| baked (pre-A0 native) | 3.6972e10 | 7.698e9 | 1554 |
| interp caller (current steady state at a non-lowerable boundary) | 1.3363e11 | 2.591e10 | 5235 |

Ratios (median): **slot/baked instructions 1.0012** (cycles 0.9984,
inside noise), **slot/interp instructions 0.2770** (cycles 0.2967).

Reading:

- **The slot indirection is free at measurement precision.** +0.12%
  instructions (~2.25 extra instructions per boundary crossing: the slot
  load + indirect call vs a direct call) and cycles a wash. Replacing the
  baked scheme costs the already-native path nothing.
- **Staying native through the slot beats the current fallback by ~3.6x
  instructions (~3.4x cycles) on this workload**, driver dilution included. The "current whole-region deoptimization at the call site" steady state
  for a boundary the baked scheme cannot lower is a fully interpreted
  caller (Defer retries exhaust, then interpreter_only); the transient A0
  alternative (compiled caller trampoline-deopting while the callee warms)
  is bounded by the existing demotion backstop and converges to
  native-native within at most 16 caller runs.
- Wall-clock leg (criterion `jit_slotcall` group), SMOKE color only on the
  load-contended host: interp -> jit(slot) 162.9ms -> 60.6ms at n100k
  (2.7x) and 1.390s -> 410.9ms at n1m (3.4x), consistent with the cycle
  ratio. A quiet-host wall confirmation can be re-run from the committed
  harness
  (`cargo bench -p dreamvm --features unsafe-jit --bench jit_call_paths -- "jit_slotcall/"`).

## Corpus coverage (the Mix compiler corpus)

The "Mix compiler corpus" had no static definition, so this run instantiated
it faithfully: the 359 modules actually LOADED during an app-only
`mix compile` of the committed `plug_bandit` fixture (oracle toolchain,
offline; captured via `mix run -e ':code.all_loaded()'` after a forced app
recompile; composition: elixir 103, kernel 50, stdlib 49, mix 46, compiler
43, ssl 23, inets 11, plug 6, logger 4, app 2, crypto 1). 354 of them
disassemble; `scripts/perf-rigs/admission_corpus_analyze.escript` (unchanged)
ran over that set:

- 23,347 functions, 4,278 body-recursive; accepted today 536 (12.5%).
- `ext_call` is the top blocker: PRIMARY for 51.5% of the 3,742 rejected
  (58.4% by weight), PRESENT in 81.5%.
- **Marginal unlock (functions whose ONLY blocker is `ext_call`): 185
  (weight 29,560)**, i.e. admitted body-recursive 536 -> 721 (+34.5%
  relative) when exactly this boundary is relaxed. 125 of the 185 sit in
  the hot pipeline modules (erl_lint 38, lists 9, sofs 8,
  beam_core_to_ssa 8, beam_ssa_pre_codegen 7, sys_core_fold 5, compile 5,
  ...).

Caveat stated plainly: the analyzer models RECURSION admission, while A0
itself lowers only head-level acyclic ext callers. The 185 is the static
what-if for the boundary CLASS: realizing it requires A1/A2 to carry the
slot into recursion-mode bodies, which is exactly what those increments are
sequenced to do on top of this foundation. The top-20 hottest rejected
functions remain multi-blocked (ext_call + yreg + exceptions + trim
together); no single class admits them.

## Verdict on the A0 gate

**PROCEED.** Both proceed conditions of the program doc hold independently:

1. keeping the caller native materially beats region deoptimization
   (3.6x instructions on the checkpoint workload, decisive under the
   counter discipline even on a loaded host); and
2. the relaxed boundary unlocks real coverage (185 Mix-corpus functions
   sole-blocked on it; the class is primary for half the rejected set), at
   zero measured cost to the already-native path.

Adjudication owed on top of this verdict: delete the `Baked` mode (and the
`DREAM_JIT_EXT_DISPATCH` knob) once A1 work starts: it exists only as this
measurement's control arm; simplicity says the losing variant goes.

## Known issue surfaced (pre-existing, not from this change)

`cargo bench -p dreamvm --features unsafe-jit --bench jit_call_paths -- --test`
panics on the `jit_callext/jit` leg with
`CallError(Yielded { resume_ip: 19 })`: reproduced bit-for-bit with MAIN's
JIT crate and MAIN's bench, and in both dispatch modes. The compiled
`jit_callext_a:run/2` self-tail loop's yield outcome is not resumable at the
`Vm::call` seam (the CLI daemon path runs the same loop natively end-to-end
per `perf-throughput.sh`; this is the boot-eval-vs-daemon seam split). The
Part A quiet-host runbook is unusable for that leg until it is fixed; all
other legs, including the new `jit_slotcall`, pass.
