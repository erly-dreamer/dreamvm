# dreamvm-host-runtime

Layer: 8 (`crates/xtask/src/main.rs::layer_map`)

## Purpose

`dreamvm-host-runtime` is the composition layer between DREAM's scheduler and
Rust code that participates in the VM. It turns lower-level process, mailbox,
codec, and erly host primitives into:

- the `Dream` embedding facade and an off-VM `Node` handle;
- supervised Rust services with ordinary BEAM pids and mailboxes;
- fiber, Tokio-task, and bounded OS-thread process homes;
- typed gen_server, messaging, and ETS conveniences;
- native child registration reachable from BEAM code; and
- runtime adapters for OTP host services such as `file_server_2`,
  `code_server`, `global_name_server`, `net_kernel`, I/O, erpc, and pg.

This crate owns runtime integration, not the underlying behaviours. Gen_server,
supervisor, file, I/O, global, pg, and erpc semantics remain in their erly core
crates. The scheduler still owns process state and execution. The codec and
message vocabulary remain in `dreamvm-nif` and `dreamvm-messaging`.

Most application authors should depend on `dreamvm-native`, whose prelude
curates this crate's author-facing API. Direct use of this crate is appropriate
for runtime assembly, embedding, and lower-level host integration.

## Compile-time capabilities

`native-processes` owns local embedding, `Node`, native process homes,
gen_servers, supervision, lifecycle queries, and shutdown. The default `beam`
feature implies it and adds eval, runtime bundles, code paths, ETS, distribution
composition, OTP host adapters, and native child registration callable from
BEAM code. Code that selects neither capability is rejected at compile time.

The native-only `Dream::start` constructs `ProcessKernel` directly. Its public
surface contains no operations that would merely fail because a BEAM engine is
absent.

## Runtime shape

There are two main crossings.

### Off-VM callers

```text
Rust task or thread
    -> Node / EvalHandle ingress
    -> scheduler-owned process table and interpreter
    -> detached reply over a channel
```

`Node` encodes Rust values, owns timeout and cancellation behavior, and decodes
results. The scheduler remains the only owner of mutable VM state.

### Hosted services

```text
BEAM mailbox
    -> scheduler-driven RustProcess bridge
    -> Tokio host task or selected process home
    -> HostOp / reply channel
    -> scheduler applies the effect
```

The `RustProcess` has the BEAM-visible pid and mailbox. Async host state lives
off the scheduler thread. `DreamSubstrateTx` is push-oriented: host tasks ask
the scheduler to send, reply, register, exit, start timers, or perform other VM
effects. Its trusted sender wakes an idle scheduler after queueing an effect,
so a callback reply does not wait for the scheduler's park backstop. Services
that require an authoritative read use the bounded
`SubstrateQuery` request/reply hatch instead of sharing the `ProcessTable`.

Fiber processes are the exception to the off-thread execution rule: their
straight-line bodies run on VM-owned coroutine stacks in the scheduler. They
cooperate through the fiber receive, sleep, send, and call operations.

## Public responsibilities

### Embedding and the `Node` handle

- `Dream::start(DreamConfig::new())` starts one persistent scheduler on a
  dedicated thread. DREAM may own its Tokio runtime or borrow a handle supplied
  with `DreamConfig::tokio_handle`. Multiple `Dream` instances may coexist;
  each owns its scheduler and VM services, while lent runtimes may be shared
  deliberately.
- `DreamConfig::erl_libs` adds OTP-style library roots to the lazy-load code
  path. It makes modules reachable; it does not start OTP applications.
- `DreamConfig::runtime_bundle` installs the same immutable runtime and
  application payload used by generated CLI binaries. Its virtual `ebin` paths
  and `priv` files are available to lazy loading without process-global bundle
  state; it likewise does not start applications.
- `DreamConfig::beam_environment` selects a one-time host snapshot, an empty
  environment, or a validated explicit replacement. BEAM `os:*` mutations and
  child ports share the VM-owned store; Rust `std::env` remains process-global.
- `DreamConfig::thread_ceiling` bounds concurrent thread-home processes.
- `DreamConfig::strict_imports` chooses whether a module load may remove an
  export declared by a linked typed import. Rejection leaves the previous
  generation active; permissive mode records the import as dangling.
- `SchedulerRuntime` is the lower-level wrapper for callers that already have a
  seeded `Scheduler`. Its VM-scoped `quiesce` fence puts an ordered marker on
  the same bounded HostOp lane as `Node` ingress, waits for the scheduler's
  complete two-lane ingress pass, then drives causally admitted finite runnable
  work to `RunResult::Drained`. Parked processes and future timers are not
  unfinished work.
- `Node::eval` and `Node::eval_blocking` execute an MFA on a transient,
  crash-isolated process. Raised exceptions retain class, reason, and
  stacktrace in `EvalError::Raised`.
- `Node` is the application host for plain typed imports. Generated blocking
  wrappers use the blocking eval path; generated `_async` wrappers use the
  timeout and cancellation behavior of `Node::eval`.
- `Node` spawn methods return a `ProcessHandle`, which binds the canonical pid
  to that VM's off-VM ingress. The handle provides `call`, `call_blocking`, and
  `send` methods and encodes as its canonical pid.
- `Node::call`, `call_blocking`, `multi_call`, and `multi_call_blocking` accept
  `NodeDest`: a VM-scoped process handle or registered/global/via address. A raw
  pid is accepted only through the explicit `Node::bind_pid` operation.
- `Node::send` uses the same destination rules and implements fire-and-forget
  BEAM send semantics.
- `Node::send_blocking` is the OS-thread counterpart. It waits for bounded
  ingress capacity but not receiver consumption; like other blocking methods,
  global and `via` destinations still require the async resolver.
- `Node::compile_and_load` compiles in-memory Erlang source through the OTP
  compiler running inside DREAM, then loads the resulting module.
- `Node::spawn_gen_server`, `spawn_typed_gen_server`, and `spawn_process` expose
  native process creation to off-VM callers.

Async eval and call operations wait for bounded ingress capacity. Timeout or
future drop queues VM-scoped cleanup without blocking: eval unregisters its
reply alias and kills its transient runner; call unregisters its alias so a
late reply drops. Blocking variants use the non-blocking ingress lane, then
park the calling OS thread.

### Rust services

`spawn_gen_server<G>` hosts an `erly_genserver_core::GenServer` as a registered
Rust process. It preserves the standard gen_call, cast, info, continue,
receive-timeout, system-message, link, monitor, and terminate paths.

`TypedGenServer` adds codec-based callbacks while retaining that same raw
gen_server lifecycle and wire protocol. Its main surface is:

- `calls![...]` and `HandleCall<R>` for request/reply pairs;
- typed cast and info protocols;
- `TypedCallReply` and `TypedAction` for callback outcomes;
- `handle_foreign` for an explicit policy on undecodable messages; and
- `inspect_state` for `sys:get_state` diagnostics.

`spawn_hibernating_gen_server` adds idle Rust-state reclamation through the
`Hibernate` trait. The pid and mailbox stay live while the working state is
replaced with a smaller dormant value and rebuilt on the next message.

### Process homes

`ProcessSpec` selects a process home at construction time:

| Constructor | Execution home | Intended use |
| --- | --- | --- |
| `ProcessSpec::fiber` | VM-owned coroutine stack | latency-coupled, straight-line receive loops |
| `ProcessSpec::async_task` | Tokio task | asynchronous libraries and I/O |
| `ProcessSpec::thread` | bounded OS-thread pool | blocking FFI and blocking libraries |

Every home has a real pid, mailbox, registration, links, monitors, and exit
reason. `link_to_parent`, `trap_exit`, and `init_timeout` are shared options;
fiber stack size is a compile-time-home-specific option. A body returns
`Result<(), ExitReason>`. Panics become `{rust_panic, Message}` exits.

Receive tracing is also shared. Ordinary `receive` tracing fires at the
scheduler-owned mailbox seam when a message becomes visible, before an async,
thread, or gen_server bridge can forward it. This includes messages skipped by
a selective receive. Sequential-trace token handling remains at matched
removal, both for bridged homes and fibers. Removing a message does not emit a
second ordinary trace event.

Ordinary `send` tracing is likewise process-shaped rather than
implementation-shaped. A traced async, thread, fiber, or hosted service emits
`{trace, From, send, Message, To}` with its real pid before the scheduler routes
the message.

The init handshake distinguishes a failure before readiness from a process that
started and later crashed. `AsyncCtx::ready`, `ThreadCtx::ready`, or the first
receive acknowledges readiness. Fiber receive operations provide the same
handshake. A BEAM-triggered runtime-phase fiber spawn waits for that
acknowledgement on the existing off-scheduler bridge, then schedules its link
under the scheduler before returning `{ok, Pid}`. The scheduler thread never
waits. During the daemon's pre-relocation boot phase, ADR 0033 forbids the
fiber's first poll; boot-time fiber children therefore retain an explicit early
acknowledgement until boot itself moves onto the scheduler's final thread.

### Supervision

`spawn_supervisor` drives `erly-supervisor-host-core` over DREAM's substrate.
It supports the ordinary restart strategies, restart types, shutdown
escalation, restart intensity, and `auto_shutdown`.

`SupervisorSpec` and `Child` provide the Rust authoring layer. They apply OTP
defaults, validate duplicate ids and invalid significant-child combinations,
and lower native gen_servers, process-home factories, and nested supervisors to
the same runtime machinery. Applications call `Node::spawn_supervisor`; it
returns a VM-scoped `ProcessHandle` and keeps scheduler and Tokio handles behind
the facade. `Child::process` calls its factory for every start so each async,
thread, or fiber instance receives a fresh `ProcessSpec` and `FnOnce` body.

### Native child registration

The `register_native_gen_server!`, `register_native_typed_gen_server!`, and
`register_native_fiber!` macros add spawnable child types to a link-time
registry. `install_native_spawner` attaches that registry to a scheduler so
BEAM code can reach it through `dreamvm:spawn_native/2,3` without editing VM
source for each native type.

The registry is link-time truth. A type that is not linked into the final
binary does not exist at runtime.

### Typed ETS

`TypedTable<K, V>` is a typed lens over `dreamvm-ets`. Rows have the fixed shape
`{Key, Value}` and retain ordinary ETS ownership and access rules. Dropping the
handle does not delete the table, and holding it does not keep a dead owner's
table alive.

The facade supports open, attach, insert, lookup, delete, size, memory, and a
decode-then-filter scan. It does not own a second registry or alter ETS
semantics.

### OTP host adapters

The in-process adapters follow the same lifecycle shape: a scheduler-driven
`RustProcess` owns the visible pid, a Tokio task owns the erly host state, and
mailbox terms and `HostOp`s cross between them.

A fatal VM-side exit crosses that boundary as an explicit terminal event before
the scheduler closes the native resource. Non-trapping gen_servers therefore
receive the exact VM exit reason in `terminate`; bare channel closure remains
the VM-wide teardown fallback and reports `shutdown`.

| Adapter | Responsibility |
| --- | --- |
| `install_file_server_2` | Native `file_server_2`, including per-open file device pids and the VM-apply path used by `get_until` |
| `install_code_host` | Read-only `code_server` query facade for `get_object_code` and `all_loaded` snapshots |
| `install_io_host` | `group_leader` I/O protocol device; the convenience installer uses `DiscardSink` |
| `install_global_host` | Local-node `global_name_server` registration, lookup, unregister, and send |
| `install_net_kernel_host` | `net_kernel` state queries, connect requests, equal-value tick synchronization, and nodeup/nodedown subscription forwarding |
| `install_erpc_host` | Substrate-backed handler for inbound `erpc:execute_call/4` spawn requests |

The lower-level `Supervised*Host` and `*Inbound` types exist for runtime
assembly and focused integration tests. Normal service authors should not need
to construct those pairs.

The net_kernel host captures the scheduler's per-VM `ConnectState` when its
drive task starts. Its asynchronous connect replies remain attached to that
state; another scheduler or daemon driver cannot drain them.

`PgHostHandle` is a separate compatibility bridge around
`erly-pg-host-tokio`. One task owns independent registries for lazily-created
pg scopes. Query methods return host outcomes; peer-control methods report only
whether their command was accepted by a live task. `PgHostEvents` and
`PgOutboundEvents` are drained by scheduler and node-coordinator code.

## Invariants

- The scheduler thread never waits on Tokio work, filesystem work, host
  callbacks, or a blocking `Node` operation. Host work crosses a channel and
  returns through scheduler-owned effect drains.
- Mutable `ProcessTable` and scheduler state never escape the scheduler thread.
- Terms crossing a thread or channel boundary are detached or converted to an
  owned representation first. Bare heap words do not outlive their owning
  process heap.
- Atoms, pids, refs, and node names use the canonical erly identity types.
  DREAM wrappers provide VM packing; they do not fork identity.
- Off-VM local process addresses carry a private VM scope beside the canonical
  pid. A `Node` rejects a `ProcessHandle` created by another VM before placing
  work on its ingress queue. In-VM `Env` and `Dest` semantics remain ordinary
  BEAM semantics.
- Author-facing process starts bind the registered name to the mailbox-backed
  pid before reporting success. Name collisions fail the start and release the
  newly allocated process slot. Lower-level host installers settle registration
  through the scheduler effect drain.
- A host task's lifetime is tied to its `RustProcess`. Dropping the bridge
  closes the inbound channel. Host task panics are logged and, where a pid is
  available, converted to an abnormal process exit for links and monitors.
- Host-task `tracing` events are host diagnostics and use the process-global
  subscriber. A native `log` record enters a VM's handlers and recent-event
  ring only when its bridge carries that VM's explicit logging backend through
  `VmLogContext`; unscoped records are never assigned to a VM implicitly.
- User callbacks that run during scheduler-owned spawn are protected with
  `catch_unwind`. The crate requires `panic = "unwind"`; embedded boot refuses
  `panic = "abort"`.
- `DreamConfig::runtime_bundle` owns one immutable `RuntimeBundle`; embedding
  never consults process-global runtime-profile or archive-selection state.
- The default BEAM environment snapshot retains native `OsString` entries.
  Unix bytes that are not valid UTF-8 remain available to child processes and
  appear through `os:env/0` as byte-valued charlists, matching OTP.
- Gen_call replies preserve alias routing. Cancelling a timed-out call removes
  the alias so late replies are dropped instead of becoming mailbox garbage.
- Installer call sites must avoid replacing an already registered OTP service.
  Daemon boot uses no-collision guards for names that an OTP boot may already
  own.

## Current limitations

- Each `DreamConfig` starts one local scheduler; it does not configure
  distribution, EPMD, an application controller, a boot script, or automatic
  OTP application startup. Multiple local instances are independent VMs, not a
  cluster. `Dream::stop` drains that VM's registered application masters under
  a deadline, joins its scheduler, and releases only its DREAM-owned runtime.
- Coexisting VMs share physical process facilities where appropriate: the
  allocator and address space, native code, tracing subscriber, canonical atom
  identities, host CPU topology, terminal ownership, and OS signal source.
  This boundary does not provide hostile-tenant or process-crash isolation.
- Application-bundle construction eagerly validates and hashes a bounded
  archive (at most 16,384 entries, 1 MiB for the `.app`, 128 MiB for any other
  entry, and 512 MiB total uncompressed); ordinary module and resource reads
  remain lazy afterward.
- `Node::*_blocking` methods must run off Tokio worker threads.
  `eval_blocking` and `call_blocking` have no caller timeout;
  `multi_call_blocking` uses one shared deadline. Blocking call and multi-call
  cannot resolve `{global, Name}` or `{via, Module, Name}` destinations; use
  the async forms for those.
- Runtime source compilation has no file/epp context. It is not a replacement
  for `erlc` when source uses includes or needs source-named chunks.
- Typed gen_servers do not yet expose a typed deferred-reply capability. Use
  the raw `GenServer` and `CallReply::Defer` path when a reply must be completed
  later. A foreign call that continues is deliberately left unanswered until
  its caller times out.
- `SupervisorSpec` rejects `simple_one_for_one` and BEAM `{M,F,A}` children.
  Native and nested Rust-defined children are supported.
- `TypedTable::select_where` performs an O(n) scan and decodes every row. There
  is no typed match-spec pushdown.
- A fiber spawned during the daemon's pre-relocation boot phase reports success
  once its pid is installed and linked. ADR 0033 forbids polling its body on
  that temporary thread, so a pre-receive failure in this phase is observed as
  an immediate process exit rather than a start failure. Runtime-phase
  BEAM-triggered spawns use the full init handshake.
- The code host is a snapshot query facade. Dynamic loading and purge remain on
  the scheduler-side `CodeServer` path.
- The global host is local-node only. It does not implement OTP's distributed
  lock-set and cluster conflict protocol.
- The net_kernel host supports connect requests and answers an equal-value
  tick-time synchronization with `unchanged`. Disconnect, tick-time mutation,
  socket options, allow lists, and kernel-spawn control calls return
  `{error, not_supported}`.
- The daemon currently installs the erpc host as an inert supervised presence;
  inbound erpc requests continue through the working BEAM-native distribution
  path until the scheduler producer is switched to `ErpcHostHandle`.
- The pg host-backed BIF dispatcher is not installed in the interpreter. Live
  `pg:*` calls execute OTP `pg.beam`; this adapter remains an alternative host
  path used by focused pg and cross-node tests. Its query methods synchronously
  block on a Tokio reply and must not be called from an async task or scheduler
  thread. Cross-node directed captures for non-default pg scopes also require
  the erly capture record to carry its originating scope.

Durable product gaps belong in `docs/process/backlog.md` or the relevant
rust-interop known-issues document. Do not restore milestone narratives or
implementation diaries to this scope document.

## Dependency boundaries

This crate is layer 8.

- It composes lower-layer DREAM crates: `dreamvm`, `dreamvm-sched`,
  `dreamvm-node-substrate`, `dreamvm-rust-process`, process/mailbox/term/atom/ETF
  crates, the codec and messaging crates, ETS, fibers, resources, and the code
  server.
- It uses the same-layer `dreamvm-distribution` term conversion at the pg
  boundary. The dependency is acyclic.
- It drives substrate-generic erly behaviour crates for gen_server,
  supervision, file, code, I/O, global, erpc, and pg.
- Tokio supplies task execution and channels. `tracing` reports host-task
  failures.
- `dreamvm-bif-pg` is a same-layer consumer of the pg bridge.
- `dreamvm-cli` and `dreamvm-node` sit above this crate and own daemon boot,
  distribution orchestration, EPMD, signals, and service-install policy.
- `dreamvm-native` is the higher-level SDK assembly crate that curates the
  stable author-facing subset.

Keep behaviour in the erly core or the lower DREAM owner. This crate should add
only the integration needed to make that behaviour participate in DREAM.

## Verification

Run the canonical repository gates after changing this crate:

```bash
just gate
just preflight
```

Focused integration tests are grouped by responsibility:

- embedding and `Node`: `embed_gateway.rs`, `embed_runtime_compile.rs`,
  `node_eval.rs`, `node_call.rs`, `node_imports.rs`;
- services and supervision: `gen_server_roundtrip.rs`,
  `typed_gen_server_roundtrip.rs`, `gen_server_hibernate.rs`,
  `gen_supervisor_restart.rs`, `supervisor_spec.rs`;
- process homes: `process_tier_sync.rs`, `process_tier_async.rs`,
  `process_tier_thread.rs`, `process_spec_ui.rs`, and
  `native_receive_trace.rs`;
- native reachability: `native_spawn_seam.rs`;
- host adapters: `file_server_2_*`, `file_open_device_read_line.rs`,
  `code_server_roundtrip.rs`, `io_*`, `global_name_server_roundtrip.rs`,
  `net_kernel_roundtrip.rs`, and `erpc_*`.

Tests that compile or run real BEAM code require the toolchain pinned by
`mise.toml`. Install it with `mise install`; toolchain-aware tests skip cleanly
when it is unavailable. Layer changes must also pass
`cargo xtask check-layers` (included in both canonical gates).
