# DREAM acceptance application

This directory contains `dream_acceptance`, a small Phoenix application used by
DREAM's integration tests. The application exercises LiveView, Channels,
PubSub, Presence, JSON endpoints, TLS, and Rust services linked into a DREAM
executable.

The Rust interop walkthrough is in
[`docs/reference/rust-sdk/acceptance.md`](../docs/reference/rust-sdk/acceptance.md).
That guide also states the complete three-node v0.8 release proposition. The
`tokenboard_rollout` scenario exercises node loss and native process
replacement without splitting that proposition across separate test runs.

## Layout

```text
acceptance/
  phoenix_app/                 Elixir and Phoenix source
    config/                    Compile-time application configuration
    lib/                       Application, endpoint, and UI modules
    mix.exs                    Mix project definition
    mix.lock                   Locked Hex dependencies
  tokenboard.dream.build.toml  Self-contained Tokenboard executable
  tokenboard-v2.dream.build.toml
                               Rule-1.3 rollout executable
  tokenboard-dev.dream.build.toml
                               Filesystem-backed development executable
  tokenboard*.dream.build.lock Committed Cargo lock, one per manifest
```

Each manifest carries its own committed lock named after its stem, and assembly
passes `--locked`, so a manifest without a lock fails before it builds. The
three locks here are currently byte-identical, because these manifests differ
only in their Mix projects and one cargo feature on a path crate — neither
changes the Rust dependency graph. Keep them separate anyway: the naming rule
exists so one directory can hold manifests whose graphs genuinely diverge, as
`examples/ported-nif/` does across its native and Rustler assemblies.

The Rust harness is in
[`crates/dreamvm-acceptance/`](../crates/dreamvm-acceptance/). The
native Tokenboard application components are in
[`examples/tokenboard/`](../examples/tokenboard/).

## Prepare and run it

From the workspace root:

```console
just acceptance-fixtures
just acceptance
```

The first command installs the toolchain pinned by `mise.toml`, fetches the
locked Mix dependencies, checks them for Hex security advisories, and creates
the production `ebin` trees used by source-backed development. The second
builds the Tokenboard executable with the complete Phoenix application and its
dependencies embedded, then runs the acceptance tests from copied executables
without source-tree code paths.

`just acceptance` fails when a required prerequisite is unavailable or a test
reports `SKIP`, `SKIPPED`, or `PENDING`. Bare Cargo test commands remain useful
for contributor workflows and may skip an unavailable external prerequisite,
so do not use them alone as release evidence.

For a shorter edit-test loop, select one integration-test binary:

```console
just acceptance-test tokenboard_native_gen_server
```

That command checks the assembled application. While editing Elixir source,
use the explicit filesystem-backed loop instead:

```console
just acceptance-test-dev tokenboard_native_gen_server
```

The development recipe recompiles `phoenix_app` and places its ebins ahead of
the unbundled development executable. Use the normal `acceptance-test` before
committing assembly or deployment changes.

To check the Phoenix development loop itself, run:

```console
just acceptance-phoenix-reload
```

This prepares a temporary development build with the pinned host toolchain,
starts `mix phx.server` through the assembled Tokenboard executable, edits an
Elixir module and resource, and verifies that the next HTTP request serves both
changes. The server has no host BEAM tools on `PATH`; `Phoenix.CodeReloader`
runs the Mix bundled with DREAM. The pinned Mix home remains available for the
project's installed Hex archive.

To run only the assembled three-node native rollout, run:

```console
just acceptance-tokenboard-rollout
```

This assembles rule-1.2 and rule-1.3 Tokenboard executables, starts a three-node
cluster from the first, kills one node, and restarts that node from the second.
It verifies the changed native behavior, cluster rejoin, and uninterrupted
LiveView and Rust-service state on a survivor.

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

`tokenboard.dream.build.toml` links the Rust crate, compiles the Mix project,
and embeds the complete Phoenix application graph with the Elixir runtime. The
release harness copies that executable into a generated runtime directory and
starts it without `_build` or other source-tree code paths.

The Phoenix producer uses the `mix` installed by `acceptance-fixtures`, which
is pinned through `mise.toml`. Its small wrapper removes DREAM's recursive
language-tool prefix before starting the compiler and bounds the host BEAM
scheduler count. Smaller producer acceptance tests exercise the distribution
executable's bundled Mix; keeping this large clean compilation on the host
toolchain makes the whole-system scenario practical to run.

`tokenboard-dev.dream.build.toml` keeps the faster source-backed workflow
separate. It links the native crate but deliberately leaves the Phoenix graph
on the filesystem. The `acceptance-phoenix-reload` recipe uses this executable
to exercise Phoenix's request-driven development reload. See
[`docs/reference/rust-sdk/assembly.md`](../docs/reference/rust-sdk/assembly.md) for the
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
