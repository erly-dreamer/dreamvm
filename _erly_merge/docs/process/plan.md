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

**External-auditor round (2026-05-29 .. 2026-06-03) closed.**
All 34 findings files in `~/audits/erly/findings/` triaged and
resolved across ~26 fix commits; preflight green on the merged
result. The audit was filed against late-May HEAD and several
finding files described pre-refactor shapes; ALREADY-DONE and
STALE verdicts dominated `erly-node-tokio` (10/10), the
post-refactor `net-kernel` family, `erly-supervisor-host-blocking`
(8/13), and most of `erly-cluster-tokio`.

Notable cross-cutting closures (the real bugs, not the doc
drift):

- **OTP-fidelity ordering**: `erly-genserver-{core,blocking,tokio}`
  now sends `Outcome::StopWithReply`'s reply AFTER `G::terminate`
  (gen_server.erl:2511-2516 try/after), via a new
  `ApplyResult::StopWithReply` returned from `apply_outcome`.

- **Coerce-on-malformed sweep**: `erly-fprof` widened
  `FprofAnalysis::compute` to `Result<_, InconsistentTrace>` and
  installed the four OTP-faithful guards; `erly-io-lib` fixed the
  `write_map` depth-limit off-by-one (renders first pair
  unconditionally per io_lib.erl:876-893); `erly-erl-term`
  rejected adjacent string literals, removed the `<<>>`
  fabrication for `/binary` segments on integer values, added
  `<<V:N/float>>` support, and installed OTP's `?UNICODE` filter
  on `\x{...}` codepoints; `erly-disk-log` dropped both
  hard-error guards that OTP falls through; `erly-code-host-core`
  encodes paths as raw bytes (not UTF-8 codepoints) in
  `path_to_charlist`.

- **Resilience.md (typed sources)**: `erly-fprof-blocking` adds
  `ServerDown { server_pid, reason }` for fprof's plain-return
  `{'EXIT', Pid, Reason}` 3-tuples; `erly-anchor` widens
  `CompanionError::InvalidAction` to carry the offending term
  and surfaces `AnchorError::Timeout { call }` instead of lying
  with `Status::Pending`; `erly-erpc-host-{blocking,tokio}`
  surface typed refuse reasons per erts_internal.erl:1065 and
  widen the `catch_unwind` boundary; `erly-dist-pool-blocking`
  widens `LivenessProbeFailed` / `AdapterError` / `FanOutError`
  to carry `Arc<dyn Error>` typed sources (no more `String`
  flattening); `erly-trace-blocking` adds the missing `is_badrpc`
  guard on `port_fun`.

- **Real protocol bugs**: `erly-node-blocking::net_kernel`
  classifier now handles the bare-atom `get_state` payload
  (OTP's `net_kernel:get_state/0` sends an atom, not a 1-tuple)
  and replies with the proper 4-key map -- previously peers hung
  on `gen_server:call(net_kernel, get_state)`;
  `erly-erldist-tls-tokio` wired `DynamicPeerName` (previously
  discarded at all three acceptor sites -- deadlock),
  `is_pending`-driven `resolve_alive` (was hardcoded `true`),
  `signal_closed` on flush failure in `send`, EPMD-timeout
  classification, `BadFrame -> DistEvent::Closed` event emission,
  and dropped the dead `TlsHandshake(rustls::Error)` variant;
  `erly-dist-pool-tokio` fixed `connect_peer_inner`'s literal `1`
  attempt count that defeated `max_attempts > 1` policies.

- **In-domain feature gaps**: `erly-erl-ast` accepts `{var, ANNO,
  '_'}` wildcard record fields and prints `NativeRecord` as
  OTP-canonical `#Module:Name{...}` (was a fabricated
  `records:create(...)` call); `erly-supervisor-host-core` retains
  the spec for non-temporary children on terminate (enables OTP's
  `restart_child/2`) and adds the `StartOutcome::Ignored`
  return; `erly-msacc` handles `{perf_counter, state_count}`
  tuples + the `cnt` state-transition key.

- **Pre-1.0 dead-code**: `erly-spec`'s `builtin_inhabited` drops
  the spurious `"never"` entry (no OTP source) and surfaces
  orphaned `-optional_callbacks` MFAs; `erly-crashdump` removes
  the dead `"CP"` arm.

Declines (~25 stanzas) appended to `~/audits/erly/false-positives.md`
covering trust-model carve-outs (adversarial daemon hardening,
DNS-resolver wait-for-close fidelity), simplicity costumes
(ergonomic sugar with no consumer), and self-acknowledged
zero-impact OTP-internal-state divergences. Soft declines carry
explicit `Unlock:` conditions; hard declines none.

The session also caught one fresh-eyes finding (renamed a
misleading test in `erly-supervisor-host-core` -- a
`Transient`-using test had been named
`_drops_temporary_spec_on_restart`).


## Recent discoveries

Routed from the audit-round close:

- **Audit-snapshot drift is real.** ~30% of the round's findings were
  ALREADY-DONE / STALE against late-May refactors. Future external rounds
  benefit from a clear cutoff SHA or a pre-round "rebase your reading"
  pass; otherwise PM spends triage cycles on shapes that no longer exist.
  Surfaced for future audit briefing.

- **Cross-cutting scope-doc-vs-code drift.** Eight crates had scope docs
  asserting shapes the code no longer matches (`erly-eprof-blocking`'s
  Pids variant + behaviour guarantee + error shape;
  `erly-erldist-tls-tokio`'s dropped TlsHandshake variant; mnesia's
  dcd_log header + temp-file extensions; supervisor-host scope/code
  divergence; etc). Per `feedback_periodic_cross_cutting_audits`, sweep
  siblings when a pattern surfaces. Worth a one-axis ADR 0005 release-
  readiness coherence pass via the periodic audit.

- **badrpc-gate ordering check + Result-match wrappers.** Cleanup-on-
  transport-failure patterns (start RPC -> on Err best-effort stop ->
  on Ok keep going) wrap the RPC in a `match Result<Term, _>` whose
  first branch is the transport-outcome match, not the term-shape
  match. xtask `check-badrpc-discipline`'s ordering subcheck doesn't
  follow same-file helpers and flags this as a violation; the project
  convention is the `// erly-no-badrpc-check:` annotation with a
  Result-vs-Term reason. `erly-cprof-blocking::client::sample` carries
  the precedent. Future cleanup-wrapping patterns will hit the same
  shape -- worth a by-design.md entry if the pattern recurs.

(Prior discoveries pre-audit: routed to scope docs / by-design /
git log.)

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
