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

A native process has no useful BEAM instruction pointer while its Rust body is
running, so `current_function` may be `undefined`. Native bodies have no BEAM
process dictionary, so `dictionary` reports an empty list. Treat these as
process-model answers, not a Rust stack or Rust heap profiler.

`process_info/2` returns `undefined` after the process exits, as it does for any
other pid.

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

`dreamvm:blocking_pool_info/0` reports DREAM work currently executing on Tokio
blocking-pool threads:

```erlang
#{in_flight := InFlight, pool_size := PoolSize} =
    dreamvm:blocking_pool_info().
```

`in_flight` does not include async socket waits or unrelated host tasks.
`pool_size` is an integer when DREAM configured the runtime and knows its
ceiling. It is `unknown` for a host-supplied or shared runtime unless the host
provided a trustworthy limit.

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

Derive `Inspect` for state that should be available through `sys:get_state/1`.
Mark secrets with `#[inspect(redact)]`:

```rust
use dreamvm_native::prelude::*;
use dreamvm_native::codec::Inspect;

#[derive(Inspect)]
struct CounterState {
    count: u64,
    #[inspect(redact)]
    access_token: String,
}

struct Counter {
    state: CounterState,
}

#[derive(Clone, Decode, Encode, Request)]
#[term(tuple)]
#[reply(u64)]
struct GetCount;

impl TypedGenServer for Counter {
    type Calls = GetCount;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn inspect_state(&self) -> Option<&dyn Inspect> {
        Some(&self.state)
    }
}

impl HandleCall<GetCount> for Counter {
    fn handle_call(
        &mut self,
        _request: GetCount,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<u64> {
        TypedCallReply::Reply(self.state.count)
    }
}
```

The derived value is a map whose atom keys are the Rust field names.
Non-redacted fields use `Encode`; the marked field becomes `'$redacted'`.
Rendering happens in the service task, where the state lives.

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
