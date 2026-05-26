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

**Now: Concurrency buildout substantively complete (Waves 0-9 landed;
Wave 10 partially landed -- pool-multiplexing item done, two items remain
deferred-with-trigger).**

All ten waves of the concurrency buildout have been worked through.
Waves 0-9 landed across ~70 commits. Wave 10's three "opportunistic"
items: the `Multiplexed` pool layout coordinator landed (the config
shape was already public; this wave completes its dispatch). The
remaining two (`tokio-console` integration polish; per-core
`LocalSet` variant) stay deferred per the buildout plan -- each
revisits when its workload trigger fires.

### Landed
- **Wave 0 (docs PR)**: ADRs 0028-0032, design docs 06-08 + glossary,
  capability-family-shape.md, buildout plan, stewardship / CLAUDE /
  by-design / roadmap edits, MSRV 1.75.
- **Wave 1 (rename sweep)**: 21 `-live` -> `-blocking` + dist-pool /
  node -> `-blocking` + rpc-live absorbed into rpc-blocking.
- **Wave 1.5 (shared pool types)**: `rizer-dist-pool-types`.
- **Wave 2 (async adapter tier)**: `Adapter::waker` + `AsyncAdapter`
  trait surface; `rizer-epmd-tokio`, `rizer-erldist-tokio`,
  `rizer-erldist-tls-tokio`, `rizer-rpc-tokio`, `MockAsyncAdapter`.
- **Wave 3 (async pool tier, partial)**: `rizer-dist-pool-tokio`.
- **Wave 4 (async capability clients)**: 15 of 17 -tokio clients.
- **Wave 5 (host tier 1 blocking)**: Node API extensions,
  `rizer-genserver-blocking`, `rizer-supervisor-host-blocking`.
- **Wave 6 (rizer-node-tokio rewrite, Mode A only)**: async node
  substrate with initiator-only client support.
- **Wave 7 (host tier 1 tokio)**: `rizer-genserver-tokio`,
  `rizer-supervisor-host-tokio`.
- **Wave 8 (host tier 2)**: pg-host, erpc-host, code-host (blocking + tokio).
- **Wave 9 (host tier 3)**: global-host, io-host, net-kernel-host
  (blocking + tokio).

### Carried-forward follow-ups (gated, with engineering reasons)
- **Wave 3**: `rizer-dist-pool-blocking` thread-per-peer re-architecture
  (ADR 0030); `rizer-dist-pool-tokio-local` (Pattern G per-core).
  Invasive consumer migration; follow-up wave.
- **Wave 4**: `rizer-eprof-tokio` (Mutex-guard borrow-checker fix);
  `rizer-cover-tokio` (lifecycle paths need async-anchor +
  async-cluster-fanout that don't exist yet).
- **Wave 2 / Wave 6**: async acceptor-path handshake bug in
  `rizer-erldist-tokio` (`#[ignore]`'d test). Initiator path works;
  Mode B/C on `rizer-node-tokio` is gated on this fix.
- **Wave 8 / Wave 9 scope-reductions** documented per-crate:
  global-host's cluster-wide lock-set protocol; io-host's extended
  group-leader behaviour; erpc-host's alias-reply / abandon /
  noconnection; code-host's load_module mutation; pg-host's
  cluster-wide CRDT broadcast.

### Wave 10 (opportunistic, deferred-with-trigger)
Per `docs/process/concurrency-buildout-plan.md` Phase 10:
- ~~Pool multiplexing layout~~ -- **landed**: `rizer-dist-pool-tokio`
  now honours `PoolLayout::Multiplexed { peers_per_task }` via a
  coordinator that hosts grouped peer actors in a `FuturesUnordered`.
  Fill-up placement; coordinators live until pool shutdown; per-peer
  panics are caught at the actor-future boundary and surface as
  `PeerDownReason::Panicked` events (same wrapping under `TaskPerPeer`
  for symmetric semantics, closing a latent silent-panic gap there).
- `tokio-console` integration polish.
- Single-threaded async pool variant refinements.
Remaining items revisit when their workload triggers fire.

### Status

The toolbox now ships a complete capability triplet (codec +
`-blocking` + `-tokio`) for 15 capabilities, a tokio async adapter +
pool + RPC driver tier, an async node substrate (Mode A), and host
crates for the five locally-participating BEAM protocols (genserver,
supervisor, pg, erpc, code, global, io, net-kernel) in both runtimes.
The follow-ups are gated work, not in-scope drift.

- **Wave 0 (docs PR):** ADRs 0028-0032, design docs 06-08 +
  glossary, capability-family-shape.md, buildout plan,
  CLAUDE/by-design/roadmap edits, MSRV bump to 1.75.
- **Wave 1 (rename sweep):** 21 `-live` -> `-blocking` renames
  + `rizer-dist-pool` -> `-blocking` + `rizer-node` -> `-blocking`
  + `rizer-rpc-live` absorbed into `rizer-rpc-blocking`. Pilot
  + 23 fan-out commits.
- **Wave 1.5 (shared pool types):** `rizer-dist-pool-types`
  extracted; blocking and tokio pools are siblings.
- **Wave 2 (async adapter tier):** Adapter::waker + AsyncAdapter
  trait surface; `rizer-epmd-tokio`, `rizer-erldist-tokio`,
  `rizer-erldist-tls-tokio`, `rizer-rpc-tokio`, MockAsyncAdapter
  in `rizer-otp-harness` behind `mock-tokio` feature. Known
  Wave-6 follow-up: async acceptor-path handshake bug (`#[ignore]`'d
  test in rizer-erldist-tokio).
- **Wave 3 (async pool):** `rizer-dist-pool-tokio` built with
  `TaskPerPeer` layout, cancellation-safe. `Multiplexed` layout
  shipped initially as a config knob only; the coordinator that
  realises it landed under Wave 10 (above).

**Wave 3 known gaps (pre-existing; not blocking but worth fixing):**
- `rizer-dist-pool-tokio` does not transition a peer's entry out of
  `Up` when its actor exits after handshake (adapter close,
  `PeerNotResponding`, panic). The actor emits the right
  `PoolEvent::PeerDown` and the cmd_tx becomes dead, but the entry
  stays `Up`, `with_peer` returns `NoSuchPeer` opaquely, and reconnect
  never fires for these paths. `on_connect_failure` covers the
  pre-`Up` connect-time failure path only. Fix: a small supervisor
  task draining `events_tx` and routing post-`Up` `PeerDown` events
  through a `compute_next_state` analog (mirroring the connect-failure
  path). Symmetric to the blocking pool's lazy `cmd_tx.send -> Err`
  panic detection per ADR 0030.

**Wave 3 deferred items (follow-ups before promoting blocking pool
status to ready):**
- Re-architect `rizer-dist-pool-blocking` per ADR 0030 (thread-per-
  peer + adapter waker; remove `tick`; add `with_peer` / `fan_out`
  / `poll_events` / `shutdown`). Consumer migration affects
  `rizer-cluster-fanout`, `rizer-cover-blocking`, `rizer-anchor`,
  possibly `rizer-node-blocking`.
- `rizer-dist-pool-tokio-local` (Pattern G: per-core `LocalSet` /
  `LocalAsyncAdapter` variant).

**Wave 4 -- async capability clients (in flight).** For each
capability codec, add a `-tokio` client matching the `-blocking`
sibling. Priority order per buildout plan.

**Wave 4 landed (15 of 17):**
- `rizer-supervisor-tokio`, `rizer-pg-tokio`, `rizer-global-tokio`
- `rizer-net-kernel-tokio`, `rizer-app-runtime-tokio`
- `rizer-cluster-tokio` (rolls its own ClusterClient)
- `rizer-code-tokio`, `rizer-process-info-tokio`
- `rizer-system-info-tokio`, `rizer-msacc-tokio`
- `rizer-persistent-term-tokio`, `rizer-cprof-tokio`
- `rizer-fprof-tokio`, `rizer-trace-tokio` (lifecycle), `rizer-instrument-tokio`

**Wave 4 remaining (2):**
- `rizer-eprof-tokio` -- Gleader-discipline async wrapper. One
  attempted buildout left borrow-checker errors (`tokio::sync::Mutex`
  guard double-`&mut`). Re-attempt with `adapter` and `rpc` in
  separate `Mutex` cells (or via take-then-put pattern) instead of
  one wrapping `Mutex<(adapter, rpc)>`.
- `rizer-cover-tokio` -- the capstone lifecycle wrapper. Gated by
  Wave 3 deferrals: needs `rizer-anchor-tokio` (cleanup-on-disconnect
  for tokio) and an async `rizer-cluster-fanout` for
  `ClusterCoverSession`. The native-path async session can ship
  before those; the form-patch and ClusterCoverSession paths wait.

Done criteria: a `rizer-X-tokio` crate exists for every codec that
has a `rizer-X-blocking` consumer; `just preflight` green; status
flips to ready as Wave 6 (`rizer-node-tokio`) gains consumers.

## Up next (post-Wave-4)

- **Wave 3 deferrals**: dist-pool-blocking re-architecture (per
  ADR 0030: thread-per-peer + adapter waker; remove `tick`).
  Invasive consumer migration affects `rizer-cluster-fanout`,
  `rizer-cover-blocking`, `rizer-anchor`, possibly
  `rizer-node-blocking`. Also `rizer-dist-pool-tokio-local`
  (Pattern G).
- **Wave 2 deferral**: async acceptor-path handshake bug in
  `rizer-erldist-tokio` (and `rizer-erldist-tls-tokio` by
  inheritance). Test `#[ignore]`'d at
  `crates/rizer-erldist-tokio/tests/realotp.rs::listener_accept_no_epmd`.
  Must be fixed before Wave 6 (`rizer-node-tokio`).
- **Wave 5 -- host tier 1 blocking**: `rizer-genserver-blocking`,
  `rizer-supervisor-host-blocking`. Surfaces `rizer-node-blocking`
  API extensions (mailbox-enriched gen_call dispatch, sys-message
  routing, atomic spawn-and-register).
- **Wave 6 -- `rizer-node-tokio` rewrite**: not a port. Choose
  ownership model (Arc<Mutex<>> vs actor pattern) against Wave
  5's stabilised API. Requires Wave 2 acceptor-handshake fix.
- **Waves 7-10**: host tier 1 tokio, host tiers 2 + 3, opportunistic.

## Last completed

**Post-Track-B polish + perf retrofit.** Two cross-cutting fixes
discovered during a routine consumer-precision audit, plus a substrate
perf primitive + downstream retrofit, plus review-driven follow-ups.

- **BDD canonicalisation (Union & Leaf shapes).** Lattice `mk_branch`
  gained two new reductions (redundant-positive-atom,
  redundant-negative-atom) so `(integer()|float()) & 1..10` interns as
  `IntRange{1,10}` rather than a two-level Intersection node. `is_subtype`
  already answered correctly; the gap was structural identity. Five
  canonicalisation tests pin the invariant. The contract is documented
  in `docs/by-design.md` ("mk_branch collapses (Union & Leaf) ...").
- **`atom_implies_pos` UserType arm fix.** Distinct `UserType(A)` and
  `UserType(B)` references were claimed `Some(false)` (disjoint) at the
  atom level, pre-empting body-table resolution -- which made
  `is_subtype(file:date_time/0, calendar:datetime/0)` return `false`
  even with the file alias body registered to calendar's. The bug was
  latent (no test exercised the path) until the new BDD reductions'
  chain checks started consuming `atom_implies_pos`. Fixed to `None`
  (independent, let leaf decide); the comment block already justified
  this; only the code arm was wrong. Two regression tests added
  (integration-level via subtype query + lattice-level via the exact
  `bdd_and` shape that misfires).
- **`TypeCtx::fork` + per-thread stdlib template.** `register_stdlib_types`
  costs ~1.5ms/ctx (403 lattice constructions). Now `TypeCtx::fork()` clones
  arena state cheaply, and `rizer_types_stdlib::fresh_ctx()` /
  `fresh_ctx_with_widening(w)` lazily build a stdlib-populated template
  once per thread and return forks. Measured 13.3x speedup
  (~1.5ms -> ~0.11ms per ctx). `fork_with_widening` flushes apply
  memo-tables on widening change so a looser fork doesn't inherit a
  tight template's `any()` fallback.
- **Diarizer retrofit (consumer side).** 12 call sites converted to
  `program_ctx(table)` / `program_ctx_with_widening(w, table)` helpers
  in `diarizer-callgraph`, which fork from the stdlib template and
  layer program-declared types on top. Conflict resolution intentionally
  shifted to program-wins (was stdlib-wins under the old
  `seed_program_ctx`); documented in `program_ctx`'s helper doc.
  1175 diarizer tests still passing.

Real bugs / design improvements caught and fixed during the polish:
- `atom_implies_pos` UserType arm regression test
  (`distinct_user_type_atoms_are_not_disjoint_in_lattice`) was
  added; an `atom_implies_pos` comment-vs-code drift sweep confirmed
  the fixed arm was the only instance.
- Fresh-eyes review caught the `fork_with_widening` memo-leak edge
  case (loose fork of tight template inherits widened-`any()` cache)
  and the diarizer-side bridge test asserting a rizer invariant from
  the wrong crate; both fixed in the same session.

Track B (diarizer adoption) itself merged into diarizer/main as a
46-commit linear ff just before this session. PrimedType is the
salsa<->arena seam; the campaign-living doc is archived at
`~/diarizer-core-refactor.archive.md`. (Per-commit detail in git.)

## Up next

- Wave 1: complete the `-live` -> `-blocking` rename
  workspace-wide (~21 crates plus `rizer-dist-pool` and
  `rizer-node-blocking`). Parallelisable across agents per the
  buildout plan.
- Wave 2: async adapter tier (`rizer-erldist-tokio`,
  `rizer-erldist-tls-tokio`, `rizer-epmd-tokio`,
  `rizer-rpc-tokio`). Scope docs already drafted; copy
  in alongside the buildout.
- Wave 3: `rizer-dist-pool-tokio`.
- Wave 4: per-capability `rizer-X-tokio` clients (~17 crates).
- Wave 5: host tier 1 blocking (`rizer-genserver-blocking`,
  `rizer-supervisor-host-blocking`). Surfaces `rizer-node-
  blocking` API extensions for handler registration.
- Wave 6: `rizer-node-tokio` rewrite (not a port -- the
  blocking node is `!Send` by construction; the tokio
  variant uses Arc<Mutex<>> or actor pattern; choice made
  against Wave 5's stabilised API).
- Wave 7: host tier 1 tokio.
- Wave 8 + 9: host tiers 2 and 3.

See `docs/process/concurrency-buildout-plan.md` for the
per-wave detail and `docs/design/02-roadmap.md` for the
new-crate descriptions.

### Other active threads (parked behind the buildout)

- **Periodic cross-cutting audit -- standing follow-up.** The
  deferral-discipline scrub is done (sharpened `scope-and-completeness` /
  `simplicity` / `AGENTS`; axis-1 ready/must-build now CI-enforced by
  `check-roadmap-status`); `docs/process/periodic-audit.md` is the
  maintainer-triggered standing audit. Honest deferrals still parked with
  real blockers: tls-blocking native-certs (CI-matrix), epmd-blocking
  auto-reconnect (creation drift).
  Per-finding detail (erldist FRAGMENTS, encode-oracle coverage, rpc
  alias-ref) lives in the relevant scope-doc Open questions.
- **OTP-`inet_tls` inbound differential test (rizer-node-blocking).** Deferred:
  the TLS-accept path is proven by a real rizer-TLS-client loopback test
  and the TLS/dist protocol is OTP-validated in `rizer-erldist-tls-blocking`,
  but an OTP-peer-dials-in-over-`inet_tls` differential needs TLS-dist
  OTP-node support in `rizer-otp-harness` (its own infra task). Trigger:
  that harness support lands. (In the rizer-node-blocking scope doc's Deferred.)
- **OTP 29 adoption (supported range 26-29).** Policy decision:
  rizer supports OTP 26-29 and fixes whatever surfaces from 29.
  Reactive fixes flow from the BEAM-fidelity audit (which now
  scopes findings to 26-29). The proactive deliberate-bump work
  is outstanding per the no-silent-OTP-drift discipline:
  `mise.toml` still pins 28.3, `rizer-companion-beams` ships only
  26/27/28 (needs an OTP-29 `.beam`), and oracles/fixtures are
  generated against 28. Bump the toolchain, add the OTP-29
  companion beam, and regenerate oracles when starting the
  adoption pass; until then 29 support is declared but not yet
  exercised in CI.
- **Phase 9.5 sequence.** Nine ADR-0017 BIF-query pairs +
  three lifecycle wrappers shipped. Two BIFs deferred with
  documented unblock triggers (`supervisor:which_child/2` --
  OTP-28+ only; `net_kernel:nodes_info/0` -- opaque internal
  record). `rizer-crashdump-trigger` parked on peer-crashdump-
  channel design conversation.
- **Multi-OTP fixture infrastructure + CI matrix.** Shared
  helpers landed; adoption opt-in per crate via `--otp <vsn>`
  pattern in `docs/stewardship/multi-otp-fixtures.md`. Drift
  findings accumulated across edoc, behaviours, supervisor,
  exdoc. The deferred multi-version CI matrix (needs
  `.github/workflows/matrix.yml`, a `just preflight-matrix`
  recipe, a per-version `oracles/fixture-compile/` oracle) is
  likely to be promoted by the buildout itself.
- **Serde adoption (ADR 0014).** Shipped on rizer-symbols,
  rizer-crashdump, rizer-etf, rizer-trace-events, plus
  fprof's siblings. Remaining candidates wait for a non-test
  consumer.
- **`rizer-project-probe/gleam_demo` third-party drift.**
  Committed `build/packages/glisten` uses `list.range/2`
  which no longer exists in `gleam_stdlib`; filtered out by
  `check-fixtures-compile` today. Needs an upstream-version-
  pinned regeneration pass eventually. Not blocking.
- **Analysis substrate.** `rizer-types` + `rizer-spec-lower` +
  `rizer-types-stdlib` are ready. The tier above (`rizer-ir`,
  IR-callgraph, signature inference) is shaped-now / built-at-
  wiring per design doc 04; unscheduled, awaits forcing function.
  `rizer-spec-diff` per-position data: trigger met (PrimedType
  pattern proven in diarizer); hoist vs local-echo decision
  deferred. `rizer-beam-disasm` Type-chunk: lattice exists,
  beam_types decode is its own work-unit.

## Recent discoveries

- **Concurrency direction settled pool-tier audit findings.** The
  connector-blocks-tick, serial-per-peer-poll, and synchronous-
  probe-blocks-tick audit findings are all resolved by ADR 0030's
  thread-per-peer + adapter-waker design. The audit
  `false-positives.md` stanzas get a "resolved" annotation; the
  underlying soft-decline lifts.
- **Per-clause coverage attribution (rizer-cover-report).** Surfaced
  by a cross-cutting adapter data-loss sweep (PM-side, not an audit
  finding). `Bump.clause` (the 1-based clause index within a function)
  is preserved at the `CoverData` boundary but dropped by
  `from_cover_data` because the report model has no per-clause
  granularity slot. Today this is intentional: the report is an
  aggregated line+function+branch view. A future consumer wanting to
  match OTP's `cover:analyse/2` clause-level output would extend the
  model (`FileCoverage` gains a `clauses: Vec<ClauseCount>` field with
  per-clause counts) and update the adapter to propagate. Cheap
  follow-up; deferred until a renderer asks for it.
- **`FunctionAnyArity(range)` lattice variant added.** Resolves the
  audit-round soft decline (`false-positives.md`: "rizer-spec-lower:
  AnyArity fun discards the return type"). Lattice now models
  `fun((...) -> R)` as a distinct atom kind with its own subtype /
  intersection rules in `bdd/apply.rs` and emptiness logic in
  `bdd/leaf.rs::check_function_kind`. Semantics follow Castagna /
  dialyzer (`t_fun(Range) -> ?function(?any, Range)`): the variant
  is contravariant on the implicit `any` domain and covariant on the
  range. `lower_fun` routes `FunctionTypeShape::AnyArity` through
  `ctx.function_any_arity`; range info is preserved through to
  pretty-print and subtype decisions.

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
- **Foundation-buildout open questions.** `rizer-dist-pool-blocking`
  parallel fan-out trigger (which workload makes the benchmark
  fair) remains the only load-bearing one. `rizer-node-blocking` Mode C
  concurrency is resolved per ADR 0023 (consumer-controlled
  deferred replies; rizer-node-blocking owns no executor). `rizer_companion`
  deployment is resolved: bundled `.beam` matrix per peer-OTP
  major via `rizer-companion-beams`, with rebar3 / mix.exs `.erl`
  publication for consumers who want the source path.
- **`LowLevelInstruction` consolidation.** rizer-relup defines
  a strict-subset enum; rizer-appup defines a unified enum.
  Reconciliation earns its place when rizer-hcr-safety confirms
  which representation consumers prefer.
- **Post-handshake `DistBlockingError` variant consolidation.**
  *The `DistEvent::Closed` reason-payload half is done* -- ADR 0026:
  `Closed { reason: NodeDownReason }` carries an OTP-faithful reason
  at event time, and the pool maps it onto `PeerDownReason`. What
  was deliberately *not* done (and remains a deferred candidate):
  collapsing the per-shape `DistBlockingError` post-handshake
  variants (`PeerNotResponding`, `Read`, `Write`,
  `DecodeAfterHandshake`). ADR 0026 declined it because those carry
  typed sources and are returned outside the closure path; revisit
  only if a consumer surfaces real friction from the variant count.
  Likewise, threading the reason through `rizer-rpc` ->
  `DriveError::NodeDown` -> the `-live` wrappers' `NodeDown` was
  scoped out (deep ripple, marginal value); revisit if a consumer
  needs to branch on the reason from inside a `-live` call.
- **rizer-spec-diff per-position consumer-facing data.** Trigger
  met (`rizer-types` shipped + the PrimedType serializable-projection
  pattern is proven in diarizer-types). Open design choice: hoist
  `PrimedType` into a rizer crate or define a spec-diff-local echo.
  Detail in `docs/crates/rizer-spec-diff.md`. Listed under *Up next*.
- **`rizer-logger-events` shape.** Candidate phase-9 crate for
  parsing OTP `logger` event maps + SASL reports + legacy
  `error_logger` formats. Earns its place when the boundary is
  settled; add to roadmap once the scope is named.
- **erldist oracle residual variance in 4 scenarios.** The four
  non-deterministic oracle scenarios are a known deferred item.
  Detail in `docs/crates/rizer-erldist.md` Open Q8 and
  `crates/xtask/src/oracle/erldist_canon.rs`.
Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.
