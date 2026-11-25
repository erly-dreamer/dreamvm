# Run Rust LiveViews through Phoenix

**Why this matters.** Phoenix LiveView gives you real-time, server-rendered web
UIs over WebSockets without writing a client-side JavaScript SPA. With DREAM,
you can author LiveView assigns, events, components, and escaped HTML/SVG
templates in type-checked Rust while Phoenix continues to own the HTTP
endpoint, WebSocket/long-poll transport, socket assigns, and diff engine.

## File Map

| File | Role | What it contains |
| --- | --- | --- |
| [`src/main.rs`](src/main.rs) | **DREAM / Rust LiveView Code** | Flat counter LiveView (`Assigns`, event enum, `heex!` template), VM startup, and interactive terminal controls |
| [`src/structural.rs`](src/structural.rs) | **DREAM / Rust LiveView Code** | `/structure` route with nested/optional components, keyed rows, `heex_svg!`, forms, navigation, and a native host service |
| [`beam/lib/tokenboard/`](beam/lib/tokenboard/) | **Phoenix Endpoint Scaffolding** | Standard Phoenix endpoint, router (`live_session` selecting `DreamVM.LiveView.Adapter`), root layout, and supervision tree |
| [`beam/mix.exs`](beam/mix.exs), [`Cargo.toml`](Cargo.toml) | **Build Scaffolding** | Locked Mix dependencies for Phoenix and Cargo manifest pairing `dreamvm` with `dreamvm-liveview` |
| [`tests/`](tests/), [`beam/test_support/`](beam/test_support/), [`fixtures/`](fixtures/) | **Verification & Test Harness** | Wire, browser (Playwright/Chromium), and stock-Phoenix parity tests |

Tokenboard serves two routes through Phoenix's real HTTP and LiveView WebSocket
protocol:

- **`/` (Counter):** Typed assigns, enum events, server-pushed messages, and
  escaped HTML text on the original Phoenix channel PID.
- **`/structure` (Structural components):** Stateless nested and optional
  components, keyed HTML and `heex_svg!` rows, editable forms, patch/navigate
  routing, and a native Rust host service answering `HostEnvelope<Request>`
  calls from the LiveView channel.

In both routes, the generic shipped `DreamVM.LiveView.Adapter` keeps the
Phoenix socket and its assigns as ordinary BEAM terms; no Rust view-state
registry is required.

## Prepare and run

Install the repository's pinned tools with `mise install`. From the workspace
root, compile the Phoenix endpoint and locked dependencies with host Mix, then
run the Rust application:

```console
export TOKENBOARD_BEAM_ROOT="$HOME/dream-tokenboard-disk/prod"
export MIX_BUILD_PATH="$TOKENBOARD_BEAM_ROOT"
export MIX_DEPS_PATH="$HOME/dream-tokenboard-disk/deps"
(cd examples/tokenboard/beam && MIX_ENV=prod mise exec -- mix deps.get && MIX_ENV=prod mise exec -- mix compile)
export DREAM_OTP_ROOT="$(mise where erlang)"
export DREAM_ELIXIR_ROOT="$(mise where elixir)"
mise exec -- cargo run --manifest-path examples/tokenboard/Cargo.toml
```

Open <http://localhost:4000/> to try the counter (incrementing updates the
count, the push button sends a `counter-push` event, and the `<Rust & Phoenix>`
label renders as escaped text). Open <http://localhost:4000/structure> to try
the structural component and SVG diagram route.

### Interactive terminal commands

While Tokenboard is running with a connected browser tab, the terminal accepts:

- `pid`: prints the latest connected LiveView channel PID.
- `tick`: sends an ordinary `tick` message from Rust to that channel, updating
  the counter and pushing a `server-push` event to the browser.
- `snapshot`: prints the `/structure` channel's Phoenix-rendered HTML as Base64.
- `retired`: waits for the channel PID to retire after closing the browser tab.
- `quit`: stops the VM cleanly.

### Optional local server settings

- `TOKENBOARD_PORT`: overrides the default port `4000`.
- `TOKENBOARD_CERT` and `TOKENBOARD_KEY`: enables local HTTPS instead of
  default loopback HTTP.
- The endpoint includes Phoenix's standard long-poll fallback and uses explicit
  loopback development limits (one acceptor, 16 connections, fixed local secret).

## Run the automated wire and browser tests

Tokenboard ships an automated parity suite that compares the Rust LiveViews on
DREAM against independent stock Elixir HEEx views on OTP over WebSocket and
long-poll:

```console
export TOKENBOARD_BEAM_ROOT="$HOME/dream-tokenboard-disk/test"
export MIX_BUILD_PATH="$TOKENBOARD_BEAM_ROOT"
(cd examples/tokenboard/beam && MIX_ENV=test mise exec -- mix deps.get && MIX_ENV=test mise exec -- mix compile)
export TOKENBOARD_PLAYWRIGHT_MODULE="/path/to/installed/playwright"
export TOKENBOARD_CHROMIUM="/path/to/chromium"
CARGO_PROFILE_TEST_OPT_LEVEL=1 mise exec -- cargo test --manifest-path examples/tokenboard/Cargo.toml --test liveview_wire -- --test-threads=1
```

For maintainer qualification details (maximum-row resource budgets, phase
diagnostics, stalled-TLS shutdown verification, and committed fixture
regeneration), see
[Structural Rust LiveView components](../../docs/design/rust-liveview-structural-components.md#tokenboard-qualification-harness-and-fixture-maintenance).

## What to read next

- [Phoenix and LiveView guide](../../docs/guides/phoenix-liveview.md) for the
  step-by-step authoring walkthrough.
- [Phoenix acceptance application](../../acceptance/phoenix_app/) for BEAM-only
  Phoenix LiveView, Channels, PubSub, Presence, and LiveDashboard coverage.
