# `dreamvm-core-exec`

Layer: 13 (`crates/xtask/src/check_layers.rs`; depends on `dreamvm-core-word`, `dreamvm-core-heap`, `dreamvm-core-bif`, `dreamvm-core-code`, `dreamvm-core-actor`, and `erly-crashdump`).

## Purpose

`dreamvm-core-exec` is DREAM's end-to-end execution runtime: it combines the
single-loop 64-bit bytecode interpreter (`run_turn` / `run_turn_with_kernel`),
full lowered OTP 29 opcode execution (`beam_ops`), multi-scheduler OS worker
pools and deterministic discrete-event cluster drivers (`MultiSchedulerPool`,
`SimCluster`, and `SchedulerRuntime<RealDriver | SimDriver>`), and turn
execution across all five polyglot Rust process homes (`polyglot`) with
`FlightRing` trace capture.

## Scope

- **Single-loop bytecode interpreter (`interp`, `beam_ops`).** Executes
  `BytecodeStream` (`Insn(u64)`) over `InterpTurnEnv`, keeping hot state local
  and returning 16-byte `TurnOutcome` in `(rax, rdx)`. X registers live in the
  scheduler's `XRegFile`; `InterpTurnEnv::x_window` is widened to the
  loader-computed `CodeModule::x_regs_needed` of every module the turn enters,
  and bounds GC roots and the registers the turn saves. A multi-key
  `get_map_elements` walks its keys in instruction order and keeps every
  destination found before the first missing key, as OTP does
  (`erts/emulator/beam/emu/map_instrs.tab`, `beam_jit_get_map_elements` in
  `beam/jit/beam_jit_common.cpp`). OTP's own walk order depends on the engine:
  its x86 JIT inline path (`emit_i_get_map_elements` in
  `beam/jit/x86/instr_map.cpp`) walks the loader-sorted keys backward; see
  [upstream footguns](../process/upstream-footguns.md). Implements OTP 29
  arithmetic (including `BigInt` promotion), bitwise ops, tuples, lists,
  `FlatMap`/`HAMT` access and updates, native records, closures
  (`make_fun3`/`call_fun`), `ExportIC` cross-module calls, `BifIC` core and
  stdlib BIF calls, `try`/`catch`/`raise` exception unwinding with symbolic
  stacktraces, selective `receive` with `recv_mark`/`recv_set`,
  `LocalTimerWheel` `after` timeouts, multi-segment `BsCreateBin`, and
  `bs_match` bit-syntax parsing.
- **BIFs that yield across turns (`beam_ops::park_or_finish_yielding_bif`).**
  A BIF that returns a `CoreYieldingBif` continuation runs its slices against
  the turn's remaining reductions. When the budget is exhausted, the call parks
  on the process as `ParkedBif` with its arguments and GC-traced `roots`, and
  the next turn resumes it in the interpreter before any other instruction so
  sibling processes run in between. Every collection while the call is in
  flight traces and relocates those `roots`. The JIT parks a call through the
  same path and leaves the resumed turn to the interpreter. Guard BIF sites
  cannot yield and finish inline. While parked, `ParkedBif::trap_mfa` reports
  the real public BIF MFA (`erlang:term_to_binary/1,2`,
  `erlang:term_to_iovec/1,2`, `erlang:binary_to_term/1,2`, `maps:merge/2`,
  `lists:reverse/2`, and so on) in `running` trace events and
  `process_info(_, current_function)`.
- **BIFs that trap to Erlang code (`beam_ops::trap_to_export`).** A
  `CoreBifFailure::Trap` continues the call as a call to the named export with
  the BIF's trap arguments, tail or not as the BIF call was, so call trace and
  the export's own reductions observe it cleanly. When the target module must
  autoload or finish `on_load` first, the trap arguments park on `ParkedBif`
  so the next turn enters the export instead of re-running the calling BIF.
  Every BIF call site charges
  its reductions through `charge_bif_call`: one base reduction plus any
  `O(1)` bulk work charge (`work >> K`).
  `binary_to_term/1,2` (`yielding_b2t`) decodes inputs up to `128 KiB` directly
  onto `heap.young` in Slice 0 with zero `DetachedEtfSlab` copy; larger
  binaries decode across turns into a detached slab and copy onto the heap on
  completion.
  `term_to_binary/1,2` and `term_to_iovec/1,2` run a single-pass
  `dreamvm_etf::core_wire::CoreTermEncoder`: terms finishing within `128 KiB`
  and `32,768` nodes complete inline in Slice 0 with zero continuation
  allocation and charge `encoded_bytes >> 8` reductions. Larger terms suspend
  the live encoder workstack as a `CoreYieldingBif` continuation and resume in
  bounded chunks across turns.
- **Adaptive BIF reduction calibration, `SimDriver` determinism, and `SliceOverrun` protection.**
  Ordinary function calls, guard BIFs (`0` in guard context), and inline SSA BIFs
  keep their fixed reduction contracts, while synchronous `CoreBifRegistry` BIFs
  and NIFs run two-tier hardware calibration on `RealDriver`: exponential
  cold-start sampling (`warmup_stage` `0..=8`) followed by scheduler-local
  non-atomic `1-in-4096` maintenance ticks (`WorkerScratch::bif_sample_tick` and
  `SchedulerShard::bif_sample_tick`) measured with `rustix::time::clock_gettime(ThreadCPUTime)`
  on Unix (monotonic `Instant` off Unix), plus explicit `BifCtx::extra_reds`
  charges. `SimDriver` and virtual-clock `SimCluster` never read host clocks or
  calibrated slot atomics, charging deterministic `1 + extra_reds` per call.
  On `RealDriver`, turns exceeding `2 ms` (`SLICE_OVERRUN_THRESHOLD_NS`) force
  immediate cooperative yield (`actor.hot.reds = 0`), reset `warmup_stage = 0`
  when unbilled reductions remained, append `FlightKind::SliceOverrun` to
  `FlightRing`, deliver armed `erlang:system_monitor` `{long_schedule, Ms}`
  notifications, and emit hysteresis-gated `tracing::warn!(target: "dreamvm::fairness", ...)`
  guidance when a warm native function routinely exceeds `1 ms`. Under real-clock
  `SimCluster::run_with_fuel_and_quota` (`SandboxedIsolate`), each turn deducts
  `max(spent_reds, turn_elapsed_ns / TARGET_NS_PER_RED)` from `remaining_fuel`.
  Process dictionary entries stay off-heap and `call_memory` reports DREAM's
  actual heap word delta.
- **Raw stacktraces (`beam_ops::build_raw_trace_tuple`, `build_stacktrace`).**
  A raise keeps `{CATCH_VAL, Class, Frames}`, where `Frames` stores the frame
  count followed by the exact `frames.len()` packed `(mod_id << 32 | pc)`
  small integers. The `[{M, F, A, Location}]` list is built lazily only when a
  `try`/`catch`, uncaught exit, or `erlang:raise/3` requests it
  (`build_stacktrace`). A frame whose code version was purged since is omitted;
  frames in code outside the code server are materialized immediately. A BIF
  error, `error/2,3`, and a failed binary construction rewrite their top frame
  and materialize immediately.
- **Collection reductions (`interp::gc_turn_roots`, `bill_collections`).**
  Collections run on real nursery or `bin_vheap` pressure and bill live-work
  reductions without synthetic schedule-in trap cycles.
- **Multi-scheduler cluster, `SimDriver`, and `RealDriver` (`cluster`, `runtime`).**
  `MultiSchedulerPool` drives `N` OS scheduler threads over `PidSlotDirectory`,
  `PagedActorSlots`, `SignalEnvelope`, `DetachedTerm`, and `SchedulerDoorbell`,
  preserving causal per-sender signal ordering (`Send`, `AliasSend`, `Link`,
  `Unlink`, `Monitor`, `Demonitor`, `Exit`) and `max_heap_size` enforcement.
  When `erlang:system_flag(schedulers_online, N)` lowers the online scheduler
  count, offline shards (`sched_id >= N`) immediately evacuate unbound runnable
  BEAM processes onto online schedulers `0..N` while parking processes pinned via
  `process_flag(scheduler, K)` (`K > N`) in `offline_bound` until scheduler `K`
  comes back online or the process unbinds. Native runtime coverage BIFs
  (`code:coverage_support/0`, `code:get_coverage_mode/0,1`,
  `code:set_coverage_mode/1`, `code:get_coverage/2`, and `code:reset_coverage/1`)
  execute in `beam_ops` gated on `SandboxSurface::TrustedNode` with
  `erl_kernel_errors` `error_info` frames, while `interp` updates `ModuleCoverage`
  atomic counters on `BCoverageFunc` and `BExecutableLine`. A
  garbage-collection request from another process runs on the target between its
  turns through the same collector as its own collections.
- **Collection policy (`interp::gc_turn_roots`).** Ports `erl_gc.c`'s
  `garbage_collect`: minor or full by `GEN_GCS`, a minor that falls back to a
  full sweep when the old heap cannot take the mature data or the old binary
  virtual heap is full, OTP's young and old block sizes, binary virtual heap
  resizing, and the `max_heap_size` check inside the collection (a kill
  refuses the collection; `gc_max_heap_size` traces the would-be block sizes).
  Heap checks count the stack, which OTP keeps in the heap block, and a received
  message whose fragments outgrow the free block collects. Under an active
  `IsolateQuotaAccount`, allocation refusal triggers an emergency full garbage
  collection (`shrink_to_live` preserving `min_free_after` nursery headroom)
  before raising `system_limit` or terminating the isolate. `SimCluster` and
  `SchedulerRuntime<SimDriver>` provide single-seed deterministic virtual-clock
  execution that advances across `LocalTimerWheel` epochs in zero wall-clock
  sleep time, plus `SimCluster::run_with_fuel_and_quota` for reduction-bounded
  isolate preemption and `compact_and_export_snapshot_actors` /
  `restore_snapshot_actors` for build-time `.rodata` actor heap compaction and
  zero-copy `OldSpace` restoration.
- **Same-PID polyglot Rust process homes (`polyglot`).** Polls and
  schedules `AsyncFutureHome` (including the external home behind
  `Node::with_process`), `ThreadTierPool` (`ThreadCtx`), `FiberCoroutine`, and
  `TypedGenServer` (`ServiceHome`) actors alongside `.beam` processes with `FlightRing` observability. Their
  link, monitor, and exit effects go through one `push_process_effect`, and
  `process_flag(trap_exit, _)` publishes the new flag to the pid slot at once,
  so a Rust home resuming in the same turn sees it.
- **Literal-area release (`cluster`, `interp`).** The first
  `erts_literal_area_collector:start/0` system process (the boot relay starts
  it, as `erl_init.c` does) is the VM's collector, reported by
  `erts_internal:is_system_process/1`. At the end of a turn that retired literal
  areas, before the turn's other effects, the scheduler sends it one
  `copy_literals` message per area. `release_area_switch/0` and
  `send_copy_request/3` follow `beam_bif_load.c`: only the collector may call
  them (`notsup`), the switch frees the finished area and activates the next, and
  a copy request to a process that is gone is answered `ok` at once. A BEAM
  process answers a request between its turns over its whole state
  (`with_between_turns_env`): `init` copies what unread messages name in the area
  as `handle_cla` does and answers `need_gc` if live data still names it, or
  `check_gc` above OTP's scan budget; `check_gc` and `need_gc` run
  `gc_copy_literal_area`, a traced major collection, OTP's `max_heap_size` check
  with the area's old heap counted (a refusal kills the process `killed`), then
  the copy. The process then adopts the newest literal snapshot.
- **Remote collection (`cluster`).** `erlang:garbage_collect/1,2` and
  `erts_internal:request_system_task/3` for another process send it a
  `GarbageCollect` signal; it collects minor or major between its turns, kills
  itself if that leaves it over a killing `max_heap_size`, and replies
  `{garbage_collect, ReqId, true}`.
- **Tracing, causal `seq_trace`, and process registry (`trace_ops`).** Implements
  `erlang:trace/3`, `erlang:trace_pattern/2,3`, `erlang:trace_info/2`,
  `erlang:seq_trace/2`, `erlang:seq_trace_info/1`, `erlang:seq_trace_print/1,2`
  (60-bit wrapping serials, independent timestamp flags),
  `register/2`, `unregister/1`, `whereis/1`, `registered/0`, and canonical OTP
  `F_TRACE_*` flag-atom parsing and read-back order (`trace_ops::flags`).
- **System monitor, system profile, trace sessions, and `trace_delivered`
  (`system_trace`).** Parses and renders `erts_internal:system_monitor/1,3`,
  `erlang:system_profile/0,2`, and `erts_internal:trace_session_create/3` /
  `trace_session_destroy/1` against the `TraceRegistry` in
  `dreamvm-core-actor`. `erlang:trace_delivered/1` is an all-schedulers barrier.
  Profile changes and barriers reach each scheduler through its control queue.
  `runnable_procs` events come from the scheduler's own copy of the profile
  settings, so unprofiled turns pay nothing. System monitor events are sent
  after the turn or signal drain that caused them, one relaxed load deciding
  whether a turn is watched: `long_gc` and `large_heap` from
  `gc_turn_roots_impl` (hibernation excluded), `long_schedule` from the
  scheduler's own timing of the turn with the functions it was scheduled in and
  out at, and `long_message_queue` from the process's mailbox watch. Each
  session's own limit is checked when the event is reported, an event about
  the monitor process itself is dropped, and an exiting monitor stops
  receiving them. `erts_debug:set_internal_state/2` accepts OTP's `sleep` and
  `test_long_gc_sleep` test keys, which make these events deterministic.
- **Process signals with options and suspension (`cluster`).** `link/1,2`
  (`priority` links), `exit/2,3` and `exit_signal/2,3` share one
  `send_exit_signal_bif` path. Self-sent exit signals fold at the next
  `loop_rec` in order with self-sends, and alias targets travel as
  `SignalEnvelope::AliasExit`. `erts_internal:suspend_process/2` and
  `resume_process/1` drive the core-actor suspend protocol.
  `erts_internal:process_display/2` renders stack dumps (`backtrace`) for the
  caller, or for a target scheduled on this pool.
- **`erts_debug` probes that raise (`erts_debug`).** `instructions/0` and the
  dirty-scheduler test BIFs `dirty_cpu/2`, `dirty_io/2` and `dirty/3`, which
  raise reasons a core BIF cannot (`notsup`, `undef`, `noproc`).
- **Debugger, provenance, deterministic replay, incident export, and multi-node simulation (`erl_debugger`, `dream_debug`, `provenance`, `sim_replay`, `incident_export`, `snapshot_cbor`, `sim_cluster_multi`).**
  `erl_debugger:*` and `erts_internal:notify_breakpoint_hit/3` run over
  `CodeServer::DebuggerSupport`, while `dream_debug` and `provenance` implement
  `ShadowRing` control, `CausalToken` (`dreamvm:context/1`,
  `dreamvm_debug:arm_context/1,2`, `dreamvm:context_info/1`) across spawns,
  local and alias sends, polyglot Rust homes, and simulated distribution,
  16-slot `StateLineage` capture (`dreamvm_debug:arm_lineage/2`,
  `dreamvm_debug:lineage/1`, `dreamvm:incident_info/1`) across BEAM tail loops
  and `TypedGenServer::inspect_crash_summary`, per-actor copy-on-write bytecode
  breakpoints gated on `DEBUG_BREAK` (keeping unarmed actors in Cranelift JIT),
  and `process`/`tree`/`node` freeze leases. `snapshot_cbor` builds unified
  `summary | section | full` CBOR snapshots (`dreamvm:snapshot/1`) with
  `FlightRing` coverage, window-exhaustion verdicts, causal context, state
  lineage, mailbox heads, and truncation receipts. `sim_replay` (`SimReplayEngine`)
  drives time-travel inspection (`goto_turn`, `goto_flight_seq`, `step_back`
  bounded by periodic zero-swizzle `ActorSliceCheckpoint`s, `step_cause`
  happens-before jumps across schedulers and simulated nodes, and counterfactual
  fault or schedule branching), while `incident_export` reconstructs and
  `ddmin`-minimizes `.sim.cbor` reproducers from crash-frozen CBOR dumps.
  `beam_ops` and `interp` dispatch `HDR_CLOSURE`
  `CLOSURE_FLAG_NATIVE_FUN` Captured Rust Funs inline (`0..=255` arity) and
  resume async `SuspendedContinuation` frames on the caller's `Pid`.
  `sim_cluster_multi` drives `1..=16` isolated `SimCluster` nodes on one OS
  thread over `SimNetFabric` (real ETF v131 wire transcoding, asymmetric
  partitions, causal per-pair FIFO under jitter, link resets, `dreamvm_sim`
  BIFs including `enospc`/`eio`/`eacces`/`short_write`/`clear_fs_faults`,
  hierarchical PRNG streams, and `ddmin` + preemption-coalescing `.sim.cbor`
  counterexample shrinking). The inspection BIFs ask a suspended target, which answers
  between its turns as it answers `process_info` from another process, mapping
  `call_frames`, `catch_frames`, and `saved_words` onto OTP's stack layout. An
  ordinary BIF call or `send` charges its reduction before the body and
  schedules out there when that ends the slice, as OTP's `call_light_bif` does,
  so a slice ends before a BIF body rather than after it.
- **Driver loading BIFs (`erl_ddll`).** The seven `erl_ddll` BIFs answer as
  `erl_bif_ddll.c` does for a driver list of the pinned OTP build's static
  drivers. No driver changes state, so `monitor/2` sends its `'UP'` or
  `'DOWN'` message to the caller at once and `demonitor/1` has nothing to
  remove. A load from a missing file reports `dlopen`'s message under the
  process-wide `{open_error, Code}` numbering; a shared object that exists is
  `no_ddll_available`.
- **Debug breakpoints (`erts_debug:breakpoint/2`).** A call entering a marked
  function hits its other breakpoints first and then goes to the process's
  error handler as `breakpoint(M, F, Args)`, in the caller's place, as
  `call_error_handler` does; a handler that is not loaded or lacks
  `breakpoint/3` raises `undef` for the marked function.
- **Headless I/O support module (`DREAMVM_USER_IO_BEAM`).** Ships
  `dreamvm_user_io` (`sources/dreamvm_user_io.erl`) beside its native
  `host_write/2` BIF: the no-TTY `user` and `standard_error` io servers, and
  stand-ins for a VM that does not boot OTP's `init` (an `init` request sink,
  OTP's real `erl_prim_loader` and `erts_code_purger` started under a parked
  parent). `dreamvm` and `dreamvm-host-runtime` load it.
- **Codegen probes (`lib.rs::asm_probe_*`).** Exports non-generic
  `#[inline(never)]` functions across immediate tagging, `TurnRead`, `BifCtx`,
  `FlatMap`/`HAMT`, `bs_get_u32_be`, `EtsShard`, `MailboxQueue`,
  `LocalTimerWheel`, `OriginAlloc`, and `run_turn` for `--emit=asm` checks.

## Out of scope

### Out of domain

- **Native machine-code compilation and W^X artifact execution.** Owned by
  `dreamvm-core-jit` (same layer, depending downward on `dreamvm-core-exec`
  for shared opcode semantics).
- **CLI process lifecycle, distribution socket transport, and Tokio host
  assembly.** Owned by higher host crates ([`dreamvm-cluster`](dreamvm-cluster.md),
  [`dreamvm-host-runtime`](dreamvm-host-runtime.md), [`dreamvm`](dreamvm.md),
  and [`dreamvm-cli`](dreamvm-cli.md)).

### Deferred (with engineering reason)

- **Automatic cross-scheduler work-stealing rebalancing heuristics.** Actors
  currently execute on their assigned `home_sched` (with explicit migration
  support); adaptive run-queue work-stealing thresholds depend on full-node
  LiveView and distribution benchmark calibration.

## Runtime stance

`#![forbid(unsafe_code)]`. Synchronous cooperative scheduler loop; `RealDriver`
reads monotonic clock time, while `SimDriver` is deterministic and side-effect
free.

## Verification

- `tests/beam_otp29_spine.rs`: loads and executes real OTP 29 `.beam` fixtures
  end-to-end across tail recursion, selective receive, monitors, and timers,
  comparing outputs with `erl`.
- `tests/beam_closures_maps_floats_exc.rs`: differential tests against OTP 29
  for closures, `FlatMap`/`HAMT` operations, IEEE-754 floats, and
  `try`/`catch` exceptions.
- `tests/beam_core_bifs_otp29.rs`: verifies `CORE_BIF_TABLE` and ETS BIF
  execution inside BEAM turns.
- `tests/full_origin_accounting.rs`: verifies zero leaked bytes across
  `Processes`, `Binary`, `Code`, and `Ets` in `OriginAlloc` after runtime drop.
- `tests/trace_flag_atoms_oracle.rs`: verifies `trace_ops::flags` flag-atom
  acceptance, rejection, distinct flag bits, and sorted `[all]` read-back set
  against pinned OTP.
- `dreamvm-cli` differentials with real `.beam` fixtures on 1 and 4 schedulers:
  `dream_process_exit_signal_options_diff` (exit signals, priority aliases and
  links, `link` trace order, `badopt` shapes),
  `dream_process_suspend_resume_diff` and `dream_pending_spawn_suspend_diff`
  (suspend counts, asynchronous replies, paused timers, exit cleanup), and
  `dream_trace_observability_diff` (system monitor, system profile, sessions,
  `seq_trace`, and `trace_delivered`).
- `dream_max_heap_size_policy_diff` (the `persistent_*` release rows) and
  `dream_code_reload_literal_release_diff` (a process holding a purged module's
  literals) cover literal-area release against pinned OTP;
  `crates/dreamvm-host-runtime/tests/literal_area_reclaim.rs` checks that reload cycles
  through the real collector leave the literal arena its size.
- `tests/wave_f_causal_and_lineage.rs` and `tests/rizer_23_chaos_suite.rs`
  verify `CausalToken` propagation, `StateLineage` state-mutation capture,
  `FlightRing` window-exhaustion reporting, and all 23 deterministic operational
  chaos scenarios over `MultiNodeSimCluster`.
- `tests/schedulers_online_evacuation.rs`: verifies immediate offline run-queue
  evacuation and `process_flag(scheduler, K)` parking and wake across dynamic
  `erlang:system_flag(schedulers_online, N)` transitions against pinned OTP.
