# Design overview

Status: Superseded. Written before `docs/concepts/` existed. Readers wanting
the ideas should use [concepts](../../concepts/README.md); maintainers
wanting the crate map should use [architecture](../architecture.md). Kept as
the original statement of the layering intent.

DREAM is a Rust implementation of a BEAM-compatible virtual machine. It loads
`.beam` modules, runs Erlang and Elixir applications, speaks Erlang
distribution, and lets Rust services participate in the same process model.
It is a new VM implementation, not a port of the C BEAM and not a new source
language.

This page introduces the main design boundaries. See the
[architecture guide](../architecture.md) for the crate and dependency layout,
and the [Rust interoperability guide](../README.md) for the public
application API.

## One process model

BEAM and native Rust processes use the same pids, mailboxes, links, monitors,
registration, and supervision protocols. A Rust service can receive an
ordinary `gen_server:call/2`, and BEAM code does not need a second bridge
protocol to identify or address it.

Rust applications use the `dreamvm-native` SDK. It provides three process
homes for different kinds of work:

- async tasks for I/O-oriented work on a host async runtime;
- bounded OS threads for blocking work; and
- scheduler fibers for resumable work owned by the VM scheduler.

Applications that only need this native process model can omit the bytecode
engine and OTP runtime content. The default SDK feature set includes the full
BEAM-capable VM. The [process homes guide](../../reference/rust-sdk/process-homes.md) explains
when to choose each home and the [embedding guide](../../reference/rust-sdk/embedding.md)
covers VM ownership and shutdown.

## BEAM compatibility

Code compiled for DREAM's pinned OTP version should observe the same behavior
under DREAM and the reference VM. This includes bytecode execution, BIFs
(built-in functions), mailbox ordering, errors, code loading, and distribution
protocols. DREAM-only features are additive: using a native Rust process must
not change the behavior seen by otherwise ordinary BEAM code.

Compatibility-sensitive work uses real `.beam` fixtures and differential
tests against the OTP version pinned in `mise.toml`. When the two VMs disagree,
the implementation or the expectation is investigated against OTP source; the
oracle is not adjusted merely to make a test pass. The full policy is in
[BEAM compatibility](../../stewardship/beam-compatibility.md) and
[test discipline](../../stewardship/test-discipline.md).

## Runtime structure

DREAM is a layered Cargo workspace. Lower layers own data formats and pure
runtime values. Higher layers add bytecode execution, processes, VM services,
distribution, embedding, and command-line applications. The dependency rule
is checked by `cargo xtask check-layers`.

The main boundaries are:

- **Foundation:** terms, atoms, errors, `.beam` loading, and other data
  structures. These crates do not depend on an async runtime.
- **Execution:** IR, the interpreter, BIFs, process state, scheduling, garbage
  collection, ETS, code loading, and ports.
- **VM services:** node coordination, distribution, JIT integration, runtime
  configuration, and the embeddable VM facade.
- **Application API:** `dreamvm-native` for Rust applications and
  `dreamvm-cli` for the stock command-line application.

Canonical identities such as atoms, pids, references, ports, and node names
come from `erly-symbols`. DREAM may wrap an identity to store it efficiently
inside the VM, but it does not create a second identity system. Protocol and
format crates from erly are reused at the corresponding lower layers.

See [Architecture](../architecture.md) for the enforced layer map and the
[crate index](../../crates) for the responsibility of each workspace crate.

## Embedding and application assembly

`Vm::start` creates an application-owned VM. Multiple VMs may run in one
host process with separate VM state and lifecycle, including on a shared Tokio
runtime. This is useful for local isolation and controlled workloads, but it
does not provide process crash isolation or a security sandbox.

`dreamvm build` assembles a Rust executable with explicit `minimal`, `otp`, or
`elixir` runtime content. Erlang, Elixir, and Gleam application modules and
resources enter the same application bundle. The production bundle is an
immutable baseline. Loose Mix build output can replace that baseline during
development, and the checked rebar3 workflow compiles through the assembled OTP
runtime before loading loose output. The checked Gleam workflow gives its
external compiler only the assembled executable's BEAM commands, then loads the
loose shipment. An assembled Phoenix server also exercises request-driven code
reload after source and resource changes. A complete offline build is not yet
available; the build host supplies the language toolchains and external
packages.

The [assembly guide](../../reference/rust-sdk/assembly.md) describes the supported
project shapes. Current deployment constraints are kept in
[Known limitations](../../reference/known-limitations.md).

## Current status

The pinned-OTP parity push has landed, and the remaining deviations are a
bounded, [tracked list](../../reference/otp-parity-gaps.md). Active work centers on the
external Rust and BEAM interoperability SDK, native process lifecycle,
mixed-language assembly, embedding, examples, and measured performance. DREAM
is pre-1.0 and is built from source.

Release history lives in [CHANGELOG.md](../../../CHANGELOG.md). The
[current plan](../../process/plan.md) names the active arcs and the
[backlog](../../process/backlog.md) tracks the remaining engineering work.
