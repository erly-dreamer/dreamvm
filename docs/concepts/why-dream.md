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

The runtime retains typed Rust callback and resource codecs. Runtime-installed
compiled Rust service factories support BEAM callers; see
[Use Erlang and Rust](../guides/erlang-with-rust.md). Generated native execution
remains unavailable. The former supervised counter and Rust LiveView examples
used the retired owning-term callback path and remain in Git history. Their
behavior is not a current deployment claim.

## What the current paths offer

| Need | Current DREAM path |
| --- | --- |
| Run Erlang or Elixir bytecode | Default BEAM runtime and application bundles |
| Call BEAM functions from Rust | Embedded VM, eval, and typed imports |
| Give Rust work pids, mailboxes, and supervision | `native-processes` and Rust process homes |
| Run Phoenix and LiveView | BEAM-only Phoenix application on DREAM |
| Start linked Rust services from BEAM | Runtime-installed compiled process factories |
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

The [guides](../guides/README.md) cover source setup, the Rust process model,
BEAM execution, testing, assembly, and operations.
