# Rust interop issue register

This is the maintainer register for confirmed Rust interoperability defects,
missing runtime mechanisms, and sharp edges. User-visible deployment limits are
summarized in [Known limitations](../known-limitations.md). Planned work belongs
in the [interop backlog](../process/backlog.md#1-the-interop-buildout).

Delete an entry when it is fixed. Git history records the fix; this page does
not keep resolved items.

## Missing runtime mechanisms

### Embedded distribution has no reusable driver

`DreamConfig` starts local VMs. EPMD service ownership is reusable at the
lower-level `dreamvm-node` boundary, but node naming, listeners, distribution
polling, reconnects, queue drains, and distributed shutdown remain composed in
the CLI daemon. Until that orchestration moves behind a runtime driver, an
application cannot create a named embedded node or a local in-process cluster
through the SDK.

Owner: host-runtime composition; tracked in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### Assembly is not hermetic or development-aware

Runtime inspection is self-contained: `dreamvm doctor` validates the selected
embedded profile and assembled provenance without requiring the build checkout
or external BEAM tools. The remaining issue is on the production side:

`dreamvm build` drives host-installed Cargo and any explicit producer-tool
override. Its default Mix producer uses the current DREAM executable. Omitted
rebar3 and Gleam tools are version-checked against `mise.toml`, imported into a
content-addressed cache, and reusable after the original installation is
removed. External producers use the DREAM executable for standard Erlang and
Elixir subprocesses. Mix build and dependency trees are isolated per producer,
but package-manager homes, downloaded package objects, other external tools,
and network policy still come from the build host. DREAM does not download
toolchains remotely, replay those broader inputs, or offer a locked offline
mode. It can select an explicit Rust target, but `dream.build.lock` still
records only the generated Cargo graph; each BEAM producer keeps its own native
lock.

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
