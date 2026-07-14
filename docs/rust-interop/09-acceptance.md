# Running the Rust interop acceptance example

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
The integration harness can print `SKIP` and return success when a required
binary or compiled application tree is absent. A skipped test did not exercise
the behavior.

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

Read the complete output, not only the final exit status. Search for skipped
scenarios with:

```console
just acceptance 2>&1 | tee acceptance.log
rg 'SKIP' acceptance.log
```

No `SKIP` line should be present when using the suite as release validation.

## What is assembled today

The build manifest selects the `elixir` runtime profile and links the
`dreamvm-tokenboard` Rust crate. The acceptance harness then adds OTP, Elixir,
Phoenix dependencies, and `dream_acceptance` from filesystem `ebin` directories
and starts the application through `[boot].start_apps`.

That split is useful for fast source recompilation, but this particular harness
does not package the Phoenix application into the executable. DREAM's Mix,
rebar3, and Gleam producer acceptance tests cover self-contained mixed-language
executables from clean directories. The supervised-counter check also compiles
changed Elixir source and `priv` content over its bundled baseline through the
assembled executable. Phoenix-specific watch and reload behavior, plus
equivalent rebar3 and Gleam development loops, remain tracked in the
[interop issue register](known-issues.md) and
[backlog](../process/backlog.md#1-the-interop-buildout).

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
