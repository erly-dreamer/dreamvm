# Operator observability

DREAM provides structured runtime logs, per-target trace filtering, a bounded
recent-event buffer, live diagnostic crashdumps, and OTP-compatible text
crashdumps. This page describes the current operator surface and its limits.

For symptom-driven troubleshooting, start with the
[diagnostic runbook](diagnostics.md). Configuration fields are documented
in the [unified `dream.toml` configuration reference](../configuration.md).

## Runtime logs

Without a file target, DREAM writes logs to stderr so program output on stdout
stays clean. Set a primary level with the CLI, environment, or configuration:

```console
$ dreamvm daemon --log-level info --config dream.toml
$ DREAM_LOG_LEVEL=debug dreamvm daemon --config dream.toml
```

```toml
[logging]
level = "info"
```

The eight event levels are `emergency`, `alert`, `critical`, `error`,
`warning`, `notice`, `info`, and `debug`; thresholds also accept `all` and
`none`. DREAM applies the resolved startup threshold to OTP's primary logger
and the VM-local Rust backend. It is also the default host subscriber
directive. Explicit DREAM sources take precedence in this order:
`--log-level`, `DREAM_LOG_LEVEL`, `[logging] level`; an existing
`kernel.logger_level` in `sys.config` is the compatibility fallback, followed
by `notice`.

The original OTP level remains attached to bridged events. A later
`logger:set_primary_config/2` call changes that VM's BEAM logger, as it does on
OTP, but does not rewrite the VM's native Rust threshold or the process-global
subscriber. An embedding application can configure each VM backend separately
and remains in control of the one global subscriber.

Use `DREAM_LOG` for per-target filtering. It takes precedence over `RUST_LOG`,
which lets an embedding application keep its own Rust logging policy:

```console
$ DREAM_LOG='dreamvm_host_runtime=debug,dreamvm_cluster=trace' \
    dreamvm daemon --config dream.toml
```

These directives filter events that reach the host subscriber. They cannot
restore an OTP or native event already rejected by its VM-local primary
threshold.

Trace-level runtime targets can emit an event per dispatch or message. Enable
them for bounded investigations, not steady-state production logging. The
[diagnostic runbook](diagnostics.md#useful-trace-targets) lists useful
targets and the events they carry.

## File and JSON output

`DREAM_LOG_FILE` or `[logging] file` sends logs to an append-only file. An
unwritable file produces a warning and falls back to stderr. Optional
`rotate_bytes` and `rotate_files` settings provide size-based rotation:

```toml
[logging]
format = "json"
file = "/var/log/dream/api.log"
rotate_bytes = "100MiB"
rotate_files = 5
```

`DREAM_LOG_FORMAT=json` overrides the configured text or JSON format. JSON
output preserves structured event fields for journald forwarding and log
aggregation; DREAM does not call the native journald API directly. Each event
is one JSON object with these stable field names, so a shipper parser can match
the shape without per-event tuning:

```json
{"timestamp":"2026-01-15T10:23:01.123456Z","level":"WARN","target":"dreamvm_node::runtime","fields":{"message":"embedded inbound distribution handshake failed","error":"handshake rejected"}}
```

The `fields` object carries the event message plus any structured fields the
event attached (`error` here). The `target` is the emitting module path, which
is the value a `DREAM_LOG` filter directive matches.

## Recent-event buffer

DREAM retains a bounded ring of recent formatted events. Its
default capacity is 1024 and `[logging] ring_capacity` changes it. The buffer is
included in DREAM's CBOR crashdump. It is not currently exposed through a live
query endpoint.

## Crashdumps

Crashdumps are enabled by default. An uncaught daemon panic writes a dump, and
under `dreamvm daemon`, `SIGUSR1` requests a live dump without stopping the VM
(the `erl` launchers halt with a dump, as OTP does):

```console
$ kill -USR1 "$DREAM_PID"
```

Choose the output with `--crashdump-format text|cbor|both` or
`[observability.crashdump] format`. The default is `both`.

| Format | Use |
| --- | --- |
| OTP text (`erl_crash.dump`) | Existing OTP-compatible dump readers and direct inspection |
| DREAM CBOR | Structured post-mortem queries through `dreamvm crashdump` |

The text encoder follows OTP crashdump section syntax and is regression-tested
through the `erly-crashdump` parser. That proves parser compatibility; it does
not imply that every OTP diagnostic tool supports every DREAM-specific field.

The CBOR format carries versioned process, module, ETS, port, scheduler,
memory, distribution, recent-log, and build-information data. Native build
entries retain their source and explicit `rustler_shim` choice, so a
post-mortem can distinguish a compatibility-shim crate from a DREAM-native
crate. Render it as JSON:

```console
$ dreamvm crashdump erl_crash.dump.cbor | jq '{slogan, created}'
$ dreamvm crashdump erl_crash.dump.cbor \
    | jq '.processes[] | select(.message_queue_len > 0) | {pid, registered_name, message_queue_len}'
$ dreamvm crashdump erl_crash.dump.cbor \
    | jq '[.processes[]] | sort_by(.reductions) | reverse | first'
```

Each dump is one JSON object with a `slogan`, `created`, and a `processes`
array whose entries carry `pid`, `registered_name`, `reductions`, and
`message_queue_len`. A small fragment shows the shape the queries above filter
on:

```json
{
  "slogan": "Received SIGUSR1",
  "created": "2026-01-15T10:23:01Z",
  "processes": [
    {"pid": "<0.50.0>", "registered_name": "my_app_worker", "reductions": 1284502, "message_queue_len": 3}
  ]
}
```

The configured crashdump path and exact side-by-side filenames are described
in the [unified `dream.toml` configuration reference](../configuration.md#crashdump-table).

## OS monitoring (`os_mon`)

OTP's `os_mon` application runs with native service backends on Linux:

- **`cpu_sup`:** Reads `/proc/loadavg` for load averages and `/proc/stat` for
  CPU utilization, supporting `detailed` and `per_cpu` deltas tracked per
  monitored caller (baselines are removed automatically when the calling
  process exits).
- **`memsup`:** Caches `/proc/meminfo` byte readings, configuration, and memory
  alarms. `get_system_memory_data/0` maps byte keys `total_memory`,
  `free_memory`, `available_memory`, `buffered_memory`, `cached_memory`
  (`Cached + SReclaimable`), `total_swap`, `free_swap`, and
  `system_total_memory`. In `get_memory_data/0`, `Worst` currently returns
  `{<0.0.0>, Processes::live_bytes()}` (or `undefined` when
  `memsup_system_only` is `true`); VM-wide per-process selection remains open.
- **`disksup`:** Reads `/proc/mounts` and calls safe `statvfs(2)`, returning
  OTP's KiB size and GNU `df` capacity percentage shapes and raising
  `{disk_almost_full, _}` alarms. Network filesystems and `squashfs` mounts are
  skipped, while `overlay`, `tmpfs`, and `devtmpfs` are retained.

Operational caveats:

- **Linux-only backend:** Non-Linux operating systems return OTP's dummy
  fallback shapes (`0`, `[]`, `[{"none", 0, 0}]`).
- **Unresponsive mounts:** `disksup` invokes `statvfs(2)` synchronously on
  local mount entries, so an unresponsive local mount can stall a sample call.

## External probes

`dreamvm daemon --healthz-addr HOST:PORT` exposes `/healthz` and `/readyz` for
process and orchestration probes. `dreamvm cluster ping` and
`dreamvm cluster nodes` query distribution reachability from another process.

These are health and connectivity probes, not a metrics API.

## Current limits

DREAM does not yet provide:

- a Prometheus-compatible `/metrics` endpoint;
- a live DREAM control socket for process, ETS, port, or scheduler queries;
- a native journald transport;
- automatic aggregation or export of application `:telemetry` events.

BEAM libraries may provide some introspection through the compatible runtime
surface. Their current coverage is tracked separately from DREAM's native
operator API; do not assume that an OTP library and a DREAM-native endpoint are
the same facility.
