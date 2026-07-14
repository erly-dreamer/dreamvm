# DREAM acceptance application

This directory contains `dream_acceptance`, a small Phoenix application used by
DREAM's integration tests. The application exercises LiveView, Channels,
PubSub, Presence, JSON endpoints, TLS, and Rust services linked into a DREAM
executable.

The Rust interop walkthrough is in
[`docs/rust-interop/09-acceptance.md`](../docs/rust-interop/09-acceptance.md).
That guide also states the complete three-node v0.8 release proposition; this
directory currently supplies its component scenarios.

## Layout

```text
acceptance/
  phoenix_app/                 Elixir and Phoenix source
    config/                    Compile-time application configuration
    lib/                       Application, endpoint, and UI modules
    mix.exs                    Mix project definition
    mix.lock                   Locked Hex dependencies
  tokenboard.dream.build.toml  Runtime profile and linked Rust crate
```

The Rust harness is in
[`crates/dreamvm-acceptance/`](../crates/dreamvm-acceptance/). The native
Tokenboard implementation is in
[`crates/dreamvm-tokenboard/`](../crates/dreamvm-tokenboard/).

## Prepare and run it

From the workspace root:

```console
just acceptance-fixtures
just acceptance
```

The first command installs the toolchain pinned by `mise.toml`, fetches the
locked Mix dependencies, checks them for Hex security advisories, and creates
the production `ebin` trees under `phoenix_app/_build/prod/lib`. The second
builds DREAM and the Tokenboard executable, recompiles changed Elixir source,
and runs the acceptance tests.

`just acceptance` fails when a required prerequisite is unavailable or a test
reports `SKIP`, `SKIPPED`, or `PENDING`. Bare Cargo test commands remain useful
for contributor workflows and may skip an unavailable external prerequisite,
so do not use them alone as release evidence.

For a shorter edit-test loop, select one integration-test binary:

```console
just acceptance-test tokenboard_native_gen_server
```

The tests start their own daemon processes and temporary TLS endpoints. They do
not provide an interactive browser session.

## What the application contains

- `DreamAcceptance.Application` starts Phoenix, PubSub, Presence, the test
  support processes, and two Rust services through ordinary OTP child specs.
- `DreamAcceptanceWeb.PageLive` covers LiveView mount, events, PubSub,
  Presence, and code reload behavior.
- `DreamAcceptanceWeb.TokenboardLive` exercises calls between Elixir and the
  linked `dreamvm-tokenboard` crate.
- `DreamAcceptanceWeb.PingChannel` covers a Phoenix Channel join and event
  round trip.
- `DreamAcceptanceWeb.FeatureController` covers JSON encoding and decoding,
  Telemetry, tasks, calendar values, ETS-backed work, and an HTTP 500 path.
- The HTTPS endpoint exercises TLS and HTTP/2 negotiation.

The fixture deliberately omits Ecto, authentication, and external services.
Those are separate application concerns and would make this boundary-focused
test slower and harder to diagnose.

## Assembly shape

`tokenboard.dream.build.toml` links the Rust crate and embeds the Elixir runtime.
The Phoenix application is currently loaded from the production `ebin` trees on
the filesystem. This keeps source iteration quick, but the fixture is not yet a
single-file application bundle. See
[`docs/rust-interop/07-assembly.md`](../docs/rust-interop/07-assembly.md) for the
supported bundle formats and current limitations.

## Add a scenario

When the new behavior belongs in this shared Phoenix fixture:

1. Add the smallest application code under `phoenix_app/lib`.
2. Add a Rust integration-test binary under
   `crates/dreamvm-acceptance/tests`, using the existing harness helpers.
3. Add the binary to the `acceptance` recipe in the workspace `justfile`.
4. Run the focused test with `just acceptance-test TEST_BINARY`.
5. Run `just acceptance` before committing.

Keep pure BEAM compatibility checks differential where possible. Rust interop
tests should cross the public boundary used by an application rather than call
private implementation helpers directly.
