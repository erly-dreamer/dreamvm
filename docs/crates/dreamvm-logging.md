# dreamvm-logging

Status: ready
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
  shapes that are BEAM-observable (ADR 0008). Landed in v0.5 Z3 for the level
  dispatch: `tests/oracles/logger_oracle.toml` + `tests/logger_oracle.rs` pin
  the severity ordering (vs OTP `logger:compare_levels/2`) and the allow-gate
  set at the notice/warning thresholds, spot-checked by
  `cargo xtask gen-logger-oracle`.
- **(Z2) CBOR crashdump writer + reader.** The `crashdump` module: a
  serde-derived `CrashDump` data model (general info + schedulers + processes +
  modules + ETS + distribution + recent-log sections, mirroring OTP's
  `erl_crash.dump` section set), a versioned, self-describing `ciborium` writer
  (`write_crashdump`), and the reader the `dream crashdump` CLI subcommand
  consumes (`read_crashdump` -> `crashdump_to_json`). See the Z2 subsection
  below for what is captured vs deferred-with-reason and the CLI wiring seam.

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

- **CBOR crashdump writer.** No longer deferred -- landed in Z2 (see the
  `crashdump` module and the Z2 subsection below). It stayed out of B3 because
  it is a distinct, self-contained sub-project (serialize VM state to CBOR on a
  fatal fault) with no shared code path with the steady-state logging backend;
  the ring buffer this crate provides is the only piece it reads from.
- **Per-handler formatter customization API (`logger:set_handler_config/2`
  formatter swap).** Engineering reason: the acceptance run uses one default
  formatter; a user-pluggable formatter registry has no triggering consumer
  this milestone and would be unexercised surface.
- **KNOWN DIVERGENCE (loud, not silent) -- process metadata is stored but
  NOT read on the emit path.** `set/update_process_metadata/1` write a
  thread-local store and `get_process_metadata/0` reads it back, but `do_log`
  does NOT merge process metadata into emitted events (OTP merges
  `'$logger_metadata$'` from the per-process dictionary into every event --
  `logger.erl:1893`). Consequence: Phoenix `request_id` correlation is
  silently absent from logs. This is observability-only (the acceptance test
  functions without it) and the correct fix needs the `wants_process` BIF
  surface to thread a process handle so metadata lives in the per-process
  dictionary (a thread-local read under M:N would LEAK one process's metadata
  onto another's events -- worse than dropping it). Wiring the read is
  deliberately deferred until that substrate exists. **B3b update:** the drop
  is now non-silent at runtime -- `set_process_metadata/1` and
  `update_process_metadata/1` fire a one-time `tracing::warn!`
  (`META_DROP_WARNED` `AtomicBool` latch in `bifs.rs`) the first time process
  metadata is recorded, stating the metadata is not yet merged into emitted
  events. The full per-process read stays deferred until the `wants_process`
  BIF surface lands.
- **Z2 crashdump populates only `recent_log`; process/scheduler/ETS/module/
  dist sections are empty.** The schema models all OTP sections; population
  of the per-process, scheduler, ETS, module, and distribution sections needs
  introspection accessors on the owning crates plus a capture site holding the
  live `Vm`. Engineering reason: crashdump richness is an ops-debugging nicety;
  the headline acceptance asserts function, not post-mortem fidelity. v0.6
  ops-hardening.

## Dependencies (v0.5 -- as landed in B3)

- `dreamvm-term` (workspace, layer 4) -- `Term`, `AtomIndex` for log-event maps.
- `dreamvm-error` (workspace, layer 5) -- `Exception`.
- `dreamvm-bif-traits` + `dreamvm-bif-macro` -- `#[bif]` dispatch surface for
  the `:logger` / `error_logger` BIF entries.
- `erly-symbols` -- canonical `Atom` for the BIF bodies.
- `tracing` (workspace dep, added in W0) -- event emission.
- `tracing-subscriber` (workspace dep, added in W0) -- subscriber init
  (`env-filter` + `json` features, from the workspace).
- dev-dep: `dreamvm-test-harness` -- the `.beam` fixture integration test
  (`logger_calls`) runs a real bytecode dispatch through `dreamvm::Vm`.

The scope draft listed `dreamvm-rust-process` / `dreamvm-sched` for a
`gen_event`-backed handler *process*. B3 did **not** take those deps: the
default handler is a direct callback (see below), and the additional-handler
fan-out (`crate::handler`) is a Rust `LogHandler` trait registry dispatched
inline, not a spawned DREAM process. This keeps the logging backend off the
heavy scheduler tier (no upward coupling, smaller blast radius) while
satisfying the `logger:add_handler` / gen_event-fan-out interop requirement.
The trait boundary is the seam for backing a handler with a real `gen_event`
process later, if a consumer needs process isolation on the log path.

### Aggregation + the L6/L7 inversion

The `logger:*` / `error_logger:*` BIFs live in this crate (L7) and are
aggregated into the merged dispatch table by `dreamvm::build_bif_table` (L7),
the same pattern `dreamvm-bif-lists` / `dreamvm-bif-maps` use. They are *not*
in `dreamvm-bif-erlang` (L6): that crate may not depend upward on this one. The
v0.4 no-op stubs that lived in `dreamvm-bif-erlang::logger_stub` (and their 5
registry entries) are removed.

### Ring-buffer capacity / `VmConfig`

The scope sources capacity from `dreamvm-config`'s `VmConfig`. That crate is
still a W0 stub at B3 (B2 not landed), so the backend initialises with
`ring::DEFAULT_CAPACITY` (1024) and exposes `backend::configure(capacity,
primary)` as the seam B2 calls at VM start once `VmConfig` exists. This avoids
a build-order coupling to an unbuilt crate.

### CBOR crashdump (Z2): schema, captured-vs-deferred, CLI seam

The `crashdump` module is the Z2 chunk: a versioned, self-describing CBOR dump
of VM state plus its reader. Writer and reader share one `CrashDump` model so
the write side (a fatal fault inside the VM) and the read side (`dream
crashdump`) cannot drift.

**Schema.** Top level: `magic` (`"DREAMVM_CRASHDUMP"`) + `version` (currently
1) for format detection, then the OTP-mirrored general info (`slogan`,
`created`, `system_version`, optional `atom_count`), optional `node`
(distribution), and the section vectors `schedulers`, `processes`, `modules`,
`ets_tables`, and `recent_log`. The model is complete; population is what is
bounded today. Per-process fields mirror OTP's `=proc:<pid>` section
(`erts/doc/guides/crash_dump.md` "Process Information"): `pid`,
`registered_name`, `state`, `spawned_as`, `current_function`, `reductions`,
`stack_heap_words`, `message_queue_len`. Other sections mirror OTP's
`=scheduler`, `=mod`, `=ets`, and "Distribution Information" sections; the magic
+ version framing is DREAM's (OTP's text dump has no equivalent), and
`recent_log` is DREAM's analogue of OTP's on-disk SASL log.

**Captured vs deferred (engineering reason).** The writer lives at layer 7 and
may not depend upward on the scheduler / process-table / ETS / `dreamvm-node`
crates. The one section reachable from here without new plumbing is the log
ring buffer (`CrashDump::capture_recent_log` -> `backend::recent_events`); it is
populated. Every other section is modelled as optional/empty and is populated by
whichever crate owns the state once it exposes a snapshot accessor: the
VM-snapshot surface for processes/schedulers/ETS/modules/dist is not yet
exposed, and capturing it needs an introspection accessor that belongs to the
owning crate (process table, `dreamvm-sched`, `dreamvm-ets`, `dreamvm-node`) and
a capture site that holds the live `Vm`. Fields are never fabricated: an
unpopulated section serialises absent/empty and the reader renders it as
`null`/`[]`, so the gap is explicit rather than invented. Wiring a live capture
path is a follow-up once those accessors land (it does not belong in this
fatal-fault serializer crate).

**Reader / JSON surface.** `read_crashdump<R: Read>` validates the magic and
rejects a newer schema version; `crashdump_to_json` renders pretty JSON for
operators. Both are re-exported from the crate root.

**Z1 CLI-wiring seam.** `dreamvm-cli` ships a self-contained `crashdump_cmd`
module (a `clap::Args` `CrashdumpArgs` + `run(&Path) -> ExitCode`). Z2 wired the
minimum to make `dream crashdump <file>` work: one `Crashdump(CrashdumpArgs)`
variant on the top-level `Command` enum and one match arm
`Command::Crashdump(a) => crashdump_cmd::run(&a.file)`. When Z1 reshapes the CLI
command surface (daemon/node-runner, `cluster` subcommand, banner) it absorbs
this variant and module unchanged; nothing else in `crashdump_cmd` needs to
move. See `docs/crates/dreamvm-cli.md`.

## Definition of done

- [x] Real `:logger` BIF surface (8 levels x /1,/2,/3; log/2,3,4; allow/2;
      macro_log/3,4,5; set_module_level/2; get/set/update/unset
      process_metadata; format_report/1) replacing the `logger_stub.rs`
      no-ops. Native BIFs, not a loaded OTP module (rationale in `bifs.rs`).
- [x] `error_logger` compatibility surface (error/warning/info `_report/1,2`,
      `error_msg`/`warning_msg`/`info_msg`/`format`, `get_format_depth/0`)
      routed into the same emit path at the OTP-faithful levels.
- [x] **(B3b) Logger config/handler MFAs for the Elixir `Logger.App` boot
      path.** Verified against Elixir 1.19.4 `lib/logger/lib/logger/app.ex`
      `start/2` (the authoritative caller). Added to the registry so starting
      the Logger application does not hit an `undef`:
      - **Real behaviour (feeds the `allow/2` gate):**
        `logger:set_primary_config/2` (the `level` key), `set_primary_config/1`,
        and `update_primary_config/1` apply the level to the backend primary
        threshold; `get_primary_config/0` and `get_config/0` reflect the live
        threshold in the OTP map shape; `add_handler/3` records the handler id +
        level into the backend handler-config registry, `get_handler_config/1`
        reads it back as `{ok, #{id, level, module}}`, and `remove_handler/1`
        removes it (returning `{error,{not_found,Id}}` when absent, per OTP).
        `error_logger:add_report_handler/1,2` register the module id at OTP's
        `info` handler default and return `ok`.
      - **Graceful no-op (returns `ok`, no `undef`, documented divergence):**
        `add_primary_filter/2` and `remove_primary_filter/1` -- the OTP primary
        filter is an Erlang `{Fun, Args}` predicate the native emit path does
        not run, so the filter fun is not invoked (Elixir's
        `:logger_process_level` / `:logger_translator` translation/redaction is
        not applied; the DREAM level gate is unaffected). `set_application_level/2`
        returns `{error,{not_loaded, App}}` -- DREAM does not run the application
        controller's module index here, so it cannot enumerate an app's modules;
        rather than silently claim success it returns OTP's own
        module-list-unavailable answer. Per-module gating via
        `set_module_level/2` (real) is unaffected.
      - `get_config/0` map shape: `#{primary => PrimaryMap, handlers => [],
        proxy => #{}, module_levels => []}`, matching OTP's
        `logger.erl:1380` keys. `handlers` is empty because DREAM's default emit
        path is the direct `tracing` bridge, not a `?LOGGER_TABLE` handler row;
        registered handler ids are queried via `get_handler_config/1`.
- [x] SASL report handling: reports framed with the `=ERROR REPORT=` /
      `=WARNING REPORT=` / `=INFO REPORT=` titles (`error_logger_tty_h.erl`
      `parse_event/2`) and rendered into the ring buffer. The
      gen_server/supervisor crash path flows through `error_logger` -> the
      same emit path. (Progress-report `=PROGRESS=` framing is the `notice`
      level info path; the title set covers the three legacy event tags OTP's
      tty handler emits.)
- [x] 8-level OTP -> 5-level `tracing` map with `otp.level` field preserved
      (`level.rs::to_tracing`, captured by the bridge test).
- [x] `tracing-subscriber` init (`subscriber::init`): text/JSON, idempotent
      (no-op if a global subscriber is set), `DREAM_LOG` > `RUST_LOG` >
      default env filter.
- [x] In-memory bounded log ring buffer (`ring.rs`); capacity defaults to 1024
      with `backend::configure` as the `VmConfig` seam for B2 (see above).
- [x] `gen_event` / additional-handler path exercised: `handler.rs`
      `LogHandler` registry (`add_handler`/`remove_handler`/fan-out), unit
      tested end-to-end. (Implemented as an inline Rust trait registry, not a
      spawned gen_event process -- see Dependencies.)
- [x] **(v0.5 Z3)** Differential oracle for the level dispatch:
      `tests/oracles/logger_oracle.toml` + `tests/logger_oracle.rs` pin the
      severity ordering against OTP's canonical `logger:compare_levels/2` and
      the derived allow-gate set at the notice + warning thresholds; the real
      `.beam` `logger_calls` fixture (info dropped / error emitted /
      error_report framed) covers the end-to-end emit path. The OTP comparison
      is the canonical reference, so a comparison-direction or severity-map
      regression is caught directly. Spot-checked by
      `cargo xtask gen-logger-oracle`. (Report-formatting *byte* shapes stay on
      the fixture; the level ordering is the load-bearing, drift-prone surface.)
- [x] **(Z2) CBOR crashdump writer + reader (`crashdump` module).** A
      versioned, self-describing `CrashDump` serde model mirroring OTP's
      `erl_crash.dump` section set (general info, schedulers, processes,
      modules, ETS, distribution, recent-log), a `ciborium` writer
      (`write_crashdump`), and a reader (`read_crashdump` with magic +
      version validation) rendered to pretty JSON (`crashdump_to_json`) for the
      `dream crashdump` CLI subcommand. Round-trip is the test spine (build ->
      CBOR -> read -> structural equality -> JSON key-field assertions), plus
      bad-magic / future-version / non-crashdump rejection and a real-binary CLI
      integration test. The ring buffer (`backend::recent_events`) is the one
      section captured today; the rest is modelled-optional with the
      engineering reason in the Z2 subsection above. No live cross-crate capture
      path wired (needs introspection accessors on the owning crates).
- [x] All workspace gates green (fmt, clippy -D warnings, build, targeted
      tests `-p dreamvm-logging` + `-p dreamvm-cli`, check-layers). One
      pre-existing flaky TLS socket-timing test in `dreamvm-bif-ssl` is
      unrelated and passes in isolation.
- [x] **(H1) tracing-init test flake fixed.** The scoped-subscriber bridge test
      (`backend::tests::bridge_maps_levels_and_preserves_otp_level_field`) raced
      the global subscriber-init test
      (`subscriber::tests::second_init_is_a_no_op`) on tracing's process-global
      callsite-interest cache (~1/20 miss). Both now take a shared crate-level
      test guard (`crate::serialize_tracing_init_tests`), the same serialise
      pattern `handler.rs` uses for the registry race. Verified green over 30
      repeats.
- [x] Scope doc flipped to `Status: ready`.

## Resolved questions (B3)

- **Default handler: process or callback?** Resolved to **direct callback** on
  the emitting thread (`backend::emit`): filter + render + ring-push +
  `tracing` bridge run inline. User-added handlers go through the
  `crate::handler` registry (inline fan-out). `logger_olp.erl`'s
  overload-protection / async-mode model is a v0.6 concern (the headline
  acceptance run uses synchronous logging); the `LogHandler` trait is the seam.
- **Native BIFs vs loaded `logger.beam`?** Resolved to **native BIFs**: DREAM
  already owns the filter, config, and dispatch the OTP `logger` module graph
  provides; observable API matches OTP. Rationale in `bifs.rs`.
- **Process metadata storage.** Thread-local (BIF fn-ptr carries no process
  handle); documented approximation in `bifs.rs`. Seam to a true per-process
  store is the `dreamvm-process` process dictionary.
