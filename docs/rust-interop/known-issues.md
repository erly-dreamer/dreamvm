# Rust interop issue register

This is the maintainer register for confirmed Rust interoperability defects,
missing runtime mechanisms, and sharp edges. User-visible deployment limits are
summarized in [Known limitations](../known-limitations.md). Planned work belongs
in the [interop backlog](../process/backlog.md#1-the-interop-buildout).

Delete an entry when it is fixed. Git history records the fix; this page does
not keep resolved items.

## Missing runtime mechanisms

### Remote off-VM calls do not yet own a distribution monitor

`Node::call` and `call_blocking` monitor local pids and registered names before
request delivery. They report `CallError::ServerDown` promptly with `noproc` or
the server's exact exit reason, and their multi-call forms inherit the same
behavior. Calls to a remote pid or `{Name, Node}` still use the alias reply
route without a connection-owned monitor. A missing remote process, peer exit,
or disconnect can therefore consume the caller's deadline and return `Timeout`
instead of a reason such as `noconnection`.

Closing this requires the distribution connection's local-monitor table to
support an off-VM channel observer, including reply/cancel demonitor, inbound
`MONITOR_P_EXIT`, reconnect fencing, and node-down fan-out. A synthetic local
pid is not sufficient: its mailbox does not exist, and treating the local alias
registry as connection state would miss disconnect cleanup.

Owner: `dreamvm-node`, distribution monitoring, and the host-runtime call
boundary.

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
