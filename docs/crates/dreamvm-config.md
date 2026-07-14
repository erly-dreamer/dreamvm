# dreamvm-config

Status: ready (Z1 wired the pending consumer: `dreamvm daemon` drives
`resolve` + the env tuple-collectors (`collect_env_tuples_from_sys_config` /
`collect_env_tuples_from_app`) + `CliOverrides::from_vm_args` at boot order, and
turns the `[dist]` TLS material into a `dreamvm_distribution::DistTlsConfig`.
ADR 0012 retired `dreamvm-application`; env seeding now writes
`{{env, App, Key}, Val}` ETS objects (via the boot script) into the `ac_tab`
that the real OTP `application_controller.beam` owns. Release-readiness walk
per ADR 0005 clean -- see the bottom-of-doc note.)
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
   `.app` resources into `{{env, App, Key}, Val}` ETS objects seeded into the
   application-environment table (`ac_tab`) at boot order, before the OTP boot
   script starts each `application:start`. Post-ADR 0012 the real OTP
   `application_controller.beam` runs in the interpreter and owns `ac_tab`
   itself; this crate emits the env as tuples the boot path inserts after the
   controller has created the table (see the ingestion note below).

These are deliberately kept separate in semantics even though they live in one
crate: `dream.toml` configures *the VM*; `sys.config` configures *the
applications running on the VM*. Conflating them is a known footgun (a user
expecting `dream.toml` to set `:phoenix` endpoint config would be wrong --
that belongs in `sys.config` / the app's `.app` env).

### The env get/set surface is the OTP controller's, not a B2 BIF set

An early draft of this scope had B2 owning the
`application:get_env/set_env/unset_env/get_all_env/get_key` BIFs as a `#[bif]`
set. **ADR 0012 (Rust-AC sunset) settled it the other way:** the real OTP
`application_controller.beam` runs directly in the interpreter and manages
`ac_tab` itself, so `application:get_env/...` resolve through the genuine OTP
controller gen_server -- no DREAM-side BIF and no `dreamvm-application` crate.
B2 defines no env BIF. B2's job at the env table is *ingestion only*: emit the
operator's `sys.config` / `.app` env as `{{env, App, Key}, Val}` tuples that the
boot path inserts into `ac_tab` **after** the controller's `init/2` has created
the table, so the controller finds the seeded env on first read. The
differential coverage for the env BIFs (the `get_env/3` default path, the
`get_key` vs `get_env` distinction) lives with the controller's end-to-end
tests, not here.

### Design background

OTP's application environment is an ETS store owned by
`application_controller`; `application:get_env/2-3`, `set_env/3-4`,
`unset_env/2-3`, `get_all_env/0-1`, and `get_key/2-3` are thin wrappers over
controller lookups (`lib/kernel/src/application.erl` -- `get_env` resolves
through `application_controller:get_env/2`, falling back to the supplied default
on a missing key; `get_key` reads the static `.app` keys rather than the
mutable env). `sys.config` is read by `init` at boot and merged into each
application's env before `start` (`lib/kernel/src/application_controller.erl`
config-merge path). DREAM mirrors this with the real OTP
`application_controller.beam` running in the interpreter: it owns `ac_tab` and
intercepts none of the env reads through a DREAM BIF. This crate provides the
`sys.config` / `.app` ingestion that pre-seeds that table at boot, before the
controller's first read.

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
- **`[resilience] max_message_queue_len` (DREAM-only mailbox hard cap).**
  `ResilienceTable` parses it; the resolver normalises `0`/absent -> `None`
  (OFF) and any `N > 0` -> `Some(N)` onto `SchedulerConfig.max_message_queue_len`.
  File rung only (no CLI/env/vm.args analogue -- OTP has no mailbox cap). Default
  OFF keeps the mailbox path byte-for-byte C BEAM; the daemon wires the resolved
  value into the scheduler at boot. Design + OTP citations:
  `docs/design/mailbox-oom-resilience.md`.
- **`[logging]` table -> `LoggingConfig`.** `level`, `ring_capacity`, `format`,
  plus the file target and its rotation:
  - `level` (OTP primary level, default `notice`): CLI `--log-level` >
    `DREAM_LOG_LEVEL` > `[logging] level` > default.
  - `format` (`text` | `json`, default `text`): `DREAM_LOG_FORMAT` >
    `[logging] format` > default (no CLI rung yet).
  - `ring_capacity` (default 1024): file rung or default (a deployment-tuning
    value, no CLI/env knob).
  - `file` (the tracing file target, default `None` = stderr): `DREAM_LOG_FILE`
    (env rung) > `[logging] file` > stderr. The env rung mirrors `DREAM_LOG` /
    `DREAM_LOG_FORMAT` -- an operator routes the VM log to a file without
    touching `dream.toml`.
  - `rotation` (size-based, default OFF = unbounded single file): `[logging]
    max_no_bytes` + `max_no_files` (OTP `logger_std_h` wrap-log knob names).
    File rung only. **Both** must be present and `> 0` to arm; a half-spec or a
    zero in either resolves to OFF (the same zero=unset stance as the
    resilience caps), so a partial config never silently bounds the log. The
    knobs are consumed by `dreamvm-logging`'s rolling-file target; the daemon +
    `dreamvm run` paths pass the resolved `file`/`rotation` to
    `dreamvm_logging::init_with_target`.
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
  term file (with recursive `{config, "..."}` / bare-string include expansion
  via `load_sys_config`) and collect it into `{{env, App, Key}, Val}` tuples
  (`collect_env_tuples_from_sys_config`) the boot path inserts into `ac_tab`
  after the OTP controller has created the table, before the corresponding
  `application:start`. The env values are converted from `erly_etf::Term` to
  DREAM terms via `dreamvm-etf`. The `seed_sys_config` / `seed_app_env`
  direct-ETS-write API is retained for this crate's own unit tests only (it is
  not on the daemon boot path).
- `.app` env-section ingestion: the `{env, [...]}` key from an application's
  `.app` resource (parsed via `erly-app-resource`) via
  `collect_env_tuples_from_app` seeds the initial env; `sys.config` overrides
  it; `set_env` overrides both.
- `vm.args` parsing (node name via `-name`/`-sname`, cookie via `-setcookie`,
  generic `-Name Value`) for OTP-release compatibility, projecting into the
  CLI rung of the precedence chain (`CliOverrides::from_vm_args`). `-pa`/`-pz`
  are projected by D1 to code dirs, not re-handled here.
- `+`-prefixed capacity flags (`+P`/`+Q`/`+S`/`+e`/`+K`/`+stbt`/...) parse via
  `parse_vm_flags` into `VmFlags`; `RECOGNIZED_VM_FLAGS` is the recognition
  ground truth. Numeric flags accept OTP's split and glued forms (`+A 1` and
  `+A1`, `+P 65536` and `+P65536`). `+S` retains its total and
  initially-online halves separately, including omitted halves, zero/default,
  and negative/default-offset forms; the daemon resolves those against host
  parallelism before creating workers. Scheduler-bind flags accept split and
  glued bind-type values (`+sbt u`, `+sbtu`, `+stbt u`, `+stbtu`), preserving
  the existing readback value while DREAM leaves CPU affinity to the host
  runtime. The **filename-encoding flag** `+fnl` / `+fnu[wie]` /
  `+fna[wie]` parses into `VmFlags::filename_encoding` (a `FilenameEncoding`:
  `Latin1` | `Utf8` | `Auto`). OTP glues the encoding letter and the optional
  `w|i|e` warning-mode suffix onto `+fn` (`erl_init.c` `case 'f':` reads
  `argv[i]+3`), so these arrive as one token (e.g. `+fnuw`); the parser
  dispatches on the `+fn` prefix. The base letter decides the encoding the
  daemon installs into `dreamvm-bif-file` (consulted by
  `file:native_name_encoding/0`): `l` -> latin1, `u` -> utf8, `a`/no-flag ->
  locale-auto. **The `w|i|e` warning-mode suffix is parsed (so the flag is
  recognised) but discarded** -- it governs wrongly-coded-name reporting
  (warn/ignore/error), a channel DREAM does not yet surface; the base encoding
  is fully honored. Default (no flag) stays locale-auto = `utf8` on a UTF-8
  Linux locale, so there is no behaviour change (BEAM-compat, ADR 0008). OTP
  refs: `erts/emulator/beam/erl_init.c` (`+fn` parse) +
  `erts/emulator/sys/common/erl_sys_common_misc.c` (auto resolution).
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
  sibling agents) stop contending for the well-known port. With the embedded
  EPMD (below) this is also where the daemon *binds* its self-hosted EPMD.
- `[dist] epmd_mode` (CB-5): whether the daemon self-hosts EPMD. Parsed into
  `VmConfig::dist.epmd_mode` (`EpmdMode` enum: `Auto` | `Embedded` |
  `External`), validated at parse time (an unrecognised value is a loud
  `ConfigError::BadEpmdMode`). Precedence: `--epmd-mode` CLI > `DREAM_EPMD_MODE`
  env > `[dist] epmd_mode` file > default `Auto`. `Auto` mirrors OTP `erl`'s
  first-node-starts-epmd behaviour (embed when no external EPMD answers the
  address, else use it). The daemon (`dreamvm-cli`) owns the embed; this crate
  only resolves the knob. See `docs/crates/dreamvm-cli.md` (## Daemon and node
  lifecycle).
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
  parsed `sys.config`. `resolve()` leaves `VmConfig::sync_nodes` at its default
  (empty) -- the values live in the parsed `sys.config`, not on `VmConfig`, and
  the daemon re-parses the config files and calls `extract_kernel_sync_nodes`
  directly when it drives the boot wait loop. The boot-path wait loop (blocking
  until mandatory nodes connect, or aborting if they don't within `timeout_ms`)
  is the daemon's; this crate provides the read-and-extract minimum.
- The env BIF surface and its differential oracle coverage live with the OTP
  controller (see the get/set-surface note above) -- B2 owns ingestion, not the
  get/set BIFs.

## Out of scope

### Out of domain

- **The application-environment table itself + the env get/set BIFs.** Owned
  by the real OTP `application_controller.beam` running in the interpreter
  (post-ADR 0012): it creates `ac_tab` in `init/2` and serves
  `application:get_env/set_env/...` as the genuine OTP gen_server. This crate
  pre-seeds the table at boot (via tuples the boot path inserts after the
  controller starts) but neither owns its lifecycle nor defines the get/set
  BIFs.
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

(`sys.config` include chaining, formerly deferred here, now ships: the public
`load_sys_config` recursively expands `{config, "other.config"}` and OTP-style
bare-string includes with cycle and depth-limit detection. See the
`sys.config` ingestion scope bullet and `sys_config_include.rs`.)

## Dependencies (v0.5, as built)

- `dreamvm-term` (workspace, layer 4) -- `Term`, `AtomIndex`, `Repr`.
- `dreamvm-atom-table` (workspace, layer 5) -- interning the seeded keys/atoms.
- `dreamvm-etf` (workspace, layer 5) -- `etf_to_dream`: convert
  `erly_etf::Term` config values to DREAM terms before seeding `ac_tab`.
- `dreamvm-ets` (workspace, layer 7) -- the shared `EtsRegistry` used by the
  legacy unit-test seeding helpers (`seed_sys_config` / `seed_app_env`).
- `erly-config` (workspace) -- `sys.config` (`SysConfig`/`merged_env`) and
  `vm.args` (`VmArgs`) term parsing.
- `erly-app-resource` (workspace) -- `.app` resource (`App`) parsing.
- `erly-erl-term` (workspace) -- `file:consult`-style term parsing for
  `~/.hosts.erlang` (`hosts_erlang.rs`) and `sys.config` include expansion
  (`sys_config_include.rs`).
- `erly-etf` / `erly-symbols` (workspace) -- the term/atom types the parsers
  emit.
- `toml` + `serde` (workspace) -- `dream.toml` parse.
- `thiserror` (workspace) -- typed `ConfigError` / `SeedError`.
- `tracing` (workspace) -- structured logging for parse/resolve warnings (e.g.
  unrecognised `vm.args` flags).

ADR 0012 retired `dreamvm-application`; this crate no longer depends on it. No
`dreamvm-bif-traits` / `dreamvm-bif-macro`: B2 defines no `#[bif]` (the env
get/set surface is the OTP controller's). No `dreamvm-code-server` /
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
- [N/A] `application:get_env/...` BIFs -- subsumed by the OTP controller running
      in the interpreter (post-ADR 0012). B2 defines no env BIF.
- [x] `sys.config` + `.app` env ingestion into `ac_tab` at boot order, with the
      `set_env > sys.config > .app env` precedence. The production path collects
      `{{env, App, Key}, Val}` tuples (`collect_env_tuples_from_sys_config` /
      `collect_env_tuples_from_app`) that the daemon emits as boot-script
      `ets:insert(ac_tab, ...)` directives after the OTP
      `application_controller` has created the table. The unit tests assert the
      seeded ETS shape directly through `seed_sys_config` / `seed_app_env` + a
      direct `ac_tab` lookup helper (an internal-shape check, not an end-to-end
      `application:get_env` proof; the live `get_env` read path is the OTP
      controller's and is covered by the acceptance tier). Z1's
      `dreamvm daemon` is the production consumer: it reads the
      `--sys-config` / `--boot-app` files and threads the collected tuples into
      the boot script at boot order, before the node idles/serves.
- [x] `vm.args` parsing feeding the precedence chain
      (`CliOverrides::from_vm_args` + `vm_arg_value`) -- the daemon's
      `--vm-args` file and the trailing OTP `erl`-style forward-compat flags
      both project through `from_vm_args` at the CLI rung (explicit flag wins
      via `merge_over`).
- [N/A] Differential oracle entries for the env BIFs -- with the OTP controller
      (it owns the BIF surface and its end-to-end + acceptance oracle coverage).
      B2's sys.config-seeding correctness is asserted via the direct-ETS-shape
      unit tests over the seeding helpers.
- [x] `dream.toml` vs `sys.config` distinction documented for users (the
      "What this crate is" footgun note + crate-level rustdoc).
- [x] `[boot]` table parsed into `VmConfig::boot` (`start_apps` -> the OTP
      applications to `ensure_all_started` after the `.boot` script; `boot_mode`
      from the `-mode interactive | embedded | minimal` flag). ADR 0012 removed
      the `controller = "otp" | "rust"` knob; the OTP boot path is the canonical
      and only path, so there is no `BootController`. Unit-tested.
- [x] `${VAR}` substitution in node-name sources (#co-1). `substitute_env_vars`
      applied at `DREAM_NODE`, `dream.toml [node]`, and `-name`/`-sname` in
      `vm.args`. Unknown vars stay literal. Unit-tested.
- [x] `~/.hosts.erlang` parsing (#co-2). `parse_hosts_erlang` + `read_hosts_erlang`
      in `hosts_erlang.rs`; `VmConfig::erlang_hosts` cached at `resolve()` time.
      Unit-tested. `net_adm:host_file/0` (pure Erlang) works via file BIFs.
- [x] `kernel sync_nodes_*` key extraction (#co-3). `SyncNodesConfig` +
      `extract_kernel_sync_nodes`. `resolve()` leaves `VmConfig::sync_nodes`
      empty; the daemon re-parses `sys.config` and calls
      `extract_kernel_sync_nodes` directly when driving the boot wait loop (the
      wait loop itself is the daemon's). Unit-tested.
- [x] `sys.config` include chaining (`load_sys_config`): recursive
      `{config, "..."}` and bare-string include expansion with cycle and
      depth-limit detection. Unit-tested.
- [x] All workspace gates green (fmt, clippy, build, test, check-layers,
      verify-fixtures).
- [x] Scope doc flipped to `Status: ready`; ADR-0005 release-readiness walk
      clean (scope precise, out-of-domain vs deferred distinguished, the
      OTP-controller env-surface boundary recorded).

## Performance budget

- **Workload.** Config parsing and resolution run exactly once per VM boot:
  parse `dream.toml`, fold the precedence chain, parse `sys.config` / `.app` /
  `vm.args`, and collect the env tuples. Input sizes are operator-authored
  files (kilobytes), not hot-path data.
- **Budget.** None asserted: this is a one-shot boot-time cost dominated by file
  I/O and `erly-config` term parsing, both off the steady-state execution path.
  A microbenchmark would measure parser cost that belongs to `erly-config`, not
  a DREAM-owned hot loop, so per `docs/stewardship/performance-bar.md` (bars are
  for realistic-N hot paths) this crate carries no perf bar.
- **Benchmarks.** None. The acceptance tier's cold-start timing
  (`dreamvm-acceptance` `g3a_cold_start_under_threshold`) bounds total boot,
  which subsumes config-resolution time end-to-end.

## Test strategy

- **Real fixtures.** This crate parses config formats, not `.beam` bytecode, so
  the spine is real config text rather than `.beam` fixtures: `dream.toml`
  snippets, `sys.config` term files (including multi-file include trees written
  to `tempfile` dirs), `.app` resources, and `vm.args`. Tests parse real bytes
  through `erly-config` / `erly-erl-term` and assert the resolved `VmConfig` /
  seeded ETS shape -- no mocked parsers.
- **Constructed-input unit tests.** DREAM-internal invariants the real configs
  do not exercise: precedence-fold ordering (each field resolves from its own
  highest source), `${VAR}` substitution edge cases, include cycle / depth-limit
  detection, and the `BootMode` / `-mode` / `-args_file` validation paths.
- **Differential tests against C BEAM.** The OTP-format behaviours this crate
  must match (`-mode` value set, `-args_file` usage-error semantics,
  `sys.config` include expansion shape) are validated against the local OTP
  source (`~/github/erlang/otp/`) cited inline in the relevant module docs and
  tests. The env get/set BIF equivalence is the OTP controller's, covered by the
  acceptance tier, not duplicated here.

## Runtime stance

Sync-only. All parsing, precedence resolution, env extraction, and the
include-loader file I/O are synchronous, single-shot boot-time operations. No
async, no tokio dependency, no scheduler interaction. The crate emits plain
data (`VmConfig`, env tuples) the daemon consumes; it performs no network or
long-lived I/O. Inherits the foundation-tier no-tokio posture (ADR 0002).

## Open questions (resolved in B2)

- *Whether `vm.args` `-pa`/`-pz` should be resolved here or passed straight to
  `dreamvm-code-server`'s path resolver (D1).* **Resolved: resolved there.**
  D1 already projects `vm.args` `-pa`/`-pz` to code dirs and owns the one path
  resolver; B2 does not re-handle them. `dream.toml [code] paths` is the
  file-level rung B2 parses and carries forward into
  `CodePathSources::dream_toml_paths` (ADR-0010 rung 3), so every path source
  lands in one resolver in the documented order:
  `-pa` > `ERL_LIBS` > `dream.toml [code] paths` > `.boot {path}`.
