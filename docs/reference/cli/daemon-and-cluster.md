# Daemon and cluster commands

Start a long-lived application with `daemon` and use `cluster` to check
whether a peer can reach it. If startup or a connection fails, `doctor` checks
the installed runtime, distribution settings, and host services.

[Daemon options](#start-a-long-lived-node-dreamvm-daemon) |
[EPMD modes](#epmd-modes) | [Cluster probes](#probe-a-cluster-dreamvm-cluster) |
[Installation checks](#check-an-installation-dreamvm-doctor)

## Start a long-lived node (`dreamvm daemon`)

`dreamvm daemon` starts the VM, loads its runtime and configuration, starts the
requested OTP applications, and serves until it receives a shutdown signal.

```console
$ ./build/my_app daemon --name api@127.0.0.1 --cookie local-dev
```

In an assembled executable, the daemon uses the embedded `[project] start_apps`
when it loads no configuration file and receives no `--start`. Loading a
manifest or operator configuration suppresses that fallback even if the
configured list is empty. The daemon starts configured applications first,
then any `--start APP` entries, skipping duplicates in order.

| Option | Purpose |
| --- | --- |
| `--manifest FILE` | Explicit `dreamvm.toml` base manifest (alias `--manifest-path`). If omitted, `./dreamvm.toml` in the current directory is used when present (no upward walk). |
| `--config FILE` | External operator runtime override layered over `dreamvm.toml` (overrides `DREAMVM_CONFIG`). |
| `--profile NAME` | Select a manifest profile (default `prod`). Overrides `DREAMVM_PROFILE`. |
| `--name NODE` | Start a distributed node named `name@host` (long names, like `erl -name`). |
| `--sname NODE` | Start a distributed node with a short name (like `erl -sname`). Cannot be combined with `--name`. |
| `--cookie COOKIE` | Set the distribution cookie, including an explicitly empty value (`""`). |
| `--log-level LEVEL` | Set the primary log level, from `emergency` through `debug`, or choose `all` or `none`. |
| `--beam-env inherit\|empty` | Inherit host variables (default) or begin with an empty environment. Both modes expose DREAM's tool directory and supply a private `HOME` if needed. |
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
| `--shutdown-time MS` | Set the OTP shutdown drain deadline in milliseconds. Use `0` for an unbounded drain. |
| `--shell` | Start an interactive Erlang shell on the node. |
| `--crashdump-format FORMAT` | Write `text`, `cbor`, or `both` (default) on a fatal fault. |
| `--check` | Parse and validate `dreamvm.toml`, `vm.args`, `sys.config`, environment overrides, and node/cookie settings without booting the BEAM runtime, loading `.app` files for `start_apps`, or binding sockets. |

The daemon uses the first applicable shutdown deadline in this order.

1. Daemon option `--shutdown-time MS`. A positive value replaces any guest
   timer. Zero removes the timer and lets processes finish draining.
2. Erlang guest flag `-shutdown_time MS`, from the launch arguments. Under
   OTP semantics, `-shutdown_time 0` starts an immediate timer.
3. Explicit `[vm] shutdown_timeout`. A positive duration bounds the drain.
   Zero or an omitted setting leaves it unbounded.

When the timer expires, OTP `init` terminates the remaining processes. The
service manager sets the hard wall-clock limit, for example systemd's
`TimeoutStopSec=` or Kubernetes' `terminationGracePeriodSeconds`.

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

The node name must match the naming mode. Short names cannot carry a dotted
host, so `-sname n@127.0.0.1` is refused at startup with
`Can't set short node name!` and exit status `1`, matching Erlang. Use `-name`
for a dotted host. A host without a dot is valid under either domain. A name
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

- **Async I/O workers.** `+A N` accepts 1 through 1024. Without it, the
  daemon checks an explicit `ERL_THREAD_POOL_SIZE` assignment in the guest
  environment, then the configured `[vm] async_threads`, then an inherited
  `ERL_THREAD_POOL_SIZE`. The daemon default is 4 and the Erlang launcher
  default is 1. Inspect the active count with
  `erlang:system_info(thread_pool_size)` or `:erlang.system_info(:thread_pool_size)`.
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

Probes accept `--name`, `--cookie`, and `--epmd-address` (default
`127.0.0.1:4369`). For `rpc` and `global-converge`, `--timeout-ms`
defaults to 30000 per RPC. Supply one `--arg TERM` per RPC argument.
Supported terms are signed 32-bit decimal integers, quoted strings (Erlang
character lists), and atoms. In `--arg '"a string"'`, the shell preserves
the double quotes for the probe. Characters inside them are taken literally.
Module and function names must fit OTP's 255-character atom limit.

Reserve a dedicated `--global-name` for `cluster global-converge` (default
`myglobal`). When both nodes resolve the name to the same process, the probe
prints `converged` and exits `0`. A disagreement prints `divergent` and
exits `1`. Registration, RPC, transport, or cleanup failures also exit `1`,
with diagnostics on stderr and empty stdout.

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

From an Erlang shell on the target, the equivalent query is
`erlang:system_info(schedulers_online).` In IEx, use
`:erlang.system_info(:schedulers_online)`.

## Check an installation (`dreamvm doctor`)

```console
$ dreamvm doctor
$ dreamvm doctor --json
$ dreamvm doctor --compat
$ dreamvm doctor --compat --json
```

`doctor` checks the embedded runtime, build provenance, EPMD, distribution
cookie, and host services. It exits nonzero if a check fails. For EPMD on
another port, pass `--epmd-address IP:PORT` (default `127.0.0.1:4369`).
The provenance check compares the executable's assembly stamp with archive
metadata and packaged application names and versions. It also checks for an
application-bundle digest when applications are bundled.

`doctor --compat` reports the pinned OTP, ERTS, Elixir, Gleam, rebar3, and
Rust versions alongside compiled runtime capabilities, module and native
function counts, and architectural limits. Add `--json` for the report
available as `dreamvm:compat_report().` in Erlang or
`:dreamvm.compat_report()` in IEx. The health-check options
`--epmd-address` and `--mise-toml` apply only to ordinary `doctor` runs.
