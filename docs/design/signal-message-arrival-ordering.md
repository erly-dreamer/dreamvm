# Signal-vs-message arrival ordering for non-parked targets

Status: DESIGNED 2026-06-27 (not yet implemented). Failing-first repro
committed RED + `#[ignore]`d:
`dreamvm-sched/tests/signal_message_arrival_order.rs`
(`nonparked_link_exit_before_later_message`). Authority for the unified-
queue design + chunk sequence below.

## Problem

DREAM splits a process's inbound queue. Plain messages go straight to the
`Mailbox`; typed signals (link-EXIT, monitor-DOWN, link/unlink,
unlink-ack, set-group-leader, system-task) sit in a separate per-process
`SignalQueue` and are converted to a mailbox message only at the
receiver's next `LoopRec` (`drain_signals`), where the converted message
is APPENDED TO THE MAILBOX TAIL.

OTP keeps BOTH in ONE arrival-ordered queue (`erl_proc_sig_queue.c`). A
non-message signal that ARRIVES before a message but is folded into the
message queue at the next receive is spliced in AT ITS ARRIVAL POSITION,
not the tail. So a signal that arrives before a message is processed
before that message -- causal order.

DREAM's split violates this in exactly one window: a signal that arrives
BEFORE a message but is DRAINED AFTER that message is already in the
mailbox lands behind it. The receiver then processes the later message
first.

The realistic consumer-facing instance is already fixed. A PARKED
(`Waiting`) trapping target -- idle gen_servers/supervisors -- has its
link-EXIT converted to a mailbox message in causal order at exit time
(`dreamvm-process/src/table.rs`, `exit_process`, the `status == Waiting &&
flags.trap_exit` branch, ~line 4029). What REMAINS is the NON-PARKED
(Runnable/Running) target, which takes `exit_process`'s deferred
`push_signal` path (the `else` branch, ~line 4057) and drains at its own
next `LoopRec`, appending to the tail.

It is a v0.6 "no known incompatibilities" item, but narrow: it needs the
queued-window race (a signal enqueued while the target is non-parked, then
a message, then the target's first receive), and no known real consumer
hits the residual.

## A. Current split, mapped (cite file:fn:line)

### The two containers

- `Mailbox` -- `dreamvm-mailbox/src/lib.rs:167`. A `VecDeque<Term>`
  (`queue`, line 169) with a `save_ptr` (selective-receive save point).
  `push` (line 195) appends at the back. `try_receive`/`peek_current`/
  `consume_current`/`advance_save` implement BEAM selective receive over
  the save pointer.
- `SignalQueue` -- `dreamvm-process/src/signal_queue.rs:367`. TWO
  `VecDeque<Signal>`s: `high_prio` (direct kill, line 369) and `inner`
  (everything else FIFO, line 371). `push` (line 388) routes by
  `is_high_priority`; `pop` (line 401) drains `high_prio` first. The
  `Signal` enum is at line 138 (Exit/Down/Monitor/Link/Unlink/UnlinkAck/
  SetGroupLeader/SystemTask).

The two queues live side by side on `Process`
(`dreamvm-process/src/process.rs`): `mailbox: Mailbox` (line 1473),
`mailbox_tokens: VecDeque<Option<Box<SeqTraceToken>>>` (line 2063, in
positional lockstep with `mailbox`), and `signal_queue: SignalQueue`
(line 1691). They carry NO shared arrival ordering -- a signal and a
message carry no relative timestamp.

### Producers

- Messages: `Process::push_with_token`
  (`dreamvm-process/src/process.rs:2387`) -- the primary mailbox-write
  entry; pushes `msg` to `mailbox` and the token to `mailbox_tokens`. All
  `send` paths funnel here (`ProcessTable::send`, `op_send`, external
  delivery).
- Signals: `Process::push_signal`
  (`dreamvm-process/src/process.rs:2270`) -> `signal_queue.push`.
  Producers: `bif_link`/`bif_monitor`/`bif_unlink`, and crucially
  `ProcessTable::exit_process` (`table.rs:3777`) for link-EXIT and
  monitor-DOWN propagation.

### The consumer (the tail-append)

`drain_signals` -- `dreamvm-interp/src/lib.rs:20530`. Called at the START
of every `LoopRec` (`n`), `Wait`, and `WaitTimeout` boundary, BEFORE the
mailbox scan (call sites ~8976, ~9046, ~9370, ~17965, ~18121; the
"drain-before-each-scan" contract is documented at the `n` opcode helper).
It pops signals via `next_signal()` (FIFO, high-prio first) and applies
each:

- `Signal::Exit` (line 20541): trap_exit gate ->
  `deliver_exit_signal_with_token`, which on `trap_exit` pushes
  `{'EXIT', From, Reason}` to the mailbox tail via `push_with_token`.
- `Signal::Down` (line 20637): builds the DOWN message and
  `proc.push_with_token(msg, None)` -- TAIL (line 20725).
- `Monitor`/`Link`/`Unlink`/`UnlinkAck` (lines 20734-20836): mutate
  link/monitor sets; no mailbox effect (no ordering concern).

The tail-append at the converted-message sites is the divergence: the
mailbox already holds any message that arrived in the drain window, so the
converted EXIT/DOWN lands behind it.

### The already-shipped parked-case fix

`ProcessTable::exit_process` (`table.rs:3777`), link-propagation loop
(~3964-4081). For each linked process, if `status == Waiting &&
flags.trap_exit` (line 4029) it converts the EXIT to a mailbox message
RIGHT THERE, at exit time (calling `deliver_exit_signal_with_token`
directly, line 4042), restoring causal order for the parked case. The
non-parked target falls to the `else` branch (line 4057): a plain
`push_signal` of `Signal::Exit { link_exit: true, .. }`, drained later at
the target's own `LoopRec` -- the residual. (The same arrival-order
comment block lives at lines 4004-4028.) Monitor-DOWN delivery (lines
4100+) always goes through the signal queue.

## B. OTP's arrival-order model, distilled

Source: `erts/emulator/beam/erl_proc_sig_queue.{h,c}` +
`erl_message.h`.

### Three-queue structure (`erl_message.h:337-395`, `erl_proc_sig_queue.h:46-82`)

A process has three logical segments threaded by ONE `next` chain:

- Outer queue (`sig_inq`): where other entities (senders, ports, runtime)
  enqueue, under the msgq lock. Holds messages AND non-message signals
  mixed, in arrival order.
- Middle queue (`sig_qs.cont`): private to the receiver; also holds
  messages and non-message signals mixed.
- Inner queue (the message queue, `sig_qs.first`/`last`): ONLY message
  signals -- what `receive` scans.

A SECOND singly-linked list (`nmsigs`) threads through ONLY the
non-message signals for fast access. The crucial bookkeeping field is
`mlenoffs` on each non-message signal: the count of message signals that
arrived AFTER it (before the next non-message signal). This is how OTP
preserves arrival position without per-message markers.

### Enqueue: one arrival-ordered list

`erl_message.c` `queue_messages` and `erl_proc_sig_queue.c`
`enqueue_signals` (~826) append both messages and non-message signals to
the SAME `sig_inq.first` linked list. A message sent at the same time as a
signal lands behind/ahead of it in true arrival order -- they are not
separated. When a non-message signal is enqueued, the running
message-count tail (`mlenoffs`) is captured onto it.

### Fold/receive: in-place conversion, NOT tail-append

`erts_proc_sig_fetch__` (~1332) moves the outer queue into the middle
queue, splicing the `nmsigs` chains and carrying `mlenoffs`.
`erts_proc_sig_handle_incoming` (~6221) walks the middle queue via
`next_nm_sig` (a `***` pointer chaining the non-message signals).

The crux is `convert_to_msg` (~3803):

```c
ErtsMessage **next_sig = *next_nm_sig;        /* == &sig->next */
*next_nm_sig = sig->common.specific.next;     /* unlink from nmsigs */
*next_sig = msg;                              /* REPLACE sig with msg in place */
remove_middleq_sig(c_p, sig, &msg->next, next_nm_sig);
inc_converted_msgs_len(c_p, tracing, next_nm_sig, 1);
```

`*next_sig = msg` replaces the non-message signal with the converted
message AT THE SIGNAL'S OWN POSITION in the queue. The converted message
inherits the signal's slot; `mlenoffs` (the trailing-message count)
transfers to `inc_converted_msgs_len`, which either bumps `mq_len` or
folds into the next non-message signal's `mlenoffs`. The message is NEVER
appended to the tail.

### Verified claim

"A link-EXIT that arrives BEFORE a plain message but is processed at the
receiver's next receive lands in the message queue AHEAD of that plain
message" -- CONFIRMED. Single arrival-ordered list at enqueue
(`enqueue_signals`); in-place conversion at the signal's arrival position
at fold (`convert_to_msg`'s `*next_sig = msg`).

### What DREAM must match

DREAM does not need OTP's 3-queue / `mlenoffs` optimization (that is a
lock-contention + O(1)-length optimization for the concurrent outer
queue). DREAM needs only the OBSERVABLE invariant: **at a receive
boundary, signals and messages are folded into the receiver's scan in
arrival order; a converted signal-message lands at its arrival position,
not the tail.**

## C. Failing-first repro (committed RED)

`dreamvm-sched/tests/signal_message_arrival_order.rs`,
`nonparked_link_exit_before_later_message`, `#[ignore]`d with a reason
pointing here. It is a constructed-process scheduler test (real bytecode
through the real interpreter + the real `exit_process` deferred path --
not a mock):

1. T runs `receive Msg -> Msg end` (returns its first message as `X[0]`),
   traps exits, is linked to W, and is explicitly `Runnable` (non-parked).
2. `exit_process(&w, Abnormal(crashed))` -- because T is Runnable, this
   takes the deferred `push_signal` path; the link-EXIT lands in T's
   signal queue.
3. T's mailbox gets a later plain message `late_msg` (push_with_token).
4. T runs to exit; the test asserts the first message it consumed is the
   `{'EXIT', W, crashed}` tuple.

Observed RED: DREAM returns `late_msg` (the later message) first. OTP would
return `{'EXIT', W, crashed}`. This pins the bug at the real code path
regardless of when the fix lands. The parked-case counterpart stays green
in `dreamvm-sched/tests/signal_drain.rs`.

A `.beam` differential fixture was rejected for the repro: the bug needs
deterministic run-queue ordering across three processes with the target
non-parked at the instant of the partner's death -- a scheduling shape a
single `.beam` source cannot pin without racy `spawn` timing. The
constructed test exercises the same `exit_process` -> `drain_signals`
production path a `.beam` would, with the ordering made deterministic.
When the fix lands, an end-to-end `.beam` acceptance fixture can be added
for breadth (see chunk 5).

## D. Unified arrival-ordered queue: design

### Core change (`dreamvm-process`)

Replace the two side-by-side containers (`mailbox: Mailbox` +
`signal_queue: SignalQueue`) with ONE ordered queue carrying an enum:

```rust
enum InboxEntry {
    Message { term: Term, token: Option<Box<SeqTraceToken>> },
    Signal(Signal),
}
```

held in a single `VecDeque<InboxEntry>` (call it the `inbox`). Both
`push_with_token` and `push_signal` append to the SAME deque, preserving
arrival order by construction. The kill-priority high-prio queue
(`SignalQueue::high_prio`) is retained as a SEPARATE small queue: a direct
`kill` legitimately preempts queued normal signals AND messages in OTP
(it is the ALTACT high-prio analogue), so it is not part of the arrival-
ordered inbox. Only ONE producer feeds high-prio
(`Signal::Exit { reason: Kill, link_exit: false }`); everything else joins
the ordered inbox.

The `Mailbox`'s selective-receive machinery (save pointer, `try_receive`,
`consume_current`) now operates over the MESSAGE entries of the unified
inbox. The simplest faithful model: the receiver's `LoopRec` first folds
any leading-or-interleaved signals up to the current scan position (the
DRAIN), converting signal entries to message entries IN PLACE (mirroring
OTP's `convert_to_msg`), so the selective-receive scan sees a pure-message
view in arrival order. This keeps the hot selective-receive path scanning
messages only.

### Drain change (`dreamvm-interp`)

`drain_signals` no longer pops from a separate queue and pushes to the
tail. It walks the unified inbox from the front (up to the save
pointer/scan frontier), and for each `Signal` entry applies the same
effect it does today -- but converts Exit/Down to a Message entry IN
PLACE (replacing the signal entry at its slot), and removes the
non-converting Monitor/Link/Unlink entries in place. The result: the
message view the `LoopRec` scan sees is the arrival-ordered fold,
matching OTP.

This is the minimal behavioral change: same per-signal semantics
(trap_exit gate, link-active gate, still-subscribed gate, io-reply-waiter
fill, name-target objects), only the INSERTION POSITION of the converted
message changes from tail to in-place.

### Retire the parked-case special case

Once the unified inbox makes arrival order correct for ALL targets,
`exit_process`'s `status == Waiting && trap_exit` immediate-conversion
branch (`table.rs:4029-4056`) becomes redundant -- the deferred path is
now correct on its own. The branch should be deleted as part of the final
chunk (it is currently load-bearing; do not delete it before the unified
inbox is proven, or the parked case regresses). This is a net
simplification: one code path instead of two, matching the stewardship
"dead variants get deleted" rule.

### Risk surfaces

1. Selective receive over a mixed queue. `op_loop_rec`/`op_wait`/
   `op_remove_message` and `Mailbox`'s save pointer assume a pure-message
   `VecDeque<Term>` with positional `mailbox_tokens` lockstep. The unified
   inbox must preserve: (a) the save pointer semantics across a receive
   that does not match (BEAM leaves earlier messages in place and advances
   the save pointer); (b) the `mailbox_tokens` positional lockstep (now
   folded into `InboxEntry::Message`, which removes the lockstep-invariant
   footgun entirely -- a side benefit). Drain-then-scan keeps the scan
   seeing messages only, bounding the blast radius.
2. Parked-case fix interaction. Do NOT remove the parked-case branch until
   the unified path is proven green for BOTH parked and non-parked targets
   (chunk-gated below). Until then the parked branch and the unified drain
   must agree (both produce the same in-arrival-order result).
3. Hot-path performance. Every message push currently is a
   `VecDeque<Term>::push_back` + a `VecDeque<Option<Box<_>>>::push_back`.
   The unified inbox makes it ONE `VecDeque<InboxEntry>::push_back`. The
   risk is the enum widening the element (a `Term` is 8 bytes; `Signal`
   is larger). Mitigation: `Box` the `Signal` variant
   (`InboxEntry::Signal(Box<Signal>)`) so `InboxEntry` stays small (a tag
   + `Term` + thin token pointer). Validate with the existing mailbox /
   ring / gen_server criterion benches -- the message-dominated hot path
   must not regress. Signals are rare, so an extra `Box` per signal is
   noise.
4. GC rootset. `mailbox.roots_mut()` (mailbox term roots) and
   `signal_queue.detach_terms()` (C4 off-heap detach) currently iterate
   two containers. The unified inbox must expose the same roots: message
   terms AND any heap terms carried in signals (Exit reason terms, etc.)
   must still be visited / detached. A missed root is a UAF under the C4
   flip -- this is the highest-severity risk and needs explicit coverage
   (the `dist_send_gc_rootset` test family is the model).
5. off_heap mailbox future item. The backlog "off_heap message queue"
   item (per `process_flag(message_queue_data, off_heap)`) interacts: an
   off-heap inbox stores message terms in a per-message region. The
   unified `InboxEntry::Message` is compatible (the region pointer rides
   the entry), but the design should not foreclose it -- keep the message
   payload behind the same indirection the current `Mailbox` uses.

## E. Chunk sequence (smallest safe first)

Each chunk is independently gated; the test from chunk 0 stays RED until
chunk 3.

0. (DONE) Failing-first repro committed RED + `#[ignore]`d + this design
   doc. Gate: `cargo test -p dreamvm-sched --test
   signal_message_arrival_order -- --ignored` fails on `late_msg`.

1. Introduce `InboxEntry` + the unified `inbox` deque on `Process` BEHIND
   the existing API, with `push_with_token`/`push_signal` appending to it
   and `Mailbox`/`SignalQueue` kept as derived VIEWS (or the unified deque
   replacing them with shim accessors). NO behavioral change yet: drain
   still tail-appends. Gate: full `cargo test --workspace` green
   (refactor-only), criterion mailbox/ring benches within noise, GC
   rootset tests green.

2. Move the drain to in-place conversion: `drain_signals` folds signal
   entries to message entries at their arrival slot instead of tail-
   appending. Keep the parked-case branch (belt-and-suspenders). Gate:
   the chunk-0 test now PASSES (remove `#[ignore]`); `signal_drain.rs`
   (parked case) still green; full workspace + `just acceptance` green.

3. Delete the now-redundant `exit_process` parked-case immediate-
   conversion branch (`table.rs:4029-4056`); the unified drain covers it.
   Gate: parked + non-parked tests both green via the single path; full
   workspace + acceptance green. Net simplification.

4. Perf hardening: `Box` the signal variant if the benches show inbox
   widening cost; confirm the message-dominated hot path is at-or-below
   the pre-refactor baseline. Gate: criterion A/B within noise.

5. (Optional breadth) Add a `.beam` differential acceptance fixture
   exercising the supervisor/gen_server arrival-order shape end-to-end
   against OTP 29.0.1, complementing the constructed repro. Gate:
   differential oracle green.

## Estimate + v0.6 recommendation

This is NOT a single surgical chunk. It is a structural reshape of the
hottest data structure in the VM (the mailbox), touching `dreamvm-process`
(the inbox + GC rootset + C4 detach + selective-receive machinery) and
`dreamvm-interp` (drain + `op_loop_rec`/`op_wait`/`op_remove_message`),
with a mandatory perf A/B and a GC-rootset correctness proof. Realistic
sizing: a staged multi-day effort (chunks 1-4), not one sitting. Chunk 1
(the refactor-only reshape) is the bulk of the risk because it touches the
hot path and the GC rootset; chunks 2-3 are small once the structure is
right.

Recommendation: for v0.6, SHIP THE FAILING TEST (committed RED +
`#[ignore]`d, done) + this design doc, and SCHEDULE the structural fix as
its own carefully-gated multi-chunk lane -- do NOT fold it into an
unrelated session. Reasoning:

- The residual is narrow (needs the queued-window race with a non-parked
  target) and has NO known real consumer. The consumer-facing case (parked
  trapping gen_servers/supervisors) is already correct.
- The fix reshapes the VM's hot path and the GC rootset. Rushing it risks
  a perf regression on every message send or a UAF under the C4 flip --
  both strictly worse for v0.6 "production-grade" than a documented,
  test-pinned, no-known-consumer ordering residual.
- v0.6's "no known incompatibilities" bar is satisfiable two ways: fix it,
  or pin it RED with a tracked design and ship the fix when it can be done
  with the full perf + GC-rootset discipline. The latter is the lower-risk
  path to v0.6 and loses nothing real.

The structural fix is genuinely worth doing before 1.0 (it also retires
the parked-case special case AND the `mailbox_tokens` positional-lockstep
footgun -- a net simplification). It just should not be done under time
pressure inside an unrelated session. The RED test guarantees it cannot be
silently forgotten.
