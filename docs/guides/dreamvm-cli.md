# The `dreamvm` CLI

`dreamvm` is a multi-call executable. It scaffolds projects, assembles them
into standalone binaries, runs long-lived nodes, diagnoses installations, and
stands in for the standard BEAM tools (`erl`, `iex`, `mix`, and the rest) so
an existing workflow keeps working.

This guide covers the commands you reach for most. `dreamvm --help`, and
`--help` on any subcommand, is the complete list; the
[CLI reference](../reference/dreamvm-cli.md) is the long-form version.

| Task | Command |
| --- | --- |
| Call one exported BEAM function | `dreamvm run` |
| Create a project | `dreamvm new` |
| Initialize or inspect `dream.toml` | `dreamvm init`, `dreamvm config` |
| Assemble an executable | `dreamvm build` |
| Start a long-lived node | `dreamvm daemon` |
| Install compatibility command names | `dreamvm link` |
| Open a shell or use a BEAM tool | `dreamvm erl`, `iex`, `mix`, ... |
| Check an installation | `dreamvm doctor` |
| Check native Rust code | `dreamvm lint` |
| Inspect a BEAM file | `dreamvm inspect` |
| Read a crashdump | `dreamvm crashdump` |
| Probe another node | `dreamvm cluster` |

## `dreamvm run`

Call one exported function and print its result in Erlang term syntax. The
quickest way to check that a `.beam` file runs:

```console
dreamvm run factorial.beam factorial:fact/1 20
```

```text
2432902008176640000
```

It loads a `.beam` file directly or resolves a module already on the code path.
Before calling the function, it boots the kernel and its standard I/O servers.
The function and its children can use ordinary calls such as `io:format/2`.

## `dreamvm new`

Scaffold a project. Choose the language explicitly, so the generated tree
follows that ecosystem's normal conventions:

```console
dreamvm new --native sample-service   # Rust only, no BEAM engine
dreamvm new --erlang sample-service   # rebar3 and Rust project
dreamvm new --elixir sample-service   # Mix and Rust project
dreamvm new --gleam  sample-service   # Gleam and Rust project
```

The destination must not exist. Its directory name becomes the package name;
use `--name NAME` when the two should differ. The generated BEAM starters
include a unified `dream.toml` so they can link native Rust `#[bif]` functions,
supported Rustler crates, or registered services and assemble into a single
executable from the start.

Because DREAM's crates are not published yet, the generated `.dreamvm/source`
directory holds the exact SDK sources bundled with your `dreamvm` executable,
and the manifest refers only to paths inside the project. Keep that directory
with the project and treat it as generated code: it is what lets the project
build after being copied away from your checkout.

## `dreamvm build`

Assemble the application described by unified `dream.toml`:

```console
dreamvm build --output build/bin/my_app
```

This compiles the Rust crates, drives each BEAM project's own build tool,
resolves and caches the toolchains it needs, and packages the runtime profile
and bytecode into one executable. `--locked` enforces committed `Cargo.lock`
and BEAM lockfiles (`mix.lock`, `rebar.lock`, `manifest.toml`); `--eject <path>`
writes out the generated Cargo workspace so it can be built elsewhere with
plain Cargo.

See [Application assembly](assembly.md) for the `dream.toml` `[project]`,
`[rust]`, and `[build]` options.

## `dreamvm daemon`

Start a long-lived node. This is the production entry point: it loads
configuration, starts the requested OTP applications, and serves until it is
signalled.

```console
dreamvm daemon --name api@127.0.0.1 --cookie local-dev --start my_app
```

Frequently used options:

| Option | Purpose |
| --- | --- |
| `--config FILE` | Read DREAM configuration. Defaults to `dream.toml` when present. |
| `--name NODE` | Start a distributed node named `name@host`. |
| `--cookie COOKIE` | Set the distribution cookie. |
| `--start APP` | Start an OTP application. Repeat as needed. |
| `--release-root DIR` | Launch from an OTP release tree, with its boot script, config, and node defaults. |
| `--epmd-mode auto\|embedded\|external` | Choose how EPMD is provided. |
| `--healthz-addr HOST:PORT` | Serve `/healthz` and `/readyz` HTTP probes. |
| `--check` | Parse configuration and application metadata without starting the node. |

Arguments after `--` use ordinary Erlang runtime spelling, so a release wrapper
can pass its existing VM arguments through untranslated:

```console
dreamvm daemon -- -name api@127.0.0.1 -setcookie local-dev -config releases/0.1.0/sys
```

The daemon never reads standard input: it boots as `erl -noinput` does, so it
keeps serving when started with input closed or redirected from `/dev/null`.
Pass `--shell` for an interactive Erlang shell, or an explicit `-user`,
`-noshell`, or `-oldshell` after `--` to choose the user process yourself.

After readiness, `SIGTERM` and `SIGINT` begin a graceful shutdown; a second
signal terminates immediately.

## `dreamvm link`

Install entry points that make `dreamvm` answer to the standard BEAM tool
names:

```console
dreamvm link "$HOME/.local/bin"
```

This installs `erl`, `erlc`, `escript`, `ct_run`, `dialyzer`, `typer`,
`elixir`, `elixirc`, `iex`, and `mix` (symlinks, or hard links and copies where
symlinks are unavailable). Invoked under one of those names, `dreamvm` behaves
as that tool while running inside the DREAM VM, letting an existing Mix or
rebar3 workflow run on DREAM without being rewritten.

See the [installation guide](install.md) before putting these on `PATH`.

## `dreamvm doctor`

Check an installation, its environment, and its embedded compatibility report:

```console
dreamvm doctor
dreamvm doctor --compat
dreamvm doctor --compat --json
```

`dreamvm doctor` inspects the runtime embedded in the executable and the local
node prerequisites, and reports what it finds (`--json` formats those checks as
JSON). `dreamvm doctor --compat` prints the pinned OTP, ERTS, Elixir, Gleam, and
Rust toolchain versions, active runtime capabilities, BIF and compatibility
matrix counts, and architectural boundaries (`--compat --json` emits the same
schema as `dreamvm:compat_report/0`). Contributors testing against an external
OTP installation can pass `--mise-toml mise.toml` to validate against the pinned
toolchain.

## `dreamvm lint`

Check native Rust for patterns that compile but behave badly inside a DREAM
process (blocking a scheduler thread, for instance). It complements `rustc` and
Clippy rather than duplicating them, and it does not check general Rust style.

```console
dreamvm lint
dreamvm lint native/my_app/src
dreamvm lint --explain DVM-L001
```

Findings are advisory by default; `--deny-lints` makes them fail the command,
which is what you want in CI.
[Checking native Rust code](../reference/native-lints.md) documents each lint
and why it exists.

## Inspecting and diagnosing

Three commands for looking at artifacts and failures:

- `dreamvm inspect`: read a `.beam` file's chunks, and inspect the native cost
  declarations and Rustler compatibility linked into an executable.
- `dreamvm crashdump`: read a DREAM or OTP crashdump, including the queryable
  CBOR form. See [Observability](observability.md).
- `dreamvm cluster ping PEER`: probe another node over distribution using a
  transient hidden node, without needing a local daemon.

## Configuration

- **`dream.toml`:** the unified configuration file for `[project]` (including
  `code_paths`), `[rust]`, `[build]`, `[vm]`, `[limits]`, `[node]`, `[logging]`,
  `[observability]`, profiles, and target overrides. See
  [Configuring DREAM with `dream.toml`](configuration.md) and the
  [unified `dream.toml` reference](../reference/configuration.md).
- **`ERL_LIBS`:** honoured for OTP-style library discovery.
- **`-pa` / `-pz`:** the usual code-path flags work when invoking the VM.

## What to read next

- [Application assembly](assembly.md): what `dreamvm build` consumes.
- [Deployment](deployment.md): running a node in production.
- [Installation](install.md): building the CLI and putting it on `PATH`.
- [CLI reference](../reference/dreamvm-cli.md): every subcommand and option.
