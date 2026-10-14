# Application assembly

`dreamvm build` packages BEAM applications and a selected OTP or Elixir runtime
into one executable. The executable runs BEAM application code and linked lexical Rust functions,
including supported Rustler callbacks. Generated BEAM-native machine code
remains an internal capability. For the full manifest contract, see
[Building a mixed application](../reference/rust-sdk/assembly.md).

## Describe the application

Create `dream.build.toml` at the project root:

```toml
[runtime]
profile = "otp"

[[beam_projects]]
kind = "rebar3"
```

`profile` can be `minimal`, `otp`, or `elixir`. A `[[beam_projects]]` entry can
run Mix, rebar3, or Gleam and embed its resolved application graph. To package
an already-built OTP application, point `[[applications]]` at a directory with
`ebin` and optional `priv` content:

```toml
[[applications]]
name = "my_app"
version = "1.0.0"
path = "path/to/my_app"
```

## Build and inspect

```console
dreamvm build --output build/bin/my_app
dreamvm build --locked --output build/bin/my_app
```

The first build creates `dream.build.lock`. The locked form requires the
recorded dependency graph and is the form to use in CI. `--eject DIR` keeps the
generated Cargo workspace for inspection or a separate build host.

The [Phoenix acceptance application](../../acceptance/phoenix_app/) is the
checked BEAM-only assembly path. Its guide explains fixture preparation and
strict acceptance checks. For a Rust application that embeds BEAM code, see
[Embedded rules](../../examples/embedded-rules/).

Add native crate entries to link `#[bif]` registrations or supported Rustler
functions. Rustler wrappers must commit `load_nif/2` for their exact module
version before callbacks run; see [Call Rust from BEAM code](calling-rust-from-beam.md).
The [ported-NIF directory](../../examples/ported-nif/) is a stock OTP oracle,
not a current DREAM assembly example.
