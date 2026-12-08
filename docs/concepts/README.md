# Concepts

A Rust service and an Erlang process can send each other messages inside the
same VM. These pages explain what they share, who owns their state, and what
happens when one waits, fails, or stops.

## Read in order

1. [The process model](process-model.md) explains how mailboxes keep state
   private and how a supervisor helps a failed process start again.
2. [Ownership and lifetime](ownership-and-lifetime.md) follows the VM, a
   process, and the handle you use to reach it through shutdown.
3. [Where the two type systems meet](type-systems.md) shows which Elixir
   pattern matches a Rust value and what arrives when a message has another shape.
4. [Scheduling and fairness](scheduling.md) explains how BEAM processes take
   turns and where to put Rust code that needs to block.
5. [What BEAM compatibility means](beam-compatibility.md) shows how to compare
   the same compiled program on DREAM and Erlang/OTP.
6. [Trust and isolation boundaries](trust-and-isolation.md) distinguishes a
   process crash, a script quota, and an operating system security boundary.
7. [Virtual actors (grains)](virtual-actors.md) explains how a caller can keep
   using the same key after the worker that served it has gone idle.

## Coming from one side or the other

Choose [Start from Rust](../guides/start/02-start-from-rust.md) if processes and
supervision are new to you, or [Start from BEAM](../guides/start/03-start-from-beam.md)
if you're bringing an Erlang, Elixir, or Gleam application. You can look up
terms from either ecosystem in the [glossary](../reference/glossary.md).

## Deeper reading

Explore the [features overview](../features.md) for examples or pick a task
from the [guides](../guides/README.md). For an exact contract, use the
[Rust SDK reference](../reference/rust-sdk/README.md) or check the
[OTP implementation differences](../reference/otp-implementation-differences.md).
