# Rust interop issue register

This is the maintainer register for confirmed Rust interoperability defects,
missing runtime mechanisms, and sharp edges. User-visible deployment limits are
summarized in [Known limitations](../known-limitations.md). Planned work belongs
in the [interop backlog](../process/backlog.md#1-the-interop-buildout).

Delete an entry when it is fixed. Git history records the fix; this page does
not keep resolved items.

## Correctness defects

### Rust supervisor shutdown can leave live children behind

When restart intensity or `auto_shutdown` stops a Rust-authored supervisor, the
bridge exits the supervisor pid without first terminating its surviving
children. This differs from an OTP supervisor shutdown and can orphan work that
the caller reasonably expects the tree to own.

The Rust authoring facade exposes only `one_for_one` while this lifecycle is
repaired. `one_for_all` and `rest_for_one` were removed after behavioral tests
showed that group restarts did not complete through the bridge;
`simple_one_for_one` also lacked dynamic-child operations.

Owner: Rust supervision lifecycle in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

## Missing runtime mechanisms

### Rust supervisor startup does not await its initial children

`Node::spawn_supervisor` waits until the supervisor process is installed, then
returns while the drive task starts its initial children asynchronously. A
child init failure therefore cannot be reported by that call even though the
public error type names a tree start failure. Runtime start causes that do
reach `SpecError::StartFailed` are rendered into a `String`, which also loses
their typed source chain.

Owner: Rust supervision lifecycle and public error cleanup in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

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

### Assembly is not hermetic or development-aware

Runtime inspection is self-contained: `dreamvm doctor` validates the selected
embedded profile and assembled provenance without requiring the build checkout
or external BEAM tools. The remaining issue is on the production side:

`dreamvm build` drives host-installed Cargo and any selected external rebar3,
Gleam, or Mix override. Its default Mix producer uses the current DREAM
executable. Mix build and dependency trees are isolated per producer, but
package-manager homes, downloaded objects, external tools, and network policy
still come from the build host. DREAM does not acquire pinned external tools,
replay those inputs, or offer a locked offline mode. It can select an explicit
Rust target, but `dream.build.lock` still records only the generated Cargo
graph; each BEAM producer keeps its own native lock.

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
