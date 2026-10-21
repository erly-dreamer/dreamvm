# Native process capability boundary

Status: Current.

DREAM can provide its Rust process model without linking the BEAM execution
engine. This document defines that compile-time boundary and the checks that
keep it honest.

Runtime bundles answer a different question: which BEAM applications and
libraries a BEAM-capable executable carries or loads. Choosing a small runtime
bundle does not produce a native-only executable.

## Capability graph

`dreamvm-native` exposes two additive feature levels:

```text
native-processes
  pids, mailboxes, links, monitors, names, supervision
  async, thread, and fiber process homes
  local Node and Vm ownership, introspection, and shutdown

beam
  everything in native-processes
  bytecode loading and execution, BIF dispatch, ETS, ports
  distribution, code paths, imports, and runtime bundles
```

The default feature is `beam`, and `beam` implies `native-processes` in
`dreamvm-native`, `dreamvm-host-runtime`, and `dreamvm-sched`. Cargo feature
unification can therefore add BEAM capability but cannot remove native process
behavior requested elsewhere in the graph.

A Rust-only application selects the smaller boundary explicitly:

```toml
[dependencies]
dreamvm-native = {
  path = "../dreamvm/crates/dreamvm-native",
  default-features = false,
  features = ["native-processes"]
}
```

Erlang, Elixir, Gleam, OTP profiles, and individual BIF families are not Cargo
features. They are payload and assembly choices within a build that already
has `beam` enabled.

## Boundary contract

The native-only build provides the common Rust-facing term, codec, messaging,
resource, and process APIs. `Vm::start` constructs `ProcessKernel` directly;
there are no placeholder BEAM registries and no public operations that merely
fail because the interpreter is missing.

Its normal dependency graph must not include:

- `dreamvm`, `dreamvm-interp`, `dreamvm-ir`, or `dreamvm-loader`;
- `dreamvm-code-server`, `dreamvm-ets`, `dreamvm-distribution`, or
  `dreamvm-port`; or
- any `dreamvm-bif-*` implementation crate other than the shared
  `dreamvm-bif-traits` interface.

This package exclusion is the stable, measurable boundary. Executable size is
useful supporting evidence, but it varies with the target, Rust toolchain,
linker, allocator, and build profile. The process-homes example records one
current release-build observation without treating it as a size promise.

## Runtime ownership

`ProcessKernel` is the native-only ownership point for:

- the atom table, `ProcessState`, and `ResidentStore`;
- local routing, mailbox and lifecycle signals, links, monitors, and timers;
- the VM-scoped native-resource owner registry and exit-time hook drain;
- trusted and bounded host ingress;
- native child spawning and authoritative process queries;
- scheduler-driven Rust hosts and fibers; and
- local wakeups and shutdown progress.

The kernel remains the sole mutable owner of that state while host tasks and
threads communicate through handles and queued effects. This preserves the
same ownership rule used by the BEAM-capable VM without linking the
interpreter-side machinery.

The boundary is about linked capability, not isolation. Native DREAM processes
in one executable still share an OS process, allocator, native code, and
process-wide host facilities. Hostile workloads require a separate process and
an explicit OS sandbox policy.

## BEAM engine adapter

The BEAM `Scheduler` contains `ProcessKernel`. The kernel owns `ProcessState`,
`ResidentStore`, host ingress, process queries, child-spawn requests, native
hosts, timers, resource-owner capabilities, reply scope, and pending off-VM
replies. The BEAM run loop uses the Store-owned BEAM tasks and lanes and adds
ports, distribution, ETS, code loading, and OTP controllers.

Ingress batching, native signal folding, and native-host driving are shared by
both feature modes. Applying an ingress operation remains engine-aware: the
BEAM adapter can route across sibling schedulers or distribution and can spawn
an interpreter process for `eval`, while the native-only adapter rejects those
capabilities with typed errors.

Fiber execution and graceful shutdown also have engine adapters. A BEAM fiber
is a process trap and must follow the interpreter's thread-pinning and wakeup
rules. A native-only fiber is driven directly by the kernel. BEAM shutdown runs
OTP application-controller hooks; native-only shutdown closes installed Rust
hosts. Both forms operate on the kernel-owned process state, but merging their
unlike control flows would obscure rather than strengthen the boundary.

## Enforcement

`cargo xtask check-sdk-consumer` provides the boundary's executable checks. It:

- requires `examples/native-supervision` and `examples/process-homes` to
  disable default features and request only `native-processes`;
- rejects the forbidden BEAM-engine packages from both examples' normal
  dependency graphs;
- rejects `dreamvm-cli` and embedded OTP or Elixir archives from the checked
  Rust examples;
- builds external consumers that request `native-processes` and `beam` in one
  workspace, exercising additive Cargo feature unification; and
- runs the checked Rust SDK examples through their public APIs.

The workspace gate includes this check. The two native-only examples also have
behavior tests for their process homes, supervision, admission limit, restart,
and shutdown paths.

Useful commands while changing the boundary are:

```console
cargo test -p dreamvm-native --no-default-features --features native-processes
cargo test --manifest-path examples/native-supervision/Cargo.toml
cargo test --manifest-path examples/process-homes/Cargo.toml
cargo xtask check-sdk-consumer
```

Use the dependency assertions as the release contract. Artifact measurements
can catch surprising growth, but an exact byte ceiling would make toolchain
changes look like capability regressions.

## Non-goals

- A minimal runtime bundle is not a synonym for a native-only build. It remains
  useful when a BEAM-capable application supplies its own modules or filesystem
  code path.
- The native-only boundary is not an in-process security sandbox.
- Per-subsystem Cargo switches are not a planned extension. A third public
  capability level needs a measured use case and a coherent API contract.
