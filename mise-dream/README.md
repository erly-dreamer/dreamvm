# mise-dream

`mise` / `asdf` plugin for installing and managing DREAM versions.

DREAM is a Rust BEAM-compatible VM built on erly primitives.

## Status (v0.8 era)

DREAM ships its own multi-call executable (`dreamvm`) and launcher binaries
(`erl`, `erlc`, `escript`, `run_erl`, `to_erl`, `erl_call`, `epmd`, `typer`,
`dialyzer`, `ct_run`, `elixir`, `elixirc`, `iex`, `mix`). The plugin installs
DREAM by building from source inside the repository or using `cargo xtask install`.
A GitHub-releases download path is stubbed in `bin/install` for when pre-built
release tarballs are published.

## Install the plugin

```sh
# From inside the dreamvm workspace:
mise plugin install dream ./mise-dream

# Or from a remote URL (once the repo is public):
mise plugin install dream https://github.com/TODO/dreamvm.git#path:mise-dream
```

## Install DREAM

```sh
# Install the version matching the workspace Cargo.toml:
mise install dream@0.8.0

# Or let mise pick the latest listed version:
mise install dream@latest
```

`mise install` will:

1. Run `cargo build --release -p dreamvm-cli` in the workspace root.
2. Run `cargo xtask install --prefix <staging> --vsn <version>` to produce the FHS tree.
3. Place the result in `~/.local/share/mise/installs/dream/<version>/`.

## Use DREAM

```sh
# Activate for the current shell:
mise use dream@0.8.0

# Verify:
erl --version

# Or run directly:
mise exec dream@0.8.0 -- erl --version
```

## Install layout

After installation the directory at
`~/.local/share/mise/installs/dream/<version>/` contains:

```
bin/
  dreamvm      -- the unified runtime executable
  erl          -- symlink to dreamvm (BEAM-compatible runtime)
  erlc         -- symlink to dreamvm (compiler launcher)
  escript      -- symlink to dreamvm (escript runner)
  run_erl      -- symlink to dreamvm
  to_erl       -- symlink to dreamvm
  erl_call     -- symlink to dreamvm
  epmd         -- external-EPMD compatibility shim
  typer        -- symlink to dreamvm
  dialyzer     -- symlink to dreamvm
  ct_run       -- symlink to dreamvm
  elixir       -- symlink to dreamvm
  elixirc      -- symlink to dreamvm
  iex          -- symlink to dreamvm
  mix          -- symlink to dreamvm
erts-<version>/
  bin/
    erl        -- symlink to ../../bin/erl
    erlc       -- symlink to ../../bin/erlc
    epmd       -- symlink to ../../bin/epmd
releases/
  start_erl.data -- "<erts_vsn> <dream_vsn>"
  <version>/
    OTP_VERSION  -- "29.0.5"
lib/             -- placeholder
```

`mix release` boot scripts resolve `$ROOTDIR` by walking up from `erl`;
this layout makes DREAM act as a drop-in OTP root.

## Prerequisites

- Rust toolchain (`cargo`) in PATH.
- OTP installed at build time (for compiling fixtures or embedding standard
  libraries). Use `mise install erlang@29.0.5` to satisfy this alongside DREAM.

## Multi-call toolchain and erlc stance

DREAM provides multi-call launcher binaries for the full suite of OTP and
Elixir tools (`erl`, `erlc`, `escript`, `run_erl`, `to_erl`, `erl_call`, `epmd`,
`typer`, `dialyzer`, `ct_run`, `elixir`, `elixirc`, `iex`, `mix`). `dreamvm link`
or `cargo xtask install` sets up these links.

When delegating compilation or analysis, DREAM integrates with canonical
ecosystem toolchains while serving as the drop-in runtime. See
`docs/stewardship/ecosystem-citizenship.md` for rationale and
`docs/guides/install.md` for the supported installation workflows.
