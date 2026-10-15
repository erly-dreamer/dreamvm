# Examples

Each directory under `examples/` is a buildable project with an automated test
for the behavior it teaches. They are indexed in the project
[README](../README.md) under "Choose an example".

## Phoenix and Rust

[Tokenboard](tokenboard/) is a small Rust LiveView counter with typed assigns,
enum events, escaped templates, and server messages on the original Phoenix
channel. Phoenix supplies the endpoint, transport, and diff engine through a
generic shipped companion.

The independent [Phoenix acceptance application](../acceptance/phoenix_app/)
retains Elixir views and broader Channels, PubSub, Presence, TLS, and dashboard
coverage. Tokenboard's focused wire test compares its Rust route with a
separate stock Phoenix counterpart.

## In-tree examples

| Directory | What it shows |
| --- | --- |
| [tokenboard](tokenboard/) | A Rust LiveView counter over real Phoenix HTTP and WebSocket, with an independent stock counterpart. |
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
| [gleam-service](gleam-service/) | A Gleam application starts, calls and stops an OTP-supervised Rust service. |
| [interop-testing](interop-testing/) | Live source compilation plus committed `.beam` fixtures with OTP oracle results. |

The Rust process cookbook ([`../docs/guides/cookbook.md`](../docs/guides/cookbook.md))
and the assembly guide ([`../docs/reference/rust-sdk/assembly.md`](../docs/reference/rust-sdk/assembly.md))
cover how these are built and checked.
