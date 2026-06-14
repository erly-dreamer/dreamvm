# DREAM backlog

The durable v0.6 queue. The rolling plan -- *Now* plus the
immediately-next item -- lives in `plan.md`; this doc holds
everything queued behind it.

v0.6 is the production-grade BEAM replacement milestone: full OTP
parity, no known incompatibilities, comparable-or-better perf vs
C BEAM, no DREAM-shaped extensions in scope. 1.0 follows v0.6 per
ADR 0007. See `docs/design/02-roadmap.md`.

> **RULE -- delete-on-completion (no tombstones).** When a chunk
> LANDS, its backlog entry is **REMOVED** from this file. The durable
> record is the git commit plus the design / scope / crate doc -- never
> a "-> LANDED" / "DONE" / "CLOSED" / "RESOLVED" / "(done)" marker left
> in place here. Marking an entry done instead of deleting it is a
> process error; this file is forward-looking only and carries no
> history. A forward entry MAY name a landed prerequisite when it
> genuinely sharpens the remaining work (e.g. "build X on the now-landed
> Y seam"), but a past-tense done-record is not a forward entry.

Division of labour:

- **Per-crate engineering detail** lives in each crate's
  `docs/crates/<name>.md` *Deferred* / *Out of scope* section.
  This doc carries a one-line pointer per such item.
- **Cross-cutting work** lives here in full.
- **Genuine open questions** stay in `plan.md` *Open questions*;
  this doc is decided-not-done only.
- **Out of scope** items are named explicitly so a cold reader
  sees what we declined.

**Grooming** rides chunk boundaries: close done (delete the entry
per the rule above), reclassify stale, promote ripe. This doc is
forward-looking; tombstones belong in git.

## Classification

Per `docs/stewardship/scope-and-completeness.md`:

- **v0.6-IN (BEAM-compat parity)** -- DREAM's observable behaviour
  diverges from C BEAM on a real `.beam` input. Must fix for v0.6.
- **v0.6-CONTINGENT** -- DREAM's *result* is BEAM-faithful; the
  *cost* differs. Lands only if the perf bar in
  `docs/stewardship/performance-bar.md` measures the gap.
- **ERLY-OWNED** -- primitive belongs in `~/projects/erly/`;
  DREAM consumes via thin wrapper.
- **v0.6-OUT** -- out of v0.6 scope per the reframe; named here
  so a cold pickup sees the decline.

---

# v0.6-IN -- BEAM-compat parity

## Substrate / scheduler readiness

> **Governing direction: `docs/design/multi-scheduler-runtime.md` +
> ADR 0014 (accepted).** The N-thread runtime design is the authority:
> N dedicated OS threads, one scheduler/thread over a shared
> `Arc<Environment>`, tokio separate for trap futures; Chase-Lev
> work-stealing (`crossbeam-deque`); per-scheduler MPSC inbox for
> cross-scheduler send. The entries below are the residuals the runtime
> buildout did not close.

- **Cross-table process migration mid-flight.** A *running* process is
  not migrated between scheduler tables once it materializes; the
  `Stealer` seam (`PriorityQueue::stealers()` / `Pool::stealers()`) is
  in place but the steal-on-idle migration policy + the
  migration-FIFO-flush loom harness are owed. Per ADR 0014 this is the
  H6 port-migration follow-on (ports also pin to their owner scheduler
  until it lands). See `multi-scheduler-runtime.md` "After R6".
- **Per-seam loom harnesses (ADR 0014 DoD).** The harnesses named in the
  design's "loom concurrency-test DoD" (work-stealing deque integration,
  `DistInboxRouter` sharding, `PortTable` notify race,
  `AsyncBifVmState` isolation, migration-FIFO flush) still owe coverage.
  The `SocketDeliveryRegistry` harness is the template.
  (Also tracked under Test infrastructure.)
- **Mid-run preemption (JIT only).** The *interpreter* preempts at
  function boundaries (`LatencyPolicy::should_yield(fcalls <= 0)` ->
  `InterpError::Yielded`); the gap is **JIT Tier 1**, which does not
  generate yield-safe suspension points. Per ADR 0014 this does NOT
  block multi-scheduler; it slots into the same `Yielded`
  machinery when the JIT becomes a headline execution path.
- **Closure-spawn child not scheduled.** After landing
  `erlang:spawn/1`, `unlink_ack_protocol_passes` still fails --
  parent's `receive {b_exiting, B}` times the scheduler-drain test
  out. SpawnIntent::Mfa is set with the closure's defining function
  + args=env; scheduler enqueues but child does not run. Suspect:
  env-only args pushed to x_regs but the closure entry expects them
  at offset != 0, OR child enqueued but the Unlink + 'go'
  signal/message race somewhere. Reproduce:
  `cargo test -p dreamvm-sched --test process_model_flags unlink_ack
  -- --include-ignored --nocapture` + trace child status across slots.

## GC + reduction model (K3 cluster)

The reduction-charging fidelity arc (target, gaps, ordered chunks,
observable-vs-latitude split) is decided in
`docs/design/reduction-cost-model.md`. The entries below are the
remaining work items.

- **GC reduction-cost charging (Chunk 1, observable must-fix).** OTP
  charges `gc_cost(live, resize)` reductions for GC work
  (`erl_gc.c:219`); DREAM's slot-boundary GC charges zero. Add
  `GcStats.reduction_cost` + charge it at the scheduler GC site;
  un-ignore `gc_reduction_count_oracle.rs` + tighten
  `gc_accounting_oracle.rs`. See the design doc.
- **Allocation-pressure GC trigger -- `need` parameter + inline
  allocate-path trigger.** Best landed with GC reduction charging; not
  required for correctness because the young generation is a
  grow-on-demand `Vec`.
- **Live-tagged x_reg root subset (flip-OFF default only).** The
  flip-OFF default GC root set still includes all 1024 x_regs; OTP
  narrows to the `live` operand only. Over-conserves binaries in dead
  registers. The flip path (`unsafe-arena`) is DONE -- C12's
  `resume_live_x_extent` narrows to the resume op's live bound
  (c4-copying-collector.md 9.11.15); porting the same model to the
  flip-OFF default is low-priority (snapshot model is correct either way).
- **C4 default-ON blocker: flip `Dispatcher::run` codegen/layout regression
  (fib / factorial no-GC fast path).** Enabling `unsafe-arena` regresses
  fib/factorial-shaped fixnum/bignum recursion ~46-48% on the bench host even
  with NO GC (`Vm::call` path, no scheduler/rootset) -- a flip-wide LLVM
  LAYOUT perturbation of the 70KB `Dispatcher::run` (+2.7% larger flip-ON; the
  flip-divergent term Drop/Clone glue lands in cold cleanup arms and nudges the
  hot loop's layout), NOT the rootset (C12) and NOT the term clone/drop path,
  the alloc helpers, the `ProcessImpl` layout, or codegen-units (C13/9.11.16
  REFUTED all four with controlled measurement). The fib hot-path source is
  provably flip-identical. SOLE remaining C4 default-ON gate. **Needs a HARDWARE
  PROFILER** (perf cycles+branch-misses+icache to localise the perturbed cache
  line / branch -- unavailable in the C13 environment) and likely a
  dispatch-architecture attack on the "dispatch_loop LLVM ceiling": split
  `Dispatcher::run` so fib's hot opcodes live in a small layout-stable inner
  loop insulated from the flip's cold-arm growth. A distinct dispatch chunk with
  its own design, NOT a term-crate or rootset pass.
  See c4-copying-collector.md 9.11.16.
- **Per-pool GC variation** (multi-scheduler concern).
- **Old-gen initial capacity.** Currently `2 * INITIAL_HEAP_SIZE`
  (466 slots); BEAM starts at 0. Subtle but observable.

## Term representation

- **Narrow `Term` follow-ons (N4, N5) -- GOVERNED BY ADR 0013
  (Accepted).** The tagged-word flip (N0-N3) landed; `Term` is now a
  tagged 8-byte word. Remaining on the ADR 0013 roadmap: **N4**
  (bignum/float boxing perf guard) and **N5** (magic refs -- the
  ETS-compiled-MS / `re:compile` / `binary:compile_pattern`
  `is_reference/1`-true fix, see the magic-ref item below; the boxed-ref
  payload gains a magic-payload slot + a `Ref -> program` side table).
  **Read ADR 0013 + `docs/design/narrow-term-n3-playbook.md` before
  touching any Term-representation / magic-ref / X-reg-scale item
  below;** Term-rep changes still serialize (no two run concurrent).

- **Native-record "always false" site inventory.** DREAM has no
  native-record (OTP 29) representation; the stance is encoded in
  FOUR places that must all flip together when the repr lands:
  `erlang:is_record/1,2,3` (dreamvm-bif-erlang `type_tests.rs`) and
  the `is_any_native_record` / `is_native_record` /
  `get_record_elements` / `is_record_accessible` opcode arms
  (dreamvm-interp). Each site cites this stance; this entry is the
  single list so the native-record chunk misses none.

- **Bit-level binary residuals.** The `Repr::BitBinary` representation
  is built (see `docs/design/bit-level-binary-representation.md`).
  Remaining: the zero-copy-send perf follow-on below.
- **Refc-binary repr / zero-copy send -- bit-binary chunk 6.** The
  `BitBinary` `Arc<[u8]>` backing serves this; binary cloning on send is
  a measured Phoenix HTML broadcast cost. Perf follow-on, behind a
  criterion benchmark.

## Distribution

- **In-process EPMD test harness -- DONE (harness half).** The
  `dreamvm-test-epmd` `EpmdGuard` now binds the erly-owned in-process
  EPMD daemon (`erly_epmd_host_tokio::EpmdHost`) on an ephemeral loopback
  port instead of shelling out to the external OTP `epmd` binary. The
  external-binary dependency, the `otp_command` builder, the
  pick-and-bind race gate, and the `epmd_available()` self-skip are
  removed; the ~27 dist/node acceptor tests that previously skipped when
  `epmd` was absent are un-gated and now always run. Round-trip coverage
  (`tests/in_process_roundtrip.rs`) proves the daemon answers
  `ALIVE2_REQ` + `NAMES_REQ` + `PORT_PLEASE2_REQ` and unregisters on
  connection close, with no OTP binary. **Production embed -- DONE
  (CB-5).** The production `dreamvm-cli daemon` now self-hosts EPMD: in
  standard (non-bypass) mode it binds `erly_epmd_host_tokio::EpmdHost`
  on the configured EPMD address (default `127.0.0.1:4369`), serves it
  for the daemon lifetime on the daemon's own runtime, and shuts it down
  cleanly on teardown -- then registers itself against it via the
  unchanged `EpmdClient` lifecycle. A `--epmd-mode auto|embedded|external`
  toggle (`[dist] epmd_mode` / `DREAM_EPMD_MODE`; default `auto`) mirrors
  OTP `erl`'s first-node-starts-epmd behaviour: `auto` embeds when no
  external EPMD answers the address, else uses the running one. The
  `ERL_DIST_PORT` bypass path is untouched (no EPMD), and `--epmd-mode
  external` keeps the historical require-an-external-epmd contract.
  `dreamvm doctor`'s `check_epmd` reports "external reachable OR DREAM
  embeds its own on boot". Coverage:
  `crates/dreamvm-cli/tests/embedded_epmd.rs` boots the real daemon
  binary with NO external epmd and asserts discoverability via the real
  EPMD wire (PORT_PLEASE2 + NAMES with `erly_epmd_tokio::EpmdClient`),
  plus the external-fails-without-epmd and ERL_DIST_PORT-skips-epmd
  guards.
- **Dist fragmentation wire-format defect -- FIXED (erly + DREAM
  consumer).** The 64 KiB+ frag path nested a spurious `131 'D'`
  dist-header inside the FRAG_HEADER (a silent BEAM-divergence, ADR
  0008: a C BEAM peer logged `got a corrupted distribution header` and
  killed the channel at exactly 65536 bytes). Fixed in erly's shared
  codec (`erly-erldist::encode_fragmented`/`decode_reassembled` now emit
  the OTP START frame `131 'E' seq frag | NumberOfAtomCacheRefs ...`
  with no nested `131 'D'`, proven vs real OTP-29). DREAM consumes it
  via the path-dep; the wire-format regression
  (`crates/dreamvm-distribution/tests/dist_fragmentation_wire_format.rs`)
  is now un-`#[ignore]`'d and green. Residual: run the end-to-end
  `scripts/perf-dist-throughput.sh` large leg (`PAYLOAD_LARGE >= 65536`)
  against a live C BEAM peer to confirm the throughput rig completes
  (needs the live-peer rig; the wire-format correctness is already
  proven by the regression test + erly's OTP differential).
- **Distributed-spawn residuals.**
  - **DREAM-as-INITIATOR + true two-DREAM-daemon.** DREAM driving
    `spawn_request/4` as the initiator end to end from inside a running
    daemon (not just the unit paths), and a full two-DREAM-daemon pair.
    Needs the acceptance suite to gain a second live DREAM daemon with a
    control-plane (pairs with the alias/monitor + timer-ref two-node
    residuals below). Candidate when the acceptance harness grows.
  - **`erts_link_dist_insert` failure window** (degenerate race): OTP
    sends `link_exit_noconnection` if the dist-link insert fails on a
    mid-spawn disconnect; DREAM's `dist_links.insert` cannot fail. Out
    of scope for single-tenant resilience; note only.
- **`rpc:call/4`** end-to-end. Requires `erly-rpc-tokio`
  integration + `user` process for I/O. ERLY-OWNED on the
  protocol side; DREAM wires it up. (`dreamvm-distribution.md` C3)
- **Distribution group leader + I/O routing.** The `user` process +
  remote IO group leader for distributed `io:format` and `rpc:call`
  output capture. The `DOP_GROUP_LEADER` opcode is wired; the full
  IO device routing defers until the `user` process is built.
- **Cross-node creation tracking across reconnects.** A remote node
  restarting *while* a peer holds its pids (and the dist connection
  never fully drops) requires per-peer-node creation history across
  reconnects. Promote when a real consumer hits it.
- **Cross-node `{alias, demonitor}` 2-node daemon differential.** A
  true two-node daemon test that mints a real alias/monitor, bounces the
  ref through a live peer, and asserts cross-node demonitor + alias-send
  against C BEAM (pairs with the timer-ref two-node residual below).
- **Timer surface residuals.** No two-node acceptance test bounces a
  timer ref through a peer and cancels (candidate when the acceptance
  harness next grows); `TimerWheel::set_node` has no production caller
  (dead-ish pre-1.0 API; only matters if dynamic dist-up via
  `net_kernel:start/1` ever lands, at which point DREAM's pre-dist
  sentinel-keyed timers would epoch-split where OTP's internal refs
  survive `setnode`).

## Process model + signals

- **Off-heap signal-queue length cap.** The on-heap `max_heap_size`
  msgq word accounting (BEAM-faithful fold) and the additive
  `max_message_queue_len` cap both landed (M1-M4). The remaining open
  item is the *off-heap* signal queue: incoming signals that have not
  yet been moved into the process mailbox are not bounded by either cap.
- **`sequential_trace_token` live 5-tuple not reconstructable cross-process.**
  `{sequential_trace_token, [] | {Flags, Label, Serial, Sender, LastCnt}}`.
  DREAM now returns `[]` (correct OTP absent-token sentinel). The live
  5-tuple requires the sender Pid from `SeqTraceToken` (layer 7 state).
  Full implementation deferred until cross-process execution state is
  reachable at layer 6. OTP source: `erl_bif_info.c:2161`.
- **`process_flag(error_handler)` already wired**, but module-loaded
  dispatch fallback still needs more empirical coverage of Elixir's
  `Kernel.ErrorHandler` path.
- **Process flags stored-but-ignored audit.** `process_flag/2`
  accepts flags that DREAM stores but does not fully act on
  (`priority`, `async_dist`, `message_queue_data`). Re-audit
  periodically.

## BIF surface gap-fill (erlang module)

- **`erlang:process_display/2` stack dump unimplemented.** Prints
  "stack dump not yet implemented" (`crates/dreamvm-bif-erlang/src/
  process.rs` ~line 7218). Low-value introspection BIF; OTP writes the
  process's stack backtrace to stderr. P2. Surfaced by the 2026-06-14
  readiness re-audit.
- **`erts_internal:purge_module/2` `prepare`/`complete` are no-ops.**
  `crates/dreamvm-interp/src/dispatch/runtime_erts_internal.rs` ~line
  124 (`TODO(Phase 3)`): the two-phase code-swap `prepare`/`complete`
  ops return `true` without wiring into real old-generation tracking --
  a silent partial under the R-series, not an honest error. Wire into
  the two-version current/old model or return a tracked error. P1;
  sits beneath the R-series release-handler work. Surfaced by the
  2026-06-14 readiness re-audit.

- **Fabricated-shape sweep for NIF-surface BIFs -- `prim_file` paths
  only (remainder).** The bug class: a shipped NIF-surface BIF whose
  contract was invented (return shape or argument acceptance diverges
  from the C `nif_funcs[]` impl) and then pinned by a test that drove
  an inner helper with a self-invented shape rather than the
  registered BIF with the OTP wrapper's exact call shape. `prim_buffer`,
  `prim_inet` shims, and `erts_internal` were swept and verified clean
  (return shapes match the OTP C impls; tests drive the registered BIF
  through the real `BifTable` with the wrapper call shapes -- see
  `crates/dreamvm-bif-erlang/tests/{prim_buffer_bifs,erts_internal_bifs,
  prim_tty_nif_shapes}.rs` and `crates/dreamvm-bif-inet/tests/
  prim_inet_nif_shapes.rs`). The two surviving erts_internal
  divergences (`prim_tty:wcswidth/1` arg-shape, `erts_internal:
  get_creation/0`) are deferred under *NIF-surface sweep residuals*
  below. `prim_file` is owned by the file-I/O stream; its NIF surface
  (`read_file`, `read_file_info`, `list_dir`, `write_file`, `rename`,
  etc.) still needs the same return-shape + arg-acceptance pin against
  `erts/preloaded/src/prim_file.erl` + `efile_*` driver returns. See
  the test-discipline stewardship note (2026-06-11).
- `phash2` for Resources (DREAM-additive extension; stable zero
  hash preserved for now; promote when a consumer observes a
  collision gap).
- **Tracer side, still open**: IP-tracer port wiring; `call_time`
  per-MFA accumulator (`:eprof` substrate). DEFERRED.
- **OTP 28+ `kernel:erl_debugger` full attach** (live breakpoint
  suspension + resume) on top of the existing
  `erts_internal:breakpoint/4` / `notify_breakpoint_hit/3` stubs.
  Promote when a consumer drives it.
- `erlang:system_flag/2` remaining surface: `schedulers_online`
  (currently only `system_logger`, `fullsweep_after`, `min_heap_size`,
  `min_bin_vheap_size`, `backtrace_depth`, `microstate_accounting`,
  `cpu_topology` handled). `observer` writes `schedulers_online`
  interactively; substrate gap is single-scheduler.

## Stdlib BIFs

- `maps:filter/2` iterator argument -- intercepts for `map/2`,
  `filter/2`, `fold/3`, `foreach/2`, `filtermap/2` were dropped;
  auto-load path through `maps.beam` works, but no native fast path.
  Promote when perf bar measures it.
- `maps:update_with/{3,4}` external-fun trap path (currently
  synchronous fallback breaks preemption).
- **HO BIF differential oracle** for `lists` + `maps` -- expand
  beyond the current 40 entries (`ho_bif_oracle.rs`) on the next stdlib
  sweep as new fun-driven BIFs land.
- `re:` exotic-PCRE2 residue (latent). The engine is now `fancy-regex`
  (DECIDED -- see docs/crates/dreamvm-bif-erlang.md *re: engine
  decision*); lookahead / lookbehind / backreferences / named groups
  match C BEAM (differential oracle: `tests/re_oracle.rs`). Residue
  fancy-regex does not express: PCRE2 recursion / DEFINE subroutines,
  `\R` / `\X`, possessive-quantifier edge cases, and the PCRE2-only
  compile options (`dupnames`, `dollar_endonly`, `bsr_*`, `ucp`, which
  are accepted-and-discarded with a warning). None are exercised by OTP
  stdlib / Elixir / Phoenix. Close (with a fresh ADR + a real trigger,
  per ADR 0009 for any C-FFI/libpcre2 route) only when a real consumer
  reaches one of these constructs.
- **Retire the `put_chars`/`setopts`/`getopts` intercepts** that
  shadow OTP `io.beam`. The io_server protocol substrate (phases
  A-D) is in place; confirm it has proven solid before retiring.
- `prim_tty:isatty/1`: intercept in place; real check deferred.
- `zlib:*` -- verify full OTP `zlib.beam` coverage on the next
  consumer touch (the common surface is implemented via flate2).
- **`peer` module substrate.** Remaining:
  - `prim_inet:async_accept/2` per-listener counter. DREAM's counter is
    a global `AtomicU16` shared across all listeners; OTP keeps a
    per-socket counter (`async_ref` field in the driver struct). In a
    multi-listener deployment two listeners could share counter values,
    so `{inet_async, L1, N, _}` and `{inet_async, L2, N, _}` are not
    globally unique. `peer.erl` uses `_Ref` (wildcard) so this does not
    break the peer path; a per-listener counter is a correctness
    follow-up when a consumer that correlates refs across listeners
    emerges.
  - The `peer:start_link/1` end-to-end test (child node spawns,
    connects back, `Node.list()` includes it) requires a full DREAM
    daemon boot with `-sname` -- blocked on `erl_distribution` /
    `net_kernel` boot path in DREAM's OTP-AC runner.
- `xmerl` auto-load verification (rebar3 hex.pm manifest parsing).
  Pure Erlang but uses binary pattern matching; `xmerl_scan` calls
  `file:get_cwd/0` which requires `file_server_2` (Chain F +
  Chain A). Re-test once Chain A AC lands.
- `net_adm:ping/1` + `names/0,1` (gated on `rpc:call` from
  ERLY-OWNED cluster).
- **escript run-past-halt (drain-design divergence).** A script `main` that
  prints *after* `erlang:halt(N)` emits that output under DREAM where OTP
  (immediate halt) would not -- DREAM's flush-drain lets the calling process
  run to quiescence. CB-2 made the *exit code* faithful (first-writer-wins on
  the halt arming); the stdout-after-halt gap remains. Closing it means
  terminating the calling process at the halt site, which touches the shell
  `q().` path and `init:stop` -- a bounded but cross-cutting scheduler change.
  See `docs/process/escript-verify-investigation.md` (residual section).
- `meck`, `proper`, `triq` verification once `apply_fun` trap+resume
  + `code:load_binary/3` + `function_exported/3` land.
- `stdlib:zstd` (OTP 28+ NIF-backed compression). No Rust impl in
  DREAM; would undef on any call.
- `kernel:erl_debugger` (OTP 28+ process debugger). Gated on
  `erts_internal:breakpoint/4` BIFs above.
- OTP 27+ native coverage BIFs: `code:coverage_support/0`,
  `code:get_coverage_mode/{0,1}`, `code:get_coverage/2`,
  `code:reset_coverage/1`, `code:set_coverage_mode/1` -- real
  implementation. Honest stubs are in place (`coverage_support/0`
  returns `false` so `cover.erl` falls back to the form-patch path
  without crashing); native coverage support is the remaining work.
- `OTP_VERSION` file at install root for release tooling (`mix`,
  `kerl`, `mise`, `asdf` read it) -- folded into the CB-4b install layout
  (`docs/design/compat-binary-install-and-arity.md` section 2.2).
### Stdlib coverage gaps (2026-06-12)

First-pass sweep: OTP 29.0.1 exports cross-checked against DREAM's
BIF_REGISTRY + PROCESS_BIF_REGISTRY + ETS_BIF_REGISTRY for all
high-value modules. Only BIF-backed (nif_error stub in OTP source)
functions missing from DREAM are classified v0.6-IN; pure-Erlang
functions auto-load from the OTP code path and are only blocked when
their BIF dependencies are absent. Methodology: live `erl` probe for
export lists; OTP source (`~/github/erlang/otp/`) for BIF-backend
verification; OTP source map `nif_error` lines -> function names.

Two sweeps ran (first-pass high-value modules; second-pass filename/
file/unicode/re/zlib/lower-priority). Most surfaced gaps were fixed in
the v0.6 stdlib batches (git log has the per-function detail). REMAINING
OPEN gaps:

- **`ets:is_compiled_ms/1`** -- returns true for a compiled match spec;
  tied to the magic-ref repr (see the ETS compiled-MS magic-ref item).
- **`erts_internal:spawn_request/4`** -- deferred; promote when a real
  consumer (`peer`/`erpc`/proc_lib) fails an acceptance test.
- **`binary:decode_hex/1` + `encode_hex/1,2`** -- CLOSED by the
  bit-binary arc. Pure-Erlang in `stdlib/src/binary.erl` over the
  `<<Acc/binary-unit:4, N:4>>` bit-syntax construct mechanism; that
  mechanism is proven end-to-end by `bitstring_badarg.erl` and
  `binary:encode_hex` is already used by the file_diff_oracle harness.
  See `docs/design/bit-level-binary-representation.md` Status header.
- **`zlib:set_controlling_process/2`** -- needs scheduler pid context
  (BIFs do not receive pid); low priority, deferred until a consumer.
- **`zlib:deflateParams/3` mid-stream continuity** -- true in-stream
  level change needs live Sync/Full flush in the base streaming impl.
- **`re` `{offset, N}` option** (latent) -- `run_inner` does not advance
  the scan to N (re-scans from 0); only matters if the `re.beam` `grun2`
  dispatch path is ever activated (DREAM handles `global` natively).
- **`net_kernel:dflag_unicode_io/1`** -- ERLY-OWNED (route to
  `erly-net-kernel-tokio` if a distribution consumer surfaces it).

Modules confirmed gap-free / pure-Erlang-auto-load: `math`, `lists`,
`maps` (HO paths deferred separately), `calendar`, `proplists`, `dict`,
`sets`, `ordsets`, `gb_trees`, `gb_sets`, `queue`, `io_lib`, `filename`,
`string` (unicode API). NOT-YET-SWEPT at per-BIF resolution (research
thread; mostly Chain-A-blocked pure Erlang): `sasl`/`release_handler`,
`observer`, `runtime_tools`, `inet_db`, `mnesia`, `dets`, `logger`,
`dialyzer`/`typer`.

## Network / TLS

- **Ranch echo round-trip probe** -- static investigation complete;
  B1 (prim_tty kernel supervisor) and B2 (file_server_2) are the
  ordered blockers. Once both land, un-ignore the ranch probe and
  confirm no additional BIF gaps. See
  `docs/process/ranch-verify-investigation.md`.
- Mutual TLS: full server-side client certificate verification
  (connect-side client certs and CN/SAN-to-node-name pinning in
  mTLS dist already work).
- `inet:controlling_process/2` caller-pid check (`{error, not_owner}`)
  + mailbox flush. Requires caller-pid threading into the BIF
  dispatch surface (cross-cutting change touching every BIF crate's
  `BifFn` type).
- TLS session resumption (correctness-acceptable today; perf
  CONTINGENT).
- SNI server-side `{sni_fun, F}` callback -- rejected at `ssl:listen`
  time with honest error; full crossing of the tokio/rustls boundary
  into an Erlang fun deferred.
- OCSP stapling -- knob landed (warns + proceeds); rustls
  integration deferred. See Security primitives section.

## File I/O

> The `NodeSubstrate`-over-`ProcessTable` seam (ADR 0015,
> `docs/design/node-substrate-over-process-table.md`) is built and the
> file *surface* is OTP-faithful and closed. The remaining structural
> gate -- booting `file_server_2` *through the kernel supervisor* -- is
> tracked under Application / OTP (Chain A remainder).

- Async file I/O off scheduler thread (currently blocks). Trigger:
  profiler shows file I/O blocking a scheduler thread. (Long-running I/O
  *inside* the host task offloads to the tokio blocking pool via
  `BifReturn::Trap`, as the current streaming `prim_file` ops already do.)
- `{time, T}` badarg parity in `prim_file:read_{file,link}_info/2`:
  unknown time value coerced to `local` instead of OTP's stat-first
  `{error, badarg}`; fix delegates time rendering to erly's
  `fs_ops` and retires the duplicate chrono conversion. See
  `docs/crates/dreamvm-bif-file.md` Deferred.

## Code loading

- `.boot` `$ROOT` / `$<Var>` placeholder resolution. ERLY-OWNED on
  the `erly-boot-script` side; DREAM consumes.
- Full `.boot` instruction set coverage -- COMPLETE. DREAM's
  `BootInstruction` enum + the `erly-boot-script` decoder cover all
  seven `init:eval_script/2` instructions (`init.erl:1316-1356`);
  unknown tags raise `UnknownInstruction`, mirroring OTP's
  `exit({'unexpected command in bootfile', What})`. The old "mnesia +
  others currently fail" note conflated app-start interp/BIF bugs
  (setelement/3, caller_y_top, ets:foldl frame -- all fixed, see
  `mnesia-smoke-investigation.md`) with boot-instruction coverage.
- Cover-compiled module support.
- Module-table cache + concurrent registry safety.

## Application / OTP

- **Chain A remainder (#36) -- `file_server_2` native host as the sole
  front door.** The host SEAM (ADR 0015), the *install* seam, the
  *daemon boot wiring*, AND the `{open, ...}` streaming-device drive all
  landed: `dreamvm_host_runtime::install_file_server_2` boots the file
  host into a live `Scheduler` and installs a `FileDeviceDriver` that
  gives each `file_io_server` device pid a `ProcessTable` mailbox slot
  and routes its `io_request` / `file_request`s through
  `FileHost::handle_device_event` (proven end-to-end on the native host
  by `crates/dreamvm-host-runtime/tests/file_open_device_read_line.rs`:
  `{open}` -> device pid -> `get_line` x2 -> `close`). The kernel-boot
  path serving `file:path_consult/2` -> `file_server_2` -> the
  `file_io_server` device is green (`net_adm_host_file_probe`,
  `file_io_server_probe`). The remaining work:
  1. **erly device `get_until` (the `path_consult` / `consult` /
     `dets` blocker on the NATIVE host).** The erly `file_io_server`
     device (`erly-file-host-core::device`) serves `get_line` /
     `get_chars` / `put_chars` / `setopts` / `getopts` / `position` /
     `close`, but NOT the `{get_until, Enc, Prompt, Mod, Fun, Args}`
     io_request that `io:read/2,3` (and thus `file:path_consult/2`,
     `file:consult/1`, `dets`) drives. Until the erly device gains
     `get_until` (route to the erly agent-pool, NOT a fork; the
     tokenizer-apply shape is `file_io_server.erl` `get_chars/8` ->
     `get_until` `io_lib:Fun`), `net_adm:host_file/0` / `path_consult`
     work ONLY via the kernel-boot OTP `file_io_server` (which the
     probes use), never via the bare-VM native host. The native host's
     `file:open/2` -> `file:read/2` / `file:read_line/1` /
     `io:get_line/2` path already works (the get_line/get_chars surface).
  2. **The native host as the sole front door** -- retire OTP's
     `file_server` boot child + the interp's `dispatch_file_bif`
     intercept together. A deliberate sequenced swap (the daemon install
     is a no-collide guard today: it installs the native host ONLY when
     `file_server_2` is unbound, i.e. the bare-VM path; when `kernel`
     boots, OTP's `kernel_sup` `{file_server, start_link, []}` is the
     front door and a double-register would regress boot). Parked until
     the native device reaches full `file_io_server` parity (chunk 1).
  - NOTE: `file:get_cwd/0`, `file:read_file/1`, etc. are intercepted
    natively by `dispatch_file_bif` and never reach `file_server_2`, so
    the xmerl autoload smoke (`xmerl_scan` -> `file:get_cwd/0`) already
    passes WITHOUT the host (its stale `#[ignore]` was removed).
  - **`io:format/3` to a non-raw `file:open` device mis-routes to
    stdout** (surfaced by R4). `file:open(File, [write, {encoding,
    utf8}])` is a NON-raw open: on OTP it returns a `file_io_server` pid,
    and `io:format(Fd, ...)` drives it via the `io_request`
    `{put_chars, ...}` protocol. With the `file_io_server` device
    deferred, DREAM's `io:format/3` classifies that device as
    `Device::Stdout` (it is neither `standard_error` nor a
    `{file_descriptor, prim_file, _}` tuple), so the formatted bytes go
    to stdout and the file is left empty. This is why R4's driver routes
    around it (`io_lib:format/2` + `file:write_file/2`). When the native
    `file_io_server` device lands (chunk 1), `io:format/3` to its pid
    should route through `io_request`; until then, `release_handler:
    do_write_release/3` verbatim cannot write `RELEASES` on DREAM.
- **`global` module** auto-loads and runs through interp unchanged.
  Remaining blockers for full single-node smoke: Chain A AC proper
  boot needed for auto-start through kernel supervisor. Multi-node
  gaps: `erlang:system_info(creation)` system_info key (backlogged
  separately under BIF surface gap-fill).
- **`global_group` module**: cluster partitioning. Same status as
  `global`.
- **`release_handler` / `relup` / `appup` / rolling upgrade.**
  ERLY-OWNED scaffolding (`erly-release`). Architecture + ordered chunk
  sequence decided in
  `docs/design/release-handling-and-dist-applications.md`. P0-P2 prereqs,
  E1 erly-prep (`erly-release`), R1 (single-node code-swap BIF parity),
  R2 (sys-chain round-trip fidelity), and R3 (single-node
  `release_handler:install_release` end-to-end -- a real
  `systools:make_relup` relup upgrades a live supervised gen_server
  v1 -> v2, differential vs C BEAM,
  `crates/dreamvm/tests/r3_install_release_probe.rs`), and R4
  (`RELEASES` lifecycle + `make_permanent` / fallback -- the `RELEASES`
  file write-transition byte differential: the registry transitions
  `[v2 unpacked, v1 permanent]` -> make_permanent `[v2 permanent, v1
  old]` -> fallback `[v2 old, v1 permanent]`, with DREAM's `io_lib` `~tp`
  output byte-identical to C BEAM at each step,
  `crates/dreamvm/tests/r4_releases_lifecycle_probe.rs`) are LANDED;
  **R5a (distributed-app boot-time placement) is LANDED** -- `dreamvm_dist_ac`
  implements the simplified `dist_take_control` / `find_start_node` rule
  through the real AC `.beam` (controlled-app load + start round-trips, no
  Rust AC hook), proven both branches in
  `crates/dreamvm/tests/r5_dist_app_placement_probe.rs`. **R5b (the
  2-daemon differential) is also LANDED** -- the daemon boot path now
  defers `{distributed,...}` apps past the `sync_nodes` barrier and starts
  them on the elected primary only; a `dreamvm-cli cluster app-status` RPC
  probe + the 2-live-daemon
  `crates/dreamvm-acceptance/tests/r5b_dist_app_placement.rs` assert
  `r5_dist_app` running on n1 / loaded on n2, byte-identical to the committed
  C BEAM oracle (`fixtures/r5b/placement.oracle`). **R6 (distributed-app
  failover + takeover) is also LANDED** -- `dreamvm_dist_ac` re-elects over the
  surviving nodes on `{nodedown, Node}` (R6a) and hands the app back to a
  returning higher-priority node on `{nodeup, Node}` (R6b); proven by the
  multi-daemon kill/restart differential
  `crates/dreamvm-acceptance/tests/r6_dist_app_failover.rs` against the committed
  C BEAM oracle `fixtures/r6/failover.oracle`. **R7 (the NodeSubstrate
  conformance assertion) is ALSO LANDED -- the whole R-series (R1-R7) is now
  COMPLETE; the release-handling arc is closed.**
- **R7 -- the NodeSubstrate conformance assertion. DONE.** Added
  `dist_ac_failover_takeover_rides_existing_seam_ops` to the C5 conformance
  battery (`crates/dreamvm-node-substrate/tests/conformance.rs`): it drives the
  `dist_ac` placement + failover/takeover membership exchange over the EXISTING
  `NodeSubstrate` seam ops (the C11 nodeup/nodedown forwarding via
  `apply_dist_events` into a `monitor_nodes` subscriber + a registered-name AC
  reply through trait `send`), asserting the OTP-observable outcomes through the
  real `ProcessTable`. Proves §3.3's "the seam needs no new capability for
  release handling" claim at the seam level; the dist_ac seam-op subset (four
  existing mechanisms, none new) is checked in as `DIST_AC_SEAM_OPS` beside the
  test with a structural assertion guarding against a new-capability op
  creeping in. Genuine seam-level coverage over R5b/R6 (which prove behaviour
  vs C BEAM; R7 proves it rides the seam). Detail in
  `docs/design/release-handling-and-dist-applications.md` (R7).
  - *Deferred (NOT R7 scope, NOT a seam-capability gap):* the deeper
    `global:trans`-serialised concurrent multi-app takeover races (rolling
    upgrade across 3 nodes + net partition + heal). This is a future
    `global`-host (C10) conformance item -- the `global:trans` cluster-wide
    serialisation, not a new seam op. §3.3's no-new-capability claim holds
    regardless; R6's deterministic positional handoff is correct for the
    single-distributed-app scope and matches C BEAM.
- **`code_change/3`** callback invocation in hot reload.
- **`sys` module surface** -- verified loadable; pure-Erlang routes
  through gen_server system-message dispatch. Watch for
  `format_status/2` callback edge cases.
- **`init:stop/1` non-integer fall-through** -- verify the
  `init.beam` stop pathway against Chain A AC boot.
- **`mix release` embedded mode** -- `VmConfig::boot.boot_mode`
  stored + `Scheduler::run_one` autoload gate wired per integration
  tests. Verify with a real `mix release --mode embedded` flow once
  Chain A AC lands.
- **`ERL_DIST_PORT` inbound EPMD bypass** (skip EPMD registration
  entirely per OTP 23+ `-start_epmd false`; the outbound bypass
  works). Promote when a consumer needs zero-EPMD operation.
- **`Config.Provider` runtime injection** -- `application:set_env/3`
  called after boot. Requires AC proper boot (Chain A file_server_2
  phase).

## pg (Phoenix.PubSub / Phoenix.Tracker substrate)

- pg interpreter wiring: `Signal::Down` -> caller-pid sentinel
  cleanup pending scheduler context slot.
- pg dist-acceptor-wire oracle.
- **`Phoenix.Tracker.Shard` noproc race in 3-daemon cluster**
  (#tr-1 / #tr-2). Revised diagnosis: a Tracker.Shard
  crash-and-restart cycle triggered by cross-node pg/Tracker
  heartbeat traffic arriving right after dist connections establish.
  Existing retry loop in `cluster.rs` is a workaround. Next step:
  `DREAMVM_TRACE_EXIT_TO=Elixir.Phoenix.Tracker.Shard` in a 3-daemon
  run to confirm and identify the crash reason. Investigation notes
  in `docs/process/tracker-noproc-investigation.md`.

## Compat-binary tree

> **DECIDED -- see `docs/design/compat-binary-tree.md`.** That design
> inventories the full OTP binary surface, audits DREAM's current state
> against the real `dreamvm-cli` code, decides the architecture for each
> binary (native multi-call `dream` + basename symlinks / ERLY-OWNED host
> / OTP-`.beam`-consumed launcher), and sequences chunks CB-0..CB-11.
> Verified already-done (retired from this list): `-eval`/`-s`/`-run`
> dispatch (`run_erl_shim_inner` dispatches `erl_eval:eval_str`; the stale
> in-code "Gap" doc-comment has been corrected), `-args_file` expansion,
> multi-`-config` last-wins, release-layout discovery.

Chunk sequence (priority by tooling unblock; full DoD in the design):

- **P0 build/run loop:** ~~CB-0 named-boot resolver~~ **DONE** (`-boot
  start_clean`/`no_dot_erlang` resolve via `init.erl::get_boot/2`'s search;
  `resolve_boot_value` + `extract_boot_flag` in `daemon_cmd.rs`).
  ~~CB-1 `erlc`~~ **DONE (compiles end-to-end)**: `dream erlc foo.erl`
  produces a `.beam` behaviourally identical to OTP-erlc's output
  (`tests/dream_erlc_compile.rs`). The two substrate fixes that closed it
  also unblock CB-2/CB-3 on the IO side: (1) the daemon registers a faithful
  headless kernel IO tree (`standard_error` -> host stderr + `user`,
  idempotent, via `dreamvm_user_io:ensure_kernel_io/0` from
  `register_kernel_io_processes`) so `erl_compile`'s
  `group_leader(whereis(standard_error), _)` no longer badargs -- the full
  `prim_tty`-backed `user_drv`/`standard_error` stack is a documented
  follow-up (see "user_drv + group full stack" below); (2) `term_to_binary/2`
  accepts the OTP-26+ `deterministic`/`local` options (the `beam_asm`
  literal-table pass uses `[{minor_version,2},deterministic]`). Then ->
  ~~CB-2 `escript`~~ **DONE (all three script kinds run)**: `dream escript`
  + the `escript` basename run OTP's `escript.beam` on source / beam /
  archive (basename + `-escript main`) scripts, matching OTP-29 stdout +
  exit code (`tests/dream_escript_run.rs`). Launcher
  `main.rs::escript_erl_flags` + `parse_shebang_args` (the `%%!`-row splice);
  substrate fixes: primary-archive ROOT module resolution
  (`code_path.rs` Case 4), `halt/N` first-writer-wins exit code
  (`maybe_arm_halt_drain`), launcher quiet-mode (`QUIET_LAUNCHER`). `rebar3`
  now launches end-to-end; `erlang:phash/2` landed (clears `dict:store/3` in
  `init_config/0`); `erl_prim_loader:read_file/1` now serves the primary
  archive (clears `application:load(rebar)` -> `application:get_env(rebar,
  providers)` -> the `{badmatch,undefined}` in `rebar3:run_aux/2`), so
  `dream escript rebar3 version` runs to completion (`rebar 3.25.1 on
  Erlang/OTP 29`). Next cliff is a PERF cliff: app-loading drives an
  `erl_scan`/`erl_anno` tight loop that takes ~90s for `version` (see
  `rebar3-empirical-investigation.md`). Then -> ~~CB-3 launcher~~
  **CB-3 LAUNCHER DONE; BOOT PERF-BLOCKED**: `elixir`/`iex` are dedicated
  launchers (`main.rs::elixir_erl_flags`/`iex_erl_flags`), no longer
  pass-through `OTP_SHIM_NAMES`. `elixir` -> `-noshell -boot no_dot_erlang
  -elixir_root <root>/lib -pa <root>/lib/elixir/ebin -s elixir start_cli
  -extra`; `iex` -> `-user elixir +iex`. `discover_elixir_root`
  (`DREAM_ELIXIR_ROOT` or `elixir`/`iex` on PATH). Elixir's `.beam` set is
  consumed (ADR 0012): `-elixir_root` honoured via `init:get_argument` so
  `elixir:start/2` `code:add_pathsa`'s the sibling ebins; injected `-boot
  no_dot_erlang` starts `application_controller` (without it the boot dies
  `{noproc, application_controller}`). Bounded smoke
  (`tests/dream_elixir_smoke.rs`): boot LOADS Elixir + reaches
  `application:ensure_all_started(elixir)`, then hits the dispatch/memory
  cliff (OOM-aborts in ~2s under a 3 GB cap -- same root as rebar3 ~90s /
  typer ~10 GB). **CB-3 next step = the dispatch-loop perf lever** (no
  launcher/code-path/BIF gap remains on the boot path; `mix` launcher DONE);
  then un-ignore `dream_elixir_io_puts_matches_system`.
  Unblocks `iex -S mix` / `mix test` / `mix release`.
  **Dispatch lever 1 LANDED (cross-module call resolution O(n)->O(1)):**
  every `call_ext` / `call_ext_only` / `apply` / `apply_last` resolved its
  target MFA by an O(functions) linear scan of the target module on EVERY
  call in -- the dominant per-call cost on large OTP stdlib modules during a
  boot-time call storm. `DreamModule::resolve_function` (a lazily-built
  `(name,arity)->entry_ip` `OnceLock` cache) flattens it to a single hash
  probe; ~10x per-call resolution drop on a 200-function module (166.6 ->
  16.6 ns, `cargo bench -p dreamvm-interp --bench dispatch -- call_resolution`),
  win grows with module size. The unconditional per-call `target_module` /
  `target_function` `AtomIndex` clones were also deferred off the dispatched
  fast path. Behaviour identical (BEAM-compat; all interp + cross-module
  oracle suites green). **Re-measured post-win (2026-06-13):** rebar3 version
  90s -> 12s (~7.5x), Elixir `IO.puts(:ok)` COMPLETES (was OOM at 3G; now
  11.2s). Both still ~60-80x behind C BEAM. **Next dominant lever: intra-module
  opcode throughput.** Two profiled sub-levers attacked (2026-06-13):
  (1) cons-spine clone O(n) -- LANDED: `term_to_vec` now walks the spine by
  borrow (`view()`) instead of cloning it up front; ~2.4x isolated
  (10.9 -> 4.5 ns/elem, 10k-element list); behaviour identical, suites green.
  (2) `eval_operand` bounds check -- CLOSED (kept safe): the safe `.get()`
  fusion measured ~0% (LLVM already elides the redundant index check) and an
  `unsafe get_unchecked` cannot meet ADR 0009's >=20% bar, so the check stays.
  (3) per-opcode `Term::clone` on read-only operands -- LANDED (2026-06-14):
  a borrow reader `peek_operand -> &Term` replaced the `eval_operand` clone in
  all type-test / comparison guards, the `select_val` / `select_tuple_arity` /
  `is_function2` scrutinees, and the element-extract ops (`get_tuple_element` /
  `get_hd` / `get_tl` / `get_list` -- `get_list` had been cloning the whole
  list spine before destructuring it). Criterion: list_walk(2000) -22.2%,
  fib(28) -11.0%, factorial(20) -3.7% (all p<0.05), behaviour identical, suites
  green. `op_move` / `op_badmatch` / the generic gc_bif fallback kept as-is
  (genuine moves / owned-arg dispatch).
  **Remaining:** the 457-arm dispatch `match` + the genuine move/store/construct
  clones (op_move, put_list, put_tuple) (fib(35): DREAM ~2.9s / C BEAM 0.15s,
  ~20x raw compute gap). Hot workload is
  `erl_scan`/`erl_parse` during `.app` file parsing (687KB `erl_parse.beam`);
  largest single intra-module gap: 0.75s in `erl_scan` between two cross-module
  dispatch events. See `docs/process/rebar3-empirical-investigation.md`
  POST-O(1)-WIN section for the full profile + landed sub-levers.
- **P1 dist/ops:** CB-4 install layout + `which erl` + basename dispatch
  + erlexec-arity table (**spec'd -- see
  `docs/design/compat-binary-install-and-arity.md`**: the per-flag arity
  table from `erlexec.c` that fixes the `-env FOO -noshell` divergence via
  a positional value-grouping scan; the `$ROOT`-shaped install +
  `which erl` -> `dream` symlink decision; the busybox basename dispatch +
  asdf/mise plugin (kerl out); chunks CB-4a arity table -> CB-4b install
  layout -> CB-4c symlink wiring, CB-4d `erts-<vsn>` shim CONTINGENT) ->
  CB-5 `epmd` daemon **(DONE)**: the production `dreamvm-cli daemon`
  self-hosts EPMD via the ERLY-OWNED `erly-epmd-host-tokio::EpmdHost`
  (not client-only) -- standard-mode embed on the configured address,
  `--epmd-mode auto|embedded|external` toggle (default `auto`, OTP
  first-node-starts-epmd parity), bypass + external paths preserved. See
  `docs/crates/dreamvm-cli.md` (## Embedded EPMD) and
  `crates/dreamvm-cli/tests/embedded_epmd.rs`. -> CB-6 `erl_call`
  subcommand (over `erly-rpc-tokio`).
- **P2 contingent / own sub-design:** CB-7 `heart` native helper, CB-8
  `run_erl`/`to_erl` (both CONTINGENT), CB-9 `dialyzer`/`typer` (own
  sub-design `docs/design/dialyzer-typer-compat.md`: launcher reuses the
  CB-1 `-run` seam; chunks DT-1 launcher (DONE: `dialyzer`/`typer` native
  launchers, `main.rs::dialyzer_erl_flags`/`typer_erl_flags`) -> DT-2
  debug_info->Core (DONE: `dialyzer_debug_info_probe.rs`) -> DT-3 MVP
  differential vs prebuilt PLT (DONE: `dream_dialyzer_diff.rs`, byte-exact
  vs OTP 29.0.1 under `--no_indentation`; closed the `erlang:phash/2`,
  `ets:give_away/3`-delivery, and `ets:info(_,memory|owner|heir|id|node)`
  gaps en route) -> DT-3a default-indent warning byte-exactness (residual:
  the `pp_spec`/`sig` indent path falls back on DREAM) -> DT-4 PLT-build
  on DREAM (write path + staleness) -> DT-5 typer source mode
  (`compile:noenv_file`); DT-6 full-PLT perf deferred), CB-10 `ct_run`
  (own sub-design
  `docs/design/ct-run-compat.md`: launcher reuses the multi-`-s` seam
  with the `ct_run.c` `-config`->`-ct_config` rename pass, no `-boot`;
  chunks DT-CT-1 launcher -> DT-CT-2 MVP differential vs prebuilt suite
  (one pass + one fail, summary `{Ok,Failed,{US,AS}}` + exit code) ->
  DT-CT-3 log/HTML sanity -> DT-CT-4 runtime suite compile (shares the
  `compile:file` compiler-on-source prereq with typer DT-5 / dialyzer
  DT-2) -> DT-CT-5 realistic single-node suite; DT-CT-6 distributed CT /
  hooks / cover deferred), CB-11 asdf/mise
  plugin. `gleam` is external (DREAM provides the targets; smoke after
  CB-0/CB-1/CB-2).

Items the design deliberately does NOT own (kept here):

- **VM flag wiring from `vm.args`**: `+Bd`/`+Bi`/`+Bc` (break mode),
  `+W`, `+K`, `+M*`. Accepted, logged, explicitly not wired: break
  mode (Ctrl-C handler shape fixed at v0.5; wiring requires SIGINT
  handler install at daemon startup) and driver warning mode (`+W`; port
  layer not wired to a warning-level knob).
- **`.erlang` startup file** (#101) -- the `.boot`-script path works
  (script ends with `{apply,{c,erlangrc,[]}}`); the lazy-load path
  (no `--boot`) is blocked on Chain C eager-stdlib: stdlib not preloaded,
  so `c:erlangrc/0` would `{error,nofile}` from `code:ensure_loaded(c)`.
  OTP source: `lib/stdlib/src/c.erl::erlangrc/0,1`. (`read_erlang_startup_file`
  stub at `daemon_cmd.rs:2620`.)
- **`rex` gen_server auto-start** on distributed node boot (prerequisite
  for `rpc:call` via the legacy `rex` path; `erl_call -a`/CB-6 does not
  strictly need it).

## Observability / introspection (BEAM-shaped only)

> **The BEAM observability surface is DECIDED -- see ADR 0016 +
> `docs/design/beam-observability-surface.md`.** That design consolidates
> the scattered `erlang:trace/3`, `trace_pattern`, `system_monitor`,
> `seq_trace`, `system_profile`, cross-process `process_info`,
> `statistics`/`scheduler_wall_time`, `:dbg`/`:recon`/`observer_cli`/
> `etop`/`:tprof`, and tool-attach entries into one IN/CONTINGENT/OUT
> boundary + the O-roadmap + the trace differential-oracle strategy.
> The entries that remain below are *adjacent* surfaces the design
> deliberately does NOT own (Rust-side logging, DREAM-internal dispatch
> tracing, crash stacktraces, the io_server / SASL / logger kernel-boot
> stack).

- **Statistics key-parity context (subsumed by ADR 0016).** Per-key
  detail + OTP 29.0.1 citations in
  `docs/process/key-parity-sweep-2026-06-12.md`. The fix-now keys
  (`statistics(garbage_collection|io)`) and the DEFER-to-multi-scheduler
  keys (`run_queue_lengths`/`active_tasks_all`/`microstate_accounting`)
  are classified in the observability design section 4. Architectural
  non-fixes documented there too: `time_warp_mode`/`time_offset` (no
  multi_time_warp), `kernel_poll` (false vs true).
- **NIF-surface sweep residuals.** From the prim_*/erts_internal
  fabricated-shape sweep:
  - **`prim_tty:wcswidth/1` arg-shape** -- OTP C NIF takes a binary of
    4-byte-LE wchar_t; DREAM takes a codepoint-integer list. Not on any
    boot path (internal uses go through wcwidth); fixing would break
    DREAM's own callers -- coordinate if ever wired.
  - **`erts_internal:get_creation/0`** -- DREAM returns `1` for a
    non-distributed node; OTP returns `undefined`. Deferred.
- **`DREAM_LOG_FILE` residuals.** No
  `dream.toml [logging] file` rung (env-only, consistent with
  `DREAM_LOG`; config-file parity would belong in `dreamvm-config`'s
  precedence chain); no rotation / size cap on the file target (fine
  for trace sessions, matters for long-lived daemon logging);
  `dream run` never installs a tracing subscriber at all -- only the
  daemon path calls `dreamvm_logging::init`, so run-path Rust-side
  tracing goes nowhere regardless of target.
- **Fixture-shape audit sweep for case-identity folding.** OTP 29
  erlc folds `case Call of V -> V end` into a tail call and
  known-fun invocations into direct calls; the d1c suite was proving
  precedence on one opcode site while claiming five. Sweep other
  fixture-based tests that use the case-identity trick to claim
  non-tail position (erlang_runtime_bifs.rs already uses arithmetic
  pins; the rest of the tree is unaudited).

- **Dispatch-trace residuals.** `trace_send_bif` is sprinkled at six
  dispatch sites because no shared interp-side wrapper exists around
  `ctx.process_bif_table.dispatch` (different borrow/arg shapes per
  site) -- a future dispatch path can forget both traces; a
  consolidating helper is the follow-up. Minor: `Bif1`/`Bif2`/`GcBif`
  inline-BIF arms still emit no dispatch events (BIF-table only,
  lower diagnostic value), and the pid-id extraction idiom is
  inconsistent (`u64::from(..id())` vs `as u64`).
- **Crash-report stacktraces are shallow.** The user_drv badarg
  crash report carried `error_info` with only
  `[{gen_statem,terminate,7,[]},{proc_lib,init_p_do_apply,3,[]}]` --
  no frames from the actual raising site, and `[]` where OTP carries
  file/line annotations. Each raw-mode shell layer this session
  needed a full dispatch trace to localise what OTP's crash report
  states directly. Audit DREAM's stacktrace capture depth +
  annotation pass-through on the exception path.
- **Trace-tool attach (`:dbg`, `:recon`/`:redbug`, `:tprof`, `:fprof`/
  `:eprof`/`:msacc`/`:cprof`, `:lcnt`, `observer_cli`/`etop`) -- all
  classified in ADR 0016 / the observability design** (roadmap O1-O8):
  `:dbg`/`:recon`/`observer_cli`/`etop` are IN (gated on match-spec
  evaluation + the IP-tracer port + cross-process `process_info`); the
  profiling collectors are ERLY-OWNED wrapped by a future
  `dreamvm-bif-runtime-tools`; `:lcnt` is OUT (DREAM's per-scheduler
  lock-free topology has no OTP-shaped locks to count). Verification
  probes already exist (`dbg_tracer_probe`, `recon_probe`,
  `tprof_probe`, `observer_cli_bif_surface`).
- **SASL error reports + legacy `error_logger` shape.** Routes
  through OTP's gen_event mechanism; full path needs Chain A
  kernel boot (event manager). Not a BIF surface gap.
- **`logger_olp` full smoke** -- BIF primitives verified; the
  full end-to-end smoke needs OTP `timer` server + live `logger_sup`
  -- blocked on Chain A.
- **`logger_std_h` + `logger_olp` substrate** -- allow OTP's
  default handler to run. Requires `logger_sup` + `logger_olp` as
  real supervised kernel processes (Chain A).
- **`user_drv` + `group` full stack.** The io_server protocol
  phases (user registration, sync io_request round-trip,
  `io:get_line`/`get_chars`, `-remsh` passthrough) are in; the full
  user_drv/group stack rides the interactive-shell arc in plan.md.
  Largest daily-ops pain.
- **LiveDashboard OS-data page full web-boot acceptance smoke.** The
  `os_mon` native backend (cpu_sup/memsup/disksup over /proc + statvfs)
  AND the `:os_mon` application no-op are LANDED and CLOSED (O-1..O-6;
  see `docs/design/os-mon.md`). `application:ensure_all_started(os_mon)`
  succeeds and the exact LiveDashboard `os_mon_callback/0` MFA sequence
  returns real data -- proven end-to-end through the VM dispatch surface
  by `crates/dreamvm/tests/os_mon_callback_probe.rs`. The only residual
  is a full Phoenix LiveDashboard *web boot* that drives the OS-data page
  over HTTP and asserts the rendered metrics -- an acceptance-harness item
  (heavy + flaky, belongs with the cluster/Phoenix acceptance suite), not
  an os_mon-backend gap. Candidate when the acceptance harness grows a
  LiveDashboard page-render probe.

## Daemon lifecycle + systemd

- **`logger_disk_log_h` file handler** -- OTP's rotating file log
  backend (`max_no_bytes` + `max_no_files`). Required for file-
  based logging (vs stderr-only). Dependency: `disk_log:*` + file
  write.

## Cgroup + NUMA + resource awareness

- **`+stbt` scheduler bind type** -- NUMA-aware CPU affinity.
  Multi-socket production hardware suffers L3 cache misses without
  this. Deferred to v0.7: approach is `core_affinity` crate +
  tokio's `on_thread_start` hook. Requires multi-scheduler substrate.

## Security primitives

### TLS hardening (single-tenant)

- **OCSP stapling** -- knob landed; full implementation deferred.

  The `[tls] stapling = true` knob and `{stapling, ...}` SSL option
  both parse correctly. When `stapling = true` is requested, DREAM
  emits a `tracing::warn!` once per call and proceeds without stapling.

  Implementation path (rustls integration):
  1. Custom `rustls::server::ResolvesServerCert` wrapping
     `ResolvesServerCertUsingSni`, attaching cached `OcspResponse`
     DER blob to each `CertifiedKey` from `resolve()`.
  2. Background task fetches OCSP responder URL from leaf cert's AIA
     extension, updates cached response before `nextUpdate` expires.
  3. Pass to `ServerConfig::with_cert_resolver`.
  4. Client-side stapling via custom `ServerCertVerifier`.
  5. Wire `TlsConfig::stapling` from `dreamvm-config` into
     `dreamvm-bif-ssl`.

### Crypto API surface

- **Password hashing strategy** (see Crypto cluster).

### `:public_key` surface

- **`public_key:pkix_path_validation/3` leaf -- residual non-standard
  cert algorithms.** The `crypto:verify/{5,6}` leaf is now correct for
  RSA + ECDSA cert signatures (any digest x any wired curve; the
  digest-curve hard-coupling that silently raised `notsup` on common
  pairings like P-256/SHA-384 is fixed and KAT-verified against OTP
  29.0.1). The call chain is documented explicitly in
  `docs/crates/dreamvm-bif-crypto.md` ("The `crypto:verify/5` ->
  `pkix_path_validation/3` chain"). Residual leaf gaps that still break
  a non-standard chain, each raising loud `notsup` (not a silent wrong
  answer): (a) DSS / ed448 / Ed25519ph / ML-DSA leaf signature
  algorithms -- `crypto:verify` supports `rsa`/`ecdsa`/Ed25519 (the
  **Ed25519 EdDSA leaf is resolved**: `crypto:verify(eddsa, none, ...)`
  via `ed25519-dalek`, KAT-verified against OTP 29.0.1 + RFC 8032 --
  see "EdDSA (Ed25519) sign/verify" in the crate scope doc); (b)
  RSASSA-PSS certs that demand a distinct MGF1 md (the `rsa` crate ties
  MGF1 to the signing digest -- see "Bounded PSS residual"). Promote
  per consumer: ed448 / Ed25519ph cert chains need a maintained ed448 /
  prehash-Ed25519 verify backend; ML-DSA needs a PQC backend. Out of
  immediate v0.6 web-PKI scope.
- **`crypto:verify(ecdsa, ...)` narrow error-parity residuals (pre-existing,
  loud, never silent-wrong).** Probed against OTP 29.0.1: (a) an unknown/bogus
  curve atom -> OTP raises `error:badarg` ("Could not get ECDSA public key"),
  DREAM raises `error:notsup`; (b) an `md5` digest -> OTP hashes and returns
  `false` (md5 is a built digest), DREAM raises `error:notsup` (md5 absent from
  `ecdsa_digest`); (c) error *ordering* when both curve and digest are bad --
  OTP resolves the key first (badarg dominates), DREAM checks the digest first.
  All three are loud errors, not a silent wrong `true`/`false`, and exercise no
  real web-PKI cert (md5/bogus-curve ECDSA certs do not occur). Promote only if
  a differential-oracle parity sweep flags them. Curve coverage beyond
  secp256r1/secp384r1 (secp521r1 is actually built in OTP-29) tracks under the
  existing "ECDSA with curves beyond secp256r1/secp384r1" deferred item.
- **PKCS#8 der_decode residuals.**
  - **Intermediate cipher-info shape divergence (documented, niche).**
    DREAM's `pem_decode/1` returns an encrypted entry's cipher-info as
    `{<<CipherName>>, <<FullEncPkiDer>>}` (re-parsed at decrypt time) vs
    OTP's `{CipherName, #'PBES2-params'{...}}` record. The common
    `pem_entry_decode(Entry, Password)` path is OTP-correct; only code
    that manually destructures the PBES2-params record observes it.
  - AES-128-CBC path lacks a dedicated test; `pem_entry_decode/2` on an
    already-decoded tuple `badarg`s where OTP returns it unchanged
    (minor edge); legacy PBES1/DES-EDE3/AES-192 honest-`notsup` until a
    consumer needs them.
- **PKCS#12 parsing** (#75) -- `.p12` / `.pfx` cert bundle loading.
  v0.6-CONTINGENT (trigger: operator with PKCS#12 provisioning).

### Binary_to_term safety (single-tenant)

- **`binary_to_term/2 [safe]` full atom-creation restriction.**
  Requires a tag-scanning pass before decode (fun-term rejection
  and `max_depth`/`max_size` caps are already enforced). Promote
  when a consumer relies on atom-creation restriction.

## Process-level resource caps

- **`fullsweep_after` process flag wire to `ProcessHeap::set_max_minor_gcs`.**
  Mechanism exists in GC; wire from flag storage is absent.

## Production monitor hooks

> Classified in ADR 0016 / the observability design (section 2 +
> roadmap O3 for the monitor surface; `system_profile` is a STUB today,
> v0.6-IN for `runnable_procs`/`scheduler`/`exclusive` emission). Fix
> locations below.

- **`{busy_port, true}` + `{busy_dist_port, true}` live trigger.** The
  `system_monitor` option + message shape exist; what remains is the
  actual back-pressure instrumentation on the port + dist send paths
  (DREAM has no port back-pressure today, so the signal never fires).
  The live trigger pairs with ADR-0014 dist work.
- **`system_profile` event hook points.** `runnable_procs`,
  `scheduler` activity, `exclusive` mode. `ProcessStatus`
  transitions exist; profiling channel hooks don't.

## Rust-substrate OOM safety

- **`std::alloc::set_alloc_error_hook`** -- feature-gated `oom-hook`
  infrastructure is in place; stabilise once Rust
  `alloc_error_hook` (#51245) ships stable.

## Other resilience

- **`cancel_timer` thread safety** under multi-scheduler.
  `dreamvm_timer` wheel has no documented thread-safety contract;
  latent bug for multi-scheduler chunk. CONTINGENT on multi-
  scheduler landing.

# Hot upgrade lifecycle

The existing `release_handler` / `relup` / `appup` entry is
ERLY-OWNED but the BIFs + behaviour callbacks it needs are spread
across other clusters. This section names them as a coherent set.

## Release handler dependencies

- **Add `file:rename/2` + `file:make_link/2` to the release-handler
  smoke list explicitly** (both implemented under Chain F).

## Cluster semantics doc

- **`code:atomic_load/1` cluster meaning** -- "atomic" is single-
  node; cross-node atomicity requires `sync_nodes` in relup OR the
  DREAM 2PC path. Document when `atomic_load` lands.
- **DREAM 2PC vs OTP `release_handler` division of labour** --
  `release_handler` is per-node; DREAM's 2PC is a parallel DREAM-native
  fast path. They don't bridge today. Document the division.
  Investigation notes in `docs/design/atomic_load-cluster-semantics.md`.
- **`restart_emulator` in relup = clean shutdown in DREAM.** No in-
  process restart loop (heart-driven path is OUT); rely on
  systemd/Docker restart policies. Fail loudly on
  `restart_new_emulator` with `{error, no_erts_upgrade_path}`.

# Test infrastructure

- **`loom` concurrency harnesses.** The full list and per-chunk
  mapping is governed by ADR 0014 / `multi-scheduler-runtime.md`
  ("loom concurrency-test DoD"): cross-scheduler MPSC inbox (FIFO +
  no-loss), work-stealing deque integration, `DistInboxRouter`
  sharding, `PortTable` notify race, `AsyncBifVmState` isolation,
  migration-FIFO flush. The `SocketDeliveryRegistry` harness is the
  template. DoD on every multi-scheduler substrate chunk.
- **Property differential oracle xtask** -- given a proper property
  module, run against pinned OTP + DREAM, compare outcomes. Extends
  differential discipline to composition-level correctness.
- **Rust proptest expansion** to `dreamvm-interp` (load+call
  soundness), `dreamvm-ets` (match-spec purity), `dreamvm-gc`
  (reachability preservation), `dreamvm-distribution` (ETF round-
  trip identity). Proptest already a workspace dep.
- **`proper_statem` / `proper_fsm` stateful unlock** requires
  `erlang:trace/3` (landed) + `apply_fun` trap+resume.
- **`two_sessions_with_different_patterns_each_receive_own_events`
  is flaky** under parallel test execution; trace registry global
  state contention. Passes in isolation. Root fix is the test
  harness sharing VmRegistries across tests. Workaround:
  `cargo test ... -- --test-threads=1` for trace tests, or serialize
  via `serial_test` per-binary mutex.

# Erly consumption

Net-new erly crates DREAM should consume for v0.6. Each names a
specific v0.6 use case + wire-up location.

- **`erly-rpc-tokio`** -- `rpc:call/4` substrate. Wire in
  `dreamvm-distribution`.
- **`erly-io-host-core`** -- substrate-generic `io_protocol` group-
  leader host. Required for distributed `io:format`, `rpc:call`
  output capture, eunit io capture. Wire into a new `dreamvm-bif-io`
  or fold into `dreamvm-host-runtime`.
- **`erly-erpc-host-tokio`** -- erpc `SPAWN_REQUEST` handler.
  Required for `erpc:call/4` (Elixir's default RPC). Wire into
  `dreamvm-host-runtime`.
- **`erly-dist-pool-tokio`** -- async multi-peer connection pool +
  reconnect + fan-out. Wire into `dreamvm-node`. Solves the
  auto-reconnect + `DistInboxRouter` items.
- **`erly-trace-events`** + **`erly-tracer-client`** -- OTP binary
  trace file reader + IP-tracer client. Wire into new `dreamvm-trace`
  crate.
- **`erly-fprof-tokio`** + **`erly-eprof-tokio`** +
  **`erly-msacc-tokio`** + **`erly-cprof-blocking`** +
  **`erly-cover-blocking`** -- profiling/coverage async clients.
  Wire into new `dreamvm-bif-runtime-tools`.
- **`erly-crashdump`** -- OTP `erl_crash.dump` reader. Already wired
  as the round-trip oracle for `dreamvm-logging`'s `emit_text` (DREAM's
  hand-rolled OTP-text emitter).
- **Swap `dreamvm-logging::emit_text` to `erly-crashdump-encode`**
  (Chunk 3 residual). BLOCKED on an erly-side change:
  `erly_crashdump::CrashDump<'a>` -- the encoder's input -- has no
  public constructor (reader-output-only, `pub(crate)` internals), so
  DREAM cannot build it from its owned `CrashDump` model. The
  encoder is wired as a dev-dep and fenced against `emit_text` for
  field-equivalence (`crashdump.rs::tests::fence`); the swap is
  mechanical once erly grows a public `CrashDump` builder/constructor.
  Unblocking step: add that builder to `erly-crashdump` (erly pool
  slot + erly main merge), then convert `dreamvm_logging::CrashDump ->
  erly_crashdump::CrashDump<'_>` in a thin `emit_text` wrapper (keep
  the signature so `daemon_cmd.rs` is untouched) and keep the
  DREAM-only `recent_log` section emitted DREAM-side. The fence test
  guarantees the swap is non-regressing.
- **`erly-process-info-tokio`** + **`erly-system-info-tokio`** --
  async cross-node introspection clients. Wire into
  `dreamvm-host-runtime` for cluster-ops queries.
- **`erly-persistent-term-tokio`** -- async cross-node
  `persistent_term` queries. Wire into `dreamvm-host-runtime`.
- **`erly-global-tokio`** -- async `global` registered-name
  queries. Wire into `dreamvm-host-runtime`.
- **`erly-anchor-tokio`** -- peer-side cleanup-on-disconnect.
  Required for tracing teardown on observer disconnect.
- **`erly-net-kernel-tokio`** -- async client for
  `net_kernel:get_state`, `connect_node`. Wire into `dreamvm-node`.
- **`erly-code-host-core`** -- substrate-generic `code_server` host.
  Required when peers query DREAM's code server via
  `{code_call, Pid, Req}`. Wire into `dreamvm-host-runtime` or new
  `dreamvm-bif-code-host`.

## Erly-side roadmap items DREAM should track

- **`erly-etf` is the leading 1.0 candidate per erly's plan.**
  `dreamvm-etf` + `dreamvm-distribution` + `dreamvm-bif-erlang` +
  `dreamvm-loader` all depend. Ensure DREAM's thin wrappers are
  clean before erly-etf hits 1.0 (Hyrum's Law kicks in).
- **`erly-sys` oracle is the last unfinished ADR-0008 oracle** per
  erly's plan. DREAM's `sys:get_state`/`replace_state`/`get_status`
  items depend.
- **Phase 9.5 capability triplets active in erly** (`erly-code` +
  `erly-code-blocking`, `erly-port-info` + `erly-port-info-blocking`).
  When erly ships `erly-code-blocking`, DREAM's
  `dreamvm-host-runtime` should pick it up rather than reinventing
  the wire codec.

## Erly crates NOT to consume (preempting future questions)

- `erly-node-blocking`, `erly-erldist-blocking`,
  `erly-dist-pool-blocking`, `erly-rpc-blocking` -- blocking-runtime
  variants; DREAM is tokio.
- `erly-genserver-*`, `erly-supervisor-host-*` -- DREAM runs OTP
  `.beam` files through interp; consuming Rust-native gen_server
  hosting would bypass interp + break BEAM-compat.
- `erly-erl-ast`, `erly-erl-rewrite`, `erly-core-erlang`,
  `erly-spec*`, `erly-types*` (direct) -- static-analysis tools;
  only earn place if Tier 2 JIT triggers.
- `erly-cluster*` (full surface) -- operator control-plane tools,
  not node-participant. DREAM is a participant.
- `erly-mnesia`, `erly-dets`, `erly-disk-log`, `erly-ets-snapshot`
  -- offline file readers, not runtime modules.

# Crate organization

## New crates

- **`dreamvm-trace`** (layer 6/7). Owns trace flag types, trace-
  event emission helpers used at dispatch sites, IP-tracer port
  resource type, per-MFA match-spec entry storage, `call_time` +
  `call_count` accumulators. `dreamvm-bif-erlang` exposes the BIF
  surface that delegates.
- **`dreamvm-bif-runtime-tools`** (layer 6). Wraps `erly-fprof`,
  `erly-eprof`, `erly-msacc`, `erly-cprof`, `erly-cover` exposing
  them as BIF surfaces matching the OTP `runtime_tools` application
  boundary.
- ~~**`dreamvm-compat-bins`** umbrella crate (one `[[bin]]` per tool)~~
  -- **REJECTED** by `docs/design/compat-binary-tree.md` in favour of a
  single multi-call `dream` binary + basename symlinks (busybox pattern;
  simplicity.md). OTP's own tools share a single launcher shape; twelve
  `main`s buy nothing.

## Crate splits

- **`dreamvm-sched` god-object decomposition** (also under
  Substrate). Split into `dreamvm-sched` (run loop), `dreamvm-env`
  (code/atoms/modules/ets), `dreamvm-controllers` (AC / boot).
  Land before multi-scheduler.

## Crates to branch (mirror ADR 0012 pattern)

- **`dreamvm-types`** (84-line scope doc, v0.6-CONTINGENT). Built
  for JIT Tier 2 which only lands if the perf bar demands it.
  Recommendation: move to a `tier2-prep` branch, remove from `main`,
  re-pull when the perf measurement triggers Tier 2 work. Needs an
  ADR.

## Crates to audit

- **`dreamvm-etf` vs `erly-etf` overlap.** DREAM ships `dreamvm-etf`
  alongside the `erly-etf` it consumes. Why both? Research thread:
  walk `dreamvm-etf` exports and decide per-symbol: upstream /
  DREAM-side / merge into `dreamvm-distribution`. Not blocking v0.6
  but worth a clean-up pass when other distribution work touches it.

# Concrete v0.6-IN items with known fix locations

- **`put_record/6` (opcode 189) -- OTP 29+ native-record creation.**
  Stub landed: modules with opcode 189 load cleanly and a stale call
  raises `error:{badrecord, Id}`. Full impl rated XL: requires
  `Repr::NativeRecord` in `dreamvm-term`, GC integration, per-VM
  `ErtsRecordEntry` table staged across code loads, module-load-time
  registration. Trigger: a real OTP 29 consumer compiles with native
  records (`is_native_record` always branches away in current OTP
  stdlib). See `docs/process/opcode-coverage-audit-2026-06-06.md`.

## Audit round 2 (2026-06-11): cross-crate items with fix locations + decisions

An independent two-round audit landed dozens of in-crate fixes plus a
build wave. These are the remaining items whose
fix spans crates a single-crate agent could not touch; each carries its
OTP citation, fix location, and decision inline. `DECISION:` marks a
direction already settled.

### Critical (corrupts running processes / production paths)

- **`sched::boot_executor::drive_until_exit` async-delivery race.**
  (`crates/dreamvm-sched/src/controllers/boot_executor.rs` ~521-531, the
  `RunResult::Drained` -> `next_timer_deadline` sleep.) When no process is
  `TrapWaiting` but a socket delivery is in flight, the loop sleeps all the
  way to the nearest `receive ... after` deadline without re-draining the
  socket-delivery registry -- so a `{tcp,...}`/`{ssl,...}` payload pushed by
  a reader task during the sleep is not delivered until a far-off timer
  fires. Affects the **production boot path** and leaves the six `tcp_*`
  probes latently flaky (one was stabilized in-test this session). FIX: cap
  the sleep to a small poll interval when
  `scheduler.socket_delivery_registry().registration_count() > 0`.

### BEAM-compat divergences (v0.6-IN)

- **`fun erlang:halt/0` via a native HO BIF skips the flush-drain.**
  The normal `halt` flush-drain landed (the three dynamic-apply sites);
  the gap is a `fun erlang:halt/0` dispatched by a *native* HO BIF (e.g.
  `lists:foreach(fun erlang:halt/0, [x])`) reaching `apply_fun_inner`'s
  static-BIF arm, which has no `ProcessBifCtx` and takes the immediate
  `process::exit` body. Unusual; wire when `apply_fun_inner`'s
  external-fun arm gains `ProcessBifCtx` access (same fix as the
  runtime-intercept HO-BIF gap below).
- **Daemon banner residual:** `NodeTerminated` in `daemon_cmd.rs` drive
  thread uses raw `eprintln!` (not `daemon_enote!`) -- a crash path that
  should be gated on shell mode.
- **Workspace Cargo version is stale (0.4.0).** Leaks into
  `system_version`, the CLI boot/daemon banners, and the CBOR crashdump
  header. Bump `Cargo.toml workspace.package.version` when v0.6
  versioning is decided; the strings self-heal.
- **Dynamic-apply intercept gaps (the runtime + pdict families are
  reachable; these remain).** (a) `apply_fun_inner`'s external-fun arm
  has no `ProcessBifCtx`, so a `fun erlang:system_info/1` (or
  `fun erlang:erase/1`) dispatched by a *native* HO BIF
  (`lists:foreach`/`map`, `maps:map`) routes into the `.beam` nif_error
  stub -- the ignored test `pdict_via_higher_order_bif_apply_fun`
  reproduces it (OTP: `[1, undefined]`). (b) The non-runtime intercept
  families (code / init / file / port / persistent_term CallExt
  intercepts) are still unreachable via dynamic apply -- e.g.
  `apply(persistent_term, get, [K])` from erl_eval. Sweep the same way.
- **Match-spec `IsFunctionArity` requires a literal N at compile time.**
  OTP compiles guard-BIF args as general expressions, so
  `{is_function, '$1', '$2'}` is plausibly legal but a DREAM compile
  error. Unverified -- probe first.
- **Match-spec `ets:match_spec_run/2` caller-pid residual.** The
  do_catch body model + guard_tab + arithmetic comparators landed; the
  registry path (`EtsRegistry::match_spec_run`, no caller pid)
  guard-fails `self/0`/`node/0`. Thread a caller pid into it if a real
  consumer needs them there (OTP runs `match_spec_run` in the calling
  process).
- **`xtask gen-ets-oracle` spot-checks are hardcoded 1-13.** An
  is_record spot-check (entry 14) would extend coverage; xtask was
  outside the is_record chunk's crate constraint.
- **Hoist a `Term`-level tuple-record predicate.** The is_record
  guard arm added a layer-legal but heavy `dreamvm-ets` ->
  `dreamvm-bif-erlang` dep edge (pulls loader/flate2/chrono into
  ets's build closure). The established sharing pattern for type
  tests is a `Term::is_*` helper in `dreamvm-term`; moving the
  tuple-record predicate there and pointing both consumers at it
  drops the edge. Three-crate refactor; deliberately deferred.
- **ETS compiled match-spec must be a magic ref -- GOVERNED BY ADR 0013
  (chunk N5).** `ets:match_spec_compile/1` returns `{'$dream_ms', Spec}`
  (a tuple); OTP returns a MAGIC REF (`erts_db_make_match_prog_ref`), and
  `ets:is_compiled_ms/1` checks it. Observable via `is_reference/1`. Same
  representation class as `re:compile`, `binary:compile_pattern`, and zlib
  stream handles (all `Repr::Resource` where OTP uses `reference()`) -- ONE
  cross-cutting work item. ADR 0013 folds it into the narrow-Term redesign:
  the boxed-ref payload gains a magic-payload slot + a `Ref -> program`
  side table, so these return real `is_reference/1`-true refs. Sequenced as
  N5, after the boxed-ref variant lands. See ADR 0013 §3.
- **Undefined-MFA spawn child exits `noproc` (should be `undef`) and does
  not wake a monitoring parent.** In `drain_spawn_intents`
  (`dreamvm-sched/src/run_loop/drain.rs`), a `SpawnIntent::Mfa` whose
  function is not found in the resolved module exits the child with reason
  `noproc`; OTP crashes the child with `undef` (verified live: a
  `spawn_request`/`spawn_opt` of `io:format/9` yields
  `{'DOWN', Ref, process, Pid, {undef, [{io,format,Args,[]}]}}`). Worse,
  the parent that monitored the child is parked on `receive` and is not
  woken by that exit -- the scheduler drains with the DOWN undelivered.
  Shared by `erlang:spawn_opt/4` and `erts_internal:spawn_request/4`
  (both route through `drain_spawn_intents`). The fix is two-part: (a)
  exit reason `noproc` -> `undef` with the OTP `{undef, [MFA]}` shape;
  (b) ensure the monitor-DOWN delivery from that exit re-enqueues the
  parked observer. `dreamvm-sched/tests/local_spawn_request.rs`
  (`..._arity_mismatch_spawns_success_reply_not_badarg`) pins the success
  half today; extend it to assert the `{undef, _}` DOWN once (a) + (b)
  land. OTP source: `erts/emulator/beam/beam_common.c` `EXC_UNDEF`;
  `erts/preloaded/src/erts_internal.erl:1011` `spawn_init`.
- **Distributed-spawn name/alias exit 2-node daemon differential**
  (residual; the live-path name/alias exit resolution + the monitor arm
  landed, covered by drain/collect-level unit tests only). Add a live
  `erl -name` peer doing `exit({global,Name},R)`/`exit(Alias,R)`/
  `demonitor` into a DREAM `-sname` daemon, asserting DREAM's behaviour
  matches C BEAM. Needs the `TEST_ERL_SNAME`-gated harness shape (search
  the existing 2-node daemon-differential tests for the pattern). The
  arity-vs-arglist-badarg part of this entry was retired: empirically
  (OTP 29.0.1) and per `erts/emulator/beam/bif.c:1068`
  `erts_internal_spawn_request_4`, an arity-vs-arglist *mismatch* is NOT
  a `badarg` -- the C BIF only checks `is_atom(M)`/`is_atom(F)`/proper
  `ArgList`, then spawns the doomed child (success spawn_reply) which
  crashes `undef` async. The real gap was the missing local
  `erts_internal:spawn_request/4` BIF (a local `spawn_request` faulted
  `undef` at the call site); now landed in `dreamvm-bif-erlang`.
- **interp HO-BIF trap-resume substrate.** A `.beam` fun passed to a
  native HO BIF (`lists:sort/2`, `filtermap/2`) parking on `receive`
  trips the `apply_fun` fault instead of trap-resuming. The substrate
  half (`setup_closure_entry`/`ApplyFunCall`, interp lib.rs ~4604-4660)
  is still deferred. (Related: the `apply_fun` substrate smell in the
  cross-cutting observations.)
- **`controlling_process/2` mailbox flush + non-erlang `PROCESS_BIF_REGISTRY`
  wiring.** Owner-gate done in inet+ssl; the FLUSH (re-deliver queued
  `{tcp,..}`/`{ssl,..}` from old owner to new) needs cross-process mailbox
  access in `dreamvm-sched`. AND the interp only loads
  `dreamvm_bif_erlang::PROCESS_BIF_REGISTRY`; ssl/inet export their own that
  is never wired (`extend_process_bif_resolver` in `dreamvm` / interp).
  DECISION: wire all crates' PROCESS_BIF_REGISTRY into the aggregation (bounded);
  the mailbox-flush is part of the shared "scheduler mailbox-manipulation from a
  BIF" capability below.
- **Scheduler mailbox-manipulation capability** (unblocks several): pg
  `demonitor/2` flush, `controlling_process/2` flush. All need a way for a BIF
  to drain/rewrite another process's mailbox via the scheduler. Design it once.
  (Dist `DemonitorPName` does NOT need this -- it only removes a `monitors_in`
  entry on the named process; done in the live-path name/alias resolution
  chunk above.)
- **pg per-scope host isolation + `demonitor/2` flush.** `PgHostHandle`
  (`dreamvm-host-runtime`) has no scope parameter, so pg scopes collapse onto
  one host (OTP `pg:start_link(s1)`+`s2` are independent). DECISION: add a scope
  param to the host API. The demonitor flush is the mailbox-manipulation item.
- **Per-suspender suspend-count semantics.** DREAM models suspension as a single
  `Suspended` bit; OTP keeps a per-suspender nested count
  (`erl_process.c:9064-9210`). Consequences: one `resume_process/1` wakes a
  target suspended N times; any process can resume one it never suspended;
  async `erts_internal:suspend_process/2` returns `not_supported`. Paired change:
  data model in `dreamvm-process` + BIF wiring in `dreamvm-bif-erlang`
  (suspend_process/1 :5662, resume_process/1 :5712, erts_internal:suspend_process/2 :6625).
- **DREAM-wide stacktrace fidelity.** DREAM rebuilds stacktraces from the live
  stack (so `raise/3` does not preserve a caller-supplied trace verbatim) and
  emits `[]` location slots + a DREAM-only `[{ip,N}]` (no per-IP `{file,line}`).
  FIX: thread source-line metadata from the loader through `dreamvm-error`'s
  `StackTrace` + carry the supplied trace on `raise/3`. Broad; user-visible.
- **Top-level bare tail-call into a trapping BIF -> `UnsupportedInstruction`.**
  OTP rewrites heavy tail-BIF sites into a resumable `i_call_ext + deallocate_return`
  frame; DREAM's `Deallocate + CallExtOnly` with an empty stack has no frame to
  resume into. FIX: synthesize a top-level resume frame (interp substrate).
- **Export dual-source-of-truth** (investigate first). `function_exported/3`
  answers from the ExpT-derived registry while external dispatch scans
  `module.functions`. A mutated `.beam` (ExpT `fact/99` vs body `fact/1`) yields a
  registry export naming no dispatchable function. The loader is OTP-faithful
  (`parse_export_table` validates ranges, not arity-vs-body). REPRODUCE the
  auditor's OTP-29 result (`function_exported(factorial,fact,99) -> false`) before
  acting -- it suggests OTP WOULD register the corrupted arity. Spans ir/sched/
  bif-erlang/interp.
- **inet option strictness + `native_name_encoding`.** DECISION: (a) closed-socket
  `setopts/getopts -> {error,einval}` -- do it (low Phoenix risk). (b) `setopts`
  unknown-option strictness: the leniency masks UNIMPLEMENTED options, not
  truly-unknown ones, so the chunk is "audit which options Phoenix/Cowboy pass
  that DREAM ignores -> IMPLEMENT those -> then make truly-unknown strict (einval)",
  gated on a `just acceptance` run. (c) `+fnl`/`+fnu` filename encoding: parse in
  `dreamvm-cli`'s erl-flag parser, store as a VM-global in config/host-runtime,
  thread into `dreamvm-bif-file`'s `path` module (`native_name_encoding/0`
  currently always UTF-8 = OTP's `+fnu` Linux default, so no divergence on the
  supported config).
- **`binary_to_term` compressed-payload atom interning** (narrow residual): the
  new `etf::intern_atoms` (shipped this session) skips `COMPRESSED_EXT`, so a
  compressed non-safe payload's novel atoms still don't reach the node table.
  Needs the erly-etf decompress-then-walk helper (see ERLY-OWNED).

### Resilience / infra

- **`AtomLowerer::lower_atom` fallible (pervasive).** Returns `AtomIndex`
  (not `Result`) at ~40 sites across ir/interp/sched/cli/jit; the same
  `expect("atom table cap")` panics on atom-cap exhaustion. The top-level
  `dreamvm` facade entry points now return typed `VmError`, but deep interning
  sites still panic. DECISION: low priority (atom exhaustion is pathological,
  single-tenant); if closed end-to-end, prefer making only the loader / user-
  bytecode path fallible and leaving truly-internal interning as a framework-
  invariant panic (resilience.md).
- **Restore OTP default `logger_std_h` handler.** Currently suppressed, so
  `logger:get_handler_ids/0` omits `default`. Needs logger_olp/logger_sup
  overload-protection supervision in the scheduler/boot substrate.
- **`error_logger:get_format_depth/0` should read kernel env** (LOW -- deprecated
  since OTP 21). Hardcodes `unlimited`; OTP reads `application:get_env(kernel,
  error_logger_format_depth)` and returns `max(10, Depth)`. Needs ETS access
  from the native BIF surface.

### Test-infra + oracle discipline (ADR 0008)

- **Oracle regenerator project.** Make `gen-bif-oracle` /
  `gen-interp-oracle` / `gen-exception-oracle` FULL regenerators driving
  OTP over the entire committed input set (matching `gen-asn1-oracle`),
  tag genuinely-non-reproducible entries (e.g. distribution handshake
  nonces) with the `curated = true` + `curated_reason` carve-out
  formalized in ADR 0008's Amendments, and retro-tag the existing jiffy /
  distribution curated entries. Also folds in `xtask gen-jiffy-oracle`
  (reads a hardcoded list, not the committed TOML; clones unpinned
  upstream jiffy) and the lists/maps HO oracle drivers (inert `args=[]`
  rows; need an interp-driven harness to run an HO BIF end-to-end).
- **test-harness bindings-aware oracle assertion.** `assert_matches_oracle` calls
  `parse_term_notation` with EMPTY bindings, so oracle entries with `Pid(N)`/`Ref(N)`
  placeholders are SKIPPED. The harness already has `parse_term_with_bindings` +
  `TermBindings`; wire a bindings-aware entry point end-to-end through the
  bif-erlang/process oracle drivers (populate bindings, stop skipping).
- **Centralize `dreamvm-test-fixtures` dev-dep** in `[workspace.dependencies]`
  (spans 13 crates + root). Mechanical; partial conversion is worse than none.

### Cleanups / low

- **`float_to_list_scientific20` duplication.** `dreamvm-bif-lists::construction.rs`
  duplicates the exponent fix-up in `dreamvm-bif-erlang::stdlib::format_scientific_otp`;
  hoist one copy into `dreamvm-term` (shared dep).
- **`erlang:raise/2` is vestigial** (`bif-erlang/stdlib.rs:664`) -- OTP has no
  `raise/2`; the BEAM `raise` instruction only ever supplies error/exit/throw.
  Grep for interp callers; delete pre-1.0 if dead.
- **Remaining RSA-PSS gaps** (`dreamvm-bif-crypto`): distinct `{rsa_mgf1_md, X}`
  where X != signing digest -> `notsup` (the `rsa` crate ties MGF1 to the signing
  digest); a true RFC-8017 MAX-salt (`-2`) verifier. Documented in the crypto
  scope doc; promote when a strict consumer appears.
### ERLY-OWNED (route to erly agent-pool)

- **Loader accepts the OTP-20 legacy `Atom` chunk that C BEAM rejects.**
  `erly-beam-format::iff.rs::select_atom_chunk` falls back to the latin-1 `Atom`
  chunk; C BEAM rejects with `BEAMFILE_READ_OBSOLETE_ATOM_TABLE`.
- **`[safe]` must decompress `COMPRESSED_EXT` before the safe atom check.**
  OTP decompresses first (`external.c:1744/1758`) then applies the safe check on
  the inflated stream. erly owns the zlib framing; needs an erly-etf decompress
  helper the dreamvm-etf prescan/intern can call (unblocks the compressed
  `binary_to_term` residual above).

# Cross-cutting design observations

- **Opcode coverage at 91.7% (132 active; 11 unsupported).** The
  coverage audit (`docs/process/opcode-coverage-audit-2026-06-06.md`)
  surfaced 11 gaps: `set_tuple_element/3` (pre-OTP-29 `.beam` only;
  zero impact on OTP 29 compiled code), `executable_line/2` and
  `debug_line/4` (coverage-instrumentation-only), native-record opcodes
  187/188/190/191 (stubbed as always-branch; no widespread OTP stdlib
  use yet), and `put_record/6` (opcode 189, Large). The Concrete items
  section above has the actionable entry for opcode 189.
- **`persistent_term:info/0` memory estimate is ~10x-100x low.**
  Fresh-eyes v3 F8: DREAM returns `count * size_of::<Term>() * 2`
  rather than walking stored terms. Observable if an operator reads
  `persistent_term:info()` and compares with OTP. Not blocking; fix
  when a v0.6 perf-instrumentation chunk touches it. Walk with a
  `Term::flat_size`-style estimator and sum.
- **The "stub returns wrong value silently" class of bug** is the
  recurring trap. Each is "accept and return plausible value" rather
  than "fail honestly." **Discipline:** when adding or auditing a
  BIF, the decision tree is (a) implement real semantics, (b) return
  honest error (`badarg`, `not_implemented`), or (c) document the
  stub and add a sweep entry -- never silently lie.
- **v0.6 backlog clusters are not dependency-sequenced.** Multi-
  scheduler substrate is a prerequisite for K3 reduction model, GC
  root-set narrowing, signal queue MPSC, per-VM isolation; term
  repr (bit-level binaries) blocks several `bs_*` opcodes;
  `apply_fun` external-fun trap path unblocks telemetry intercept
  removal. The flat-cluster shape does not make these chains
  explicit. Build a dependency DAG before the next big substrate
  chunk if sequencing becomes the bottleneck.
- **Memory entries for v0.5 / closed phases accumulate.** Memory
  at `~/.claude/projects/-home-devuser-projects-dreamvm/memory/` has
  substantial v0.5-era project entries. Periodic grooming: archive
  v0.5 phase entries; keep durable methodology entries.
- **`apply_fun` substrate complexity smell.** The trap+resume
  substrate landed across a long arc. The shape where DREAM tries to
  fit BEAM's process-yield semantics into Rust async is fundamentally
  lossy. **Worth a design review** when the next substantial
  substrate touch comes through.
- **`BifReturn` / `Result` pattern-match fragility.** The unsafe-jit
  shims missed wrapping `BifReturn::ApplyFunCall` in `Ok(...)`.
  `BifReturn` enum has 3 variants (`Term`, `Trap`, `ApplyFunCall`)
  all wrapped in `Result`, giving 4 effective shapes to match.
  Consider: is `BifReturn` the right type, or should the trap +
  apply-fun paths surface differently?
- **"Single-tenant correct" assumption masking real bugs.** Several
  `// single-tenant is fine` comments mark spots where the assumption
  may not hold under multi-VM tests. Sweep + reclassify under
  per-VM isolation (now Phase 2 landed).
- **Daemon argv-parsing pipeline has too many entry points.**
  vm.args + CLI flags + trailing `--` passthrough + `--sys-config` +
  `dream.toml` + env vars all converge on the same config. Document
  a precedence table before adding the next set of v0.6 knobs.
- **Per-surface key parity (process_info / statistics / port_info /
  system_info) re-verifies on every OTP bump** -- the checklist
  lives in `docs/process/otp-bump-procedure.md`; `bif-gap-sweep`
  catches new MFAs but not new keys on existing BIFs.
- **BIF-layer stubs left in place after interp intercept overrides.**
  `#[interp_override_ok]` acknowledges intentional dual paths. Audit
  any new interp intercept for corresponding BIF-layer stub.
- **Two distinct `Pid` types confuse caller-signature mechanics.**
  `dreamvm_term::Pid` (in-VM packed) vs `erly_symbols::Pid` (raw
  identity). Conversions are `pid.inner().clone()` one way and
  `dreamvm_term::Pid::new(erly_pid)` the other. Document the
  convention at the `wants_process` macro doc + add a compile-time
  check that the parameter type is the expected one.

# Migration documentation (v0.6 pre-ship)

User-facing documentation gaps. These do not gate the v0.6 code
work but block external evaluators and BEAM-user migration.

- **`mix test` against DREAM** explicit empirical scenario entry.
  Distinct blockers: `apply_fun` for ExUnit, `telemetry` for
  instrumented tests, `code:load_binary/3` for `meck`.
- **`tprof` end-to-end** -- gaps documented in the tprof probe;
  fold into `docs/profilers-guide.md` when closed.

---

# v0.6-CONTINGENT -- gated on perf bar

Lands only if `docs/stewardship/performance-bar.md` measurement
says it does. "We might need this someday" is not a trigger.

- **JIT Tier 2** (type-specialized dispatch) + `dreamvm-types`
  lattice consumer. **DECIDED: DEFER, substrate-first (ADR 0017).**
  The bar is MEASURED (4/5 workloads FAIL) and the root cause is the
  56-byte boxed `Term` (ADR 0013), which the substrate program
  (narrow-`Term`, multi-scheduler ADR 0014, dispatch-loop) attacks
  directly -- a layer below the JIT. Decisive evidence (ADR 0017): C
  BEAM's own JIT (BeamAsm) is a template/copy-patch JIT that buys ~2x
  over the OTP interpreter; DREAM's gap is 17x-1500x, so it is a
  representation cost, not a missing JIT, and a template JIT cannot
  close it. Tier 2 is NOT pursued until the substrate wins land and the
  bar is RE-MEASURED under the multi-scheduler daemon; it triggers only
  if a workload still misses 1.5x *and* the residual is
  dispatch-attributable (not GC/alloc/message-passing/scheduling, which
  Tier 2 does not fix). Full reasoning + trigger + Tier 2 definition in
  ADR 0017; `docs/crates/dreamvm-jit-cranelift.md` + `dreamvm-types.md`.
- **JIT y_stack model port** -- only if JIT grows cross-catch
  unwinding.
- **JIT reduction accounting (Tier 1)** -- correctness item
  (currently 0 reductions = JIT can spin infinitely). **IN, not
  CONTINGENT** despite living in JIT scope.
- **JIT `BifReturn::Trap` shim correctness** -- correctness; same.
  **IN.**
- **X-register file scale** (narrow `Term` -- ADR 0013 decided the rep:
  low-bit tagged `u64`). TRIGGERED by the per-proc memory floor in the
  perf bar (`scripts/perf-spawn-rss.sh`). The register file is only a
  slice (~32 kB) of the per-proc footprint, so it must land together
  with the `dreamvm-process` per-proc-floor item below to move the
  number. Authoritative measurement:
  `docs/process/substrate-progress-post-n3.md`.
- **`dreamvm-process` per-process memory floor (IN, not CONTINGENT).**
  The dominant component of DREAM's per-proc memory gap vs C BEAM's
  2.4 kB idle floor lives beyond the register file -- PCB struct sizing,
  initial heap floor, and/or scheduler-queue node allocation in
  `dreamvm-process`. Investigate PCB field sizing, `INITIAL_HEAP_SIZE`,
  and whether idle procs over-allocate. Pairs with the multi-scheduler +
  X-reg-scale substrate work. Authoritative measurement:
  `docs/process/substrate-progress-post-n3.md`.
- **CATree ETS backend.** Trigger: concurrent ETS contention
  appears under multi-scheduler.
- **Lock-free atom-table read path** (hazard-pointer). Trigger:
  atom intern throughput in profiles.
- **HAMT transition for maps > 32 entries.** Functionally correct
  today; performance diverges on large maps. Trigger:
  Phoenix.Presence with many users in perf bar.
- **`decentralized_counters` for ETS.** Trigger: counter contention.
- **TLS session resumption.** Correctness-acceptable; trigger:
  high-connection-rate deployment.
- **Acceptor pool single-mutex.** Phase 6.2 fix deadlock; scale-out
  remains. Trigger: load characterisation.
- **Per-pool GC variation.** Trigger: pool-policy diversity in
  scheduler design.
- **`unsafe-gc` arena, `unsafe-threaded-dispatch`, `unsafe-mailbox-
  linked-list`.** Per ADR 0009: feature-gated, default off, requires
  criterion evidence >=20% improvement on a realistic workload.
- **`compile_pattern/1` perf-bar measurement** -- the Aho-Corasick
  implementation is in; measure against the bar when the perf
  sweep runs.
- **Streaming / mmap `.beam` load path.** Trigger: load time in
  benchmarks.
- **`SelectVal` Box<[...]>** vs Vec. Trigger: criterion data.

## Perf-bar measurement infrastructure -- remaining rigs

The exact C-BEAM-relative compute/memory harnesses
(`scripts/perf-throughput.sh`, `scripts/perf-spawn-rss.sh`) exist; the
authoritative post-flip verdict and per-workload levers live in
`docs/process/substrate-progress-post-n3.md` and the v0.6 readiness
audit. The ETS-contention, multi-scheduler-contention, and cold-start
criterion rigs have landed (`crates/dreamvm-ets/benches/ets_ops.rs`,
`crates/dreamvm/benches/sched_contention.rs`,
`crates/dreamvm/benches/cold_start.rs` -- see the bench header for how to
run + which trigger/bar each informs; pointer also in
`docs/stewardship/performance-bar.md`). The cold-start rig measures the
Class-4 boot-to-ready latency (bare scheduler-init floor vs full OTP
kernel boot to ready: kernel_sup + code_server + file_server_2 up);
run it with `cargo bench -p dreamvm --bench cold_start`.

The **Class-3 distribution-throughput rig has LANDED**
(`scripts/perf-dist-throughput.sh` + the `dist_storm` driver
`crates/dreamvm-cli/examples/dist_storm.rs` + the in-process codec floor
`crates/dreamvm-etf/benches/dist_codec.rs`). It measures DREAM's dist
client (msgs/sec, RTT p50/p95/p99) against a C-BEAM `erl` responder,
with a C-BEAM `erl` rpc loop as the baseline -- the ratio is the
Class-3 bar verdict (small leg measured ~1.15x, within 1.5x). It feeds
the dist arm of the JIT-Tier-2 evidence + the Class-3 regression gate.
Two findings it surfaced: the outbound-fragmentation 64 KiB defect (see
`## Distribution`) and the bare-daemon-runs-no-rex responder bound (both
recorded in `docs/design/remaining-perf-rigs.md` Section 1.7). The
remaining perf-rig work that still gates CONTINGENT triggers:

- **Phoenix-under-load load rig** (Class-1) -- blocks the HAMT large-map
  trigger + the X-register-scale trigger + the Class-1 bar. Specified in
  `docs/design/remaining-perf-rigs.md` Section 2 (setup, workload,
  measurement, bar thresholds + triggers, and the MANDATORY
  resource-guard discipline -- `systemd-run MemoryMax` + bounded counts +
  timeouts, because the dispatch cliff makes heavy runs a box-killing
  runaway risk). A standalone release-readiness-walk script, not
  `just preflight`.

---

# ERLY-OWNED -- route to erly

Primitives DREAM consumes via thin wrapper. When v0.6 surfaces the
gap, route to erly's backlog.

- `:erpc` / `rpc:call/4` -> `erly-rpc-tokio`.
- `.boot` `$ROOT` resolution -> `erly-boot-script`.
- `:fprof` -> `erly-fprof`, `erly-fprof-tokio`.
- `:eprof` -> `erly-eprof`, `erly-eprof-tokio`.
- `:msacc` -> `erly-msacc`, `erly-msacc-blocking`, `erly-msacc-tokio`.
- `erl_crash.dump` generation -> `erly-crashdump`.
- `release_handler` scaffolding -> `erly-release`.
- Cluster ops primitives -> `erly-cluster*`.
- `erly_symbols::Pid` atomicity -> `erly-symbols`.
- `system_info` / `process_info` cross-node primitives ->
  `erly-system-info*`, `erly-process-info*`.
- `port_info` cross-node -> `erly-port-info*`.
- `sys` module host -> `erly-sys*`.
- `net_kernel` host -> `erly-net-kernel*`.
- `global` / `global_group` host -> `erly-global*`.
- `persistent_term` primitives -> `erly-persistent-term*`.
- Pure-Rust OTP-service convergence (`NodeSubstrate` seam) ->
  `erly-node-substrate`, `erly-node-substrate-conformance`,
  `erly-supervisor*`, `erly-genserver*`, `erly-app-runtime*`.

Verify erly-prep before consuming new erly surface (check erly's
`docs/process/plan.md` *Last completed* or erly `main`).

---

# v0.6-OUT -- explicitly out of scope

Named here so a cold pickup sees what we declined. Not deferred;
permanently out of v0.6.

- **Multi-tenant primitives.** Per-tenant atom partitioning, ETS
  quotas, reduction budgets, sandbox policies, audit log.
- **WASM, embedded microcontroller, unikernel.**
- **DREAM-specific OpenTelemetry stack.** Telemetry handlers fire
  correctly per BEAM contract; new DREAM-shaped surfaces are out.
- **C NIF ABI compatibility.** Curated Rust reimplementation
  remains the strategy; per-NIF surface ships as needed.
- **Reimplementing every OTP module from scratch.** DREAM consumes
  the OTP `.beam` files where possible; native fast paths only
  where measured.
- **`gen_sctp:*`** unless a consumer appears.
- **wxErlang GUI bindings.** Headless only.
- **`mFn:M:F/A`** for proprietary VM extension hooks.

Reclassified from OUT to CONTINGENT (the "no consumer" deferral
didn't hold up to scrutiny):

- **`:mnesia`** -- CONTINGENT (trigger: any application using
  mnesia for state).
- **`:ssh` + `:ssh_sftp`** -- CONTINGENT (trigger: any operator
  who wants SSH-based introspection or any application using SSH).
- **Atom GC** -- CONTINGENT (trigger: production node with long-
  running adversarial input). Default `+t 1048576` limit is real
  and breachable.
- **Adversarial bytecode hardening (single-tenant resilience).**
  CONTINGENT (trigger: any production deployment loading bytecode
  from non-trusted sources). Multi-tenant isolation is out; basic
  resilience against a misbehaving `.beam` is not. Per
  `resilience.md`: "DREAM is user-facing infrastructure; a crashing
  VM is worse than a typed error."

---

# Research threads (dispatch as backlog thins)

When `plan.md` *Now* + *Up next* + the regular backlog above are
exhausted, dispatch a research thread BEFORE declaring done.
Each is a named lead that surfaces net-new backlog entries.

## 1. Stdlib coverage sweep
Enumerate every module + exported function in OTP 29.0.1 stdlib
(`erts/preloaded/`, `lib/stdlib/`, `lib/kernel/`). Cross-check
against DREAM's coverage. Surface unmet entries.
Trigger: anytime; cumulative.
First sweep landed 2026-06-12: findings in `## Stdlib BIFs / Stdlib
coverage gaps (2026-06-12)` above. Modules not yet swept at per-BIF
resolution: `file`, `filename`, `unicode` (sub-fn level), `re`,
`zlib`, `sasl`, `observer`, `runtime_tools`, `inet_db`, `net_kernel`,
`mnesia`, `dets`, `logger`.

## 2. Tooling persona empirical loop
Install DREAM via mise. Run a BEAM developer's first-day flow:
`mix new myapp`, `mix deps.get`, `iex -S mix`, `mix test`,
`mix release`. Surface every break.
Trigger: after compat-binary phase lands; rerun on each iteration.

## 3. Observability smoke test
Attach `observer_cli` to a running DREAM node. Surface every
introspection BIF that errors or returns wrong shape. Repeat for
`:dbg`, `:recon`, `:fprof`.
Trigger: after the observability surface lands; rerun on regressions.

## 4. Phoenix-feature empirical loop
Drive the next Phoenix feature trace: channels, sessions, ecto /
dbconnection, presence under heavy churn. Surface the next BIF cliff.
First investigation round landed (`docs/process/phoenix-feature-investigation.md`).
Trigger: after each previous round lands.

## 5. OTP-version-bump dry run
Run all DREAM tests against the next OTP minor; surface every
divergence.
Trigger: when the OTP bump becomes ripe (Phoenix-dep forcing).

## 6. Perf bar measurement sweep
Run the v0.6 perf workloads (Phoenix LiveView under load, ring/fib/
sieve/gen_server/ets compute, dist throughput, cold start) against
current main. Record numbers. First v0.6 criterion baseline landed
(`docs/process/perf-bar-baseline-2026-06-06.md`); ring, sieve, and
gen_server ping-pong criterion benches added.
Trigger: after substrate cleanups land; rerun on each substrate chunk.

## 7. Cluster ops smoke
Drive `release_handler` rolling upgrade across 3 nodes; net
partition + heal; node drain; dynamic add / remove. Plan doc at
`docs/process/cluster-ops-smoke-plan.md`. Remaining piece: full
release_handler end-to-end, gated on Chain A.
Trigger: after `release_handler` scaffolding + Chain A land.

## 8. rebar3 / hex empirical loop
Erlang-native build flow: `rebar3 new`, `rebar3 compile`, `rebar3
shell`, `rebar3 eunit`, `rebar3 ct`, `rebar3 release`. Static BIF
cliff map landed (`docs/process/rebar3-empirical-investigation.md`).
Hard blocker on all commands: `file:consult/1` for `rebar.config`
(needs Chain A `file_server_2`). Use `REBAR_OFFLINE=1` for initial
testing post-Chain A.
Trigger: after Chain A `file_server_2` lands.

## 9. Dialyzer / typer empirical
Run dialyzer over a real Phoenix application using DREAM as the
runtime. Static dependency analysis landed at
`docs/process/dialyzer-empirical-investigation.md`.
Trigger: after dialyzer scoping pass lands.

## 10. Common Test empirical
Run a real OTP application's `common_test` suite via `ct_run`
against DREAM. Empirical investigation landed
(`docs/process/ct-run-empirical-investigation.md`); the remaining
blocker is Chain A `file_server_2` for the full ct_log path.
Trigger: after Chain A `file_server_2` lands.

## 11. Stress / soak
Run a representative Phoenix app for N hours under sustained mixed
load. Watch for memory leaks, FD leaks, process-table growth,
atom-table growth, signal-queue growth. Three gate durations (S1 1h,
S2 8h, S3 24h) and measurement metrics defined in
`docs/process/stress-soak-plan.md`.
Trigger: as v0.6 approaches readiness (S1 before each readiness-walk).

## 12. Migration documentation smoke
Walk the BEAM-user-to-DREAM migration path with the
`docs/dream-toml-schema.md`, `docs/mix-release-guide.md`,
`docs/operator-observability.md`. Surface every doc gap.
Trigger: pre-1.0 sweep.

---

# Methodology / cross-session observations

Design lessons that should bias future decisions. Reference material,
not work items. (Dispatch / worktree / integration lessons live in
`orchestration.md`, not here.)

- **Bias substrate-decision-time toward smoke-test discipline.**
  `docs/process/smoke-test-discipline.md` is underused. "If I move
  trap state onto Process, what does a Phoenix-dev persona see
  differently?" pulls UX concerns earlier than the empirical loop.
- **Multi-scheduler-readiness audit on each substrate change.**
  Every substrate refactor asks: "would this be different if I knew
  multi-scheduler was coming v0.6?" Bias the simpler refactor that
  way.
- **Minimal-daemon test rigs.** A minimal-daemon harness that
  exercises the run-loop + a single trapping BIF + dist accept
  without booting LiveView catches substrate bugs in minutes.
- **Re-examine the BIF intercept-vs-auto-load boundary.** Each
  intercept (ssl, gen_tcp, logger, io) is a future divergence risk.
  Intercept fewer things; lean on auto-load + trap substrate.
- **Intercept-shadows-real-code is recurring design debt.** Each
  new intercept declares its trigger-to-remove in the comment; each
  removal measures the boot stays green after.
- **Intercepts can mask MISSING FIXTURES.** Before deferring an
  intercept removal as "blocked on substrate," try removing against
  a test VM with the OTP modules the intercept would call preloaded.
- **"No internal consumer yet" is not a valid deferral reason for
  BEAM-compat behaviour.** The audience is `.beam` files compiled
  by real Erlang / Elixir / Gleam, not DREAM's own roadmap.
- **Sync `Handle::block_on` in a BIF body is a substrate smell.**
  Freezes every other BEAM process. For sync syscalls, use
  `std::net`; for genuine async, use `trap_io`.
- **Wholesale rewrites must port forward existing fixes.** Any
  non-trivial rewrite that touches the same surface as a recent
  load-bearing fix should grep for the fix's symbols before
  submitting; the fix's commit should land a unit test that pins it.
- **Bad-BIF-in-supervised-process cascade is a real diagnostic
  trap.** A symptom of "WS silent for 60s" can root-cause as a
  match-spec gap raising badarg 4 layers up in the supervision tree.
- **Test-fixture identity must be cluster-unique, not VM-unique.**
  Anything that crosses node boundaries must include `node()` or
  `System.system_time/1`; `System.unique_integer([:positive])` is
  per-VM.
- **LV `handle_info` for `Phoenix.Socket.Broadcast` suppresses the
  channel auto-forward to WS.** Cross-node LV test assertions should
  target rendered diff content, not the underlying
  `Phoenix.Socket.Broadcast` shape.
- **Match-spec gaps surface as restart-loop crashes, not loud BIF
  failures.** Crashes inside gen_server hot paths get rate-limited
  by logger; symptoms look like flakes.
- **Backlog observations that name a divergence must be verified
  against OTP before action.** Several "X diverges from OTP"
  entries during prior sweeps turned out misdiagnosed; always
  cite the OTP source line before opening a fix chunk.

---

# Standing background threads

Ongoing context; each awaits a forcing function.

- **Phase 3-5 empirical loop.** The probes at
  `crates/dreamvm/tests/phase{3,4,5}_*_boot.rs` are on the regular
  gate (un-ignored by Chain A infrastructure). They serve as
  regression guards for the OTP boot path.
- **Erly drift watch.** `../erly` changes under us; build breaks on
  upstream API drift are expected -- accommodate minimally on the
  dreamvm side, do not fix erly, route genuine erly concerns to
  the erly workspace.
- **North star (post-v0.6).** Pure-Rust single-binary DREAM =
  erly's OTP-service hosts (on `NodeSubstrate` seam) + DREAM's VM
  substrate. See ADR 0011, `docs/stewardship/erly-boundary.md`,
  `docs/crates/dreamvm-node-substrate.md`.
