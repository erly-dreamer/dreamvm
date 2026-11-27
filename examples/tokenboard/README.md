# Run Rust LiveViews through Phoenix

**Why this matters.** Phoenix LiveView gives you real-time, server-rendered web
UIs over WebSockets without writing a client-side JavaScript SPA. With DREAM,
you can author LiveView assigns, events, components, and escaped HTML/SVG
templates in type-checked Rust while Phoenix continues to own the HTTP
endpoint, WebSocket/long-poll transport, socket assigns, and diff engine.

## File Map

| File | Role | What it contains |
| --- | --- | --- |
| [`src/main.rs`](src/main.rs) | **DREAM / Rust LiveView Code** | Counter LiveView (`Assigns`, event enum, `heex!` template), VM startup, and interactive terminal controls |
| [`beam/lib/tokenboard/`](beam/lib/tokenboard/) | **Phoenix Endpoint Scaffolding** | Standard Phoenix endpoint, router (`live_session` selecting `DreamVM.LiveView.Adapter`), root layout, and supervision tree |
| [`beam/mix.exs`](beam/mix.exs), [`Cargo.toml`](Cargo.toml) | **Build Scaffolding** | Locked Mix dependencies for Phoenix and Cargo manifest pairing `dreamvm` with `dreamvm-liveview` |

Tokenboard serves `/` through Phoenix's real HTTP and LiveView WebSocket
protocol with typed assigns, enum events, server-pushed messages, and escaped
HTML text on the original Phoenix channel PID. The generic shipped
`DreamVM.LiveView.Adapter` keeps the Phoenix socket and its assigns as ordinary
BEAM terms; no Rust view-state registry is required.

## Prepare and run

Install the repository's pinned tools with `mise install`. From the workspace
root, compile the Phoenix endpoint and locked dependencies with host Mix, then
run the Rust application:

```console
export TOKENBOARD_BEAM_ROOT="$HOME/dream-tokenboard-disk/prod"
export MIX_BUILD_PATH="$TOKENBOARD_BEAM_ROOT"
export MIX_DEPS_PATH="$HOME/dream-tokenboard-disk/deps"
(cd examples/tokenboard/beam && MIX_ENV=prod mise exec -- mix deps.get && MIX_ENV=prod mise exec -- mix compile)
export DREAMVM_OTP_ROOT="$(mise where erlang)"
export DREAMVM_ELIXIR_ROOT="$(mise where elixir)"
mise exec -- cargo run --manifest-path examples/tokenboard/Cargo.toml
```

Open <http://localhost:4000/> to try the counter (incrementing updates the
count, the push button sends a `counter-push` event, and the `<Rust & Phoenix>`
label renders as escaped text).

### Interactive terminal commands

While Tokenboard is running with a connected browser tab, the terminal accepts:

- `pid`: prints the latest connected LiveView channel PID.
- `tick`: sends an ordinary `tick` message from Rust to that channel, updating
  the counter and pushing a `server-push` event to the browser.
- `retired`: waits for the channel PID to retire after closing the browser tab.
- `quit`: stops the VM cleanly.

### Optional local server settings

- `TOKENBOARD_PORT`: overrides the default port `4000`.
- `TOKENBOARD_CERT` and `TOKENBOARD_KEY`: enables local HTTPS instead of
  default loopback HTTP.
- The endpoint includes Phoenix's standard long-poll fallback and uses explicit
  loopback development limits (one acceptor, 16 connections, fixed local secret).

## Run the automated wire and browser tests

The differential wire, host-contract, structural component/SVG, and Playwright
browser parity suite that compares Rust LiveViews on DREAM against stock Elixir
HEEx views on OTP lives in
[`acceptance/liveview_parity/`](../../acceptance/liveview_parity/):

```console
just liveview-parity
```

To also run the headless Chromium browser suite via Playwright, set
`DREAMVM_PLAYWRIGHT_MODULE` and `DREAMVM_CHROMIUM` and run
`just liveview-parity-browser` (see
[`acceptance/liveview_parity/README.md`](../../acceptance/liveview_parity/README.md)).

For exact template allowlists, default phase admission budgets,
`InternalRoute` validation rules, and `HostProtocol` contracts, see the
[Rust LiveView SDK reference](../../docs/reference/rust-sdk/liveview.md).

## What to read next

- [Phoenix and LiveView guide](../../docs/guides/phoenix-liveview.md) for the
  step-by-step authoring walkthrough.
- [Phoenix acceptance application](../../acceptance/phoenix_app/) for BEAM-only
  Phoenix LiveView, Channels, PubSub, Presence, and LiveDashboard coverage.
