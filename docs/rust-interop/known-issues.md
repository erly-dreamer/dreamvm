# Rust interop issue register

This is the maintainer register for confirmed Rust interoperability defects,
missing runtime mechanisms, and sharp edges. User-visible deployment limits are
summarized in [Known limitations](../known-limitations.md). Planned work belongs
in the [interop backlog](../process/backlog.md#1-the-interop-buildout).

Delete an entry when it is fixed. Git history records the fix; this page does
not keep resolved items.

## Correctness defects

### Native outbound sends bypass sender-side trace events

Receive tracing works across the async, thread, fiber, and typed gen-server
homes. A traced BEAM sender also emits the ordinary `send` event when its
destination is native. Outbound native sends are incomplete: fiber
`Desire::Send` and host `HostOp::Send` routes deliver outside the interpreter
hook that emits `erlang:trace/3` sender events.

Evidence: `native_receive_trace.rs` covers native receives,
`send_trace_fires_when_the_target_is_a_native_process` covers a BEAM sender,
and the scheduler's `Desire::Send` and `apply_host_send` paths have no matching
send-event emission. Owner: native send routing and tracing in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### Fibers cannot run during the daemon's synchronous boot shim

The daemon drives boot on one thread and later moves the scheduler to its final
thread. Fiber polling is deliberately deferred until that move to preserve the
coroutine thread-pin invariant. A synchronous `-eval`, `-s`, or `-run` action
that spawns a fiber and waits for it therefore cannot complete before the serve
loop starts; a following halt can prevent the fiber from running at all.

Evidence: `Scheduler::set_defer_fiber_polls` documents the behavior and
`daemon_cmd.rs` brackets boot with that mechanism. Owner: CLI scheduler
lifecycle; tracked in the [interop backlog](../process/backlog.md#1-the-interop-buildout).

The same constraint is the sole init-handshake exception for
`dreamvm:spawn_native`: runtime-phase fiber spawns wait off-scheduler for the
body acknowledgement, but a boot-deferred fiber must acknowledge after
pid/name/link creation because its body cannot legally run yet. A pre-ack body
failure during that phase therefore remains a later linked exit. Closing the
exception requires running boot on the scheduler's final thread.

## Missing runtime mechanisms

### `AwaitMailbox` is call-through, not native suspend-and-resume

A BIF returning `NativeOutcome::AwaitMailbox` parks the BEAM caller and later
places the matching reply in that caller's `X[0]`. The native body is not
resumed, so it cannot decode the reply, update native state, or demonitor. Use a
fiber when native code must continue after the reply.

Evidence: `dreamvm-tokenboard::config_cache` demonstrates the boundary and
`tokenboard_native_gen_call` covers the caller-facing path. Owner: the
in-scheduler native receive context in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### Embedded distribution has no reusable driver

`DreamConfig` starts local VMs. Node naming, EPMD, listeners, distribution
polling, reconnects, queue drains, and distributed shutdown remain composed in
the CLI daemon. Until that orchestration moves behind host-runtime, an
application cannot create a named embedded node or a local in-process cluster
through the SDK.

Owner: host-runtime composition; tracked in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### Embedded profiles do not boot applications

Adding OTP or Elixir code paths makes modules loadable but does not start the
application controller. APIs such as `Code.compile_string/1` that depend on the
`:elixir` application's ETS state therefore fail even though evaluator-only
Elixir code works.

Evidence: the backlog records the `application_controller` `noproc` result and
the working evaluator path. Owner: embedded boot profiles in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### Assembly is not hermetic or development-aware

`dreamvm build` drives host-installed Cargo, Mix, rebar3, and Gleam tools. It
does not acquire pinned toolchains, isolate or replay their object caches, offer
a locked offline mode, or select a Cargo target. `dream.build.lock` records the
generated Cargo graph; each BEAM producer keeps its own native lock.

The application bundle is an immutable production baseline. Loose `-pa`,
`-pz`, `ERL_LIBS`, and configured code paths work separately, but the assembly
model has no explicit filesystem overlay, precedence contract, watch mode, or
invalidation path for Mix recompilation and Phoenix code reload.

Owner: mixed-language assembly and code loading in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### Callback-requested hibernation is unavailable

Native services support idle `hibernate_after`, but a callback cannot return
the OTP `hibernate` action because `erly_genserver_core::Timeout` has no matching
variant. The change belongs in erly before DREAM can expose it.

Evidence: `dreamvm-host-runtime::hibernate` documents the missing action.
Owner: `erly-genserver-core`, tracked in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### Resolver-backed fiber destinations remain local-only

Fibers can send and call concrete remote pids. Destinations requiring runtime
resolution, including `{Name, Node}`, `global`, and `via`, resolve only locally.
The SDK must reuse the existing resolution contracts rather than add a second
routing path.

Owner: fiber effects and host-runtime routing in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### The process-home effect surfaces are incomplete

Fibers provide receive, sleep, self, send, call, multi-call, and PG monitoring.
They do not yet expose eval, standalone links or process monitoring,
demonitoring, or native timer verbs. Async and thread contexts expose self and
receive; they use a captured `Node` for calls and replies, but likewise have no
standalone lifecycle effects.

Evidence: `dreamvm-fiber::handle`, `AsyncCtx`, `ThreadCtx`, and `Node` enumerate
the current effect surfaces. Owner: native process homes in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### Typed import execution modes are not exposed consistently

`beam_module` generates synchronous wrappers. The application-facing `Node`
host always runs those calls through blocking isolated eval, including imports
marked `#[import(inline)]`. The in-scheduler `EnvImportHost` is not exported by
the application facade and has the inverse constraint: it runs every import
inline, including plain `#[import]`. Changing the attribute therefore does not
currently change execution through either host.

There is also no generated async wrapper, and strict import validation can only
be selected with `DREAM_STRICT_IMPORTS` before VM construction rather than
through `DreamConfig`.

Evidence: the `beam_module` expansion in `dreamvm-nif-derive`, the `ImportHost`
implementations for `Node` and `EnvImportHost`, and the import boot/reload tests.
Owner: native import facade and host-runtime configuration in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### `dreamvm_native:get_state/1` has no client wrapper

OTP `sys:get_state/1` can inspect a typed native gen_server today. The planned
DREAM wrapper, which returns `'$busy'` instead of exiting on timeout, still
needs a trapping client request and timeout path. It is not part of the shipped
surface.

Evidence: the omission is enforced by the generated surface inventory. Owner:
native observability in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### Rust introspection types have no application-facing readers

`dreamvm-native` exports `ProcessSummary` and `MemoryStats`, but the direct
read methods live on component-level `Env` and `DreamSubstrateTx` types. The
application-facing `Node` has no corresponding methods. `TypedTable` is also
exported, but its constructors require the ETS registry and options types, and
`Dream` and `Node` do not provide an application-facing registry handle.

An application can query the BEAM functions through `Node::eval`, but it
cannot use these typed exports through the one-dependency facade.

Owner: native facade and host-runtime introspection in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

## Test and runtime sharp edges

### Native process homes lack a shared end-to-end performance rig

The public SDK ships typed services plus async, thread, and fiber process
homes, but no maintained benchmark sends the same representative typed
protocol through each applicable home. The existing eval and BEAM gen-server
benchmarks measure different paths. `spikes/boundary-matrix/` contains an older
machine-specific experiment whose native-service result was composed rather
than measured end to end.

A useful rig should separate codec cost from the full round trip, cover small
control terms and shared binary payloads, and report latency under realistic
concurrency. It should not rank homes whose scheduling contracts make the
workload invalid.

Owner: native interop performance coverage in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### Assembly producers lack one combined clean-copy acceptance

Strict tests separately copy and run an explicit application bundle, a locked
Mix graph, and a combined rebar3/Gleam graph without their build inputs. No
single acceptance build combines all three producer kinds and native Rust code,
so duplicate identity, ordering, and provenance interactions across the whole
manifest remain unproved.

Owner: CLI assembly acceptance in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### Fiber parking polls every scheduler pass

A parked fiber keeps its trap published and is polled by
`resume_completed_traps` on each scheduler pass. This is correct but prevents a
fully idle VM with a sleeping fiber from parking efficiently. Event-driven
wakeup needs mailbox and timer wake sites to republish the fiber trap.

Evidence: `resume_completed_traps` and `poll_fiber_trap` in
`dreamvm-sched`. Owner: experimental fiber runtime in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### VM environments are Unicode-only

The VM environment store uses `String`. A host snapshot skips Unix entries with
non-Unicode keys or values, so child processes may receive less environment data
than a process spawned directly by the host. The stock CLI also has no empty or
explicit environment policy corresponding to `DreamConfig::beam_environment`.

Evidence: `env_store::host_snapshot_skips_non_unicode_pairs` and
`environment_config.rs`. Owner: environment boundary in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### DREAM-as-remsh-client is not verified

The CLI forwards `-remsh`, and OTP-client-to-DREAM-target behavior is covered.
There is no DREAM-client PTY differential, so client support must not be claimed
until that test exists. This is a verification gap, not evidence of a runtime
defect.

Owner: the existing [contingent distribution backlog
entry](../process/backlog.md#contingent--fix-on-trigger-narrowed-non-surprises-only).

### Internal logging modules use the old prefix

The internal BIF `dream_internal:emit_log_event/1` and its
`dream_log_handler` callback module predate the `dreamvm` naming convention.
Renaming them requires updating and regenerating the handler fixture together.

Owner: logging bridge cleanup in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).
