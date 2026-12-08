# Diagnose a running DREAM node

A slow reply, a missing peer, and a failed boot leave different evidence.
Start with the symptom you're seeing. By default, the daemon writes runtime
logs to stderr, so on a managed service you'll find them in its journal unless
`[logging] file` or `DREAMVM_LOG_FILE` selects a file.

- [Check a failed boot](#the-node-does-not-start)
- [Diagnose a cluster join](#a-node-cannot-join-the-cluster) or [a missing message](#cross-node-messages-do-not-arrive)
- [Inspect a stalled process](#a-process-stops-making-progress) or [a slow request](#requests-become-slow)
- [Track memory growth](#memory-keeps-growing)
- [Inspect a crash](#the-daemon-crashed) or [choose a trace target](#useful-trace-targets)

## The node does not start

Run the check with the same base manifest, environment, and any `--config`
overlay the service uses.

```console
$ dreamvm daemon --manifest /etc/my_app/dreamvm.toml --check
```

A misspelled key, incomplete distribution TLS settings, or an invalid EPMD
address can fail this check. If it passes, boot the service and read stderr
for errors that require a running VM, such as a port already in use or a
module missing from the boot script. To follow module resolution during one
reproduction, enable the loader's trace events.

```console
$ DREAMVM_LOG='info,dreamvm_code_server::load=trace' \
    dreamvm daemon --manifest /etc/my_app/dreamvm.toml
```

The loader logs which compiled modules it finds in the application bundle
and on the code path. Match the module named in the startup error to its
lookup in that trace.

## A node cannot join the cluster

From the daemon host, set `COOKIE` to the distribution cookie for these
commands and replace `target@host` with the node name. Probe the target
from a separate process.

```console
$ dreamvm cluster ping target@host --cookie "$COOKIE"
$ dreamvm cluster nodes target@host --cookie "$COOKIE"
```

A `pong` means the probe reached and authenticated to that node. If it
returns `pang`, compare these settings on the two sides.

- Both nodes use matching long-name (`-name`) or short-name (`-sname`) mode.
- Both sides use the same distribution cookie. Check the [cookie lookup
  order](../configuration.md#cookie-precedence) for overrides.
- For EPMD-based discovery, both nodes can reach the registry at `[node] epmd`,
  and the target has registered its distribution port there.
- The configured distribution port (`ERL_DIST_PORT` or `[node] port_range`) is
  reachable through the firewall.
- Every node in a TLS distribution cluster trusts the same CA and presents a
  certificate valid for its configured identity (`[node.tls]`).

Enable the distribution trace target during a reproduction to see errors
from peer admission and connection setup.

```console
$ DREAMVM_LOG='info,dreamvm_cluster=debug' \
    dreamvm daemon --manifest /etc/my_app/dreamvm.toml
```

## Cross-node messages do not arrive

Check the sending node's view of its peers. Here `sender@host` is the node
that sent the message. The status command asks that node for its visible and
hidden connections.

```console
$ dreamvm cluster status sender@host --cookie "$COOKIE"
$ dreamvm erl -setcookie "$COOKIE" -remsh sender@host
```

If the destination appears in the peer list, inspect
`erlang:system_info(dist_ctrl)` in the attached shell. To follow a particular
message, enable a [trace session](profiling.md#dbg-recon_trace-and-redbug) on
the sending or receiving process. A successful ping establishes a connection
from the probe and says nothing about whether the original sender delivered
its message.

## A process stops making progress

From a terminal, query the affected node twice while the process is stalled.
Use the cookie file shared with that node. A pid is the identifier of one
BEAM process, so compare the same pid across samples.

```console
$ dreamvm top --node target@host --cookie-file "$HOME/.erlang.cookie" --sort mailbox
```

If unread messages accumulate while `EXEC_US` barely changes, inspect the
worker's current function and what reply it is waiting for. If execution
time climbs, profile the work it's doing. The reductions in the header
cover all schedulers. Running `dreamvm top` without `--node` or `--dump`
samples a new local VM.

To keep call history for the next occurrence, print the arming expression
for a worker registered as `my_worker`, then attach an Erlang shell.

```console
$ dreamvm debug arm-shadow my_worker --head 16 --tail 64
$ dreamvm erl -setcookie "$COOKIE" -remsh target@host
```

Evaluate the printed expression on the target node. After the worker has
handled the suspect request, take a snapshot from that same shell.

```erlang
dreamvm_debug:shadow_stack(my_worker, #{head => 16, tail => 64}).
dreamvm:snapshot(#{path => <<"worker.dump.cbor">>, tier => full}).
```

Once the snapshot call returns successfully, run `dreamvm debug rings
worker.dump.cbor` where the node wrote the file. The shadow ring preserves
tail calls that can disappear from an ordinary stack trace. Like
`arm-shadow`, the `freeze`, `thaw`, and `arm-context` commands print calls
to evaluate on the node. A successful freeze returns `{ok, LeaseId, Pids}`.
Use that lease ID to thaw early.

## Requests become slow

If a request spends time in native Rust code, enable fairness warnings
during a reproduction.

```console
$ DREAMVM_LOG='info,dreamvm::fairness=warn' dreamvm daemon --manifest /etc/my_app/dreamvm.toml
```

A warning names the native function and reports its measured CPU time and
overruns. For a repeatable workload, follow [Profiling and tuning](../../guides/observability-and-debugging/02-profiling-and-tuning.md)
to distinguish time spent waiting for a scheduler from time spent executing.

## Memory keeps growing

Ask which class of object is retaining memory:

- Use `dreamvm top --node target@host --cookie-file "$HOME/.erlang.cookie" --sort memory`
  to rank processes. In the target shell, `erlang:memory()` breaks VM memory
  down by category, including processes, binaries, ETS tables, atoms, and code.
- Inspect `process_info(Pid, [memory, message_queue_len, binary])` for actors
  accumulating unread mailbox messages or holding slices into large shared
  reference-counted binaries.
- Inspect `ets:all/0` and `ets:info/2` for tables without an eviction policy.
- For a point-in-time comparison, [request a live dump](observability.md#crashdumps)
  and use the path from the daemon's completion message. With the default
  filenames, this query lists processes that had unread messages.

```console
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

Export needs the compiled code for a zero-argument entry function that can
reproduce the incident. Keep that code with the scenario and compare its
replayed failure with the dump, as in [Time travel and forensics](../../guides/observability-and-debugging/03-time-travel-and-forensics.md).

Include the DREAM version (`dreamvm --version`), effective configuration with
secrets redacted (`dreamvm config effective`), the crash reason, and the
smallest known reproduction when reporting a fault.

## Useful trace targets

Set `DREAMVM_LOG` to a comma-separated host trace filter. It takes
precedence over `RUST_LOG`. For events that pass through the VM logger, the
[primary log threshold](observability.md#runtime-logs) applies first.

| Target | Events |
| --- | --- |
| `dreamvm_code_server::load` | Each `.beam` module resolved and prepared from bundles or code paths |
| `dreamvm::reload` | Live code-reload commits and module generation switches |
| `dreamvm::behaviour` | Behaviour callback signature warnings during live reload |
| `dreamvm::fairness` | Repeated CPU overruns in synchronous native functions |
| `dreamvm_cli::compat` | Compatibility translations and ignored OTP launcher flags |
| `dreamvm_cluster` | Distribution handshakes, peer reconnects, and node state changes |
| `dreamvm_bif_io` | Network reactor wake and inet polling warnings |
