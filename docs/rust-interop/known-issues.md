# Rust interop issue register

This is the maintainer register for confirmed Rust interoperability defects,
missing runtime mechanisms, and sharp edges. User-visible deployment limits are
summarized in [Known limitations](../known-limitations.md). Planned work belongs
in the [interop backlog](../process/backlog.md#1-the-interop-buildout).

Delete an entry when it is fixed. Git history records the fix; this page does
not keep resolved items.

## Missing runtime mechanisms

### Named embedded distribution is limited to one scheduler

Local BEAM-capable `Vm` instances can own and drive a checked multi-scheduler
topology. Named distribution cannot yet join that topology because most
outbound queues and inbound events still pass through the primary scheduler.
`Vm::start` rejects the combination with
`NamedNodeBootError::MultiSchedulerUnsupported` before it constructs a runtime
or acquires EPMD and listener resources.

The runtime service drives a lightweight instance on every worker and keeps one
primary coordinator alive until those workers finish. Ordinary remote sends,
link and monitor setup, unlink and demonitor teardown, reverse link-exit fanout,
and best-effort `exit/2` now use that seam:
each worker stages ordered work and wakes the primary service, which alone
mutates the peer pool. Shared auto-connect requests drain before the worker
FIFO. Real two-worker named-node tests prove that scheduler 2 can connect an
initially disconnected peer before installing a monitor, send ordinary
messages, receive `DOWN`, tear a monitor down, emit pid- and alias-targeted exit
signals, complete an unlink handshake, and receive a linked peer exit through a
real peer. Failed link setup returns a targeted `noconnection` exit through the
migration-aware inbox rather than mutating the coordinator's process table.
Failed process-monitor setup likewise produces the exact
`{'DOWN', Ref, process, Target, noconnection}` on scheduler 2. Unpublished link,
unlink, monitor, and demonitor operations pin their process owner until the
worker publishes them, so setup cannot migrate behind its teardown.

Inbound registered-name monitors now resolve through the VM-wide name registry,
retain the selected pid in a small VM-wide relationship index, and route setup,
ref-keyed cancellation, target exit, and connection-loss teardown through the
selected process's migration-stable producer. This includes the window before
the coordinator has bound the monitor into its connection table.

Worker schedulers also publish queued relationship `noproc` replies through the
coordinator, including the race where a selected name target dies before it can
accept the monitor signal. Distributed-spawn requests and replies now follow
the same FIFO. Reply application returns to the requester's current owner;
successful link reconciliation detaches cross-thread exit reasons, and
failure, abandonment, child teardown, and peer disconnect have real
scheduler-2 coverage. Node-down connection relationships now return as
migration-aware pid-targeted events; every shard retires its pending state and
notifies its own node observers, while off-VM completion runs once. The sole
scheduler-owned monitor `noproc` reply queue also publishes through the worker
FIFO. Keep the typed rejection until node-up observer routing and the full
send/name/link/monitor/demonitor/spawn-reply/node-down/shutdown battery pass in
a real two-worker named node. The public `SchedulerTopology` shape does not
need to change.

Native-only `Vm` deliberately has no scheduler-topology builder. Its
`ProcessKernel` has no sibling ownership or work-distribution mechanism, while
native async, thread, and fiber homes already promise distinct execution
contracts. Add a native-only topology only if a concrete workload can define
what another kernel worker should distribute without making those process-home
contracts misleading.

Owner: embedded distribution composition and `dreamvm-sched` routing.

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
but the post-correctness workload still retires 287.154 billion instructions.
The bounded EEx-200 probe retires 81.174 billion. A quiet-host wall-time
baseline has not yet been repeated after real system-task execution and
physical-word arena accounting landed. See
[the maintained performance status](../perf/status.md#application-compiler-workload)
for current numbers rather than treating older timing snapshots as release
claims.

Borrowing ordinary closures and using pointer-key hashing in the collector
reduced work in both benchmarks, but did not remove the compiler-form
throughput cliff. The
Tokenboard release fixture
therefore continues to use an explicit pinned host-Mix wrapper so artifact
assembly and runtime acceptance remain separate from this workload. Do not
treat that wrapper as proof that the default producer handles the graph. Keep a
bounded `Plug.Debugger` compile and synthetic EEx curve while investigating the
remaining compiler-form copying, hashing, and allocation costs, then add a
bounded clean self-hosted Tokenboard build before closing this issue.

Owner: `dreamvm-cli` producer execution and mixed-language assembly.
