# DREAM acceptance application

This directory contains `dream_acceptance`, a Phoenix application used by
DREAM's whole-system tests. Its BEAM code exercises LiveView, Channels,
PubSub, Presence, JSON endpoints, TLS, and HTTP/2.

## Layout

- `phoenix_app/` contains the Elixir and Phoenix source and locked Mix
  dependencies.
- `phoenix.dreamvm.toml` assembles the Elixir runtime and embeds the Phoenix
  application.
- `phoenix-dev.dreamvm.toml` builds a source-backed runtime for code reload
  checks.
- `rustler_oracle/` contains the shared-source stock-OTP and DREAM Rustler NIF
  conformance corpus (`just rustler-oracle`).
- `liveview_parity/` contains the `dreamvm-liveview` wire, host-contract, and
  Playwright browser parity harness against stock Phoenix (`just liveview-parity`
  and `just liveview-parity-browser`).
- `crates/dreamvm-acceptance/` contains the Rust harness and scenarios.

`phoenix_app/` exercises BEAM-only Phoenix applications, while
`liveview_parity/` exercises typed Rust LiveViews mounted through
`DreamVM.LiveView.Adapter`.

## Prepare and run

From the workspace root:

```console
just acceptance-fixtures
just acceptance
```

The fixture recipe installs the pinned language tools, fetches locked Mix
dependencies, and compiles the application. The acceptance recipe assembles
release and development executables, then runs the suite against real daemon
processes. It treats missing prerequisites and reported skips as failures.

Run one bundled scenario with:

```console
just acceptance-test phoenix_features
```

For an Elixir source edit, use the filesystem-backed runtime:

```console
just acceptance-test-dev phoenix_features
```

`just acceptance-phoenix-reload` checks Phoenix's request-driven development
reload through DREAM's bundled Mix. Use the bundled scenario before accepting
assembly changes.

The fixture has no external database or authentication service. Each test
owns temporary ports and daemon processes, so it does not provide an
interactive browser session.

## Assembly

The release manifest embeds the complete Phoenix application graph. The
producer uses the `mix` pinned by `mise.toml`; its wrapper bounds host BEAM
scheduler use during compilation. The development manifest leaves the
application on the filesystem for code reload tests. See the
[assembly guide](../docs/reference/rust-sdk/assembly.md) for supported bundle
formats.

To add a scenario, change the smallest relevant module under
`phoenix_app/lib`, add a test under `crates/dreamvm-acceptance/tests`, add its
runner to `justfile`, and run both the focused test and `just acceptance`.
Keep BEAM compatibility behavior differential against pinned OTP where
possible.
