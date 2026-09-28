# dreamvm-test-harness

Layer: exempt (test infrastructure, see ADR 0001)

## Purpose

`dreamvm-test-harness` provides shared integration-test support for the DREAM
workspace. It wraps a fresh `Vm`, loads committed `.beam` fixtures, offers
small call assertions, and parses the term notation used by differential
oracle files.

This is a test-only crate. Production crates do not use it to start or operate
an embedded VM.

## Feature selection

The default features select `runtime` and the C1 term-heap kernel. `runtime`
provides the VM-driving harness, fixture loader, call assertions, and tracing
support. The underlying `dreamvm` dependency has implicit defaults disabled.

Leaf BIF crates whose direct tests need only oracle decoding and term notation
depend on the harness with `default-features = false`. That graph retains the
schema, parser, and canonical `Term` identity but does not pull `dreamvm`, the
interpreter, or fixtures back into a selected term-kernel test. A consumer that
needs `Harness` without the arena enables `features = ["runtime"]` explicitly.
This is test composition only; the harness does not select a collector at
runtime.

The `term-heap-kernel-migration` feature is the selected runtime composition.
It enables `runtime` and forwards the same selection
through `dreamvm`, `dreamvm-error`, `dreamvm-etf`, `dreamvm-interp`, and
`dreamvm-term`. The direct `dreamvm-etf` dependency projects selected result
and exception owners for semantic assertions. A scheduler selected test
therefore cannot pull the default facade or callback ABI back through this dev
dependency.

## VM harness

`Harness::new` creates a fresh VM and preloads the embedded `otp/lists` and
`otp/maps` fixtures. Tests load any other fixture explicitly with
`Harness::load_fixture`.

There are two call paths:

- `Harness::call` accepts the test notation `Term` values. In the selected
  build it projects them to portable ETF before entering the scheduler.
- `Harness::run_scheduled` uses the scheduler for code that needs processes,
  mailboxes, or receive. The selected build accepts exact `OwnedTerm`
  arguments; `Harness::run_scheduled_etf` accepts portable ETF trees.

Both return `CallResult`. Tests can extract a value with `expect_ok`, inspect
an exception with `expect_exception`, or compare a value with `expect_value`.
The `given_module` / `when_called` / `then_returns` helpers provide the same
behavior in a fluent form when that reads more clearly in a test.

In the selected term-kernel composition, `CallResult` retains the facade's
heap-independent `VmRunValue` owner. `expect_ok` returns that owner, while
`expect_exception` returns the selected `OwnedUncaughtException` terminal.
Value and oracle assertions project those owners directly to ETF for semantic
comparison and never reconstruct a legacy owning `Term`. The selected
`assert_matches_oracle` consumes its `CallResult` and consumes an exception
terminal into its semantic parts, so neither result nor reason is cloned for
projection. The default composition keeps the existing borrowed assertion
API.

```rust
use dreamvm::Term;
use dreamvm_test_harness::Harness;

let mut harness = Harness::new();
harness.load_fixture("factorial")?;

harness
    .given_module("factorial")
    .when_called("fact", &[Term::from(10_i64)])
    .then_returns(Term::from(3_628_800_i64));
# Ok::<(), dreamvm_test_harness::HarnessError>(())
```

`init_tracing` installs a test-friendly subscriber when `DREAM_LOG` is set.
`Harness::new` calls it automatically. Installation is idempotent, so tests
may also call it before constructing a harness.

## Differential oracles

`load_oracle` reads the common TOML schema:

- `OracleProvenance` records the pinned OTP version and generator command.
- `OracleEntry` contains term-notation arguments and either an expected value
  or an expected exception class and reason.
- `assert_matches_oracle` compares a `CallResult` with one entry.

Individual crates own their oracle files and any extended entry fields they
need. Generator commands live in `xtask`; the harness does not invoke OTP or
write fixtures.

`gen_oracle_input` contains small shared input sets and cross-side fixture-load
predicates used by generators and consumers. Keep behavior-specific input
selection with the crate whose oracle uses it.

## Term notation

`parse_term_notation` converts the stable, human-readable notation stored in
oracle files into `Term` values. Selected consumers can use
`parse_etf_term_notation` to obtain a portable `erly_etf::Term` directly for
`Vm::run_scheduled_etf`, without constructing a legacy owning term. Both
entry points share one grammar and error positions. They support:

- decimal integers and bignums;
- floats with a fractional part and optional exponent;
- bare and single-quoted atoms;
- proper and improper lists, including `[head | tail]`;
- tuples;
- maps such as `#{}` and `#{a => 1}`, whose keys are sorted into BEAM term
  order with a later duplicate key winning, matching `maps:from_list/1`;
- byte-oriented binaries such as `<<1, 2, 255>>` and `<<"GET">>`;
- canonical partial-bit binaries such as `<<255, 5:3>>`, with a final
  `Value:Bits` segment whose width is `1..=7`.

Quoted atoms and the string segments of a binary accept the escape grammar
`erl_scan` defines, which is the grammar OTP's `~p` emits: the named escapes
`\n`, `\r`, `\t`, `\v`, `\b`, `\f`, `\e`, `\s` and `\d`, one to three octal
digits, `\xHH`, `\x{H...}`, `\^X`, and a backslash before any other character
yielding that character. Each character of a string segment contributes one
byte, as it does in Erlang, so `<<"é">>` is `<<233>>`. A character above U+00FF
returns a `ParseError` rather than truncating to its low byte the way OTP does;
binaries that are not printable ASCII are written in the numeric form the oracle
generators author.

`parse_term_with_bindings` adds `Pid(N)` and `Ref(N)` placeholders. The caller
supplies their concrete values through `TermBindings`. Plain
`parse_term_notation` rejects placeholders so a missing binding cannot pass
silently.

The notation intentionally covers oracle needs rather than all Erlang syntax.
It does not parse general bit-syntax specifications, strings as charlists, or
general Erlang expressions. Partial-bit syntax is restricted to the final
numeric segment emitted by the canonical oracle formatter. Add a form when an
executable oracle needs it and pin both successful and malformed inputs in
parser tests.

Parsing failures return `ParseError`; malformed oracle text must not panic the
test process before the caller can report which entry failed.

## Boundaries

The harness owns reusable test mechanics. It does not own:

- fixture compilation or regeneration;
- OTP subprocess orchestration;
- crate-specific oracle schemas and committed captures;
- CI scheduling;
- production embedding APIs.

Process, cluster, trace, or reduction-count helpers belong here only when they
are reusable across several test suites. A single suite should keep its local
setup until a common shape is demonstrated.

Higher-order BIF oracle drivers may require the interpreter and a real loaded
closure. Put those executable differentials at a workspace layer that can
depend on the interpreter instead of creating a dependency cycle from a BIF
crate back to its consumer.

## Verification

The crate's unit tests cover:

- fixture loading and direct/scheduled VM calls;
- value and exception assertions;
- oracle TOML decoding;
- every supported term-notation form and its malformed boundaries;
- placeholder binding and range errors.

The `lists_ho_oracle` integration test is the workspace-level consumer for
`dreamvm-bif-lists` entries that require a real closure. It discovers every
`ho_only` row in the committed lists oracle, loads the matching pinned-OTP
fixture, runs it through the scheduler, and uses `assert_matches_oracle` for an
exact return or exception comparison.

Consuming crates provide the end-to-end proof that their committed oracle
files decode and match DREAM execution. Run:

```bash
cargo nextest run -p dreamvm-test-harness
cargo test -p dreamvm-test-harness --doc
```

The parser-only graph is checked separately:

```bash
cargo check -p dreamvm-test-harness --no-default-features --lib
```

Follow the [working loop](../process/loop.md) for branch-checkpoint,
integrated-candidate, and final-acceptance validation.

## Runtime and dependencies

The public harness API is synchronous. Direct calls and scheduled calls block
until the VM returns a result. The crate does not create a Tokio or async-std
runtime.

The important workspace dependencies are:

- `dreamvm` for `Vm`, `VmError`, and the public `Term` facade;
- `dreamvm-etf` for selected owned-result and exception projection;
- `dreamvm-error` and `dreamvm-interp` for exception inspection;
- `dreamvm-test-fixtures` for committed fixture bytes;
- `dreamvm-term`, `erly-etf`, `erly-symbols`, and `num-bigint` for notation parsing;
- `serde` and `toml` for oracle files;
- `tracing` and `tracing-subscriber` for opt-in test diagnostics.

Keep this crate focused on test ergonomics. New production behavior belongs in
the runtime crate that owns it and should be exercised here only through its
public surface.
