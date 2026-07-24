# DREAM

DREAM is a Rust implementation of a BEAM-compatible virtual machine. It loads
`.beam` files, speaks Erlang distribution, and runs Rust services as ordinary
BEAM processes with pids, mailboxes, links, monitors, and supervision.

DREAM is not a new language and it is not a port of the C BEAM. Existing Erlang
and Elixir code continues to use BEAM protocols. Rust code joins the same
process model through the `dreamvm-native` SDK.

The project is pre-1.0 and currently built from source. The supported reference
toolchain is pinned in `mise.toml`; BEAM-compatible behavior is tested against
OTP 29.0.1.

## Run a typed Rust service

From a source checkout, run the native counter example:

```console
cargo run --manifest-path examples/native-counter/Cargo.toml
```

The [complete program](examples/native-counter/) starts DREAM inside a Rust
application, spawns a typed Rust gen server, and calls it through the public
SDK:

```rust
let vm = Vm::start_blocking(VmConfig::new())?;
let node = vm.node();

let counter = node.spawn_service_blocking(
    ServiceSpec::typed(|| Counter { value: 0 }),
)?;
let count: Count = counter.call_blocking(
    Increment { by: 42 },
    std::time::Duration::from_secs(2),
)?;

assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
```

The complete example also sends a typed cast before it prints:

```text
count: 50
shutdown: Drained
```

The example has one production dependency, `dreamvm-native`, with only the
`native-processes` feature enabled. It leaves out the BEAM bytecode engine and
does not require Erlang or Elixir at runtime. `just gate` checks both the
program and its dependency graph.

After [building and installing `dreamvm`](docs/install.md), create a new native
project with the same capability:

```console
dreamvm new --native sample-service
cd sample-service
cargo test
```

The generated project carries the exact SDK sources bundled with the `dreamvm`
executable while DREAM's crates remain unpublished.

For a new application that keeps Erlang, Elixir, or Gleam beside its Rust code,
choose that language explicitly:

```console
dreamvm new --erlang my-erlang-app
dreamvm new --elixir my-elixir-app
dreamvm new --gleam my-gleam-app
```

These starters include the language project, a typed Rust service, and the
`dream.build.toml` used to assemble them into one executable.

Applications that only need DREAM's Rust process model can leave the BEAM
engine out of the executable:

```toml
[dependencies]
dreamvm-native = { path = "../dreamvm/crates/dreamvm-native", default-features = false, features = ["native-processes"] }
```

This keeps pids, mailboxes, links, monitors, supervision, and the async,
thread, and fiber process homes. It leaves out bytecode execution, BIFs, ETS,
ports, distribution, code loading, and runtime bundles. The ordinary
`dreamvm-native = "..."` declaration enables the complete BEAM-capable runtime.
DREAM's crates are currently source-only, so the path points into a checkout.

## Choose an example

Each example is a buildable project with an automated test for the behavior it
teaches.

| If you want to... | Start with | What it shows |
| --- | --- | --- |
| Add restart policy to a Rust service | [Native supervision](examples/native-supervision/) | A failed async worker is replaced behind the same registered name, with no BEAM runtime payload. |
| Use an existing Tokio runtime | [Tokio host](examples/tokio-host/) | Async startup, calls, and shutdown while DREAM borrows the host runtime. |
| Choose between async, thread, and fiber processes | [Process homes](examples/process-homes/) | One typed protocol across the three native process styles. |
| Call Erlang or Elixir functions from Rust | [Calling BEAM](examples/calling-beam/) | Typed imports and dynamic eval, the same call from three process homes, and what each failure looks like in Rust. |
| Call Erlang from Rust and Rust from Erlang | [Embedded rules](examples/embedded-rules/) | A small Erlang application compiled and embedded by Cargo with DREAM's minimal runtime. |
| Develop and reload Elixir from a Rust host | [Embedded Elixir](examples/embedded-elixir/) | Filesystem-backed Elixir code calling a typed Rust service on owned and borrowed Tokio runtimes. |
| Write short BEAM-callable Rust functions | [Native extension](examples/native-extension/) | `#[bif]`, opaque resources, and live OTP application configuration. |
| Port a Rustler NIF | [Ported NIF](examples/ported-nif/) | One unchanged Elixir wrapper and a shared corpus on stock BEAM/Rustler and DREAM. |
| Add Rust to a rebar3 application | [Erlang interop](examples/erlang-interop/) | Erlang and a typed Rust service assembled with OTP into one executable. |
| Supervise Rust from a Mix application | [Supervised counter](examples/supervised-counter/) | An Elixir supervisor restarts a Rust service and calls it with `GenServer.call/2`. |
| Add Rust to a Gleam application | [Gleam interop](examples/gleam-interop/) | Gleam and Rust sharing ordinary tagged BEAM messages in one executable. |
| Test a mixed Rust and Erlang component | [Interop testing](examples/interop-testing/) | Live source compilation for small tests and committed `.beam` fixtures with OTP oracle results. |

Rust services linked into a DREAM executable can be started from ordinary
Erlang, Elixir, or Gleam supervision trees. BEAM callers use the normal
`gen_server` protocol; DREAM does not add a separate bridge protocol.

`dreamvm build` assembles mixed-language applications into standalone
executables. The generated Cargo project includes DREAM's currently
unpublished sources, so it can be copied away from the original checkout and
built there. See the [assembly guide](docs/rust-interop/07-assembly.md) and
[installation requirements](docs/install.md).

## Run BEAM code

A default source build embeds the pinned OTP and Elixir module trees. Build it
and run the committed factorial fixture:

```console
mise install
cargo build --release -p dreamvm-cli
./target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/factorial.beam \
  factorial:fact/1 20
```

Expected output:

```text
2432902008176640000
```

The build currently expects the erly repository at `../erly/`. `mise install`
provides the toolchains needed to build the embedded OTP and Elixir archives.
The resulting default binary carries those archives and does not need a system
OTP installation to run them.

The CLI also provides `erl`, `erlc`, `escript`, `ct_run`, `dialyzer`, `typer`,
`elixir`, `elixirc`, `iex`, and `mix` compatibility entry points. See the
[installation guide](docs/install.md) before placing them on `PATH`; DREAM does
not currently publish crates or prebuilt release archives.

## Rust and BEAM together

The Rust SDK is designed around a few rules:

- Rust and BEAM code exchange ordinary BEAM terms and process messages.
- Values such as pids and references compose across spawning, receiving, and
  sending without implementation-specific wrappers.
- Runtime capabilities are explicit through `Node`, `Fiber`, and native call
  contexts.
- Blocking, suspension, cancellation, and shutdown behavior should be visible
  in the API contract.
- External projects depend on the `dreamvm-native` facade rather than DREAM's
  internal crates.

Start with the [Rust interop guide](docs/rust-interop/README.md). The
[guides index](docs/guides/README.md) routes Rust-first and BEAM-first
workflows, including checked examples for native services, embedding, and
mixed-language applications.

## Current status

DREAM can boot OTP and Elixir applications, run Phoenix LiveView, participate
in distributed clusters, and execute mixed Rust/BEAM acceptance scenarios. It
also has unresolved compatibility, packaging, performance, and Rust interop
work. Treat it as a project to evaluate and pilot, not a drop-in production
default.

For the verified end-to-end scenarios and the test or example that proves each,
see [What works end-to-end today](docs/what-works.md).

Read [known limitations](docs/known-limitations.md) before evaluating DREAM for
a real deployment. Compatibility claims should be backed by a differential or
acceptance test; differences from the pinned OTP behavior are bugs unless they
are documented additive extensions.

## Documentation

- [Documentation index](docs/README.md)
- [Why DREAM](docs/why-dream.md)
- [Installation](docs/install.md)
- [Known limitations](docs/known-limitations.md)
- [BEAM compatibility](docs/beam-compat-matrix.md)
- [Rust interop](docs/rust-interop/README.md)
- [Architecture](docs/design/01-architecture.md)

## Contributing

Read [AGENTS.md](AGENTS.md) and the
[repository orientation](docs/process/bootstrap.md) before changing the VM.
The canonical checks are:

```console
just gate
just preflight
```

`just gate` is required before each commit. `just preflight` first verifies its
release prerequisites, then runs the full workspace build, nextest suite,
doctests, Rust SDK consumer modes, launcher differential, and integrity checks.
Run `mise install`, install `cargo-nextest`, and seed the offline Mix fixture
cache once before the first preflight:

```console
mise exec -- bash scripts/seed-hex-fixtures.sh
```

## License

Apache-2.0.
