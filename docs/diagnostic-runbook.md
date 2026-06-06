# DREAM diagnostic runbook

Operator-facing first-look guide. Each section maps a visible symptom
to the first knob to read, what it likely means, and what to do next.

Source: persona-2 finding from `docs/process/v0.5-readiness-walk.md`.

---

## Trace targets

DREAM's substrate diagnostics are developer-facing env vars. Each is
gated on `std::env::var(...)` at runtime and emits to stderr when set.

The full inventory from `docs/process/tracing-adoption-design.md`:

| Env var | What it traces | Volume |
| ------- | -------------- | ------ |
| `DREAMVM_TRACE_DISPATCH` | Every BIF / process-BIF / user-module call + return value | HOT |
| `DREAMVM_TRACE_TRAPS` | Trap arm / drain lifecycle (async BIF traps) | warm |
| `DREAMVM_TRACE_EXCEPTIONS` | Exception raises (class + reason) | cold |
| `DREAMVM_TRACE_EXIT_TO` | Exit signal delivery to a named process | warm |
| `DREAMVM_TRACE_SEND` | Every `!` send including remote routing decisions | HOT |
| `DREAMVM_TRACE_REF_TO_LIST` | `erlang:ref_to_list/1` calls (logger crash translator path) | warm |
| `DREAMVM_TRACE_MONITOR_NODES` | `net_kernel:monitor_nodes` subscription + nodeup/nodedown delivery | cold |
| `DREAMVM_TRACE_ETS_PG` | ETS shim lookups on the pg broadcast path | warm |
| `DREAMVM_TRACE_TAIL_RETURN` | Tail-call return values | HOT |
| `DREAMVM_TRACE_RETURN` | Non-tail return values | HOT |
| `DREAMVM_TRACE_FUNCINFO` | FuncInfo frames (call stack depth) | cold |
| `DREAMVM_TRACE_LISTENER_CLOSE` | TCP/TLS listener close + abort | cold |
| `DREAMVM_TRACE_DIST_SEND` | Outbound dist send (pid-routed and reg-name-routed) | warm |
| `DREAMVM_TRACE_NODEUP` | Nodeup delivery to monitor_nodes subscribers | warm |
| `DREAMVM_TRACE_PG_PAYLOAD` | pg sync message payload (cross-node pg broadcast path) | warm |

Hot targets produce one line per BEAM instruction or send. Use them
only in short bursts or with output piped to `grep`.

The `tracing`-crate migration (backlog item "Adopt the `tracing`
crate") will replace these env vars with `DREAM_LOG` / `RUST_LOG`
EnvFilter directives. Until that lands these env vars are the knobs.

---

## Symptom: daemon will not start / panics on boot

**You see:**

- Process exits immediately after the banner, or before it.
- Stderr contains `error: ...` from the daemon.
- Or: Rust panic backtrace on stderr.

**Check first:**

    dreamvm-cli daemon --config dream.toml --check

A `--check` run validates config, initialises logging, prints the
banner, and exits 0. If it fails, the error is a config issue, not
a runtime bug.

Common causes of startup failure:

| Symptom | Cause |
| ------- | ----- |
| `cannot read dream.toml: ...` | Config file missing or unreadable |
| `tls_cert`/`tls_key`/`tls_ca` parse error | Half-specified TLS section; all three keys must be present together |
| `--epmd-address must be a host:port address` | Malformed EPMD address |
| `dist listen/EPMD registration failed` | EPMD not running, or port already bound |
| `boot script: ...` | `.boot` file parse error or a `primLoad` for a missing module |
| Rust panic at startup | Internal DREAM bug; file an issue with the full panic trace |

If `--check` passes but the daemon still panics, add `DREAMVM_TRACE_EXCEPTIONS=1`
to see exactly which exception is raised at startup:

    DREAMVM_TRACE_EXCEPTIONS=1 dreamvm-cli daemon --config dream.toml

---

## Symptom: a node will not join the cluster

**You see:**

- `dreamvm-cli cluster ping n2@host --cookie ...` returns `pang`.
- Or: daemon log shows `seed n2@host not yet reachable (will retry)` and
  the seed never connects.

**Check first:**

1. Verify EPMD is running on the target host:
   `epmd -names` should list the target node.

2. Verify the cookie matches on both sides. A mismatched cookie gives
   a TLS/dist handshake failure; enable:

       DREAMVM_TRACE_LISTENER_CLOSE=1 dreamvm-cli daemon --config dream.toml

   Look for `inbound handshake failed: bad cookie` or TLS verify errors.

3. Verify TLS config is consistent across nodes. All nodes in a TLS
   cluster must use the same CA bundle. A cert/key mismatch surfaces as
   a TLS handshake error in the daemon log.

4. Check the dist listen port. If `--listen-port` or `[dist] port_min`
   is set, EPMD must resolve it. A firewall blocking that port is silent.

5. Enable nodeup tracing to see whether the handshake completes but
   the nodeup signal is not delivered:

       DREAMVM_TRACE_NODEUP=1 dreamvm-cli daemon ...

---

## Symptom: messages are not being delivered cross-node

**You see:**

- Cross-node `!` sends appear to succeed locally (no exception) but
  the remote process never receives the message.
- Phoenix PubSub broadcasts are not propagating to remote nodes.

**Check first:**

1. Enable dist-send tracing:

       DREAMVM_TRACE_DIST_SEND=1 dreamvm-cli daemon ...

   Each outbound send is logged with kind (`pid` or `reg_name`),
   target, and any routing error.

2. Verify the node is connected. Check `DREAMVM_TRACE_NODEUP=1` to
   confirm nodeup was delivered. A node that never completed the
   handshake silently drops all sends to it.

3. For pg-based broadcast (Phoenix.PubSub):

       DREAMVM_TRACE_ETS_PG=1 DREAMVM_TRACE_PG_PAYLOAD=1 dreamvm-cli daemon ...

   `TRACE_ETS_PG` traces ETS shim lookups on the pg-subscriber path;
   `TRACE_PG_PAYLOAD` traces the raw pg sync message across the wire.
   If the payload arrives but ETS lookup misses, the scope process on
   the receiver is not subscribed (a pg init bug).

4. If you suspect exit signals are eating the remote process:

       DREAMVM_TRACE_EXIT_TO=<registered-name> dreamvm-cli daemon ...

   Replace `<registered-name>` with the OTP-registered name of the
   target process (e.g. `phoenix_pubsub_pg`). The trace fires on every
   exit signal delivery to that name.

---

## Symptom: a process is stuck -- no progress on receive

**You see:**

- A BEAM process appears to park indefinitely on a receive.
- A Phoenix request times out without a log entry from the handler.
- `dreamvm-cli daemon` is running but requests hang.

**Check first:**

1. Rule out a blocking async BIF trap. If the process is waiting on an
   async syscall (TCP recv, TLS handshake, etc.) and the future is
   never polled, the process will wait forever:

       DREAMVM_TRACE_TRAPS=1 dreamvm-cli daemon ...

   Look for `trap arm` without a corresponding `trap drain` for the
   same process/BIF combination. A missing drain means the trap future
   is never resolving -- usually because the tokio runtime is not
   getting scheduled (the scheduler thread holds `block_in_place` too
   long, or is stuck in a sync BIF).

2. Enable dispatch tracing for a short burst (WARNING: very noisy):

       DREAMVM_TRACE_DISPATCH=1 dreamvm-cli daemon ... 2>&1 | head -500

   The last line before the output stops is the last instruction the
   process executed before parking.

3. Check for a restart-storm masking the wedge. A supervised process
   that crashes repeatedly (e.g. due to a BIF exception) can exhaust
   the supervisor's restart budget and leave its mailbox unread. Look
   for `[error] GenServer ... terminating` at high frequency in the
   daemon log. If you see that, the stuck process is probably the
   caller waiting for a reply from a crashing gen_server. Enable:

       DREAMVM_TRACE_EXCEPTIONS=1 dreamvm-cli daemon ...

   to see the exception at the crash site.

---

## Symptom: performance regression -- slow requests

**You see:**

- Request latency is much higher than expected.
- A Phoenix GET that should be <100ms takes seconds.

**Check first:**

1. Enable dispatch tracing only for a specific module to narrow the
   slow path (pipe to grep to reduce volume):

       DREAMVM_TRACE_DISPATCH=1 dreamvm-cli daemon ... 2>&1 | grep "module=phoenix"

2. Check for a blocking async BIF on the hot path.
   `DREAMVM_TRACE_TRAPS=1` shows trap arm/drain pairs; a long gap
   between `arm` and `drain` for a recv or send BIF is the bottleneck.

3. Check the reduction batch size. The daemon drives 4096 reduction
   slots per loop iteration before yielding to the dist-poll and IO
   driver. If the request needs more reductions than the batch allows
   and the idle sleep fires between batches (50ms), throughput collapses
   to ~12k scheduler ticks/second. This is a known v0.5 characteristic.

4. Check whether the Phoenix request is blocked on a cross-node call.
   `DREAMVM_TRACE_DIST_SEND=1` shows outbound sends; a missing reply
   from a remote node is a dist issue, not a scheduler issue.

---

## Symptom: memory grows unboundedly

**You see:**

- Daemon RSS grows continuously under load and does not stabilise.
- `ps aux` shows `dreamvm-cli` growing by hundreds of MB per hour.

**Check first:**

1. Check for a mailbox leak. A process whose mailbox grows without
   being drained (typically a gen_server whose `handle_info` does not
   match a message type) holds all accumulated messages in memory.
   This surfaces in OTP as `{message_queue_len, N}` on `process_info`;
   DREAM does not yet expose a `:observer_cli`-shape introspection
   path (see backlog "Operator observability surface"), so diagnosis
   today requires enabling:

       DREAMVM_TRACE_SEND=1 dreamvm-cli daemon ... 2>&1 | grep "no_proc\|mailbox"

   High volume of undelivered sends (no_proc) or sends to one pid
   accumulating without corresponding receives indicates a mailbox
   leak.

2. Check for ETS table growth. An ETS table used as an unbounded
   cache is a common growth pattern. Enable:

       DREAMVM_TRACE_ETS_PG=1 dreamvm-cli daemon ...

   and watch for repeated `insert` without `delete` or `select_delete`
   on the same table.

3. Check for accumulated async BIF futures. Each trap arm that never
   drains holds a live Future on the async BIF registry (a global
   `HashMap<Pid, PendingTrap>`). Under high trap rates, stale entries
   accumulate if the process exits without draining its trap.
   `DREAMVM_TRACE_TRAPS=1` will show arms without drains.

4. If none of the above isolates the growth, this is likely a Rust-
   side memory issue (leaked Arc, unbounded collection). Run under
   `heaptrack` or `valgrind --tool=massif` against a minimal
   reproduction. File an issue with the allocation trace.

---

## Quick reference: common first steps

| Symptom | First command |
| ------- | ------------- |
| Won't start | `dreamvm-cli daemon --check` |
| Config error | Read the `error: ...` line on stderr directly |
| Node won't join | `epmd -names`; check cookie; `DREAMVM_TRACE_LISTENER_CLOSE=1` |
| Message lost cross-node | `DREAMVM_TRACE_DIST_SEND=1` |
| PubSub not broadcasting | `DREAMVM_TRACE_ETS_PG=1 DREAMVM_TRACE_PG_PAYLOAD=1` |
| Process stuck on receive | `DREAMVM_TRACE_TRAPS=1` |
| Repeated crash/restart | `DREAMVM_TRACE_EXCEPTIONS=1`; look for `[error] GenServer` |
| Slow request | `DREAMVM_TRACE_TRAPS=1`; check trap arm-to-drain gap |
| Memory growing | `DREAMVM_TRACE_SEND=1`; check for accumulating sends |
| Daemon crashed / OOM | Read the crashdump; see `docs/operator-observability.md` (Crashdumps) |

---

## Journald / log destination

The daemon writes all OTP-layer log events through `dreamvm-logging`'s
ring buffer backend, which emits to stderr. To capture daemon output
under systemd:

    journalctl -u dreamvm -f

Or run the daemon with stderr redirected:

    dreamvm-cli daemon --config dream.toml 2>/var/log/dream/n1.log

The `[logging] level` key in `dream.toml` (or `--log-level` at the
CLI) gates which OTP-level events appear. Default is `notice`.
Substrate-level `DREAMVM_TRACE_*` output always goes to stderr
regardless of the log level.
