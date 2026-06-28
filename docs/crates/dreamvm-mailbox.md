# dreamvm-mailbox

Status: ready
Milestone: v0.2 (introduced); reshaped at v0.6
Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The selective-receive value vocabulary shared by the unified process inbox. A
small sans-io crate holding the pure result/sweep types the BEAM
selective-receive machinery exchanges with its caller:

- `RecvResult` -- the outcome of a selective-receive scan (`Consumed(Term)` on
  a match, `Suspend` on a miss).
- `SweepAction` / `SweepRemoval` -- the per-message fates of a self-mailbox
  sweep (a caller-side `receive Pat -> ... after 0` drain): `Keep`, `Remove`,
  `Forward(target)`.

The crate sits at layer 5 (below `dreamvm-process`) so these types stay
pid-agnostic: `SweepAction<F>` is generic over the forward-target type, and
`dreamvm-process` instantiates `F` as `erly_symbols::Pid`.

### History: the per-process queue moved up

Through v0.5 this crate also owned the `Mailbox` struct -- the per-process
untyped FIFO with the save-pointer selective-receive scan. At v0.6 the
signal-message arrival-ordering work unified that queue with the per-process
signal queue into a single arrival-ordered `Inbox` in `dreamvm-process`
(`InboxEntry = Message{term, token} | Signal(..)`), so a link-propagated EXIT
and a later message are delivered in true arrival order -- matching OTP's
single outer queue (`erl_proc_sig_queue.c`). See
`docs/design/signal-message-arrival-ordering.md`.

The `Mailbox` struct, its save-pointer fields, its benches and its differential
oracle moved with the queue (the scan, the save pointer, and the GC root walk
now live on `Inbox`). What stays here is only the value vocabulary `Inbox`
returns -- the types that do not need to name a pid and have no per-process
state of their own.

## Design background

### BEAM mailbox mechanics (where the scan lives now)

BEAM's mailbox is scanned in arrival order by a `receive` expression. Selective
receive iterates from the save pointer (or head on first entry),
pattern-matching each message in turn; non-matching messages stay in place,
only the first match is removed, and on a miss the process suspends and re-scans
from the save pointer (not the head) when a new message arrives. On a successful
consume the save pointer resets to the head.

That scan and the save pointer now live in `dreamvm-process`'s `Inbox`, which
skips interleaved signal entries so the scan sees a pure-message view in arrival
order. A miss yields `RecvResult::Suspend`; a match yields
`RecvResult::Consumed(term)`. Suspension and wakeup are the caller's
responsibility (`dreamvm-process` / `dreamvm-sched`).

OTP references (the machinery these types serve): the save pointer is managed
via `erts_msgq_set_save_first` / `_next` / `_end` /
`unlink_msg_set_save_first` in `erts/emulator/beam/erl_proc_sig_queue.h`,
dispatched from `loop_rec` / `remove_message` / `loop_rec_end` / `timeout` in
`erts/emulator/beam/emu/msg_instrs.tab`.

### The self-mailbox sweep

`SweepAction` / `SweepRemoval` model the one mailbox-rewrite shape OTP performs:
a synchronous, self-mailbox pass where the running process walks its OWN mailbox
in receive order and chooses one of three fates per message (OTP never mutates
another process's mailbox cross-process). Two consumers motivate it:

- `pg`'s `demonitor/2` flush -- drop stale `{'DOWN', ...}` messages
  (`SweepAction::Remove`).
- `inet`'s `controlling_process/2` handoff -- re-send buffered `{tcp, ...}` /
  `{udp, ...}` data to the new controlling process (`SweepAction::Forward`).

`SweepRemoval` carries the message's index in receive order (so the `Inbox` can
excise the entry at that position), the removed term, and the chosen action.
Removals are returned in ascending index order so a companion queue can be
excised back-to-front without index invalidation. `Forward` only excises and
tags the term with its target; the `dreamvm-process` wrapper routes it through
`ProcessTable::send`, inheriting the C4 off-heap detach and cross-scheduler
routing rather than hand-rolling the enqueue.

## Scope

- `RecvResult` enum: `Consumed(Term)` (match found, matched term returned by
  value) or `Suspend` (no match, process should be descheduled). The matched
  term flows out by return value -- no side-channel capture.
- `SweepAction<F>` enum: `Keep` / `Remove` / `Forward(F)`, generic over the
  forward-target type so the crate never names a pid.
- `SweepRemoval<F>` struct: one non-`Keep` sweep outcome -- the receive-order
  index, the removed `Term`, and the `Remove`/`Forward` action.

## Out of scope

### Out of domain

- **The per-process queue itself.** The `Inbox` (arrival-ordered messages +
  signals, the save pointer, the selective-receive scan, the GC root walk) lives
  in `dreamvm-process`. This crate owns only the value types `Inbox` returns.
- **PID routing and delivery dispatch.** Deciding which inbox a message goes to
  is `dreamvm-process` / `dreamvm-sched` territory.
- **Message serialisation / ETF encoding.** Wire format is `erly-etf`'s concern;
  messages arrive already decoded into `Term` values.
- **Heap allocation of incoming terms.** GC-managed copy-on-receive and the C4
  off-heap detach are `dreamvm-gc` / `dreamvm-process` concerns.
- **Process suspension / wakeup.** Descheduling a process that hit
  `RecvResult::Suspend` is `dreamvm-process` / `dreamvm-sched` territory; these
  types only name the outcome.
- **Mailbox capacity / back-pressure.** The `max_message_queue_len` hard cap and
  the `max_heap_size` on-heap-msgq fold are scheduler *policy* in
  `dreamvm-sched`; they terminate the owning process, they do not touch these
  value types. Design: `docs/design/mailbox-oom-resilience.md`.

## Definition of done

- `RecvResult` communicates `Consumed` vs `Suspend` to the interpreter caller.
  Done.
- `SweepAction` / `SweepRemoval` model the self-mailbox sweep fates (`Keep` /
  `Remove` / `Forward`) pid-agnostically. Done.
- [x] ADR 0005 7-item release-readiness checklist.

The `Mailbox` struct, its save-pointer optimisation, its 15 constructed-input
unit tests, and its differential oracle were validated here through v0.5 and
moved to `dreamvm-process`'s `Inbox` at v0.6 along with the queue; coverage now
lives there (`signal_message_arrival_order`, `signal_drain`, the conformance
signal tier) plus the `dreamvm-process` inbox unit tests.

## Runtime stance

Sans-io. Pure value types. No async, no I/O, no `tokio`. Per ADR 0002, layer-5
crates are foundation tier.

## Dependencies

- `dreamvm-term` (path dep: `{ path = "../dreamvm-term" }`). `Term` is the
  message currency carried by `RecvResult::Consumed` and `SweepRemoval`.
