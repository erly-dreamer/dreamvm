# Install DREAM from a checkout with mise

On Unix, link this local plugin to build the DREAM checkout and run its BEAM
tools with `mise exec`. The plugin provides the version in the checkout's
`Cargo.toml`, currently `0.1.0-dev`.

From the checkout root, review `mise.toml`, then run the following commands.
`mise install` installs the build tools pinned in `mise.toml`. The source
build also needs a C toolchain.

```sh
mise trust
mise install
mise plugins link dream ./mise-dream
mise ls-remote --prerelease dream
mise install dream@0.1.0-dev
mise exec dream@0.1.0-dev -- dreamvm erl --version
```

The final command prints the DREAM emulator version and its compatible OTP
version. Use the version listed by the plugin if your checkout has a different
version. After editing the source, run `mise install --force dream@0.1.0-dev`
to rebuild the installed development version.

## What mise installs

Run `mise where dream@0.1.0-dev` to find the installation. Its `bin/`
contains the `dreamvm` executable, launcher entries for `erl`, `erlc`,
`escript`, `ct_run`, `dialyzer`, `typer`, `elixir`, `elixirc`, `iex`,
`mix`, `run_erl`, `to_erl`, `heart`, and `erl_call`, and the external EPMD
shim. The compiler launcher runs the bundled Erlang compiler on DREAM.

Inside the checkout, mise also activates the pinned Erlang and Elixir build
tools. To select one of DREAM's launchers there, invoke it by its installed
path, for example `"$(mise where dream@0.1.0-dev)/bin/erl" -version`.

The installation also contains an OTP-style release tree. The file
`releases/0.1.0-dev/OTP_VERSION` records the build's OTP pin, `29.1.2`.
See [Production daemons and releases](../docs/guides/build-and-ops/03-production-daemons-and-releases.md)
and [BEAM compatibility](../docs/concepts/beam-compatibility.md) for details.
