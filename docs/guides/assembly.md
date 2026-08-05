# Application assembly

Assembly is how a mixed-language application becomes one file. You describe
what goes in — a runtime profile, some BEAM projects, some Rust crates — and
`dreamvm build` produces a standalone executable containing all of it, with no
loose `.beam` files, no installed Erlang, and no shared libraries to load at
startup.

The runnable version is the
[native-extension example](../../examples/native-extension/), whose manifest is
nine lines.

## The manifest

Assembly is driven by `dream.build.toml` at the project root:

```toml
[runtime]
profile = "otp"

[[beam_projects]]
kind = "rebar3"

[native]
crates = [
  { name = "native-extension-native", path = "native/extension" },
]
```

Three questions, three sections: which standard libraries to bundle, which BEAM
projects to compile, and which Rust crates to link.

## Runtime profiles

`[runtime] profile` selects the standard libraries bundled into the executable:

- `"minimal"` — only the `erlang` application. For pure Erlang logic that needs
  no standard library.
- `"otp"` — the full Erlang/OTP standard library.
- `"elixir"` — Erlang/OTP plus the Elixir standard library.

Choose the smallest one that runs your code; the profile is the bulk of the
binary.

## BEAM projects

Each `[[beam_projects]]` entry integrates a project built by its own tooling.
DREAM invokes that tool and captures the resulting application tree rather than
reimplementing the build:

```toml
[[beam_projects]]
kind = "mix"       # "mix", "rebar3", or "gleam"
```

Dependencies the tool resolves — Hex packages and their transitive closure —
are embedded along with the project. Mix producers get private build and
dependency directories inside the generated workspace, so an assembly does not
silently pick up whatever happens to be sitting in your local `_build`.

Entries take optional keys: `project` for a directory other than the manifest's
own, `tool` to override the executable, and `timeout_seconds` for the deadline
on each command.

## Prebuilt applications

If you maintain a raw BEAM application tree with no build tool, embed it
directly. The path points at a directory containing `ebin`:

```toml
[[applications]]
name = "my_app"
version = "1.0.0"
path = "path/to/my_app"
```

## Native crates

Each entry under `[native] crates` is a Rust crate carrying `#[bif]` or service
registrations. Give it exactly one source — a registry `version`, a `git` URL,
or a local `path`:

```toml
[native]
crates = [
  { name = "my-app-native", path = "native/my_app_native" },
  { name = "vendor-codec", version = "1.3.0", features = ["simd"] },
]
```

`rustler_shim = true` on an entry builds an unmodified Rustler crate against
DREAM's drop-in shim — see [Migrating Rustler NIFs](migrating-nifs.md).

## Building

```console
dreamvm build \
  --manifest dream.build.toml \
  --output build/bin/my_app
```

The build writes `dream.build.lock` beside the manifest, recording resolved
dependencies. Pass `--locked` in CI to require that lock rather than
re-resolving:

```console
dreamvm build \
  --manifest dream.build.toml \
  --locked \
  --output build/bin/my_app
```

The same reasoning as `cargo build --locked`: a build that quietly picks up new
dependency versions is not the build you tested.

## Ejecting

By default the build runs in a self-cleaning cache workspace. `--eject` writes
the generated Cargo workspace somewhere you keep it:

```console
dreamvm build \
  --manifest dream.build.toml \
  --eject build/dreamvm \
  --output build/bin/my_app
```

An ejected workspace builds with ordinary Cargo, on a machine that has no
`dreamvm` CLI and no separate OTP or Elixir installation — the language
runtimes it needs are extracted into it. Use this to check the generated
workspace into source control, or to build on CI infrastructure that only knows
about Rust.

## What you get

The output is one executable: the platform binary, plus the platform-neutral
BEAM bytes of every included application and the selected runtime profile.
Starting it loads that bytecode from memory. There are no loose `.beam` files
to deploy alongside it, no `ERTS` directory, and no NIF shared objects to
locate at load time.

Deployment is therefore copying a file — see [Deployment](deployment.md).

## What to read next

- [Deployment](deployment.md) — running the executable you just built.
- [Elixir with Rust](elixir-with-rust.md),
  [Erlang with Rust](erlang-with-rust.md), and
  [Gleam with Rust](gleam-with-rust.md) — assembly in each language's workflow.
- [The `dreamvm` CLI](dreamvm-cli.md) — the rest of the build command's
  options.
