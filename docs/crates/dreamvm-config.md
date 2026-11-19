# dreamvm-config

Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## Purpose

`dreamvm-config` parses and combines configuration used while a VM starts. It
owns two related inputs:

- `dream.toml`, environment variables, CLI overrides, and `vm.args` configure
  the VM itself;
- `sys.config` and `.app` resources provide the initial environment for OTP
  applications running on that VM;
- `PINNED_OTP_VERSION`, `PINNED_ERTS_VERSION`, `pinned_otp_version()`,
  `pinned_erts_version()`, and `compiled_emulator_type()` publish the canonical
  pinned OTP/ERTS release strings and build-type classification shared by CLI
  banners, launcher emulation checks, and break-menu output.

The crate is synchronous and mostly sans-I/O. Callers read `dream.toml` and
pass its text to `DreamToml::parse`. The CLI owns `vm.args` and `sys.config`
file loading, descriptor handling, and include expansion using `erly-config`.
This crate reads the installed `RELEASES` registry, the host file, and cgroup
resource limits.

## VM configuration

`DreamToml::parse` rejects unknown keys, wrong types, incomplete policies, and
invalid values. `EnvOverrides::from_env` does the same for recognized
environment variables. Startup should report an operator typo instead of
quietly using a lower-precedence default.

`resolve` combines each field independently in this order:

1. explicit CLI options and compatible `vm.args` flags;
2. environment variables;
3. `dream.toml`;
4. built-in defaults.

`RELEASE_DISTRIBUTION=none` disables a node name from the environment or file
rung. An explicit CLI node still wins because CLI options are the highest
precedence source.

The current `dream.toml` sections are:

- top-level `node` and `cookie`;
- `[code] paths`;
- `[logging]` level, format, recent-event capacity, file target, and optional
  size-based rotation;
- `[crashdump]` enablement, path, time budget, and output format;
- `[scheduler]` scheduler count, process limit, and ETS-table limit;
- `[resilience]` optional mailbox and signal-queue caps;
- `[dist]` listen-port range, EPMD address and ownership mode, and
  distribution TLS material;
- `[cluster] seed_nodes`;
- `[boot] start_apps`;
- `[health]` listener enablement and bind address;
- `[security] cookie_mode`;
- `[native.verified_against]` wrapper-version metadata.

The file-level process and ETS limits are applied to their runtime registries.
Values outside OTP's process-limit range are rejected. A scheduler count must
be between 1 and 1024. Log rotation requires both positive size and file-count
values; a partial policy is an error.

### Code paths

This crate only carries `[code] paths`. `dreamvm-code-server` owns module
resolution and combines those paths with `-pa`, `-pz`, `ERL_LIBS`, and boot
script paths according to ADR 0010.

### Distribution

`DistConfig` carries resolved settings as plain data. The node/CLI layer owns
listeners, EPMD lifecycle, TLS transport construction, seed dialing, and
reconnect policy.

The environment EPMD address accepts a single raw IPv4 or IPv6 address, with
`ERL_EPMD_PORT` supplying the port independently.

Distribution TLS requires `tls_cert`, `tls_key`, and `tls_ca` together.
`tls_verify` accepts `mutual` or `server`; incomplete material is an error and
never falls back to plaintext.

A sole arity-one `-setcookie` argument remains explicit even when empty.
Duplicate arity-zero/one occurrences retain OTP's fallback behavior. In that
fallback, `-nocookie` selects the literal `nocookie` cookie atom; it does not
select the empty atom. Cookie values from `dream.toml` and the environment
retain the same absence-versus-empty distinction through ordinary precedence.
An empty `~/.erlang.cookie` file remains invalid.

### Resource advisories

`read_memory_limit` reads the smallest finite cgroup v2 memory limit in the
process's visible ancestor hierarchy when available.
`advisory_max_processes` and `advisory_atom_table_size` provide conservative
defaults for small containers. Explicit operator limits win over these
advisories.

## OTP launcher compatibility

The CLI expands nested `-args_file` entries with cycle checks before passing
parsed flags to this crate. `CliOverrides::from_vm_args` projects node name,
cookie, and boot mode onto the CLI precedence rung. When a file contains both `-sname` and `-name`, the first
`-sname` value wins regardless of source order, matching OTP's distribution
mode selection. The selected `NodeNameMode` stays paired with the node through
configuration resolution so the launcher qualifies a bare short name with the
short hostname and a bare long name with that hostname plus the resolver's
domain. An explicit CLI option can be layered over that result with
`CliOverrides::merge_over`.

A source that names a node without choosing a flag form (`dream.toml`'s `node`,
`DREAM_NODE`) leaves the domain unselected, and the resolved name then decides
it before the default applies. This is not a preference: OTP's
`net_kernel:create_hostpart/2` rejects a host part containing a `.` under
`shortnames` outright, so a dotted name has exactly one domain it can run under.
Resolving such a name to short names left `net_kernel:longnames/0` contradicting
the name the node was actually running, and OTP code reads that answer and acts
on it. The converse is not decisive and is left alone: a dotless explicit host
is valid under both domains, and a bare name is qualified from the local
hostname under both, so both keep the short default. Every source that does
select a domain keeps winning, including when it selects the one the name cannot
run under, because reproducing a configuration OTP would also reject beats
silently repairing it. `node_name_contradicts_domain` names that pair so the
launcher can refuse it the way `create_hostpart` does, which is what makes the
reproduction complete rather than a node OTP would never have booted.

`bare_name_host_part` carries the same OTP function's other half, for a name
with no host at all. The short arm needs only a hostname; the long arm needs a
hostname AND a resolver domain, and never falls back to the bare hostname, so a
box whose `resolv.conf` carries `search` but no `domain` gets no long node name
at all. Both halves live here because they are one OTP function, and splitting
them is how the long arm went missing while the short arm was enforced. The
rules stay pure: the launcher supplies the hostname and domain it read from the
system, mirroring OTP's own split between `net_kernel` and `inet_db`.

`parse_vm_flags` recognizes DREAM's supported `+` flags, including split and
glued numeric forms. It retains signed `+S` and `+SDcpu` values so the daemon
can resolve zero and negative counts against host parallelism and normal
schedulers. `+SP` and `+SDPcpu` parse total and online scheduler percentages
(`P`, `P:`, `:P`, `P1:P2`). `+SDio` sets dirty I/O scheduler counts (1..=1024,
default 10). `+P`, `+Q`, `+zdbbl`, `+zdntgc`, and `+SDio` are range-checked
against the pinned OTP implementation rather than clamped to another value.
Startup uses `parse_vm_flags_checked`, so malformed or out-of-range values for
those recognized capacity flags are usage errors, matching OTP; they do not fall
through to a default limit. `+zdntgc` selects zero through 100 000 000 seconds
or `infinity` for node-entry retirement. Its finite/infinity enum remains a
scalar configuration value; runtime composition applies it to the VM's owning
directory without adding a term dependency. The exact `+D` flag carries an
enabled debugger mode to VM startup; absent `+D` leaves the debugger disabled,
as in OTP.

Unrecognized `+` entries are returned to the caller. Normal startup logs
a warning; `DREAM_STRICT_VM_FLAGS=1` turns the first one into a startup error.
`+sbt` and `+stbt` bind normal scheduler threads according to the requested
policy. Safe affinity application and restoration currently support Linux.
`erlang:system_info(scheduler_bind_type)` reports the requested policy and
`scheduler_bindings` reports actual placement. `+sbt` requires support and
topology at startup; `+stbt` tolerates their absence and leaves the VM unbound.

Some recognized compatibility flags are intentionally readback-only:

- `+K` records kernel-poll intent while Tokio continues to use the host's
  readiness backend;
- `+fn` warning modes are parsed, but the warning side channel for undecodable
  filenames is not implemented yet.

The filename warning gap has a durable owner in the repository backlog.

## OTP application environment

The CLI parses `sys.config` through `erly-config` and supplies the resolver for
OTP-style string includes, including embedded archives and inherited
descriptors. Include paths may omit the `.config` suffix. String includes
expand one level; nested string includes are rejected. The top-level empty
configuration `[].` is valid; `[[]].` instead names an empty filename include
and fails startup, matching `application_controller:check_conf_sys/4`.
`collect_env_tuples_from_sys_config` and `collect_env_tuples_from_app` convert
configuration values into the `{{env, App, Key}, Value}` tuples inserted into
`ac_tab` during boot. The CLI adds `-Application Key Value` entries after
these tuples, giving command-line values the OTP precedence over `sys.config`,
which in turn overrides `.app` defaults.

OTP's `application_controller` owns `ac_tab` and serves
`application:get_env`, `set_env`, and related calls. This crate does not define
an alternative application environment or BIF surface.
`kernel.error_logger_format_depth` follows this ordinary path. The OTP
`error_logger` bytecode reads it live; no separate boot extractor or VM scalar
mirror owns that value.

The CLI prepares one ordered application-environment stream from application
resources, configuration files, and command-line values. Kernel startup
consumers select their final values from that same stream before validation.
Registrar selection requires an atom-valued `epmd_module` and then rejects a
simultaneous init argument, matching `net_kernel:epmd_module/0`.

Synchronization settings remain raw environment terms. The original
`kernel_config` child validates and consumes them when the kernel application
starts. This crate provides neither a typed synchronization projection nor a
second wait policy; absence, infinity, malformed lists and linked timer
failures belong to the running OTP application.

OTP's `.hosts.erlang` file is read by the running `net_adm` module; this crate
carries no Rust-side copy.

## Boundaries

This crate does not own:

- code-path search or module loading (`dreamvm-code-server`);
- boot-script interpretation (`dreamvm-code-server`);
- application-controller lifecycle or environment reads/writes (OTP's
  `application_controller`);
- scheduler, ETS, logging, crashdump, distribution, or health-listener
  runtime objects (their owning crates and the composition root).

Live release configuration changes remain deferred. Supporting
`config_change/3` requires release orchestration and an end-to-end OTP
differential; parsing a callback-shaped option here would not provide that
behavior.

Before the public config surface is frozen, audit the fields that are parsed
and carried but do not yet have a complete runtime consumer, starting with
native-wrapper version metadata. Each should either gain a concrete owner or be
removed; accepting a setting that has no effect is not a finished user
experience. OCSP stapling is an OTP per-connection `ssl` option, so it has no
node-wide `dream.toml` knob; see the backlog entry for the ssl-side wiring.

## Dependencies

- `erly-config`, `erly-app-resource`, and `erly-erl-term` parse OTP formats;
- `erly-etf` and `erly-symbols` carry parsed values and canonical atoms;
- `serde`, `toml`, and `thiserror` provide the DREAM file schema and typed
  errors.

No Tokio dependency is used. Parsing and resolution happen once during VM
startup.

## Tests

Tests use real `dream.toml`, `vm.args`, `sys.config`, `.app`, and `RELEASES`
text. Cgroup tests create actual file trees; configuration
include tests belong to the CLI that owns loading. OTP-observable
flag ranges and shapes are checked against the `mise.toml`-pinned OTP source;
application-environment behavior is covered with the real OTP controller in
the higher-level runtime and acceptance suites.
