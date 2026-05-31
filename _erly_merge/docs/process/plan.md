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

**Status-accuracy + readiness fleet pass -- wave 4 (polish)**
(top-of-`backlog.md`). The host-tier `ready` sweep is now coherent across
the workspace: waves 1-3 flipped every `ready candidate` /
`anticipated`-with-shipped-`src/` host crate to `ready (v0.1)`. Wave 4 is
the polish sweep -- bringing `erly-genserver-blocking` (the only
pre-fleet-pass host-tier `ready` doc that stayed on the older template) and
any sibling pre-fleet-pass `ready` host-tier docs found in the same shape
into ADR-0005 template conformance, without a Status change.

## Up next

Items behind *Now*, all in `backlog.md`:

- **Status-accuracy + readiness fleet pass -- wave 4 polish** (next): sweep
  `erly-genserver-blocking` into ADR-0005 template conformance (no Status
  change; it already ships `ready`). Walk a small audit alongside it: any
  other pre-fleet-pass host-tier `ready` scope doc carrying the older
  template (no explicit `## Definition of done` / `## Performance budget` /
  `## Runtime stance` headings) joins the polish commit -- coherence over
  piecemeal.
- **Periodic cross-cutting audit standing item.** With the host fleet now
  uniformly `ready (v0.1)` at template-conformant scope docs, the next axis
  worth sweeping (per `feedback_periodic_cross_cutting_audits`) is the
  bridge-tier realotp coverage matrix: wave-3 surfaced an io-host-tokio
  realotp gap that hid a silent `DistMessage::SendSender` drop in
  `erly-node-tokio`. Confirm no other tokio bridge silently ships without
  the realotp coverage its blocking sibling carries.

The Rust-OTP-service host fleet (`genserver` / `supervisor-host` /
`erly-app-control`, on `NodeSubstrate`) remains the post-v0.5 Rust-path work,
sequenced later in the wave plan.

## Last completed

**Status-accuracy + readiness fleet pass -- wave 3: io-host trio +
erpc-host pair flip to `ready (v0.1)`, with a real bug fix surfaced.**
Wave 3 closed the host-tier sweep -- every `ready candidate` and
`anticipated`-with-shipped-`src/` host crate now ships `ready (v0.1)`.

- `erly-io-host-{core,blocking,tokio}` flipped together; all three
  scope docs walked through the ADR-0005 readiness checklist (Status
  header, Out-of-scope classified, explicit `## Definition of done` /
  `## Performance budget` / `## Runtime stance` / `## Test strategy` /
  `## Open questions`). ADR-0036 oracle posture: **"Owns"** -- there is
  no `erly-io` codec sibling, so the wire-shape pin lives in
  `tests/realotp.rs` on both bridges. The tokio sibling gained the
  realotp test it had been missing (mirroring the blocking sibling's
  coverage), closing the bridge-tier differential gap and surfacing a
  real bug.
- **Bug fix (`erly-node-tokio`):** the new io-host-tokio realotp test
  exposed a silent silent-drop of `DistMessage::SendSender` in
  `crates/erly-node-tokio/src/conn.rs::route_message`. OTP 25+ uses
  `DOP_SEND_SENDER` for plain `!` sends when `DFLAG_SEND_SENDER` is
  negotiated (the default); every inbound message from a modern OTP
  peer was being dropped. The blocking sibling already routed
  `SendSender` and `Send` the same way; the tokio fix brings parity.
  Root cause; not a workaround. Routed by `to`, ignoring `from`.
- `erly-erpc-host-{blocking,tokio}` flipped together; both already
  carried realotp coverage. ADR-0036 oracle posture: **"Owns"** -- the
  host-built `{Ref, return | error | erpc_panic, ...}` exit-reason
  envelope is not codec-owned, so the live differential against real
  OTP `erpc:call/4` IS the oracle. The historical
  `## Substrate seam retrofit (ADR 0035)` block in the blocking scope
  doc moved to `docs/by-design.md` (load-bearing asymmetry future
  readers will need to grok; not pure git-log history).

Roadmap at-a-glance table updated: `erly-io-host-{core,blocking,tokio}`
and `erly-erpc-host-{blocking,tokio}` rows both flipped to `ready
(v0.1)`. The host fleet is now uniformly `ready (v0.1)` on the table.

Tests: green across the five flipped crates -- io-host {core/blocking/
tokio}, erpc-host {blocking/tokio}. The new io-host-tokio realotp test
runs (not skipped) when the BEAM toolchain is present. `just preflight`
green.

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
