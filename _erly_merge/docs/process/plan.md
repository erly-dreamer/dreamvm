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
`rizer-global-live` shipped.** Two phase-9.5 BIF-wrapper pairs
under the post-consolidation ADR-0017 shape; the template the
remaining pairs (`rizer-supervisor`, `rizer-net-kernel`,
`rizer-persistent-term`) follow. See *Up next*.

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
  up -- recursive `supervisor:which_children/1` walk under
  the ADR-0017 codec + `-live` shape. Remaining runtime-only
  queries follow: rizer-net-kernel, rizer-persistent-term.
  The `-{c,e,f}prof-live` trigger-and-collect crates and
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
- **`NodeDown` live-error variant routing untested at mock
  level.** Across all phase-9.5 live wrappers
  (`rizer-app-runtime-live`, `rizer-process-info-live`,
  `rizer-system-info-live`, `rizer-trace-live`,
  `rizer-instrument-live`, `rizer-msacc-live`,
  `rizer-pg-live`, `rizer-global-live`), the
  `Status::Unknown -> NodeDown` path in `drive_pending` is
  covered only by Display tests that construct the variant
  directly. The actual routing depends on a `DistEvent` that
  `MockAdapter` does not currently model. Worth a single
  follow-up that extends `MockAdapter` with a
  `drain_unknown` mode or equivalent, then a one-line test
  in each live crate. Not a forcing function on its own.

- **`lifecycle.rs` / `reply_unwrapping.rs` happy-path
  overlap.** Across the same set of phase-9.5 live crates,
  the lifecycle suite tests `decodes_cleanly` shapes for
  each BIF that the reply_unwrapping suite also covers. The
  distinction (lifecycle = full send-then-decode path,
  reply_unwrapping = decode-side) is defensible but the
  duplication creates noise. A one-line comment in each
  lifecycle test explaining the lifecycle-coverage angle
  would close it; or trim the overlap. Not urgent.

- **Dead `rizer-erldist` dep in sans-io codec Cargo.tomls.**
  `rizer-pg`'s review surfaced that the dep was declared but
  never `use`d in source. The same template-copy pattern
  also sits in `rizer-app-runtime`, `rizer-process-info`,
  `rizer-system-info` Cargo.tomls (codec halves only -- the
  `-live` halves do consume `rizer_erldist` types). Fixed
  in `rizer-pg` only; the three earlier pairs already
  shipped per ADR 0005. Worth a cleanup sweep when one of
  those crates is next touched for substantive work; not a
  forcing function on its own. Forward-looking: future pair
  scope docs should drop the `rizer-erldist` line from the
  sans-io codec's same-layer DAG comment.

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

(empty -- the rizer-global speculative-variant cleanup
landed in the same commit as the buildout. Two follow-on
nits from review captured in plan.md *Open questions*:
NodeDown routing untested at mock-adapter level across all
phase-9.5 live wrappers; lifecycle/reply_unwrapping happy-
path overlap is duplicate test surface across the same
crates.)
