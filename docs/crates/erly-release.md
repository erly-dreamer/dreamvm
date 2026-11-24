# `erly-release`

**Layer:** 2 (OTP release artifacts and project discovery)

## Purpose and ownership

`erly-release` parses OTP release and application configuration files (`.app`, `.appup`, `.relup`, `.boot`, `sys.config`, `vm.args`, and `RELEASES`) and provides optional Mix, rebar3, and Gleam project layout and lockfile discovery (`project`, `tarball`).

## Boundaries

- **In scope:** Pure-Rust parsing and validation of OTP release descriptors, boot scripts, `sys.config` overlays, `vm.args` flags, and `mix.lock` / `rebar.lock` / `manifest.toml` dependency graphs without pulling C grammars.
- **Out of scope:** Executing Mix/rebar3/Gleam builds into embedded DREAM bundles (`dreamvm-build` and `dreamvm-cli`).

## Testing

Real OTP release fixtures and differential oracle tests against OTP `script`, `systools`, and `release_handler`.
