# dreamvm-timer

Status: ready
Milestone: v0.4 (A.4 / A.5 / F.4 -- timer wheel replaces the start_timer /
cancel_timer stubs); v0.5 A4 (DeliveryKind::ReceiveTimeout for `receive ...
after T` + scheduler idle park/unpark)
Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The deadline-ordered timer wheel backing `erlang:start_timer/3,4`,
`erlang:send_after/3,4`, `erlang:cancel_timer/1,2`, and
`erlang:read_timer/1,2`, plus the `receive ... after T` timeout path (v0.5 A4).
Before this crate, the timer BIFs were stubs: `start_timer` returned a fresh
`Ref` but started nothing, and `cancel_timer` returned a value without
cancelling. A gen_server using `start_timer` for a `receive ... after Timeout`
would think it had armed a timer and never get the timeout. This crate makes the
timer real.

## What it owns

Three public types -- `TimerWheel`, the `TimerEntry` it stores, and the
`DeliveryKind` enum that tags each entry -- plus a shared monotonic clock
`now_ms()`:

- `TimerWheel`: a `BinaryHeap<Reverse<HeapSlot>>` ordered on `(deadline, seq)`
  for next-to-fire ordering, paired with a `HashMap<ErlRef, TimerEntry>` for
  O(1) lookup by ref (cancel / read). Cancel and read are lazy: a removed
  timer leaves a tombstone in the heap that `expire` / `next_deadline` pop
  when it surfaces at the heap root (the heap shrinks lazily as tombstones
  reach the top), avoiding an O(n) heap rebuild.
- `TimerEntry { dest: Term, msg: Term, deadline: u64, kind: DeliveryKind }`.
  `dest` is stored as the caller supplied it (a pid `Term` or a registered-name
  atom `Term`); the wheel never resolves names. Name resolution happens at
  *fire* time in the process table (OTP-faithful -- see below).
- `DeliveryKind`: `Wrapped` (`start_timer` -> `{timeout, Ref, Msg}`), `Bare`
  (`send_after` -> raw `Msg`), plus internal no-message deadlines.
  `ReceiveTimeout` resumes `receive ... after`; `AwaitTimeout` marks a
  selective native mailbox wait as timed out; `FiberWake` republishes a parked
  fiber trap for one readiness check.
- Methods: `start(now, delay_ms, dest, msg, kind) -> ErlRef`,
  `start_abs(deadline, dest, msg, kind) -> ErlRef`
  (the `kind` selects the delivery shape -- see `DeliveryKind` above),
  `cancel(ref, now) -> Option<u64>`, `read(ref, now) -> Option<u64>`,
  `expire(now) -> Vec<(dest, msg, ref, DeliveryKind)>` (the `kind` drives the
  delivered message shape at fire time), `next_deadline() -> Option<u64>`,
  plus `len` / `is_empty` / `has_scheduled_slots` and the node-stamping
  accessors `with_node(node)` / `set_node(node)` / `node_atom()` covered under
  "Known minor divergence" below.
- Timer-ref allocation: draws from the single node-wide ref counter in
  `dreamvm-term` (`next_ref_counter` / `ref_counter_words`), shared with
  `make_ref/0` and process/monitor refs in `dreamvm-bif-erlang`. The 64-bit
  counter is split into `[lo, hi, 0]` id words (`nonode@nohost`/creation-0),
  matching `make_ref/0`'s wire shape. This crate previously ran its own
  `AtomicU32` starting at 1, so a timer ref could be byte-identical to an
  early monitor ref; the unified counter (the v0.5 cleanup this crate's own
  note anticipated, now landed) makes every minted ref globally unique.

### Time-source-agnostic by construction

The wheel never reads the clock. Every method that needs the current time takes
`now: u64` (monotonic ms). This keeps the structure pure and trivially testable:
a unit test advances `now` by hand and observes deterministic expiry -- no
`sleep`, no flakiness. The shared clock (`now_ms()`, an `Instant`-based
monotonic ms source) lives in this crate so the timer BIFs and the scheduler
read the *same* epoch; a `start_timer` armed in one slot expires at the right
moment in a later slot.

### Dependencies / layer

Deps: `dreamvm-term` (layer 4) and `erly-symbols` only. No tokio, no
`dreamvm-process`. This puts it at layer 5, *below* `dreamvm-process` (layer 6),
which owns the per-node wheel and consumes this crate. `dreamvm-bif-erlang`
(layer 6) and `dreamvm-sched` (layer 7) also depend on it.

## How it is wired

- `dreamvm-process::ProcessTable` owns one `TimerWheel` (single scheduler at
  v0.4 -> one wheel per node). The timer BIFs receive `&mut ProcessTable`, so
  they reach the wheel via `ProcessTable::timers_mut()` and
  register/cancel/read directly -- no interp/ctx change was needed.
- `ProcessTable::expire_timers(now)` drains due timers. Ordinary timer messages
  resolve their destination at fire time and use the normal mailbox delivery
  and wakeup path. Receive and await deadlines update process state instead.
  Fiber deadlines check the process-held timer ref and republish the installed
  trap; an early mailbox match clears that ref, making the old wheel entry a
  harmless tombstone.
- `dreamvm-sched::Scheduler::run_one` calls `self.table.expire_timers(now_ms())`
  at the top of every slot, before the wakeup drain.

## The firing-mechanism decision

Timers must fire on wall-clock time. Two options were on the table:

  - **(A) Scheduler-polled.** The scheduler calls `expire_timers(now)` each
    `run_one` slot and delivers/wakes. Simple and testable, but timers do not
    fire while the scheduler is idle/parked (no runnable processes).
  - **(B) Wall-clock driven.** A tokio sleep fires the timer and deposits the
    message even when the system is otherwise idle, mirroring how
    `dreamvm-port` delivers `{Port, {data, _}}` asynchronously.

**Shipped: option (A), scheduler-polled.**

The reason is a finding about the substrate, not a shortcut. Reading
`dreamvm-port` showed that it is *not* actually idle-driven: its tokio reader
task buffers `PortMessage`s into an `mpsc` channel, and the **scheduler** polls
`PortTable::drain_port_messages` and converts them to mailbox terms. There is no
park/unpark loop in the scheduler today -- `run()` / `run_entry()` return
`Drained` the moment no process is runnable, and at that point nothing polls
ports *or* timers. So option (B) is not "mirror an existing idle-wakeup path";
it would require building a brand-new scheduler park loop (a tokio runtime
keyed on `next_timer_deadline()` and the port channels) that does not exist yet.
That is a substrate-wide change well beyond this crate's scope.

Option (A) is consistent with the existing architecture (it is exactly how
ports already reach mailboxes), is fully tested, and is BEAM-faithful for the
common case: a gen_server in `receive ... after T` that shares the node with any
other activity gets its timeout on the first slot at or after the deadline.

### Idle-timer wakeup -> RESOLVED at v0.5 A4

The original ship deferred the fully-idle case: when the pool emptied the
scheduler returned `Drained` and stopped calling `expire_timers`, so a timer
aimed at an otherwise-idle system did not fire until the scheduler was driven
again. v0.5 A4 closes this for timers. `dreamvm-sched::Scheduler::run` /
`run_entry` now call `park_until_next_timer` when the run queue empties: if a
timer is pending they sleep the (single, v0.4) scheduler thread until
`ProcessTable::next_timer_deadline()` and loop, so the next slot's
`expire_timers` fires it. The decision above (option A, scheduler-polled
delivery) is unchanged -- A4 only adds a bounded park so an idle scheduler still
*reaches* the poll. A real wall-clock `thread::sleep` is acceptable at v0.4/v0.5
(single scheduler, nothing else runnable while idle); multi-scheduler idle
coordination is a v0.6 deferral.

The `dreamvm-port` idle-poll gap shares the same root and is **still open**:
the A4 park loop bounds its sleep on the timer deadline only, not on port
readiness. Folding port readiness into the bound
(`min(next_timer_deadline(), port readiness)`) remains a follow-up against the
scheduler/port subsystems.

### `receive ... after T` (the receive-timer path)

A timed receive is not a `start_timer` -- it delivers no message. v0.5 A4 wires
it through a third [`DeliveryKind`], `ReceiveTimeout`. `wait_timeout` (in
`dreamvm-interp`) classifies the timeout operand: `infinity` parks with no timer
(like `wait`); `0` runs the `after` clause immediately; a finite positive `T`
returns `InterpError::WaitingForTimeout`, on which the scheduler arms a
`ReceiveTimeout` timer at `now_ms() + T` via `ProcessTable::arm_receive_timer`
and parks the process; a negative/non-integer `T` raises `error:timeout_value`.
On expiry `expire_timers` does **not** touch the mailbox -- it flips the target
`Waiting -> Runnable` and promotes the stored resume IP into `receive_timed_out`
so the scheduler resumes execution at the `timeout` opcode (the `after` clause).
A message arriving first wakes the process at its `LoopRec` (the normal
message-wakeup path), and `RemoveMessage` calls `cancel_receive_timer` on a
successful match so the after-timer cannot double-wake. OTP: `wait.src` /
`wait.int` + `wait.execute` in `emu/msg_instrs.tab`, `erts_set_proc_timer_*` /
`erts_cancel_proc_timer`.

## OTP semantics matched

Source of truth: `erts/emulator/beam/erl_hl_timer.c` (pinned OTP per
`mise.toml`).

- **`start_timer(Time, Dest, Msg)`** (`setup_bif_timer`): `Time` is a
  non-negative integer (badarg otherwise); `Dest` is a **local** pid or a
  registered-name atom (badarg otherwise -- including a *remote* pid, which
  OTP rejects via `is_not_internal_pid` at arm time, `erl_hl_timer.c:1814`);
  returns a fresh ref immediately. After `Time` ms, delivers
  `{timeout, Ref, Msg}` to `Dest`. Dest is resolved at *fire* time via
  `erts_whereis_name_to_id` (`erl_hl_timer.c:1168`), so an atom dest that is
  unregistered when the timer is set is still accepted; DREAM mirrors this by
  storing the dest `Term` and resolving in `expire_timers`. The remote-pid
  badarg is enforced in `validate_timer_dest` (`dreamvm-bif-erlang`), shared
  by all four arm-time BIFs -- because the dest is always local, the
  local-only delivery in `expire_timers` is correct (no cross-node send path
  on the timer surface; see below).
- **`start_timer/4` with `{abs, true}`** (`parse_timeout_pos`): `Time` is an
  absolute monotonic deadline *in the same epoch `erlang:monotonic_time`
  reads*; a deadline within the valid range that is already in the past fires
  on the next sweep. `{abs, false}` / absent behaves as `/3`. A deadline
  outside `[BEGIN, END]` raises `badarg` -- OTP does **not** clamp. DREAM's
  shared monotonic epoch (`now_ms`/`now_ns`) starts at 0, so `BEGIN` is 0 and a
  *negative* absolute deadline is below `BEGIN` -> `badarg` (the differential
  sweep fixed a prior clamp-to-0 that armed a fires-immediately timer instead;
  verified live against OTP 29.0.1). The `END` upper bound is unchanged
  (`TIMER_MONOTONIC_END_MS`).
- **Shared monotonic epoch for `{abs, true}` correctness.** The wheel's
  `now_ms()` and the `now_ns()` that backs `erlang:monotonic_time` read **one**
  `Instant` epoch (`dreamvm_timer::mono_epoch`), mirroring OTP's single
  `erts_get_monotonic_time` source. Before the sweep these were two independent
  `OnceLock<Instant>`s, so a deadline a program computed from
  `monotonic_time(millisecond)` was compared against a *different* epoch in the
  expiry sweep -- skewed by the inter-epoch gap. `dreamvm-bif-erlang`'s
  `TimeEpoch` now captures only the system-time `offset_ns` relative to this
  shared monotonic clock; its monotonic anchor is `dreamvm_timer::now_ns()`.
- **`cancel_timer(Ref)`** (`return_info`, `:1975`): remaining ms if active,
  else `false` (`time_left < 0 -> am_false`).
- **`cancel_timer(Ref, Opts)`** / **`read_timer(Ref, Opts)`**
  (`access_sched_local_btm` `:2077`, `no_timer_result` `:2208`,
  `parse_bif_timer_options` `:2352`): full option decision table, audited
  (A.5 -- only `{async, true}` had been stubbed before):
  - Options are `{async, Bool}` (default `false`) and `{info, Bool}` (default
    `true`). Any other option, a non-bool value, or an improper list is badarg.
  - `!async, !info` -> `ok`.
  - `!async, info` -> remaining-ms / `false` (the synchronous default).
  - `async, !info` -> `ok` synchronously, no message.
  - `async, info` -> `ok` synchronously **and** a
    `{cancel_timer | read_timer, Ref, Result}` info message delivered to the
    caller's mailbox.
- **`read_timer`** is the non-destructive peek; `cancel_timer` removes.

### Known minor divergence

OTP defers atom-dest resolution to fire time, including re-resolving if a
registered name is re-pointed at a different pid between `start_timer` and
expiry. DREAM also resolves at fire time, so this matches.

The wheel stamps each freshly-minted ref with a configurable `node_atom`: the
`nonode@nohost` boot sentinel by default, or the live local node atom when a
distributed daemon supplies it via `with_node` at construction or `set_node`
after the node name is known. It carries the *local* node's name so
`erlang:ref_to_list/1` renders `0` for the node slot in the VM, not a remote
node. Refs that reach the wire are rewritten by
`dreamvm-distribution::local_identity::resolve` regardless of which shape they
carry, so both the sentinel and the live-node atom encode correctly outbound.

Cross-node ref round-trips work end-to-end: refs are minted with creation
`0`, the outbound encode rewrite stamps the EPMD-assigned creation, and a
peer-echoed ref is normalized back to the creation-0 key shape at
`cancel_timer` / `read_timer` lookup time
(`normalize_timer_ref_for_lookup` in `dreamvm-bif-erlang`, mirroring OTP's
`dec_is_this_node` internal-ref acceptance in `external.c` -- node name AND
creation must match the live incarnation; a stale creation never matches a
live timer). Timer *destinations* remain local by OTP contract:
`setup_bif_timer` (`erl_hl_timer.c:1814`) badargs on anything that is not an
internal pid or a name atom, so a timer can never target a remote process --
the ref is the only part of the timer surface that crosses the wire. DREAM
enforces this in `validate_timer_dest` (a remote pid -> `error:badarg` at arm
time, matching `is_not_internal_pid`). This resolves the filed cross-node
timer-delivery gap: a 2-daemon lane observed a remote-pid timer firing but
the message going nowhere (the local-only `expire_timers` send dropped it).
That was correct *delivery* for a local dest but a *missing arm-time guard*
-- the BIF accepted a remote pid C BEAM rejects. The fix rejects the remote
pid up front; there is no dist-routing path for the fired message because OTP
has none either (the fired message is delivered locally or to a locally
registered name only). A delayed message to a remote pid is composed by
arming the timer to a *local* relay pid.

Also v0.6-IN: port idle-poll gap (the A4 park loop bounds its sleep on the
timer deadline only, not on port readiness -- folding port/socket readiness
into the bound is a follow-up against the scheduler/port subsystems).

## Out of scope

Classified per `docs/stewardship/scope-and-completeness.md`.

### Out of domain

- **Name resolution.** The wheel stores `dest` as the caller's `Term` and never
  resolves a registered-name atom to a pid. Resolution belongs to the process
  table at fire time (OTP defers it likewise -- `erl_hl_timer.c:1168`
  `erts_whereis_name_to_id`).
- **Message delivery and process wakeup.** The wheel returns fired
  `(dest, msg, ref, kind)` quads; building `{timeout, Ref, Msg}`, posting to a
  mailbox, and flipping `Waiting -> Runnable` are `dreamvm-process` /
  `dreamvm-sched` concerns. The wheel is the data structure, not the I/O.
- **Clock ownership.** `now_ms()` is the shared monotonic source, but the wheel
  itself never reads it -- every method takes `now`. Time-source agnostic by
  construction.
- **Wall-clock idle firing.** The firing mechanism is scheduler-polled
  (option A); the scheduler's A4 idle-park loop bounds an idle sleep on
  `next_deadline()`. A tokio wall-clock park loop is a scheduler/port-subsystem
  concern, not this crate's. See "The firing-mechanism decision" above.

### Deferred (with engineering reason)

- **Port idle-poll fold-in.** The A4 idle-park loop bounds its sleep on the
  timer deadline only, not on port/socket readiness. Engineering reason: the
  bound spans the scheduler and port subsystems, not this crate; folding
  `min(next_deadline(), port-readiness)` is a follow-up there. v0.6-IN.

## Definition of done

### v0.4 (A.4 / A.5 / F.4 -- timer wheel replaces the stubs)

- [x] `TimerWheel` with `start` / `start_abs` / `cancel` / `read` / `expire` /
      `next_deadline`, binary-heap + tombstone model, O(1) ref lookup.
- [x] `DeliveryKind::{Wrapped, Bare}` so `start_timer` delivers
      `{timeout, Ref, Msg}` and `send_after` delivers the bare `Msg`
      (OTP `erl_hl_timer.c` `setup_bif_timer` wrap flag).
- [x] `start_timer/3,4`, `send_after/3,4`, `cancel_timer/1,2`, `read_timer/1,2`
      wired through `dreamvm-bif-erlang` with OTP-faithful return shapes and the
      `{async, Bool}` / `{info, Bool}` option decision table (A.5).
- [x] Timer-ref allocation unified onto the node-wide `dreamvm-term` ref counter
      so a timer ref can no longer collide with a `make_ref/0` / monitor ref.
- [x] Shared monotonic `now_ms()` clock so BIFs and the scheduler read one epoch.

### v0.5 (A4 -- `receive ... after T` + idle park/unpark)

- [x] `DeliveryKind::ReceiveTimeout` (delivers no message; resumes the process
      past its receive block) wired through `wait_timeout` /
      `arm_receive_timer` / `cancel_receive_timer`.
- [x] Scheduler `park_until_next_timer` bounds an idle sleep on
      `next_deadline()` so an otherwise-idle node still reaches `expire`.
- [x] Configurable `node_atom` (`with_node` / `set_node` / `node_atom`) so a
      distributed daemon stamps the live local node onto minted refs.
- [x] All workspace gates green (fmt + clippy -D warnings + build +
      test --workspace + check-layers).
- [x] Scope doc reflects the shipped surface (`send_after`, `TimerEntry`,
      `DeliveryKind`, `now_ms`, node stamping).

## Performance budget

- **Workload:** arm / cancel / read / expire on the per-node wheel under the
  process counts the v0.4/v0.5 substrate exercises (gen_server `after`
  timeouts, `start_timer` / `send_after`).
- **Budget:** `start` / `start_abs` are O(log n) heap push + O(1) map insert;
  `cancel` / `read` are O(1) map ops (cancel leaves a lazy tombstone, no heap
  rebuild); `expire` / `next_deadline` are amortised O(log n) per fired-or-
  tombstoned entry, popping leading tombstones lazily. No O(n) rebuild on the
  cancel/read path.
- **Benchmarks:** none shipped. OTP's hierarchical timing wheel
  (`erts_twheel_*`) is the eventual comparison target; a criterion harness
  lands if the single-node heap is shown to be a hot path at realistic timer
  counts. Pre-1.0 the heap is invisible against the workloads measured.

## Runtime stance

Sans-io. No tokio, no async; the wheel is a pure data structure and `now_ms()`
is a synchronous monotonic read. Deps are `dreamvm-term` (layer 4) and
`erly-symbols` only (layer 5). Firing/delivery/idle-park belong to the
scheduler and process table that consume this crate.

## Test strategy

- Wheel unit tests (`src/lib.rs`): start/expire delivery, deadline-order
  draining, non-destructive read, cancel returns remaining + removes,
  cancel-after-fire returns `None`, tombstone skipping, `next_deadline`
  tombstone skipping, zero-delay, absolute deadline, and (A4) the
  `ReceiveTimeout` kind round-tripping through `expire`.
- BIF tests (`dreamvm-bif-erlang`): start registers a live timer, negative
  time badarg, read-then-cancel round-trip, async+info delivers the info
  message, async+`{info,false}` suppresses it, unknown option badarg.
- BIF contract battery (`dreamvm-bif-erlang` `process_bifs.rs`, the timer
  differential-sweep tests): drives the real BIFs through `ProcessBifTable` +
  the real wheel + `ProcessTable::expire_timers` (explicit `now`, so expiry is
  deterministic) and asserts the OTP-29.0.1-verified *contracts*, never an
  exact elapsed time -- `start_timer` delivers `{timeout, Ref, Msg}` carrying
  the returned ref vs `send_after`'s bare `Msg`; cancel/read return
  remaining-ms-then-`false`; read is non-destructive; an unknown ref is
  `false`; `{async, true}` + `{info, true}` returns `ok` and delivers the
  `{cancel_timer, Ref, Result}` info message; `{info, false}` suppresses it;
  bad options badarg; `{abs, true}` future/zero deadlines fire, a *negative*
  abs deadline is badarg (the clamp-to-0 fix); fire-time registered-name
  resolution.
- Process-table tests (`dreamvm-process`, A4): `arm_receive_timer` expiry wakes
  the parked process + records the after-clause resume IP without delivering a
  message; `cancel_receive_timer` prevents a later sweep from waking it;
  `next_timer_deadline` reports an armed receive timer.
- Interp tests (`dreamvm-interp`, A4): `wait_timeout` classifies `infinity` ->
  park, `N>0` -> arm receive timer, `0` -> run after-clause now, negative ->
  `error:timeout_value`.
- Integration test (`dreamvm-sched`): a real `start_timer` fires through
  `run_one` with concurrent activity, delivering `{timeout, Ref, Msg}` and
  waking the parked target.
- End-to-end fixtures (`dreamvm`, A4): `wait_timeout_test:block/0` returns
  `timed_out` via the idle-park loop firing the receive-after timer;
  `wait_timeout_test:poll/0` still matches a present message; the un-ignored
  `c4_supervisor_max_restarts_exceeded` exercises the supervisor
  intensity-exceeded shutdown cascade with a `receive ... after 5000` safety
  net.
