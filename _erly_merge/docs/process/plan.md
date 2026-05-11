# rizer plan

The rolling-resolution plan. Detail decreases with distance from
*Now*. Past items are pruned; the doc is forward-looking.

Target: <=250 lines. Far-term sections stay short by design --
detail in *Eventually* is a smell. The budget guards against
dumping-ground use; losing genuinely useful detail to make a
number is the wrong trade.

See `loop.md` for how to update this file.

## Update protocol

- Work moves *out* of *Now* when complete (deleted, not struck
  through).
- Items move *into* *Now* from *Up next* when work begins.
- *Recent discoveries* gets distilled and emptied at each loop
  step. A non-empty discoveries section after a commit means the
  loop was not followed.
- *Eventually* mostly points at the roadmap; do not duplicate
  the roadmap here.

## Now

**Five phase-9.5 BIF-wrapper pairs shipped** (`rizer-pg`,
`rizer-global`, `rizer-supervisor`, `rizer-net-kernel`,
`rizer-persistent-term`). All follow the post-consolidation
ADR-0017 template. Remaining phase-9.5 work: the
`-{c,e,f}prof-live` trigger-and-collect crates and
`rizer-crashdump-trigger`.

The most recent additions:

- **`rizer-net-kernel` + `-live`**: four query BIFs scoped,
  three included (`nodename/0`, `get_state/0`,
  `get_net_ticktime/0`). `nodes_info/0` deferred because each
  entry carries an OTP-internal `net_address` record whose
  `address` field is explicitly opaque per
  `~/github/erlang/otp/lib/kernel/include/net_address.hrl` --
  decoding without committed fixtures would be fabrication.
- **`rizer-persistent-term` + `-live`**: four read-only BIFs
  (`get/0`, `get/1`, `get/2`, `info/0`). `get/1`'s key-absent
  path is the BIF raising `error:badarg`, which `rpc:call/4`
  delivers as `{badrpc, {'EXIT', {badarg, Stacktrace}}}` --
  the codec recognises that exact three-level shape and maps
  to `Ok(None)`; any other reply term passes through as
  `Ok(Some(value))`. Channel-down conditions surface earlier
  via `Status::Unknown` -> `NodeDown` and never reach this
  decoder.

Earlier shipped pairs and the cross-cutting infrastructure
sweep that preceded them:

- **Peer-drop signaling end-to-end wired**: added
  `DistEvent::Closed` to `rizer-erldist`; `DistConnection::poll`
  emits it once at every peer-drop / channel-fault detection
  site; `Rpc::on_event` handles `Closed` by calling
  `on_disconnect` internally. The 8 phase-9.5 `drive_pending`
  loops' existing `Status::Unknown -> NodeDown` arms are now
  reachable for free; each crate gets a `MockAdapter::
  dropping_after_send`-driven routing test. The investigation
  caught what looked like dead code (`Rpc::on_disconnect` + the
  `NodeDown` variants) but turned out to be intentional-but-
  unwired -- a documented contract whose adapter side was
  never built.
- **`Adapter` trait consolidated to the sans-io tier**: the
  trait now lives in `rizer-erldist` (was duplicated between
  `rizer-erldist-blocking` and `rizer-cluster`). Cluster's
  `blocking` feature retired; one canonical trait, one mock
  family (`rizer_otp_harness::mock::MockAdapter`). ADR 0017
  amended.
- **`MockAdapter` refactored to a `Mode` enum**: three behaviour
  modes (`Replies`, `Failing`, `DroppingAfterSend`) now carry
  inline state instead of growing the struct field count.
- **Audit for documented-but-unwired contracts**: found two
  beyond the peer-drop case. `MsaccLiveError::NotAvailable`
  deleted (speculative variant explicitly marked "reserved for
  future"); `rizer-project::Project.deps` always-empty field
  captured in that crate's scope-doc Open questions.
- `OtpFixture::poll_until` + `PollStep` hoisted to
  `rizer-otp-harness`; pg-live + global-live realotp tests use
  it. `docs/upstream-issues.md` register started with the OTP
  `pg` non-empty-groups-invariant finding. Dead `rizer-erldist`
  deps dropped from the three shipped-earlier codec
  Cargo.tomls.

Per-crate detail (scope docs, OTP coverage, review findings)
lives in scope docs and `git log`; this section is intentionally
narrative-only.

## Up next

The roadmap at-a-glance table at the bottom of `02-roadmap.md`
is the source of truth for shipped / anticipated / candidate.
Per-crate scope and consumer profiles live in
`docs/crates/<name>.md`; do not duplicate the roadmap here.

Currently-active threads worth knowing about beyond the
table:

- **Phase 9.5 sequence.** Seven ADR-0017 BIF-query pairs
  shipped (`rizer-process-info`, `rizer-system-info`,
  `rizer-app-runtime`, `rizer-pg`, `rizer-global`,
  `rizer-supervisor`, `rizer-net-kernel`,
  `rizer-persistent-term`). Two deferred BIFs carry
  documented unblock triggers: `supervisor:which_child/2`
  (OTP-28+ only, multi-OTP CI graduation under one branch
  or peer-floor bump under another) and
  `net_kernel:nodes_info/0` (opaque OTP-internal
  `net_address` record). Remaining: the
  `-{c,e,f}prof-live` trigger-and-collect crates and
  `rizer-crashdump-trigger` round out the phase.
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

Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.

## Recent discoveries

(empty -- review findings for the rizer-net-kernel and
rizer-persistent-term pairs were routed into review-fix
commits; the canonical-`TermDescription` drift was fixed in
both crates as part of those fixes.)
