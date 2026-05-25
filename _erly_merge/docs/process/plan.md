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

**Now: Concurrency buildout Wave 1 -- the `-live` -> `-blocking`
rename sweep.** Wave 0 (docs PR) is landed:
`docs/design/06-concurrency-direction.md`, ADRs 0028 -- 0032,
`docs/design/07-concurrency-patterns.md`,
`docs/design/08-cluster-member-walkthrough.md`,
`docs/design/glossary.md`,
`docs/stewardship/capability-family-shape.md`, the buildout
plan at `docs/process/concurrency-buildout-plan.md`, and the
stewardship / CLAUDE / by-design / roadmap edits.

Wave 1 sequence (per `docs/process/concurrency-buildout-plan.md`,
Phase 1):

1. **Pilot: rename `rizer-cluster-live` -> `rizer-cluster-blocking`.**
   Selected because it rolls its own `ClusterLive` client struct
   instead of wrapping the shared `LiveClient<A, E>`, exercises the
   most varied transitions, and has downstream consumers
   (`rizer-cover-blocking`, `rizer-cluster-fanout`). Document
   the pilot commit's edits in the message; subsequent renames
   reference it as the template.
2. **Fan out the remaining 20 `-live` renames + the two unsuffixed
   crates** (`rizer-dist-pool` -> `rizer-dist-pool-blocking`,
   `rizer-node` -> `rizer-node-blocking`). One commit per
   crate. Parallelisable across worktree-isolated subagents.
3. **Special-case `rizer-rpc-live` as an absorption** into the
   existing `rizer-rpc-blocking` (the synchronous RPC driver):
   move `LiveClient<A, E>` / `LiveError` into rpc-blocking, rename
   the symbol to `BlockingClient<A, E>`, update every workspace
   import, delete `rizer-rpc-live`. One commit. See ADR 0032
   caveat and buildout-plan Phase 1's "Specific sequencing
   details".

Done criteria: `ls crates/ | grep -- '-live$'` empty;
`rg 'rizer_.*_live::' crates/` empty;
`rg 'rizer-.*-live' --type toml` empty;
`just preflight` green.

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
  `rizer-node`). Parallelisable across agents per the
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
- **OTP-`inet_tls` inbound differential test (rizer-node).** Deferred:
  the TLS-accept path is proven by a real rizer-TLS-client loopback test
  and the TLS/dist protocol is OTP-validated in `rizer-erldist-tls-blocking`,
  but an OTP-peer-dials-in-over-`inet_tls` differential needs TLS-dist
  OTP-node support in `rizer-otp-harness` (its own infra task). Trigger:
  that harness support lands. (In the rizer-node scope doc's Deferred.)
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
- **Foundation-buildout open questions.** `rizer-dist-pool`
  parallel fan-out trigger (which workload makes the benchmark
  fair) remains the only load-bearing one. `rizer-node` Mode C
  concurrency is resolved per ADR 0023 (consumer-controlled
  deferred replies; rizer-node owns no executor). `rizer_companion`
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
