# Observing native processes

Native Rust processes are ordinary BEAM processes for messaging, links,
monitors, supervision, and tracing. Start with the usual BEAM tools. Use the
`dreamvm` module when you need information that has no OTP equivalent, such as
the Rust process home or the build manifest.

The examples on this page use Erlang syntax. Elixir code can call the same
functions as `:erlang.process_info/2`, `:sys.get_state/1`, and
`:dreamvm.native_info/1`.

## Read the BEAM process view

`process_info/2` works for native pids because every native process has a
mailbox and an exact resident entry in its scheduler's Store:

```erlang
process_info(Pid, [
    status,
    message_queue_len,
    links,
    monitors,
    monitored_by,
    initial_call,
    reductions,
    memory
]).
```

These fields describe the BEAM-visible process. In particular, `memory`,
`heap_size`, and `stack_size` cover VM-managed storage. They do not include
memory owned by the Rust service, its async task, or its OS thread.

The `min_heap_size` option to `spawn_opt` is floored by the VM minimum and
rounded up to a supported heap size. `garbage_collection` reports this effective
minimum. The minimum controls sizing; physical capacity may be reserved later.

A BEAM process inspecting itself with `process_info(self(), Items)` reads its
current state within the current reduction budget. Both `process_info/1` and
`process_info/2` capture the requested values before charging the query's item
work. Repeated atom keys in a list share one item charge; repeated dictionary
lookups each perform their own work.

A foreign query may wait for its target through an ordinary reference reply.
Its caller executes the actual selective receive helper, including its normal
fetch, entry and Return work. Existing mailbox messages remain unread. As in
OTP, an implicit query receive resets the BEAM save pointer when it consumes
the reply; hand-written bytecode that resumes an outer receive uses that
current cursor. Target signal-service accounting remains a separate runtime
boundary; caller receive accounting does not establish target billing parity.

`reductions` includes BEAM call entry and completed body work. Dictionary
operations add no fixed body surcharge. Their entry follows the actual call
route: an ordinary direct light BIF pays its entry, while a heavy BIF or an
indirect BIF export call does not. Allocation and GC work remain visible.
Resident lexical comparison and hash traversal can spend a process's
scheduling budget without increasing this public counter. A wider nested
key can therefore take more runtime slices while the operation's authored
reduction cost stays the same. Local sends can add reductions for copying a
message to the receiver. Ordinary on-heap self sends share the message instead,
including when ordinary send tracing is enabled. Trace work and message copy
work are accounted separately. Other yielding BIF semantic paths retain their
current accounting.

`binary_to_term/1,2` adds codec work for the decoded structure and payload.
Unaligned input also adds copying work; compressed input adds produced
inflation bytes. Private runtime slices do not each add a codec charge.
A sizing error retains preparation and prior logical traps but adds no charge
for its unfinished sizing invocation. Call entry and any collection remain
visible separately.

`erts_internal:term_to_string/2` and `erlang:display/1` each pay their
ordinary call entry. Their bounded diagnostic rendering, map-key ordering,
and output construction do not add reductions. They can still yield while
working on a large term.

The bounded option scan in `prim_tty:tty_init/2` spends scheduling work
without adding reductions. A large options map can therefore require more
slices without changing the call's public receipt.

The equality operators `==`, `/=`, `=:=`, and `=/=` add no reductions for
traversing compound values. Their guards also add no traversal charge.
Ordinary call and return charges still apply, so comparing wider equal
values does not increase the equality operation's reduction count.

A native process has no useful BEAM instruction pointer while its Rust body is
running, so `current_function` may be `undefined`. A plain native body starts
with an empty process dictionary. Hosted services and supervisors have their
startup `$ancestors` and `$initial_call` metadata; BEAM calls in the original
process can also update its dictionary. These fields describe process state,
not a Rust stack or Rust heap profiler.

`process_info/2` returns `undefined` after the process exits, as it does for any
other pid.
For self queries, each distinct atom key contributes one reduction to the
request. Repeating an atom key in a list reuses that result; each
`{dictionary, Key}` tuple is evaluated and charged separately. An empty key
list adds no item charge. Collection-valued items add work according to the
number of returned entries. Sensitive message and dictionary results omit
that collection work. Memory observations also account for inspecting the
message queue. Exact reduction accounting for foreign queries remains
unsupported; their value and ordering behavior is preserved.

To inspect the current BEAM call stack of another local process, use
`process_info(Pid, current_stacktrace)`. Its frame limit is the VM-wide
`backtrace_depth` setting, including zero for an empty stacktrace:

```erlang
PreviousDepth = erlang:system_flag(backtrace_depth, 2),
try process_info(Pid, current_stacktrace)
after erlang:system_flag(backtrace_depth, PreviousDepth)
end.
```

This captures the target's BEAM continuation, not its Rust stack. A native
body without an active BEAM continuation does not fabricate BEAM frames.

To retain recent BEAM calls and message events in another local process, enable
its call history:

```erlang
PreviousDepth = process_flag(Pid, save_calls, 16),
process_info(Pid, last_calls).
```

`process_flag/3` accepts only `save_calls`, with a depth from zero through
10000. It returns the previous depth and replaces the history buffer; zero
disables recording. The target processes the change in signal order. An
invalid flag, depth, or nonlocal or exited target raises `badarg`.

`last_calls` returns the retained entries from oldest to newest: `{Module,
Function, Arity}` tuples and the atoms `send`, `'receive'`, and `timeout`.
Accepted sends are recorded even when the destination is already gone; refused
`noconnect` or `nosuspend` sends add no send event. Receive entries mean matched
mailbox removal, and timeout entries mean the timeout branch actually ran.
Setting `sensitive` freezes the existing history until sensitivity is disabled.
This history does not represent the Rust body's stack.

Enabling history in the current process takes effect at its next execution
checkpoint. A first exported BEAM call can select its entry before that
checkpoint and be absent from the history; light BIF calls, sends and receive
scans reach the checkpoint before their recorded entry. Static apply and yield
instructions do not add an outer MFA, while dynamically calling those exports
records the actual named call.

## Read the native process view

`dreamvm:native_info/0` enumerates native pids in pages:

```erlang
{Page, Continuation} = dreamvm:native_info().
%% Page = [{Pid, Type}, ...]
```

Each page contains at most 256 entries. `Continuation` is
`'$end_of_natives'` when the walk is complete. Otherwise pass the opaque value
back to `native_info/1`:

```erlang
{NextPage, NextContinuation} = dreamvm:native_info(Continuation).
```

The enumeration is live rather than snapshot-based. Each continuation reads
current resident state again. If native processes start or stop during a
multi-page walk, restart the walk when an exact current set matters.

Pass a pid to `native_info/1` for the native-only fields:

```erlang
#{
    type := Type,
    home := Home,
    crate := Crate,
    rust_memory := RustMemory,
    pending := Pending,
    resources := Resources,
    dangling_imports := DanglingImports,
    nif_interceptions := NifInterceptions
} = dreamvm:native_info(Pid).
```

The fields are:

| Field | Meaning |
| --- | --- |
| `type` | The registered native process type, or `fiber` for a fiber process. |
| `home` | `scheduler` for fibers; `host_runtime` for the other native homes. |
| `crate` | The DREAM tier crate and version, or `unknown` when the type is not recognized. This is not the application crate that defined the service. |
| `rust_memory` | `unknown`; DREAM does not attribute system-heap memory to individual processes yet. |
| `pending` | `none`, `trap`, or `await`, derived from the current park state. |
| `resources` | `unknown`; registered resources have host-process-wide label counts, not per-process attribution. |
| `dangling_imports` | Imports whose target disappeared after a module reload. This list is VM-wide. |
| `nif_interceptions` | NIF packages whose `load_nif/2` call DREAM observed. This list is VM-wide. |

A dead pid or an ordinary BEAM pid returns `undefined`. Any argument that is
neither a pid nor a continuation raises `badarg`.

`native_info/0` and continuation calls scan resident state. The result is
bounded, but the scan is O(number of processes). A pid lookup is O(1), plus
the small registered import and interception lists included in its result.

## Check resources, blocking work, and build provenance

`dreamvm:resource_info/0` returns the current number of live allocations for
every registered resource type in the linked executable:

```erlang
#{socket_handle := 12, parser_state := 0} = dreamvm:resource_info().

12 = dreamvm:resource_info(socket_handle).
undefined = dreamvm:resource_info(unregistered_type).
```

The type registry is fixed by the linked Rust binary. Types with no live
instances remain in the map with a count of zero. `resource_info/1` expects an
atom and raises `badarg` for other values. If separately linked Rust types use
the same resource name, their counts are added under that name.

The counts are shared by every DREAM VM in the host process. They are not
node-, VM-, or process-scoped: `Resource::new` can run before a VM starts, and
the same Rust handle can be retained independently of a VM or moved between
VM-bound owner registries. A closed allocation remains counted until its last
typed or erased handle is dropped. Use this surface to watch host-process-wide
allocation leaks; it cannot attribute a resource to one VM or BEAM process.

`dreamvm:blocking_pool_info/0` reports the OS threads the VM's thread-home
processes hold:

```erlang
#{in_flight := InFlight, pool_size := PoolSize} =
    dreamvm:blocking_pool_info().
```

Work that may block an OS thread runs in a thread-home process, and each one
holds a permit of the VM's thread pool until its body returns. `in_flight` is
the number of permits in use and `pool_size` is the pool's ceiling (the
`thread_ceiling` setting), so `in_flight == pool_size` means the next thread-home
spawn is refused or waits. Async tasks, fibers and BEAM processes take no
permit. `pool_size` is `unknown` and `in_flight` is `0` when no host runtime
serves the VM, because such a VM has no thread homes.

`dreamvm:build_info/0` identifies the inputs to an executable assembled by
`dreamvm build`:

```erlang
Info = dreamvm:build_info(),
#{
    generated := Generated,
    runtime_profile := RuntimeProfile,
    manifest_sha256 := ManifestHash,
    lockfile_sha256 := LockfileHash,
    application_bundle_sha256 := BundleHash,
    applications := Applications,
    natives := NativeCrates
} = Info.
```

An assembled executable reports `generated => true` and uses binaries for
profiles, names, versions, and hashes. A normal workspace binary reports
`generated => false`, `undefined` for unavailable provenance fields, and empty
application and native lists. Each native entry also carries the exact
`rustler_shim` boolean selected by the assembly manifest. Use
`dreamvm inspect rustler-compatibility` when you want that choice correlated
with the Rustler modules, NIFs, and resources linked into the executable. See
[Building mixed-language
applications](assembly.md) for the manifest and bundle formats.

## Expose typed service state

Return an immutable `OwnedTerm` from `TypedGenServer::inspect_state`:

```rust
use dreamvm_native::prelude::*;

struct Counter {
    diagnostic_state: OwnedTerm,
}

impl TypedGenServer for Counter {
    // ... protocol associated types ...

    fn inspect_state(&self) -> Option<OwnedTerm> {
        Some(self.diagnostic_state.clone())
    }
}
```

The snapshot must belong to the service's VM. Retain an owned evaluation or
message result, and refresh it alongside state changes. Choose diagnostic
fields explicitly: omit secrets or substitute `'$redacted'` when constructing
the snapshot. The runtime does not automatically render or redact Rust fields.
For a snapshot containing `count` and a redacted `access_token`:

From BEAM code:

```erlang
#{count := Count, access_token := '$redacted'} =
    dreamvm_native:get_state(CounterPid).
```

If a typed service does not opt in through `inspect_state`, its state is
`'$opaque'`. The wrapper uses the same system-message transport as
`sys:get_state/1`, but is friendlier to diagnostic callers:

- a reply returns the state directly;
- no reply within five seconds returns `'$busy'`;
- a process that is gone, or exits during the query, returns `undefined`.

Use `dreamvm_native:get_state(Pid, Timeout)` to supply a non-negative timeout
in milliseconds or `infinity`. Invalid arguments raise `badarg`. The call uses
a short-lived reply alias, so a reply that arrives after a timeout is dropped
instead of being left in the caller's mailbox. `sys:get_state/1` remains
available when OTP's exit-on-timeout behavior is desired.

Calling either arity on the caller itself exits with
`{calling_self, {dreamvm_native, get_state, Args}}`, where `Args` is the exact
original argument list. A reply that wins against a simultaneous process exit
is returned; an exit that wins returns `undefined`. Messages unrelated to the
request retain their mailbox order across the wait.

## Pause and inspect a hosted service

Typed and raw `ServiceSpec` services support `sys:suspend/2`, `sys:resume/2`
and `sys:get_status/2`:

```erlang
try
    ok = sys:suspend(ServicePid, 2000),
    {status, ServicePid, {module, dreamvm_native_service},
     [Dictionary, suspended, Parent, [], State]} =
        sys:get_status(ServicePid, 2000)
after
    sys:resume(ServicePid, 2000)
end.
```

`Dictionary` is the actual process dictionary. `Parent` is the original
admitting parent PID, or `undefined` for a root service; it is independent of
registered names in `$ancestors`. `State` is the typed service's
`inspect_state` value, or `'$opaque'` when it has no inspector. The default raw
status is also `'$opaque'`. The module descriptor identifies native diagnostic
output and does not name a callable Erlang callback module. The debug list is
empty.

Suspension takes effect between serialized callbacks, after an active callback
and any applied BEAM child complete. A deferred reply can remain pending across
suspend and resume. Ordinary call, cast and info messages stay in the original
mailbox while system requests continue to be serviced. Termination, including
the original parent's exit, can still stop the service. Unrelated trapped link
exits remain queued with ordinary mail. The status mode is `running` or
`suspended`; it is distinct from `process_info(Pid, status)` scheduling state.

Repeated suspend and resume are idempotent. A relative callback receive timeout
is paused during suspension and starts its full interval again on resume.
These operations keep the same service PID and Rust state. They do not apply
to arbitrary Async, Thread or Fiber bodies with their own receive loops.

Raw `handle_sys` runs on the same serialized boundary. Its explicit replies and
returned state are retained, including custom `GetState` and `GetStatus`
replies. Returning `SysReply::Ignore` lets the built-in suspend, resume and
status behavior run. Suspend and resume always change the driver's mode,
including when the raw hook supplies its own reply.

Use `try`/`after` to resume after inspection, as shown in the
[supervision guide](../../guides/supervision.md#pause-a-hosted-service-for-inspection).
A timed-out system request can still be queued or take effect later; timeout
does not revoke it.

## Trace messages across the boundary

Receive tracing works across every public native process home:

```erlang
1 = erlang:trace(NativePid, true, [
    'receive',
    {tracer, TracerPid}
]).
```

Receive events have the ordinary shape:

```erlang
{trace, NativePid, 'receive', Message}
```

For native process homes, the receive event is emitted when the message
becomes visible in the mailbox, before it crosses to the async task, thread,
fiber, or typed gen server. A message skipped by selective receive is therefore
traced once when it arrives, not again when it is later selected. Sequential
trace tokens are applied when the matched message is removed.
The receive event is published before the native body can remove that message
or resume with it. A temporary trace-publication delay leaves the message
unread until tracing completes.

Send tracing is attached to the sender, not the destination. A traced BEAM
sender reports the ordinary event when it sends to a native pid:

```erlang
1 = erlang:trace(BeamSenderPid, true, [send, {tracer, TracerPid}]).
%% {trace, BeamSenderPid, send, Message, NativePid}
```

The same event is emitted when a traced fiber, async process, thread process,
or hosted service sends through the native effect boundary. `From` is that
process's real pid, and `To` retains the destination form used by the send: pid,
registered name, `{Name, Node}`, or alias. The event is queued before the
payload is routed, matching the bytecode send path.

DREAM does not yet emit a separate Rust/BEAM boundary event or provide mixed
Rust and BEAM stack traces. Message tracing shows the shared process boundary;
it does not profile time spent inside a Rust callback or offload.

## Query from Rust

An off-VM Rust caller can invoke the same BEAM functions through `Node::eval`.
Use `OwnedTerm` when the result is intentionally open-ended:

```rust
use std::time::Duration;
use dreamvm_native::prelude::*;

let lens: OwnedTerm = node
    .eval(
        "dreamvm",
        "native_info",
        std::slice::from_ref(&process),
        Duration::from_secs(2),
    )
    .await?;
```

For common reads, stay in typed Rust:

```rust
let Some(summary) = process.summary().await? else {
    // The process exited before the scheduler handled the query.
    return Ok(());
};

println!("mailbox depth: {}", summary.message_queue_len);

let memory = node.memory_stats().await?;
println!("process heap words: {}", memory.total_heap_words);
```

These async methods ask the owning scheduler for a point-in-time value.
`ProcessHandle::summary_blocking` and `Node::memory_stats_blocking` follow the
same blocking-context contract as the rest of the Rust SDK. A process handle
always queries the VM that created it; use `Node::try_assume_pid_scope` when all you
have is a raw pid. The memory totals cover VM-managed process heaps and
mailboxes, not Rust allocations, ETS storage, or binary carriers.

For how Rust panics and BEAM exits appear to linked processes and monitors, see
[Failures, exits, and cancellation](lifecycle.md).
