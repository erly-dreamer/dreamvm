# dreamvm-logging

Status: in progress
Milestone: v0.5 (B3)
Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

DREAM's real logging backend. It replaces the no-op stubs currently in
`dreamvm-bif-erlang/src/logger_stub.rs` (which accept `:logger` /
`error_logger` calls and silently discard them) with a working `:logger`
handler chain that bridges to the host's `tracing` ecosystem, keeps a bounded
in-memory ring buffer of recent log events, and wires the `error_logger` /
SASL report path that OTP behaviours emit on crash.

Phoenix and the OTP behaviours it builds on log heavily: `gen_server`/
`supervisor` emit crash and progress reports through `error_logger`/`logger`,
and Phoenix's own `Phoenix.Logger` and `:telemetry`-backed logging go through
`:logger`. With the current stubs those reports vanish, which makes a failing
acceptance run undebuggable. This crate makes them real.

### Design background

OTP's `:logger` (`lib/kernel/src/logger.erl`) is the modern logging API; it
dispatches a log event (a map with `level`, `msg`, `meta`) through a set of
handlers, each with a level filter and a formatter. `error_logger`
(`lib/kernel/src/error_logger.erl`) is the legacy API kept as a thin
compatibility shim over `:logger`; SASL crash/supervisor/progress reports flow
through it. OTP's eight levels are `emergency`, `alert`, `critical`, `error`,
`warning`, `notice`, `info`, `debug` (`logger.erl` -- the syslog severity set).

DREAM does not reimplement a logging framework: it maps `:logger` events onto
the Rust `tracing` ecosystem (DREAM is a Rust host; the operator's existing
`tracing-subscriber` config, env-filter, and output sinks are the right place
for log routing). The crate installs a `:logger` handler that translates each
OTP event into a `tracing` event, plus a small in-memory ring buffer so the
`dreamvm-cli` and the crashdump path (Z2) can read recent events without a
subscriber round-trip.

The eight OTP levels map onto `tracing`'s five (`ERROR`, `WARN`, `INFO`,
`DEBUG`, `TRACE`):

- `emergency`, `alert`, `critical`, `error` -> `tracing::ERROR`
- `warning` -> `tracing::WARN`
- `notice`, `info` -> `tracing::INFO`
- `debug` -> `tracing::DEBUG`
- (`tracing::TRACE` unused by the OTP mapping; reserved for DREAM-internal
  trace spans.)

The original OTP severity is preserved as a `tracing` field
(`otp.level = "critical"`) so no information is lost in the collapse.

## Scope

- Real `:logger` handler: accept the `:logger` log-event map, apply the
  configured level filter, format, and emit. Replaces `logger_stub.rs`.
- `error_logger` compatibility surface: `error_logger:error_report/1,2`,
  `info_report`, `warning_report`, `error_msg`/`format`, routed into the
  `:logger` chain as OTP does.
- SASL report handling: crash reports, supervisor reports, and progress
  reports (the `{report, ...}` shapes OTP behaviours emit) formatted and
  emitted; report shape audited against OTP (H1 folds a SASL report-shape audit
  vs OTP `error.h`).
- `tracing` bridge: OTP-event -> `tracing` event with the 8->5 level map and the
  preserved `otp.level` field.
- `tracing-subscriber` initialization: install a default subscriber (env-filter
  honoured) at VM start, overridable by the operator. Idempotent; a no-op if a
  global subscriber is already set (library-friendly).
- In-memory log ring buffer: bounded `VecDeque` of recent formatted events for
  CLI inspection and crashdump capture; capacity from `dreamvm-config`.
- `gen_event` exercise: a `gen_event`-based handler path so OTP code that adds
  handlers via `gen_event`/`logger:add_handler` interoperates (drives the
  `gen_event` behaviour the way B1 drives `application`).
- Differential oracle entries for the level mapping and the report-formatting
  shapes that are BEAM-observable (ADR 0008).

## Out of scope

### Out of domain

- **Distributed tracing / OpenTelemetry.** Post-headline per the roadmap; v0.5
  logging is `tracing`-based structured logging, not OTel.
- **Metrics / `:telemetry` aggregation.** `:telemetry` events that Phoenix emits
  pass through as log events where they log; metric aggregation/export is a
  v0.6 observability concern.
- **The VM config knobs that drive logging.** Ring-buffer capacity, default
  level, and output target are parsed by `dreamvm-config` into `VmConfig`; this
  crate consumes them.

### Deferred (with engineering reason)

- **CBOR crashdump writer.** Engineering reason: the crashdump writer is a
  distinct, self-contained sub-project (serialize VM state to CBOR on a fatal
  fault) scheduled as v0.5 chunk Z2, paired with the `dreamvm-cli crashdump`
  CBOR->JSON reader. Landing it here would couple the steady-state logging
  backend to the fatal-fault serializer with no shared code path; the ring
  buffer this crate provides is the only piece Z2 reads from. Tracked as a
  follow-up chunk, not folded into B3.
- **Per-handler formatter customization API (`logger:set_handler_config/2`
  formatter swap).** Engineering reason: the acceptance run uses one default
  formatter; a user-pluggable formatter registry has no triggering consumer
  this milestone and would be unexercised surface.

## Dependencies (v0.5)

- `dreamvm-term` (workspace, layer 4) -- `Term`, `AtomIndex` for log-event maps.
- `dreamvm-error` (workspace, layer 5) -- `Exception`.
- `dreamvm-rust-process` / `dreamvm-sched` (workspace, layer 7) -- the
  `gen_event`-backed handler process and report routing.
- `dreamvm-bif-traits` + `dreamvm-bif-macro` -- `#[bif]` dispatch surface for
  the `:logger` / `error_logger` BIF entries.
- `tracing` (workspace dep, added in W0) -- event emission.
- `tracing-subscriber` (workspace dep, added in W0) -- subscriber init.

## Definition of done

- [ ] Real `:logger` handler replacing `logger_stub.rs`.
- [ ] `error_logger` compatibility surface routed into `:logger`.
- [ ] SASL crash/supervisor/progress report handling (shape audited vs OTP in
      H1).
- [ ] 8-level OTP -> 5-level `tracing` map with `otp.level` field preserved.
- [ ] `tracing-subscriber` init (idempotent, env-filter honoured).
- [ ] In-memory bounded log ring buffer; capacity from `VmConfig`.
- [ ] `gen_event` handler path exercised end-to-end.
- [ ] Differential oracle entries for level mapping + report shapes.
- [ ] CBOR crashdump writer noted as a Z2 follow-up (NOT in this chunk).
- [ ] All workspace gates green (fmt, clippy, build, test, check-layers).
- [ ] Scope doc flipped to `Status: ready` with the ADR-0005 release-readiness
      walk clean.

## Open questions

- Whether the `:logger` handler runs as a DREAM process (faithful to OTP's
  handler-process model) or as a direct Rust callback on the emitting
  scheduler thread. Lean: direct callback for the default handler (lower
  latency, no extra process scheduling on the hot log path), `gen_event`
  process path for user-added handlers. Confirm against `logger_olp.erl`'s
  overload-protection model during B3.
