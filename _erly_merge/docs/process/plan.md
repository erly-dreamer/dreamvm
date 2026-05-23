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

**Analysis-substrate campaign (`docs/design/04-analysis-substrate.md`):
the reusable, generic BEAM type-analysis machinery rizer hosts so any tool
(a future analyzer, an LSP, a doc generator) composes it.** Substrate vs
policy: rizer hosts fact-computing (lattice, IR, callgraph, inference);
analysis policy (rules, severities, presentation) stays in an analyzer.
Salsa-free by design (ADR 0003 + hot-path performance).

**Substrate state: complete.** `rizer-types` (ready), `rizer-spec-lower`
(ready), `rizer-types-stdlib` (**ready** -- 38-module stdlib + kernel +
`erlang` corpus, ~1.5k builders; completeness gate-enforced). The whole
substrate tier is now ready for a consumer.

After stdlib, the tier above is **shaped-now, built-at-wiring** (roadmap +
design doc 04): a faithful unified IR (`rizer-ir`), an IR-callgraph
generalizing the Core-Erlang `rizer-callgraph`, and signature inference.
Built when a concrete consumer (an analyzer) is wired onto the substrate,
so the IR/inference design is validated against real use, not guessed.

**Now: begin the diarizer adoption (Track B).** The "built-at-wiring"
consumer is the diarizer port itself -- nothing anchors the IR/inference
tier until we make it. A thin first slice refactors diarizer's type module
onto `rizer-types` (dropping its salsa lattice -- the performance goal) +
`rizer-types-stdlib` (replacing its `builtins`), keeping diarizer's own
IR/inference/rules initially. That validates the substrate against real
analysis needs, surfaces API gaps, and ships value without speculatively
building `rizer-ir`. The second slice (migrate IR/callgraph/inference into
rizer / `erly-*`) follows, anchored by the now-real consumer. Detail + the
deferred `register_stdlib_types` handle-API footgun in
`~/diarizer-core-refactor.md`.

Stop and fix any bug / design issue surfaced along the way. The parked
wishlist (OTP-29 adoption excluded) is deferred behind this campaign;
threads retained below.

## Last completed

**Track B (diarizer adoption) -- COMPLETE.** On diarizer branch
`track-b-rizer-types-adoption`, 37 commits landed across the §12 ckpt
sequence + polish + final test sweep. **Workspace fully green:
1175 tests passing**, clippy clean, fmt clean.
- Boundary projection: unified `PrimedType` (26 variants) + bridge fns
  (`lower_primed`/`project_to_primed`) in `diarizer-types`. Display +
  normalize() + OtherReason tag on the lossy fallback. Bridge recovers
  canonical operand from BDD-uncanonicalised intersections via
  mutual-subtype check (precision win: `number() & 1..10` projects to
  `IntRange{1,10}` precisely).
- IR machinery: `TypeInternedKey` retargeted to carry `PrimedType` with
  on-demand `lower_into(&TypeCtx)`.
- Lifters: lift-erlang/-elixir/-gleam all emit `PrimedType` structurally
  (no ctx-coupling). 172 lifter tests passing.
- Callgraph: `ProgramTypeTable::register_into(&ctx)` replaces
  `into_body_table(db)`.
- Typesig: `Signature`/`SignatureMap` drop `'db`, carry `PrimedType`;
  per-SCC `TypeCtx` in solver; `bif::lookup_declared`/`lookup_arg_aware`
  adapter over `rizer-types-stdlib`. Stdlib types registered into
  consumer ctxs (filled a wiring gap that surfaced during ckpt 9 --
  OTP transparent aliases like `erlang:term`/`erlang:no_return` now
  resolve correctly).
- BIF arg-aware refinements restored: 34/34 ported losslessly with
  57 paired unit tests. Real datapoint that the substrate
  (`rizer-types` + `rizer-types-stdlib`) is API-complete for a
  precision-preserving downstream port; the substrate budget held.
  Fixed an inherited dialyzer bug in passing (rem/2 returns
  integer() not non_neg_integer(); upstream-issues entry filed).
- Dataflow walker: per-module `TypeCtx` (M19-amortized grain).
  `return.no_return` check switched to semantic `is_empty(tc, body_type)`
  (was structural `TypeKind::None` match -- missed `UserType(no_return)`).
- Rules: ctx-threaded per §12.4.6 Group A/B/C audit; post-review
  fixes added register_into on contract.{super,sub}type rules.
- Top-level binary: pipeline glue rewired (no body_table threading).
- Cache layer: `CachedType` extended to 29 lossless variants (was 13
  with `Other` catastrophic fallback for missing shapes). Cache layer
  no longer claims "intentionally lossy"; warm-cache runs preserve
  precision on every PrimedType shape except `Other(reason)`. rkyv
  compat via small String-mirror structs for `Atom`/`TypeRef`/`IntBound`
  payloads -- no rkyv added to rizer-symbols.
- Two rizer-side API gaps surfaced and exposed
  (`substitute_params_at_indices`, `resolve_user_type_body`).
- Pre-1.0 cleanup: `ModuleRef::to_rizer_module_ref` returns Option
  (degenerate-input safety); spurious `#[allow(dead_code)]` removed;
  InferenceConfig.infer_anonymous wired through dead-toggle seam.

Real bugs / design improvements caught and fixed during the port:
- Lattice's BDD intersection didn't canonicalise `Union & Atom` cases
  (handles weren't deduped despite mutual-subtype). Recovered at the
  bridge layer via mutual-subtype check (commit ea733cc).
- Stdlib type bodies weren't seeded into consumer ctxs (8+ sites).
  Calling `register_stdlib_types(&ctx)` alongside `register_into`
  resolves OTP transparent aliases like `erlang:term` at lookup time.
- Walker's structural `TypeKind::None` check missed `UserType` whose
  body is `none()` (e.g. `erlang:no_return`). Switched to `is_empty`.
- Dialyzer's `erl_bif_types::rem/2` misclassifies as `non_neg_integer()`;
  diarizer's port returns `integer()` correctly (upstream-issues filed).

Prior chunk (detail in git): **`rizer-spec` ill-founded-type detection
(`ill_founded_types`, reviewed).**
A least-fixpoint inhabitation analysis over the `SpecDb` type-decl graph that
flags uninhabited (ill-founded) local `-type`/`-opaque` declarations
(`t()::t().`, mutual cycles, `{integer(), stream()}` with no base). The
documented "would use rizer-types" premise was **wrong** and corrected:
rizer-types resolves recursion with a *greatest*-fixpoint (self-ref ->
conservative non-empty), so `is_empty` cannot detect ill-foundedness; this is
its own least-fixpoint pass (start uninhabited, mark inhabited to a fixpoint).
Precision boundary handled: `[]` inhabits a proper `[T]` even when `T` is
empty; a nonempty `[T,...]` or a required map key (`:=`) with empty value is
uninhabited; remote/unknown refs assumed inhabited (no false positives --
the safe direction for a warning). Fresh-eyes reviewed (sound, no
false-positive path; two doc-comment nits fixed). The deferral reason was a
weak near-costume ("pending prioritization"); doing it honored the
completeness discipline (in-domain, trigger met, engineering-bounded).

Prior chunk (detail in git): **`rizer-spec-diff` subtyping wired onto the
`rizer-types` lattice** -- the first real in-rizer substrate consumer. Lattice
`is_subtype` replaced the hand-rolled predicate (shrinks `Ambiguous`); PM
review caught a soundness regression (unresolved user-types collapsing to
`any()`), fixed via `lower_type_expr_in_module`; the dead predicate + two
deferral costumes were cleaned up. Both crates stay `ready`. (Substrate tier
closed just before: `rizer-types-stdlib` flipped to `ready` via the
`check-types-stdlib-coverage` completeness gate + the false-premise finding.)

## Up next

The parked wishlist threads below are now the active work (in *Now*).
OTP-29 adoption excluded by the maintainer.

### Unblocked by `rizer-types` landing (trigger met, pending prioritization)

`rizer-types` shipping `ready` this campaign was a keystone: it flipped
several "lands when rizer-types does" deferrals across the workspace from
*blocked* to *engineering-bounded-but-unprioritized*. Collected here so the
wave is visible rather than scattered one-per-scope-doc:

- **`rizer-spec-diff` per-position data** -- the Dialyzer-class subtyping
  predicate is **done** (lattice wired, `Ambiguous` rate shrunk;
  `rizer-hcr-safety` inherits the tighter findings). What remains deferred is
  exposing *which* position narrowed and *to what type* in
  `ParameterNarrowed`, blocked on a real concern: a lattice `Type` is a
  ctx-bound arena index that cannot escape `diff_specs`'s internal ctx, so it
  needs an escaped representation (owned `TypeExpr` echo or the `rizer-types`
  `PrimedType`-style serializable projection that rizer-types itself defers).
  (`rizer-spec-diff.md` Deferred.)
- **`rizer-beam-disasm` `Type`-chunk decode** -- only *partially*
  unblocked: the lattice to decode into now exists, but decoding OTP's
  internal `beam_types` chunk remains its own crate's-worth-of-work
  blocker. (`rizer-beam-disasm.md`.)

None is on the critical path (the diarizer adoption is) -- they are real,
scoped, and ready to pull when prioritized.

### Other active threads (parked behind the buildout)

- **Periodic cross-cutting audit -- standing follow-up.** The
  deferral-discipline scrub is done (sharpened `scope-and-completeness` /
  `simplicity` / `AGENTS`; axis-1 ready/must-build now CI-enforced by
  `check-roadmap-status`); `docs/process/periodic-audit.md` is the
  maintainer-triggered standing audit. Honest deferrals still parked with
  real blockers: `-live` async loop (`rizer-erldist-tokio`), tls-blocking
  native-certs (CI-matrix), epmd-blocking auto-reconnect (creation drift).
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
  likely to be promoted by the foundation buildout itself.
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

(empty)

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
- **rizer-spec-diff per-position consumer-facing data.** Lands
  when `rizer-types` provides typed-lattice support. Detail in
  `docs/crates/rizer-spec-diff.md`.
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
