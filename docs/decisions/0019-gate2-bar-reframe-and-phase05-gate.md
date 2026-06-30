# 0019: Gate-2 perf-bar reframe -- per-class floor + application-aggregate gate

Status: Accepted
Date: 2026-06-19

Amends ADR 0017 and ADR 0018 (both still in effect; all three apply).

> Note (2026-06-30): the "Phase 0.5" aggregate gate this ADR introduced is now
> called the **application-latency** rig/gate (the "Phase 0.5" marker was shed --
> it read like a version). Scripts: `scripts/perf-app-latency.sh` +
> `perf_app_latency_verdict.py`. Home: `docs/perf/`. The v0.6 "within 1.5x" bar
> here is superseded for v0.7 by ADR 0023 (parity-or-best-safe-Rust). This ADR
> body is left as the point-in-time record; the term mapping lives here.

## Context

ADR 0017 deferred JIT Tier 2 out of the v0.6 critical path; ADR 0018
re-adjudicated the trigger and carved `fibonacci` out of the 1.5x bar as
best-achievable-by-the-interpreter. Both left two things unresolved: the
*aggregate* 1.5x commitment across the application workloads stayed
nominally intact, and the larger reframe-vs-rearchitect choice was
"reserved for Daniel." Two facts now force a clean bar-level adjudication.

1. **The oracle is JIT-compiled, and this was never confirmed when the
   1.5x-per-workload bar was written.** OTP 29's default build on
   amd64-Linux ships BeamAsm: `~/github/erlang/otp/erts/configure.ac`
   sets `enable_jit=auto` and the arch switch resolves amd64-Linux (C++17
   present) to `enable_jit=yes` with no opt-in step. The pinned `mise`
   `erl` (OTP 29.0.1) confirms it at runtime: `emu_flavor=jit`,
   `emu_type=opt`. So every perf-bar ratio compares DREAM's safe-Rust
   *switch* interpreter against a copy-patch-JIT C BEAM whose own
   interpreter baseline is already computed-goto threaded code
   (`erts/emulator/beam/beam_emu.c`, `Goto(Rel) = goto *(void*)...`).
   BeamAsm itself is only a ~2x average amplifier (up to ~4x
   compute-bound, ~1x message-bound; OTP's own `BeamAsm.md`); it is not
   the source of C BEAM's speed -- the threaded-code interpreter beneath
   it is. The dispatch-dominated 1.5x targets therefore compare an
   interpreter to a JIT, and are structurally unreachable by any
   v0.6-scoped interpreter lever: switch->threaded dispatch is a measured
   NO-GO / regression on DREAM's pointer-resident `Dispatcher` shape
   (`docs/design/threaded-dispatch-feasibility.md`), and DREAM's own
   eventual JIT's ~2x-4x ceiling cannot close a ~26x-46x gap (ADR 0018
   Ground 2). This is not new pessimism; it is the same conclusion ADRs
   0013/0017/0018 and the feasibility doc reached, now with the
   interpreter-vs-JIT root named explicitly.

2. **The application aggregate is unvalidated.** What we actually have for
   the "the real gate is application workloads, not fib" claim is a
   *passing* latency-bound ping/pong floor plus *failing* dispatch-isolating
   synthetic proxies (Phoenix saturation ~26x at matched `+S 1`, fan-out
   ~2.3x). No realistic mixed application -- compute + IO + messaging + GC
   under parallel load -- has been measured against the BeamAsm oracle. The
   honest position is that we do not yet *know* whether v0.6's perf is
   production-grade, because we have not measured the thing the reframed bar
   commits to.

## Decision

1. **The v0.6 Gate-2 bar is per-workload-class, with the
   dispatch-dominated classes gated at best-achievable-by-the-in-scope-
   interpreter, not 1.5x.** This generalizes ADR 0018's fib floor: the
   pure-dispatch microbenches (fib) AND message-saturation throughput are
   documented at the safe-Rust-switch-interpreter-vs-threaded-code-JIT
   structural floor. The deviation is flagged loud (the BEAM-compat
   "never silent" discipline applied to performance), never hidden behind
   a softened number.

2. **The production-grade v0.6 perf commitment is a realistic
   mixed-application aggregate within ~1.5x of BeamAsm C BEAM, measured by
   Phase 0.5.** A representative Phoenix/OTP app (compute + IO + messaging +
   GC) under matched-`+S` parallel load on a quiesced host, with per-workload
   attribution against OTP 29.0.1 (portable in-VM
   `scheduler_wall_time`/GC/reduction counters, sampled identically on both
   VMs; an OS flamegraph is an opt-in confirmation where the host has `perf`),
   is the **release gate**. Within ~1.5x
   aggregate => Gate-2 met for v0.6. Beyond ~1.5x => the attribution names
   the dominant lever (dispatch vs scheduler vs mailbox vs GC) on a real
   app rather than a microbench, and *that* evidence re-arms the
   substrate-vs-JIT decision. The reframe in decision 1 is legitimate only
   because it is paired with this harder-to-game aggregate measurement;
   reframing without it would be bar-loosening, which `performance-bar.md`
   forbids.

3. **The Cranelift JIT is the named 1.x ceiling-raiser, NOT a v0.6
   commitment.** The ~2x-4x arithmetic forecloses it as the v0.6 mechanism
   (it closes a small fraction of the dispatch gap) and it is a
   multi-quarter effort against a v0.6 milestone. The JIT *correctness*
   items (reduction accounting / anti-spin, ADR 0017) stay v0.6-IN. JIT
   *readiness* widening (`dreamvm-jit-cranelift.md` leaf-opcode steps) is
   opportunistic investment, not Gate-2 work, and must not be sold as such.

4. **Interpreter dispatch-encoding / IR rework is closed as a v0.6 lever.**
   Move-elimination is CLOSED (erlc SSA already coalesces), operand
   pre-resolution is DONE, superinstructions were MEASURED and REVERTED
   (regressed fib via LLVM layout perturbation -- the C12-C16 ceiling), and
   threaded dispatch is a measured regression. Only narrow squeezes remain
   (sound exact-X-register rootset reclaiming the ~19% sieve lever, batched
   reduction/`should_yield` checks, branch-free immediate fast path) --
   residual-narrowing, pulled opportunistically behind parity, never
   bar-closing.

## Consequences

- Phase 0.5 becomes a hard v0.6 release-readiness gate (it was a backlog
  "may dissolve the problem" note). It is promoted into `# v0.6-IN`.
- The Phase-0.5 prerequisites named in the original analysis (the
  Phoenix.Tracker map-comprehension crash and the multi-scheduler N>1
  WS-serving defect) were both subsequently root-caused and fixed; Phase 0
  is therefore substantially met. The owed step is to *verify* those hold
  and stand up the realistic mixed-load rig, not to re-fix them.
- `performance-bar.md` workload-class-1 (the aggregate app gate) and
  class-2 (the dispatch-dominated floor) get the per-class reframe.
- ADR 0017 and ADR 0018 are unchanged in substance; this ADR supplies the
  bar-level adjudication they deferred.

## Alternatives considered

- **(a) Reframe and move on, no gate.** Rejected: loosening the bar to
  flatter DREAM is the exact anti-pattern `performance-bar.md` forbids.
  The reframe is only sound when paired with the Phase-0.5 aggregate gate.
- **(b) Commit the JIT for v0.6.** Rejected: the arithmetic forecloses it
  (ADR 0018 Ground 2) and it optimizes the wrong layer at the wrong time
  on a multi-quarter timeline. JIT is genuinely the eventual ceiling-
  raiser -- for 1.x.
- **(c) Interpreter dispatch-encoding / IR rework.** Rejected: measured
  exhausted (decision 4). Further pursuit is premature optimization against
  a known LLVM-codegen ceiling.

## Cross-references

ADR 0013 (narrow Term), ADR 0017 (JIT Tier 2 scope), ADR 0018 (trigger
re-evaluation); `docs/design/threaded-dispatch-feasibility.md`;
`docs/perf/status.md`;
`docs/stewardship/performance-bar.md`;
`docs/crates/dreamvm-interp.md` "Gate-2 dispatch performance";
`~/github/erlang/otp/erts/emulator/beam/beam_emu.c`;
`~/github/erlang/otp/erts/emulator/internal_doc/BeamAsm.md`;
`~/github/erlang/otp/erts/configure.ac`; live oracle `emu_flavor=jit`.
