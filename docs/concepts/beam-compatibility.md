# What BEAM compatibility means

DREAM is a second implementation of a runtime that already has one. Everything
about how it is built and tested follows from what that obliges it to do.

The commitment is specific: a `.beam` file loaded by DREAM should produce the
same observable result it produces on the pinned OTP release. Not similar, not
close enough for the documented cases. If it differs, that is a bug in DREAM.

## Why the bar is set there and not lower

A weaker promise sounds reasonable and does not survive contact with real code.

Your dependencies were written against the C BEAM's actual behaviour, including
the parts nobody documented. OTP libraries rely on exact mailbox ordering, on
which exception a BIF raises for a particular bad argument, on how `on_load`
interacts with code purging. Approximate compatibility means the common paths
work and something breaks a month later inside a library you did not write, for
a reason that does not reproduce on standard OTP.

So the compatible surface includes the undocumented parts. Bytecode execution
and arithmetic, mailbox and selective-receive ordering, links and monitors and
aliases, BIF results and the exceptions they raise, ETF and distribution
framing down to atom caching and ticks, module loading and hot code
replacement.

## Extensions are additive

DREAM adds things the BEAM does not have: native Rust processes, typed
protocols, three execution homes, its own tracing.

The rule is that these add capability without changing what pure BEAM code
observes. Erlang code running next to a Rust service sees ordinary processes
and ordinary messages. You can decline every DREAM-specific feature and get an
ordinary BEAM.

## Receive timeout values

DREAM accepts the same `receive ... after T` values as OTP 29.1.2. `T` may be
`infinity` or an integer from 0 through 4,294,967,295 milliseconds. When no
message matches, a negative integer, a non-integer, or a larger integer raises
`error:timeout_value` before the process parks. A matching queued message is
selected before this timeout validation, as it is in OTP.

That ceiling is specific to `receive`. The `erlang:send_after/3,4` and
`erlang:start_timer/3,4` BIFs accept delays beyond it while the resulting
deadline remains inside the VM's monotonic-clock range. Code that calculates
timeouts should therefore preserve which operation will consume the value
rather than applying one global timer limit.

## Differential testing is the mechanism

A test asserting DREAM returns the right answer encodes what its author
believed the right answer was. When the question is "does this match a system
with decades of accumulated behaviour", the author's belief is the weak link.

A differential test runs the same input on DREAM and on the pinned OTP release
and requires the results to match. It has no opinion, which is the point: it
catches the cases nobody thought to have an opinion about.

Two consequences worth knowing as a user:

- **Compatibility claims come with the test that proves them.**
  [What works end-to-end today](../reference/what-works.md) names one per claim.
- **Bytecode tests use real `.beam` fixtures** compiled from source against the
  pinned OTP, rather than constructed inputs, so a test cannot pass against a
  mock while reality is broken.

## The OTP version is pinned on purpose

"Compatible with OTP" is not a checkable statement; behaviour differs between
releases. DREAM names an exact release in `mise.toml`, tests against it, and
moves deliberately, regenerating fixtures and oracles when the pin changes.

So when documentation says DREAM matches OTP, it means that release. A
different release is a different question, and one the project answers by
bumping the pin rather than by hoping.

## Where DREAM is free

Data structures, scheduling internals, allocation strategy, diagnostics, and
instrumentation are DREAM's own. When a choice is invisible to BEAM code and
standard tools, clarity and speed decide it. When it is observable, or when
nobody is sure, DREAM matches OTP and adds a test.

OTP explicitly leaves several quantities unspecified or non-deterministic: map
iteration order, exact reduction counts, garbage-collection timing and
frequency, heap sizes, and internal hash values. DREAM does not imitate C ERTS
internals to reproduce OTP's values for those quantities; see
[OTP implementation differences](../reference/otp-implementation-differences.md)
for the exact boundaries.

Performance never justifies a compatibility regression. A faster answer that
differs from OTP is a wrong answer.

## When you find a difference

Treat it as a bug unless it is documented as an additive extension. Keep the
smallest reproducer, run it on both, and check
[OTP parity gaps](../reference/otp-parity-gaps.md), which is the register of every known
divergence and how each is tracked, and the
[compatibility matrix](../reference/beam-compat-matrix.md) for per-module status.

Gaps are stated rather than hidden. A missing capability reports a visible
failure instead of returning a plausible-looking value, because a fabricated
result is harder to debug than an error.

## Related

- [Known limitations](../reference/known-limitations.md): what is unsupported today.
- [Acceptance testing](../guides/acceptance-testing.md): differentials in the
  test suite.
- [OTP implementation differences](../reference/otp-implementation-differences.md):
  intentional runtime choices where OTP leaves behavior unspecified.
