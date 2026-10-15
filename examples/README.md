# Examples

Each directory under `examples/` is a buildable project with an automated test
for the behavior it teaches. They are indexed in the project
[README](../README.md) under "Choose an example".

## Flagship reference: a clustered Phoenix app

The most complete reference spans
[`tokenboard/`](tokenboard/) and the acceptance fixture at
[`acceptance/phoenix_app/`](../acceptance/phoenix_app/): a real
clustered Phoenix 1.7 LiveView application (LiveView, Channels, PubSub,
Presence, JSON endpoints, TLS, LiveDashboard/os_mon) backed by supervised Rust
services, assembled into a dreamvm executable, and differentially verified
against OTP 29.0.1.

The Phoenix source stays under `acceptance/`; the application-specific Rust
components live here as external-style packages.

- [Clustered Phoenix LiveView on DREAM (reference example)](../acceptance/phoenix_app/)
- [Tokenboard Rust application components](tokenboard/)

## In-tree examples

| Directory | What it shows |
| --- | --- |
| [tokenboard](tokenboard/) | Public-SDK Rust components for the clustered Phoenix reference application. |
| [native-counter](native-counter/) | Start dreamvm inside a Rust app and call a typed gen server over the public SDK. |
| [calling-beam](calling-beam/) | Call Erlang and Elixir functions from Rust: typed imports, dynamic eval, every process home, and the failure contract. |
| [native-supervision](native-supervision/) | Restart policy for a failed async worker behind the same registered name. |
| [process-homes](process-homes/) | One typed protocol across the async, thread, and fiber process styles. |
| [tokio-host](tokio-host/) | Async startup, calls, and shutdown while dreamvm borrows the host runtime. |
| [native-event-handler](native-event-handler/) | Rust callback functions implementing an OTP gen_event handler in the original BEAM event manager. |
| [embedded-rules](embedded-rules/) | A Cargo-embedded Erlang application with linked Rust functions and Async/Thread calls sharing pid, mailbox and dictionary. |
| [embedded-elixir](embedded-elixir/) | Filesystem-backed Elixir calling a typed Rust service. |
| [ported-nif](ported-nif/) | One unchanged Elixir wrapper on stock BEAM/Rustler and on dreamvm. |
| [erlang-interop](erlang-interop/) | Erlang and a typed Rust service assembled with rebar3. |
| [supervised-counter](supervised-counter/) | An Elixir supervisor restarts a Rust service called with `GenServer.call/2`. |
| [gleam-interop](gleam-interop/) | Gleam and Rust exchanging tagged BEAM messages in one executable. |
| [interop-testing](interop-testing/) | Live source compilation plus committed `.beam` fixtures with OTP oracle results. |

The Rust process cookbook ([`../docs/guides/cookbook.md`](../docs/guides/cookbook.md))
and the assembly guide ([`../docs/reference/rust-sdk/assembly.md`](../docs/reference/rust-sdk/assembly.md))
cover how these are built and checked.
