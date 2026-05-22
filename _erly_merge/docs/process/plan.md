# rizer plan

The rolling-resolution plan. Detail decreases with distance from
*Now*. Past items are pruned; the doc is forward-looking.

Target: <=250 lines. Far-term sections stay short by design --
detail in *Eventually* is a smell. The budget guards against
dumping-ground use; losing genuinely useful detail to make a
number is the wrong trade.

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
- Per-crate detail belongs in `docs/crates/<name>.md`; this doc
  names work-units and cross-references the scope docs.

## Now

**Two wishlist items remain (#19, #21), each needing a fresh design pass.**
Earlier this campaign: the rizer-erldist honesty chunk, rizer-rpc-live (base +
17-crate migration), rizer-childspec, `supervisor:start_child/2`, and the
encode-direction differential oracle (#18). The remaining two are independent.

**Next (any order):**

1. **Anchor-backed safe-destructive-verb wrapper** (#19) -- the destructive
   verbs (`suspend`, `terminate_child`, `purge`, now also `start_child`'s
   inverse) have no dead-man's-switch: if the caller dies mid-op the peer stays
   half-mutated. `rizer-anchor`'s linked-anchor pattern is the missing piece.
   Design pass: does it live on `rizer-anchor` or a sibling crate; what's the
   API (tie a destructive op to an anchor so caller-death triggers
   revert/cleanup). Read `rizer-anchor`'s API first.
2. **Wire hcr-safety child-spec-module finding** (#21) -- rizer-childspec now
   gives the finding a home, but the wiring is its own hcr-safety buildout:
   hcr-safety must ingest the project's SUPERVISOR modules' cerl (a project-wide
   input it does not currently take -- it diffs one module's old/new BEAM), plus
   a new `FindingKind` (analogous to `ApplicationCallbackModuleUpgraded`).
   Design the input-plumbing first.

Excluded by the maintainer this session: the OTP-29 adoption pass.

## Last completed

**Encode-direction differential oracle (rizer-erldist + rizer-rpc) (#18).**
Closed the ADR-0008 decode-only gap. erldist: `erldist_encoder_matches_otp_wire_bytes`
re-encodes each post-handshake `'p'` frame OTP emitted and byte-compares against
OTP's bytes (byte-faithful across RegSend / MonitorP / SpawnRequest; `'D'`
atom-cache path deferred -- run-dependent slot assignment). rpc:
`our_rpc_envelope_matches_otp_wire_bytes` canonicalises Pid/Ref identities and
byte-compares `Rpc::call`/`cast`/`server_call`/`erpc_call` envelopes through the
same encoder. The byte-compare surfaced and handled three findings: rizer-rpc
emits a 3-word ordinary alias ref where OTP's `gen_server:call` uses a 5-word
pid-reference (documented + pinned, deferred fidelity gap -- functionally
correct as caller; rpc Open Q6); GL-defaults-to-self is by-design; and a
server_call test-input bug the loose structural assertion masked (fixed). op-37
committed-fixture scenario deferred with engineering reason (decode + encode
already live-validated via rizer-node realotp; erldist Open Q11). Also did the
flagged handshake double-`DistError` dedup (-147 lines, fail_closed helper).

The prior completions (git log): `supervisor:start_child/2` (codec + live verb),
rizer-childspec (static supervisor child-spec extractor over cerl), rizer-rpc-live
(base + 17-crate migration), the rizer-erldist honesty chunk.

## Up next

The two remaining wishlist items are in *Now* (anchor-verb wrapper #19,
hcr-safety child-spec wiring #21), each scoped for a fresh design pass.
Nothing else is queued ahead of them.

### Other active threads (parked behind the buildout)

- **Deferral-discipline scrub -- DONE; periodic cross-cutting audit --
  ESTABLISHED.** The scrub sharpened `scope-and-completeness.md` /
  `simplicity.md` / `AGENTS.md` (shape-uncertainty is an explicit
  non-blocker) and reclassified every in-domain costume; the standing
  follow-up is `docs/process/periodic-audit.md` (maintainer-triggered,
  not wired into the loop; axis 1's ready/must-build half is now
  CI-enforced by `check-roadmap-status`). Honest deferrals kept with
  real blockers: `-live` async loop (`rizer-erldist-tokio`), tls-blocking
  native-certs (CI-matrix), epmd-blocking auto-reconnect (creation drift).
  (Encode-direction oracle #18, the rizer-erldist honesty chunk, and the
  rizer-rpc-live base are all resolved/done. The erldist FRAGMENTS deferral +
  the typed-TraceToken out-of-domain note live in the erldist scope-doc Open
  questions; the encode oracle's `'p'`-resolved / `'D'`-deferred state in
  erldist Open Q10, the op-37 fixture deferral in Q11, and the rpc alias-ref
  fidelity gap in rpc Open Q6.)
- **OTP-`inet_tls` inbound differential test (rizer-node).** Deferred:
  the TLS-accept path is proven by a real rizer-TLS-client loopback test
  and the TLS/dist protocol is OTP-validated in `rizer-erldist-tls-blocking`,
  but an OTP-peer-dials-in-over-`inet_tls` differential needs TLS-dist
  OTP-node support in `rizer-otp-harness` (its own infra task). Trigger:
  that harness support lands. (In the rizer-node scope doc's Deferred.)
- **`api_funs` provenance (rizer-app-resource).** The `ApiSurface` typed
  shape shipped, but `api_funs` was not found anywhere in OTP-29 source
  (no `xref_parser.erl`, no `.app` references); origin unresolved.
  Recorded in the crate's Open questions. Low-priority: confirm whether
  it is a real (older-OTP / rebar3 / third-party) property or should be
  dropped.
- **OTP 29 adoption (supported range 26-29).** Policy decision:
  rizer supports OTP 26-29 and fixes whatever surfaces from 29.
  Reactive fixes flow from the BEAM-fidelity audit (which now
  scopes findings to 26-29). The proactive deliberate-bump work
  is outstanding per the no-silent-OTP-drift discipline:
  `mise.toml` still pins 28.3, `rizer-companion-beams` ships only
  26/27/28 (needs an OTP-29 `.beam`), and oracles/fixtures are
  generated against 28. Bump the toolchain, add the OTP-29
  companion beam, and regenerate oracles when starting the
  adoption pass; until then 29 support is declared but not yet
  exercised in CI.
- **Phase 9.5 sequence.** Nine ADR-0017 BIF-query pairs +
  three lifecycle wrappers shipped. Two BIFs deferred with
  documented unblock triggers (`supervisor:which_child/2` --
  OTP-28+ only; `net_kernel:nodes_info/0` -- opaque internal
  record). `rizer-crashdump-trigger` parked on peer-crashdump-
  channel design conversation.
- **Multi-OTP fixture infrastructure + CI matrix.** Shared
  helpers landed; adoption opt-in per crate via `--otp <vsn>`
  pattern in `docs/stewardship/multi-otp-fixtures.md`. Drift
  findings accumulated across edoc, behaviours, supervisor,
  exdoc. The deferred multi-version CI matrix (needs
  `.github/workflows/matrix.yml`, a `just preflight-matrix`
  recipe, a per-version `oracles/fixture-compile/` oracle) is
  likely to be promoted by the foundation buildout itself.
- **Serde adoption (ADR 0014).** Shipped on rizer-symbols,
  rizer-crashdump, rizer-etf, rizer-trace-events, plus
  fprof's siblings. Remaining candidates wait for a non-test
  consumer.
- **`rizer-project-probe/gleam_demo` third-party drift.**
  Committed `build/packages/glisten` uses `list.range/2`
  which no longer exists in `gleam_stdlib`; filtered out by
  `check-fixtures-compile` today. Needs an upstream-version-
  pinned regeneration pass eventually. Not blocking.

## Recent discoveries

(empty)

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

- **First foundation crate to hit 1.0.** `rizer-etf` is the
  confirmed leading candidate (exercised without surface gaps
  across phases 3, 6, and 7). Trigger: a consumer that wants
  the SemVer / Hyrum's Law contract ADR 0007 names. Revisit
  when one appears.
- **Foundation-buildout open questions.** `rizer-dist-pool`
  parallel fan-out trigger (which workload makes the benchmark
  fair) remains the only load-bearing one. `rizer-node` Mode C
  concurrency is resolved per ADR 0023 (consumer-controlled
  deferred replies; rizer-node owns no executor). `rizer_companion`
  deployment is resolved: bundled `.beam` matrix per peer-OTP
  major via `rizer-companion-beams`, with rebar3 / mix.exs `.erl`
  publication for consumers who want the source path.
- **`LowLevelInstruction` consolidation.** rizer-relup defines
  a strict-subset enum; rizer-appup defines a unified enum.
  Reconciliation earns its place when rizer-hcr-safety confirms
  which representation consumers prefer.
- **Post-handshake `DistBlockingError` variant consolidation.**
  *The `DistEvent::Closed` reason-payload half is done* -- ADR 0026:
  `Closed { reason: NodeDownReason }` carries an OTP-faithful reason
  at event time, and the pool maps it onto `PeerDownReason`. What
  was deliberately *not* done (and remains a deferred candidate):
  collapsing the per-shape `DistBlockingError` post-handshake
  variants (`PeerNotResponding`, `Read`, `Write`,
  `DecodeAfterHandshake`). ADR 0026 declined it because those carry
  typed sources and are returned outside the closure path; revisit
  only if a consumer surfaces real friction from the variant count.
  Likewise, threading the reason through `rizer-rpc` ->
  `DriveError::NodeDown` -> the `-live` wrappers' `NodeDown` was
  scoped out (deep ripple, marginal value); revisit if a consumer
  needs to branch on the reason from inside a `-live` call.
- **rizer-spec-diff per-position consumer-facing data.** Lands
  when `rizer-types` provides typed-lattice support. Detail in
  `docs/crates/rizer-spec-diff.md`.
- **`rizer-logger-events` shape.** Candidate phase-9 crate for
  parsing OTP `logger` event maps + SASL reports + legacy
  `error_logger` formats. Earns its place when the boundary is
  settled; add to roadmap once the scope is named.
- **erldist oracle residual variance in 4 scenarios.** The four
  non-deterministic oracle scenarios are a known deferred item.
  Detail in `docs/crates/rizer-erldist.md` Open Q8 and
  `crates/xtask/src/oracle/erldist_canon.rs`.
Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.
