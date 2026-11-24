# `dreamvm-host-runtime`

Layer: 15 (`crates/xtask/src/check_layers.rs`; architectural Layer 9).

## Purpose

`dreamvm-host-runtime` is DREAM's unified host composition and VM assembly crate.
It embeds a DREAM VM in a Rust application (`Vm`, `VmConfig`, `Node`), drives
Rust process homes, typed and raw `gen_server` services, and Rust supervision
trees (`sdk`, `core_host`), and integrates the low-level bytecode VM (`core_vm`),
multi-tenant sandboxed isolates (`isolate`), build-time `.rodata` boot images
(`snapshot`), distributed `NamedVm` / `VmCluster` (`embedded_node`), unified
`dream.toml` / `vm.args` / `sys.config` configuration (`config`), structured
Erlang `logger` / `tracing` / CBOR crashdump encoding (`logging`), and dev-only
pinned `dlopen` hot-reload (`dev_reload`).

Application authors depend on [`dreamvm`](dreamvm.md), which curates this
crate's author-facing SDK across DREAM's four canonical compilation profiles.
Direct dependencies are for VM assembly, deployed launchers
([`dreamvm-runner`](dreamvm-runner.md), [`dreamvm-cli`](dreamvm-cli.md),
[`dreamvm-build`](dreamvm-build.md)), and test infrastructure
([`dreamvm-test`](dreamvm-test.md)).

## Feature levels

| Feature | Adds |
| --- | --- |
| `actors` | Pure-Rust `Vm`, `Node`, `AsyncTask` / `Thread` / `Service` homes, `TypedGenServer`, supervision, introspection, and shutdown (`0` BEAM bytecode loader/interpreter, `0` `corosensei`, `0` C dependencies) |
| `cluster` | Distributed `NamedVm`, `VmCluster`, and `VmNodeExt` over [`dreamvm-cluster`](dreamvm-cluster.md) (`tls` and `quic` add PEM mTLS/TLS and QUIC transports; activates `dreamvm-cluster/beam-reload` when combined with `beam-core`, and `dreamvm-cluster/grains` when combined with `grains`) |
| `grains` | VM-native durable virtual actors (`grain_host::GrainHost`, synchronous `SyncGrainSpec` / `SyncGrainCtx` / `SyncGrainRef` with `tokio` off, async reentrancy-sound `GrainSpec` / `GrainCtx` / `GrainRef` with `tokio` on, BEAM `-behaviour(dreamvm_grain)` and Elixir `DreamVm.Grain` in `grain_beam` when combined with `beam-core`, and multi-node arbiter routing over [`dreamvm-cluster`](dreamvm-cluster.md) when combined with `cluster`) |
| `beam-core` | Minimal embedded and sandboxed BEAM interpreter (`core_vm::CoreVm`, `isolate`, `script_sandbox`, `snapshot`) with `tokio` off, `corosensei` off, and `ring` off |
| `full` (default) | Full OTP 29 + Elixir + Cranelift JIT/AOT + `fiber` + `io` + `cluster` + `grains` + `tls` + `config` + `logging` + `rustler-compat` + `dev-reload` (`native-processes` and `beam` remain supported compatibility aliases) |

`beam` implies `native-processes`. With `beam` enabled, `VmConfig::native_only`
still selects the native pool, and BEAM operations then report
`EvalError::Unavailable`. The dependency contract is described in the
[native process capability boundary](../design/native/native-process-capability-boundary.md).

## Scope

### Embedded VM (`src/sdk.rs`: `Vm`, `VmConfig`, `Node`)

- **Configuration.** `VmConfig` wraps `CoreVmConfig`
  (`src/core_host/homes.rs`). Its defaults are node `nonode@nohost` with
  creation 0, two schedulers, 16 thread homes with a 200 ms permit wait, a 2 s
  drain timeout, a snapshot of the host environment, and OTP's default process
  and atom limits. `slice_reductions(NonZeroU32)`, `cooperative_scheduling()`, and
  `slice_policy(SlicePolicy)` configure scheduler reduction preemption on
  `VmConfig`, while `Node::slice_policy`, `Node::slice_reductions`,
  `Node::set_slice_reductions`, `Node::set_slice_policy`, and
  `Node::slice_budget_handle` allow lock-free live updates (`SlicePolicyError::VmStopped`
  after shutdown). `thread_ceiling(n)` also makes a saturated thread pool
  refuse at once. `ProcessLimit` and `AtomLimit` take `erl +P` and `+t`
  ranges and rounding. `os_signals(true)` claims the process's OS signals for
  this VM; only one VM may hold them. `tokio_handle` lends an application
  runtime; otherwise the VM builds a one-worker multi-thread runtime
  (`vm_tokio`).
- **Startup.** `Vm::start_blocking` and `Vm::start` (on `spawn_blocking`) run
  `Vm::start_sync`: install child commands, assemble the `CodePath` from the
  runtime bundle, application bundle and library directories, boot
  `CoreVm::start` (or `start_native`), register the VM's native child host,
  start the embedded `init`, and boot the requested applications, whose
  supervisors may start Rust children through `dreamvm:spawn_native/2,3`. A
  `library_dir` holding `.beam` files is added as is; otherwise each child's
  `ebin` and the directory itself are added. A runtime bundle's profile names
  its base applications: none (`Minimal`), `kernel` and `stdlib` (`Otp`), or
  those plus `elixir` (`Elixir`).
- **Shutdown.** `Vm::stop_sync` shuts down top-level Rust supervisors in
  reverse start order within the drain timeout, sends `shutdown` to
  unsupervised Rust processes and kills them after a short grace, and, when
  applications were booted, asks the embedded `init` to shut down the kernel
  processes it started and kill every other process. It then kills `init`,
  removes child command directories, and stops the `CoreVm`. The outcome is `Drained`,
  `TimedOut`, or `Halted { status }` after `init:stop/1` or `halt/1`. Async
  stop runs on `spawn_blocking` and reports a failed join as `ShutdownError`.
  Dropping a `Vm` without stopping kills its Rust processes and joins the
  scheduler without draining. `Vm::run` and `Vm::run_blocking` (alongside
  `CoreVm::run` and `CoreVm::run_blocking`) execute a closure against `Node` and
  guarantee bounded `stop` on both `Ok` and early `Err` returns, surfacing both
  the closure result and `ShutdownOutcome`. An owned Tokio runtime is shut down
  after the core VM.
- **`Node`.** A cloneable handle to one VM; two `Node`s are equal when they
  share the VM. Local sends and casts (`M: BeamEncode`, including borrowed `&M`)
  encode inline without `spawn_blocking`, while `call`, `ProcessHandle::call`,
  `multi_call`, and `SupervisorHandle` operations await non-blocking
  `tokio::sync::oneshot` channels rather than occupying Tokio blocking pool
  threads.
  - `send` and `cast` follow `erlang:send/2`: a dead pid drops the message, an
    unregistered name is `SendError::NotRegistered`. `global` and `via` names
    resolve within `RESOLVE_TIMEOUT`.
  - `call` takes one deadline for resolution, delivery and reply. A missing
    server is `CallError::ServerDown(noproc)`, a server that exits first
    returns its exit reason, and a self-call is `CallError::CallingSelf`. A
    reply that does not decode is kept in `CallError::Decode` or
    `DecodeRejected`.
  - `multi_call` calls each destination concurrently under one
    deadline and returns outcomes in input order.
  - `reply` echoes the caller's exact tag: through an alias when the tag
    carries one, otherwise to the caller's pid, locally or through
    distribution.
  - `eval` validates module and function names as atoms and runs the MFA in a
    transient runner (`CoreNode::eval_slab_blocking`), polled until its
    completion record arrives. The runner stamps `{M, F, length(Args)}` as its
    `initial_call`. A deadline kills the runner and returns
    `EvalError::Timeout`. `eval_bounded` and `eval_bounded_blocking` bound the
    run by an `EntryBudget` of cumulative reductions and idle wait time,
    killing the runner and returning `BoundedEvalError::ReductionLimit` or
    `BoundedEvalError::IdleLimit` when either limit is exceeded. `EvalError::Undef`
    names the evaluated function only when it is neither a BIF nor exported.
    `eval_mfa` rejects an argument count that does not match the `Mfa`'s arity.
  - `with_process` runs a caller-owned body, which may borrow non-`Send`
    values, as a real process polled by the caller's executor (an external
    `AsyncFutureHome`). The process exits `normal` when the body returns and
    is killed when the body panics or the future is dropped. Its resource
    owner goes down on every path.
  - `intern_atom`, `make_ref`, `try_assume_pid_scope` (imports a local pid
    without a liveness check), `whereis`, `memory_stats`, `trap_signal` and
    `trap_signal_stream`, `load_beam_bytes`, `verify_beam_module_exports`,
    `eval_args` / `eval_args_blocking` (`BeamCohortEncode` + `DecodeFailure`),
    `encode_term` (VM-bound `OwnedTerm` preserving atom, resource, and node
    tables), Captured Rust Fun constructors (`fun`, `fun_arity`, `fun_async`,
    `fun_mut`, `fun_once`, `with_callback_scope` in `src/captured_funs.rs`),
    and the spawn operations (`spawn_process`, `spawn_monitored`,
    `spawn_service`, and `spawn_service_monitored` returning an atomic
    `BirthMonitorReceipt` registered before the child's first turn).

### Destinations and errors (`src/node_dest.rs`, `src/errors.rs`)

`NodeDest` names a destination as `gen_server:call/2` does: a `ProcessHandle`,
a local name, `{Name, Node}`, `{global, Name}`, or `{via, Module, Name}`.
`global` and `via` evaluate `Module:whereis_name/1` on each use and need
`beam`. A handle from another VM is `NodeDestError::ForeignProcessHandle`. A
remote pid or `{Name, Node}` routes through the installed distribution hooks
(`CoreNodeInner::send_route`); without them it is `RemotePidUnsupported` or
`RemoteUnsupported`. `errors.rs` holds `CallError`, `SendError`, `WaitError`,
`ResolveError`, `NodeDestError`, `AtomInternError`, `ReferenceMintError`, and
`PidScopeError`.

### Process homes (`src/sdk.rs`, `src/core_host/homes.rs`)

| Constructor | Home | Core type |
| --- | --- | --- |
| `ProcessSpec::async_task` | Future polled on the scheduler inside the VM's Tokio context | `AsyncFutureHome`, `CoreAsyncCtx` |
| `ProcessSpec::thread` | One OS thread per process, bounded by `ThreadTierPool` | `ThreadBridge`, `CoreThreadCtx` |
| `ProcessSpec::fiber` | Stackful coroutine on the scheduler thread | `StackfulFiberDriver` |
| `ProcessSpec::fiber_coroutine` | Zero-stack state machine on the scheduler thread | `CoreFiberCoroutine` |

- **Spawn.** `CoreNode::spawn_process` reserves the pid against the process
  limit, registers the name, and enqueues the spawn with `trap_exit` and the
  optional `link_to_parent` link, so both hold from the body's first
  instruction (`tests/registered_before_start.rs`). A name collision releases
  the pid.
- **Readiness.** Async and thread bodies report ready on `ready()`, on their
  first receive, call, apply or sleep, or on normal return; a fiber reports on
  its first wait or completion. `Node::spawn_process` waits for readiness up
  to `init_timeout`, 5 s by default. A body that fails or panics first returns
  `SpawnError::InitFailed`; a timeout kills the process and returns
  `InitTimeout`.
- **Thread homes.** `start_thread_home` takes a `ThreadTierPool` permit for the
  life of the thread and releases it after the thread drains
  (`release_on_drain_idle`). A full pool is `SpawnError::ThreadPoolSaturated`.
  Thread bodies run inside the VM's Tokio context.
- **Contexts.** `AsyncCtx` and `ThreadCtx` expose `recv`, `recv_timeout`,
  `try_recv` (`TryRecvError::{Empty, Closed}`), `send`, `reply`, `call`, the
  process effects below, `trap_signal`, `resource_owner`, and same-pid
  `apply` and `apply_caught`. `AsyncCtx` adds `sleep` and process dictionary
  access. A context's `reply` is the process's own send, queued in order with
  its other sends and effects. Messages classify into `dreamvm-fiber`'s `Delivery`. The fiber
  context is `dreamvm_fiber::Fiber`; see the [fiber scope](dreamvm-fiber.md).
- **Same-pid apply.** `apply` runs `M:F(Args)` as the calling process, with
  its pid, mailbox and dictionary, resolving as `erlang:apply/3` does. An
  uncaught exception ends the process; `apply_caught` returns it as
  `EvalError::Raised`. Mail a home had set aside goes back to the mailbox
  first (`tests/same_pid_apply_unread.rs`). On a native VM `apply` returns
  `EvalError::Unavailable`. A caught apply catches BEAM exceptions only; a
  `max_heap_size` kill ends the process (`try_resume_suspended_continuation`
  in core-exec). An async apply dropped while its `ApplyBeam` command is
  queued is withdrawn; dropped while it runs, an external body's process is
  killed at once, because its BEAM code cannot be abandoned
  (`tests/same_pid_apply_lifecycle.rs`).
- **Async timers.** `sleep`, `recv_timeout`, and `call` time each wait on its
  own scheduler-wheel deadline (`AsyncFutureHome::settle_sleeps` in
  core-actor), keeping one wheel timer per process for the earliest one. A
  dropped wait stops its timer, so it cannot end a later one early
  (`tests/async_effect_cancellation.rs`).
- **Seen from BEAM.** Another process's `process_info(RustPid, Items)` is a
  signal-ordered request the home answers between its turns from its own
  links, monitors, `monitored_by`, dictionary, mailbox, group leader and flags,
  so `application:get_application(RustPid)` names the application whose
  supervisor started it (`tests/native_crash_report.rs`). Items that describe
  BEAM execution (`current_function`, `current_stacktrace`, `stack_size` and
  the like) come from the pid's published telemetry. `messages` lists the
  mailbox; mail a home has taken but not yet received is not in it.
- **Signals.** `trap_signal` subscribes the process; each OS signal arrives as
  a `{'$dreamvm_signal', Name}` message that classifies as `Delivery::Signal`.
  It fails with `TrapSignalError::NotOwner` unless the VM owns OS signals, and
  with `Uncatchable` for `SIGSTOP`.

### Process effects (`src/process_effects.rs`)

Links, unlinks, exits, monitors and demonitors are queued as `ProcessEffect`s
in the same queue as the context's sends, so a send followed by an exit
arrives in that order. `link` to a missing pid is `NoProcess` unless the
caller traps exits. A monitor of a missing pid delivers an immediate `noproc`
`DOWN`. A pid on another node goes straight to the distribution hooks
(`dist_link_remote` and its siblings) that BEAM's BIFs call, as a remote send
does: the link is recorded on the process with a `RemoteLinked` signal before
it is sent, a link the hooks refuse exits the process with `noconnection`
through it, and a remote monitor is recorded under `nil` as a BEAM process
records one. Without distribution a remote pid is
`ProcessEffectError::RemoteUnsupported`. Timers go through the VM's
`HostTimerService` (one `dream-host-timers` thread): delays round up to whole
milliseconds, the destination resolves when the timer fires, and
`cancel_timer` and `read_timer` reject another VM's reference as
`ForeignTimer`, and report a timer whose destination pid has exited as gone,
as OTP cancels it at exit. `ServiceMonitors` sends a service's monitor and exit signals
during its turn and demonitors what remains when it exits.

### Typed services (`src/sdk.rs`: `TypedGenServer`, `ServiceSpec`, `ServiceStart`)

- `TypedGenServer` declares `Calls` (one `Request` type, or several through
  `calls!`), `Cast` and `Info` types, and `handle_cast`, `handle_info`,
  `handle_timeout` and `terminate`. Calls return `TypedCallReply`; casts,
  infos and timeouts return `TypedAction`. Both can carry a receive timeout,
  hibernation, a stop, or a same-pid `#[import(process)]` call with a resume
  callback (`TypedCallReply::import`, `TypedAction::import`).
- `TypedGenServerHome` is a `ServiceHomeObj`. Its callbacks run inside the
  owning scheduler's turn and must stay short and nonblocking.
- An unknown call stops the service with `{bad_call, Request}`. A cast or info
  that does not decode is dropped. A callback panic exits with
  `{rust_panic, Message}`. `terminate` runs on a stop a callback returns and
  on `sys:terminate`; an exit signal, including VM shutdown, ends the service
  without it, as a `gen_server` that does not trap exits. `StopWithReply` runs `terminate` before the reply
  is sent, and a panicking `terminate` still replies.
- Deferred and serialized async replies:
  - `TypedCallReply::defer(fut)` releases `&mut self` immediately so subsequent
    mailbox messages continue processing while an independent `Send + 'static`
    future resolves and delivers the reply.
  - `AsyncHandleCall<R>` (`async_calls![...]` with `SerializedServiceContext`)
    runs inside a single pinned `AsyncFutureHome` actor loop without `unsafe`
    lifetime erasure, holding exclusive `&mut self` across `.await` points
    (`apply_typed_caught`, `call`, `sleep`, timers, and monitors) with zero
    concurrent mailbox interleaving until `handle_call` resolves.
  - Callbacks can also return `NoReply`, take the `ReplyTo` with
    `ServiceContext::take_reply_to`, and answer with `Node::reply`. A reply
    after the caller's timeout is dropped (`tests/late_reply.rs`).
- `ServiceContext` sends, arms and cancels timers, and monitors. It has no
  link operation. The sends and replies of a turn leave as the service's own
  sends when its step returns (`raw_gen_server::TurnSends`), so `send_self`
  arrives after the current callback.
- `sys` requests: suspend, resume, `get_state` (`$opaque`), `get_status`, and
  `terminate` are answered; `replace_state` fails with `notsup`. The status
  names `dreamvm_native_service` as the module and builds its dictionary item
  from `$initial_call` and `$ancestors` only, the entries `proc_lib` records
  for a `gen_server`; it is not the process's own dictionary, which the service
  home does not read.
- `TypedHibernate` adds a dormant state, entered on a hibernate action or an
  idle `HibernateAfter::After` deadline and resumed before the next message.
- `ServiceSpec` is a repeatable start description (`typed`,
  `typed_with_init`, `typed_async`, the hibernating variants, `gen_server`,
  `hibernating_gen_server`, and `registered`). `spawn_service_home` reserves
  the pid, registers the name, runs the initializer on the spawning thread,
  and enqueues the home. Initializer failure releases the pid and name and
  returns `SpawnError::InitFailed` with the exact encoded reason; a panic
  returns `FactoryPanicked`. An async initializer is driven by the spawner
  inside the VM's Tokio context, with no deadline unless built with
  `*_with_init_timeout`. `ServiceStart` is the one-shot form for an
  already-built value and is not accepted by `Child::service`.

### Raw gen_servers (`src/raw_gen_server.rs`)

`raw_gen_server::GenServer` callbacks see requests, casts and infos as
`erly_etf::Term` and answer with `erly-genserver-core`'s `Timeout`,
`SystemMessage` and `SysReply` vocabulary. `RawGenServerHome` follows
`gen_server.erl`: `init/1` runs after name registration and before the spawn
returns, `init_continue` before the first message, a receive timeout delivers
`timeout` unless a message arrives first, `sys:suspend/1` defers ordinary
messages, `sys:get_status/1` omits the state item unless `handle_sys` answers,
and a trapped `{'EXIT', Parent, Reason}` runs `terminate` and exits. A panic
exits with `{rust_panic, Message}`. `Context` sends (as the service's own
sends when the step returns, like its replies), arms timers, monitors,
and prepares same-pid imports; `Hibernate` adds dormant state.

`src/core_host/gen_server.rs` holds the lower typed driver
(`CoreTypedService`, `CoreNode::spawn_service`) used by core-level tests and
`dreamvm-native`.

### Supervision (`src/sdk.rs`: `SupervisorSpec`, `Child`, `SupervisorHandle`)

- A Rust supervisor is a fiber process that traps exits
  (`run_supervisor_fiber`). `SupervisorSpec::new` is `one_for_one` with
  intensity 1 in 5 s and `auto_shutdown => never`; `one_for_all` and
  `rest_for_one` are also supported. Value types (`RestartType`, `ChildType`,
  `AutoShutdown`, `Modules`) come from `erly-supervisor-host-core`.
- `SupervisorSpec::validate` applies OTP's checks in `supervisor.erl` order:
  zero period, significant child under `auto_shutdown => never`, significant
  permanent child, duplicate child id. The supervisor validates after
  registering its name and releases it on rejection.
- `Child::process` takes a `ProcessSpec` factory and `Child::service` a
  `ServiceSpec`; both default to permanent workers with a 5 s shutdown.
  `Child::supervisor` nests a tree with `Shutdown::Infinity`. Factories run
  for the first start and every restart; a factory panic is a failed start
  (`SpawnError::FactoryPanicked`).
- Initial children start in order; if one fails, the started ones stop in
  reverse and `spawn_supervisor` returns `SpecError::InitialChild`. Stopping a
  child sends `shutdown` and escalates to `kill` after a `Shutdown::Timeout`;
  `BrutalKill` kills the child's whole subtree. Exits that arrive while the
  supervisor waits for one child are kept and handled afterwards.
- `SupervisorHandle` sends commands to the supervisor fiber: `start_child`,
  `terminate_child`, `restart_child`, `delete_child`, `children` and
  `count_children`, each with a blocking twin. They answer as
  `supervisor.erl` does. `start_child` checks the child's `significant` rules
  before its id (`InvalidChild`), then reports a running id as
  `AlreadyStarted` with its process and a stopped one as `AlreadyPresent`; a
  failed start saves no specification. `restart_child` and `delete_child`
  reject a running child (`Running`). `terminate_child` keeps the
  specification, except a temporary child's, and is `Ok` for a stopped child.
  `children` lists the most recently started child first. A
  `Shutdown::Timeout` past the clock's range waits as `Infinity` does.

### Core VM (`src/core_host/homes.rs`, `src/core_host/native_pool.rs`)

- `CoreVm::start` (with `beam`) builds the `CodeServer`, loads the support
  modules and OTP's preloaded modules, starts `dreamvm-core-exec`'s
  `MultiSchedulerPool`, and installs `HostBeamSubsystems` as the directory's
  `CoreSubsystemHooks`: ETS, file, socket and port registries, the Rustler NIF
  lease, OS signal and `prim_tty` bindings, and per-thread VM settings.
  Scheduler thread start installs those thread bindings and stop clears them.
  File reads of embedded and archive paths are served from the `CodePath`
  through `CoreFileRegistry`'s virtual filesystem hooks.
- `CoreVm::start_native`, and `CoreVm::start` without `beam`, run
  `NativeActorPool`: one `dream-native-sched-N` thread per scheduler driving
  Rust homes on `dreamvm-core-actor` without bytecode.
- `CoreVm::attach` hosts Rust processes on a VM whose schedulers another
  runtime owns, sharing its directory, atoms, node table and resources.
  Stopping it stops only its own timers, thread homes and resource owners.
- `CoreNodeInner` owns the per-VM state: atoms, node table, directory,
  resources, resource owner registry, environment, thread pool, timers, fiber
  wake queue, Tokio handle, OS signal claim and traps, code server and path,
  and the pool backend. `CoreNodeInner::shutdown` runs once: drain up to the
  timeout, join the pool, close BEAM subsystem resources, stop timers and the
  owner registry, join thread homes, drain finalizers, and release OS signals.
- `CoreSimVm` wraps `SimCluster` for deterministic tests, and `SnapshotVm`
  re-exports `dreamvm::CoreVm` together with `PrevalidatedBootImage` and the
  sandboxed isolate types (`IsolateConfig`, `IsolateMemoryQuota`,
  `VirtualIoRealm`, `IsolateBridge`, `IsolateSchedulerPool`, and `AuditSink`) so
  `dreamvm-native` exposes `.rodata` snapshot boot and capability-gated isolates
  under the `beam` feature without adding a direct `dreamvm` facade dependency.

### BEAM entry points (`src/native_children.rs`, `src/native_info.rs`, `src/blocking_pool_info.rs`, `src/code_info.rs`, `src/support_modules.rs`)

- `support_modules.rs` lists the committed `.beam` images built from
  `sources/` by `cargo xtask gen-fixtures`, with provenance:
  `__dreamvm_host` (`set_trap_exit/1` and `raise_exit/1`, which a fiber home
  runs in its own process), `dreamvm` (`spawn_native/2,3` and stubs for
  VM-supplied functions, including `dreamvm:top/0,1` with `grains => true`),
  `dreamvm_native` (`get_state/1,2`), `dreamvm_debug`, `dreamvm_sim`,
  `dreamvm_grain` and `Elixir.DreamVm.Grain` (the BEAM and Elixir virtual actor
  behaviours and facades), `dreamvm_host_init`, and `dreamvm_boot_driver`.
  `dreamvm_user_io` comes from [`dreamvm-core-exec`](dreamvm-core-exec.md)'s
  fixtures. `dreamvm:build_info/0` and `resource_info/0,1`
  are implemented in [`dreamvm-bif-stdlib`](dreamvm-bif-stdlib.md).
- `dev_handoff.rs` (`pub mod dev`) provides safe POSIX `SCM_RIGHTS` listener
  registration and handoff (`take_or_bind_listener`, `send_listener_scm_rights`,
  `recv_listener_scm_rights`) across outer host rebuilds in both `native-processes`
  and `beam` builds, and `VmConfig::enable_dev_reload` enables generational
  reload hooks on `CodeServer` (ADR 0066).
- `dreamvm:spawn_native/2,3` calls `'__dreamvm_host':start_native_child/6`
  with the caller's `group_leader()` and proc_lib ancestry
  (`[RegisteredNameOrPid | '$ancestors']`). The child starts as a
  `proc_lib:start_link/3` child does: with that group leader and with
  `'$ancestors'` and `'$initial_call'` (`{dreamvm_native_service, init, 1}`)
  in its dictionary (`PendingSpawn::dictionary`). A service whose dictionary
  holds `'$initial_call'` and that stops with a reason other than `normal`
  ends inside `proc_lib:wake_up/3` when `proc_lib` is loaded (`polyglot.rs`):
  OTP's own frame logs `proc_lib:crash_report/4`, with the process's links,
  neighbours and dictionary and the stack the exit was raised from, for any
  reason but `shutdown` and `{shutdown, _}`, and the process exits with
  `Reason`. A typed service exits through `'__dreamvm_host':stop_service/5`,
  which first logs `gen_server`'s `{gen_server, terminate}` report: its name,
  the call request or message it was handling, `'$opaque'` as its state, the
  reason, and the calling client's stacktrace (`gen_server_exit`); other
  services exit through `'__dreamvm_host':raise_exit/1` (`proc_lib_exit`). A
  `kill` is a signal and is not reported.
  The BIF answers at once for a registered name (`{error, {already_started,
  Pid}}`), a VM-provided type (`VmNativeChildren`, started directly), or an
  unknown type (raised as `{unknown_native_type, Type, KnownTypes}`). For a
  link-time `CompiledNativeChildRegistration` it copies the arguments,
  returns `pending`, and a `dream-spawn-native` thread runs `prepare` and the
  service start, then sends `{Ref, Result}` to the caller. The child links to
  the caller. Results are `{ok, Pid}`, `{error, badarg}`, `{error,
  {rust_panic, Message}}`, `{error, Reason}`, or `{error, notsup}` without a
  host. Duplicate type names panic when the index is first built.
- `NativeChildHost` maps a VM's atom table to its `Node` in a process-wide
  table of weak references. A `Vm` registers its own host;
  `NativeChildAttachment::attach` registers one for another runtime's VM.
- `'__dreamvm_host':halt_vm/1` stops the VM from a `dream-halt` thread and
  records the status.
- `dreamvm:native_info/0,1` pages `{Pid, Type}` rows for Rust processes or
  describes one pid; `dreamvm:blocking_pool_info/0` reports the thread pool's
  permits in use against the configured ceiling; `dreamvm:code_info/0,1`
  (`src/code_info.rs`) reads non-blocking `< 200 us` snapshots of unpurged `old`
  modules, lingering PIDs and source lines (`PidSlotDirectory::lingering_processes_for_mod_id`),
  loaded dev native crate generations, resource layout hashes, stale resource
  counts, and dangling BEAM imports without calling `sys:get_state/2`.

### Embedded `init` and application boot (`src/sdk.rs`, `sources/dreamvm_host_init.erl`)

An embedded VM starts `dreamvm_host_init` as `init` before user code. It
answers `get_arguments`, `get_argument`, `get_plain_arguments`, `get_status`
and `notify_when_started` from `VmConfig::argument` and `plain_arguments`
plus the `-root`, `-bindir`, `-progname` and `-home` flags that `erlexec`
would add, and `script_id`, `ensure_loaded`, the config-fd and script-name
calls, and `make_permanent` as init.erl's started state does; core-exec
answers `fetch_loaded` natively. It sets `-user dreamvm_user_io` unless `user`
or `nouser` is given. `init:stop/1` shuts the kernel processes down and halts
the VM.

`boot_applications` builds one `dreamvm_boot_driver` script
(`sources/dreamvm_boot_driver.erl`): OTP's real `erl_prim_loader` and
`erts_code_purger`, the loader path set to the VM code path as init's
`start_prim_loader/3` does, `application_controller` from `kernel.app`, the
logger handler, `ensure_application_started` for `kernel`, `stdlib` and each
requested application, and `code:add_pathsz` with the VM's path after
`kernel`. `init` runs the script in a boot process (60 s), and a failure
becomes `BootError::Beam` at `BeamBootStage::ApplicationBoot` with the OTP
reason. Without applications only `init` is registered. While no
`code_server` runs, the VM stays the code loader (`CodeServer::keep_autoload`).

The CLI boots OTP's real `init` through `init:boot/1` and does not load this
module. `dreamvm_host_init` is a scriptless stand-in for `init:boot/1`;
converging the embedded host on the CLI's boot (a generated boot script run
by `erl_init:start/2`, with the host's applications and logger handler as
boot-time applies) would retire it and `dreamvm_boot_driver`, and the backlog
tracks that convergence.

### Distribution seams (`src/distribution.rs`)

`CoreVm::dir`, `atoms` and `nodes` expose the shared tables.
`CoreVm::adopt_creation` and `VmIdentityCell::adopt` set the creation for
Rust-side pids and the code server's `VmIdentity`. `distribution_parts`
returns `DistributionParts` with the local fun resolver and `system_logger`
lookup. `install_external_subsystem_hooks` sets one upper-layer
`CoreSubsystemHooks` in a `OnceLock`; `HostBeamSubsystems` forwards scheduler
start and stop and process exits to it and returns it from `dist_delegate`.
`dreamvm-cluster` installs its `NodeVmHooks` here; see the
[cluster scope](dreamvm-cluster.md).

### Subsystem and VM modules (`core_vm`, `isolate`, `snapshot`, `embedded_node`, `config`, `logging`, `dev_reload`)

- `src/core_vm.rs`: low-level multi-scheduler BEAM virtual machine (`CoreVm` /
  `SnapshotVm`), `CodePath` autoloading, `boot_through_init`, and `CoreJitBackend`
  hooks.
- `src/isolate.rs`: multi-tenant sandboxed `CoreVm` isolates, `IsolateMemoryQuota`,
  `IsolateFuelBudget`, `VirtualIoRealm`, `SignedCodeVerifier`, and `IsolateBridge`.
- `src/snapshot.rs`: SHA-256-verified binary and `64 B`-aligned `.rodata`
  `PrevalidatedBootImage` capture and zero-copy restoration.
- `src/embedded_node.rs` (`feature = "cluster"`): `NamedVm`, `VmCluster`, and
  `VmNodeExt` pairing an embedded `Vm` with [`dreamvm-cluster`](dreamvm-cluster.md).
- `src/grain_host.rs` (`feature = "grains"`): per-VM `GrainHost` runtime
  coordinating single-activation and `StatelessWorker` virtual actors on both
  `Node` and standalone `CoreVm`, synchronous `SyncGrainSpec` (`0` `tokio`) and
  async `GrainSpec` (`tokio`) handlers with borrow-bounded `state` / `update`
  closures (never holding `&mut State` across `.await`), polyglot
  `call_dynamic_grain` / `cast_dynamic_grain` invocation, `None` / `CallChain` /
  `Interleave` reentrancy, deterministic `DurabilityMode::Journal`
  `EffectCompletion` crash replay, `RequestId` retry coalescing and
  snapshot-persisted deduplication, durable `ReminderId` scheduling, chained
  `upcast` and `upcast_entry` migrations plus background `rewrite_grain_type`,
  `Consistency` quorum-lease fencing vs `Availability` branch `MERGE`
  reconciliation, Top-K `HotGrainSnapshot` observability (`dreamvm:top(#{grains => true})`),
  and multi-node arbiter routing and `<= 64 KiB` live state teleportation
  (`Node::enable_grain_cluster` when `cluster` is enabled).
- `src/grain_beam.rs` (`all(feature = "beam-core", feature = "grains")`): BEAM
  `-behaviour(dreamvm_grain)` and Elixir `DreamVm.Grain` execution over real
  BEAM `Actor` processes (`0` `tokio` required), `state_rev: u64` lost-update
  protection across `call_chain` and `interleave` reentrancy (`state/0`,
  `put_state/1`, `call_and_continue`, and `{error, {reentrant_state_conflict,
  StartRev, CurrentRev}}` rejection), `DREAM_GRAIN_SNAP_V1` dual-lane
  `[RawWord]` fast-lane and portable ETF snapshot packing and restoration via
  [`dreamvm-core-heap`](dreamvm-core-heap.md), `dreamvm_grain:*` `TrustedNode`
  BIF registrations (`SandboxSurface::PureScript` sandboxes reject access), and
  seamless `Rust <-> Erlang/Elixir` calls and live cluster migration
  (`tests/grain_beam_and_polyglot.rs`).
- `src/config/`: unified `dream.toml`, `vm.args`, `sys.config`, and `.app`
  configuration loading and 8-rung precedence resolution (`feature = "config"`).
- `src/logging/`: OTP `logger` handler bridge, `tracing` subscriber and file
  rotation, and CBOR/text crashdump readers and writers (`feature = "logging"`).
- `src/dev_reload/`: dev-only `64 B` `.dreamvm_abi_stamp`, `RTLD_NODELETE`
  `dlopen` leaf `cdylib` hot-reload, and `SCM_RIGHTS` listener handoff (`ADR 0066`,
  `feature = "dev-reload"`).

### Smaller modules

- `src/compile.rs`: `Node::compile_and_load` runs `erl_scan:string/1`,
  `erl_parse:parse_form/1` per form, `compile:forms/2` and
  `erlang:load_module/2` under one deadline, reporting `CompileError` by
  `CompileStage`.
- `src/child_commands.rs`: `ChildCommandPolicy` gives one VM a private
  directory of command names that start the embedding executable (symbolic
  links on Unix; hard links or copies elsewhere), prepends it to the VM's
  `PATH`, and supplies a private `HOME` when none is set. `ChildCommandGuard`
  removes it with the VM, and a process-exit cleanup registration removes it
  on a hard exit.
- `src/scheduler_topology.rs`: `SchedulerTopology` validates
  `1 <= online <= total <= MAX_SCHEDULERS` (1024). `VmConfig::scheduler_topology`
  starts the total and sets the online count on the process directory, as
  `erl +S Total:Online` does.
- `src/blocking.rs`: `blocking::run` panics on a DREAM scheduler thread or
  fiber, and uses `block_in_place` elsewhere.
- `src/boot_error.rs`: `BootError` has the same shape in every feature mode;
  BEAM failures are `BootError::Beam(BeamBootError)` with a `BeamBootStage`
  and typed source accessors.
- `src/compat_report.rs`: `CompatReport` and `dreamvm:compat_report/0` expose
  build-embedded toolchain pins (`otp-matrix.toml`, `mise.toml`, and
  `rust-toolchain.toml`), live linked native BIF and `beam-compat-matrix.md`
  counts, active runtime capabilities (including `c-openssl` and `c-pcre2`
  backend flags), and explicit architectural boundaries, shared with
  `dreamvm doctor --compat`.

## State scope

Per-VM state lives in `CoreNodeInner`, `HostBeamSubsystems` and `Vm`, and is
released with the VM; handles carry their VM, so equal pid values from two VMs
do not alias. Process-wide state is limited to link-time inventories
(`CompiledNativeChildRegistration`, BIF and import registrations), the
`NativeChildHost` table of weak references, the process-exit cleanup registry,
the single OS signal owner, and `OriginAlloc` category counters. Scheduler
thread-locals are bound per VM by `on_scheduler_thread_start` and cleared on
stop.

## Out of scope

### Out of domain

- **Actor state, mailboxes, signals, and the pid directory.**
  [`dreamvm-core-actor`](dreamvm-core-actor.md).
- **BEAM execution, the scheduler pool, and same-pid apply turns.**
  [`dreamvm-core-exec`](dreamvm-core-exec.md).
- **Term codecs, `#[import]` registrations, and resources.**
  [`dreamvm-nif`](dreamvm-nif.md) and
  [`dreamvm-resources`](dreamvm-resources.md).
- **The fiber context API.** [`dreamvm-fiber`](dreamvm-fiber.md).
- **Code loading, bundles, and code paths.**
  [`dreamvm-core-code`](dreamvm-core-code.md).
- **Distribution wire framing, EPMD, and peer coordination.**
  [`dreamvm-cluster`](dreamvm-cluster.md).
- **Native `os_mon` workers.** Provided by [`dreamvm-bif-io`](dreamvm-bif-io.md)
  (`os-mon` feature) through `NativeChildAttachment`.
- **The public SDK facade.** [`dreamvm`](dreamvm.md).
- **`pg` and `global`.** OTP's own `pg.beam` and `global.beam` serve them
  (`tests/pg_beam_membership.rs`, `tests/global_beam_names.rs`).

### Current limitations

- Shutdown deadlines do not preempt Rust code on a scheduler thread. A
  blocking fiber, service callback, or BIF delays the drain and the final
  join.
- Mailboxes are unbounded, as in OTP. Rust-owned memory and off-scheduler work
  are outside BEAM heap and reduction accounting.
- Coexisting VMs share one OS process: the allocator, the OS signal owner,
  the `OriginAlloc` counters that `Node::memory_stats` reads, and the
  sequences behind `erlang:unique_integer/0,1` and `erlang:now/0`. Each VM
  still gets OTP's per-instance guarantees, unique and strictly increasing
  values, but not a sequence of its own. This is not an isolation boundary.
- Timers from Rust contexts (`send_after`, `start_timer`) take local
  destinations only.
- A typed service's `{gen_server, terminate}` report goes out after the reply
  of a call that stops with one, where OTP replies after logging. The report's
  logger metadata names `'__dreamvm_host'` rather than `gen_server`, and a raw
  service logs only `proc_lib`'s crash report. `sys:get_status/1` still builds
  its `'$ancestors'` item from the link parent alone.
- `compile_and_load` has no `epp` or file context: no includes and no source
  chunks.
- Rust supervisors have no `simple_one_for_one` and no `{M, F, A}` children;
  put BEAM children under an Erlang or Elixir supervisor, which can own a Rust
  service through `dreamvm:spawn_native/3`.

Durable product work belongs in the [backlog](../process/backlog.md) or the
[Rust interop issue register](../process/rust-interop-known-issues.md).

## Runtime stance

`#![deny(unsafe_code)]` at crate root, with `#![forbid(unsafe_code)]` across
every submodule except the single `< 150`-line audited `src/dev_reload/dlopen_ffi.rs`
module (`ADR 0066`, compiled only on Unix debug builds when `dev-reload` is
enabled). Process bodies and async initializers run inside the VM's Tokio
context when `tokio` is enabled, or on `std::sync` primitives in `beam-core`.

## Verification

```console
cargo test -p dreamvm-host-runtime
cargo test -p dreamvm-host-runtime --no-default-features --features native-processes
cargo test --manifest-path examples/native-supervision/Cargo.toml
cargo test --manifest-path examples/process-homes/Cargo.toml
```

- Embedding and `Node`: `application_boot.rs`, `embedded_application_boot.rs`,
  `embed_runtime_compile.rs`, `compile_and_load.rs`, `environment_config.rs`,
  `host_init.rs`, `node_dest.rs`, `eval_errors.rs`, `owned_term_eval.rs`,
  `vm_context_isolation.rs`, `multi_vm_isolation.rs`, `vm_limits.rs`,
  `distribution_seams.rs`.
- Services and supervision: `raw_gen_server.rs`, `raw_gen_server_native.rs`,
  `typed_hibernation.rs`, `typed_init_timeout.rs`, `typed_stop.rs`,
  `async_service_init.rs`, `late_reply.rs`, `supervisor_dynamic_children.rs`,
  `supervisor_restart_limits.rs`, `supervisor_group_temporary.rs`,
  `supervisor_same_shard.rs`, `supervisor_spec_ui.rs`.
- Process homes: `core_polyglot_homes_and_hosts.rs`, `native_receive_trace.rs`
  (`'receive'` and `send` trace events of every home, against pinned OTP),
  `native_home_semantics.rs`, `async_tokio_context.rs`, `with_process.rs`,
  `process_effects.rs`, `service_context_effects.rs`, `same_pid_apply.rs`,
  `same_pid_apply_unread.rs`, `os_signals.rs`, `process_spec_ui.rs`.
- BEAM entry points and OTP services: `native_spawn.rs`,
  `native_crash_report.rs` (proc_lib crash reports of a Rust service under a
  real application, against pinned OTP), `dreamvm_info.rs`,
  `dreamvm_native_get_state.rs`, `bif_contract.rs`, `on_load_failure.rs`,
  `registered_before_start.rs`, `otp_services_from_rust.rs`,
  `pg_beam_membership.rs`, `global_beam_names.rs`.
- `dreamvm-cli`'s `tests/dreamvm_module_resolution.rs` checks that the
  `dreamvm` export table names every function the VM supplies and that calls
  reach the VM's implementation rather than the stub.

Probe modules are committed `.beam` fixtures from
`dreamvm-test-support`. Tests that need the
pinned OTP installation find it through `dreamvm-test` (`toolchain`). Broader
validation cadence follows the [working loop](../process/loop.md).
