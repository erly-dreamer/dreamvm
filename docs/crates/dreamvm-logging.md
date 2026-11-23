# dreamvm-logging

Layer: 7 (see `crates/xtask/src/check_layers.rs`)

`dreamvm-logging` connects OTP's `logger` framework to DREAM's host diagnostics.
It owns the BEAM handler module loaded into the VM, a bounded recent-event ring
buffer, Rust `log` and `tracing` adapters, subscriber initialization, and
DREAM's crashdump model and encoders.

The crate does not replace `logger.erl`. OTP's logger modules run as ordinary
BEAM bytecode and remain responsible for primary filters, handler filters,
formatter configuration, overload protection, and application handlers. DREAM
installs `dreamvm_log_handler` alongside them so OTP log events also reach the
host-side ring buffer and `tracing` subscriber.

## Public contract

### OTP handler bridge

`DREAMVM_LOG_HANDLER_BEAM` embeds the compiled `dreamvm_log_handler` BEAM
module, and `make_logger_preamble` returns the `dreamvm_core_code::BootInstruction`
sequence that starts `logger_server` when needed and registers the handler under
the `dream_ring_buffer` id. OTP's `default` handler and user-installed handlers
continue to run unchanged.

`dreamvm_log_handler` serializes `#{level := Level, msg := Msg, meta := Meta}`
with `term_to_binary/1` and passes the binary to
`dreamvm_internal:emit_log_event/1` (`src/core_bifs.rs`). That native BIF reads
the binary directly from the caller's `dreamvm-core-heap` region, decodes the
portable ETF map, formats `io:format`-style report tuples through `erly-io-lib`,
appends the rendered `LogEvent` to the active VM's ring buffer, and emits a
host `tracing` event. Lists printable in the VM's `+pc` range (`VmSettings`,
Latin-1 unless `+pc unicode`) render as text in flattened metadata, while
non-printable lists and compound values keep their structural term rendering.
`io:printable_range/0` reads the same setting.

`src/core_bifs.rs` also registers `error_logger:warning_map/0` on
`CoreBifRegistration` so `error_logger.beam` observes the VM's `+W` warning-map
mode (`WarningMapMode` via `set_warning_map`). `get_format_depth/0` and
`limit_term/1` run directly from OTP's `error_logger.beam` against the `kernel`
application environment.

### Per-VM backend

Each VM owns a `Backend` (`src/backend.rs`) containing:

- a bounded rendered-event ring (`RingBuffer`) that evicts the oldest entry when
  full;
- lock-free `ArcSwap` primary and per-module severity thresholds for fast hot-path
  `allow` checks; and
- a registry of Rust `LogHandler` extensions invoked synchronously on the
  emitting thread.

The Rust handler registry is an additive host extension; BEAM applications
manage OTP handlers through `logger:add_handler/3`.

### Severity mapping

OTP's eight severity levels map to `tracing` levels while retaining the exact
OTP level name in `otp.level`:

- `emergency`, `alert`, `critical`, and `error` map to `ERROR`;
- `warning` maps to `WARN`;
- `notice` and `info` map to `INFO`;
- `debug` maps to `DEBUG`.

`TRACE` is reserved for DREAM's own native diagnostics (such as
`dreamvm_core_exec=trace`) and is never produced by an OTP logger level.

### Rust logging and subscriber setup

`DreamLogBridge` (`src/log_bridge.rs`) adapts records from the Rust `log`
facade, routing VM-scoped records into that VM's `Backend` and unscoped records
to host `tracing`. `init` and `init_with_target` (`src/subscriber.rs`) install
an idempotent process-global `tracing-subscriber` with `DREAM_LOG`, `RUST_LOG`,
and default-directive precedence, text or JSON formatting, stderr fallback on
unwritable paths, and optional size-based rolling files (`src/rolling.rs`).

Operator configuration and `dream.toml` fields are documented in
[`docs/reference/operations/observability.md`](../reference/operations/observability.md)
and [`docs/reference/dream-toml-schema.md`](../reference/dream-toml-schema.md).

### Crashdumps and simulation reproducers

`src/crashdump.rs` owns the serializable `CrashDump` data model (including
tiered `SnapshotPreface`, `IncidentEntry` with `IncidentAnnotationEntry`,
`FlightEventEntry`, `WaitProfileEntry`, `NativeActorEntry`, `ShadowStackEntry`,
and `SnapshotTruncation` records) and two output
formats:

- versioned CBOR consumed by `dreamvm crashdump` and `dreamvm mcp` and rendered
  as JSON; and
- OTP-shaped text emitted through `erly-crashdump-encode`, including
  reverse-admission `=atoms` tables readable by OTP's `crashdump_viewer` and
  optional `MemoryStats` sections.

`src/sim_reproducer.rs` owns the versioned RFC 8949 CBOR counterexample schema
(`SimCounterexampleArtifact` and `SimFaultEntry`) written and replayed by
`dreamvm test --sim`.

`CrashDump` also carries optional `isolate_forensics: Option<IsolateForensics>`
(`IsolateMemoryForensics` and `IsolateRedactedCounts`) when captured from a
sandboxed isolate, recording per-isolate memory quotas/peaks and sensitive
process redaction counts without leaking sibling tenant state.

Higher-layer composition roots populate `CrashDump` from actor, heap, code, ETS,
port, distribution, and allocator snapshots; this crate owns the schema and
encoders without depending upward on execution or node crates.

## Boundaries

- OTP logger configuration and filter pipelines stay in `logger.beam`.
- `VmConfig` parsing lives in `dreamvm-config`; this crate consumes resolved
  values.
- Safe Rust (`#![forbid(unsafe_code)]` via workspace lints) throughout.
- Metrics, OpenTelemetry exporters, and journald transports are out of domain.

## Dependencies

- `dreamvm-core-word`, `dreamvm-core-heap`, and `dreamvm-core-bif` register and
  back `dreamvm_internal:emit_log_event/1` and `error_logger:warning_map/0`.
- `dreamvm-core-code` supplies `BootInstruction` for `make_logger_preamble`.
- `dreamvm-resources` holds per-VM logging configuration and backend slots.
- `erly-etf`, `erly-io-lib`, and `erly-symbols` decode and format BEAM log
  events.
- `erly-crashdump`, `erly-crashdump-encode`, `ciborium`, `serde`, and
  `serde_json` serialize crashdumps.
- `tracing`, `tracing-subscriber`, `log`, `arc-swap`, and `inventory` provide
  host logging and BIF registration.

## Verification

- Unit tests cover severity ordering, threshold snapshots, event formatting,
  ring eviction, rolling log files, `log` bridging, and crashdump encoding.
- Integration tests (`tests/logger_dispatch.rs`, `tests/logger_olp_smoke.rs`)
  execute real `.beam` fixtures on `dreamvm-core-exec::SimCluster` through
  `emit_log_event/1` and `otp/logger_olp.beam`.
- `tests/logger_oracle.rs` verifies `tests/oracles/logger_oracle.toml` against
  pinned OTP 29.0.5.

Run focused checks with:

```bash
mise exec -- cargo nextest run -p dreamvm-logging
mise exec -- cargo test --doc -p dreamvm-logging
```
