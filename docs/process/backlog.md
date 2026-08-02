# DREAM backlog

This is the durable queue for unfinished DREAM work. [plan.md](plan.md) names
the current direction, and the [roadmap](../design/02-roadmap.md) describes the
milestone outcomes. Remove an entry when it is complete; Git history and the
owning design or scope document preserve the result.

The four current focused programs have bounded sequencing and completion gates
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

## UNVERIFIED WORK ON MAIN -- read before trusting a green run

A session ended at its token budget with work merged but not verified. No
preflight has been run on this shape, in either repo. Treat the following as
suspect until each line is closed.

- **The pg nextest quarantine was DELETED without confirming the tests
  pass.** `.config/nextest.toml` no longer holds out the six pg entries
  (three `dreamvm-bif-pg` tests, the whole `dreamvm-host-runtime` `tests::`
  module, `two_dream_nodes_converge_pg_membership_over_the_wire`,
  `dynamic_node_join_and_leave_delivers_nodeup_nodedown_and_pg_converges`).
  A default `cargo nextest run` therefore runs all six. The first four were
  measured clean (five consecutive quarantine-bypassed runs at 482 passing,
  then three at 483). The two cross-node ones were **failing** when last
  measured and their fix is the unverified draft below. Expect red.

- **The cross-node harness drain is an UNVERIFIED draft** (commit subject
  `wip(dreamvm-node): UNVERIFIED draft of the pg cross-node harness drain`).
  Diagnosis is solid and independently confirmed: retiring the `PgOutbound`
  capture leg moved scope protocol traffic into the scheduler's
  `pending_dist_sends`, which the real drive loop drains
  (`driver.rs::flush_pending_dist_sends`, `runtime.rs`) but the hand-rolled
  harness pumps in `dynamic_member.rs` and `pg_cross_node_convergence.rs`
  never did. The draft gives them that leg. It was never run, gated, or
  repeated. If it does not work, the quarantine deletion above must be
  reverted **or** the tests actually fixed -- the quarantine block's own exit
  condition says a still-failing test after the substrate move is a NEW bug
  and must not be re-quarantined.

  Before trusting it, confirm the drain reuses the production
  `DistSendTarget` routing rather than a second copy in test code; a
  hand-rolled match there will drift from the real wire shape.

- **`cargo check --workspace --all-targets` passes in both repos.** That is
  the only thing verified about this shape. Nothing was test-run.

- **`PgOutbound`'s retirement is half-done, deliberately and visibly.** The
  pg substrate move stopped feeding it: `handle.rs::spawn_in_domain` creates
  the channel and immediately `drop(outbound_tx)`s it, with a comment saying
  why (a scope's sends now enter the scheduler's own distribution queue, so
  re-emitting them through the coordinator would put every protocol term on
  the wire twice). The type, the `PgOutboundEvents` receiver, and the
  coordinator's `flush_pg_outbound` drain all still exist and run against a
  permanently empty channel, and `Node::install_pg_host` still makes callers
  pass one. Finish the retirement: delete the type, the receiver, the drain,
  and the parameter. This is verified-but-incomplete, not suspect.

Everything else below is ordinary queued work.

## Current v0.8 priorities

v0.8 finishes Rust and BEAM interoperability, correctness at runtime
boundaries, the performance-parity program, and the test infrastructure needed
to maintain both. Public API contracts, correctness, and performance take
priority over broad packaging matrices. The release bar is the
[Rust interop release scenario](../rust-interop/09-acceptance.md#what-the-release-scenario-checks).

<a id="1-the-interop-buildout"></a>

### The interop buildout

ADR 0029 owns the architecture. Task guides live in
[`docs/rust-interop/`](../rust-interop/), and detailed known limitations live in
[`known-issues.md`](../rust-interop/known-issues.md).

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
  [`testing-experience.md`](../design/testing-experience.md). First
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

#### Structural programs

- **Gate-2 JIT.** Continue the module-level coverage program built around
  code-index-versioned per-MFA dispatch slots. The design is in
  [`gate2-jit-program.md`](../design/gate2-jit-program.md), with background in
  [`beamasm-architecture-study.md`](../design/beamasm-architecture-study.md)
  and [`gate2-capability-map.md`](../design/gate2-capability-map.md). The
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
- **Socket differential baselines vs the rebuilt pinned OTP.** The mise
  Erlang installs on the dev host were rebuilt 2026-07-16; the fresh 29.0.1
  `socket` NIF was built WITH SCTP extension support, so live
  `socket:info/0` / `socket:supports/*` now report sctp capability where
  the committed OTP-side sanity literals in
  `crates/dreamvm-cli/tests/dream_socket_module_diff.rs`
  (`dream_socket_global_info_tracks_live_descriptors_like_otp`,
  `dream_socket_support_queries_are_shaped_like_otp_and_truthful`) expect
  `undefined`/absent. Both tests fail deterministically on EVERY branch on
  that host -- the failure fires on the OTP-side sanity assert, before any
  DREAM comparison. Pinning the OTP VERSION does not pin the NIF's
  build-time capability detection; decide whether the baselines should
  tolerate both capability shapes or the differential should snapshot the
  oracle's capabilities at runtime.
- **Process-row end state.** Follow
  [`process-row-endstate.md`](../design/process-row-endstate.md). Both a boxed
  table and safe by-value checkout/check-in were rejected by matched message
  workloads; ring instructions rose 15.9% with checkout. Continue with small
  slot snapshots and fewer table calls, or measure a dense/indexed ownership
  representation that does not copy the lifecycle record twice per slot. Keep
  the existing `VecDeque` mailbox and fresh monitor references.
  `AwaitMailbox` and `AliasTarget::Channel` remain Rust-interop constraints.
- **Term-build arena.** Sequence the arena with the native-boundary payload
  copy work under [`term-build-arena.md`](../design/term-build-arena.md) and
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
- **Resource recovery through ordinary ETF.** Match OTP's ordinary
  `NEWER_REFERENCE_EXT` magic-reference path with a per-VM weak association
  owned by the Rustler resource domain and ETF runtime integration. Encoding
  records the association without adding a strong owner. Same-VM decoding
  recovers a still-live payload; an expired association decodes as an ordinary
  reference; another VM must never recover it. Cover all three outcomes and
  prove that retaining only the encoded binary does not retain the resource.
#### Measured lanes

- Reopen the bounded CRIU/Firecracker checkpoint experiment only under the
  [checkpoint and restore research contract](../design/checkpoint-restore.md).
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
  bounded park and migration handoff design.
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
  - apply `trace_pattern(on_load, ...)` to modules loaded after registration;
  - implement `trace_pattern` meta breakpoints and validate meta tracer modules
    against the available tracer implementation;
  - implement concrete port trace targets and event behavior for the accepted
    `ports`, `running_procs`, `running_ports`, and `scheduler_id` flags;
  - close the remaining match-spec action and multi-session flag-union edge
    semantics described in
    [`beam-observability-surface.md`](../design/beam-observability-surface.md).
  `lcnt` remains out because DREAM has no OTP-shaped locks to count.
- Measure the implemented `compile_pattern/1` Aho-Corasick path against the
  current bar.
- Run `scripts/perf-dist-throughput.sh` against live C BEAM with
  `PAYLOAD_LARGE >= 65536` to validate the large leg across fragmentation.
- On a quiet, memory-bounded host, run the Phoenix ping-pong, fanout, presence,
  HAMT, and X-register-scale measurements described in
  [`remaining-perf-rigs.md`](../design/remaining-perf-rigs.md). Use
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
- Fix erly's `erly-io-lib` intra-doc links before its next documentation
  preflight. Treat `erly-etf` as the leading 1.0 candidate and clean DREAM's
  thin wrappers first. Finish the `erly-sys` ADR 0008 oracle. Consume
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

- **Monitoring a remote pid without a distribution identity is dropped
  silently.** `apply_process_monitor` in `dreamvm-sched` returns
  `RemoteUnsupported` for an external target when the VM has no distribution
  identity, before recording anything in `monitors_out`. Every substrate
  monitor pushes `HostOp::Monitor` with no `ack`, and `apply_host_monitor`
  discards the outcome, so the caller sees success and the reference never
  fires. `erlang:monitor/2` delivers an immediate `noconnection` DOWN in the
  equivalent situation. Newly reachable from the global registry host, which
  now monitors remote registrations as well as local ones; the distributed
  path itself is complete (`MONITOR_P` out, `MONITOR_P_EXIT` and nodedown
  `noconnection` in). Either surface the refusal through an ack or synthesize
  the `noconnection` DOWN the way the unreachable-peer path already does.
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
- **Host eval entry ignores native BIF precedence.** `spawn_apply_trampoline`
  in `dreamvm-sched` resolves `module:function/arity` against the loaded module
  table only; it never consults `self.env.bifs`. Every route through that
  trampoline is affected: `Node::eval` and its `_mfa`/`_terms`/`_blocking`
  variants, `Fiber::eval`, typed `#[import]` wrappers, the KA-3 file device,
  and native-callback-into-BEAM. Targeting a function DREAM implements as a
  native BIF therefore raises `undef` with no module loaded, or executes OTP's
  `erlang:nif_error(undefined)` stub body when `erlang.beam` is on the code
  path. C BEAM returns the built-in's result for the equivalent `apply/3`
  (verified against the pinned OTP: `apply(erlang, atom_to_list, [ok])`
  yields `"ok"`; DREAM raises). This is the BEAM-side precedence invariant
  `crates/dreamvm-sched/tests/bif_precedence_over_stub.rs` already guards for
  `CallExt`, `apply`, `apply_last`, `call_fun` external, and the
  `erlang:apply/3` intercept -- the host entry is the one dispatch site that
  file does not cover. A likely-cheaper fix than duplicating the precedence
  check is to have the transient runner enter through the existing
  apply path rather than jumping straight into module bytecode. Extend the
  precedence test with the host-eval site as part of the fix (its module doc
  currently carries an explicit not-covered note pointing here), and drop the
  limitation note from `docs/known-limitations.md`, the calling-beam example
  README, and `docs/guides/calling-beam-from-rust.md`.
  **Severity is probably worse than the observed `undef`, and that is
  unverified.** The observed symptom is a loud raise because the shadowed
  `erlang.beam` bodies are `nif_error` stubs. Where DREAM's native BIFs are
  authoritative for a module whose loaded OTP body is real code rather than a
  stub -- `gen_tcp` / `inet` are the documented cases -- the same missing check
  would silently run OTP's bytecode instead of DREAM's implementation, which is
  a wrong-implementation path rather than a crash. This was reasoned from the
  dispatch code, not reproduced; establish it empirically before deciding
  priority.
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
- **TLS post-handshake control substrate (Design A).** `ssl:export_key_materials/4`
  (RFC5705 -- RADIUS/EAP, WebRTC, token binding), `update_keys/2`, canonical
  `prf/5`, and the staged handshake (`handshake_continue/cancel`,
  `{handshake, hello}`) all need the live rustls `Connection` after the
  handshake. rustls 0.23.40 exposes the right primitives
  (`ConnectionCommon::export_keying_material`, correct for TLS1.2/1.3, and
  `refresh_traffic_keys`); the blocker is DREAM-side. At handshake completion
  the `tokio_rustls` stream is consumed by `tokio::io::split` and, in active
  mode, a detached reader task owns the read half (`resource.rs:~1113`), so no
  `&Connection`/`&mut Connection` is reachable for a control BIF. **Design A:**
  reader-mediated control path -- the reader owns the unsplit stream and services
  export/update/refresh requests over a channel between reads (a `select!` over
  the control channel alongside the read, mirroring the existing shutdown-notify
  select), preserving the non-blocking recv/send property. Refresh mutates and
  must then drive a flush so the `KeyUpdate` reaches the wire. (Design B --
  KeyLog + hand-rolled exporter -- was rejected: duplicates rustls, has a TLS1.2
  `server_random` export gap, and does nothing for `update_keys`.) Staged
  handshake rides the same substrate; `sni_fun` already pauses at ClientHello on
  the VM (`verify_fun.rs` / `tls.rs:~2088`) as partial precedent. This is an
  ADDRESS-on-its-own-merits parity item, not consumer-gated; see
  `otp-parity-gaps.md`.
- **Argon2 direct-MFA version edge.** The reference C NIF accepts any `u32`
  version and includes it in the Argon2 initial hash. RustCrypto 0.5 models
  only versions 16 and 19. DREAM is exact for those versions (the package
  wrapper normalizes to 19) and temporarily returns `-26` for other version
  integers. Revisit when the backend can represent a raw reference version;
  do not fork or locally reimplement Argon2 solely for this uncommon direct
  NIF-stub call.
- **`rand` max-based `uniform_real_s`/`normal_s` divergence.** After the
  `exs1024` seeded-sequence fix, `rand:uniform_s/1,2` is byte-identical to OTP 29
  for all 8 algorithms. But `uniform_real_s/1` and `normal_s/1,2` still diverge
  from OTP on the MAX-based algorithms (`exs64`, `exsplus`, `exs1024`): real on
  the rare refill branch for the 64-bit-max algos, and broad for `normal_s`.
  Pre-existing; affects the shipped `exs64`/`exsplus`, not just `exs1024`. Distinct
  from the (now-fixed) seeded `uniform_s` item. Repro + analysis in the project
  memory `project_rand_maxbased_real_normal_divergence`.
- **Run a generated release `bin/<app>` wrapper directly.** DREAM boots releases
  natively via `dreamvm daemon --release-root <rel>` (which replaces the generated
  `bin/<app>` shell wrapper), so the native path already works and `OTP_VERSION` is
  now packed. The remaining surface is the *alternate* path: a user invoking the
  generated `bin/<app> foreground|start|ping|rpc|eval` script directly, which
  requires DREAM to impersonate OTP's `bin/` + `erts-<ver>/bin/` tool layout.
  Mostly launcher/PATH plumbing -- the runtime capabilities already exist (DREAM is
  a busybox-style multi-call binary via argv0 for `erl`/`erlc`/`escript`/`elixir`/
  `iex`; `erl_call` maps to the existing native `cluster rpc`/`cluster ping`).
  Needs a `mix release` + `rebar3 release` `bin/<app>` differential. Medium.
- **`heart` real watchdog.** Heartbeat-monitored auto-restart supervisor: needs a
  `HEART_COMMAND` exec + heartbeat-timeout substrate and the reboot-sentinel exit
  path (partial: the exit-1 reboot sentinel already exists for systemd/Docker).
  Today `-heart` is withheld from init_args, so `heart.erl` takes its "not
  configured" path with one startup warning (accept-and-warn, no hard error).
  Substrate item.
- **`run_erl`/`to_erl` detached-console PTY.** FIFO + PTY plumbing for the
  detached-console path; the existing `--pipe-to` run_erl-shaped FIFO wrapper is
  the seam to build on. Needs PTY/unsafe consideration. Substrate item.
- **`socket:sendfile` nowait + AF_UNIX follow-on.** The blocking `socket:sendfile`
  path landed (`prim_socket:sendfile/5`, differential-locked). Remaining: the
  nowait/`{select,_}` async path (`prim_socket:sendfile/4`) with a partial-send
  continuation over inet's PrimSocketRegistry select machinery; and `sendfile`
  over a modern `socket:open(local,...)` AF_UNIX socket (which needs modern-socket
  AF_UNIX support first -- itself unimplemented, distinct from the landed classic
  `gen_tcp {local,Path}`).
- **`file:sendfile/2` over a gen_tcp socket -> `#Ref` case-clause.** Incidental
  finding from the socket:sendfile lane (not yet chased): classic `file:sendfile/2`
  over a `gen_tcp` socket hits "no case clause matching `#Ref`" in `file.erl`'s
  `sendfile/8` fallback. Assess whether it shares the `#Ref`-shaped-file-handle
  root cause with the (now-fixed) `internal_get_nif_resource` path; add a
  differential.
- **SSL staged handshake** (`handshake_continue/2`, `handshake_cancel/1`,
  `{handshake, hello}`). The TLS post-handshake control substrate landed
  (`export_key_materials`/`update_keys`/`prf`), but staged handshake does NOT ride
  it: that substrate operates on a completed, split connection, whereas staged
  handshake must PAUSE at the ClientHello DURING the accept-time handshake, before
  the split and before the rustls `Connection` exists. The seam is the
  `sni_fun`/`verify_fun` accept path (`dreamvm-bif-ssl` `tls.rs:~2088`), which
  already pauses at ClientHello on the VM -- so precedent exists, but the general
  staged API is a separate, larger accept-path surface. Used by SNI-based cert
  selection and mid-handshake gating.
- **Port-monitor DOWN edge fidelity.** `erlang:monitor(port,_)` landed with exact
  common-case DOWN behaviour. Two edges remain: (1) the DOWN `Reason` is delivered
  as `normal` for port close + child-EOF (OTP-correct: a child's nonzero exit
  rides a separate `{Port,{exit_status,N}}` message), but an owner-process CRASH
  reason (e.g. `boom`) is not threaded to the port DOWN -- DREAM delivers `normal`
  there too. (2) `demonitor(Ref,[flush])` sweeps the mailbox, but a DOWN already
  sitting in the PortTable's pending queue from a concurrent port death
  (demonitor-AFTER-death race) isn't scavenged from that queue; flush-before-death
  (the common case) is exact. Both are `dreamvm-port`-scoped.
- **`close` should honor `SO_LINGER {true,0}` (send RST).** A socket set with
  `{linger, {true, 0}}` should send a TCP RST on `close`, not a graceful FIN.
  DREAM's classic close goes through tokio's split write-half, which sends a FIN
  on drop and ignores the linger option -- so a DREAM-to-DREAM escript can't force
  a client RST (which is why the `econnreset` recv-reason proof is a unit test
  driving a raw `socket2` peer, not an escript differential). `dreamvm-bif-inet`
  scope doc documents it. Fix: honor `SO_LINGER` at close (e.g. `std::net`/`socket2`
  setsockopt + a hard close path) so RST-on-close is observable.
- **Proper SCTP support (`gen_sctp` + modern-socket SCTP).** The capability shape
  is now parity (pinned OTP reports `sctp=false` on this host; DREAM matches,
  locked). Real SCTP behaviour needs an actual SCTP socket type + protocol
  semantics: `socket:open(inet, seqpacket, sctp)` returns `{ok,_}` on OTP (raw
  kernel SCTP socket) vs `{error,{invalid,{type,seqpacket}}}` on DREAM;
  `gen_sctp:open/1` returns `eprotonosupport` on OTP vs `eafnosupport` on DREAM
  (the error-atom alignment is a small bounded sub-piece; full `gen_sctp` is
  larger). Not bounded; its own lane if/when SCTP becomes a target.
- **Unix-domain DATAGRAM sockets (`gen_udp`/`socket` `{local,Path}`).** Stream
  `gen_tcp {local,Path}` landed; the datagram half returns `eafnosupport`. It is
  NOT a bounded mirror of the stream case -- `udp.rs` is inet-hardcoded down to the
  recv result type (`ReceivedDatagram = (SocketAddr,...)`, the active-mode reader,
  `connected`/`local_addr`), a critical path with extensive existing differentials
  (multicast/ancillary/active/connect/getstat). Own lane + full inet-UDP regression
  run. Concrete plan:
  1. `enum UdpBacking { Inet(Arc<UdpSocket>), Unix(Arc<UnixDatagram>) }` with
     `send_to(&data, DatagramPeer)`, `recv_from(&mut buf)->(usize,DatagramPeer)`,
     `local_addr()->DatagramPeer`; replace the `socket`/`sock_handle` fields.
  2. `enum DatagramPeer { Inet(SocketAddr), Unix(PathBuf) }`;
     `ReceivedDatagram = (DatagramPeer,...)`; `udp_recv_tuple` matches it ->
     `{IP,Port,Data}` vs `{{local,<<Path>>},0,Data}`.
  3. `bind_and_register_udp_socket`: branch on `{ifaddr,{local,Path}}` /
     `{ip,{local,Path}}` (reuse `tcp::local_addr_path`) -> `UnixDatagram::bind`;
     inet-only opts (multicast/tos/broadcast/recvmsg) error for unix.
  4. `dream_uds_datagram_diff` (open/sockname/send-to-path/recv-from-path, passive;
     active if the reader threads cleanly). OTP surface: `open`->`{ok,Port}`,
     `sockname`->`{local,<<Path>>}`, `recv`->`{ok,{{local,Path},0,Data}}`.
  Surface map (from inet-cluster's full read): the unix socket MUST live in the
  same `UdpSocketState`/`UdpRegistry` -- a parallel unix registry needs cross-crate
  scheduler wiring (`set_current_udp_registry`), so the enum-inside-`UdpInner` is
  forced. Three `UdpInner` fields become enums: `socket: Arc<TokioMutex<Option<Arc<UdpSocket>>>>`,
  `sock_handle: Arc<UdpSocket>` (NON-optional -- used by all sync setsockopt/option
  code; the sharpest ripple), `local_addr: Option<SocketAddr>`. Cross-file sites:
  open-opt parse + `bind_and_register`, `send_2/3/4/5`+`resolve_send_dest`+`udp_send`,
  `udp_recv`+`udp_recv_datagram` (nix recvmsg, inet-only)+`udp_recv_tuple`,
  `connect_3`, `close`, the active reader (all udp.rs), PLUS `bif_sockname_1`/
  `bif_port_1`/`try_udp_local_addr` in tcp.rs. Regression net: 354 inet lib tests +
  4 UDP differentials (ancillary/connect_recv/getstat/ipv6_multicast). A committed
  `#[ignore]` RED spec is on main (`crates/dreamvm-cli/tests/dream_uds_datagram_diff.rs`)
  -- the dedicated lane removes `#[ignore]` and makes it green. Real use:
  syslog `/dev/log`, systemd sd_notify.
- **Socket-option residue** (after the kernel-write gap that closed the classic
  setopts path):
  (a) `{deliver, port}` active-mode delivery shape -- OTP delivers `{S,{data,Data}}`,
  DREAM only models `{tcp,S,Data}`; the fix is in `dreamvm-resources`
  `socket_delivery.rs` (cross-crate), a real observable divergence worth closing.
  (b) `high_watermark`/`low_watermark` busy-port send flow control -- needs a
  busy-port backpressure model DREAM doesn't have (design-gated). (c) Modern
  `netns` -- silent no-move; needs privileged `setns(2)` (design-gated). `buffer`
  and `delay_send` are faithful/perf-only, not gaps.
- **Per-socket operation queues.** OTP's esock serializes same-class ops per
  socket (current + queue); DREAM arms readiness for all waiters so concurrent
  same-socket readers/writers race on the nonblocking retry. Observable only under
  concurrent same-socket ops (uncommon). Fix = per-socket per-class wait queue in
  `PrimSocketRegistry` (arm only the head, promote next on completion/cancel) -- a
  substrate addition, its own lane.
- **eldap / boot-eval scheduler wedge (real escript bug).** A second synchronous
  `gen_tcp`-backed op after a successful one WEDGES when the run queue goes fully
  quiescent between round-trips ("driver wedged after run queue drained"), on the
  escript/`-eval`/`-run` boot path ONLY -- `dreamvm-sched` `boot_executor`
  `drive_until_exit` wedge-detection at a legitimate passive `gen_tcp:recv` park,
  NOT the daemon's `Scheduler::run`. Found by the eldap VERIFY sweep (open+bind
  fine; the 2nd op -- search/close -- wedges); same family as the known gen_tcp
  boot-eval quiescence deadlock. eldap protocol/encode is parity. Escripts doing
  multi-op network sequences hang. Daemon-clean is architecturally implied but not
  HW-confirmed (needs post-boot dist/rpc infra). Highest-value remaining parity
  bug; repro in the `verify-apps` project memory.
- **c-backend full-parity-by-default flip (ADR-gated).** The settled defaults
  policy (`stewardship/posture.md`) ships the `dreamvm` binary with full OTP
  parity -- including the C-backed `re` (PCRE2) and `crypto` (OpenSSL) exotic
  tails -- on by default. Decided but NOT yet implemented; it is ADR-gated work,
  not a bare Cargo edit: (1) ADR 0021 necessary-FFI adjudication for the
  `c-pcre2` + `c-openssl` default flip (the CLI manifest already flags the flip as
  gated on it); (2) static-link libpcre2 + OpenSSL for the single-binary
  distribution; (3) add them to the from-source build prerequisites + the preflight
  check; (4) move the safe-Rust-backed algorithms to the native default first
  (X448 done; Ed448 stays c-openssl until `ed448-goldilocks` stabilizes). The
  `dreamvm-native` embedding crate keeps its compiles-anywhere default (C tail =
  `full` opt-in). `--no-default-features` remains the lean/safe opt-out.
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
- **Debugger substrate.** Add suspended-process register/stack inspection for
  `stack_frames/2`, `peek_stack_frame_slot/4`, `xregs_count/1`, and
  `peek_xreg/3`. Add `+beam_debug_info` flags and an executable-line table for
  `breakpoints/1,3` and `breakpoint/3` unsupported-module discrimination. See
  the `erl_debugger.rs` module documentation.
### Acceptance and test infrastructure

`just preflight` uses cargo-nextest for workspace tests. The remaining
developer-velocity problem is the serial `just acceptance` suite. Parallelize
it by isolating EPMD ports, node names, TCP ports, temporary directories, and
OTP-oracle processes. Then audit ignored oracle tests for safe parallelism. A
flake means the isolation is incomplete.

- Catch stale `dream.build.lock` files before the late preflight stages do.
  The seven committed build locks (`examples/*/dream.build.lock`,
  `examples/ported-nif/dream.build.rustler.lock`,
  `acceptance/tokenboard.dream.build.lock`) are generated artifacts whose
  content is a function of the live erly checkout, so one erly dependency edge
  that moves invalidates all of them at once. Assembly passes `--locked`, so a
  stale lock is a hard failure, and each is checked by a separate late
  preflight stage -- meaning they fail one at a time, a full assembly apart.
  Two rounds of this happened in one day: `ported-nif`'s two, then the other
  five, all missing the same `erly-erpc-host-core` entry. Nothing in
  `just gate` looks at them, and neither does anything early in preflight.
  Wanted: one check that assembles nothing and just compares each lock's
  package set against the current workspace resolution, early enough to fail
  in seconds rather than after the full test stage. Note the second round only
  surfaced because the pg quarantine let preflight reach those stages at all;
  before that it always died in `test (nextest)` first, which is exactly the
  kind of masking that lets a whole class go stale unnoticed.
- Add real differential fixtures for ring send/receive, gen_server ping-pong,
  alias reply/demonitor order, DOWN-before-reply, zero/finite/infinite timeouts,
  save-pointer signal conversion, priority ordering, and seq-trace propagation.
- Audit fixture tests that use `case Call of V -> V end` to force non-tail
  position; OTP 29 may fold it. Use arithmetic pins or another shape proven in
  the disassembly.
- Isolate or serialize embedded-runtime and live-OTP subprocess differentials
  under heavy parallel load. This includes the ignored `ct_run` oracles and the
  `dream_profiler_trace_diff` exit-flush race. Run them with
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
- Keep `just gate`'s SDK-consumer and lint steps from mutating example
  `Cargo.lock` files in the worktree; agents currently have to restore the
  churn by hand to keep commits clean.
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
- Re-audit the `socket:is_supported/1` capability table against what is
  actually implemented. `prim_socket:sendfile/5` ships
  (`dreamvm-bif-inet/src/socket_nif.rs`, `bif_ps_sendfile_5`), but the
  capability table reports `sendfile => false` in both the map and the
  single-key path, and the module comment still reads "socket sendfile are not
  hosted yet". OTP on Linux answers `true` (`prim_socket_nif.c`, `HAVE_SENDFILE`),
  so library code that branches on the capability takes its fallback path on
  DREAM while the BIF it is probing for exists -- a silent divergence on a valid
  input. Check every other flag in the same table for the same staleness,
  `local` in particular, rather than fixing `sendfile` alone.
- Correct two scope-doc claims that describe superseded behaviour. Both were
  found while triaging an audit round and neither was filed by the auditors.
  `dreamvm-persistent-term.md` still describes the table as
  `RwLock<HashMap<Term, Term>>` with clone-on-read; the code uses `OffHeapTerm`
  with detach-on-put and copy-on-get specifically so a putting process's GC
  cannot reclaim a stored cell, and the doc as written invites the exact
  regression the type exists to prevent. `dreamvm-port.md` says port monitor
  sets are unrepresented, but `monitored_by` is built from the real monitor set
  and only `monitors` is still empty.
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
- Make an unrecognised `oracle_tag` fail the oracle tests instead of skipping.
  The per-crate oracle runners dispatch each committed row by tag and fall
  through to `continue` when no arm matches, so a row whose tag is misspelled
  or whose arm was renamed never runs while the file still reads as covered.
  Confirmed in the `dreamvm-bif-maps`, `dreamvm-code-server`, and
  `dreamvm-persistent-term` runners; sweep the rest. The row is still
  regenerated from OTP, so the generator's drift check stays green -- what
  silently disappears is the assertion against DREAM, which is the half ADR
  0008 exists for. Fix: assert the dispatched count equals the committed row
  count minus each runner's documented skip carve-out, and fail on an unknown
  tag rather than ignoring it.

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

## Triggered work

These items have an explicit dependency, workload, or measurement trigger.
They are not permission to leave an observable pinned-OTP success unimplemented.

A dependency/workload/measurement trigger is legitimate **only for performance
work**; it is never a valid deferral for OTP-parity surface. ADR 0005 bans
consumer-gating: "No internal consumer yet" and "we'll get to it later" are not
valid deferral reasons. Parity gaps against the pinned OTP belong in
`docs/otp-parity-gaps.md` (as ADDRESS or VERIFY), not here -- do not file a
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
  [checkpoint and restore research contract](../design/checkpoint-restore.md),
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
- **OTP install layout.** Add `OTP_VERSION`, standard root layout,
  `erts-<version>` shims, `erl_call`, `heart`, `run_erl`, and `to_erl` when
  external release tooling requires them. Add mise/asdf integration after the
  layout stabilizes.
- **Native coverage counters.** Add per-line `code:get_coverage` counters if
  real tooling observes the native path. The form-patch fallback currently
  serves Mix and rebar3 cover.
- **Rand handler closures.** Complete handler-map fun values when the BIF
  surface can mint callable funs; seeded reproducibility already works.
- **Distributed application takeover.** Add `global:trans` serialization when
  a three-node partition/heal rolling-upgrade workflow needs it. This belongs
  to a future global host, not NodeSubstrate.
- **Native pg acceptor oracle.** Revive the formal wire oracle only if the
  deliberately unwired native `PgHostBifDispatch` returns. Working `pg.beam`
  behavior already has cross-node coverage.
- **Mnesia loopback heal.** Investigate EPMD-pinned rejoin timing or tighten the
  self-skip if the ignored
  `two_node_mnesia_add_table_copy_set_master_partition_matching_otp` test must
  run on this host. The non-heal two-node and fragmented-table path
  `two_node_mnesia_frag_distributes_matching_otp` are covered; see
  [`mnesia.md`](../design/mnesia.md).
- **Common Test breadth.** Add distributed `ct_peer`/`ct_master`, hook, cover,
  event-handler, shell/vts, and soak differentials when those workflows become
  release requirements.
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
  [`threaded-dispatch-feasibility.md`](../design/threaded-dispatch-feasibility.md).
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
- **SCTP.** Match the pinned OTP build's `{error,eprotonosupport}`. Implement
  `gen_sctp` if the supported reference build gains SCTP.
- **Adversarial bytecode.** Harden for hostile input when production accepts
  untrusted BEAM files. Accidental malformed-input resilience remains required
  now; hostile-tenant isolation needs a separate process boundary.
- **wxErlang.** Add wx bindings only for a product consumer and a deliberate
  runtime-integration design. Rust applications may compose another GUI.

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

- **`# Errors` and `# Panics` are a workspace sweep, not scattered
  gaps.** `clippy::missing_errors_doc` and `missing_panics_doc` are not
  in `[workspace.lints.clippy]`. Enabling them reports roughly 460
  missing `# Errors` and 290 missing `# Panics` workspace-wide (74 of
  the former in the distribution-and-node crates alone). Same shape as
  the double-hyphen rule: do it as one scheduled sweep with the lints
  turned on at the end so it cannot regress, not opportunistically.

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

### Distribution seq-trace and spawn parity (from the audrey pass)

Items left open by the cross-crate distribution chunk, each with an
evidence-backed design note in its commit history and
`docs/upstream-footguns.md`. Two have shipped: the reverse link-death
exit dropping the dying process's token, and the `DOP_SPAWN_REQUEST`
spawn-options item -- both on 2026-08-02. The options item left the part
of itself that lives in `erly-erldist` behind, which is the codec bullet
below rather than a survival of the original. Ordinals are avoided here
on purpose -- an earlier revision numbered the items and the numbering
rotted the moment one landed.

**Sequencing.** The spawn-options item shipped on 2026-08-02 and its
bullet is gone; it restructured `DistEvent::SpawnRequest`
(`dreamvm-resources/src/dist_inbox.rs`) and `PendingDistSpawnRequest`
(`dreamvm-process/src/table.rs`) to carry the whole option list, so the
spawn-token item is now the plain `trace_token` field-append it was
ordered to be, and the `badopt` reply its seq-trace path has to attach to
now exists. The erly half of the `set_net_ticktime` item runs free in
parallel with anything.

- **Seq-trace tokens on dist spawn (`DOP_SPAWN_REQUEST_TT` op 30,
  `DOP_SPAWN_REPLY_TT` op 32).** Genuine, six-crate vertical. The trap
  that makes it more than a field add: a dist spawn request is one wire
  signal but **two** seq-trace messages, so the sender bumps serial
  twice and the receiver decrements by one for the request event and
  then restores. Install the token without that arithmetic and the
  trace has a hole rather than an obvious break, so this needs a
  differential against a live peer, not a unit assertion.

- **Spawn-option `badopt` is now reachable but unproven end to end.** The
  `erly-erldist` codec gaps this entry used to describe are FIXED (erly:
  "stop rejecting spawn Opts shapes OTP accepts"). An improper or non-list
  `Opts`, a map-valued `{max_heap_size,_}` and a non-atom `{priority,_}` no
  longer fail the control-message decode, and `SpawnOption::GroupLeader` --
  an option OTP does not have -- is gone. dreamvm consumes the new
  `SpawnOptList` and routes the improper case to `badopt` via
  `parse_dist_spawn_opts`.

  What is missing is proof. Before the pair landed, dreamvm's improper-list
  `badopt` grammar was unreachable, so no test has ever driven a real
  improper `Opts` across the wire and seen the reply. Add one to
  `dream_dist_spawn_opts_diff.rs` (both the improper-tail and the non-list
  shapes, asserting the peer stays in `nodes()` afterwards). Until then the
  path is only unit-tested against a hand-built term.

- **erly's node does not auto-reply `badopt` to a bad spawn request.** The
  improper tail now reaches `SpawnOpts::improper_tail` instead of killing
  the connection, but `erly-node-blocking` / `erly-node-tokio` still surface
  `NodeEvent::SpawnRequest` to the host rather than refusing it themselves.
  OTP answers `spawn_reply` with `badopt` and never surfaces the request at
  all. Strictly better than the old connection death, so a parity gap rather
  than a regression. Needs its own design and tests in BOTH node crates,
  which is why it was not folded into the codec commit.

- **`set_net_ticktime`.** The native `net_kernel` host answers
  `get_net_ticktime` and has no setter, and a node-side setter alone
  would be churn -- OTP has a real transition protocol.
  `net_kernel_host.rs` is where the state machine belongs: milliseconds
  on the gen_server call against seconds in the API, rounding up to a
  multiple of tick intensity, `#tick{}` against `#tick_change{}`, an aux
  ticker for the transition window, the main ticker notified only when
  lengthening, and `{ongoing_change_to, T}` answering both a concurrent
  set and a plain `ticktime` query.

  Every element of that description was verified against
  `lib/kernel/src/net_kernel.erl` on 2026-08-01. What the entry omits is
  the fact that dominates its blast radius: **the tick loop is not in
  this repo.** `erly-erldist-tokio`'s transport holds `net_ticktime` and
  `tick_interval` as `pub(crate)` fields stamped at connect time with no
  setter, and `erly-erldist-blocking` has the same shape -- so this is
  the only one of the four that needs an erly change, a separate review,
  and a version bump before dreamvm can consume it. Start the erly half
  first; it is on the critical path and is independent of everything
  else here. DREAM's own builder already documents the immutability
  ("existing connections keep the interval negotiated when they were
  established"), and the CLI daemon hardcodes 60 while parsing but never
  using the `[kernel, {net_ticktime, T}]` sys.config tuple -- worth
  wiring in the same change, since the hardcode makes the feature
  untestable from the CLI.

  Note also that `crates/dreamvm-host-runtime/tests/net_kernel_roundtrip.rs`
  currently **pins the wrong answer** (`{error, not_supported}`). Updating
  it is part of this item's change set, not a regression it causes.

### A send does not move the seq-trace token's `LastCnt`; DREAM's does

Found on 2026-08-02 while building the live differential for the reverse
link-death token, against OTP-29 source and a running peer. Adjacent to
the parity items above but a `dreamvm-process` fix, not a distribution
one: it affects every path that calls `update_serial_for_send`.

DREAM models the token's `serial_prev` / `serial_curr` pair as belonging
to the token, so `SeqTraceToken::update_serial_for_send`
(`dreamvm-process/src/process.rs`) does `serial_prev = serial_curr;
serial_curr += 1`. OTP does not keep either number on the token. Both
live on the process -- `p->seq_trace_clock` and `p->seq_trace_lastcnt`
(`erl_process.h:1113`) -- and `seq_trace_update_serial`
(`erl_trace.c:920`) writes `SERIAL = ++clock` while copying `LASTCNT`
from `p->seq_trace_lastcnt` *unchanged*. Only a receive moves lastcnt:
`msg_instrs.tab:195-198` sets `lastcnt = arriving serial` and
`clock = max(clock, arriving serial)`.

DREAM already models the receive side correctly
(`Process::apply_inbound_seq_trace_token` cites those exact lines), so
the two agree on the common shape -- receive, then send. They diverge on
**consecutive sends without an intervening receive**: OTP emits
`(lastcnt=S, S+1)`, `(lastcnt=S, S+2)`, `(lastcnt=S, S+3)` where DREAM
emits `(S, S+1)`, `(S+1, S+2)`, `(S+2, S+3)`. A `seq_trace` tracer
reconstructs causality from lastcnt, so a fan-out from one process
renders as a chain in DREAM where OTP renders a star.

The shape of the fix is to move the two counters off `SeqTraceToken` and
onto the process, which is what OTP's field placement is telling you.
`seq_trace:set_token(serial, {Prev, Curr})` and `seq_trace:reset_trace/0`
write the same two process fields, so they move with them. The
reverse-link-exit differential
(`crates/dreamvm-cli/tests/dream_seq_trace_dist_link_exit_diff.rs`)
deliberately does not compare lastcnt, and says so in its header; extend
it when this lands.

## Recurring maintenance and research

- Re-baseline the compiler-throughput rows now that Elixir is 1.20.2. The
  release completes type inference of all constructs including
  cross-dependency inference, so the EEx-200 and Plug.Debugger rows measure
  something different than when they were taken.
  `Kernel.ParallelCompiler` `profile: :time` now reports per-module
  type-checking time, which splits the inference share out for free. Also
  evaluate the new `module_definition: :interpreted` compiler option for
  fixture compiles and the assembly producer (faster high-core builds,
  weaker stacktraces, anonymous-fun arity cap 20).
- Committed `.beam` fixtures embed the absolute path of the machine that
  compiled them. `Elixir.DreamVM.LiveView.Adapter.beam` carries a
  `slot-2` path under this machine's home; `Elixir.DreamVM.Test.Clock.beam`
  carries one under `/home/devuser`, a different user's home directory,
  shipped inside the DREAM binary via `include_bytes!`. `@compile
  :deterministic` clears `CInf` only; Elixir still writes the path into
  `Dbgi` and `Docs`, so a fix needs a canonical build path or a
  post-compile chunk rewrite. Both fixtures also sit outside
  `fixture_locations`, so nothing detects them drifting from their `.ex`
  sources -- fix that in the same change or the next drift is silent too.
- `mix hex.audit` reports bandit 1.11.1 in `plug_bandit`'s lock as
  HIGH-severity vulnerable (EEF-CVE-2026-65623: quadratic CPU blow-up
  reassembling fragmented WebSocket frames). Bump the lock.
- `embedded-child-tools::mix_can_reenter_the_embedding_binary_without_host_tools`
  is load-marginal by construction: a fixed 5s eval deadline around work
  that decompresses a 41.9 MB OTP archive and a 6.9 MB Elixir archive
  twice, in a debug binary. It fails under heavy parallel load and passes
  otherwise. Either raise the deadline to something the work can meet on a
  loaded machine or stop timing decompression inside the assertion.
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
