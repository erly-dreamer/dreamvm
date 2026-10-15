# Run a Rust LiveView counter

Tokenboard serves a counter through Phoenix's real HTTP and LiveView WebSocket
protocol. Its assigns, event enum, and escaped template are Rust application
code. The generic shipped `DreamVM.LiveView.Adapter` keeps the Phoenix socket
and its assigns as BEAM terms. No Rust service or per-view Rust state registry
owns the counter.

## Prepare and run

Install the repository's pinned tools with `mise install`. From the workspace
root, compile the endpoint and locked Phoenix dependencies with host Mix:

```console
export TOKENBOARD_BEAM_ROOT="$HOME/dream-tokenboard-disk/prod"
export MIX_BUILD_PATH="$TOKENBOARD_BEAM_ROOT"
export MIX_DEPS_PATH="$HOME/dream-tokenboard-disk/deps"
(cd examples/tokenboard/beam && MIX_ENV=prod mise exec -- mix deps.get && MIX_ENV=prod mise exec -- mix compile)
export DREAM_OTP_ROOT="$(mise where erlang)"
export DREAM_ELIXIR_ROOT="$(mise where elixir)"
cargo run --manifest-path examples/tokenboard/Cargo.toml
```

Open <http://localhost:4000/>. The increment button changes the count, and the
push button sends a `counter-push` event to the client. The label contains
`<Rust & Phoenix>` and renders as escaped text. The displayed owner is the
original LiveView channel PID.

The terminal accepts these commands:

- `pid` prints the latest connected channel address.
- `tick` sends that channel an ordinary `tick` message from Rust. Its typed
  `handle_info` updates the count and pushes a `server-push` event.
- `retired` waits for that original channel address to disappear after a
  WebSocket leave.
- `quit` stops the VM.

The bounded observation channel retains addresses for this single-counter
example, not assigns. Open one browser connection when using the terminal
controls. `TOKENBOARD_PORT` overrides port 4000. Supplying `TOKENBOARD_CERT`
and `TOKENBOARD_KEY` selects HTTPS instead of the default loopback HTTP.
The fixed secret and unprotected endpoint are for local development.

`beam/` contains endpoint, router, root layout, and application supervision.
It contains no application Elixir LiveView. The router selects the shipped
adapter through `live_session` with `dreamvm_view=counter`. Host Mix is an
explicit fixture producer here; this does not establish DREAM's default
self-hosted Mix compilation behavior for Phoenix.

## Exercise the actual wire

Compile the test-only stock counterpart and run the same socket transaction
on pinned OTP and DREAM:

```console
export TOKENBOARD_BEAM_ROOT="$HOME/dream-tokenboard-disk/test"
export MIX_BUILD_PATH="$TOKENBOARD_BEAM_ROOT"
(cd examples/tokenboard/beam && MIX_ENV=test mise exec -- mix deps.get && MIX_ENV=test mise exec -- mix compile)
mise exec -- cargo test --manifest-path examples/tokenboard/Cargo.toml --test liveview_wire
```

The test reuses DREAM's acceptance TLS/WebSocket client. It checks HTTP mount,
joined state, count-only diffs, a named event payload with escaped text, client
push, and an ordinary server message producing a null-reference `diff` event.
Each runtime reports its actual original channel identity, and the test waits
for that channel's retirement after `phx_leave` before stopping the VM.

The independent `StockCounterLive` exists only in `beam/test_support` and the
test-only `/stock` route. DREAM traffic uses `/` and the linked Rust callbacks;
the stock view cannot substitute for them. The existing
[Phoenix acceptance application](../../acceptance/phoenix_app/) keeps its own
routes unchanged.
