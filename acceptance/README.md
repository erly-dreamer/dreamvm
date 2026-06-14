# acceptance/ -- the v0.5 cluster-acceptance app

This directory holds the Phoenix application the v0.5 G1a + G1b
acceptance gate drives: a representative LiveView + PubSub +
Presence app that the cluster-acceptance harness boots on three
real `dreamvm-cli daemon` OS processes over mutual TLS.

The headline claim: `just acceptance` reports 11 passed / 0 ignored
end-to-end against three daemons running this app.

## Layout

```
acceptance/
  phoenix_app/      The Elixir + Phoenix project. Standard mix layout.
    config/         dev / prod / runtime config.
    lib/            App + supervision tree + PageLive + endpoint.
    deps.lock       Pinned mix dependencies.
    mix.exs         Build manifest.
```

The Rust-side spawn / drive / assertion logic lives in
`crates/dreamvm-acceptance/`; this directory holds only the
BEAM-side app the harness exercises.

## What the app does

A minimal Phoenix tree that exercises every subsystem the v0.5
cluster-acceptance gate covers:

- **Phoenix.Endpoint** -- HTTP + WebSocket. Phase 6.1 binds
  plaintext HTTP; Phase 6.2 binds HTTPS via the in-harness PKI.
- **LiveView (`PageLive`)** -- mounts via WebSocket, accepts
  `phx_event` messages including:
  - `increment` -- bumps a counter (drives the basic mount path).
  - `reload_sentinel` -- calls `:code.load_file/1` on the local
    node and replies with `DreamAcceptance.ReloadSentinel.version/0`
    (drives the rolling-reload gate `g1b_rolling_reload_keeps_sessions`).
- **Phoenix.PubSub** -- per-topic broadcast routed through pg
  cross-node. Asserted by `g1b_pubsub_broadcast_crosses_nodes`.
- **Phoenix.Presence** -- CRDT-replicated presence tracker.
  Asserted by `g1b_presence_diff_crosses_nodes`. PageLive's
  user_id embeds `node()` so cluster-unique identity does not
  collapse during Presence merge.
- **Phoenix.Channel** (`PingChannel` on `/socket`) -- raw-WS join +
  event round-trip. Asserted by `channels.rs`.
- **Plain JSON API** (`FeatureController`, `/api/feature` +
  `/api/echo` + `/api/boom`) -- a non-LiveView Plug path that
  exercises the Plug pipeline + Phoenix.Router, **Jason** encode +
  decode, **Telemetry** (a boot-attached handler counts
  `[:dream_acceptance, :feature, :hit]` via `FeatureMetrics`),
  **Task** async/await, **DateTime/Calendar**, and the **crash /
  500** path. Asserted by `phoenix_features.rs`, differentially vs
  C BEAM (OTP 29.0.1). The JSON shape is byte-identical on both VMs.
- **HTTP/2 over TLS** -- `http2.rs` proves server-side ALPN
  negotiates `h2` end-to-end. The HTTP/2 *request* path is a
  documented pending state (a `dreamvm-interp` sub-byte `bs_match`
  bug; see `docs/process/backlog.md`); the test auto-tightens to a
  hard HTTP/2-200 assertion once that interp bug is fixed.

The app is intentionally minimal: no Ecto / database, no
authentication. The point is to drive the BEAM substrate, not
the application logic. Per ADR 0010 the Phoenix dependencies are
fetched by `mise exec -- mix deps.get` at acceptance-fixture-prep
time; the `.beam` artefacts are committed-by-side-effect (each
acceptance run rebuilds via `MIX_ENV=prod mix compile`).

## How to launch it

The intended launch path is `just acceptance` -- the workspace
recipe that builds the release `dreamvm-cli` and runs the
`dreamvm-acceptance` integration tests, which in turn spawn three
daemons each configured to start the `dream_acceptance` app via
the `[boot] start_apps` knob.

To prepare fixtures (one-time per environment):

```bash
just acceptance-fixtures
```

This runs `mise install` to fetch the pinned Erlang + Elixir +
Gleam toolchains, then `mix deps.get` + `MIX_ENV=prod mix compile`
inside `phoenix_app/`. The compiled `.beam` files end up under
`phoenix_app/_build/prod/lib/<app>/ebin/` -- the daemon's
`[code] paths` entry points DREAM's loader at these directories
at boot time.

Then to run the gate:

```bash
just acceptance
```

`just acceptance-fixtures` is idempotent; subsequent
`just acceptance` runs reuse the compiled `.beam` artefacts. Bump
the OTP / Elixir versions in `mise.toml` to refresh the toolchain
+ rebuild the artefacts.

## What it does NOT cover

This app is the gate, not a feature matrix. It exercises the
v0.5 headline (cluster-acceptance) end-to-end; it does NOT
characterise:

- Coverage of every stdlib / Phoenix-internal BIF
  (`docs/process/backlog.md` *Post-v0.5 doc gaps from G2
  personas* names the BEAM-compat coverage matrix as a v0.6
  deliverable).
- Throughput vs C BEAM (the Z4 perf bar; the v0.5 readiness walk
  re-baselines this to v0.6 per `docs/stewardship/performance-
  bar.md`).
- Database / Ecto / external service integration. DREAM v0.5
  ships the BEAM substrate; consumers of those layers come with
  v0.6+ external-adopter UX work.

## Extending it

For a new G1c assertion that exercises a code path none of the
existing G1b tests cover:

1. Add the new behaviour to `phoenix_app/lib/` (a LiveView event
   handler, a Channel join, a PubSub topic).
2. Bump `phoenix_app/mix.exs`'s version if the contract changes;
   add the test fixture to `phoenix_app/test/` if you want a
   pure-BEAM oracle.
3. Add the Rust-side assertion to
   `crates/dreamvm-acceptance/tests/cluster.rs` -- start the
   cluster via `start_cluster_with_acceptance_app`, drive a
   WebSocket / HTTP request, assert.
4. Re-run `just acceptance-fixtures && just acceptance`.

For BIF-coverage work surfaced by the empirical loop, the entry
point is `crates/dreamvm/tests/phase*_*_boot.rs` -- those probes
drive specific OTP / Phoenix boot sub-paths and surface the next
missing primitive. See `docs/process/plan.md` for the loop
discipline.
