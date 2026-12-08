# Observing native processes

Native Rust processes are ordinary BEAM processes for messaging, links,
monitors, supervision, and message tracing. Use standard OTP introspection
first, and call `dreamvm_native` (`DreamVM.Native` in Elixir) or `dreamvm`
(`DreamVM` in Elixir) for native process homes, per-actor Rust heap bytes,
held resources, `#[derive(Inspect)]` state projection, thread-pool utilization,
build provenance, and compatibility reports.

For interactive workflows (`FlightRing`, `dreamvm top`, `dreamvm inspect
crashdump`, `#[derive(Inspect)]`, and stitched debugging), read the
[observability guide](../../guides/observability-and-debugging/01-metrics-logging-and-top.md) and the
[debugging guide](../../guides/observability-and-debugging/03-time-travel-and-forensics.md).

## Standard BEAM `process_info/2` on native processes

`process_info/2` works on native pids because every native process owns a
resident actor slot and mailbox:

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

- `memory`, `heap_size`, and `stack_size` measure VM-managed storage (heaps,
  mailboxes, and signals); query `dreamvm_native:info/0,1` for `OriginAlloc`
  `rust_heap_bytes` and `held_resources`.
- `current_function` may report `undefined` while a Rust body is executing
  outside BEAM bytecode. Hosted services and supervisors populate `$ancestors`
  and `$initial_call` in their process dictionary.
- `process_info(Pid, current_stacktrace)` captures the target's active BEAM
  continuation bounded by `erlang:system_flag(backtrace_depth, Depth)` (an
  empty list when no BEAM continuation is active).
- `process_flag(Pid, save_calls, Depth)` (`0..=10000`) records a bounded ring
  of exported BEAM calls, `send`, `'receive'`, and `timeout` events readable
  oldest-first via `process_info(Pid, last_calls)` (`false` when disabled;
  frozen while `sensitive` is enabled).

For BEAM reduction-accounting and heap-sizing differences relative to ERTS, see
[OTP implementation differences](../otp-implementation-differences.md).

## Native process and state introspection (`dreamvm_native` / `DreamVM.Native`)

### `dreamvm_native:info/0,1` (`DreamVM.Native.info/0,1`)

`dreamvm_native:info/0` returns aggregated live counts, mailbox depths, VM heap
bytes, and `OriginAlloc` `rust_heap_bytes` grouped by `(crate, type, home)`:

```erlang
Groups = dreamvm_native:info().
%% [#{crate => <<"dreamvm-host-runtime@0.1.0-dev">>,
%%    type => rate_limiter,
%%    home => service,
%%    count => 4,
%%    queue_depth => 0,
%%    vm_heap_bytes => 2048,
%%    rust_heap_bytes => 1024}, ...]
```

Pass a `Pid` to `dreamvm_native:info/1` to inspect one live native process:

```erlang
#{
    type := Type,
    home := Home,
    crate := Crate,
    generation := Generation,
    vm_heap_bytes := VmHeapBytes,
    rust_heap_bytes := RustHeapBytes,
    suspend_point := SuspendPoint,
    held_resources := HeldResources
} = dreamvm_native:info(Pid).
```

| Field | Meaning |
| --- | --- |
| `type` | Registered native service type atom, or fallback atom (`async`, `gen_server`, `fiber`, `thread`) when started anonymously. |
| `home` | Execution home atom: `async`, `with_process`, `service`, `fiber`, or `thread`. |
| `crate` | Binary naming the runtime host crate and version (`<<"dreamvm-fiber@...">>` for fibers; `<<"dreamvm-host-runtime@...">>` for other homes). |
| `generation` | Actor snapshot generation integer (`dreamvm_native:info/1` currently emits `1` on actor snapshots; query `dreamvm:code_info/0,1` / `DreamVM.code_info/0,1` for per-crate reload generations). |
| `vm_heap_bytes` | VM-managed actor heap bytes for this process (summed across the cohort in `info/0`). |
| `rust_heap_bytes` | Live Rust heap bytes tracked for this actor's `OriginAlloc` slot (`dreamvm_alloc::origin_live_bytes`, deduplicated across shared slots in `info/0`). |
| `suspend_point` | Current park state atom: `none`, `beam_reentry` (parked in a same-pid BEAM call or trap), or `await_mailbox`. |
| `held_resources` | List of `{LabelAtom, Count}` tuples reporting `ResourceOwner`-tracked handles held by this `Pid`. |

Dead pids and non-native BEAM pids return `undefined`; non-pid arguments raise
`badarg`.

### `dreamvm_native:get_state/1,2` and `inspect_state/1,2`

Query the live state of a `sys`-compatible native service (`TimeoutMs` defaults
to `5000` and accepts `infinity` or a non-negative integer; calling `self()`
exits with `{calling_self, ...}`, and invalid arguments raise `badarg`):

- `dreamvm_native:get_state(Pid [, TimeoutMs])` (`DreamVM.Native.get_state/1,2`):
  returns the rendered `#[derive(Inspect)]` map for inspectable services,
  `'$redacted'` when marked `sensitive`, `'$opaque'` when the state type does
  not derive `Inspect`, `'$busy'` on timeout, or `undefined` when the target has
  exited.
- `dreamvm_native:inspect_state(Pid [, TimeoutMs])`
  (`DreamVM.Native.inspect_state/1,2`): returns the tagged operator form
  `{ok, StateMap}` (or `{ok, '$redacted'}`), `{opaque, TypeAtom}`,
  `{busy, TimeoutMs}`, or `noproc`.

## Resources, blocking pool, build provenance, and compatibility

### `dreamvm_native:resource_info/0,1` (`DreamVM.Native.resource_info/0,1`)

`dreamvm_native:resource_info/0,1` (`DreamVM.Native.resource_info/0,1`) reports
both live instance counts and leaked destructor counts per registered
`#[resource]` label:

```erlang
#{socket_handle := #{live := 12, leaked_destructors := 0}} =
    dreamvm_native:resource_info().
#{live := 12, leaked_destructors := 0} =
    dreamvm_native:resource_info(socket_handle).
undefined = dreamvm_native:resource_info(unregistered_type).
```

Counts are host-process-wide across all in-process `Vm` instances and remain
non-zero until the last typed or erased handle drops; non-atom arguments to `/1`
raise `badarg`. `live` includes dev-reloaded resource types. `leaked_destructors`
counts only statically linked types: a label used solely by dev-reloaded types
reports `0`, and a label shared with statically linked types reports the static
subtotal.

### `dreamvm:blocking_pool_info/0` (`DreamVM.blocking_pool_info/0`)

Reports OS-thread permits held by `ProcessSpec::thread` processes:

```erlang
#{in_flight := InFlight, pool_size := PoolSize} =
    dreamvm:blocking_pool_info().
```

`pool_size` reflects `VmConfig::thread_ceiling` (`unknown` and `in_flight => 0`
when no host runtime serves the VM).

### `dreamvm:build_info/0` (`DreamVM.build_info/0`)

Reports provenance stamped by `dreamvm build`:

```erlang
#{
    generated := Generated,
    runtime_profile := RuntimeProfile,
    manifest_sha256 := ManifestHash,
    lockfile_sha256 := LockfileHash,
    application_bundle_sha256 := BundleHash,
    applications := Applications,
    natives := NativeCrates
} = dreamvm:build_info().
```

Assembled executables report `generated => true` with binary profile, version,
and SHA-256 fields, including each native crate's `rustler_shim` boolean
recorded in the assembly manifest. Workspace binaries report
`generated => false` and `undefined` digests. See
[Build a mixed Rust and BEAM application](assembly.md).

### `dreamvm:compat_report/0` (`DreamVM.compat_report/0`)

Returns embedded toolchain pins, compatibility matrix counts, active runtime
capabilities, and architectural boundaries (matching `dreamvm doctor --compat --json`):

```erlang
#{
    toolchain := #{
        dreamvm_version := DreamVsn,
        otp_release := OtpRelease,
        erts_version := ErtsVersion,
        elixir_version := ElixirVersion,
        gleam_version := GleamVersion,
        rebar3_version := Rebar3Version,
        rust_toolchain := RustToolchain
    },
    matrix := #{
        documented_modules := DocModules,
        faithful_or_partial_modules := NativeOrHybridModules,
        auto_loaded_modules := AutoLoadedModules,
        internal_or_unimplemented_modules := InternalModules,
        registered_native_bifs := NativeBifs,
        native_bif_modules := NativeBifModules,
        dreamvm_extension_bifs := ExtensionBifs
    },
    capabilities := #{
        jit := Jit,
        aot := Aot,
        distribution := Distribution,
        rustler := Rustler,
        native_processes := NativeProcesses,
        c_openssl := COpenssl,
        pcre2 := Pcre2,
        runtime_profile := Profile
    },
    boundaries := #{
        c_nif_dlopen := false,
        erl_ddll_dlopen := false,
        hostile_tenant_in_process_sandbox := false,
        small_integer_bits := 61,
        bucket2_unspecified_orderings := UnspecifiedOrderings,
        compat_matrix_doc := MatrixDoc,
        parity_gaps_doc := GapsDoc
    }
} = dreamvm:compat_report().
```

<a id="pause-and-inspect-a-raw-gen_server-service"></a>

## OTP `sys` protocol on services

Services started with `ServiceSpec::gen_server` or `ServiceSpec::typed` answer
OTP `sys` requests (`sys:suspend/2`, `sys:resume/2`, `sys:get_status/2`,
`sys:terminate/2`):

```erlang
ok = sys:suspend(ServicePid, 2000),
try
    {status, ServicePid, {module, _}, [_, suspended, _Parent, [], _Misc]} =
        sys:get_status(ServicePid, 2000)
after
    sys:resume(ServicePid, 2000)
end.
```

While suspended, ordinary calls, casts, and info messages queue in arrival
order until `sys:resume/2`, while system messages continue to run. Raw
`GenServer::handle_sys` can customize status items or return `SysReply::Ignore`
for built-in handling; typed services report callback module
`dreamvm_native_service` and state `'$opaque'` (use `#[derive(Inspect)]` with
`dreamvm_native:get_state/1,2` to render structured fields). Receive-loop
`ProcessSpec` processes do not run a `sys` loop.

If `sys:suspend/2` times out, the caller gets no acknowledgement but the
service may still process the queued request later and end up suspended. Call
`sys:resume/2` before relying on the service again.

## Message tracing and stitched crash diagnostics

`erlang:trace/3` `send` and `'receive'` flags trace native process homes
alongside BEAM processes:

```erlang
1 = erlang:trace(NativePid, true, ['receive', {tracer, TracerPid}]).
%% {trace, NativePid, 'receive', Message}

1 = erlang:trace(SenderPid, true, [send, {tracer, TracerPid}]).
%% {trace, SenderPid, send, Message, Dest}
```

For native homes, `'receive'` fires once when a message becomes visible in the
mailbox before crossing to the Rust task, thread, fiber, or service, and
sequential trace tokens update when a matched message is removed. Outbound
sends from native contexts emit `send` with the process's real `Pid` before
routing the payload.

Message tracing observes mailbox boundaries rather than wall-clock time inside
Rust callbacks. For stitched BEAM and native stack frames on crashes, tail-call
`ShadowRing` history, and interactive inspection, see the
[debugging guide](../../guides/observability-and-debugging/03-time-travel-and-forensics.md).

## Typed Rust introspection (`ProcessSummary` and `MemoryStats`)

Rust callers can invoke `dreamvm:*` BIFs dynamically via `Node::eval`:

```rust
use std::time::Duration;
use dreamvm::prelude::*;

# async fn query(node: &Node) -> Result<(), Box<dyn std::error::Error>> {
let pool: OwnedTerm = node
    .eval(
        "dreamvm",
        "blocking_pool_info",
        Vec::<OwnedTerm>::new(),
        Duration::from_secs(2),
    )
    .await?;
# let _ = pool;
# Ok(())
# }
```

For common metrics, use `ProcessHandle::summary` and `Node::memory_stats`
(and their `_blocking` twins):

```rust
# use dreamvm::prelude::*;
# async fn query(node: &Node, process: &ProcessHandle) -> Result<(), Box<dyn std::error::Error>> {
let Some(summary) = process.summary().await? else {
    return Ok(());
};
println!("mailbox depth: {}", summary.message_queue_len);
println!("heap words: {}", summary.total_heap_words);

let memory = node.memory_stats().await?;
println!("process memory: {} bytes", memory.processes_bytes);
# Ok(())
# }
```

`ProcessHandle::summary` returns `Option<ProcessSummary>` (`None` after process
exit) with `pid`, liveness, `message_queue_len`, `total_heap_words`, minor GC
count, and `trap_exit`. `Node::memory_stats` returns host-process-wide VM
`MemoryStats` (live and peak bytes for process storage, off-heap binaries,
loaded code, and ETS / persistent terms, excluding Rust heap allocations). Both
return `IntrospectionError::VmStopped` once the VM stops.
