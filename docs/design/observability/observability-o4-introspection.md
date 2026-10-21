# Process introspection

Status: Current.

DREAM exposes process state without sharing an interpreter across scheduler
threads or stopping the VM. A scheduler reads the process records it owns. When
an observation needs live interpreter state, the target's owner takes the
snapshot and returns it through an internal request/reply path.

This design supports three related BEAM surfaces:

- `erlang:process_info/1,2`, including cross-process execution-state keys and
  the list form
- `erlang:check_process_code/2`, `code:soft_purge/1`, and `code:purge/1`
- the trace match-spec forms `{caller}` and `{process_dump}`

The Rust `Node` and `ProcessHandle` summary APIs use scheduler queries for
process-record and VM-wide metrics. They do not expose another process's live
interpreter frames.

## Ownership

Each scheduler owns one `ProcessState` and one `ResidentStore`. The Store keeps
mailbox, heap, link, monitor, and accounting state in `Process` together with
the resident's scheduling membership and execution kind. A BEAM resident's
live execution state is its Store-owned `Task<ProcessImpl>`: the current
instruction pointer, return stack, Y-stack watermark, catch stack, and process
dictionary.

That split determines where an observation is answered:

- Process-record values are read by the target's owning scheduler while the
  target is parked.
- Execution-state values are built from the target's `ProcessImpl`, either at
  the start of its next dispatch slot or from the scheduler-owned saved task
  when the target cannot enter a slot.
- A process reading its own execution state uses the same builders directly in
  the interpreter.

No scheduler reads a sibling scheduler's resident store or interpreter state.
The requesting scheduler never blocks while it waits.

## Request and reply lifecycle

Cross-process observations use a correlated internal request. The reply is not
placed in the requester's Erlang mailbox, so observation cannot consume or
reorder application messages.

1. The BIF classifies the requested key. A value available from the local
   process record is returned directly. A sibling-owned value or an
   execution-state value starts an introspection request.
2. The requester creates a reference and a one-shot reply cell, then traps. For
   a sibling target it also registers the cell under that reference and routes
   the request to the target's current scheduler.
3. The target's scheduler validates that the process can still accept work.
   Process-record-only requests are answered immediately. Other requests are
   parked on the target and published as pending work.
4. A runnable or waiting target serves parked requests before it executes more
   user code. A trapped, suspended, or hibernated target is read from its saved
   task state at the scheduler boundary. A native or placeholder process with
   no BEAM task receives the documented frame-less values.
5. The target detaches the result from its heap before delivery. A co-resident
   requester receives it through the one-shot cell. A sibling requester
   receives an internal reply signal; its scheduler fills the registered cell
   and wakes the trapped process.
6. The trap resumes with the BIF result.

The request follows the residency protocol used by other PID-scoped scheduler
operations. A request that races a handoff is routed to the resolved owner or
retried after local admission changes. Once a request is accepted, the target
is not migratable until it has answered. The trapped requester is also pinned
because trap futures remain scheduler-owned. This keeps reply cells and saved
task state on their expected schedulers without adding shared mutable state.

At one scheduler the same protocol takes a shorter path: the request is parked
directly and the target fills the caller's reply cell. The observable result is
the same at every scheduler count.

## Observed values

`process_info/2` divides its keys by the state that owns them.

| Source | Keys and forms | Notes |
| --- | --- | --- |
| Live execution snapshot | `current_stacktrace`, `current_function`, `current_location`, `backtrace`, `stack_size`, `catchlevel`, `dictionary`, `{dictionary, Key}`, `label`, `garbage_collection_info` | The self and cross-process paths share the execution-state builders. |
| Process record | `status`, `messages`, `message_queue_len`, `links`, `monitors`, `reductions`, heap and memory values, and the other process-record keys | A sibling request is resolved by the target's scheduler. Values that describe scheduling state are read while the target is parked. |
| Ordered list | `process_info(Pid, [Key, ...])` | The request preserves key order. Process-record entries are resolved while the target is parked; execution entries are taken before the target resumes user code. Entries always use `{Key, Value}` form. |

Self-observation includes reductions already spent in the current slot. A
cross-process reduction count comes from the target's folded process counter,
as it does at a scheduler boundary.

Hibernation has a specific observable shape. A hibernated process reports
`{erlang, hibernate, 3}` for `current_function`, the corresponding four-element
MFA for `current_location`, and an empty `current_stacktrace`. Its dictionary is
preserved and its collapsed stack and catch depth report zero.

Some values are intentionally representation-aware:

- `current_location` and stacktrace entries currently carry an empty location
  list where DREAM has no source-location metadata.
- `backtrace` is a human-readable `Module:Function/Arity` dump. Its useful
  contract is the live frame content, not byte-for-byte equality with OTP's
  allocator- and layout-flavoured dump.
- `garbage_collection_info` follows OTP's key order and integer shapes. Values
  that depend on allocator details use DREAM's heap accounting; unsupported
  binary-vheap and message-buffer counters use the approximations documented by
  `GcInfoSnapshot`. The `garbage_collection` trace events build their `Info`
  from the same builder with `{wordsize, _}` prepended, exactly as OTP's
  `trace_gc` calls `erts_process_gc_info`, so the two paths cannot report
  different facts about one heap. `wordsize` itself is not a heap counter: OTP
  passes the triggering allocation's word `need` on a start event and the words
  reclaimed on an end event, and DREAM does the same.
- `stack_size` is DREAM's logical live Y-stack watermark, the counterpart of
  OTP's used stack-word count.

## Processes that cannot enter a dispatch slot

Introspection must not depend on a target becoming runnable. A process can be
parked indefinitely in an async BIF, suspended, or hibernated, and native
processes do not have a `ProcessImpl` at all.

The owning scheduler therefore serves off-slot requests from the saved task.
It builds the same execution snapshot without mutating the resume state. A
task-less process uses frame-less results such as `undefined` for the current
function, `[]` for the stacktrace and dictionary, zero for stack and catch
depth, and an empty backtrace binary. This makes tools that walk every process
safe to use even when the VM contains Rust-native or bootstrap processes.

## Process-code scans and purge

`check_process_code` asks whether a process has a live execution pointer into
the old generation of a module. DREAM compares module-generation identity, not
only the module name. The scan covers the running module, a redirected dispatch
module, and cross-module return frames. Saved tasks are scanned by their owning
scheduler, including tasks parked in a trapping BIF.

Purge builds on the same request/reply transport:

1. The coordinator snapshots the VM's live PID set and sends a frame-scan
   request to every other process. It scans its own frames directly and traps
   until all accepted requests resolve.
2. `soft_purge` keeps the old generation and returns `false` if any live frame
   refers to it. Otherwise it removes the old generation and returns `true`.
3. Hard purge sends untrappable exits to matching processes in batches of at
   most ten. It waits for each batch to leave the live set before continuing,
   removes old code after all non-caller victims are gone, and kills the caller
   last when necessary.

The scan charges reductions to the process whose frames are inspected. Purge
never blocks a scheduler thread and does not need a stop-the-world phase.

## Trace match-spec context

`{caller}` and `{process_dump}` do not use cross-process introspection. A call
trace already runs where the traced process's current frame and return stack are
available. The interpreter resolves the caller MFA and builds the process dump
there, then passes both values to the trace match-spec evaluator.

`{caller}` reports the frame a tail call did not consume. OTP reads the word on
top of the traced process's stack rather than its running position, so the
calling function is reported only when it still has a frame. A tail call has
already removed its own frame, and the reported caller is then the nearest
ancestor whose frame survives: a stacked tail chain collapses to the last
function that made a non-tail call, and a tail call issued by a process entry
point reports `undefined`. The interpreter therefore reads its running position
for a non-tail call and walks the return-frame stack for a tail call, skipping
frames whose resume point names no function so that the synthetic tail-call
return-trace frame stays invisible, as OTP's own return-trace continuation does.

`{process_dump}` shares the backtrace formatter with
`process_info(Pid, backtrace)`. Both forms are legal only in the trace dialect;
ordinary ETS match specifications reject them.

## Failure semantics

Admission is the completion boundary. Once a target accepts a request, it must
either answer it or have exit cleanup answer it.

- A process that is absent or already exiting rejects new work.
  `process_info/2` receives `undefined`; a process-code scan receives `false`.
- If a target exits after accepting a request, cleanup drains every pending
  request and returns the same dead-target values. A trapped requester cannot
  be left waiting on an abandoned cell.
- If the requester exits first, a later reply has no registered waiter and is
  discarded.
- Results crossing a process or scheduler boundary are detached from the
  target's heap before it can collect that heap.
- Invalid public arguments keep the BIF's ordinary OTP-compatible error
  semantics. Internal routing failures do not turn malformed or stale input
  into VM panics.

## Verification

The implementation is covered at each boundary:

- `dreamvm-resources/tests/loom_introspect_reply.rs` exercises the one-shot
  reply cell under concurrent delivery and polling.
- `dreamvm-process` tests pin request admission, migration eligibility, and
  exit cleanup.
- `dreamvm-sched/tests/process_info_cross_oracle.rs` compares the execution
  keys and ordered list form with the pinned OTP toolchain.
- `dreamvm-sched/tests/process_info_blocked_states_oracle.rs` covers waiting,
  trapped, suspended, hibernated, and task-less targets.
- `dreamvm-sched/tests/cross_sched_process_info_resume.rs` covers request and
  reply routing between scheduler owners.
- `dreamvm-sched/tests/purge_live_frame_oracle.rs` and
  `cross_sched_purge_live_frame.rs` cover old-generation frame detection and
  purge across scheduler boundaries.
- `dreamvm-sched/tests/trace_matchspec_oracle.rs` covers `{caller}` and
  `{process_dump}` against real BEAM code.

Run the focused scheduler tests while changing this protocol, then run
`just gate`. Changes to BEAM-visible terms or failure behavior also require the
relevant differential oracle against the `mise.toml`-pinned OTP version.

## References

- [BEAM observability surface](beam-observability-surface.md)
- [Multi-scheduler runtime](../scheduler/multi-scheduler-runtime.md)
- [ADR 0014: multi-scheduler runtime](../../decisions/0014-multi-scheduler-runtime.md)
- [ADR 0016: BEAM observability surface](../../decisions/0016-beam-observability-surface.md)
- [Process crate scope](../../crates/dreamvm-process.md)
- [Scheduler crate scope](../../crates/dreamvm-sched.md)
- [Trace crate scope](../../crates/dreamvm-trace.md)
- [BEAM compatibility](../../stewardship/beam-compatibility.md)
- [Resilience](../../stewardship/resilience.md)

The matching OTP implementation is in
`erts/emulator/beam/erl_bif_info.c` (`process_info_bif`),
`erts/emulator/beam/erl_proc_sig_queue.c`
(`erts_proc_sig_send_process_info_request` and the process-info signal
handler), `erts/emulator/beam/beam_bif_load.c` (`check_process_code`), and
`erts/preloaded/src/erts_code_purger.erl`.
