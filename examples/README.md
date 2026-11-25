# Examples

Each directory under `examples/` is a standalone, buildable project with an
automated test for the behavior it teaches. Work through the tracks in order, or
jump directly to the scenario that matches your application.

> **Coming from Elixir, Erlang, or Gleam?** Start with
> [ported-nif](ported-nif/) (a Mix project) or
> [embedded-elixir](embedded-elixir/), then [gleam-service](gleam-service/).

## Reading Tip

Every example README begins with a plain-English **Why this matters** summary
and a **`## File Map`** table showing which files hold **DREAM / domain code**
versus **host, build, or test scaffolding**. Check the File Map first to see
which files you would write yourself.

Commands below assume the toolchains from `mise install` are active in your
shell; if you do not activate `mise` globally, prefix any command with
`mise exec --`.

## Track 1: Pure-Rust Actors, Supervision, and Durable Grains

Start here if you want BEAM's process model, supervision trees, or virtual
actors in Rust without linking the BEAM bytecode engine or installing Erlang.

| Example | Profile / Stack | What You Will See | Run / Test |
| --- | --- | --- | --- |
| [native-counter](native-counter/) | `actors` (Rust) | A typed `TypedGenServer` service with request/reply calls, casts, and clean VM drain | `cargo run --manifest-path examples/native-counter/Cargo.toml` |
| [native-supervision](native-supervision/) | `actors` (Rust) | Automatic worker restart behind a stable registered name when a child crashes | `cargo run --manifest-path examples/native-supervision/Cargo.toml` |
| [tokio-host](tokio-host/) | `actors` + Tokio (Rust) | Lending an existing application Tokio runtime to DREAM with async startup and drain | `cargo run --manifest-path examples/tokio-host/Cargo.toml` |
| [process-homes](process-homes/) | `actors, fiber` (Rust) | One typed protocol across Async, Thread (with admission ceiling), and Fiber homes | `cargo run --manifest-path examples/process-homes/Cargo.toml` |
| [durable-grains](durable-grains/) | `actors, grains` (Rust) | Keyed virtual actors with lazy wake, cycle-safe sagas, WAL crash replay, reminders, and schema upcasting | `cargo run --manifest-path examples/durable-grains/Cargo.toml` |

## Track 2: Embedding and Sandboxing BEAM

Embed Erlang or Elixir inside a Rust host, from synchronous, Tokio-free rule
evaluation to live-reloaded Elixir modules.

| Example | Profile / Stack | What You Will See | Run / Test |
| --- | --- | --- | --- |
| [script-sandbox](script-sandbox/) | `beam-core` (Rust + Erlang) | In-process BEAM rule evaluation with call restrictions, a reduction budget, and a binary quota | `cargo run --locked --manifest-path examples/script-sandbox/Cargo.toml` |
| [calling-beam](calling-beam/) | `full` (Rust + Erlang + Elixir) | Calling stdlib and compiled Elixir modules via typed imports, eval, deferred replies, and typed failures | `cargo test --manifest-path examples/calling-beam/Cargo.toml` |
| [embedded-rules](embedded-rules/) | `full` + `dreamvm-build` (Rust + Erlang) | Cargo compiling and bundling an Erlang app into a standalone Rust binary with two-way calls | `cargo run --manifest-path examples/embedded-rules/Cargo.toml` |
| [embedded-elixir](embedded-elixir/) | `full` + Tokio (Rust + Elixir) | Filesystem-backed Elixir calling a typed Rust service with live reload and OTP `:sys` inspection | `cargo test --frozen --manifest-path examples/embedded-elixir/Cargo.toml` |

## Track 3: Polyglot Erlang, Elixir, and Gleam

Attach Rust handlers and supervised services directly to OTP behaviors, Gleam
applications, and cross-language test suites.

| Example | Profile / Stack | What You Will See | Run / Test |
| --- | --- | --- | --- |
| [native-event-handler](native-event-handler/) | `full` (Rust + OTP `gen_event`) | Linked Rust `#[bif]` callbacks implementing an OTP `gen_event` handler inside the real event manager | `cargo test --manifest-path examples/native-event-handler/Cargo.toml` |
| [gleam-service](gleam-service/) | `full` + `dreamvm-build` (Gleam + OTP + Rust) | A Gleam OTP application starting, calling, and cleanly stopping a supervised Rust service | `cargo test --manifest-path examples/gleam-service/Cargo.toml` |
| [interop-testing](interop-testing/) | `full` + `dreamvm-test` (Rust + Erlang) | Inline Erlang compilation for fast tests alongside committed `.beam` fixtures verified against OTP | `cargo test --manifest-path examples/interop-testing/Cargo.toml` |

## Track 4: LiveView and NIF Migration

Full-framework Phoenix LiveView integration and migrating existing Rustler NIF
projects onto DREAM.

| Example | Profile / Stack | What You Will See | Run / Test |
| --- | --- | --- | --- |
| [tokenboard](tokenboard/) | `full` + `dreamvm-liveview` (Rust + Phoenix) | Typed Rust LiveView assigns, events, components, and escaped templates served over real Phoenix | See [tokenboard/README.md](tokenboard/README.md) |
| [ported-nif](ported-nif/) | `full` + Mix + Rustler shim (Elixir + Rust) | One unchanged Elixir wrapper and Rustler source running on both stock OTP and DREAM | See [ported-nif/README.md](ported-nif/README.md) |

## Additional references

- The independent [Phoenix acceptance application](../acceptance/phoenix_app/)
  exercises BEAM-only Phoenix LiveView, Channels, PubSub, Presence, TLS, and
  LiveDashboard.
- The [Rust process cookbook](../docs/guides/cookbook.md) and the
  [assembly guide](../docs/reference/rust-sdk/assembly.md) cover additional
  patterns and packaging workflows.
