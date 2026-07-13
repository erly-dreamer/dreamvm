# Rust interop issue register

This is the maintainer register for confirmed Rust interoperability defects,
missing runtime mechanisms, and sharp edges. User-visible deployment limits are
summarized in [Known limitations](../known-limitations.md). Planned work belongs
in the [interop backlog](../process/backlog.md#1-the-interop-buildout).

Delete an entry when it is fixed. Git history records the fix; this page does
not keep resolved items.

## Correctness defects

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

### Embedded applications cannot expose bundled child tools through the SDK

The CLI and `dreamvm build` executables put private `erl`, `elixir`, `mix`, and
related entry points on each VM's `PATH`. That lets Mix tasks which start a
child process return to the same bundled runtime. `DreamConfig` has no matching
launcher policy, so a custom Rust application must arrange those entry points
itself or a task using `System.cmd("mix", ...)` may fail or escape to a host Mix.

Ordinary aliases and `Mix.Task.run/2` stay in the current VM and do not need a
launcher. The gap is specifically child-process re-entry. Owner: the runtime
child-command policy in the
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

`dreamvm build` drives host-installed Cargo and any selected external rebar3,
Gleam, or Mix override. Its default Mix producer uses the current DREAM
executable. It does not acquire pinned external tools, isolate or replay build
and package caches, or offer a locked offline mode. It can select an explicit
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

All three process homes provide local-pid `link`, `monitor`, and `demonitor`.
They do not yet expose `unlink`, remote standalone lifecycle effects, eval,
node monitoring, or native timer verbs. Async and thread contexts otherwise
expose self and receive and use a captured `Node` for calls and replies. Fibers
also provide sleep, send, call, multi-call, and PG monitoring.

Evidence: `dreamvm-fiber::handle`, `AsyncCtx`, `ThreadCtx`, and `Node` enumerate
the current effect surfaces. Owner: native process homes in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).
