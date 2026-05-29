# dreamvm-config

Status: in progress
Milestone: v0.5 (B2)
Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

DREAM's configuration surface. Two distinct concerns share this crate because
they share the same precedence machinery and CLI wiring:

1. **VM configuration (`dream.toml` -> `VmConfig`).** DREAM's own runtime knobs
   (node name, cookie, scheduler/pool settings, TLS material paths, code-path
   directories, logging defaults). Parsed from `dream.toml`, layered with CLI
   flags and environment variables.
2. **OTP application environment.** The `application:get_env/set_env/...` BIFs
   that read and write the application-environment table owned by
   `dreamvm-application`, plus ingestion of `sys.config` (the OTP file that
   seeds per-application env at boot).

These are deliberately kept separate in semantics even though they live in one
crate: `dream.toml` configures *the VM*; `sys.config` configures *the
applications running on the VM*. Conflating them is a known footgun (a user
expecting `dream.toml` to set `:phoenix` endpoint config would be wrong --
that belongs in `sys.config` / the app's `.app` env).

### Design background

OTP's application environment is an ETS store owned by
`application_controller`; `application:get_env/2-3`, `set_env/3-4`,
`unset_env/2-3`, `get_all_env/0-1`, and `get_key/2-3` are thin wrappers over
controller lookups (`lib/kernel/src/application.erl` -- `get_env` resolves
through `application_controller:get_env/2`, falling back to the supplied default
on a missing key; `get_key` reads the static `.app` keys rather than the
mutable env). `sys.config` is read by `init` at boot and merged into each
application's env before `start` (`erts`/`lib/kernel/src/application_controller.erl`
config-merge path). DREAM mirrors this: the env table lives in
`dreamvm-application`, and this crate provides the BIF surface and the
`sys.config` ingestion that seeds it.

`dream.toml` is DREAM-specific (C BEAM has no equivalent single file; it uses
`vm.args` + `sys.config` + `-args_file`). `dream.toml` is the ergonomic
single-file front door for DREAM-native deployment; `vm.args`/`sys.config`
remain supported for OTP-release compatibility and are parsed here too.

## Scope

- `dream.toml` parser -> `VmConfig` (via the `toml` crate).
- Precedence resolution, highest wins: CLI flags > environment variables >
  `dream.toml` > built-in defaults. One documented merge order; each field
  resolves independently.
- CLI wiring: `dreamvm-cli` flags map onto `VmConfig` fields; this crate owns
  the flag-to-config mapping so the CLI stays a thin shell.
- `application:get_env/1,2,3`, `set_env/3,4`, `unset_env/2,3`,
  `get_all_env/0,1`, `get_key/1,2,3` BIFs over `dreamvm-application`'s env
  table. `get_env/3` returns the supplied default on a missing key (matching
  `application.erl`); `get_key` reads static `.app` keys, not the mutable env.
- `sys.config` ingestion via `erly-config`: parse the `[{App, [{Key, Val}]}]`
  term file and seed it into the env table before the corresponding
  `application:start`.
- `.app` env-section ingestion: the `{env, [...]}` key from an application's
  `.app` resource (parsed via `erly-config`) seeds the initial env; `sys.config`
  overrides it; `set_env` overrides both.
- `vm.args` parsing (node name, cookie, `-pa`/`-pz`, generic `-Name Value`) for
  OTP-release compatibility, feeding the same precedence chain.
- Differential oracle entries for the env BIFs, including the `get_env/3`
  default path and the `get_key` vs `get_env` distinction (ADR 0008).

## Out of scope

### Out of domain

- **The application-environment table itself.** Owned by `dreamvm-application`
  (B1); this crate reads/writes it through the BIF surface but does not own its
  lifecycle.
- **Code-path resolution.** `dream.toml [code] paths` is parsed here into
  `VmConfig`, but resolving a module to a `.beam` on disk and the `-pa`/`-pz`/
  `ERL_LIBS` precedence is `dreamvm-code-server`'s job (chunk D1, the new
  code-path ADR). This crate only carries the parsed path list forward.
- **Boot-script interpretation.** `dreamvm-code-server` owns `.boot`/`.script`.

### Deferred (with engineering reason)

- **Live config reload (`config_change/3` callbacks).** Engineering reason:
  OTP's `application:config_change/3` re-runs on a release config swap; the v0.5
  acceptance uses `code:load_file`-style reload (chunk D2), not config-driven
  release upgrades, so there is no exercised path and the callback dispatch
  would be untested dead code.
- **`sys.config` includes (`{config, "other.config"}` chaining).** Engineering
  reason: the acceptance fixture uses a single flat `sys.config`; the include
  resolver adds a file-graph loader with no triggering consumer this milestone
  and cannot be validated against the acceptance test.

## Dependencies (v0.5)

- `dreamvm-term` (workspace, layer 4) -- `Term`, `AtomIndex`.
- `dreamvm-error` (workspace, layer 5) -- `Exception`.
- `dreamvm-application` (workspace, layer 7) -- env-table access (same-layer
  DAG; B2 depends on B1).
- `dreamvm-bif-traits` + `dreamvm-bif-macro` -- `#[bif]` dispatch surface.
- `erly-config` (workspace) -- `sys.config` / `.app` / `vm.args` term parsing.
- `toml` (workspace dep, added in W0) -- `dream.toml` parse.

## Definition of done

- [ ] `dream.toml` -> `VmConfig` parse.
- [ ] Precedence resolution CLI > env > file > defaults, documented and tested.
- [ ] CLI flag-to-config mapping wired for `dreamvm-cli`.
- [ ] `application:get_env/1,2,3`, `set_env/3,4`, `unset_env/2,3`,
      `get_all_env/0,1`, `get_key/1,2,3` BIFs over the shared env table.
- [ ] `sys.config` + `.app` env ingestion seeding the env table at boot order.
- [ ] `vm.args` parsing feeding the precedence chain.
- [ ] Differential oracle entries for the env BIFs (default path + get_key
      distinction).
- [ ] `dream.toml` vs `sys.config` distinction documented for users.
- [ ] All workspace gates green (fmt, clippy, build, test, check-layers).
- [ ] Scope doc flipped to `Status: ready` with the ADR-0005 release-readiness
      walk clean.

## Open questions

- Whether `vm.args` `-pa`/`-pz` should be resolved here or passed straight to
  `dreamvm-code-server`'s path resolver (D1). Lean: parse here, resolve there,
  to keep one path-resolution owner. Confirm against the D1 precedence order in
  the code-path ADR.
