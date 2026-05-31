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

**Status-accuracy + readiness fleet pass -- wave 3** (top-of-`backlog.md`).
Waves 1 and 2 of the fleet pass are closed:
- Wave 1: `erly-file-host-{core,blocking,tokio}`,
  `erly-pg-host-{core,blocking,tokio}`,
  `erly-supervisor-host-{core,blocking,tokio}`,
  `erly-global-host-{core,blocking,tokio}` flipped together;
  ADR 0036 landed as the host-crate oracle carve-out.
- Wave 2: `erly-code-host-{core,blocking,tokio}` and
  `erly-genserver-{core,tokio}` flipped (blocking was already `ready`).
  Code-host adopted the ADR-0036 deferred posture; genserver picked the
  ADR-0036 N/A posture (callback-dispatch state machine, no remote
  reference impl to differential against).

Wave 3 covers `erly-io-host-{core,blocking,tokio}` (currently `anticipated`
on the roadmap despite shipped `src/`; needs its first ADR-0005 walkthrough,
then flips to `ready (v0.1)` in the same chunk like file-host-core did in
wave 1) and `erly-erpc-host-{blocking,tokio}` (still `anticipated`; the
backlog matrix says they were retrofitted onto `NodeSubstrate`, so the
walkthrough should be similar to wave 2).

## Up next

Items behind *Now*, all in `backlog.md`:

- **Status-accuracy + readiness fleet pass -- wave 3** (next): the
  remaining host-tier `anticipated`-with-shipped-`src/` crates --
  `erly-io-host-{core,blocking,tokio}` and `erly-erpc-host-{blocking,tokio}`
  -- walk ADR-0005's release-readiness checklist and flip to `ready
  (v0.1)`. Wave 2 closed (`code-host` trio + `genserver-core` /
  `genserver-tokio` flipped).
- **Sweep `erly-genserver-blocking`** (deferred from wave 2): the only
  pre-fleet-pass `Status: ready` host-tier scope doc still on the old
  template (no explicit `## Definition of done` / `## Performance budget` /
  `## Runtime stance` headings). Brought into template conformance in a
  polish commit; no Status change.

The Rust-OTP-service host fleet (`genserver` / `supervisor-host` /
`erly-app-control`, on `NodeSubstrate`) remains the post-v0.5 Rust-path work,
sequenced later in the wave plan.

## Last completed

**Status-accuracy + readiness fleet pass -- wave 2: code-host trio +
genserver core/tokio flip to `ready (v0.1)`.** Built on wave 1's template
(ADR-0005 header block, Out-of-scope classified into Out-of-domain /
Deferred subsections, explicit `## Definition of done`, `## Performance
budget`, `## Runtime stance`, `## Open questions` sections), wave 2 added:
- `erly-code-host-{core,blocking,tokio}` flipped; `-core` adopted the
  ADR-0036 deferred-with-trigger posture (real-OTP-as-client harness
  shape, host harness deferral); interim pinning is `StubSubstrate`
  cross-substrate tests + bridge integration tests against the blocking
  and tokio nodes.
- `erly-genserver-core` and `erly-genserver-tokio` flipped; `-core`
  adopted the ADR-0036 N/A posture (callback-dispatch state machine has
  no remote OTP `gen_server` to differential against at this tier; the
  matching `erly-global-host-core` framing). The tokio sibling gained the
  `Free-function driver helper` subsection for `handle_node_event` to
  match the blocking sibling's coverage and the supervisor-host-tokio
  wave-1 review-fix.

The roadmap at-a-glance table consolidated the `genserver` rows
(previously split blocking/tokio, both `anticipated`) and `code-host`
rows into single `erly-<family>-{core,blocking,tokio}` entries at
`ready (v0.1)`, mirroring the wave-1 sweep.

`erly-genserver-blocking` shipped `Status: ready` pre-fleet-pass; its
scope doc was left on the older template (no explicit DoD / Perf-budget /
Runtime-stance headings) for a follow-up polish commit -- queued in
*Up next*.

Tests: `cargo test -p` across the five flipped crates green
(13/11/11 code-host {core,blocking,tokio}; 13/17 genserver {core,tokio};
0 failed). `just preflight` green.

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
