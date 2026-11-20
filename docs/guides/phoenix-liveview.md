# Phoenix and LiveView on DREAM

DREAM runs the Phoenix application under
[`acceptance/phoenix_app`](../../acceptance/phoenix_app/) as BEAM code. The
selected runtime drives LiveView, Channels, PubSub, Presence, HTTP, TLS, and
distribution through real daemon processes. That acceptance application uses
Elixir views. For Rust application logic, use the
[Tokenboard counter](../../examples/tokenboard/) with the typed LiveView SDK
and shipped generic Phoenix companion.

## Write the view in Rust

The [Tokenboard example](../../examples/tokenboard/) supplies typed scalar
assigns and enum events through `dreamvm-liveview`:

```rust
# use dreamvm_liveview::{Assigns, LiveEvent};
#[derive(Assigns)]
struct CounterAssigns {
    count: i64,
    label: String,
    owner: String,
}

#[derive(LiveEvent)]
enum CounterEvent {
    Increment,
    Rename { label: String },
    Push,
}
# fn main() {}
```

Implement `LiveView::mount`, `handle_event`, and optionally `handle_info`, then
register the view with `register_live_view!(Counter)`. `heex!` compiles flat
HTML with escaped text dynamics such as `{@count}` against the assigns type.
The socket owns those assigns as BEAM terms. Rust callbacks borrow the current
values on the actual LiveView process and return updates; Phoenix owns change
tracking, rendering diffs, transport, and channel lifecycle.

Use `ViewCtx::push_event` for a client event. For server-origin updates, send a
normal message to the canonical channel PID from `ViewCtx::pid`; the example's
terminal `tick` command exercises typed `handle_info` on that same process.
Callbacks run synchronously and must remain bounded. The initial template
surface covers text slots in flat HTML; components, comprehensions, and live
navigation are not implemented by this Rust template macro.

The example README gives the smallest runnable setup. Its endpoint and router
are ordinary Phoenix infrastructure, and its application view logic is Rust.
Its explicit pinned host-Mix producer compiles Phoenix and the shipped
companion; it does not qualify the default self-hosted Mix producer. Its wire
test compares an independent stock Phoenix view with the Rust route, including
escaped named payloads, server pushes, and original-channel retirement.

## Run the Elixir acceptance application

Install the pinned tools and prepare the fixture from the workspace root:

```console
mise install
just acceptance-fixtures
```

Run the Phoenix feature check or the full acceptance suite:

```console
just acceptance-test phoenix_features
just acceptance
```

The feature test covers JSON endpoints and BEAM application behavior. Other
acceptance binaries cover LiveView WebSocket joins and events, cross-node
PubSub and Presence, Channels, HTTP/2, and TLS. See the
[acceptance guide](../reference/rust-sdk/acceptance.md) for the exact test
surface and commands.

## Develop and deploy

The assembled executable can run the application's Mix commands:

```console
./build/bin/dreamvm mix phx.server
```

`just acceptance-phoenix-reload` edits an Elixir module and resource, then
checks that Phoenix serves the new revision. For an existing Mix release,
use DREAM's compatibility entries as described in [Deployment](deployment.md).

Runtime-installed compiled Rust service factories can be started from BEAM;
see [Use Erlang and Rust](erlang-with-rust.md). Use a service when Rust should
own its receive loop and service state. A Rust LiveView instead supplies
callbacks to Phoenix while its socket retains the assigns.

See [known limitations](../reference/known-limitations.md) before a production
trial, and [What works today](../reference/what-works.md) for the checked
scenarios.
