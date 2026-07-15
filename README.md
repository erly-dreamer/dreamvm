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
let dream = Dream::start_blocking(DreamConfig::new())?;
let node = dream.node();

let counter = node.spawn_typed_gen_server_blocking(name, Counter { value: 0 })?;
let count: Count = counter.call_blocking(
    Increment { by: 42 },
    std::time::Duration::from_secs(2),
)?;

assert_eq!(dream.stop_blocking(), ShutdownOutcome::Drained);
```

It prints:

```text
count: 42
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

The [native supervision example](examples/native-supervision/) is the next
Rust-only step. It restarts a failed async worker behind one registered name
without loading an OTP runtime payload.

Applications that only need DREAM's Rust process model leave the BEAM engine
out of the executable with the same dependency declaration:

```toml
[dependencies]
dreamvm-native = { path = "../dreamvm/crates/dreamvm-native", default-features = false, features = ["native-processes"] }
```

This keeps pids, mailboxes, links, monitors, supervision, and the async,
thread, and fiber process homes. It leaves out bytecode execution, BIFs, ETS,
ports, distribution, code loading, and runtime bundles. The ordinary
`dreamvm-native = "..."` declaration still enables the complete BEAM-capable
runtime. DREAM's crates are currently source-only, so the path points into a
checkout. See the [process homes example](examples/process-homes/) for the
async, thread, and fiber homes in a checked native-only application.

The [embedded rules example](examples/embedded-rules/) compiles and embeds a
small Erlang application in a Rust-owned binary, then demonstrates typed calls
in both directions between Rust and Erlang. Its clean-copy test runs without
loose application files or Erlang installed at runtime.

The [embedded Elixir example](examples/embedded-elixir/) covers the live
development path: a Rust application boots Elixir, defines and reloads a
module, and lets that module call a typed Rust service. Its test runs with both
a DREAM-owned Tokio runtime and a runtime lent by the host.

The [native extension example](examples/native-extension/) shows the other
BEAM-facing Rust shape: short `#[bif]` functions share state through an opaque
`#[resource]` handle and read live OTP application configuration.

Rust services can also be linked into a DREAM command-line binary and started
from an Erlang or Elixir supervision tree. BEAM callers use ordinary
`gen_server:call` messages; there is no second bridge protocol.

The [interop testing example](examples/interop-testing/) is the shortest
Erlang-side development loop. It compiles a small Erlang client inside a live
DREAM test, calls the real typed Rust service, and also demonstrates committed
`.beam` fixtures and oracle replay.

The [Erlang interop example](examples/erlang-interop/) is a normal rebar3
application that calls a typed Rust counter through `gen_server:call/2`. The
application, Rust service, and OTP runtime ship together in one executable.

The [supervised counter example](examples/supervised-counter/) is a normal Mix
application that starts a typed Rust service as an OTP child. Its ExUnit test
crashes that service, observes the supervisor replace it with a new pid and
fresh state, then calls it again.

The [Gleam interop example](examples/gleam-interop/) keeps the same boundary
smaller: a Gleam module and a typed Rust counter exchange ordinary tagged
tuples through `gen_server:call/2`, then ship together in one executable.

`dreamvm build` can assemble these applications into standalone executables.
The generated Cargo project includes DREAM's currently unpublished sources, so
it can be copied away from the original checkout and built there. See the
[assembly guide](docs/rust-interop/07-assembly.md) and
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
[generated surface inventory](docs/rust-interop/16-surface-inventory.md) lists
the current SDK exports, and the [acceptance guide](docs/rust-interop/09-acceptance.md)
maps the hybrid Tokenboard application to executable tests.

## Current status

DREAM can boot OTP and Elixir applications, run Phoenix LiveView, participate
in distributed clusters, and execute mixed Rust/BEAM acceptance scenarios. It
also has unresolved compatibility, packaging, performance, and Rust interop
work. Treat it as a project to evaluate and pilot, not a drop-in production
default.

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
