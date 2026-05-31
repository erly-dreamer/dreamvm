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

**No active *Now* item.** The bridge-tier realotp coverage audit closed
in this session: the audit-and-implement chunk fixed the SendSender-class
of silent-drop bugs at the right layer (`erly-node-tokio::route_message`
itself) and applied the structural fix that prevents the next variant
addition from regressing. The deferred-posture host bridges (file-host,
code-host, supervisor-host) inherit the coverage through the routing
layer; their per-bridge realotp coverage remains under ADR 0036's
deferred-with-trigger posture, waiting on the real-OTP-as-client harness
shape -- duplicating it now would not earn its place. Pull the next item
into *Now* from `backlog.md` when work begins on it.

## Up next

Items in `backlog.md`, in priority order:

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

**Bridge-tier realotp coverage audit -- node-tokio routing fixes
land.** The audit promoted to *Now* at fleet-pass close walked the
`DistMessage` variant matrix between `erly-node-blocking::route_dist_event`
and `erly-node-tokio::route_message` and surfaced a class of silent-drop
bugs hidden behind the catch-all `_ => {}`:

- **HIGH-severity silent-drops fixed** in `crates/erly-node-tokio/src/conn.rs`:
  `PayloadExit` (op 24), `PayloadExit2` (op 26), `PayloadMonitorPExit` (op 28)
  were all silently dropped. `DFlags::default()` enables `DFlag::ExitPayload`,
  so a default-configured OTP peer ALWAYS emits the payload variants -- meaning
  every `gen_server:call` across nodes silently broke (the call sets up a
  monitor; `PayloadMonitorPExit` is how remote DOWN reaches the watcher),
  every linked remote-process death was invisible to the local linked pid, and
  every remote `exit(LocalPid, Reason)` was lost. Fix: new arms routing through
  the existing `core.deliver_inbound_exit` helper plus a new
  `core.deliver_inbound_monitor_down` helper mirroring `erly-node-blocking::
  node.rs:2043-2079`.
- **MEDIUM-severity matched cleanups:** the plain `Exit` / `Exit2` /
  `MonitorPExit` variants (for non-default-flag peers) inherit the same code
  paths. `Link` inbound-record (was registry-less on tokio) and `UnlinkId`
  ack-back (was a no-op) now match the blocking sibling.
- **Structural fix** in a second commit: the catch-all `_ => {}` is gone,
  replaced by explicit per-variant arms each with a one-line `// Deferred:
  ...` comment; the final `_ => {}` is reachable only via `#[non_exhaustive]`
  future-proofing. The next variant added to `DistMessage` cannot silently
  regress; future contributors are forced to make a conscious choice.
- **Three realotp regression tests** land at `crates/erly-node-tokio/tests/
  realotp_exit_signals.rs`: `PayloadMonitorPExit` reaches the watcher,
  `PayloadExit` reaches a linked pid, `PayloadExit2` reaches the local pid
  via a real-OTP `erlang:exit/2` call. The first two use Mode-B two-node
  injection (no OTP/EPMD needed); the third uses a live OTP fixture (proves
  the full wire round-trip). These regression tests live on `erly-node-tokio`
  directly so every host bridge inherits them through the routing layer.
- **`GroupLeader` (op 7) remains deferred** with a named trigger ("a consumer
  that needs cross-node `group_leader/2` setup observability"); adding it
  needs a new `NodeEvent::IncomingGroupLeader` variant -- public API addition
  that earned its place on a forcing function, not on this audit's spec.
- **Scope-doc update**: `docs/crates/erly-node-tokio.md` Scope, DoD, and Open
  questions sections updated for the new surface; `GroupLeader` deferral
  trigger named.

A final `xtask check-scope-docs` finding (pre-existing pg-host-core test-count
drift, surfaced via the new preflight stage and unrelated to this chunk) +
review NIT-1 (TEST_SERIAL_LOCK clarifying comment) closed alongside.

Tests: 3 new realotp regressions all pass; `cargo test -p erly-node-tokio`
green; `just preflight` green. The structural fix (no catch-all reachable on
production traffic) is the durable preventive against the next variant-
addition class of bug.

**Prior chunk -- Status-accuracy + readiness fleet pass closed.** The
host-tier readiness sweep finished across waves 1-4 (twelve scope docs +
five more across code-host / genserver / io-host / erpc-host + the
genserver-blocking polish); ADR 0036 landed as the host-crate oracle
carve-out; the ADR-0036 exemplar table reflects every shipped host
crate's posture. Detail in `git log`; this section overwrites on chunk
completion per the loop's update protocol.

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
