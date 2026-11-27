# Test from Erlang, Elixir, or Gleam

ExUnit, EUnit, and Common Test run directly on DREAM through `dreamvm`'s
drop-in BEAM tool commands (`dreamvm mix`, `dreamvm erl`, `dreamvm ct_run`) or
through an assembled application executable. Use the OTP release pinned in
`mise.toml` as the behavioral oracle whenever a test checks BEAM or OTP
compatibility.

## Run ExUnit, EUnit, and Common Test on DREAM

### Elixir (Mix / ExUnit)

Run your existing Mix test suite directly under DREAM:

```console
dreamvm mix test
dreamvm mix test test/my_app/pricing_test.exs --seed 0
```

When your project links native Rust crates or uses `dream.toml` assembly, build
the executable first and invoke `mix test` through it so native `#[bif]`
modules, Rustler crates, and registered services are linked in:

```console
dreamvm build --locked --output dist/my_app
./dist/my_app mix test
```

### Erlang (EUnit and Common Test)

Run EUnit modules through `dreamvm erl` or an assembled binary:

```console
dreamvm erl -noshell -pa _build/test/lib/my_app/ebin \
  -eval 'ok = eunit:test(my_app_tests, [verbose]), init:stop(0).'
```

Run Common Test suites with `dreamvm ct_run` (or `ct_run` after `dreamvm link`):

```console
dreamvm ct_run -pa _build/test/lib/my_app/ebin -dir test -logdir _build/ct_logs
```

### Gleam

Compile Gleam's Erlang target with `gleam build` (or package it via `dream.toml`
with `beam = { kind = "gleam" }`), then run your Gleam test entry point on
DREAM:

```console
gleam test --target erlang
dreamvm erl -noshell -pa build/dev/erlang/*/ebin \
  -eval 'my_app_test:main(), init:stop(0).'
```

## Compare behavior against pinned OTP

A test that only passes on DREAM proves a local invariant; to verify BEAM
compatibility, run the exact same compiled `.beam` files and inputs on both
DREAM and the `mise.toml`-pinned C BEAM:

```console
# Run the same compiled module on stock OTP and DREAM
erl -noshell -pa _build/test/lib/my_app/ebin \
  -eval 'io:format("~p~n", [my_app:compute(42)]), init:stop(0).'
dreamvm erl -noshell -pa _build/test/lib/my_app/ebin \
  -eval 'io:format("~p~n", [my_app:compute(42)]), init:stop(0).'
```

Compare complete observable behavior: return terms, exception classes and
reasons, mailbox ordering, and external side effects. Normalize quantities that
OTP explicitly leaves unspecified (map iteration order, exact reduction counts,
GC cadence, and heap sizes); see
[OTP implementation differences](../reference/otp-implementation-differences.md).

## Test linked Rustler NIFs against stock OTP

The [Rustler NIF oracle](../../acceptance/rustler_oracle/) builds the same Rustler
0.37.4 source for both stock OTP and an assembled DREAM executable. After
building the DREAM binary, compare all value, resource-lifecycle, and
custom-tracer probes against pinned OTP:

```console
cargo run -p dreamvm-cli -- build --manifest acceptance/rustler_oracle/dream.toml
cargo xtask check-rustler-oracle --dream-executable acceptance/rustler_oracle/dreamvm
```

## Related reading

- [Test from Rust](testing-from-rust.md) for writing Rust `#[test]` suites with
  `Vm`, `LiveVm`, `OtpOracle`, and `TestCluster`.
- [Deterministic simulation](deterministic-simulation.md) for single-thread
  multi-node chaos and virtual-time testing (`dreamvm test --sim`).
- [Acceptance testing](acceptance-testing.md) for full-stack OS-process
  verification.
- [Use Erlang and Rust](erlang-with-rust.md),
  [Use Elixir and Rust](elixir-with-rust.md), and
  [Use Gleam and Rust](gleam-with-rust.md) for language-specific setup.
