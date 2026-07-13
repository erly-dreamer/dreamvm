# dreamvm-cli

Status: ready
Milestone: v0.2 (routes through Vm::run_scheduled at C1);
  v0.5 Z1 (daemon node-runner + cluster prober subcommands);
  v0.5 C8/C9 + #53 (daemon cluster mesh: `[cluster] seed_nodes` dial-on-boot +
  periodic reconnect, off-tick inbound TLS handshake, `--epmd-address` /
  `[dist] epmd` knob);
  v0.6 #erl-1 (argv[0]-aware OTP-compat dispatch: `erl`/`iex`/`elixir`/`mix`
  symlinks bypass clap, route to daemon OTP-flag parser);
  v0.6 CB-4a (`erl` shim shell scan uses erlexec positional value skipping
  while preserving `user_sup` exact-arity semantics);
  v0.6 CB-4f (compat launcher flag support classes, recognised unsupported
  flags raise + report);
  v0.6 CB-4c (temp PATH compat symlink harness + self-symlink discovery skip);
  v0.6 #cc-1 (`cluster status`: RPC-based peer query via `erly-rpc-tokio`);
  v0.6 #cc-3 (`doctor`: local health-check battery);
Layer: 9 (see `crates/xtask/src/main.rs::layer_map`; moved from 8 -- post-mortem #7 restructure)

## What this crate is

`dreamvm-cli` is a reusable command library plus the stock `dreamvm` binary.
The binary is a small Rust application with no custom native crates; it delegates
to the same `dreamvm_cli::run` entry point generated application binaries use.
Another Rust application may expose all of these commands, a subset, or its own
interface without changing the VM itself.

Interactive `erl` boot captures the scheduler's typed init-started gate before
boot begins. The CLI arms only that handle, runs `.erlang`, then marks and
drains the same handle before delivering `{init, started}` to parked shell
processes. Completion does not depend on ambient scheduler context, and
non-interactive launchers leave their fresh per-VM gate disarmed.

The command surface includes:

- `run` (v0.1) -- load a `.beam` file (or resolve a module on the code
  path) and call an exported function.
- `inspect` (v0.1) -- debug aid for module structure and IR.
- `crashdump` (v0.5 Z2) -- read a DREAM CBOR crashdump, print as JSON.
- `daemon` (v0.5 Z1) -- run as a long-lived distributed node: the
  node-runner G1 spawns to form a cluster.
- `cluster` (v0.5 Z1, v0.6 #cc-1) -- operator probe: `ping` / `nodes` / `status` against a peer.
- `doctor` (v0.6 #cc-3) -- inspect the selected runtime profile, executable
  provenance, and local node prerequisites. Source-development toolchain checks
  are opt-in.
- `erl` (v0.6) -- discoverable alias for `daemon --shell` that targets the
  interactive Erlang shell. Forces `--shell` on and routes to the daemon
  path; suppresses the default `-user dreamvm_user_io` injection so OTP's
  `user_sup` boots the real `user_drv` / `prim_tty` stack. The REPL is
  fully working (zero-config OTP discovery, pty raw mode, tab completion,
  history incl. `shell_history` persistence, OTP-faithful `q().` ordering,
  banner-clean boot); the six `dream_erl_smoke` tests run un-ignored and
  pin the contract end-to-end. The argv[0]=erl shim defaults to
  shell-unless-suppressed per `user_sup:check_flags/3`, with erlexec-style
  positional skipping for known launcher flags such as `-env`.

In addition, when the binary is invoked under an OTP-shim name
(`erl` plus the Class-A launchers such as `erlc`, `escript`, `elixir`,
`iex`, `mix`, `dialyzer`, `typer`, and `ct_run`, e.g. via a `bin/erl`
symlink), `argv[0]`-aware dispatch bypasses clap. Pure `erl` feeds the
entire argv into the daemon's OTP-flag parser; the launchers prepend their
OTP-compatible fixed flag prefixes and then route through the same
bundle-aware OTP-tool launcher.

This crate is the CLI skin over the `dreamvm` library and the runtime
crates (`dreamvm-sched`, `dreamvm-node`, `dreamvm-config`); it owns the
top-level command surface and the flag-definition + wiring layer. The
canonical config *precedence mapping* and parse live in `dreamvm-config`
(B2). The CLI does, however, own the daemon's runtime *orchestration*:
release-layout precedence resolution, multi-source `.app` / `sys.config`
stacking into the env table, code-path assembly, init-arg layering, the
scheduler/node boot sequence, `.boot` / synthetic-app-start execution, and
the canonical scheduler drive loop. It applies B2's resolved values; it
does not re-derive the precedence rules. A later `run-release` / `migrate`
surface is still future work.

## Scope

- **Library + binary targets:** the crate builds a `dreamvm_cli` library
  (exposing `run()`, `run_with_bundle()`, `register_build_info`, and the
  re-exported application/build-info types) plus a three-line `dreamvm` binary shim over
  `run()`. The lib is the seam a `dreamvm build`-generated bin crate
  delegates to (E1 assembly, ADR 0032). The crate package name stays
  `dreamvm-cli` (ADR 0006); only the `[[bin]] name` is `dreamvm`.

- **`dreamvm run [OPTIONS] <BEAM_OR_MODULE> <MODULE>:<FUNCTION>[/<ARITY>] [ARGS...]`**
  Load a `.beam` file and call the named export. v0.1 success criterion:
  `dreamvm run factorial.beam factorial:fact/1 20` prints
  `2432902008176640000` and exits 0.

  v0.5 D1 (ADR 0010): the first positional may be a `.beam` file path **or a
  bare module name** resolved on the runtime code search path. Options:
  - `--pa <DIR>` (repeatable) -- prepend a code-path dir (BEAM `-pa`,
    `code:add_patha/1`; highest precedence).
  - `--pz <DIR>` (repeatable) -- append a code-path dir (BEAM `-pz`,
    `code:add_pathz/1`; lowest precedence).
  - `ERL_LIBS` env -- each `<lib>/<app>/ebin` joins the path between `-pa`
    and `-pz`, exactly as `erl` resolves it.

  An existing file wins; otherwise the argument's stem is treated as a module
  name and resolved via `code:which/1` semantics (first matching `ebin` on the
  path). Example: `dreamvm run --pa build/ebin myapp myapp:start/0`.

- **`dreamvm inspect <SUBCOMMAND>`**
  Analysis tools over module structure; do not run user code.
  - `inspect chunks <FILE>` -- list IFF chunks.
  - `inspect atoms <FILE>` -- dump the atom table.
  - `inspect ir <FILE> <FUN>/<ARITY>` -- dump DREAM IR for a function.

- **`dreamvm crashdump <FILE>` (v0.5 Z2).** Read a DREAM CBOR crashdump
  and print it as pretty JSON (CBOR -> JSON). The model + writer + reader live
  in `dreamvm-logging::crashdump` (shared with the VM write side); the CLI side
  is the self-contained `crashdump_cmd` module (a `clap::Args` + `run`). Exit 0
  on success, 2 if the file is missing/unreadable, 3 if it is not a usable DREAM
  crashdump (bad magic / unsupported schema version / undecodable). **Z1 owns
  the broader CLI-growth surface** (daemon/node-runner, `cluster` subcommand,
  `dream.toml` loading, banner); Z2 wired only the one-variant + one-match-arm
  seam so the reader works today, and `crashdump_cmd` is structured to be
  absorbed into Z1's command reshape unchanged. See the Z2 subsection in
  `docs/crates/dreamvm-logging.md`. Z1 absorbed the variant into the
  reshaped enum unchanged (the `crashdump_cmd` module is untouched).

- **`dreamvm daemon [OPTIONS] [-- ERL_FLAGS...]` (v0.5 Z1).** The
  long-lived node-runner mode -- the process G1 spawns x3 to form a
  cluster. Lifecycle: resolve `VmConfig` via B2's precedence chain
  (`CLI > env > dream.toml > defaults`); boot a
  `dreamvm-sched::Scheduler` (the VM substrate that owns the
  `ProcessTable` the node routes into and the `ac_tab` the seeders write);
  configure that scheduler's logging backend from the resolved level and ring
  capacity;
  seed `.app` env then `sys.config` into that controller at boot order via
  B2's `seed_app_env` / `seed_sys_config`;
  seed the `erl_prim_loader` loader config (`persistent_term:put(
  erl_prim_loader, {efile, undefined})`) unconditionally after the code path
  is configured, so `erl_prim_loader:get_loader_config/0` answers in every
  boot mode -- this is what the C emulator's pre-`init` `erl_prim_loader`
  start does, and without it a relative `-pa`/`-pz` wedges `code_server`
  boot (`code_server:absname/1` -> `get_cwd/0` -> `get_loader_config/0`
  badarg; GAP-13);
  construct a `DreamNode` from the
  resolved node name + cookie (see cookie fallback below), enabling TLS
  distribution (the C5 `DreamNode::with_tls` seam) when `dream.toml [dist]`
  carries TLS material;
  in standard (non-bypass) mode, self-host EPMD (CB-5; see **## Embedded
  EPMD** below) by binding the erly-owned `erly_epmd_host_tokio::EpmdHost`
  on the resolved EPMD address before registration;
  `listen` (bind dist listener + register with EPMD, at the resolved
  `[dist] epmd` address) when a node name is set; dial the configured
  `[cluster] seed_nodes` on boot; print the banner; run the unified drive loop
  (K1 reductions + dist poll/net-tick + the C8 off-tick inbound accept + the C9
  periodic seed reconnect + the pending-dist-spawn-request/reply flush) until
  SIGTERM/SIGINT; then shut down cleanly
  (`stop_listening` -> EPMD unregister, disconnect peers). The cluster-mesh
  details (seed-dial, off-tick handshake) are the **C8/C9** additions below.
  Options:
  - `--config <FILE>` -- `dream.toml` path (default-discovers `./dream.toml`).
  - `--name <NODE>` / `--cookie <COOKIE>` / `--log-level <LEVEL>` --
    highest-precedence overrides (the explicit CLI rung).
  - `--beam-env <inherit|empty>` selects the VM environment's base. The
    default snapshots the command's host environment once; `empty` is useful
    for deterministic or isolated runs. Repeat `--beam-env-set NAME=VALUE` to
    apply overrides after that base. These affect BEAM `os:*` and child ports,
    never the Rust process environment.
  - `--vm-args <FILE>` -- OTP `vm.args` file (`-args_file`), projected
    through B2's `CliOverrides::from_vm_args`.
  - `--sys-config <FILE>` / `--boot-app <FILE>` (repeatable) -- the env
    seeders' inputs.
  - `--listen-port <PORT>` -- dist listen port (else `dream.toml [dist]
    port_min`, else ephemeral).
  - `--epmd-address <ADDR>` (#53) -- the EPMD daemon `host:port` (else
    `dream.toml [dist] epmd`, else the standard `127.0.0.1:4369`). A bad
    `host:port` is a loud usage error. Pointing a node at a private EPMD on an
    ephemeral port stops parallel test clusters contending for the well-known
    port. In `auto`/`embedded` mode this is also where the daemon *binds* its
    self-hosted EPMD.
  - `--epmd-mode <auto|embedded|external>` (CB-5) -- whether the daemon
    self-hosts EPMD (else `DREAM_EPMD_MODE`, else `dream.toml [dist]
    epmd_mode`, else `auto`). See **## Embedded EPMD** below. An unrecognised
    value is a loud usage error. Ignored when `ERL_DIST_PORT` is set (that
    path bypasses EPMD entirely).
  - `--check` -- resolve config + init logging + print banner, then exit 0
    without binding any socket (the G1 health-check / config-validation
    hook). Validates the same `sys.config` it would launch with.
  - `--shell` -- boot the interactive Erlang shell: suppress the default
    `-user dreamvm_user_io` injection so OTP's `user_sup` brings up the real
    `user_drv` / `prim_tty` stack, and set the `interactive_shell` init_arg.
    The `erl` subcommand is the discoverable alias that forces this on.

    **Shell-mode output discipline (v0.6).** OTP's `erl` prints exactly one
    banner, a blank line, the `Eshell V...` line, and the prompt. Shell mode
    matches that: the daemon's operator-facing progress lines (`dreamvm
    daemon: ...` banners, code-path counts, app-start progress, the
    non-distributed note, halt/shutdown notices, and node-termination
    notices) are demoted to `tracing::info!` by the `daemon_note!` /
    `daemon_enote!` macros in `daemon_cmd.rs`, gated on a process-wide
    shell-mode flag. In shell mode the tracing subscriber's default directive
    is raised to `warn` (not the config-level `notice`/`info`) so those
    info-level lines are suppressed by default; they are recoverable via
    `DREAM_LOG=info`. The one kept DREAM-identifying banner is the shell
    slogan -- `erlang:system_info(system_version)`, "DREAM x.y.z --
    BEAM-compatible VM (OTP-x.y.z compatible)", printed by OTP's
    `user_drv:init_shell/2` exactly as real `erl` prints its `Erlang/OTP
    ...` line. Genuine error and warning paths (no OTP install found,
    handshake failures, sync_nodes timeout, panics) stay loud on stderr in
    both modes. Non-shell daemon mode keeps every line verbatim --
    operators and the integration tests scrape them. Pinned by
    `dream_erl_shell_boot_is_free_of_daemon_chatter` and
    `dream_erl_node_terminated_is_not_printed_in_shell_mode` in
    `tests/dream_erl_smoke.rs`.
  - `--crashdump-format <text|cbor|both>` -- selects how SIGUSR1 / fault-path
    crashdumps are written (resolves into `config.crashdump.format`; consumed
    by `write_crashdump_now`). The `crashdump` subcommand reads a CBOR dump and
    prints it as JSON.
  - `--healthz-addr <ADDR>` -- enable the built-in HTTP health probe on
    `ADDR`. Highest-precedence rung; beats `DREAM_HEALTH_BIND` and
    `dream.toml [health] bind`. See the health-probe note below.

  **Cookie fallback (v0.6).** When no cookie is supplied via `--cookie` /
  `DREAM_COOKIE` / `dream.toml`, the daemon falls back to
  `erly_cookie::read_default()` to read `~/.erlang.cookie` (OTP's
  `auth.erl` two-tier path search: `$HOME/.erlang.cookie`, then the XDG
  path). If neither exists, `erly_cookie::ensure_default()` mints a new
  20-character cookie file at `$HOME/.erlang.cookie`. Using an empty
  string silently breaks distribution with any node that auto-generated its
  cookie; this fallback makes a no-cookie-configured daemon behave exactly
  like OTP's `erl`. Permission checks (`mode & 0o077 == 0`) match OTP's
  `auth.erl::check_cookie_permissions/1`; behaviour on insecure permissions
  is controlled by `[security] cookie_mode` (warn-and-continue for
  `auto_mint` / `warn_if_missing`; hard fail for `fail_if_missing`).

  **Zero-length cookie warning (v0.6).** After all resolution paths, if the
  resolved cookie is the empty string (e.g. explicit `--cookie ""` or
  `cookie_mode = warn_if_missing` with no cookie file), the daemon emits a
  loud `tracing::warn!` that distribution authentication is open. OTP
  `auth.erl::get_cookie/0` never returns empty in normal operation; this
  warning makes the deviation visible to the operator.

  **`init:stop/{0,1}` + `init:reboot/0` intercept (v0.6).** OTP
  supervision trees call `init:stop/1` on max_restarts breaches; the
  `init` intercept in `dreamvm-interp` now handles these. `init:stop(0)` /
  `init:stop()` -> daemon exits with code 0. `init:stop(N)` (N > 0) ->
  daemon exits with code N. `init:reboot/0` -> daemon exits with code 1
  (signal for heart/systemd to restart). Previously these fell through to
  `init.beam`, which tried to contact the (non-existent) `init` gen_server
  and got `noproc`, leaving a silently broken node. `--shutdown-time MS`
  CLI flag accepted and logged; full teardown-deadline enforcement is a
  v0.6 follow-on chunk.

  **Non-zero exit on `NodeTerminated` (v0.6).** When an application crash
  (permanent/transient app master dies) triggers `NodeTerminated`, the
  daemon now exits with code 1 instead of 0. This lets systemd / Docker /
  heart distinguish a clean shutdown from an application crash.

  **Env-var batch (v0.6).** The following OTP / mix-release standard
  environment variables are now wired:

  | Variable              | Effect |
  |-----------------------|--------|
  | `ERL_CRASH_DUMP`      | Crashdump output path (env rung above dream.toml) |
  | `ERL_CRASH_DUMP_SECONDS` | Budget cap (seconds) for crashdump write; `0` skips the dump entirely (OTP semantics). Unset = uncapped. |
  | `ERL_EPMD_ADDRESS`    | EPMD host (composed with `ERL_EPMD_PORT`; env rung) |
  | `ERL_EPMD_PORT`       | EPMD port (composed with `ERL_EPMD_ADDRESS`; env rung) |
  | `ERL_DIST_PORT`       | Fixed dist listen port; takes precedence over `--listen-port` / `port_range`. Full EPMD-bypass is a follow-on chunk; EPMD registration still attempted at v0.6. |
  | `DREAM_LOG_FORMAT`    | `json` -> structured JSON log output (`tracing-subscriber` JSON layer); any other value or unset -> human-readable text (default). |
  | `RELEASE_DISTRIBUTION` | `none` -> non-distributed even if DREAM_NODE set; `name`/`sname` -> preserve node name |
  | `RELEASE_VSN/ROOT/TMP/PROG/COMMAND/NODE` | Forwarded as init_args flags for `init:get_argument/1` readback |

  **`-heart` flag stub (v0.6, additive extension).** Production `mix release`
  scripts pass `-heart` on every boot. DREAM accepts the flag without crashing:
  the flag is filtered out of `init_args` before being stored, so OTP's
  `heart.erl::check_start_heart/0` sees `error` from `init:get_argument(heart)`
  and throws `no_heart` -- the OTP-idiomatic "heart not configured" path
  (`lib/kernel/src/heart.erl`). The external `heart(1)` binary is never spawned.
  A single `tracing::warn!` at startup notifies the operator that auto-restart
  is disabled. Use systemd/Docker restart policies instead until the real
  heart protocol lands (v0.7 target). Reference: `docs/process/backlog.md`
  "Other resilience".

  This is an **additive extension** per
  `docs/stewardship/beam-compatibility.md`: on C BEAM, `check_start_heart/0`
  sees `{ok, [[]]}` and *attempts* to spawn `heart(1)` (which fails with an OS
  error in environments without a real heart binary); DREAM takes the
  `no_heart` branch before any spawn. The observable difference is confined to
  the heart-bootstrap path, which has no `heart(1)` available in either case
  here; pure-BEAM application code does not observe it. When the real heart
  protocol lands (v0.7) this stub is removed and full OTP semantics restored.

  **`HEART_COMMAND` env var (v0.6).** `HEART_COMMAND` is read at daemon
  startup and stored in `VmConfig::heart_command`. The value is logged at
  `info` level so operators can verify it is set correctly. The heart restart
  protocol is not yet implemented; the field is read-and-store only so a
  future implementation can consume it without another env scan. Reference:
  `erts/etc/common/heart.c::HEART_COMMAND_ENV`.

  **Signal handling (v0.6).** Signal handlers are installed after OTP boot
  completes:

  - **SIGUSR1** -- write a CBOR crashdump to `$ERL_CRASH_DUMP` (or
    `erl_crash.dump`) without stopping the VM. Captures the log ring buffer.
    Full process/ETS snapshot is deferred (see *Deferred* below).
  - **SIGUSR2** -- heart keep-alive protocol signal. Logged and ignored
    (`heart(1)` support is a follow-on chunk).
  - **SIGHUP** -- `logrotate postrotate` / `copytruncate` notification.
    Flushes stderr and logs a diagnostic. Full fd reopen deferred (see
    *Deferred* below).

  **Panic hook (v0.6).** `std::panic::set_hook` is installed before the tokio
  runtime starts. On a Rust-level panic the hook logs the panic info to stderr
  and writes a CBOR crashdump (ring buffer only) before the default handler
  aborts the process.

  **OOM hook (v0.6, partial).** `install_oom_hook` in `daemon_cmd.rs` stores
  the crashdump path in a process-global `OnceLock` so the hook body can access
  it without closure captures. When the `oom-hook` Cargo feature is enabled,
  `std::alloc::set_alloc_error_hook` is called to register `oom_hook_fn`; on
  OOM the hook emits an emergency stderr line
  (`"VM aborted: out of memory; layout=size:N align:M"`) and writes a ring-only
  CBOR crashdump before panicking (which triggers the panic hook and then
  `abort()`). On stable Rust (the default), the hook is a no-op because
  `set_alloc_error_hook` is still unstable (`alloc_error_hook` feature, tracking
  issue #51245). Enable the `oom-hook` feature on nightly or once the feature
  stabilises. OTP reference: `erts/emulator/beam/erl_alloc.c::erts_alloc_error`.

  **sd_notify READY=1 / STOPPING=1 (v0.6).** After OTP boot completes (all
  start_apps started), `READY=1` is emitted on `$NOTIFY_SOCKET` (the
  `sd_notify(3)` protocol). On the way down -- before both the teardown drain
  and the signal-shutdown drain -- `STOPPING=1` is emitted so `Type=notify`
  units see the daemon leave the ready state before the process exits. Both are
  no-ops when `NOTIFY_SOCKET` is unset. Required for `Type=notify` systemd
  units and k8s readiness probes via the systemd protocol. Abstract-socket
  `NOTIFY_SOCKET` paths are not yet supported (uncommon in practice).

  **Built-in HTTP health probe (#77, v0.6).** When health is enabled (CLI
  `--healthz-addr <ADDR>`, beating the `DREAM_HEALTH_BIND` env var, beating
  `dream.toml [health]` with `enabled` + `bind` keys), the daemon spawns a
  lightweight HTTP/1.1 server before boot exposing `GET /healthz` (always 200
  once the listener is up -- liveness) and `GET /readyz` (503 until app start
  completes, then 200 -- readiness, gated by a shared `ReadyFlag` flipped after
  start_apps). Any other path is 404. This complements the systemd `sd_notify`
  path for k8s deployments that probe over HTTP rather than the systemd socket.
  Implementation: `health_probe.rs`.

  **sync_nodes boot policy (v0.6).** When `sys.config` carries kernel
  `sync_nodes_mandatory` / `sync_nodes_optional` (+ `sync_nodes_timeout`), the
  daemon -- after binding the dist listener -- polls for the listed nodes
  before continuing boot: mandatory nodes must all connect within the timeout
  (else the boot fails loud), optional nodes are best-effort. This mirrors
  OTP's `kernel_config:sync_nodes/0` + `wait_nodes/2`. `extract_sync_nodes_config`
  reads the policy from the resolved sys.config sources; `wait_sync_nodes`
  drives the 250ms polling loop. (Cross-crate note: the kernel-side
  `sync_nodes` *validation* lives partly in the config layer; the CLI is the
  caller that enforces the boot-time wait.)

  **`error_logger_format_depth` boot wiring (v0.6).** When `sys.config`
  carries kernel `error_logger_format_depth`, the daemon writes the value to
  the target scheduler's `VmSettings` at boot (`extract_format_depth_config` reads it
  from the resolved sys.config sources with the same precedence as
  `extract_sync_nodes_config`). The `error_logger:get_format_depth/0` BIF then reports
  the configured depth -- it applies OTP's `max(10, Depth)` clamp, so an
  integer below 10 reports 10. An absent or non-integer value leaves the OTP
  default `unlimited` (OTP does not `throw` here, unlike the `sync_nodes_*`
  badopt path -- a bogus value degrades to the default rather than failing
  boot). The ingestion half lives in `dreamvm-config::extract_kernel_format_depth`.
  OTP source: `lib/kernel/src/error_logger.erl::get_format_depth/0`.

  **Release-layout auto-discovery (v0.6).** A `mix release` / `rebar3 release`
  tree (`releases/start_erl.data` + `releases/<vsn>/{sys.config,vm.args}` with
  a sibling `lib/`) is discovered automatically when `--sys-config` /
  `--vm-args` are not given explicitly. The release root resolves on a
  three-rung precedence chain: `--release-root <DIR>` > `DREAM_RELEASE_ROOT`
  env var > auto-detect by walking upward from the binary's directory for a
  `releases/` + `lib/` sibling pair. `start_erl.data` is parsed for the active
  release version, then `sys.config` / `vm.args` for that version feed the
  normal config path. `DREAM_RELEASE_ROOT` therefore drives this discovery (not
  merely an `init:get_argument/1` readback). Implementation: `release_layout.rs`.

  **`dream.toml [logging] format` (v0.6).** `format = "json"` selects
  structured JSON output (overridden at the env rung by `DREAM_LOG_FORMAT`).
  `format = "text"` (default) keeps human-readable output. Selector wires the
  `tracing-subscriber` JSON layer that was already compiled in.

  **`-mode` flag live (v0.6).** The `-mode interactive|embedded|minimal`
  flag from `vm.args` or the trailing erl_flags is stored in `InitArgs` and
  reflected by `init:get_argument(mode)` and `init:get_arguments/0`. Prior
  to this, mode was hardcoded to `embedded` regardless of what the operator
  passed. Default remains `embedded` when no `-mode` is supplied.

  **Cluster mesh (C8/C9).** A daemon configured with `[cluster] seed_nodes`
  dials each seed on boot via `DreamNode::dial_seeds` and re-dials any dropped
  seed on a periodic timer in the drive loop (the distributed-Elixir /
  `libcluster` static-seed + reconnect pattern), so three daemons seeding each
  other form a real dist mesh -- not just three EPMD registrations. Each inbound
  connection's handshake (a multi-round-trip TLS handshake included) runs OFF
  the per-tick budget on its own task via the C8 `DreamNode::detach_acceptor` /
  `InboundAcceptor::accept` seam, then folds back into the pool; the prior
  1ms-per-tick accept window could not complete a TLS handshake (the G1 finding
  that left inbound TLS dist links unformed). The drive loop keeps servicing the
  net-tick on its idle timer throughout, so a fully-idle cluster stays connected.
  - Trailing `-- ERL_FLAGS...` -- OTP `erl`-style forward-compat flags a
    release boot script may pass (`-name`, `-sname`, `-setcookie`, `-config`,
    `-pa`, `-pz`, `-proto_dist`, `-boot`, `-mode`, `-noshell`, `-heart`,
    `-s`, `-run`, `-eval`, `+P`, `+Q`, `+S`, `+A`, `+t`, `+zdbbl`, `+Bd`,
    `+Bi`, `+Bc`, `+W`, ...). Recognised knobs feed the precedence chain via
    B2's `vm.args` projection; the rest are accepted-and-ignored so a stock
    boot script does not choke. An explicit `--name`/`--cookie` flag wins over
    a `-name`/`-setcookie` in the trailing flags (`CliOverrides::merge_over`).
    `-heart` is specifically stub-handled (see above): accepted without crash,
    auto-restart disabled, single warning emitted.

  **erl-shim flags (Chain C, v0.6).** The following OTP-compat flags are
  now wired:

  - **`-noshell`** -- stored in `init_args` so `init:get_argument(noshell)`
    answers correctly. The daemon has no interactive shell so it is a
    semantic no-op; it matters for OTP code that tests this flag at startup.
  - **`-s M [F [A1...]]`** / **`-run M [F [A1...]]`** -- after boot (after
    `--start` apps run), call the named MFA via `BootExecutor::run`. `-s`
    passes args as a single list of atoms (`bs2as` convention); `-run` passes
    args as individual binary strings (`bs2ss` convention). Multiple `-s`/
    `-run` flags are executed in source order. Requires the `otp-interp-boot`
    feature; warn-and-skip without it.
  - **`-eval <Expr>`** - accepted, stored in `init_args` (so
    `init:get_argument(eval)` works), and dispatched after boot through
    `BootExecutor::run` as `erl_eval:eval_str/1` when stdlib is on the
    auto-load path. Inline argv expression tokens are escaped before the
    vm.args bridge reparses them, so string literals, backslashes, intra-line
    whitespace, and `#` survive command-line forwarding.

  **VM-capacity flags (`+` prefix, Chain C, v0.6).** Parsed via
  `dreamvm_config::parse_vm_flags` (in `dreamvm-config`); stored as
  `VmFlags`. Unrecognised `+` flags produce a `tracing::warn!`
  (warn-and-continue so operator typos do not kill nodes). Recognised flags
  and their current wiring status:

  | Flag       | Meaning                      | Wired today?                  |
  |------------|------------------------------|-------------------------------|
  | `+P <N>` / `+P<N>` | Max processes        | Yes. Wires `ProcessTable::set_max_processes`. |
  | `+Q <N>` / `+Q<N>` | Max ports            | Logged; port table cap not yet exposed. |
  | `+S <N>` / `+S<N>` | Scheduler count      | Yes. `vm_flags.schedulers` -> `config.scheduler.scheduler_count` -> the non-distributed serve path's N-thread `SchedulerSet` (`drive_scheduler_until_signal`). Default 1. See **Multi-scheduler serving** below. |
  | `+t <N>` / `+t<N>` | Atom table size      | Yes. Wired pre-boot via `extract_atom_table_size` + `AtomTable::new(cap)`. |
  | `+e <N>` / `+e<N>` | Max ETS tables       | Yes. Wires `EtsRegistry::set_max_tables`. |
  | `+A <N>` / `+A<N>` | Async pool size      | Yes. Wires `tokio::Builder::worker_threads` at runtime construction (#cg-2). |
  | `+zdbbl <N>` / `+zdbbl<N>` | Dist buffer busy limit | Yes. Wires `set_dist_buf_busy_limit`. |
  | `+Bd/Bi/Bc` | Break/Ctrl-C mode           | Logged; handler fixed at v0.5. |
  | `+W w/e/i` | Driver warning mode          | Logged; port layer not wired. |
  | `+sbt <Type>` / `+sbt<Type>` / `+stbt <Type>` / `+stbt<Type>` | Scheduler bind type | Parsed for readback; CPU affinity remains host-runtime owned. |

  **Multi-scheduler serving (`+S > 1`, ADR 0014).** The non-distributed
  serve path (`drive_scheduler_until_signal`) builds an N-thread
  `SchedulerSet` over one shared `Arc<Environment>`: a primary OS thread
  (holds the AC + boot fixtures, busy-loops `run_one`) plus N-1 sibling
  threads that run `run_one` and park on `park_for_io` when idle. The
  multi-scheduler IO-serving correctness rules the daemon enforces:

  - **Owner-resident IO drains.** The per-VM `socket_delivery` registry
    and `inet_async` inbox are shared across the N scheduler threads but a
    connection's process lives in exactly one scheduler's table. Each
    scheduler drains only deliveries whose owner resides in its own table
    (`drain_where(|p| table.contains(p))`), leaving the rest queued for the
    owning scheduler -- without this filter a sibling consumes and drops a
    connection's `{ssl,_,_}` / `{inet_async,_}` message and the request
    hangs (`dreamvm-sched::run_loop::drain`).
  - **Residency-coherent routing.** A BEAM `spawn` places the child on the
    spawning scheduler ("local at R6"), but the `pid.id() % N` resolver may
    name a different home. `drain_spawn_intents` publishes each child's REAL
    home into the shared override directory so every scheduler's
    cross-scheduler sends route to where the child lives (instead of
    dropping at the wrong sibling). `try_route_cross_sched` pokes the
    destination's inbox notify so a parked sibling drains the routed signal
    promptly (`dreamvm-process::ProcessTable::set_cross_sched_waker`).
  - **No mid-flight migration; clean sibling teardown.** The daemon
    disables steal-on-idle migration (`set_steal_enabled(false)`): migrating
    a process trapped on `ssl:transport_accept` or blocked on a socket recv
    stalls that connection (the in-flight async I/O does not resume on the
    new home). On shutdown the daemon sets `stop`, pokes every sibling's
    inbox notify, then wake-then-joins them with a 200 ms bound BEFORE the
    tokio runtime is dropped -- so a sibling parked in `park_for_io`'s
    `block_on(tokio::time::sleep)` returns instead of panicking
    (`entry.rs:602` "context being shutdown") when the time driver shuts
    down. A genuinely wedged sibling past the bound is detached (process
    exit reaps it), preserving the never-hang-shutdown posture.

  **Status.** `+S 1/4/32` serve Phoenix WS with 0 errors and 0 panics;
  synchronous pingpong is at parity with C BEAM (~1.0x). Because placement
  is static (no migration), serving work concentrates on the boot
  scheduler, so cross-core PARALLELISM (the `+S32`-vs-`+S32` saturation
  ratio) is the documented post-R6 follow-on -- it needs a migration
  handoff that preserves a process's in-flight async I/O. See
  `docs/process/backlog.md` "Substrate / scheduler readiness" +
  `docs/perf/status.md`.

  **`+A N` wiring detail (#cg-2).** The tokio multi-thread runtime's
  `worker_threads` count must be supplied to the builder before `build()`;
  it cannot be changed after the runtime is live. `extract_async_threads`
  parses the `+A` value from `--vm-args` and inline `erl_flags` before the
  runtime is constructed in `run_inner`. The value is clamped to OTP's [1,
  1024] range (`erl_init.c::sys_init`) and logged at info level. When `+A`
  is absent, tokio picks its own default (one worker per logical CPU).

  **Cgroup v2 memory-limit awareness (#cg-1, v0.6).** At daemon boot,
  `apply_cgroup_advisory_defaults` reads the container's cgroup v2
  `memory.max` (via `dreamvm_config::read_memory_limit`) and applies
  scaled advisory defaults for `max_processes`:

  | Memory limit  | Advisory max_processes |
  |---------------|------------------------|
  | < 64 MiB      | 16 384                 |
  | < 256 MiB     | 65 536                 |
  | < 1 GiB       | 262 144                |
  | >= 1 GiB / no limit | 1 048 576 (OTP default) |

  An explicit `+P N` flag always wins (applied first in
  `configure_vm_flags`; the cgroup step is a no-op when `+P` is present).
  The limit is logged at info level when detected. Degrades gracefully to
  OTP defaults on non-Linux hosts, bare-metal without a memory controller,
  or read-denied containers. OTP 26+ applies the same scaling in
  `erts/lib_src/common/erl_misc_utils.c`.

  **Nested `-args_file` in `vm.args`.** `--vm-args` files may contain
  `-args_file <path>` directives; DREAM recursively loads and splices them
  in source order. Cycle detection via canonical paths; a self-including or
  mutually-including pair is a loud usage error.

  **Command-line `-args_file` expansion (v0.6).** A `-args_file <path>`
  token appearing directly in the trailing `-- ERL_FLAGS` on the command line
  is now expanded before the shell decision and before all init_args recording.
  The file's flags are spliced at the token's position (OTP
  `erlexec.c::initial_argv_massage` semantics: flags before `-args_file`,
  then the file's flags, then flags after). Nested `-args_file` inside the
  referenced file chains via the same recursive reader (with cycle detection).
  A `-noshell` or any other shell-suppressor inside the file correctly
  suppresses the interactive shell -- the gap this closes. Relative paths
  resolve from the process CWD (OTP `erlexec` behaviour). Covered by four
  unit tests: splice order, noshell suppression, nested chaining, missing-file
  error.

  The `daemon` command delivers the node-runner lifecycle, the B2 consumer
  path, TLS-dist wiring, and the cluster pool. OTP application startup
  (`.boot` execution, supervisor trees, `application:start`) runs via the
  G1 acceptance harness over this substrate; see "Deferred" below.

- **argv[0]-aware OTP-compat dispatch (#erl-1, v0.6).** When the binary
  is invoked under an OTP-shim name (`erl`, `iex`, `elixir`, `mix`) via a
  filesystem symlink, argv[0]-aware dispatch routes through the appropriate
  launcher rather than the clap subcommand parser. All OTP-style flags
  (`+B`, `-noshell`, `-pa`, `-run`, `-eval`, `-name`, etc.) are accepted
  without a subcommand prefix.

  Launcher chain:
  - `erl` -- pure pass-through shim (`OTP_SHIM_NAMES`); routes the entire argv
    and this invocation's application bundle to the internal OTP-tool launcher.
  - `erlc` -- dedicated launcher (`erlc_erl_flags`): prepends `-noinput
    -mode minimal -boot no_dot_erlang -s erl_compile compile_cmdline -extra`.
  - `escript` -- dedicated launcher (`escript_erl_flags`): prepends
    `-noshell -boot no_dot_erlang -run escript start -extra`.
  - `ct_run` -- dedicated launcher (`ct_run_erl_flags`, DT-CT-1): assembles
    `-sname ct -s ct_run script_start -s erlang halt <translated flags>` and
    applies the `ct_run.c:281-302` flag-rename pass (`-config` ->
    `-ct_config`, `-decrypt_key`/`-decrypt_file` -> `-ct_*`, `-erl_args` ->
    the `-ct_erl_args` marker that stops translation, `-name`/`-sname` ->
    the node flag, default `-sname ct`). Unlike the other launchers it
    passes NO `-boot no_dot_erlang` and always boots a distributed node
    (`ct_run` mandates dist). CT control flags (`-dir`, `-suite`, `-group`,
    `-logdir`, `-no_auto_compile`, `-pa`, ...) land as ordinary `erl` flags
    so they reach `init:get_arguments/0` where `ct_run:script_start/0`
    reads them. The launcher is GREEN (basename + `dream ct_run`
    subcommand both fire, flag-rename verified by unit tests). The
    OTP-stock-`net_kernel` dist-boot gap (B-DIST) that previously crashed
    CT before it started is RESOLVED -- `ct_run` now boots distributed via
    DREAM's native dist (see **## erl-mode native distribution (B-DIST)**
    below) and `Common Test v1.31` starts. As of 2026-06-14 (cont'd) CT
    boots its **whole framework server tree** on DREAM (B-CT-AC's
    `application_controller` `unset_env` timeout and B-CT-IOLIB's
    `io_lib:format("~4.10.0B",...)` timestamp path are both RESOLVED).
    The remaining CT gate is **not** a launcher gap: it is **B-CT-GL**
    (the boot-MFA process's `group_leader()` is self, not the registered
    `user` io server, so CT's first `io:format` deadlocks) plus the paired
    **B-CT-TRAP** (top-level tail-call BIF trap panics) -- both
    sibling-crate (`dreamvm-sched` boot_executor / `dreamvm-process`
    spawn-GL / `dreamvm-interp`). See `docs/process/backlog.md` §10 for
    repros + OTP-verified oracles. The launcher (`ct_run_erl_flags` +
    flag-rename pass) needs no further work for the MVP.
  - `dialyzer` -- dedicated launcher (`dialyzer_erl_flags`): prepends
    `-noinput -boot no_dot_erlang -run dialyzer plain_cl -extra`.
  - `typer` -- dedicated launcher (`typer_erl_flags`): prepends `-noinput
    -boot no_dot_erlang -run typer start -extra`.
  - `elixir` -- dedicated launcher (`elixir_erl_flags`): prepends `-noshell
    -boot no_dot_erlang -elixir_root <root>/lib -pa <root>/lib/elixir/ebin
    -s elixir start_cli -extra`.
  - `elixirc` -- dedicated launcher (`elixirc_erl_flags`), the batch-compiler
    variant: `elixir +elixirc <args>`, i.e.
    `elixir_erl_flags(["+elixirc"] + user_args)`. Byte-equivalent to the real
    `bin/elixirc` (which `exec`s `elixir +elixirc "$@"`; verified via
    `ELIXIR_CLI_DRY_RUN=1`). Needed so doctests have a compiled `.beam` with
    its `Docs` chunk (an in-memory `.exs` cannot surface `@doc`).
  - `iex`: dedicated launcher (`iex_erl_flags`), the interactive variant
    (`-user elixir +iex`). `--remsh` keeps IEx's local `sync_remote/2`
    callback but defers the `user_drv` handoff until native distribution is
    running. A real-PTY differential compares prompt identity, remote
    evaluation, and history with pinned IEx against the same Elixir target.
    Version coverage also runs through the real Elixir user-shell path.
  - `mix` -- dedicated launcher (`mix_erl_flags`): evaluates the real
    `bin/mix` body, `Mix.CLI.main()`, and forwards user arguments after `--`.
    It deliberately avoids `-S mix`: with the compat directory first on
    `PATH`, that search would select `mix -> dreamvm` and parse the DREAM ELF
    as Elixir source.

  **Help and version contract.** Namespaced commands use conventional
  `dreamvm <tool> --help` spelling and print a checked-in guide without
  starting the VM. Successful namespaced help goes to stdout. Calling
  `dreamvm elixir` or `dreamvm elixirc` without arguments retains the launcher
  contract instead: it prints help to stderr and exits 1, with the invocation
  rewritten to the DREAM command the developer actually ran.

  Namespaced help is DREAM-owned prose over the pinned launcher option models.
  Live checks cover erlc option value slots, the Common Test and TypEr flag
  inventories, and Dialyzer's public parser options. Dialyzer help also includes
  the launcher-level `--shell` switch and `DIALYZER_CONFIG`, while leaving
  parser-internal controls undocumented.

  Compatibility basenames retain the pinned launcher's command shape, stream,
  and exit status, including the awkward cases rather than pretending the tools
  have one shared protocol. Elixir-family help uses concise DREAM descriptions,
  includes inherited options inline, and marks unavailable modes; its parsed
  option names, value slots, and startup defaults stay aligned with the pinned
  launchers.

  | Launcher | Help | Version | Compatibility behavior |
  |----------|------|---------|------------------------|
  | `erl` | no standalone switch | `-version`, stderr, exit 0 | DREAM preserves OTP's process contract but identifies itself and the compatible OTP release rather than claiming to be ERTS. `-help` and `--help` remain emulator arguments. |
  | `erlc` | `-help`, stderr, exit 1 | no standalone switch | `--help` and version-like flags are compiler errors. |
  | `escript` | none | none | Help- or version-like leading arguments leave no script filename and report that error. |
  | `ct_run` | `-help` | no standalone switch | `--help` remains an Erlang emulator argument. |
  | `dialyzer` | `--help` or `-h` | `--version` or `-v` | Forwarded to OTP Dialyzer. |
  | `typer` | `--help` or `-h` | `--version` or `-v` | Forwarded to OTP TypEr. |
  | `elixir` | empty, `--help`, or `-h`, stderr, exit 1 | `--version`, `-v`, or `--short-version` | Standalone options keep Elixir's combination rules. |
  | `elixirc` | empty, `--help`, or `-h`, stderr, exit 1 | `--version` or `-v` | Standalone options keep Elixir's combination rules. |
  | `iex` | `--help` or `-h`, stderr, exit 1 | `--version` or `-v` | Help is recognized only as the first launcher argument. |
  | `mix` | `--help` | `--version` | Mix owns task-specific help after dispatch. |

  `just compat-cli` runs the opt-in differential against the OTP, Elixir, and
  Gleam installations selected by `mise.toml`. Stable diagnostics and
  tool-owned output compare byte-for-byte. Elixir-family help compares its
  parsed command, flag, value-slot, default, stream, and status model instead
  of vendoring upstream descriptions. Runtime-identifying banner lines are
  excluded from Elixir-family version output and `ct_run`; every byte after the
  banner remains exact. `erl -version` instead compares the process contract
  and checks DREAM's runtime identity. The same real-boundary differential
  verifies that non-TTY `erl -help` exits cleanly when stdin is already at EOF;
  `-help` remains an emulator argument, not a fabricated help alias. The Gleam
  check covers only the `export erlang-shipment` producer DREAM uses.

  **`bin/erl` and `bin/iex` symlinks** live at the workspace root
  `bin/` directory (pointing at `../target/debug/dreamvm`) for
  development use.  The `cargo xtask install` path copies them into the
  FHS layout under `~/.local/share/dream/<vsn>/bin/`.

  **CB-4f support-class discovery.** All compat launchers route through the
  internal bundle-aware OTP-tool launcher after their fixed OTP prefix is
  assembled. That entry point validates the expanded pre-`-extra` flag
  stream before boot: supported flags continue, passthrough flags remain
  visible to boot / `init:get_argument/1`, and recognised unsupported OTP
  launcher flags fail with `dream: <tool>: flag '<flag>' not yet supported`.
  Unrecognised flags still pass through to the existing forward-compat
  warn/strict path. When `DREAM_COMPAT_REPORT` names a file, each raised gap
  is appended as a tab-separated record for backlog discovery.

  **CB-4c PATH symlink validation.** Integration coverage now builds a temp
  PATH directory with `erl` / `erlc` / `escript` / `elixir` / `iex` / `mix`
  symlinks to `dreamvm` and invokes the basenames through shell lookup,
  matching the real drop-in layout. OTP root discovery and Elixir root
  discovery scan past DREAM's own compat symlinks so the backing pinned
  installs remain discoverable when DREAM is first on PATH. The `escript`
  launcher also mirrors OTP's C frontend option split: leading pre-script
  options are stripped into `escript:start/1` arguments, and a missing script
  exits before VM boot with OTP's missing-filename diagnostic.

  **Gleam is a build producer, not a launcher.** There is no `dreamvm gleam`
  command. A `[[beam_projects]]` entry with `kind = "gleam"` runs `gleam
  export erlang-shipment` during `dreamvm build`, validates the resulting OTP
  application trees, and embeds them through the same packer used by Mix and
  rebar3 projects. Gleam must be installed for that build step; the assembled
  executable does not need it at runtime. Gleam's development commands remain
  the external tool's concern and may select DREAM through the standard Erlang
  compatibility basenames.

- **erl-mode native distribution (B-DIST, v0.6).** Any `erl`-mode boot
  with `-sname`/`-name` (a bare `dream -sname x`, `dream ct_run`, or any
  `-sname`/`-name` OTP tool) brings up distribution via DREAM's **native**
  Rust path -- the same `SupervisedNetKernelHost`/`DreamNode` acceptor +
  EPMD registration the `daemon --name` path uses -- NOT OTP's stock
  `net_kernel`.

  The wiring lives in two spots in `daemon_cmd.rs`, both keyed off
  "DREAM owns native distribution" (`config.node.is_some()`, which is also
  the `run_node` branch that brings up the native `DreamNode`):

  - `configure_init_args(..., native_dist_owns)` **withholds**
    `-name`/`-sname`/`-proto_dist` from the OTP init args when native dist
    owns the node. OTP's `kernel_sup` runs `erl_distribution:start_link/0`,
    which does `do_start_link([{sname,shortnames},{name,longnames}])` --
    reading `init:get_argument(sname)` then `(name)`. With neither present
    it returns `ignore`, so the `net_sup` tree (and thus `net_kernel`) is
    never started. `net_kernel:init/1` is what reaches
    `prim_inet:open/3`, which DREAM deliberately stubs to
    `{error, eafnosupport}` (a kernel `on_load` stub, since DREAM serves
    sockets natively). Leaving `-sname` in the init args would boot OTP's
    `net_kernel`, hit that stub, fail with `nodistribution`, and crash the
    kernel application before any distributed tool runs. This mirrors
    exactly what `daemon --name` does implicitly -- a clap `--name` flag
    never reaches the BEAM init args. OTP refs:
    `lib/kernel/src/erl_distribution.erl:37-38,110-132`.
  - `run_node` qualifies a bare node name (a short `-sname x` projects
    `config.node = "x"`) into the `name@host` form `DreamNode` requires,
    via `local_hostname_for_node` (reads `/proc/sys/kernel/hostname`, the
    `gethostname(2)` value `inet:gethostname/0` returns, with `$HOSTNAME`
    then `localhost` fallbacks). A name that already carries `@` (the
    `daemon --name dnode@host` path) is left untouched. OTP qualifies a
    short `-sname` name with the local short hostname; the long-name
    `-name` case uses the same hostname (no resolver-driven FQDN is wired
    in the native path -- identical on a domain-less host).

  `erlang:is_alive/0` -> `true`, `node/0` -> the qualified `name@host`,
  and EPMD registration are all answered by the native path
  (`seed_node_alive`/`seed_live_node` + `DreamNode::with_epmd` in
  `run_node`), so the observable boot state matches an OTP distributed
  node. Verified live: `dream -sname x` registers with EPMD
  (`epmd -names` shows the node) and stays alive; `dream ct_run` reaches
  `Common Test v1.31 starting`. A plain `dream -eval` / `dream erlc`
  (no `-sname`) stays non-distributed (`nonode@nohost`) unchanged.

- **`dreamvm cluster <SUBCOMMAND>` (v0.5 Z1, v0.6 #cc-1).** Operator probe
  surface. For `ping` and `nodes`, brings up a transient hidden prober node and
  exercises the real EPMD lookup + dist handshake. For `status`, uses
  `erly-erldist-tokio` + `erly-rpc-tokio::AsyncClient` directly to issue real
  OTP `rpc:call` requests without a local DREAM scheduler (mirrors `erly-code-tokio`).
  - `cluster ping <PEER> [--name <SELF>] [--cookie <C>] [--epmd-address <ADDR>]`
    dials `<PEER>`, then prints `pong` (connected, exit 0) or `pang`
    (unreachable, exit 1).
  - `cluster nodes <PEER> [--name <SELF>] [--cookie <C>] [--epmd-address <ADDR>]`
    dials `<PEER>` and prints the node names the connection enumerates.
  - `cluster status <PEER> [--name <SELF>] [--cookie <C>] [--epmd-address <ADDR>]`
    dials `<PEER>` and queries via `rpc:call`: `erlang:nodes(connected)`,
    `erlang:nodes(hidden)`, `erlang:statistics(uptime)`. Displays
    visible/hidden nodes, mesh counts, uptime. OTP references:
    `net_kernel.erl nodes/1` for node enumeration and `erl_bif_info.c` for
    `statistics(uptime)` (returns `{WallClockMs, _}`).

- **`dreamvm doctor [--mise-toml FILE]` (v0.6 #cc-3).** Inspect the executable
  and its local node prerequisites. Prints `PASS`/`FAIL` plus one direct reason
  for each check and exits non-zero on a real failure.
  - Runtime profile: reports `minimal`, `otp`, or `elixir` from the immutable
    per-executable bundle. OTP and Elixir archives have already passed ZIP,
    path, and ebin-layout validation before the command can run.
  - Runtime overrides: validates explicitly named `DREAM_OTP_ROOT` and
    `DREAM_ELIXIR_ROOT` filesystem trees. When neither is set, the executable's
    selected profile remains authoritative and no external runtime is probed.
  - Build provenance: distinguishes the stock binary from a `dreamvm build`
    output. For assembled executables it checks the stamped profile and ordered
    application identities against the validated bundle, then reports the
    abbreviated manifest and lockfile hashes and application/native counts.
  - EPMD: probes `--epmd-address` (default `127.0.0.1:4369`) and explains the
    embedded-on-boot fallback when no external daemon answers.
  - Cookie file: validates the first file found through the daemon's HOME/XDG
    search. A missing cookie passes because DREAM creates an owner-only file on
    first distributed boot; a malformed or insecure existing file still fails.
  - `/etc/services`: checks the service-name database used by
    `inet:getservbyname/2`.
  - Development toolchain: skipped by default because an embedded or assembled
    executable does not need checkout-local files or external BEAM tools.
    Passing `--mise-toml FILE` explicitly reads its `[tools] erlang` pin and
    checks the `erl` on `PATH`; this is a source-development/build check, not a
    runtime prerequisite.

- **`dreamvm build [--manifest FILE] [--eject DIR] [--target TRIPLE]` (v0.8 E1).** The thin
  native-assembly generator (ADR 0032, `docs/rust-interop/07-assembly.md`).
  Reads a `dream.build.toml` manifest (a required `[runtime] profile`, optional
  ordered `[[beam_projects]]` / `[[applications]]`, and a `[native] crates`
  list),
  refuses `panic = "abort"`, emits a thin bin crate (one `use <crate> as _;`
  link line per entry around `dreamvm_cli::run()`, plus a `Cargo.toml`
  pinning `dreamvm-cli` exact, preserving registry/git entries, and rebasing
  local native paths relative to the generated crate), resolves + commits
  the lockfile, hashes the manifest + lockfile + canonical application archives,
  and stamps the selected runtime profile, ordered application provenance, and
  aggregate bundle identity in `dreamvm:build_info/0` via a generated
  `register_build_info` call. Shells
  out to `cargo build --release --target TRIPLE`; never links cargo. The target
  defaults to Cargo's reported host triple and is always passed explicitly so
  ambient Cargo configuration cannot redirect the artifact. Cargo's structured
  build output supplies the completed executable path, including platform
  suffixes. The chosen target is included in `dreamvm:build_info/0` and
  crashdumps. Because the workspace is
  not published yet, distribution builds embed the DREAM + erly compilation
  sources and extract them under the generated crate's `.dreamvm/source`.
  The relative `dreamvm-cli` dependency makes `--eject` output portable across
  directories and machines. The generated crate isolates itself from ancestor
  Cargo workspaces and patches the exact public `dreamvm-native` package to the
  bundled facade until publication. The bundled workspace lock seeds the first
  assembly; a committed `dream.build.lock` seeds later assemblies. Generated
  application binaries exclude that source bundle and are runtime-only. Each
  application payload packages sorted `ebin/` and optional `priv/` files with
  normalized paths/modes and a per-file SHA-256 index; the generated executable
  serves those files without the source tree or an OTP/Elixir runtime install.
  Payload identity is checked against `ebin/<name>.app`; duplicate names,
  overlapping roots, symlinks, malformed paths, duplicate destinations, index
  mismatches, and per-application or aggregate bounded-size violations fail the
  build or runtime validation. Container normalization does not rewrite
  payload internals such as BEAM compile-info paths; producers must compile
  reproducibly. `minimal` carries neither OTP nor Elixir but may carry
  self-contained application payloads; `otp` carries OTP only; `elixir` carries
  OTP and Elixir. Omitting `[runtime]` is an error. Assembly makes applications
  loadable but does not automatically start them. Exit 2
  for a manifest/usage error, 5 for a build or
  missing-packaging-prerequisite failure. Lives in `build_cmd`. After a
  successful build it runs the E6
  lint warn hook (below) over the named native crates' sources, located via
  `cargo metadata` -- warn-only, best-effort, never fails a build that
  compiled.

  A `[[beam_projects]] kind = "mix"` entry drives the declared project with
  structured `mix deps --all`, dependency-bearing
  `mix deps.get --check-locked`, and `mix compile` invocations under
  `MIX_ENV=prod`; project and tool default to `.` and `mix`, respectively.
  Dependency-bearing projects require a `mix.lock` whose bytes remain
  unchanged while the adapter runs. The adapter discovers `_build/prod/lib`,
  normalizes Mix's top-level `priv` links and consolidated protocol output into
  temporary application roots, sorts them by application identity, and sends
  those roots through the same canonical packer above. It rejects duplicate
  identities, incomplete outputs, native libraries, and executable ports.
  DREAM does not resolve Mix dependencies or acquire Mix/Hex/toolchain objects.

  `kind = "rebar3"` runs `rebar3 compile` under the `default` profile unless a
  different profile is named, then consumes `_build/<profile>/lib`.
  `kind = "gleam"` runs `gleam export erlang-shipment` and consumes
  `build/erlang-shipment`. Both preserve their native lock files, normalize
  top-level `priv` links, sort the complete application graph by `.app`
  identity, and hand the roots to the same packer. Gleam requires
  `manifest.toml`; rebar3 accepts a lock-free project only when compilation
  leaves `rebar.lock` absent.

- **`dreamvm lint [PATH..] [--explain ID] [--list] [--deny-lints]
  [--advisory]` (v0.8 E6).** The Tier-A footgun scanner
  (`docs/rust-interop/13-lints.md`). A syn-based scan over the `.rs` sources
  at the given paths (default `.`; a directory is walked for `*.rs`, skipping
  `target/`/`.git/`/hidden) for the stable `DVM-L0xx` catalog: scope-anchored
  syntactic rules (a blocking call in a fiber closure, a `panic!`/`unwrap` in a
  `Drop` impl, `process::exit` in a native crate, a `*_blocking` twin in an
  `async`/`#[bif]` body, an ambient-clock read in process code, and more).
  Warn-by-default; `--deny-lints` turns findings into errors and exits 1 for
  CI; `--advisory` opts in the allow-by-default lints; `--explain <ID>`
  (accepts `DVM-L001`, `l1`, or a slug) and `--list` are catalog queries that
  never scan. Item-level `#[allow(dreamvm::lNNN)]` (or `dreamvm::all`)
  suppresses. Lints whose sound detection needs type information
  (`DVM-L003/031/040/042/043`, and the reserved B2 footgun `DVM-L050`
  `Vec<u8>`-encoded-as-list) are cataloged with stable IDs + explain pages but
  are Tier-B: NOT emitted by the syntactic scanner, so no weak approximation
  ships. Lives in `lint_cmd` (`catalog.rs` = the IDs + explain pages, `scan.rs`
  = the syn rules).

- **`dreamvm --version`** -- print the compiled-in package version
  and exit 0. Reports `dreamvm 0.0.0` during development; becomes
  `dreamvm 0.1.0` after the v0.1.0 tag lands (chunk C5 per
  `docs/process/plan.md`).
- **`dreamvm --help`** -- print top-level help.

- **Term-literal arg parser** (internal; used by `run` with integer
  positional args). Converts CLI positional args to `dreamvm_term::Term`.
  v0.1 coverage: integers (`20`, `-1`), atoms (`ok`, `'My Atom'`), lists
  (`[1,2,3]`, `[]`), tuples (`{ok,42}`). Binary syntax (`<<...>>`)
  deferred to v0.2.

- **Exit codes:**

  | Code | Meaning |
  |------|---------|
  | 0    | Success; result printed. |
  | 1    | Runtime exception in the called function. |
  | 2    | Usage error: bad args, unknown subcommand, missing file. |
  | 3    | Load error: malformed `.beam`, missing module or export. |
  | 4    | Internal DREAM bug; structured diagnostic on stderr. |

  Exit code 4 is reserved for genuine internal faults. The `EXIT_INTERNAL`
  paths exist (interpreter fault, IR lowering failure, scheduler error) but
  have no stable trigger from normal CLI usage -- hitting one requires a real
  internal bug or a specially-crafted corrupt `.beam`. Operators should treat
  it as "file a bug", not as a routine outcome to script against. See the
  Deferred "exit-code-4 integration test" entry.

- **Error reporting:** human-readable on stderr, prefixed `error:`. This is a
  DREAM CLI convention, not C BEAM's `** exception error:` runtime format --
  the two are emitted by different layers (the CLI front-end vs. the BEAM
  runtime's error_logger), so there is no shape to match. The interpreter-level
  exception *shape* (class + reason) still matches C BEAM; only the CLI's own
  top-level diagnostic line is DREAM-styled. Exit code always reflects the
  error class above.

- **Arg parser:** `clap` (workspace dep). Chosen over argh for its
  nested-subcommand ergonomics.

## Embedded EPMD (CB-5)

The production daemon self-hosts EPMD instead of requiring an external
`epmd` binary. In standard (non-bypass) mode, `run_node` calls
`maybe_embed_epmd` *before* `DreamNode::with_epmd` and interleaves like
so:

1. Resolve the configured EPMD address (`[dist] epmd` / `--epmd-address`,
   else `127.0.0.1:4369`).
2. `maybe_embed_epmd(mode, addr)` decides per the resolved `epmd_mode`
   and, when embedding, binds the erly-owned
   `erly_epmd_host_tokio::EpmdHost` on `addr`, spawns its `serve()` task
   onto the daemon's own multi-thread runtime (held in an `EmbeddedEpmd`
   guard with a one-shot shutdown), and returns the *bound* address.
3. The bound address (the embedded daemon's, or the configured external
   one) is handed to `DreamNode::with_epmd`, so the existing
   `EpmdClient::register` ALIVE2_REQ lifecycle is **unchanged** -- it
   simply registers against the embedded daemon.
4. `DreamNode::listen` registers; outbound seed dials use the same
   address for PORT_PLEASE2 lookups.
5. On shutdown (after the node has closed its dist + EPMD-client
   connections, so the node's unregister-on-conn-close has fired), the
   `EmbeddedEpmd` guard's `shutdown()` signals the serve loop and awaits
   the task, releasing the port.

The embedded daemon speaks the real EPMD protocol (ALIVE2 /
PORT_PLEASE2 / NAMES) and honours EPMD's unregister-on-connection-close
semantics (`epmd_srv.c:615-635`), so a DREAM node with embedded EPMD is
discoverable by OTP nodes and DREAM nodes exactly as via C `epmd`. This
is the same `EpmdHost` the `dreamvm-test-epmd` harness runs in-process
(it predates this and proved the binding/serving/shutdown shape); the
daemon drives it on its existing runtime rather than a dedicated thread.

### Toggle and default semantics

`--epmd-mode auto|embedded|external` (precedence: CLI > `DREAM_EPMD_MODE`
env > `[dist] epmd_mode` file > built-in default). **The default is
`auto`**, which mirrors OTP `erl`'s first-node-starts-epmd behaviour
(`erlexec.c` spawns `epmd -daemon` on the first node when none is
running):

- **`auto`** (default) -- probe the configured EPMD address with a short
  TCP connect. If an external EPMD answers, register against it; else
  bind the in-process daemon. A bind race (an external epmd appears
  between the probe and the bind) falls back to the external daemon
  rather than failing.
- **`embedded`** -- always bind the in-process daemon. A bind failure
  (e.g. the port is already taken by a real `epmd`) is a hard startup
  error.
- **`external`** -- never embed; require an external EPMD at the address
  (the historical pre-embed contract). With no external epmd running the
  daemon fails to boot at `DreamNode::listen` rather than silently
  embedding one.

The `ERL_DIST_PORT` bypass path skips EPMD entirely and ignores this
knob -- there is no EPMD in that path to embed or reach. `dreamvm doctor`
reports "external reachable, or DREAM embeds its own on boot" rather than
FAILing on an unreachable external epmd, since a fresh DREAM node no
longer needs one.

Test coverage: `crates/dreamvm-cli/tests/embedded_epmd.rs` boots the
real daemon binary with no external epmd and asserts discoverability over
the real wire (`erly_epmd_tokio::EpmdClient` PORT_PLEASE2 + NAMES), plus
the external-fails-without-epmd and ERL_DIST_PORT-skips-epmd guards.

## Out of scope

### Out of domain

- **Embeddable library API** (`Vm::new`, `Vm::call`, config structs) --
  that surface belongs to `dreamvm`. `dreamvm-cli` is a CLI skin only.
- **Config precedence + the `dream.toml`/`sys.config`/`vm.args` schema**
  -- owned by `dreamvm-config` (B2). The CLI fills B2's override structs
  and calls `resolve` / the seeders; it does not reimplement the merge
  order (thin-shell discipline). The `daemon` subcommand drives that path.
- **Hot reload / migrate CLI** -- `dreamvm reload` and `migrate`
  require the 2PC cluster protocol; not yet a top-level subcommand.
- **OTP release-app startup** -- executing a `.boot` script and starting a
  supervisor tree (`application:start`) on the booted scheduler is G1's
  acceptance-harness work, not the CLI's. `daemon` boots the substrate and
  distribution + seeds the env table; G1 runs the apps on top. See the
  `daemon` scope note and "Deferred" below.
- **`compile` subcommand** -- compilation is `erlc` / `elixirc` /
  `gleam`'s job. DREAM consumes `.beam` files produced by the
  canonical toolchains; it is not a compiler. Per
  `docs/stewardship/ecosystem-citizenship.md`.

### Deferred (with engineering reason)

- **`ERL_DIST_PORT` full EPMD-bypass** -- `ERL_DIST_PORT` is read and
  the port is applied to the dist listener, but EPMD registration is still
  attempted. Full bypass (skip EPMD registration entirely, matching OTP 23+
  container pattern with `-start_epmd false`) is a follow-on chunk that
  requires a no-EPMD `DreamNode::listen_without_epmd` path. For v0.6, using
  `ERL_DIST_PORT` gives a fixed port; EPMD failure will log a warning but
  the daemon keeps running.
- **`--shutdown-time MS` full teardown-deadline enforcement** -- the flag is
  parsed and logged. Full enforcement (allow up to `MS` milliseconds for
  application teardown before force-halt) requires a teardown drain loop in
  the daemon that doesn't exist yet. Engineering reason: application teardown
  is driven by the `NodeTerminated` / `HaltRequested` path today; a timeout
  wrapping it is a straightforward follow-on.
- **`init:reboot/0` DREAM restart loop** -- DREAM exits with code 1 so
  heart/systemd can restart it. An in-process restart loop (re-running
  `run_node` without a process restart) is explicitly OUT per ADR 0012;
  systemd/Docker restart policies are the intended mechanism.
- **`.erlang` startup file (task #101, Chain C)** - OTP reads
  `$HOME/.erlang` after boot via `c:erlangrc/0` -> `file:path_eval/2`
  -> `erl_eval:exprs/2`. The `.boot` script path already works: a
  standard OTP `.boot` file ends with `{apply, {c, erlangrc, []}}` and
  `BootExecutor::run` dispatches it through `dreamvm_boot_driver` when
  stdlib is loaded. The lazy-load path (no `--boot`) is blocked: stdlib
  is not preloaded, so dispatching `c:erlangrc/0` there would fail
  immediately with `{error, nofile}` from `code:ensure_loaded(c)`. The
  hook is wired in `run_node` as `read_erlang_startup_file()`; it logs
  at WARN when `$HOME/.erlang` exists but cannot be evaluated, and is
  silent when the file is absent (matching OTP's enoent behaviour).
  Unblocks when the lazy-load path can load stdlib's c/file/eval chain
  before the startup hook.
- **`+P`/`+Q`/`+S`/`+A`/`+t`/`+zdbbl`/`+Bd`/`+W` full wiring (Chain C
  second half)** -- flags are parsed and logged; subsystem APIs (process-table
  cap, port-table cap, multi-scheduler pool, atom-table cap, tokio blocking
  pool, dist buffer limit, SIGINT handler, port warning mode) are not yet
  runtime-configurable. Each one unblocks on its subsystem landing multi-
  scheduler, the port-table cap API, etc. Engineering reason: v0.5 is
  single-scheduler; the API surface for all of these is a v0.6 target.

- **Binary-literal arg parser (`<<...>>`)** -- requires a stable binary
  `Repr` variant in `dreamvm-term`. That variant is a placeholder at
  v0.1; full representation lands at v0.2 with `dreamvm-gc`. Coupling
  the CLI parser to an unstable layout is avoided.
- **Feature-bearing `run` flags (`--pool`, `--reductions`,
  `--jit`, `--arg-format`, `--print-format`, `--format`, `--log-format`,
  `--crashdump-path`)** -- the underlying features (multi-pool, JIT-selection,
  structured JSON errors) are not surfaced as `run` knobs yet. Parsing dead
  flags would mislead users about current capabilities; they land when the
  features they configure do. (The code-path flags `--pa` / `--pz` landed at
  v0.5 D1; the *OTP `erl`-style* forward-compat flags -- `-name`/`-setcookie`/
  `-pa`/`-proto_dist`/`-boot`/ ... -- landed at v0.5 Z1 on the `daemon`
  subcommand, accepted-and-routed via B2's `vm.args` projection so a stock
  release boot script does not choke. See the `daemon` scope above.)
- **Startup banner (`run`)** -- the `daemon` subcommand prints a banner
  (node name, version, OTP-compat line) at v0.5 Z1. A banner on the
  single-shot `run` path is intentionally omitted (it would noise up the
  factorial-style scripted invocations the success criterion targets).
- **`--format json` for error output** -- structured error JSON requires
  a stable error schema; deferred until `dreamvm-config` at v0.5 lands
  the JSON-emission helpers.
- **Snapshot tests (`insta`)** -- snapshot tests pin stdout/stderr
  shape; deferred until the CLI output format stabilizes (post-v0.2
  when daemon/release modes settle the output conventions).
- **Crashdump *reader*** -- landed in v0.5 Z2 (`crashdump` subcommand;
  CBOR -> JSON). The reader, model, and writer are in
  `dreamvm-logging::crashdump`. The *live VM-state capture write path* landed
  in v0.6: `Scheduler::fill_crashdump()` populates process, ETS, atom-count,
  and scheduler sections; `DreamNode::node_crashdump_info()` populates the
  distribution section; `write_crashdump_now()` in `daemon_cmd.rs` assembles
  the full dump and writes it. The `spawned_as`/`current_function`/`reductions`/
  `stack_heap_words` per-process fields remain unpopulated (no task-introspection
  accessor crosses the sched/interp boundary yet; deferred as a follow-on).
  The SIGUSR1 handler and panic hook use the ring-buffer-only path (not full
  process snapshot) because the scheduler drive thread may be mutating tables
  concurrently; see the SIGUSR1 handler comment in `daemon_cmd.rs`.
- **OOM hook full activation.** `install_oom_hook` and `oom_hook_fn` are
  implemented; the hook fires on stable Rust via the no-op path (logs a trace
  message). Full activation requires the `oom-hook` feature and a nightly
  toolchain (or stable once `alloc_error_hook` tracking issue #51245 lands).
  Engineering reason: `std::alloc::set_alloc_error_hook` is unstable. Deferred
  until stabilisation.
- **SIGHUP log-file reopen (v0.6).** SIGHUP is now caught (no longer ignored).
  The handler flushes stderr and logs an explanatory message. Full fd reopen
  is not implemented: reopening fd 2 from safe Rust requires `libc`/`nix`
  (not in workspace deps). Engineering reason: `logrotate copytruncate` and
  `systemd journal` capture are the two standard solutions that do not require
  fd reopen, and both work without changes to DREAM. Wiring fd reopen would
  require adding a C-FFI dep or reaching for `nix`; deferred until there is a
  concrete operator requirement that copytruncate cannot satisfy.
- **SIGUSR1 full process snapshot.** The current SIGUSR1 handler captures the
  log ring only (not process/ETS tables). Full snapshot requires parking the
  scheduler drive thread, capturing state, then resuming -- a cross-thread park
  mechanism not yet present. Engineering reason: the drive thread owns the
  scheduler borrow; reading it from a separate async task races partially-
  mutated state. Deferred until the multi-scheduler substrate lands a safe
  snapshot API.
- **Exit-code-4 integration test** -- exit 4 is reachable today only
  via an interpreter fault path that has no stable way to trigger from
  the CLI without a specially crafted corrupt `.beam`. At v0.1 there is
  no distinct internal-fault path that is both reachable and exercisable
  without a real internal bug. Exit codes 0-3 are exercised in
  integration tests; exit code 4 testing is deferred until a real
  internal-error path surfaces with a clean trigger.
- **`dream.toml` loading** -- landed at v0.5: the `run` subcommand reads
  the `[code]`/`[logging]` rungs (D1/B3), and the `daemon` subcommand drives
  the full B2 path (node/cookie/dist/TLS + the `sys.config`/`.app`/`vm.args`
  ingestion). The precedence + parse live in `dreamvm-config`; the CLI is the
  consumer.
- **OTP release-app startup from `daemon` (the G1 boundary).** `daemon`
  boots the scheduler substrate + distribution and seeds the env table, but
  does not execute a `.boot` script or `application:start` the release's app
  tree. Engineering reason: running real BEAM applications (and the 3-node
  Phoenix-LiveView acceptance assertion) is G1's harness work; it needs the
  acceptance fixture + a boot-script executor that is G1's deliverable, not a
  CLI concern. Z1 delivers the node-runner lifecycle the apps run inside.
- **`cluster` attach-to-live-daemon (control-plane RPC).** `cluster ping` /
  `nodes` probe a peer by bringing up a transient prober node (the real EPMD
  + dist handshake). Reading a *running* `daemon`'s full pool needs a
  node-local control socket the daemon does not expose yet; deferred until
  that IPC surface exists.
- **Daemon-outliving-EPMD and two-daemons-racing-to-deregister-the-same-name
  corner cases untested (G1 de-risk).** If the EPMD process dies while a daemon
  is running, or two daemon instances start/stop with the same node name in rapid
  succession, the deregistration races are unobserved. Engineering reason:
  single-daemon single-EPMD is the v0.5 acceptance topology; the race only
  surfaces under ops failure scenarios outside the acceptance harness.
- **`dream.toml` `[dist]` has no port-range scan (G1 de-risk).** If the
  configured dist port is already taken the daemon fails immediately rather than
  scanning to the next available port in a range. Engineering reason: cosmetic UX
  gap with no correctness impact; the acceptance cluster uses a fixed, known port
  allocation. Fix when a port-range config knob has a real consumer.
- **ring.beam end-to-end correctness** -- resolved at v0.3 D1. `ring.beam`
  runs via `dreamvm run` and returns the correct integer hop count.

## Definition of done (v0.1)

- `dreamvm run factorial.beam factorial:fact/1 20` prints
  `2432902008176640000` and exits 0.
- Exit codes 0-3 exercised in integration tests; exit code 4 reserved
  for internal DREAM bugs (no reachable path at v0.1; tested when a
  real internal-error path surfaces -- see Deferred above).
- `--version` prints the compiled-in package version and exits 0.
  Reports `0.0.0` during development; becomes `0.1.0` after the v0.1.0
  tag lands (chunk C5 per `docs/process/plan.md`).
- `--help` prints usage and exits 0.
- `inspect chunks` and `inspect atoms` work against the factorial fixture.
- `inspect ir factorial.beam factorial:fact/1` dumps DREAM IR for `fact/1`.
- Term-literal parser handles integer, atom, list, and tuple inputs.
- Integration tests via `assert_cmd` cover happy path + error exit codes
  0-3. Live in `crates/dreamvm-cli/tests/`.
- `#![forbid(unsafe_code)]` and `#![warn(missing_docs)]` in `main.rs`.
- Cross-compiled and built clean on Linux x86_64.
- Scope doc bumped to `Status: ready` after release-readiness walk per
  ADR 0005.

## Definition of done (v0.5 Z1: CLI growth)

- `daemon --check` resolves `VmConfig` via B2's precedence chain, inits
  logging, prints the banner (node name + version + OTP-compat line), and
  exits 0 without binding a socket. Integration-tested via the real binary,
  including the `dream.toml node` file rung, the explicit `--name` flag, and
  the trailing OTP `-name`/`-proto_dist` forward-compat flags (with
  explicit-flag-wins precedence).
- `daemon` (no node name) boots the scheduler substrate, seeds the env
  table, idles, and on SIGTERM exits 0 with an orderly-shutdown banner --
  spawn-then-signal-then-assert-clean-exit integration test.
- A malformed `dream.toml` is a loud exit-2 usage error (fail-fast on
  operator config).
- `daemon` drives B2's `seed_app_env` / `seed_sys_config` into the
  scheduler's own `ac_tab` at boot order (the pending consumer B2 was
  waiting on -- flips B2 to `Status: ready`).
- TLS distribution: `dream.toml [dist]` cert/key/CA + `tls_verify` resolve
  to a `DistTlsParams`, which the daemon turns into a
  `dreamvm_distribution::DistTlsConfig` and threads into `DreamNode::with_tls`
  (the C5 seam). Mapping unit-tested; half-specified TLS is a loud config
  error (B2).
- `cluster ping`/`nodes`/`status` accept `--epmd-address` and validate
  malformed addresses; `cluster ping <peer>` reports `pang` + exit 1 for an
  unreachable peer (no panic); `cluster nodes` lists the connection's
  enumerated nodes.
- `#![forbid(unsafe_code)]` holds; `cargo xtask check-layers` clean (the
  cli->node edge is a same-layer L9 DAG; sched/application/ets/distribution
  are downward).
- Config-precedence discipline: the precedence *mapping* lives in B2
  (`dreamvm-config`); the CLI applies B2's resolved values. The CLI does own
  the daemon's runtime *orchestration* (release-layout resolution, env-table
  stacking, code-path/init-arg assembly, boot sequence, drive loop) -- see
  "What this crate is". It does not re-derive the precedence rules.

## Performance budget

- **Cold startup:** < 50ms (process start to first output);
  benchmark via `hyperfine 'dreamvm --version'`.
- **`run` end-to-end for `factorial(20)`:** < 100ms cold (process
  start + `.beam` load + execution); benchmark via `hyperfine
  'dreamvm-cli run factorial.beam factorial:fact/1 20'`.

Numeric targets above are projections from the constituent-crate
cold-startup costs; not measured at v0.1 (no `hyperfine` baseline
committed). A measured baseline lands at v0.2 alongside the
`dreamvm-interp` criterion harness, when the per-instruction cost
shape is stable enough to make CLI-level wall-time targets
meaningful. Sub-millisecond startup is a post-v0.5 goal (needs a
persistent VM process or prewarmed state).

## Test strategy

- **Integration tests via `assert_cmd`:** real binary invocations
  against committed `.beam` fixtures in `crates/dreamvm-cli/tests/`.
  Cover happy path and error exit codes 0-3.
- **Arg parser unit tests:** inline; integer/atom/list/tuple round-
  trips; edge cases: `[]`, nested tuples, negative integers.
- **Bytecode-execution correctness lives in `dreamvm-interp`, not here.**
  The interpreter owns the differential oracle against C BEAM (ADR 0008); the
  CLI suite does not re-run bytecode differentially. What the CLI suite *does*
  own and assert is the binary-observable behaviour the CLI itself implements
  -- exit codes, daemon config/banner precedence, lifecycle and signal
  shutdown, OTP-shim `erl` dispatch, release-layout discovery, and the
  `sync_nodes` boot policy. That is the right altitude: the CLI does not need a
  BEAM oracle to test wiring it owns, but the test strategy is no longer "wiring
  only" -- it covers the CLI-owned runtime orchestration described above.
- **Daemon lifecycle (v0.5 Z1):** the real binary is driven for the
  `--check` dry-run (config resolution + banner), for malformed-config
  fail-fast, and -- via `std::process::Command` + `/bin/kill -TERM` -- for a
  spawn-then-signal-then-assert-clean-exit shutdown test. No mocking of the
  VM or the node: the daemon boots a real `Scheduler` + `DreamNode`. The full
  3-node cluster assertion (real apps over the pool) is G1's, not here.

## Runtime stance

The `run` and `inspect` paths are synchronous (a `Vm::call` /
`run_scheduled` with no async boundary). The `daemon` and `cluster`
subcommands (v0.5 Z1) own a `tokio` multi-thread runtime: the node
coordinator's listen / accept / poll surface is async, and the daemon's
SIGTERM/SIGINT handling uses `tokio::signal`. The runtime is built inside
the subcommand (not at `main`), so the synchronous `run` path stays free of
any runtime cost. Per ADR 0002 the lower tiers remain runtime-agnostic; the
async choice lives here at the binary (L9), the correct place for it.

## Dependencies

- `dreamvm` (workspace dep) -- `Vm`, `Term`, `VmError` (the `run` path).
- `clap` (workspace dep) -- arg parsing and subcommand dispatch.
- `dreamvm-config` (path dep, v0.5 B2) -- `VmConfig` parse + precedence
  (`resolve`, `CliOverrides`/`EnvOverrides`, `from_vm_args`) and the
  `seed_app_env` / `seed_sys_config` env-ingestion seam. Layer 7, downward.
- `dreamvm-logging` (path dep, v0.5 B3) -- `Threshold::from_atom_name` +
  `configure` for the boot-time logging init. Layer, downward.
- `dreamvm-code-server` (path dep, v0.5 D1) -- `CodePath` / `CodePathSources`
  for the `--pa` / `--pz` / `ERL_LIBS` code search path. Layer 7, downward.
- `dreamvm-sched` (path dep, v0.5 Z1) -- `Scheduler`: the VM substrate the
  `daemon` boots (owns the `ProcessTable` the node routes into + the `ac_tab`
  the seeders write). Layer 7, downward.
- `dreamvm-ets`, `dreamvm-process` (path deps, v0.5 Z1) -- `EtsRegistry` /
  `ProcessTable` types the daemon + cluster probes thread through. Layer 6-7,
  downward.
- `dreamvm-node` (path dep, v0.5 Z1) -- `DreamNode`: EPMD registration +
  the multi-peer cluster pool the daemon runs and `cluster` probes. Layer 9
  (a same-layer cli->node DAG edge per ADR 0001).
- `dreamvm-distribution` (path dep, v0.5 Z1/C5) -- `DistTlsConfig` /
  `PeerVerifyMode`: the daemon builds these from `dream.toml [dist]` TLS
  material and calls `DreamNode::with_tls`. Layer 8, downward.
- `erly-config`, `erly-app-resource` (workspace deps, v0.5 Z1) -- the
  sans-io `vm.args` / `sys.config` / `.app` parsers whose output feeds B2's
  projection + seeders. The CLI reads bytes + calls B2; the mapping is B2's.
- `erly-cookie` (workspace dep, v0.6) -- `read_default` / `ensure_default`:
  the `~/.erlang.cookie` fallback when no cookie is configured via
  `--cookie` / `DREAM_COOKIE` / `dream.toml`. External path dep; not in the
  layer map (exempt as a non-workspace dep per `check-layers` policy).
- `tokio` (workspace dep + `signal` feature) -- the daemon/cluster runtime.
- `dreamvm-atom-table`, `dreamvm-bif-erlang`, `dreamvm-interp`,
  `dreamvm-ir`, `dreamvm-loader`, `dreamvm-term` -- accessed directly by
  `inspect` subcommands + the daemon's scheduler/node construction.
- `assert_cmd` (dev-dep) -- integration test harness.

## FHS layout decision (#il-3)

**Decision: per-user versioned install at `~/.local/share/dream/<vsn>/`.**

Rationale:

1. **Aligns with `mise` install conventions.** The forthcoming
   `mise install dream@<vsn>` plugin will point at exactly this tree.
   Mise installs tools into `~/.local/share/mise/installs/<tool>/<vsn>/`;
   using the structurally equivalent `~/.local/share/dream/<vsn>/` for
   DREAM's own `cargo xtask install` path means the layouts are
   interchangeable without a migration step.

2. **No root privileges required.** Per-user `~/.local/share/` requires
   no `sudo` and follows the XDG base-directory convention (`$XDG_DATA_HOME`,
   defaulting to `~/.local/share`). System-wide `/usr/local/dream` was
   considered but rejected: it requires root on most distros and is
   unnecessary for a developer tool.

3. **Multiple DREAM versions coexist.** `~/.local/share/dream/0.4.0/` and
   `~/.local/share/dream/0.6.0/` are distinct trees; `PATH` picks the active
   one. A `~/.local/share/dream/current` symlink (not yet in the install
   recipe but reserved) would let operators set a default without `PATH`
   surgery.

**OTP-compatible FHS layout under `<root> = ~/.local/share/dream/<vsn>/`:**

```text
<root>/
  bin/
    erl          -- the dreamvm-cli release binary (hard copy)
    erlc         -- symlink to system erlc from the OTP toolchain
    epmd         -- copy of scripts/epmd_shim.sh (pass-through to system epmd)
    escript      -- symlink to system escript (best-effort)
    run_erl      -- symlink to system run_erl (best-effort)
    to_erl       -- symlink to system to_erl (best-effort)
    erl_call     -- symlink to system erl_call (best-effort)
    dialyzer     -- symlink to system dialyzer (best-effort)
  erts-<vsn>/
    bin/
      erl        -- symlink to ../../bin/erl
      erlc       -- symlink to ../../bin/erlc
      epmd       -- symlink to ../../bin/epmd
  releases/
    start_erl.data -- "<erts_vsn> <dream_vsn>\n" (for erlexec -start_erl)
    <vsn>/
      OTP_VERSION  -- pinned OTP version, e.g. "29.0.1\n" (read by mix/kerl/mise/asdf)
  lib/             -- placeholder for future .ez / app libraries
```

`mix release` boot scripts resolve `$ROOTDIR` by walking up from the
`erl` binary location. With `erl` at `<root>/bin/erl`, OTP's `erl.src`
`$ROOTDIR` computation (`dirname $(dirname $0)`) resolves to `<root>`.
Scripts that also need `$ROOTDIR/erts-<vsn>/bin/erlexec` find it via
the `erts-<vsn>/bin/erl` symlink, which re-enters the same `bin/erl`.

**`erlc` and `epmd` stance:**

- `erlc` is shimmed as a symlink to the system `erlc` from the
  mise-pinned OTP. DREAM does not compile Erlang source; pointing at the
  canonical `erlc` is the ecosystem-citizenship position (see
  `docs/stewardship/ecosystem-citizenship.md`). Self-contained embed of
  the OTP compiler would require vendoring several MB of OTP and is
  deferred to v0.7+.

  **Decision (#me-2, CLOSED): shim system erlc for v0.6.**
  Options evaluated: (a) symlink shim (cheap, OTP-faithful, mise layout
  already has erlc via `mise install erlang`; con: requires OTP alongside);
  (b) embed OTP compiler (self-contained; heavy, version-churn, several MB);
  (c) document only.  Verdict: SHIM (option a).  v0.6 is a BEAM-compatible
  runtime, not a compiler distribution.  Option (b) is a v0.7 concern.

  `tools/erlc_shim.sh` is an opt-in diagnostic script for the case where
  the symlink target is missing (OTP not yet installed when `cargo xtask
  install` ran).  It tries `$ERL_COMPILER_PATH`, `PATH`, then the
  mise/asdf erlang install trees in descending version order, and prints a
  clear remediation message when none is found.

- `epmd` -- **the daemon ships its own (CB-5; see ## Embedded EPMD).** In
  standard mode the production daemon self-hosts EPMD via the erly-owned
  `erly_epmd_host_tokio::EpmdHost`, so a deployed DREAM node no longer
  needs the OTP `epmd` binary at all (`--epmd-mode auto` mirrors OTP's
  first-node-starts-epmd). The standalone `epmd` *binary* slot in the FHS
  tree is still shimmed via `scripts/epmd_shim.sh` (a `#!/bin/sh` script
  that `exec`s the system `epmd`, resolving it from `$ERL_EPMD_PATH`, then
  `PATH`, then the mise install tree) for the case where an operator
  explicitly invokes `epmd` as a standalone command or runs the daemon
  with `--epmd-mode external` against a separately-managed daemon.

**`mise` plugin (#me-1, CLOSED):**

The `mise-dream/` directory at the workspace root is a self-contained
asdf/mise plugin.  Install it with:

```sh
mise plugin install dream ./mise-dream
mise install dream@0.4.0
```

`bin/list-all` emits the version from `[workspace.package]` in
`Cargo.toml` (single version until GitHub releases are tagged).
`bin/install` builds from source via `cargo build --release -p
dreamvm-cli` + `cargo xtask install`, staging to a temp dir and then
moving the tree into the mise-managed `ASDF_INSTALL_PATH`.  Once
pre-built release tarballs are published on GitHub, `bin/install`
will download-and-extract instead; the URL stub is a comment in the
script.

**`cargo xtask install` / `just install`:**

```sh
# Build and install in one step:
just install

# Or explicitly:
cargo build --release -p dreamvm-cli
cargo xtask install [--prefix <DIR>] [--vsn <VERSION>]

# After install, add to PATH:
export PATH="$HOME/.local/share/dream/0.4.0/bin:$PATH"
which erl   # -> ~/.local/share/dream/0.4.0/bin/erl
```

The `install` subcommand in `crates/xtask/src/install.rs` is
idempotent (re-installs overwrite existing files/symlinks) and
requires a prior `cargo build --release -p dreamvm-cli`. It fails
loudly if the release binary or `scripts/epmd_shim.sh` are absent.

## Open questions

- **Should `Vm` expose `ModuleRepr`/`DreamModule` introspection methods
  so the CLI can depend only on `dreamvm`?** Currently `inspect`
  subcommands import lower crates directly (dreamvm-loader, dreamvm-ir,
  etc.). Surfacing introspection methods on `Vm` is a larger refactor
  that can land at v0.2. Trigger: v0.2 `dreamvm-mailbox` or v0.3
  `dreamvm-distribution` either way provides a forcing function to
  reconsider the `Vm` API.
- **`AtomTable::default()` per call in CLI helpers** -- `make_atom_term`
  and `format_term` each construct a fresh `AtomTable`. The `run`
  result display in particular uses a throwaway table separate from the
  `Vm`'s own table, meaning returned atoms resolve correctly only
  because `AtomIndex` carries the atom string inline. This is acceptable
  at v0.1 but should be revisited when `Vm` exposes an introspection
  surface at v0.2.
- **Duplicate `AtomLowerer` impl** -- `dreamvm-cli` duplicates the
  `IrAtomLowerer` adapter that exists as `TableLowerer` in `dreamvm`.
  The cleanest fix is hoisting the trait impl into `dreamvm-atom-table`
  itself; blocked on clarifying the layer rules (atom-table is layer 5;
  `AtomLowerer` lives in dreamvm-ir at layer 6). Note for v0.2.
- **`expect("atom table cap exceeded")` on user-supplied input** -- the
  cap is 1M atoms; exotic to hit from CLI args. Acceptable at v0.1. If
  CLI arg-parsing grows complex enough to plausibly fill the atom table,
  this should become a typed error. Note for v0.2.
- **`inspect ir` output format:** v0.1 dumps `Debug`-formatted IR.
  Structured JSON for tooling integration is a reasonable v0.2
  follow-on.
