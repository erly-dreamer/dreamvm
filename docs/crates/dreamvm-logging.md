# dreamvm-logging

Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

`dreamvm-logging` connects OTP's logger to DREAM's host diagnostics. It owns
the handler shim loaded into the VM, a bounded recent-event buffer, Rust
logging adapters, subscriber setup, and DREAM's crashdump formats.

The crate is deliberately not an alternative implementation of `logger.erl`.
OTP's logger modules run normally and remain responsible for primary filters,
handler filters, formatter configuration, overload protection, and custom
handlers. DREAM adds `dreamvm_log_handler` to that chain so events also reach
the host-side ring and `tracing` subscriber.

## Public contract

### OTP handler bridge

`DREAMVM_LOG_HANDLER_BEAM` embeds the first-party `dreamvm_log_handler`
module. The boot preamble starts `logger_server` when necessary and registers
the module under the `dream_ring_buffer` handler id. The handler is additive:
OTP's `default` handler and application-installed handlers continue to run.

The callback serializes the standard event map
`#{level := Level, msg := Msg, meta := Meta}` with `term_to_binary/1` and
passes the binary to `dreamvm_internal:emit_log_event/1`. The internal lexical
BIF decodes the portable tree, renders the message, stores it in the current
VM's ring, and emits a host `tracing` event. This private wire payload keeps
the native bridge outside the resident process heap. Format messages use the
same `erly-io-lib` formatter as DREAM's `io:format` implementation. Malformed
formatting input falls back to a readable representation.
Flattened metadata follows `logger_formatter`: printable Latin-1 list values
are emitted as text, while non-printable lists and other terms retain their
structural rendering.

The lexical logging bridge is the ordinary crate surface. Composition roots
do not select a separate term ownership ABI.

An uncaught error-class exception enters the same OTP logger chain through an
emulator event. Before terminal cleanup retires the resident, the scheduler
captures only its pid, group leader, and raw `system_logger` destination.
Transient apply routing gets the exception first; a consumed result emits no
report. Otherwise the detached snapshot produces the standard five-element
`logger_proxy` event after retirement, preserving the dying process in `pid`
and its group leader in `gl` without retaining Process or Store authority. A
captured logger pid is revalidated at delivery, with OTP's registered `logger`
fallback if that pid has gone stale.

An uncaught BEAM exception from an original Rust process home uses the same
prepared report owner and post-close destination path. Its four-element
`logger_proxy` report event has label `{proc_lib, crash}` and the actual
owner's `pid`, `error_info`, dictionary ancestry and valid initial-call
metadata. This is the native diagnostic core, with an empty neighbour report
list, not a second proc_lib execution wrapper. The raw class, reason and stack
remain separate from the outward exit reason. Caught applications still
return their exception without emitting a terminal report. Native exit-class
report selection follows proc_lib: normal, shutdown and a two-field shutdown
tuple are quiet; other exits report their raw class, reason and stack. The
bounded root/tag observation does not traverse shutdown details. Ordinary BEAM
emulator reports retain their existing Error-or-Throw gate and format; forced
signal termination does not enter the exception-report producer.

The crate intercepts OTP's native `error_logger:warning_map/0` stub to read
the current VM's parsed `+W` setting. `get_format_depth/0` and `limit_term/1`
run as ordinary OTP `error_logger.beam` functions. They read the live kernel
application environment, clamp integer depths to OTP's minimum, and let an
invalid value raise the original `case_clause`. The kernel application
environment is the sole format-depth authority.

### Per-VM backend

Each VM owns a `Backend` containing:

- its rendered-event ring and capacity;
- Rust-side primary and per-target thresholds;
- Rust `LogHandler` extensions;
- compatibility state used by current VM integration tests.

The backend emits synchronously on the caller's thread. Handlers therefore
need to be quick and non-blocking. Ring insertion is bounded and evicts the
oldest event when full.

Rust-side primary and per-module thresholds are published as one immutable
snapshot. The `allow` hot gate takes no lock and performs one borrowed hash
lookup; rare configuration writes clone and atomically replace the snapshot
under a writer mutex.

The native `emit_log_event/1` bridge reads a bounded ETF payload produced by
the BEAM handler; no resident map storage escapes the lexical call.

The Rust handler registry is a DREAM extension, not OTP's handler registry.
Adding an extension with an existing id replaces it. BEAM applications use
`logger:add_handler/3`, whose duplicate-id and configuration semantics remain
owned by OTP.

### Severity mapping

OTP's eight levels map to `tracing` as follows:

- `emergency`, `alert`, `critical`, and `error` -> `ERROR`
- `warning` -> `WARN`
- `notice` and `info` -> `INFO`
- `debug` -> `DEBUG`

The original value is retained in the `otp.level` field. `TRACE` is available
for DREAM's native diagnostics but is not produced by an OTP level.

At CLI startup, one resolved threshold initializes OTP's primary logger and
the current VM's Rust backend; it also supplies the host subscriber's default
directive. `--log-level` and DREAM configuration override a compatible
`kernel.logger_level` from `sys.config`. Runtime
`logger:set_primary_config/2` remains an OTP operation: it changes that VM's
BEAM logger without mutating the native backend or process-global subscriber.

### Rust logging

`DreamLogBridge` adapts records from the Rust `log` facade. A context callback
may attach an explicit VM backend and process metadata. Scoped records enter
that VM's backend; unscoped records are host diagnostics and go only to
`tracing`. Interpreter slots and native Rust-process drives both publish their
own pid while application code runs.

Installing a `log` bridge is explicit because `log` permits one global logger
per process. The stock `dreamvm` executable and applications assembled by
`dreamvm build` install a current-VM bridge. An embedding application that
constructs VMs through the Rust SDK remains in control of its global logger;
it can install `DreamLogBridge::for_current_vm()` or provide a richer context
callback with `DreamLogBridge::with_context`.

`tracing` calls do not require this adapter. They use the process-global
subscriber directly.

### Subscriber and files

`init` and `init_with_target` install a process-global `tracing-subscriber`.
They are idempotent: if an embedder already installed a subscriber, they return
`false` and leave it alone.

Filter precedence is `DREAM_LOG`, then `RUST_LOG`, then the caller's default
directive. Output is text or newline-delimited JSON. Without a file target it
goes to stderr, keeping stdout available for application output. Files are
opened in append mode; an unwritable path warns and falls back to stderr.
Optional size-based rotation keeps the active file plus the configured number
of archives.

The operator-facing configuration and examples live in
[`docs/reference/operations/observability.md`](../reference/operations/observability.md) and the
[`dream.toml` reference](../reference/dream-toml-schema.md).

### Crashdumps

The crate owns the serializable `CrashDump` model and two encodings:

- a versioned CBOR representation read by `dreamvm crashdump` and rendered as
  JSON;
- OTP-shaped text produced through `erly-crashdump-encode`.

Composition roots populate the model using snapshots from the scheduler,
ProcessState, resident Store, code server, ETS, ports, distribution, memory counters, build
information (including each native entry's Rustler-shim choice), and
recent-event ring. Missing information remains absent or
empty; it is never invented. The text format follows OTP section syntax, but
DREAM-specific CBOR fields are not promised to work in every OTP diagnostic
tool. `Calling Thread` reports the scheduler that initiated capture when that
context is available; host-side captures retain the real thread name or id
instead of being mislabeled as scheduler 1. The `=atoms` section carries the
VM table's names, not only its `Atoms:` count, written from its last admission
backward the way `dump_atoms` walks `erts_atom_table`, so `crashdump_viewer`'s
atom page has something to read. Co-resident VMs share canonical atom identity
but cannot perturb one another's captured order.

## Boundaries

- OTP logger configuration belongs to `logger.beam` and its handlers. The
  Rust `Backend` is the host bridge, not a second authoritative copy.
- `VmConfig` parsing and precedence live in `dreamvm-config`; this crate
  consumes resolved values.
- Live VM snapshots are gathered by their owning crates and assembled by the
  composition root. This crate supplies data types and encoders rather than
  depending upward on the scheduler or node.
- The global subscriber and Rust `log` facade are host-wide resources even
  when several VMs share a process.
- This crate does not provide metrics, OpenTelemetry export, journald-native
  transport, or a live diagnostics endpoint.

## Dependencies

- `erly-etf` and `erly-io-lib` decode and render BEAM log messages.
- `dreamvm-resources` supplies the current VM's logging settings and backend.
- `dreamvm-code-server` supplies boot instructions for handler installation.
- `tracing`, `tracing-subscriber`, and `log` provide host logging integration.
- `serde`, `ciborium`, `erly-crashdump`, and `erly-crashdump-encode` provide
  crashdump serialization.
- `dreamvm-bif-traits` and `dreamvm-bif-macro` expose the internal bridge and
  `error_logger:warning_map/0` as lexical BIFs.

## Testing

- Unit tests cover severity ordering, filtering, event rendering, ring
  eviction, subscriber setup, file rotation, handler fan-out, and crashdump
  round trips.
- Real `.beam` tests execute the internal handler bridge and the complete OTP
  logger chain.
- `tests/oracles/logger_oracle.toml` pins severity comparison and threshold
  behavior against the `mise.toml`-pinned OTP.
- CLI differential tests cover OTP's default and custom handlers, file output,
  rotation, disk logs, and callback shapes.

Run `cargo nextest run -p dreamvm-logging` and
`cargo test -p dreamvm-logging --doc` for the crate. Workspace changes also
need `just gate`.

The Rust backend's compatibility-only handler-config storage has no production
consumer. Remove it when the scheduler isolation test no longer needs the
duplicate state; do not grow it into a parallel OTP configuration model.

The runtime system-information memory formatter shares the crashdump
`MemoryStats` optional-value contract. It omits unknown byte totals and
omits unavailable allocated-area rows. Its allocator
section reports the existing Rust global allocator capability, not ERTS
carrier measurements.

The diagnostic also reports current canonical process, atom, port, and
scheduler counts in a distinct runtime section. Each count is sampled once
per construction attempt; these observations are not an atomic all-home
byte-accounting snapshot. The allocator options describe the existing
static Rust global allocator capability, not measured carrier counters.
