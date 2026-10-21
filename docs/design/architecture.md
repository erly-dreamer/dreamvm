# Architecture

Status: Current. Future runtime changes follow the
[runtime delivery plan](../plans/runtime-architecture-ceiling-removal.md).

DREAM is split into small Cargo crates with an enforced dependency direction.
Lower layers own formats and runtime values; higher layers assemble those
pieces into a VM, an embedding API, and applications. A crate may depend on a
lower layer or on an acyclic peer in the same layer. It may not depend upward.

`cargo xtask check-layers` checks every workspace crate and rejects upward
dependencies and same-layer cycles. The map in
`crates/xtask/src/main.rs::layer_map` is the source of truth; this page explains
the boundaries rather than duplicating every crate entry.

## Layer map

Layer numbers begin at 4. Layers 0 through 3 are the `erly` foundation tier
DREAM builds on: identity types (`erly-symbols`), term and ETF codecs, and the
distribution protocol primitives. DREAM composes those crates and adds its own
layers above them rather than redefining the lower tiers.

| Layer | Responsibility | Representative crates |
| --- | --- | --- |
| 4 | VM terms and `.beam` loading | `dreamvm-term`, `dreamvm-loader` |
| 5 | Shared runtime vocabulary and data structures | `dreamvm-atom-table`, `dreamvm-error`, `dreamvm-nif`, `dreamvm-messaging`, `dreamvm-fiber`, `dreamvm-resources`, `dreamvm-etf`, `dreamvm-timer`, `dreamvm-trace`, `dreamvm-native-code` |
| 6 | Processes, IR, GC, persistent terms, and most BIF implementations | `dreamvm-process`, `dreamvm-ir`, `dreamvm-gc`, `dreamvm-bif-erlang`, `dreamvm-bif-crypto` |
| 7 | Bytecode execution and VM subsystems | `dreamvm-native-statepoint`, `dreamvm-interp`, `dreamvm-sched`, `dreamvm`, `dreamvm-code-server`, `dreamvm-boot-image`, `dreamvm-ets`, `dreamvm-port`, `dreamvm-config`, `dreamvm-logging` |
| 8 | Host and protocol adapters, plus BEAM build support | `dreamvm-host-runtime`, `dreamvm-distribution`, `dreamvm-jit-cranelift`, `dreamvm-bif-pg`, `dreamvm-build` |
| 9 | Node and application composition | `dreamvm-node`, `dreamvm-cli`, `dreamvm-code-server-cluster` |
| 10 | External Rust SDK facade | `dreamvm-native`, `dreamvm-liveview` |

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

`dreamvm-sched` is the runtime composition point. `ProcessKernel` owns
`ProcessState`, the resident Store, timers, native hosts, ingress, and
VM-scoped reply identity.
The native-only build drives it directly. The BEAM build contains the same
kernel and adds runnable bytecode, interpreter state, ports, distribution, ETS,
and code services. The exact boundary is described in the
[native process capability design](native/native-process-capability-boundary.md).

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

See [Native process capability boundary](native/native-process-capability-boundary.md)
for the checked package exclusions and supported behavior.

## Identities and terms

Atoms, pids, references, ports, and node names have one canonical identity in
`erly-symbols`. DREAM wraps those values only where the VM needs a packed or
generation-aware representation. Public messaging and process APIs convert at
the ownership boundary rather than inventing application-specific identity
types.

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
asynchronous completion, and cross-scheduler coordination. The interpreter is
the general execution tier. A bounded integer native product and recovery
prototypes use the selected C1/C3 owners; they do not
establish general statepoint or same-pid interop qualification. Broader native
execution consumes the shared process, root, effect, and code-binding contracts.

`dreamvm-boot-image` owns deterministic pre-lowered envelopes. Production
bundles keep image activation detached after the measured regression. Ordinary
source loading remains available, and the selected Stored archive policy is
the current default. AOT and BootImage have distinct admission and lifetime
contracts.

BIFs are registered through the `#[bif]` surface. Pure or synchronous BIF
families generally live at layer 6. BIFs that need VM services receive those
services through explicit process or host boundaries rather than reaching
upward into application composition.

## Ownership and asynchronous work

Mutable process lifecycle state belongs to its scheduler. Host tasks, OS
threads, distribution drivers, and other asynchronous producers do not borrow
ProcessState or the resident Store. They submit typed effects or queries, wake
the owner, and let the scheduler apply the result. This keeps ordering visible
and prevents two threads from independently mutating one process.

The selected C1 term authority is the ordinary product default: one safe
`RegionSetOwner` per `ProcessHeap`, with a safe core, independent initialized
word/start buffers and typed cold seats. Non-owning `ExecutionWord` storage
and one typed `RootInventory` serve collection and moving installation.
Detached graphs use canonical Fragments with exact manifests; resident mailbox values are
heap-only. Public Rust uses scoped borrows or explicit `OwnedTerm` values.
The incompatible owning-term backend and migration selector are deleted.

The selected C3 PID lifecycle, stable `ArrivalIngress`, indexed `ResidentStore`,
run membership, scoped `ResidentOps`, and exclusive `RunLease` are production
authorities. Residency is fixed. General same-pid Rust/BEAM execution and
broader native statepoints remain target contracts. The [runtime delivery plan](../plans/runtime-architecture-ceiling-removal.md)
puts interop and performance together: establish a small interpreted
mode-switch consumer early and qualify native execution through the same
handoff. Movement is not a prerequisite for that first consumer.

Current physical controls are heap-copy ingress and the safe RegionSet core
with initialized buffers and typed cold seats.
[Operation-cost work](runtime-operation-costs.md) may reopen their organization
when complete measurements justify it. One logical owner and exact roots do
not by themselves establish preserving Minor, S5 completion or performance
recovery. The [authority protocols](runtime-authority-protocols.md) keep those
roles distinct.

All schedulers in a VM share an `Environment` containing VM-owned registries
and configuration. Each scheduler owns its `ProcessState`, resident Store and
run-lane membership, I/O receivers, caches, and scheduler-local accounting.
Multiple `Vm` instances have separate environments and lifecycle, even when
they borrow the same host Tokio runtime.

Scheduler fibers are different from host async tasks: a fiber's coroutine body
runs and is destroyed on its scheduler thread. It cooperates through explicit
receive, call, send, and timer operations. Blocking work belongs in a bounded
thread process; async libraries belong in an async process.

The detailed invariants live in the
[`dreamvm-sched` scope](../crates/dreamvm-sched.md) and
[Rust process-home guide](../reference/rust-sdk/process-homes.md).

## Distribution and applications

`dreamvm-distribution` owns the wire protocol and connection machinery.
`dreamvm-node` composes that protocol into a live distributed node. The stock
`dreamvm` executable is provided by `dreamvm-cli`; it is an application of the
same lower-level crates available to embedders, not part of the VM core.

The reusable embedded distribution driver is not yet exposed through
`dreamvm-native`. The node implements a host-runtime-defined downward service
so the dependency direction stays clean: host-runtime never depends on the
node, and the service's factory and callbacks run on the owning scheduler
thread to preserve per-VM ownership. Node naming and reconnect timing remain
outside the SDK; see the [Rust interop issue register](../process/rust-interop-known-issues.md)
for the current limitation set.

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

Use targeted checks while iterating. The [working loop](../process/loop.md)
defines branch-checkpoint, integrated-candidate, and final-acceptance
validation. The compatibility evidence standard is in
[Test discipline](../stewardship/test-discipline.md).
