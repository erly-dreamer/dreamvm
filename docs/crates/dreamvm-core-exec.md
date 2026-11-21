# `dreamvm-core-exec`

Layer: 7 (same-layer peer depending on `dreamvm-core-word`, `dreamvm-core-heap`, `dreamvm-core-bif`, `dreamvm-core-code`, and `dreamvm-core-actor`).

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
  A BIF that returns a `CoreYieldingBif` continuation (OTP's `BIF_TRAP`) runs
  its slices against the turn's remaining reductions. When they run out, the
  call parks on the process as `ParkedBif` with its arguments and the
  continuation's words, and the next turn resumes it in the interpreter before
  any other instruction, so other processes run in between. Every collection
  while the call is in flight roots and writes back those words. The JIT parks
  a call through the same path and leaves the resumed turn to the interpreter.
  Guard BIF sites cannot give up the turn and finish the work inline. While
  the call is parked the process is in `ParkedBif::trap_mfa`: the export OTP's
  BIF traps to (`CoreYieldingBif::trap_mfa`, such as `maps:merge_trap/1` or
  `erts_internal:binary_to_term_trap/1`), or the BIF itself for one that traps
  to its own export (`maps:from_list/1`). A `running` trace reports it in the
  `out` and `in` events, and `process_info(_, current_function)` returns it.
- **BIFs that trap to Erlang code (`beam_ops::trap_to_export`).** A
  `CoreBifFailure::Trap` continues the call as a call to the named export with
  the BIF's trap arguments, tail or not as the BIF call was, so call trace and
  the export's own reductions see it as OTP does. The JIT fast path leaves such
  a BIF to the general call path. Every BIF call site charges its reductions
  through `charge_bif_call`: what a call bills past the end of the slice is
  kept as overdraft on the process, as `BUMP_REDS` drives OTP's `fcalls`
  negative.
  `binary_to_term/1,2` (`yielding_b2t`) decodes a binary whose work could
  exceed 64 reductions into a detached slab in such slices and copies the
  term onto the heap at the end, so a collection while it is parked has
  nothing of it to trace. It bills OTP's units (`external.c`), inflating a
  compressed binary first and paying for that over its first slices.
  `term_to_binary/1,2` and `term_to_iovec/1,2` encode at once and bill OTP's
  `erts_term_to_binary_int` units (`core_wire::term_to_binary_units`) at 32 a
  reduction, two reductions for a binary of at most 64 bytes; past 64
  reductions the call pays them in slices parked in
  `erts_internal:term_to_binary_trap/1`. A call that trapped and leaves a
  collection due (the result overran the binary virtual heap) ends one more
  slice in `erlang:bif_return_trap/2` before returning, with the rest of that
  slice unbilled (`CoreYieldStep::GiveUp`, OTP's `ERTS_BIF_YIELD_RETURN`).
  Compression is not billed. `binary:copy` gives up its first slice the same
  way (`ERTS_BIF_YIELD3` in `do_binary_copy`), and its trap then bills the
  rest of the copy, at most a slice.
- **BIF call reductions.** A direct call to a light BIF charges its entry; a
  tail call to one also charges the calling function's `return`, as OTP's
  loader expands it (`call_light_bif | deallocate | return`). A BIF reached
  through `apply`, a fun or an export pays neither, and a heavy BIF pays no
  entry (`finish_bif_call_return`, `dispatch_mfa_dynamic_with_kernel`).
- **Raw stacktraces (`beam_ops::build_raw_trace_tuple`, `build_stacktrace`).**
  A raise keeps `{CATCH_VAL, Class, Frames}`, where `Frames` is a tuple of
  the size of OTP's raw `StackTrace` (`save_stacktrace`, beam_common.c) that
  holds each frame's module version and instruction. Both tuples are allocated
  as OTP's `HAlloc` places them, in a heap fragment when the heap is full,
  after a collection when earlier fragments outgrew the free heap. The
  `[{M, F, A, Location}]` list is built only when a catch, `catch`, an uncaught
  exit or `erlang:raise/3` asks for it (`build_stacktrace`). A frame whose code
  version was purged since is left out; frames in code the code server does not
  hold are built at once. A BIF error, `error/2,3` and a failed binary
  construction rewrite their top frame and build theirs at once.
- **Collection reductions (`interp::gc_turn_roots`, `bill_collections`).**
  A collection costs its process OTP's `gc_cost` (`erl_gc.c`): a tenth of the
  live words it left, the mature words a minor collection moved included, plus
  a hundredth of the words a resize of the block moved; hibernation's is
  `gc_cost(final, final)` of the compacted block. The cost waits in
  `ActorColdExec::gc_reductions` until the running slice takes it, at most what
  is left: the interpreter at its next instruction, JIT code when a helper
  returns, the scheduler at the end of the turn. A collection that takes the
  rest leaves one reduction, billed as overdraft, for the call at which the
  process then yields, as OTP's `fcalls` reaches zero and its next call takes
  it below. The scheduler bills requested collections (`scheduler_gc_proc`) to
  the next slice after the signals handled before it, and literal copies
  (`erts_copy_literals_gc`) past its end when they exceed it. A call that gave
  up its turn to return through `erlang:bif_return_trap/2` is collected as the
  process is next scheduled in (`ERTS_IS_GC_DESIRED` in `erts_schedule`), and
  the process gives up that slice without running when the collection took
  all of it.
- **Multi-scheduler cluster, `SimDriver`, and `RealDriver` (`cluster`, `runtime`).**
  `MultiSchedulerPool` drives `N` OS scheduler threads over `PidSlotDirectory`,
  `SignalEnvelope`, `DetachedTerm`, and `SchedulerDoorbell`, preserving causal
  per-sender signal ordering (`Send`, `AliasSend`, `Link`, `Unlink`, `Monitor`,
  `Demonitor`, `Exit`) and `max_heap_size` enforcement. A garbage-collection
  request from another process runs on the target between its turns through the
  same collector as its own collections.
- **Collection policy (`interp::gc_turn_roots`).** Ports `erl_gc.c`'s
  `garbage_collect`: minor or full by `GEN_GCS`, a minor that falls back to a
  full sweep when the old heap cannot take the mature data or the old binary
  virtual heap is full, OTP's young and old block sizes, binary virtual heap
  resizing, and the `max_heap_size` check inside the collection (a kill
  refuses the collection; `gc_max_heap_size` traces the would-be block sizes).
  Heap checks count the stack, which OTP keeps in the heap block, and a received
  message whose fragments outgrow the free block collects. `SimCluster` and
  `SchedulerRuntime<SimDriver>` provide single-seed deterministic virtual-clock
  execution that advances across `LocalTimerWheel` epochs in zero wall-clock
  sleep time.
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
- **Debugger BIFs (`erl_debugger`).** `erl_debugger:*` and
  `erts_internal:notify_breakpoint_hit/3` over the code server's
  `DebuggerSupport`. The inspection BIFs ask a suspended target, which answers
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
  assembly.** Owned by higher host crates (`dreamvm-host-runtime`,
  `dreamvm-distribution`, `dreamvm-node`, `dreamvm-cli`).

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
  acceptance, rejection, bit layout, and `[all]` read-back order against
  pinned OTP.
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
  `crates/dreamvm/tests/literal_area_reclaim.rs` checks that reload cycles
  through the real collector leave the literal arena its size.
