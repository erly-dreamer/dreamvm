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

**No active *Now* item.** The MSRV CI gate landed this session -- the
floor declared in `[workspace.package].rust-version` is now enforced
via `cargo xtask check-msrv` as a preflight stage, closing the
follow-up ADR 0033's amendment had named. Pull the next item into
*Now* from `backlog.md` when work begins on it.

## Up next

Items in `backlog.md`, in priority order:

- **`erly-io-lib` consolidation sweep** (cross-cutting; pursue where it
  improves clarity per the 3rd-use rule).
- **`erly-dist-pool-blocking` thread-per-peer re-architecture**
  (ADR 0030; trigger: before promoting the blocking pool to `Status:
  ready`).
- **Scheduled deep lattice proptest run** for `erly-types`.
- **Small follow-ups group** (stale name-monitor registry entries;
  xtask block-comment edge case; realotp false-pass periodic sweep --
  see `backlog.md` for the grouped entry).

The Rust-OTP-service host fleet (`genserver` / `supervisor-host` /
`erly-app-control`, on `NodeSubstrate`) remains the post-v0.5 Rust-path work,
sequenced later in the wave plan.

## Last completed

**MSRV CI gate.** `cargo xtask check-msrv` parses
`[workspace.package].rust-version` from the workspace `Cargo.toml`,
verifies the matching rustup toolchain is installed (clear install
hint otherwise), and runs `cargo +<msrv> check --workspace --exclude
xtask`. Wired into `cmd_preflight` as a new stage and exposed as
`just check-msrv`. `xtask` is the single exemption: its
`cargo_metadata` dep tracks the current stable rustc, so xtask
carries no MSRV obligation (it is build-time tooling, not part of
the published surface). The floor declared in `Cargo.toml` is now
enforced, not just asserted -- closing the recommended follow-up
ADR 0033's amendment had named after the 1.85 -> 1.88 drift was
discovered post-hoc. Verified: `cargo xtask check-msrv` green
against 1.88; the negative path (missing toolchain) exits with the
clear `rustup toolchain install ...` hint. ADR 0033 amended with a
"Follow-up: MSRV gate landed" note.

**Prior chunk -- dflag-aware outbound link-EXIT parallel fix.**
Both nodes (`erly-node-blocking::propagate_exit_from_kill`'s
remote-pid branch and `erly-node-tokio::send_remote_link_exit`) now
honour `DFlag::ExitPayload` at the outbound link-EXIT call site,
mirroring `send_remote_monitor_down`'s existing shape. Mode-B
regression tests on each node verified via revert-and-restore.
Detail in git log; collapsed per the overwrite rule.

**Prior chunks before that -- inbound MonitorP/DemonitorP wiring +
outbound link-EXIT on local death; bridge-tier realotp coverage audit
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
