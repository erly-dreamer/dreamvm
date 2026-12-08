# DREAM features

DREAM runs Erlang, Elixir, and Gleam bytecode and lets a Rust application host
the VM or supply a service inside it. You can start with supervised Rust
workers, add a BEAM caller when you need one, and ship both in one executable.

## BEAM runtime and OTP compatibility

A compiled `.beam` module can exchange messages with Rust processes using
BEAM values such as atoms (symbolic names), tuples, and maps. DREAM checks observable behavior
against Erlang/OTP 29.1.2, including function results, exceptions, and the
ordering of messages from a sender. For a pre-1.0 deployment, check the
[per-module compatibility matrix](reference/beam-compat-matrix.md) and
[known limitations](reference/known-limitations.md) for your application.

The [getting started guide](guides/start/README.md) shows how to embed the
default `dreamvm = "0.1"` SDK or select the `actors` feature for a Rust
program that needs only the process model.

## Rust actors and supervision

Give each customer a rate limiter with its own mailbox and token balance.
A typed call waits for a decision, while a cast can add credits without
waiting for a reply. A supervisor can restart a failed worker under the
same registered name, which gives clients a way to find the replacement.
The [actor chapters](guides/actors/README.md) show how to design the messages,
choose a restart policy, and keep blocking work off scheduler threads.

## Rust, Elixir, Erlang, and Gleam together

Export a Rust built-in function with the `#[bif]` attribute, use `#[beam_module]` to give BEAM
functions typed Rust callers, or register a Rust service for an OTP
supervisor to start. For an existing native implemented function (NIF), the
Rustler (a Rust NIF framework for Erlang/Elixir) shim can statically link Rust crates (packages) that use its supported APIs. Follow the
[polyglot guides](guides/polyglot/README.md) to wire up either direction and
use the [Rustler compatibility report](reference/rustler-compatibility-report.md)
to see which native functions your executable contains.

## Durable grains

Address an account by type and key even when it has no running worker.
A grain starts on demand and can save a snapshot on passivation (when an idle
worker stops) or journal each committed turn (each handled message). Rust, Erlang, and Elixir handlers can recover state on
the next call, record an external receipt for replay, and schedule a reminder
that wakes the account. The [grain chapters](guides/grains/README.md) take a
counter from memory to disk and test an upgrade against its old records.

## Distribution

Named DREAM and stock OTP nodes communicate over Erlang distribution. A
client can send to a remote process, monitor its exit, or call a service by
name. DREAM peers can also move a grain to a new owner while clients keep
using its key. The [distribution guides](guides/distribution/README.md) cover
peer discovery, TCP and mutual TLS, QUIC between capable DREAM peers, and
what happens to a grain when its owner loses contact with the majority.

## Sandboxing and isolates

Run a compiled tenant rule with `ScriptSandbox` and set a work budget so the
host regains control even if the rule loops. For a tenant that needs to keep
workers alive across calls, `VmIsolate` has per-isolate limits and a typed
bridge for exchanging messages. These controls operate inside the host
process. Hostile native code requires an OS isolation boundary. The
[sandboxing guide](guides/sandboxing.md) exercises the limits with Rust
and Erlang or Elixir rules.

## Deterministic simulation and testing

With `dreamvm-test = "0.1"`, Rust tests can call BEAM modules and compare
their replies with stock OTP. The CLI also runs projects' BEAM test suites.
Use `dreamvm test --sim` to advance virtual time, inject a network split or
disk fault, and replay the recorded schedule behind a failure. The
[testing and simulation guides](guides/testing-and-sim/README.md) follow a
distributed lease through a partition and show how to shrink a failing case.

## Observability and time-travel debugging

Use `dreamvm top` to find the process with a growing mailbox, then inspect
its state or profile the work holding up its callers. For a recorded
simulation, `dreamvm debug replay` lets you step backward and trace a
message to its sender. The [observability and debugging guides](guides/observability-and-debugging/README.md)
cover live metrics, crash dumps, and the data you need to replay an incident.

## Builds, boot snapshots, and the CLI

Use `dreamvm dev` while editing a mixed project and `dreamvm build` to
package the application, its data files, and its runtime into one executable.
You can compile functions ahead of time, embed a boot snapshot, and compare
startup time and file size on your target. The [build and operations chapters](guides/build-and-ops/README.md)
also show how to run a daemon and check readiness while its applications start.

## Standalone erly crates

A Rust release-inspection tool can read a module's export table with
`erly-beam = "0.1"` and decode serialized BEAM values (Erlang terms) with `erly-etf`.
These standalone crates work without starting a VM. The [standalone crate guide](guides/standalone-erly-crates.md)
compares a report produced in Rust with the bytes produced by Erlang.

## Phoenix and Rust LiveView

A Phoenix application can mount a view implemented with
`dreamvm-liveview = "0.1"`. Rust handles typed assigns and renders the view,
while Phoenix manages the browser connection and sends updates. Start with
the [Rust LiveView guide](https://github.com/erly-dreamer/dreamvm-liveview/blob/main/docs/guides/liveview/README.md)
and use the [LiveView SDK reference](https://github.com/erly-dreamer/dreamvm-liveview/blob/main/docs/reference/rust-sdk/liveview.md)
for callback and rendering contracts.
