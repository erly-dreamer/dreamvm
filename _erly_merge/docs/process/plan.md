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

**No active *Now* item.** Pull the next item into *Now* from
`backlog.md` when work begins on it.

## Up next

Items in `backlog.md`, in priority order:

- **`erly-otp-harness` `OtpFixture` extensions.** Four separate
  follow-on items, each load-bearing for downstream tests and bigger
  than the MockAdapter mode adders:
  - `with_companion_library()` -- adds `erly_companion` to the
    started node's code path; needed by `erly-anchor`,
    `erly-cluster::ets::first_keys`, and
    `erly-cover-blocking`'s form-patch path.
  - `with_tls(TlsConfig)` -- starts the node with `inet_tls_dist`;
    needed by `erly-erldist-tls-blocking::tests/realotp.rs` and
    `erly-erldist-tls-tokio`'s deferred OTP-live integration test.
  - `start_cluster(n)` -- returns `Vec<OtpFixture>` with peers
    pre-connected; needed by `erly-cluster-fanout`,
    `erly-dist-pool-blocking`, and `erly-node-blocking` multi-peer
    tests.
  - `with_coverage_support()` -- ensures the BEAMASM build is
    started so `code:coverage_support/0` returns non-empty; needed
    by `erly-cover-blocking`'s native-path realotp tests.

  Three `MockAdapter` modes remain design-blocked per
  `by-design.md`: mode 5 (`with_lifecycle_script`, needs a
  `MockDistConnection` at the blocking tier), mode 7
  (`with_handshake_cert`, TLS-tier verifier mock, not Adapter-tier),
  and mode 8 (`with_panicking_handler`, needs a Node-tier
  wrapper).
- **`erly-dist-pool-blocking` thread-per-peer re-architecture**
  (ADR 0030; trigger: before promoting the blocking pool to `Status:
  ready`). The big-engineering remaining item, gated.
- **Small followups (XS each).** Bundle when convenient:
  - **`erly-sys-blocking` DateTime assertion in tests.** The
    -blocking `reply_unwrapping.rs` builds a `time_term()` but
    never asserts the decoded `Statistics::start_time` /
    `::current_time` fields equal the expected `DateTime`. Fresh-
    eyes review concern from the 2026-06 Wave-B walk.
  - **`erly-sys` BigInt year test for `decode_datetime`.** No
    test covers the path where a year encoded as `Term::BigInt`
    (year > i32::MAX) flows through `expect_nonneg_integer`'s
    bigint branch. Low-likelihood OTP shape but the helper claims
    to cover it.
  - **`erly-supervisor` realotp `worker3` cleanup.** The new
    `start_child_typed_against_real_otp` test does not call
    `terminate_child` + `delete_child` before `live.close()`,
    diverging from the cleanup discipline every other realotp
    test in the file follows. Fresh OTP fixture per test makes
    this minor; consistency win.
  - **`erly-supervisor` `significant` map key**: ChildSpec builder
    currently omits the OTP-24+ `significant => boolean()` flag;
    deferred with the `auto_shutdown` supervisor-flags pairing
    note. Earns its place if a consumer needs the matched pair.

The Rust-OTP-service host fleet (`genserver` / `supervisor-host` /
`erly-app-control`, on `NodeSubstrate`) remains the post-v0.5 Rust-path work,
sequenced later in the wave plan.

## Last completed

**Wave A + B + C + D (2026-06).** Four waves closed in this session:

**Wave A (harness pilot follow-ups):** `WithExit` mode refactored to
`Option::take` semantics; `with_slow_drain` scope-doc updated with
wall-clock note; `OtpFixture` extensions renumbered after the
`compile_and_load` precedent landed.

**Wave B (weak-deferral code follow-on, 6 crates):** `erly-sys`
`DateTime` decoder; `erly-sys-blocking` `get_status_many` dispatcher;
`erly-system-info-blocking` `nodes_with_info_iter` lazy wrapper;
`erly-supervisor` typed `ChildSpec` builder (map-form-only); `erly-tracer-
client` connect/read timeouts; `erly-ttb` `resolve_pid` accessor. Three
parallel fresh-eyes reviews dispatched; three real findings fixed
(supervisor `Shutdown` u32-as-i32 overflow -> BigInt path, system-info-
blocking DoD count "ten"->"eleven", `erly-sys` negative-year rejection
documented).

**Wave C (MockAdapter mode 6 + mode 7 deferral):**
- **Mode 6 shipped** as `MultiMockAdapter::new(peers: Vec<PeerInfo>)`
  in `erly_otp_harness::multi_mock`. Companion factory (not a `Mode`
  variant) holding `Vec<MockAdapter>` plus a
  `Vec<(PeerInfo, Rc<RefCell<Vec<DistMessage>>>>)>` index.
  `sent_for(&peer)` returns the per-peer Rc clone. 5 tests.
- **Mode 7 deferred** with by-design.md layering rationale: the
  `ServerCertVerifier` / `ClientCertVerifier` hooks live inside the TLS
  handshake, before the dist channel exists; `MockAdapter` operates
  post-handshake at the sans-io `Adapter` tier. Same shape as the
  recorded reasons for modes 5 and 8.

**Wave D (Wave-2 in-progress tokio DoD walks).** Three crates flipped
to `Status: ready (v0.1)` via parallel ADR-0005 readiness walks on a
shared worktree. Drift summary:

- **`erly-erldist-tokio`** -- dead `HealthCheckMismatch` error variant
  removed; `WaitPendingResolver` re-export added (blocking-sibling
  parity); scope doc Public-surface block corrected (`NodeDownReason`
  re-export, `AliveResolution` variants `{Decline, Replace}` not
  `{Accept, Decline}`, `connect_at` signature, `ConnectOptions`
  `alive_resolution` field).
- **`erly-erldist-tls-tokio`** -- scope-doc-only walk; Public surface
  substantially expanded (`connect_at`, `TlsDistListenerNoEpmd`,
  `bind_without_epmd`, `TlsDistConnectionStats`, `TlsServerMode`,
  `alive_resolution` / `dynamic_name_assigner` fields, lifecycle/stats
  re-exports); `DynamicPeerNameNotAllowed` added to the error table;
  Trust model expanded with TLS-specific posture. New Deferred entry:
  OTP-live TLS integration test (engineering blocker -- `erly-otp-
  harness` TLS fixture support not wired).
- **`erly-rpc-tokio`** -- `shutdown` return type corrected to `()`;
  `with_config` constructor, `DEFAULT_RPC_TIMEOUT`,
  `rpc_timeout` / `set_rpc_timeout`, `ShutdownResult` added to scope
  doc; new `driver_panic_produces_driver_gone` test for the
  Driver-panic isolation DoD bullet. New Deferred entries:
  multi-pending stress (harness-blocked), backpressure test (harness-
  blocked), `step()` polling cadence question (no consumer yet).

Roadmap at-a-glance table synced to the three new ready rows.

**Pitfall observed (recorded to memory).** The shared-worktree parallel
dispatch hit the `git commit` index-sweep race: one agent's commit
message named its own crate but the committed contents were the
sibling agent's staged files. PM caught it via the post-merge diff
review and re-attributed with `git rebase reword`. Discipline
reaffirmed: `git diff --cached --name-only` before commit is necessary
but not sufficient under parallel dispatch -- PM-side post-merge
attribution check belongs in the closure step.

**Prior chunk -- `erly-otp-harness` MockAdapter pilot (2026-06).**
Four modes shipped (`with_exit`, `with_inbound_call`, `with_fanout`,
`with_slow_drain`). Detail in git log.

**Prior chunk -- weak-deferral tool-builder-test sweep (2026-06).**
14 scope-doc *Deferred* entries triaged across four parallel
subagent batches plus a fresh-eyes-review-fix commit. Each entry
resolved to one of: (a) in-domain deferred-with-engineering-reason
and concrete trigger naming the follow-on code work, or (b)
out-of-domain with principled reason citing OTP source.

Sites resolved per family:

- **`erly-sys` / `erly-sys-blocking` / `erly-system-info-blocking`** --
  `pdict` / `debug` / `misc` typed sub-shapes reclassified out-of-
  domain (no OTP-stable schema; `dbg_opt()` is `-opaque` per
  `sys.erl:178`; `misc` is callback-defined). `DateTime`,
  `get_status_many`, streaming `nodes_with_info` kept in-domain
  with concrete engineering work + Triggers.

- **`erly-supervisor` / `erly-supervisor-blocking`** -- typed
  ChildSpec builder kept in-domain (map-form-vs-dual-form scope
  decision named as concrete blocker, `check_childspec/2` at
  `supervisor.erl:2136-2154` cited). `which_children` streaming
  moved out-of-domain (OTP single-reply RPC; no wire-level
  streaming exists).

- **`erly-trace-blocking` / `erly-instrument-blocking`** --
  match-spec helpers parked under the
  `scope-and-completeness.md` "Where 'no consumer yet' *is* a
  valid wait" carve-out (`PatternAction::Raw` is the complete
  escape valve; helpers are speculative ergonomics).
  Streaming snapshots kept in-domain with time-skew correctness
  framing.

- **`erly-etf` / `erly-tracer-client` / `erly-ttb`** -- structural-
  atom substitution moved out-of-domain (substitution belongs in
  a higher tier where caller knows the type expectation).
  Connect/read timeouts and pid-info enrichment kept in-domain
  with concrete engineering work + Triggers.

- **`erly-node-blocking` Open Q11 / `erly-rpc` oracle**
  reply-match -- spawn_request responder reframed with named
  synthesised-pid lifecycle refactor + recogniser-table design
  pass as the blocker; oracle reply-match coverage reframed
  with unidirectional probe harness as the blocker requiring
  reverse-direction session plumbing.

Fresh-eyes review caught one wrong OTP-source line citation
(`supervisor.erl 1023-1047` vs actual `2136-2154`); fixed in a
follow-up commit.

**Prior chunk -- tokio sibling-tier readiness fleet pass
(2026-06).** 8 capability-tokio sibling crates flipped to
`Status: ready (v0.1)` across three rounds (`code-tokio`,
`instrument-tokio`, `msacc-tokio`, `persistent-term-tokio`,
`process-info-tokio` in round 1; `global-tokio`, `pg-tokio`,
`supervisor-tokio` in round 2; `cover` split-status in round 3
with BIF-codec relocation deferred); XS sweep-tail batch
(`fprof`, `spec`, `erpc-host-blocking`, `trace-events`,
`eprof-blocking` doc fixes). Detail in git log.

**Prior chunk -- audit-followup wave #2 -- `erly-rpc`
Cancelled-tombstone leak removal + ADR 0004 pub-type-alias
amendment + downstream doc scrub.** Detail in git log.

**Prior chunk -- audit-followup wave #1 (2026-06-03).**
SendNetTickFailed typed-source widening (~30 sites, 14 crates,
dropped Copy); erpc-host-tokio bounded reply channel;
supervisor-host Temporary branch deletion; DynamicNameAssigner
consolidation; Status::Pending sweep (all CORRECT + incidental
drive_install_pending leak fixed); two-pass scope-doc-vs-code
coherence sweep (9 drifts fixed). Detail in git log.

**Prior chunk -- external-auditor round (2026-05-29 ..
2026-06-03) closed.** All 34 findings files triaged across ~26
fix commits; OTP-fidelity ordering (genserver StopWithReply
ordering), coerce-on-malformed sweep (fprof / io-lib / erl-term
/ disk-log / code-host-core), resilience.md typed-source
widenings (fprof-blocking / anchor / erpc-host / dist-pool-blocking
/ trace-blocking), real protocol bugs (net_kernel:get_state /
erldist-tls-tokio acceptor wiring / dist-pool-tokio attempt
counter), in-domain feature gaps (erl-ast wildcard / NativeRecord,
supervisor-host retain-spec + ignore, msacc tuple counters), pre-1.0
dead-code (erly-spec never, crashdump CP arm). ~25 decline stanzas
appended to false-positives.md. Detail in git log; this audit-
followup wave addressed every concrete follow-up the round's
discoveries surfaced.

## Recent discoveries

Routed from the audit-round close (still relevant):

- **Audit-snapshot drift is real.** ~30% of the round's findings were
  ALREADY-DONE / STALE against late-May refactors. Future external rounds
  benefit from a clear cutoff SHA or a pre-round "rebase your reading"
  pass; otherwise PM spends triage cycles on shapes that no longer exist.
  Surfaced for future audit briefing.

- **Cross-cutting scope-doc-vs-code drift.** Eight crates had scope docs
  asserting shapes the code no longer matches (`erly-eprof-blocking`'s
  Pids variant + behaviour guarantee + error shape;
  `erly-erldist-tls-tokio`'s dropped TlsHandshake variant; mnesia's
  dcd_log header + temp-file extensions; supervisor-host scope/code
  divergence; etc). Per `feedback_periodic_cross_cutting_audits`, sweep
  siblings when a pattern surfaces. Worth a one-axis ADR 0005 release-
  readiness coherence pass via the periodic audit.

- **badrpc-gate ordering check + Result-match wrappers.** Cleanup-on-
  transport-failure patterns (start RPC -> on Err best-effort stop ->
  on Ok keep going) wrap the RPC in a `match Result<Term, _>` whose
  first branch is the transport-outcome match, not the term-shape
  match. xtask `check-badrpc-discipline`'s ordering subcheck doesn't
  follow same-file helpers and flags this as a violation; the project
  convention is the `// erly-no-badrpc-check:` annotation with a
  Result-vs-Term reason. `erly-cprof-blocking::client::sample` carries
  the precedent. Future cleanup-wrapping patterns will hit the same
  shape -- worth a by-design.md entry if the pattern recurs.

Routed from the Wave-D walk:

- **Subagent brief gaps: `cargo doc` + `check-roadmap-status`.**
  Subagent buildout / DoD-walk briefs that ask for "per-crate gates"
  reliably miss two PM-side gates: the rustdoc gate (which trips
  `cargo doc --workspace`) and the `check-roadmap-status` xtask
  gate (which requires the roadmap-table row to track scope-doc
  Status when a Status flips). The Wave-B supervisor commit shipped
  with a broken intra-doc link; the three Wave-D agents flipped
  Status but did not sync `docs/design/02-roadmap.md`. Memory
  entries cover the rustdoc gap
  (`feedback_preflight_gates_rustdoc.md`); add an analogous entry
  for the roadmap-status gate. PM-side mitigation in brief
  templates: include "Run `cargo doc -p <crate> --no-deps`" and,
  for Status flips, "Update the row in `docs/design/02-roadmap.md`."

- **Parallel-dispatch attribution race recurrence.** Wave D hit the
  index-sweep race again: one agent's `git commit` swept up a
  sibling agent's staged files, producing a commit-message-vs-
  content mismatch (the commit body named `erly-erldist-tls-tokio`
  but the touched files were `erly-erldist-tokio/`). PM caught it
  via post-merge `git show --stat <sha>` review. The existing
  memory entry (`feedback_parallel_subagent_dispatch.md`) covers
  imperfect attribution; this case was content-vs-message
  divergence, worse than attribution drift. Strengthen the
  discipline: PM-side post-merge `git show --stat` per commit
  before deciding to ff-merge, OR brief subagents to commit on
  per-agent branches and cherry-pick after.

(Prior discoveries pre-audit: routed to scope docs / by-design /
git log.)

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

- **First foundation crate to hit 1.0.** `erly-etf` is the confirmed leading
  candidate (exercised without surface gaps across phases 3, 6, and 7).
  Trigger: a consumer that wants the SemVer / Hyrum's Law contract ADR 0007
  names. Revisit when one appears. Workspace-level, not per-crate -- belongs
  here, not in a scope doc.
- **`erly-logger-events` shape.** Candidate phase-9 crate for parsing OTP
  `logger` event maps + SASL reports + legacy `error_logger` formats. Earns
  its place when the boundary is settled; add to the roadmap once the scope is
  named. Genuinely-undecided shape (which formats in one crate vs split
  per source); not yet routable to a scope doc because no scope doc exists.

Routed out this session (decided-where-they-belong, not undecided):
`LowLevelInstruction` consolidation lives in `erly-relup.md` (the "eventual
1.0 sweep" note); post-handshake `DistBlockingError` variant consolidation is
`erly-erldist-blocking.md` Open Q5; the dist-pool fan-out benchmark workload
is `erly-dist-pool-blocking.md` Open Q5; erldist oracle residual variance is
`erly-erldist.md` Open Q8 (already there; plan pointer dropped).
