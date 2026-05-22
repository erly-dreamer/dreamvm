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

**Analysis-substrate campaign: building `rizer-types`, the set-theoretic
type lattice (ADR 0027).** This is the keystone of the reusable analysis
substrate (`docs/design/04-analysis-substrate.md`) -- the generic BEAM
type-analysis machinery rizer hosts so any tool (a future analyzer, an
LSP, a doc generator) composes it. The lattice algorithm is borrowed from
the sister analyzer project but re-architected: a self-contained arena
BDD-manager (`Type` = `Copy` index into an explicit `TypeCtx`, unique-table
+ computed-table, interior mutability), **salsa-free** (ADR 0003 + hot-path
performance). Identity from `rizer-symbols` (tier 2). Stdlib signatures
split into `rizer-types-stdlib` (tier 3, built after the lattice is
stable). Scope: `docs/crates/rizer-types.md` / `rizer-types-stdlib.md`.

Build order (chunked for subagent dispatch, fresh-eyes review at chunk
boundaries):
1. Skeleton + `TypeCtx` arena + `BddNode` + `Type` index + unique-table +
   constructors (atoms, ints, tuples, lists, ...).
2. BDD apply algebra (`sup`/`inf`/`negate`) + computed-table.
3. Per-kind emptiness + `is_subtype` (gcd integer/bitstring, Frisch arrow
   tally, tuple/cons/map).
4. User-types / opaque resolution (D-OPAQUE-VIEW), remaining kinds,
   substitution.
5. View / pretty surface; port the lattice-law proptests + diarizer test
   corpus + `benches/bdd.rs`.

Then `rizer-types-stdlib` (xtask `gen-types-stdlib` generator + corpus).
Then the substrate tier above is shaped-now, built-at-wiring (see roadmap
+ design doc 04). Stop and fix any bug / design issue surfaced along the
way.

The parked wishlist (OTP-29 adoption excluded) is deferred behind this
campaign; threads retained below.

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

**rizer-cluster-live -- connection-owning live client over cluster::Session
(ready v0.1).** The ADR-0017 `-live` half for the read-only cluster
introspection toolkit: `ClusterLive<A = DistConnection>` owns `adapter + rpc +
peer_info + timeout` and exposes one method per `Session` verb (25: the scope
doc's 23 plus `ets_fixed`/`ets_fixation`) by constructing a local `Session`
over its `&mut` borrows and delegating. Deliberately does NOT use the
`rizer-rpc-live::LiveClient` base (its verbs delegate to the borrow-based
`Session` aggregator, which needs raw `&mut adapter`/`&mut rpc` that
`LiveClient` encapsulates -- same category as `rizer-cover-live`).
`ClusterLiveError` promotes `SessionError::Adapter` to a type-erased
`Adapter(Box<dyn Error>)` so the generic `ClusterLive<A>` works with any
adapter (incl. `MockAdapter`). realotp exercises all 25 verbs live; reviewed
(correct Send+Sync assertion, trimmed public surface, BadRpc mapping test).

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
