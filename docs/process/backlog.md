# DREAM backlog

This is the durable queue for unfinished DREAM work. [plan.md](plan.md) names
the current direction, and the [roadmap](../design/roadmap.md) describes the
milestone outcomes. Remove an entry when it is complete; Git history and the
owning design or scope document preserve the result.

The current focused programs have bounded sequencing and completion gates
under [`docs/plans/`](../plans/). Keep this backlog for work outside those
plans, and link rather than copy a focused plan when the same item appears in a
milestone queue.

Use the narrowest owner for new work:

- Put crate-local work in the crate's `docs/crates/<name>.md` deferred section.
- Put cross-cutting bugs and decided features here.
- Put unresolved design questions in `plan.md` until they are decided.
- Put durable architecture decisions in an ADR.

A new difference from the pinned OTP behavior is a bug to fix immediately, not
ordinary backlog work. Run `cargo xtask bif-gap-sweep` after an OTP bump and
keep the standard-OTP-success/DREAM-failure count at zero. Coverage includes
runtime behavior and the per-surface keys listed in
[the OTP bump procedure](otp-bump-procedure.md), not only exported BIF names.

## Verification status of recent pg / distribution work

- **The pg nextest quarantine is gone and the tests are green.** All six
  formerly-quarantined entries pass: three `dreamvm-bif-pg` tests, the whole
  `dreamvm-host-runtime` `tests::` module, and both cross-node ones
  (`two_dream_nodes_converge_pg_membership_over_the_wire`,
  `dynamic_node_join_and_leave_delivers_nodeup_nodedown_and_pg_converges`).
  Measured as 746/746 across `dreamvm-bif-pg`, `dreamvm-host-runtime`,
  `dreamvm-node` and `dreamvm-acceptance`, with the cross-node pair run five
  times over because both were historically intermittent.

- **Still owed: a full `just preflight` on this shape**, in this repo and in
  erly. Neither has been run since the pg substrate move, the spawn-options
  item, and the `SpawnOptList` adaptation landed. `cargo check --workspace
  --all-targets` passes in both.

## Current v0.8 priorities

v0.8 finishes Rust and BEAM interoperability, correctness at runtime
boundaries, the performance-parity program, and the test infrastructure needed
to maintain both. Public API contracts, correctness, and performance take
priority over broad packaging matrices. The release bar is the
[Rust interop release scenario](../reference/rust-sdk/acceptance.md#what-the-release-scenario-checks).

### Re-record the Elixir baselines the `import` livelock was hiding

The clean `corpus-run-all` reported 192 of 212 suites matching, 5 load
artifacts, and 20 confirmed divergences, all Elixir. They were not re-recorded
because the suites did not run to completion.

The cause is fixed. `fun M:F/A` with a variable module compiles to
`make_fun/3`, and the `call_fun` arm that dispatches it signalled autoload on
*any* unresolved target rather than only an absent module. Autoload's
"already failed" guard is keyed on the module, so a module that loads fine but
lacks the function never tripped it: signal, load, re-run, miss, signal, in a
livelock that burned a core and never raised. `elixir_import:import/6` asks a
module for its macros with `fun Ref:'__info__'/1`, and Erlang modules answer by
not having it, so **every `import :lists` in Elixir wedged the VM**. The same
arm also raised `badfun` for an absent module where OTP raises `undef`. Both
are locked by `dream_external_fun_undef_diff.rs`.

`warning_test.exs` now runs 117 cases green. The other suites blamed for the
same cause also run to completion, with ordinary divergences left to record:
`errors_test` 66/69, `parallel_compiler_test` 23/24, `impl_test` 38 green.

What remains is the recording pass itself: re-run `corpus-run-all` and regen
the divergent Elixir baselines, each non-pass classified. Do it on a binary
whose md5 is captured before the run and re-checked after -- rebuilding under a
running corpus silently invalidates it.

### Re-record the two corpus throughput benchmarks on an idle host

`socket_ttest_SUITE` and `socket_traffic_SUITE` still carry baselines written
before reasons were compared, so their symmetric failures are counted as
agreement and `corpus run` has no recorded reason to check them against. They
were held back from the reason re-record deliberately: their verdicts encode
what the host achieved inside a timetrap, and on a machine whose load ranged to
127 on 32 cores the reference column itself moved on 100 and 38 cases. A fresh
record taken under that would be noise rather than measurement. Re-record both
on an idle host, then confirm the reference column is stable across two runs
before trusting either.

### Three corpus suites stopped finishing

`efile_SUITE`, `socket_SUITE` and `shell_SUITE` now record as partial where
they previously ran to the end. `efile_SUITE` aborts on a serial re-record too,
so it is not a load artifact; the other two were not isolated and could be
either. A partial record measures nothing, so each of the three is out of
agreement and divergence counting until the abort is fixed or classified in its
`[incomplete]` table.

<a id="1-the-interop-buildout"></a>

### The interop buildout

ADR 0029 owns the architecture. Task guides live in
[`docs/reference/rust-sdk/`](../reference/rust-sdk/README.md), and detailed known limitations live in
[`known-issues.md`](../process/rust-interop-known-issues.md).

- **Same-process Rust and BEAM execution.** Implement ADR 0045 so ordinary MFA
  and fun invocation from a live native process alternates execution modes on
  that process instead of creating a companion pid. Preserve one mailbox,
  lifecycle, resident, process-local state owner, and exact cancellation
  terminal across every native home. Current helper behavior remains public
  until the activation package passes. The self-expanding
  [convergence plan](../plans/rust-beam-process-convergence.md) owns dependency
  order, evidence, findings, reprioritization, and bridge deletion.
- **Network compatibility.** Close the standard-OTP successes recorded in the
  `dreamvm-bif-inet` scope: classic socket metadata, `prim_inet:open`, modern
  `socket` registry and global-control behavior, open options, and options that
  currently report success without taking effect. Keep the differential gap
  list current.
- **Bulk-BIF continuations.** Audit operations whose pinned OTP implementation
  traps and move those with an unacceptably large single-turn bound onto the
  process-owned CPU continuation seam. Jiffy encode/decode already use that
  seam; their remaining indivisible operations and bounds are documented in
  the jiffy crate scope.
- **Runtime-boundary audit.** Keep process-home lifecycle, node monitoring,
  timers, calls, replies, and eval behind scheduler-owned effects. Audit new
  native APIs for scheduler state leaking into host tasks. In-process shutdown
  deadlines remain cooperative; hard preemption requires a process boundary.
- **Retire classic-socket test fallbacks.** Make `InetMonitorRegistry`
  construction require the VM's explicit `VmIdentityDomain`, capture that
  registry on TCP/UDP resources so every synchronous and worker-side teardown
  reports through the originating VM, then remove its standalone thread-local
  fallback. Migrate direct inet tests to install the explicit registry. In the
  same coordinated slice, migrate remaining direct inet/SSL/file tests off
  `socket_delivery::fallback_registry` and make contextless registration fail
  closed. The socket-delivery fallback cannot currently acquire production
  authority—it rejects production, external, and foreign pids—and active
  readers already capture their sender and waker, so this is surface cleanup,
  not an active privilege leak.
- **Resource budgets.** Design Rust-owned memory and scheduling limits only
  after process homes have real attribution and preemption semantics. BEAM heap
  size and reductions do not account for Tokio tasks or OS threads, and an
  in-process VM is not a hostile-tenant sandbox. Additive limits belong at the
  Rust spawn boundary, not under invented OTP `process_flag` names.
- **Distribution policy.** Multi-worker named distribution is migration-stable
  and covered by real two-worker connection, relationship, lifecycle,
  migration, and shutdown tests. The policy layer should own seeds, reconnect
  backoff, membership
  changes, rolling replacement, and application-aware migration; do not bake
  one deployment topology into the VM-local runtime. Fixed local clusters
  remain the narrow in-process composition.
- **Mixed-language assembly blockers.** Keep the checked Rust, Mix, rebar3,
  and Gleam development and embedding paths working. Defer broad production
  packaging until the VM, SDK, and performance work is settled. Later work
  includes Rust toolchain acquisition, offline Hex/package-cache policy,
  producer overrides, pinned OTP/Elixir source acquisition, and a deliberate
  runtime-content manifest. Drive virtual-resource additions from real
  application behavior.
- **Rust LiveView.** Ship a Phoenix LiveView application whose application
  code is 100% Rust, with developer experience as the acceptance bar.
  Phoenix's channels and diff engine keep running as BEAM code; the Rust
  surface is a `LiveView` trait (mount/handle_event/handle_info/render), a
  `heex!` template macro compiling to the `Phoenix.LiveView.Rendered`
  static/dynamic split at Rust compile time with TYPED assigns (a struct,
  not a map — unknown assigns fail at compile time), decoded event
  payloads, and enum-dispatched events. A DREAM-shipped generic adapter
  module proxies the behaviour callbacks to the registered Rust view, so
  the app developer writes no Elixir. Prerequisite primitive worth
  designing first because it generalizes (testing doubles, gen_event
  handlers, Ecto types): an Erlang-visible module whose functions dispatch
  to a Rust implementation — the inverse of typed imports. Scope the v0.8
  slice to a demo-grade vertical: mount, render+diff, handle_event, server
  push; components/uploads/live-navigation follow the demo's evidence.
- **Application-scale compilation.** Keep `Node::compile_and_load` small and
  ergonomic for generated Erlang modules. A real application compiler should
  consume bundle or development-overlay files, preserve source identity,
  resolve includes through the VM resource view, and load a coherent module
  set. Elixir and Gleam front ends should meet the same abstraction; do not
  grow epp, include, and dependency-graph concerns one option at a time on the
  helper.
- **Child-command policy.** Replace temporary PATH links with a per-VM resolver
  at the port-spawn boundary. Preserve ordinary OS child behavior by default;
  let embedders allow, deny, redirect, package, delegate, or clearly reject
  named commands. DREAM language entry points should resolve to the supplied
  runtime. Platforms without processes need explicit in-process providers.
- **Testing experience program.** The design search for two-sided testing
  capabilities (hermetic in-process clusters, dist fault injection, virtual
  time, per-VM code overlays, cross-boundary test hooks, deterministic
  simulation seams) is
  [`testing-experience.md`](../design/testing/testing-experience.md). First
  increments per its sequencing: the per-link fault-injection hook on the
  distribution transport (co-designed with the API contract review's
  transport trait), a per-test cluster wrapper over `LocalClusterConfig`,
  and the failure-forensics helpers that absorb the test-helper candidates
  below. The `dreamvm_test` / `DreamVM.Test` BEAM-facing veneer lands last
  in each pillar, capability-gated at VM construction.
- **Test-helper ergonomics.** Add helpers only when an external checked
  workflow demonstrates the need; these candidates fold into the testing
  experience program's forensics pillar when it starts. Candidates are:

  - a `#[dreamvm_test::differential]` attribute;
  - codec property strategies;
  - readable state snapshots and delivery assertions;
  - trace-sequence assertions after native-pid tracing stabilizes;
  - truncation-aware differential errors that retain stderr and bounded
    wait-until-dead sampling;
  - incident bundles after stitched trace enrichment is available.

  Consider a file fixture helper only if real large fixtures make `Vm::load_erl`
  and `load_ex` awkward. Prefer committed fixtures or in-VM compilation when
  exact `erlc` output is not under test.

### Performance parity

ADR 0023 keeps the ring, gen_server, sieve, Mix compile, binary parsing,
counters, ETF, socket-list, and timer residual rows active through v0.8. The
measured state of record is [`docs/perf/status.md`](../perf/status.md).
Re-measure and profile before selecting an optimization; old ratios and
proposed levers are not a current verdict. Use compiled fixtures for
micro-probes—raw `-eval` expressions mostly measure `erl_eval` overhead—and use
hardware instruction counters for regression verdicts rather than wall time
alone.

- **JIT cache invalidation is VM-global on a content-addressed cache.**
  `CraneliftLeafJit::sync_epoch` clears `compiled`, `static_entries`, both
  fallback maps, `call_counts` and `deopt_counts` and resets every dispatch slot
  whenever the VM's `CodeLoadEpoch` moves, and `dreamvm-sched` moves it on every
  module publication, including a lazy autoload of an unrelated module. The
  cache key does not need that: `CacheKey` carries `RuntimeModuleIdentity`,
  which is the SHA-256 of the complete `.beam` input, so an entry cannot be
  satisfied by any other bytes; cross-module edges are separately protected by
  the versioned dispatch slot and by `emit_ext_epoch_guard`, which is emitted
  only at external call sites, not at region entry. Measured on repeated
  `compile:forms/2`: with one `code:load_binary/3` between compiles the JIT
  costs **+66.3% instructions** against an admission-off control in the same
  binary, and without it **+2.1%** for the same admission on the same functions:
  a 31.7x difference, with 2 334 compiles of 218 functions against 639, and a
  median amortisation window of 18 native entries. The same clear also
  suppresses admission: `dreamvm elixir -e` takes 40 clears and compiles 9
  functions, because nothing can reach the hotness threshold inside a window.
  The fix is to scope invalidation to the module actually published rather than
  clearing the VM's whole cache. It is not a small change (retained text
  interacts with ADR 0042's generation bindings and the dispatch-slot
  generation) and the runtime arc's 5b switch disables generated routes before a C5
  product reopens it, so this is carried as the measured input to that product's
  own policy rather than as interim work. The threshold is explicitly *not* the
  lever: every setting that improves the churning case does so by admitting
  less, reaching the interpreter floor at 512 with zero functions compiled, and
  costs 16.0% on the same workload without the interleaved load. Record and raw
  censuses:
  `docs/perf/runs/jit-admission-and-invalidation-2026-08-19.md`.
- **The `unsafe-jit` build runs the interpreter 5 to 15% more cheaply than the
  build without the feature.** First seen on the compile probe (1 578.1 M
  against 1 714.9 M instructions per compile with `DREAM_JIT_HOTNESS` set high
  enough that nothing compiles), then confirmed as structural across eight
  workloads: `nojit` over same-binary `deny` is 1.151 on call_ext BIF, 1.116 on
  fib, 1.113 on call_ext, 1.112 on mutual recursion, 1.119 on sieve, 1.101 on
  the tail-call chain, 1.062 on gen_server and 1.055 on ring. Boot is the sole
  inversion at 0.972, which is the JIT's own startup cost appearing where it
  should. The feature is supposed to add a seam, not remove work. Two
  monomorphizations of the dispatch loop against one (the
  `run<const JIT: bool>` split) is the obvious suspect but is unattributed. Until
  it is explained, a JIT-versus-interpreter comparison drawn across the two
  binaries carries that offset in the JIT's favour. Note the consequence runs
  both ways: a same-binary admission-off control is right when isolating the
  admission decision, and wrong when pricing a real feature-off configuration,
  because it understates it. Evidence:
  `docs/perf/runs/jit-less-interval-2026-08-19.md`.
- **Lower `walk/2`-shaped `bs_start_match` as `Resume` where the compiler proves
  it is one.** Preserving OTP's `BsStartMode` distinction removed a
  resume-in-place short circuit, so a `bs_start_match` that finds a match
  context in a non-`Resume` mode now allocates a fresh context at the current
  cursor. That is about 510 instructions per execution and 52.4 M executions on
  the binary-parse row, which is 1.55x of it, present with and without the JIT.
  Recovering it means proving the mode from the compiler's own fact rather than
  re-inferring it from the register shape, which is what the old short circuit
  did. Evidence:
  `docs/perf/runs/binparse-regression-bisect-2026-08-19.md`.
- **Compiling a real dependency tree: 53x, and now measurable.** The Mix
  compile row had only synthetic inputs behind it. Giving each engine its own
  `_build` root in the ecosystem tier made a real one routine: Phoenix 1.8.9
  plus its 40 dependencies, `rebar3`-built Erlang deps included, compiles in
  **12s on C BEAM and 632s on DREAM** on an otherwise-loaded 24-core host.
  Most of DREAM's time is a small number of dependencies rather than a uniform
  slowdown — `cowlib` and `ranch` under `rebar3` alone account for roughly
  half — so the shape to profile is those, not the Elixir compiler in general.
  It completes and it is correct: all 17 baselined Phoenix files reproduce
  their committed verdicts against DREAM-compiled artifacts. Slow, not wrong.
- **List subtraction with a large right-hand side — fixed, and worth keeping as
  a method note.** The first upstream conformance suite run surfaced it:
  `lists_SUITE:subtract` took 224s on DREAM against 1.9s on C BEAM. A small
  micro-probe missed it entirely (`lists:seq(1,10000) -- lists:seq(10,9998)`
  measured 5ms against 0ms), so the operand *shape* was the whole signal:
  against a 262,144-element right-hand side, `Disjoint -- Other` measured
  1,079ms against 26ms and `Other -- Disjoint` 1,098ms against 12ms. The cause
  was entirely inside the BIF — a scan plus an O(n) `Vec::remove` per hit,
  where OTP switches to a set above a threshold. Adding the same threshold
  brings those rows to 17ms and 28ms. The lesson worth keeping: a micro-probe
  chosen for convenience can be two orders of magnitude off the shape a real
  workload hits, and the upstream suite picked the shape that mattered.

#### Structural programs

- **Gate-2 JIT.** Continue the module-level coverage program built around
  code-index-versioned per-MFA dispatch slots. The design is in
  [`gate2-jit-program.md`](../design/archive/gate2-jit-program.md), with background in
  [`beamasm-architecture-study.md`](../design/jit/beamasm-architecture-study.md)
  and [`gate2-capability-map.md`](../design/archive/gate2-capability-map.md). The
  continuation stack remains; BeamAsm does not use stack maps. A0 (the slot
  foundation) is landed and measurement-gated PROCEED
  ([run record](../perf/runs/a0-dispatch-slot-2026-07-17.md)). A1 is landed on
  main with the versioned slot as the sole external-call scheme; the baked
  measurement-control and nested baked external-dispatch machinery are
  deleted. The safe retained boundary is explicit: cross-module calls inside a
  recursion SCC member or non-member call-out stay interpreted because ext-call
  argument staging is not replay-safe. Admitting them needs a deopt path that
  preserves the call-out's inputs and remains future recursion work, not an
  unfinished baked-dispatch cleanup. A2's general tail calls remain the next
  named coverage increment; select work against current measurements and the
  concurrently owned performance program.
- **Full-corpus object-emission fallbacks.** The representative pinned-OTP
  native-text corpus leaves `beam_ssa_bool`, `cerl`, `dialyzer_utils`,
  `pubkey_cert`, `ssh_options`, and `erl_lint` at the stable
  `leaf-y-depth-join` rejection, while `leex` and `snmp_misc` reach a Cranelift
  verifier rejection. Preserve typed interpreter fallback and the raw-BEAM
  identities recorded in the
  [production-envelope evidence](../perf/runs/native-text-production-envelope-2026-08-09.md).
  Resolve each family through the ordinary compiler admission and verification
  contract. Do not make the corpus tool reinterpret a missing object as a
  physical artifact actual or weaken fail-closed object emission.
- **Process-row end state.** Follow
  [`process-row-endstate.md`](../design/scheduler/process-row-endstate.md). Both a boxed
  table and safe by-value checkout/check-in were rejected by matched message
  workloads; ring instructions rose 15.9% with checkout. Continue with small
  slot snapshots and fewer table calls, or measure a dense/indexed ownership
  representation that does not copy the lifecycle record twice per slot. Keep
  the existing `VecDeque` mailbox and fresh monitor references.
  `AwaitMailbox` and `AliasTarget::Channel` remain Rust-interop constraints.
- **Term-build arena.** Sequence the arena with the native-boundary payload
  copy work under [`term-build-arena.md`](../design/term/term-build-arena.md) and
  ADR 0028. The intended users include ETF, jiffy, message copy,
  `binary_to_term`, and other term-building BIFs. `OwnedTerm` and detached,
  `Send` ownership remain constraints.
- **Internal/external identity terminal evidence.** ADR 0040's wrapper
  foundation is complete: local identities retain one VM-lifetime
  `VmIdentityDomain`, raw codecs produce External wrappers, VM-bound decode
  internalizes only a source-erased exact-current match, and known-source
  cross-VM ingress remains External. Runtime routing uses wrappers or validated
  local keys before canonical projection, and the former distribution/BIF
  rewrite walks are gone. Finish the still-open connection-scoped retained
  state and terminal/multi-VM differential matrix. Differential-probe mutable
  identity keys in flat maps, ETS, registries, and Mnesia before choosing
  collection policy; preserve representation-independent BEAM Eq/Ord/Hash,
  the one-word `Term`, boxed-payload size guard, and same-domain hot paths.
#### Measured lanes

- Reopen the bounded CRIU/Firecracker checkpoint experiment only under the
  [checkpoint and restore research contract](../design/future/checkpoint-restore.md).
  It requires a checkpoint-aware application, lifecycle-hook ownership, stable
  artifact provenance, and an agreed host environment. Do not build a
  test-only or VM-native snapshot mechanism from an OS-image spike.
- Measure the reduction-accounting tax. The control surface is monomorphic
  scaffolding, not a shipped knob: `SchedulingPolicy` carries `SLOT_BUDGET`,
  `ALLOW_PREEMPTION`, cost multipliers, `CostModel`, and `YieldStrategy` as
  compile-time associated items, but `LatencyPolicy` is the only production
  policy and is hardcoded at the three `Pool<LatencyPolicy>` sites
  (`dreamvm-sched` beam/run_loop and the `dreamvm` facade); the
  `ThroughputPolicy`/`CooperativePolicy` names exist only in doc comments,
  and the public SDK exposes no budget or preemption control. An honest
  counting-off A/B therefore needs a second `SchedulingPolicy`
  (zero `CostModel`, `NoYield`, `ALLOW_PREEMPTION = false`, zero BIF
  multiplier) and an off-build that swaps the pool type at those sites;
  the runtime `Dispatcher::preemptible` seam gates only the yield check and
  cannot serve as the counting-off arm. If the tax is material, an
  embedder-facing policy selection is API-contract-review work — per-VM at
  the Rust boundary, with pure-BEAM code on a default VM keeping BEAM
  preemption semantics unchanged.
- Extend [`subsystem-measurements.md`](../perf/subsystem-measurements.md) with
  distribution round trips, process-exit fanout, active tracing, cold
  file/code paths, and QLC before optimizing those areas. Recheck
  [`investigate-later.md`](../perf/investigate-later.md) against current code
  and a measured row.
- Inline JIT bit-syntax field decoding; add `bs_get_tail` and
  `bs_get_binary2` admission; cover never-returning call-outs and the remaining
  `is_tuple`/`test_arity` Y-source cases. Use the current admission design and
  corpus evidence rather than old task numbers.
- Root-cause the `socket_recv_list` GC-evacuation regression. It regressed
  ~15.8x since the v0.7 cut (21.128B -> 334.674B DREAM instructions on the
  retained COUNT=50 row) on top of the known list-delivery residual; a flat
  profile puts ~29.5% in `dreamvm_gc::collector::evacuate_word` and ~6.6% in
  the arena `Region::bump`, i.e. the growing charlist is evacuated repeatedly.
  Likely a v0.8 GC-frequency or arena-accounting interaction (ADR-0028).
  Measured 2026-07-17
  ([run record](../perf/runs/subsystem-rebaseline-2026-07-17.md)); this is a
  regression, not just the standing residual below.
- Elide the redundant second charlist build when socket-list trap results resume,
  but only with a proof that the cross-process copy can be skipped safely.
- Reduce large jiffy-decode term-construction and ownership cost. The ordered
  EJSON row does not cover final `return_maps` construction; keep tiny-call
  dispatch overhead separate from parser work. See
  [`jiffy-split-2026-07-15.md`](../perf/runs/jiffy-split-2026-07-15.md).
- Reduce native-boundary payload copying: borrow contiguous iodata and adopt
  owned binary buffers where ownership permits. Sequence this with the term
  model rather than creating competing representations.
- Reduce the `$gen_call` monitor/reference lifecycle overhead, using OTP's
  `gen.erl` path as the reference. The process-row design owns the structural
  end state.
- Revisit `pending_wakeups` wake hints only after a fresh profile shows value;
  classify plain user sends separately from timers, signals, and monitors.
- Re-profile the sieve `tagged::view` share before assigning work. Earlier
  type-chunk consumers measured no benefit.
- Establish report-first throughput and conversion floors for the Rust crypto,
  jiffy, and zstd NIF replacements. Compare crypto to OTP's C NIFs, jiffy to
  OTP jiffy, and zstd to its C reference; assert zero allocations for borrowed
  conversion paths, and retain a boot-scan check. Promote gross regressions to
  gates.
- Reopen type-chunk consumers only with fresh evidence. Existing guard-elision
  work produced identical CLIF because erlc and the lattice already supplied
  the facts. See [`type-chunk-plumbing.md`](../perf/ideal/type-chunk-plumbing.md).
- Move performance attribution sampling into the live node and add an
  acceptance-tier N>1 WebSocket test that asserts zero errors at `+S32`. See
  [`meter-fix.md`](../perf/experiments/meter-fix.md).
- Revisit non-serving-port migration only when a workload triggers it. The
  serving-socket case is already covered.
- Profile per-slot `RwLock` contention under N>1 and deep-prefix selective
  receive. The latter currently uses `VecDeque::remove(i)`, unlike OTP's O(1)
  message unlink.
- Narrow conservative X-register roots only when an exact independent
  liveness source exists. A prior resume-instruction approximation omitted
  roots and caused a use-after-free. The contract is in the
  [`dreamvm-gc` scope](../crates/dreamvm-gc.md).
- Benchmark `binary:part`, `split_binary`, and repeated parsing over the landed
  checked shared-window substrate. Measure both avoided copies and the
  retained-parent memory tradeoff while keeping OTP's through-512-bit copy
  threshold and `binary:copy/1` escape exact.
- Reconfirm the process inbox hot path with
  `dreamvm-process/benches/inbox_recv.rs`; add real-BEAM arrival-order fixtures
  only where the existing signal-order coverage is insufficient.
- Give the inbox a signal-only secondary index so the exit predicates
  (`pending_fatal_exit`, `has_pending_observable_exit`,
  `has_pending_trap_interrupt_exit`) are O(#signals), not O(#entries). They now
  short-circuit on `signal_count == 0` (the fix for the timer/socket-list
  O(n^2) receive-hot-path regression), but a mailbox that is large *and* holds
  a few non-exit signals still walks the whole message-dominated `entries`
  deque through `signal_iter()`. The ADR-0022 co-residency deque keeps messages
  and signals interleaved for fold order; a positions index or a separate
  signal deque would close the residual without breaking that order.
- Re-measure newly spawned process latency on a quiet host before changing the
  current fixed-owner bounded park and owner-routed wake design. A future
  consuming owner-granted transfer needs its own handoff measurement.
- Treat `system_information:load_report/0`, compat-tool startup, and short-lived
  Gleam discovery invocations as Gate-2/cold-start workloads. Their common hot
  path is interpreted `erl_scan`/`erl_parse`, not separate subsystem bugs.
- Move file I/O off scheduler threads if profiling shows scheduler blocking.
  Long-running host-task I/O already uses the Tokio blocking pool.
- Replace the dual `file_server_2` path only if the performance bar shows a
  meaningful cost. Retire the OTP boot child and whole-file intercept together;
  see `ka3-ka4-native-file-front-door.md`.
- Finish trace-tool compatibility:
  - maintain smoke tests for `observer_cli` and `etop`;
  - add the `trace_file_drv` linked-in driver needed by
    `dbg:trace_port(file, ...)`, `fprof:apply/3`, and `mix profile.fprof`;
  - implement `trace_pattern` meta breakpoints and validate meta tracer modules
    against the available tracer implementation;
  - implement concrete port trace targets and event behavior for the accepted
    `ports`, `running_procs`, `running_ports`, and `scheduler_id` flags;
  - join process trace state under one ordered authority before optimizing
    trace-session teardown. `SessionMap` contributions, collapsed PCB flags
    and tracer identity, match-spec `silent` and enable or disable actions,
    module-tracer removal, inheritance, and cross-scheduler publication must
    not overwrite one another. Carry stable contribution order through
    explicit, `new`, spawn, and link inheritance rather than map traversal;
    publish revisioned effective state without unordered raw PCB writers; and
    retire only the destroyed contribution. Prove both update and destroy
    orders, reversed sibling delivery, distinct-tracer fallback, match-spec
    and module-removal interleavings, exit and respawn, and a pinned OTP
    lifecycle differential. Keep the remaining non-call per-session fan-out
    gap explicit. The broader match-spec and multi-session edge semantics are
    described in
    [`beam-observability-surface.md`](../design/observability/beam-observability-surface.md).
  `lcnt` remains out because DREAM has no OTP-shaped locks to count.
- Measure the implemented `compile_pattern/1` Aho-Corasick path against the
  current bar.
- Run `scripts/perf-dist-throughput.sh` against live C BEAM with
  `PAYLOAD_LARGE >= 65536` to validate the large leg across fragmentation.
- On a quiet, memory-bounded host, run the Phoenix ping-pong, fanout, presence,
  HAMT, and X-register-scale measurements described in
  [`remaining-perf-rigs.md`](../design/testing/remaining-perf-rigs.md). Use
  `systemd-run MemoryMax` and bounded counts. Add a `--payload-size` option to
  `ws-load-client` for large-payload fanout; add cross-node and browser-render
  coverage separately.
- Re-test the N>1 trailing `io:format` loss under migration. Determine whether
  directory-authoritative monitor routing fixed it or whether IO replies have a
  distinct strand bug. See
  [`serving-multisched-stall.md`](../perf/experiments/serving-multisched-stall.md).

### Erly consumption

Do erly changes in an isolated erly worktree, verify them there, merge erly
first, and then rebuild DREAM against the result.

- Consume erly crates as their DREAM consumers become real:
  `erly-trace-events`, `erly-tracer-client`, `erly-dist-pool-tokio`,
  `erly-process-info-tokio`, `erly-system-info-tokio`,
  `erly-persistent-term-tokio`, `erly-global-tokio`, `erly-anchor-tokio`,
  `erly-net-kernel-tokio`, `erly-crashdump`, and
  `erly-code-host-core`. The code-host and crashdump tail may move to v0.9.
- Treat `erly-etf` as the leading 1.0 candidate and clean DREAM's thin
  wrappers first. Finish the `erly-sys` ADR 0008 oracle. Consume
  `erly-code-blocking` and `erly-port-info-blocking` codecs when erly ships
  them rather than duplicating them.
- Do not use `erly-*-blocking` in DREAM's Tokio runtime. Keep BEAM
  `gen_server` and supervisor behavior in OTP bytecode; the erly cores are only
  for native Rust processes on `DreamSubstrateTx`. Static-analysis crates need
  a JIT consumer. Full `erly-cluster*` control-plane and offline mnesia/DETS/
  disk-log/ETS readers remain outside DREAM's participant role.
- Route OTP features to their erly owner: RPC to `erly-rpc-tokio`; distribution
  RTT to `erly-rpc-tokio`/`erly-erldist-tokio`; profiler formats to their
  profiler crates; crash dumps to `erly-crashdump`; cluster operations to
  `erly-cluster*`; cross-node info, `sys`, `net_kernel`, `global`, and
  `persistent_term` to their matching crates; NodeSubstrate convergence to the
  substrate/service-host crates; pid atomicity to `erly-symbols`.
- Route `net_kernel:dflag_unicode_io/1` to `erly-net-kernel-tokio` if a
  distribution consumer needs it.
- Keep the small-message distribution throughput lever in erly's async RTT
  path. DREAM-side encoding and copying did not move the row. Judge the
  `perf-dist-small-msg-zerocopy` branch on its own efficiency, not as the RTT
  fix. See [`docs/perf/status.md`](../perf/status.md).

### Correctness and parity work

- **Large-map enumeration order depends on insertion history.** DREAM now
  enumerates a large map in its `imbl` trie order, which is hash-distributed
  and stable for one map value, but `imbl` places an entry inside a node at the
  first free SIMD control slot. That slot assignment is insertion-ordered, so
  two `=:=`-equal maps built differently -- `maps:from_list/1` versus repeated
  `maps:put/3` -- can report different `maps:keys/1` sequences. ERTS' hashmap is
  canonical and never does. Bulk constructors insert in sorted order, so the
  common shapes agree and the divergence needs two differently-built equal maps
  to observe; the register carries it as DEFERRED.

  It does not threaten run-to-run determinism, and that distinction is what
  makes deferring it safe. The store's `BuildHasher` is fixed and `Term` hashes
  an atom by name rather than by table index, so one construction path always
  yields one order: a given program enumerates identically on every run and
  recorded baselines stay stable. Only two differently-built equal maps can
  disagree.

  The two available fixes are sorting enumeration by routing hash, which
  restores the per-call `O(n log n)` the trie-order change deleted, and a
  canonical trie. The in-tree `otp_hamt` kernel is already canonical, so the C1
  HAMT train closes this for free if it adopts that kernel. Whoever takes that
  decision needs both halves in front of them: the same kernel measured 3x to
  7x more `instructions:u` than `imbl` on every large-map mutation and on
  iteration, which is why production storage did not move onto it here. See
  [`docs/perf/experiments/large-map-storage-kernel.md`](../perf/experiments/large-map-storage-kernel.md).
- **Audit the other slot drains for the trap-poll ordering defect, which a
  poke audit cannot see.** A scheduler slot polls trap completions
  (`resume_completed_traps`) and only then runs its inbound drains. Any drain
  that resolves a trapped process's reply therefore resolves it too late to be
  polled that slot, and on a scheduler with nothing else runnable there is no
  next slot to be had, because the poke that carried the reply was spent waking
  it for that drain. It parks on top of a finished answer until some unrelated
  event arrives. `drain_scheduler_inbox` is fixed; the slot re-polls when that
  drain applied something.

  The remaining drains in the same position have not been checked:
  `drain_dist_inbox`, `drain_host_ops`, `drive_rust_hosts`,
  `drain_substrate_queries`, `drain_spawn_child_requests`, and
  `drain_autoload_preparations`. Whether any of them can fill a trap slot is
  the open question, not whether the ordering is the same, which it is.

  Worth stating plainly because the trap-completion wake audit recorded in
  `docs/reference/otp-parity-gaps.md` looked for a different thing. It asked
  "does the producer poke?" of every trap completion, and for this defect the
  answer was yes: the poke fired, the scheduler woke, the reply was applied.
  The cost was entirely in what the slot did after applying it. An audit that
  only follows pokes cannot find that, so this class needs its own pass.
- **The rest of the runtime's enumeration surfaces still answer for one
  scheduler.** `erlang:processes/0`, the `processes_iterator/0` batch, and
  `erlang:system_info(process_count)` now read the shared `LiveSet`, so they
  describe the node. Four neighbours still do not, each measured against the
  pinned OTP with reporters spread across `+S 8` and each returning a
  plausible, non-empty, silently short answer rather than an error:

      erlang:ports/0                    boot scheduler 5, siblings 0 (OTP: 6)
      system_info(port_count)           boot scheduler 5, siblings 0 (OTP: 6)
      system_info(procs)                33-36 blocks, siblings 2-5 (OTP: 44-63)
      erlang:trace(all|processes|
                   existing, ...)       63 matched, siblings 2-13 (OTP: ~all)

  These are not the same one-line fix. `processes/0` had a node-wide source
  waiting for it; these do not.

  `ports/0` and `port_count` read `PortTable`, whose `ports` map is per
  scheduler. Only the identity domain, the ID generator, and the IO accounting
  are shared today, so a node-wide answer needs a port-side peer of the
  process `LiveSet` rather than a different call at the BIF.

  `system_info(procs)` renders the OTP crash-dump text for every process, and
  `erlang:trace(all, ...)` writes trace flags into each target's record. Both
  need the sibling's process *record*, not just its identity, so they need the
  cross-scheduler request path `check_process_code` fan-out already uses, or
  the equivalent signal. The trace one also under-reports its own return
  value, which is the count callers check.

  The related `statistics(context_switches)` proxy counts residents too, but
  it is a documented proxy for a counter DREAM does not keep, so widening it
  is cosmetic until the real counter exists.
- **A failed `-eval` in the example harness reports no reason.**
  `check_source_free_erl_eval` prints only `Error! Failed to eval:` followed by
  the expression it ran, matching OTP's `erl`. When the
  `ported NIF differential` stage failed, that left nothing to act on: the
  actual cause (`{badmatch,0}` from `erlang:trace/3`) only appeared after the
  same expression was re-run by hand wrapped in a `try`. The harness runs the
  binary itself, so it can wrap the expression and surface class, reason, and
  stacktrace on failure instead of making the next reader rediscover them.
  Worth pairing with the environment note that cost the most time on that hunt:
  the stage runs with `env_clear` and only `PATH`, `HOME`, and an empty
  `ERL_LIBS`, from a temp directory, so an inherited-environment reproduction
  can pass while the stage fails.

  Related, in the example itself: `PortedNif.rustler_logger_dependency_probe/0`
  asserts a bare `1 = :erlang.trace(...)`. It would be a stronger differential
  if it compared against the pinned OTP the way the rest of the corpus does,
  rather than hard-coding the count.
- **Free the code-operation lane across the whole `on_load` hook phase.** The
  query-starvation half is fixed: read-only operations no longer queue behind
  an in-flight load, which is what deadlocked `code:ensure_loaded(crypto)`. A
  hook that issues a *mutating* code operation still wedges, because
  `ActivePhase::Hook` keeps the lane while the hook runs arbitrary BEAM code.
  Nothing on the OTP boot path does this today, so it is latent rather than
  live. The complete fix is to stop treating a hook-phase operation as lane
  occupancy at all -- it waits on BEAM execution, not on the code-service
  worker -- and let the queue advance, which is what OTP's `code_server` does
  across `schedule_on_load`. Per-module safety is already held by the autoload
  flight registry and `stage_module`'s rejection of a second candidate. Care
  needed around `HookContinuation::EnsureMany`, which reinstates the operation
  as active while walking its remaining modules, and around
  `cancel_code_operation_if_needed`, which assumes a single active slot.
- **Version-stamp tooling (mirrors erly ADR 0039).** The OTP 29.0.1 ->
  29.0.5 bump's hardest bug was a stale `PINNED_ERTS_VERSION` silently
  producing an apparent io_lib divergence, and the bump needed a large
  version-string sweep. The design lives in erly's
  `docs/design/version-stamp-and-matrix.md` / ADR 0039 (two-tier
  validation: committed canonical oracles per ADR 0008 as the gate, a
  deferred live-differential matrix tier for peers; `otp-matrix.toml`
  as the single manifest). Landed dreamvm-side: the
  `pinned_version_drift` test (cross-checks the constants against the
  discovered OTP install) and the `~ts` oracle-capture standard (jiffy
  generator), plus `cargo xtask check-version-stamps` (asserts
  `mise.toml`, every oracle `otp_version` stamp, and the
  `PINNED_OTP/ERTS_VERSION` constants agree with the pin; wired into the
  default preflight) and `cargo xtask regen-canonical` (one orchestrated
  bump command, so a bump is edit-pin + one command + review).
  `otp-matrix.toml` has landed as the manifest, with `[canonical]` as the
  source of truth `mise.toml` mirrors, and it also carries the upstream
  conformance-corpus coordinates. Remaining: the deferred matrix tier
  (`cargo xtask verify-matrix` + a known-differences mechanism), built when
  supporting older OTP/Elixir/Gleam is needed. The peer rows will each carry
  their own `corpus` table then, so running an older release's own suites
  needs no new mechanism.

- **`gleam_stdlib` codegen and FFI are entirely uncovered.** The
  `gleam-interop` example declares no dependencies at all (`packages = []` in
  its manifest), so every Gleam test DREAM runs exercises the compiler's
  codegen for hand-written modules plus a local Erlang FFI shim. Real Gleam
  programs spend most of their time in `gleam_stdlib`, whose generated modules
  are themselves a heavy Erlang FFI consumer (`binary`, `unicode`, `maps`,
  `lists`, `re`). Adding the dependency to that example is the cheap fix and
  the right first move: it covers the generated-module shapes and the FFI calls
  without a new upstream version axis, a new runner, or a new per-case parser.
  It is also a prerequisite for the `gleam-lang/stdlib` corpus rather than an
  alternative to it: if the example cannot link stdlib, the corpus will not run
  either. See `docs/plans/conformance-corpus-breadth.md`.
- **Ejected example builds cache a vendored erly that nothing invalidates.**
  `dreamvm build --eject` extracts `dreamvm-cli`'s embedded source zip into
  `<eject>/.dreamvm/source/{dreamvm,erly}`, and the assembled workspace
  compiles against that copy rather than the sibling checkouts. Both lower
  layers are sound -- `embed_source` emits a per-file `cargo:rerun-if-changed`
  for every packed erly file, and the extraction step prunes and rewrites the
  tree byte-exactly on each run -- but nothing regenerates
  `examples/*/build/assembled/` outside an explicit
  `cargo xtask check-<example>` run, and no recipe cleans it. Between runs the
  tree is a frozen snapshot with no relationship to erly, which has already
  misled source searches. Decide whether the eject step should be cleaned by a
  recipe, stamped against its inputs, or left uncached; separately,
  `add_source_tree` emits no directory-level `rerun-if-changed`, so an erly
  file that is *added* rather than modified does not repack the zip.
- **Two Rust-to-BEAM call-path diagnostics point away from the actual rule.**
  Both surfaced while writing the calling-beam example; both are wrong-signpost
  errors rather than missing features.
  `MfaParseError::Format` renders as "mfa string must have the form
  `module:function/arity`", which is misleading for the most common Elixir
  target: `"Elixir.Foo:bar/1"` *has* that form and still fails, because an
  uppercase-initial module is not a bare Erlang atom and needs quoting
  (`"'Elixir.Foo':bar/1"`). The message should name the quoting rule when the
  module segment fails to parse and the input starts with an uppercase letter.
  Separately, a non-`#[import]` item inside a `#[beam_module]` module fails as
  `expected `fn`` at the offending token; the macro knows the rule ("every item
  needs `#[import]` or `#[import(inline)]`") and should say it. `MfaParseError`
  lives in erly, so that half coordinates with the erly consumption lane.
- **Crypto `notsup` audit.** Check every intentional absence against the
  pinned OTP build. X448 is now in the safe-Rust default build (the `x448`
  crate). The optional OpenSSL backend covers SRP, RSA X9.31, DSS, Ed448, and
  brainpool/binary curves. SRP remains out of the default build until a mature
  runtime-sized constant-time Rust modular-exponentiation backend exists. Ed448
  stays on the OpenSSL backend until a stable (non-pre-release) safe RFC8032
  Ed448 signing crate exists (`ed448-goldilocks` 0.14.x is still pre-release).
  Keep SLH-DSA under its separate dependency trigger and the optional-backend
  boundary established by ADRs 0026 and 0027.
- **Argon2 direct-MFA version edge.** The reference C NIF accepts any `u32`
  version and includes it in the Argon2 initial hash. RustCrypto 0.5 models
  only versions 16 and 19. DREAM is exact for those versions (the package
  wrapper normalizes to 19) and temporarily returns `-26` for other version
  integers. Revisit when the backend can represent a raw reference version;
  do not fork or locally reimplement Argon2 solely for this uncommon direct
  NIF-stub call.
- **Classic `high_watermark`/`low_watermark` busy-port flow control.** Both
  watermarks are stored, reported, and inherited exactly as OTP reports them,
  but nothing consumes them: DREAM has no send-queue depth to compare against,
  so a port never goes busy and a sender is never suspended. Closing this needs
  a modelled send queue on the connected socket, not an option fix. `delay_send`
  is only a batching hint and stays outside the parity verdict. The remaining
  modern-host operation tail is enumerated in the inet crate scope and the
  parity register.
- **Stock-CLI full-parity forwarding feature (design required).** ADRs 0026 and
  0027 keep `c-openssl` and `c-pcre2` default-off. The optional suites prove the
  C tails, but the stock CLI does not forward either feature. If a single
  full-parity distribution mode is wanted, design an explicit forwarding
  feature, dependency/static packaging, prerequisite checks, and embedder
  behavior without contradicting those ADRs. This is not a settled default flip.
- **`busy_dist_port` system_monitor arm vs `async_dist` (minor nuance).** The
  `async_dist` flag now correctly skips dist-busy SUSPENSION. OTP's `busy_dist_port`
  system_monitor event is suspension-linked on the main path (so it too skips for
  async_dist), but OTP ALSO fires it un-`ignore_busy`-gated on the fragmented-send
  -continue path (`dist.c:3746`). DREAM gates only the suspension, not the monitor
  arm. Niche system_monitor detail, not suspension/differential-relevant -- close
  only if a real consumer observes it.
- **Portable spawn options.** Implement non-Unix `arg0`, stdio, and child-handle
  behavior with target-local differentials. Unix already matches the pinned
  OTP and Elixir behavior.
- **Debugger suspend-point substrate.** Add suspended-process register/stack
  inspection for `stack_frames/2`, `peek_stack_frame_slot/4`, `xregs_count/1`,
  and `peek_xreg/3`. Blocked on the register-storage and call-convention
  decisions in the runtime architecture program: DREAM parks the caller frame
  natively rather than entering `erts_internal:breakpoint/4`, so it builds no
  xreg-saving cleanup frame, keeps `call_stack` and `y_stack` separate, and
  tracks no live-X count. See the `erl_debugger.rs` module documentation.
- **Load-time debugger instrumentation modes.** `erl_debugger:breakpoint/3`'s
  `{unsupported, Module}` verdict needs OTP's per-module snapshot of the global
  line-breakpoint instrumentation flag (`hdr->debugger_flags =
  erts_debugger_flags` at load). DREAM has no `+D` gate and instruments every
  module, so it cannot produce the off snapshot and `toggle_instrumentations/1`
  is a validated no-op. Reaching parity means a real global flag plus a load-time
  snapshot on every module-admission path. Low value on its own: the verdict is
  NOT what a module compiled without `+beam_debug_info` gets (that is
  `{badkey, Line}` / `{unsupported, Line}`, which DREAM already matches).
### Acceptance and test infrastructure

`just preflight` uses cargo-nextest for workspace tests. The remaining
developer-velocity problem is the serial `just acceptance` suite. Parallelize
it by isolating EPMD ports, node names, TCP ports, temporary directories, and
OTP-oracle processes. Then audit ignored oracle tests for safe parallelism. A
flake means the isolation is incomplete.

- **Test binaries that run the safe collector arm cannot be timed against
  shipped-arm numbers.** Attributing the ~46s `compile:forms/2` in
  `crates/dreamvm-host-runtime/tests/embedded_application_boot.rs` found that the
  same compile takes 293ms in the shipped release build, and that almost all of
  the difference is `unsafe-arena`: with the JIT off on both sides, dropping the
  arena costs 56x instructions and 30x task-clock on this workload, because a
  safe-arm `Term::clone` deep-copies where an arena clone shares and a compiler
  passes large nested terms between every pass. `dreamvm-host-runtime`'s default
  feature set is `["beam"]`, so every one of its test binaries measures the safe
  arm. Nothing is broken; what is missing is that no crate's scope doc says which
  arm its tests measure, so the next person sizing a budget or reading a timing
  in one of those crates has no way to know the shipped number is fifty times
  smaller. The attribution and its counters are in
  `docs/perf/runs/erlang-compile-forms-attribution-2026-08-19.md`; the compile
  itself needed no fix and got none.

- **One test still declares more sequential budget than its cap allows, and it
  wants a look rather than a number.** `session_cookie_round_trip_returns_200`
  does not run: it needs `acceptance/phoenix_app/_build/prod/lib`, which only
  `just acceptance-fixtures` produces, so under the workspace nextest sweep it
  prints its skip and returns in 0.4s. (`just acceptance-fixtures` currently
  fails at its `mix hex.audit` step on advisories in the pinned deps, which is a
  separate problem but is why no measurement of the real path is recorded here.)
  And its 245s is 240s of HTTPS `GET /` deadlines over localhost plus a 5s
  connect wait -- the two cheapest legs it has -- while the leg that can actually
  wedge, booting the acceptance Phoenix app on DREAM's interpreter through
  `BootExecutor::run`, has no deadline at all. Sizing the two request legs down
  would clear the check and leave the real hazard exactly as unbounded as it is
  now, so the fix wants a bound on the boot leg and a measurement of the whole
  test with the fixture built, before any constant is chosen. It also ends with
  `std::process::exit(0)` to beat its driver thread, which is worth replacing
  while someone is in there. It is the one name left in `WAIVED` in
  `crates/xtask/src/check_test_deadlines.rs`; deleting that name is the last step
  of fixing it, because the check fails on a waiver that no longer describes
  anything.

  The sizing pattern the fixed ones established: legs that shell out to the
  pinned OTP or Elixir toolchain take flat constants, because DREAM's build
  profile does not touch them, and legs that run BEAM code on DREAM's interpreter
  take `scaled` (in `crates/dreamvm-cli/tests/support/mod.rs`), sized from a
  debug measurement rather than from a release one divided by ten. Raise the cap
  with a scoped `.config/nextest.toml` override only where measurement says the
  work needs it.

- **Three PTY differentials carry a `timeout` backstop sized for a driver that
  is not theirs.** `run_driver` in
  `crates/dreamvm-cli/tests/dream_erl_jobcontrol_diff.rs` wraps every leg in one
  shared `timeout 150`, and its own comment says the 150 is there to clear the
  SIGSTOP/SIGCONT driver's raised `HARD_CAP` of 120. The other two drivers that
  helper runs self-cap at 50. So `sigwinch_resize_rewrap_matches_otp` and
  `ctrl_g_job_control_matches_otp` each budget 300s for legs their own drivers
  abandon after 50s, and both needed a scoped `.config/nextest.toml` cap that a
  per-driver backstop would have made unnecessary. Passing the backstop in as a
  parameter, sized per driver, is the same change `dream_socket_sendfile_diff.rs`
  already made for the same reason.

  What is missing before choosing the constants is a measurement of the legs
  themselves. None is recorded: the 150 was derived from a `HARD_CAP`, not from a
  run, and the sendfile incident is the standing warning against sizing an
  external `timeout` by arithmetic. It is a `SIGTERM`, so a leg that crosses it
  dies with no output and the failure reads as a broken engine rather than as a
  deadline. Measure each driver on an idle host and on a saturated one, in a
  debug build, before touching the constant. The same question applies to
  `exit_paths_restore_cooked_tty` (three legs at 130s) and to the two remsh
  differentials (two legs at 90s over drivers that self-cap at 55), which took
  scoped caps for the same reason.

- **`dream_plug_bandit_http_cycle_matches_oracle` builds the same `.beam` set
  twice.** It provisions and compiles the Plug/Bandit fixture with the pinned
  Elixir once for the oracle tree and again for the DREAM tree, and the test's
  own comment says why that is unnecessary: the compiled `.beam` set is
  VM-agnostic, which is the whole premise of running it on both engines. The two
  `mix compile` legs are the test's worst by a wide margin under contention --
  3.6s isolated, 150.1s on a saturated host -- so provisioning once and copying
  `_build` and `deps` into the second tree removes the two most expensive legs
  and most of the reason this test needs a 780s scoped cap at all. The cap and
  the per-leg budgets are sized for the shape it has now; both should shrink
  with the duplicate provision, and the scoped override in
  `.config/nextest.toml` should be re-derived rather than kept.

- **The pinned OTP has no classic SCTP on this host, so three differentials
  skip.** `netinet/sctp.h` and `libsctp` are not installed, so when mise built
  Erlang 29.0.5 from source the inet driver's configure left SCTP out.
  `gen_sctp:open()` answers `{error, eprotonosupport}` on the pinned OTP and
  `{ok, _}` on DREAM, and `socket:supports()` reports `sctp => false` there
  against `true` on DREAM, because `esock_supports_0` takes that key from
  `#if defined(HAVE_SCTP)` at configure time
  (`erts/emulator/nifs/common/prim_socket_nif.c`, tag `OTP-29.0.5`). The kernel
  is fine: the `sctp` module is loaded, `/proc/net/protocols` lists it, and
  `socket:open(inet, seqpacket, sctp)` succeeds on BOTH engines, since that path
  goes straight to `socket(2)` and never needed the header. So DREAM is a strict
  superset here and there is nothing to fix in DREAM.

  What it costs is coverage. `dream_gen_sctp_diff` now skips entirely,
  `dream_socket_sctp_caps_diff` compares only capability coherence and the
  protocol table, and `dream_inet_close_recv_diff` drops its four SCTP shapes
  and keeps its five UDP ones. All three print a notice naming this entry's
  cause and remedy, and the `gen_sctp` parity row records that its match was
  measured on a different host.

  The fix needs root, which no agent in this container has (`sudo` fails on the
  no-new-privileges flag), so it belongs to whoever administers the host:

      pacman -S lksctp-tools
      mise uninstall erlang@29.0.5 && mise install erlang@29.0.5

  Until that lands, a `gen_sctp` regression will not be caught by anything.

- **`corpus reap` cannot see another slot's orphans.** `cargo xtask corpus reap`
  resolves its search root from the invoking worktree's own Cargo target
  directory, so a lane can only find leftovers it produced itself. Orphans are
  the case where that is exactly wrong: an interrupted harness reparents its
  emulators to pid 1, they keep spinning cores under whichever slot's
  `corpus-run` tree they were started in, and every OTHER lane on the host pays
  for them while being structurally unable to find them. Observed on
  2026-08-19: five `erl` processes from three separate interrupted runs, up to
  3h45m old, invisible to a clean `reap --check` two slots away. The reaper
  already identifies a process by the work directory in its argv rather than by
  parentage, so the search is not the hard part; what is missing is a way to
  name more than one root. An `--all-slots` mode over the sibling target
  directories, or an explicit root argument, would let the integrator sweep the
  host, which is the only position from which the whole set is visible.

- **Two `process_kernel` HTTP-builder tests are red, and they are not ours.**
  `on_heap_http_builder_inserts_its_owner_cells_without_a_second_copy` asserts
  512 young-heap words and gets 0;
  `off_heap_taskless_http_builder_never_enters_process_heap_or_roots` fails
  beside it. Verified by checking out `origin/main` alone and running them
  there, so this is the in-flight runtime-architecture work rather than a
  rebase artifact or a parity change — worth knowing before anyone re-derives
  it. They fail identically in debug and release, so preflight sees them.

- **Cross-crate inventory pins live outside the crate that moves them.** The
  facade registry census (`crates/dreamvm/tests/bif_cost_metadata.rs`) and the
  BIF module allowlist (`crates/dreamvm-bif-erlang/tests/dispatch_table.rs`)
  both break when another crate gains BIFs, and neither the owning crate's suite
  nor `just gate` runs them, so the first signal is a full workspace run. Adding
  a BIF family has tripped both. Either move each pin into the crate whose
  change moves it, or add a cheap inventory-test selection to `just gate`.
  `dreamvm-boot-image`'s envelope golden is the same shape: it embeds
  `RELOCATABLE_IR_SCHEMA_VERSION`, so any IR schema bump moves its canonical
  digest, and it is also outside `gate`.
- **`build_cmd::tests::generated_*` fail under a parallel `--lib` run.** Roughly
  twenty-two of them, on unmodified code, because each shells out to a nested
  cargo build and they contend. Each passes in isolation. Either serialize them
  behind a test group or give them a shared build lock, so a real failure there
  is distinguishable from contention.
- **The five Phoenix probes are effectively uncovered across the agent pool.**
  `crates/dreamvm/tests/phase5_phoenix_boot.rs`, `phase6_3_liveview_mount.rs`,
  `session_cookie_round_trip.rs`, `phase6_endpoint_bind.rs` and
  `phase6_endpoint_bind_https.rs` need
  `acceptance/phoenix_app/_build/prod/lib/dream_acceptance/ebin/dream_acceptance.app`,
  which `just acceptance-fixtures` builds and which is gitignored and
  per-worktree. They now SKIP with a greppable notice when it is absent instead
  of passing vacuously, but that makes the gap visible rather than closing it:
  on a host with five worktrees only one had a `_build` tree at all, so a
  14 356-pass workspace sweep reported all five green while they asserted
  nothing. If these are meant to gate anything, the fixture needs a
  preflight-side prerequisite check like the pinned Erlang and Elixir ones,
  rather than existing by per-slot accident.
- **`just acceptance-fixtures` leaves no evidence of a partial run.** An
  interrupted invocation compiles the 18 dependencies, fails to compile the app
  under test, and leaves a tree that looks complete to anything checking the
  container - the only trace is a zero-byte `.mix/compile.lock`. That state
  produced five failures that read as a VM boot-ordering defect and cost two
  lanes an investigation each. The recipe could clean or re-drive on a stale
  lock.
- **`dreamvm::application_deep_conformance application_crash_matrix_matches_otp`
  is red under crate-level nextest concurrency**: `start_type=permanent
  reason={boom, abnormal} expected node_down=true, got false`, 2 of 2 red under
  `nextest -p dreamvm`, 3 of 3 green run alone. Proven pre-existing by running
  the identical sweep on main's sources. **A permanent application's crash
  failing to bring the node down is a real parity assertion**, and this is
  concurrency-sensitive rather than a pure flake, so it wants a lane rather than
  an ignore.
- **`binary_to_term/1` rejects a well-formed `BINARY_EXT` somewhere between 16
  and 32 MiB.** 16 MiB round-trips; 32, 48 and 64 MiB answer `badarg` on a term
  whose header is correct (`<<131,109,4,0,0,0,...>>`, a valid 0x04000000
  length). C BEAM decodes 256 MiB without complaint. This is a decode-side cap
  OTP does not have, so it is a parity gap rather than a resource policy, and it
  is what stops `binary_SUITE`'s `big_binary_to_term` on DREAM where C BEAM
  finishes the case in 13 s. Found by re-recording that suite after the ordered
  HAMT walk was fixed; it was hidden behind the walk, not caused by it.
- **A `badarg` renders its offending argument in full.** The 2 GiB case in
  `binary_SUITE:big_binary_to_term` produced a **4.29 GB stderr dump**
  standalone, and 134 MB for the 64 MiB case: the same pathology at 1/32 scale,
  so it is proportional rather than a one-off. Standalone the case fails FAST
  (3.3 s to `badarg`); it is carrying that failure term through the CT framework
  that burns 36 minutes and aborts the suite. `perf` on the live wedged process
  (86 502 samples over 20 s) reads 73.1% `hashbrown::HashMap::insert`, 17.6%
  `dreamvm_gc::collector::evacuate_word`, 8.2% `drain_pending` - the collector
  copying the term, not the decode. An error's diagnostic should be bounded
  independently of the size of the value that caused it.
- Add real differential fixtures for ring send/receive, gen_server ping-pong,
  alias reply/demonitor order, DOWN-before-reply, zero/finite/infinite timeouts,
  save-pointer signal conversion, priority ordering, and seq-trace propagation.
- Audit fixture tests that use `case Call of V -> V end` to force non-tail
  position; OTP 29 may fold it. Use arithmetic pins or another shape proven in
  the disassembly.
- Isolate or serialize embedded-runtime and live-OTP subprocess differentials
  under heavy parallel load. This includes the ignored `ct_run` oracles and the
  `dream_profiler_trace_diff` exit-flush race. Observed tripping at load average
  20 to 60 with several agent slots building: `dream_elixir_concurrency_diff`
  (a `Task.await` timeout arm; 108s under load against 70s alone),
  `check-sdk-consumer`'s `runtime_modes` and `elixir_reload_calls_rust_*`
  (5s call and 10s compile deadlines, both wall-clock), `dream_inet_recv_list_leak`
  (an RSS-growth assertion), the `calling-beam` example, and
  `dreamvm-sched`'s `fiber_treats_its_embedded_wire_pid_as_local`
  (`NodeIdentityCollision` from shared global state under `cargo test`, which
  nextest's process-per-test avoids). Each passes in isolation. Run them with
  `cargo test -- --ignored` or `just acceptance`, and periodically prove each
  ignore still masks contention rather than a product bug.
- Add loom harnesses for the cross-scheduler MPSC inbox, work-stealing deque,
  `DistInboxRouter` sharding, `PortTable` notify race, `AsyncBifVmState`
  isolation, and migration FIFO flush. Follow ADR 0014 and use the
  `SocketDeliveryRegistry` harness as the template.
- Add a property differential xtask and expand proptest coverage for
  interpreter load/call soundness, ETS match-spec purity, GC reachability, and
  distribution ETF round trips. Add maintained `proper_statem`/`proper_fsm`
  package-level state-machine coverage.
- Run erlfuzz as a bounded background differential soak. Triage crashes and
  divergences as immediate bugs.
- Add a real-BEAM N>1 regression for an `erl_tracer` callback returning
  `remove` while a sibling requests tracee migration. Prove the module-tracer
  association and process flags clear together.
- Finish trace-session construction and identity parity: validate the name,
  tracer, and options accepted by `trace_session_create/3`; replace rank-based
  weak references with OTP's monotonic weak identity; make the strong slot
  behave as an Erlang reference; and include VM ownership explicitly rather
  than relying on process-wide unique IDs to keep handles from crossing VMs.
- Store `trace:system/3` monitor settings per trace session. The session-taking
  monitor BIFs now validate live handles, but their settings still share the
  VM's legacy monitor store.
- Continue moving CLI tests to `tests/support` when touching them; do not run a
  risky bulk rewrite. Replace its raw `PathBuf` temp-directory helper with a
  self-cleaning guard and migrate callers.
- Add bounded ignored rebar3 differentials for `new`, Common Test pass/fail,
  release construction and boot, PTY interactive shell, cover, xref, and one
  locked online dependency. Reuse existing fixtures.
- Periodically run key suites with `+S {8,16,32}`; ordinary tests use
  `DEBUG_TEST_PIN=2`.
- Audit hard-coded subprocess timeouts and sleep-based races across CLI
  differentials. Extract a shared contention-aware helper if that removes the
  duplicated wall-cap logic.
- Give `dreamvm-host-runtime`'s `gen_server_hibernate` tests an isolated drop
  counter. `CACHE_DROPS` is a process-global `AtomicUsize`, and five tests in
  the binary each `store(0)` it and then assert an exact value while the test
  harness runs them concurrently on several threads. One test's reset lands
  inside another's measurement window, so a hibernation gets attributed to a
  service that must not have hibernated. It fails roughly four runs in six and
  the failing test rotates between `an_idle_service_sheds_its_working_set...`,
  `hibernate_after_never_means_never`, and
  `raw_hibernating_services_start_through_node`, which is what makes it read as
  a load flake rather than a test-isolation bug. Each test needs its own
  counter handed to its cache callback, not a shared static. The rotating
  failure also makes this expensive to leave: it trains readers to re-run
  rather than read. Note that `just preflight` cannot see it: nextest runs each
  test in its own process, so the static is not shared there and all six pass.
  It reproduces only under `cargo test`, which runs a binary's tests as threads
  in one process. That difference is worth remembering generally -- a
  shared-mutable-state bug in a test binary is invisible to the nextest path
  that preflight uses.
- Normalise atom filenames in the `file:*` delegating intercept, then stop
  accepting bare atoms as `prim_file` paths. OTP's `prim_file` refuses an atom
  filename outright (`erts/emulator/beam/erl_unicode.c:2641-2646`, "Prim file
  explicitly does not allow atoms"), while `file.erl` accepts one and
  normalises it through `file_name_1/2` (`lib/kernel/src/file.erl:2984-2995`)
  before `prim_file` ever sees it. DREAM's interpreter aliases `file:read_file/1`
  and its siblings straight onto the `prim_file` BIFs
  (`dreamvm-interp/src/lib.rs`, the `delegate(bif_table, ...)` arms), so that
  normalisation never runs. `dreamvm-bif-file`'s path decoder therefore accepts
  a bare atom to keep `file:read_file(foo)` working, which leaves
  `prim_file:read_file(foo)` reading a file where C BEAM returns
  `{error, badarg}`. Removing the arm alone trades a divergence on an internal
  ERTS module for one on the documented public API. Fix the intercept first:
  apply `file_name_1/2`'s normalisation in the `file:*` alias path, then drop
  the `ReprView::Atom` arm from `path_bytes`. Guard with both directions --
  `prim_file:read_file(foo)` must become `{error, badarg}` and
  `file:read_file(foo)` must keep reading the file named `"foo"`.
- Assert each oracle runner dispatches every committed row, so a misspelled
  or renamed `oracle_tag` cannot hide. The fail-fast half is already in place:
  every tag-dispatch runner (`dreamvm-bif-maps`, `dreamvm-code-server`,
  `dreamvm-persistent-term`, `dreamvm-process`, `dreamvm-port`,
  `dreamvm-bif-erlang/tests/{counters_,}oracle.rs`, and the application probe's
  exact tag-set match) now panics on an unrecognized tag/name or dispatches by
  `function`/`arity`, which cannot silently skip. The remaining slice is the
  dispatched-count assertion: a handful of runners (e.g. `dreamvm-code-server`,
  `dreamvm-bif-erlang`) track a `dispatched` counter but only log it, and the
  rest do not track one. Asserting `dispatched == entries.len() - documented
  skips` per runner closes the last hole, an entry that ships with no
  `oracle_tag` at all and is dropped by the dispatch helper's leading `?`.

## v0.9 and pre-1.0 work

- **Boot startup follow-through.** The quiet-host comparison supports the exact
  202-entry Stored archive default and rejects BootImage activation. Production
  now leaves the image detached. Remove the dormant producer/carriage or
  redesign it only behind new evidence, as sequenced in the
  [boot performance plan](../plans/boot-performance.md). ADR 0039 and the crate
  scopes remain the artifact and admission authorities.
- **Build-time AOT.** Deterministic objects, manifests, generated static
  linking, exact registration, recursive retained resume, and the quiet-host
  measurement inventory are complete on the baseline target. The admitted
  semantic matrix, matched AOT/JIT diagnostic loop, and private product
  decision are also complete. ADR 0038, the
  [build-time AOT plan](../plans/aot.md), and the native/JIT crate scopes remain
  the contract authorities. Reopen a supported public workflow only for
  concrete user demand, broader measured benefit, and an explicit platform and
  lifecycle contract.
- **Deployment targets.** Design WASM, embedded, and unikernel targets when the
  beyond-BEAM program starts. They are parked, not declined.
- **Distribution serve loop.** Extract the duplicated daemon
  `serve_on_demand_dist_step` only with LiveView and multi-node Phoenix
  acceptance coverage for ordering and lifecycle.
- **Boot completion.** Replace the boot driver's growing retry-on-`Drained`
  list with one predicate for processes waiting on unresolved external
  conditions.
- **Crate organization.** Finish the physical `dreamvm-sched` split after the
  native-process boundary establishes process-kernel and BEAM-engine
  ownership. Audit `dreamvm-etf` versus `erly-etf` per export when distribution
  work next touches it.
- **Dependency planning.** Build a dependency DAG before another large
  substrate program if sequencing becomes the bottleneck.
- **Outcome and dispatch cleanup.** Split `ProcessBifCtx` field ownership and
  make `try_intercept_*` dispatch tables declarative. Keep `Env`
  non-suspending, `Fiber` resumable, and `NativeOutcome` internal.
- **Apply trampoline.** Replace synchronous nested `apply_fun` recursion with a
  continuation trampoline. The current 256-level Rust-stack cap and legacy
  unresolved-target fallback cannot carry scheduler-owned code-service traps.
- **Scheduling-policy surface.** Keep the generic only if a second production
  policy justifies it; `LatencyPolicy` is currently the sole specialization and
  `GcStrategy` is a marker.
- **Interpreter decomposition.** Extract only coherent ownership seams such as
  a process-execution kernel. Moving match arms between files is not a useful
  split.
- **Binary accumulators that stay reachable.** `<<Acc/binary, Chunk>>` is
  linear when the accumulator is the only owner of its allocation, which covers
  both compiler flavours of an accumulator loop. It is not when the accumulator
  also stays reachable inside the same process, because writing past the end of
  an allocation another live value is reading is not expressible in safe Rust,
  so the append copies where C BEAM keeps growing the same buffer.
  `binary:referenced_byte_size/1` differs on that shape and the loop stays
  quadratic. The owner it needs is the one B5 is already building: the
  [ceiling-removal plan](../plans/runtime-architecture-ceiling-removal.md)
  separates an owner-local `BinaryLease` identity from its payload inside one
  `RegionSetOwner` that the running process holds exclusively, which is where
  OTP's writable flag and its pin at the copy boundary become expressible
  without inferring either from a reference count. Do not reopen this against
  the current representation, and do not treat it as authority to add `unsafe`:
  a safe amortised implementation of the common shape is already landed and
  beats an unsafe faster one. See the accumulator section of
  [the `dreamvm-term` scope](../crates/dreamvm-term.md).

## Triggered work

These items have an explicit dependency, workload, or measurement trigger.
They are not permission to leave an observable pinned-OTP success unimplemented.

A dependency/workload/measurement trigger is legitimate **only for performance
work**; it is never a valid deferral for OTP-parity surface. ADR 0005 bans
consumer-gating: "No internal consumer yet" and "we'll get to it later" are not
valid deferral reasons. Parity gaps against the pinned OTP belong in
`docs/reference/otp-parity-gaps.md` (as ADDRESS or VERIFY), not here -- do not file a
missing OTP behaviour under this section behind a "when a workload needs it"
trigger.

- **SLH-DSA.** Add the 12 FIPS 205 families when a stable safe Rust backend is
  available. Do not add raw `openssl-sys` FFI solely for this surface.
- **Dispatch-slot instrumentation.** After Gate-2 dispatch slots land, measure
  trace-gate cost before using slot swaps for call counting, hot-code tiering,
  or tracing trampolines.
- **Region type summaries.** During the term-model message-copy work, measure
  pure-data traffic before adding `has_pids`/`has_refs`/`pure_data` region bits.
- **Hot-path locks.** Audit remaining `RwLock` reads when a profile identifies
  them; compare with the append-only atom store, export-cache seqlock, and
  `arc_swap` module snapshots.
- **IR specialization.** Count interpreter type tests provable by type-chunk
  facts in a Mix compile. Build nothing without at least a 2% ceiling.
- **Boot snapshots.** Reopen only through the
  [checkpoint and restore research contract](../design/future/checkpoint-restore.md),
  after the OS-image ladder proves a concrete workload and lifecycle. Tooling,
  serverless/unikernel, and fork-per-test consumers must share that contract;
  do not create a separate test-only format.
- **Compiled eval cache.** When short-lived tooling work resumes, evaluate an
  on-disk `erl -eval` cache keyed by expression and DREAM version.
- **Sandboxed WASM NIFs.** Share the v0.9 WASM deployment design if either
  deployment or untrusted native extension work activates.
- **Backward OTP versions.** Build N-1 stdlib selection only for a real
  operator need after 1.0. Until then, keep opcode support additive, declare
  version-sensitive trust gates, stamp sidecar metadata, and keep the pin
  injectable. Do not imply that swapping archives alone provides compatibility.
- **Narrow `Term`.** Re-read ADR 0013 and require the performance-bar trigger
  before changing bignum/float boxing.
- **Debug heap estimates.** Revisit large atom-keyed-map
  `erts_debug:flat_size/1` only for a real consumer. OTP's internal atom-index
  HAMT geometry is not portable; DREAM currently returns a documented
  flatmap-shaped lower bound.
- **Distribution link-insert race.** Revisit if DREAM's infallible
  `dist_links.insert` changes; OTP can send `link_exit_noconnection` when its
  insertion fails during disconnect.
- **Per-BIF allocation budgets.** Add only for a concrete single-tenant
  resilience need. OTP also allows a large BIF allocation to run until its own
  allocation point. See `reduction-cost-model.md`.
- **JSON map ordering.** Revisit atom-keyed map encoding only for a consumer;
  DREAM's term order differs from OTP's non-portable atom-table order. Binary
  and integer keys already match.
- **Native maps fast paths.** Restore native higher-order map iterators only if
  the performance bar measures a need; `maps.beam` works today.
- **Native coverage counters.** Add per-line `code:get_coverage` counters if
  real tooling observes the native path. The form-patch fallback currently
  serves Mix and rebar3 cover.
- **Rand handler closures.** Complete handler-map fun values when the BIF
  surface can mint callable funs; seeded reproducibility already works.
- **Distributed application partition heal.** DREAM's `dreamvm_dist_ac` hands
  an application back on `{nodeup, HigherPriorityNode}`; OTP's `dist_ac` has no
  `nodeup` clause and deliberately leaves both halves running after a heal
  ("does _not_ handle partitioned nets"). DREAM is the more eager of the two.
  Reconciling this needs a partition/heal differential that can sever and
  restore a link between live daemons without the seed dialer redialing, which
  the current `ClusterLab` cannot express. Cross-node lock serialization itself
  is done: `global:trans`, `set_lock`, and `del_lock` run through the
  auto-loaded OTP `global.beam` and are covered by the contention, node-death,
  and three-node contended-takeover differentials.
- **Native pg acceptor oracle.** Revive the formal wire oracle only if the
  deliberately unwired native `PgHostBifDispatch` returns. Working `pg.beam`
  behavior already has cross-node coverage.
- **Mnesia loopback heal.** Investigate EPMD-pinned rejoin timing or tighten the
  self-skip if the ignored
  `two_node_mnesia_add_table_copy_set_master_partition_matching_otp` test must
  run on this host. The non-heal two-node and fragmented-table path
  `two_node_mnesia_frag_distributes_matching_otp` are covered; see
  [`mnesia.md`](../design/otp-surface/mnesia.md).
- **Common Test distributed/event breadth.** Core and deep/discovery suites,
  hooks, nested parallel groups, `save_config`, skip behavior, cover, the
  `event_handler` stream, `?CT_PEER()`, and `ct_master:run/1` are
  differential-tested. Add broader event-handler, shell/vts, and soak
  coverage.
- **VM flags.** Wire `+Bd`/`+Bi`/`+Bc`, `+K`, and `+M*` when a real launcher
  needs them. Break mode requires a live-PTY-tested SIGINT design.
- **`prim_tty:wcswidth/1`.** Coordinate the binary wchar input used by OTP with
  DREAM's current internal list callers before changing this off-boot-path
  surface.
- **OOM hook.** Enable the existing infrastructure when Rust's
  `alloc_error_hook` is stable.
- **Oracle-format crate.** Split the committed-TOML parser/assert core from
  `dreamvm-test` when an out-of-tree consumer would otherwise pull fixtures.
- **`dreamvm-types`.** Move the tier-2 preparation crate to the `tier2-prep`
  branch and remove it from main. Reintroduce it only when JIT tier 2 is active
  and after a new ADR.
- **JIT Y-stack.** Port the model only if the JIT grows cross-catch unwinding.
- **IR move elimination.** Reopen only if
  `safe_move_elimination_opportunities_are_zero_on_the_real_corpus` becomes
  nonzero. ADR 0018 records why current erlc output has no safe opportunity.
- **Dispatch encoding.** Do not retry superinstructions or threaded dispatch
  without new evidence; both regressed under the experiments recorded in the
  interpreter scope and
  [`threaded-dispatch-feasibility.md`](../design/jit/threaded-dispatch-feasibility.md).
- **X-register scale.** Reopen for spawn-time evidence, not current memory use;
  the measured per-process footprint is below the memory trigger.
- **ETS backends.** Consider CATree only under measured concurrent ETS
  contention, and decentralized counters only under measured counter
  contention.
- **Atom table reads.** Consider a lock-free read path only when atom-intern
  throughput appears in profiles.
- **VM-created atom accounting.** Route fixed atoms through VM admission when a
  higher-layer construction API can carry the VM handle without a global
  current-VM fallback.
- **Repeated-VM atom growth.** Before advertising indefinite creation of VMs
  with disjoint atom sets, define a host admission policy and observable
  aggregate usage. Process-wide canonical indices cannot be recycled safely.
- **TLS resumption.** Add it for a high-connection-rate deployment.
- **Scheduler scaling.** Revisit the acceptor-pool mutex after load
  characterization and per-pool GC after scheduler policies genuinely differ.
- **Unsafe performance features.** ADR 0009 requires each unsafe path to be
  default-off, feature-gated, and backed by a realistic Criterion benchmark
  showing at least 20% improvement.
- **Load representation.** Add streaming/mmap BEAM loading only when load time
  appears in benchmarks; change `SelectVal` storage only with Criterion data.
- **Executable wrappers.** Add a tiny wrapper fallback to `dreamvm link` when a
  target filesystem cannot use symlinks.
- **Dialyzer PLT time.** Treat full-PLT performance as a Gate-2 dispatch
  workload, not a Dialyzer-specific optimization.
- **OTP key parity.** Re-run per-surface key checks on every OTP bump according
  to [the OTP bump procedure](otp-bump-procedure.md).
- **Multi-tenant primitives.** Design atom partitions, ETS quotas, reduction
  budgets, sandboxing, and audit logs only for a concrete multi-tenant target.
  Current in-process DREAM is single-tenant.
- **libsctp helper entry points.** DREAM drives SCTP through plain `socket(2)`,
  so `sctp_bindx`, `sctp_connectx`, `sctp_peeloff`, and the address-list
  accessors are unavailable and `socket:info/0`'s `io_backend` reports its
  `sctp` slot as `undefined`. `peeloff` no longer needs them -- Linux exposes it
  as a `getsockopt(2)` that returns the new descriptor, which the classic
  `gen_sctp` host uses -- but `sctp_connectx` has no `socket(2)`-level
  equivalent and is what `gen_sctp:connectx_init/3,4,5` is waiting on.
- **Adversarial bytecode.** Harden for hostile input when production accepts
  untrusted BEAM files. Accidental malformed-input resilience remains required
  now; hostile-tenant isolation needs a separate process boundary.
- **wxErlang.** Design a deliberate feature-gated runtime integration for the
  generated `wxe` surface and its wxWidgets/display dependencies. This remains
  large host-gated work; it is not deferred until a product consumer appears.

## North star: erly NodeSubstrate convergence

- **Move the pg host onto `DreamSubstrateTx`.** The one host still driven by a
  Mode-A `erly_node_tokio::Node`, and the reason its pg tests fail today. The
  failures span `dreamvm-bif-pg::host_bif_dispatch`,
  `dreamvm-host-runtime`, `dreamvm-node::pg_cross_node_convergence`, and
  `dreamvm-acceptance::dynamic_member`. (Deliberately described by scope
  rather than counted: an earlier revision named twelve tests, seven of them
  in `dreamvm-host-runtime`, and the quarantine had to be widened to that
  crate's whole `tests::` module because several fail intermittently. A list
  built from one sweep's failures is incomplete by construction, and a count
  goes stale the moment the set moves.) `PgHost::join` monitors each member
  through its substrate, which the crate assumes is authoritative for member
  liveness. That Node is not: the members are DREAM *scheduler* pids it has
  never heard of. It was invisible while erly recorded monitors for unknown
  local pids and never fired them; once erly began answering `noproc`
  immediately, the DOWN routes into `on_member_monitor_down` and every member
  is reaped the instant it joins.

  Every risky assumption is checked, so the shape below is buildable rather
  than a sketch:

  - `PgHost<M>` is generic over `S: NodeSubstrate<Mailbox = M>` already;
    `erly_pg_host_tokio::PgHost` is only the alias
    `PgHost<erly_node_tokio::AsyncMailbox>`. DREAM wants
    `erly_pg_host_core::PgHost<HostMailbox>`.

    **The type parameter is not sufficient, and this is the correction that
    matters most (found 2026-08-01, before any code was written).** `PgHost`'s
    only constructor is `with_substrate`, which takes its identity from
    `substrate.spawn_local`. On `DreamSubstrateTx` that call mints an identity
    and *nothing else* -- no `ProcessTable` slot, no mailbox. Every job this
    change gives that pid then silently no-ops: `ProcessTable::register_name`
    returns `ProcessNotAlive` for a non-resident pid and both drain sites
    discard the error, so the scope-name binding never lands;
    `apply_host_monitor` bails on `!is_alive(from)`, so `PgHost::join`'s member
    monitor is dropped on the floor and the `MonitorDown` this whole item is
    built around never fires; a peer replying to our `self_pid` with
    `SendTarget::RemotePid` addresses a pid with no table entry; and the
    `RustHost` inbound seam has no mailbox to bind to.

    `global_host.rs` already states the rule in its drive-loop doc: a
    substrate-created host "would monitor from an identity with no mailbox and
    never see a `DOWN`". pg is in the same class as global and supervisor --
    it monitors, it registers a name, and peers address it at its own
    `self_pid` -- and those are precisely the two erly host cores that carry a
    `with_pid` constructor. `erly-pg-host-core` needs the third.

    So this item is **not dreamvm-only**. It needs `PgHost::with_pid(self_pid,
    mailbox)` in erly first, then a real resident process per scope
    (`SpawnChildRequest` round-trip, which makes scope creation async), then
    `DreamSubstrateTx::with_self_pid` per scope so `send_from` is
    per-scope-correct. One substrate per scope either way: `record_self_pid` is
    first-wins and feeds `send_from` on every outbound `HostOp::Send`, so a
    shared substrate would stamp every scope's protocol traffic with the first
    scope's pid and collapse two scopes into one peer identity on the far side.

    Sequencing consequence: **convert the test harnesses first, as their own
    chunk.** `mk_dispatch` and `mk_host` build no `ProcessTable` and no
    `Scheduler`, so nothing drains `HostOp`s. That is survivable while scope
    creation is synchronous -- the ops pile up unread -- but once it awaits a
    `SpawnChildRequest` reply those ~20 currently-green tests hang rather than
    fail.
  - `HostMailbox` is a phantom unit struct, so inbound arrives through
    `handle_event`, whose surface is exactly `SubstrateEvent::{Message, Cast,
    MonitorDown, NodeUp, NodeDown}`.
  - `HostOp::Send` routes `SendDest::RemotePid` / `RemoteName` into the same
    distribution queue as local traffic, so the cross-node discover /
    local_data / update protocol needs no separate path.
  - The `RustHost` seam (`inbound_tx` + `PendingMessageTracker`, as
    `gen_supervisor_host` uses it) delivers a resident pid's mail to the task,
    and `HostOp::Register` registers each scope name to its resident pid so a
    peer's `REG_SEND` to `{Scope, Node}` lands.

  What retires with it: the dedicated notification sink mailbox and the
  `Ref -> (subscriber, scope)` map (notifications become direct sends to the
  real DREAM subscriber pid), `enable_outbound_capture` /
  `drain_captured_outbound`, `PgOutbound` and its coordinator re-emission, and
  `recv_any_mailbox`. That is a per-turn drain and a hash lookup per
  notification gone, so the convergence should pay for itself rather than cost.

  It also closes a limitation `task.rs` documents today: a captured `ToPid`
  send carries no originating scope, so multi-scope cross-node convergence
  falls back to the default scope name. Sends originating from each scope's own
  registered resident pid do not need the guess.

  Until this lands, the affected tests are held out of the default nextest run
  by the quarantine block in `.config/nextest.toml`, so parallel work on
  unrelated subsystems has a green baseline. That filter is deleted in the same
  commit as this work; if any still fail afterwards they are new
  bugs, not candidates for re-quarantining. Nothing ships before this lands, so
  the exposure is to DREAM's own development rather than to any caller -- but
  anyone touching pg, process groups, or the host runtime in the meantime
  should treat the subsystem as broken, not merely untested.

  Rejected, with reasons, so they are not re-proposed: widening erly's
  `knows_local_pid` (reverts the original fix and reinstates the stranded-row
  hang); a speculative filter inside `PgHost`; and splitting `PgHost`'s
  substrate parameter into separate protocol and liveness substrates -- that
  reads as the right diagnosis, but once DREAM is on `DreamSubstrateTx` one
  substrate is authoritative for both, so the split would mean passing the same
  value twice forever. The documentation half is done: erly's
  `docs/crates/erly-pg-host-core.md` now carries a "What the substrate must be
  authoritative for" section stating the requirement, citing this incident, and
  recording the rejected split.

- Converge DREAM's VM substrate with erly's OTP service hosts on the
  `NodeSubstrate` seam after 1.0. ADR 0011,
  [`erly-boundary.md`](../stewardship/erly-boundary.md), and the
  [`dreamvm-node-substrate` scope](../crates/dreamvm-node-substrate.md) own the
  boundary.
- Wire the existing `dreamvm-code-server-cluster` two-phase state machine to a
  real three-node driver: register `CODE_SERVER_CLUSTER_NAME`, preload the
  candidate, route matching inbound `REG_SEND` events to `ClusterReload`,
  execute broadcast/commit/rollback actions, and expose a version query. The
  ignored `rolling_upgrade_live_cluster` test and the crate scope name the
  acceptance shape. This is an additive cluster-wide atomic reload; OTP parity
  remains per-node load plus `sync_nodes`.
  - Add the coordinator-side prepare timeout when wiring that driver. The
    participant side already has its bounded-prepare net (`Phase::Prepared`
    carries a `deadline`; `tick` self-aborts past it), but `Phase::Coordinating`
    has no deadline and `tick` has no coordinator arm, so a participant that is
    alive-but-silent, or a dropped `prepared` reply with no accompanying
    nodedown, parks the coordinator in `Coordinating` forever. Recommended
    shape: a `coordinate_timeout` in `ClusterReloadConfig`, a `deadline` on
    `Phase::Coordinating` set from `now` in `begin_coordinating` (threading a
    monotonic `now` into `submit`/`submit_rollback`, which today take no clock),
    and a `tick` arm that presumed-aborts on the deadline by broadcasting `Abort`
    plus `Rollback` -- the exact action the `on_nodedown` expected-node path
    already emits, and safe because no `Commit` is broadcast before all-prepared,
    so no participant can have committed. Two decisions must be settled against
    the real driver rather than guessed here: the default timeout value and its
    ordering against the participant `prepare_timeout` (the coordinator should
    abort at or before the participants self-abort), and whether a coordinator
    timeout presumed-aborts, retries, or commits the survivors -- the same
    partition-recovery axis already deferred at `on_nodedown`. Pre-consumer:
    this lands with the driver wiring, not before.

## Permanent non-goals

Changing these boundaries requires a fresh ADR and a real trigger.

- Reproducing OTP's undefined map or ETS iteration order. Normalize those
  results in differential tests; DREAM's stable order is acceptable.
- A DREAM-specific OpenTelemetry surface. Standard BEAM handlers still fire.
- C NIF ABI compatibility. Curated Rust implementations are the strategy under
  ADR 0025.
- Reimplementing every OTP module. Load OTP BEAM code and add native paths only
  where measured.
- Proprietary `mFn:M:F/A` VM extension hooks.

- `lists:zipwith/3,4` with an *improper* list argument raises the right
  class and reason but at the wrong time. OTP's clause matches on the
  lists and then calls `F`, so it applies the callback to every element
  of the common proper prefix before the improper tail raises; DREAM
  validates properness while flattening, so a doomed call runs no
  callbacks at all. Only observable through side effects in `F`. Fixing
  it means the continuation carries cursors rather than materialised
  vectors, and `ApplyFunContinuation` lives in `dreamvm-error`.

- **Benchmark `unsafe-arena` against the safe collector, on a quiet host.**
  ADR 0009 section 5 admits a feature-gated unsafe path only on a criterion
  benchmark showing at least 20% improvement against a named production
  workload, with the output committed and the claim reproducible.
  `dreamvm-gc/unsafe-arena` ships enabled by default in the `dreamvm` facade
  and has no such evidence.

  The existing benchmark cannot produce it in any feature configuration.
  `benches/gc_pause.rs` drives `ProcessHeap::gc_minor` / `gc_major`, the
  value-slice convenience entry points, which route unconditionally to the
  snapshot core; only the `Rootset`-driven `gc_minor_roots` /
  `gc_major_roots` reach the arena, and only once an arena is installed
  through the unsafe `install_arena`. So `cargo bench --features
  unsafe-arena` measures the same safe code as the default build and reports
  the same numbers. The bench header and `docs/crates/dreamvm-gc.md` now say
  so; the claim that the arena "can be evaluated against this baseline" is
  gone.

  Two things are needed and neither is a triage fix. **A workload:** the
  current bench allocates immediate integers, which neither collector
  copies, and ADR 0009 section 5 rejects a synthetic microbenchmark
  exercising the fast path and asks for a mapping to a named production
  workload (Phoenix LiveView, process churn, distribution round-trips).
  **A quiet host:** the threshold is a number that gets committed and cited,
  so it needs the interleaved repeated measurements `performance-bar.md`
  asks for and a dated note under `docs/perf/runs/`. A figure produced under
  agent-pool load would be worse than no figure.

  The harness is otherwise ready: `install_arena` is `pub unsafe`, a bench
  can allow `unsafe_code` under the feature, and `gc_minor_roots` is a
  genuine one-flag A/B (arena core with the feature, snapshot core without).

  If the measurement does not clear 20%, the ADR's own answer is that the
  unsafe path does not earn its place -- so the outcome to plan for is
  either evidence or turning the default off, not an open-ended deferral.

- **A `git checkout` inside an agent-pool slot silently destroys its
  build isolation.** The slot's `[build] target-dir` lives in a local
  edit to the *committed* `.cargo/config.toml`, held with
  `--assume-unchanged`; checking out any other commit restores the
  committed file and cargo then writes a full workspace target inside
  the worktree. Two slots hit this in one pass and one grew a 25 GB
  directory before `just gate`'s isolation guard noticed -- the guard
  runs too late to prevent it. `scripts/init-worktree-cargo.sh` repairs
  it, but the mechanism should not be losable -- `git stash` destroys it
  just as thoroughly, which cost a third slot 9.7 GB. Carry the override
  somewhere a checkout cannot reach (a `CARGO_TARGET_DIR` the slot's
  environment exports, or an untracked config path cargo also reads)
  rather than as an unchanged-marked edit to a tracked file.

- **`binary_to_term`'s decoder pays a malloc/free per small tuple.**
  `decode.rs`'s tuple build frame accumulates children into a `Vec`
  that `Term::tuple` then copies into its inline `SmallVec<[Term; 4]>`
  store and frees -- the same shape fixed on the `etf_to_dream` side,
  where it measured 2 allocations down to 1 for a 3-tuple and 6 down to
  3 for a `$gen_call` envelope. Left because the clean fix needs
  `dreamvm-term` to expose its `SmallVec`-backed store publicly, which
  couples the public API to `smallvec`'s semver. Worth its own decision
  with a profile behind it.

- **A wall-clock ceiling whose typical cost sits above half of it is
  already broken.** Four fixed in one day -- the identity-provenance
  probe (21-32s against 25s), the otp_zoo `mix test` leg (77-92s against
  120s), the sensitive-flag tracer collection (a flat 50ms sleep), and
  the Elixir metaprogramming leg (68-96s against 120s). Each was a
  constant picked once against one machine's timing that the workload
  then grew into, and each failed as a *product* failure -- "probe timed
  out", "dreamvm elixir timed out", `trace_tags=[]` -- rather than as
  load. The debugging cost is the tell: two of them cost an hour-long
  preflight each before anyone looked at the ratio.

  The ratio is mechanically checkable and nothing checks it. nextest
  already prints per-test durations and already flags `SLOW`; the
  ceilings are `Duration::from_secs(N)` literals in the test sources.
  A check that parses the two and fails when observed typical cost
  exceeds some fraction of its ceiling -- half is the obvious first
  guess -- would have caught all four before they were unlucky, and
  would catch the fifth. Worth pairing with a convention that a ceiling
  lives in a named constant carrying its measurement, which is what all
  four now do, since a bare literal at a call site has nowhere to record
  why it is that number.

  Note the distinction that makes the fix cheap: these ceilings exist to
  fail a *hung* process, not to police how fast the host is. Sizing them
  at several times typical cost loses nothing -- a genuine hang still
  fails, just later -- while sizing them near typical cost converts every
  busy afternoon into a red preflight.

### Distribution residuals

The register carries the row; the reproducer and the erly-side shape are here.

- **A cookie changed after boot does not reach the inbound handshake.**
  Outgoing handshakes resolve the cookie from the VM cookie store at dial time
  (`VmCookieResolver` -> `DistCookieResolver`); the acceptor still authenticates
  against the cookie erly's `bind` captured, so the two directions can disagree.

  ```erlang
  %% node under test, both engines
  {ok, _} = net_kernel:start([Sname, shortnames]),
  true = erlang:set_cookie(node(), newck77),   %% then idle

  %% a separate C BEAM node holding the new cookie dials in
  net_adm:ping(NodeUnderTest).                 %% OTP: pong, DREAM: pang
  ```

  Closing it needs erly's `DistListener` to expose a per-accept cookie (a
  resolver hook, mirroring `DistCookieResolver`) before any DREAM-side wiring;
  the cookie currently lives in `erly-erldist-tokio`'s listener as a plain
  `String` fixed at `bind`. Do not work around it by rebinding the listener --
  that changes the port and drops every established peer.

### Distribution seq-trace and spawn parity

The remaining items share the current `DistEvent::SpawnRequest` /
`PendingDistSpawnRequest` option-list representation and the behavior notes in
`docs/process/upstream-footguns.md`.

- **Seq-trace tokens on dist spawn (`DOP_SPAWN_REQUEST_TT` op 30,
  `DOP_SPAWN_REPLY_TT` op 32).** Genuine, six-crate vertical. The trap
  that makes it more than a field add: a dist spawn request is one wire
  signal but **two** seq-trace messages, so the sender bumps serial
  twice and the receiver decrements by one for the request event and
  then restores. Install the token without that arithmetic and the
  trace has a hole rather than an obvious break, so this needs a
  differential against a live peer, not a unit assertion.

  The arithmetic, read off OTP 29.0.5 so it does not have to be derived
  again:

  - Sender (`erts_dsig_send_spawn_request`, `dist.c:1855-1875`): bump the
    serial, emit a `send` event for `{spawn_request, Ref, From, GL, MFA,
    Opts}` addressed to the peer NODE; bump again, emit a second `send`
    event whose message is the bare argument list. The control tuple
    carries the token AFTER both bumps.
  - Receiver, spawn accepted (`erl_create_process`, `erl_process.c:12838-12872`,
    the `else` branch with no local parent): decrement the token's serial by
    one, emit a `receive` event for the same 6-tuple, set the child's clock
    and lastcnt to the decremented serial, then RESTORE the serial so the
    argument-list message (delivered to the child as an ordinary message)
    carries the undecremented value.
  - Receiver, spawn refused (`dist.c:2940-2965`, the `dist_spawn_error`
    label): the same decrement plus `receive` event, then `LastCnt = Serial`,
    then `erts_seq_trace_update_node_token` before emitting the `send` event
    for `{spawn_reply, Ref, error, Reason}`. The reply's control tuple
    carries that token.

  DREAM already has the token primitives this needs
  (`Process::advance_seq_trace_for_send`, `inherit_seq_trace_token`,
  `set_seq_trace_serial`) and `erly-erldist` already codecs ops 30/32 with
  the `trace_token` field, so the work is threading the token through
  `DistEvent::SpawnRequest`, `PendingDistSpawnRequest`, the reply path, and
  the two `client.rs` senders -- plus deciding how DREAM's receiver, which
  decodes the argument list in the router rather than delivering it to the
  child as a message, expresses OTP's second seq-trace message.

- **A wire-level improper spawn `Opts` is unreachable from a conforming
  sender.** `dream_dist_spawn_opts_diff.rs` now drives the improper-tail and
  non-list shapes end to end and pins that both raise `badarg` in the CALLER
  and leave the peer in `nodes()`, matching OTP. That is as far as a released
  VM can go: OTP's sender walks the option list and ends with
  `if (!is_nil(list)) goto badarg;` (`dist.c:5971`), so no
  `DOP_SPAWN_REQUEST` carrying an improper `Opts` is ever built. The
  receiver's `badopt` arm therefore only defends against a non-conforming
  peer and stays unit-tested. Reaching it end to end needs a hand-built
  distribution controller (`erlang:setnode/2` plus `dist_ctrl_put_data`)
  emitting a frame no released VM produces -- worth building only alongside
  other malformed-frame receiver coverage, not for this arm alone.

- **erly's node does not auto-reply `badopt` to a bad spawn request.** The
  improper tail now reaches `SpawnOpts::improper_tail` instead of killing
  the connection, but `erly-node-blocking` / `erly-node-tokio` still surface
  `NodeEvent::SpawnRequest` to the host rather than refusing it themselves.
  OTP answers `spawn_reply` with `badopt` and never surfaces the request at
  all. Strictly better than the old connection death, so a parity gap rather
  than a regression. Needs its own design and tests in BOTH node crates,
  which is why it was not folded into the codec commit.

## Recurring maintenance and research

- `mise-dream/README.md` still describes a 0.4.0-era layout with best-effort
  symlinks to the system `run_erl`, `to_erl`, and `erl_call`. DREAM now ships
  its own entries for all three and `dreamvm link` installs them, so the file
  contradicts current behaviour. It sits outside the documentation ladder, so
  neither `check-doc-links` nor `check-doc-style` looks at it.
- `crates/dreamvm-liveview/tests/bif_string_allocations.rs` now accepts two
  allocation counts (5 with safe cons cells, 6 with
  `dreamvm-term/unsafe-arena`) because workspace feature unification turns that
  feature on and no single pinned count holds in both builds. The per-static
  encoding cost differs too (3/segment vs 4/segment), so a delta-based pin does
  not help either. The stronger fix is to assert the invariant directly rather
  than by counting: check that the `&str` handed to `template/1` points into
  the caller's term bytes, and that the returned statics are the template's own
  `&'static` pointers. That proves borrowing regardless of allocator
  configuration. Same reasoning applies to the sibling
  `change_tracking_allocations` and `view_ctx_message_allocations` suites,
  which pin counts the same way and are only passing because nothing has
  shifted their baseline yet.
- Fold `docs/design/scheduler/sched-decomposition.md` and
  `scheduler-environment-decomposition.md` into `multi-scheduler-runtime.md`.
  Both are ~100 lines with no inbound references and open by deferring to it;
  they are appendices, not documents. Left in place during the docs refactor
  because merging prose is content work, not a move.
- Backfill `Status:` headers on the `docs/design/` pages that lack one (26 of
  43). The vocabulary is in `docs/stewardship/documentation.md`; `archive/` and
  `future/` are already done. Consider a checker rule once the backfill lands.
- Extend `cargo xtask check-doc-links` from code references to markdown. Three
  separate checks, none of them gated today:
  - **Relative links between markdown files.** A sweep over the 429 tracked
    `*.md` files currently reports zero broken, so this one lands clean and
    stays that way.
  - **Heading anchors.** Same sweep found one real breakage
    (`otp-parity-gaps.md` pointing at `#intentional-deviations` while the
    heading read `Intentional deviations: DREAM diverges deliberately`) and one
    wrong-depth link (`guides/install.md` reaching for `../README.md` when the
    heading was in the root README). Both are fixed. Note the checker must
    honour explicit `<a id="...">` tags: `upstream-issues.md` already uses
    seven of them precisely so its short stable IDs survive heading rewording,
    and a checker that only slugifies headings reports all seven as broken.
    Prefer that convention over slug-matching for anything cited from
    elsewhere.
  - **Reachability**: every tracked `docs/**.md` reachable from
    `docs/README.md`. This was ~130 orphans and is now zero, so gating it locks
    in the current state rather than requiring a sweep first. Generated trees
    (`perf/runs/`, `perf/experiments/`) are covered by generated indexes, which
    need regenerating when their directories grow.
- `examples/interop-testing/fixtures/factorial-oracle.toml` still records
  `otp_version = "29.0.1"`; it was not regenerated when the pin moved to
  29.0.5. The values are patch-stable so no test is wrong, but the provenance
  no longer matches the pin, and `cargo xtask check-version-stamps` does not
  cover example oracles. Regenerate it and decide whether example oracles
  belong in the stamp check.
- Re-baseline the compiler-throughput rows now that Elixir is 1.20.2. The
  release completes type inference of all constructs including
  cross-dependency inference, so the EEx-200 and Plug.Debugger rows measure
  something different than when they were taken.
  `Kernel.ParallelCompiler` `profile: :time` now reports per-module
  type-checking time, which splits the inference share out for free. Also
  evaluate the new `module_definition: :interpreted` compiler option for
  fixture compiles and the assembly producer (faster high-core builds,
  weaker stacktraces, anonymous-fun arity cap 20).
- The two committed Elixir `.beam` fixtures
  (`Elixir.DreamVM.LiveView.Adapter.beam`,
  `Elixir.DreamVM.Test.Clock.beam`) no longer embed builder-specific
  absolute paths: `cargo xtask normalize-fixture-paths` rewrites the
  `Dbgi` / `Docs` / `CInf` source path to the in-tree relative path via
  erly-beam-format's modify-and-rewrite surface (module_md5 unchanged),
  and both fixtures are clean in-tree. Run it after every `elixirc`
  regeneration. Remaining half: both fixtures sit outside
  `fixture_locations`, so nothing detects them drifting from their `.ex`
  sources. That drift detection is coupled to the deferred `.ex`-fixture
  provenance lane (the provenance mechanism covers `.erl` / `.S` only
  today); until it lands, regenerating these fixtures is a manual,
  unchecked step.
- On every OTP bump, run `cargo xtask bif-gap-sweep`, update
  `INTERP_DISPATCH_BIFS` if intercepts changed, and recheck
  `process_info`, `statistics`, `port_info`, and `system_info` keys.
- Watch `../erly` for drift. Make minimal DREAM-side accommodations and route
  erly defects to the erly workspace.
- When the current plan and concrete queue are thin, investigate one of:

  - stdlib coverage against pinned `erts/preloaded`, `stdlib`, and `kernel`;
  - first-day Mix flows: `mix new`, `deps.get`, IEx, tests, and releases;
  - `observer_cli`, `dbg`, `recon`, and `fprof` smoke tests;
  - Phoenix Channels, Postgres/Ecto, Presence churn, and file reload;
  - an OTP-version-bump dry run;
  - a measured workload under `docs/perf/`;
  - rolling release, partition/heal, application drain, and dynamic membership;
  - direct rebar3 `new`, Common Test, release, shell, and dependency tests;
  - representative Dialyzer and Typer PLTs;
  - distributed and hooked Common Test suites;
  - bounded Phoenix soak and structured reporting;
  - a pre-1.0 migration-documentation smoke test.
