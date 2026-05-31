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

**Bridge-tier realotp coverage audit.** Wave 3 of the just-closed
readiness fleet pass surfaced an `erly-io-host-tokio` realotp gap that
hid a silent `DistMessage::SendSender` drop in `erly-node-tokio`
(silently dropping every inbound `!` from an OTP-25+ peer). The bug
sat undetected because the tokio bridge lacked the realotp test its
blocking sibling carried. The pattern "blocking sibling has realotp,
tokio sibling doesn't" might recur across the host fleet; the audit
walks every `erly-*-host-tokio` against its blocking sibling, adds a
parallel realotp test where missing, and surfaces any further bugs
the new coverage exposes. See backlog for the per-bridge candidate list.

## Up next

Items behind *Now*, all in `backlog.md`:

- **Bridge-tier realotp coverage audit** (the current *Now*; promoted
  from "Cross-cutting follow-up" in `backlog.md`).
- **`erly-io-lib` consolidation sweep** (cross-cutting; pursue where it
  improves clarity per the 3rd-use rule).
- **`erly-dist-pool-blocking` thread-per-peer re-architecture**
  (ADR 0030; trigger: before promoting the blocking pool to `Status:
  ready`).
- **MSRV CI gate** (cargo +1.88 check / cargo-msrv).
- **Scheduled deep lattice proptest run** for `erly-types`.

The Rust-OTP-service host fleet (`genserver` / `supervisor-host` /
`erly-app-control`, on `NodeSubstrate`) remains the post-v0.5 Rust-path work,
sequenced later in the wave plan.

## Last completed

**Status-accuracy + readiness fleet pass closes (wave 4 polish + the
wave-3 review-fixes).** `erly-genserver-blocking` -- the only
pre-fleet-pass host-tier `ready` scope doc still on the older template --
brought into ADR-0005 template conformance (Status header in canonical
form; `## What this crate is`, `## Runtime stance`, `## Definition of
done`, `## Open questions`, `## Test strategy` sections added; the
existing `handle_node_event` free function gained a `### Free-function
driver helper` subsection mirroring the supervisor-host pattern; a
garbled mid-sentence duplicate paragraph in the prior test listing
repaired). No Status change -- the doc already ships `ready (v0.1)`;
this is template polish, not a readiness change.

Wave-3 fresh-eyes review surfaced two NITs that landed alongside the
polish: `erly-erpc-host-{blocking,tokio}` both carried a contradictory
"ADR-0036 differential oracle (deferred-with-trigger)" Out-of-scope
entry while the Test-strategy section declared "Owns"; the
deferred-with-trigger entries were leftover draft framing and got
deleted (Owns is correct: the `tests/realotp.rs` IS the oracle, the
exit-reason envelope is not codec-owned). The ADR-0036 exemplar table
gained four new rows -- `erly-genserver-core` (N/A),
`erly-io-host-core` (Owns), `erly-erpc-host-{blocking,tokio}` (Owns) --
so the audit-trail table now covers every shipped host crate without
forcing a future agent to reconstruct postures from scope-doc prose.

With this chunk the host-tier readiness sweep is complete: every
`ready candidate` and `anticipated`-with-shipped-`src/` host crate
ships at `Status: ready (v0.1)` with ADR-0005-template-conformant
scope docs; the ADR-0036 exemplar table reflects every host crate's
posture; the previously-undetected `DistMessage::SendSender` drop in
`erly-node-tokio` that wave 3 surfaced is fixed. `just preflight`
green; no Status flips queued.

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
