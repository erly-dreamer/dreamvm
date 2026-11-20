# DREAM backlog

This is the durable queue for unfinished DREAM engineering work.
[plan.md](plan.md) names the current direction, and the
[roadmap](../design/roadmap.md) describes milestone outcomes. Remove an entry
when it is complete; Git history and the owning design or scope document
preserve the result.

Focused programs with bounded sequencing and completion gates live under
[`docs/plans/`](../plans/). Keep this backlog for concrete cross-cutting work
outside those plans, and link rather than copy a focused plan when the same
item appears in a milestone queue.

Use the narrowest owner for new work:

- Put crate-local work in the crate's `docs/crates/<name>.md` deferred section.
- Put cross-cutting bugs and decided features here.
- Put unresolved current-milestone design questions in `plan.md` until decided.
- Put durable architecture decisions in an ADR.

A new difference from the pinned OTP behavior is a bug to fix immediately, not
ordinary backlog work. Run `cargo xtask bif-gap-sweep` after an OTP bump and
keep the standard-OTP-success versus DREAM-failure count at zero. Coverage
includes runtime behavior and the per-surface keys listed in
[the OTP bump procedure](otp-bump-procedure.md), not only exported BIF names.

## Current v0.8 priorities

v0.8 finishes Rust and BEAM interoperability, correctness at runtime
boundaries, performance parity on the Next-Gen Micro-Core (`dreamvm-core-*`),
and the test infrastructure needed to maintain them. Public API contracts,
correctness, and performance take priority over broad packaging matrices. The
release bar is the
[Rust interop release scenario](../reference/rust-sdk/acceptance.md#rust-boundary-evidence).

Current-runtime corpus qualification and remaining coverage are owned by the
[conformance plan](../plans/conformance-corpus-breadth.md).

### Re-record the two corpus throughput benchmarks on an idle host

`socket_ttest_SUITE` and `socket_traffic_SUITE` still lack recorded DREAM
failure reasons. Re-record them on an idle host and confirm stable reference
verdicts before interpreting timetrap-dependent failures. Existing case
verdicts alone cannot detect a changed failure reason.

### Three corpus suites stopped finishing

`efile_SUITE`, `socket_SUITE`, and `shell_SUITE` retain incomplete records
classified `ADDRESS`. Their notes identify the recorded aborts and
investigation steps; the classification is not a fix. Re-record on the current
runtime, preserve the actual waiter or timeout reason, and resolve any
reproduced cause. A partial record must not contribute agreement claims.

### Implement native code coverage as an optional capability

DREAM reports `code:coverage_support() == false` and answers every coverage
function as an OTP without `BEAMASM` does; OTP's `cover` module runs on its own
instrumentation and is differential-tested. Native `function`,
`function_counters`, `line` and `line_counters` coverage needs per-module
counters in `dreamvm-core-exec` and `dreamvm-core-jit`. `planned_native_coverage_matches_pinned_otp`
in `dream_code_coverage_diff` is the ignored acceptance test.

### Implement debugger support (`+D`) as an optional capability

DREAM reports `erl_debugger:supported() == false`, as OTP does without `+D`.
Attach, line breakpoints, enumeration, suspended-process inspection, and
run-time enabling need debugger flags, the `DbgB` table, and breakpoint
instrumentation in the executors. The ignored `planned_*` tests in
`dream_erl_debugger_diff`, `dream_code_get_debug_info_diff`, and
`dream_debugger_inspection_diff` are the acceptance tests.

### Raise the X-register limit and fix three known-red divergences

Four ignored differentials against the pinned OTP name these divergences:

- Every function of arity 65 or more fails to load (`RegOutOfRange` for X63
  and above) because `NUM_X_REGS` is 64; OTP allows arity 255 and 1024 X
  registers (`arity_above_the_x_register_file_matches_otp29`,
  `wide_get_map_elements_matches_otp29` in `dreamvm-core-jit`).
- A multi-pair `get_map_elements` that misses a later key writes none of the
  earlier destinations; OTP has already written them
  (`partial_get_map_elements_publication_matches_otp29`).
- `process_flag(message_queue_data, off_heap)` is not recorded and
  `process_info(Pid, message_queue_data)` raises `badarg`
  (`off_heap_mailbox_matches_pinned_otp`).

### Make process tracing deliver events, then trace to ports and sessions

`erlang:trace(Pid, true, [send, 'receive', {tracer, Tracer}])` emits no
`send`, `receive` or `procs` events on the core runtime even with a pid tracer,
and a `trace` flag set on another process only takes effect when that process
next runs. `trace:session_create/3` is undefined, so `dbg:tracer(port, _)`
crashes. Writing a trace message to a tracer port is wired
(`KernelTurnEvent::TraceDeliver` encodes the message and writes it to the port),
and `trace_ip_drv` matches the pinned driver, but the two ignored tests in
`dream_trace_ip_drv_diff` stay red until tracing itself works.

### Fix port tracing and spawn driver names

`dream_port_trace_lifecycle_diff` compares port tracing against the pinned OTP
and is `#[ignore]`d as known-red: `open_port({spawn, "tcp_inet"}, ..)` runs the
name as an OS command instead of opening OTP's driver, and `erlang:trace/3`
rejects ports and `new_ports`. Fix both, then remove the `ignore`.

<a id="1-the-interop-buildout"></a>

### Unsettled self-alias ordering needs a focused differential

`crates/dreamvm-cli/tests/dream_effect_script_diff.rs` settles every step, so
it compares delivered effects. Its historical unsettled self-alias divergence
needs a current reproduction on `dreamvm-core-actor`: an alias send followed by
`unalias/1` without an intervening receive previously delivered a message that
OTP discarded. Compare that unsettled shape directly against pinned OTP before
lifting the generator's pause.

### The interop buildout

ADR 0029 owns the architecture. Task guides live in
[`docs/reference/rust-sdk/`](../reference/rust-sdk/README.md), and detailed
known limitations live in
[`rust-interop-known-issues.md`](rust-interop-known-issues.md).

- **Joint runtime delivery.** Same-pid calls, unified actor mailboxes, linked
  application Rust, Rustler 0.37.4 compatibility, and performance qualification
  are tracked in the
  [runtime delivery plan](../plans/runtime-architecture-ceiling-removal.md) and
  [process contract](../design/process/rust-beam-process-convergence.md).
- **Pre-1.0 public SDK hygiene.** Keep `dreamvm-native` free of leaked internal
  heap or shim plumbing types, with zero legacy compatibility aliases.
- **Network compatibility.** Close the standard-OTP gaps recorded in the
  `dreamvm-bif-inet` scope: classic socket metadata, `prim_inet:open`, modern
  `socket` registry and global-control behavior, open options, and options that
  currently report success without taking effect.
- **Bulk-BIF continuations and direct `BifCtx` migration.** Migrate remaining
  peripheral BIFs (`crypto`, `zstd`, `jiffy`, `asn1`, `zlib`, `re`) from the
  transitional `CompatCallFrame` adapter to direct `BifCtx` kernels, and ensure
  long single-turn operations trap cooperatively with bounded per-turn budgets.
- **Attached native child hosts.** `NativeChildAttachment` fixes the node name
  and creation when it attaches, so a later `net_kernel:start` leaves Rust
  services encoding pids with the old identity. Its attached `CoreVm` has no
  code server, so `Node::eval` from a Rust service started on the command-line
  VM reports `Unavailable`.
- **Runtime-boundary audit.** Keep process-home lifecycle, node monitoring,
  timers, calls, replies, and eval behind scheduler-owned effects. In-process
  shutdown deadlines remain cooperative; hard preemption requires an OS process
  boundary.
- **Distribution policy.** Keep seed discovery, reconnect backoff, membership
  changes, rolling replacement, and application-aware migration in the policy
  layer rather than baking one deployment topology into the VM-local runtime.
- **Application-scale compilation and mixed-language assembly.** Keep
  `Node::compile_and_load` small and ergonomic for generated Erlang modules,
  while verifying self-hosted `Kernel.ParallelCompiler` and embedded
  `compile:forms/2` deadlines on the `dreamvm-core-*` runtime without widening
  test timeouts. Later packaging polish covers offline Hex/package-cache policy
  and explicit runtime-content manifests.
- **Child-command policy.** Replace temporary `PATH` links with a per-VM
  resolver at the port-spawn boundary so embedders can allow, deny, redirect,
  or delegate named commands while preserving ordinary OS child behavior by
  default.
- **Testing capabilities.** Cluster wrappers, connection fault injection, and
  virtual time (`SimDriver`) have landed their foundations; the
  [testing design](../design/testing/testing-experience.md) owns remaining
  replay forensics, invariant monitors, cross-boundary hooks, and property or
  differential assertions as real consumers need them.

### Performance parity

ADR 0023 and [`docs/perf/status.md`](../perf/status.md) track the qualified
benchmark rows across ring, `gen_server`, sieve, Mix compile, binary parsing,
counters, ETF, socket-list, NIFs, daemon scaling, distribution, and Phoenix
LiveView. Re-measure and profile on `dreamvm-core-*` before selecting an
optimization; post-cutover subsystem passes are tracked in the performance
map under `docs/perf/`.

#### Measured lanes

- Attribute reduction-accounting and wakeup hints with matched diagnostic
  controls; preserve default BEAM accounting and preemption.
- Extend [`subsystem-measurements.md`](../perf/subsystem-measurements.md) with
  distribution round trips, process-exit fanout, active tracing, cold
  file/code paths, and QLC before optimizing those areas, and recheck
  [`investigate-later.md`](../perf/investigate-later.md) against current code.
- Establish report-first throughput and zero-allocation borrowed-conversion
  floors for the Rust `crypto`, `jiffy`, and `zstd` replacements against their
  C references.
- Run `scripts/perf-dist-throughput.sh` against live C BEAM with
  `PAYLOAD_LARGE >= 65536` to validate large-payload fragmentation, and run the
  Phoenix ping-pong, fanout, presence, and HAMT rigs described in
  [`remaining-perf-rigs.md`](../design/testing/remaining-perf-rigs.md) on a
  quiet, memory-bounded host.
- Finish trace-tool compatibility:
  - maintain smoke tests for `observer_cli` and `etop`;
  - qualify the optional custom meta callback ABI against pinned OTP before
    extending the mandatory `enabled/3` and `trace/5` contract;
  - implement concrete port trace targets and event behavior for accepted
    `ports`, `running_procs`, `running_ports`, and `scheduler_id` flags;
  - keep process trace-session state ordered across explicit, `new`, spawn, and
    link inheritance, match-spec `silent` updates, and session destruction per
    [`beam-observability-surface.md`](../design/observability/beam-observability-surface.md)
    (`lcnt` remains out because DREAM has no OTP-shaped locks to count).

### Erly consumption

Fix `erly`-owned behavior at that owner and validate its affected DREAM
consumer without duplicating canonical identity types (`ADR 0004`).

- Consume `erly` crates as their DREAM consumers become active:
  `erly-trace-events`, `erly-tracer-client`, `erly-dist-pool-tokio`,
  `erly-process-info-tokio`, `erly-system-info-tokio`,
  `erly-persistent-term-tokio`, `erly-global-tokio`, `erly-anchor-tokio`, and
  `erly-net-kernel-tokio` (including `net_kernel:dflag_unicode_io/1` if needed).
- Finish the `erly-sys` ADR 0008 oracle, and consume `erly-code-blocking` and
  `erly-port-info-blocking` codecs when `erly` ships them.
- Do not call `erly-*-blocking` inside DREAM's async/scheduler paths. Keep BEAM
  `gen_server` and supervisor execution in OTP bytecode; `erly-*-host-core`
  crates serve native Rust processes over `DirectNodeSubstrate` and
  `QueuedNodeSubstrate`.

### Correctness and parity work

- **Bounded diagnostic rendering.** Bound formatting of huge failing ETF terms
  in Common Test / CLI stderr without truncating the underlying Erlang
  exception value.
- **Remaining modern SCTP helper boundaries.** Complete modern `socket`
  address-list connect behavior (`notsup` today after address decoding) against
  a provider-enabled OTP build and live peers.
- **Distributed application partition heal.** Qualify DREAM's `nodeup`
  hand-back against OTP (which leaves both halves running after a partition
  heals) using a harness that severs and restores links without immediate seed
  redialing.
- **Launcher flag semantics.** Qualify remaining `+B` break modes, `+K`, and
  `+M` behavior against the declared launcher contract using live PTY controls.
- **Native Windows and non-Unix portability.** Run paired `VmClock` laws and
  implement non-Unix `arg0`, stdio, and child-handle port spawn differentials
  on native Windows targets.
- **Crypto `notsup` audit.** Keep intentional absences aligned with pinned OTP
  under ADRs 0026 and 0027 (SRP and Ed448 remain behind the optional OpenSSL
  backend until mature constant-time / stable safe-Rust crates ship).
- **Argon2 direct-MFA version edge.** RustCrypto 0.5 models Argon2 versions 16
  and 19 (exact in DREAM) and returns `-26` for uncommon raw version integers;
  revisit when the upstream crate exposes arbitrary version numbers.
- **Trace-session handle parity.** Validate `trace_session_create/3` name,
  tracer, and options, use monotonic weak identity and true Erlang reference
  semantics for strong handles, and scope handles explicitly per VM.

- **Remote spawn group leader.** Close the ADDRESS row in
  [otp-parity-gaps.md](../reference/otp-parity-gaps.md#address-parity-gaps-to-close):
  carry the `DOP_SPAWN_REQUEST` group leader to the child, which both the
  child's I/O and the `Too many processes` report on a refusal at `+P` need.

### Acceptance and test infrastructure

- **Parallelize `just acceptance`.** Isolate EPMD ports, node names, TCP ports,
  temporary directories, and OTP-oracle processes so serial acceptance and
  ignored oracle suites can run safely in parallel without contention flakes
  (waived slow tests are guarded by `cargo xtask check-test-deadlines`).
- **Phoenix `_build` preflight prerequisite.** Ensure `just preflight` seeds or
  verifies `acceptance/phoenix_app/_build/prod/lib/dream_acceptance/ebin/dream_acceptance.app`
  so the five Phoenix probes in `crates/dreamvm/tests/` never skip silently on
  fresh worktrees.
- **Property and fuzzing differentials.** Add a property differential `xtask`
  (`proptest` over bytecode load/call, ETS match-specs, GC reachability, and
  ETF round trips), `proper_statem` coverage, and bounded `erlfuzz` soak runs.
- **Restore SCTP coverage on the validation host.** Live SCTP differentials
  (`dream_gen_sctp_diff`, `dream_socket_modern_ops_diff`) visibly skip when the
  host kernel lacks loaded `sctp` modules or pinned OTP lacks `HAVE_SCTP`
  (`libsctp` / `netinet/sctp.h`); full SCTP qualification requires both host
  kernel module support and an SCTP-enabled OTP build.
- **Requester exit before a linked remote spawn reply.** Add a two-node
  differential where the requester of a `spawn_request` with `link` or
  `monitor` exits before the reply arrives. OTP's `dist.c` resolves the
  orphaned relationship when the reply lands; check that DREAM's pending
  outbound spawn state does the same for the child and leaves nothing behind.
- **Wire-level improper distributed spawn `Opts`.** Conforming OTP senders
  reject improper `Opts` lists in the caller (`badarg`), so the receiver's
  `badopt` defense against non-conforming peers stays unit-tested unless a
  malformed-frame wire harness is built.

## v0.9 and pre-1.0 work

- **Executable wrappers.** Add a small wrapper fallback to `dreamvm link` on
  filesystems without symlink support.
- **Common Test distributed breadth.** Expand `event_handler`, shell/vts, and
  soak differentials beyond the already covered `?CT_PEER()` and
  `ct_master:run/1` suites.
- **Mnesia loopback heal.** Investigate EPMD-pinned rejoin timing on the
  ignored `two_node_mnesia_add_table_copy_set_master_partition_matching_otp`
  test (see [`mnesia.md`](../design/otp-surface/mnesia.md)).
- **wxErlang (`wx`).** Design a feature-gated runtime integration for the
  generated `wxe` surface and display dependencies (`observer_backend`,
  `et_collector`, `reltool_server`, and `erl_debugger` cores already work).

## Triggered work

A dependency, workload, or measurement trigger is legitimate **only for
performance or optional-ecosystem work**, never to defer pinned-OTP parity
(which belongs in [`otp-parity-gaps.md`](../reference/otp-parity-gaps.md)).

- **Opt-in mailbox and signal-queue caps.** Trigger: an embedder needs bounded
  mailboxes. Off by default (OTP has no count cap), a per-VM and per-process
  limit would exit the owner with `{message_queue_overflow, N}` or
  `{signal_queue_overflow, N}` at the receiving scheduler's signal-fold
  boundary, without dropping or reordering entries; see
  [mailbox memory and queue limits](../design/otp-surface/mailbox-oom-resilience.md).
- **SLH-DSA.** Add the 12 FIPS 205 families when a stable safe-Rust backend is
  available without introducing raw `openssl-sys` FFI.
- **Native authoring diagnostics and reviewed BIF cost overlays.** Improve
  macro diagnostics when public examples expose friction (see
  [`bif-authoring-ergonomics.md`](../design/native/bif-authoring-ergonomics.md)),
  and reopen reviewed reduction-cost overlays only for concrete BIF families
  with source-backed scheduler semantics.
- **Concurrent ETS and atom-read scaling.** Add sharded / lock-free ETS
  `read_concurrency` and `write_concurrency` backends or lock-free atom-table
  readers when multi-scheduler contention profiles select them, and define host
  atom-admission policy before supporting unbounded creation and teardown of
  VMs with disjoint atom sets.
- **TLS session resumption.** Add session resumption for high-connection-rate
  distribution or listener deployments.
- **Older-toolchain (`N-1`) OTP support, conditional.** Support an older OTP
  stdlib/bytecode target only with an independently resolved peer toolchain,
  dedicated corpus, and live differential matrix.
- **BEAM-facing test veneer revival.** Trigger: a BEAM-side test suite needs
  `dreamvm_test:*` clock control or Rust doubles. Prerequisites: capability-gated
  BIF presence in the core BIF table, so the module stays absent on a
  production VM
  ([ADR 0036](../decisions/0036-biftable-capability-axis.md)), and
  freeze/advance control over a live VM's kernel clock in
  `dreamvm-core-actor` / `dreamvm-core-exec`. The retired design is kept in
  [beam-test-veneer.md](../design/testing/beam-test-veneer.md).
- **Stable OOM hook.** Enable the allocator OOM hook once Rust's
  `alloc_error_hook` stabilizes.

## North star: erly NodeSubstrate convergence

- Converge DREAM's VM substrate and `erly`'s OTP service hosts cleanly on the
  `NodeSubstrate` seam per ADR 0011 and
  [`erly-boundary.md`](../stewardship/erly-boundary.md).
- **`[Cluster-2PC]` Live three-node `dreamvm-code-server-cluster` driver.**
  Wire the two-phase cluster reload state machine to register
  `CODE_SERVER_CLUSTER_NAME`, preload candidate modules, route inbound
  `REG_SEND` frames to `ClusterReload`, execute broadcast/commit/rollback
  actions, and pass the `rolling_upgrade_live_cluster` scenario.

## Permanent non-goals

Changing these boundaries requires a fresh ADR and a concrete trigger.

- Reproducing OTP's undefined map or ETS iteration order (normalize unordered
  outputs in differential tests).
- A DREAM-specific OpenTelemetry surface (standard BEAM telemetry handlers run
  unchanged).
- C NIF ABI compatibility (curated safe Rust implementations and the Rustler
  source shim are the strategy under ADR 0025).
- Reimplementing pure-Erlang OTP modules unnecessarily in Rust when `.beam`
  execution meets performance targets.
- Proprietary `mFn:M:F/A` VM extension hooks.

## Recurring maintenance and research

- On every OTP bump, run `cargo xtask bif-gap-sweep`, update BIF dispatch
  tables if intercepts changed, and recheck `process_info`, `statistics`,
  `port_info`, and `system_info` keys.
- Watch `../erly` for drift and fix `erly`-owned issues in `erly`.
- Periodically exercise first-day Mix (`mix new`, `deps.get`, IEx, releases),
  `rebar3`, `observer_cli`/`dbg`/`recon`/`fprof`, Phoenix Channels/Ecto/Presence,
  Dialyzer PLTs, and `+S {8,16,32}` stress runs.
