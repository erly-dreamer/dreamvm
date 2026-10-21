# Mailbox memory and queue limits

Status: Current.

DREAM follows OTP's mailbox contribution to `max_heap_size` by default.
Operators may also enable a DREAM-specific message-count limit when keeping the
VM alive is more important than allowing an individual mailbox to grow without
bound.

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

With no DREAM-specific cap configured, mailbox length is unbounded just as it
is in OTP. OTP's `max_heap_size` check charges young usage (queued on-heap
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

## Optional hard cap

An application can set a VM-wide message-count cap in `dream.toml`:

```toml
[resilience]
max_message_queue_len = 100_000
```

An absent value or `0` disables the cap. Any positive value `N` arms it. When
a process's pending-message count reaches `N`, DREAM terminates that process
at its next scheduler boundary with the trappable reason
`{message_queue_overflow, N}`. Normal process teardown handles links,
monitors, ports, ETS tables, and other owned resources.

DREAM does not drop or reorder messages to enforce the limit, and it does not
punish the sender. Those choices preserve mailbox ordering and keep failure in
the BEAM process model. The distinct exit reason also prevents an operator
from mistaking the DREAM-only cap for an OTP `max_heap_size` action.

The cap defaults to off because every positive default would change the
behavior of some valid OTP workload. Configuring it is an explicit resilience
choice, not an OTP compatibility setting.

## Policy boundary

Sibling scheduler tables share one live, checked pending-work-default store for
the VM; separate VMs receive separate stores. `SpawnOpts` may carry process-local
pending-message or pending-signal constraints. Effective policy takes the
tighter finite value at each level, so a local value can never exempt a process
from the VM bound. This algebra also keeps spawn admission independent of live
default changes. Processes without local constraints inherit the VM policy
without allocating rare state.

`ProcessSummary::message_queue_len` retains BEAM's meaning: messages currently
in the inner mailbox. `pending_message_count` is the resilience view. It also
includes cross-scheduler staging and messages forwarded to async, thread,
gen_server, supervisor, and runtime-host channels until the receiving body
takes them. `pending_signal_count` applies the same rule before signals are
folded or handled. Bytecode processes and every native process home enforce
their effective limits against these complete counts.

A message-count cap is useful for both on-heap and off-heap queues, but it is
not a byte limit. On-heap byte growth is covered by `max_heap_size`; an
off-heap byte cap would be a separate DREAM extension and needs its own user
contract before implementation. Sender backpressure remains an application
protocol concern, matching OTP's normal `!` semantics.

## Verification

The scheduler integration suite covers these behaviors:

- a configured cap terminates the owner with
  `{message_queue_overflow, N}`;
- a disabled cap matches the pinned OTP result for the same flood;
- a queue below the cap preserves FIFO and selective-receive behavior;
- async and thread bridges remain visible after the VM inbox has drained;
- a supervised replacement starts with fresh generation-local accounting;
- the same typed overflow reason is observed in BEAM-capable and native-only
  feature modes.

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

Configuration tests verify that absent and zero values disable the cap and
positive values reach the scheduler unchanged.
