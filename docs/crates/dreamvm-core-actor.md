# `dreamvm-core-actor`

Layer: 13 (`crates/xtask/src/check_layers.rs`; depends on `dreamvm-core-word`, `dreamvm-core-heap`, optional `dreamvm-core-code` behind `feature = "beam"`, and `erly-{symbols,etf}`).

## Purpose

`dreamvm-core-actor` owns DREAM's cache-line-split `Actor` record, unified
BEAM and polyglot Rust execution homes (`ExecutionHome`), register-returned
turn outcome (`TurnOutcome`), selective-receive mailbox (`MailboxQueue`),
generational `PidSlotDirectory` and cross-scheduler MPSC `SignalEnvelope` +
`SchedulerDoorbell` kernel (`kernel`), local timer wheel (`LocalTimerWheel`),
generational `PortTable` and nonblocking `IoTrapHost` (`io_port_driver`),
lock-free `FlightRing` observability (`observability`), durable virtual actor
substrate (`grain`: fenced `GrainStorageAdapter`, `InMemoryGrainStore`,
`FsWalGrainStore`, `EffectCompletion` deterministic journal replay,
`ReentrancyGate`, `ReminderScheduler`, `GrainDirectory`, `ArbiterShard`, and
`ForwardingBuffer`), and the pure sans-I/O OTP protocol state machines
(`substrate`, `genserver`, and `supervisor`). Both BEAM bytecode
actors and Rust processes share one `Pid` representation, one `RegionOwner`
heap, and one causal message/monitor/link/alias contract.

## Scope

- **Cache-line-split `Actor` layout.** `ActorHot` is a compile-time-asserted
  128-byte, 64-byte-aligned struct (`2` cache lines) holding `pid`, `status`
  (`ActorStatus`), `home_tag` (`HomeTag`), `cold_flag`, `trap_exit`, `pc`,
  `reds`, `total_reds`, `active_timer`, `reply_alias_token`, `young_top`,
  `young_limit`, `msg_head`, `save_cursor`, inline `X[0..6]`, `y_top`, and
  run-queue links. `ActorColdExec` (`<= 512` bytes) holds `x_ext`,
  `RegionOwner` (including inline `group_leader` and lazy `process_dict` so
  ordinary OTP and `proc_lib` spawns leave `cold_suspended` unallocated),
  `MailboxQueue`, `monitors`, `links`, `cold_suspended`, and `ExecutionHome`.
  `cold_suspended.parked_bif` holds a BIF call that yielded its turn
  (`ParkedBif`); `Actor` collections trace and update its words.
- **Per-scheduler X register file (`XRegFile`).** As in C BEAM, a running
  process uses its scheduler's `1024`-register file (OTP `MAX_REG`) and keeps
  only its live window between turns: `X0..X5` inline in `ActorHot::x`, the
  rest in a right-sized `x_ext` that stays empty while the window fits inline.
  `XRegFile::load` / `save` move the window in and out; between turns every
  register from `X6` up is `nil`, so a turn widens its window without clearing.
- **16-byte register-returned `TurnOutcome` and controllable slice preemption (`SlicePreemptionPolicy`, `SliceBudgetHandle`).**
  `#[repr(C)]` `TurnOutcome` (`TurnKind` + `u64` payload) fits
  `ScalarPair(u64, u64)` so turn returns stay in `(rax, rdx)` without `sret`
  spills. `SlicePreemptionPolicy` selects either `Preemptive(NonZeroU32)`
  (default `4,000` reductions per turn) or fixed per-VM `Cooperative` mode
  (`u32::MAX` turn budget with compile-time JIT reduction-check elision while
  preserving explicit yields on `receive`, `erlang:yield/0`, traps, and exit).
  `SliceBudgetHandle` wraps an `Arc<AtomicU32>` (`0` for immutable
  `Cooperative`, `1..=u32::MAX` for `Preemptive`) so schedulers load the active
  turn budget with a single `Relaxed` load and Preemptive VMs can adjust their
  reduction budget at runtime via `set_reductions` without recompiling code.
- **Unified BEAM and polyglot Rust process homes (`ExecutionHome`, `homes`).**
  Supports `BeamHome` (active `CodeModule`, lazy `ic_table` resized on demand,
  `CallFrame`, `CatchFrame`, and `Y` stack `saved_words`, all starting at zero
  capacity for parked-process density) alongside the native Rust process homes
  (`AsyncFutureHome` / `AsyncTurnCtx`, `ThreadCtx` / `ThreadTierPool`,
  `FiberCoroutine`, and `TypedGenServer` / `ServiceHome`).
  `AsyncFutureHome::external` backs `Node::with_process`: a caller's executor
  polls the body through its `AsyncHandle`, and dropping the home closes it.
- **Generational `PidSlotDirectory` and causal MPSC signal kernel (`kernel`).**
  Resolves `(home_sched, slot_idx, generation)` in `O(1)`. Each slot records
  the route of its process (the scheduler running it and its index there),
  which `process_flag(scheduler, N)` changes when it moves the process; a
  sender queues its signal before reading the route, and an adopting
  scheduler sets the route before draining, so no signal is stranded by a
  move. The directory also reserves guest indices for moved processes and
  holds each scheduler's immigrant inbox. It enforces atomic
  unconditional `exit(Pid, kill)` (`SLOT_KILLED`), transports `<= 4`-word
  terms (including nested relative `SPACE_DETACHED` pointers) inline in
  `DetachedTerm`, copies larger DAGs into `ProcessSlab` iteratively without
  staged per-node `Vec`s and materializes slabs via linear `copy_from_slice`
  plus in-place structured rebasing (zero `HashMap`s), parks idle schedulers
  via `SeqCst` `SchedulerDoorbell` (suppressing spurious Shard-0 wakeups when
  `set_per_shard_threads(true)` is active), supports locality-aware spawn
  reservation (`try_reserve_pid_local_or_round_robin`), tracks per-slot
  `pending_signal_len` and cached `cur_mod_pc` for lazy `current_function`
  resolution, and folds `Message`,
  `AliasReply`, `Link`, `Unlink`, `Monitor`, `Demonitor`, `Down`, and `Exit`
  signals in FIFO causal order (converting exits into `{'EXIT', From, Reason}`
  tuples when `trap_exit` is enabled). A non-linked `normal` exit never
  terminates its receiver. `AliasExit` acts only on an active alias, and
  priority aliases and `link/2` priority links deliver trapped exits as
  priority messages. A `Down`, from a process or a port, reaches the mailbox
  only while the observer still holds that monitor, so none arrives after
  `demonitor` returns. Each held monitor is an `OriginMonitor` that keeps the
  registered name it was created with, for `{Name, Node}` in its `DOWN` and in
  `process_info(_, monitors)`.
- **Literal sharing in messages (`DetachedTerm::from_owner_sharing_literals`).**
  A message and a spawn's arguments keep their `SPACE_LITERAL` pointers instead
  of copying what they name, as OTP's send and spawn copy does, so a received
  module literal or persistent term is the sender's object and costs the
  receiver no heap. The slab's `SlabCustody` box holds the sender's literal
  snapshot beside its cold-handle carriers, and materializing the slab makes
  the receiver adopt that snapshot if it is newer. While a literal area is being
  released, or for a slab whose snapshot predates the last reclaim,
  materializing copies each shared literal that lies in the area, in a freed
  range, or in a block born after the snapshot out of the slab's own snapshot
  (`LiteralRescue`, which consults the pool per pointer), so a receiver never takes
  a pointer into an area its sender shared just before copying its own references
  out. A literal copied this way after its area was freed has lost its cold-handle
  carriers with the area, so a resource it names may already be gone; that needs a
  sender sharing it in the short window of the release. `DetachedTerm::from_owner`
  still copies literals, for exit reasons and the other signals OTP copies with
  `copy_struct`. Both stay within the 64-byte `DetachedTerm`.
- **System-task signals (`CopyLiterals`, `GarbageCollect`).** The literal-area
  collector's copy request (`CopyLiteralsPhase` `Init`, `CheckGc`, `NeedGc`, with
  the prebuilt `CopyLiteralsReplies`) and another process's `garbage_collect`
  request travel as signals, so the target handles them in order after the
  requester's earlier signals. The copy request carries the area and the old heap
  OTP reserves for it (`CopyLiteralsRequest`). A BEAM target answers between its
  turns in `dreamvm-core-exec`; another home copies what it reaches in the area at
  once (`Actor::copy_literal_area_all`, over every root the actor holds) and
  answers `ok`, or `true` for a collection; an exited one answers `ok` or `false`,
  as OTP answers for a process that is gone.
- **Cross-process `process_info` (`ProcessInfoRequest`, `ProcessInfoReply`).**
  A request for another BEAM process is a signal the target answers from its
  own state between turns, ordered after every signal the requester sent it
  earlier, as OTP's `erts_proc_sig_send_process_info_request` does. A target
  that has exited answers `undefined`.
- **Process suspension (`SignalEnvelope::Suspend`, `ActorStatus::Suspended`).**
  Mirrors OTP's suspend monitors. The first hold parks the actor and keeps its
  prior status, pauses its `receive ... after` timer and pid-addressed BIF
  timers (re-created with fresh references on resume), and publishes
  `PROC_FLAG_SUSPENDED`. The last release restores the status. Messages that
  arrive meanwhile make the process runnable on resume. Either side's exit
  releases the hold. `Sync` requests answer `{Tag, Result}` once the target has
  handled every earlier signal.
- **Trace registry (`trace_registry`).** The per-VM owner of the legacy and
  session system monitors, the system profile, and trace sessions. It also
  holds the per-shard control items, trace-delivered barriers and profile
  changes, that ride the scheduler's existing spawn flag. `MonitorFlags`
  mirrors what emit sites test (which monitors have a receiver, and the lowest
  `long_gc`, `long_schedule` and `large_heap` limits) in relaxed atomics that
  stay zero while nothing is monitored.
- **System monitor event sources (`system_monitor`).** A scheduler arms a
  monitored turn's collections with the published limits through a
  thread-local, and takes the `long_gc` and `large_heap` events they recorded
  afterwards. A `MailboxQueue` keeps a `MsgqWatch` in its side table while some
  session monitors `long_message_queue`: every push and removal checks the
  queue length against each session's `On` and `Off` limits with OTP's
  hysteresis and records the crossing for the scheduler to report. A queue
  without a watch pays one branch.
- **Rust home process effects (`homes::ProcessEffect`).** Async, thread, and
  scoped homes queue `Link`, `Unlink`, `Monitor`, `Demonitor`, and `Exit` as
  one `ProcessEffect` in the same channel as their sends, so signals from one
  process keep OTP's order. `ProcessEffect::record` updates the sender's own
  link and outbound-monitor sets; each driver then sends the signal.
- **Process limit (`ProcessLimit`).** The directory owns the `+P` table size
  with OTP's validation, power-of-two rounding, and `process_limit` /
  `process_count` reporting. `try_reserve_pid_round_robin` is the only
  admission point for BEAM-visible spawns: one relaxed load and compare beside
  the existing live-count increment, undone when the table is full. The
  unchecked `reserve_pid_round_robin` / `reserve_pid_on` serve VM-owned
  processes (boot roots, `-on_load` owners) and test fixtures; BEAM and native
  Rust spawns use the checked path.
- **Selective-receive mailbox and timer wheel (`MailboxQueue`, `LocalTimerWheel`).**
  `OriginAlloc<Processes>` mailbox queue with `MAILBOX_TOMBSTONE` removal and
  4-slot `RecvMarkerSlot` (`recv_mark` / `recv_set`) cursors, paired with a
  4096-slot `LocalTimerWheel` (`32`-byte `TimerEntry`, generational
  `TimerToken` O(1) cancellation, 64-word `non_empty_mask` bitset for
  `O(active_buckets)` earliest-deadline scanning, and branchless `select_unpredictable`
  deadline tracking). `timeout::pos` and `timeout::left` are OTP's
  `get_timeout_pos` and `get_time_left`: a relative timeout's deadline is the
  first millisecond after its full time has passed since it was armed, read
  from the precise clock, so `receive after`, BIF timers and Rust homes' sleeps
  never fire early, and `read_timer`/`cancel_timer` report time left as OTP
  does. A wheel on a real clock reads it through its `origin`; a virtual
  clock keeps whole-millisecond deadlines. Cross-scheduler BIF timers
  (`start_timer`, `send_after`, `cancel_timer`, `read_timer`) are striped
  across 16 per-shard min-heaps with tombstone compaction on cancel churn, a
  lock-free `OnceLock<Instant>` monotonic origin, and an atomic earliest-deadline
  fast check so idle scheduler turns skip timer locks and clock syscalls.
- **Generational `PortTable` and nonblocking `IoTrapHost` (`io_port_driver`).**
  Manages Erlang ports (`open_port`, `port_command`, `port_control`,
  `port_connect`, `port_close`, bidirectional links, and `erlang:monitor(port,
  Port | Name)` whose `'DOWN'` carries the port or `{Name, Node}`) plus readiness
  token registration and owner-targeted wakeups for nonblocking socket and file
  I/O traps. A slot's first port has generation 0 and each reuse bumps it, so
  a port's number (`generation << 32 | slot`) is the slot number until reuse.
  Each port carries its tracer per trace session (`port_trace`):
  the `ports`, `send`, and `'receive'` events of `erlang:trace(Port, ...)`,
  built only for a traced port. During a process's call into the port host,
  those events go to the caller's `PortTraceSink` as the port reports them, so
  the caller orders them against its own turn's signals.
- **Same-scheduler fast paths, paged actor slots, flight recording, and debug state (`PagedActorSlots`, `ActorTable`, `observability`).**
  `PagedActorSlots` stores actors in fixed `256`-slot pages (`O(1)` shift-and-mask
  lookup without monolithic power-of-two reallocation spikes) and supports
  `get_disjoint_mut` for zero-slab same-scheduler sends. Each scheduler owns a
  `2 MiB` power-of-two `FlightRing` (`65,536` `32`-byte `FlightEvent`s written
  with zero atomic RMW instructions, including `FlightKind::SliceOverrun` for
  turns exceeding the `2 ms` cooperative slice threshold) alongside `IncidentRegistry`
  (`IncidentId(u64)`, explicit `RecentSendersStatus` window-exhaustion reporting,
  crash-frozen `CausalToken` hops, `StateLineage` entries, and unread mailbox
  heads), 4-bucket `ActorWaitProfile` accounting, bounded
  `ShadowRing` (`16` head + `48` tail frames with self- and mutual-loop
  collapse in `ColdSuspendedState`, `0 B` when disarmed), `CausalToken`
  (`SEQ_CAUSAL`, `Option<Box<CausalToken>>` in `ColdSuspendedState` with
  `CausalContextRegistry` MFA ingress rules and a 27-bit external `seq_trace`
  wire downgrade helper, `0 B` when disarmed), 16-slot `StateLineageRing`
  (`STATE_LINEAGE`, `Option<Box<StateLineageRing>>` recording mutating turns,
  `0 B` when disarmed), zero-swizzle `[RawWord]` `ActorSliceCheckpoint`
  capture and restore for `O(checkpoint_interval)` reverse stepping, `RecentlyCrashedSet`
  post-crash auto-arming, polyglot `BoundaryMarker`s, `AsyncFunBeamFrame`
  same-pid native closure continuations, and `FreezeLease` scoped auto-thaw
  leases. `PidSlotDirectory` also exposes optional per-isolate process-count
  and mailbox-depth quota admission hooks so sandboxed isolates enforce
  `max_processes` and `max_mailbox_messages` without affecting default VMs.

- **Sans-I/O OTP protocol state machines (`substrate`, `genserver_core`, `supervisor_host_core`).**
  Owns the representation-neutral `NodeSubstrate` contract, `GenServerCore`
  call/cast/timeout/hibernate/sys state transitions, and `SupervisorCore`
  restart intensity, child ordering (`one_for_one`, `one_for_all`,
  `rest_for_one`), `auto_shutdown`, and dynamic child accounting, verified by
  the integrated `substrate_conformance` test suite.
- **Cargo `feature = "beam"` capability split.** Gating `dep:dreamvm-core-code`
  and `BeamHome` behind `feature = "beam"` lets pure-Rust `actors` and
  `actors + cluster` profiles compile `dreamvm-core-actor` with zero `.beam`
  bytecode loader or interpreter dependencies.

## Out of scope

### Out of domain

- **Bytecode instruction execution, multi-scheduler worker thread pools, and
  virtual clock simulation loops.** Owned by `dreamvm-core-exec`.
- **JIT machine-code emission and W^X loading.** Owned by `dreamvm-core-jit`.

## Runtime stance

`#![forbid(unsafe_code)]`. Synchronous, sans-I/O actor state transitions and
timer bookkeeping.

## Verification

- Unit tests in `src/lib.rs` assert exact `size_of` / `align_of` bounds
  (`ActorHot == 128` bytes, `align == 64`, `ActorColdExec <= 512` bytes,
  `TurnOutcome == 16` bytes, `TimerEntry == 32` bytes), `LocalTimerWheel`
  pack/cancel/advance, `MailboxQueue` `recv_mark`/`recv_set`, and
  `ActorTable` `get_disjoint_mut` send/link/monitor behavior.
