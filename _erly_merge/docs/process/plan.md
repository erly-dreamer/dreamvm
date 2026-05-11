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

Next chunk candidate is `rizer-exdoc` (Phase 8
anticipated; the Elixir analogue of rizer-edoc, just
shipped). Same shape: scan `@doc` / `@moduledoc` /
`@typedoc` / `@spec` module-attribute calls in Elixir
source via tree-sitter-elixir; produce a typed
`DocSections` value mirroring rizer-edoc's surface.
**Deps:** `rizer-source` (Elixir tree-sitter walking).
**Consumer profile:** Elixir doc generators, LSP hover,
doc-completeness linters.

Alternative candidates if exdoc's shape question (do
the typed-output shapes line up with rizer-edoc's, or
do they need their own?) needs more design first:
`rizer-elixir-ast` (larger buildout; quoted-AST
representation paralleling rizer-erl-ast), or one of
the parked phase-9.5 items if their unblock triggers
have fired.

## Last completed

**`rizer-edoc` shipped (Phase 8 scanner crate).**
Legacy EDoc tag scanner: walks `%%` comment blocks,
typed `DocSections` with each tag's `TagName` (closed
22-variant enum + `Unknown`; aliases `return`/`TODO`
normalised) + raw body + source line.
`extract_docs(&str) -> DocSections` is total. Std-only
public surface after the fix sweep dropped two phantom
deps. Fresh-eyes review caught 2 BLOCKERs + 4 POLISH:
phantom deps; bare `TODO:` shorthand missing (real
OTP behaviour per `edoc_tags.erl` line 142); scope-doc
numbering / heading; vacuous fixture loops; misleading
fixture header. Implementer-caught bonus during fix
sweep: greedy whitespace strip after tag separator
(matching OTP's `scan_tag_lines/7`).

## Up next

The roadmap at-a-glance table at the bottom of `02-roadmap.md`
is the source of truth for shipped / anticipated / candidate.
Per-crate scope and consumer profiles live in
`docs/crates/<name>.md`; do not duplicate the roadmap here.

Currently-active threads worth knowing about beyond the
table:

- **Phase 9.5 sequence.** Nine ADR-0017 BIF-query pairs
  + three lifecycle wrappers shipped (see at-a-glance
  for the full list). Two BIFs deferred with documented
  unblock triggers (`supervisor:which_child/2` -- OTP-28+
  only; `net_kernel:nodes_info/0` -- opaque internal
  record). Remaining phase-9.5 crates parked on explicit
  triggers: `rizer-anchor` (second-consumer rule);
  `rizer-crashdump-trigger` (peer-crashdump-channel
  design conversation). Both still parked; chunks have
  pivoted into phase 2 / phase 8 (boot-script,
  behaviours, project-lock, edoc all shipped).
- **Multi-OTP fixture infrastructure** -- shared helpers
  landed; adoption is opt-in per crate via the `--otp <vsn>`
  pattern documented in `docs/stewardship/multi-otp-fixtures.md`.
  CI lane earns its place at second adopter. *Trigger
  pressure:* three drift findings accumulated in recent
  chunks -- rizer-edoc (OTP-27 `-doc` migration emptied
  realfixtures), rizer-behaviours (OTP-28 `fun Mod:F/A` in
  real `gen_server.erl`; resolved via `rizer-erl-ast` Q11
  fix), and the standing rizer-supervisor `which_child/2`
  deferral (OTP-28+). When a third concrete adopter or a
  real consumer surfaces, lift CI-lane work into *Now*.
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

(empty -- the post-edoc work cleared:

- Knockout sweep (pkg_hash parsing in rizer-project-lock;
  hand-rolled comprehensive_edoc.erl replacing the
  external recon dep; `cargo xtask check-roadmap-status`
  mechanical gate; cached-sync OTP-fixture infrastructure;
  `rizer-erl-ast::Expr::LocalFun` widening + rizer-
  behaviours fixture cleanup) -- all landed.

- Receive-trace footgun investigation: confirmed OTP's
  after-N timeout-branch emits identical `'receive'` events
  to real `timeout` consumption (since OTP 21, not a 28
  regression). Absorbed into the foundation:
  `rizer-trace-events::ReceiveMessage` is now a typed
  3-variant enum (`Consumed` / `TimeoutBranch` /
  `UndiscriminatedTimeoutAtom`); `rizer-trace-live`
  auto-installs a bind-Node match spec when the `'receive'`
  flag is enabled so the decoder classifies on
  `Node == clock_service AND Msg == atom("timeout")`.
  100% precise when our match-spec is installed, explicit
  ambiguity preserved by type otherwise. No "likely"
  anywhere in the public surface.

- Two new project-wide collection docs landed:
  `docs/upstream-issues.md` (outward-facing -- things to
  file with upstream) gained the receive-trace entry;
  `docs/upstream-footguns.md` (new; inward-facing audit
  checklist) seeded with 11 entries from this development
  arc. AGENTS.md and ecosystem-citizenship.md cross-
  reference both.)
