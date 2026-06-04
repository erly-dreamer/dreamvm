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

- **`erly-dist-pool-blocking` thread-per-peer re-architecture**
  (ADR 0030; trigger: before promoting the blocking pool to `Status:
  ready`). The big-engineering remaining item, gated.
- **`OtpClusterFixture` v2 enhancements (deferred).** v1 supports
  uniform N-node clusters (2..=5). Deferred until a consumer
  surfaces concrete need: `OtpClusterSpec::from_specs(Vec<OtpNodeSpec>)`
  for per-node specs, and lifting the size cap above 5.
- **Cross-cutting scope-doc-vs-code coherence sweep (post-audit
  follow-up).** Periodic-audit axis-1 sweep across all crates. Cheap
  per-crate cost; high cumulative value. Worth a single sweep pass
  via `docs/process/periodic-audit.md`.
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

**Consumer-migration + start_cluster v1 + Link-noproc wave (2026-06).**
Four parallel chunks landed:

- **`OtpFixture::start_cluster(n)` v1 (3 commits).** New
  `cluster.rs` module: `OtpClusterSpec` builder (size 2..=5,
  prefix, cookie, timeouts, OTP version) + `OtpClusterFixture`
  wrapper owning shared `EpmdGuard` + `Vec<OtpFixture>`. Boot
  sequence: spawn shared EPMD, boot N nodes against it,
  initiator-driven `net_kernel:connect_node/1` from node[0],
  then a full-mesh cross-connect pass (agent chose v1 = full-
  mesh per the design doc's phasing section; my brief had
  suggested hub-and-spoke as the v1 option). Realotp tests
  cover 2-node and 3-node clusters asserting `erlang:nodes/0`
  on each member sees the other N-1. v2 deferrals:
  `from_specs(Vec<OtpNodeSpec>)` per-node-spec form, raising
  the size cap above 5. The original "blocked by
  erly-net-kernel" deferral was invalidated by the prior wave's
  design doc.
- **`erly-cover-blocking` realotp migration (1 commit).** The
  coarse `selected_otp_major() >= 27` heuristic dropped in
  favour of `OtpNodeSpec::with_coverage_support()`. 12 tests
  still passing against mise-pinned OTP 29; 45 lines down to
  5 net.
- **`erly-erldist-tls-blocking` realotp migration (1 commit).**
  Hand-rolled `EpmdGuard::start` + `write_ssl_dist_conf` +
  manual `erl` boot dropped in favour of
  `OtpFixture::start(&OtpNodeSpec::new(...).with_tls(...))`.
  365 lines down to 57 net; the test now lives on the standard
  fixture path.
- **Inbound `DistMessage::Link` to dead local pid (3 commits,
  real bug).** Both `erly-node-blocking` and `erly-node-tokio`
  unconditionally called `link_registry.add(from, to)` on
  inbound LINK, leaving orphan link entries when the local `to`
  pid was dead. OTP-faithful behaviour (verified against
  `dist.c:2244-2271`) is to send `DOP_EXIT { from: dead_local,
  to: remote_linker, reason: noproc }` and record nothing.
  Fix landed on both nodes with per-node unit tests; new
  `docs/by-design.md` entry explains the rationale. Subagent
  argued correctly that the conformance battery is the wrong
  venue for the rule (it's above the substrate seam, not at
  it); per-crate tests are load-bearing.

**Prior wave -- OtpFixture extensions (2026-06).** Three of the
four queued extensions shipped + the fourth (start_cluster)
landed as a design doc:

- **`with_companion_library()` (2 commits).** New
  `OtpNodeSpec::with_companion_library()` builder; at fixture
  start, the harness looks up the OTP-major-matching `.beam`
  from `erly-companion-beams`, writes it to a per-fixture
  `tempfile::TempDir` as `erly_companion.beam`, and adds the
  dir to the boot args via `-pa <path>`. Tempdir held in a
  Drop-ordered fixture field (last-declared, cleans up after
  node death). Unsupported OTP majors surface via
  `fixture_unavailable`. Realotp test calls `code:which/1` and
  asserts a non-`non_existing` charlist reply. Subagent caught
  a brief error (the reply shape is a charlist, not
  `{file, _}`) and corrected it empirically.
- **`with_tls(OtpTlsConfig)` (3 commits).** New `otp_tls`
  module exposes `OtpTlsConfig` (CA + server + client cert/key
  paths, `verify_peer` toggle, `tls_versions` list) and a
  sans-io `render_ssl_dist_conf` that produces the
  `[{client, [...]}, {server, [...]}]` Erlang-term shape OTP's
  `-ssl_dist_optfile` expects. The fixture wiring writes the
  rendered conf to a per-fixture tempdir and threads
  `-proto_dist inet_tls -ssl_dist_optfile <path>` into the
  boot args. Realotp test references the committed
  `erly-erldist-tls-blocking/tests/fixtures/tls/` cert pair via
  a relative path and round-trips an
  `rpc:call(erlang, node, [])`. Added `erly-erldist-tls-blocking`,
  `erly-epmd-blocking`, `rustls`, `rustls-pki-types` as
  dev-deps (harness is layer-excluded so the layer rule does
  not fire).
- **`with_coverage_support()` (2 commits).** New
  `OtpNodeSpec::with_coverage_support()` builder runs a
  short-lived `erl -noshell` probe (no EPMD, no net_kernel) at
  fixture creation that calls `code:coverage_support/0`;
  non-`true` returns `None` (skip-fixture shape). Replaces the
  coarse `selected_otp_major() >= 27` heuristic
  `erly-cover-blocking::tests/realotp.rs` currently uses.
  Subagent verified against OTP source that
  `code:coverage_support/0`'s spec is `boolean()`, not the
  list-of-atoms shape my brief incorrectly stated; corrected
  the probe accordingly.
- **`start_cluster(n)` design doc** (1 commit). 412-line
  markdown sketch covering API shape, EPMD topology (shared
  EPMD on a wrapper `OtpClusterFixture`), boot sequence
  (initiator-driven `connect_node/1` plus full-mesh cross-
  connect), readiness contract, failure modes, hidden-vs-
  visible posture, v1 phasing, and consumer-test prototypes
  across the three named consumer crates. Invalidates the
  prior "blocked by erly-net-kernel" deferral rationale.

**Prior chunks (detail in git log):** Wave A+B+C+D 2026-06
(harness pilot follow-ups, weak-deferral code follow-on across
6 crates, MockAdapter mode 6 / mode 7 deferral, Wave-2 tokio
DoD walks for erldist-tokio / erldist-tls-tokio / rpc-tokio);
tokio sibling-tier readiness fleet (8 capability-tokio
flips); audit-followup waves #1 + #2 (typed-source widening,
Cancelled-tombstone leak removal, ADR 0004 amendment);
external-auditor round 2026-05-29..2026-06-03 (34 findings
across ~26 fix commits).

## Recent discoveries

Routed from the OtpFixture-extensions wave (2026-06):

- **Per-agent-branch + sequential rebase-onto-main works well for
  shared-scope-doc waves.** Four parallel subagents each on their
  own worktree branch produced clean attribution and clean
  rebase-resolution conflicts (mostly textual union of independent
  additions to the same struct / impl block / scope-doc list).
  No commit-message-vs-content mismatches like Wave D's
  shared-worktree dispatch. The cost is the PM-side serial
  rebase + conflict resolution step (~5 minutes per branch with
  ~3 conflict sites each, all union-resolve). Worth the cost when
  agents touch the same handful of files; the parallel-on-shared-
  tree approach is right only when files genuinely don't overlap.
- **Subagent-caught brief errors are signal, not noise.** Two of
  the three implementation agents flagged factual errors in my
  brief: (a) `code:which/1` returns a charlist path, not `{file,
  Path}`; (b) `code:coverage_support/0` returns `boolean()`, not
  the list-of-atoms shape. Both verified against OTP source by
  the agent before adapting. This is the inverse of
  `feedback_verify_reviewer_citations` and the same discipline
  the project's own auditor briefs require. Worth surfacing as
  "good catch" telemetry rather than treating as deviation.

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
