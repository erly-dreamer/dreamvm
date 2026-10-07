# dreamvm-test-harness

Layer: exempt (test infrastructure, see ADR 0001)

## Purpose

`dreamvm-test-harness` loads committed `.beam` fixtures, drives a fresh VM,
and checks differential oracle results. It also parses the stable term notation
in oracle files into portable ETF values. Production crates do not use it to
start an embedded VM.

## Feature selection

The default `runtime` feature provides fixture loading, selected VM calls,
assertions, and tracing. The harness enters the selected term-heap runtime
through its `dreamvm` and interpreter dependencies. Runtime consumers request
`runtime` directly; no migration selector changes parser or result authority.

Leaf crates can disable default features to use only the oracle schema and ETF
notation parser. This graph does not pull in the VM, interpreter, or fixtures.
Both compositions parse expected values as `erly_etf::Term`. The deleted
owning `dreamvm_term::Term` has no fixture or parser path here.

## VM harness

`Harness::new` creates a VM and preloads the embedded `otp/erlang`,
`otp/erts_internal`, `otp/lists`, and `otp/maps` fixtures. The preloaded
runtime modules own OTP's numeric and map-comprehension wrappers. Load another committed fixture with
`Harness::load_fixture`.

`Harness::call` and the fluent `given_module` / `when_called` / `then_returns`
path accept portable ETF arguments. `run_scheduled_etf` gives the same
explicitly named entry; `run_scheduled` accepts exact `OwnedTerm` arguments.
The VM result stays an owned `VmRunValue`. `CallResult::expect_value` and
`assert_matches_oracle` project that owner once to ETF for comparison.
Exceptions stay `OwnedUncaughtException` owners until their reason is projected
once. No assertion reconstructs a VM heap term from portable input.

```rust
use dreamvm_test_harness::{Harness, parse_term_notation};

let mut harness = Harness::new();
harness.load_fixture("factorial")?;
harness
    .call("factorial", "fact", &[parse_term_notation("10")?])
    .expect_value(parse_term_notation("3628800")?);
# Ok::<(), Box<dyn std::error::Error>>(())
```

`init_tracing` installs a test subscriber when `DREAM_LOG` is set.
`Harness::new` calls it automatically.

## Differential oracles

`load_oracle` reads the shared TOML schema. `OracleProvenance` records the
pinned OTP version and generator command. `OracleEntry` records notation
arguments and either a value or exception class and reason.
`assert_matches_oracle` consumes a `CallResult`, compares the projected value
or exception against parsed ETF, and reports a VM fault separately from an
oracle schema mismatch. Individual crates own their committed captures and
extended entry fields. The harness does not invoke OTP or generate fixtures.

`gen_oracle_input::interp_fixture_requires_otp_json` is a shared fixture-load
predicate used by the interpreter oracle generator and consumer.

## Term notation

`parse_term_notation` and its explicit alias `parse_etf_term_notation` return
`erly_etf::Term`. The parser accepts integers, bignums, finite floats, atoms,
proper and improper lists, tuples, maps with last duplicate key winning,
byte binaries, and canonical final partial-bit segments. It shares BEAM map
key ordering with the selected ETF comparison. The grammar is limited to
forms emitted by committed oracle generators, not general Erlang expressions.

Quoted atoms and binary string segments use OTP `erl_scan` escape forms. Each
character in a binary string segment contributes one byte. Characters above
U+00FF return `ParseError`; binary oracles use numeric byte segments for
those values. Malformed input returns `ParseError` instead of panicking.

`parse_term_with_bindings` resolves positional `Pid(N)` and `Ref(N)` placeholders
to canonical identities supplied in `TermBindings`. Plain
`parse_term_notation` uses empty bindings, so a missing live identity fails
loudly.

## Boundaries and verification

The harness owns reusable fixture and oracle mechanics, not fixture
compilation, OTP subprocess orchestration, crate-specific captures, or
production embedding APIs. Higher-order BIF differentials that need a real
loaded closure run in this workspace-level harness so lower crates retain
their layering.

Parser tests cover portable values, map duplicate resolution, binary and
partial-bit notation, and malformed inputs. Selected runtime tests exercise a
real factorial fixture and owned exception reason projection. The
`lists_ho_oracle` integration test drives committed real closure bytecode and
compares every higher-order oracle entry against pinned OTP results.

The parser-only graph can be checked with:

```bash
cargo check -p dreamvm-test-harness --no-default-features --lib
```

The default library and integration tests run through the workspace test gate.

Debugger support defaults to disabled, matching OTP without `+D`.
`configure_debugger(true)` explicitly enables it before calls or scheduler
construction, using the built scheduler's canonical VM registry.
