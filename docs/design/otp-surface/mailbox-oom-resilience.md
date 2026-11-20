# Mailbox memory and queue limits

Status: Current.

DREAM follows OTP's mailbox contribution to `max_heap_size`. Like OTP, it puts
no limit on the number of queued messages or in-transit signals.

## OTP behavior

OTP does not impose a message-count limit on a process mailbox. Its default
`message_queue_data` mode is `on_heap`; those messages participate in process
heap accounting and can therefore contribute to a `max_heap_size` action. In
`off_heap` mode, message fragments do not participate in that heap-size check.
A process with no configured `max_heap_size` can grow either kind of mailbox
until the node exhausts memory.

The relevant OTP 29 implementation is in:

- `erts/emulator/beam/erl_message.c`, which chooses on-heap or fragment-backed
  message storage;
- `erts/emulator/beam/erl_gc.c`, which folds on-heap message data into the
  collection size and applies `max_heap_size`;
- `erts/emulator/beam/erl_proc_sig_queue.h`, which implements the
  `long_message_queue` system-monitor watermark.

The watermark is an observation, not a cap.

## DREAM's default

Mailbox length is unbounded, as it is in OTP.

The `max_heap_size` settings surface follows OTP. `process_flag/2`,
`spawn_opt/2`, and `system_flag/2` accept an integer or a map with a mandatory
`size` and optional boolean `kill`, `error_logger`, and
`include_shared_binaries`. Omitted flags come from the system default, and
unknown map keys are ignored (`erl_gc.c::erts_max_heap_size`). A nonzero size
below the process, spawn, or system `min_heap_size` is a `badarg`. The
settings read back as OTP's four-key map from `process_flag/2`,
`process_info/2` (`max_heap_size` and `garbage_collection`), and
`system_info(max_heap_size)`. `system_flag(max_heap_size, _)` sets the default
that new processes start from. A breach with `kill` set exits the process with
`killed`. With `error_logger` set, it also sends the system logger OTP's
`maximum heap size reached` event, with OTP's format string, argument list,
and `#{error_logger => #{emulator => true, tag => error}, gl, pid, time}`
metadata. The report's stacktrace is empty and its sizes are DREAM's.

The size a breach compares is the young block (at least the next heap size
that holds live young data and the stack) plus the old generation. With
`include_shared_binaries` it adds the off-heap binary sizes, in words. The
check runs where an allocation would collect the heap, not after every
allocation. A process can therefore pass the limit by more than OTP allows
before it is killed.

`message_queue_data` is recorded per process from `process_flag/2` and
`spawn_opt/2`, and `process_info/2` reads it back for any process.
`system_info(message_queue_data)` answers `on_heap`, OTP's default. Receive
order and selective receive are the same in both modes. DREAM keeps every
queued message on the receiver's heap in either mode, so an `off_heap` mailbox
still counts toward `max_heap_size`. OTP excludes off-heap message fragments.
The [parity register](../../reference/otp-parity-gaps.md) tracks this gap and
the remaining accounting differences.

The scheduler owns this accounting and runtime policy. `dreamvm-core-actor`'s
`MailboxQueue` owns message storage and receive order.

## Queue-length caps

DREAM has no message-count or signal-count cap. A count cap would be an opt-in
DREAM extension: every positive default changes the behaviour of some valid
OTP workload. It is recorded as triggered work in
[the backlog](../../process/backlog.md) for an embedder that needs bounded
mailboxes. On-heap byte growth is covered by `max_heap_size`; sender
backpressure remains an application protocol concern, matching OTP's normal
`!` semantics.

## Verification

- `dream_max_heap_size_flag_diff` compares the settings surface with pinned
  OTP: option parsing and `badarg` rules for `process_flag/2`, `spawn_opt/2`,
  and `system_flag/2`; what `process_info/2` and `system_info/1` read back;
  the `killed` exit reason; `message_queue_data`; and the report's shape.
- `off_heap_mailbox_matches_pinned_otp` (in
  `dream_receive_mailbox_order_diff`) checks selective receive and
  `process_info(Pid, message_queue_data)` on an `off_heap` mailbox.
- `dream_max_heap_size_mailbox_diff` and `dream_max_heap_size_policy_diff`
  compare kill points under mailbox floods, retained data, and allocation
  churn with OTP's exact heap accounting. They do not yet pass on the current
  runtime; see the parity register.
