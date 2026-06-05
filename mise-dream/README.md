# mise-dream

`mise` / `asdf` plugin for installing and managing DREAM versions.

DREAM is a Rust BEAM-compatible VM built on erly primitives.

## Status (v0.6 era)

Pre-built release tarballs are not yet published.  The plugin installs
DREAM by building from source inside the repository.  A GitHub-releases
download path is stubbed in `bin/install` and will replace the source
build once v0.6 ships a tagged release.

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
mise install dream@0.4.0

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
mise use dream@0.4.0

# Verify:
erl --version

# Or run directly:
mise exec dream@0.4.0 -- erl --version
```

## Install layout

After installation the directory at
`~/.local/share/mise/installs/dream/<version>/` contains:

```
bin/
  erl          -- dreamvm-cli binary (the BEAM-compatible runtime)
  erlc         -- symlink to system erlc (OTP toolchain)
  epmd         -- pass-through shim to system epmd
  escript      -- symlink to system escript (best-effort)
  run_erl      -- symlink to system run_erl (best-effort)
  to_erl       -- symlink to system to_erl (best-effort)
  erl_call     -- symlink to system erl_call (best-effort)
  dialyzer     -- symlink to system dialyzer (best-effort)
erts-<version>/
  bin/
    erl        -- symlink to ../../bin/erl
    erlc       -- symlink to ../../bin/erlc
    epmd       -- symlink to ../../bin/epmd
releases/
  <version>/
    OTP_VERSION  -- "dream-<version>"
lib/             -- placeholder
```

`mix release` boot scripts resolve `$ROOTDIR` by walking up from `erl`;
this layout makes DREAM act as a drop-in OTP root.

## Prerequisites

- Rust toolchain (`cargo`) in PATH.
- OTP installed (for `erlc`, `epmd`, `escript`).  Use
  `mise install erlang@29.0.1` to satisfy this alongside DREAM.

## erlc stance

DREAM does not embed the OTP compiler.  `bin/erlc` is a symlink to the
system `erlc` from the mise-installed OTP.  This is the ecosystem-
citizenship position: DREAM consumes `.beam` files produced by the
canonical toolchains; it is not a compiler.  See
`docs/stewardship/ecosystem-citizenship.md` for rationale.

If `erlc` is not on PATH at install time, the symlink step is skipped
with a warning; add OTP to your PATH and re-run `mise install` to
create it.  See `tools/erlc_shim.sh` for a diagnostic helper.
