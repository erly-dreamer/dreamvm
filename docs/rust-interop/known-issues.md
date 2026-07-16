# Rust interop issue register

This is the maintainer register for confirmed Rust interoperability defects,
missing runtime mechanisms, and sharp edges. User-visible deployment limits are
summarized in [Known limitations](../known-limitations.md). Planned work belongs
in the [interop backlog](../process/backlog.md#1-the-interop-buildout).

Delete an entry when it is fixed. Git history records the fix; this page does
not keep resolved items.

## Missing runtime mechanisms

### Embedded VMs cannot select a multi-scheduler topology

The daemon owns and drives a complete `SchedulerSet`, but the Rust embedding
runtime still owns one scheduler thread and one join handle. `VmConfig` does
not offer a scheduler-count builder because a larger value cannot yet be
honored.

The eventual configuration surface should use one validated topology value,
not independent integer fields: total and initially-online scheduler counts
must both be nonzero, the online count cannot exceed the total, and the total
needs a documented upper bound. That public contract should land with the
runtime ownership that makes it useful rather than reserve API names now.

Enabling the builder requires one runtime owner to construct every scheduler,
start and join every worker, route the public `Node` ingress across the set,
and preserve quiescence, graceful shutdown, borrowed-Tokio, and VM-local
service lifecycles. Native-only builds need an equivalent shared-kernel design;
`ProcessKernel` currently has no sibling constructor. Named distribution also
needs N-shard inbound routing before it can be combined with this surface.

Close this issue with external-facade coverage plus real N>1 process migration,
online-count, quiescence, application-shutdown, drop, startup-rollback, and
named-distribution tests. The runtime must reject a worker-thread launch
failure without leaving an earlier worker or owned Tokio runtime behind.

Owner: `dreamvm-host-runtime`, `dreamvm-sched`, and embedded distribution
composition.

### Minimal multi-scheduler shutdown cannot signal a migrated master

The embedded shutdown liveness check observes application masters through the
VM-wide live-pid set, so a master on a sibling scheduler keeps the bounded
drain open. The deliberately minimal fallback used when no OTP application
controller is running still delivers `exit(Master, shutdown)` by mutating the
driving scheduler's local process table. A fallback master that has migrated to
a sibling therefore remains live but never receives that signal.

The ordinary OTP boot does not use this fallback: its system-process
application controller is migration-pinned and performs the ordered master
shutdown itself. Before a controller-free BEAM runtime can combine managed
application rows with more than one embedded scheduler, the fallback must
either route the exit through the cross-scheduler signal path or make its
managed masters explicitly scheduler-bound. Close this issue with a committed
BEAM fixture whose parked fallback master migrates, receives the shutdown exit,
and is reaped by the bounded drain.

Owner: embedded scheduler topology and graceful shutdown.

### `os_mon` needs its observable services

DREAM currently starts `os_mon_sup` with no children and intercepts supported
`cpu_sup`, `memsup`, and `disksup` metric calls. This keeps monitoring clients
useful, but it is not equivalent to OTP 29.0.1. On Linux, OTP starts all three
registered workers. `memsup` and `disksup` retain their latest samples, run
periodic checks, deduplicate memory and disk alarms, and clear those alarms on
termination. Code that observes the supervision tree, calls the registered
services directly, or consumes `alarm_handler` therefore sees different
behavior on DREAM.

The compatible shape is three supervised native services backed by the readers
in [`dreamvm-bif-os-mon`](../crates/dreamvm-bif-os-mon.md). OTP's public modules
should remain ordinary BEAM clients of those registered services. Emulating the
private C-port and shell protocols is unnecessary; matching their observable
service behavior is required.

Raw and typed hosted services now receive a callback-scoped VM effect context
for sends and explicit timers. The remaining work is to implement the three
observable services with that context. Their periodic checks must use explicit
timers rather than receive timeouts, which reset when an ordinary message
arrives.

Close this issue with differential coverage for registered names and
`supervisor:which_children/1`, cached reads, interval changes, alarm
deduplication, service restart, and application-stop cleanup. The existing
[`os_mon_callback_probe`](../design/os-mon.md#maintaining-the-implementation)
covers application startup and metric shapes only.

Owner: native service runtime and `os_mon` compatibility in the
[interop buildout](../process/backlog.md#1-the-interop-buildout).

### Hosted-service termination needs a completion fence

A normal hosted-service exit currently removes the process and publishes its
`DOWN` before the drive task is guaranteed to finish `terminate`. A termination
callback therefore cannot promise that cleanup messages or timer cancellations
are ordered before observers see the process exit.

Graceful exit needs two phases. Mark the process exiting and deliver its final
event first; after `terminate` returns, enqueue its cleanup effects and a final
completion operation on the same host-effect lane. Only that completion should
remove the process and publish links and monitors. Untrappable kills, callback
panics, and process-isolation escape paths still need an immediate teardown
path. Until this fence exists, callback effect contexts are deliberately absent
from `terminate`.

Owner: hosted-service lifecycle in `dreamvm-host-runtime` and
`dreamvm-sched`.

### Assembly is not hermetic; development coverage is incomplete

Runtime inspection is self-contained: `dreamvm doctor` validates the selected
embedded profile and assembled provenance without requiring the build checkout
or external BEAM tools. Build inputs are not yet fully hermetic, and the
development workflows do not cover every supported BEAM language and framework.

`dreamvm build` drives host-installed Cargo and any explicit producer-tool
override. Its default Mix producer uses the current DREAM executable. Omitted
rebar3 and Gleam tools are version-checked against `mise.toml`, acquired from a
matching host executable or a checked official release, and kept in a
content-addressed cache. External producers use the DREAM executable for
standard Erlang and Elixir subprocesses. Mix build and dependency trees are
isolated per producer. `--package-cache` gives Hex, rebar3, and Gleam one
explicit persistent package-object root instead of their default user caches.
DREAM does not seed that cache, acquire Rust or full BEAM toolchains remotely,
or replay those broader inputs without network access. Registry credentials,
Git dependencies, other external tools, and network policy still come from the
build host.
`dreamvm build --locked` refuses changes to the generated Cargo graph, but it
is not an offline producer sandbox. `dream.build.lock` still records only that
Cargo graph; each BEAM producer keeps its own native lock.

The carried runtime archives solve reconstruction of an ordinary assembled
application. Creating a distribution with a different OTP or Elixir version
still relies on host-supplied inputs; pinned runtime acquisition and a
fine-grained content manifest remain open.

The application bundle is an immutable production baseline. Loose `-pa`,
`-pz`, `ERL_LIBS`, configured code paths, and Mix `_build` output take
precedence over it. The checked supervised-counter workflow recompiles changed
Elixir source and `priv` resources through the assembled executable. The
checked Erlang workflow likewise runs an external rebar3 archive through the
assembled OTP runtime and loads two changed source and `priv` revisions ahead
of the bundle without host `erl` or `erlc`. The checked Gleam workflow invokes
the external compiler with only DREAM's BEAM commands on `PATH`, then loads two
changed source and `priv` revisions ahead of the bundle. Phoenix's
request-driven reload is checked through an assembled executable after both an
Elixir module and resource change. DREAM does not provide its own watcher;
frameworks and applications retain their normal reload policy.

Owner: mixed-language assembly and code loading in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### Self-hosted Elixir compilation is too slow for a large Phoenix build

The default self-hosted Mix path has no practical large-Phoenix acceptance
proof yet. The producer is making progress rather than waiting on child-command
or Mix orchestration: an isolated `Plug.Debugger` compile completes on DREAM,
but the current measured baseline is 15.85 seconds versus 0.79 seconds on the
pinned reference runtime. The EEx-200 compiler workload takes 3.982 seconds on
DREAM. See [the maintained performance status](../perf/status.md#application-compiler-workload)
for the current numbers rather than treating these snapshots as release claims.

Borrowing ordinary closures through the wire-fun resolver reduced work in both
benchmarks, but did not remove the compiler-form throughput cliff. The
Tokenboard release fixture
therefore continues to use an explicit pinned host-Mix wrapper so artifact
assembly and runtime acceptance remain separate from this workload. Do not
treat that wrapper as proof that the default producer handles the graph. Keep a
bounded `Plug.Debugger` compile and synthetic EEx curve while investigating the
remaining compiler-form copying, hashing, and allocation costs, then add a
bounded clean self-hosted Tokenboard build before closing this issue.

Owner: `dreamvm-cli` producer execution and mixed-language assembly.
