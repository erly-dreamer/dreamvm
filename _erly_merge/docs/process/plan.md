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

**The must-build backlog is cleared, and the `ready` bar is now mechanically
enforced.** Every `Status: ready` crate's "Must build before ready" section is
empty/`(None outstanding)`, verified by the new `check-roadmap-status`
coherence gate (97 crates). The whole-session arc -- ~10 crates that were
`ready` while carrying outstanding must-build items, all swept honest -- is in
*Last completed*.

**Next major piece: `rizer-rpc-live`** (phase 9.5 candidate, on the roadmap) --
extract the shared `-live` client base. The survey measured 17 of 19 `-live`
crates as byte-identical except their error type: a `LiveClient<A: Adapter>`
core + a `LiveError` trait (`from_connect`/`from_adapter`/`from_rpc_timeout`/
`from_node_down`) hosts the duplicated `connect`/`with_adapter`/`peer`/`close`/
`run_rpc` plumbing while each crate keeps its typed error. Drives
`DistConnection` and `NodePeerHandle` alike. `cover-live` (borrow-based) and the
`TraceSession`/`CoverSession` lifecycle wrappers stay separate. Forcing function
met; needs a design pass, then a 17-crate migration -- its own focused effort.
Per-instance `rpc_timeout` lands here, not as 17 blind field-adds.

Also on the roadmap as a candidate: **`rizer-childspec`** (phase 10) -- the
supervisor child-spec source extractor that unblocks hcr-safety's deferred
child-spec-module finding.

Lower-priority parked candidates (`rizer-cover-report`; anchor-backed
destructive-verb wrapper; `supervisor:start_child/2`) and the
OTP-29 / multi-OTP / serde threads remain below.

## Last completed

**Must-build backlog sweep + the ready/must-build coherence gate (multi-chunk
session).** Closed every in-domain must-build item across the workspace and
made `ready` honest, mechanically:
- **Builds:** `rizer-callgraph` (apply/3 + make_fun + cross-language),
  `rizer-crashdump-diff` (4 diff axes), `rizer-supervisor::get_callback_module/1`,
  `rizer-code-server-model::would_atomic_load`, `rizer-config::resolved_with`,
  `rizer-app-resource` (typed `ApiSurface`), `rizer-erldist-tls-blocking`
  (in-memory PEM + OCSP stapling), `rizer-hcr-safety`
  (`ApplicationCallbackModuleUpgraded` finding), and `rizer-node` (inbound TLS
  via the `PeerConn` enum + node-side EPMD).
- **The pattern:** verifying each scope doc against code/OTP-source *before*
  building caught a wrong premise on *every* item -- in two flavors (work
  already done; a claimed data-shape/dependency that doesn't exist). Each was
  reconciled in its crate doc with the OTP grounding.
- **The integrity gate:** `cargo xtask check-roadmap-status` now fails any
  `ready` crate with a pending must-build section. ~10 crates had violated this
  silently; all now honest. ADR 0005's prose discipline finally has teeth.
- **Roadmap:** added `rizer-childspec` + `rizer-rpc-live` candidates.
All gates green; full `just preflight` green (5938+ tests).

## Up next

**Genuinely deferred wishlist follow-ups.** Two items earn
their own consumer-driven triggers:

- **Anchor-backed safe-destructive-verb wrapper.** The
  destructive verbs (`suspend`, `terminate_child`, `purge`)
  have no built-in dead-man's-switch -- if the caller dies
  the peer stays in the half-mutated state. The `rizer-anchor`
  linked-anchor pattern is the missing piece; candidate scope
  on `rizer-anchor` or as a sibling crate.
- **`supervisor:start_child/2`.** The one un-shipped
  supervisor mutating verb. Trigger: typed `ChildSpec`
  decoding earns its place (a consumer profile that
  pattern-matches spec fields rather than passing raw `Term`).

(The previous "eprof/fprof test re-enable" entry is closed
-- the `set_default_gleader` fix re-enabled all four tests
this loop. See *Last completed*.)

### Other active threads (parked behind the buildout)

- **Deferral-discipline scrub (full workspace) -- DONE.** The
  steering correction sharpened `scope-and-completeness.md` /
  `simplicity.md` / `AGENTS.md` ("shape uncertain / no anchoring
  consumer" is now an explicit non-blocker; the costume rule
  governs speculative ergonomics only). The workspace walk is
  done: every in-domain costume is reclassified
  must-build-before-ready in its crate's scope doc (the
  highest-value ones are the *Now* backlog). Honest deferrals kept
  with real blockers: `-live` async drive loop (future
  `rizer-erldist-tokio`); tls-blocking native-certs (platform
  CI-matrix); epmd-blocking auto-reconnect (creation-drift
  identity). Out-of-domain: rizer-app-resource-diff (ADR 0010).
  The recurring shape is template-propagation -- which is why the
  periodic cross-cutting audit (below) is the real fix.
- **Periodic cross-cutting audits -- ESTABLISHED.** The
  maintainer-triggered inward sweep now lives at
  `docs/process/periodic-audit.md` (standalone; deliberately *not*
  wired into `loop.md` or any per-commit gate). Seed axes:
  scope-doc-claims-vs-code, ADR-property-claims-vs-code,
  oracle-direction completeness, deferral costumes, identity/pattern
  duplication, ADR-0010 misapplication. Trigger a pass on demand
  (the doc-drift this session -- three scope docs overstating undone
  work -- is exactly what axis 1 catches).
- **rizer-erldist is DISHONESTLY `ready` -- top integrity priority.**
  Its scope doc says `Status: ready (v0.1)` but carries an explicit
  "In-domain, not yet implemented (**must land before ready**)"
  subsection with four items, each with stated reasons the doc *itself*
  rebuts as non-blockers: (1) **dynamic node names** (DFLAG_NAME_ME
  initiation -- and the acceptor-side path has a *latent bug*: it does
  not update `self.local` after a name is granted); (2) **ALTACT_SIG_SEND**
  (op 37, OTP 28+, in range; currently surfaced as `UnsupportedOp`);
  (3) the **inflight traffic-capture hook** (ship the obvious `Send + Sync`
  callback; consumer owns buffering); (4) **full mandatory-flag-set
  enforcement** (DFLAG_DIST_MANDATORY_25 + V4_NC). These are genuinely
  must-build (the doc's own deferral reasons are "undone work / shape
  costume", not blockers), so a *foundational protocol crate* is falsely
  `ready`. **The new coherence gate MISSES this** -- the items live under
  `## Currently implemented / Pending implementation`, not the
  `### Must build before ready` heading the gate keys on (verified: only
  erldist evades this way). Next step is a coupled chunk: build the four
  items (+ fix the DFLAG_NAME_ME latent bug; needs OTP `'named:'` fixture
  capture), THEN broaden `check-roadmap-status` to also catch the
  marker-phrase ("must land/build before ready") form so the heading-
  convention blind spot can't recur. Broadening the gate before erldist
  is honest would (correctly) red the build. The encode-direction oracle
  (Open Q10) is the test-discipline half; FRAGMENTS stays a bounded
  deferral; the typed TraceToken is out-of-domain (-> `rizer-seqtrace`).
- **Encode-direction differential oracle (rizer-erldist +
  rizer-rpc).** ADR-0008 audit found these two are the only
  live-encoder crates whose oracle is decode-direction-only
  (etf/epmd/dets/disk-log/mnesia byte-compare encode; ~17 others
  are pure decoders). `test-discipline.md` now mandates both
  directions for byte-writing crates. The faithful close is an
  encode-direction oracle that re-encodes the term OTP emitted
  and byte-compares; both crates need encode-side identity
  canonicalisation (creation/challenge/atom-cache for erldist;
  Pid/Ref for rpc), so the canonicalisation helper is shared
  infrastructure -- build once, apply to both. Engineering-
  bounded (the canon machinery doesn't exist yet). Interim
  mitigation: erldist hand-asserted byte tests, rpc structural
  assertions. Recorded as erldist Open Q10 + rpc Open Q5.
- **Shared `-live` RPC-client base (`rizer-rpc-live`).** See *Now* for
  the authoritative description (the 17/19 survey + the `LiveClient<A>` /
  `LiveError`-trait shape). NB still applies: `NodePeerHandle` (ADR-0025)
  is the *Node-bound* driver, this base is the *standalone* one --
  relate them when designing; and per-instance `rpc_timeout` lands here.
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
