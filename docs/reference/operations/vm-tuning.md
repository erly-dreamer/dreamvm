# DREAM VM tuning reference

How to tune DREAM for production workloads using OTP `vm.args` flags and
[`dreamvm.toml`](../configuration.md) knobs. Each flag carries a support level:

- **HONORED:** Parsed and applied; changes VM runtime behavior.
- **PARTIAL:** Parsed and applied for a subset of OTP behavior (noted in the row
  and detailed section below).
- **STORED:** Parsed, validated, and readable via `erlang:system_info/1`, while
  the underlying subsystem does not yet act on the value.
- **ACCEPTED:** Parsed for OTP launcher flag compatibility without changing
  daemon runtime behavior or exposing an `erlang:system_info/1` readback.
- **IGNORED:** Accepted without warning because it is harmless or superseded by
  DREAM's architecture.

Unrecognized `+` flags warn by default and fail startup when
`DREAMVM_STRICT_VM_FLAGS=1` is set. Build capability queries are compile-time
facts rather than tuning flags: `erlang:system_info(lock_checking)` and
`lock_counting` return `false`; `debug_compiled` reflects Rust's
`debug_assertions`, and `build_type` / `emu_type` report `debug` or `opt`.

See also: [Unified `dreamvm.toml` configuration](../configuration.md),
[`dreamvm` CLI reference](../dreamvm-cli.md) (including build-time
`--codegen`, `--shake`, and `--snapshot`), and [Deployment](deployment.md).

## Flag and `dreamvm.toml` summary

`vm.args` entries feed the CLI rung via `--vm-args` (above `dreamvm.toml`,
below explicit CLI flags). See the
[8-rung precedence ladder](../configuration.md#discovery-and-precedence-ladder).

| `vm.args` flag | Support | Default / range | `dreamvm.toml` equivalent | Notes |
| --- | --- | --- | --- | --- |
| `+P N` | HONORED | `1,048,576` (`1,024..=134,217,727`) | `[limits] max_processes` | Rounded up to power of two except at max; `+P legacy` / `+Plegacy` accepted as no-op; malformed values fail startup. |
| `+Q N` | HONORED | `65,536` (`1,024..=134,217,727`) | `[limits] max_ports` | Also ensure OS `ulimit -n` / `LimitNOFILE` is at least as large; `+Q legacy` accepted as no-op. |
| `+S N` / `+S N:M` | PARTIAL | Host CPUs (`1..=1,024`) | `[vm] schedulers` (total only) | Accepts `:M`, `N:`, `0`, and negative deltas; see [Scheduler topology](#scheduler-topology-s). |
| `+t N` | HONORED | `1,048,576` (`8,192..=2,147,483,647`) | `[limits] max_atoms` | Fixed at startup; exhaustion raises catchable `error:system_limit` instead of aborting the VM. |
| `+e N` | HONORED | `65,536` (`1..=2,147,483,647`) | `[limits] max_ets_tables` | Maximum concurrent ETS tables. |
| `+A N` | HONORED | `1` (or `ERL_THREAD_POOL_SIZE`, `1..=1,024`) | `[vm] async_threads` | Sets daemon async I/O Tokio worker count; out-of-range `+A` fails startup while env is clamped. |
| `+zdbbl N` | HONORED | `1,024` KiB | `vm.args` / trailing flags only | Per-connection distribution send busy limit; suspends senders and emits `{monitor, Pid, busy_dist_port, Node}`. |
| `+Bd` / `+Bi` / `+Bc` | STORED | `+Bd` | `vm.args` / trailing flags only | Readable via `erlang:system_info(break_ignored)`; daemons still handle both `SIGTERM` and `SIGINT` gracefully. |
| `+W i\|w\|e` | HONORED | `w` | `vm.args` / trailing flags only | Controls legacy `error_logger:warning_map/0` (`w` warning, `e` error, `i` info). |
| `+pc latin1\|unicode` | HONORED | `latin1` | `vm.args` / trailing flags only | Controls `io:printable_range/0`, `~tp`, `io_lib:printable_list/1`, and log formatting (`VmConfig::unicode_printable_range(true)` in Rust). |
| `-shutdown_time N` | HONORED | `0` (unbounded, ms) | `--shutdown-time MS` (`[vm] shutdown_timeout` is host/SDK config only) | A positive `N` is handed to `init`, which forces remaining processes to stop when it fires. A native `-shutdown_time 0` in the launch arguments starts an immediate timeout in `init`, whereas `--shutdown-time 0` omits `-shutdown_time` and drains without bound. Also set `TimeoutStopSec=` / `terminationGracePeriodSeconds` as the hard wall-clock kill boundary. |
| `-mode embedded\|interactive` | HONORED | `interactive` | `vm.args` / `-- -mode embedded` | `embedded` disables on-demand disk loading and requires `.boot` preloads. |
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

For Phoenix/LiveView workloads, each WebSocket connection typically uses 1 to 3
processes (connection, channel, presence) and 1 port slot. Size `+P` with
20-30% headroom above peak live processes, and match `+Q` with OS `ulimit -n`
or `LimitNOFILE`.

### Scheduler topology (`+S`)

`+S N` sets `N` normal schedulers (`erlang:system_info(schedulers)`), and
`+S N:M` creates `N` workers while reporting `M` online
(`erlang:system_info(schedulers_online)`). When a scheduler is taken offline
via `+S N:M` or `erlang:system_flag(schedulers_online, M)`, DREAM evacuates
eligible unbound runnable BEAM processes onto online schedulers (`0..M`) while
parking processes explicitly bound to the offline scheduler until it comes back
online. Non-migrable scheduler-local work (native Rust processes attached to
that scheduler home, BEAM processes with an active timer on that scheduler's
timer wheel, or suspended continuations) remains on the local worker so nothing
is stranded.

Embedded Rust VMs configure the same topology via `SchedulerTopology::new(n)`
(`VmConfig::schedulers(n)`) or `SchedulerTopology::with_online(total, online)`.

For OTP compatibility, `erlang:system_info(dirty_cpu_schedulers)` and
`dirty_cpu_schedulers_online` track the normal scheduler total and online
count (and `erlang:system_flag(dirty_cpu_schedulers_online, N)` updates
readback proportionally), though DREAM does not run a separate dirty-CPU thread
pool.

In containers with a CPU quota (for example, a 4-CPU Kubernetes limit on a
32-core host), set `+S 4` or `[vm] schedulers = 4` to avoid oversubscribing.
Keep at least 2 schedulers on distributed nodes so distribution traffic has
headroom beside user work.

### Atom table capacity (`+t`)

Atoms are never garbage-collected. Standard OTP boot uses roughly 10,000 atoms,
so values near the 8,192 minimum fail boot. When the table fills, DREAM keeps
running rather than aborting the OS process (see
[intentional deviations](../otp-parity-gaps.md#intentional-deviations)):
`list_to_atom/1`, `binary_to_atom/1,2`, and `binary_to_term/1,2` raise
`error:system_limit`, module loads needing a new atom return
`{error, system_limit}` (or `undef` on autoload), and existing atoms keep
resolving. Monitor `erlang:system_info(atom_count)` and fix dynamic atom
creation with `binary_to_existing_atom/2` before raising `+t`.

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
timer. Without the option, a `-shutdown_time` in the launch arguments applies
unchanged, and without either the drain is unbounded.

`dreamvm.toml` `[vm] shutdown_timeout` is resolved in
`dreamvm config effective` for host and SDK consumers; the daemon does not
read it, and no kernel `shutdown_timeout` setting supplies the deadline. Also
configure a finite OS stop timeout in your service manager (`TimeoutStopSec=`
in `systemd` or `terminationGracePeriodSeconds` in Kubernetes, for example
`35s`) as the hard wall-clock kill boundary, which covers a stall that `init`'s
timer cannot, such as a boot that has not finished.

Use `-mode embedded` for production `mix release` or `relx` deployments so
missing modules fail at boot rather than mid-request and first-call latency
spikes are eliminated.

## Mailbox memory and `max_heap_size`

Mailboxes in DREAM have no message-count cap (matching OTP);
`erlang:system_monitor/2` `long_message_queue` is an observation watermark, not
a rejection limit. Bound runaway memory growth with `max_heap_size`,
`message_queue_data`, and node-wide `[limits] max_memory` in `dreamvm.toml`:

- **`max_heap_size`:** Accepted by `+hmax`, `erlang:process_flag/2`,
  `erlang:spawn_opt/2`, and `erlang:system_flag/2` (`[limits] default_max_heap_words`
  in `dreamvm.toml` is resolved in `dreamvm config effective` for host/SDK
  consumers; `dreamvm daemon` sets the live default from `+hmax` or
  `erlang:system_flag(max_heap_size, ...)`). Pass a non-negative word integer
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

Monitor headroom inside the node:

```erlang
erlang:system_info(process_count),
erlang:system_info(process_limit),
erlang:system_info(port_count),
erlang:system_info(port_limit).
```

### Cluster message router with mTLS

```text
# vm.args
+zdbbl 8192
+P 1048576
+Bi
```

```toml
# dreamvm.toml
[node]
name = "n1@myhost"
cookie_mode = "fail_if_missing"
seed_nodes = ["n2@myhost", "n3@myhost"]
transport = "tls"
port_range = [9100, 9100]

[node.tls]
cert = "/etc/dream/node.pem"
key = "/etc/dream/node.key"
ca = "/etc/dream/ca.pem"
verify = "mutual"
```

### Kubernetes node naming and probes

In a StatefulSet backed by a headless Service, give every pod a unique,
dialable per-pod DNS name (matching [Deployment](deployment.md#distributed-pods))
and an explicit cookie rather than falling back to `$HOME/.erlang.cookie`:

```text
# vm.args
-name my_app@${POD_NAME}.my-app-headless.prod.svc.cluster.local
```

```sh
DREAMVM_NODE="my_app@${POD_NAME}.my-app-headless.prod.svc.cluster.local"
DREAMVM_COOKIE_MODE=fail_if_missing
DREAMVM_HEALTH_BIND=0.0.0.0:9090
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

Run `dreamvm daemon --config dreamvm.toml --check` as a pre-deploy gate before
rolling pods or restarting services.
