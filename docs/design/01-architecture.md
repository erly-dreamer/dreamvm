# Architecture

DREAM is split into small Cargo crates with an enforced dependency direction.
Lower layers own formats and runtime values; higher layers assemble those
pieces into a VM, an embedding API, and applications. A crate may depend on a
lower layer or on an acyclic peer in the same layer. It may not depend upward.

`cargo xtask check-layers` checks every workspace crate and rejects upward
dependencies and same-layer cycles. The map in
`crates/xtask/src/main.rs::layer_map` is the source of truth; this page explains
the boundaries rather than duplicating every crate entry.

## Layer map

| Layer | Responsibility | Representative crates |
| --- | --- | --- |
| 4 | VM terms and `.beam` loading | `dreamvm-term`, `dreamvm-loader` |
| 5 | Shared runtime vocabulary and data structures | `dreamvm-atom-table`, `dreamvm-error`, `dreamvm-nif`, `dreamvm-messaging`, `dreamvm-fiber`, `dreamvm-mailbox`, `dreamvm-resources`, `dreamvm-etf`, `dreamvm-timer`, `dreamvm-trace`, `dreamvm-native-code` |
| 6 | Processes, IR, GC, persistent terms, and most BIF implementations | `dreamvm-process`, `dreamvm-ir`, `dreamvm-gc`, `dreamvm-bif-erlang`, `dreamvm-bif-crypto` |
| 7 | Bytecode execution and VM subsystems | `dreamvm-interp`, `dreamvm-sched`, `dreamvm`, `dreamvm-code-server`, `dreamvm-boot-image`, `dreamvm-ets`, `dreamvm-port`, `dreamvm-config`, `dreamvm-logging` |
| 8 | Host and protocol adapters, plus BEAM build support | `dreamvm-host-runtime`, `dreamvm-distribution`, `dreamvm-jit-cranelift`, `dreamvm-bif-pg`, `dreamvm-build` |
| 9 | Node and application composition | `dreamvm-node`, `dreamvm-cli`, `dreamvm-code-server-cluster`, `dreamvm-tokenboard` |
| 10 | External Rust SDK facade | `dreamvm-native` |

Build-time macros, test support, and acceptance crates are outside the runtime
layer graph. They are checked through their own dependency and consumer tests.
The [crate index](../crates/) describes each crate's complete scope.

## Application path

Most Rust applications enter through the layer-10 SDK:

```text
Rust application
    -> dreamvm-native
    -> dreamvm-host-runtime
    -> dreamvm-sched
    -> process runtime, interpreter, and VM services
```

`dreamvm-native` is an assembly facade. It re-exports the supported codec,
messaging, process, resource, embedding, BIF, and import APIs so an application
does not need to depend on implementation crates. The external-consumer checks
in `just gate` enforce that one-dependency shape.

`dreamvm-host-runtime` owns application-facing VM lifecycle and off-scheduler
Rust process homes. It creates the scheduler thread, connects host tasks and
bounded threads to scheduler-owned state through queued effects, and exposes
the `Vm` and `Node` handles used by the SDK.

`dreamvm-sched` is the runtime composition point. `ProcessKernel` owns common
process tables, timers, native hosts, ingress, and VM-scoped reply identity.
The native-only build drives it directly. The BEAM build contains the same
kernel and adds runnable bytecode, interpreter state, ports, distribution, ETS,
and code services. The exact boundary is described in the
[native process capability design](native-process-capability-boundary.md).

## Native-only and BEAM-capable builds

The SDK has two additive feature levels:

- `native-processes` provides pids, mailboxes, links, monitors, names,
  supervision, and async, thread, and fiber process homes.
- `beam` adds bytecode execution, BIFs, ETS, ports, distribution, code loading,
  imports, and runtime bundles. It is the default and includes
  `native-processes`.

The native-only dependency graph omits the interpreter, loader, code server,
ETS, ports, distribution, and BIF implementation crates. This is a compile-time
capability boundary, not merely a smaller runtime payload. Runtime profiles
such as `minimal`, `otp`, and `elixir` select what a BEAM-capable executable
carries after the `beam` feature is already enabled.

See [Native process capability boundary](native-process-capability-boundary.md)
for the checked package exclusions and supported behavior.

## Identities and terms

Atoms, pids, references, ports, and node names have one canonical identity in
`erly-symbols`. DREAM wraps those values only where the VM needs a packed or
generation-aware representation. Public messaging and process APIs convert at
the ownership boundary rather than inventing application-specific identity
types.

[ADR 0040](../decisions/0040-internal-external-identity-provenance.md) records
the planned cross-crate representation contract for pids, ports, and
references: a VM-lifetime domain distinguishes internally minted values from
external canonical values without adding a second identity or changing BEAM
Eq/Ord/Hash. The migration is not implemented yet; the crate scopes continue
to describe the shipped transparent wrappers and heuristic codec boundaries.

`dreamvm-term` owns the VM's internal term representation. `dreamvm-nif`
provides the Rust authoring codec: borrowed `TermRef` values for decoding,
`OwnedTerm` for detached arbitrary terms, and typed `Encode` and `Decode`
implementations. `dreamvm-etf` handles the external term format. Keeping these
jobs separate prevents internal word layout from leaking into ordinary Rust
protocol types.

## Bytecode execution

The execution path is deliberately staged:

```text
.beam bytes
    -> dreamvm-loader
    -> dreamvm-ir
    -> dreamvm-interp
    -> dreamvm-sched
```

The loader parses and validates `.beam` data. The IR crate lowers decoded
instructions into DREAM's fixed execution form. The interpreter executes that
form against a process, while the scheduler owns fairness, lifecycle, timers,
asynchronous completion, and cross-scheduler coordination. The Cranelift JIT
is an optional higher-layer execution engine and does not change the BEAM-facing
term or process contracts.

The layer-7 `dreamvm-boot-image` crate owns a deterministic, bounded envelope
for an exact embedded source's pre-lowered modules. The per-module relocatable
codec remains owned by `dreamvm-ir`; `dreamvm-code-server` owns exact selected-
source admission and same-source raw fallback. The code server has an internal
consumer, but no build or CLI path generates or carries the envelope yet. The
raw archive remains the required fallback. Boot images and AOT share exact
raw-source provenance but remain independent artifacts.

BIFs are registered through the `#[bif]` surface. Pure or synchronous BIF
families generally live at layer 6. BIFs that need VM services receive those
services through explicit process or host boundaries rather than reaching
upward into application composition.

## Ownership and asynchronous work

Mutable process lifecycle state belongs to its scheduler. Host tasks, OS
threads, distribution drivers, and other asynchronous producers do not borrow
a process table. They submit typed effects or queries, wake the owner, and let
the scheduler apply the result. This keeps ordering visible and prevents two
threads from independently mutating one process.

All schedulers in a VM share an `Environment` containing VM-owned registries
and configuration. Each scheduler owns its run queue, resident process table,
I/O receivers, caches, and scheduler-local accounting. Multiple `Vm`
instances have separate environments and lifecycle, even when they borrow the
same host Tokio runtime.

Scheduler fibers are different from host async tasks: a fiber's coroutine body
runs and is destroyed on its scheduler thread. It cooperates through explicit
receive, call, send, and timer operations. Blocking work belongs in a bounded
thread process; async libraries belong in an async process.

The detailed invariants live in the
[`dreamvm-sched` scope](../crates/dreamvm-sched.md) and
[Rust process-home guide](../rust-interop/01-tiers.md).

## Distribution and applications

`dreamvm-distribution` owns the wire protocol and connection machinery.
`dreamvm-node` composes that protocol into a live distributed node. The stock
`dreamvm` executable is provided by `dreamvm-cli`; it is an application of the
same lower-level crates available to embedders, not part of the VM core.

The reusable embedded distribution driver is not yet exposed through
`dreamvm-native`. `dreamvm-node::EpmdLease` now provides reusable ownership for
embedded or external EPMD services, including private ephemeral instances for
local nodes. `DreamNode::drive_scheduler_once` now owns the ordered scheduler
queue drains, peer poll, and BIF-visible node-state publication used by both CLI
distribution paths. `DistributionRuntime` owns the node, off-scheduler inbound
task, optional EPMD lease, and two-phase peer/listener/EPMD teardown around the
scheduler drain. It implements host-runtime's downward-defined
`SchedulerRuntimeService`, whose factory and callbacks run on the owning
scheduler thread. This avoids a host-runtime -> node dependency cycle while
preserving per-VM ownership. `VmConfig` carries the type-erased service
factory through owned and borrowed runtime boot, but keeps it out of the
application-facing API. Node naming and reconnect timing are still outside the
SDK. This limitation is tracked in the
[Rust interop issue register](../rust-interop/known-issues.md).

## Test structure

Compatibility tests use committed `.beam` fixtures built with the OTP version
pinned in `mise.toml`. Differential tests compare DREAM with that reference VM.
Constructed terms and processes remain useful for focused invariants, but they
do not replace bytecode fixtures when observable BEAM behavior is under test.

The main test-support crates are:

- `dreamvm-test-fixtures` for source, compiled fixtures, and provenance;
- `dreamvm-test-toolchain` for shared OTP installation discovery;
- `dreamvm-test-harness` for internal runtime test helpers;
- `dreamvm-test` for the public external-project testing facade;
- `dreamvm-test-epmd` for isolated distribution tests; and
- `dreamvm-acceptance` for process-level workflows against the built CLI.

Run `just gate` before a commit and `just preflight` for the full workspace and
language-toolchain sweep. The complete policy is in
[Test discipline](../stewardship/test-discipline.md).
