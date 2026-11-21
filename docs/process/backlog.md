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

### Record off-heap message queue data

`process_flag(message_queue_data, off_heap)` is not recorded and
`process_info(Pid, message_queue_data)` raises `badarg`
(`off_heap_mailbox_matches_pinned_otp`, ignored as known-red).

### Close the remaining port link and backend gaps

`process_info(Pid, monitored_by)` and `monitors` for another process are
still empty lists.

### Finish the `tcp_inet` and `udp_inet` drivers

The classic drivers live in `dreamvm-port/src/inet` (see its scope doc), written
fresh from the pinned `inet_drv.c` and `prim_inet.erl`; `inet_backend = socket`
is no longer seeded. Open items:
- `dream_classic_driver_diff`'s two `wrapper_backend` cases expect `gen_tcp`
  and `gen_udp` to become undefined after `code:delete/1` and `code:purge/1`
  with an empty path; DREAM keeps them preloaded. That is code-authority work.
- `gen_udp_SUITE:read_packets` and `t_kernel_options` abort in
  `kernel_test_lib:start_node/3`'s `global:sync/0`, outside the driver (see
  the pid-order and remote-spawn items under correctness and parity work).
  `do_read_packets` itself passes with a C BEAM sender node.
  `gen_tcp_socket_SUITE` overruns its budget on a loaded host, its `socket`
  group (the NIF backend) being the slow part; that is host load, not the
  driver.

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
- **Optional distribution TLS in `dreamvm-node`.** Every `dreamvm-native` and
  `dreamvm-test` consumer builds `aws-lc-sys`, so it needs CMake and a C
  toolchain even when it never starts TLS distribution. `rustls` default
  features select `aws-lc-rs` through `dreamvm-node`, `dreamvm-distribution`,
  `tokio-rustls`, and erly's `erly-erldist-tls-tokio`, while the workspace pin
  asks only for `ring`. Put TLS distribution behind a `dreamvm-node` feature
  with one selected crypto provider. Disable default features on each `rustls`
  edge, then prove that a native-only consumer's graph has no `aws-lc-sys` in
  `check-sdk-consumer`.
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
  - implement event behavior for the accepted `running_ports` flag: OTP
    reports `{trace, Port, in | out, Op}` around each signal a process runs on
    a port in line (`try_imm_drv_call`, io.c), with the caller's
    `running_procs` `out` and `in` and the profile edges around them. The port
    events belong in the port table under its lock, so they order with the
    port's own `'receive'` events; that needs a trace sink through
    `port_call` and `port_info`, the port-call profile split into a
    before-and-after pair, and a late decision for a busy `port_command`,
    which runs no in-line call and so reports no edge. Also name
    a yielding BIF (`{erts_internal,
    binary_to_term_trap, 1}`) in `running` events;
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
  `gen_server` and supervisor execution in OTP bytecode; OTP's own `code`,
  `io`, `file`, `global`, `pg`, and `erpc` modules serve Rust processes too.

### Correctness and parity work

- **A heap test sees physical room, not OTP's.** Some DREAM objects are
  smaller than OTP's (a reference 2 words to `ERTS_REF_THING_SIZE` 3, an
  off-heap binary 2 to `ERL_REFC_BITS_SIZE` 8). The OTP-size accounting
  (`otp_extent.rs`) charges a measured message copy's surplus, but the heap test
  that decides when a process collects still compares the block's physical free
  words, so a process holding such objects collects later than OTP's and keeps a
  different split of live data and garbage. An `erl_eval` receiver of ten
  references reports `heap_size` 196 where OTP reports 199. Closing it means the
  interpreter and JIT heap tests (`test_heap`, `gc_test` in
  `jit/beam_jit_common.cpp`) compare OTP-size room, a hot-path change; objects
  code builds on the heap would then also need their surplus counted as they
  are built (a reference counts 4 where OTP's counts 5, a sub-binary 8 to 10).
  See the "Heap-block objects at OTP's size" row of
  [OTP parity gaps](../reference/otp-parity-gaps.md).
- **A remote `process_info(P, garbage_collection)` builds on the target's
  heap.** OTP answers a process-info request from another process in a message
  heap or a self-contained message fragment (`handle_process_info` in
  `erl_proc_sig_queue.c` via `erts_alloc_message_heap`), so the reply never
  touches the target's heap. DREAM builds the reply on the target's heap and
  rewinds it, which can make the target collect. The reply's earlier items are
  already on that heap when a later one is read: asking for `heap_size`,
  `total_heap_size` and `garbage_collection_info` together reports the
  collection's `heap_size` 12 words above OTP's.
- **A map built with literal keys allocates its keys tuple.** OTP's
  `i_new_small_map_lit` shares the literal keys tuple; DREAM builds one per map
  (see [OTP parity gaps](../reference/otp-parity-gaps.md)). Construction would
  point the map at the literal tuple, as the flatmap merge already adopts one.
- **An off-heap binary only a sub-binary holds counts as a whole binary.** A
  collection counts every off-heap binary object at OTP's eight words, where
  one only sub-binaries reach is OTP's three-word `BinRef`. The collector would
  need to know whether a term refers to the binary directly, which per-object
  counting does not see (see [OTP parity gaps](../reference/otp-parity-gaps.md)).
- **A receive costs 2 reductions where OTP's costs 8.** On the pinned OTP a
  probe's `receive` of one message is charged 8 reductions; DREAM charges 2.
  The charge points are OTP's `loop_rec`, `remove_message` and their signal
  handling (`beam_jit_remove_message` in `jit/beam_jit_common.cpp`,
  `erts_proc_sig_handle_incoming`); find which part makes up the difference
  before matching it.
- **A fun decoded before its code loads is not its entry's fun.** ERTS
  creates a decoded fun's entry at decode (`erts_put_fun_entry2`) and binds it
  when code with that `uniq` loads, so the decoded fun is `=:=` to, and hashes
  like, a fun that code makes afterwards. DREAM decodes a fun whose code is
  not loaded as a wire fun carrying its entry fields (`CLOSURE_FLAG_WIRE_FUN`),
  while the loaded code's funs carry their generation's `fun_entry_id`; term
  order already finds them equal, but `=:=`, hashes, ETS and map keys compare
  the different words. Calling the decoded fun through
  `error_handler:undefined_lambda/3` loads the code and runs it, but leaves the
  term a wire fun, so that re-bind does not close this. Closing it means
  reserving the `(module, uniq)` entry's id at decode, before any generation
  holds it, so decode and load mint the same words.
- **Large-map order of local fun keys.** A map of more than 32 keys orders
  them by `erts_internal_hash`, which hashes a local fun as its entry's
  `index` and `old_uniq` and its module atom's `Eterm`
  (`erl_term_hashing.c`). DREAM's `otp_map_hash` (`etf_wire/otp_hash.rs`)
  hashes the closure's generation word instead: consistent with `=:=`, but
  not OTP's value. Its callers, the HAMT build, lookup, insert, remove and
  merge paths in `hamt.rs`, `hamt_build.rs`, `hamt_merge.rs` and ETF decode,
  take a bare `RawWordSource` without the VM's `AtomTable`, so none of them
  can reach the fun identity table. Even with it, a module atom's `Eterm` is
  OTP's atom-table index, which DREAM reproduces only for the atoms OTP has at
  start-up, so only funs of those modules could match. The fix threads the
  fun table to these sites and mixes OTP's fields; a differential needs a
  fun of an OTP module (`fun lists:reverse/1` is external, so a local fun an
  OTP module returns) as a large-map key.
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
- **Literal-area release residuals.** The release path follows OTP, but
  `dream_max_heap_size_policy_diff`'s unread-message rows still differ where
  DREAM keeps an off-heap queue's messages on the heap (no heap fragments, so
  `mbuf_size` stays `0` and the copies land in `heap_size` or `old_heap_size`),
  where its off-heap binary reference is two words instead of OTP's eight (so a
  copy adds less to `memory`), and where `max_heap_size` checks a collection's
  result rather than its prospective size. A message rescued after its area was
  freed has lost the area's cold-handle carriers.
- **Incremental literal publication (perf phase decision).** Each publication
  copies the whole pool into a new contiguous snapshot. A release-build Elixir
  boot (`dreamvm elixir -e 'IO.puts(:ok)'`) made 185 publications copying about
  19.1 million words before module loads published lazily, and 128 copying about
  17.3 million after; publication took 36-44 ms of a 650-1300 ms boot (about 4-5%)
  on a loaded host. The candidate that keeps the JIT's `base + index` reads is a
  shared fixed-capacity `Arc<[AtomicU64]>` arena whose publication only raises a
  visible length, doubling into a new arena when full (about 0.5 million words
  copied per boot in a standalone model, 2-3 ms). It costs a refactor of the
  `&[RawWord]` slice-read API for literal space, about 800 call sites
  (`object_tail`, `space_slice`, `TurnRead`, `with_turn_read`), since safe Rust
  cannot view atomics as plain words; and epoch-gated reuse, because a freed range
  rewritten in a shared buffer breaks the rescue from a message's own snapshot, so
  a range may be reused only once no snapshot older than its reclaim is alive. A
  chunk table keeps snapshots immutable but adds a dependent load to every JIT
  literal read (about 2.5 times an L1-hit read).
- **Reference wire layout.** DREAM encodes a local reference's three id words
  as it stores them, so an alias carries its flags in the first word, above
  OTP's 18-bit `MAX_REFERENCE`, and is not OTP's five-word pid-reference. Map
  local references onto OTP's layout on encode and back on decode; the decoder
  can then reject this node's oversized first word as `dec_term` does
  (`dream_identity_provenance_lifecycle_diff`'s oversized reference row).
- **Pid order across nodes.** `compare.rs`'s `cmp_port_or_pid` orders every
  local pid before every external one, and two external pids by node slot
  first. OTP orders pids by serial, then number, then node (`pid_common` in
  `utils.c`). `global`'s lockers each sort `[self(), HisLocker]` into the lock
  id, so a DREAM node and its peer build different ids, neither lock is set,
  and `global:sync/0` waits forever with the peer `pending`. This blocks every
  corpus case that starts a peer through `kernel_test_lib:start_node/3`.
- **Remote spawn of a fun with a boxed free variable.** A `DOP_SPAWN_REQUEST`
  to a DREAM node whose fun closes over a tuple (`spawn(Node, fun() -> T end)`)
  kills the child, and the uncaught-exception report then panics the VM in
  `copy_owner_to_slab_rec` ("valid header in DetachedTerm::from_owner").
  The same fun sent as a message runs correctly.
- **Local fun equality after `binary_to_term`.** For a local fun `F`, even one
  with no free variables, `binary_to_term(term_to_binary(F)) =:= F` is `false`
  where OTP answers `true`.
- **Trace-session handle parity.** Validate `trace_session_create/3` name,
  tracer, and options, use monotonic weak identity and true Erlang reference
  semantics for strong handles, and scope handles explicitly per VM.
- **A priority exit signal to a remote pid loses its priority.** OTP sends
  `exit_signal/3` with the `priority` option to a pid on another node as
  `DOP_ALTACT_SIG_SEND` with `ERTS_DOP_ALTACT_SIG_FLG_EXIT | ..._FLG_PRIO`
  (`erts_dsig_send_exit2`, `dist.c`), and the receiver turns a trapped one into
  a priority message (`handle_exit_signal`, `erl_proc_sig_queue.c`). DREAM's
  `dist_exit_remote` hook carries no priority, so the exit goes out as
  `DOP_EXIT2` and arrives as an ordinary exit. Closing it means passing the
  option through `dist_exit_remote` to an ALTACT exit encoder beside
  `send_dop_altact_alias_exit`, and delivering an inbound `PRIO` pid exit with
  its priority. Accepted for the v0.8 push.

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
- **Embedded host boot through `init:boot/1`.** The CLI boots OTP's real
  `init`; the embedded host runtime still runs the scriptless
  `dreamvm_host_init` surrogate and `dreamvm_boot_driver`. Converge it on a
  generated boot script run by `erl_init:start/2`, with the host's
  applications and logger handler as boot-time applies, then delete both
  modules (see [`boot-startup.md`](../design/boot-startup.md)).
- **Prune retained lambda tables.** `dreamvm-core-code` keeps each purged
  generation's lambda descriptors for the funs that still name it, and never
  drops them. Prune an entry once no live fun references its generation, with
  cold-handle custody of fun references (see
  [`dreamvm-core-code`](../crates/dreamvm-core-code.md)).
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
