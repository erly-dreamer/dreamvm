# dreamvm-timer

Status: ready
Milestone: v0.4 (A.4 / A.5 / F.4 -- timer wheel replaces the start_timer /
cancel_timer stubs)
Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The deadline-ordered timer wheel backing `erlang:start_timer/3,4`,
`erlang:cancel_timer/1,2`, and `erlang:read_timer/1,2`. Before this crate, the
timer BIFs were stubs: `start_timer` returned a fresh `Ref` but started
nothing, and `cancel_timer` returned a value without cancelling. A gen_server
using `start_timer` for a `receive ... after Timeout` would think it had armed a
timer and never get the timeout. This crate makes the timer real.

## What it owns

A single public type, `TimerWheel`, plus a shared monotonic clock `now_ms()`:

- `TimerWheel`: a `BinaryHeap<Reverse<HeapSlot>>` ordered on `(deadline, seq)`
  for next-to-fire ordering, paired with a `HashMap<ErlRef, TimerEntry>` for
  O(1) lookup by ref (cancel / read). Cancel and read are lazy: a removed
  timer leaves a tombstone in the heap that `expire` / `next_deadline` skip,
  avoiding an O(n) heap rebuild.
- `TimerEntry { dest: Term, msg: Term, deadline: u64 }`. `dest` is stored as
  the caller supplied it (a pid `Term` or a registered-name atom `Term`); the
  wheel never resolves names. Name resolution happens at *fire* time in the
  process table (OTP-faithful -- see below).
- Methods: `start(now, delay_ms, dest, msg) -> ErlRef`,
  `start_abs(deadline, dest, msg) -> ErlRef`, `cancel(ref, now) -> Option<u64>`,
  `read(ref, now) -> Option<u64>`, `expire(now) -> Vec<(dest, msg, ref)>`,
  `next_deadline() -> Option<u64>`.
- Timer-ref allocation: a global atomic counter mints
  `nonode@nohost`/creation-0 refs (`[counter, 0, 0]`), the same shape as the
  process/monitor refs in `dreamvm-bif-erlang`. A unified node-wide ref
  counter is a v0.5 cleanup.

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
- `ProcessTable::expire_timers(now)` drains due timers, resolves each `dest`
  (pid `Term` -> that pid; atom `Term` -> `whereis_name`), delivers
  `{timeout, Ref, Msg}` to the resolved target's mailbox, flips the target
  `Waiting -> Runnable`, and pushes it into `pending_wakeups`.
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

### Documented limitation -> follow-up

When the pool is fully idle, the scheduler returns `Drained` and stops calling
`expire_timers`, so a timer aimed at an otherwise-idle system does not fire
until the scheduler is driven again. This is a **substrate-wide gap shared with
`dreamvm-port`** (an idle port also stops being polled). The fix is a scheduler
park/unpark loop: park on a tokio timer set to `min(next_timer_deadline(), port
readiness)` and wake to run a slot. `TimerWheel::next_deadline()` and
`ProcessTable::next_timer_deadline()` already expose the bound that loop needs.
Routed as a follow-up against the scheduler, not this crate.

## OTP semantics matched

Source of truth: `erts/emulator/beam/erl_hl_timer.c` (pinned OTP per
`mise.toml`).

- **`start_timer(Time, Dest, Msg)`** (`setup_bif_timer`): `Time` is a
  non-negative integer (badarg otherwise); `Dest` is a pid or registered-name
  atom (badarg otherwise); returns a fresh ref immediately. After `Time` ms,
  delivers `{timeout, Ref, Msg}` to `Dest`. Dest is resolved at *fire* time
  via `erts_whereis_name_to_id` (`erl_hl_timer.c:1168`), so an atom dest that
  is unregistered when the timer is set is still accepted; DREAM mirrors this
  by storing the dest `Term` and resolving in `expire_timers`.
- **`start_timer/4` with `{abs, true}`** (`parse_timeout_pos`): `Time` is an
  absolute monotonic deadline; a past deadline fires on the next sweep.
  `{abs, false}` / absent behaves as `/3`.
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
expiry. DREAM also resolves at fire time, so this matches. The one place DREAM
is simpler than OTP: refs are single-node (`nonode@nohost`), so cross-node
timer refs are out of scope until distribution-aware timers (v0.5+).

## Tests

- Wheel unit tests (`src/lib.rs`): start/expire delivery, deadline-order
  draining, non-destructive read, cancel returns remaining + removes,
  cancel-after-fire returns `None`, tombstone skipping, `next_deadline`
  tombstone skipping, zero-delay, absolute deadline.
- BIF tests (`dreamvm-bif-erlang`): start registers a live timer, negative
  time badarg, read-then-cancel round-trip, async+info delivers the info
  message, async+`{info,false}` suppresses it, unknown option badarg.
- Integration test (`dreamvm-sched`): a real timer fires through `run_one`
  with concurrent activity, delivering `{timeout, Ref, Msg}` and waking the
  parked target.
