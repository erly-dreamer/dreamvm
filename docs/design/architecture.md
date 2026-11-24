# Architecture

Status: Current. Future optimization work follows the
[performance plan](../plans/otp-performance-gap-closure.md) and
[inside-out optimization map](../perf/inside-out-optimization-map.md).

DREAM is split into small Cargo crates with an enforced dependency direction.
Lower layers own formats and runtime values; higher layers assemble those
pieces into a VM, an embedding API, and applications. A crate may depend on a
lower layer or on an acyclic peer in the same layer. It may not depend upward.

`cargo xtask check-layers` checks every workspace crate and rejects upward
dependencies and same-layer cycles. The map in
`crates/xtask/src/check_layers.rs::layer_map` is the source of truth; this page
explains the boundaries rather than duplicating every crate entry.

## Layer map

All workspace crates are licensed under `Apache-2.0` (`dreamvm-alloc` included)
and split into an enforced downward DAG. Layers 0 through 3 are the consolidated
`erly-*` foundation tier DREAM builds on: identity types (`erly-symbols`), ETF
and `.beam` codecs (`erly-etf`, `erly-beam`), syntax/source/types/release crates,
offline forensics (`erly-crashdump`, `erly-storage`, `erly-trace`), and pure-Rust
EPMD, distribution, and inspection crates (`erly-epmd`, `erly-dist`,
`erly-inspect`). DREAM composes those crates and adds its runtime layers above
them rather than redefining the lower tiers.

The exact layer assignments live in `crates/xtask/src/check_layers.rs::layer_map`,
and `cargo xtask check-profiles` verifies workspace `Apache-2.0` licensing,
publishability boundaries, and the four-profile dependency closures.

| Layer | Responsibility | Representative crates |
| --- | --- | --- |
| 0 to 3 | Consolidated `erly` identity, ETF, `.beam`, syntax, source, types, forensics, EPMD, dist, and inspection crates | `erly-symbols`, `erly-etf`, `erly-beam`, `erly-syntax`, `erly-types`, `erly-trace`, `erly-epmd`, `erly-dist`, `erly-inspect` |
| 4 | Tagged words, identity tables, and `Apache-2.0` allocation accounting | `dreamvm-core-word`, `dreamvm-alloc` |
| 5 | Generational process heaps, BIF ABI, ETF boundary, typed codecs, OS signal ownership, and resources | `dreamvm-core-heap`, `dreamvm-core-bif`, `dreamvm-etf`, `dreamvm-nif`, `dreamvm-resources` |
| 6 | `.beam` loader and code server, embedded runtime archives, and pure-Rust stdlib/crypto BIFs | `dreamvm-core-code`, `dreamvm-embedded-bundles`, `dreamvm-bif-stdlib`, `dreamvm-bif-crypto` |
| 7 | Actor runtime, durable grain substrate, bytecode interpreter, fibers, ETS, and I/O/port BIFs | `dreamvm-core-actor`, `dreamvm-core-exec`, `dreamvm-fiber`, `dreamvm-ets`, `dreamvm-bif-io` |
| 8 | Tiered JIT and `.text` AOT runtime, and pure-Rust TCP/mTLS/QUIC cluster coordination | `dreamvm-core-jit`, `dreamvm-cluster` |
| 9 | Unified host runtime (config, logging, dev hot-reload, isolates, snapshots), build support, and deployed runner | `dreamvm-host-runtime`, `dreamvm-build`, `dreamvm-runner` |
| 10 | Flagship public Rust SDK (`dreamvm`), workstation CLI, and Phoenix LiveView facade | `dreamvm`, `dreamvm-cli`, `dreamvm-liveview` |

Build-time macros, test support, and acceptance crates are outside the runtime
layer graph. They are checked through their own dependency and consumer tests.
The [crate index](../crates/) describes each crate's complete scope.

## Application path

Most Rust applications enter through the public SDK:

```text
Rust application
    -> dreamvm
    -> dreamvm-host-runtime
    -> dreamvm-core-actor / dreamvm-core-exec
    -> actor runtime, interpreter, Tier-2 JIT, and VM services
```

`dreamvm` is the flagship SDK facade. It re-exports the supported codec,
messaging, process, resource, embedding, BIF, and import APIs so an application
does not need to depend on implementation crates. The external-consumer checks
in `just gate` enforce that one-dependency shape.

`dreamvm-host-runtime` owns application-facing VM lifecycle and off-scheduler
Rust process homes. It creates the scheduler runtime, connects host tasks and
bounded threads to actor-owned state through queued substrate effects, and
exposes the `Vm` and `Node` handles used by the SDK.

`dreamvm-core-actor` owns actor slots, `ActorHot` scheduling state, mailboxes,
links, monitors, names, aliases, timers, ports, and substrate ingress.
The native-only build drives `dreamvm-core-actor` and `dreamvm-fiber` directly.
The BEAM build contains the same actor runtime and adds `dreamvm-core-code`,
`dreamvm-core-exec`, `dreamvm-core-jit`, ports, distribution, ETS, and BIF
services. The exact boundary is described in the
[native process capability design](native/native-process-capability-boundary.md).

## Native-only, cluster, AOT, and full BEAM profiles

The unified `dreamvm` crate and [`dreamvm-runner`](../crates/dreamvm-runner.md)
expose four primary compilation profiles and composable subsystem flags:

- `actors`: pure-Rust local supervised processes, mailboxes, links, monitors,
  and Tokio/thread process homes with zero `.beam` bytecode, zero Cranelift JIT,
  and zero C dependencies (`libz-sys`, `ring`, `zstd-sys`, `jemalloc`).
- `actors, cluster`: adds multi-node pure-Rust TCP Erlang distribution and
  cluster supervision (`dreamvm-cluster` / `erly-dist`) with zero `.beam`
  loader/interpreter code and zero C dependencies over TCP (mutual TLS via
  `rustls` and QUIC via `quinn` are opt-in via `tls` / `quic`).
- `beam-core`: minimal embedded or sandboxed BEAM interpreter (`CoreVm`
  isolates, `PrevalidatedBootImage`, safe pure-Rust `zlib-rs`) with `tokio`,
  `corosensei`, `ring`, and `zstd-sys` off by default. Pair with `aot` for
  static `.text` AOT execution (`dreamvm-core-jit/aot-runtime`) with zero
  `cranelift-codegen` or `memmap2`.
- `full` (default): full OTP 29, Elixir, Cranelift Tier-1/Tier-2 JIT, fibers,
  I/O, crypto, mutual TLS distribution, and Rustler SDK support.

Runtime profiles (`none`, `minimal`, `otp`, and `elixir` in `dream.toml`) select
which runtime archives an assembled executable embeds.

See [Native process capability boundary](native/native-process-capability-boundary.md)
for the checked package exclusions and supported behavior.

## Identities and terms

Atoms, pids, references, ports, and node names have one canonical identity in
`erly-symbols`. DREAM wraps those values in `dreamvm-core-word` only where the
VM needs a packed or generation-aware representation. Public messaging and
process APIs convert at the ownership boundary rather than inventing
application-specific identity types.

`dreamvm-core-word` and `dreamvm-core-heap` own the VM's internal tagged words
and generational per-actor heaps. `dreamvm-nif` provides the Rust authoring
codec: borrowed `TermRef` values for decoding, `OwnedTerm` for detached
arbitrary terms, and typed `Encode` and `Decode` implementations. `dreamvm-etf`
handles the external term format. Keeping these jobs separate prevents internal
word layout from leaking into ordinary Rust protocol types.

## Bytecode execution

The execution path is deliberately staged:

```text
erly-beam (.beam chunks)
    -> dreamvm-core-code (BytecodeStream + SPACE_LITERAL + CodeServer)
    -> dreamvm-core-exec / dreamvm-core-jit
    -> dreamvm-core-actor
```

`erly-beam` parses raw `.beam` containers, and `dreamvm-core-code`
validates and lowers chunks into `CodeModule` bytecode streams, inline caches,
and literal regions inside `CodeServer`. `dreamvm-core-exec` executes turns in
its interpreter loop and coordinates multi-scheduler execution over
`dreamvm-core-actor`, while `dreamvm-core-jit` compiles hot functions to native
code with Cranelift and shares the same actor turn, inline-cache, and BIF
contracts.

BIFs are registered through `dreamvm-core-bif`
and the `#[bif]` surface; pure and subsystem BIF families live at layer 6.

## Ownership and asynchronous work

Mutable actor lifecycle and heap state belongs to its owning scheduler shard.
Host tasks, OS threads, distribution drivers, and other asynchronous producers
do not borrow another actor's `RegionOwner` or scheduler-local state. They
submit typed signals or substrate effects, ring the target scheduler's
doorbell, and let the owning scheduler apply the transition.

Each actor owns a safe generational `RegionOwner` (`SPACE_YOUNG` and
`SPACE_OLD` buffers plus typed cold records in `dreamvm-core-heap`), while
cross-process messages detach into `DetachedTerm` payloads (`SPACE_DETACHED`)
or copy directly at send time without cross-actor heap pointers. Public Rust
uses scoped borrows or explicit `OwnedTerm` values.

All scheduler shards in a VM share `CodeServer`, `AtomTable`, `PidSlotDirectory`,
and VM-owned subsystem registries (`dreamvm-ets`, `dreamvm-bif-io` file,
socket, and port tables), while keeping run queues, timer wheels, and turn
execution shard-local. Multiple `Vm` instances have separate state and
lifecycle, even when they borrow the same host Tokio runtime.

Scheduler fibers are different from host async tasks: a fiber's coroutine body
runs and is destroyed on its scheduler thread through `dreamvm-fiber`. It
cooperates through explicit receive, call, send, and timer operations. Blocking
work belongs in a bounded thread process; async libraries belong in an async
process.

The detailed invariants live in the
[`dreamvm-core-actor` scope](../crates/dreamvm-core-actor.md),
[`dreamvm-core-exec` scope](../crates/dreamvm-core-exec.md), and
[Rust process-home guide](../reference/rust-sdk/process-homes.md).

## Distribution and applications

`dreamvm-distribution` owns the wire protocol and connection machinery.
`dreamvm-node` composes that protocol into a live distributed node. Assembled
application executables produced by `dreamvm build` link
[`dreamvm-runner`](../crates/dreamvm-runner.md), while developer workstation
tooling (`init`, `new`, `build`, `dev`, `lint`, `debug`, `mcp`, `test`) lives in
[`dreamvm-cli`](../crates/dreamvm-cli.md) above `dreamvm-runner`.

`dreamvm-native` exposes embedded distribution through `dreamvm-node`'s
`NamedVm` and `VmCluster`. The dependency direction stays clean: host-runtime
never depends on the node. `CoreVm::distribution_parts` hands the node the
VM's process directory, tables, identity cell, and code-server resolvers, and
the node installs its `NodeVmHooks` as the VM's subsystem hooks, which run on
the owning scheduler threads to preserve per-VM ownership. Seed discovery and
reconnect policy stay above the SDK.

## Test structure

Compatibility tests use committed `.beam` fixtures built with the OTP version
pinned in `mise.toml`. Differential tests compare DREAM with that reference VM.
Constructed terms and processes remain useful for focused invariants, but they
do not replace bytecode fixtures when observable BEAM behavior is under test.

The main test-support crates are:

- `dreamvm-test-support` for committed fixtures, provenance, private EPMD, and live-OTP harness helpers;
- `dreamvm-test` for the public external-project testing facade, toolchain discovery, and oracle/term-notation harness; and
- `dreamvm-acceptance` for process-level workflows against the built CLI.

Use targeted checks while iterating. The [working loop](../process/loop.md)
defines branch-checkpoint, integrated-candidate, and final-acceptance
validation. The compatibility evidence standard is in
[Test discipline](../stewardship/test-discipline.md).
