# dreamvm-config

Status: ready (Z1 wired the pending consumer: `dreamvm-cli daemon` drives
`resolve` + `seed_app_env` / `seed_sys_config` + `CliOverrides::from_vm_args`
at boot order, and turns the `[dist]` TLS material into a
`dreamvm_distribution::DistTlsConfig`. Release-readiness walk per ADR 0005
clean -- see the bottom-of-doc note.)
Milestone: v0.5 (B2)
Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

DREAM's configuration surface. Two distinct concerns share this crate because
they share the same precedence machinery and CLI wiring:

1. **VM configuration (`dream.toml` -> `VmConfig`).** DREAM's own runtime knobs
   (node name, cookie, scheduler/pool settings, code-path directories,
   logging/crashdump defaults, dist port range). Parsed from `dream.toml`,
   layered with CLI flags and environment variables.
2. **OTP application-environment ingestion.** Turning parsed `sys.config` and
   `.app` resources into env objects and seeding them into the
   application-environment table (`ac_tab`) owned by `dreamvm-application`,
   at boot order, before each `application:start`.

These are deliberately kept separate in semantics even though they live in one
crate: `dream.toml` configures *the VM*; `sys.config` configures *the
applications running on the VM*. Conflating them is a known footgun (a user
expecting `dream.toml` to set `:phoenix` endpoint config would be wrong --
that belongs in `sys.config` / the app's `.app` env).

### Reconciliation with B1: the env get/set surface is B1's, not a B2 BIF set

The original draft of this scope had B2 owning the
`application:get_env/set_env/unset_env/get_all_env/get_key` BIFs as a `#[bif]`
set over `dreamvm-application`'s env table. **B1 subsumed that.** The committed
`application.beam` shim delegates those calls to `application_controller:*`,
and the interpreter intercepts those exports and routes them into
`dreamvm_application::ApplicationController` (the same interception pattern
`ets:*` uses, threaded through `ProcessBifCtx`). So the read/write path already
works end-to-end without a B2 BIF crate, and B2 deliberately defines no env
BIF (doing so would duplicate B1's interception). B2's job at the env table is
*ingestion only*: seed `ac_tab` **through B1's `ApplicationController` API**
(`set_env` / `load`) so a later `application:get_env` -- routed through B1's
interception -- observes the seeded value. The differential coverage for the
env BIFs (the `get_env/3` default path, the `get_key` vs `get_env`
distinction) therefore lives with B1's controller + end-to-end tests, not here.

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
`dreamvm-application` (B1), which also intercepts the
`application_controller:get_env/set_env/...` calls the `application.beam` shim
delegates to (so the get/set BIF surface is B1's interception, not a B2 BIF --
see the reconciliation note above). This crate provides the `sys.config` / `.app`
ingestion that seeds that table at boot, through B1's controller API.

`dream.toml` is DREAM-specific (C BEAM has no equivalent single file; it uses
`vm.args` + `sys.config` + `-args_file`). `dream.toml` is the ergonomic
single-file front door for DREAM-native deployment; `vm.args`/`sys.config`
remain supported for OTP-release compatibility and are parsed here too.

## Scope

- **Cgroup v2 memory-limit detection (#cg-1, v0.6).** `cgroup` module
  (`src/cgroup.rs`) reads `/proc/self/cgroup`, resolves the container's
  cgroup v2 path, reads `memory.max`, and parses the limit. Public API:
  `read_memory_limit() -> Option<MemoryLimit>`,
  `advisory_max_processes(limit) -> u32`,
  `advisory_atom_table_size(limit) -> u64`. The advisory functions scale
  down from OTP defaults (<64 MiB -> 16 384, <256 MiB -> 65 536, <1 GiB
  -> 262 144, otherwise OTP default 1 048 576). Degrades gracefully to
  `None` on any I/O or parse failure. The daemon consumer
  (`apply_cgroup_advisory_defaults` in `dreamvm-cli::daemon_cmd`) applies
  the advisory defaults only when no explicit `+P` flag was supplied.
  OTP 26+ reference: `erts/lib_src/common/erl_misc_utils.c`.

- `dream.toml` parser -> `VmConfig` (via the `toml` crate).
- Precedence resolution, highest wins: CLI flags > environment variables >
  `dream.toml` > built-in defaults. One documented merge order; each field
  resolves independently.
- CLI wiring: `dreamvm-cli` flags map onto `VmConfig` fields via the
  `CliOverrides` seam; this crate owns the flag-to-config mapping so the CLI
  stays a thin shell. `-pa`/`-pz`/`ERL_LIBS` are D1's code-path territory and
  feed `dreamvm-code-server` directly; `dream.toml [code] paths` is the
  file-level rung (`VmConfig::code_paths`) the CLI copies into
  `CodePathSources::dream_toml_paths` so the one resolver sees the full ADR-0010
  order.
- `sys.config` ingestion via `erly-config`: parse the `[{App, [{Key, Val}]}]`
  term file and seed it into `ac_tab` (through B1's `ApplicationController`
  `set_env`) before the corresponding `application:start`. The env values are
  converted from `erly_etf::Term` to DREAM terms via `dreamvm-etf`.
- `.app` env-section ingestion: the `{env, [...]}` key from an application's
  `.app` resource (parsed via `erly-app-resource`) seeds the initial env;
  `sys.config` overrides it; `set_env` overrides both.
- `vm.args` parsing (node name via `-name`/`-sname`, cookie via `-setcookie`,
  generic `-Name Value`) for OTP-release compatibility, projecting into the
  CLI rung of the precedence chain (`CliOverrides::from_vm_args`). `-pa`/`-pz`
  are projected by D1 to code dirs, not re-handled here.
- `[dist]` TLS material (Z1/C5): `tls_cert`/`tls_key`/`tls_ca` PEM paths +
  `tls_verify` (`mutual`/`server`) parse into a `DistTlsParams` on
  `VmConfig::dist.tls`. All-or-nothing + verify-posture validation at parse
  time (loud errors, never a silent fall-back to plaintext). B2 carries this
  as plain data and does **not** construct the transport config -- building a
  `dreamvm_distribution::DistTlsConfig` and calling `DreamNode::with_tls` is
  the daemon's job (the same out-of-domain stance as `[code] paths`).
- `[dist] epmd` (#53): the EPMD daemon `host:port`. Parsed into
  `VmConfig::dist.epmd` (`Option<SocketAddr>`), validated as a socket address at
  parse time. `None` -> the standard `127.0.0.1:4369`. The CLI rung is
  `--epmd-address` (beats the file value). Lets a node register with a private
  EPMD on an ephemeral port so parallel dist clusters (the acceptance harness,
  sibling agents) stop contending for the well-known port.
- `[cluster] seed_nodes` (C9): the node-name list the daemon dials on boot and
  reconnects to on drop, parsed into `VmConfig::cluster.seed_nodes`
  (`Vec<String>`). File-only (a deployment-topology concern, like the code
  paths + TLS material -- no CLI/env rung). The distributed-Elixir / `libcluster`
  static-seed pattern; the BEAM analogue of `-kernel sync_nodes_optional`. B2
  carries the list forward; the daemon does the dialing via
  `DreamNode::dial_seeds`.
- **`${VAR}` substitution in node-name sources (#co-1):** `substitute_env_vars`
  processes `${VAR}` patterns against `std::env` at ingestion time. Applied to
  `DREAM_NODE` in `EnvOverrides::from_env`, `dream.toml [node]` in `resolve()`,
  and `-name`/`-sname` in `CliOverrides::from_vm_args`. Unknown vars stay as
  the literal `${VAR}`. Exported as `dreamvm_config::substitute_env_vars`.
- **`~/.hosts.erlang` parsing (#co-2):** `parse_hosts_erlang(bytes)` parses the
  `file:consult`-style format (quoted/bare atoms, dot-terminated) via
  `erly-erl-term`. `read_hosts_erlang()` searches `[cwd, $HOME]` matching OTP's
  `net_adm:host_file/0` path (OTP also checks `code:root_dir()` which DREAM
  omits). Result cached in `VmConfig::erlang_hosts` at `resolve()` time. The
  BEAM-side `net_adm:host_file/0` is pure Erlang and uses `file:path_consult`;
  it just works once file BIFs are functional. This Rust-level cache serves
  tooling that needs the host list before the interpreter boots.
- **`kernel sync_nodes_*` env key extraction (#co-3):** `SyncNodesConfig`
  carries `optional`, `mandatory`, and `timeout_ms` from the `kernel`
  application env. `extract_kernel_sync_nodes(sys_config)` extracts these from a
  parsed `sys.config` before ETS seeding. `VmConfig::sync_nodes` holds the
  result. The boot-path wait loop (blocking until mandatory nodes connect, or
  aborting if they don't within `timeout_ms`) is deferred to a follow-on chunk
  once Chain A AC is complete; this commit is the read-and-store minimum that
  makes the config queryable.
- `[boot] controller` (v0.5 Phase 2, ADR 0011): which application-controller
  path drives node boot, parsed into `VmConfig::boot.controller` as a
  `BootController` (`Otp` -- the BEAM-faithful default, runs OTP's real
  `application_controller`/`init` via the `.boot`-script executor in
  `dreamvm-code-server::boot.rs`; `Rust` -- runs `dreamvm-application`'s native
  controller, the pure-Rust single-binary substrate). File-only (a
  deployment-time decision, no CLI/env rung). The string is validated at
  `DreamToml::parse` (an unrecognised value is `BadBootController`, never a
  silent fall-back). Default `"otp"`. The daemon threads the resolved value
  through into the boot path; the OTP-interp wiring itself is gated by the
  `otp-interp-boot` Cargo feature on `dreamvm-sched`, so the pure-Rust
  single-binary build can compile it out.
- The env BIF surface and its differential oracle coverage live with B1 (see
  the reconciliation note above) -- B2 owns ingestion, not the get/set BIFs.

## Out of scope

### Out of domain

- **The application-environment table itself + the env get/set BIFs.** Owned
  by `dreamvm-application` (B1): B1 owns the `ac_tab` lifecycle and intercepts
  the `application_controller:get_env/set_env/...` surface. This crate seeds
  the table at boot through B1's controller API but neither owns its lifecycle
  nor defines the get/set BIFs.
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

## Dependencies (v0.5, as built)

- `dreamvm-term` (workspace, layer 4) -- `Term`, `AtomIndex`, `Repr`.
- `dreamvm-atom-table` (workspace, layer 5) -- interning the seeded keys/atoms.
- `dreamvm-etf` (workspace, layer 5) -- `etf_to_dream`: convert
  `erly_etf::Term` config values to DREAM terms before seeding `ac_tab`.
- `dreamvm-application` (workspace, layer 7) -- the `ApplicationController`
  `set_env` / `load` accessor B2 seeds through (same-layer DAG; B2 depends on B1).
- `dreamvm-ets` (workspace, layer 7) -- the shared `EtsRegistry` the controller
  env table lives in (threaded into the seeding calls).
- `erly-config` (workspace) -- `sys.config` (`SysConfig`/`merged_env`) and
  `vm.args` (`VmArgs`) term parsing.
- `erly-app-resource` (workspace) -- `.app` resource (`App`) parsing.
- `erly-etf` / `erly-symbols` (workspace) -- the term/atom types the parsers
  emit.
- `toml` + `serde` (workspace) -- `dream.toml` parse.
- `thiserror` (workspace) -- typed `ConfigError` / `SeedError`.

No `dreamvm-bif-traits` / `dreamvm-bif-macro`: B2 defines no `#[bif]` (the env
get/set surface is B1's interception). No `dreamvm-code-server` /
`dreamvm-logging` dep: B2 only carries the parsed code-path list and a level
string forward; the CLI/boot path (a layer-9/consumer) wires them into the
code-server resolver and `dreamvm_logging::configure`.

## Definition of done

- [x] `dream.toml` -> `VmConfig` parse (`DreamToml::parse`, `serde` +
      `toml`, `deny_unknown_fields` so a typo'd knob is a loud error).
- [x] Precedence resolution CLI > env > file > defaults, documented and tested
      (`resolve`; per-field first-`Some` fold; tests prove each field resolves
      from its own highest source independently).
- [x] CLI flag-to-config mapping wired for `dreamvm-cli` (`CliOverrides` seam;
      `--config`/`--log-level` flags + `dream.toml [code] paths` -> the code
      resolver; integration tests drive the real binary). Z1 added the
      `daemon` consumer (`--name`/`--cookie`/`--log-level` + the boot path).
- [x] `[dist]` TLS material in `dream.toml` (Z1/C5): `tls_cert`/`tls_key`/
      `tls_ca` + `tls_verify` (`mutual`/`server`) parse into `DistTlsParams`
      carried on `VmConfig::dist.tls`. All-or-nothing validation + the
      verify-posture string are checked at `DreamToml::parse` (loud
      `IncompleteTls` / `BadTlsVerify`). B2 stays out of `dreamvm-distribution`
      (the same out-of-domain stance as `[code] paths`): the daemon builds the
      transport `DistTlsConfig` from this plain data. Unit-tested.
- [N/A] `application:get_env/...` BIFs -- subsumed by B1's interception (see the
      reconciliation note above). B2 defines no env BIF.
- [x] `sys.config` + `.app` env ingestion seeding `ac_tab` at boot order
      through B1's API (`seed_sys_config` / `seed_app_env`), with the
      `set_env > sys.config > .app env` precedence; a harness test proves
      `sys.config -> ac_tab -> get_env` (the read routes through B1). Z1's
      `dreamvm-cli daemon` is the production consumer: it reads the
      `--sys-config` / `--boot-app` files and drives the seeders into the
      scheduler's own controller (`Scheduler::application_env_mut`) at boot
      order, before the node idles/serves.
- [x] `vm.args` parsing feeding the precedence chain
      (`CliOverrides::from_vm_args` + `vm_arg_value`) -- the daemon's
      `--vm-args` file and the trailing OTP `erl`-style forward-compat flags
      both project through `from_vm_args` at the CLI rung (explicit flag wins
      via `merge_over`).
- [N/A] Differential oracle entries for the env BIFs -- with B1 (it owns the
      BIF surface and its end-to-end + controller oracle coverage). B2's
      sys.config-seeding equivalence is asserted via the seed-then-`get_env`
      harness test, which exercises B1's real read path.
- [x] `dream.toml` vs `sys.config` distinction documented for users (the
      "What this crate is" footgun note + crate-level rustdoc).
- [x] `[boot] controller = "otp" | "rust"` (v0.5 Phase 2, ADR 0011) parsed into
      `VmConfig::boot.controller` (`BootController`, defaults to `Otp`).
      Validated eagerly at `DreamToml::parse` (`BadBootController` on an
      unknown value); resolve is file-only (no CLI/env rung). Unit-tested.
- [x] `${VAR}` substitution in node-name sources (#co-1). `substitute_env_vars`
      applied at `DREAM_NODE`, `dream.toml [node]`, and `-name`/`-sname` in
      `vm.args`. Unknown vars stay literal. Unit-tested.
- [x] `~/.hosts.erlang` parsing (#co-2). `parse_hosts_erlang` + `read_hosts_erlang`
      in `hosts_erlang.rs`; `VmConfig::erlang_hosts` cached at `resolve()` time.
      Unit-tested. `net_adm:host_file/0` (pure Erlang) works via file BIFs.
- [x] `kernel sync_nodes_*` key extraction (#co-3). `SyncNodesConfig` +
      `extract_kernel_sync_nodes`. `VmConfig::sync_nodes` populated at resolve.
      Boot-path wait loop deferred (see scope). Unit-tested.
- [x] All workspace gates green (fmt, clippy, build, test, check-layers,
      verify-fixtures).
- [x] Scope doc flipped to `Status: ready`; ADR-0005 release-readiness walk
      clean (scope precise, out-of-domain vs deferred distinguished,
      reconciliation with B1 recorded).

## Open questions (resolved in B2)

- *Whether `vm.args` `-pa`/`-pz` should be resolved here or passed straight to
  `dreamvm-code-server`'s path resolver (D1).* **Resolved: resolved there.**
  D1 already projects `vm.args` `-pa`/`-pz` to code dirs and owns the one path
  resolver; B2 does not re-handle them. `dream.toml [code] paths` is the
  file-level rung B2 parses and carries forward into
  `CodePathSources::dream_toml_paths` (ADR-0010 rung 3), so every path source
  lands in one resolver in the documented order:
  `-pa` > `ERL_LIBS` > `dream.toml [code] paths` > `.boot {path}`.
