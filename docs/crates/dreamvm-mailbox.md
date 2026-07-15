# dreamvm-mailbox

Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

## Purpose

`dreamvm-mailbox` defines the small set of value types exchanged by DREAM's
selective-receive and mailbox-sweep code:

- `RecvResult` tells the interpreter whether a receive consumed a message or
  must suspend.
- `SweepAction<F>` describes whether a self-mailbox sweep keeps, removes, or
  forwards a message.
- `SweepRemoval<F>` returns a removed message, its receive-order index, and its
  chosen action.

The crate is deliberately pid-agnostic. `SweepAction` is generic over its
forward target, and `dreamvm-process` supplies the canonical
`erly_symbols::Pid` type when routing a forwarded message.

## Ownership boundary

The queue is not owned here. `dreamvm-process::Inbox` owns the arrival-ordered
stream of messages and signals, the selective-receive cursor, the scan, and the
GC root walk. Keeping the result types one layer lower lets the interpreter and
process runtime share them without pulling process state into this crate.

On a receive scan, non-matching messages remain in place and only the first
match is removed. A miss returns `RecvResult::Suspend`; scheduling and wakeup
remain the caller's responsibility.

A sweep is synchronous and applies only to the running process's own inbox.
The current users are:

- demonitor-with-flush, which removes stale `DOWN` messages;
- `inet` controlling-process handoff, which forwards buffered socket messages
  through the normal process send path.

`SweepRemoval` values are returned in ascending receive-order index. The inbox
can therefore apply removals from the back without invalidating later indices.

## Invariants

- The crate contains values only: no queue, pid registry, scheduler, or I/O.
- A consumed term is returned by value; there is no side channel holding the
  matched message.
- A `Forward` action only identifies the intended target. The caller must use
  the regular send path so cross-process term ownership and scheduler routing
  remain correct.
- A sweep never mutates another process's inbox.

## Outside this crate

- Queue ordering, signal interleaving, selective-receive cursors, and inbox GC
  roots live in `dreamvm-process`.
- Pid lookup and message delivery live in `dreamvm-process` and
  `dreamvm-sched`.
- ETF encoding and decoding live in `erly-etf` and `dreamvm-etf`.
- Message heap ownership and detachment live in `dreamvm-gc` and
  `dreamvm-process`.
- Suspension, wakeup, mailbox capacity, and process memory limits are runtime
  policy above this layer.

## Verification

`dreamvm-process` owns the inbox tests and benchmarks. They cover receive
ordering, cursor behavior, interleaved signals, sweeping, forwarding, and GC
root traversal. Higher-level `pg` and `inet` tests exercise the two shipped
sweep consumers.

For OTP's receive-queue mechanics, see
`erts/emulator/beam/erl_proc_sig_queue.h` and the `loop_rec`,
`remove_message`, `loop_rec_end`, and `timeout` instructions in
`erts/emulator/beam/emu/msg_instrs.tab`.

## Runtime and dependencies

This is a sans-I/O foundation crate. It depends only on `dreamvm-term` and has
no async runtime or I/O dependency, following ADR 0002.
