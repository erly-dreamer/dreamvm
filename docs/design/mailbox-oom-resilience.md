# Mailbox OOM resilience: faithful max_heap_size accounting + an additive hard cap

Status: LANDED (M1-M4). See "Implementation notes" below for two design
deviations made during implementation (both documented + tested).
Milestone: v0.6 (resilience / production-grade drop-in BEAM replacement)
OTP reference: 29.0.1 (per `mise.toml`)
Authority for all OTP-behaviour claims: `~/github/erlang/otp/erts/emulator/beam/`
(cite file + function/line inline; no fabrication).

## TL;DR (the decision)

1. **Match OTP first.** The OTP-sanctioned bound on a mailbox is
   `max_heap_size`, and only when `message_queue_data = on_heap` (the
   default). DREAM must account for the on-heap message queue against
   `max_heap_size` *faithfully* (by message word-size, not the current
   1-word-per-message placeholder) and kill with the OTP reason atom
   `killed`. This is BEAM-compat, not an extension.

2. **`off_heap` messages are NOT bounded by OTP, and DREAM matches
   that** -- an `off_heap` mailbox can grow until the node OOMs, exactly
   as in C BEAM. We do not invent a cap and call it compat.

3. **Add one additive resilience bound on top:** a configurable hard
   mailbox cap (`max_message_queue_len`), **defaulting to OFF
   (unbounded)**. When configured and breached, the *receiving* process
   is terminated with a typed exit reason; messages are **never silently
   dropped or reordered**. This is purely additive: with the default
   (off), a conforming program sees byte-for-byte C BEAM behaviour.

4. **Reuse the landed signal.** The breach is preceded by the already-
   landed `system_monitor` `long_message_queue` edge signal (O3), giving
   an operator a warning before the kill. The cap is the floor under that
   warning, not a replacement for it.

## OTP baseline (precise, cited)

### What bounds a mailbox in C BEAM today

**The default message-queue mode is `on_heap`.**
`erl_process.c:132`: `int erts_default_spo_flags = SPO_ON_HEAP_MSGQ;`.

**`on_heap` messages are folded into the process heap and therefore
counted by GC.** When a message is delivered and the receiver's main
lock is held with room on the heap, the term is written directly onto
the heap (`erl_message.c:622` `erts_try_alloc_message_on_heap`, the
`try_on_heap:` arm advances `HEAP_TOP`). When there is no room or the
lock is contended, the message lands in a heap fragment
(`in_message_fragment:` arm, `erl_message.c:667-686`). At GC, every
on-heap-mode message fragment is walked and its size added to the heap
need: `erl_gc.c:616` guards `if (p->sig_qs.flags & FS_ON_HEAP_MSGQ)` and
`ERTS_FOREACH_SIG_PRIVQS` sums `erts_msg_attached_data_size(mp)` into the
collection size. So the message queue's *content* consumes the same heap
budget the live process data does.

**`max_heap_size` is checked after each GC against that total.**
`erl_gc.c:3699` `has_reached_max_heap_size(p, total_heap_size)` returns
`used > MAX_HEAP_SIZE_GET(p)` (where `total_heap_size = new_heap_size +
old_heap_size`, `erl_gc.c:1173`). On a true return, `erl_gc.c:1174-1177`:

```c
if (has_reached_max_heap_size(p, total_heap_size) &&
    reached_max_heap_size(p, total_heap_size, ...))
    erts_set_self_exiting(p, am_killed);
```

`reached_max_heap_size` (`erl_gc.c:3710`) emits the error_logger report
when `MAX_HEAP_SIZE_LOG` is set (`:3725`) and returns `max_heap_flags &
MAX_HEAP_SIZE_KILL` (`:3772`); a non-zero return drives the
`erts_set_self_exiting(p, am_killed)` kill. **The exit reason is the bare
atom `killed`**, not `{max_heap_size, N}` and not the untrappable `kill`
signal -- so observers' monitors see `{'DOWN', Ref, process, Pid,
killed}` (`gc_SUITE.erl:230`).

The `max_heap_size` map option parses three flag bits
(`erl_gc.c:3814-3832`): `kill` (`MAX_HEAP_SIZE_KILL`), `error_logger`
(`MAX_HEAP_SIZE_LOG`), and `include_shared_binaries`
(`MAX_HEAP_SIZE_INCLUDE_OH_BINS`). The last adds `p->bin_old_vheap +
p->off_heap.overhead` to `used` (`erl_gc.c:3703-3705`) -- it accounts
*refc binary* overhead, NOT the off-heap message queue.

### What `message_queue_data` changes

`process_flag(message_queue_data, off_heap)` sets `FS_OFF_HEAP_MSGQ`
(flags defined `erl_process.h:1650-1652`). `off_heap` messages are
allocated in their own fragments (`erl_message.c:667-671`, the
`ERTS_PSFLG_OFF_HEAP_MSGQ` branch) and are **never moved onto the process
heap**. They are therefore **not part of `total_heap_size` and not
counted by `has_reached_max_heap_size`**. Consequence: an `off_heap`
process has **no `max_heap_size` bound on its mailbox at all**. This is
the documented throughput trade-off (e.g. `logger_olp`): no GC pressure
from a large mailbox, but also no heap-based backstop against it.

### The known footgun: OTP has NO hard mailbox cap

There is no message-count or message-byte hard limit anywhere in the
emulator. A grep for any `msgq.*limit` / `max.*msgq` over
`erts/emulator/beam/*.c *.h` surfaces exactly one hit -- a comment in
`erl_trace.c:1765` describing the `long_message_queue` *system_monitor
signal*, which is a notification, not a cap. The realities:

- `on_heap` (default): the only backstop is `max_heap_size`, and
  `max_heap_size` itself **defaults to 0 = unbounded**
  (`MAX_HEAP_SIZE_GET(p)` is 0 unless `process_flag` or the `+hmax` /
  `erl` default sets it). So a default OTP process with an unbounded
  producer grows its mailbox until the node OOMs.
- `off_heap`: no backstop at all, regardless of `max_heap_size`.

The OTP-sanctioned mitigations are (a)
`process_flag(message_queue_data, off_heap)` to keep a hot mailbox out
of GC, (b) `process_flag(max_heap_size, ...)` to bound an `on_heap`
mailbox, and (c) application-level back-pressure (gen_server call
instead of cast, credit-based flow control). **None of these is a VM
cap.** Unbounded mailbox -> node OOM is a documented BEAM operational
hazard, not a bug DREAM gets to "fix" by silently changing semantics.

## The problem for DREAM

DREAM is single-tenant production infrastructure, and the stewardship
floor (`resilience.md`) is explicit: *"a crashing VM is worse than a
typed error."* The mailbox is the one unbounded growth surface that, by
OTP's own design, can take the **whole node** down rather than the
offending process. A buggy producer that out-paces a consumer, or a
consumer parked in a selective `receive` that never matches the flood,
walks the node into the OOM killer. When that happens the failure is the
worst possible shape: every other process on the node dies with it, and
the post-mortem is a SIGKILL with no Erlang-level exit reason.

DREAM's current mailbox (`crates/dreamvm-mailbox/src/lib.rs`) is a bare
`VecDeque<Term>` with an unconditional `push` -- **no cap of any kind,
unbounded growth**. And the existing `max_heap_size` enforcement
(`crates/dreamvm-sched/src/run_loop/mod.rs:1343-1384`) counts the on-heap
mailbox as **`proc.mailbox.len()` -- one word per message** (the code's
own comment calls it "a conservative undercount"). That undercount is a
*latent BEAM-compat gap*: a process with a small live heap but a mailbox
full of large terms will blow past the C BEAM `max_heap_size` kill point
without DREAM killing it, because DREAM thinks the mailbox is `len()`
words when C BEAM counts its full term size.

So there are two distinct problems, and they must be addressed in the
right order:

1. **A BEAM-compat gap** (the 1-word-per-message undercount). Fixing
   this is *matching OTP*, not extending it.
2. **A resilience gap** that OTP shares (no hard cap; OOM is the node's
   problem). Fixing this is an *additive extension* and must be invisible
   to conforming programs.

## The design

### Part 1 -- Faithful `max_heap_size` message-queue accounting (BEAM-compat)

**Decision: DREAM accounts for the on-heap message queue against
`max_heap_size` by message term word-size, matching
`erl_gc.c:616-625`'s `erts_msg_attached_data_size` summation -- not by
`mailbox.len()`.**

This is the first and highest-priority change because it is *correctness*
(BEAM-compat), and the additive cap is meaningless without it: if DREAM
undercounts the mailbox, even the OTP-faithful bound doesn't fire where C
BEAM's does.

- When `message_queue_data = on_heap` (default): the kill check at
  `run_loop/mod.rs:1343` sums `proc.heap.young_len() +
  proc.heap.old_len() + sum(word_size(msg) for msg in mailbox)` and
  compares to `limit`, killing with reason atom `killed` on breach. The
  per-message word size is the same term-size walk DREAM already owns for
  GC root accounting (`Mailbox::roots_mut` exists precisely because the
  mailbox is a GC root; the size walk rides the same seam).
- When `message_queue_data = off_heap`: the mailbox contributes **zero**
  to the `max_heap_size` total -- faithfully matching OTP, where off-heap
  fragments are never folded into `total_heap_size`. DREAM's single-
  `VecDeque` storage does not physically separate on/off-heap, but the
  *accounting* must branch on the flag (it already does at
  `run_loop/mod.rs:1346`), so the observable `max_heap_size` behaviour
  matches C BEAM for both modes.

**BEAM-compat argument:** this strictly tightens DREAM toward C BEAM.
After this change, a `.beam` that sets `max_heap_size` and floods its own
mailbox is killed at the same `total_heap_size` threshold C BEAM kills
it, with the same reason atom. The differential oracle pins it.

### Part 2 -- The additive hard cap (resilience extension)

**Decision: add a configurable absolute mailbox-length cap,
`max_message_queue_len`, defaulting to OFF (0 = unbounded).** When set
and breached, the *owning* process is terminated with a typed exit
reason. Messages are never dropped, never reordered.

Rationale for the shape:

- **Default OFF, not "high."** A "very high" default still changes the
  observable semantics for *some* conforming program (Hyrum's Law: a real
  system somewhere queues 50M messages legitimately during a burst and
  drains them). The only default that is *provably* additive is OFF:
  with the cap disabled, the mailbox path is byte-for-byte the C BEAM
  path (modulo the Part-1 `max_heap_size` fix, which is itself compat).
  An operator opts in deliberately, the same way they opt into
  `max_heap_size` today. This honours the stewardship rule that an
  extension is additive: *pure-BEAM code observes BEAM semantics
  unchanged.*

- **Length-based, not byte-based, for the cap.** OTP's own observable
  watermark is `long_message_queue`, which is a *length* watermark
  (`erts_chk_sys_mon_long_msgq_on`, `erl_proc_sig_queue.h:1979-1993`).
  Pairing the hard cap with the same unit the warning uses gives a clean
  operator story: "warn at `long_message_queue.on`, kill at
  `max_message_queue_len`." Byte-based growth is already covered by the
  Part-1 `max_heap_size` path for `on_heap` processes. (A byte-cap for
  `off_heap` processes is a possible future knob, deferred -- it has no
  OTP analogue and no current consumer; see Deferred.)

- **Kill the process, never drop the message.** Silent drop would
  violate mailbox delivery + ordering semantics
  (`beam-compatibility.md`: "same mailbox ordering"); a dropped message
  is an observable semantic divergence even under load. Terminating the
  process is the BEAM-shaped failure: links/monitors propagate, a
  supervisor restarts it, the system self-heals. This mirrors exactly how
  `max_heap_size` already behaves -- the pathological *unit* dies, the VM
  lives.

#### Breach behaviour (exact)

When `max_message_queue_len = N` (N > 0) and the owning process's mailbox
length reaches `N`:

1. **Warn first (reuse O3).** The `long_message_queue` edge signal
   already fires `{monitor, Pid, long_message_queue, true}` when the
   queue crosses `long_msgq_on` (landed:
   `run_loop/helpers.rs::check_long_msgq`). An operator who wires
   `system_monitor` sees the queue growing *before* the kill. The cap
   does not replace this; it is the backstop when the warning is ignored
   or no monitor is installed. (Config validation SHOULD warn if
   `max_message_queue_len <= long_msgq_on`, since that orders the kill
   before the warning.)

2. **Kill the owning process.** Terminate with exit reason
   `{message_queue_overflow, N}` (a *trappable* abnormal reason, not the
   untrappable `kill` signal -- consistent with how `max_heap_size` uses
   the trappable `killed` atom rather than the `kill` bypass). The tuple
   carries the configured limit so the crash report is actionable.

   - *Why a DREAM-specific reason and not `killed`?* `killed` is OTP's
     established reason for the `max_heap_size` breach; reusing it for a
     DREAM-only cap would be indistinguishable from a real
     `max_heap_size` kill in a crash report and could mislead an operator
     debugging against C BEAM semantics. The cap is a DREAM extension, so
     it gets its own honest reason. It is additive: a conforming program
     that never enables the cap never observes the reason.

3. **Never silently drop or reorder.** The kill happens *to the receiver
   that owns the over-full mailbox*, observed at that process's scheduler
   slot boundary (same observation point as O3 today,
   `run_loop/mod.rs:886-919`). The flooding *sender* is not penalised
   (it did nothing wrong at the language level); back-pressuring the
   sender is an application-level concern OTP also leaves to the
   application. No message already enqueued is discarded by DREAM -- the
   whole mailbox is reclaimed as part of normal process teardown, exactly
   as a `max_heap_size` kill reclaims it.

#### Where the check lives

The cap is checked at the **affected process's scheduler slot boundary**,
co-located with the existing `long_message_queue` check
(`run_loop/mod.rs:886`). That site already reads `proc.mailbox.len()`
under the right borrow and already owns the "observe mailbox length once
per slot" discipline (with the rationale documented there: every
length-increasing event either runs the process or wakes it, so its next
slot catches the crossing). Adding the cap check there means:

- No new hot-path cost on `send` / `push` (the cap is not checked per
  enqueue; it is checked once per slot of the affected process, the same
  cadence O3 uses).
- The check is naturally multi-scheduler-safe in the same way O3 is:
  it runs while the affected process is the running one on its
  scheduler.

The `dreamvm-mailbox` crate itself stays a pure, cap-free data structure
(sans-io, layer 5). The cap is **policy**, enforced by the scheduler
(the layer that owns process lifecycle and the kill cascade), not baked
into the FIFO. This keeps the mailbox honest (a `push` always succeeds at
the data-structure level; the *process* is what gets terminated) and
matches OTP's separation: `erl_message.c` enqueues unconditionally;
`erl_gc.c` / the scheduler own the kill.

### Interaction with off-heap + the existing max_heap_size path

| Mode | `max_heap_size` bound | `max_message_queue_len` bound |
|------|----------------------|-------------------------------|
| `on_heap` (default), `max_heap_size` set | YES -- Part-1 faithful word-size accounting kills with `killed` | YES if cap configured -- kills with `{message_queue_overflow, N}` |
| `on_heap`, `max_heap_size` unset (0) | NO (matches OTP) | YES if cap configured |
| `off_heap`, any `max_heap_size` | NO -- off-heap msgq not counted (matches OTP) | YES if cap configured |

The two bounds are independent and both faithful to their contract:

- `max_heap_size` is the OTP bound; it fires exactly where C BEAM fires
  (after Part 1) and only for `on_heap` processes.
- `max_message_queue_len` is the additive bound; it fires regardless of
  mode, but **only when explicitly configured**. For `off_heap`
  processes it is the *only* available backstop -- which is exactly the
  resilience value, since OTP gives `off_heap` mailboxes no backstop at
  all.

Whichever bound is crossed first at a given slot wins; if both are
crossed in the same slot, `max_heap_size` (the OTP bound) is checked in
the GC block first (`run_loop/mod.rs:1343`) and the cap second
(`:886`-region), so an `on_heap` process with both set dies with the OTP
`killed` reason -- preferring the BEAM-faithful reason when both apply.

## Config surface

Per `resilience.md` ("hard caps ... configurable") and the
`dreamvm-config` conventions (`VmFlags` / `SchedulerConfig` in
`crates/dreamvm-config/src/vm_config.rs`):

- **`max_message_queue_len: Option<u64>`** on the scheduler/VM config,
  default `None` (== unbounded == OFF). A per-VM default applied to every
  process at spawn.
- **`dream.toml`** key under the scheduler/resilience section, e.g.
  `[resilience] max_message_queue_len = 0` (0 and absent both mean OFF).
- No OTP `+`-flag analogue exists (OTP has no such cap), so this is a
  DREAM-only `dream.toml` knob, not a `vm.args` passthrough. Documenting
  it as DREAM-specific (not a fake `erl` flag) keeps the
  ecosystem-citizenship contract honest.

Per-process override is a possible future addition via a DREAM-specific
`process_flag` extension, but **deferred**: a `process_flag` that C BEAM
rejects with `badarg` would be a non-additive surface change unless gated
carefully, and there is no consumer yet. The per-VM default covers the
single-tenant production case (one operator, one policy).

## Telemetry / breach signal

- **Pre-breach warning:** the landed O3 `long_message_queue`
  system_monitor signal (`{monitor, Pid, long_message_queue, true}`).
  Already wired; no work owed beyond documenting the pairing.
- **Breach event:** the process exit with `{message_queue_overflow, N}`
  flows through the normal exit cascade -- links/monitors get the reason,
  and the crash is visible to any `system_monitor` / logger already
  watching process exits. A `tracing::warn!` at the kill site (mirroring
  the `max_heap_size` `tracing::error!` at `run_loop/mod.rs:1363`) gives
  the operator a runtime-log breadcrumb independent of any installed
  monitor. This is additive instrumentation (`beam-compatibility.md`:
  "better observability ... additive").

## Additive-only guarantee (the BEAM-compat argument, restated)

A conforming `.beam` that does not enable the cap (`max_message_queue_len
= 0`, the default) observes:

- The same mailbox FIFO + selective-receive semantics (no change to
  `dreamvm-mailbox`).
- The same `max_heap_size` kill point as C BEAM (tightened *toward* OTP
  by Part 1, never away from it).
- No new exit reasons, no dropped messages, no reordering.

The only behavioural differences from "DREAM today" are: (a) Part 1
makes DREAM kill *closer to* where C BEAM kills (a compat fix, audited by
the differential oracle), and (b) the cap is reachable *only* by an
operator who deliberately set it -- the textbook definition of additive.

## Ordered chunk sequence (with gates)

Each chunk is one cohesive commit, real `.beam` fixtures, preflight-green.

**Chunk M1 -- Faithful on-heap msgq accounting in `max_heap_size`
(BEAM-compat fix; highest priority). LANDED.**
- Replace the `proc.mailbox.len()` placeholder
  (`run_loop/mod.rs:1346-1350`) with a term word-size summation over the
  on-heap mailbox, matching `erl_gc.c:616-625`.
- Gate: a `.beam` fixture where a process sets `max_heap_size` to a value
  its *live heap alone* stays under, then floods *its own* mailbox with
  large terms until the queue's word-size pushes the total over the
  limit. Assert DREAM kills with reason atom `killed` at the same
  `total_heap_size` threshold C BEAM does. **Differential oracle** entry:
  the exact heap-word count at kill and the `{'DOWN', _, process, _,
  killed}` shape must match the pinned OTP. This is the load-bearing
  compat gate -- it proves the undercount is gone.
- Negative gate: an `off_heap` process with the same flood and the same
  `max_heap_size` is **not** killed by `max_heap_size` (matches OTP --
  off-heap msgq is not counted).

**Chunk M2 -- Config surface for `max_message_queue_len`. LANDED.**
- Add the `Option<u64>` field to the scheduler/VM config, `dream.toml`
  parse + precedence, default `None`. Validation warns when the cap is at
  or below `long_msgq_on`.
- Gate: config round-trip unit tests (absent -> None; `0` -> None/OFF;
  `N` -> Some(N)); precedence test. No behaviour change yet (the field is
  read but the enforcement lands in M3), so the differential oracle for
  the *no-cap* path stays green -- proving M2 is inert for conforming
  programs.

**Chunk M3 -- Enforce the additive cap (typed kill). LANDED.**
- At the O3 slot-boundary check site (`run_loop/mod.rs:886`-region), when
  the per-process effective `max_message_queue_len` is `Some(N)` and
  `proc.mailbox.len() >= N`, terminate the owning process with
  `{message_queue_overflow, N}` via the existing exit cascade; emit a
  `tracing::warn!`. Co-locate with `check_long_msgq` so the warning
  precedes the kill.
- Gate (the additive-kill fixture): a `.beam` fixture with a producer
  that floods a consumer parked in a non-matching selective `receive`.
  - With the cap set (DREAM-only config, no oracle -- OTP has no
    equivalent): assert the consumer dies with `{message_queue_overflow,
    N}`, a linked observer gets the propagated reason, and **no message
    was dropped or reordered** before the kill (assert via a sibling
    process that received the consumer's pre-kill `process_info(messages)`
    snapshot, or by counting sender acks vs the teardown drain).
  - **Differential confirmation (the additive proof):** the *same*
    fixture run with the cap OFF (default) is behaviourally identical to
    C BEAM -- the consumer's mailbox grows unbounded and the program
    behaves exactly as the oracle records for the pinned OTP (no kill,
    same message ordering). This is the gate that proves the extension is
    additive: cap-off == C BEAM.
  - `off_heap` variant: with the cap set, an `off_heap` consumer is
    killed by the cap (the only backstop that mode has); with the cap
    off, it grows unbounded (matches OTP).

**Chunk M4 -- Scope doc + docs wiring. LANDED.**
- Update `docs/crates/dreamvm-mailbox.md` to state the crate stays
  cap-free (policy lives in the scheduler) and reference this design.
- Note in `docs/crates/dreamvm-config.md` the new knob.
- Gate: docs-only; `cargo xtask check-layers` unaffected (no new deps --
  the cap is enforced in `dreamvm-sched`, which already depends on
  `dreamvm-process` + `dreamvm-mailbox`).

Ordering rationale: M1 is a standalone BEAM-compat fix that can ship
independently and *must* precede the cap (an undercounted mailbox makes
even the OTP bound wrong). M2 is inert config plumbing. M3 is the
additive behaviour, and it depends on M2's config and is *clearer* to
review once M1 has made the `max_heap_size` path honest. M4 closes the
docs loop.

## Implementation notes (deviations from the design, as landed)

Two decisions were made during implementation where the design's literal
prescription did not fit DREAM's actual model. Both are documented here, both
are tested, and neither weakens the BEAM-compat or additive-only guarantees.

### 1. The msgq fold is by structural word-size, NOT mixed slot/word units.

DREAM's heap is **slot-counted**, not BEAM-word-counted: `young_len()` /
`old_len()` count *Term slots* (one slot per `Term`, regardless of structural
depth -- `dreamvm-gc/src/heap.rs` "DREAM maps words to term slots, one term per
slot"), and each on-heap mailbox message is pushed as exactly one root slot
(`run_loop/mod.rs` `proc.mailbox.roots_mut()`). The `max_heap_size` *limit* is
therefore compared against a slot count, not a word count -- and the existing
`max_heap_size` fixtures are validated against that slot model.

The design's Part 1 prescribed `young_len() + old_len() + sum(word_size(msg))`,
which would mix slot-units (heap) with word-units (mailbox) -- internally
inconsistent (a large term in a register counts 1, the same term in the mailbox
counts its full word-size) and still unable to match C BEAM's *absolute* word
count (DREAM's `Eterm` layout differs; see `dreamvm-bif-erlang/src/erts_debug.rs`
header). What M1 actually does is the faithful, consistent fix: it sums each
on-heap message's structural word-size via the new canonical walk
`Term::heap_word_size` (`dreamvm-term`, mirroring OTP `size_object` /
`erts_msg_attached_data_size`), replacing the `mailbox.len()` placeholder. This
strictly tightens DREAM toward C BEAM on the *named compat gap* -- a mailbox of
large terms now dominates the budget exactly as it does in C BEAM -- and is
proven differentially (`max_heap_size_mailbox_flood`: on-heap victim killed with
`killed`; `max_heap_size_offheap_mailbox`: identical flood survives off-heap).
Verified against OTP 29.0.1: the on-heap victim is `killed`, the off-heap victim
survives. The `erts_debug:flat_size/1` / `size/1` / `size_shared/1` BIFs now
delegate to the same `Term::heap_word_size` walk (one canonical home, no
duplicated sizing logic).

The residual structural undercount on the *live heap* slots (a deep term in a
register still counts 1 slot) is a pre-existing property of DREAM's slot model,
unchanged by M1 and out of scope for the mailbox axis.

### 2. The cap is a VM-wide atomic, NOT a per-process flag.

The design listed a per-process `max_message_queue_len` field on
`dreamvm-process::ProcessFlags`, seeded from the VM default at spawn. Since there
is **no per-process override in v0.6 scope** (the `process_flag` route is
deferred -- a flag C BEAM rejects with `badarg` would be non-additive), a
per-process field that every process shares unchanged and never overrides would
be a single-user costume (simplicity.md). M3 instead stores the cap as one
`AtomicU64` on `Environment` (`max_message_queue_len`, 0 = OFF), mirroring the
existing `dist_buf_busy_limit` pattern, read once per slot at the O3-colocated
check. Same observable behaviour, no spurious per-process state, no spawn-site
churn. When a per-process override is promoted (see Deferred), it layers on top
of this VM default exactly as `max_heap_size` does.

### Where it landed

- `dreamvm-term`: `Term::heap_word_size` (canonical structural word-size walk).
- `dreamvm-bif-erlang`: `flat_size/1` / `size/1` / `size_shared/1` delegate to it.
- `dreamvm-mailbox`: `Mailbox::iter()` (borrowing read-only accounting accessor;
  the crate stays cap-free).
- `dreamvm-sched`: M1 word-size fold in the `max_heap_size` block; M3 cap check
  co-located with `check_long_msgq`; `Environment::max_message_queue_len` +
  `Scheduler::{set_,}max_message_queue_len`.
- `dreamvm-config`: `[resilience] max_message_queue_len` -> `SchedulerConfig`
  (0/absent -> None).
- `dreamvm-cli`: wires the resolved cap into the scheduler at boot.
- Fixtures: `max_heap_size_mailbox_flood`, `max_heap_size_offheap_mailbox`
  (M1, differential), `mailbox_cap_overflow` (M3, run cap-on -> killed +
  cap-off -> C-BEAM-identical), `mailbox_cap_fifo_intact` (M3, below-cap FIFO +
  selective-receive intact).

## Deferred (with reasons, not "later")

- **Per-process `max_message_queue_len` via a `process_flag`.** No
  consumer; a flag C BEAM rejects with `badarg` is a non-additive surface
  unless carefully gated, and the per-VM default covers single-tenant
  production. Promote when an operator needs per-process policy.
- **Byte-based mailbox cap for `off_heap` processes.** No OTP analogue,
  no current consumer; the `on_heap` byte-growth case is already covered
  by the M1 `max_heap_size` path. Promote if an `off_heap`-heavy
  workload needs a byte ceiling distinct from the length cap.
- **Back-pressuring the sender** (busy-process suspend on a full target
  mailbox). OTP has no such mechanism for normal `!` sends (only for
  busy *ports* / *dist*, which is the separate `busy_port` /
  `busy_dist_port` axis already tracked in the backlog). Out of this
  design's scope; flow control is an application concern in OTP and DREAM
  matches that.

## OTP citations (index)

- Default `on_heap` mode: `erl_process.c:132`
  (`erts_default_spo_flags = SPO_ON_HEAP_MSGQ`).
- On-heap msg allocation onto the heap / fragment fallback:
  `erl_message.c:622` `erts_try_alloc_message_on_heap`
  (`try_on_heap:` vs `in_message_fragment:`).
- On-heap msgq folded into GC size: `erl_gc.c:616-625`
  (`FS_ON_HEAP_MSGQ` guard + `ERTS_FOREACH_SIG_PRIVQS` /
  `erts_msg_attached_data_size`).
- `process_info(total_heap_size)` includes on-heap msgq: `erl_gc.c:3672-3688`.
- `max_heap_size` reached check: `erl_gc.c:3699`
  `has_reached_max_heap_size`; `include_shared_binaries` adds
  `bin_old_vheap + off_heap.overhead` (`:3703-3705`), NOT off-heap msgq.
- `max_heap_size` kill: `erl_gc.c:3710` `reached_max_heap_size`
  (`MAX_HEAP_SIZE_LOG` at `:3725`, returns `MAX_HEAP_SIZE_KILL` at
  `:3772`); driven by `erl_gc.c:1174-1177`
  `erts_set_self_exiting(p, am_killed)`. Reason atom = `killed`
  (`gc_SUITE.erl:230`).
- `max_heap_size` flag bits parsed: `erl_gc.c:3814-3832`
  (`kill` / `error_logger` / `include_shared_binaries`).
- Msgq mode flags: `erl_process.h:1650-1652`
  (`FS_OFF_HEAP_MSGQ` / `FS_ON_HEAP_MSGQ` / `FS_OFF_HEAP_MSGQ_CHNG`).
- Off-heap msg allocation (never folded into heap): `erl_message.c:667-686`.
- `message_queue_data` flag set: `erl_process.c:12306-12315`
  (`SPO_OFF_HEAP_MSGQ` / `SPO_ON_HEAP_MSGQ`); BIF arm `bif.c::process_flag_2`
  `am_message_queue_data`.
- No hard mailbox cap; the only "msgq limit" is the `long_message_queue`
  *signal*: `erl_trace.c:1765` (comment); watermark check
  `erl_proc_sig_queue.h:1979-1993`
  (`erts_chk_sys_mon_long_msgq_on` / `_off`).

## DREAM call-sites this design touches

- `crates/dreamvm-mailbox/src/lib.rs` -- stays cap-free; the term
  word-size walk for M1 rides the existing `roots_mut` GC-root seam.
- `crates/dreamvm-sched/src/run_loop/mod.rs:1343-1384` -- M1 replaces the
  1-word-per-message accounting.
- `crates/dreamvm-sched/src/run_loop/mod.rs:886-919` + `helpers.rs`
  `check_long_msgq` -- M3 co-locates the cap check with the O3 signal.
- `crates/dreamvm-sched/src/run_loop/helpers.rs:127`
  `max_heap_size_do_kill` -- M3 adds a sibling `mailbox_cap_do_kill`
  helper with the `{message_queue_overflow, N}` reason.
- `crates/dreamvm-config/src/vm_config.rs` -- M2 adds
  `max_message_queue_len`.
- `crates/dreamvm-process/src/process.rs` -- per-process effective cap
  field (seeded from the VM default at spawn), alongside the existing
  `max_heap_size` / `message_queue_data_off_heap` flags.
