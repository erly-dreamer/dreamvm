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

**No active *Now* item.** The recent session shipped the invariants-
bypass audit (closing the class the prior chunk's
`unregister_client_pid` find anticipated) plus the
double-subscribe OTP-fidelity tightening. Pull the next item into
*Now* from `backlog.md` when work begins on it.

## Up next

Items in `backlog.md`, in priority order:

- **`erly-dist-pool-blocking` thread-per-peer re-architecture**
  (ADR 0030; trigger: before promoting the blocking pool to `Status:
  ready`). Now the highest-priority remaining queue item, but a real
  re-architecture and not a casual pickup.
- **Small follow-ups group** (xtask block-comment edge case is the
  only remaining open item -- it has no instances in the tree and is
  parked-with-trigger; the `erly-io-lib` consolidation sweep and the
  realotp false-pass sweep both closed this session, see
  `backlog.md` for the closure rationale).

The Rust-OTP-service host fleet (`genserver` / `supervisor-host` /
`erly-app-control`, on `NodeSubstrate`) remains the post-v0.5 Rust-path work,
sequenced later in the wave plan.

## Last completed

**Invariants-bypass audit + `Node::subscribe` OTP-fidelity
tightening.** A cross-cutting axis sweep (dispatched after the
prior chunk's `unregister_client_pid` find suggested a class of
"internal API bypassed the public invariant" bugs) caught two
real bypasses; the same chunk also closed the
double-subscribe-overwrites-silently footgun.

- `Node::subscribe` / `subscribe_with_policy` /
  `subscribe_with_options` on both nodes widened from
  `Option<Mailbox>` to `Result<Mailbox, NodeError>` and now reject
  a second-subscribe with `NodeError::AlreadySubscribed { pid }`
  (foreign-pid case `Err(PidNotLocal)`). The freshly-allocated
  `spawn_local*` paths bypass the gate by construction (they call
  `mailbox_manager.subscribe` directly, not `Core::subscribe`).
  Regression tests on both nodes; OTP-fidelity rationale is that a
  process's mailbox lives once.

- Audit finding #1 (tokio): `NodeCore::demonitor` removed the
  entry from `monitor_registry` but left a stale
  `name_targeted_by_pid` reverse-index entry on monitor-by-name
  with a locally-resolved name. Latent memory leak, not a
  behavioural fault (no spurious DOWN -- `monitor_registry.remove`
  returned `None` for the stale ref). Mirrored
  `remove_inbound_monitor`'s cleanup pattern. The blocking node
  was already correct via its `MonitorRegistry` wrapper. New
  `_test_name_targeted_by_pid_len` seam; regression test
  fails-then-greens vs the unfixed code.

- Audit finding #2 (both nodes): `spawn_local_named` called
  `named_processes.register_name` directly, skipping
  `NodeCore::register_name`'s `undefined`-name guard AND leaking
  the allocated pid + mailbox slot on `NameAlreadyRegistered`.
  Both fail-paths now run BEFORE allocation: explicit
  `undefined`-check returns `Err(InvalidName)`; `whereis(&name)`
  probe returns `Err(NameAlreadyRegistered { name, current })`;
  the post-allocation `register_name` call cannot now fail. New
  `_test_subscribed_pid_count` seam on tokio (parity with
  blocking); leak-checked regression tests on both nodes.

- Conformance scope-doc drift fix: the `Deferred (Out of scope)`
  section listed monitor-by-name as "not yet exercised" while
  the signal-tier coverage table 50 lines above already named
  three pinned monitor-by-name scenarios. Periodic-audit axis-1
  finding (scope-doc claims vs code state).

**Prior chunks -- `register/2` rule-set completion + conformance
battery refactor; substrate-tier monitor / register sweep;
substrate-API monitor-by-name 3-bug class closed; inbound
MonitorP stale entries; scheduled deep lattice proptest + MSRV
CI gate; dflag-aware outbound link-EXIT; inbound
MonitorP/DemonitorP + outbound link-EXIT on local death;
bridge-tier realotp coverage audit; status-accuracy + readiness
fleet pass (waves 1-4 + ADR 0036).** Detail in git log; collapsed per the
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
