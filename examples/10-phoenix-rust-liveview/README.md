# Example 10: Phoenix and Rust LiveView

## The Everyday Problem

An operations team wants a live service-health page: one row per service with
its status, its p99 latency, and a small chart of recent requests, updated
without reloading the page. Phoenix LiveView is built for this. The server
renders HTML, keeps a WebSocket open, and sends the browser only the parts
that changed, so the team writes no separate JavaScript front end.

The team writes its backend in Rust, though, and would like the page logic
there too: typed page state, typed events, and templates that the compiler
checks. Rewriting Phoenix's transport and diffing in Rust would be a large
project. This example keeps Phoenix for everything it already does (routing,
the WebSocket, the socket state, and the browser diffs) and writes only the
dashboard itself in Rust. The dashboard also reads its numbers from a Rust
service running in the same VM.

## New Concepts in Plain English

- **A LiveView written in Rust (`LiveView`, `#[derive(Assigns)]`, `heex!`):**
  In Phoenix, a LiveView is a module with `mount`, `handle_event`, and
  `render`; its state lives in the socket as "assigns". Here a Rust type
  implements the same callbacks, and `PulseWeb.DashboardLive` binds it with
  `use DreamVM.LiveView, view: "pulse_dashboard"` so multiple Rust and Elixir
  LiveViews can share one `live_session` in the router.
  `#[derive(Assigns)]` describes the page state, and `heex!` compiles the
  HTML template: a misspelled `{@field}` or a `<script>` tag is a Rust compile
  error, and every value is HTML-escaped. Phoenix still keeps the assigns, so
  a Rust developer can think of each callback as a pure function from the old
  state to the new one.
- **Typed browser events and server messages (`#[derive(LiveEvent)]`,
  `#[derive(Field)]`):** A form with `phx-change="filter"` or
  `phx-submit="refresh"` sends an event named after an enum variant, and its
  form fields become the variant's fields. Browser form values are always
  strings. Server messages that other BEAM processes send to the page, such as
  `{:sample, %{service: "search", latency_ms: 420}}`, derive `#[derive(Field)]`.
- **Keyed rows and SVG charts (`KeyedRows`, `heex_svg!`, `ViewBox`,
  `SvgNumber`):** `KeyedRows` is a list where each row has a stable key, so
  Phoenix updates, adds, or removes single rows. `heex_svg!` checks a
  template fragment as SVG; here each recent request is one `<rect>` bar, and
  `SvgNumber` refuses values such as `NaN` that would break the chart.
- **Calling other processes from a callback (`ViewCtx`, `async_step`):**
  `handle_event` and `handle_info` are `async fn`s, and
  `ctx.call(name, request, timeout).await` works like Elixir's
  `GenServer.call`: it asks a registered process, here the Rust
  `TelemetryCollector`, and returns its typed reply. A timeout or a stopped
  service is an ordinary `Err`, so the page can say what went wrong. `mount`
  borrows the request data, so it is not async itself; it returns
  `ctx.async_step(...)` to do the same work.
- **Subscribing to broadcasts (`Phoenix.PubSub`, `#[beam_module]`):** PubSub
  delivers a message to every process subscribed to a topic.
  `#[beam_module]` turns Phoenix's `subscribe` into a typed Rust function, and
  `#[import(process)]` runs it on the LiveView's own process, so the page
  receives each broadcast in `handle_info`.

## Step-by-Step Walkthrough

`dreamvm run` runs `test/walkthrough_test.exs`, which drives the dashboard
with `Phoenix.LiveViewTest`, Phoenix's built-in headless browser. It starts a
real LiveView process and sends it the same messages a browser would, without
opening a port. Phoenix allows it only inside ExUnit, so the walkthrough is a
single test that prints one line per step:

1. **Step 1 - Mount and escaping:** `mount` subscribes the page to the
   `samples` topic once its WebSocket is connected, asks the collector for the
   current measurement round, and builds one row per service.
   The service named `<edge & auth>` reaches the browser as escaped text, and
   each row draws its last eight requests as eight SVG bars.
2. **Step 2 - Filter with `phx-change`:** Choosing "degraded" sends a
   `Filter { status }` event. Rust keeps only the matching rows, without
   calling the collector, and Phoenix removes the other rows from the page.
3. **Step 3 - Refresh with `phx-submit`:** Submitting the refresh form sends
   `Refresh`. Rust asks the collector for the next round, the slow requests in
   that round turn `checkout-api` degraded, and the submit gets the reply
   `%{"round" => 2}`.
4. **Step 4 - A broadcast and `push_event`:** The walkthrough broadcasts a
   `{:sample, ...}` message on the `samples` topic, as a metrics process would
   in a real application. `handle_info` adds the sample to the `search` row, which turns degraded, and pushes a `pulse-updated` event to
   the browser.

## File Map

Read the files in this order:

| File | Role | What It Does |
| :--- | :--- | :--- |
| `native/pulse_views/src/dashboard_view.rs` | **DREAM LiveView** | `PulseDashboard`: page state, events, the `heex!` template, and the callbacks for Steps 1-4 |
| `native/pulse_views/src/components.rs` | **DREAM LiveView** | `ServiceRow` (a keyed table row) and `LatencyBar` (a `heex_svg!` bar), plus the p99 and status rules |
| `native/pulse_views/src/telemetry_service.rs` | **DREAM (Rust)** | `TelemetryCollector`, a typed service that answers the dashboard's `CollectorRequest` calls |
| `native/pulse_views/src/lib.rs` | **DREAM LiveView** | Registers the dashboard under the name `pulse_dashboard` |
| `lib/pulse_web/dashboard_live.ex` | **Host Support (Phoenix)** | Defines `PulseWeb.DashboardLive` with `use DreamVM.LiveView, view: "pulse_dashboard"` |
| `lib/pulse_web/router.ex` | **Host Support (Phoenix)** | Mounts `PulseWeb.DashboardLive` at `/` inside a standard `live_session :default` |
| `lib/pulse_web/application.ex` | **Host Support (Phoenix)** | Supervision tree: PubSub, the Rust collector, then the endpoint |
| `lib/pulse_web/endpoint.ex`, `lib/pulse_web/layouts.ex` | **Host Support (Phoenix)** | Standard endpoint, the HTML page around the dashboard, and plain error pages |
| `test/walkthrough_test.exs` | **Entrypoint** | The `dreamvm run` walkthrough for Steps 1-4 |
| `test/pulse_live_test.exs` | **Tests** | Plain HTTP rendering, subscriptions, filtering both ways, a stopped collector, and ignored samples |
| `native/pulse_views/tests/views.rs` | **Tests** | Rust tests that render rows and the page to HTML without a VM |
| `dreamvm.toml` | **Config** | A Mix project with one Rust crate; `entry` selects the walkthrough |
| `mix.exs`, `mix.lock`, `config/config.exs` | **Build Config** | Phoenix packages, their pinned versions, and endpoint settings |
| `native/pulse_views/Cargo.toml` | **Build Manifest** | Depends on `dreamvm` and `dreamvm-liveview` |

The Rust crate uses the default `full` profile of `dreamvm`, the same runtime
that runs Elixir and Phoenix. Each `dreamvm` command builds the crate and
loads it into the VM before Mix starts, together with the
`DreamVM.LiveView.Adapter` module that connects it to Phoenix LiveView.

## Run and Test

```bash
cd examples/10-phoenix-rust-liveview
dreamvm run
dreamvm test
```

The first run fetches the Hex packages in `mix.lock` and compiles Phoenix on
DREAM, once for `dreamvm run` and once more for `dreamvm test`, which use
different Mix environments. Use a release build of `dreamvm`
(`cargo build --release -p dreamvm-cli`); a debug build compiles Phoenix very
slowly. Expected output from `dreamvm run`:

```text
Step 1: mounted with ["checkout-api", "search", "<edge & auth>"], 24 SVG bars
        the name "<edge & auth>" reached the browser as &lt;edge &amp; auth&gt;
Step 2: filter degraded shows ["<edge & auth>"]
Step 3: refreshed to round 2, degraded now ["checkout-api", "<edge & auth>"]
Step 4: a 420 ms sample for search pushed pulse-updated %{"p99_ms" => 420, "service" => "search", "status" => "degraded"}
```

`dreamvm test` runs both ExUnit files and then `cargo test` for
`native/pulse_views`. The Rust tests also run on their own:

```bash
cd native/pulse_views
cargo test
```

### Try It Live

```bash
dreamvm dev
```

`dreamvm dev` builds the Rust crate, then runs `mix phx.server` with an IEx
shell. Open <http://127.0.0.1:4000/>, change the filter, and press Refresh to
step through the recorded measurement rounds. The page layout logs each
`pulse-updated` event to the browser console; in this example only the
walkthrough sends the samples that trigger it. Run `dreamvm dev --port 4001` to serve on
another port.
