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
- Per-crate detail belongs in `docs/crates/<name>.md`; this doc
  names work-units and cross-references the scope docs.

## Now

**Pool connection-liveness + drive-loop follow-ups (Tier 1/2).** The
reliability sweep (see *Last completed*) surfaced four follow-ups that the
cover-live stall fix and the rizer-rpc identity fix only addressed at the
single point of pain. Doing them properly so the next pool consumer does not
re-trip the same rakes:

1. **Reusable connect-and-verify for pool connectors.** The cover connector
   now `health_check`s before returning, but `Pool` only *documents* that
   contract. Add an opt-in liveness-probe hook on `Pool<A>` (parallel to the
   connector; the sans-io `Adapter` trait cannot health-check generically, so
   the consumer supplies the probe over the concrete `A`) and run it after a
   successful connect, routing a failed probe through the reconnect path.
2. **Align `driver::health_check` identity** with the rizer-rpc fix -- it
   still synthesises a fixed `<node.0.0>` from-pid. Fidelity, not correctness;
   the probe is now hot (every pooled connect calls it).
3. **Pool mid-session liveness probe** (opt-in interval) reusing item 1's
   hook, so a silently-hung peer is detected before net_ticktime (~60s)
   without lowering net_ticktime (a proven regression). Off by default.
4. **Consolidate the ~14 duplicated blocking `drive_pending` loops** into a
   focused crate; each `-live` crate maps a generic outcome to its own error.
   Heaviest item; new crate + scope doc; leave anchor's orphan-aware variant.

DoD: items 1-3 land with unit + cover-cluster coverage and scope-doc updates;
item 4 is behavior-preserving across every `-live` + cover + anchor test.

## Last completed

**Real-OTP test-suite reliability + identity-fidelity sweep.** Resolved every
flaky/slow `#[ignore]` in the suite to root cause (not symptom workaround),
and closed two modelling shortcuts that the maintainer's "behave like a real
node" bar will not tolerate:

- **eprof flake** (`manual_named_profiling_observes_workload`,
  `NothingToAnalyze`): not a quiet window -- the workload generator's fresh
  Rust-side dist connection got clean-closed by the just-booted peer's
  net_kernel early-life setup (~15%), killing the generator before the
  profiling window opened. Fixed by driving the workload peer-side via the
  boot `-eval`. Surfaced + fixed a real harness bug:
  `OtpFixture::wait_for_registered_name` returned `false` on the first
  `undefined` instead of waiting through it.
- **explorer verb-walk flake**: misdiagnosed as readiness-gating; real causes
  were same-local-node-name reconnects across 17 in-process subcommands
  (net_kernel teardown race) + a ~5% post-handshake transient. Fixed
  test-side (unique `--name` per connecting invocation + transient-retry).
- **rizer-rpc identity shortcut**: each `Rpc` synthesised an identical
  `<node.0.0>` self-pid and a reset reference counter -- collisions across
  pooled per-peer `Rpc`s. Now each claims a unique incarnation slice (unique
  `self_pid`, non-colliding reference namespace), matching OTP per-incarnation
  uniqueness.
- **cover-live cluster 60-120s stall**: root-caused against OTP `net_kernel`
  `accept_pending` -- a reconnect under a node name the peer still held landed
  in `up_pending` limbo (handshake OK, never serviced/ticked) until the peer's
  own net_ticktime evicted the stale entry; the pool marked that
  dead-on-arrival connection `Up`. Fixed: connector `health_check`s before
  returning. Four cluster tests un-`#[ignore]`d (suite 8/8, ~20-25s).
- **`-live` slow timeout tests**: the 11 BIF `-live` wrappers gained a
  configurable per-call RPC timeout (`set_rpc_timeout`, default 5s), so the
  `rpc_timeout_surfaces_on_no_reply` tests run by default (~0.05s).

Net: the only `#[ignore]`s left are the two crashdump `gen_digest` fixture
*generators* (correctly gated -- running them in CI overwrites committed
fixtures). The follow-ups this sweep surfaced are the *Now* item.

## Up next

**Genuinely deferred wishlist follow-ups.** Two items earn
their own consumer-driven triggers:

- **Anchor-backed safe-destructive-verb wrapper.** The
  destructive verbs (`suspend`, `terminate_child`, `purge`)
  have no built-in dead-man's-switch -- if the caller dies
  the peer stays in the half-mutated state. The `rizer-anchor`
  linked-anchor pattern is the missing piece; candidate scope
  on `rizer-anchor` or as a sibling crate.
- **`supervisor:start_child/2`.** The one un-shipped
  supervisor mutating verb. Trigger: typed `ChildSpec`
  decoding earns its place (a consumer profile that
  pattern-matches spec fields rather than passing raw `Term`).

(The previous "eprof/fprof test re-enable" entry is closed
-- the `set_default_gleader` fix re-enabled all four tests
this loop. See *Last completed*.)

### Other active threads (parked behind the buildout)

- **Phase 9.5 sequence.** Nine ADR-0017 BIF-query pairs +
  three lifecycle wrappers shipped. Two BIFs deferred with
  documented unblock triggers (`supervisor:which_child/2` --
  OTP-28+ only; `net_kernel:nodes_info/0` -- opaque internal
  record). `rizer-crashdump-trigger` parked on peer-crashdump-
  channel design conversation.
- **Multi-OTP fixture infrastructure + CI matrix.** Shared
  helpers landed; adoption opt-in per crate via `--otp <vsn>`
  pattern in `docs/stewardship/multi-otp-fixtures.md`. Drift
  findings accumulated across edoc, behaviours, supervisor,
  exdoc. The deferred multi-version CI matrix (needs
  `.github/workflows/matrix.yml`, a `just preflight-matrix`
  recipe, a per-version `oracles/fixture-compile/` oracle) is
  likely to be promoted by the foundation buildout itself.
- **Serde adoption (ADR 0014).** Shipped on rizer-symbols,
  rizer-crashdump, rizer-etf, rizer-trace-events, plus
  fprof's siblings. Remaining candidates wait for a non-test
  consumer.
- **`rizer-project-probe/gleam_demo` third-party drift.**
  Committed `build/packages/glisten` uses `list.range/2`
  which no longer exists in `gleam_stdlib`; filtered out by
  `check-fixtures-compile` today. Needs an upstream-version-
  pinned regeneration pass eventually. Not blocking.

## Recent discoveries

(empty)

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

- **First foundation crate to hit 1.0.** `rizer-etf` is the
  confirmed leading candidate (exercised without surface gaps
  across phases 3, 6, and 7). Trigger: a consumer that wants
  the SemVer / Hyrum's Law contract ADR 0007 names. Revisit
  when one appears.
- **Foundation-buildout open questions.** `rizer-dist-pool`
  parallel fan-out trigger (which workload makes the benchmark
  fair) remains the only load-bearing one. `rizer-node` Mode C
  concurrency is resolved per ADR 0023 (consumer-controlled
  deferred replies; rizer-node owns no executor). `rizer_companion`
  deployment is resolved: bundled `.beam` matrix per peer-OTP
  major via `rizer-companion-beams`, with rebar3 / mix.exs `.erl`
  publication for consumers who want the source path.
- **`LowLevelInstruction` consolidation.** rizer-relup defines
  a strict-subset enum; rizer-appup defines a unified enum.
  Reconciliation earns its place when rizer-hcr-safety confirms
  which representation consumers prefer.
- **`DistEvent::Closed` reason payload + post-handshake error
  consolidation.** Today `Closed` is payload-free; consumers
  call `Adapter::poll` again to get the reason. A
  `Closed { reason: ClosedReason }` variant would surface the
  reason at event-emission time AND collapse the per-shape
  `DistBlockingError` post-handshake variants. ADR-tier API
  change; earns its place when a consumer pattern surfaces
  that matches on specific channel-down variants frequently
  enough that variant-count surface is friction. Touches
  rizer-erldist, rizer-erldist-blocking, rizer-rpc, harness
  mock, plus phase-9.5 live wrappers' `NodeDown` variants.
  Third data point landed with the anchor buildout:
  `drive_install_pending` silently discards the adapter `Err`
  into `OrphanedInstall { DisconnectFired }` because there is
  no typed-source slot to carry it.
- **rizer-spec-diff per-position consumer-facing data.** Lands
  when `rizer-types` provides typed-lattice support. Detail in
  `docs/crates/rizer-spec-diff.md`.
- **`rizer-logger-events` shape.** Candidate phase-9 crate for
  parsing OTP `logger` event maps + SASL reports + legacy
  `error_logger` formats. Earns its place when the boundary is
  settled; add to roadmap once the scope is named.
- **erldist oracle residual variance in 4 scenarios.** The four
  non-deterministic oracle scenarios are a known deferred item.
  Detail in `docs/crates/rizer-erldist.md` Open Q8 and
  `crates/xtask/src/oracle/erldist_canon.rs`.
Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.
