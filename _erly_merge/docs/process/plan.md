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
the trigger fired. Verification against OTP source + cross-read
of the live-wrapper shapes refined the design call below;
substantial but bounded.

### Canonical-shape decision (verified against OTP source)

The premise "types are canonical at the live-wrapper, cluster
re-exports them all" holds only for the types that are exact
shape matches. Cross-reading the live-wrappers showed three
distinct categories:

**Category A -- exact duplicates, `pub use` re-export:**
- `ApplicationEntry` (cluster::app vs rizer-app-runtime).
- `ProcessStatus`, `ProcessPriority` (cluster::process vs
  rizer-process-info, same 6 / 4 variants per OTP `erlang.erl`
  status / priority specs).

**Category B -- live-wrapper shape is wider AND more correct,
cluster's narrower shape gets deleted in favor of re-export:**
- `ProcessInfo` (cluster 24 fields with `links: Vec<Pid>`;
  rizer-process-info 41 fields with `links: Vec<LinkTarget>`
  -- correct for linked ports per OTP `process_info/2` spec
  for `links` returning `[Pid | Port]`).
- `ProcessInfoKey` (cluster's flat 23 variants) → `Item`
  (rizer-process-info's 41 variants, one parameterized for
  `{dictionary, Key}` per-key queries).
- `Mfa`, `MfaLocation`, `StackFrame` (rizer-process-info's
  shape is more accurate -- e.g. distinguishes integer arity
  from captured args in stacktrace frames per
  `erts/preloaded/src/erlang.erl::stack_item/0`).
- `MonitorInfo` → `MonitorTarget` (rizer-process-info handles
  pid + port + name-on-node forms).
- `SystemInfoKey`, `SystemInfoValue`, `MemorySnapshot`,
  `StatisticsKey`, `StatisticsValue` (cluster has narrow
  subsets; rizer-system-info covers OTP 28+ fully).

**Category C -- not consolidated:**
- `TermDescription`: cluster's 14-variant flavor is tied to
  `ReplyParseError`'s display contract; live-wrappers'
  9-variant flavors are tied to their typed errors. Different
  error contexts; consolidation would force a lossy mapping
  in one direction or the other. Each crate keeps its own.

2. **Verbs delegate where the live-wrapper covers them.** For
   `which_applications` / `loaded_applications` (cluster::app),
   `info` (cluster::process), and `system_info` / `memory` /
   `statistics` / `schedulers_online` (cluster::system),
   cluster's verb becomes a shim that calls the live-wrapper's
   encoder, builds the triple via `Rpc::call`, and wraps the
   live-wrapper's decoder in a `ReplyParser`. Sketch:

   ```text
   pub fn which_applications(rpc: &mut Rpc)
       -> Result<(PendingId, DistMessage, ReplyParser<Vec<ApplicationEntry>>), ClusterError>
   {
       let env = rizer_app_runtime::_internals::encode_which_applications_call();
       let label = env.label;
       let (id, msg) = rpc.call(env.module, env.function, env.args);
       let parser = ReplyParser::new(move |t| {
           rizer_app_runtime::_internals::parse_which_applications_reply(t, label)
               .map_err(reply_parse_error_from_app_runtime)
       });
       Ok((id, msg, parser))
   }
   ```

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
   - `cluster::app`: `supervision_tree`,
     `application_master` (not in rizer-app-runtime).
     `loaded_applications` IS in rizer-app-runtime scope, so
     delegates alongside `which_applications`.
   - `cluster::process`: `list` (`erlang:processes/0`),
     `registered`, `whereis`, `is_alive` (rizer-process-info
     only wraps `process_info`).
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
