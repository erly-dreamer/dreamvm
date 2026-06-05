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

- **Periodic-audit continuation.** Axis-1 batches 1-9 closed
  (scope-doc-vs-code coherence); axis-2 batches 1-5 closed
  (by-design coverage); axis-3 batches 1-12 closed (149/149;
  saturation); axis-4 batches 1-11 closed (149/149; saturation).
  See `periodic-audit.md` for axis/batch status. Fix waves track
  each audit one-for-one (drift / cosmetic items resolved before
  next batch). Axes 5-10 (identity duplication, ADR-0010
  misapplication, citations, backlog grooming, open-Q mechanism
  drift, anticipated-methodology) covered opportunistically as
  drift surfaces; not on a per-batch cadence.
- **`OtpClusterFixture` v2 enhancements (deferred).** v1 supports
  uniform N-node clusters (2..=5). Deferred until a consumer
  surfaces concrete need: `OtpClusterSpec::from_specs(Vec<OtpNodeSpec>)`
  for per-node specs, and lifting the size cap above 5.
- **Small followups (XS each, opportunistic):**
  - **`erly-supervisor` `significant` map key**: ChildSpec builder
    currently omits the OTP-24+ `significant => boolean()` flag;
    deferred with the `auto_shutdown` supervisor-flags pairing
    note. Earns its place if a consumer needs the matched pair.

Three `MockAdapter` modes remain design-blocked per
`by-design.md`: mode 5 (`with_lifecycle_script`, needs a
`MockDistConnection` at the blocking tier), mode 7
(`with_handshake_cert`, TLS-tier verifier mock, not Adapter-tier),
and mode 8 (`with_panicking_handler`, needs a Node-tier
wrapper).

The Rust-OTP-service host fleet (`genserver` / `supervisor-host` /
`erly-app-control`, on `NodeSubstrate`) remains the post-v0.5 Rust-path work,
sequenced later in the wave plan.

## Last completed

**Doc-tree review session (2026-06).** Driven by the "forward-
looking, not a dumping ground" bar.

- *Phase A -- graveyard purge.* Two commits removed 47 self-
  labeled-graveyard docs: 43 historical audit-findings reports
  (all four axes reached saturation; conclusions absorbed into
  plan/backlog); `docs/companion/erly_companion.md` (explicitly
  superseded by `erly-companion-beams`);
  `docs/process/wishlist-session-bootstrap.md` (self-labeled
  snapshot); `docs/process/concurrency-buildout-plan.md` (pre-
  execution plan, all phases done); `docs/design/otp-fixture-
  start-cluster.md` (design for shipped feature). 11 dangling
  cross-references in 8 surviving docs redirected to live
  destinations.
- *Phase B -- scope-doc sweep.* 10 haiku agents read all 150
  `docs/crates/*.md` end-to-end. Five concrete drift bugs fixed
  (typo `erly-node-blocking-blocking.md`, stale `eprof-research.md`
  reference, contradictory `Anticipated/shipped` framing on
  `Node::start_rpc`, stale Wave-6 framing on `erly-net-kernel-
  tokio`, three "shipped 2026-06" entries pruned from
  `erly-node-tokio` Deferred section, stale ADR-0030 trigger on
  `erly-dist-pool-tokio` sibling-equivalence test). Two
  retrospective-prose blocks tightened (`erly-app-resource`
  api_funs history, `erly-node-substrate` de-risking spike
  narrative).
- *Phase C -- top-level + design + stewardship + upstream sweep.*
  4 haiku agents covered `by-design.md`, `docs/design/*`,
  `docs/process/*` survivors, `docs/stewardship/*`,
  `docs/upstream-*`, READMEs, and 9 key ADRs. Result: clean
  overall. Only minor prose drift surfaced (a `-live` reference
  in by-design and a "deferred" vs "anticipated" terminology
  inconsistency in 02-roadmap); not load-bearing.

The full doc tree (271 files going in; 224 surviving) is now
forward-looking. Backlog updated; loop.md gained an ADR-cite-
check at Q2. Remaining flagged items are stylistic and can ride
the standing periodic-audit cadence.

**Realotp-citation workspace sweep (2026-06).**

Two drift patterns surfaced at axis-4 audit saturation (batches
7-11) swept workspace-wide.

- **Pattern A -- stale `#[ignore]` claims in scope docs
  (1 fix, 1 crate):**
  `erly-erldist-blocking.md` claimed its realotp tests were
  `#[ignore]`-gated in four places (two test-description bullets,
  an intro paragraph, and a deferred-item entry). The actual tests
  use inline `epmd_available()` / `erl_available()` self-skip
  guards. All four sites updated to self-skip language; the
  acceptor-half deferred items clarified as "not yet scripted,
  will self-skip when written." 1 commit.
  Already clean: all other crates with realotp tests already use
  OtpFixture self-skip language or explicit "no `#[ignore]`"
  phrasing.

- **Pattern B -- missing ADR 0036 bridge-inheritance citations
  (0 fixes):**
  Bridges with a core oracle: only `erly-pg-host-{blocking,tokio}`
  (oracle at `erly-pg-host-core/tests/fixtures/pg_host_oracle.toml`).
  Both already carry the ADR 0036 inheritance citation.
  All other bridge pairs (`erly-code-host-*`, `erly-erpc-host-*`,
  `erly-file-host-*`, `erly-global-host-*`, `erly-io-host-*`,
  `erly-supervisor-host-*`) have no core oracle; no citation to add.

**Prior: Two proactive workspace sweeps (2026-06).**

After axis-3 + axis-4 audits reached saturation, two sweeps
closed the recurring drift patterns workspace-wide rather than
per-batch.

- **ADR-citation sweep (1 commit, 12 files):**
  - Pattern 1 (1 instance): "view crate per ADR 0016" mislabel
    -- ADR 0016 is adapter-crate; ADR 0010 is view-crate. Fixed
    in erly-eprof-tokio.
  - Pattern 2 (1 instance): Wrong ADR number -- "ADR 0010
    adapter-crate" in erly-pg-host-core; corrected to ADR 0016.
  - Pattern 3 (11 instances): Bare "Per ADR 0016" citations
    expanded to include "(adapter-crate oracle carve-out)" label
    across erly-tracer-client, erly-trace-blocking,
    erly-pg-blocking, erly-app-runtime-{blocking,tokio},
    erly-instrument-{blocking,tokio},
    erly-process-info-{blocking,tokio}, erly-supervisor-blocking.
  - Pattern 4 (1 instance): "view over" prose adjacent to ADR
    0016 in erly-process-info-tokio; clarified to "adapter wrapper
    over" to avoid ADR 0010 ambiguity.

- **TermDescription re-export sweep (2 commits, 13 crates):**
  Pattern caught by erly-anchor-tokio fresh-eyes review --
  `TermDescription` appears in a public error variant but no
  `pub use erly_etf::TermDescription;` in error.rs, forcing
  consumers to add erly-etf as a direct dep to name the type.
  - Tokio wave: erly-app-runtime-tokio, erly-net-kernel-tokio,
    erly-pg-tokio, erly-process-info-tokio, erly-supervisor-tokio,
    erly-system-info-tokio.
  - Blocking wave: erly-app-runtime-blocking,
    erly-net-kernel-blocking, erly-pg-blocking,
    erly-process-info-blocking, erly-supervisor-blocking,
    erly-sys-blocking, erly-system-info-blocking.
  - Already clean: erly-anchor-tokio, erly-cover-tokio,
    erly-cover-blocking.
  - Transparent-Codec pattern (not fix targets):
    erly-code-{blocking,tokio}, erly-file-blocking,
    erly-port-info-blocking.

**Axis-4 batch 10 fix wave (2026-06).**

- **BLOCKER closed (erly-sys):** Reframed oracle absence from incorrect
  ADR 0016 mis-citation to honest deferred-with-engineering-reason
  posture under ADR 0008 + ADR 0017. Engineering reason: sys operations
  (log, statistics) are write/mutating; xtask oracle framework does not
  yet support setup-then-read fixture orchestration. Updated Deferred
  section, DoD oracle bullet, and Test strategy realotp note. oracle
  queued for when the xtask framework gains write-BIF fixture setup.
- **8 DRIFT closed:** erly-erldist-tls-tokio + erly-net-kernel-tokio
  "view-crate carve-out" mislabel on ADR 0016 replaced with
  "adapter-crate oracle carve-out" (3 instances across 2 files);
  erly-system-info-tokio ADR 0010 mislabel replaced with ADR 0016, plus
  Test strategy oracle-posture bullet added; erly-net-kernel-blocking +
  erly-persistent-term-blocking + erly-sys-blocking +
  erly-system-info-blocking bare ADR 0016 citations expanded with
  "adapter-crate oracle carve-out" label and oracle-home pointer;
  erly-persistent-term-tokio Notes prose "view crate" corrected to
  "adapter crate". 3 commits (1 BLOCKER + 2 DRIFT bundles).

**Prior: Axis-3 saturation + axis-4 batch 9 fix waves (2026-06).**

- **Axis-3 batch 12 (saturation; 11 DRIFT + 2 COSMETIC closed
  across 14 crates):** Final batch reaching axis-3 full workspace
  coverage (149/149). Slice: erly-global-tokio, erly-io-lib,
  erly-pg-host-{blocking,tokio}, erly-pg-tokio, erly-port-info,
  erly-project, erly-project-lock, erly-project-probe, erly-release,
  erly-relup, erly-system-info, erly-tracer-client, erly-ttb.
  Predominant pattern: test-strategy sections drifting from
  category-bullet to file-with-count form; recurring inline
  src/error.rs test coverage absent.

- **Axis-4 batch 9 (7 DRIFT closed across 7 scope docs):**
  erly-trace-tokio "view crate per ADR 0016" mislabel fixed (3
  locations; carve-out is adapter, not view); erly-app-runtime-blocking
  stale `#[ignore]` claim replaced with OtpFixture self-skip;
  erly-app-runtime-tokio ADR 0010 citation corrected to ADR 0016;
  erly-code-blocking + erly-file-blocking gained missing
  oracle-discipline statements; erly-code-host-{blocking,tokio}
  gained ADR 0036 oracle-inheritance statements matching the
  file-host bridges.


**Prior chunks (detail in git log):**
axis-3 batch 11 + axis-2 batch 5 drift-fix waves;
2026-06 axis-3-b3+b4 fixes + axis-3-b4 + axis-4-b3 + axis-2-b2
wave;
2026-06 axis-2 fixes + axis-3-b2 fixes + axis-3-b3 +
axis-4-b2 wave;
2026-06 axis-2 batch 1 + axis-3 batch 2 + axis-4 batch 1 +
eprof-golden-tests wave;
2026-06 batch-13+14 drifts + with_adapter sweep + harness-TLS
fixes + axis-3 batch 1;
2026-06 axis-1 closure + batch-12 drift fixes + TLS-inbound
differential wave;
2026-06 audit batches 10+11 + batch-8+9 drift fixes +
eprof-tokio + gate-parser fix wave;
2026-06 anticipated-stub readiness flips + gate-to-preflight
wave (6 Wave-4 tokio crates flipped to ready / node-substrate
flipped with trait-crate DoD shape / check-anticipated-stub
wired into default preflight);
2026-06 audit batches 8+9 + batch-6+7 drift fixes + anticipated-
stub xtask gate landing;
2026-06 audit batches 6+7 + batch-4+5 drift fixes + node-tokio
outbound wire-send wave;
2026-06 audit batches 4+5 + batch-3 drift fixes + workspace-wide
rpc_timeout sweep + DistConnection select(2) refactor;
2026-06 audit-fix + cluster-mutate v1 + node-tokio ready wave
(erly-cluster-mutate v0.1 with six submodules / batch-2 audit
fixes / axis-1 batch 3 sweep / erly-node-tokio DoD + ready
flip);
2026-06 pool-rebuild + audit + types-soundness wave (erly-dist-
pool-blocking ADR 0030 Phase 2 thread-per-peer rebuild and
consumer migration / 24-crate axis-1 audit batches 1+2 / six
audit-blocker scope-doc fixes / erly-types ImproperListAtom
newtype encapsulation / erly-cluster-mutate design resolution /
Node::reply_gen_call integration test); 2026-06 Consumer-
migration + start_cluster v1 + Link-noproc
wave (start_cluster v1 / cover + tls realotp migrations / inbound
Link-to-dead-pid noproc fix on both nodes); OtpFixture extensions
wave (`with_companion_library` / `with_tls` / `with_coverage_support`
shipped, `start_cluster` design landed); Wave A+B+C+D 2026-06
(harness pilot follow-ups, weak-deferral code follow-on across
6 crates, MockAdapter mode 6 / mode 7 deferral, Wave-2 tokio
DoD walks for erldist-tokio / erldist-tls-tokio / rpc-tokio);
tokio sibling-tier readiness fleet (8 capability-tokio
flips); audit-followup waves #1 + #2 (typed-source widening,
Cancelled-tombstone leak removal, ADR 0004 amendment);
external-auditor round 2026-05-29..2026-06-03 (34 findings
across ~26 fix commits).

## Recent discoveries

Routed from the four-axis saturation-sweep wave (2026-06):

- **All four periodic-audit axes reached coverage saturation.**
  Axis-1 (scope-doc-vs-code, 14 batches) closed first; axis-3
  (test discipline, 12 batches) reached saturation 2026-06;
  axis-4 (oracle discipline, 11 batches) reached saturation
  2026-06. Axis-2 (cross-crate prose) covered 5 batches across
  major docs + ADRs; remaining content is small and stable.
  See `docs/process/periodic-audit.md` for next-round cadence.

- **Recurring patterns identified across axes:** ADR 0010
  ("view crate") vs ADR 0016 ("adapter-crate carve-out")
  template-copy mislabel (16+ instances across batches 6-11);
  bare `Per ADR 0016` citations missing the "(adapter-crate
  oracle carve-out)" label (5+); stale `#[ignore]` claims
  where code uses OtpFixture self-skip (4+); missing
  oracle-discipline statements on blocking-sibling adapter
  crates (3+); missing ADR-0036 bridge-inheritance citations
  (4+ bridge pairs). Workspace-wide ADR-citation sweep + tokio
  re-export sweep dispatched 2026-06 to close all remaining
  instances proactively rather than per-batch.

- **One residual latent bug worth flagging.** The EPMD-race
  fix (2026-06) reduces the cross-binary realotp flake to
  statistical noise via probe + retry, but does NOT eliminate
  the rare false-positive case where a process's `port_please`
  probe hits a WINNING peer's epmd (returning `NotFound`) and
  proceeds against the wrong daemon. Per-binary FIXTURE_START_LOCK
  + 5-attempt retry makes 5 consecutive collisions vanishingly
  rare; a single-shared-epmd architecture is the only fix that
  eliminates the residual. Trigger: a flake recurs that survives
  the retry loop, or a workspace-level single-epmd consumer
  surfaces. See `docs/process/backlog.md` Known bugs (Closed
  2026-06) for the resolved-but-residual note.

- **Pattern for future oracle authors with stateful BIFs:**
  cluster-mutate's verb probe (2026-06) compiles a helper Erlang
  module (`oracle_target`, `oracle_app`) on the peer via
  `code:load_binary/3` to host stable processes and apps across
  scenarios. ETS oracles use the same pattern (a "guardian"
  process owns long-lived ETS tables). Document this as a
  reference pattern when the next stateful-BIF codec oracle
  lands (likely erly-sys; queued in backlog).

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
