# Operator observability

Use the service log to follow a running node and a crashdump to keep the
evidence after it exits. Both Rust services and BEAM processes appear in
`dreamvm top`. For a live mailbox inspection, follow
[Metrics, logging, and top](../../guides/observability-and-debugging/01-metrics-logging-and-top.md).

- [Set log levels and trace filters](#runtime-logs)
- [Write JSON or rotate log files](#file-and-json-output)
- [Find recent events](#recent-event-buffer) and [inspect a crashdump](#crashdumps)
- [Read Linux host metrics](#os-monitoring-os_mon)
- [Probe liveness and readiness](#external-probes) and [check export options](#current-limits)

## Runtime logs

Without a file target, DREAM writes logs to stderr so program output on stdout
stays clean. Set a primary level with the CLI, environment, or configuration:

```console
$ dreamvm daemon --log-level info --manifest dreamvm.toml
$ DREAMVM_LOG_LEVEL=debug dreamvm daemon --manifest dreamvm.toml
```

```toml
[logging]
level = "info"
```

The eight event levels are `emergency`, `alert`, `critical`, `error`,
`warning`, `notice`, `info`, and `debug`; thresholds also accept `all` and
`none`. DREAM applies the resolved startup threshold to OTP's primary logger
and the VM-local Rust logger. For the daemon it also supplies the default host
trace filter. The daemon checks `--log-level`, then `DREAMVM_LOG_LEVEL`,
then `[logging] level`. If none is set, it uses `kernel.logger_level` from
`sys.config` when present and otherwise defaults to `notice`.

The original OTP level remains attached to bridged events. A later
`logger:set_primary_config/2` call changes that VM's BEAM logger, as it does on
OTP, but does not rewrite the VM's native Rust threshold or the process-global
subscriber. An embedding application can configure each VM backend separately
and remains in control of the one global subscriber.

Use `DREAMVM_LOG` for per-target filtering. It takes precedence over
`RUST_LOG`, which lets an embedding application keep its own Rust logging
policy:

```console
$ DREAMVM_LOG='info,dreamvm_code_server::load=trace' \
    dreamvm daemon --manifest dreamvm.toml
```

The loader emits directly to host tracing, as do the distribution and
scheduler fairness targets. The example works at the default VM level.
For OTP logger events or Rust `log` records emitted in a VM, both filters
matter. For example, `DREAMVM_LOG_LEVEL=debug DREAMVM_LOG=debug` admits
debug messages at startup and prints them at the host. A host filter alone
cannot recover messages the VM discarded.

Trace-level runtime targets can emit an event per dispatch or message. Enable
them for bounded investigations, not steady-state production logging. The
[diagnostic runbook](diagnostics.md#useful-trace-targets) lists useful targets
and the events they carry.

## File and JSON output

`DREAMVM_LOG_FILE` or `[logging] file` sends logs to an append-only file. If DREAM
can't open the file, it warns and continues on stderr. Set both
`rotate_bytes` and `rotate_files` for size-based rotation. Here the five
files include the active log.

```toml
[logging]
format = "json"
file = "/var/log/dream/api.log"
rotate_bytes = "100MiB"
rotate_files = 5
```

`DREAMVM_LOG_FORMAT=json` overrides `[logging] format`. Each line is a
JSON object. For example, this projection keeps the severity, emitting
target, and message while following the active log through rotation.

```sh
tail -F /var/log/dream/api.log | jq --unbuffered -c '{level, target, message: .fields.message}'
```

Use the `target` from a relevant event in a `DREAMVM_LOG` filter. Keep
the full `fields` object in your log shipper if you also need structured
details such as the function name or the error that triggered the event.

## Recent-event buffer

Each VM keeps recent events from its logger in a ring. By default it keeps
1,024 events, replacing the oldest when full. Set `[logging] ring_capacity`
to change the capacity. Query the `recent_log` section of a DREAM CBOR dump
to read the retained events.

## Crashdumps

With the default settings, an uncaught daemon panic writes a dump before
exit. On Unix, `SIGUSR1` requests a snapshot of a running `dreamvm daemon`
while the signal has its default daemon handling. Check how the process
started before sending the signal. On a `dreamvm erl` node, the default
`SIGUSR1` action halts the VM.

For a systemd service, signal its main process on the host. Read the journal
from the time of this request for the new `CBOR crashdump written to` message,
which gives the path after the write completes.

```console
$ systemctl kill --kill-whom=main -s USR1 my_app.service
$ journalctl -u my_app.service -n 20
```

In Kubernetes, if the daemon runs as PID 1 and the container includes
`kill`, request a dump from a specific pod and check that pod's log.

```console
$ kubectl exec my-app-0 -- kill -USR1 1
$ kubectl logs my-app-0 --tail=20
```

Use the reported path in `dreamvm inspect crashdump`. If the path is
relative, resolve it against the service's working directory. A previous
dump can already exist there when you request a new one. If the working
directory is read-only, set `[observability.crashdump] path` to an absolute
file in a writable state directory or mounted volume.

Set `--crashdump-format`, `DREAMVM_CRASHDUMP_FORMAT`, or
`[observability.crashdump] format` to `text`, `cbor`, or `both`.
With the default `both`, the text dump gets the configured path and the
CBOR dump adds `.cbor`. With a single format, its file takes the configured
path as written.

| Format | Use |
| --- | --- |
| OTP text (`erl_crash.dump`) | Existing OTP-compatible dump readers and direct inspection |
| DREAM CBOR | Structured post-mortem queries through `dreamvm inspect crashdump` |

Use `dreamvm inspect crashdump FILE` to render either format as JSON.
The CBOR dump also supports section queries and carries process, module,
ETS (in-memory table), port, scheduler, memory, distribution, recent-log,
and build data. In its native build entries, `rustler_shim` identifies crates
linked through Rustler. For a dump written with the default filenames, try
these queries.

```console
$ dreamvm inspect crashdump erl_crash.dump.cbor | jq '{slogan, created}'
$ dreamvm inspect crashdump erl_crash.dump.cbor \
    | jq '.processes[] | select(.message_queue_len > 0) | {pid, registered_name, message_queue_len}'
$ dreamvm inspect crashdump erl_crash.dump.cbor \
    | jq '.wait_profiles | max_by(.executing_ns) | {pid, executing_ns}'
$ dreamvm inspect crashdump query --tier summary erl_crash.dump.cbor
```

The CBOR rendering includes the reason (`slogan`), capture time (`created`),
and process rows. In this excerpt, the registered worker had three unread
messages when the daemon took the snapshot. For execution time, use the
`wait_profiles` query above. Per-process reductions are unavailable in these
snapshots.

```json
{
  "slogan": "Received SIGUSR1",
  "created": "Thu Jan 15 10:23:01 2026",
  "processes": [
    {"pid": "<0.50.0>", "registered_name": "my_app_worker", "message_queue_len": 3}
  ]
}
```

Compare the same worker across two captures to see whether its backlog grew.
Use the [crashdump settings](../configuration.md#crashdump-table) to change
the destination or bound the write time.

## OS monitoring (`os_mon`)

Start OTP's operating-system monitor with `application:ensure_all_started(os_mon)`
in the node's Erlang shell. Its Linux services report host measurements.

- **`cpu_sup`:** Reads `/proc/loadavg` for load averages and `/proc/stat` for
  CPU utilization, supporting `detailed` and `per_cpu` deltas tracked per
  monitored caller (baselines are removed automatically when the calling
  process exits).
- **`memsup`:** Caches `/proc/meminfo` byte readings, configuration, and memory
  alarms. `get_system_memory_data/0` maps byte keys `total_memory`,
  `free_memory`, `available_memory`, `buffered_memory`, `cached_memory`
  (`Cached + SReclaimable`), `total_swap`, `free_swap`, and
  `system_total_memory`. In `get_memory_data/0`, the `Worst` element is
  always `undefined`: the native worker does not sample individual processes,
  so it never reports a worker pid with a VM-wide byte count.
- **`disksup`:** On Linux, reads `/proc/mounts` and calls safe `statvfs(2)`.
  On macOS, queries `/bin/df -kP -T ufs,hfs,apfs` on a cancellable worker so
  periodic and per-path checks stay off the scheduler thread and match Apple
  APFS accounting. Both return OTP's KiB size and capacity percentage shapes
  and raise `{disk_almost_full, _}` alarms. It takes a first sample when it
  starts and then one per check interval, and `get_disk_data/0` returns the
  last stored sample (`[]` until the first one) without scanning. On Linux,
  network filesystems and `squashfs` mounts are skipped, while `overlay`,
  `tmpfs`, and `devtmpfs` are retained.

Operational caveats:

- **Platform coverage:** `memsup` and `cpu_sup` use Linux `/proc` backends;
  `disksup` supports Linux and macOS. Other operating systems return OTP's
  dummy fallback shapes (`0`, `[]`, `[{"none", 0, 0}]`).
- **Unresponsive mounts:** On Linux, `disksup` invokes `statvfs(2)`
  synchronously on local mount entries, so an unresponsive local mount can
  stall the worker's periodic check and `get_disk_info` calls.

## External probes

Enable HTTP probes with `dreamvm daemon --healthz-addr IP:PORT`,
`DREAMVM_HEALTH_BIND`, or `[observability] health_bind`. Once the listener
binds, `GET /healthz` returns `200` for as long as it serves, including
during teardown. It checks only that the listener can answer. During boot
`GET /readyz` returns `503`, then `200` after the requested applications and
distribution are ready.
It returns to `503` during teardown while the listener is still serving.
Use `dreamvm cluster ping PEER` for a separate check that distribution
accepts a connection with the probe's cookie.

## Current limits

For live process and scheduler data, connect over Erlang distribution with
`dreamvm top --node NODE`. There is no separate DREAM control socket or
built-in Prometheus `/metrics` endpoint. Applications using BEAM
`telemetry` can attach their own metrics exporter. Under systemd, capture
stderr in the journal to collect logs without a native journald transport.
