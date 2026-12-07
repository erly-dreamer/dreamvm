# Test from Erlang, Elixir, or Gleam

Run ExUnit, EUnit, Common Test, and Gleam test suites directly on DREAM with
`dreamvm test`, DREAM's drop-in BEAM commands (`dreamvm mix`, `dreamvm erl`,
`dreamvm ct_run`), or an assembled application binary. Use the OTP release
pinned in `mise.toml` as the behavioral oracle whenever a test checks BEAM or
OTP compatibility.

## Run tests in a `dreamvm.toml` project

From any directory containing `dreamvm.toml`, run:

```console
dreamvm test
```

`dreamvm test` incrementally builds and preloads any linked `[rust]` leaf
crates (including `companion_modules` stubs and
`Elixir.DreamVM.LiveView.Adapter.beam` when present), runs the configured BEAM
test suite (`mix test`, `rebar3 eunit`, or `gleam test`), and runs `cargo test`
for linked Rust crates.

### Elixir (Mix / ExUnit)

Run your Mix test suite directly under DREAM, with or without a
`dreamvm.toml`:

```console
dreamvm mix test
dreamvm mix test test/my_app/pricing_test.exs --seed 0
```

`dreamvm mix` first builds and loads the Rust crates in your project and in the
Mix dependencies active for that environment, so tests call `#[bif]` functions
directly. A test that runs `mix` in the same project and environment reuses
them while the dependencies and `dreamvm.toml` stay the same; one that runs
`mix` in another project gets that project's crates instead. See the
[first Rust function walkthrough](elixir-with-rust.md#call-your-first-rust-function-from-a-mix-project).

To run your Mix test suite on the assembled DREAM runtime with statically
linked native Rust crates (while Mix compiles and loads BEAM test artifacts in
`MIX_ENV=test`), build the binary first and invoke `mix test` through it:

```console
dreamvm build --locked
./build/my_app mix test
```

To verify the frozen production release artifact itself (bundled BEAM modules,
startup sequence, and public protocols), launch `./build/my_app daemon` or
`./build/my_app run` in an external acceptance check as described in
[Full-stack acceptance testing](#full-stack-acceptance-testing).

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

With `beam = { kind = "gleam" }` in `dreamvm.toml`, `dreamvm test` runs
`gleam test` with linked Rust crates preloaded. You can also invoke compiled
Gleam test modules directly:

```console
gleam test --target erlang
dreamvm erl -noshell -pa build/dev/erlang/*/ebin \
  -eval 'my_app_test:main(), init:stop(0).'
```

## Compare behavior against pinned OTP

To verify BEAM compatibility, run the same compiled `.beam` files and inputs on
both DREAM and the `mise.toml`-pinned C BEAM:

```console
# Run the same compiled module on stock OTP and DREAM
mise exec erlang@29.1.2 -- erl -noshell -pa _build/test/lib/my_app/ebin \
  -eval 'io:format("~p~n", [my_app:compute(42)]), init:stop(0).'
dreamvm erl -noshell -pa _build/test/lib/my_app/ebin \
  -eval 'io:format("~p~n", [my_app:compute(42)]), init:stop(0).'
```

Compare complete observable behavior: return terms, exception classes and
reasons, mailbox ordering, and external side effects. Normalize quantities that
OTP leaves unspecified (map iteration order, exact reduction counts, GC
cadence, and heap sizes); see
[OTP implementation differences](../reference/otp-implementation-differences.md).

## Test linked Rustler NIFs against stock OTP

See the [Rust BIFs and Rustler NIFs example](../../examples/07-rust-bifs-and-rustler-nifs/README.md)
for a concise runnable project comparing `#[bif(typed)]` and `#[rustler::nif]`.
To run the full shared-source Rustler compatibility oracle comparing stock OTP
against an assembled DREAM binary:

```console
dreamvm build --manifest acceptance/rustler_oracle/dreamvm.toml --output build/rustler_oracle
cargo xtask check-rustler-oracle --dream-executable ./build/rustler_oracle
```

In the DREAM workspace, `just rustler-oracle` runs the stock OTP oracle check
on its own; pass `--dream-executable ./build/rustler_oracle` to
`cargo xtask check-rustler-oracle` (as shown above) for the full differential
comparison against DREAM.

## Full-stack acceptance testing

Acceptance tests verify an assembled DREAM executable as one or more real OS
processes by driving its public HTTP, WebSocket, CLI, and Erlang distribution
interfaces from outside the VM.

### Verify your own application

1. **Assemble a locked executable.** Build from `dreamvm.toml` with
   `dreamvm build --locked` (producing `build/<project.name>`) so CI tests the
   exact artifact you plan to deploy. See [Application assembly](assembly.md).
2. **Launch real node processes.** Start one or more `./build/<project.name> daemon`
   processes with isolated node names, ports, cookies, and temporary data
   directories. Give each node its own probe port with
   `--healthz-addr 127.0.0.1:<port>` and wait for `GET /readyz` (`200 OK`)
   before sending traffic; the daemon starts a probe listener only when a bind
   address is configured (`--healthz-addr` or `[observability] health_bind`).
3. **Exercise public protocols end to end.** Drive HTTP endpoints, WebSockets,
   distributed Erlang RPC, rolling code reloads, and peer crashes (including
   `SIGKILL`) from an external client.
4. **Compare against pinned OTP.** For pure-BEAM workflows and shared-source
   Rustler NIFs, run the exact same `.beam` modules and requests against the
   pinned OTP release and compare responses, exceptions, and side effects.

### Run DREAM's Phoenix acceptance suite

DREAM ships runnable end-to-end acceptance harnesses (HTTP/2, TLS, LiveView
WebSockets, Channels, PubSub, Presence, and multi-node clusters) under
[`acceptance/`](../../acceptance/README.md):

```console
just acceptance-fixtures
just acceptance-test phoenix_features
just acceptance
```

`just acceptance` treats a missing prerequisite or reported skip as a failure.

## Related reading

- [Test from Rust](testing-from-rust.md) for Rust `#[test]` suites with `Vm`,
  `LiveVm`, `SimVm`, `SimCluster`, `OtpOracle`, and `TestCluster`.
- [Deterministic simulation](deterministic-simulation.md) for single-thread
  multi-node chaos and virtual-time testing (`dreamvm test --sim`).
- [Use Erlang and Rust](erlang-with-rust.md),
  [Use Elixir and Rust](elixir-with-rust.md), and
  [Use Gleam and Rust](gleam-with-rust.md) for language-specific setup.
