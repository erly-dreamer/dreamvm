# dreamvm-logging

Status: ready
Milestone: v0.5 (B3 + option-a logger refactor)
Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

DREAM's structured-logging backend. It provides:
- the `dreamvm_log_handler` OTP logger handler module (BEAM + Rust native emit BIF)
- the in-memory ring buffer of recent events
- the `tracing` bridge
- the CBOR crashdump writer/reader

### Design background: DREAM is a handler, not the BIF backend (option a)

Previous versions implemented the `:logger` / `error_logger` surface as native
DREAM BIFs that short-circuited OTP's handler chain. That meant user-installed
handlers (Phoenix's `LoggerJSON.Formatters.Basic`, Elixir's `:logger_std_h`,
etc.) silently never fired.

Option (a) fix: drop all `logger:*` / `error_logger:*` BIF intercepts and let
OTP's `logger.beam` / `error_logger.beam` drive the handler chain. DREAM
installs itself as a handler (`dream_ring_buffer`, module `dreamvm_log_handler`)
at startup so the ring buffer + tracing bridge still receive every event.

The only *chain-side* BIF remaining in this crate is
`dreamvm_internal:emit_log_event/1`, called by `dreamvm_log_handler:log/2` (the OTP
logger callback) to bridge events into `backend::emit`. Two pure
`error_logger` accessors also ship -- `error_logger:get_format_depth/0` and
`error_logger:limit_term/1` -- because `proc_lib:crash_report` calls them in
contexts where `error_logger.beam` may not be loaded. They do not bypass the
handler chain; they only depth-limit reported terms before formatting (see
`src/bifs.rs`).

`error_logger:get_format_depth/0` reads the `error_logger_format_depth` kernel
env value from the current VM's `VmSettings`, applying OTP's exact clamp:
`max(10, Depth)` when the value is an integer and `unlimited` otherwise. The
CLI seeds the target scheduler explicitly after consuming `sys.config`, and
the interpreter refreshes the same setting when the application environment
changes. OTP source: `lib/kernel/src/error_logger.erl:get_format_depth/0`.

Handler registration: the boot preamble starts `logger_server` and then
inserts `logger:add_handler(dream_ring_buffer, dreamvm_log_handler, #{})` BEFORE
`ensure_all_started(kernel)`. It does NOT suppress OTP's default handler: the
`dream_ring_buffer` handler is *additive*, co-existing with OTP's own `default`
`logger_std_h`.

**OTP default `logger_std_h` handler: restored (was a documented divergence).**
The preamble previously seeded the OTP-documented disable marker
`application:set_env(kernel, logger, [{handler, default, undefined}])` (written
directly into `ac_tab`), which made `logger:add_handlers(kernel)` skip the
default handler. With the marker removed, `ensure_all_started(kernel)` runs
`kernel:start/2`, whose `logger:internal_init_logger/0 -> init_default_config/2`
(`logger.erl:1825`) synthesises the `{handler, default, logger_std_h, _}` env
and `logger:add_handlers(kernel)` (`kernel.erl:42`) boots the native handler.
The supervision it needs (`logger_sup`) is a `kernel_sup` child
(`kernel.erl:163`), which DREAM's AC-driven kernel boot already brings up. The
result is byte-faithful by construction -- it IS OTP's `logger_std_h` /
`logger.beam` code running on DREAM. `logger:get_handler_ids/0` now reports
`[default, dream_ring_buffer]` (matching OTP's `[default]`, plus DREAM's
additive co-handler), and `logger:get_handler_config(default)` /
`update_handler_config(default, ...)` operate on the real handler. Pinned
differentially against OTP 29.0.1 by
`crates/dreamvm-cli/tests/dream_default_logger_handler_diff.rs` (boots `dream
daemon --start kernel` and a parallel `erl`, diffs the load-bearing config keys
and the `level` round-trip). The earlier worry that `logger_olp` /
`logger_sup` could not be wired was stale: the `#80` smoke
(`tests/logger_olp_smoke.rs`) proved every primitive is present, and the
end-to-end boot confirms the handler renders events.

OTP's `:logger` / `error_logger` is the modern/legacy logging API; it dispatches
log events through a set of handlers. OTP's eight levels are `emergency`,
`alert`, `critical`, `error`, `warning`, `notice`, `info`, `debug`.

DREAM maps `:logger` events onto the Rust `tracing` ecosystem. The `dreamvm_log_handler`
translates each OTP event into a `tracing` event via `dreamvm_internal:emit_log_event/1`,
plus a small in-memory ring buffer for `dreamvm-cli` and the crashdump path (Z2).

Each VM owns its primary and module thresholds, BEAM handler configurations,
Rust additional handlers, and rendered-event ring. Scheduler slot entry exposes
that backend through the same current-VM context as scalar settings. The
process-global `tracing` subscriber and `log` facade remain host brokers. A
native or asynchronous record enters a VM backend only when it carries an
explicit `VmLogContext`; an unscoped host record goes to `tracing` only.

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
  vs OTP `lib/kernel/src/error_logger.erl` and
  `lib/stdlib/src/error_logger_tty_h.erl` -- the legacy report level mapping and
  the `=ERROR REPORT=` / `=INFO REPORT=` / `=WARNING REPORT=` titles, as cited in
  `src/report.rs`).
- `tracing` bridge: OTP-event -> `tracing` event with the 8->5 level map and the
  preserved `otp.level` field.
- `tracing-subscriber` initialization: install a default subscriber (env-filter
  honoured) at VM start, overridable by the operator. Idempotent; a no-op if a
  global subscriber is already set (library-friendly). Two entry points:
  `init(format, default_directive)` resolves the file target from
  `DREAM_LOG_FILE` alone; `init_with_target(format, default_directive, file)`
  takes a resolved `FileTarget` (the CLI builds it from `VmConfig`, so the
  `dream.toml [logging] file` rung is honoured, not just the env var).
  Default filters cap `cranelift_jit::backend` at `warn` when the VM's default
  level would otherwise admit INFO. Cranelift logs the full CLIF body at INFO
  for every JIT-compiled function; that is compiler diagnostic chatter, not an
  operator notice. Explicit `DREAM_LOG` / `RUST_LOG` settings remain untouched,
  so `DREAM_LOG=info,cranelift_jit::backend=info` still recovers the stream.
  - **File target.** `DREAM_LOG_FILE=<path>` (env rung) or `[logging] file`
    (file rung) routes the fmt layer to a file (append-or-create, matching OTP
    `logger_std_h`'s default `[raw,append,delayed_write]` modes; no ANSI);
    unset means stdout, and an unwritable path warns on stderr and falls back
    to stdout (degrade, never crash, on operator config). The file target
    exists so pty-hosted interactive shells can be traced without the trace
    mixing with shell output / throttling the VM through the pty line
    discipline, and so long-lived daemons can persist their Rust-side log.
  - **Size-based rotation** (`rolling` module). Optional, default OFF
    (unbounded single file -- the historical behaviour, fine for trace
    sessions). `[logging] max_no_bytes` + `[logging] max_no_files` (OTP
    `logger_std_h` wrap-log knob names) arm it: when the active file reaches
    `max_no_bytes`, it rolls (`vm.log` -> `vm.log.1` -> ... ), keeping at most
    `max_no_files` files total (oldest deleted). A single record larger than
    the cap is written whole (never split). `max_no_files = 1` truncates in
    place (no archive). Both knobs come only from `dream.toml` (a
    deployment-tuning value); `DREAM_LOG_FILE` alone stays unrotated.
  - **Run-path coverage.** Both `dreamvm run` and the `daemon` subcommand install
    the subscriber (the run path was previously the daemon's job only, so
    run-path Rust-side `tracing` went nowhere). The CLI resolves the
    file/rotation from the precedence-folded `VmConfig.logging` and passes it
    to `init_with_target`.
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
  (`write_crashdump`), and the reader the `dreamvm crashdump` CLI subcommand
  consumes (`read_crashdump` -> `crashdump_to_json`). Generated build
  provenance includes the selected runtime profile and its exact OTP and Elixir
  archive digests, matching `dreamvm:build_info/0` and `doctor`. See the Z2
  subsection below for what is captured vs deferred-with-reason and the CLI
  wiring seam.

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
- **Process metadata not merged into events.** OTP's `logger.beam` merges
  `'$logger_metadata$'` from the per-process dictionary into every event
  (`logger.erl:1893`). DREAM's process dictionary is at `dreamvm-process`; the
  wiring from BEAM process dictionary to the OTP metadata merge path is not yet
  done. Consequence: Phoenix `request_id` correlation is absent from logs. This
  is observability-only (the acceptance test functions without it). Engineering
  reason: needs the per-process dictionary surface to be accessible from within
  `logger.beam`'s `proc_meta/0` call path.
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

The scope sources capacity from `dreamvm-config`'s `VmConfig`. Each scheduler
backend starts with `ring::DEFAULT_CAPACITY` (1024). The daemon configures its
explicit scheduler backend; `dreamvm run` stores the resolved configuration on
its `Vm` and applies it to the scheduler that executes the call.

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
ring buffer (`CrashDump::capture_recent_log_from` with the scheduler's explicit
backend); it is populated.

**Live capture path landed (v0.6).** The v0.6 introspection chunk added
snapshot accessors on the owning crates:
- `dreamvm-ets::EtsRegistry::ets_snapshot()` -> `Vec<EtsTableSnapshot>` (per-
  table name, type, owner-pid, object count).
- `dreamvm-process::ProcessTable::process_snapshot()` -> `Vec<ProcessSnapshot>`
  (per-process pid, registered name, lifecycle state, mailbox depth).
- `dreamvm-sched::Scheduler::fill_crashdump()` converts both into
  `ProcessInfo`/`EtsTableInfo`/`SchedulerInfo` schema types and populates
  `atom_count`.
- `dreamvm-node::DreamNode::node_crashdump_info()` returns plain-data node/peer
  info that `daemon_cmd.rs` converts to `NodeInfo`/`PeerInfo`.
The v0.6 capture site is `daemon_cmd.rs::write_crashdump_now()`. Fields still
unpopulated: `spawned_as`/`current_function`/`reductions`/`stack_heap_words`
per process (no task-introspection accessor crosses the sched/interp boundary
yet), `ModuleInfo` (modules section still empty -- code-server snapshot
accessor deferred). Fields are never fabricated: unpopulated sections serialise
absent/empty.

**Reader / JSON surface.** `read_crashdump<R: Read>` validates the magic and
rejects a newer schema version; `crashdump_to_json` renders pretty JSON for
operators. Both are re-exported from the crate root.

**OTP text emit (`emit_text`) delegates to `erly-crashdump-encode`.** The
OTP-faithful `erl_crash.dump` text format is produced by
`erly_crashdump_encode::encode(&erly_crashdump::CrashDump<'_>) -> String`, the
single source of truth for the format (cited line-by-line to `erl_crash_dump.c`,
`break.c`, `erl_db.c`, `io.c`, `dist.c`). DREAM's `emit_text<W: Write>` (+
`crashdump_to_text`) is now a thin mapper: it builds an
`erly_crashdump::CrashDump` from DREAM's owned [`CrashDump`] model via the
producer builder (`erly_crashdump::CrashDump::builder(header)`) and hands it to
`encode`. The encoder owns section ordering, the mandatory
`=memory`/`=loaded_modules`/`=atoms` frames, and the `=end` terminator.

This was previously hand-rolled because the encoder's input type had **no
public constructor** -- it was only the *output* of the reader (`from_bytes`)
and carried `pub(crate)` internals (`atom_hints`, `local_node_atom`,
`truncated`, `parse_warnings`, ...). The erly-side producer builder (erly main)
closed that gap: a live VM holds structured state, not dump bytes, so the
builder fills the parse-only bookkeeping with empty defaults and yields a value
the encoder consumes unchanged.

Section mapping (`render_otp_text`): general info -> `CrashDumpHeader`
(`dump_version` pinned to `0.5`, `triggering_thread` to `scheduler:1`, no taint
tracking so `taints: None`); `processes` -> `ProcessEntry`; `modules` ->
`LoadedModulesSummary`; `ets_tables` -> `EtsTableEntry`; `schedulers` ->
`SchedulerInfo`; `node` -> `DistributionSummary` (absent node ->
`=no_distribution`); `atom_count` -> `header.atom_count`. Identities DREAM
stores as strings (pids, registered names, node names) are parsed back into the
typed `erly_symbols` forms; an entry whose identity does not parse is dropped,
not fabricated. The lifetime obligation (`EtsTableEntry`'s `&'a str` table-type
field) is met by an owned `Vec<String>` (`ets_types`) that outlives the
`encode` call within `render_otp_text`. The DREAM-specific `recent_log` ring
section has no `erl_crash.dump` equivalent (its analogue is the SASL log on
disk) and stays in the CBOR dump, rendered by `dreamvm crashdump`. Fidelity is
fenced by `crashdump.rs::tests::fence::producer_round_trips_through_reader`:
the producer's encoded text parses back through `erly_crashdump::from_bytes` to
DREAM's own source field values. `daemon_cmd.rs`'s call site is unchanged.

**Z1 CLI-wiring seam.** `dreamvm-cli` ships a self-contained `crashdump_cmd`
module (a `clap::Args` `CrashdumpArgs` + `run(&Path) -> ExitCode`). Z2 wired the
minimum to make `dreamvm crashdump <file>` work: one `Crashdump(CrashdumpArgs)`
variant on the top-level `Command` enum and one match arm
`Command::Crashdump(a) => crashdump_cmd::run(&a.file)`. When Z1 reshapes the CLI
command surface (daemon/node-runner, `cluster` subcommand, banner) it absorbs
this variant and module unchanged; nothing else in `crashdump_cmd` needs to
move. See `docs/crates/dreamvm-cli.md`.

## Definition of done

- [x] **(option-a logger refactor)** All `logger:*` / `error_logger:*` BIF
      intercepts dropped. OTP's `logger.beam` / `error_logger.beam` drive the
      handler chain. DREAM installs `dreamvm_log_handler` as a handler at startup
      so the ring buffer + tracing bridge still receive every event. The only
      remaining chain-side BIF is `dreamvm_internal:emit_log_event/1`; the two
      `error_logger` pure accessors (`get_format_depth/0`, `limit_term/1`) also
      ship for `proc_lib:crash_report` (see "What this crate is"). The boot
      preamble adds `dreamvm_log_handler` as an *additive* co-handler; OTP's own
      `default` `logger_std_h` handler is no longer suppressed and boots via
      `logger:add_handlers(kernel)` (see "Handler registration" above).
- [x] `error_logger:get_format_depth/0` reads the `error_logger_format_depth`
      kernel env value from the current VM's scalar settings,
      applying OTP's exact clamp (`max(10, Depth)` for integers, `unlimited`
      otherwise). Three unit tests cover: env unset -> `unlimited`; integer set
      -> clamped integer (above and below the floor of 10); non-integer env
      (passed as `None` by the boot path) -> `unlimited`. The CLI seeds the
      scheduler's settings after reading the kernel section of `sys.config`.
      OTP ref: `error_logger.erl:get_format_depth/0`.
- [x] `dreamvm_log_handler.beam` fixture: Erlang source at
      `crates/dreamvm-logging/sources/dreamvm_log_handler.erl`, compiled via
      `cargo xtask gen-fixtures`, embedded in `DREAMVM_LOG_HANDLER_BEAM` and
      preloaded by `dreamvm-sched::Scheduler::new`.
- [x] Phase 4 follow-up test `phase4_user_handler_fires.rs`: boots `:logger`,
      installs `dreamvm_log_handler`, calls `logger:log/2`, asserts the event
      reaches the ring buffer via the handler chain.
- [x] SASL report handling: via `error_logger.beam` -> `logger:log` ->
      handler chain -> `dreamvm_log_handler:log/2` -> ring buffer + tracing.
- [x] 8-level OTP -> 5-level `tracing` map with `otp.level` field preserved
      (`level.rs::to_tracing`, captured by the bridge test).
- [x] `tracing-subscriber` init (`subscriber::init` / `init_with_target`):
      text/JSON, idempotent (no-op if a global subscriber is set), `DREAM_LOG` >
      `RUST_LOG` > default env filter. File target (`DREAM_LOG_FILE` env >
      `[logging] file` file rung > stderr; append-or-create, stderr fallback on
      an unwritable path) with optional size-based rotation (`rolling` module,
      `[logging] max_no_bytes`/`max_no_files`, default OFF). Covered end-to-end
      by `tests/log_file_target.rs` (re-exec child-process pattern, since `init`
      is process-global and the workspace forbids `set_var`) -- happy path,
      unwritable-path fallback, and a rotation roll -- plus env-free
      `open_log_file` + `rolling` unit tests. The run-path install is covered by
      `dreamvm-cli`'s `run_path_installs_tracing_subscriber_and_routes_to_dream_log_file`.
- [x] In-memory bounded log ring buffer (`ring.rs`); capacity defaults to 1024
      and belongs to one VM backend. Both CLI entry points configure their
      explicit VM target.
- [x] `gen_event` / additional-handler path exercised: `handler.rs`
      `LogHandler` registry (`add_handler`/`remove_handler`/fan-out), unit
      tested end-to-end. The registry belongs to one VM backend. It is an
      inline Rust trait registry, not a spawned gen_event process.
- [x] **(v0.5 Z3)** Differential oracle for the level dispatch:
      `tests/oracles/logger_oracle.toml` + `tests/logger_oracle.rs` pin the
      severity ordering against OTP's canonical `logger:compare_levels/2` and
      the derived allow-gate set at the notice + warning thresholds, covering all
      eight syslog levels. The OTP comparison
      is the canonical reference, so a comparison-direction or severity-map
      regression is caught directly. Two real-`.beam` tests cover the emit path
      at different altitudes: `tests/logger_dispatch.rs` drives the
      `logger_calls` fixture through `dreamvm_internal:emit_log_event/1` directly
      (the chain-side bridge BIF -> ring buffer), and
      `dreamvm::tests::phase4_user_handler_fires` boots `:logger`, installs
      `dreamvm_log_handler`, and calls `logger:log/2` so the full OTP handler
      chain runs end-to-end into the ring buffer. Spot-checked by
      `cargo xtask gen-logger-oracle`. (Report-formatting *byte* shapes stay on
      the fixture; the level ordering is the load-bearing, drift-prone surface.)
- [x] **(Z2) CBOR crashdump writer + reader (`crashdump` module).** A
      versioned, self-describing `CrashDump` serde model mirroring OTP's
      `erl_crash.dump` section set (general info, schedulers, processes,
      modules, ETS, distribution, recent-log), a `ciborium` writer
      (`write_crashdump`), and a reader (`read_crashdump` with magic +
      version validation) rendered to pretty JSON (`crashdump_to_json`) for the
      `dreamvm crashdump` CLI subcommand. Round-trip is the test spine (build ->
      CBOR -> read -> structural equality -> JSON key-field assertions), plus
      bad-magic / future-version / non-crashdump rejection and a real-binary CLI
      integration test. The selected VM ring is populated through an explicit
      backend handle;
      process/ETS/scheduler/node sections populated via v0.6 introspection
      accessors (see Z2 subsection above). `ModuleInfo` still empty (code-server
      snapshot deferred).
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

## Performance budget

- **Workload:** the steady-state emit path -- `dreamvm_internal:emit_log_event/1`
  -> `backend::emit` (level gate + render + ring-buffer push + `tracing`
  bridge), run inline on the emitting thread for every allowed log event. The
  `allow/2` severity gate is the hottest sub-step: it runs before any
  formatting and decides whether an event renders at all.
- **Budget:** logging is additive instrumentation and must not perturb
  observed behaviour, so the emit path stays O(1) per event aside from message
  rendering, which is O(size of the rendered term). The ring buffer is a
  bounded `VecDeque` (default 1024) with O(1) push/evict; no unbounded growth.
  The `allow/2` gate is a single `i8` comparison (`severity_int =< threshold`).
  There is no per-event allocation beyond the rendered string and the ring
  entry. No dedicated latency target is set: the headline acceptance run uses
  synchronous logging, and `logger_olp`-style async/overload-protection is a
  v0.6 concern (the `LogHandler` trait is the seam).
- **Benchmarks:** none committed. The emit path has no realistic-N hot loop
  that a criterion benchmark would meaningfully bound at this milestone; the
  load-bearing, drift-prone surface is the level *ordering* (pinned by the
  differential oracle), not throughput. A microbenchmark is deferred until an
  async/overload-protected handler path (v0.6) makes emit-path latency a
  tunable knob worth measuring.

## Test strategy

- **Real fixtures:** the `.beam` spine. `tests/logger_dispatch.rs` drives the
  `logger_calls` fixture through `dreamvm_internal:emit_log_event/1` (the
  chain-side bridge BIF) into the ring buffer; `dreamvm::tests::phase4_user_handler_fires`
  boots `:logger`, installs `dreamvm_log_handler`, and calls `logger:log/2` so
  the full OTP handler chain runs end-to-end. The CBOR/text crashdump path is
  exercised by round-trip tests (`emit_text` -> `erly_crashdump::from_bytes`)
  so DREAM's dump parses with standard OTP-shaped tooling.
- **Property tests:** none; the level/threshold surface is a small finite
  enumeration fully covered by the differential oracle (all eight syslog
  levels at the notice + warning thresholds), so a property generator would add
  no coverage over the exhaustive oracle entries.
- **Differential tests against C BEAM:** `tests/oracles/logger_oracle.toml` +
  `tests/logger_oracle.rs` pin the severity ordering against OTP's canonical
  `logger:compare_levels/2` and the derived `allow/2` allow-gate set, captured
  against the `mise.toml`-pinned OTP (29.0.1) per ADR 0008. The OTP comparison
  is the reference; if DREAM diverges, DREAM is fixed.

## Runtime stance

Sync-only. The emit path runs inline on the caller's thread (`backend::emit`):
filter + render + ring-push + `tracing` bridge, no `tokio`, no spawned DREAM
process. The crate sits at layer 7 and deliberately takes no dependency on the
scheduler / process-table tier (see Dependencies -- the additional-handler
fan-out is an inline Rust trait registry, not a `gen_event` process). The
`LogHandler` trait is the seam for backing a handler with a real async /
overload-protected process later if a consumer needs process isolation on the
log path.

## Resolved questions (B3 + option-a)

- **Default handler: process or callback?** Resolved to **direct callback** on
  the emitting thread (`backend::emit`): filter + render + ring-push +
  `tracing` bridge run inline. User-added handlers go through the
  `crate::handler` registry (inline fan-out). `logger_olp.erl`'s
  overload-protection / async-mode model is a v0.6 concern (the headline
  acceptance run uses synchronous logging); the `LogHandler` trait is the seam.
- **Native BIFs vs loaded `logger.beam`?** Resolved to **DREAM is a handler,
  not the BIF backend** (option-a). The native BIF intercepts that previously
  short-circuited OTP's handler chain are removed. `logger.beam` runs its full
  body; DREAM's `dreamvm_log_handler` is one of the registered handlers, bridging
  events to `backend::emit`. This guarantees user-installed handlers fire
  (Phoenix `LoggerJSON.Formatters.Basic`, Elixir `:logger_std_h`, etc.).
- **Process metadata.** OTP's `logger.beam` reads the process dictionary for
  `'$logger_metadata$'`. DREAM's process dictionary surface is at
  `dreamvm-process`; wiring it into `logger.beam`'s `proc_meta/0` call path
  is deferred until the `wants_process` BIF surface lands.

## Handler runtime differential (vs OTP 29.0.1)

Beyond the `dream_ring_buffer` co-handler and the formatter/filter/level
surface (`dream_logger_surface_diff`), the *built-in* handler runtime is OTP's
own bytecode (`logger_std_h`, `logger_h_common`, `logger_olp`,
`logger_disk_log_h`, `disk_log`) executing on DREAM's process / file /
persistent_term primitives. The handler-runtime sweep pinned it byte-faithful
to OTP 29.0.1 -- standing proof in
`crates/dreamvm-cli/tests/dream_logger_handler_runtime_diff.rs`:

- **Custom `logger_handler` callback contract.** A user handler added via
  `logger:add_handler/3` receives `adding_handler/1` / `removing_handler/1`
  with the full handler-config key set
  (`[config,filter_default,filters,formatter,id,level,module]`), `log/2` with
  the `#{level, msg, meta}` `LogEvent` (correct level, msg-shape, and sorted
  meta keys -- `[custom_meta,gl,pid,time]` for a format msg, `[gl,pid,time]`
  for a report) plus a `Config` carrying `id` + `module`, and
  `changing_config/3` with `{update, OldLevel, NewLevel}` -- all matching OTP.
- **`logger_std_h` file output + size rotation.** `{type, {file, _}}` writes
  the expected bytes; `max_no_bytes` / `max_no_files` rotation produces a
  file set (`rot.log` + `rot.log.0..N`) and per-file byte sizes identical to
  OTP's `logger_h_common` wrap-log algorithm.
- **`logger_disk_log_h` wrap log.** A `type => wrap` disk_log handler produces
  the `dl.1` / `dl.idx` / `dl.siz` file set with byte-identical sizes; OTP's
  `disk_log` runs unchanged on DREAM.

**Overload protection (`logger_olp`) is functionally correct but perf-bound.**
Under a burst the handler survives, never crashes, renders every event, and
the sync/drop/flush primitives are present (the `logger_olp_smoke` probe pins
each BIF). What differs from OTP is the *drop accounting under a fixed-time
flood*: OTP's handler drains a burst near-instantly, so concurrent senders
overrun it into drop mode (e.g. ~1188/20000 dropped); on DREAM the full OTP
`logger.beam` -> `logger_olp` cast -> `logger_std_h` -> file path is ~300x
slower per event (~4.7ms vs OTP's ~0.015ms; measured single-sender 1000
events: 4690ms vs 15ms), so the `sync_mode_qlen` backpressure throttles every
sender and the queue rarely reaches `drop_mode_qlen` relative to drain -- the
burst takes tens of seconds instead of dropping. This is the documented
interpreted-dispatch substrate ceiling (ADR 0017/0018, the dispatch cliff),
not a handler-runtime defect: the mode machinery is correct, the per-event
cost is the VM-wide perf gap already tracked for the JIT/substrate work. The
handler-runtime diff therefore asserts the correctness observables (callbacks,
file/rotation/disk_log bytes) and deliberately does not pin a drop count,
which would pin the perf cliff rather than a BEAM-compat contract.
