# Operator observability

DREAM provides structured runtime logs, per-target trace filtering, a bounded
recent-event buffer, live diagnostic crashdumps, and OTP-compatible text
crashdumps. This page describes the current operator surface and its limits.

For symptom-driven troubleshooting, start with the
[diagnostic runbook](diagnostic-runbook.md). Configuration fields are documented
in the [`dream.toml` reference](dream-toml-schema.md).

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

The OTP levels `emergency`, `alert`, `critical`, `error`, `warning`, `notice`,
`info`, and `debug` map onto Rust `tracing` levels. The original OTP level is
retained on the event.

Use `DREAM_LOG` for per-target filtering. It takes precedence over `RUST_LOG`,
which lets an embedding application keep its own Rust logging policy:

```console
$ DREAM_LOG='dreamvm_sched=debug,dreamvm_distribution::dist_send=trace' \
    dreamvm daemon --config dream.toml
```

Trace-level runtime targets can emit an event per dispatch or message. Enable
them for bounded investigations, not steady-state production logging. The
[diagnostic runbook](diagnostic-runbook.md#useful-trace-targets) lists useful
targets and the events they carry.

## File and JSON output

`DREAM_LOG_FILE` or `[logging] file` sends logs to an append-only file. An
unwritable file produces a warning and falls back to stderr. Optional
`max_no_bytes` and `max_no_files` settings provide size-based rotation.

```toml
[logging]
format = "json"
file = "/var/log/dream/api.log"
max_no_bytes = 104857600
max_no_files = 5
```

`DREAM_LOG_FORMAT=json` overrides the configured text or JSON format. JSON
output preserves structured event fields for journald forwarding and log
aggregation; DREAM does not call the native journald API directly.

## Recent-event buffer

`dreamvm-logging` retains a bounded ring of recent formatted events. Its
default capacity is 1024 and `[logging] ring_capacity` changes it. The buffer is
included in DREAM's CBOR crashdump. It is not currently exposed through a live
query endpoint.

## Crashdumps

Crashdumps are enabled by default. An uncaught daemon panic writes a dump, and
`SIGUSR1` requests a live dump without stopping the VM:

```console
$ kill -USR1 "$DREAM_PID"
```

Choose the output with `--crashdump-format text|cbor|both` or
`[crashdump] format`. The default is `both`.

| Format | Use |
| --- | --- |
| OTP text (`erl_crash.dump`) | Existing OTP-compatible dump readers and direct inspection |
| DREAM CBOR | Structured post-mortem queries through `dreamvm crashdump` |

The text encoder follows OTP crashdump section syntax and is regression-tested
through the `erly-crashdump` parser. That proves parser compatibility; it does
not imply that every OTP diagnostic tool supports every DREAM-specific field.

The CBOR format carries versioned process, module, ETS, port, scheduler,
memory, distribution, recent-log, and build-information data. Render it as
JSON:

```console
$ dreamvm crashdump erl_crash.dump.cbor | jq '{slogan, created}'
$ dreamvm crashdump erl_crash.dump.cbor \
    | jq '.processes[] | select(.message_queue_len > 0) | {pid, registered_name, message_queue_len}'
$ dreamvm crashdump erl_crash.dump.cbor \
    | jq '[.processes[]] | sort_by(.reductions) | reverse | first'
```

The configured crashdump path and exact side-by-side filenames are described
in the [`dream.toml` reference](dream-toml-schema.md#crashdump-table).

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
