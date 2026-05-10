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

**Cluster consolidation -- delegate cluster::{process,system,app}
to the live-wrapper crates.** All three pairs are shipped and
the trigger fired. Design call already made (see below); the
work is bounded but substantial. Pick this up first after the
next context compaction.

### Canonical-shape decision

For each (cluster::X, rizer-X-info / -app-runtime) pair where
they overlap:

1. **Types are canonical at the live-wrapper.** Cluster
   re-exports: `pub use rizer_app_runtime::ApplicationEntry;`,
   `pub use rizer_process_info::{ProcessInfo, ProcessInfoKey,
   ...};`, `pub use rizer_system_info::{SystemInfoKey,
   StatisticsKey, MemorySnapshot, ...};`. Cluster's own
   definitions get deleted. cluster's `SystemInfoKey` was an
   11-variant subset; the live-wrapper's 38-variant superset
   becomes canonical -- existing cluster consumers that
   pattern-match only on the subset still compile.

2. **Verbs delegate.** cluster's sans-io verb becomes a thin
   shim that calls the live-wrapper's encoder, builds the
   triple via `Rpc::call`, and wraps the live-wrapper's
   decoder in a `ReplyParser`. Sketch:

   ```text
   pub fn which_applications(rpc: &mut Rpc)
       -> Result<(PendingId, DistMessage, ReplyParser<Vec<ApplicationEntry>>), ClusterError>
   {
       let env = rizer_app_runtime::_internals::encode_which_applications_call();
       let (id, msg) = rpc.call(env.module, env.function, env.args);
       let parser = ReplyParser::new(move |t| {
           rizer_app_runtime::_internals::parse_which_applications_reply(t, env.label)
               .map_err(reply_parse_error_from_app_runtime)
       });
       Ok((id, msg, parser))
   }
   ```

3. **Decoder exposure.** Each live-wrapper currently exposes
   only encoders via its `_internals` module. The decoders
   (e.g. `parse_which_applications_reply`) need to be added
   to `_internals` (or a sibling public-but-internal module)
   so cluster can call them.

4. **Error mapping.** Each live-wrapper's typed error (e.g.
   `AppRuntimeLiveError`) maps to cluster's
   `ReplyParseError`. One `fn` per pair on the cluster side
   (don't add `From` impls on the live-wrapper -- that
   couples upward).

5. **Non-overlapping verbs stay in cluster:**
   - `cluster::app`: `loaded_applications`,
     `supervision_tree`, `application_master`.
   - `cluster::process`: `list` (`erlang:processes/0`),
     `registered`, `whereis`, `is_alive`.
   - `cluster::system`: `nodes` (partial overlap; the
     `nodes_with_info` superset is in system-info but
     cluster's narrower `nodes()` shape is fine to keep
     locally).
   - `cluster::ets`: untouched.

6. **`Session` ergonomics layer:** keeps its current shape;
   its delegation methods (`process_info`, `which_applications`,
   etc.) call through unchanged.

### Scope

- cluster's three modules: ~1560 LOC total → drops the duplicate
  type definitions and inline decoders; gains thin shims and
  error-mapping fns. Net deletion expected.
- Each live-wrapper: expose decoders publicly (via `_internals`
  is acceptable; that module is "internal to rizer workspace,
  shape may change" -- which is what we want for cross-crate
  use without committing to API stability).
- rizer-explorer: ~850 LOC across 5 files. Imports of
  `rizer_cluster::ApplicationEntry` etc. keep working via
  cluster's re-exports; no functional change required.
  Verify gates green.
- Cluster scope doc + the three live-wrapper scope docs:
  update the cross-references and the "prior art" notes that
  currently say "cluster's module stays as-is for now --
  consolidation tracked as Open question 1." Those OQs close.

### What's load-bearing about this design

The live-wrapper crates own the canonical wire/decoder shape
(they have the broadest BIF coverage and the typed error
surfaces). Cluster owns the sans-io triple shape (its
distinguishing API for tool builders that want to multiplex
RPC with trace events). Delegation cleans up the type
duplication without flipping the layering. The `Adapter`
trait hoist already shipped this session covers the
mock-layer story so cluster's tests can use the harness's
`MockAdapter` too once it's clear no cluster-specific
adapter shape is wanted.

### Open questions for the implementing session

- Should cluster's `Session` methods that delegate now also
  expose a fast path that hands a `DistConnection` directly
  to the live-wrapper's `Live` type? Probably not (different
  ownership model: `Session<'a, A>` borrows the adapter;
  `<Wrapper>Live<A>` owns it). But worth flagging.
- The `_internals` module is currently `#[doc(hidden)]`. Is
  that still appropriate when cluster consumes it? Probably
  rename to `pub mod wire` or similar without the hidden
  marker, since it's now load-bearing for a workspace
  consumer.

Once the cluster work lands, **rizer-pg v0.1** is next:
typed live wrapper over the `pg` process-groups
introspection surface (`pg:which_groups/0,1`,
`pg:get_members/1,2`, `pg:get_local_members/1,2`,
`pg:which_local_groups/0,1`). Composes rizer-rpc +
rizer-erldist-blocking; consumes
`rizer_otp_harness::mock::MockAdapter` from day one. Scope
sketch lives in the per-crate doc when it gets written.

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

- **Adapter trait hoist to `rizer-erldist-blocking`.** The
  blocking control-plane `Adapter` trait was redefined byte-
  for-byte in six phase-9.5 crates. Moved to
  `rizer-erldist-blocking` next to `DistConnection` (the
  canonical production impl); each consumer's `lib.rs` now
  re-exports `pub use rizer_erldist_blocking::Adapter;`.
  Public API unchanged from each consumer's perspective.

- **rizer-app-runtime** (Layer 5 typed wrapper over the OTP
  `application` runtime-only-query surface:
  `which_applications/0`, `get_all_env/1`, `get_all_key/1`,
  `get_application/1`, `get_key/2`; third runtime-only-query
  phase-9.5 crate). 113 unit/integration tests; closed
  `ApplicationKey` enum (13 variants), typed
  `ApplicationKeyValue` union, `AppKeys` struct with typed
  fields plus `other: Vec<(Atom, Term)>` for vendor keys.
  Chunk-boundary review caught one BLOCKER (`maxP`/`maxT`
  wire atoms are camelCase per
  `application_controller.erl:387-390`, not `max_p`/`max_t`)
  plus one MAJOR + several MINORs.

Older entries pruned. Detail in scope docs and `git log`.

## Up next

The roadmap at-a-glance table at the bottom of `02-roadmap.md`
is the source of truth for shipped / anticipated / candidate.
Per-crate scope and consumer profiles live in
`docs/crates/<name>.md`; do not duplicate the roadmap here.

Currently-active threads worth knowing about beyond the
table:

- **Phase 9.5 sequence.** `rizer-pg` is *Now* (first consumer
  of the shared `mock` module). The remaining runtime-only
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
- **Cluster consolidation -- ripe, deferred to focused
  session.** All three pairs are shipped: cluster::process
  / -process-info, cluster::system / -system-info,
  cluster::app / -app-runtime. Trigger to act has fired but
  the scope is bigger than fits alongside other work: ~1560
  LOC across cluster's three modules, ~850 LOC across
  rizer-explorer's consumers, decoder-exposure changes on
  each live-wrapper, and a per-pair error-type mapping.
  Canonical-shape draft for the session that takes this on:
  cluster delegates type definitions to the live-wrappers
  (`pub use rizer_app_runtime::ApplicationEntry;` etc.) and
  decoder logic via each live-wrapper's `_internals` module
  (decoders may need to be exposed there alongside the
  encoders). Non-overlapping verbs stay in cluster:
  `loaded_applications`, `supervision_tree`,
  `application_master` (app); `list`, `registered`,
  `whereis`, `is_alive` (process); `nodes` (system, partial
  overlap). Layer rule permits (cluster is layer 6, the
  wrappers are layer 5). `rizer-explorer` migration is the
  tail of the work.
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

(empty)
