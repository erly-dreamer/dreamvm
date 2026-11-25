# DREAM VM tuning guide

How to tune DREAM for production workloads using `vm.args` flags and
`dream.toml` knobs. Each flag is marked with DREAM's level of support:

- **HONORED.** The flag is parsed and applied; the VM behaves differently
  when it is set.
- **STORED.** The flag is parsed, validated, and stored; readable via
  `erlang:system_info/1`, but the underlying subsystem does not yet act
  on the value (the OTP-compatible surface is there, the depth is not).
- **IGNORED.** The flag is accepted (no warning) because it is harmless
  or superseded by DREAM's architecture, but has no effect.

Unrecognised `+`-prefixed flags are accepted-and-warned in normal mode and
rejected in strict mode (`DREAM_STRICT_VM_FLAGS=1`).

Build capability queries are compile-time facts, not tuning flags.
`erlang:system_info(lock_checking)` and `erlang:system_info(lock_counting)`
return `false` because DREAM has neither lock-order checking nor lock-acquisition
counting instrumentation. `erlang:system_info(debug_compiled)` follows Rust's
`debug_assertions` setting, and `build_type` plus `emu_type` report `debug` when
that instrumentation is compiled in or `opt` otherwise. Custom Cargo profiles
may configure assertions independently of optimization.

Cross-references:
- [Unified configuration reference](../configuration.md): full `dream.toml` schema
- [CLI reference](../dreamvm-cli.md): CLI flag inventory for `dreamvm daemon`, `dreamvm build`, `dreamvm test --sim`, and `dreamvm debug`
- [Deployment contract](deployment.md): systemd and Kubernetes deployment patterns

`dreamvm build` supports `--codegen jit|aot|aot-only|aot-closed`,
`--shake none|modules|deep`, and `--snapshot` at assembly time; this reference
covers runtime `vm.args` flags and `dream.toml` VM knobs.

---

## Table of contents

1. [Process limits](#1-process-limits)
2. [Port limits](#2-port-limits)
3. [Scheduler count](#3-scheduler-count)
4. [Atom table size](#4-atom-table-size)
5. [Break / signal mode](#5-break--signal-mode)
6. [Distribution buffer busy limit](#6-distribution-buffer-busy-limit)
7. [Async thread pool size](#7-async-thread-pool-size)
8. [Logging and formatting](#8-logging-and-formatting)
9. [Shutdown deadline](#9-shutdown-deadline)
10. [Code-loading mode](#10-code-loading-mode)
11. [sys.config stack](#11-sysconfig-stack)
12. [Node naming](#12-node-naming)
13. [dream.toml equivalents at a glance](#13-dreamtoml-equivalents-at-a-glance)
14. [Common production patterns](#14-common-production-patterns)
15. [Mailbox memory and `max_heap_size`](#15-mailbox-memory-and-max_heap_size)

---

## 1. Process limits

The `+P legacy` and `+Q legacy` forms are accepted, including glued forms
such as `+Plegacy`. They leave any numeric capacity unchanged; DREAM uses its
own table implementation. Malformed split or glued capacity values, such as
`+P bad` or `+Pbad`, fail startup.

### `+P N`: maximum process count

**Support: HONORED**

Sets the maximum number of processes that can exist at once. The default is
1 048 576. Valid values are 1 024 to 134 217 727; anything else stops startup.
The VM rounds the value up to the next power of two, and
`erlang:system_info(process_limit)` reports the rounded value (`+P 1025`
reports 2048). The one exception is the maximum: `+P 134217727` reports
134 217 727.

When the table is full, every spawn fails the way OTP's does:

- `spawn`, `spawn_link`, `spawn_monitor`, and `spawn_opt`, local or with
  `node()` as the target, raise `error:system_limit`. No link or monitor is
  created.
- `spawn_request` returns its reference, then delivers
  `{Tag, Ref, error, system_limit}` unless `{reply, no}` or
  `{reply, success_only}` suppresses it.
- A spawn request from another node gets an `error, system_limit` spawn reply,
  and the connection stays up.
- Each refused local spawn logs a `Too many processes` error report through
  `logger`.

The VM keeps running. Spawning succeeds again once processes exit.
`erlang:system_info(process_count)` never reports more than the limit.

**vm.args**

    +P 2097152

**dream.toml equivalent**

    [limits]
    max_processes = 2097152

The `vm.args` `+P` entry and the `dream.toml` key resolve at the same
logical rung; `vm.args` has higher precedence when both are supplied
(the `--vm-args` flag feeds the CLI rung above `dream.toml`).

**Production recommendation**

The OTP default (1 048 576) covers most workloads. Raise only when
`erlang:system_info(process_count)` approaches the limit under steady-state
load, a sign that either a supervisor is not cleaning up terminated
workers, or the workload genuinely spawns at that scale.

For a large Phoenix/LiveView node receiving many concurrent WebSocket
connections, each connection is at least one process (often three:
connection, channel, presence tracker). A node handling 200 000 concurrent
connections needs `+P` above 600 000. Adding 20-30% headroom avoids
hitting the cap mid-traffic spike:

    +P 1048576

For a dist-heavy message-routing node that spawns per-message workers,
model the peak live-process count at steady state, then double it for
headroom:

    +P 4194304

---

## 2. Port limits

### `+Q N`: maximum port count

**Support: HONORED**

OTP semantics: sets the maximum number of simultaneously open ports
(network sockets, file descriptors, external programs). OTP default:
65 536. Valid range: 1 024 to 134 217 727.

DREAM: parsed and applied to the port-table cap. The active limit is readable
through `erlang:system_info(port_limit)`.

**vm.args**

    +Q 131072

**dream.toml equivalent**

    [limits]
    max_ports = 131072

**Production recommendation**

Each TCP socket, file descriptor, and OS process DREAM drives consumes one
port slot. A node running Bandit/Phoenix opens a listener (one port), then
one port per accepted TCP connection. For a node that accepts up to 50 000
concurrent HTTP connections plus distribution links, 65 536 (the default)
is tight. Raise to 131 072 or 262 144 and verify `ulimit -n` on the OS
matches (the OS file-descriptor limit must be at least as large):

    +Q 131072

Set `LimitNOFILE=131072` (or higher) in the systemd unit to match.

---

## 3. Scheduler count

### `+S N` (or `+S N:M`): scheduler thread count

**Support: PARTIAL (PINNED RESIDUE)**

`+S N` sets the total number of schedulers. `+S N:M` creates `N` scheduler
workers and reports `M` online. Under the current pinned-residency fallback, a
worker above `M` still runs complete local slots so its timers, ingress, and
residents cannot be stranded. `erlang:system_flag(schedulers_online, M2)`
changes the reported online topology but cannot suspend an existing owner until
owner-granted transfer exists. OTP also accepts `:M` (keep the default total),
`N:` (keep the default online count), zero (reset that half to its host
default), and negative values (subtract from that host default). The resolved
counts must be between 1 and 1024, and online cannot exceed total.

DREAM: parsed and applied to the BEAM scheduler set. Release builds default to
the host's available parallelism when no value is supplied. The active value
is readable through `erlang:system_info(schedulers)`; the initial or current
online count is `erlang:system_info(schedulers_online)`. Run-queue reporting
continues to reflect all `N` normal scheduler queues, including a worker above
the reported online count that still owns local residue.

Unlike OTP, lowering the online count does not currently move an existing
resident off a worker above the new count or suppress that owner's local event loop.
It continues to admit descendants spawned by its residents and runs every
scheduler-local source, so effective execution can exceed the reported online
count. The selected owner-granted resident transfer and placement policy must
close this compatibility gap before this setting can be classified as fully
honored again.

**vm.args**

    +S 8

To reserve eight workers but begin with four online:

    +S 8:4

**dream.toml equivalent**

    [vm]
    schedulers = 8

The `vm.args` `+S` entry takes precedence over `[vm] schedulers` in
`dream.toml`. The TOML setting configures the total only; use `vm.args` or the
command-line form when the initial online count differs.

**From Rust**

Embedded VMs configure the same topology on `VmConfig` with
`SchedulerTopology::new(n)` (or `VmConfig::schedulers(n)`) for `N` online
schedulers and `SchedulerTopology::with_online(total, online)` when the initial
online count differs from the reserved total.

### Dirty CPU scheduler readback

DREAM does not currently run a separate dirty-CPU scheduler pool. For OTP
compatibility, `erlang:system_info(dirty_cpu_schedulers)` starts at the
configured normal scheduler total and `dirty_cpu_schedulers_online` starts at
the configured normal online count. Calling
`erlang:system_flag(dirty_cpu_schedulers_online, N)` accepts a positive value
no greater than either that fixed total or `schedulers_online`, returns the
previous value, and updates subsequent readback. Reducing or raising normal
online schedulers adjusts the compatibility value proportionally, as OTP does.
These values should not be interpreted as DREAM worker-thread topology.

**Production recommendation**

Leave unset (the default) unless pinning to a CPU quota in a container.
On a bare-metal host with 32 cores, the default (32 schedulers) is correct.

In a Kubernetes pod with a 4-CPU limit, the OS still reports the host
core count; set `+S 4` (or `dream.toml [vm] schedulers = 4`) to
match the container's CPU quota and avoid oversubscribing the scheduler set:

    +S 4

Do not reduce below 2 for any node that uses distribution (the dist
channel needs scheduling headroom separate from user-process work).

---

## 4. Atom table size

### `+t N`: atom table capacity

**Support: HONORED**

Sets the maximum number of atoms. The default is 1 048 576. Valid values are
8 192 to 2 147 483 647; anything else stops startup with
`bad atom table size N`. `erlang:system_info(atom_limit)` reports the value
unchanged. The table actually holds the value rounded up to a multiple of
1 024, as OTP's does: with `+t 20000`, `atom_count` can reach 20 480.

Atoms are never garbage-collected. When the table is full, OTP stops the whole
emulator (`no more index entries in atom_tab`). DREAM deliberately keeps
running instead (see
[intentional deviations](../otp-parity-gaps.md#intentional-deviations)):

- `list_to_atom/1`, `binary_to_atom/1,2`, and `binary_to_term/1,2` raise
  `error:system_limit` in the process that asked for a new atom.
- Loading a module that names a new atom fails: `code:load_binary/3` returns
  `{error, system_limit}`, and a call that would autoload the module fails
  with `undef`.
- Atoms that already exist keep resolving, and `list_to_existing_atom/1` and
  `binary_to_existing_atom/1,2` behave as usual.

The limit is fixed at startup. A standard boot needs roughly 10 000 atoms, so
values near the minimum make startup fail on both VMs: OTP exits with
`no more index entries in atom_tab`, and DREAM reports that the boot script
failed.

**vm.args**

    +t 2097152

**dream.toml equivalent**

    [limits]
    max_atoms = 2097152

**Production recommendation**

The default (1 048 576) is almost always sufficient. Atom exhaustion is
caused by dynamically creating atoms at runtime (e.g.
`binary_to_atom(UserInput, utf8)` in a hot path). Fix the code to use
`binary_to_existing_atom/2` instead; raising `+t` papers over a bug.

If atom count is legitimately high (large numbers of registered process
names, many dynamically loaded modules with many functions), monitor via:

    erlang:system_info(atom_count)

Raise `+t` only when atom count approaches the limit and the source is
unavoidable (not user-controlled input). A factor-of-2 headroom is
sufficient:

    +t 2097152

---

## 5. Break / signal mode

### `+Bd` / `+Bi` / `+Bc`: Ctrl-C / break-handler mode

**Support: STORED**

OTP semantics:

| Flag | Behaviour |
| ---- | --------- |
| `+Bd` | Default OTP break-handler: Ctrl-C drops to an abort/continue prompt (non-daemon deployments). |
| `+Bi` | Ignore Ctrl-C; the VM shuts down only on `SIGTERM`. The production daemon mode. |
| `+Bc` | Cooperative: the VM installs its own break handler rather than the OS default. |

DREAM: parsed and stored. Readable via `erlang:system_info(break_ignored)`.
It does not currently change daemon signal handling; `SIGTERM` and `SIGINT`
both trigger graceful shutdown.

**vm.args**

    +Bi

**dream.toml equivalent**

None at the file rung; supply via `vm.args`.

**Production recommendation**

Do not rely on `+Bi` to suppress `SIGINT` in a daemon yet. Configure the
process manager to send `SIGTERM` for normal shutdown and restrict who can
signal the service. `+Bd` and `+Bc` matter to interactive shell behavior,
not ordinary managed daemons.

---

## 6. Distribution buffer busy limit

### `+zdbbl N`: dist port busy limit (kilobytes)

**Support: HONORED**

OTP semantics: the maximum number of kilobytes buffered in a distribution
channel's output queue before the sending process is put into a suspended
state (`dist_port_busy` signal). OTP default: 1 024 KB (1 MB). Raising it
reduces backpressure under transient dist bursts at the cost of higher
memory usage during the burst. The OTP source is `ERTS_DE_BUSY_LIMIT` in
`erts/emulator/beam/dist.h`.

DREAM: the flag value (in KB) is parsed into bytes and applied to each
distribution connection set up after boot. A sender that queues output at or
beyond the limit suspends, as under OTP's `inet_tcp_dist` controller port, and
resumes once the queue drains below the limit; `erlang:send/3` with
`nosuspend` refuses instead. A `busy_dist_port` system monitor receives
`{monitor, Pid, busy_dist_port, Node}`: a DREAM connection has no controller
port, so the event names the peer node where OTP names the port. The active
value is readable through `erlang:system_info(dist_buf_busy_limit)`.

**vm.args**

    +zdbbl 8192

**dream.toml equivalent**

None at the file rung; supply via `vm.args`.

**Production recommendation**

Raise from the default (1 024 KB) only when the dist channel is the actual
bottleneck. Diagnosis: `erlang:system_info(dist_buf_busy_limit)` vs. the
observed `{busy_dist_port, Node}` events in `sys:statistics/1`. For a
dist-heavy message-routing workload where each node routes 50 000+ messages
per second through distribution, raising to 8 192 KB can smooth out the
traffic bursts:

    +zdbbl 8192

Do not raise blindly; larger buffers mask backpressure problems.
Better to fix the root cause (slow consumer, network congestion) than to
add more buffering.

---

## 7. Async thread pool size

### `+A N`: async thread pool size

**Support: HONORED**

OTP semantics: the size of the async thread pool that driver callbacks
(`driver_async`) run in. OTP default: 1. The C BEAM uses this for
blocking I/O in linked-in drivers. Raising it is needed when a NIF or
linked-in driver performs synchronous blocking calls.

DREAM: parsed before runtime construction and applied as Tokio's multi-thread
worker count, clamped to OTP's 1 through 1 024 range. This is the closest
DREAM equivalent to ERTS async threads; it is not a separate linked-in-driver
pool.

**vm.args**

    +A 10

**dream.toml equivalent**

    [vm]
    async_threads = 10

**Production recommendation**

Leave `+A` unset unless runtime-worker contention is measured. Unlike OTP,
this value changes the general Tokio worker pool, so raising it can affect all
async runtime work rather than only driver callbacks.

---

## 8. Logging and formatting

### `+W i|w|e`: `error_logger` warning mapping

**Support: HONORED**

OTP semantics: controls how warning-level events on the legacy `error_logger`
surface are mapped.

| Value | Behaviour |
| ----- | --------- |
| `w` | Emit a warning (the OTP default). |
| `e` | Map legacy warning reports to errors. |
| `i` | Map legacy warning reports to info. |

DREAM: parsed and applied to the same observable surface. The selected value
is returned by `error_logger:warning_map/0`, and OTP's real
`error_logger:maybe_map_warnings/3` consults it when mapping reports. The live
OTP differential covers the default and all three modes.

**vm.args**

    +W w

**dream.toml equivalent**

None at the file rung.

**Production recommendation**

Leave the default (`+W w`) unless an application deliberately uses the legacy
mapping. `+W e` raises those reports to error level; `+W i` lowers them to
info. Neither mode changes whether the underlying operation succeeds.

### `+pc latin1|unicode`: printable character range

**Support: HONORED**

OTP semantics: selects which character lists count as printable when they are
formatted or tested as strings. `io:printable_range/0` returns the selection.

| Value | Behaviour |
| ----- | --------- |
| `latin1` | Only Latin-1 printable characters count (the OTP default). |
| `unicode` | Every printable Unicode character counts. |

DREAM: parsed and applied at boot. `io:printable_range/0`, the `~tp` control
in `io:format/2`, `io_lib:printable_list/1`, and DREAM's log formatter all use
it, so `io:format("~tp", [[1024]])` prints `[1024]` by default and the quoted
Unicode character U+0400 under `+pc unicode`. The range is independent of the
standard I/O encoding, which follows the locale as in OTP. An embedded VM
selects the Unicode range with `VmConfig::unicode_printable_range(true)`.

**vm.args**

    +pc unicode

**dream.toml equivalent**

None at the file rung.

---

## 9. Shutdown deadline

### `-shutdown_time N`: graceful shutdown deadline (milliseconds)

**Support: HONORED**

OTP semantics: the maximum number of milliseconds the VM waits for all OTP
applications to stop cleanly before performing a hard shutdown. OTP source:
`lib/kernel/src/application_controller.erl`. Default: 0 (no deadline; wait
indefinitely for each application's `stop/1` callback).

DREAM: the flag is passed through the OTP-compatible Erlang-flags surface
(`-- -shutdown_time N`) and applied to the application shutdown drain. With no
flag, shutdown has no deadline. A value of `0` also means no deadline; a
positive value sets the maximum drain time before DREAM forces exit.

**vm.args**

    -shutdown_time 30000

**dream.toml equivalent**

    [vm]
    shutdown_timeout = "30s"

You can also set it via `vm.args` or as a kernel env entry in `sys.config`:

    [{kernel, [{shutdown_timeout, 30000}]}]

**Production recommendation**

Always set a finite shutdown deadline in production to prevent a stuck
application `stop/1` from blocking SIGTERM indefinitely. For a Phoenix node
with database connections and cluster presence:

    -shutdown_time 30000

The 30-second window gives Phoenix, Ecto, and pg time to drain cleanly.
For a node with heavy streaming I/O, consider up to 60 seconds. The systemd
`TimeoutStopSec` must be larger than this value (add a 5-second buffer):

    TimeoutStopSec=35s

---

## 10. Code-loading mode

### `-mode embedded|interactive`: code-loading mode

**Support: HONORED**

OTP semantics:

| Value | Behaviour |
| ----- | --------- |
| `interactive` | On-demand loading (the OTP default). A cross-module call into an unloaded module triggers the code server to search the code path and load the module. |
| `embedded` | No on-demand loading. All modules must be preloaded by the `.boot` script. An unloaded-module reference raises `undef` immediately rather than triggering a disk search. |

DREAM: parsed and wired into the code server's loading gate. `interactive`
is the default; `embedded` requires a `.boot` file that preloads all needed
modules.

**vm.args**

    -mode embedded

**dream.toml equivalent**

None at the file rung; the mode comes from the erl-flags surface. When
using the daemon's trailing-flags form:

    dreamvm daemon -- -mode embedded

**Production recommendation**

Use `embedded` for production releases built with `mix release` or `relx`.
The `.boot` script preloads all application modules at startup; the code
server never needs to search the disk at runtime. Benefits:

- Module-not-found errors surface at boot, not mid-request.
- Eliminates the latency spike on first call to a not-yet-loaded module.
- Prevents dynamic code loading from an operator error (wrong `--pa` flag,
  path typo).

For development or exploratory nodes, `interactive` (the default) is more
convenient, as modules load on first use without an explicit preload step.

When using `embedded` mode, ensure every module the application references
is included in the `.boot` script's preload list. A missing module causes
a `undef` at runtime that is harder to diagnose than a boot failure.

---

## 11. sys.config stack

### `-config path`: sys.config inclusion

**Support: HONORED**

OTP semantics: `erl -config path` loads `path.config` (note: OTP appends
`.config` to a path that does not already end with `.config`) and merges
its `[{AppName, [{Key, Value}]}]` terms into the application environment
table. Multiple `-config` flags are accepted and their entries merge in
order; later entries override earlier ones for duplicate keys.

DREAM: the `--sys-config FILE` daemon flag is the typed equivalent. The
`vm.args` `-config path` entry is also honoured when passed through the
`-- -config path` trailing-flags form. The OTP auto-discovery path
(release-directory detection) additionally loads `sys.config` when a
`releases/<vsn>/` directory structure is detected.

**vm.args**

    -config /etc/myapp/sys.config

**dream.toml equivalent**

None at the file rung. The daemon flag is:

    dreamvm daemon --sys-config /etc/myapp/sys.config

**Production recommendation**

For `mix release` deployments, release-directory discovery loads
`releases/<vsn>/sys.config` automatically when DREAM detects the standard
layout. No explicit `-config` is needed in those cases.

For bespoke deployments or layered config (base config + environment-
specific overlay):

    -config /etc/myapp/base.config
    -config /etc/myapp/prod.config

Entries in `prod.config` override `base.config` for the same app+key.

---

## 12. Node naming

### `-sname name` / `-name name@host`: node name

**Support: HONORED**

OTP semantics:

| Flag | Format | Scope |
| ---- | ------ | ----- |
| `-sname name` | Bare name (no `@host`); host is the local short hostname. | Short distribution: nodes communicate only within the same DNS domain. |
| `-name name@host` | Full name with a resolvable hostname or IP. | Long distribution: nodes communicate across any network. |

Absent means a non-distributed node (`nonode@nohost`).

DREAM: parsed from `vm.args` and from the `-- -name` / `-- -sname` trailing-
flags form. The `${VAR}` substitution applies at parse time so
`-name myapp-${POD_IP}@cluster.local` works with the Kubernetes downward
API. Wired into the node identity and EPMD registration.

**vm.args**

    -name n1@127.0.0.1
    -setcookie mycluster

**dream.toml equivalent**

    [node]
    name = "n1@127.0.0.1"
    cookie = "mycluster"

**Daemon CLI equivalent**

    dreamvm daemon --name n1@127.0.0.1 --cookie mycluster

**Production recommendation**

Prefer long names (`-name name@host`) for any production cluster. Short
names (`-sname`) restrict connectivity to the local DNS domain and cause
hard-to-debug split-brain scenarios when nodes are on different subnets.

For Kubernetes deployments, use the pod IP via the downward API to avoid
DNS caching issues:

    -name myapp-${POD_IP}@myapp.svc.cluster.local

Or set via environment:

    DREAM_NODE=myapp-${POD_IP}@myapp.svc.cluster.local

Always set the cookie explicitly in production. An absent cookie falls
back to `~/.erlang.cookie` (auto-minted if missing); a shared explicit
cookie in a `dream.toml` or sealed secret is the correct cluster posture.
Set `[node] cookie_mode = "fail_if_missing"` to make a missing cookie
a hard boot error rather than a silent auto-mint.

---

## 13. dream.toml equivalents at a glance

| vm.args flag | dream.toml key | Precedence note |
| ------------ | -------------- | --------------- |
| `+P N` | `[limits] max_processes = N` | vm.args wins when `--vm-args` supplied |
| `+Q N` | `[limits] max_ports = N` | vm.args wins |
| `+S N` | `[vm] schedulers = N` | vm.args wins |
| `+t N` | `[limits] max_atoms = N` | vm.args wins |
| `+e N` | `[limits] max_ets_tables = N` | vm.args wins |
| `+A N` | `[vm] async_threads = N` | vm.args wins |
| `+zdbbl N` | none yet | vm.args / trailing flags only |
| `+Bd / +Bi / +Bc` | none yet (STORED) | vm.args / trailing flags only |
| `+W i/w/e` | none (honored via `error_logger` mapping) | vm.args / trailing flags only |
| `+pc latin1/unicode` | none | vm.args / trailing flags only |
| `-shutdown_time N` | `[vm] shutdown_timeout = "30s"` (or `{kernel, [{shutdown_timeout, N}]}` in `sys.config`) | CLI / vm.args beat `dream.toml` |
| `-mode embedded` | none (erl-flags / vm.args only) | vm.args / trailing flags |
| `-config path` | via `--sys-config` flag | `--sys-config` beats vm.args |
| `-name name@host` | `[node] name = "name@host"` | CLI / vm.args beat `dream.toml` |
| `-sname name` | `[node] name = "name"` | CLI / vm.args beat `dream.toml` |
| `-setcookie cookie` | `[node] cookie = "cookie"` | CLI / vm.args beat `dream.toml` |

See the [unified configuration reference](../configuration.md#precedence-ladder)
for the complete 8-rung precedence ladder (`cli` > `env` > `runtime-file` >
`dream.local.toml` > `[targets.*]` > `[profiles.*]` > base `dream.toml` >
defaults). `vm.args` entries feed the CLI rung (via `--vm-args`); explicit CLI
flags win over them.

---

## 14. Common production patterns

### Large process count (messaging hub / presence server)

A node routing 100 000+ concurrent WebSocket connections or running a
per-user gen_server:

    # vm.args
    +P 2097152
    +Q 262144
    -mode embedded
    +Bi
    -shutdown_time 30000

    # dream.toml
    [project]
    start_apps = ["my_app"]

    [limits]
    max_processes = 2097152
    max_ports = 262144

Monitor headroom via:

    erlang:system_info(process_count)     % current process count
    erlang:system_info(process_limit)     % ceiling (+P value)
    erlang:system_info(port_count)        % current port count
    erlang:system_info(port_limit)        % ceiling (+Q value)

### Dist-heavy workload (cluster message router)

A node that routes a high volume of cross-node messages (RPC calls,
pg group messages, custom protocols):

    # vm.args
    +zdbbl 8192
    +P 1048576
    +Bi
    -shutdown_time 15000

The distribution buffer (`+zdbbl`) allows bursts of up to 8 MB per
channel before backpressure engages. Watch
`erlang:system_info(dist_buf_busy_limit)` and dist channel stats to
verify the value is appropriate.

    # dream.toml
    [node]
    seed_nodes = ["n2@myhost", "n3@myhost"]
    transport = "tls"
    port_range = [9100, 9100]

    [node.tls]
    cert = "/etc/dream/node.pem"
    key = "/etc/dream/node.key"
    ca = "/etc/dream/ca.pem"
    verify = "mutual"

### Embedded mode for releases

The standard posture for a `mix release` or `relx` build:

    # vm.args (generated by mix release)
    -mode embedded
    +Bi
    -shutdown_time 30000
    +P 1048576

    # dream.toml alongside the release
    [project]
    start_apps = ["my_app"]

    [node]
    name = "${RELEASE_NODE}"
    cookie = "${RELEASE_COOKIE}"

With embedded mode, every module must be in the `.boot` preload list.
DREAM detects the standard `releases/<vsn>/` layout and loads `sys.config`
and `vm.args` automatically when `dreamvm daemon` is started from the release
root, matching `erl`'s behaviour.

### Kubernetes liveness / readiness probes

Enable the health probe listener so k8s probes work without relying on
the Phoenix port (which may be slow to accept during boot):

    # dream.toml
    [observability]
    health_bind = "0.0.0.0:9090"

Or via environment (preferred for per-pod configuration):

    DREAM_HEALTH_BIND=0.0.0.0:9090

The `/healthz` endpoint returns 200 as soon as the daemon's network
stack is bound (liveness). The `/readyz` endpoint returns 200 only when
all `start_apps` entries have reached the `running` state (readiness).
Use separate probe paths in the k8s manifest:

    livenessProbe:
      httpGet:
        path: /healthz
        port: 9090
      initialDelaySeconds: 5
      periodSeconds: 5

    readinessProbe:
      httpGet:
        path: /readyz
        port: 9090
      initialDelaySeconds: 10
      periodSeconds: 3

Use `dreamvm daemon --check` as a deployment-time configuration gate before
starting the long-lived process.

---

## 15. Mailbox memory and `max_heap_size`

Mailboxes in DREAM have no message-count cap (matching OTP);
`erlang:system_monitor/2` `long_message_queue` is an observation watermark, not
a rejection limit. Bounding runaway memory growth uses `max_heap_size` and
`message_queue_data` (alongside the node-wide `[limits] max_memory` ceiling in
`dream.toml`):

- **`max_heap_size`:** Accepted by `erlang:process_flag/2`, `erlang:spawn_opt/2`,
  and `erlang:system_flag/2` (and defaulted from
  `[limits] default_max_heap_words` in `dream.toml`). Pass either a non-negative
  word integer (`0` disables the limit) or a map with keys `size`, `kill`,
  `error_logger`, and `include_shared_binaries`. Omitted map flags inherit the
  current system defaults, unknown map keys are ignored, and a nonzero `size`
  below `min_heap_size` raises `badarg`. When a process exceeds its cap with
  `kill => true`, it exits with reason `killed`; with `error_logger => true`,
  DREAM logs OTP's `maximum heap size reached` report (with DREAM heap sizes
  and currently an empty stacktrace).
- **`message_queue_data`:** Both `on_heap` (default) and `off_heap` are honored
  on `erlang:process_flag/2`, `erlang:spawn_opt/2`, `erlang:process_info/2`,
  and `erlang:system_info/1`. Setting `off_heap` keeps waiting mailbox messages
  and exclusive magic references excluded from `max_heap_size` checks, letting
  a process survive transient mailbox bursts while bounding its active working
  heap.
