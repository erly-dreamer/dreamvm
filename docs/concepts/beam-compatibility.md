# What BEAM compatibility means

DREAM is a second implementation of a runtime that already has one. Everything
about how it is built and tested follows from that fact.

The commitment is specific: a `.beam` file loaded by DREAM should produce the
same observable result it produces on the pinned OTP release. If it differs on
the same bytecode and input, that is a bug in DREAM unless documented as an
additive extension.

## Why the bar is set there and not lower

A weaker promise does not survive contact with real dependencies.

Existing Erlang, Elixir, and Gleam libraries rely on the C BEAM's actual
behaviour, including undocumented details: exact mailbox ordering, which
exception a BIF raises for a particular bad argument, and how `on_load`
interacts with code purging. Approximate compatibility lets simple paths pass
while real libraries fail later for reasons that do not reproduce on standard
OTP.

The compatible surface therefore covers bytecode execution and arithmetic,
mailbox and selective-receive ordering, links, monitors, aliases, BIF results
and exceptions, ETF and distribution framing (including atom caching and
ticks), module loading, and hot code replacement. See
[OTP implementation differences](../reference/otp-implementation-differences.md)
and the [BEAM compatibility matrix](../reference/beam-compat-matrix.md) for
exact per-module rules, including `receive ... after` timeout bounds and
validation order.

## Extensions are additive

DREAM adds capabilities the C BEAM does not have: native Rust processes, typed
protocols, three execution homes, durable grains, and built-in deterministic
simulation.

These extensions add capability without changing what pure BEAM code observes.
Erlang or Elixir code running next to a Rust service sees ordinary processes
and ordinary messages.

## Differential testing is the mechanism

A unit test asserting what DREAM returns only encodes what its author thought
the answer should be. When matching a runtime with decades of accumulated
behaviour, the author's assumption is the weak link.

A differential test runs the same compiled `.beam` input on DREAM and on the
pinned OTP release and requires the observable results to match:

```rust,ignore
use dreamvm_test::{OwnedTerm, Vm};

#[dreamvm_test::test(otp)]
fn matches_pinned_otp_result(vm: &mut Vm) {
    // Run from the repository root where the committed OTP fixture lives:
    vm.load("crates/dreamvm-test-support/fixtures/factorial.beam")
        .expect("load pinned OTP fixture");
    vm.assert_matches_otp("factorial", "fact", &[OwnedTerm::from_i64(20)])
        .expect("DREAM matches OTP 29.1.2");
}
```

Two practices back this up:

- **Compatibility claims link to live verification.** See
  [Features](../features.md) for current capabilities and the
  [OTP conformance report](../reference/conformance/otp.md) for upstream suite
  results.
- **Bytecode tests use real `.beam` fixtures** compiled from source against the
  pinned OTP rather than mocked interpreters, so tests exercise real compiler
  output.

## The OTP version is pinned on purpose

"Compatible with OTP" is only checkable against a specific release. DREAM pins
an exact OTP release in `mise.toml`, tests against it, and regenerates fixtures
and oracles deliberately whenever that pin advances.

## Where DREAM is free

Data structures, scheduling internals, allocation strategy, diagnostics, and
instrumentation are DREAM's own. When a choice is invisible to BEAM code and
standard tools, clarity and speed decide it. When it is observable, DREAM
matches OTP and adds a test.

OTP leaves several quantities unspecified or non-deterministic: map iteration
order, exact reduction counts, garbage-collection timing and frequency, heap
sizes, and internal hash values. DREAM keeps its own design for those
quantities; see
[OTP implementation differences](../reference/otp-implementation-differences.md)
for the exact boundaries.

Performance never justifies a compatibility regression. A faster answer that
differs from OTP is a wrong answer.

## When you find a difference

Treat it as a bug unless it is documented as an additive extension. Keep the
smallest reproducer, run it on both DREAM and OTP, and check
[OTP parity gaps](../reference/otp-parity-gaps.md) (the live register of known
divergences) and the
[BEAM compatibility matrix](../reference/beam-compat-matrix.md).

Gaps are reported openly rather than hidden behind plausible-looking stub
values, because a visible error is easier to diagnose than silent divergence.

## Related

- [Known limitations](../reference/known-limitations.md): what is unsupported
  today.
- [Testing from BEAM](../guides/testing-from-beam.md): differential and
  acceptance suites in practice.
- [OTP implementation differences](../reference/otp-implementation-differences.md):
  intentional runtime choices where OTP leaves behaviour unspecified.
