# Test discipline

Tests provide evidence for the behaviour DREAM promises. Match the test to the
contract: internal invariants can use constructed values, while BEAM behaviour
needs real bytecode and an OTP oracle.

## Real `.beam` fixtures

Bytecode execution tests use `.beam` files compiled from source with the
`mise.toml`-pinned Erlang, Elixir, or Gleam toolchain. Keep the source beside the
committed fixture so a reader can understand it and the test remains stable
without compiling during every run.

Regenerate fixtures with:

```text
cargo xtask gen-fixtures
```

A hand-written instruction stream is appropriate for an IR invariant. It is not
evidence that a normal compiler-produced module loads and runs correctly.

Evidence attaches to the observable contract, not to every internal leaf that
helps implement it. Reuse an existing real fixture and oracle when they already
exercise the changed reachable route and its meaningful result or exception
boundary. Add or extend a fixture when the change makes a new compiler-produced
instruction or call shape reachable, or exposes behavior that the maintained
case does not cover. Internal helpers can use constructed tests for their own
invariants, while user-visible runtime paths still require evidence through the
reachable BEAM boundary.

## Differential testing

When DREAM must match OTP, run the same meaningful input against both and
compare the observable result. Pinning the toolchain names the reference;
capturing or regenerating the oracle records what that reference did.

Oracle shapes differ by subsystem. An interpreter test may compare a return or
exception, a loader test compares a stable projection of `ModuleRepr`, and a
protocol test compares decoded states or deterministic wire fields. Do not
compare unstable values such as raw pids or connection nonces without first
normalizing them.

`cargo xtask gen-all-oracles` verifies the maintained oracle set without
rewriting it. Individual generator commands own deliberate updates; for example,
`cargo xtask gen-loader-oracle` rebuilds the loader projection. Review generated
diffs as compatibility changes, not formatting churn.

An oracle must come from the pinned reference implementation or its source. A
second implementation of DREAM's own assumptions is not an oracle.

### Normalizing unspecified quantities in differentials

Differential tests must verify observable BEAM contracts without locking DREAM
into ERTS's unspecified internal mechanisms (see
[beam-compatibility.md](beam-compatibility.md#implementation-freedom)):

- **Unordered collections and proplists:** sort `maps:to_list/1`, `maps:keys/1`,
  `maps:values/1`, `ets:tab2list/1` on unordered tables, `trace_info(_, flags)`,
  and `garbage_collection` or `system_monitor` info proplist keys before
  comparing with OTP, while separately asserting internal consistency across
  DREAM's own accessors on the same value.
- **Reductions, traps, and preemption:** assert linear `Theta(N)` growth on bulk
  operations, `O(1)` cost on scalar operations, balanced `out`/`in` trace pairs,
  and live sibling progress under `+S 1` concurrency. Never assert `2%` exact
  reduction bands against OTP or pin private `erts_internal:*_trap` /
  `erlang:bif_return_trap/2` MFA names.
- **Heap sizes, GC cadence, and word widths:** assert `O(live)` bounded memory,
  garbage reclamation after churn, DAG sharing (`size_shared({X, X}) <
  flat_size({X, X})`), and `max_heap_size` termination (`killed` when exceeded)
  rather than exact C struct word counts, `mbuf_size` splits, per-collection
  Fibonacci block sequences, or 60-bit vs. 61-bit small-integer boxing points.
- **Repairing over-pinned tests:** if an existing test fails solely because it
  pinned one of these unspecified ERTS quantities, normalize the test assertion
  to the documented behavioral invariant in the same change rather than copying
  ERTS's internal mechanism into DREAM.

## Constructed and property tests

Constructed inputs are a good fit for DREAM-owned invariants such as term
ordering, atom interning, queue transitions, or IR encoding. Property tests are
useful for round trips, algebraic laws, and representation invariants.

Neither proves OTP compatibility by itself. A property can faithfully exercise
the same mistaken model as the implementation, so pair behavioural properties
with real fixtures or differential cases at the affected compatibility
boundary.

Inspect mailbox object identity inside the receiver. The result of
`process_info(Pid, messages)` contains copies, so inspecting those messages
does not establish the identity of the original mailbox values.

## Native-facing BIFs

A BIF that replaces an OTP NIF has two observable contracts: the argument shape
sent by the Erlang wrapper and the result or exception produced by the native
implementation. Verify both against the pinned OTP source. At least one test
must invoke the registered BIF with the wrapper's real shape; helper-only tests
are supplementary.

## Regression workflow

For a bug fix:

- add the smallest test that reproduces the failure;
- confirm it fails for the expected reason;
- make the fix; and
- show that the new test and relevant surrounding suite pass.

Concurrency bugs also need repetition, cross-owner execution, or a model test
that would expose the race. A single lucky pass is weak evidence.

## Tests should explain themselves

Use a name that states the behaviour and keep setup close to the assertion.
Comments are useful when they explain why the case matters or cite the OTP
source; narrating obvious lines makes the test harder to scan.

Prefer the repository's real harness APIs and existing fixtures. Do not put
pseudocode for nonexistent helpers in durable guidance: examples are copied by
developers and agents and therefore need to compile or be clearly labelled as
conceptual.

## Required coverage fails loudly

An optional local test may report that an external service or platform feature
is unavailable. Release coverage may not quietly shrink.

`just preflight` prepares the Hex registry and lock-derived package caches,
then checks the pinned language toolchains, `cargo-nextest`, and PTY support
before running the full suite, doctests, SDK consumer modes, launcher
differential, and architecture checks. A missing prerequisite fails with setup
guidance. Platform exclusions name what was not run.

Acceptance work that exercises runtime invariants must run against a debug
binary at least once so `debug_assert!` checks are present. An invariant whose
violation could lead to undefined behaviour needs a release-mode check as well.

## Mocks and test doubles

Do not mock the loader, interpreter, or BIF to claim BEAM compatibility. Such a
test only establishes the mock's behaviour.

Test doubles are appropriate at a boundary that is not under test (for example,
a controllable clock or an application-owned remote service) when they make a
deterministic case possible. Prefer the real component whenever it is practical.

## BEAM driver stack

Tests that construct and drive a low-level scheduler runtime need a 16 MiB
thread stack (`RUST_MIN_STACK=16777216`).
Ordinary OTP boot and callback execution can exceed libtest's default stack.
The workspace test commands in `just test`, `just check`, and preflight's
nextest stage set `RUST_MIN_STACK=16777216` for that command only. Isolated
native and SDK caller-boundary stages keep their ordinary caller stacks.

Use the same setting for a direct workspace nextest invocation:

```text
RUST_MIN_STACK=16777216 cargo nextest run --workspace
```

Tests of a public API's small-caller-stack contract must choose that caller
stack explicitly or run in the separate SDK consumer stage. The interpreter
stack setting does not change deadlines, reduction budgets, or heap limits.
An overflow on the recommended stack still requires its own diagnosis.

## Runtime and coverage

Unexpectedly slow tests deserve investigation, but external processes,
differential probes, stress repetitions, and full boot naturally cost more than
unit tests. Keep required evidence and improve its implementation rather than
skipping it to obtain a fast green build.

Coverage is a diagnostic, not a target. High line coverage cannot compensate
for a missing real-fixture or differential case at a compatibility boundary.
