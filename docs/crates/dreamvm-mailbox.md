# dreamvm-mailbox

Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

## Purpose

`dreamvm-mailbox` defines the values shared by DREAM's selective-receive and
self-mailbox-sweep code:

- `RecvResult` says whether a receive scan consumed a message or found no
  match.
- `SweepAction<F>` chooses whether a sweep keeps, removes, or forwards a
  message.
- `SweepRemoval<F>` carries a removed term and the action chosen for it.

The crate is pid-agnostic. `dreamvm-process` supplies `erly_symbols::Pid` as
the forwarding target and sends forwarded terms through the regular delivery
path.

## Contract

The queue lives in `dreamvm-process::Inbox`, not here. It keeps messages and
signals in arrival order and owns the selective-receive save pointer. A receive
scan skips signals, leaves non-matching messages where they are, and removes
only the first matching message. `RecvResult::NoMatch` reports the scan result;
the caller decides whether that means waiting for a new message or taking an
immediate timeout path.

A sweep is a synchronous pass over the running process's own inbox. It visits
messages in receive order, does not expose signals to the predicate, and
preserves the relative order of every kept message and signal. Removed results
are returned in receive order. A `Forward` result is only a routing request:
the caller must use the normal send path so term ownership and scheduler
routing stay correct. The current production consumer is `inet` controlling-
process handoff, which forwards buffered socket messages to the new owner.

The value crate does not impose a mailbox limit. DREAM's optional
`[resilience] max_message_queue_len` limit is scheduler policy and defaults to
off, preserving OTP's unbounded message-count behavior. On-heap mailbox terms
participate in `max_heap_size` accounting; off-heap mailbox fragments do not,
matching OTP. See [mailbox OOM resilience](../design/otp-surface/mailbox-oom-resilience.md)
for the operator-facing behavior and compatibility boundary.

## Boundaries

- Queue storage, signal interleaving, receive cursors, GC roots, and message
  residency belong to `dreamvm-process`.
- Pid lookup, delivery, suspension, wakeup, and capacity policy belong to the
  process runtime and scheduler.
- ETF encoding and decoding belong to `erly-etf` and `dreamvm-etf`.
- This crate has no async runtime or I/O dependency, following ADR 0002.

## Verification

`dreamvm-process` tests receive order, save-pointer behavior, interleaved
signals, sweeps, forwarding, and GC root traversal. Scheduler integration tests
cover `max_heap_size`, the opt-in mailbox cap, and the cap-off OTP-compatible
path. The BEAM-ordering differential oracle (`gen-process-oracle`, real `.beam`
execution) lives in `dreamvm-process`, which owns the queue and the
selective-receive behavior this value crate is shared across.

OTP's receive-queue mechanics live in
`erts/emulator/beam/erl_proc_sig_queue.h` and the `loop_rec`,
`remove_message`, `loop_rec_end`, and `timeout` instructions in
`erts/emulator/beam/emu/msg_instrs.tab`.
