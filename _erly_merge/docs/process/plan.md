# erly plan

The rolling plan: *Now* plus the immediately-next item, and the
forward-looking framing around them. Past items are pruned; the doc is
forward-looking and stays small because the loop reads it every session.

The **durable queue** -- decided-but-not-yet-done work behind *Now* --
lives in `backlog.md`, not here. **Per-crate engineering detail** lives in
each crate's `docs/crates/<name>.md` *Deferred* / *Out of scope* section.
This doc carries neither; it names the current work-unit and points at the
others.

Target: <=250 lines. A growing backlog is `backlog.md`'s problem (groomed
by the periodic audit), not a reason to bloat this doc.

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
- Queued work behind *Now* goes to `backlog.md` (cross-cutting in
  full; per-crate as a one-line survey pointer whose detail lives in
  the crate's scope doc). It does NOT accumulate here. *Open
  questions* below is for genuinely-undecided items only -- decided
  -not-done is backlog.

**No active *Now* item.** This session shipped two large
correctness chunks plus several rounds of follow-up sweeps. The
latest sweep completed the OTP `register/2` rule set
(`undefined`-name rejection added on both nodes + stub +
conformance), fixed a latent `unregister_client_pid` gap that
left stale `name->pid` entries (would have violated the new
"registered => subscribed" invariant), refactored the
`run_identity` register-rejection scenarios to scenario-per-
function (matching the signal-tier style), polished `local_pid`
+ `subscribe` docstrings to flag the new requirement that pids
must be subscribed before being registered, and gave the
`erly-node-substrate-conformance` scope doc a complete coverage-
summary table (24 pinned scenarios across both tiers, deferred
items named). Pull the next item into *Now* from `backlog.md`
when work begins on it.

## Up next

Items in `backlog.md`, in priority order:

- **`erly-io-lib` consolidation sweep** (cross-cutting; pursue where it
  improves clarity per the 3rd-use rule).
- **`erly-dist-pool-blocking` thread-per-peer re-architecture**
  (ADR 0030; trigger: before promoting the blocking pool to `Status:
  ready`).
- **Small follow-ups group** (xtask block-comment edge case;
  realotp false-pass periodic sweep -- see `backlog.md` for the
  grouped entry; the stale named-monitor entries item closed this
  session).

The Rust-OTP-service host fleet (`genserver` / `supervisor-host` /
`erly-app-control`, on `NodeSubstrate`) remains the post-v0.5 Rust-path work,
sequenced later in the wave plan.

## Last completed

**`register/2` rule-set completion + conformance battery
refactor + docstring polish.** A focused follow-up sweep closing
items the prior chunk surfaced:

- Fourth OTP `register/2` rule landed on both nodes (`undefined`
  atom name rejected: `NodeError::InvalidName`), mirrored in the
  `StubSubstrate`, pinned by a new conformance scenario. The
  rule set is now complete vs OTP `register.c::erts_register_name`.
- Latent gap fixed: `NodeCore::unregister_client_pid` now calls
  `named_processes.unregister_pid(pid)` before unsubscribing, so
  the "registered => subscribed" invariant the prior chunk's
  alive-check relies on holds across both teardown paths. The
  bug was surfaced during the `SystemMessageHandler` dead-branch
  audit (which itself turned out to be a no-op -- documentation
  correction; the audit verified the fall-through is still
  reachable for unregistered names, just not for the
  registered-with-unsubscribed-pid case the prior fix closed).
- `run_identity` refactored: the three register-rejection
  scenarios I added inline last chunk now live as named
  scenario-per-function entries, plus the new `undefined`-name
  scenario, plus six pre-existing identity assertions also
  extracted. The tier matches the signal-tier style. Total
  10 identity scenarios + 14 signal scenarios = 24 pinned
  rules.
- Docstring polish on both nodes: `local_pid()` now points at
  `spawn_local()` / `spawn_local_named()` as the preferred
  atomic-spawn-and-subscribe entry, with a note that the
  returned pid is unsubscribed and won't satisfy the OTP-fidelity
  `register_name` alive-check until subscribed. `subscribe()`
  docstrings now name both failure modes (foreign pid returns
  `None`; second-subscribe overwrites the existing slot rather
  than failing).
- `erly-node-substrate-conformance` scope doc gained a complete
  coverage-summary table (identity tier + signal tier, with OTP
  source citations) plus an explicit "Deferred" section naming
  the round-trip ops (`send` / `reply_gen_call` /
  `reply_spawn_request`) the battery does not yet cover. Future
  readers and DREAM consumers can see at a glance what's pinned
  and what's not.

**Prior chunk -- substrate-tier monitor / register sweep +
conformance battery extensions.** Followed on from the
monitor-by-name fix with a wider cleanup pass:

- `monitor_target_to_term` is now a single function in
  `erly-node-substrate::value_types` (was byte-duplicated across
  both Node siblings); both nodes import the shared helper.
- `add_inbound_named` / `record_inbound_named_monitor` renamed
  to `add_name_targeted` / `record_name_targeted_monitor`; the
  `inbound_named_by_pid` field is now `name_targeted_by_pid`.
  The "inbound" prefix lied after the prior chunk's outbound-
  local-name reuse landed. Docstrings updated to name both call
  sites.
- `NodeCore::register_name` on both nodes now enforces the three
  OTP-fidelity rules from `bif.c` `register_2`: pid must be
  local (`PidNotLocal`), pid must be alive (`ProcessNotAlive`),
  pid must not already hold a name (`PidAlreadyRegistered`). New
  `NamedProcessRegistry::find_name_for_pid` reverse lookup
  (O(N), toolbox-scale fine) backs the third rule. Existing
  tests adapted to subscribe before register; the one
  `system_message_handler_get_state` realotp test that relied on
  registering an unsubscribed pid was deleted (the precondition
  is now unreachable through public API; the
  `SystemMessageHandler` config option remains, only its
  name-routed dispatch fallback is now dead code -- recorded as
  a backlog follow-up).
- Conformance battery: `run_identity` extended with three
  `register/2` rejection scenarios pinning the rules cross-
  substrate; `Observed::Down` extended with a `DownTarget::{Pid,
  Name { name }}` structural-shape enum so bug C from the prior
  chunk (DOWN object shape on name-target monitors) is now
  pinned cross-substrate, not just per-node. The shape is
  identity-free: atoms are stable across substrates (preserved),
  pids are substrate-minted (stripped) -- the design tension was
  resolved in favour of preserving structural shape while
  retaining the identity-stripping principle for pids. Each
  per-node `tests/conformance.rs` gained a small
  `classify_down_target` helper.
- SPAWN_REQUEST inbound arm auditing: no new findings; the arm
  is OTP-faithful, peer-disconnect cleanup is correct, and the
  `reply_spawn_request` best-effort-send semantics match
  consumer expectations. The known `spawn_defer_timeout`
  deferred item stays in scope as is.

**Prior chunk -- substrate-API monitor-by-name 3-bug class
closed on both nodes + first cross-substrate conformance pin.**
A cross-cutting audit triggered by the inbound MonitorP fix
surfaced three silent-hang bugs in `NodeCore::monitor(from,
MonitorTarget::Name(...))` on each node:
  - **A**: unregistered name returned `Ok(ref)` without firing the
    immediate `DOWN(noproc)` OTP delivers per
    `erl_bif_monitor.c` -- a host could `await DOWN` forever.
  - **B**: registered name recorded the entry indexed by `ref_`
    only, never `by_target_pid` / `inbound_named_by_pid`, so a
    subsequent exit on the resolved pid fired no DOWN.
  - **C** (blocking only): the local-watcher DOWN-firing path
    hardcoded `target: Term::Pid(killed_pid)` instead of `{Name,
    Node}` for name-target monitors (tokio's
    `fire_local_monitor_down` was already correct).

Both nodes now resolve the name at monitor creation: if
unregistered, fire `DOWN(noproc)` with `{Name, node()}` target
immediately to the caller's mailbox and don't record; if
registered, index by the resolved pid via the existing
`add_inbound_named` / `record_inbound_named_monitor` path (same
shape as the inbound MonitorP case). The blocking
`dispatch_exit_to_local` local-watcher arm now uses
`monitor_target_to_term(&entry.target, Some(&self.name))` to
build the right DOWN object for both pid- and name-target
monitors.

The conformance battery (`erly-node-substrate-conformance`)
gained three scenarios closing the docstring's named follow-up:
`monitor_by_unregistered_name_fires_noproc`,
`monitor_by_registered_name_fires_down_on_target_exit`,
`demonitor_by_name_stops_down`. The battery's identity-free
`Observed` vocabulary strips the DOWN object (substrate-mints-
differing identity), so bug C still needs per-node coverage --
preserved by the updated
`process_info_monitors_named_target_includes_node` test on
blocking (now exercises the resolved case, since the unregistered
case noproc-fires before `process_info` can run).

Verified via revert-and-restore: the new conformance scenarios
fail on the pre-fix code with "monitor(self, Name(unregistered))
must fire DOWN(noproc) immediately" on both nodes; restored,
green. Inbound `DistMessage::Link` audit finding (peer LINK to a
dead local pid silently records, OTP fires EXIT(noproc) back and
records nothing) recorded as a deferred backlog item -- smaller
blast-radius than the monitor case (steady-state leak bounded by
peer-disconnect cleanup) and naturally pairs with the inbound
MonitorP noproc-reply implementation.

Two doc-only follow-ups in the same chunk: `by-design.md` gained
a `MonitorRegistry`-asymmetry paragraph explaining the
deliberately-divergent shapes between the two nodes, and the
`xtask check-msrv` docstring gained a one-line note about its
rustup-proxy PATH assumption.

**Prior chunk -- inbound MonitorP stale named-monitor entries
closed.** Both MonitorP arms now record nothing for unresolvable
names (per OTP `dist.c:2405-2408`). Detail in git log; collapsed
per the overwrite rule.

**Prior-prior chunks -- scheduled deep lattice proptest stage
(`ERLY_TYPES_PROPTEST_CASES=20000` in `preflight-matrix`) and MSRV
CI gate (`cargo xtask check-msrv`, wired into `cmd_preflight`).**
Detail in git log; collapsed per the overwrite rule.

**Prior chunks before that -- dflag-aware outbound link-EXIT
parallel fix; inbound MonitorP/DemonitorP wiring + outbound
link-EXIT on local death; bridge-tier realotp coverage audit
(node-tokio routing fixes); status-accuracy + readiness fleet pass
(waves 1-4 + ADR 0036).** Detail in git log; collapsed per the
overwrite rule.


## Recent discoveries

(empty -- prior discoveries routed to scope docs / by-design / git
log; see the *Update protocol* note above on the loop's expected
state for this section.)

## Eventually

Phases 7-11 of `docs/design/02-roadmap.md`. Detail there, not
here. Pull items into *Now* as they come into view.

## End state

`erly` is "as far as we want to take it" when the foundations
have proved solid through real use, the applications worth
building exist (cluster explorer, HCR safety, possibly more),
and the maintenance burden is sustainable. There is no formal
finish line; the maintainer declares done. Until then, the loop
runs.

## Open questions

Genuinely-undecided items only. Decided-but-not-done work is in
`backlog.md`; per-crate questions live in each crate's scope-doc *Open
questions* section.

- **Sibling-repo references in committed docs/rustdoc (POLICY CALL).** ~10
  `crates/*/src` rustdoc comments and ~11 `docs/` files (ADRs 0010/0011,
  design 01/02, several scope docs, by-design, companion) name sibling-repo
  crates as "(in rizer-tools)" -- `rizer-spec-diff`, `rizer-cover-report`,
  `rizer-hcr-safety` -- against `feedback_no_outside_repo_paths`, in public
  rustdoc that ships. The clearest instance
  (`erly-code-server-model::ModuleVersion`) is already reworded as the
  template. The rest needs a maintainer policy decision on SCOPE before a
  sweep: src rustdoc + scope docs are clear candidates to scrub; ADRs are
  arguably historical record and the design/architecture docs may
  intentionally describe the erly<->rizer ecosystem split. Do not blind-sweep
  -- it would erase deliberate ecosystem context.
- **First foundation crate to hit 1.0.** `erly-etf` is the confirmed leading
  candidate (exercised without surface gaps across phases 3, 6, and 7).
  Trigger: a consumer that wants the SemVer / Hyrum's Law contract ADR 0007
  names. Revisit when one appears.
- **Foundation-buildout open question.** `erly-dist-pool-blocking` parallel
  fan-out trigger (which workload makes the benchmark fair) is the only
  load-bearing one remaining. (`erly-node-blocking` Mode C concurrency is
  resolved per ADR 0023; `erly_companion` deployment is resolved via the
  bundled `.beam` matrix.)
- **`LowLevelInstruction` consolidation.** `erly-relup` defines a
  strict-subset enum; `erly-appup` defines a unified enum. Reconciliation
  earns its place when a downstream consumer confirms which representation
  consumers prefer.
- **Post-handshake `DistBlockingError` variant consolidation.** The
  `DistEvent::Closed` reason-payload half is done (ADR 0026). Collapsing the
  per-shape post-handshake variants (`PeerNotResponding`, `Read`, `Write`,
  `DecodeAfterHandshake`) was deliberately not done -- they carry typed
  sources and return outside the closure path. Revisit only if a consumer
  surfaces real friction from the variant count. (The blocking `-live` path
  still folds to a bare `NodeDown`; the async path threads the real
  `ClosedReason` -- revisit the blocking side if a consumer needs to branch on
  the reason inside a blocking `-live` call.)
- **`erly-logger-events` shape.** Candidate phase-9 crate for parsing OTP
  `logger` event maps + SASL reports + legacy `error_logger` formats. Earns
  its place when the boundary is settled; add to the roadmap once the scope is
  named.
- **erldist oracle residual variance in 4 scenarios.** A known deferred item;
  detail in `docs/crates/erly-erldist.md` Open Q8 and
  `crates/xtask/src/oracle/erldist_canon.rs`.
