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

**Host-fleet `NodeSubstrate` retrofit (DREAM-blocking).** The biggest follow-on
to the substrate-seam work: most of the tokio host fleet plus `io-host` /
`net-kernel-host` are still concrete `with_node(&Node)`, so DREAM cannot consume
them via its own `NodeSubstrate`. `file-host` and `code-host` are already
retrofitted to the generic `-core` pattern (proof it generalises);
`io-host` / `net-kernel-host` are the next clean `-core` candidates (no
runtime-divergent dispatch, like `code-host`). The harder cases -- `pg-host` /
`genserver` / `supervisor-host` / `global-host` tokio siblings -- carry
runtime-specific behaviour the blocking side lacks (e.g. `pg-host-tokio`'s OTP-29
`data_publisher`), so their `-core` extraction is a design pass, not a mechanical
lift; sequence those after the clean ones. Mind the mailbox-owning-host shape
(parameterize by the mailbox type `M`, not `S`). Full matrix + approach in
`backlog.md`. (Not yet started -- pulled into *Now* at the conformance-battery
chunk boundary.)

## Up next

Items behind *Now*, all in `backlog.md`:

- **Exit-signal-rules fix (BOTH nodes; Known bugs).** The conformance battery
  deliberately does not yet pin the untrappable `kill` rewrite or the
  `exit(Pid, normal)`-to-non-trapping no-op: both nodes share the wrong answer,
  so a sibling differential cannot catch it. The fix applies the unified
  exit-signal helper (`normal` ignored, `kill` -> `killed`) and adds a
  reason-carrying completion primitive for non-normal child completion, then
  migrates the supervisor host off its `exit(child, normal)` abuse. Lands the
  deferred battery scenarios failing-first. Prerequisite-gated; detail in
  `backlog.md` Known bugs.
- **Status-accuracy + readiness fleet pass** (existing top-of-backlog item),
  still including the three `erly-file-host-{core,blocking,tokio}` crates
  (`Status: anticipated`, awaiting the ADR-0005 readiness walk + deferred-oracle
  sign-off). The newly-graduated `erly-node-substrate-conformance` shipped its
  scope doc `ready` with this chunk (test-only infra, like `erly-otp-harness`),
  so it is NOT part of this pass.
- **Tokio node: structured `MailboxEvent::GenCall` + `From<MailboxEvent>`**
  (new). `erly-node-tokio` delivers inbound `'$gen_call'` as a raw `Message`
  with no structured event, so every substrate-generic gen_call host on tokio
  (file-host today; genserver / supervisor-host next) must re-decode with
  `decode_gen_call`. Mirroring the blocking node's structured gen_call event
  removes the duplication. An enabler for the harder tokio host retrofits in
  *Now*. Detail in `backlog.md`.

The Rust-OTP-service host fleet (`genserver` / `supervisor-host` /
`erly-app-control`, on `NodeSubstrate`) remains the post-v0.5 Rust-path work,
sequenced later in the wave plan.

## Last completed

**Cross-substrate behavioural differential -- the `NodeSubstrate` conformance
battery.** Graduated the ADR-0034 de-risking spike crate into
`erly-node-substrate-conformance` (the `StubSubstrate` it houses is load-bearing
across ~10 host-crate test suites; reclassified as test-only infra excluded from
the layer map, alongside `erly-otp-harness`). Added the conformance battery -- the
executable spec of `NodeSubstrate`: an identity-free `Observed` mailbox-outcome
vocabulary, a `ConformanceSubject` seam (substrate + a mailbox-draining
normalizer), and `run_identity` / `run_signals` / `run_all` scenario tiers. Each
scenario *pins* the OTP-correct value (not merely pairwise agreement), so a
shared regression fails too. The signal tier covers monitor-DOWN, trap delivery,
the forcing-function `normal`-from-link survival rule, link-kill cascade, unlink,
and demonitor. Both `erly-node-blocking` and `erly-node-tokio` run the full
battery via a `tests/conformance.rs` whose only substrate-specific code is
`observe` -- normalizing the blocking slot-death `Err(Killed)` vs the tokio
in-band `Killed` event into one shape. Post-v0.5 DREAM runs the same battery
against its own impl.

Coverage boundary (documented in `run_signals` + the scope doc, not silent): the
untrappable `kill` rewrite and the `exit(Pid, normal)` no-op are **not** pinned
yet -- both nodes share the wrong answer there, which a sibling differential
cannot catch, so they wait for the OTP-oracle-backed exit-signal-rules fix (now
top of *Up next*), which adds them failing-first. Not yet exercised (scope-doc
deferred list): `send` / `reply_gen_call` / `reply_spawn_request` round-trips and
monitor-by-name. Fresh-eyes review confirmed OTP fidelity of every pinned
scenario and surfaced a stale `terminate_local` premise in the backlog Known-bugs
entry (corrected: `terminate_local` already fires `DOWN(normal)` + normal-aware
link propagation; the gap is its hardcoded `normal` reason).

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
