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

Mailbox length is unbounded, as it is in OTP. OTP's `max_heap_size` check charges young usage (queued on-heap
message words counted once, per `erl_gc.c::young_gen_usage`) plus the
prospective new heap block the collection would allocate, so C BEAM kills a
mailbox-flooded process once roughly twice its queued words exceed the limit.
DREAM matches that observable independently of its physical mailbox
representation. The default arena homes on-heap messages in the receiver's
young region and adds a structural inbox walk as the prospective-block
surrogate, landing within one message of C BEAM's kill point (locked by the
`dream_max_heap_size_mailbox_diff` differential). Its detached off-heap
fragments contribute zero. The selected runtime instead stores both modes in
one RegionSet representation. After collection it subtracts the direct graph
words and refcounted-binary payload reachable exclusively from the verified
queued-message and live sequence-trace-label roots. A graph also reached from
an ordinary process root remains charged. Physical capacity still retains the
uniform graph, while parallel semantic limits exclude the off-heap mailbox.
Thus the mailbox itself supplies no `max_heap_size` backstop in off-heap mode
in either VM. A breach follows the process flag's `kill` and `error_logger`
settings and uses OTP's `killed` exit reason when it terminates the process.

The scheduler owns this accounting and runtime policy;
`dreamvm-process::Inbox` owns message storage and receive order.

## Queue-length caps

DREAM has no message-count or signal-count cap. A count cap would be an opt-in
DREAM extension: every positive default changes the behaviour of some valid
OTP workload. It is recorded as triggered work in
[the backlog](../../process/backlog.md) for an embedder that needs bounded
mailboxes. On-heap byte growth is covered by `max_heap_size`; sender
backpressure remains an application protocol concern, matching OTP's normal
`!` semantics.

## Verification

Four selected real-fixture tests pin the representation-neutral boundary:

- `max_heap_size_on_heap_mailbox_flood_is_killed` proves that an on-heap flood
  reaches the configured kill action;
- `max_heap_size_off_heap_mailbox_flood_survives` proves that the same queued
  payload is excluded in off-heap mode;
- `selected_off_heap_mailbox_semantic_reservation_ignores_physical_storage`
  proves that the next allocation reservation uses semantic rather than
  RegionSet physical capacity; and
- `selected_off_heap_mailbox_shared_binary_is_excluded_from_max_heap` proves
  that `include_shared_binaries` does not re-charge binary payload reachable
  exclusively from the off-heap mailbox.
