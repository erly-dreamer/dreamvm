# Concepts

These pages explain why DREAM works the way it does: what the objects are, who
owns what, and where each guarantee stops. You do not need them to get started
(the [guides](../guides/README.md) are the better first stop), but they answer
the questions the guides assume.

Unfamiliar terms are defined in the [glossary](../reference/glossary.md).

## Read in order

Each page stands alone, but they build:

1. [The process model](process-model.md): isolation, let-it-crash, and why
   supervision makes recovery a property of structure rather than of code.
2. [Ownership and lifetime](ownership-and-lifetime.md): who owns the VM, what
   a handle is, and what cancelling an operation commits.
3. [Where the two type systems meet](type-systems.md): why a codec exists,
   what it checks, and where static typing stops.
4. [Scheduling and fairness](scheduling.md): reductions, why native code is
   the exception, and why there are three process homes.
5. [What BEAM compatibility means](beam-compatibility.md): the promise, why
   differential testing is the mechanism, and what to do when behaviour
   differs.
6. [Trust and isolation boundaries](trust-and-isolation.md): which kind of
   isolation each boundary provides, and which it does not.
7. [Virtual actors (grains)](virtual-actors.md): identity-addressed lifecycles,
   decoupled arbitration and residence, monotonic epoch fencing, causal
   reentrancy, and deterministic journal replay.

## Coming from one side or the other

- [Coming from Rust](../guides/coming-from-rust.md): a walkthrough of
  the SDK from startup to testing, in Rust terms.
- [Coming from Erlang or Elixir](../guides/coming-from-beam.md):
  the same ground in BEAM terms.
- [Why DREAM](why-dream.md): the problem DREAM solves, and when another
  design is simpler.

## Full contracts

The concept pages explain the model. For exact errors, edge cases, and
per-operation semantics, each subsystem has a contract page:

| Subsystem | Walkthrough | Full contract |
| --- | --- | --- |
| Process homes | [Guide](../guides/process-homes.md) | [Contract](../reference/rust-sdk/process-homes.md) |
| Terms and the codec | [Guide](../guides/messages-and-terms.md) | [Contract](../reference/rust-sdk/terms-and-codec.md) |
| Environment and suspension | [Guide](../guides/env-and-suspend.md) | [Contract](../reference/rust-sdk/env-and-suspend.md) |
| Messaging | [Guide](../guides/messaging.md) | [Contract](../reference/rust-sdk/messaging.md) |
| Failures and cancellation | [Guide](../guides/errors-and-lifecycle.md) | [Contract](../reference/rust-sdk/lifecycle.md) |
| Typed imports | [Guide](../guides/imports.md) | [Contract](../reference/rust-sdk/imports.md) |
| Native functions | [Guide](../guides/native-functions.md) | [Contract](../reference/rust-sdk/native-functions.md) |
| Assembly | [Guide](../guides/assembly.md) | [Contract](../reference/rust-sdk/assembly.md) |
| Embedding | [Guide](../guides/embedding.md) | [Contract](../reference/rust-sdk/embedding.md) |
| Virtual actors (grains) | [Guide](../guides/durable-grains.md) | [Contract](../reference/rust-sdk/grains.md) |
| Script sandbox | [Guide](../guides/script-sandbox.md) | [Contract](../reference/rust-sdk/sandbox.md) |
| Dev reload | [Guide](../guides/dev-workflow-and-hot-reload.md) | [Contract](../reference/rust-sdk/dev-reload.md) |
| Observability | [Guide](../guides/observability.md) | [Contract](../reference/rust-sdk/observability.md) |
| Performance | [Guide](../guides/performance.md) | [Contract](../reference/rust-sdk/performance.md) |

- [Migrating Rustler NIFs](../guides/migrating-nifs.md): choosing between
  DREAM-native functions and the Rustler shim.
- [Rust process recipes](../guides/cookbook.md): focused process,
  messaging, and embedding patterns.

## Deeper reading

See [OTP implementation differences](../reference/otp-implementation-differences.md)
and [What works today](../reference/what-works.md) for concrete runtime details
and verified scenarios.
