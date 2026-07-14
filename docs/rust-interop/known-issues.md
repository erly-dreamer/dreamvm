# Rust interop issue register

This is the maintainer register for confirmed Rust interoperability defects,
missing runtime mechanisms, and sharp edges. User-visible deployment limits are
summarized in [Known limitations](../known-limitations.md). Planned work belongs
in the [interop backlog](../process/backlog.md#1-the-interop-buildout).

Delete an entry when it is fixed. Git history records the fix; this page does
not keep resolved items.

## Missing runtime mechanisms

### Assembly is not hermetic or development-aware

Runtime inspection is self-contained: `dreamvm doctor` validates the selected
embedded profile and assembled provenance without requiring the build checkout
or external BEAM tools. The remaining issue is on the production side:

`dreamvm build` drives host-installed Cargo and any explicit producer-tool
override. Its default Mix producer uses the current DREAM executable. Omitted
rebar3 and Gleam tools are version-checked against `mise.toml`, acquired from a
matching host executable or a checked official release, and kept in a
content-addressed cache. External producers use the DREAM executable for
standard Erlang and Elixir subprocesses. Mix build and dependency trees are
isolated per producer, but package-manager homes, downloaded package objects,
other external tools, and network policy still come from the build host. DREAM
does not acquire Rust or full BEAM toolchains remotely or replay those broader
inputs without network access.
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
Elixir source and `priv` resources through the assembled executable. DREAM does
not provide its own watcher; Phoenix-specific reload acceptance and equivalent
checked rebar3 and Gleam development loops remain open.

Owner: mixed-language assembly and code loading in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### Fibers cannot evaluate arbitrary BEAM functions yet

All three process homes provide typed sends, pid `link`, `unlink`, `monitor`,
`demonitor`, and one-shot timer effects. Remote pid lifecycle operations use
Erlang distribution when the VM runs as a named node. A runtime without
distribution returns `ProcessEffectError::RemoteUnsupported`. Each home can
subscribe to typed node-up and node-down deliveries with a
subscribe-then-snapshot `monitor_nodes` operation. Async and thread bodies can
capture a `Node` for eval and calls, and their contexts can reply. Fibers also
provide sleep, call, multi-call, PG monitoring, and BEAM-resolved `global` and
`via` destinations, but do not yet expose eval.

Evidence: `dreamvm-fiber::handle`, `AsyncCtx`, `ThreadCtx`, and `Node` enumerate
the current effect surfaces. Owner: native process homes in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).
