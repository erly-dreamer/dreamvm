# Diagnose a running DREAM node

Start with the visible symptom, make one observation, and narrow the problem
before enabling high-volume traces. DREAM writes normal runtime logs to stderr
unless `[logging] file` or `DREAM_LOG_FILE` sends them to a file.

Commands below use the installed `dreamvm` executable. See the
[command-line guide](dreamvm-cli-help.md) for the complete command surface and
[operator observability](operator-observability.md) for logging and crashdump
configuration.

## The node does not start

Validate the launch without starting the VM:

```console
$ dreamvm daemon --config dream.toml --check
```

Common failures include an unreadable config file, an incomplete distribution
TLS configuration, a malformed EPMD address, a port already in use, or a boot
script that names a missing module. The error on stderr should identify the
field or resource involved.

If validation passes but boot fails while running BEAM code, enable exception
and dispatch events for one reproduction:

```console
$ DREAM_LOG='dreamvm_sched::exceptions=trace,dreamvm_interp::dispatch=trace' \
    dreamvm daemon --config dream.toml
```

Dispatch tracing emits an event for every cross-module call. Each event carries
the resolving dispatch as structured fields, in this shape:

```text
TRACE dreamvm_interp::dispatch: dispatch site="CallExt" module="lists" function="member" arity=2 outcome="intercept" pid=42
```

The leading timestamp and target prefix vary with the configured log format;
the stable contract is the trailing fields. `site` is the dispatch site
(`CallExt`, `CallExtOnly`, `Apply`), `module`/`function`/`arity` is the
resolved target, and `outcome` is one of `bif`, `process_bif`, `intercept`,
`user_module`, `autoload`, or `undef`. Filter on `pid`, `module`, or `outcome`
to narrow a busy capture. Keep the capture short.

## A node cannot join the cluster

First verify the target from a separate process:

```console
$ dreamvm cluster ping target@host --cookie "$COOKIE"
$ dreamvm cluster nodes target@host --cookie "$COOKIE"
```

Then check:

- The node names use the intended long-name or short-name form.
- Both sides use the same cookie.
- EPMD resolves the target node and distribution port.
- The configured distribution port is reachable through the firewall.
- Every node in a TLS distribution cluster trusts the same CA and presents a
  certificate valid for its configured identity.

Listener and node-up traces help distinguish handshake failures from later
routing failures:

```console
$ DREAM_LOG='dreamvm_bif_inet::listener_close=trace,dreamvm_bif_ssl::listener_close=trace,dreamvm_node::nodeup=trace' \
    dreamvm daemon --config dream.toml
```

## Cross-node messages do not arrive

Confirm that the peer is connected, then trace the outbound route:

```console
$ DREAM_LOG='dreamvm_distribution::dist_send=trace,dreamvm_process::send=trace' \
    dreamvm daemon --config dream.toml
```

The process trace shows how DREAM resolved the destination. The distribution
trace shows whether the encoded message reached an active peer route.

For `pg`-based group traffic, add the payload and ETS-shim targets:

```console
$ DREAM_LOG='dreamvm_distribution::pg_payload=trace,dreamvm_ets::pg_shim=trace' \
    dreamvm daemon --config dream.toml
```

These payload events are diagnostic summaries, not a durable audit log.

## A process stops making progress

Trace asynchronous work being armed and resumed:

```console
$ DREAM_LOG='dreamvm_resources::trap=trace,dreamvm_sched::trap_resume=trace,dreamvm_sched::exceptions=trace' \
    dreamvm daemon --config dream.toml
```

An arm without a corresponding resume points toward an unresolved operation.
Repeated exceptions usually mean a caller is waiting on a process that keeps
crashing and restarting.

If the wait is still unexplained, capture a short dispatch trace and filter by
pid or module:

```console
$ DREAM_LOG='dreamvm_interp::dispatch=trace' dreamvm daemon 2>dream-trace.log
$ rg 'pid=42|module="my_app"' dream-trace.log
```

## Requests become slow

Begin with normal `info` or `debug` logs. If the delay crosses an async
boundary, enable the trap targets shown above. If it crosses distribution,
enable `dreamvm_distribution::dist_send=trace`.

Use dispatch tracing only long enough to isolate the module or call path. It
records every dispatch and can itself distort a busy workload. For repeatable
performance work, use the maintained benchmark and profiling guides rather
than treating a trace-heavy production run as a benchmark.

## Memory keeps growing

Ask which class of object is retaining memory:

- Use BEAM process introspection, when available to the application, to inspect
  message queue lengths and process memory.
- Inspect ETS table sizes and check for caches without an eviction policy.
- Compare trap-arm and trap-resume events for asynchronous work that never
  completes.
- Capture a crashdump with `SIGUSR1` and inspect its process, ETS, port, module,
  scheduler, memory, and distribution sections.

```console
$ kill -USR1 "$DREAM_PID"
$ dreamvm crashdump erl_crash.dump.cbor | jq '.processes[] | select(.message_queue_len > 0)'
```

If the retained memory is outside the BEAM-visible state, reproduce it under a
Rust allocation profiler and include the profile with the bug report.

## The daemon crashed

Keep both the runtime log and crashdump. With the default crashdump format,
DREAM writes an OTP-compatible `erl_crash.dump` and a CBOR dump in the same
directory. The text file is for OTP-compatible readers; `dreamvm crashdump`
renders the CBOR file as JSON.

Include the DREAM version, launch configuration with secrets removed, the
crash reason, and the smallest known reproduction when reporting the fault.

## Useful trace targets

Set `DREAM_LOG` to a comma-separated `tracing` filter. These are the most useful
high-volume diagnostic targets currently exposed by the runtime:

| Target | Events |
| --- | --- |
| `dreamvm_interp::dispatch` | Cross-module call resolution |
| `dreamvm_interp::send` | Interpreter send operations |
| `dreamvm_process::send` | Process-table destination resolution |
| `dreamvm_sched::exceptions` | Raised BEAM exceptions |
| `dreamvm_resources::trap` | Async operation arm events |
| `dreamvm_sched::trap_resume` | Async operation resume events |
| `dreamvm_code_server::boot_image` | Optional image rejection and same-source raw fallback |
| `dreamvm_code_server::load` | Per-module preparation timing and image admission outcome |
| `dreamvm_distribution::dist_send` | Outbound distribution routing |
| `dreamvm_distribution::pg_payload` | Summaries of `pg` protocol payloads |
| `dreamvm_node::nodeup` | Node-up delivery |
| `dreamvm_bif_inet::listener_close` | TCP listener shutdown |
| `dreamvm_bif_ssl::listener_close` | TLS listener shutdown |
| `dreamvm_ets::pg_shim` | ETS operations used by the `pg` compatibility path |

`DREAMVM_TRACE_DISPATCH` and `DREAMVM_TRACE_EXIT_TO` remain as legacy
diagnostic switches in a few paths. Prefer `DREAM_LOG` targets for new scripts;
they compose with normal filtering and structured output.
