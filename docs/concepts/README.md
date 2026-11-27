# Concepts

These pages explain why DREAM works the way it does: what the objects are, who
owns what, and where each guarantee stops. You do not need them to get started
(the [features overview](../features.md) and [guides](../guides/README.md) are
the better first stop), but they answer the questions the guides assume.

Unfamiliar terms are defined in the [glossary](../reference/glossary.md).

## Read in order

Each page stands alone, and together they build the full mental model:

1. [The process model](process-model.md): isolation, let-it-crash, and why
   supervision makes recovery a property of structure rather than of code.
2. [Ownership and lifetime](ownership-and-lifetime.md): who owns the VM, what
   a handle is, and what cancelling an operation commits.
3. [Where the two type systems meet](type-systems.md): why a codec exists,
   what it checks, and where static typing stops.
4. [Scheduling and fairness](scheduling.md): reductions, adaptive native BIF
   fairness, and why Rust processes have three homes.
5. [What BEAM compatibility means](beam-compatibility.md): the promise, why
   differential testing is the mechanism, and what to do when behaviour
   differs.
6. [Trust and isolation boundaries](trust-and-isolation.md): which kind of
   isolation each boundary provides, and which it does not.
7. [Virtual actors (grains)](virtual-actors.md): keyed stateful actors
   activated on demand and unloaded when idle, plus epoch fencing, call-chain
   reentrancy, and journal replay.

## Coming from one side or the other

- [Coming from Rust](../guides/coming-from-rust.md): vocabulary bridge and
  reading path in Rust terms.
- [Coming from Erlang, Elixir, or Gleam](../guides/coming-from-beam.md): the
  same ground in BEAM terms.

## Deeper reading

- [Features overview](../features.md): capability tour with runnable excerpts
  and starting links.
- [Rust SDK reference](../reference/rust-sdk/README.md): exact error enums,
  cancellation rules, and per-subsystem contracts.
- [OTP implementation differences](../reference/otp-implementation-differences.md):
  intentional internal choices where OTP leaves behaviour unspecified.
