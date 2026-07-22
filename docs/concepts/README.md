# Concepts

These pages build the mental models behind DREAM's guides. Start with the
language and workflow you already know, then follow links only as deep as your
task requires.

## What DREAM runs

- [Why DREAM](../why-dream.md) explains when a Rust implementation of a
  BEAM-compatible VM is useful.
- [Rust and BEAM interoperability](../rust-interop/README.md) introduces the
  ways native Rust and BEAM code compose.
- [Coming from Rust](../rust-interop/11-coming-from-rust.md) explains BEAM
  processes, messages, supervision, and applications in Rust terms.
- [Coming from Erlang or Elixir](../rust-interop/12-coming-from-erlang.md)
  explains Rust ownership, typed handles, and host-runtime choices in BEAM
  terms.

## Processes, ownership, and boundaries

- [Choose where native Rust runs](../rust-interop/01-tiers.md) explains which
  VM and scheduler own a process.
- [Terms and the Rust codec](../rust-interop/02-terms-and-codec.md) explains how
  Rust and BEAM values correspond.
- [Messaging between Rust and BEAM](../rust-interop/04-messaging.md) explains
  how those values cross process boundaries.
- [Errors, exits, and cancellation](../rust-interop/05-lifecycle.md) explains how
  failures appear on both sides.

## Native code choices

- [Rustler or DREAM-native?](../guides/rustler-vs-native.md) explains why
  DREAM-native is the default and when running one Rust source tree on both
  standard Erlang/OTP and DREAM makes the compatibility shim worthwhile.
- [Environment and suspension](../rust-interop/03-env-and-suspend.md) explains
  how a BEAM call gives Rust access to VM services and asynchronous work.
- [Native functions from Rust or Rustler](../rust-interop/19-native-functions.md)
  explains the two authoring doors, typed boundary, scheduler budget, and
  compatibility limits.
- [Performance and scheduling](../rust-interop/15-performance.md) explains the
  scheduler consequences of work that crosses the native boundary.

## Deeper implementation reading

The [architecture overview](../design/01-architecture.md) and
[architecture decisions](../decisions/README.md) are maintainer-oriented
internals. They are useful after the public model is clear, but are not
required to use DREAM.
