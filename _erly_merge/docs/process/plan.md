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

**No active *Now* item.** Three backlog items landed this session:
the MSRV CI gate (`cargo xtask check-msrv`, wired into preflight),
the scheduled deep lattice proptest stage
(`ERLY_TYPES_PROPTEST_CASES=20000` in `preflight-matrix`), and the
stale inbound named-monitor registry entries fix on both nodes
(both now match OTP's "record nothing on noproc"). Pull the next
item into *Now* from `backlog.md` when work begins on it.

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

**Stale inbound named-monitor registry entries closed on both
nodes.** `erly-node-blocking::node.rs` and
`erly-node-tokio::src/conn.rs` MonitorP arms now match OTP
(`dist.c:2405-2408`): an inbound `MonitorP` for a name that does not
resolve records nothing. Previously each leaked one HashMap slot per
noproc-monitor request via an inert `MonitorTarget::Name` entry that
was never indexed for firing. A new `_test_monitor_registry_len`
seam on each Node powers Mode-B regression tests
(`inbound_monitor_p_unresolvable_name_records_nothing` on each
side); both fail with the precise "size 0 -> 1" message on the
pre-fix code path (verified via revert-and-restore). The noproc
wire-reply itself remains deferred -- a separate, larger item with
no current consumer pull.

**Prior chunk -- scheduled deep lattice proptest stage in
`preflight-matrix`.** `ERLY_TYPES_PROPTEST_CASES=20000 cargo test
-p erly-types --test lattice_proptest` runs between the canonical
preflight and the per-row live OTP tests (~18 s). Detail in git
log; collapsed per the overwrite rule.

**Prior-prior chunk -- MSRV CI gate.** `cargo xtask check-msrv`
parses `[workspace.package].rust-version`, verifies the matching
rustup toolchain, runs `cargo +<msrv> check --workspace --exclude
xtask`; wired into `cmd_preflight`. ADR 0033 amended. Detail in git
log; collapsed per the overwrite rule.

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
