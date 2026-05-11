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

Next chunk is `rizer-behaviours` (Phase 8 anticipated;
roadmap narrative at line 560 of `02-roadmap.md`). OTP
standard behaviour analysis: given a module's abstract
forms (from `rizer-erl-ast`), identify which behaviour it
declares (gen_server / gen_statem / gen_event /
supervisor / application), then validate the
implementation against the canonical callback surface --
all required callbacks present, arities correct, optional
callbacks identified. Reference: the `-callback`
attributes on each behaviour module in OTP stdlib.
**Deps:** `rizer-erl-ast`, `rizer-spec` (both shipped).
**Consumer profile:** linters, doc generators that show
callback coverage, `rizer-hcr-safety` (knows whether a
`code_change` callback is present).

Picked over the two remaining phase-9.5 candidates
(`rizer-anchor`, `rizer-crashdump-trigger`, both blocked
on triggers) and over the multi-week `rizer-beam-disasm`
chunk. Phase 8 work earns its turn now -- analysis
foundations consume the format readers we just rounded
out with `rizer-boot-script`.

## Last completed

**`rizer-boot-script` shipped (Phase 2 foundation crate).**
Typed reader for `.boot` files: ETF-encoded
`{script, {Name, Vsn}, Instructions}` with seven
instruction variants matching `init.erl::eval_script/2`'s
closed set (preLoaded / progress / path / primLoad /
kernel_load_completed / kernelProcess / apply). Two
entry-point pairs (`parse_bytes` + `from_term` for input,
`encode_bytes` + `to_term` for output) plus a typed
`BootScriptError` and a closed `Instruction` enum.
Real-fixture corpus: two committed OTP bootstrap `.boot`
files (`start.boot`, `no_dot_erlang.boot`) -- the third
candidate (`start_clean.boot`) turned out byte-identical
to `start.boot` at OTP 29 (Makefile install-time rename
of the same `start_clean.rel.src` source), surfaced by
the fresh-eyes review and dropped from the corpus.
Review also caught a dead `BadAtom` error variant
(unreachable; deleted per pre-1.0 simplicity discipline)
and a silent-truncation trap in a test helper. Pairs
with the release toolkit (`rizer-release`, `rizer-relup`,
`rizer-appup` generate; this reads).

Drive-by during status flip: `rizer-crashdump-resolver`
at-a-glance row was stale (`candidate`); flipped to
`ready (v0.1)` to match the scope doc and narrative.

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

(empty -- the rizer-boot-script review findings
(3 BLOCKERs + 1 POLISH) all landed in the consolidated
fix sweep. The byte-identity of `start.boot` and
`start_clean.boot` at OTP 29 is now documented in the
rizer-boot-script scope doc's real-fixture-corpus bullet
with the OTP Makefile root cause; "two fixtures, not
three" is the v0.1 baseline, with a third constructed
fixture earning its place when a tool builder surfaces
the need.)
