# `dream.toml` schema reference

`dream.toml` is DREAM's single-file front door for VM-level knobs:
node identity, cookie, code paths, logging, crashdump, scheduler
threads, distribution (TLS + port range + EPMD), cluster seed nodes,
and the OTP application auto-start list.

For `vm.args` flag support levels and production tuning advice, see
`docs/reference/operations/vm-tuning.md`.

**What it does NOT configure:** OTP application environment (AppEnv).
That is `sys.config`'s domain. `dream.toml` configures *the VM*;
`sys.config` configures *the applications running on the VM*.

## Precedence

Most fields resolve highest-wins across four independent rungs:

    CLI flags  >  environment variables  >  dream.toml  >  built-in defaults

A field absent from `dream.toml` does not override a higher-
precedence source and does not shadow the built-in default. The
`[dist] epmd` key is also overridable at the CLI level via
`--epmd-address`.

The logging level also accepts OTP's `kernel.logger_level` from `sys.config`
as a compatibility fallback below `dream.toml` and above the built-in default.

## Top-level keys

### `node`

- **Type:** string (`name@host` or `name` for short names)
- **Default:** absent (non-distributed node, `nonode@nohost`)
- **Required:** no
- **CLI override:** `--name` / `--sname`
- **Env override:** `DREAM_NODE`

The Erlang node name. Absent means a non-distributed node. Short
names (`-sname` shape) are set via `--sname` at the CLI; the config
file carries the resolved name string.

### `cookie`

- **Type:** string
- **Default:** absent (falls back to `~/.erlang.cookie` at dist start)
- **Required:** no
- **CLI override:** `--cookie`
- **Env override:** `DREAM_COOKIE` or `ERL_COOKIE`

The distribution cookie. Absent means the `~/.erlang.cookie` file
default, matching OTP's behaviour.

## `[code]` table

### `[code] paths`

- **Type:** array of path strings
- **Default:** `[]`
- **Required:** no
- **CLI override:** none (use `-pa` / `-pz` / `ERL_LIBS` at the CLI)

Additional ebin directories the daemon's code server adds to the
code path at boot. They sit below `-pa` / `ERL_LIBS` (the CLI rung)
and above the `.boot` `{path,...}` entries in the code-path
precedence order. Relative paths are resolved relative to the
daemon's working directory.

Example:

    [code]
    paths = ["_build/prod/lib/my_app/ebin", "_build/prod/lib/phoenix/ebin"]

## `[logging]` table

### `[logging] level`

- **Type:** string
- **Legal values:** `emergency`, `alert`, `critical`, `error`,
  `warning`, `notice`, `info`, `debug`, `all`, `none`
- **Default:** `"notice"` (matches OTP `logger_server.erl`)
- **Required:** no
- **CLI override:** `--log-level`
- **Env override:** `DREAM_LOG_LEVEL`

The VM's initial logging threshold. DREAM applies it to OTP's primary logger
and the VM-local Rust logging backend. It is also the default directive for
the host `tracing` subscriber. Precedence is `--log-level`,
`DREAM_LOG_LEVEL`, this field, `kernel.logger_level` in `sys.config`, then
`notice`. Invalid values stop startup with a usage error.

`logger:set_primary_config/2` may change OTP's level after boot. That runtime
change belongs to the individual BEAM logger and does not retune the native
backend or the process-global Rust subscriber.

### `[logging] ring_capacity`

- **Type:** positive integer
- **Default:** `1024`
- **Required:** no
- **CLI override:** none (deployment tuning value)

The recent-event ring-buffer capacity. It has no CLI or env rung; it
is a deployment tuning value set in the file.

### `[logging] format`

- **Type:** string
- **Legal values:** `text`, `json`
- **Default:** `"text"`
- **Required:** no
- **Env override:** `DREAM_LOG_FORMAT`

Output format for the Rust-side `tracing` subscriber. `json` selects
one JSON object per event for log shippers. The env rung overrides
this. An unrecognised file value fails startup with `ConfigError::BadLogFormat`;
an unrecognised `DREAM_LOG_FORMAT` fails with `ConfigError::BadEnvironmentValue`.

### `[logging] file`

- **Type:** string (filesystem path)
- **Default:** none (stderr)
- **Required:** no
- **Env override:** `DREAM_LOG_FILE`

Routes the Rust-side `tracing` log to a file (append-or-create, no
ANSI) instead of stderr. The env rung `DREAM_LOG_FILE` overrides this
(mirroring `DREAM_LOG` / `DREAM_LOG_FORMAT`). An unwritable path warns
on stderr and falls back to stderr, and never crashes or mutes the VM.
Honoured on both `dreamvm run` and the `daemon` subcommand.

### `[logging] max_no_bytes` / `[logging] max_no_files`

- **Type:** positive integers
- **Default:** none (unbounded single file, no rotation)
- **Required:** no (file rung only; no CLI/env override)

Optional size-based rotation for the file target, using OTP
`logger_std_h`'s wrap-log knob names. When the active file reaches
`max_no_bytes`, it rolls (`vm.log` -> `vm.log.1` -> ...), keeping at
most `max_no_files` files total (oldest deleted). **Both** must be
present and `> 0` to enable rotation. A partial policy or zero in either field
fails startup with `ConfigError::BadLogRotation`. Omitting both leaves a single
unbounded file. Rotation matters for long-lived daemon logging.

## `[crashdump]` table

### `[crashdump] enabled`

- **Type:** boolean
- **Default:** `true` (matches `erl`'s default: writes `erl_crash.dump`)
- **Required:** no

Whether a crashdump is written on a fatal fault.

### `[crashdump] path`

- **Type:** path string
- **Default:** absent (`erl_crash.dump` in the working directory,
  matching `erl`'s default when `ERL_CRASH_DUMP` is unset)
- **Required:** no

Output path for the crashdump file. DREAM writes both formats into the same
directory: `<path>` for CBOR and `<dir>/erl_crash.dump` for OTP text. When
`both` uses the default `erl_crash.dump` path, the CBOR file is named
`erl_crash.dump.cbor` so the two outputs cannot overwrite each other.

### `[crashdump] format`

- **Type:** string
- **Legal values:** `"text"`, `"cbor"`, `"both"`
- **Default:** `"both"`
- **Required:** no
- **CLI override:** `--crashdump-format`

Which format(s) to write on a fatal fault:

| Value | Files written |
| ----- | ------------- |
| `"cbor"` | `<path>` (DREAM CBOR, queryable via `dreamvm crashdump`) |
| `"text"` | `erl_crash.dump` in the same directory (OTP-compatible text) |
| `"both"` | Both files side-by-side; a colliding CBOR path gains a `.cbor` suffix |

The text file (`erl_crash.dump`) uses OTP crashdump section syntax. The CBOR
file is read by `dreamvm crashdump`
and queryable with `jq`. See `docs/reference/operations/observability.md` (Crashdumps
section) for the format comparison and `jq` workflow.

## `[scheduler]` table

### `[scheduler] schedulers`

- **Type:** positive integer
- **Default:** absent (one per logical CPU, matching `erl +S`)
- **Required:** no

Number of scheduler threads. Absent means one scheduler per logical CPU, the
OTP default. This sets the total count and starts all of them online. Use the
OTP-compatible `+S N:M` flag when the initial online count should be smaller
than the total.

## `[dist]` table

Distribution knobs. All keys are optional. The TLS keys are
all-or-nothing: if any one of `tls_cert`, `tls_key`, `tls_ca` is
present, all three must be present. A half-specified TLS section
is a loud parse error rather than a silent fall-back to plaintext.

### `[dist] port_min` and `[dist] port_max`

- **Type:** `u16` each
- **Default:** absent (ephemeral port chosen by OTP `inet_dist`)
- **Required:** no, but `port_min` and `port_max` must both be present
  (or both absent); `port_min <= port_max` required.

Pins the distribution listen port to a specific range, mirroring OTP's
`inet_dist_listen_min` / `inet_dist_listen_max` kernel settings. Setting
`port_min = port_max = <port>` assigns a single deterministic port per
daemon. A half-specified range (only `port_min` or only `port_max`) is a
parse error.

### `[dist] epmd`

- **Type:** `"host:port"` string (a bare `"host"` without a port is
  rejected at parse time)
- **Default:** absent (resolves to `127.0.0.1:4369`, OTP default)
- **Required:** no
- **CLI override:** `--epmd-address`
- **Env override:** `ERL_EPMD_ADDRESS` and `ERL_EPMD_PORT`

The EPMD daemon address. A non-default value lets a node register
with a private EPMD on an ephemeral port, avoiding contention for the
well-known port 4369 when running alongside other dist clusters. The
CLI flag wins over this key.

`ERL_EPMD_ADDRESS` accepts a single raw IPv4 or IPv6 address (for example
`::1`); `ERL_EPMD_PORT` supplies the port independently and defaults to 4369.
The environment endpoint overrides this file setting.

### `[dist] tls_cert`

- **Type:** path string (PEM certificate chain)
- **Default:** absent (plaintext distribution)
- **Required:** if any TLS key is present, all three must be present

This node's certificate chain (PEM).

### `[dist] tls_key`

- **Type:** path string (PEM private key)
- **Default:** absent
- **Required:** with `tls_cert` and `tls_ca`

This node's private key (PEM), matching `tls_cert`.

### `[dist] tls_ca`

- **Type:** path string (PEM CA bundle)
- **Default:** absent
- **Required:** with `tls_cert` and `tls_key`

The CA bundle (PEM) used to verify the peer's certificate chain.

### `[dist] tls_verify`

- **Type:** string, `"mutual"` or `"server"`
- **Default:** `"mutual"` when the cert/key/CA are present
- **Required:** no (but only valid when cert/key/CA are set)

Verify posture for dist TLS:
- `"mutual"`: both ends present and verify certificates (mTLS).
  The production clustered posture. DREAM validates the certificate chain
  and pins each certificate's CN/SAN identity to the node host claimed by the
  distribution handshake, so another certificate from the same CA cannot
  impersonate that node.
- `"server"`: the initiator verifies the acceptor's cert; the
  acceptor does not require a client cert. The initiator still pins the
  acceptor certificate's CN/SAN identity to the target node host.

A `tls_verify` entry without `tls_cert`/`tls_key`/`tls_ca` is a
parse error.

## `[cluster]` table

### `[cluster] seed_nodes`

- **Type:** array of `"name@host"` strings
- **Default:** `[]`
- **Required:** no

Node names the daemon dials on boot and reconnects to on drop,
forming a static dist mesh. Mirrors the `libcluster` static-seed
pattern and OTP's `-kernel sync_nodes_optional`. A node's own name
in the list is dialed-and-ignored. Order is preserved; every seed
is dialed.

## `[boot]` table

### `[boot] start_apps`

- **Type:** array of OTP application name strings
- **Default:** `[]`
- **Required:** no

OTP application names the daemon boots via
`application:ensure_all_started/1` after the `.boot` script (if
any) completes. Executed in order; each call blocks until the
application tree is fully started. A returned startup error stops daemon boot
with its original reason instead of reporting readiness. An empty list is a
no-op (apps must be started by the `.boot` script itself or over the wire).

## `[health]` table

HTTP health probe for Kubernetes liveness and readiness probes.

### `[health] enabled`

- **Type:** boolean
- **Default:** `false` (no listener; also implicitly `true` when
  `bind` is set or `DREAM_HEALTH_BIND` / `--healthz-addr` is present)
- **Required:** no

Whether to start the health probe HTTP listener. Setting `bind` or
supplying `DREAM_HEALTH_BIND` / `--healthz-addr` implicitly enables it.

### `[health] bind`

- **Type:** `"host:port"` string
- **Default:** `"127.0.0.1:9090"` when enabled; otherwise no listener
- **Required:** no
- **CLI override:** `--healthz-addr`
- **Env override:** `DREAM_HEALTH_BIND`

The address the health probe listener binds. The listener serves:

- `GET /healthz`: 200 OK as soon as the listener is bound
  (liveness: the daemon is alive and its network stack is ready).
- `GET /readyz`: 200 OK after all `[boot] start_apps` have reached
  the `running` state; 503 before that point (readiness).

Precedence: `--healthz-addr` beats `DREAM_HEALTH_BIND` beats
`[health] bind`.

Example:

    [health]
    enabled = true
    bind = "0.0.0.0:9090"

## `[security]` table

Security-related knobs. Currently controls how a missing
`~/.erlang.cookie` is handled; reserved for future security options.

### `[security] cookie_mode`

- **Type:** string
- **Legal values:** `"auto_mint"`, `"warn_if_missing"`,
  `"fail_if_missing"`
- **Default:** `"auto_mint"`
- **Required:** no
- **Env override:** `DREAM_COOKIE_MODE`

Controls what happens when no cookie is supplied via `--cookie`,
`DREAM_COOKIE`/`ERL_COOKIE`, or `dream.toml cookie`, and the
`~/.erlang.cookie` file is absent:

| Value | Behaviour |
| ----- | --------- |
| `"auto_mint"` | Silently mint (or reuse) `~/.erlang.cookie`. Default; zero friction for development. |
| `"warn_if_missing"` | Log a warning and continue with an empty-string cookie sentinel. Distribution rejects connections from peers with a real cookie set. |
| `"fail_if_missing"` | Log an error and refuse to start. Use in production where a missing cookie is an operator error. |

Example:

    [security]
    cookie_mode = "fail_if_missing"

## Validation rules

Parse errors are loud (`deny_unknown_fields`); a typo'd key is a
config error, not a silently-ignored setting.

| Rule | Error |
| ---- | ----- |
| Unknown top-level or table key | `ConfigError::Toml` |
| `port_min` without `port_max` (or vice-versa) | `ConfigError::BadPortRange` |
| `port_min > port_max` | `ConfigError::BadPortRange` |
| Any one of `tls_cert`/`tls_key`/`tls_ca` present without all three | `ConfigError::IncompleteTls` |
| `tls_verify` set without cert/key/CA | `ConfigError::IncompleteTls` |
| `tls_verify` value other than `"mutual"` or `"server"` | `ConfigError::BadTlsVerify` |
| `[dist] epmd` not a valid `host:port` address | `ConfigError::BadEpmdAddress` |
| `[crashdump] format` not one of `text`/`cbor`/`both` | `ConfigError::BadCrashdumpFormat` |
| `[security] cookie_mode` not one of the three legal values | `ConfigError::BadCookieMode` |

## Full example

    node = "n1@127.0.0.1"
    cookie = "mycluster"

    [code]
    paths = [
      "_build/prod/lib/my_app/ebin",
      "_build/prod/lib/phoenix/ebin",
    ]

    [logging]
    level = "info"
    ring_capacity = 4096

    [crashdump]
    enabled = true
    path = "/var/log/dream/n1.dump"
    format = "both"   # text | cbor | both (default: both)

    [scheduler]
    schedulers = 4

    [dist]
    port_min = 9100
    port_max = 9100
    epmd = "127.0.0.1:14369"
    tls_cert = "/etc/dream/n1.pem"
    tls_key  = "/etc/dream/n1.key"
    tls_ca   = "/etc/dream/ca.pem"
    tls_verify = "mutual"

    [cluster]
    seed_nodes = ["n2@127.0.0.1", "n3@127.0.0.1"]

    [boot]
    start_apps = ["my_app"]

    [health]
    enabled = true
    bind = "0.0.0.0:9090"

    [security]
    cookie_mode = "fail_if_missing"
