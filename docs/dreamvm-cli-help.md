# dreamvm-cli reference

CLI flag inventory with semantics and examples for every subcommand
the `dreamvm-cli` binary exposes.

Source of truth: `crates/dreamvm-cli/src/main.rs` and per-command
modules (`daemon_cmd.rs`, `cluster_cmd.rs`, `crashdump_cmd.rs`).

Cross-references:
- `docs/dream-toml-schema.md` -- config-file equivalents of flags

---

## Exit codes (all subcommands)

| Code | Meaning |
| ---- | ------- |
| 0 | Success |
| 1 | Runtime exception in the called function (`run` subcommand) |
| 2 | Usage error: bad args, bad MFA syntax, missing or unreadable file |
| 3 | Load error: malformed `.beam`, missing module, or missing export; also used by `crashdump` for an invalid dump |
| 4 | Internal DREAM fault; structured diagnostic on stderr |

---

## Subcommands

### `run` -- execute a function from a .beam file

**Synopsis**

    dreamvm-cli run [OPTIONS] <BEAM_FILE> <MFA> [ARGS]...

**Purpose**

Loads a `.beam` file (or resolves a module name on the code search
path), calls a single exported function with the given arguments, and
prints the return value to stdout in OTP `io_lib:format("~p", [T])`
notation. The v0.1 acceptance criterion: `dreamvm-cli run factorial.beam
factorial:fact/1 20` prints `2432902008176640000` and exits 0.

Supports any function that does not require a persistent node: pure
computation, multi-process workloads using spawn/send/receive, and
single-shot scripts. For workloads that need full OTP application
lifecycle, use `daemon`.

**Positional arguments**

| Argument | Description |
| -------- | ----------- |
| `BEAM_FILE` | Path to a `.beam` file, OR a module name (no `.beam` suffix) to resolve on the code search path the way `erl` does. If the argument names an existing file it is loaded directly; otherwise it is treated as a module name. |
| `MFA` | Module-function-arity in `module:function/arity` form, e.g. `factorial:fact/1`. |
| `ARGS`... | Zero or more Term arguments matching the declared arity. Supported types: integers (`20`, `-1`), atoms (`ok`, `error`, `'My Atom'`), lists (`[1,2,3]`, `[]`), tuples (`{ok,42}`). |

**Flags**

| Flag | Type | Default | Description |
| ---- | ---- | ------- | ----------- |
| `--pa <DIR>` | path (repeatable) | none | Prepend a directory to the code search path (highest precedence). BEAM-faithful `-pa` / `code:add_patha/1`. Repeatable; given order preserved. |
| `--pz <DIR>` | path (repeatable) | none | Append a directory to the code search path (lowest precedence). BEAM-faithful `-pz` / `code:add_pathz/1`. |
| `--config <FILE>` | path | none | Path to a `dream.toml` VM-config file. Its `[code] paths` join the code search path and its `[logging]` knobs configure the log backend. See `docs/dream-toml-schema.md`. |
| `--log-level <LEVEL>` | string | `notice` | Override the primary log level (`emergency`, `alert`, `critical`, `error`, `warning`, `notice`, `info`, `debug`, `none`, `all`). Highest precedence: beats `DREAM_LOG_LEVEL` and `dream.toml [logging] level`. |

**Code path precedence (ADR 0010, highest first)**

    --pa  >  ERL_LIBS (env)  >  dream.toml [code] paths  >  --pz

**Examples**

    # The v0.1 acceptance criterion
    dreamvm-cli run factorial.beam factorial:fact/1 20

    # Run a module by name resolved on the code path
    dreamvm-cli run --pa _build/prod/lib/myapp/ebin myapp main/0

    # Run with a config file and verbose logging
    dreamvm-cli run --config dream.toml --log-level debug ring.beam ring:run/1 10

**Exit codes**

Standard exit codes apply. Exit 1 on runtime exception (the function
raised or returned no result), exit 3 on load failure.

---

### `inspect` -- introspect a .beam file

**Synopsis**

    dreamvm-cli inspect <SUBCOMMAND>

**Purpose**

Developer tooling for inspecting the contents of a `.beam` file or
its DREAM IR representation. Three sub-subcommands are available.

#### `inspect chunks`

    dreamvm-cli inspect chunks <BEAM_FILE>

Prints the IFF chunk summary for a `.beam` file: module name, number
of atoms, functions, exports, imports, optional chunks (LocT, LitT,
Line, Attr), and the MD5 checksum.

**Example**

    dreamvm-cli inspect chunks factorial.beam

Output:

    Module: factorial
    Atoms: 3 atoms (AtU8/Atom chunk)
    Code: 2 functions
    ExpT: 1 exports
    ImpT: 0 imports
    MD5: 4e2b...

#### `inspect atoms`

    dreamvm-cli inspect atoms <BEAM_FILE>

Prints the atom table for a `.beam` file, one atom per line in
`<wire-index>: <name>` format. Wire indices are 1-based per the BEAM
file format.

**Example**

    dreamvm-cli inspect atoms factorial.beam

#### `inspect ir`

    dreamvm-cli inspect ir <BEAM_FILE> <MFA>

Lowers a single function from a `.beam` file to DREAM IR and prints
the instruction sequence. Useful for debugging IR lowering and
verifying that an opcode maps to the expected IR shape.

**Example**

    dreamvm-cli inspect ir factorial.beam factorial:fact/1

Output:

    factorial:fact/1:
       0: FuncInfo { ... }
       1: Move { src: X(0), dst: X(0) }
       ...

---

### `daemon` -- run as a long-lived distributed node

**Synopsis**

    dreamvm-cli daemon [OPTIONS] [-- ERL_FLAGS...]

**Purpose**

The long-lived node-runner mode. Resolves configuration via the
precedence chain `CLI flags > env > dream.toml > defaults`, initialises
logging, boots the VM substrate, seeds the application-environment
table, brings up Erlang distribution (EPMD register, optionally over
TLS), and drives the accept + poll loop until SIGTERM or SIGINT.

This is the process the v0.5 acceptance harness spawns three times
to form a cluster. One daemon can run a full Phoenix/Bandit endpoint.

After the node is running it drives `application:ensure_all_started/1`
for each app in the resolved `start_apps` list (from `dream.toml
[boot] start_apps` and/or `--start` flags).

**Flags**

| Flag | Type | Default | Description |
| ---- | ---- | ------- | ----------- |
| `--config <FILE>` | path | `dream.toml` in cwd (if present) | Path to a `dream.toml` VM-config file. See `docs/dream-toml-schema.md`. |
| `--name <NODE>` | string | none (non-distributed) | Node name (`name@host`). Highest precedence; beats `DREAM_NODE`, `dream.toml node`, and any `-name`/`-sname` in forward-compat flags. |
| `--cookie <COOKIE>` | string | none | Distribution cookie. Beats `DREAM_COOKIE`, `ERL_COOKIE`, and `dream.toml cookie`. |
| `--log-level <LEVEL>` | string | `notice` | Override the primary log level. |
| `--vm-args <FILE>` | path | none | Path to an OTP `vm.args` file (`-args_file` equivalent). Its `-name` / `-sname` / `-setcookie` entries project into the CLI precedence rung. |
| `--sys-config <FILE>` | path | none | Path to an OTP `sys.config` (`-config` equivalent). Seeded into the application-environment table at boot order, before any app start. |
| `--boot-app <FILE>` | path (repeatable) | none | Path to a `.app` / `.app.src` resource whose `{env, ...}` defaults seed the env table first (below `sys.config`). |
| `--boot <FILE>` | path | none | Path to a `.boot` release script (`-boot` equivalent). When supplied, the OTP-path boot-script executor drives it before the node idles. Absent: lazy-load-only path. |
| `--start <APP>` | string (repeatable) | none | OTP application name to auto-start via `application:ensure_all_started/1` after the `.boot` script (if any) has run. CLI-supplied apps are appended after `dream.toml [boot] start_apps` entries. |
| `--listen-port <PORT>` | u16 | 0 (ephemeral) | Distribution listen port. `0` binds an ephemeral port. `dream.toml [dist] port_min` is used when this is unset. |
| `--epmd-address <ADDR>` | host:port | `127.0.0.1:4369` | EPMD daemon address. Beats `dream.toml [dist] epmd`. Use a private EPMD on an ephemeral port to avoid contending with other clusters on the well-known port. |
| `--healthz-addr <ADDR>` | host:port | none | Bind an HTTP health probe listener. Serves `GET /healthz` (liveness: 200 as soon as bound) and `GET /readyz` (readiness: 200 after all `start_apps` are running, 503 before). Designed for k8s liveness/readiness probes. Beats `DREAM_HEALTH_BIND` and `dream.toml [health] bind`. |
| `--crashdump-format <FORMAT>` | string | `both` | Which format(s) to write on a fatal fault: `text` (OTP-compatible `erl_crash.dump`, readable by `crashdump_viewer` and `:recon`), `cbor` (DREAM-native CBOR, readable by `dreamvm-cli crashdump`), or `both` (the default, writes both files side-by-side). Beats `dream.toml [crashdump] format`. |
| `--check` | flag | off | Resolve config, init logging, print the banner, and exit 0 without binding any socket. The config-validation hook; used by G1 acceptance as a health-check. |
| `-- <ERL_FLAGS>...` | trailing | none | OTP `erl`-style forward-compat flags: `-name`, `-sname`, `-setcookie`, `-config`, `-pa`, `-pz`, `-proto_dist`, `-boot`, `-mode`, etc. Recognised knobs feed the precedence chain; the rest are accepted-and-ignored so a stock boot script does not choke. |

**Config-file equivalents**

Most flags have a `dream.toml` equivalent at lower precedence:

| Flag | dream.toml key |
| ---- | -------------- |
| `--name` | `node` |
| `--cookie` | `cookie` |
| `--log-level` | `[logging] level` |
| `--listen-port` | `[dist] port_min` (exact port range) |
| `--epmd-address` | `[dist] epmd` |
| `--start` | `[boot] start_apps` |
| `--healthz-addr` | `[health] bind` (also sets `[health] enabled = true`) |
| `--crashdump-format` | `[crashdump] format` |

See `docs/dream-toml-schema.md` for the full schema.

**Environment variables**

| Variable | Description |
| -------- | ----------- |
| `DREAM_NODE` | Node name (below CLI, above dream.toml) |
| `DREAM_COOKIE` | Distribution cookie |
| `ERL_COOKIE` | Distribution cookie (same rung as `DREAM_COOKIE`) |
| `ERL_LIBS` | Additional ebin library directories (OTP-compatible) |
| `DREAM_LOG_LEVEL` | Primary log level |
| `DREAM_HEALTH_BIND` | Health probe bind address (`host:port`); beats `[health] bind`, below `--healthz-addr` |
| `DREAM_COOKIE_MODE` | Cookie-missing behaviour (`auto_mint` / `warn_if_missing` / `fail_if_missing`); beats `[security] cookie_mode` |

**Signals**

- `SIGTERM` or `SIGINT` (Ctrl-C): graceful shutdown. Unregisters
  from EPMD, closes all peer connections, exits 0.
- A second signal during the disconnect drain hard-kills the process.

**Examples**

    # Minimal distributed node
    dreamvm-cli daemon --name n1@127.0.0.1 --cookie mycluster

    # With a config file
    dreamvm-cli daemon --config nodes/n1.toml

    # Auto-start a Phoenix app
    dreamvm-cli daemon --config dream.toml --start my_phoenix_app

    # Config validation dry-run
    dreamvm-cli daemon --config dream.toml --check

    # OTP erl-style flags (stock release boot script compatibility)
    dreamvm-cli daemon -- -name n1@127.0.0.1 -setcookie mycluster

---

### `cluster` -- inspect or probe the cluster

**Synopsis**

    dreamvm-cli cluster <SUBCOMMAND>

**Purpose**

Operator-facing probe commands. Brings up a transient hidden node,
dials a named peer, and reports reachability or visible nodes. This
exercises the real EPMD lookup and dist handshake -- it is not a
simulated ping.

Current limitation: `cluster` cannot attach to a running daemon's
internal state (no control-plane IPC socket yet). It probes
reachability from the outside using a fresh throwaway node.

#### `cluster ping`

    dreamvm-cli cluster ping [OPTIONS] <PEER>

Dials `<PEER>` and prints `pong` (connected) or `pang` (unreachable),
mirroring `net_adm:ping/1`.

| Argument/Flag | Type | Default | Description |
| ------------- | ---- | ------- | ----------- |
| `PEER` | string | required | The peer node name to dial (`name@host`). |
| `--name <NODE>` | string | `dream_probe@127.0.0.1` | This prober's own (transient, hidden) node name. |
| `--cookie <COOKIE>` | string | `""` (empty) | The shared distribution cookie. Must match the peer's cookie. |

Exit codes: 0 = pong (reachable), 1 = pang (unreachable, runtime exception class).

**Example**

    dreamvm-cli cluster ping n1@127.0.0.1 --cookie mycluster

#### `cluster nodes`

    dreamvm-cli cluster nodes [OPTIONS] <PEER>

Dials `<PEER>` and lists the node names the connection enumerates.
Reports the nodes visible from the prober's vantage on that connection
-- not necessarily the peer's full cluster view.

Same flags as `cluster ping`.

**Example**

    dreamvm-cli cluster nodes n1@127.0.0.1 --cookie mycluster

---

### `crashdump` -- read a DREAM CBOR crashdump

**Synopsis**

    dreamvm-cli crashdump <FILE>

**Purpose**

Reads a DREAM CBOR crashdump file and prints its contents as
pretty-printed JSON on stdout. Diagnostics go to stderr.

DREAM writes up to two files on a fatal fault (controlled by
`--crashdump-format` / `[crashdump] format`):

- `erl_crash.dump` -- OTP-compatible text format; read by
  `crashdump_viewer:start/1` and `:recon` tools.
- `<path>` (default `erl_crash.dump`) or `<path>.cbor` -- DREAM CBOR format;
  read by this command.

The `crashdump` subcommand only reads the CBOR file. To inspect the
text format, use `crashdump_viewer` or `:recon` from an OTP shell.

For the full format comparison and `jq` workflow, see
`docs/operator-observability.md` (Crashdumps section).

**Positional arguments**

| Argument | Description |
| -------- | ----------- |
| `FILE` | Path to a DREAM CBOR crashdump file. |

**Exit codes**

| Code | Meaning |
| ---- | ------- |
| 0 | Dump read and rendered as JSON |
| 2 | File missing or unreadable |
| 3 | File is not a valid or compatible DREAM crashdump (bad magic, unsupported schema version, decode error) |

**Examples**

    # Inspect the reason for the crash
    dreamvm-cli crashdump erl_crash.dump.cbor | jq '.reason'

    # Find the process with the longest mailbox queue
    dreamvm-cli crashdump erl_crash.dump.cbor \
      | jq '[.processes[]] | sort_by(-.message_queue_len) | first'

    # List recent log events captured at fault time
    dreamvm-cli crashdump erl_crash.dump.cbor | jq '.recent_log[]'
