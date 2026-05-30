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

**Tokio node: structured `MailboxEvent::GenCall` + `From<MailboxEvent>`.** The
host-fleet `NodeSubstrate` retrofit continues, now sequenced past `pg-host`
(done -- see *Last completed*). The next DREAM consumers are the gen_call hosts
(`genserver` / `supervisor-host`), and their *tokio* retrofits are blocked on a
node-side gap: `erly-node-blocking` decodes inbound `'$gen_call'` into a
structured `MailboxEvent::GenCall { envelope }` and ships `From<MailboxEvent> for
SubstrateEvent`, but `erly-node-tokio` does **neither** -- inbound gen_calls
arrive as raw `MailboxEvent::Message`, so every substrate-generic gen_call host
on tokio must re-decode with `decode_gen_call` (today `erly-file-host-tokio` /
`erly-code-host-tokio`; next the genserver / supervisor-host tokio bridges).
**Decision (decided in `backlog.md`):** give the tokio node the structured
`MailboxEvent::GenCall` (+ `SysCall`) variant and the `From<MailboxEvent> for
SubstrateEvent` bridge, mirroring the blocking node, so the bridges stop
re-decoding. This is the enabler that lets the genserver / supervisor-host tokio
`-core` retrofits land cleanly. Detail in `backlog.md` (the "Tokio node:
structured ..." item) and `by-design.md` ("Why does `erly-file-host`'s tokio
bridge decode gen_calls itself..."). NB: the pg-host bridges do **not** need this
(pg protocol terms are plain REG_SENDs, not gen_call) -- this is purely the
gen_call-host enabler. Not yet started.

## Up next

Items behind *Now*, all in `backlog.md`:

- **Status-accuracy + readiness fleet pass** (existing top-of-backlog item),
  including the three `erly-file-host-{core,blocking,tokio}` crates (`Status:
  anticipated`, awaiting the ADR-0005 readiness walk + deferred-oracle sign-off)
  and now the three `erly-pg-host-{core,blocking,tokio}` crates (shipped this
  chunk as `Status: ready candidate`, like the code-host / file-host `-core`
  family -- the deliberate `ready` flip happens here, coherently across the host
  fleet, not piecemeal). The newly-graduated `erly-node-substrate-conformance`
  shipped its scope doc `ready` (test-only infra, like `erly-otp-harness`), so it
  is NOT part of this pass.
- **`genserver` / `supervisor-host` tokio `-core` retrofit** -- the next
  DREAM-pull host-fleet step after `pg-host`, but gated behind the *Now* tokio-
  node structured-GenCall enabler (these are gen_call hosts; without the node-
  side structured event their tokio bridges would re-decode). Detail in
  `backlog.md` host-fleet item.

The Rust-OTP-service host fleet (`genserver` / `supervisor-host` /
`erly-app-control`, on `NodeSubstrate`) remains the post-v0.5 Rust-path work,
sequenced later in the wave plan.

## Last completed

**`erly-pg-host-core` extraction -- the first DREAM-pull host-fleet
`NodeSubstrate` retrofit with divergent runtime behaviour to reconcile.** Folded
`erly-pg-host-tokio`'s full OTP-29 `data_publisher` peer-broadcast (the superset
-- the blocking crate was the wrong shape AND had no peer-broadcast) into a
sans-io `PgHost<M>` generic over `S: NodeSubstrate<Mailbox = M>`. The seam choice
that kept `-core` pure-`NodeSubstrate` with no extra trait: peer lifecycle is
driven by `SubstrateEvent::NodeUp` (discover) / `NodeDown` (drop peer) -- the old
remote-named `monitor_named` (off the seam, distribution-layer) is **deleted**.
`enable_peer_broadcast(substrate, initial_peers)` takes the peer set explicitly
(the seam has no `peers()`); an `enabled` flag gates NodeUp auto-discover; group
keys widened to `Term`; locality via `substrate.is_local_pid`. The
`-blocking`/`-tokio` crates are now thin bridges (`PgHost<Mailbox>` /
`PgHost<AsyncMailbox>` aliases + `handle_mailbox_event` + `enable_peer_broadcast`
convenience). The **load-bearing bridge asymmetry**: the blocking node carries
peer lifecycle on its mailbox (one `From<MailboxEvent>` lift), but the tokio node
delivers it on the *separate* `NodeEvent` stream (its `MailboxEvent` has no peer
variants), so the tokio bridge adds a `handle_node_event` mapping
`PeerConnected`/`PeerDisconnected` -> `NodeUp`/`NodeDown` (reason term lowered
like the blocking node). The ADR-0008 differential oracle moved to `-core`
(driven over `StubSubstrate`); 47 core tests. Three scope docs shipped `ready
candidate`.

**...and the two OTP-fidelity bugs the fresh-eyes review drove out** (both
pre-existing in the tokio source, verified against `pg.erl`, fixed before the
bridges inherited them): `leave_many` now issues ONE batched `{Ref, leave,
Group, Pids}` notification + one peer delta (was per-pid; `pg:leave/3` list path
is a single `data_publisher:update`, pg.erl:262-267), via an extracted
`remove_member` helper; and `monitor`/`monitor_scope` snapshots now return the
GLOBAL view (local + connected peers), not local-only (`pg:new_subscription/2`
reads the all-members ETS column, pg.erl:554-557). Regression tests pin both in
`tests/subscriptions.rs`.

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
