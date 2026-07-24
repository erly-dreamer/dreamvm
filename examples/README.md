# Examples

Each directory under `examples/` is a buildable project with an automated test
for the behavior it teaches. They are indexed in the project
[README](../README.md) under "Choose an example".

## Flagship reference: a clustered Phoenix app

The most complete reference is **not** under `examples/`. It is the acceptance
fixture at [`acceptance/phoenix_app/`](../acceptance/phoenix_app/): a real
clustered Phoenix 1.7 LiveView application (LiveView, Channels, PubSub,
Presence, JSON endpoints, TLS, LiveDashboard/os_mon) backed by supervised Rust
services, assembled into a dreamvm executable, and differentially verified
against OTP 29.0.1.

That application is the reference for running a production-shaped BEAM web app
on dreamvm. It stays in place under `acceptance/` because the acceptance tests
and the `tokenboard*.dream.build.toml` manifests reference its path directly;
read its README there rather than expecting a copy here.

- [Clustered Phoenix LiveView on DREAM (reference example)](../acceptance/phoenix_app/)

## In-tree examples

| Directory | What it shows |
| --- | --- |
| [native-counter](native-counter/) | Start dreamvm inside a Rust app and call a typed gen server over the public SDK. |
| [calling-beam](calling-beam/) | Call Erlang and Elixir functions from Rust: typed imports, dynamic eval, every process home, and the failure contract. |
| [native-supervision](native-supervision/) | Restart policy for a failed async worker behind the same registered name. |
| [process-homes](process-homes/) | One typed protocol across the async, thread, and fiber process styles. |
| [tokio-host](tokio-host/) | Async startup, calls, and shutdown while dreamvm borrows the host runtime. |
| [embedded-rules](embedded-rules/) | A small Erlang application compiled and embedded by Cargo. |
| [embedded-elixir](embedded-elixir/) | Filesystem-backed Elixir calling a typed Rust service. |
| [native-extension](native-extension/) | `#[bif]` functions, opaque resources, and live OTP application config. |
| [ported-nif](ported-nif/) | One unchanged Elixir wrapper on stock BEAM/Rustler and on dreamvm. |
| [erlang-interop](erlang-interop/) | Erlang and a typed Rust service assembled with rebar3. |
| [supervised-counter](supervised-counter/) | An Elixir supervisor restarts a Rust service called with `GenServer.call/2`. |
| [gleam-interop](gleam-interop/) | Gleam and Rust exchanging tagged BEAM messages in one executable. |
| [interop-testing](interop-testing/) | Live source compilation plus committed `.beam` fixtures with OTP oracle results. |

The rust-interop cookbook ([`../docs/rust-interop/cookbook.md`](../docs/rust-interop/cookbook.md))
and the assembly guide ([`../docs/rust-interop/07-assembly.md`](../docs/rust-interop/07-assembly.md))
cover how these are built and checked.
