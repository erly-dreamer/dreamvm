# Roadmap

The milestone-by-milestone arc. Synthesized from
`~/projects/dreamvm-docs/roadmap/discussion.md`; durations and
scope details live there in more depth.

## The headline goal

**v0.5 acceptance test**: a 3-node DREAM cluster runs Phoenix
LiveView with Phoenix.PubSub + Phoenix.Presence across nodes, TLS,
hot code reload, the major BEAM strengths intact (fault tolerance
via supervisors, lightweight processes, preemptive scheduling,
distribution).

Everything below is shaped toward that test. Tangential items
(OpenTelemetry, multi-tenant primitives, WASM, embedded
microcontroller) are post-headline.

## Per-crate at-a-glance

| Crate                  | Layer | v0.1   | v0.2   | v0.3   | v0.4   | v0.5   |
| ---------------------- | ----- | ------ | ------ | ------ | ------ | ------ |
| dreamvm-term           | 4     | ready  | ready  | grow   | grow   | stable |
| dreamvm-loader         | 4     | ready  | stable | grow   | grow   | stable |
| dreamvm-atom-table     | 5     | ready  | stable | stable | stable | grow   |
| dreamvm-error          | 5     | ready  | ready  | stable | grow   | stable |
| dreamvm-ir             | 6     | ready  | ready  | grow   | grow   | stable |
| dreamvm-bif-erlang     | 6     | ready  | ready  | grow   | grow   | stable |
| dreamvm-interp         | 7     | ready  | ready  | grow   | grow   | grow   |
| dreamvm                | 7     | ready  | ready  | grow   | grow   | grow   |
| dreamvm-cli            | 8     | ready  | ready  | grow   | grow   | grow   |
| dreamvm-test-harness   | n/a   | ready  | ready  | grow   | grow   | grow   |
| dreamvm-test-fixtures  | n/a   | ready  | ready  | grow   | grow   | grow   |
| dreamvm-bif-macro      | n/a   | --     | ready  | stable | stable | stable |
| dreamvm-bif-traits     | 5     | --     | ready  | stable | grow   | stable |
| dreamvm-mailbox        | 5     | --     | ready  | grow   | grow   | grow   |
| dreamvm-process        | 6     | --     | ready  | grow   | grow   | grow   |
| dreamvm-sched          | 7     | --     | ready  | grow   | grow   | grow   |
| dreamvm-gc             | 6     | --     | ready  | grow   | grow   | grow   |
| dreamvm-resources      | 5     | --     | ready  | stable | grow   | stable |
| dreamvm-bif-lists      | 6     | --     | --     | ready  | grow   | stable |
| dreamvm-bif-maps       | 6     | --     | --     | ready  | grow   | stable |
| dreamvm-ets            | 9     | --     | --     | ready  | grow   | stable |
| dreamvm-persistent-term| 9     | --     | --     | ready  | stable | stable |
| dreamvm-code-server    | 9     | --     | --     | ready  | grow   | grow   |
| dreamvm-distribution   | 10    | --     | --     | ready  | grow   | grow   |
| dreamvm-node           | 10    | --     | --     | ready  | grow   | grow   |
| dreamvm-port           | 10    | --     | --     | ready  | grow   | stable |
| dreamvm-bif-crypto     | 10    | --     | --     | ready  | grow   | stable |
| dreamvm-bif-jiffy      | 10    | --     | --     | ready  | stable | stable |
| dreamvm-bif-inet       | 6     | --     | --     | --     | ready  | grow   |
| dreamvm-bif-ssl        | 10    | --     | --     | --     | ready  | stable |
| dreamvm-bif-asn1       | 10    | --     | --     | --     | ready  | stable |
| dreamvm-bif-pg         | 8     | --     | --     | --     | ready  | grow   |
| dreamvm-jit-cranelift  | 11    | --     | --     | --     | ready  | grow   |
| dreamvm-rust-process   | 7     | --     | --     | --     | ready  | grow   |
| dreamvm-types          | 6     | --     | --     | --     | ready  | stable |
| dreamvm-application    | 7     | --     | --     | --     | --     | new    |
| dreamvm-config         | 7     | --     | --     | --     | --     | new    |
| dreamvm-logging        | 7     | --     | --     | --     | --     | new    |
| dreamvm-host-runtime   | 8     | --     | --     | --     | --     | new    |

Status legend: `new` = first ships this milestone (scope doc
declares the deliverable, not yet implemented); `ready` = scope
doc at `Status: ready` for this milestone with the release-
readiness walk per ADR 0005 clean; `grow` = scope expands;
`rewrite` = significant refactor against new substrate; `stable`
= no change. Layer numbers are projections; the xtask
`layer_map` is the authoritative source.

Note on v0.5 `grow` scope: `dreamvm-jit-cranelift`'s v0.5 growth is
Tier-1 (latency) only -- JIT Tier 2 (type-specialized dispatch) moves to
v0.6. `dreamvm-sched`'s v0.5 growth is LatencyPolicy only -- the
ThroughputPolicy second `SchedulingPolicy` moves to v0.6. See the v0.5
and v0.6 sections below.

## v0.1 -- bootstrap (factorial runs)

**Goal**: prove the end-to-end loader -> IR -> interpreter -> BIF
path.

**Crates** (11 total: 8 lib + 2 test infra + 1 bin):
- Foundation: `dreamvm-term`, `dreamvm-loader`.
- Subsystems: `dreamvm-atom-table`, `dreamvm-error`.
- IR + BIFs: `dreamvm-ir`, `dreamvm-bif-erlang` (hand-written,
  ~10 BIFs).
- Runtime: `dreamvm-interp`, `dreamvm`.
- Binary: `dreamvm-cli`.
- Test infra: `dreamvm-test-harness`, `dreamvm-test-fixtures`.

**Dependencies**: erly's pre-concurrency foundation crates
(`erly-symbols`, `erly-etf`, `erly-beam-format`,
`erly-beam-disasm`). All available today.

**Success criteria**:
- `dreamvm-cli run factorial.beam fact 20` prints
  `2432902008176640000`.
- Output byte-equivalent to C BEAM (differential oracle against
  pinned OTP).
- All workspace gates green (fmt, clippy, test, layer check).
- Per-crate scope docs at `ready` status.

**Duration**: 90 days per `~/projects/dreamvm-docs/first-90-days/`.

## v0.2 -- process model, mailbox, GC, `#[bif]` macro

**Goal**: real processes. Spawn / send / receive / link / monitor.
Untyped mailbox. Generational copying GC. The `#[bif]` proc-macro
lands; `dreamvm-bif-erlang` rewritten on top of it.

**Crates added** (~6 new):
- `dreamvm-bif-macro` (proc-macro).
- `dreamvm-mailbox` (untyped only at v0.2).
- `dreamvm-process`.
- `dreamvm-sched` (latency pool only at v0.2; throughput
  placeholder).
- `dreamvm-gc`.
- `dreamvm-resources`.

**Phoenix readiness**: still nothing user-facing. But: any Erlang
program that spawns processes, sends messages, and uses
links / monitors now runs.

**Success criteria** (excerpt):
- `spawn(fn -> ... end)` works.
- `send(Pid, Msg)` works including selective receive.
- `link(Pid)` and `monitor(Pid)` produce BEAM-faithful
  exit / DOWN signals.
- GC runs without observable corruption under load (differential
  against C BEAM on a GC-stress workload).
- The `#[bif]` macro generates the per-pool monomorphized wrapper
  per `~/projects/dreamvm-docs/trait-shapes/bif-macro.md`.

**Duration**: 3-4 months estimated.

## v0.3 -- stdlib core, distribution begins, first NIFs, OTP behaviours

**Goal**: real Phoenix-stack pieces start landing. Distribution at
initiator-client level (DREAM can connect to remote BEAM nodes).
First curated NIF set. OTP behaviours (gen_server, supervisor,
gen_statem, application) work via the standard OTP modules running
in the interpreter.

**Crates added** (~9 new):
- BIF surface: `dreamvm-bif-lists`, `dreamvm-bif-maps`.
- ETS + module loading: `dreamvm-ets`, `dreamvm-persistent-term`,
  `dreamvm-code-server`.
- Distribution: `dreamvm-distribution`, `dreamvm-node`,
  `dreamvm-port`.
- Curated NIFs (demonstration set):
  `dreamvm-bif-crypto`, `dreamvm-bif-jiffy`.

**Dependencies**: v0.2 + erly-concurrency Wave 2 (the `-tokio`
adapter crates: `erly-erldist-tokio`, `erly-rpc-tokio`,
`erly-epmd-tokio`).

**Phoenix readiness**: significant. OTP behaviours work.
gen_server-based services load and run. Phoenix's core modules
(Phoenix.Logger, Phoenix.Endpoint plug pipeline) compile and load.

**Duration**: 4-6 months estimated.

## v0.4 -- JIT, ETS robust, :ssl, pg, hot reload polish

**Goal**: Phoenix can serve HTTPS. pg works for cross-node groups.
Cranelift JIT lands (Tier 1, non-specialized). ETS production-
robust. Hot reload cluster-wide.

**Crates added** (~6 new):
- `dreamvm-jit-cranelift` (Tier 1; Tier 2 at v0.5+).
- `dreamvm-rust-process` (Rust-as-process; Resource types).
- `dreamvm-types` (erly-types adapter for JIT type-guarded entries).
- `dreamvm-bif-ssl`, `dreamvm-bif-asn1` (Phoenix-needed for HTTPS).
- pg integration crates.
- Expanded NIF set as needed (`dreamvm-bif-cowboy-clock` if
  running with Cowboy; Bandit does not need it).

**Phoenix readiness**: Phoenix serves HTTPS. Phoenix.PubSub mostly
works locally. pg works for cross-node membership. LiveView's
WebSocket transport works. Hot reload of Phoenix modules works.

**Dependencies**: v0.3 + erly-concurrency Wave 4 (capability
`-tokio` clients) + Wave 5/7 (host-tier 1 blocking + tokio crates).

**Duration**: estimated 4-6 months.

## v0.5 -- Phoenix LiveView clustered (the acceptance test)

**Goal**: a 3-node DREAM cluster runs Phoenix LiveView with
PubSub + Presence across nodes, TLS, hot code reload, the major
BEAM strengths intact.

**Crates added**:
- `dreamvm-application` (`application_controller` + `application:start/1`
  boot path; owns the application-env table).
- `dreamvm-config` (Phoenix-required configuration surface;
  `dream.toml`/`VmConfig` + the `application:get_env/set_env/...` BIFs;
  `sys.config` ingestion).
- `dreamvm-logging` (Phoenix-required structured logging; tracing-based,
  not OTel; replaces the `:logger`/`error_logger` stubs).
- `dreamvm-host-runtime` (layer-8 adapter wrapping `erly-pg-host-tokio`
  as a DREAM-supervised tokio task; pg host integration Option A).

Scope reconciliation: JIT Tier 2 (type-specialized dispatch) and the
ThroughputPolicy second `SchedulingPolicy` are deferred to v0.6 (see
below). The v0.5 JIT growth is Tier-1/latency only; the scheduler stays
LatencyPolicy-only, which matches the IO/latency-bound LiveView workload.

**Phoenix readiness**: the headline. A `phoenix new myapp --live`
application deploys, runs across 3 DREAM nodes, serves HTTPS,
hot-reloads, with cross-node Presence working.

**Success criteria**:
- The full Phoenix LiveView acceptance test passes.
- Performance within 1.5x of C BEAM on the cluster benchmark.
- Startup latency under 100ms cold. (The earlier benchmarking-design
  draft cited a <200ms bar for an earlier milestone; <100ms is the v0.5
  target.)

This is the **first 1.0-eligible milestone**. The 1.0 sweep
follows v0.5 once stability soaks (per ADR 0007).

## v0.6+ -- production hardening (post-headline)

Work beyond v0.5 follows the consumer-profile priorities:

- **Multi-tenant primitives** (per
  `~/projects/dreamvm-docs/multi-tenant-security/`): per-tenant
  atom partitioning, ETS quotas, reduction budgets, audit log,
  sandbox policies, SOC2 / HIPAA / GDPR compliance posture.
- **Cluster ops hardening**: rolling upgrades, drain, health,
  add / remove nodes per `~/projects/dreamvm-docs/ops-story/`.
- **Observability stack**: structured logging, distributed
  tracing, metrics, profiling per
  `~/projects/dreamvm-docs/ops-story/`.
- **Performance**: JIT Tier 2 (type-specialized dispatch) and the
  ThroughputPolicy second `SchedulingPolicy` (both reconciled out of
  v0.5 -- the v0.5 headline is functional and its LiveView workload is
  IO/latency-bound, so neither is on the acceptance critical path);
  per-pool GC strategies, allocator tuning.
- **Embedded shapes**: WASM, microcontroller, unikernel.

These are not on the v0.5 critical path. They are real work that
gets prioritized post-headline based on which consumer profiles
have shipped.

## 1.0 -- stability commitment

Per ADR 0007. Triggers when:

- v0.5 is stable in production-shape use.
- At least one external consumer using DREAM in production.
- ~3 months of API soak without major restructurings.

The 1.0 sweep walks every public surface for stability, adds
`#[non_exhaustive]` where appropriate, locks the supported OTP
range, and tags. Post-1.0, semver is strict.

## Dependencies between milestones

Each milestone depends on its predecessor being **complete and fit
for purpose within its declared scope** (per
`docs/stewardship/scope-and-completeness.md`). No partial-milestone
work; no "v0.1 mostly done so we'll start v0.2."

Additionally, milestones v0.3+ depend on erly-concurrency wave
landings:

- v0.3 -> Wave 2 (`-tokio` adapter crates).
- v0.4 -> Waves 4-5 (capability `-tokio` clients, host tier 1).
- v0.5 -> Waves 7-9 (host tier 2/3, full cluster ops).

Confirm erly's wave landing dates against DREAM's milestone
starts; coordination point.
