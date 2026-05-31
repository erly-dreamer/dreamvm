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

**No active *Now* item.** The bridge-tier realotp coverage audit and
the latent-OTP-fidelity-gaps follow-up both closed this session. The
inbound MonitorP / DemonitorP wiring + outbound link-EXIT on local death
brought tokio to behavioural parity with blocking for cross-node link /
monitor semantics (within the dflag-unaware-link-EXIT carve-out
documented as a small parallel-fix Open Q for both nodes). Pull the
next item into *Now* from `backlog.md` when work begins on it.

## Up next

Items in `backlog.md`, in priority order:

- **Parallel-fix: dflag-aware outbound link-EXIT in both nodes** (small;
  blocking `node.rs:3133` and tokio `core.rs::send_remote_link_exit` both
  send plain `DistMessage::Exit` regardless of `DFlag::ExitPayload`
  negotiation. Trigger: a peer negotiated without `ExitPayload` -- rare in
  practice; the parallel fix is a small mirror of `send_remote_monitor_down`'s
  dflag check).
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

**Latent OTP-fidelity gaps closed: inbound MonitorP/DemonitorP wiring +
outbound link-EXIT on local death; xtask heuristic tightened; review
finds false-pass tests, rewritten to fail on unfixed code.** The prior
routing-fix chunk closed the wire-receive class of silent-drops; this
chunk closes the three remaining "deferred-but-load-bearing" gaps the
audit flagged.

- **Inbound `MonitorP` / `DemonitorP` wired** through the tokio monitor
  registry: a remote OTP peer doing `monitor(process, OurLocalPid)` or
  `monitor(process, {OurName, OurNode})` now correctly receives a `DOWN`
  message when our local pid exits, via the existing dflag-aware
  `send_remote_monitor_down` path. Pid-target via
  `monitor_registry.add`; name-target resolves through
  `named_processes.whereis` and indexes by resolved pid via a new
  `inbound_named_by_pid` secondary index in `NodeCore`; `DemonitorP`
  removes. Peer-disconnect Case 3 evicts the secondary index to prevent
  a leak.

- **Outbound `Exit` to remote linked peer on local pid death** wired in
  `propagate_links_on_death`: the previously silent else-branch for
  remote pids now calls a new `send_remote_link_exit` helper sending
  `DistMessage::Exit` (mirrors blocking `node.rs:3130-3140`). The OTP
  peer's trap-exit'd watcher now receives `{'EXIT', LocalPid, Reason}`
  when our linked pid dies.

- **One Open Q surfaced and recorded** in `erly-node-tokio.md`: the
  outbound link-EXIT path is **dflag-unaware** (sends plain `Exit`
  unconditionally), matching blocking's same gap at `node.rs:3133`. Both
  nodes ideally honour `DFlag::ExitPayload` like `send_remote_monitor_down`
  does. The parallel-fix scope is named with the trigger ("a consumer
  whose peer was negotiated without `ExitPayload`").

- **Three real-OTP regression tests** in `tests/realotp_inbound_monitor.rs`
  for the three closed gaps -- BUT fresh-eyes review found they
  false-passed: the OTP-side helpers exited regardless of whether the
  expected signal arrived (matched success branch *or* 5s timeout
  branch), and the test's only assertion was `wait_until_dead`. So a
  revert of the fix code left the tests still green. Rewrite: helpers
  now `persistent_term:put({test_outcome, Key}, Atom)` on each branch
  (success vs timeout); test RPC-reads the key and asserts the success
  atom. Verified by hand-revert: the rewritten tests fail on unfixed
  code with a precise "expected inbound dist signal never arrived"
  panic message pointing at conn.rs / core.rs. Restored fix code makes
  them pass again.

- **xtask `check-scope-docs` test-count heuristic tightened** to strip
  `//`-prefixed lines before counting `#[test]`. The earlier `pg-host-core`
  scope-doc test-count drift was a false positive from a doc-comment
  mention of the literal `#[test]`; the heuristic now ignores that case.

- **Process memory update (PM-side discipline, not in git):** added
  `feedback_audit_briefs_state_premise` -- PM-dispatched audit briefs
  should include a one-sentence "Premise to test" so the auditor flags
  reframings as finding #1 rather than discovering them silently mid-
  execution. The two reframings this session (wave 3 audit; bridge-tier
  audit) consumed cycles that could have been saved by stating the
  premise explicitly.

Tests: 80+ in `erly-node-tokio` green (all six realotp regressions
across two test files cover the SendSender, payload-exit/exit2/
monitor-exit, inbound-monitor pid/name, and outbound link-EXIT paths).
`just preflight` green.

**Prior chunk -- Bridge-tier realotp coverage audit (node-tokio routing
fixes).** Walked the `DistMessage` variant matrix; surfaced HIGH-severity
silent-drops (PayloadExit / PayloadExit2 / PayloadMonitorPExit on the
default `DFlag::ExitPayload` path -- every `gen_server:call` across nodes
silently broke); fixed via new arms + `deliver_inbound_monitor_down`
helper; structural replacement of catch-all `_ => {}` with explicit
per-variant arms prevents the next variant from silently regressing.
Three realotp regression tests in `tests/realotp_exit_signals.rs`.
`GroupLeader` (op 7) remained the only deferred variant. Detail in `git
log` (commits 49da482e..2b3a7ede); this section overwrites on chunk
completion per the loop's update protocol.

**Prior chunk -- Status-accuracy + readiness fleet pass.** Host-tier
readiness sweep finished across waves 1-4; ADR 0036 (host-crate oracle
carve-out) landed and its exemplar table covers every shipped host
crate's posture.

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
