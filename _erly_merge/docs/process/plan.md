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

**ADR 0017 (phase-9.5 sans-io / -live split) and the three
retroactive splits, then resume cluster consolidation chunks 2
and 3 against the new shape.**

Chunk 1 of cluster consolidation landed (commit `9f3031d`)
under the old conflated shape: cluster::app now delegates to
`rizer-app-runtime::_internals` for the application-BIF
codec. During the chunk-1 review, the dep-graph footprint of
that approach surfaced as M1 (cluster transitively pulls
`rizer-erldist-blocking` even for sans-io consumers). Stepping
back: the right fix is the architectural split, not a feature
flag. ADR 0017 captures the decision.

### Sequencing

1. **ADR 0017 + roadmap + AGENTS.md / CLAUDE.md updates.**
   The durable record describing the sans-io / -live pair
   pattern. Run a fresh-eyes review on the ADR before any
   code moves.
2. **Split `rizer-app-runtime`.** Codec content stays in
   `rizer-app-runtime` (moves to layer 4, drops the
   `rizer-erldist-blocking` dep, encoders + decoders become
   ordinary public API, retire the `_internals` module). New
   `rizer-app-runtime-live` at layer 5 carries the
   `AppRuntimeLive` client and the `rizer-erldist-blocking`
   dep. `rizer-cluster::app` delegates to the public sans-io
   API directly (no `_internals`). Smallest of the three; the
   proving ground.
3. **Split `rizer-process-info`.** Same shape.
4. **Split `rizer-system-info`.** Same shape.
5. **Resume cluster consolidation chunks 2 and 3** -- delegate
   `cluster::process::info` and `cluster::system`'s verbs to
   the new sans-io codecs. Re-export the codecs' typed
   shapes per the chunk-1 design call (Category A/B/C below).
   No feature flag needed; sans-io property preserved by
   construction.
6. **rizer-explorer migration** -- verify still compiles
   against the re-exported types from the sans-io crates.

### Canonical-shape decision (verified against OTP source, chunks 2-3)

Type-shape categories carry over to the post-split crates --
the codec content does not change, only the home crate.

**Category A -- exact duplicates, `pub use` re-export from
cluster:**
- `ApplicationEntry` (already shipped in chunk 1).
- `ProcessStatus`, `ProcessPriority` (cluster::process vs
  rizer-process-info, same 6 / 4 variants per OTP
  `erlang.erl` status / priority specs).

**Category B -- live-wrapper shape is wider AND more correct,
cluster's narrower shape gets deleted in favor of re-export:**
- `ProcessInfo` (cluster 24 fields with `links: Vec<Pid>`;
  rizer-process-info 41 fields with `links: Vec<LinkTarget>`
  -- correct for linked ports per OTP `process_info/2` spec).
- `ProcessInfoKey` (cluster flat 23 variants) → `Item`
  (rizer-process-info's 41 variants, one parameterized for
  `{dictionary, Key}` per-key queries).
- `Mfa`, `MfaLocation`, `StackFrame` (rizer-process-info's
  shape is more accurate -- distinguishes integer arity from
  captured args per `erts/preloaded/src/erlang.erl::stack_item/0`).
- `MonitorInfo` → `MonitorTarget` (handles pid + port +
  name-on-node forms).
- `SystemInfoKey`, `SystemInfoValue`, `MemorySnapshot`,
  `StatisticsKey`, `StatisticsValue` (cluster's subsets
  replaced by rizer-system-info's OTP 28+ coverage).

**Category C -- not consolidated:**
- `TermDescription`: cluster's 14-variant flavor is tied to
  `ReplyParseError`'s display contract; live-wrappers'
  9-variant flavors are tied to their typed errors. Each
  crate keeps its own.

### Non-overlapping verbs stay in cluster

- `cluster::app`: `supervision_tree`, `application_master`
  (not in rizer-app-runtime's scope; already left local in
  chunk 1).
- `cluster::process`: `list` (`erlang:processes/0`),
  `registered`, `whereis`, `is_alive` (rizer-process-info
  only wraps `process_info`).
- `cluster::system`: `nodes` (cluster's narrower shape
  preserved).
- `cluster::ets`: untouched.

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

- **Cluster consolidation chunk 1: cluster::app delegates to
  rizer-app-runtime.** ApplicationEntry becomes a `pub use`
  re-export; `which_applications` / `loaded_applications` are
  thin shims around the wrapper's `_internals` encoder +
  decoder. Surfaced M1 (sans-io cluster consumers
  transitively pull `rizer-erldist-blocking`); the right fix
  is ADR 0017 (split phase-9.5 wrappers into sans-io + -live
  pairs), not a feature flag. Chunk 1 stays standing; chunks
  2-3 land against the post-split shape.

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
