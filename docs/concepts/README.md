# Concepts

These pages explain why DREAM works the way it does: what the objects are, who
owns what, and where each guarantee stops. You don't need them to get started —
the [guides](../guides/README.md) are the better first stop — but they answer
the questions the guides assume.

Unfamiliar terms are defined in the [glossary](../glossary.md).

## Read in order

Each page stands alone, but they build:

1. [The process model](process-model.md) — isolation, let-it-crash, and why
   supervision makes recovery a property of structure rather than of code.
2. [Ownership and lifetime](ownership-and-lifetime.md) — who owns the VM, what
   a handle is, and what cancelling an operation commits.
3. [Where the two type systems meet](type-systems.md) — why a codec exists,
   what it checks, and where static typing stops.
4. [Scheduling and fairness](scheduling.md) — reductions, why native code is
   the exception, and why there are three process homes.
5. [What BEAM compatibility means](beam-compatibility.md) — the promise, why
   differential testing is the mechanism, and what to do when behaviour
   differs.
6. [Trust and isolation boundaries](trust-and-isolation.md) — which kind of
   isolation each boundary provides, and which it does not.

## Coming from one side or the other

- [Coming from Rust](../rust-interop/11-coming-from-rust.md) — a walkthrough of
  the SDK from startup to testing, in Rust terms.
- [Coming from Erlang or Elixir](../rust-interop/12-coming-from-erlang.md) —
  the same ground in BEAM terms.
- [Why DREAM](../why-dream.md) — the problem DREAM solves, and when another
  design is simpler.

## Full contracts

The concept pages explain the model. For exact errors, edge cases, and
per-operation semantics, each subsystem has a contract page:

| Subsystem | Walkthrough | Full contract |
| --- | --- | --- |
| Process homes | [Guide](../guides/process-homes.md) | [Contract](../rust-interop/01-tiers.md) |
| Terms and the codec | [Guide](../guides/messages-and-terms.md) | [Contract](../rust-interop/02-terms-and-codec.md) |
| Environment and suspension | [Guide](../guides/env-and-suspend.md) | [Contract](../rust-interop/03-env-and-suspend.md) |
| Messaging | [Guide](../guides/messaging.md) | [Contract](../rust-interop/04-messaging.md) |
| Failures and cancellation | [Guide](../guides/errors-and-lifecycle.md) | [Contract](../rust-interop/05-lifecycle.md) |
| Typed imports | [Guide](../guides/imports.md) | [Contract](../rust-interop/06-imports.md) |
| Native functions | [Guide](../guides/native-functions.md) | [Contract](../rust-interop/19-native-functions.md) |
| Assembly | [Guide](../guides/assembly.md) | [Contract](../rust-interop/07-assembly.md) |
| Embedding | [Guide](../guides/embedding.md) | [Contract](../rust-interop/14-embedding.md) |
| Observability | [Guide](../guides/observability.md) | [Contract](../rust-interop/08-observability.md) |
| Performance | [Guide](../guides/performance.md) | [Contract](../rust-interop/15-performance.md) |

- [Rustler or DREAM-native?](../guides/rustler-vs-native.md) — choosing a
  native surface.
- [Rust process recipes](../rust-interop/cookbook.md) — focused process,
  messaging, and embedding patterns.

## Deeper reading

The [architecture overview](../design/01-architecture.md) and
[architecture decisions](../decisions/README.md) explain DREAM's internals.
They are useful once the concepts above are clear.
