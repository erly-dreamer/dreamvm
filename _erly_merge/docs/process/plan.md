# rizer plan

The rolling-resolution plan. Detail decreases with distance from
*Now*. Past items are pruned; the doc is forward-looking.

Target: <=250 lines. Far-term sections stay short by design --
detail in *Eventually* is a smell. The budget guards against
dumping-ground use; losing genuinely useful detail to make a
number is the wrong trade.

See `loop.md` for how to update this file.

## Update protocol

- *Now* is **only** in-progress work plus the immediately-next
  item. Not a running history of the phase. Once a chunk reaches
  DoD, its narrative moves to *Last completed*.
- *Last completed* is **capped at one item** and overwritten
  on each chunk completion -- not appended to. The git log is
  the canonical history; this section is just the most-recent
  hand-off for an agent picking up cold.
- A "chunk" is the DoD-reaching unit, not the commit -- a
  buildout that ships across buildout + review-fix +
  status-flip commits is one chunk; replace *Last completed*
  when the chunk lands, not after each commit within it.
- Items move *into* *Now* from *Up next* when work begins.
- *Recent discoveries* gets distilled and emptied at each loop
  step. A non-empty discoveries section after a commit means the
  loop was not followed.
- *Eventually* mostly points at the roadmap; do not duplicate
  the roadmap here.

**`rizer-elixir-quoted` buildout.** Source-text structural
scanner for Elixir: module / function / use / import / alias /
require records via tree-sitter-elixir. Layer 3, depends on
`rizer-source`. Mirrors the rizer-edoc / rizer-exdoc scanner
discipline (structural anchors, expression-deep walking left
to consumers). Picked first over the heavier `rizer-elixir-dbgi`
because it validates the structural-scanner pattern further
and ships in a single-commit buildout shape. **DoD:** real-
fixture tests under pinned-toolchain compile, five workspace
gates green plus `check-fixtures-compile`, scope-doc Status
`ready`, roadmap row flipped.

`rizer-elixir-dbgi` follows next: Layer 2 sibling of
`rizer-erl-ast`, format-crate-tier with differential oracle
per ADR 0008. Module + definition-level metadata for v0.1;
deep expression typing deferred to a future
`rizer-elixir-expr` sibling.

## Last completed

**Elixir-AST design pass.** Two scope docs land: `rizer-elixir-
quoted` (Layer 3, source-text via rizer-source, structural-
scanner discipline mirroring edoc/exdoc) and `rizer-elixir-dbgi`
(Layer 2, `Term`-input format crate, sibling of rizer-erl-ast,
differential oracle per ADR 0008, module + definition-level
scope for v0.1). The earlier `rizer-elixir-ast` roadmap row
split into two rows; phase-8 narrative rewritten to explain
the split-by-consumer-profile cut and reference both scope
docs. Diarizer's silent-Nil-substitution pattern is explicitly
rejected in the dbgi scope doc per the resilience discipline.

## Up next

The roadmap at-a-glance table at the bottom of `02-roadmap.md`
is the source of truth for shipped / anticipated / candidate.
Per-crate scope and consumer profiles live in
`docs/crates/<name>.md`; do not duplicate the roadmap here.

Currently-active threads worth knowing about beyond the
table:

- **Phase 9.5 sequence.** Nine ADR-0017 BIF-query pairs
  + three lifecycle wrappers shipped (see at-a-glance
  for the full list). Two BIFs deferred with documented
  unblock triggers (`supervisor:which_child/2` -- OTP-28+
  only; `net_kernel:nodes_info/0` -- opaque internal
  record). Remaining phase-9.5 crates parked on explicit
  triggers: `rizer-anchor` (second-consumer rule);
  `rizer-crashdump-trigger` (peer-crashdump-channel
  design conversation). Both still parked; chunks have
  pivoted into phase 2 / phase 8 (boot-script,
  behaviours, project-lock, edoc all shipped).
- **Multi-OTP fixture infrastructure** -- shared helpers
  landed; adoption is opt-in per crate via the `--otp <vsn>`
  pattern documented in `docs/stewardship/multi-otp-fixtures.md`.
  Drift findings accumulated: rizer-edoc (OTP-27 `-doc`
  migration emptied realfixtures), rizer-behaviours (OTP-28
  `fun Mod:F/A` in real `gen_server.erl`), rizer-supervisor
  `which_child/2` deferral (OTP-28+), and rizer-exdoc's hard
  pin on Elixir 1.19.4 captured in upstream-footguns. The
  trigger language ("third concrete adopter lifts CI lane
  into *Now*") is superseded by the explicit follow-up entry
  below for the Multi-OTP CI matrix.
- **Serde adoption (ADR 0014).** Now shipped on
  rizer-symbols, rizer-crashdump, rizer-etf,
  rizer-trace-events, rizer-fprof's siblings (eprof,
  cprof, msacc). Remaining candidates (rizer-erl-ast,
  rizer-spec, rizer-fprof, rizer-beam-format, rizer-disk-log,
  rizer-dets, rizer-ets-snapshot) still wait for a
  non-test consumer.

- **Multi-OTP CI matrix (deferred from check-fixtures-compile
  MVP).** Single-toolchain compile-check shipped; multi-version
  matrix is the next step. Dimensions: OTP 26 / 27 / 28
  (paired with the matching Elixir build via mise's
  `-otp-NN` suffix); Gleam version axis worth carrying since
  Gleam's Erlang code-gen depends on specific Erlang APIs.
  Needs: `.github/workflows/matrix.yml` (no GitHub workflows
  exist yet), a `just preflight-matrix` recipe iterating via
  `mise exec erlang@<vsn> --`, and a `oracles/fixture-compile/`
  per-version compile-result oracle for differential tracking
  (warnings vs errors differ across versions). Earns its place
  when the second drift incident lands or when GitHub-side CI
  becomes load-bearing for contributor onboarding.

- **`rizer-project-probe/gleam_demo` third-party-package
  drift.** Committed `build/packages/glisten` uses
  `list.range/2` which no longer exists in `gleam_stdlib`.
  Currently filtered out by `check-fixtures-compile` via the
  `gleam_project_is_eligible()` guard (multi-package projects
  are skipped). Real drift in the fixture corpus; needs an
  upstream-version-pinned regeneration pass eventually. Not
  blocking; the project-probe fixture's purpose (test layout
  detection) is unaffected by the stale Gleam stdlib.

- **Foundation buildout (scope landed, implementation queued).**
  Thirteen scope-doc changes recorded the full dist / cluster /
  node / live-coverage foundation end-to-end: nine new crates
  anticipated (`rizer-anchor`, `rizer-dist-pool`,
  `rizer-cluster-strategy`, `rizer-cluster-fanout`,
  `rizer-erldist-tls-blocking`, `rizer-node`, `rizer-erl-rewrite`,
  `rizer-cover-live`, plus the `rizer_companion` Erlang library)
  and four existing crates widened in place (`rizer-erldist`,
  `rizer-erldist-blocking`, `rizer-rpc`, `rizer-cluster`). Pre-1.0
  widening; no version bumps. Per-crate detail in
  `docs/crates/<name>.md`. Implementation runs in five waves
  behind the current *Now*:

  - **Wave 1: Foundation hardening.** Catch up the four
    widened crates whose scope grew past their code -- atom
    cache + SPAWN opcodes in `rizer-erldist`; acceptor +
    lifecycle stream + backpressure + clock source + health
    check + stats in `rizer-erldist-blocking`; `erpc_call` +
    `server_call` + cancel in `rizer-rpc`.
  - **Wave 2: Connection orchestration.** `rizer-anchor`
    (single-crate lifecycle per ADR 0017's "split when the seam
    is load-bearing"), `rizer-dist-pool` (generic over
    `Adapter` so plaintext + TLS reuse; sequential fan-out at
    v0.1, parallel earned by benchmark), `rizer-cluster-
    strategy`. The companion library ships alongside anchor as
    its peer-side dependency. With anchor + pool in place,
    `rizer-cluster`'s `ets::first_keys` + Session-level codec
    delegation land too.
  - **Wave 3: Multi-node + TLS.** `rizer-cluster-fanout`
    (composes pool + cluster) and `rizer-erldist-tls-blocking`
    (sibling of plaintext, same `Adapter` trait).
    `rizer-erl-rewrite` can land in parallel; no dist-tier
    dependency.
  - **Wave 4: Node participation.** `rizer-node` (Mode B
    hidden + Mode C visible with honest-stub global).
    Heaviest single piece; benefits from earlier waves first.
  - **Wave 5: Live-coverage capstone.** `rizer-cover-live`, the
    "last mile" application that motivated the buildout. Depends
    on the existing `rizer-cover` codec plus everything earlier
    waves land: `rizer-rpc` (BIF calls), `rizer-erl-rewrite`
    (form-patch path), `rizer-anchor` (cleanup-on-disconnect),
    `rizer-dist-pool` + `rizer-cluster-fanout` (fleet-wide
    surveys), widened `rizer-cluster`. Single-crate lifecycle-
    oriented per CLAUDE.md's "phase-9.5 crates whose value-add
    is lifecycle stay single-crate" -- ADR 0017's sans-io /
    `-live` split does not apply (the codec already lives in
    `rizer-cover`).

## First implementation steps

When foundation-buildout implementation starts (currently all
nine new crates are scope-doc-complete with no code), the
literal first work units are:

1. **xtask `layer_map` + `Cargo.toml` workspace entries.**
   `crates/xtask/src/main.rs::layer_map` gains the nine new
   crates: `rizer-anchor` (6), `rizer-dist-pool` (6),
   `rizer-cluster-strategy` (6), `rizer-cluster-fanout` (7),
   `rizer-erldist-tls-blocking` (5), `rizer-node` (7),
   `rizer-erl-rewrite` (3), `rizer-cover-live` (7), plus
   `rizer-cluster-mutate` (6) when its scope doc lands. The
   workspace root `Cargo.toml` gains a `members` entry per
   crate. Without these, `cargo xtask check-layers` will not
   recognize the new crates and `cargo build --workspace`
   skips them.
2. **Companion library scaffold.** Create
   `companion/rizer_companion/` with a `rebar.config`,
   `src/rizer_companion.app.src`, and empty initial modules:
   `rizer_companion`, `rizer_companion_anchor_proc`,
   `rizer_companion_ets_helper`, `rizer_companion_app`. Per
   `docs/companion/rizer_companion.md`. The scaffold lands
   before `rizer-anchor` so anchor's first integration test
   has a real peer-side module to load.
3. **Wave 1 starts with `rizer-erldist` atom cache + SPAWN
   family.** The longest-pole foundation widening: atom
   cache (`DFLAG_DIST_HDR_ATOM_CACHE`, per-direction
   unidirectional state, prime-2039 hash) is substantial
   (~6-8 weeks per the buildout estimates) and gates every
   downstream consumer that wants the OTP-default header
   shape. Plan a focused implementation pass; do not
   interleave with the lifecycle stream / backpressure /
   stats work in `rizer-erldist-blocking` -- those land
   sequentially in wave 1 after the atom cache.
4. **Differential oracle probes.**
   `crates/rizer-erldist/oracles/` gains new probe Erlang
   code for atom-cache scenarios (cache hit / miss / flush
   shapes), SPAWN-family scenarios (`SPAWN_REQUEST` /
   `SPAWN_REPLY` / `SPAWN_REQUEST_TT`), and concurrent
   in-flight RPC (interleaved alias sends). The probe
   builds extend the existing `oracles/erldist/probe.erl`
   pattern; do not invent a new oracle shape.
5. **MockAdapter feature additions to `rizer-otp-harness`.**
   Per the Pending list in
   `docs/crates/rizer-otp-harness.md`: trap_exit, inbound
   `$gen_call`, multi-pid fan-out, slow-peer
   `send_blocking`, lifecycle event scripting, multi-peer
   `MultiMockAdapter`, TLS cert verifier hooks, handler
   panic injection. Each lands when its first consumer
   wave is ready; do not pre-build modes without a
   consumer.
6. **OtpFixture extensions.** Per the same Pending list:
   `with_companion_library()`,
   `OtpNodeSpec::otp_release(major)`, `with_tls(config)`,
   `start_cluster(n)`, `with_coverage_support()`,
   `compile_and_load(...)`. Same first-consumer rule
   applies.
7. **Multi-OTP CI matrix.** Already named explicitly in
   *Up next* (deferred from check-fixtures-compile MVP):
   `.github/workflows/matrix.yml`, `just preflight-matrix`,
   per-version `oracles/fixture-compile/` results. The
   foundation buildout makes this load-bearing for the
   `rizer-erldist` atom-cache work (header shape varies
   across OTP versions) and for
   `rizer-erldist-tls-blocking` (TLS dist defaults shifted
   in OTP 26).

Each step has a clear handoff: the scope doc owns the
contract, the implementation lands the code, the tests verify
against real OTP (via `rizer-otp-harness::OtpFixture` plus
the oracle probes). Step 1 is mechanical; steps 2 and 5-7 are
infrastructure-tier; steps 3 and 4 are the substantive
engineering work that gates the rest of the buildout.

## Eventually

Phases 7-11 of `docs/design/02-roadmap.md`. Detail there, not
here. Pull items into *Now* as they come into view.

## End state

`rizer` is "as far as we want to take it" when the foundations
have proved solid through real use, the applications worth
building exist (cluster explorer, HCR safety, possibly more),
and the maintenance burden is sustainable. There is no formal
finish line; the maintainer declares done. Until then, the loop
runs.

## Open questions

- **First foundation crate to hit 1.0.** All foundation and
  protocol crates now at v0.1 ready. `rizer-etf` is the
  confirmed leading 1.0 candidate: exercised without surface
  gaps across phases 3, 6, and 7. Trigger is a consumer that
  wants the SemVer / Hyrum's Law contract ADR 0007 names; none
  exists yet. Revisit when one appears.
- **`LowLevelInstruction` consolidation.** rizer-relup
  defines a strict-subset enum to type-enforce the relup
  invariant; rizer-appup defines a unified enum carrying
  both high-level and low-level. Reconciliation
  (probably splitting rizer-appup::Instruction into
  HighLevel + LowLevel + a sum) earns its place when
  rizer-hcr-safety confirms which representation
  consumers prefer. Not earned at v0.1.
- **rizer-spec-diff per-position consumer-facing data.** The
  internal classification compares per-position to produce
  the `ParameterNarrowed` verdict, but the consumer-facing
  variant is per-function. Per-position exposure lands when
  `rizer-types` provides typed-lattice support. Details in
  `docs/crates/rizer-spec-diff.md` Deferred section.
- **Enrich `DistEvent::Closed` with a reason payload.** Today
  the variant is payload-free; consumers wanting the
  closure reason (missed-tick / EOF / I/O error / decode
  failure) call `Adapter::poll` again and inspect the
  canonical `Err(...)`. Adding `Closed { reason:
  ClosedReason }` lets consumers get the reason at event-
  emission time without the second-poll round trip. Mild
  naming-clash risk with the existing handshake-tier
  `CloseReason`; pick distinct names in docs. Earns its
  place when a consumer wants the reason for logging or
  retry-policy decisions without paying the extra poll.
  Touches rizer-erldist, rizer-erldist-blocking,
  rizer-rpc, rizer-otp-harness mock, rizer-explorer
  testing, plus the 8 phase-9.5 live wrappers' `NodeDown`
  variants if they want to surface the reason in turn.

- **Consolidate `DistBlockingError` post-handshake channel-
  down variants.** `PeerNotResponding`, `Read{UnexpectedEof}`,
  `Read{other}`, `Write{io_error}`, `DecodeAfterHandshake`,
  and `Closed` all signal "channel is no longer usable" with
  different operational reasons. After the `DistEvent::Closed`
  wiring, the consumer-facing signal is uniformly the event;
  the Err variants are second-poll fallbacks preserving
  forensic detail. A `Closed { reason: ClosedReason }`
  consolidated variant could collapse the post-handshake
  ones while preserving the discrimination. ADR-tier API
  change (touches all consumers that match specific
  variants -- the `dead_peer_detection` test, anyone
  downcasting an `XLiveError::Adapter(Box<_>)` inner). Earns
  its place when a consumer pattern surfaces that matches
  on specific channel-down variants frequently enough that
  the variant-count surface is friction.


- **`OtpFixture` boot race for application-controller state.**
  The harness's EPMD readiness probe confirms net_kernel is
  listening, but the application_controller's "running" set
  is populated slightly later. `rizer-app-runtime`'s realotp
  test has a polling helper (`wait_for_kernel_and_stdlib`)
  built on top of the new `poll_until`; lift to a generic
  `OtpFixture::wait_for_applications(&[atom,...])` on the
  second crate that hits the application_controller running-
  set race specifically -- not a generic "next realotp
  consumer" trigger. The race is app-controller-specific;
  unrelated harness flakes do not count.

- **`which_child/2` deferral has two unblock triggers.**
  Either (a) the supported peer-OTP floor moves from 26+ to
  28+, or (b) the multi-OTP fixture CI lane graduates to
  mandatory. `rizer-supervisor` is the first phase-9.5 crate
  with a peer-version-absent BIF, so it is itself the natural
  graduation trigger for the multi-OTP CI lane under (b);
  under (a) the deferral unblocks without infrastructure
  work. Detail in `docs/crates/rizer-supervisor.md` Deferred
  + Open questions.

- **`rizer-logger-events` shape.** Candidate phase-9 crate
  for parsing OTP `logger` event maps + SASL crash / progress
  / error reports + legacy `error_logger` formats. Real gap
  -- tool builders writing log shippers, alerting systems,
  and post-mortem analyzers roll their own today. The shape
  question: just the event-shape parsers (sans-io foundation;
  in scope), or a streaming-ingestion abstraction layered
  on top (out of scope -- consumer choice). Lean parsers-
  only at v0.1; ingestion belongs to a future consumer crate.
  Earns its place when the boundary is settled; add to
  roadmap at-a-glance as `candidate` once the scope is named.

- **Foundation-buildout open questions.** Three load-bearing
  ones live in the new scope docs: `rizer-node` Mode C
  concurrency model when `SpawnHandler` is long-running
  (dedicated executor / per-peer task / block read loop);
  `rizer-dist-pool` parallel fan-out trigger (which workload
  makes the benchmark fair); and `rizer_companion`
  deployment story (rebar3 dep / `mix.exs` dep / raw `.beam` --
  three options documented, pick at first consumer).

Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.

## Recent discoveries

- Foundation-tier scope docs landed (see *Up next* foundation-
  buildout entry for the full enumeration). Captured here for
  the loop step; routed to *Up next* + per-crate scope docs.
- Atom cache (`DFLAG_DIST_HDR_ATOM_CACHE`) per-direction
  unidirectional state confirmed against OTP source
  (`erts/emulator/beam/external.c:347-448`, prime-2039 hash
  distribution); planned wire-format shape matches.
- `rizer-node` Mode C global participation chosen as
  `HonestStub`: respond to `init_connect` with immediate
  `in_sync` claiming zero names, drop subsequent phases
  silently. Full `global` participation is a separate future
  undertaking.
- `rizer_companion` introduces a new artifact type to the
  repo: an Erlang library, not a Rust crate. Lives at
  `companion/rizer_companion/`. Required for `rizer-anchor`'s
  cleanup-on-disconnect AND for `rizer-cluster`'s
  `ets::first_keys` (key iteration peer-side without
  dragging the table over the wire).
