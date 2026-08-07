# Clustered Phoenix LiveView on DREAM (reference example)

This is a real clustered Phoenix LiveView application that runs on DREAM and is
differentially verified against OTP 29.0.1 (the C BEAM). It is the reference
example for running a production-shaped BEAM web application on DREAM: it is
both the project's acceptance fixture and the most complete demonstration of
BEAM and Rust code sharing one process model.

The application-specific Rust components live under
[`examples/tokenboard`](../../examples/tokenboard/).
[`dreamvm-tokenboard`](../../examples/tokenboard/native/services/) is the native
Tokenboard service (the NIF-shaped wrapper, supervised Rust gen server and
fiber, typed imports, and timers that back `/tokenboard`), and
[`dreamvm-liveview`](../../crates/dreamvm-liveview/) is the Rust LiveView
SDK adapter consumed by the application-specific
[`dreamvm-tokenboard-liveview`](../../examples/tokenboard/native/liveview/)
view served at `/counter`.

The application is `dream_acceptance` (see [`mix.exs`](mix.exs)). Its source
lives in place under `acceptance/`; it is not copied or moved, because the
acceptance tests and the `tokenboard*.dream.build.toml` manifests reference this
path directly.

## What it demonstrates

Each capability below is grounded in a module here and an acceptance test under
[`crates/dreamvm-acceptance/tests/`](../../crates/dreamvm-acceptance/tests/).

- **LiveView.** [`PageLive`](lib/dream_acceptance_web/page_live.ex) serves a
  shared counter plus a present-user roster at `/`;
  [`TokenboardLive`](lib/dream_acceptance_web/tokenboard_live.ex) drives Rust
  services from `/tokenboard`; a DREAM-shipped adapter serves the Rust counter
  view at `/counter` (see
  [`application.ex`](lib/dream_acceptance/application.ex) for the adapter load);
  LiveDashboard is mounted at `/dashboard`. The WebSocket join, render, and
  event path is checked differential against the C BEAM in
  `liveview_wire::liveview_socket_join_render_and_event_diff` and
  `liveview_deep_wire`.
- **Channels.** [`PingChannel`](lib/dream_acceptance_web/ping_channel.ex) on
  [`UserSocket`](lib/dream_acceptance_web/user_socket.ex) (`/socket`, topic
  `ping:*`) covers the bandit WebSocket upgrade and the Phoenix Channel
  join/handle_in round trip. Test: `channels::channel_join_and_ping_roundtrip`.
- **PubSub and Presence, cross-node.**
  [`DreamAcceptance.PubSub`](lib/dream_acceptance/application.ex) backs the
  counter broadcast on `acceptance:counter`, and
  [`Presence`](lib/dream_acceptance_web/presence.ex) replicates a per-connection
  roster over PubSub. Tests: `cluster::pubsub_broadcast_crosses_nodes` and
  `cluster::presence_diff_crosses_nodes` assert a change on one node is visible
  on another.
- **JSON endpoints.**
  [`FeatureController`](lib/dream_acceptance_web/feature_controller.ex) covers
  JSON encode/decode (Jason), Telemetry, `Task.async/await`, calendar values,
  ETS-backed work (`/api/work`), and a deliberate 500 path (`/api/boom`). Test:
  `phoenix_features::phoenix_runtime_features_match_c_beam` and
  `phoenix_work_endpoint_matches_c_beam`.
- **TLS and HTTP/2.** The endpoint is served over HTTPS by the harness with
  generated certificates; HTTP/2 ALPN is checked in `http2::http2_alpn_negotiate_and_get`.
- **Three-node TLS cluster formation.**
  `cluster::formation_three_tls_nodes_register_and_serve` boots three same-host
  nodes over mutual-TLS distribution with a shared EPMD and serves LiveView from
  each; `cluster::liveview_mounts_over_https` mounts over HTTPS.
- **Node-loss survival and live native rollout.**
  `cluster::crash_kill9_drops_dead_node_survivors_stay_up` keeps work on a
  survivor after an abrupt kill, and
  `tokenboard_rollout::node_loss_and_native_rollout_preserve_unrelated_work`
  kills one node, restarts it from a separately assembled native component
  (the `rule-v1-3` variant in
  [`tokenboard-v2.dream.build.toml`](../tokenboard-v2.dream.build.toml)), and
  verifies survivor state plus uninterrupted LiveView and Rust-service
  continuity after the replacement rejoins.
- **Phoenix code reload.** `phoenix_code_reload` (run by
  `just acceptance-phoenix-reload`) starts `mix phx.server` through the
  assembled development executable, edits an Elixir module and resource on
  disk, and verifies the next request serves both changes, with no host BEAM
  tools on `PATH`.
- **LiveDashboard and os_mon.** `os_mon` is started in
  [`mix.exs`](mix.exs); `live_dashboard_os_data` boots `/dashboard/os_mon` and
  asserts the os_mon-backed metrics that `dreamvm-bif-os-mon` serves natively
  from `/proc`.

The Rust interop seams exercised by `/tokenboard` (NIF-shaped wrapper,
supervised Rust gen server, supervised Rust fiber, typed inline imports, timers
armed from both sides, runtime observability) are walked in
[the Rust interop acceptance guide](../../docs/reference/rust-sdk/acceptance.md).

## Prerequisites

- The Elixir and Hex toolchains, installed and pinned through `mise`. The
  versions in [`mise.toml`](../../mise.toml) (Erlang/OTP `29.0.1`, Elixir
  `1.20.2-otp-29`) must match the committed [`mix.lock`](mix.lock).
- The locked Mix dependencies, fetched with `mix deps.get` (done for you by
  `just acceptance-fixtures`).
- A release build of `dreamvm`. The recipes below build it first if it is not
  present.

## How to build and run

The entry points are the workspace `just` recipes. From the workspace root:

```console
mise install
just acceptance-fixtures
just acceptance
```

`just acceptance-fixtures` installs the `mise.toml` toolchains, installs Hex
and rebar when needed, fetches and audits the locked Mix dependencies, and
compiles this project with `MIX_ENV=prod`. On success it prints:

```text
Built acceptance app ebin under acceptance/phoenix_app/_build/
```

`just acceptance` then assembles the Tokenboard executable, embeds this Phoenix
application graph and its dependencies into it, and runs the full acceptance
suite from copied executables without source-tree code paths. Its exit status is
the release-validation result: a strict wrapper preserves command failures and
turns `SKIP`, `SKIPPED`, or `PENDING` output into a failure, so no separate log
search is needed.

The assembled executable itself is produced by `dreamvm build`. The recipe runs
the equivalent of:

```console
cargo build --release -p dreamvm-cli
target/release/dreamvm build \
  --manifest acceptance/tokenboard.dream.build.toml \
  --locked \
  --output target/release/dreamvm-tokenboard
```

That manifest (see [`tokenboard.dream.build.toml`](../tokenboard.dream.build.toml))
selects the `elixir` runtime profile, compiles the Mix project through the host
Mix wrapper, embeds the complete Phoenix application graph, and links the
`dreamvm-tokenboard` and `dreamvm-tokenboard-liveview` native crates. The
rollout variant [`tokenboard-v2.dream.build.toml`](../tokenboard-v2.dream.build.toml)
compiles the crate with its `rule-v1-3` feature to produce a second executable;
[`tokenboard-dev.dream.build.toml`](../tokenboard-dev.dream.build.toml) keeps
the Phoenix graph on the filesystem for the faster development-reload loop.

### Focused scenarios

Run one test binary against the assembled executable:

```console
just acceptance-test tokenboard_native_gen_server
```

Run the development (filesystem-backed) loop while editing Elixir source:

```console
just acceptance-test-dev tokenboard_native_gen_server
```

Run the Phoenix code-reload loop:

```console
just acceptance-phoenix-reload
```

Run the three-node native rollout in isolation:

```console
just acceptance-tokenboard-rollout
```

### What success looks like

The tests start their own daemon processes and temporary TLS endpoints and
drive `/` and `/tokenboard` over HTTPS and the LiveView WebSocket protocol.
There is no browser dependency and no interactive browser session, so a passing
run is the recipe exiting zero. When you run an underlying Cargo test command
directly, read its output: contributor-oriented runs may skip an unavailable
external prerequisite, which the strict recipes treat as a failure.

## Scope

This is pre-1.0 software. It is a reference and acceptance application, not a
`dreamvm new` scaffold. It deliberately omits Ecto, a database, authentication,
and external services, because those are separate application concerns that
would make this boundary-focused fixture slower and harder to diagnose. The
Phoenix stack and the Rust interop seams are the point.

The only editable copies of this fixture and these manifests are in place
under `acceptance/`. Do not move or duplicate them: the acceptance tests and
the `tokenboard*.dream.build.toml` manifests reference these paths directly.

## See also

- [Rust interop acceptance](../../docs/reference/rust-sdk/acceptance.md) walks the
  Tokenboard seams and the test-binary table.
- [What works end-to-end today](../../docs/reference/what-works.md) lists the evaluator
  scenarios this application proves.
- [The acceptance harness README](../README.md) is the maintainer view of the
  fixture and how to extend it.
