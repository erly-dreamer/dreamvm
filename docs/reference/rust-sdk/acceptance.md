# Rust interop acceptance

Tokenboard is a Phoenix LiveView application backed by native Rust services.
It shows BEAM code and Rust code sharing ordinary OTP protocols: Elixir
supervises native processes, `GenServer.call/2` crosses the language boundary,
Rust calls Elixir through typed imports, and native work uses DREAM's scheduler,
mailboxes, timers, and observability surfaces.

The application source lives in [`acceptance/phoenix_app/`](../../../acceptance/phoenix_app),
whose [README](../../../acceptance/phoenix_app/README.md) is the flagship reference
for running a clustered Phoenix LiveView app on DREAM.
Its Rust services live in
[`examples/tokenboard`](../../../examples/tokenboard), and the executable is
described by
[`acceptance/tokenboard.dream.build.toml`](../../../acceptance/tokenboard.dream.build.toml).

## What the release scenario checks

The v0.8 scenario builds and runs Tokenboard as a three-node Phoenix-and-Rust
application using only public DREAM interfaces. It removes one node, rolls out
an updated Rust component, and checks that unrelated work survives while
ordinary OTP calls, typed Rust-to-BEAM calls, supervision, and observability
keep behaving as documented.

The strict suite includes this as one uninterrupted scenario. It starts three
nodes from an assembled rule-1.2 Tokenboard executable, keeps live work on a
survivor, kills another node, and replaces that process with a separately
assembled rule-1.3 executable. The test checks the changed native behavior,
ordinary OTP calls, a typed Rust-to-BEAM call, build observability, survivor
state, and cross-node PubSub delivery after the replacement rejoins.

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

The native process-rollout scenario builds both application executables and
runs the three-node replacement by itself:

```console
just acceptance-tokenboard-rollout
```

It assembles the rule-1.2 and rule-1.3 variants, starts three nodes from the
first executable, kills one node, and restarts that node from the second. The
test keeps active LiveView and Rust-service state on a survivor while checking
the replacement's native behavior and cluster rejoin.

Useful Tokenboard test binaries are:

| Test binary | What it exercises |
| --- | --- |
| `tokenboard_seams` | NIF-shaped Elixir wrapper dispatching to linked Rust, dirty CPU work, and cooperative cancellation |
| `tokenboard_native_gen_server` | Elixir supervision and ordinary `GenServer.call/2` against a Rust gen server, including restart |
| `tokenboard_native_gen_call` | A scheduler-owned Rust fiber using public `Fiber::call` to await an Elixir gen-server reply or deadline |
| `tokenboard_imports` | A typed inline call from Rust into live Elixir policy and the error for a suspending inline callee |
| `tokenboard_timers` | A timer armed from Rust and an OTP gen-server receive timeout using the VM timer path |
| `tokenboard_observability` | Native process, resource, blocking-pool, code-loading, and assembly information rendered by LiveView |
| `tokenboard_fiber_tier` | A supervised Rust fiber receiving ordinary gen-server calls and resuming after mailbox timeouts |
| `tokenboard_rollout` | Three assembled Tokenboard nodes, abrupt node loss, a rule-1.3 native executable replacement, survivor state, and post-rejoin PubSub delivery |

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

The release manifest selects the `elixir` runtime profile, embeds the Phoenix
application graph, and links the `dreamvm-tokenboard` Rust crate. Its producer
uses the pinned host Mix wrapper for this graph; the smaller producer fixtures
exercise DREAM's self-hosted Mix path. The rollout variant selects the crate's
`rule-v1-3` Cargo feature, producing a second executable with a different
assembly manifest digest and tokenizer behavior. The acceptance cluster starts
both variants without source-tree code paths.

The separate development manifest leaves the Phoenix graph on the filesystem
for fast source recompilation. The Phoenix reload scenario starts the framework
through that assembled executable and verifies request-driven Mix recompilation
after source and resource changes. Its initial temporary build uses the pinned
host toolchain; the running server has no host BEAM executable on `PATH`.

DREAM's Mix, rebar3, and Gleam producer acceptance tests cover smaller
self-contained mixed-language executables and two-revision loose-output
workflows. The supervised-counter example also compiles changed Elixir source
and `priv` content over its bundled baseline through the assembled executable.
The [ported-NIF example](../../../examples/ported-nif) runs one unchanged Elixir
wrapper and shared corpus against stock BEAM with Rustler and an assembled
DREAM-native implementation.

For a smaller example whose Mix application is embedded and run from a clean
directory, see the
[`supervised-counter` example](../../../examples/supervised-counter). For the
complete assembly manifest, see
[Building a mixed Rust and BEAM application](assembly.md).

## Follow the code

Start with these files when adapting the example:

- [`ExTokenize`](../../../acceptance/phoenix_app/lib/ex_tokenize.ex) is an ordinary
  NIF-shaped Elixir wrapper. DREAM intercepts its `load_nif/2` request and
  dispatches the declared functions to linked Rust bodies.
- [`DreamAcceptance.Application`](../../../acceptance/phoenix_app/lib/dream_acceptance/application.ex)
  places Rust services in a normal Elixir supervision tree.
- [`TokenboardLive`](../../../acceptance/phoenix_app/lib/dream_acceptance_web/tokenboard_live.ex)
  calls those services and renders their results.
- [`dreamvm-tokenboard`](../../../examples/tokenboard/native/services/src/lib.rs) contains the
  native functions and service implementations.

The [acceptance README](../../../acceptance/README.md) describes the rest of the
Phoenix fixture and how maintainers extend it.
