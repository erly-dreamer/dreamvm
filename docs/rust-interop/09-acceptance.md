# Rust interop acceptance

Tokenboard is a Phoenix LiveView application backed by native Rust services.
It shows BEAM code and Rust code sharing ordinary OTP protocols: Elixir
supervises native processes, `GenServer.call/2` crosses the language boundary,
Rust calls Elixir through typed imports, and native work uses DREAM's scheduler,
mailboxes, timers, and observability surfaces.

The application source lives in [`acceptance/phoenix_app/`](../../acceptance/phoenix_app/).
Its Rust services live in
[`dreamvm-tokenboard`](../../crates/dreamvm-tokenboard/), and the executable is
described by
[`acceptance/tokenboard.dream.build.toml`](../../acceptance/tokenboard.dream.build.toml).

## Release proposition

> v0.8 is ready when a developer can build and run Tokenboard as a three-node
> Phoenix-and-Rust application using only public DREAM interfaces, kill any
> node, and roll out an updated Rust component without losing unrelated work,
> while ordinary OTP calls, typed Rust-to-BEAM calls, supervision, and
> observability keep behaving as documented.

This is the release target, not a claim about the current suite. The strict
suite covers the individual Tokenboard seams and broader multi-node behavior,
but it does not yet run node loss and a native-code rollout as one uninterrupted
three-node Tokenboard scenario.

## Prepare the fixture

You need `mise`, the pinned Rust toolchain, and network access for the first
dependency fetch. From the workspace root, run:

```console
just acceptance-fixtures
```

This installs the Erlang, Elixir, and Gleam versions from `mise.toml`, installs
Hex and rebar when needed, fetches and audits the locked Mix dependencies, and
compiles the Phoenix application with `MIX_ENV=prod`. Re-run it after a
toolchain or Mix dependency change. Ordinary source edits are recompiled by the
acceptance recipes themselves.

The fixture command should finish with:

```text
Built acceptance app ebin under acceptance/phoenix_app/_build/
```

If it fails, fix the dependency or toolchain error before running the tests.
Bare Cargo test commands may report a skipped scenario when an external tool or
compiled fixture is absent. The `just acceptance-test` and `just acceptance`
recipes use strict prerequisite handling and also reject `SKIP`, `SKIPPED`, and
`PENDING` output, so incomplete coverage makes either recipe fail.

## Run one Tokenboard scenario

During development, run the smallest relevant test binary:

```console
just acceptance-test tokenboard_native_gen_server
```

The recipe builds a release DREAM distribution binary, uses `dreamvm build` to
link `dreamvm-tokenboard` into an application-specific executable, recompiles
the Phoenix source when necessary, and runs the selected test serially. An
optional second argument filters the Rust test names:

```console
just acceptance-test tokenboard_native_gen_call timeout
```

The Phoenix development-reload scenario has its own focused recipe:

```console
just acceptance-phoenix-reload
```

It starts `mix phx.server` through the assembled development executable,
changes an Elixir module and resource on disk, and checks that the next request
serves the new revision. The server's `PATH` is empty; the pinned Mix home is
provided for the installed Hex archive used by the fixture.

Useful Tokenboard test binaries are:

| Test binary | What it exercises |
| --- | --- |
| `tokenboard_seams` | NIF-shaped Elixir wrapper dispatching to linked Rust, dirty CPU work, and cooperative cancellation |
| `tokenboard_native_gen_server` | Elixir supervision and ordinary `GenServer.call/2` against a Rust gen server, including restart |
| `tokenboard_native_gen_call` | A scheduler-bound native call waiting for an Elixir gen-server reply or deadline |
| `tokenboard_imports` | A typed inline call from Rust into live Elixir policy and the error for a suspending inline callee |
| `tokenboard_timers` | A timer armed from Rust and an OTP gen-server receive timeout using the VM timer path |
| `tokenboard_observability` | Native process, resource, blocking-pool, code-loading, and assembly information rendered by LiveView |
| `tokenboard_fiber_tier` | A supervised Rust fiber receiving ordinary gen-server calls and resuming after mailbox timeouts |

Each test starts a real DREAM daemon and drives `/tokenboard` through HTTPS and
the LiveView WebSocket protocol. There is no browser dependency.

## Run the full acceptance suite

After the focused scenario passes, run:

```console
just acceptance
```

This is broader than Tokenboard. It runs the Phoenix and Tokenboard cases,
multi-node distribution checks, selected DREAM-versus-OTP differentials, and
the ignored integration tests that must run serially. It builds release
artifacts, starts operating-system processes, creates temporary TLS material,
and binds local ports, so it is intentionally separate from `just gate` and
`just preflight`.

The recipe's exit status is the release-validation result. Its strict wrapper
preserves command failures and turns skipped or pending output into a failure;
no separate log search is required. If you run one of the underlying Cargo test
commands directly, read its output because contributor-oriented runs may skip
an unavailable external prerequisite.

## Current assembly

The build manifest selects the `elixir` runtime profile and links the
`dreamvm-tokenboard` Rust crate. The acceptance harness then adds OTP, Elixir,
Phoenix dependencies, and `dream_acceptance` from filesystem `ebin` directories
and starts the application through `[boot].start_apps`.

That split is useful for fast source recompilation, but this particular harness
does not package the Phoenix application into the executable. DREAM's Mix,
rebar3, and Gleam producer acceptance tests cover self-contained mixed-language
executables from clean directories. The supervised-counter check also compiles
changed Elixir source and `priv` content over its bundled baseline through the
assembled executable. The Erlang and Gleam examples cover the equivalent
two-revision loose-output workflows using their external producer tools and the
assembled executable's BEAM commands. The Phoenix reload scenario starts the
framework through the assembled executable and verifies request-driven Mix
recompilation after both source and resource changes. Its initial temporary
build still uses the pinned host toolchain; the server itself has no host BEAM
executable on `PATH`.

For a smaller example whose Mix application is embedded and run from a clean
directory, see the
[`supervised-counter` example](../../examples/supervised-counter/). For the
complete assembly manifest, see
[Building a mixed Rust and BEAM application](07-assembly.md).

## Follow the code

Start with these files when adapting the example:

- [`ExTokenize`](../../acceptance/phoenix_app/lib/ex_tokenize.ex) is an ordinary
  NIF-shaped Elixir wrapper. DREAM intercepts its `load_nif/2` request and
  dispatches the declared functions to linked Rust bodies.
- [`DreamAcceptance.Application`](../../acceptance/phoenix_app/lib/dream_acceptance/application.ex)
  places Rust services in a normal Elixir supervision tree.
- [`TokenboardLive`](../../acceptance/phoenix_app/lib/dream_acceptance_web/tokenboard_live.ex)
  calls those services and renders their results.
- [`dreamvm-tokenboard`](../../crates/dreamvm-tokenboard/src/lib.rs) contains the
  native functions and service implementations.

The [acceptance README](../../acceptance/README.md) describes the rest of the
Phoenix fixture and how maintainers extend it.
