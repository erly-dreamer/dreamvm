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

**No active *Now* item.** Pull the next item into *Now* from
`backlog.md` when work begins on it.

## Up next

`backlog.md` carries decided-but-not-yet-done work; every entry
there is presently trigger-gated (consumer-shape, OTP-version
drift, write-BIF fixture orchestration, reap-timing rework,
foreign-substrate emergence, etc.). Pick up items as their
triggers fire.

- **Periodic-audit continuation.** Axes 1-4 saturated. Axes 5-9
  swept fresh in the 2026-06 sweep: axis-2 closed 2 findings
  (ADR 0030 status drift, ADR 0025 implementation status); axis-5
  closed 7 findings (NodeDownCause/PeerDirection consolidation,
  DEFAULT_RPC_TIMEOUT unification, Atom::known + 26+200+146
  call-site sweep, trace MockAdapter switch, cluster-mutate
  describe_term, variant-named-atom sweep); axis-9 closed 2
  (process-info + supervisor BadRpc framing). Axis 1 found 8
  scope-doc drifts (closed). Run again opportunistically when
  drift suspected.

- **Small followups (XS each, opportunistic):**
  - **`erly-supervisor` `significant` map key**: ChildSpec builder
    currently omits the OTP-24+ `significant => boolean()` flag;
    deferred with the `auto_shutdown` supervisor-flags pairing
    note. Earns its place if a consumer needs the matched pair.

Three `MockAdapter` modes remain design-blocked per
`by-design.md`: mode 5 (`with_lifecycle_script`, needs a
`MockDistConnection` at the blocking tier), mode 7
(`with_handshake_cert`, TLS-tier verifier mock, not Adapter-tier),
and mode 8 (`with_panicking_handler`, needs a Node-tier
wrapper).

The Rust-OTP-service host fleet (`genserver` / `supervisor-host` /
`erly-app-control`, on `NodeSubstrate`) remains the post-v0.5 Rust-path work,
sequenced later in the wave plan.

## Last completed

**External audit-triage round (2026-06-10, third pass).**
Processed 21 per-crate findings files (15 wave-1 + 6 wave-2
that landed mid-session) via parallel sonnet triage and impl
subagents. Real fixes, mechanical sweeps, doc/code drift
corrections, and three new typed errors -- the third pass after
the prior round (refresh commit replaced):

- **Real correctness fixes.**
  - `erly-rpc-blocking::drive` lost replies when the deadline
    expired during the outbound-drain window. Factored a
    `finalize_on_deadline` helper that does a final non-blocking
    `adapter.poll(ZERO)` and re-checks pending status before
    cancelling; applied at both top-of-loop and bottom-of-loop
    deadline branches. Mirrors `gen.erl::do_call/4`.
  - `erly-types::bitstring_intersection` returned `None` on
    LCM-overflow, which the caller (`is_empty`) treated as
    "intersection empty / line provably empty" -- unsound for
    two coprime u32 units whose product exceeds u32::MAX with
    a real common solution beyond u32 range. Widened to a
    three-state `BitstringInter::{Empty, NonEmpty, Unknown}`
    so emptiness-checks fall through to "not provably empty"
    on overflow.
  - `erly-epmd-tokio` mapped `io::ErrorKind::ConnectionReset` to
    typed `Closed { stage }` matching the blocking sibling;
    swept the fabricated-`io::Error` antipattern out of all four
    timeout sites; added header-first cross-check on `names()`
    so an `EpmdPortMismatch` surfaces without reading the body.
  - `erly-fprof::trace_gc_end` empty-stack now mirrors OTP's
    `undefined -> put(Pid, [])` clause (was collapsed into a
    single early return, leaving `self.stacks` without the pid
    key). Observationally identical (`into_analysis` filters
    empty stacks), but the pid-set divergence violated the
    "exactly reproduces fprof:analyse/1" DoD.
  - `erly-cover-tokio` dead `ended: bool` field removed;
    `close()` / `snapshot()` / `reset()` / `snapshot_and_reset()`
    / `end()` doc comments rewritten to match the typed-error
    contract they actually carry; `error::NodeDown` doc rewritten
    to reflect actual routing (peer-side close only; adapter
    errors surface as `Adapter`, not `NodeDown`).

- **Workspace-wide sweeps.**
  - `FprofMfa` alias dropped per ADR 0019 (in-the-same-commit
    rule); migrated every internal use to `erly_symbols::Mfa`
    across `erly-fprof`, `erly-fprof-blocking`, `erly-fprof-tokio`.
    `EprofMfa` / `CprofMfa` are the same shape -- backlog item.
  - ADR-0024 `with_adapter` framing corrected for
    `erly-{cprof,eprof,fprof}-tokio` (removed `#[doc(hidden)]`,
    rewrote the "test-only entry point" doc to lead with the
    multi-family adapter-sharing production use case; landed
    sibling-correction across all three tokio capability
    clients in parallel with the blocking-side correction
    earlier this month).
  - `with_adapter` rpc-timeout asymmetry closed for
    `erly-fprof-tokio` (was inheriting `AsyncClient` default 5s,
    now matches blocking sibling's `FPROF_RPC_TIMEOUT` 30s);
    `fprof_sample_sleep_timeout` dead duplicate dropped.
  - `erly-trace-blocking` redundant iter-level `if self.stopped`
    guard removed (the load-bearing fusion lives in
    `next_event`'s short-circuit; the iter-level guard was
    defensive duplication per the "belt-and-suspenders state
    without consumer safety arm" pitfall).
  - `erly-fprof-tokio` gained a `probe()` liveness sentinel
    mirroring the blocking sibling.

- **New tests.** anchor-tokio CleanupAction variant wire
  encoding + companion-error reply unwrapping;
  app-runtime-tokio `get_key` trio (undefined / value / BadRpc);
  beam-format Docs chunk decode + oracle documentation digest +
  OTP-29 real-fixture coverage; disk-log per-variant scanner
  gaps (Etf, truncated MD5, truncated payload, wrong-MD5 at
  tail, legacy magic); eprof-tokio badrpc + sample-cleanup
  invariants + close + `_with_timeout` sweep; supervisor-host-
  tokio shutdown-timeout escalation + mid-drive Killed + intensity-
  exceeded; pg-host-core v0 peer-protocol state-machine paths
  (sync-reply on discover, legacy join+leave split on update,
  v0 sync-inbound snapshot registration).

- **Doc/scope corrections.** edoc `leading_body` description +
  `TODO:`/@-shorthand split; pg-host-core `handle_peer_message`
  error trigger sites enumerated; types `pretty::render` framed
  as lattice-canonical (dialyzer-style) not Erlang-canonical;
  `TypeCtx::union` widening note added; `improper_list_tail`
  doc reframed as raw constructor with `# When to use`;
  global-host-tokio Surface lists `CoreError` and
  `GlobalHostError` for parity with blocking; trace-blocking
  test counts synced + recv_flag entry + `dbg:tp(M, '_', '_', Action)`
  pattern fixed + "Spawns" -> "Allows" on `TraceClient` doc;
  cprof/eprof/fprof-tokio scope docs reframed for ADR-0024;
  cover-tokio scope doc reconciled.

- **Audit-side hygiene.** 31 decline stanzas appended to
  `~/audits/erly/false-positives.md` (765 total, +30 net).
  All 21 findings files deleted; directory empty. All four
  needs-guidance items subsequently resolved in the same
  session: `CompanionError::CompanionNotLoaded` typed variant
  added (drops the `peer_vsn: 0` fabrication);
  `MockAsyncAdapter::panic_after_n_replies(n)` consolidates
  the rpc-tokio one-off and unblocks the anchor-tokio
  DriverGone test; pg-host-core v0 oracle differential
  deferred-with-trigger to the workspace multi-toolchain
  backlog item (state-machine coverage already in place);
  fprof `trace_call` undefined-CP catch-all now does the
  rear-to-front ACC unwind via the existing `unwind_to(None)`
  helper (OTP discards the stack on this branch -- no marker
  frame, per the agent's re-read of `fprof.erl:2790-2802`).

- **Posture surfaced.** Two prior auditor citations of OTP
  source were verified WRONG before adjusting design: the
  fprof CNT-on-empty-stack claim and the
  `trace_call_push [] -> ok` reading. Per
  `feedback_verify_reviewer_citations`, OTP source verified
  against `~/github/erlang/otp/lib/tools/src/fprof.erl` before
  the audit findings were declined. Surfacing this here so the
  next round's PM sees the precedent.

## Recent discoveries

(empty -- discoveries get distilled and routed to backlog /
scope docs / stewardship at each loop step; a non-empty section
after a commit means the loop was not followed)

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

- **First foundation crate to hit 1.0.** `erly-etf` is the confirmed leading
  candidate (exercised without surface gaps across phases 3, 6, and 7).
  Trigger: a consumer that wants the SemVer / Hyrum's Law contract ADR 0007
  names. Revisit when one appears. Workspace-level, not per-crate -- belongs
  here, not in a scope doc.
- **`erly-logger-events` shape.** Candidate phase-9 crate for parsing OTP
  `logger` event maps + SASL reports + legacy `error_logger` formats. Earns
  its place when the boundary is settled; add to the roadmap once the scope is
  named. Genuinely-undecided shape (which formats in one crate vs split
  per source); not yet routable to a scope doc because no scope doc exists.
