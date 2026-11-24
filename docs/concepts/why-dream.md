# Why DREAM

DREAM (Daniel's Rusty Erlang Abstract Machine) is a BEAM virtual machine
written in Rust. It runs Erlang and Elixir applications and exposes a Rust
process model with pids, mailboxes, links, monitors, and supervision. A Rust
application can also embed the VM and call BEAM code.

## Why the process model matters

BEAM work is split into lightweight processes with private state and
mailboxes. A process failure has a defined exit reason. Links, monitors, and
supervisors let other processes observe it and start a replacement. This
structure makes failure recovery part of the application design.

DREAM implements that model in Rust as well as executing BEAM bytecode. The
`native-processes` feature supports Rust-only async, thread, and fiber process
homes without a BEAM engine. The default `beam` feature adds bytecode
execution, code loading, and OTP runtime services on the selected process
heap.

## Use Rust with BEAM code

Rust can own a VM, load Erlang or Elixir modules, and call them through typed
imports or eval. [Calling BEAM](../../examples/calling-beam/) and
[Embedded Elixir](../../examples/embedded-elixir/) are runnable examples.
DREAM can also package BEAM applications into an executable;
[Phoenix acceptance](../guides/phoenix-liveview.md) exercises this with
BEAM-only application processes.

The runtime exposes typed Rust callbacks, resource codecs, and statically linked
`#[bif]` and Rustler `0.37.4` NIF modules alongside runtime-installed compiled
Rust service factories; see [Use Erlang and Rust](../guides/erlang-with-rust.md).
Loaded BEAM code executes on Tier-1 and Tier-2 Cranelift JIT compilation by
default, and `dreamvm build` compiles modules ahead of time into static `.text`
object files (`--codegen aot|aot-only|aot-closed`) with `.beam` dead-code
elimination (`--shake=modules|deep`) and `.rodata` boot snapshots (`--snapshot`).

## What the current paths offer

| Need | Current DREAM path |
| --- | --- |
| Run Erlang or Elixir bytecode | Tiered Cranelift JIT, static `.text` AOT (`--codegen aot-only`, `aot-closed`), and `.rodata` boot snapshots |
| Call BEAM functions from Rust | Embedded VM, eval, same-pid `apply`, and typed imports |
| Give Rust work pids, mailboxes, and supervision | `native-processes` and `Async`, `Thread`, `Fiber`, and `TypedGenServer` homes |
| Model keyed entities as durable virtual actors | Identity-addressed grains (`dreamvm::grain` and `:dreamvm_grain`) with lazy activation, idle passivation, monotonic epoch fencing, causal `CallChain` reentrancy, and deterministic journal replay |
| Run Phoenix and LiveView | BEAM-only Phoenix and [Tokenboard](../../examples/tokenboard/) Rust LiveView |
| Start linked Rust services and NIFs from BEAM | Compiled process factories, `#[bif]` functions, and the safe-Rust Rustler shim |
| Sandbox untrusted or multi-tenant BEAM code | `ScriptSandbox` (synchronous, Tokio-free `beam-core` API) and `SandboxedIsolate` with `SandboxSurface`, `IsolateMemoryQuota`, `IsolateAtomDeltaPolicy`, `IsolateFuelBudget`, and `VirtualIoRealm` |
| Reproduce concurrency bugs deterministically | `dreamvm test --sim` (`ddmin` shrinking), `dreamvm debug dap` time-travel, `dreamvm incident export`, and `dreamvm bisect` |
| Reload BEAM and Rust code interactively | `dreamvm dev` with layout-checked native state survival and zero-drop listener handoff |

The Rust-only process model is useful when a service needs addressable state,
monitors, or restart policy but does not need Erlang. The BEAM runtime is useful
when existing `.beam` applications need a Rust host or an alternative VM. An
application with both can iterate with [interactive hot reload](../guides/dev-workflow-and-hot-reload.md)
while keeping protocol and coordination code in BEAM and preparing a Rust
boundary against exact OTP behavior.

## Compatibility and deployment

DREAM is pre-1.0. It compares behavior with the OTP release pinned in
`mise.toml`; a difference on the same BEAM input is a bug unless it is a
documented additive extension. See [What works today](../reference/what-works.md)
and [Known limitations](../reference/known-limitations.md) before evaluating an
application.

DREAM runs in one OS process and is not a hostile-tenant sandbox. Arbitrary C
NIF binaries and dynamic NIF loading are not supported. Use a separate OS
process when components need that isolation. Rust and BEAM applications may
still share an allocator and process-global native code when hosted together.

## Try it

A Rust-only process model:

```console
cargo run --manifest-path examples/process-homes/Cargo.toml
```

Rust calling Erlang and Elixir:

```console
cargo test --manifest-path examples/calling-beam/Cargo.toml
```

Synchronous Tokio-free script sandboxing:

```console
cargo test --manifest-path examples/script-sandbox/Cargo.toml
```

Durable virtual actors with journal replay and reminders:

```console
cargo test --manifest-path examples/durable-grains/Cargo.toml
```

The [guides](../guides/README.md) cover source setup, the Rust process model,
BEAM execution, testing, assembly, and operations.
