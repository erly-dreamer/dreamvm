# What BEAM compatibility means

Suppose an Elixir library sends two messages to the same worker. If its
Erlang code waits for the second one first, the first must still be there
when it next looks for it. You can rely on that behaviour when a Rust
application embeds DREAM and loads the library's compiled bytecode, too.

DREAM targets the observable behaviour of Erlang/OTP, the reference runtime
and standard libraries. The unit of comparison is the same compiled
`.beam` file running on the same inputs.

## Why the bar is set there and not lower

A library may match a specific exception from a built-in function (BIF) or
rely on the order in which a process sees messages from one sender. Changing
either can send the library down a different branch even when its usual
success case works.

The contract covers results and exceptions, selective receive, links and
monitors, module loading and replacement, and the formats peers use to
exchange terms and messages. The [BEAM compatibility matrix](../reference/beam-compat-matrix.md)
gives the details for individual operations.

## Extensions are additive

A Rust service can expose a typed request, choose how it waits, or keep state
under a durable grain key. An Erlang caller can still address that service by
its process identifier (pid) and send an ordinary BEAM term. The caller
doesn't need to know the Rust type or which thread runs the service.

## Differential testing is the mechanism

A differential test runs the same compiled module on DREAM and OTP. For
example, save this Erlang module as `mail_order.erl`. Its `pair/0` export is
a function called `pair` that takes no arguments.

```erlang
-module(mail_order).
-export([pair/0]).

pair() ->
    erlang:send(self(), first),
    erlang:send(self(), second),
    B = receive second -> second end,
    A = receive first -> first end,
    {B, A}.
```

Compile it once with `erlc mail_order.erl` and call `mail_order:pair().` from
both `erl` and `dreamvm erl` in that directory. Both return `{second,first}`.
The first receive skipped the older message to find the one it wanted. The
second receive found that older message still waiting in the same mailbox.

You can use the same technique with [your BEAM test suite](../guides/testing-and-sim/01-testing-rust-and-beam.md)
or compare an export from Rust with `dreamvm_test::Vm::assert_matches_otp`.
The [OTP conformance report](../reference/conformance/otp.md) records how
DREAM fares on OTP's own suites.

## The OTP version is pinned on purpose

DREAM uses OTP 29.1.2 as its reference. When you compare a result, record
the OTP version along with the input so someone else can repeat the test.
When the reference version changes, DREAM updates its compiled fixtures and
checks the expected results against the new release.

## Where DREAM is free

A map must preserve its key/value associations, but OTP leaves its default
iteration order unspecified. A test can compare the returned associations
without requiring the first key to be the same on both VMs. Exact reduction
counts, heap sizes, and the timing of garbage collection also depend on
runtime choices. The [OTP implementation differences](../reference/otp-implementation-differences.md)
describe those boundaries.

## When you find a difference

Keep the smallest compiled module and input that show the difference, along
with the value, exception, or message sequence you saw on each VM. Check
the [OTP parity gaps](../reference/otp-parity-gaps.md) for a known issue or a
documented safety decision. If the behaviour is specified and the difference
is new, that comparison makes a reproducible DREAM bug report.

## Related

- [Known limitations](../reference/known-limitations.md) lists unsupported capabilities.
- [Testing from BEAM](../guides/testing-and-sim/01-testing-rust-and-beam.md) shows how to run your suite on DREAM.
- [OTP implementation differences](../reference/otp-implementation-differences.md) describes the runtime choices a comparison should allow for.
