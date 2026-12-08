# Phoenix acceptance application

`dream_acceptance` is a BEAM-only Phoenix, LiveView, PubSub, and Presence
application used by DREAM's whole-system tests. The same Elixir source runs on
DREAM and the `mise.toml`-pinned C BEAM, so observable wire and HTTP behavior
can be compared directly. The application remains in place under `acceptance/`
for the fixture and release build recipes.

## Routes

- `/` serves `DreamAcceptanceWeb.PageLive`, a shared counter and presence roster.
  The LiveView WebSocket tests cover join, render, events, and cross-node updates.
- `/dashboard` serves LiveDashboard, including the `os_mon` data page.
- `/api/feature`, `/api/reload`, `/api/echo`, `/api/boom`, and `/api/work`
  exercise JSON, telemetry, tasks, calendar values, code reload, and ETS.
- `/socket` serves the `ping:*` Phoenix Channel through `UserSocket`.

The supervision tree starts PubSub, telemetry and ETS services, Presence, and
the HTTPS endpoint. It contains no application-specific native child or Rust
LiveView adapter. For a Phoenix application with LiveViews written in Rust, see
the [Phoenix Rust LiveView example](https://github.com/erly-dreamer/dreamvm-liveview/tree/main/examples/phoenix-rust-liveview).

## Prepare fixtures

From the repository root, install the toolchain pinned by `mise.toml` and
prepare the locked Mix dependencies and compiled BEAM files:

```console
mise install
just acceptance-fixtures
```

The fixture build prints the resulting `acceptance/phoenix_app/_build/` path.
The [acceptance harness](../README.md) describes the whole-system test
entrypoints and required release executable.
