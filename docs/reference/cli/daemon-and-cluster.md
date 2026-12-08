# Daemon and cluster commands

Use `daemon` to start a node, `cluster` to contact a peer, and `doctor` to
check the executable and its host.

## Start a long-lived node (`dreamvm daemon`)

`dreamvm daemon` starts the VM, loads its runtime and configuration, starts the
requested OTP applications, and serves until it receives a shutdown signal.

```console
$ dreamvm daemon --name api@127.0.0.1 --cookie local-dev --start my_app
```

| Option | Purpose |
| --- | --- |
| `--manifest FILE` | Explicit `dreamvm.toml` base manifest (alias `--manifest-path`). If omitted, `./dreamvm.toml` in the current directory is used when present (no upward walk). |
| `--config FILE` | External operator runtime override layered over `dreamvm.toml` (overrides `DREAMVM_CONFIG`). |
| `--profile NAME` | Select a manifest profile (default `prod`). Overrides `DREAMVM_PROFILE`. |
| `--name NODE` | Start a distributed node named `name@host` (long names, like `erl -name`). |
| `--sname NODE` | Start a distributed node with a short name (like `erl -sname`). Cannot be combined with `--name`. |
| `--cookie COOKIE` | Set the distribution cookie, including an explicitly empty value (`""`). |
| `--log-level LEVEL` | Set the primary log level, from `emergency` through `debug`, or choose `all` or `none`. |
| `--beam-env inherit\|empty` | Choose whether BEAM code inherits host variables. Empty mode supplies a private tool `PATH`; either mode supplies a private `HOME` when none is set. |
| `--beam-env-set NAME=VALUE` | Set one variable in the BEAM environment. An explicit `PATH` follows DREAM's private tool directory. Repeatable. |
| `--release-root DIR` | Launch from an OTP release tree, including its boot script, code, config, cookie, node defaults, and release environment. |
| `--otp-root DIR\|auto` | Load an on-disk OTP installation, or use `auto` to find it through `erl` on `PATH`. |
| `--vm-args FILE` | Read an OTP `vm.args` file. |
| `--sys-config FILE` | Read an OTP `sys.config` file over the release's own and any `-config`. Repeat for last-file-wins overrides. |
| `--boot-app FILE` | Read environment defaults from a `.app` or `.app.src` file before applying `sys.config`. Repeat for additional files. |
| `--boot FILE` | Run an OTP boot script. |
| `--boot-var VAR VALUE` | Bind a variable used by a boot script. |
| `--start APP` | Start an OTP application. Repeatable. |
| `--listen-port PORT` | Port on which the node accepts distribution connections. The default, `0`, lets the OS choose. |
| `--epmd-address IP:PORT` | Numeric address of the Erlang Port Mapper Daemon (EPMD), where nodes register and look up distribution ports. |
| `--epmd-mode MODE` | Select `auto`, `embedded`, `external`, `private`, or `none` as described below. |
| `--healthz-addr IP:PORT` | Serve `/healthz` and `/readyz` HTTP probes. |
| `--slice-reductions VALUE` | Set scheduler preemption slice reductions (`>= 1`) or `cooperative` (accepted on `daemon`, `erl`, and `run`; language tools inherit `[vm] slice_reductions` or `DREAMVM_SLICE_REDUCTIONS`). |
| `--shutdown-time MS` | Bound the daemon's shutdown drain. A positive `MS` forwards `-shutdown_time MS` to OTP `init`, which forces the remaining processes to stop when it fires; `0` means no deadline (unbounded drain). When omitted, the daemon checks the guest's `-shutdown_time` and then an explicit `[vm] shutdown_timeout`. Also set the service manager's stop timeout (`TimeoutStopSec=` / `terminationGracePeriodSeconds`) as the hard wall-clock kill boundary. |
| `--shell` | Start an interactive Erlang shell on the node. |
| `--crashdump-format FORMAT` | Write `text`, `cbor`, or `both` (default) on a fatal fault. |
| `--check` | Parse and validate `dreamvm.toml`, `vm.args`, `sys.config`, environment overrides, and node/cookie settings without booting the BEAM runtime, loading `.app` files for `start_apps`, or binding sockets. |

### EPMD modes

| EPMD mode | How the node finds or hosts the registry |
| --- | --- |
| `auto` (default) | Use the registry if it answers at the configured address. Otherwise start one on the configured port. |
| `embedded` | Start a registry on that port on all interfaces of the address family. |
| `external` | Use a separately managed registry at the configured address. |
| `private` | Bind the registry to the exact address supplied. Use a loopback address to keep it on this host. |
| `none` | Disable EPMD registration (`-no_epmd`). |

A named noninteractive daemon without `--boot` opens distribution before
starting applications so startup can synchronize with peers. A boot script that
starts `kernel` publishes distribution through the supervised `net_kernel`
child's startup request.

A node name and its name domain must agree. Short names cannot carry a dotted
host, so `-sname n@127.0.0.1` is refused at startup with
`Can't set short node name!` and exit status `1`, matching Erlang. Use `-name`
for a dotted host; a host without a dot is valid under either domain. A name
supplied without choosing a domain (`[node] name` in `dreamvm.toml` or
`DREAMVM_NODE`) takes its domain from the name itself (a dotted host selects
long names). `dreamvm daemon --name` always selects long names and
`dreamvm daemon --sname` always selects short names.

Arguments after `--` use standard Erlang runtime spelling. Before `--`,
`dreamvm daemon` accepts only its own options, so a misspelled option or an
Erlang flag such as `-name` placed there is a usage error (exit `2`):

```console
$ dreamvm daemon -- -name api@127.0.0.1 -setcookie local-dev \
    -config releases/0.1.0/sys
```

- **`+A N`:** Sets the async I/O worker count (`1..=1024`). Without `+A`,
  `ERL_THREAD_POOL_SIZE` (including via `-env`) supplies the count, clamped to
  that range; an out-of-range explicit `+A` fails startup.
  `erlang:system_info(thread_pool_size)` reports the active count (a
  synchronously driven embedded VM without an async runtime raises
  `error:notsup`).
- **`-pa` and `-pz`:** Inline `-pa` adds each directory to the front of the
  code path in turn (`-pa a b -pa c` yields `c`, `b`, `a`), preceding
  `--vm-args` `-pa` entries. `-pz` appends in source order. (`dreamvm run --pa`
  preserves argument order.)
- **Signals:** After readiness, `SIGTERM` and `SIGINT` begin graceful shutdown
  across all scheduler homes. Before readiness, `SIGTERM` cancels boot
  immediately. A second signal forces immediate exit. See the
  [deployment reference](../operations/deployment.md) for the complete process
  contract.

## Probe a cluster (`dreamvm cluster`)

`dreamvm cluster` creates a transient hidden node and connects to one or more
peers over Erlang distribution without requiring a local DREAM daemon.

| Command | Result |
| --- | --- |
| `cluster ping PEER` | Print `pong` or `pang`. |
| `cluster nodes PEER` | List nodes visible from the probe connection. |
| `cluster status PEER` | Report connected nodes, hidden nodes, and uptime. |
| `cluster app-status APP PEER` | Report whether an OTP application is running, loaded, or absent. |
| `cluster rpc NODE MODULE FUNCTION` | Make an `rpc:call` and print the returned term as `io_lib:format("~tw", [Term])` does, such as `{ok,42}`. Atoms outside Latin-1 print as themselves. |
| `cluster global-converge N1 N2` | Check global-name convergence between two nodes. |

Probes accept `--name`, `--cookie`, and `--epmd-address`. RPC arguments use
repeatable `--arg TERM` options (integers, quoted strings, and atoms). A string
arg carries its double quotes literally through the shell, as in
`--arg '"a string"'`; the inner characters are taken as-is (no escape
notation).
`MODULE` and `FUNCTION` names must fit OTP's 255-character atom limit.

Reserve a dedicated `--global-name` for `cluster global-converge`. On
convergence it prints `converged` (exit `0`); on disagreement it prints
`divergent` (exit `1`); if registration, RPC, transport, or cleanup fails it
writes diagnostics to stderr with nothing on stdout and exits `1`.

```console
$ dreamvm cluster ping api@127.0.0.1 --cookie local-dev
pong
```

A `pong` means the probe reached the named node using this cookie. You can
now ask that node a question, for example how many schedulers are online.

```console
$ dreamvm cluster rpc api@127.0.0.1 erlang system_info \
    --arg schedulers_online --cookie local-dev
```

## Check an installation (`dreamvm doctor`)

```console
$ dreamvm doctor
$ dreamvm doctor --json
$ dreamvm doctor --compat
$ dreamvm doctor --compat --json
```

`doctor` checks the embedded runtime, build provenance, EPMD, distribution
cookie, and host services. Build provenance compares the digest metadata
stamped at assembly time against the digests recorded on the embedded OTP and
Elixir archives, the stamped application names and versions against the
bundled applications, and the application-bundle digest's presence against
whether applications are bundled; archive bytes are not re-hashed.

`doctor --compat` prints the embedded compatibility report: pinned OTP, ERTS,
Elixir, Gleam, `rebar3`, and Rust versions; the runtime capabilities compiled
into the executable (`jit`, `aot`, `distribution`, `rustler`, `c_openssl`,
`pcre2`, `runtime_profile`); module and linked native BIF counts; and
explicit architectural boundaries. Combine with `--json` for the schema
matching `dreamvm:compat_report/0`. It runs no health checks, so it rejects
`--epmd-address` and `--mise-toml`.
