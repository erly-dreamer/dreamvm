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

**rizer-otp-harness v0.2 -- shared `MockAdapter` test module
(plus `expected_otp_release()` ride-along).** Lift the
`RecordingAdapter` / `extract_alias` / `build_live_with_replies`
helper that six phase-9.5 crates (rizer-process-info,
rizer-system-info, rizer-app-runtime, rizer-trace-live,
rizer-instrument-live, rizer-msacc-live) duplicate across
two-to-three test files (~270 LOC per crate, ~1620 LOC total)
into a `mock` module on `rizer-otp-harness`, gated behind a
`mock` cargo feature so production realotp tests do not pull
it. Also lift the `expected_otp_release()` helper that three
crates hardcode as `s.starts_with("28")` -- same harness bump,
same feature gate.

Why now (not after rizer-pg): the trigger fired with
rizer-app-runtime's landing. Doing this before `rizer-pg`
keeps the sweep at six consumers; doing it after means seven
consumers and an extra ~270 LOC of duplicated test
infrastructure to delete.

Approach:

- Scope-doc bump for `rizer-otp-harness` (Release: v0.2).
  Document the `mock` feature, the public surface
  (`MockAdapter` trait-or-struct, helpers), and the
  per-consumer migration recipe.
- Land the harness changes in one commit.
- Sweep the six consumers in a second commit (or one
  consumer per commit if the changes diverge -- judgment
  call when implementing).
- Status flip + plan sync in a third commit.

Behavioural invariant: the helpers must be precisely
equivalent across consumers -- if a real difference surfaces
during migration, that is signal the divergent crate needed
its own shape, and the helper should stay generic in
`rizer-otp-harness`. Do not bake one consumer's idioms into
the shared module.

Up next: rizer-pg (typed live wrapper over the `pg` process-
groups introspection surface, consuming the new shared
`MockAdapter`). See the "Up next" section.

Recently shipped:

- rizer-app-runtime v0.1 (Layer 5 typed wrapper over the OTP
  `application` runtime-only-query surface: `which_applications/0`,
  `get_all_env/1`, `get_all_key/1`, `get_application/1`,
  `get_key/2`; third runtime-only-query phase-9.5 crate).
  `AppRuntimeLive` connection type with the five methods,
  closed `ApplicationKey` enum (13 variants), typed
  `ApplicationKeyValue` union, `AppKeys` struct with typed
  fields plus `other: Vec<(Atom, Term)>` for vendor/long-tail
  keys (`runtime_dependencies` lands here, since the
  application_controller does not store it -- per
  `application_controller.erl`). 113 unit/integration tests;
  mock-adapter lifecycle test; real-OTP integration test
  exercises every public method against mise-pinned OTP 28.
  Chunk-boundary review caught one BLOCKER (`maxP`/`maxT`
  encoded as `max_p`/`max_t` -- the OTP wire atoms are
  camelCase per `application_controller.erl:387-390` and
  `lib/kernel/doc/references/app.md:51-52`; consequence was
  silent `Ok(None)` instead of typed value and `maxP`/`maxT`
  leaking into `AppKeys::other`) and one MAJOR (`UnexpectedReply`
  carrying only `t[0]` rather than the full reply for
  `get_application`/`get_key` outer-shape errors). Several
  MINOR test-coverage gaps closed (per-key malformed-input
  tests for Id/MaxT/Registered/Included/Optional/Applications).
  Realotp test added an explicit `maxT` typed-field probe to
  prevent regression. No separate oracle file per ADR 0016.
  Cluster consolidation deferred per the plan-wide open
  question (now ready to land all three pairs at once).

Older entries pruned (rizer-system-info, rizer-otp-harness,
rizer-process-info, rizer-msacc-live, rizer-instrument-live,
rizer-trace-live, rizer-app-resource Vsn widening, layer 3
readers, layer 4 view-crates, ADR 0013 MD5 retrofits).
Detail in scope docs and `git log`.

## Up next

The roadmap at-a-glance table at the bottom of `02-roadmap.md`
is the source of truth for shipped / anticipated / candidate.
Per-crate scope and consumer profiles live in
`docs/crates/<name>.md`; do not duplicate the roadmap here.

Currently-active threads worth knowing about beyond the
table:

- **Phase 9.5 sequence.** `rizer-otp-harness` v0.2 is *Now*
  (shared `MockAdapter`). `rizer-pg` follows as the first
  consumer of the new shared module, then the remaining
  runtime-only queries (rizer-global, rizer-net-kernel,
  rizer-supervisor, rizer-persistent-term). The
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
- **Cluster consolidation now ripe.** All three pairs are
  shipped: cluster::process / -process-info,
  cluster::system / -system-info, cluster::app /
  -app-runtime. Trigger to act has fired. Land the
  delegation refactor as one focused change with a single
  canonical-shape decision. `rizer-explorer` is on the
  migration path. Layer rule permits (cluster is layer 6,
  the wrappers are layer 5). The remaining cluster::app
  surface (`loaded_applications`, `supervision_tree`,
  `application_master`) stays in cluster -- it is
  supervision/master territory that does not move with the
  application BIFs. Separable from the harness v0.2 *Now*
  item; queued for its own focused session.
- **`OtpFixture` boot race for application-controller state.**
  The harness's EPMD readiness probe confirms net_kernel is
  listening, but the application_controller's "running" set
  is populated slightly later. `rizer-app-runtime`'s realotp
  test added a polling helper (`wait_for_kernel_and_stdlib`)
  to close the window. If a fourth crate needs it, lift to
  `OtpFixture::wait_for_applications(&[atom,...])` -- could
  ride along in a future `rizer-otp-harness` bump if the
  trigger fires.

Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.

## Recent discoveries

(empty)
