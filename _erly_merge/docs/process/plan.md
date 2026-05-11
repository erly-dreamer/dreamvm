# rizer plan

The rolling-resolution plan. Detail decreases with distance from
*Now*. Past items are pruned; the doc is forward-looking.

Target: <=250 lines. Far-term sections stay short by design --
detail in *Eventually* is a smell. The budget guards against
dumping-ground use; losing genuinely useful detail to make a
number is the wrong trade.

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

## Now

Next chunk is `rizer-edoc` (Phase 8 anticipated;
roadmap narrative at line 580 of `02-roadmap.md`). EDoc
comment parser for Erlang: extracts `%% @doc`,
`%% @spec`, `%% @type`, `%% @param`, `%% @returns`,
`%% @author` tags from Erlang source text and produces
a structured per-function / per-module documentation
value. Reference: `lib/edoc/src/` in OTP.
**Deps:** `rizer-source` (source text + spans),
`rizer-erl-ast` (correlate doc comments with forms) --
both shipped. **Consumer profile:** doc generators,
LSP hover text, doc-completeness linters, code quality
tools.

Picked over remaining phase-8 anticipated items
(`rizer-exdoc` is the Elixir analogue and pairs
naturally as a follow-on once rizer-edoc establishes
the shared shape; `rizer-elixir-ast` is a larger
buildout). Erlang-only at v0.1; Elixir analogue lands
when rizer-edoc's typed shape is settled.

## Last completed

**`rizer-project-lock` shipped (Phase 8 view crate).**
mix.lock and rebar.lock parsers producing a shared
typed `Lockfile` (packages + per-dep `PackageSource`
enum: `Hex` / `Git` / `Unrecognised`). Both surface
syntaxes encode the same pinned-deps information.

Fresh-eyes review surfaced 4 BLOCKERs + 2 POLISH, all
landed: rebar3's git-source `{git, Url, {ref, Sha}}`
3-tuple shape was originally implemented as bare-binary
ref (no real rebar3 output matches that); rebar3 also
writes a beta-format bare-list `[{...}, ...].` (no
`{Vsn, [Deps]}` wrapper) for git-only / path-only
projects, originally rejected with `NotLockfileTuple`;
unused `rizer-symbols` dep dropped per pre-1.0
simplicity; `lib.rs` and scope-doc had `=>` arrow syntax
for mix.lock when the actual format is keyword-list `:`.
See *Recent discoveries* for the durable lesson.

## Up next

The roadmap at-a-glance table at the bottom of `02-roadmap.md`
is the source of truth for shipped / anticipated / candidate.
Per-crate scope and consumer profiles live in
`docs/crates/<name>.md`; do not duplicate the roadmap here.

Currently-active threads worth knowing about beyond the
table:

- **Phase 9.5 sequence.** Nine ADR-0017 BIF-query pairs +
  three lifecycle wrappers shipped. The query pairs:
  `rizer-process-info`, `rizer-system-info`,
  `rizer-app-runtime`, `rizer-pg`, `rizer-global`,
  `rizer-supervisor`, `rizer-net-kernel`,
  `rizer-persistent-term`, `rizer-sys`. The lifecycle
  wrappers: `rizer-trace-live`, `rizer-msacc-live`,
  `rizer-instrument-live`, `rizer-cprof-live`,
  `rizer-eprof-live`, `rizer-fprof-live`. Two deferred BIFs
  carry documented unblock triggers:
  `supervisor:which_child/2` (OTP-28+ only, multi-OTP CI
  graduation under one branch or peer-floor bump under
  another) and `net_kernel:nodes_info/0` (opaque
  OTP-internal `net_address` record). Remaining phase-9.5
  work is parked on explicit triggers: `rizer-anchor`
  (earns its place when a second consumer surfaces beyond
  trace-live -- "one is a costume, two is a primitive"),
  and `rizer-crashdump-trigger` (parked pending design
  conversation about peer crashdump retrieval channel).
  With both blocked on external triggers, the queue
  pivots out of phase 9.5 to phase 2's `rizer-boot-script`
  candidate (in *Now*).
- **Multi-OTP fixture infrastructure** -- shared helpers
  landed; adoption is opt-in per crate via the `--otp <vsn>`
  pattern documented in `docs/stewardship/multi-otp-fixtures.md`.
  CI lane earns its place at second adopter.
- **Serde adoption (ADR 0014).** Pattern landed on
  rizer-symbols and rizer-crashdump. Other candidates
  (rizer-erl-ast, rizer-trace-events, rizer-spec, rizer-fprof,
  rizer-beam-format, rizer-disk-log, rizer-dets,
  rizer-ets-snapshot) ship the optional feature when a
  non-test consumer surfaces. None speculative.

## Eventually

Phases 7-11 of `docs/design/02-roadmap.md`. Detail there, not
here. Pull items into *Now* as they come into view.

## End state

`rizer` is "as far as we want to take it" when the foundations
have proved solid through real use, the applications worth
building exist (cluster explorer, HCR safety, possibly more),
and the maintenance burden is sustainable. There is no formal
finish line; the maintainer declares done. Until then, the loop
runs.

## Open questions

- **First foundation crate to hit 1.0.** All foundation and
  protocol crates now at v0.1 ready. `rizer-etf` is the
  confirmed leading 1.0 candidate: exercised without surface
  gaps across phases 3, 6, and 7. Trigger is a consumer that
  wants the SemVer / Hyrum's Law contract ADR 0007 names; none
  exists yet. Revisit when one appears.
- **`LowLevelInstruction` consolidation.** rizer-relup
  defines a strict-subset enum to type-enforce the relup
  invariant; rizer-appup defines a unified enum carrying
  both high-level and low-level. Reconciliation
  (probably splitting rizer-appup::Instruction into
  HighLevel + LowLevel + a sum) earns its place when
  rizer-hcr-safety confirms which representation
  consumers prefer. Not earned at v0.1.
- **rizer-spec-diff per-position consumer-facing data.** The
  internal classification compares per-position to produce
  the `ParameterNarrowed` verdict, but the consumer-facing
  variant is per-function. Per-position exposure lands when
  `rizer-types` provides typed-lattice support. Details in
  `docs/crates/rizer-spec-diff.md` Deferred section.
- **Enrich `DistEvent::Closed` with a reason payload.** Today
  the variant is payload-free; consumers wanting the
  closure reason (missed-tick / EOF / I/O error / decode
  failure) call `Adapter::poll` again and inspect the
  canonical `Err(...)`. Adding `Closed { reason:
  ClosedReason }` lets consumers get the reason at event-
  emission time without the second-poll round trip. Mild
  naming-clash risk with the existing handshake-tier
  `CloseReason`; pick distinct names in docs. Earns its
  place when a consumer wants the reason for logging or
  retry-policy decisions without paying the extra poll.
  Touches rizer-erldist, rizer-erldist-blocking,
  rizer-rpc, rizer-otp-harness mock, rizer-explorer
  testing, plus the 8 phase-9.5 live wrappers' `NodeDown`
  variants if they want to surface the reason in turn.

- **Consolidate `DistBlockingError` post-handshake channel-
  down variants.** `PeerNotResponding`, `Read{UnexpectedEof}`,
  `Read{other}`, `Write{io_error}`, `DecodeAfterHandshake`,
  and `Closed` all signal "channel is no longer usable" with
  different operational reasons. After the `DistEvent::Closed`
  wiring, the consumer-facing signal is uniformly the event;
  the Err variants are second-poll fallbacks preserving
  forensic detail. A `Closed { reason: ClosedReason }`
  consolidated variant could collapse the post-handshake
  ones while preserving the discrimination. ADR-tier API
  change (touches all consumers that match specific
  variants -- the `dead_peer_detection` test, anyone
  downcasting an `XLiveError::Adapter(Box<_>)` inner). Earns
  its place when a consumer pattern surfaces that matches
  on specific channel-down variants frequently enough that
  the variant-count surface is friction.


- **`OtpFixture` boot race for application-controller state.**
  The harness's EPMD readiness probe confirms net_kernel is
  listening, but the application_controller's "running" set
  is populated slightly later. `rizer-app-runtime`'s realotp
  test has a polling helper (`wait_for_kernel_and_stdlib`)
  built on top of the new `poll_until`; lift to a generic
  `OtpFixture::wait_for_applications(&[atom,...])` on the
  second crate that hits the application_controller running-
  set race specifically -- not a generic "next realotp
  consumer" trigger. The race is app-controller-specific;
  unrelated harness flakes do not count.

- **`which_child/2` deferral has two unblock triggers.**
  Either (a) the supported peer-OTP floor moves from 26+ to
  28+, or (b) the multi-OTP fixture CI lane graduates to
  mandatory. `rizer-supervisor` is the first phase-9.5 crate
  with a peer-version-absent BIF, so it is itself the natural
  graduation trigger for the multi-OTP CI lane under (b);
  under (a) the deferral unblocks without infrastructure
  work. Detail in `docs/crates/rizer-supervisor.md` Deferred
  + Open questions.

- **`rizer-logger-events` shape.** Candidate phase-9 crate
  for parsing OTP `logger` event maps + SASL crash / progress
  / error reports + legacy `error_logger` formats. Real gap
  -- tool builders writing log shippers, alerting systems,
  and post-mortem analyzers roll their own today. The shape
  question: just the event-shape parsers (sans-io foundation;
  in scope), or a streaming-ingestion abstraction layered
  on top (out of scope -- consumer choice). Lean parsers-
  only at v0.1; ingestion belongs to a future consumer crate.
  Earns its place when the boundary is settled; add to
  roadmap at-a-glance as `candidate` once the scope is named.

Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.

## Recent discoveries

(empty -- the rizer-project-lock review findings (4
BLOCKERs + 2 POLISH) all landed in the consolidated fix
sweep. Two findings worth promoting to project-wide
practice: (1) **fabricated test inputs are a real risk
for format crates** -- the git-format bug shipped because
the unit test used a bare-binary ref that no real rebar3
output contains; pulling a real-instance fixture into the
unit tests (not just the realfixture corpus) catches this
class of bug; (2) **rebar3 writes two top-level lock
formats** -- versioned `{Vsn, [Deps]}` and beta bare-list
`[{...}, ...]`. Both surface in the wild; v0.1 supports
both. The lesson generalises to any format-crate buildout
where the OTP / ecosystem source has multiple legal output
shapes -- enumerate them up front via real samples, not
specification reading alone.)
