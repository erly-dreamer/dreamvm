# Diagnose a running DREAM node

Start with the visible symptom, make one observation, and narrow the problem
before enabling high-volume traces. DREAM writes normal runtime logs to stderr
unless `[logging] file` or `DREAMVM_LOG_FILE` sends them to a file.

Commands below use the installed `dreamvm` executable. See the
[command-line reference](../dreamvm-cli.md) for the complete command surface,
the [debugging guide](../../guides/debugging.md) for interactive inspection,
and [operator observability](observability.md) for logging and crashdump
configuration.

## The node does not start

Validate the effective configuration without starting the VM:

```console
$ dreamvm config check
$ dreamvm daemon --config dreamvm.toml --check
```

Common failures include an unreadable or unknown key in `dreamvm.toml`, an
incomplete distribution TLS configuration, a malformed EPMD address, a port
already in use, or a boot script that names a missing module. The error on
stderr identifies the field or resource involved.

If validation passes but boot fails while resolving or loading BEAM modules,
enable module-load and runtime debug events for one reproduction:

```console
$ DREAMVM_LOG='dreamvm_code_server::load=trace,dreamvm_host_runtime=debug' \
    dreamvm daemon --config dreamvm.toml
```

`dreamvm_code_server::load` emits an event as each module is resolved and
prepared from embedded bundles or code paths, making it straightforward to see
which application or module failed during startup.

## A node cannot join the cluster

First verify the target from a separate process:

```console
$ dreamvm cluster ping target@host --cookie "$COOKIE"
$ dreamvm cluster nodes target@host --cookie "$COOKIE"
```

Then check:

- Both nodes use matching long-name (`-name`) or short-name (`-sname`) mode.
- Both sides use the same cookie (and pass `-setcookie` from a single source;
  duplicate `-setcookie` flags fall back to `$HOME/.erlang.cookie`).
- EPMD resolves the target node and distribution port (`[node] epmd_mode`).
- The configured distribution port (`ERL_DIST_PORT` or `[node] port_range`) is
  reachable through the firewall.
- Every node in a TLS distribution cluster trusts the same CA and presents a
  certificate valid for its configured identity (`[node.tls]`).

Enabling cluster and network debug logs distinguishes handshake failures from
later routing failures:

```console
$ DREAMVM_LOG='dreamvm_cluster=debug,dreamvm_bif_io=debug' \
    dreamvm daemon --config dreamvm.toml
```

## Cross-node messages do not arrive

Confirm that the peer appears in `erlang:nodes/0` via `dreamvm cluster nodes`,
then attach a remote shell or inspect BEAM message and distribution state using
standard `:trace` sessions (see [profiling and tracing](profiling.md)):

```console
$ dreamvm erl -setcookie "$COOKIE" -remsh target@host
```

Inside the attached shell, inspect `erlang:system_info(dist_ctrl)` or start an
isolated `trace:session_create/3` session on the sending or receiving PID to
confirm whether messages leave the local process and arrive at the peer.

## A process stops making progress

Inspect live process state first. To capture tail-call history before taking a
dump, print the `dreamvm_debug:shadow_stack/2` call with
`dreamvm debug arm-shadow`, evaluate that `beam_call` on the live node (via a
remote shell or RPC), then capture a snapshot and inspect its rings:

```console
$ dreamvm top --node target@host --cookie "$COOKIE"
$ dreamvm debug arm-shadow my_worker
$ dreamvm erl -setcookie "$COOKIE" -remsh target@host
# Inside the remote shell, evaluate the printed beam_call:
#   dreamvm_debug:shadow_stack(my_worker, #{head => 16, tail => 64}).
# On the daemon host, request a live dump via the service manager and wait for
# the non-empty dump write to finish before inspecting:
$ systemctl kill -s USR1 my_app.service
$ until [ -s /var/log/dream/erl_crash.dump.cbor ]; do sleep 0.2; done
$ dreamvm debug rings /var/log/dream/erl_crash.dump.cbor
```

- `dreamvm debug arm-shadow`, `freeze`, `thaw`, and `arm-context` print the
  validated `dreamvm_debug:*` `beam_call` expression (and JSON with `--json`)
  rather than mutating the remote node directly; evaluating
  `dreamvm_debug:freeze/3` on the live node returns the `LeaseId` needed for
  `dreamvm debug thaw`.
- High mailbox queue length with zero reductions indicates a process blocked in
  selective `receive`, an external I/O wait, or a synchronous call to a peer
  that has not replied.
- Rising reductions with stalled responses point to a tight loop or repeated
  supervisor restarts; inside the remote shell, call
  `dreamvm_native:inspect_state/1,2` to inspect a native service's state or
  `dreamvm_debug:shadow_stack/1,2` to arm and read recent tail-call frames
  around the fault.

## Requests become slow

Begin with normal `info` or `debug` logs and check for cooperative slice
overruns:

```console
$ DREAMVM_LOG='dreamvm::fairness=debug,info' dreamvm daemon --config dreamvm.toml
```

`dreamvm::fairness` reports native functions whose synchronous work exceeded a
normal scheduler slice. For repeatable CPU and call-graph attribution, use
`:tprof`, `:eprof`, or Linux `perf` as described in
[profiling and tracing](profiling.md) rather than leaving `trace`-level logging
enabled in production.

## Memory keeps growing

Ask which class of object is retaining memory:

- Use `dreamvm top` or `erlang:memory/0` (`processes`, `binary`, `ets`, `atom`,
  `code`) to identify which memory category is growing.
- Inspect `process_info(Pid, [memory, message_queue_len, binary])` for actors
  accumulating unread mailbox messages or holding slices into large shared
  reference-counted binaries.
- Inspect `ets:all/0` and `ets:info/2` for tables without an eviction policy.
- Capture an on-demand crashdump with `SIGUSR1` and inspect its process, ETS,
  port, module, scheduler, memory, and distribution sections:

```console
$ kill -USR1 "$(pgrep -nx my_app)"
$ dreamvm inspect crashdump erl_crash.dump.cbor | jq '.processes[] | select(.message_queue_len > 0)'
```

## The daemon crashed

Keep both the runtime log and crashdump. With the default crashdump format
(`[observability.crashdump] format = "both"`), DREAM writes an OTP-compatible
`erl_crash.dump` and a CBOR dump (`erl_crash.dump.cbor`) in the same directory.
The text file works with OTP crashdump viewers; `dreamvm inspect crashdump`
renders the CBOR file as structured JSON, and `dreamvm debug export` can turn a
reproducible incident into a minimized `.sim.cbor` deterministic replay fixture:

```console
$ dreamvm inspect crashdump query --tier summary erl_crash.dump.cbor
$ dreamvm debug export --dump erl_crash.dump.cbor --pa _build/prod/lib/my_app/ebin --out incident.sim.cbor
```

Include the DREAM version (`dreamvm --version`), effective configuration with
secrets redacted (`dreamvm config effective`), the crash reason, and the
smallest known reproduction when reporting a fault.

## Useful trace targets

Set `DREAMVM_LOG` (which takes precedence over `RUST_LOG` and `[logging] level`)
to a comma-separated `tracing` filter:

| Target | Events |
| --- | --- |
| `dreamvm_code_server::load` | Each `.beam` module resolved and prepared from bundles or code paths |
| `dreamvm::reload` | Live code-reload commits and module generation switches |
| `dreamvm::behaviour` | Behaviour callback signature warnings during live reload |
| `dreamvm::fairness` | Synchronous native functions exceeding a normal scheduler slice |
| `dreamvm_cli::compat` | Compatibility translations and ignored OTP launcher flags |
| `dreamvm_host_runtime` | VM boot, supervision integration, and native service lifecycle |
| `dreamvm_cluster` | Distribution handshakes, peer reconnects, and node state changes |
| `dreamvm_bif_io` | File, TCP/TLS socket, port, and `os_mon` I/O operations |
| `dreamvm_ets` | ETS table lifecycle and storage operations |
