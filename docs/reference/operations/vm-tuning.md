# DREAM VM tuning reference

A BEAM scheduler runs many lightweight processes on one worker thread.
Use the same runtime settings for a Rust service or an Erlang or Elixir
application hosted on DREAM. If you're investigating a slowdown, the
[profiling and tuning walkthrough](../../guides/observability-and-debugging/02-profiling-and-tuning.md)
shows how to measure scheduler waits before changing a limit.

- [Look up a flag or its manifest setting](#flag-and-dreamvmtoml-summary)
- [Size process tables](#process-and-port-limits-p-q) and [scheduler pools](#scheduler-topology-s)
- [Set the shutdown deadline and code loading mode](#shutdown-deadline--shutdown_time-and-code-mode--mode)
- [Bound mailbox and heap memory](#mailbox-memory-and-max_heap_size)
- [Configure a production node](#common-production-patterns)

## Flag and `dreamvm.toml` summary

Pass `--vm-args FILE` to read OTP launcher settings. For overlapping launch
settings such as the node name, an explicit DREAM option wins, followed by
OTP flags (including `vm.args`), environment settings, and TOML. For
example, `+P` in `vm.args` overrides `[limits] max_processes`. The
[configuration reference](../configuration.md#discovery-and-precedence-ladder)
gives the order for environment variables, runtime overlays, and the base
manifest. Unknown `+` flags warn by default. Set `DREAMVM_STRICT_VM_FLAGS=1`
to catch them as startup errors.

**HONORED** means the setting changes runtime behavior. **PARTIAL** identifies
the subset described in the row. **STORED** means the VM exposes the value for
inspection, and **IGNORED** means the launcher accepts the flag without changing
behavior.

| `vm.args` flag | Support | Default / range | `dreamvm.toml` equivalent | Notes |
| --- | --- | --- | --- | --- |
| `+P N` | HONORED | `1,048,576` (`1,024..=134,217,727`) | `[limits] max_processes` | Rounded up to power of two except at max; `+P legacy` / `+Plegacy` accepted as no-op; malformed values fail startup. |
| `+Q N` | HONORED | `65,536` (`1,024..=134,217,727`) | `[limits] max_ports` | Also ensure OS `ulimit -n` / `LimitNOFILE` is at least as large; `+Q legacy` accepted as no-op. |
| `+S N` / `+S N:M` | PARTIAL | Host CPUs (`1..=1,024`) | `[vm] schedulers` (total only) | Accepts `:M`, `N:`, `0`, and negative deltas; see [Scheduler topology](#scheduler-topology-s). |
| `+t N` | HONORED | `1,048,576` (`8,192..=2,147,483,647`) | `[limits] max_atoms` | Fixed at startup; exhaustion raises catchable `error:system_limit` instead of aborting the VM. |
| `+e N` | HONORED | `65,536` (`1..=2,147,483,647`) | `[limits] max_ets_tables` | Maximum concurrent ETS tables. |
| `+A N` | HONORED | `4` for daemon, `1` for unnamed `erl` launches (`1..=1,024`) | `[vm] async_threads` | Sizes the Tokio worker pool for asynchronous work. Use `+S` to size BEAM schedulers. A configured count overrides an inherited `ERL_THREAD_POOL_SIZE`. |
| `+hmax N` | UNSUPPORTED | TOML defaults to `0` (unbounded) | `[limits] default_max_heap_words` | Set the default per-process heap limit in words in TOML. The daemon does not apply the OTP flag. |
| `+zdbbl N` | HONORED | `1,024` KiB | `vm.args` / trailing flags only | Per-connection distribution send busy limit; suspends senders and emits `{monitor, Pid, busy_dist_port, Node}`. |
| `+Bd` / `+Bi` / `+Bc` | STORED | `+Bd` | `vm.args` / trailing flags only | Readable via `erlang:system_info(break_ignored)`; daemons still handle both `SIGTERM` and `SIGINT` gracefully. |
| `+W i\|w\|e` | HONORED | `w` | `vm.args` / trailing flags only | Controls legacy `error_logger:warning_map/0` (`w` warning, `e` error, `i` info). |
| `+pc latin1\|unicode` | HONORED | `latin1` | `vm.args` / trailing flags only | Controls `io:printable_range/0`, `~tp`, `io_lib:printable_list/1`, and log formatting (`VmConfig::unicode_printable_range(true)` in Rust). |
| `-shutdown_time N` | HONORED | No deadline by default | `[vm] shutdown_timeout` | `--shutdown-time` wins over `-shutdown_time` (both milliseconds), then explicit TOML (integer seconds or duration string). See [zero values](#shutdown-deadline--shutdown_time-and-code-mode--mode). |
| `-mode embedded\|interactive` | HONORED | `interactive` | `vm.args` or trailing `-mode embedded` | `embedded` disables on-demand disk loading and requires `.boot` preloads. |
| `-config PATH` | HONORED | none | `--sys-config FILE` | Appends `.config` if absent; repeatable, last value wins. Overrides the release's `sys.config`, which release discovery reads first; `--sys-config` files override both. |
| `-name` / `-sname` | HONORED | `nonode@nohost` | `[node] name` | Supports `${VAR}` expansion; prefer `-name` in multi-subnet production clusters. |
| `-setcookie COOKIE` | HONORED | `$HOME/.erlang.cookie` | `[node] cookie` | Pair with `[node] cookie_mode = "fail_if_missing"` in production. |
| `+K true` | IGNORED | n/a | n/a | DREAM uses Tokio for host I/O. |

## Detailed behavior for key flags

### Process and port limits (`+P`, `+Q`)

When the process table reaches `+P`, spawns fail without crashing the VM:

- `spawn`, `spawn_link`, `spawn_monitor`, and `spawn_opt` (local or targeting
  `node()`) raise `error:system_limit` without creating links or monitors.
- `spawn_request` returns its reference, then delivers
  `{Tag, Ref, error, system_limit}` unless suppressed by `{reply, no}` or
  `{reply, success_only}`; remote spawn requests receive an `error, system_limit`
  reply while keeping the connection up.
- Each refused local spawn logs a `Too many processes` error report via
  `logger`, and spawning resumes once processes exit.

For a WebSocket service, measure processes and ports under peak connection
load. Each connection can create several BEAM processes, while listening
sockets and open files also need OS descriptors. Compare the observed peak
with both VM limits and the service's file descriptor limit.

### Scheduler topology (`+S`)

`+S N` sets `N` normal schedulers (`erlang:system_info(schedulers)`), and
`+S N:M` creates `N` workers while reporting `M` online
(`erlang:system_info(schedulers_online)`). When a scheduler is taken offline
via `+S N:M` or `erlang:system_flag(schedulers_online, M)`, DREAM evacuates
eligible unbound runnable BEAM processes onto online schedulers while
parking processes explicitly bound to the offline scheduler until it comes back
online. Non-migrable scheduler-local work (native Rust processes attached to
that scheduler home, BEAM processes with an active timer on that scheduler's
timer wheel, or suspended continuations) remains on the local worker so nothing
is stranded.

Embedded Rust VMs configure the same topology via `SchedulerTopology::new(n)`
(`VmConfig::schedulers(n)`) or `SchedulerTopology::with_online(total, online)`.

By default, `erlang:system_info(dirty_cpu_schedulers)` and
`erlang:system_info(dirty_cpu_schedulers_online)` follow the normal scheduler
counts. `+SDcpu` can change the counts DREAM reports. These queries support
OTP tooling even though DREAM runs without a separate dirty-CPU thread pool.

In containers with a CPU quota (for example, a 4-CPU Kubernetes limit on a
32-core host), set `+S 4` or `[vm] schedulers = 4` to avoid oversubscribing.
On a distributed node, include peer traffic in the load test when you
choose the scheduler count.

### Atom table capacity (`+t`)

Atoms are interned names that stay allocated for the life of the VM. Even a
standard boot can exhaust a limit near the 8,192 minimum. DREAM keeps the
node running when the table fills, as described in the [atom limit
contract](../otp-parity-gaps.md#intentional-deviations). Calls to
`list_to_atom/1`, `binary_to_atom/1,2`, and `binary_to_term/1,2` raise
`error:system_limit`, module loads needing a new atom return
`{error, system_limit}` (or `undef` on autoload), and existing atoms keep
resolving. Monitor `erlang:system_info(atom_count)` and fix dynamic atom
creation before raising `+t`. If input should name an atom you already know,
`binary_to_existing_atom/2` enforces that constraint.

### Distribution buffer busy limit (`+zdbbl`)

`+zdbbl N` sets the per-connection outbound buffer cap in KiB before senders
suspend (`nosuspend` refuses instead). Raise above the 1,024 KiB default only
when `busy_dist_port` events confirm transient distribution bursts rather than
a slow consumer.

### Shutdown deadline (`-shutdown_time`) and code mode (`-mode`)

`dreamvm daemon --shutdown-time MS` bounds the shutdown drain the way OTP's
`-shutdown_time` does: a positive `MS` is handed to `init`, which starts a
timer when shutdown begins and, if applications are still stopping when it
fires, forces the remaining processes to terminate. The option replaces any
`-shutdown_time` in the launch arguments. `--shutdown-time 0` is DREAM's way to
say "no deadline" and removes the flag, so the drain waits indefinitely; a
native `-shutdown_time 0` on an `erl` command line instead starts an immediate
timer. Without the option, a guest `-shutdown_time` applies unchanged. An
explicit `[vm] shutdown_timeout` supplies the deadline when both flags are
absent. TOML accepts nonnegative integer seconds or a string with `ms`, `s`,
`m`, or `h` units. A unitless string also counts seconds. For example,
`shutdown_timeout = 10`, `"10s"`, and `"10000ms"` specify the same duration.
Zero in TOML allows an unbounded drain, as does leaving all three unset. Also
configure a finite OS stop timeout in your service manager (`TimeoutStopSec=`
in `systemd` or `terminationGracePeriodSeconds` in Kubernetes, for example
`35s`) as the hard wall-clock kill boundary, which covers a stall that `init`'s
timer cannot, such as a boot that has not finished.

In `-mode embedded`, the boot script must load the modules your release
will call. A call to an omitted module can still fail at request time, so
exercise those entry points when validating the release.

## Mailbox memory and `max_heap_size`

Mailboxes in DREAM have no message-count cap (matching OTP);
`erlang:system_monitor/2` `long_message_queue` is an observation watermark, not
a rejection limit. Bound runaway memory growth with `max_heap_size`,
`message_queue_data`, and node-wide `[limits] max_memory` in `dreamvm.toml`:

- Set **`max_heap_size`** globally for daemon launches with
  `[limits] default_max_heap_words` in `dreamvm.toml` (the daemon does not
  apply OTP's `+hmax` launcher flag). At runtime, `erlang:system_flag/2`
  changes the default and `erlang:process_flag/2` or `erlang:spawn_opt/2`
  sets an individual process's limit. The Erlang calls accept a non-negative word integer
  (`0` disables the cap) or a map with keys `size`, `kill`, `error_logger`, and
  `include_shared_binaries`. Omitted keys inherit system defaults, unknown keys
  are ignored, and a nonzero `size` below `min_heap_size` raises `badarg`.
  Breaches with `kill => true` exit with `killed` and (when
  `error_logger => true`) log OTP's `maximum heap size reached` report;
  non-killing breaches (`kill => false`) do not emit a logger report today (see
  [OTP parity gaps](../otp-parity-gaps.md)).
- **`message_queue_data`:** Both `on_heap` (default) and `off_heap` are
  honored. Setting `off_heap` excludes waiting mailbox messages and exclusive
  magic references from `max_heap_size` checks, letting a process survive
  transient mailbox bursts while bounding its active working heap.

## Common production patterns

### High-connection WebSocket / presence node

For a release with a boot script, put the VM flags in its `vm.args`. You
can also set the process and port limits in your base manifest. If you
maintain a separate `vm.args` file, select it with `--vm-args FILE`.

```text
# vm.args
+P 2097152
+Q 262144
-mode embedded
+Bi
```

```toml
# dreamvm.toml
[project]
start_apps = ["my_app"]

[limits]
max_processes = 2097152
max_ports = 262144
```

Read the counts and limits together in the node's Erlang shell. This map
keeps every reading visible in the result.

```erlang
#{processes => erlang:system_info(process_count),
  process_limit => erlang:system_info(process_limit),
  ports => erlang:system_info(port_count),
  port_limit => erlang:system_info(port_limit)}.
```

Compare each count with its own limit during a connection burst. If ports
run out first, raising the process limit leaves the bottleneck in place.

### Cluster message router with mTLS

This node listens on port 9100, dials its seed peers, and checks their
certificates against the configured CA. Install a certificate for the
node's hostname and supply the shared distribution cookie before boot.

```text
# vm.args
+zdbbl 8192
+P 1048576
+Bi
```

```toml
# dreamvm.toml
[node]
name = "router@node1.example.com"
cookie_mode = "fail_if_missing"
seed_nodes = ["router@node2.example.com", "router@node3.example.com"]
transport = "tls"
port_range = [9100, 9100]

[node.tls]
cert = "/etc/dream/node.pem"
key = "/etc/dream/node.key"
ca = "/etc/dream/ca.pem"
verify = "mutual"
```

### Kubernetes node naming and probes

In a StatefulSet backed by a headless Service, expose the pod name as
`POD_NAME` through the Kubernetes downward API and supply the shared cookie
from a Secret. Set the [per-pod distribution identity](deployment.md#distributed-pods)
in `vm.args` or in the service environment.

```text
# vm.args
-name my_app@${POD_NAME}.my-app-headless.prod.svc.cluster.local
```

```sh
export DREAMVM_NODE="my_app@${POD_NAME}.my-app-headless.prod.svc.cluster.local"
export DREAMVM_COOKIE_MODE=fail_if_missing
export DREAMVM_HEALTH_BIND=0.0.0.0:9090
```

```yaml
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
```

With the shared cookie supplied by your service manager, run
`dreamvm daemon --manifest dreamvm.toml --check` in the deployment environment.
After boot, verify `/readyz` and the live limits before rolling the next pod.
