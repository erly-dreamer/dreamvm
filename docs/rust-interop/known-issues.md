# Rust interop issue register

This is the maintainer register for confirmed Rust interoperability defects,
missing runtime mechanisms, and sharp edges. User-visible deployment limits are
summarized in [Known limitations](../known-limitations.md). Planned work belongs
in the [interop backlog](../process/backlog.md#1-the-interop-buildout).

Delete an entry when it is fixed. Git history records the fix; this page does
not keep resolved items.

## Correctness defects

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

Runtime inspection is self-contained: `dreamvm doctor` validates the selected
embedded profile and assembled provenance without requiring the build checkout
or external BEAM tools. The remaining issue is on the production side:

`dreamvm build` drives host-installed Cargo, Mix, rebar3, and Gleam tools. It
does not acquire pinned toolchains, isolate or replay their object caches, or
offer a locked offline mode. It can select an explicit Rust target, but
`dream.build.lock` still records only the generated Cargo graph; each BEAM
producer keeps its own native lock.

The application bundle is an immutable production baseline. Loose `-pa`,
`-pz`, `ERL_LIBS`, and configured code paths work separately, but the assembly
model has no explicit filesystem overlay, precedence contract, watch mode, or
invalidation path for Mix recompilation and Phoenix code reload.

Owner: mixed-language assembly and code loading in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### Non-interactive standard input is reported as EOF

The no-TTY `dreamvm_user_io` server writes output but answers every input
request with `eof`; it does not read the process's standard-input pipe. This
breaks programs that use `-noshell` without `-noinput`, including piped escripts
and Mix's OS-partition dependency compiler. Each `deps.partition` worker starts
an input watchdog with `IO.gets/1`, sees the false EOF, and halts before it can
connect to the parent compiler.

Evidence: a generated application running `mix deps.compile --force` with two
fresh local path dependencies and
`MIX_OS_DEPS_COMPILE_PARTITION_COUNT=2` starts both partition workers, then the
parent reports that neither connected. The alias child test in
`dream_build_child_tools` covers the working child-tool routing independently.
Owner: non-interactive kernel I/O in `dreamvm-cli` and `dreamvm-sched`.

### Callback-requested hibernation is unavailable

Native services support idle `hibernate_after`, but a callback cannot return
the OTP `hibernate` action because `erly_genserver_core::Timeout` has no matching
variant. The change belongs in erly before DREAM can expose it.

Evidence: `dreamvm-host-runtime::hibernate` documents the missing action.
Owner: `erly-genserver-core`, tracked in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### `global` and `via` fiber destinations need callback support

Fiber sends and calls use the process table's canonical route for concrete
pids, local names, and `{Name, Node}`. A local tuple resolves through the node
registry. A remote tuple uses a name-target distribution monitor and `REG_SEND`;
cancellation and cleanup preserve the name on `DEMONITOR_P`.

`global` and `via` still need their documented resolver callbacks to run inside
BEAM. Fibers cannot initiate and resume from such a callback yet. This should
reuse the BEAM contract rather than add a Rust-only resolver.

Owner: callback-to-BEAM effects in the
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

## Test and runtime sharp edges

### Fiber parking polls every scheduler pass

A parked fiber keeps its trap published and is polled by
`resume_completed_traps` on each scheduler pass. This is correct but prevents a
fully idle VM with a sleeping fiber from parking efficiently. Event-driven
wakeup needs mailbox and timer wake sites to republish the fiber trap.

Evidence: `resume_completed_traps` and `poll_fiber_trap` in
`dreamvm-sched`. Owner: experimental fiber runtime in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).
