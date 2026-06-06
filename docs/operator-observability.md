# Operator observability

What DREAM exposes today for monitoring and diagnosing a running daemon.
This document is honest about the current surface: the substrate
instrumentation is developer-facing, and the operator-facing surface
on top of it is the next layer to build.

Cross-references:
- `docs/diagnostic-runbook.md` -- symptom-to-action first-look guide
- `docs/dreamvm-cli-help.md` -- the `crashdump` subcommand
- `docs/dream-toml-schema.md` -- `[logging]` and `[crashdump]` knobs

---

## What exists today

### Structured log output via `tracing`

DREAM uses the Rust `tracing` crate for all substrate-level instrumentation
and routes OTP-layer log events through it. The logging backend is
`dreamvm-logging`, which installs a `tracing-subscriber` at daemon start.

**Log destination:** stderr (always). All OTP-level log events and DREAM
substrate events go to stderr. To capture under systemd use journald
(`StandardError=journal`); for direct capture redirect stderr:

    dreamvm-cli daemon --config dream.toml 2>/var/log/dream/n1.log

**Log level control:**

    # Via CLI (highest precedence)
    dreamvm-cli daemon --log-level info --config dream.toml

    # Via environment
    DREAM_LOG_LEVEL=debug dreamvm-cli daemon --config dream.toml

    # Via dream.toml
    [logging]
    level = "info"   # emergency alert critical error warning notice info debug

    # Per-target (tracing EnvFilter, uses DREAM_LOG or RUST_LOG)
    DREAM_LOG=dreamvm_sched=debug,dreamvm_distribution=trace dreamvm-cli daemon ...

The OTP 8-level scale (`emergency` .. `debug`) maps onto tracing's 5 levels:
`emergency/alert/critical/error` -> ERROR, `warning` -> WARN,
`notice/info` -> INFO, `debug` -> DEBUG. The original OTP level is preserved
as a `otp.level` field in the structured event so no information is lost.

### Substrate diagnostic trace vars

The environment variables below predate the `tracing` migration and emit
raw lines to stderr when set. They are developer-facing: each can produce
high volume and is not suitable for steady-state production use. Use them in
short bursts or pipe through `grep`.

| Env var | What it traces | Volume |
| ------- | -------------- | ------ |
| `DREAMVM_TRACE_DISPATCH` | Every BIF / process-BIF / user-module call + return | HOT |
| `DREAMVM_TRACE_TRAPS` | Trap arm / drain lifecycle (async BIF traps) | warm |
| `DREAMVM_TRACE_EXCEPTIONS` | Exception raises (class + reason) | cold |
| `DREAMVM_TRACE_EXIT_TO` | Exit signal delivery to a named process | warm |
| `DREAMVM_TRACE_SEND` | Every `!` send including remote routing decisions | HOT |
| `DREAMVM_TRACE_REF_TO_LIST` | `erlang:ref_to_list/1` calls | warm |
| `DREAMVM_TRACE_MONITOR_NODES` | `net_kernel:monitor_nodes` subscription + nodeup/nodedown | cold |
| `DREAMVM_TRACE_ETS_PG` | ETS shim lookups on the pg broadcast path | warm |
| `DREAMVM_TRACE_TAIL_RETURN` | Tail-call return values | HOT |
| `DREAMVM_TRACE_RETURN` | Non-tail return values | HOT |
| `DREAMVM_TRACE_FUNCINFO` | FuncInfo frames (call stack depth) | cold |
| `DREAMVM_TRACE_LISTENER_CLOSE` | TCP/TLS listener close + abort | cold |
| `DREAMVM_TRACE_DIST_SEND` | Outbound dist send (pid-routed and reg-name-routed) | warm |
| `DREAMVM_TRACE_NODEUP` | Nodeup delivery to monitor_nodes subscribers | warm |
| `DREAMVM_TRACE_PG_PAYLOAD` | pg sync message payload (cross-node pg broadcast path) | warm |

The full first-look guide using these vars is in `docs/diagnostic-runbook.md`.

**Note:** when the *Adopt the `tracing` crate* substrate cleanup item lands
(see backlog *Substrate architecture cleanups*), these env vars will be
superseded by `DREAM_LOG` / `RUST_LOG` `EnvFilter` directives, which are the
clean long-term operator knob. The env vars are the knobs until then.

### In-memory log ring buffer

`dreamvm-logging` maintains a bounded in-memory ring buffer of recent
formatted log events (default capacity: 1024 events, configurable via
`dream.toml [logging] ring_capacity`). The ring buffer is:

- Read by the `dreamvm-cli crashdump` reader: the `recent_log` section of a
  CBOR crashdump contains the events captured at the time of the fatal fault.
- Not exposed over a live query interface today (no HTTP or socket endpoint).

### Crashdumps

DREAM writes crashdumps on fatal faults (panic, OOM, or SIGUSR1 request)
when `[crashdump] enabled = true` in `dream.toml` (default: true).

**Default behaviour: both formats written side-by-side.**

    --crashdump-format both   # the default
    --crashdump-format text   # OTP-compatible text only
    --crashdump-format cbor   # DREAM CBOR only

The format knob can also be set in `dream.toml`:

    [crashdump]
    format = "both"   # text | cbor | both

See `docs/dream-toml-schema.md` (`[crashdump] format`) and
`docs/dreamvm-cli-help.md` (`--crashdump-format`).

#### OTP-compatible text format (`erl_crash.dump`)

The text file is parseable by `crashdump_viewer:start/1` and `:recon` dump
tools. It follows the same section syntax as the C BEAM's crash writer:

- `=erl_crash_dump:0.5` header, `Created` timestamp, `Slogan`, `System version`
- `=atoms` block with the atom table
- `=proc:<Pid>` per process: `State`, `Name`, `Spawned as`, `Current call`,
  `Message queue len`, `Reductions`, `Stack+heap`, `OldHeap`
- `=mod:<name>` per module: `Current size`, `Old size`
- `=end` terminator

This format is the right choice when using any OTP-ecosystem tooling that
knows how to read a crash dump file.

**Reading with `crashdump_viewer` (Erlang/OTP Observer):**

    # Start the viewer, pointing at the DREAM text dump
    erl -noshell -run crashdump_viewer start erl_crash.dump

**Reading with `:recon`:**

    # In an IEx or erl shell with recon available
    :recon.get_state(:crashdump_reader)   # after pointing recon at the file

#### DREAM CBOR format (`erl_crash.dump.cbor`)

The CBOR file is the DREAM-native format: machine-readable, compact,
schema-versioned. `dreamvm-cli crashdump` converts it to JSON on stdout.

Schema sections (mirrors the OTP `erl_crash.dump` section set):

| Field | Description |
| ----- | ----------- |
| `reason` | Fatal fault reason string |
| `created` | Unix timestamp of the dump |
| `slogan` | OTP-style slogan line |
| `system_version` | DREAM release identifier |
| `atom_count` | Number of atoms interned at dump time |
| `processes[]` | Per-process snapshot (see below) |
| `modules[]` | Per-module snapshot: `name`, `current_size_bytes`, `old_size_bytes` |
| `recent_log[]` | Ring-buffer events captured at fault time |

Per-process fields (`processes[]` entries):

| Field | Description |
| ----- | ----------- |
| `pid` | Process identifier string |
| `state` | Scheduler state (`Running`, `Waiting`, etc.) |
| `name` | Registered name (if any) |
| `spawned_as` | Initial call MFA recorded at spawn |
| `current_function` | MFA resolved from dispatch_module + ip at dump time |
| `message_queue_len` | Mailbox depth |
| `reductions` | Cumulative reduction count |
| `stack_heap_words` | Young + old heap size in machine words |

The per-process and module snapshot fields were wired in the crashdump
buildout (per-process fields + module info, and the module-table union
that ensures both code-server and register_module paths appear).

#### Format comparison

| | OTP text (`erl_crash.dump`) | DREAM CBOR (`erl_crash.dump.cbor`) |
| - | - | - |
| **Tooling** | `crashdump_viewer`, `:recon`, `grep` | `dreamvm-cli crashdump`, `jq` |
| **Human-readable** | Yes | No (binary; use `dreamvm-cli crashdump` to render) |
| **Machine-parseable** | Fragile (line-oriented text) | Structured (schema-versioned CBOR) |
| **Schema evolution** | OTP 0.5 tag set (fixed) | Versioned; DREAM-controlled |
| **Queryable with `jq`** | No | Yes (via JSON conversion) |
| **Ecosystem tool compat** | Full (OTP standard) | DREAM-only |
| **Automation pipelines** | Hard | Natural |

Use the text format when you want to read the dump with standard OTP tools.
Use the CBOR format when you want to query the dump programmatically or pipe
it into an alerting / incident pipeline.

The default (`both`) gives you both files at zero extra cost -- pick the
one that fits your workflow.

#### jq workflow: extracting per-process data from the CBOR

Convert the CBOR dump to JSON, then query with `jq`:

    # Top-level reason and timestamp
    dreamvm-cli crashdump erl_crash.dump.cbor | jq '{reason, created}'

    # All processes with non-empty mailboxes
    dreamvm-cli crashdump erl_crash.dump.cbor \
      | jq '.processes[] | select(.message_queue_len > 0) | {pid, name, message_queue_len}'

    # Most-reductions process (likely the crash site)
    dreamvm-cli crashdump erl_crash.dump.cbor \
      | jq '[.processes[]] | sort_by(-.reductions) | first | {pid, current_function, reductions}'

    # All loaded modules with size
    dreamvm-cli crashdump erl_crash.dump.cbor \
      | jq '.modules[] | {name, current_size_bytes}'

    # Recent log events at fault time
    dreamvm-cli crashdump erl_crash.dump.cbor | jq '.recent_log[]'

#### Migration note for OTP operators

Operators familiar with the OTP `crashdump_viewer` workflow can use
DREAM's text format directly -- the file is written to `erl_crash.dump`
in the configured path directory, which is the conventional filename
`crashdump_viewer:start/1` looks for. No workflow change is required.

The CBOR file (`erl_crash.dump.cbor`, same directory) is an additive
DREAM feature. Nothing in the OTP toolchain reads it; it exists for
automated pipelines and programmatic post-mortem queries.

---

## What does NOT exist yet

The following observability surfaces are **not** implemented in v0.6. Each is
marked with its planned target.

### Prometheus-shape `/metrics` scrape endpoint

There is no HTTP endpoint exposing process count, message queue depth, ETS
table sizes, scheduler utilisation, or dist-link health in a Prometheus-
compatible format.

This is the highest-value missing operator surface. The shape is clear:
a lightweight HTTP listener (separate from the Phoenix endpoint) exposing
`/metrics` in the text exposition format. The substrate foundation (tracing
spans around the scheduler tick, ETS access, dist send) is the prerequisite.
(v0.6+ work)

### Structured journald output

All daemon output is unstructured text lines on stderr. journald captures it
verbatim. There is no `SD_JOURNAL_SEND` integration, no structured fields
(pid, level, module, correlation id), and no log format switching to JSON
for log aggregation pipelines.

The tracing-subscriber `json` feature is compiled in and available; the
missing piece is an env-driven format selector (`DREAM_LOG_FORMAT=json`
or similar) so log aggregators can parse the output without a grep-based
field extractor.  (v0.6+ work)

### `:observer_cli`-shape process introspection

There is no `:observer_cli`, `:observer`, or equivalent real-time
introspection path. An operator cannot query:

- Live process list with reduction count, message queue length, current function
- ETS table sizes and memory footprint
- Scheduler utilisation per scheduler thread
- Port / socket inventory
- Distribution link status

`dreamvm-cli cluster ping` and `dreamvm-cli cluster nodes` probe
reachability from the outside, but there is no control-plane IPC socket that
would allow a `dreamvm-cli inspect` command to attach to a running daemon's
internal state.  (v0.6+ work)

### Telemetry event aggregation

`:telemetry` events (Phoenix request timing, Bandit connection counts,
Ecto query durations) are emitted by OTP applications and pass through as
log events where they log. DREAM does not aggregate, transform, or export
them as metrics. A telemetry-to-metrics bridge (e.g. `TelemetryMetricsPrometheus`)
needs the `/metrics` endpoint above as its sink.  (v0.6+ work)

---

## Summary: current operator surface

| Surface | Status |
| ------- | ------ |
| Structured log to stderr (tracing-based) | Available |
| Log level control (env + CLI + dream.toml) | Available |
| Per-target log filtering (DREAM_LOG / RUST_LOG) | Available |
| Substrate trace vars (DREAMVM_TRACE_*) | Available (developer-facing) |
| In-memory recent-event ring buffer | Available (crashdump only) |
| CBOR crashdump on fatal fault | Available (`dreamvm-cli crashdump`) |
| OTP text crashdump (`erl_crash.dump`) | Available (`crashdump_viewer`, `:recon`) |
| Dual-format dump (`--crashdump-format both`) | Available (default) |
| Prometheus `/metrics` endpoint | Not yet (v0.6+) |
| Structured journald output | Not yet (v0.6+) |
| Live process / ETS / scheduler introspection | Not yet (v0.6+) |
| Telemetry event aggregation | Not yet (v0.6+) |
