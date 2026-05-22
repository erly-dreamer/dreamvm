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

**Shipped this session:** `rizer-types` (ready), `rizer-spec-lower`
(ready), and the `rizer-types-stdlib` generator + a **`lists`-only
vertical pilot** (status `building`) that proves the full pipeline
(`.beam` -> Dbgi -> forms -> `SpecDb` -> `rizer-spec-lower` -> emitted
builder source). See Last completed.

**Now: `rizer-types-stdlib` fan-out.** A candidate-surface sweep (~22
modules, ~800 clauses) resolved the design and surfaced two foundation
bugs. Sequenced work (single stream; design detail in the scope doc's
"Type-reference emission (resolved)" section):

1. **Bug A -- `rizer-spec` `_` wildcard. DONE.** `first_unbound_var` now
   accepts `_` (Erlang's anonymous wildcard); unblocks ~10 stdlib modules.
2. **`rizer-spec-lower` body exposure. DONE.** `LoweredSpecs.type_bodies:
   Vec<LoweredTypeBody>` surfaces lowered local `-type` bodies for the
   re-emitting generator.
3. **Emitter type-reference support. DONE (reviewed).** Opaque refs emit
   nominal (`ctx.opaque`, no body); transparent refs emit `ctx.user_type`
   plus a generated whole-corpus `register_stdlib_types(ctx)` body
   registry (single shared `TypeCtx` pass). Generator now owns the whole
   `src/generated/` tree (per-module + `types.rs` + `mod.rs`). Validated
   on `maps` (`iterator/2` local opaque -> nominal; transparent
   `iterator_order` resolves through `register_stdlib_types`).
4. **Bug B -- `rizer-erl-ast` binary integer ops in type positions.**
   `rand` hits `UnknownTypeTag { tag: "-" }` from `1 bsl N`-style range
   bounds (the *documented* out-of-scope case; only unary-minus folds).
   Disposition decided during fan-out: const-folder vs defer `rand`.
5. **Module-set fan-out + overrides + ready flip (Now).** Extend `MODULES`
   to the full in-scope stdlib/kernel surface; resolve the overrides-scope
   question (argument-dependent *refinement* is the inference layer's job
   = out of corpus domain; `erl_bif_types.erl`-sourced overrides apply
   only where a `.beam` `-spec` is absent/weaker than what OTP's own type
   table declares). Then flip to `ready` against the release-readiness
   checklist.

After stdlib, the tier above is **shaped-now, built-at-wiring** (roadmap +
design doc 04): a faithful unified IR (`rizer-ir`), an IR-callgraph
generalizing the Core-Erlang `rizer-callgraph`, and signature inference.
Built when a concrete consumer (an analyzer) is wired onto the substrate,
so the IR/inference design is validated against real use, not guessed.

Stop and fix any bug / design issue surfaced along the way. The parked
wishlist (OTP-29 adoption excluded) is deferred behind this campaign;
threads retained below.

---

**The prior campaign is complete.** It shipped, in
order: the rizer-erldist honesty chunk, rizer-rpc-live (base + 17-crate
migration), rizer-childspec, `supervisor:start_child/2`, the encode-direction
differential oracle (#18), the anchor-backed safe-destructive-verb primitive
(#19 -- `Anchor::dismiss`), and the hcr-safety supervisor-child-spec-module
finding (#21). Plus two cleanups: the handshake `fail_closed` dedup and the
removal of the unverifiable `api_funs`/`ApiSurface` from rizer-app-resource (no
provenance in OTP-29 / rebar3 / relx / ecosystem; the cited `xref_parser.erl`
does not exist -- dropped per no-fabrication, routes via `other` if it ever
appears).

**Next:** pull from the roadmap or the re-verified parked threads below. The
parked items are all deferred-with-trigger (none triggered this session) -- see
their entries for the unblock condition.

Excluded by the maintainer: the OTP-29 adoption pass.

## Last completed

**stdlib emitter type-reference support + shared-ctx generation
(reviewed).** The `Type -> Rust` emitter now handles `Opaque` / `UserType`
references, and the generator lowers the whole corpus into one shared
`TypeCtx` and owns the entire `src/generated/` tree. Opaque refs emit
`ctx.opaque(tr, args)` nominally (no body); transparent refs emit
`ctx.user_type(tr, args)` plus a generated public `register_stdlib_types(
ctx)` that `define_body`-registers every transparent local `-type` body
across the corpus (TypeRef-keyed, sorted, deterministic). Consumer calls
it once per ctx; not auto-called per lookup. Prerequisites landed first:
**Bug A** (`rizer-spec` now accepts the `_` anonymous wildcard type var,
unblocking ~10 modules) and **`rizer-spec-lower` body exposure**
(`LoweredSpecs.type_bodies`). Validated by adding `maps`: `iterator/2`
(local opaque) -> nominal and excluded from the registry; transparent
`iterator_order` resolves through `register_stdlib_types`. Fresh-eyes
review fixed two tautological "not bottom" assertions (`any` is top, so
they could not fail) and doc drift. 11 corpus tests; `check-types-stdlib`
covers all four generated files; gates green. The handle-based API that
would make the once-call precondition unforgeable is noted as future
ergonomics (no consumer yet to anchor it).

<details><summary>rizer-types keystone (shipped ready earlier)</summary>

**rizer-types -- the set-theoretic type lattice (ready v0.1).** The
keystone of the analysis substrate (ADR 0027). A self-contained arena
BDD-manager: `Type` is a `Copy` u32 index into a `TypeCtx` owning the
unique-table + computed-table + opaque-body table + expand-limit state
behind interior mutability; `&TypeCtx` threads the recursive algebra,
never `&mut`. Salsa-free (the algorithm borrowed from the sister analyzer
but the salsa interner replaced by the arena, for ADR 0003 + hot-path
performance). All kinds (atoms, gcd integer ranges, floats, bitstrings,
tuples, lists/cons/proper, maps required/optional/rest, functions via
Frisch arrow tally, pid/port/ref, params, user-types/opaques with
D-OPAQUE-VIEW); `sup`/`inf`/`negate`/`is_empty`/`is_subtype`(`_in`) +
the `union`/`intersection` convenience collapse + arithmetic promotion +
`pretty::render`. Identity from `rizer-symbols`. 94 tests (lattice-law
proptests incl. associativity/idempotence, widening, opaque-view) +
`benches/bdd.rs`. Fresh-eyes reviewed: borrow discipline clean (the
`ctx.node()`-clones-out pattern defuses RefCell re-entrancy); one BLOCKER
fixed (BDD node rank folded tuple arity -> a 256-elem tuple collided with
`TupleAny`'s rank and hit `unreachable!` on legal input; ranks are now
fixed kind ordinals); two coverage gaps closed (widening, associativity/
idempotence laws); the expand-limit guard now bounds the subtype/emptiness
paths too. Stdlib signatures deliberately split into `rizer-types-stdlib`
(next). No ADR-0008 oracle (a lattice is not an OTP format; correctness
via lattice-law proptests).

</details>

## Up next

The parked wishlist threads below are now the active work (in *Now*).
OTP-29 adoption excluded by the maintainer.

### Other active threads (parked behind the buildout)

- **Deferral-discipline scrub -- DONE; periodic cross-cutting audit --
  ESTABLISHED.** The scrub sharpened `scope-and-completeness.md` /
  `simplicity.md` / `AGENTS.md` (shape-uncertainty is an explicit
  non-blocker) and reclassified every in-domain costume; the standing
  follow-up is `docs/process/periodic-audit.md` (maintainer-triggered,
  not wired into the loop; axis 1's ready/must-build half is now
  CI-enforced by `check-roadmap-status`). Honest deferrals kept with
  real blockers: `-live` async loop (`rizer-erldist-tokio`), tls-blocking
  native-certs (CI-matrix), epmd-blocking auto-reconnect (creation drift).
  (Encode-direction oracle #18, the rizer-erldist honesty chunk, and the
  rizer-rpc-live base are all resolved/done. The erldist FRAGMENTS deferral +
  the typed-TraceToken out-of-domain note live in the erldist scope-doc Open
  questions; the encode oracle's `'p'`-byte-exact + `'D'`-functional
  coverage in erldist Open Q10 (byte-exact `'D'` is the wrong tool --
  encoder-private slots -- so a live-OTP-decodes-our-`'D'` realotp assertion
  covers it), the op-37 fixture deferral in Q11, and the rpc alias-ref
  fidelity gap in rpc Open Q6 (researched: byte-faithful pid-ref alias is
  unachievable for a non-VM peer; the 3-word ref is the terminal answer).)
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
