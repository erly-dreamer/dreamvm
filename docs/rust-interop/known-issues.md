# Rust interop issue register

This is the maintainer register for confirmed Rust interoperability defects,
missing runtime mechanisms, and sharp edges. User-visible deployment limits are
summarized in [Known limitations](../known-limitations.md). Planned work belongs
in the [interop backlog](../process/backlog.md#1-the-interop-buildout).

Delete an entry when it is fixed. Git history records the fix; this page does
not keep resolved items.

## Missing runtime mechanisms

### Embedded distribution lifecycle is incomplete

`DreamConfig` starts local VMs. EPMD ownership and the scheduler-facing
distribution step are reusable at the lower-level `dreamvm-node` boundary. Its
listener driver also owns off-scheduler inbound handshakes and bounded listener
close. Node naming, reconnect timing, peer teardown, and the complete
distributed shutdown remain composed in the CLI daemon. Until that
orchestration moves behind the embedding lifecycle, an application cannot
create a named embedded node or a local in-process cluster through the SDK.

Owner: host-runtime composition; tracked in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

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
`-pz`, `ERL_LIBS`, and configured code paths work separately, but the assembly
model has no explicit filesystem overlay, precedence contract, watch mode, or
invalidation path for Mix recompilation and Phoenix code reload.

Owner: mixed-language assembly and code loading in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### The process-home effect surfaces are incomplete

All three process homes provide typed sends plus local-pid `link`, `unlink`,
`monitor`, `demonitor`, and one-shot timer effects. They do not yet expose
remote standalone lifecycle effects, eval, or node monitoring. Async and thread
contexts otherwise expose self and receive and use a captured `Node` for calls
and replies. Fibers also provide sleep, call, multi-call, PG monitoring, and
BEAM-resolved `global` and `via` destinations.

Evidence: `dreamvm-fiber::handle`, `AsyncCtx`, `ThreadCtx`, and `Node` enumerate
the current effect surfaces. Owner: native process homes in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).
