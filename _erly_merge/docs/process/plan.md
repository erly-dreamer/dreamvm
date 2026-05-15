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
- Per-crate detail belongs in `docs/crates/<name>.md`; this doc
  names work-units and cross-references the scope docs.

## Now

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
`ready`, roadmap row flipped. Scope: `docs/crates/rizer-elixir-
quoted.md`.

`rizer-elixir-dbgi` follows next: Layer 2 sibling of
`rizer-erl-ast`, format-crate-tier with differential oracle
per ADR 0008. Scope: `docs/crates/rizer-elixir-dbgi.md`.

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

### Foundation buildout (5 waves)

Scope docs for nine new crates plus four widened crates landed
end-to-end: dist / cluster / node / live-coverage foundation.
New crates: `rizer-anchor`, `rizer-dist-pool`, `rizer-cluster-
strategy`, `rizer-cluster-fanout`, `rizer-erldist-tls-blocking`,
`rizer-node`, `rizer-erl-rewrite`, `rizer-cover-live`, plus the
`rizer_companion` Erlang library. Widened in place: `rizer-
erldist`, `rizer-erldist-blocking`, `rizer-rpc`, `rizer-cluster`.
Pre-1.0 widening; no version bumps. Per-crate detail in
`docs/crates/<name>.md`; implementation runs in five waves
behind the current *Now*.

**Wave 1: Foundation hardening.** Catch up the four widened
crates whose scope grew past their code: atom cache + SPAWN
opcodes (`rizer-erldist`); acceptor + lifecycle stream +
backpressure + clock source + health check + stats + send_blocking
(`rizer-erldist-blocking`); `erpc_call` + `server_call` +
`gen_server_call` + cancel (`rizer-rpc`); `ets::first_keys` +
Session-level codec delegation (`rizer-cluster`).

**Wave 2: Connection orchestration.** `rizer-anchor` (single-
crate lifecycle per ADR 0017's "split when the seam is load-
bearing") plus the `rizer_companion` Erlang library as anchor's
peer-side dependency. `rizer-dist-pool` generic over `Adapter`
so plaintext + TLS reuse (sequential fan-out at v0.1, parallel
earned by benchmark). `rizer-cluster-strategy` lands alongside.

**Wave 3: Multi-node + TLS.** `rizer-cluster-fanout` (composes
pool + cluster) and `rizer-erldist-tls-blocking` (sibling of
plaintext, same `Adapter` trait). `rizer-erl-rewrite` can land
in parallel; no dist-tier dependency.

**Wave 4: Node participation.** `rizer-node` Mode B (hidden) +
Mode C (visible with honest-stub global). Heaviest single
piece; benefits from earlier waves first.

**Wave 5: Live-coverage capstone.** `rizer-cover-live` composes
all prior waves: existing `rizer-cover` codec plus `rizer-rpc`
(BIF calls), `rizer-erl-rewrite` (form-patch path),
`rizer-anchor` (cleanup-on-disconnect), `rizer-dist-pool` +
`rizer-cluster-fanout` (fleet-wide surveys), widened `rizer-
cluster`. Single-crate lifecycle-oriented; ADR 0017's sans-io /
`-live` split does not apply (codec lives in `rizer-cover`).

First implementation steps (workspace `Cargo.toml` + xtask
`layer_map` + companion scaffold + wave-1 atom cache + oracle
probes + harness extensions + multi-OTP CI matrix) detailed in
`docs/design/02-roadmap.md` "First steps" section.

### Other active threads

- **Phase 9.5 sequence.** Nine ADR-0017 BIF-query pairs +
  three lifecycle wrappers shipped. Two BIFs deferred with
  documented unblock triggers (`supervisor:which_child/2` --
  OTP-28+ only; `net_kernel:nodes_info/0` -- opaque internal
  record). `rizer-crashdump-trigger` parked on peer-crashdump-
  channel design conversation.
- **Multi-OTP fixture infrastructure.** Shared helpers landed;
  adoption opt-in per crate via `--otp <vsn>` pattern in
  `docs/stewardship/multi-otp-fixtures.md`. Drift findings
  accumulated across edoc, behaviours, supervisor, exdoc.
- **Multi-OTP CI matrix (deferred from check-fixtures-compile
  MVP).** Single-toolchain compile-check shipped; multi-version
  matrix is next. Needs `.github/workflows/matrix.yml`, a
  `just preflight-matrix` recipe, and a per-version
  `oracles/fixture-compile/` oracle. Earns its place when the
  second drift incident lands or when GitHub-side CI becomes
  load-bearing for contributor onboarding. The foundation
  buildout will likely promote this; atom-cache header shape
  and TLS dist defaults both vary across OTP versions.
- **Serde adoption (ADR 0014).** Shipped on rizer-symbols,
  rizer-crashdump, rizer-etf, rizer-trace-events, plus
  fprof's siblings. Remaining candidates wait for a non-test
  consumer.
- **`rizer-project-probe/gleam_demo` third-party drift.**
  Committed `build/packages/glisten` uses `list.range/2`
  which no longer exists in `gleam_stdlib`; filtered out by
  `check-fixtures-compile` today. Needs an upstream-version-
  pinned regeneration pass eventually. Not blocking.

## Recent discoveries

- Atom cache (`DFLAG_DIST_HDR_ATOM_CACHE`) per-direction
  unidirectional state confirmed against OTP source (`erts/
  emulator/beam/external.c`, prime-2039 hash distribution);
  planned wire-format shape matches.
- `rizer-node` Mode C global participation chosen as
  `HonestStub`: respond to `init_connect` with immediate
  `in_sync` claiming zero names, drop subsequent phases
  silently. Full `global` participation is a separate future
  undertaking.
- `rizer_companion` introduces a new artifact type to the
  repo: an Erlang library, not a Rust crate. Lives at
  `companion/rizer_companion/`. Required for `rizer-anchor`'s
  cleanup-on-disconnect AND for `rizer-cluster`'s
  `ets::first_keys` (key iteration peer-side without dragging
  the table over the wire).
- The buildout direction is forward: foundation hardening
  flows into orchestration, fans into multi-node + TLS, then
  node participation, then live-coverage capstone -- each
  wave consumes what the prior wave landed.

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

- **First foundation crate to hit 1.0.** `rizer-etf` is the
  confirmed leading candidate (exercised without surface gaps
  across phases 3, 6, and 7). Trigger: a consumer that wants
  the SemVer / Hyrum's Law contract ADR 0007 names. Revisit
  when one appears.
- **Foundation-buildout open questions.** Three load-bearing
  ones live in the new scope docs: `rizer-node` Mode C
  concurrency model when `SpawnHandler` is long-running
  (dedicated executor / per-peer task / block read loop);
  `rizer-dist-pool` parallel fan-out trigger (which workload
  makes the benchmark fair); `rizer_companion` deployment
  story (rebar3 dep / `mix.exs` dep / raw `.beam` -- pick at
  first consumer). Cross-ref each crate's scope doc.
- **`LowLevelInstruction` consolidation.** rizer-relup defines
  a strict-subset enum; rizer-appup defines a unified enum.
  Reconciliation earns its place when rizer-hcr-safety confirms
  which representation consumers prefer.
- **`DistEvent::Closed` reason payload + post-handshake error
  consolidation.** Today `Closed` is payload-free; consumers
  call `Adapter::poll` again to get the reason. A
  `Closed { reason: ClosedReason }` variant would surface the
  reason at event-emission time AND collapse the per-shape
  `DistBlockingError` post-handshake variants. ADR-tier API
  change; earns its place when a consumer pattern surfaces
  that matches on specific channel-down variants frequently
  enough that variant-count surface is friction. Touches
  rizer-erldist, rizer-erldist-blocking, rizer-rpc, harness
  mock, plus phase-9.5 live wrappers' `NodeDown` variants.
- **rizer-spec-diff per-position consumer-facing data.**
  Internal classification is per-position; consumer-facing
  variant is per-function. Per-position exposure lands when
  `rizer-types` provides typed-lattice support. Detail in
  `docs/crates/rizer-spec-diff.md`.
- **`OtpFixture` boot race for application-controller state.**
  EPMD readiness probe confirms net_kernel is listening, but
  application_controller's "running" set is populated slightly
  later. Lift `rizer-app-runtime`'s local helper to generic
  `OtpFixture::wait_for_applications(&[atom,...])` on the
  second crate that hits the application_controller running-set
  race specifically.
- **`which_child/2` deferral.** Two unblock triggers: (a)
  supported peer-OTP floor moves from 26+ to 28+, or (b) the
  multi-OTP fixture CI lane graduates to mandatory. Detail in
  `docs/crates/rizer-supervisor.md`.
- **`rizer-logger-events` shape.** Candidate phase-9 crate for
  parsing OTP `logger` event maps + SASL reports + legacy
  `error_logger` formats. Lean parsers-only at v0.1; ingestion
  belongs to a future consumer crate. Earns its place when the
  boundary is settled; add to roadmap once the scope is named.

Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.
