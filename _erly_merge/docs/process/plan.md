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

**Cluster consolidation complete; ADR 0017 splits complete.**
Next up: `rizer-pg` (first new BIF-wrapper pair under the
post-ADR-0017 shape) and the rest of the phase-9.5 sequence.

This session shipped eight commits closing the cluster
consolidation: ADR 0017 (`05b9103`), the three retroactive
splits (`ba3549b`, `4e6eab5`, `15030d1`), the roadmap status
flip (`8b7e164`), and the three cluster delegation chunks
(`9f3031d`, `3fede30`, `e121001`). The architecture now has
clean sans-io codec + live-client pairs for the three
phase-9.5 BIF wrappers; `rizer-cluster` consumes the sans-io
codecs by construction (no feature flag); `rizer-explorer`
migrated to the wider canonical types.

Open follow-ups (deferred with explicit triggers; each named
in the relevant scope-doc Open questions):

- **Re-home decoder unit tests into codec crates.** Per ADR
  0017's Test allocation section, the per-term decoder unit
  tests in `rizer-{app-runtime,process-info,system-info}-live::
  tests::decoding` ideally call `parse_*_reply` directly in
  the codec crate's `tests/decoding.rs`. The current
  mock-driven shape works; the re-home is deferred until a
  third codec consumer surfaces.
- **`TermDescription` list / map / binary length recovery.**
  Cluster scope-doc OQ 6. The mapping fns from codec errors
  to `ReplyParseError` flatten lengths to 0; "list(0)" in an
  error message currently means "unknown length" via that
  path. Lift to optional counts when a debugger trips on it.

Recently shipped:

- **`rizer-otp-harness` mock module + `expected_otp_release`
  helper.** Six phase-9.5 crates each duplicated ~270 LOC of
  `RecordingAdapter` / `extract_alias` /
  `build_live_with_replies` scaffolding. Lifted as
  `rizer_otp_harness::mock::MockAdapter` (impl
  `rizer_erldist_blocking::Adapter`) plus `extract_alias`,
  `mock_local_caller`, `mock_rpc`, `mock_peer_info`,
  `atom`, `atom_term`. Behind the `mock` cargo feature so
  realotp-only consumers (rizer-cluster) keep a lean dev-dep
  graph. Hardcoded `"28"` OTP-release literal lifted to
  `EXPECTED_OTP_RELEASE` constant +
  `expected_otp_release()` accessor. Net ~-825 LOC across
  the workspace. Two adapter shapes intentionally stayed
  local (rizer-trace-live's fire-and-forget Drop-cleanup
  adapter; rizer-{process,system}-info's send-failure
  ReplyAdapter); when a third consumer needs a failing
  adapter, add `MockAdapter::failing()` to the harness.

- **Cluster consolidation, end to end.** Three chunks of
  cluster delegation against the post-ADR-0017 codec shape:
  `cluster::app` → `rizer-app-runtime`,
  `cluster::process` → `rizer-process-info`,
  `cluster::system` → `rizer-system-info`. The non-overlapping
  verbs (`supervision_tree`, `application_master`, `list`,
  `registered`, `whereis`, `is_alive`, `nodes`) stay
  cluster-local. `rizer-explorer` migrated to the wider
  canonical types (`LinkTarget`, `MonitorTarget`, `MonitorBy`,
  `GarbageCollection`, the 10-variant `SystemInfoValue`, etc.).
  `Session::process_info` returns `Option<ProcessInfo>` now --
  dead-process detection is type-honest. Pre-consolidation
  decode_string's strict-Latin-1 restriction was a latent bug
  per Erlang `string() :: [char()]`; the wider Unicode shape
  ships with the consolidation.

- **ADR 0017: phase-9.5 BIF-wrapper sans-io / -live split.**
  Each BIF-query wrapper splits into a sans-io codec at
  layer 4 + a `-live` client at layer 5. Pattern mirrors the
  existing `rizer-erldist` / `rizer-erldist-blocking` split.
  Retroactive splits done: `rizer-app-runtime`,
  `rizer-process-info`, `rizer-system-info`. Future
  phase-9.5 wrappers (`rizer-pg`, `rizer-global`,
  `rizer-net-kernel`, `rizer-supervisor`,
  `rizer-persistent-term`) land in the pair shape from day
  one. `_internals` doc-hidden modules retired; encoders +
  decoders are first-class public API. Test allocation
  follows the codec-vs-live boundary, with decoder-test
  re-home deferred per ADR 0017 §Test allocation.

- **Adapter trait hoist to `rizer-erldist-blocking`.** The
  blocking control-plane `Adapter` trait was redefined byte-
  for-byte in six phase-9.5 crates. Moved to
  `rizer-erldist-blocking`; consumers `pub use` it. Public
  API unchanged.

Older entries pruned. Detail in scope docs and `git log`.

## Up next

The roadmap at-a-glance table at the bottom of `02-roadmap.md`
is the source of truth for shipped / anticipated / candidate.
Per-crate scope and consumer profiles live in
`docs/crates/<name>.md`; do not duplicate the roadmap here.

Currently-active threads worth knowing about beyond the
table:

- **Phase 9.5 sequence.** After cluster consolidation
  lands, `rizer-pg` is the next item up -- first consumer
  of the shared `mock` module. The remaining runtime-only
  queries follow: rizer-global, rizer-net-kernel,
  rizer-supervisor, rizer-persistent-term. The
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
- **`OtpFixture` boot race for application-controller state.**
  The harness's EPMD readiness probe confirms net_kernel is
  listening, but the application_controller's "running" set
  is populated slightly later. `rizer-app-runtime`'s realotp
  test added a polling helper (`wait_for_kernel_and_stdlib`)
  to close the window. Lift to
  `OtpFixture::wait_for_applications(&[atom,...])` on the
  second crate that hits the application_controller running-
  set race specifically -- not a generic "fourth realotp
  consumer" trigger. The race is app-controller-specific;
  unrelated harness flakes do not count.

Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.

## Recent discoveries

(empty -- decode_string Latin-1 vs Unicode codepoint
divergence routed to cluster::app consolidation commit
message as a behavioral upgrade.)
