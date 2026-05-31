# erly plan

The rolling plan: *Now* plus the immediately-next item, and the
forward-looking framing around them. Past items are pruned; the doc is
forward-looking and stays small because the loop reads it every session.

The **durable queue** -- decided-but-not-yet-done work behind *Now* --
lives in `backlog.md`, not here. **Per-crate engineering detail** lives in
each crate's `docs/crates/<name>.md` *Deferred* / *Out of scope* section.
This doc carries neither; it names the current work-unit and points at the
others.

Target: <=250 lines. A growing backlog is `backlog.md`'s problem (groomed
by the periodic audit), not a reason to bloat this doc.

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
- Queued work behind *Now* goes to `backlog.md` (cross-cutting in
  full; per-crate as a one-line survey pointer whose detail lives in
  the crate's scope doc). It does NOT accumulate here. *Open
  questions* below is for genuinely-undecided items only -- decided
  -not-done is backlog.

## Now

**`supervisor-host` tokio `-core` retrofit.** The genserver half of the
gen_call-host retrofit is done (see *Last completed*); `supervisor-host`
remains. Extract `erly-supervisor-host-core` (sans-io, generic over
`NodeSubstrate`), reduce `erly-supervisor-host-blocking` to a thin bridge, and
reconcile `erly-supervisor-host-tokio` (still `with_node`-bound) up to parity --
the same `-core` + classify/reconcile shape the genserver chunk and `pg-host`
proved. Note: `erly-supervisor-host-blocking` already consumes
`erly-genserver-blocking` (verified -- check how it composes the gen_server
model before extracting, so the supervisor `-core` reuses `erly-genserver-core`
rather than forking dispatch). `supervisor-host` is bigger than genserver
(`host.rs` ~1437 lines blocking, ~516 tokio); budget the dispatch accordingly.
Detail in `backlog.md` (the host-fleet item, step 2).

## Up next

Items behind *Now*, all in `backlog.md`:

- **Status-accuracy + readiness fleet pass** (existing top-of-backlog item),
  including the three `erly-file-host-{core,blocking,tokio}` crates (`Status:
  anticipated`, awaiting the ADR-0005 readiness walk + deferred-oracle sign-off)
  and now the three `erly-pg-host-{core,blocking,tokio}` crates (shipped as
  `Status: ready candidate`, like the code-host / file-host `-core` family --
  the deliberate `ready` flip happens here, coherently across the host fleet, not
  piecemeal). The newly-graduated `erly-node-substrate-conformance` shipped its
  scope doc `ready` (test-only infra, like `erly-otp-harness`), so it is NOT
  part of this pass.

The Rust-OTP-service host fleet (`genserver` / `supervisor-host` /
`erly-app-control`, on `NodeSubstrate`) remains the post-v0.5 Rust-path work,
sequenced later in the wave plan.

## Last completed

**`genserver` tokio `-core` retrofit -- `erly-genserver-core` extracted; both
runtime crates are thin bridges; tokio reaches blocking parity.** New crate
`erly-genserver-core` (layer 8, sans-io, generic over `NodeSubstrate`) holds the
substrate-generic gen_server model: the sync `GenServer` trait, the reply enums,
`Outcome`/`ApplyResult`, `GenServerError<E>`, sync `spawn_genserver` /
`dispatch_event`, and `apply_outcome` made GENERIC OVER STATE (`<St, S>`) so the
tokio sibling shares it. The dispatch is decomposed into `classify(SubstrateEvent)
-> Dispatch` (routing + cast-decode + EXIT/DOWN/nodeup/nodedown info-message
synthesis) and `outcome_from_{call,cast,info,sys}_reply` mappers -- both runtimes
build their dispatch over these, so the reply-mapping cannot drift between sync
and async. `erly-genserver-blocking` reduced to `run_drive_loop` + re-exports.
`erly-genserver-tokio` rewired off the core seam (async dispatch over `classify`
+ mappers, `apply_outcome` via a transient `node.substrate().await` guard) and
brought to parity: added `handle_sys`, switched to `SubstrateEvent` routing,
fixed the init-failure teardown to `terminate_local` (was a slot-leaking
`unregister_name`), dropped the now-redundant `decode_gen_call` fallback, and
intercepts `MailboxEvent::Killed` before the `SubstrateEvent::from` conversion
(which maps `Killed -> Exit`). Fresh-eyes review clean (behaviour-identity of the
refactor verified arm-by-arm). Tests: core holds the cross-substrate +
callback-dispatch suites; tokio gained async parity tests (handle_sys,
MonitorDown/Exit info-synthesis routing). `erly-genserver-tokio` flipped to
`ready candidate` (the `ready` flip rides the host-fleet readiness pass).
Preflight green.

## Recent discoveries

(empty -- prior discoveries routed to scope docs / by-design / git
log; see the *Update protocol* note above on the loop's expected
state for this section.)

## Eventually

Phases 7-11 of `docs/design/02-roadmap.md`. Detail there, not
here. Pull items into *Now* as they come into view.

## End state

`erly` is "as far as we want to take it" when the foundations
have proved solid through real use, the applications worth
building exist (cluster explorer, HCR safety, possibly more),
and the maintenance burden is sustainable. There is no formal
finish line; the maintainer declares done. Until then, the loop
runs.

## Open questions

Genuinely-undecided items only. Decided-but-not-done work is in
`backlog.md`; per-crate questions live in each crate's scope-doc *Open
questions* section.

- **Sibling-repo references in committed docs/rustdoc (POLICY CALL).** ~10
  `crates/*/src` rustdoc comments and ~11 `docs/` files (ADRs 0010/0011,
  design 01/02, several scope docs, by-design, companion) name sibling-repo
  crates as "(in rizer-tools)" -- `rizer-spec-diff`, `rizer-cover-report`,
  `rizer-hcr-safety` -- against `feedback_no_outside_repo_paths`, in public
  rustdoc that ships. The clearest instance
  (`erly-code-server-model::ModuleVersion`) is already reworded as the
  template. The rest needs a maintainer policy decision on SCOPE before a
  sweep: src rustdoc + scope docs are clear candidates to scrub; ADRs are
  arguably historical record and the design/architecture docs may
  intentionally describe the erly<->rizer ecosystem split. Do not blind-sweep
  -- it would erase deliberate ecosystem context.
- **First foundation crate to hit 1.0.** `erly-etf` is the confirmed leading
  candidate (exercised without surface gaps across phases 3, 6, and 7).
  Trigger: a consumer that wants the SemVer / Hyrum's Law contract ADR 0007
  names. Revisit when one appears.
- **Foundation-buildout open question.** `erly-dist-pool-blocking` parallel
  fan-out trigger (which workload makes the benchmark fair) is the only
  load-bearing one remaining. (`erly-node-blocking` Mode C concurrency is
  resolved per ADR 0023; `erly_companion` deployment is resolved via the
  bundled `.beam` matrix.)
- **`LowLevelInstruction` consolidation.** `erly-relup` defines a
  strict-subset enum; `erly-appup` defines a unified enum. Reconciliation
  earns its place when a downstream consumer confirms which representation
  consumers prefer.
- **Post-handshake `DistBlockingError` variant consolidation.** The
  `DistEvent::Closed` reason-payload half is done (ADR 0026). Collapsing the
  per-shape post-handshake variants (`PeerNotResponding`, `Read`, `Write`,
  `DecodeAfterHandshake`) was deliberately not done -- they carry typed
  sources and return outside the closure path. Revisit only if a consumer
  surfaces real friction from the variant count. (The blocking `-live` path
  still folds to a bare `NodeDown`; the async path threads the real
  `ClosedReason` -- revisit the blocking side if a consumer needs to branch on
  the reason inside a blocking `-live` call.)
- **`erly-logger-events` shape.** Candidate phase-9 crate for parsing OTP
  `logger` event maps + SASL reports + legacy `error_logger` formats. Earns
  its place when the boundary is settled; add to the roadmap once the scope is
  named.
- **erldist oracle residual variance in 4 scenarios.** A known deferred item;
  detail in `docs/crates/erly-erldist.md` Open Q8 and
  `crates/xtask/src/oracle/erldist_canon.rs`.
