# `dreamvm-core-actor`

Layer: 7 (depends on `dreamvm-core-word`, `dreamvm-core-heap`, and `dreamvm-core-code`).

## Purpose

`dreamvm-core-actor` owns DREAM's cache-line-split `Actor` record, unified
BEAM and Rust execution homes (`ExecutionHome`), register-returned turn outcome
(`TurnOutcome`), selective-receive mailbox (`MailboxQueue`), local timer wheel
(`LocalTimerWheel`), and single-scheduler `ActorTable`. Both BEAM bytecode
actors and Rust async actors share one `Pid` representation, one `RegionOwner`
heap, and one message/monitor/link contract.

## Scope

- **Cache-line-split `Actor` layout.** `ActorHot` is a compile-time-asserted
  128-byte, 64-byte-aligned struct (`2` cache lines) holding `pid`, `status`
  (`ActorStatus`), `home_tag` (`HomeTag`), `cold_flag`, `trap_exit`, `pc`,
  `reds`, `total_reds`, `active_timer`, `reply_alias_token`, `young_top`,
  `young_limit`, `msg_head`, `save_cursor`, inline `X[0..6]`, `y_top`, and
  run-queue links. `ActorColdExec` (`<= 512` bytes) holds `x_ext`,
  `RegionOwner`, `MailboxQueue`, `monitors`, `links`, `cold_suspended`, and
  `ExecutionHome`.
- **16-byte register-returned `TurnOutcome`.** `#[repr(C)]` `TurnOutcome`
  (`TurnKind` + `u64` payload) fits `ScalarPair(u64, u64)` so turn returns
  stay in `(rax, rdx)` without `sret` spills.
- **Unified polyglot homes (`ExecutionHome`).** Supports `BeamHome` (active
  `CodeModule`, `ic_table`, `CallFrame`, `CatchFrame`, and `Y` stack
  `saved_words`) and `RustAsync(Box<dyn AsyncActorBody>)` (`AsyncTurnCtx`,
  `AsyncPoll`, and `pinned_roots_mut` GC integration).
- **Selective-receive mailbox (`MailboxQueue`).** `OriginAlloc<Processes>`
  queue with `MAILBOX_TOMBSTONE` in-place removal and 4-slot `RecvMarkerSlot`
  (`recv_mark` / `recv_set`) cursors that skip O(n) rescans.
- **Local timer wheel (`LocalTimerWheel`).** 4096-slot wheel with 32-byte
  `TimerEntry` structs, intrusive `free_head` freelists, generational
  `TimerToken` O(1) cancellation, and branchless `select_unpredictable`
  deadline tracking.
- **Safe same-scheduler messaging, links, and monitors (`ActorTable`).**
  Leverages `[Option<Actor>]::get_disjoint_mut` to borrow sender and receiver
  actors simultaneously without `unsafe`, copying message DAGs directly from
  sender heap to receiver heap with zero intermediate `RegionSlab` allocation,
  plus direct `link_direct` and `monitor_direct` (`enqueue_down_tuple`).

## Out of scope

### Out of domain

- **Bytecode instruction execution, scheduler run-loop policies, and virtual
  clock drivers.** Owned by `dreamvm-core-exec` (Layer 8).
- **JIT machine-code emission and W^X loading.** Owned by `dreamvm-core-jit`
  (Layer 8).

### Deferred (with engineering reason)

- **Multi-scheduler cross-thread signal queues (`SignalEnvelope` + `doorbell`),
  generational `PidSlotDirectory`, `PortTable` / `IoTrapHost`, and
  `feature = "beam"` capability split.** Currently `ActorTable` is
  single-scheduler and unconditionally enables `BeamHome` via
  `dreamvm-core-code`. Gating `BeamHome` behind `feature = "beam"` (for
  native-only SDK builds) and adding cross-scheduler MPSC signal queues and
  nonblocking port I/O hosts are deferred to workspace root graduation and the
  multi-scheduler runtime assembly.

## Runtime stance

`#![forbid(unsafe_code)]`. Synchronous, sans-I/O actor state transitions and
timer bookkeeping.

## Verification

- Unit tests in `src/lib.rs` assert exact `size_of` / `align_of` bounds
  (`ActorHot == 128` bytes, `align == 64`, `ActorColdExec <= 512` bytes,
  `TurnOutcome == 16` bytes, `TimerEntry == 32` bytes), `LocalTimerWheel`
  pack/cancel/advance, `MailboxQueue` `recv_mark`/`recv_set`, and
  `ActorTable` `get_disjoint_mut` send/link/monitor behavior.
