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

**`rizer-pg` + `rizer-pg-live` and `rizer-global` +
`rizer-global-live` shipped, plus a cross-cutting harness +
peer-drop-signaling sweep.** Two phase-9.5 BIF-wrapper pairs
under the post-consolidation ADR-0017 shape; the template the
remaining pairs follow. Same-session sweep landed:

- `OtpFixture::poll_until` + `PollStep` in `rizer-otp-harness`;
  pg-live + global-live realotp tests use it.
- **Peer-drop signaling end-to-end wired.** Investigation
  surfaced that `Rpc::on_disconnect` + the `Status::Unknown ->
  NodeDown` arms in the 8 phase-9.5 `drive_pending` loops were
  intentional-but-unwired -- nothing bridged adapter-detected
  closure into `Rpc::on_disconnect`. New wiring: added
  `DistEvent::Closed` to `rizer-erldist`; `DistConnection::poll`
  emits it once at every peer-drop detection site (missed-tick,
  EOF, read error, write error, post-handshake decode error)
  before returning the canonical `Err`; `Rpc::on_event` handles
  `Closed` by calling `on_disconnect` internally. The 8 live
  wrappers' existing `Status::Unknown -> NodeDown` arms are now
  reachable for free -- no per-crate `drive_pending` change.
  `MockAdapter::dropping_after_send` lets each crate exercise
  the routing with one ~6-LOC test.
- Cleaned up dead `rizer-erldist` deps in the three
  shipped-earlier codec Cargo.tomls (`rizer-app-runtime`,
  `rizer-process-info`, `rizer-system-info`).
- Started `docs/upstream-issues.md` register with the OTP `pg`
  non-empty-groups-invariant finding.

See *Up next* for the next pair.

Recently shipped:

- **`rizer-global` + `rizer-global-live`.** Sans-io codec at
  layer 4 + live client at layer 5, wrapping the query-only
  surface of OTP `global`: `registered_names/0`,
  `whereis_name/1`. Names are arbitrary `Term` per OTP's
  `Name :: term()`. Two-variant codec error (`UnexpectedReply`
  carrying the full term, `RpcEncode`); six-variant live
  error. Realotp boots a long-lived globally-registered
  process via `-eval` and exercises both BIFs end-to-end.
  Out-of-scope: mutating ops (`register_name`,
  `unregister_name`, `re_register_name`, external variants),
  locking primitives (`set_lock`, `del_lock`, `trans`),
  side-effectful `send/2`, lifecycle / cluster-coordination
  (`sync`, `disconnect`, start/stop), conflict-resolution
  callbacks, private `info/0`, sibling modules
  (`global_group`, `global_search`).

  Initial implementation included a speculative `DecodePid`
  variant + `TermDescription` carrying a typed shape
  descriptor "for type-system honesty against future OTP
  envelope drift". That is precisely the dead-variant smell
  the simplicity discipline forbids pre-1.0; the OTP wire
  shape's `pid()` and `undefined` arms are already handled
  explicitly, and anything else is `UnexpectedReply` with
  the full term attached. The variant + its scaffolding were
  deleted before ship; scope docs record the rationale.

- **`rizer-pg` + `rizer-pg-live`.** Sans-io codec at layer 4
  + live client at layer 5, wrapping the query-only surface
  of OTP `pg`: `which_groups/1`, `get_members/2`,
  `get_local_members/2`. Groups are arbitrary `Term` per
  OTP's `group() :: term()`. Default scope atom `pg` exposed
  via `default_scope()` so consumers do not type the literal.

  Review found two BLOCKERs caught pre-commit: a dead
  `rizer-erldist` dep in the sans-io crate (template-copy
  artefact), and a `which_groups` "OTP-side non-empty
  invariant" claim that overstates reality -- the non-empty
  guarantee holds for local-side updates only; multi-node
  cluster paths can leave transient empty-membership rows.
  Both fixed; the decoder's pass-through stance was already
  correct so no implementation change.

Older entries pruned. Detail in scope docs and `git log`.

## Up next

The roadmap at-a-glance table at the bottom of `02-roadmap.md`
is the source of truth for shipped / anticipated / candidate.
Per-crate scope and consumer profiles live in
`docs/crates/<name>.md`; do not duplicate the roadmap here.

Currently-active threads worth knowing about beyond the
table:

- **Phase 9.5 sequence.** `rizer-supervisor` is the next pair
  up -- `supervisor:which_children/1`, `count_children/1`,
  `get_childspec/2` under the ADR-0017 codec + `-live` shape.
  `which_child/2` is **OTP-28+** (our supported range is
  26+); first time a phase-9.5 BIF is genuinely absent on
  older peers rather than just returning a different shape.
  Likely defer `which_child/2` from v0.1 and document the
  OTP-version asymmetry, or graduate the multi-OTP fixture
  CI lane to mandatory for this pair. PM judgment call when
  starting the crate. Recursive supervision-tree walks
  (`which_children` traversal) are live-tier composition --
  out of scope for the v0.1 codec; design only when a
  consumer profile surfaces. Remaining runtime-only queries
  follow: rizer-net-kernel, rizer-persistent-term. The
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
- **`lifecycle.rs` / `reply_unwrapping.rs` happy-path
  overlap.** Across the phase-9.5 live crates, the lifecycle
  suite tests `decodes_cleanly` shapes for each BIF that the
  reply_unwrapping suite also covers. The distinction
  (lifecycle = full send-then-decode path, reply_unwrapping
  = decode-side) is defensible but the duplication creates
  noise. A one-line comment in each lifecycle test
  explaining the lifecycle-coverage angle would close it; or
  trim the overlap. Not urgent.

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

Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.

## Recent discoveries

(empty -- the peer-drop signaling investigation surfaced a
real wiring gap, not a dead-code smell; finishing it in this
session is captured under *Now*. The remaining follow-on
item (lifecycle / reply_unwrapping happy-path overlap) stays
in *Open questions* as low-priority cleanup.)
