# ADR 0020 -- Milestone arc v0.6 -> v0.9 + the v0.6 perf bar as perceptible-latency

Status: accepted (2026-06-22)

Supersedes nothing. Extends ADR 0019 (Gate-2 bar reframe) with the
multi-release scope boundaries and a sharper statement of the v0.6 perf
commitment. Relates to ADR 0007 (1.0 trigger), 0017/0018 (JIT defer),
0014 (multi-scheduler).

## Context

ADRs 0017/0018/0019 settled the Gate-2 perf question at the
*microbenchmark* level: the dispatch-dominated classes (fib,
message-saturation) are interpreter-vs-JIT comparisons and cannot reach
1.5x by any v0.6-scoped interpreter lever, so they are gated at
best-achievable-by-the-interpreter and the production commitment moved to
the Phase 0.5 realistic-application aggregate. What 0019 explicitly left
"reserved for Daniel" was the larger reframe-vs-rearchitect choice and the
scope boundaries between releases. This ADR closes that.

Two facts force the framing:

1. **The real-application profile already meets the bar.** The realistic
   mixed workload (HTTP `/api/work`: compute + GC + JSON + ETS) runs at
   ~0.97x C BEAM (DREAM faster); presence ~1.44x, pingpong ~1.03x,
   cold-start PASS. Every workload that FAILS the 1.5x ratio is a synthetic
   proxy that exists to *isolate* the dispatch loop by stripping away real
   work (fib = pure recursion, saturation = bounce empty messages as fast as
   possible). No real application runs those in isolation.

2. **The dispatch gap is structural and the closer is the JIT, which is a
   multi-quarter effort.** The interpreter dispatch levers are exhausted
   with evidence (move-elim, operand pre-resolution, superinstructions
   reverted via LLVM-layout regression, threaded dispatch a measured
   NO-GO -- ADR 0019). Closing the dispatch-bound classes to 1.5x needs a
   type-specializing JIT that keeps unboxed values in registers, which needs
   Term unboxing in JIT regions. That is not a v0.6-timeframe lever.

## Decision

### 1. The milestone arc (absolute scope boundaries, v0.6 -> v0.9)

Items may move between *future* releases as we learn; the invariant is the
END STATE each milestone names.

- **v0.6 -- "you can use it; give it a try; it should feel basically the
  same in every way" (usable, OTP-faithful; maybe not production yet).**
  Full OTP fidelity (every divergence we can find closed or principled-out);
  runs basically anything EXCEPT NIFs; the same executable interfaces via
  the symlinked compat-binary tree; a multi-node instance running Phoenix
  LiveView with cross-node communication + presence. Perf = the best numbers
  we can get from in-scope interpreter levers + opportunistic wins,
  documented honestly. NOT gated on matching C BEAM on dispatch
  microbenchmarks.
- **v0.7 -- the performance + native-code release.** The improved
  (type-specializing) JIT; NIFs; larger perf refactorings; platform-specific
  perf (e.g. io_uring). This is where the dispatch-bound ratios get closed.
- **v0.8 -- Erlang <-> Rust compatibility.** Rust-side support libraries for
  writing Rust that plays nice with the BEAM: call Elixir from Rust and vice
  versa, with full BEAM-feature support.
- **v0.9 -- extended functionality beyond the BEAM.**

### 2. The v0.6 perf bar is PERCEPTIBLE LATENCY on real interactions, not a throughput ratio

v0.6's perf commitment is **"no human-perceptible regression on real
interactions"**: the p99 of real request/message round-trips stays in the
same order of magnitude as C BEAM and below human-perception thresholds,
measured on the Phase 0.5 realistic-application rig. The dispatch-isolating
synthetic proxies (fib, sieve, max-rate saturation, ring) are DEMOTED from
gates to tracked DIAGNOSTICS with documented ratios + a trajectory. This is
defensible, not a dodge: the oracle is BeamAsm (a JIT), the dispatch-bound
bar is interpreter-vs-JIT, and the real application profile already passes.

### 3. The fidelity / perf dividing line

Some defects look like perf but are FIDELITY, and FIDELITY stays in v0.6:

- **In v0.6 (fidelity):** scheduling / ordering / latency-CORRECTNESS gaps --
  e.g. the newly-spawned-process starvation tail (a freshly-runnable process
  occasionally not scheduled within ~30ms when the run queue is ~200 deep,
  ~1/200; OTP never does this), mailbox ordering, monitor/signal timing,
  GC-pause-induced latency spikes. These are "DREAM does a thing OTP never
  does" -- they violate "feels the same" regardless of throughput.
- **In v0.7 (perf):** throughput RATIOS on dispatch-bound work.

The test: a scheduling/ordering/latency-*correctness* gap is v0.6; a
throughput *ratio* is v0.7.

### 4. The one in-scope v0.6 perf lever to resolve: the state-residency dispatch experiment

> **OUTCOME (2026-06-22): RESOLVED -- landed.** asm confirmed the per-iteration
> reload; `ip`/`fcalls` hoisted into register-resident loop-locals (writeback at
> boundaries via an inlined bridge) gave a quiesced-A/B ~5% win on tight dispatch
> loops (fib28 -4.8%, list-walk -5.3%) with no regression (ring flat, gen_server
> within variance). Banked for v0.7: x-registers stayed pointer-resident (a
> `&mut self` borrow conflict) -- the next state-residency lever -- and the
> remaining large dispatch gap is the JIT's to close. Gate-5 of the exit
> criterion is met.

Before declaring the interpreter out of road, run ONE more structural
experiment (the one prior levers did not attack): cache the hot interpreter
state (`ip`, `fcalls`, x-register base) in loop-local variables, write back
only at boundaries, with the hot op handlers inlined into the single loop
function -- making the state register-resident the way LuaJIT/CPython keep
PC/SP/reg-base. Prior levers attacked the dispatch MECHANISM (superinstructions,
threaded dispatch); none attacked state RESIDENCY. Run it with discipline:
wall-clock interleaved A/B (never dispatch counts -- superinstructions cut
count 9% and regressed wall-clock 8-19%), time-boxed, revert-on-regress,
bank the result either way. A proven-negative converts "the JIT is the
answer" into an evidence-backed v0.7 mandate. Take opportunistic in-scope
wins alongside (sound exact-X-register rootset reclaim, batched
reduction/`should_yield`, branch-free immediate fast path).

### 5. The v0.6 exit criterion

v0.6 ships when:

1. The OTP-parity backlog is empty -- every differential divergence we find
   is closed or principled-out.
2. The multi-node Phoenix-LiveView-with-cross-node-presence demo is the clean
   headline acceptance.
3. The symlinked executable interfaces are drop-in.
4. No open fidelity regressions (scheduling / ordering / latency-correctness).
5. The state-residency experiment is resolved one way or the other and perf
   is documented honestly.

Perf numbers are a REPORT, not a gate. Consequence: the standing
differential-parity sweep IS the v0.6 critical path.

## Consequences

- The CLAUDE.md "production-grade" framing for v0.6 is read as
  OTP-fidelity + real-application latency parity, NOT microbenchmark
  throughput parity. The literal benchmark-closing moves to v0.7.
- JIT, NIFs, and io_uring move from "1.x / post-v0.6, undated" to v0.7
  explicitly. The JIT correctness obligations (reduction accounting,
  `BifReturn::Trap` shim correctness) remain v0.6-IN -- they are correctness,
  not perf.
- v0.7's NIF native-call ABI and v0.8's Rust<->BEAM interop are designed as
  ONE native-call + native-process boundary (aligned with the existing
  "native Rust processes" additive seam), not two -- so the NIF ABI is built
  once with the v0.8 ergonomic interop as its known consumer.
- The marginal v0.6 distribution-throughput number (~1.45-1.6x small-msg,
  async-round-trip-machinery-bound) is acceptable in v0.6; io_uring (v0.7) is
  its named fix.
- The Phase 0.5 aggregate gate is retained but its verdict is the
  perceptible-latency framing of decision 2, with a hard anti-cliff only on
  REAL message patterns (PubSub fan-out, GenServer) at realistic volumes --
  not on the synthetic max-rate proxies.
