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

**The big campaign items are DONE; three wishlist items remain, each needing a
fresh design pass (scoped below).** This session completed, in order: the
rizer-erldist honesty chunk, rizer-rpc-live (base + 17-crate migration),
rizer-childspec, and `supervisor:start_child/2` -- all reviewed and
preflight-green (git log). The remaining three are deliberately handed off
rather than rushed at the tail of a long session; each is independent.

**Next (any order; #18 is the most principled, #19/#21 are independent):**

1. **Encode-direction differential oracle (rizer-erldist + rizer-rpc)** (#18) --
   the deepest. The ADR-0008 audit found these are the only live-encoder crates
   whose oracle is decode-direction-only. Re-encode the term OTP emitted and
   byte-compare; needs shared encode-side identity canonicalisation
   (creation/challenge/atom-cache for erldist -- extend
   `crates/xtask/src/oracle/erldist_canon.rs`; Pid/Ref for rpc). The atom-cache
   `'D'`-path byte-match is the hard part (matching OTP's slot-assignment +
   header layout); the `'p'` pass-through path is more tractable -- consider
   scoping v0.1 to `'p'` and deferring `'D'` with a named reason. ALSO closes
   the op-37 (`ALTACT_SIG_SEND`) oracle scenario: drive OTP to emit op 37 via a
   `$gen_call` with an alias `From` (the erldist oracle probe is a hand-coded
   escript acceptor -- inducing this is non-trivial). **PM must own the
   differential debugging** (the iterative debug-against-OTP loop exhausts
   subagents -- see [[feedback_pm_diagnose_iterative_debug_exhaustion]]).
   Recorded as erldist Open Q10/Q11 + rpc Open Q5.
2. **Anchor-backed safe-destructive-verb wrapper** (#19) -- the destructive
   verbs (`suspend`, `terminate_child`, `purge`, now also `start_child`'s
   inverse) have no dead-man's-switch: if the caller dies mid-op the peer stays
   half-mutated. `rizer-anchor`'s linked-anchor pattern is the missing piece.
   Design pass: does it live on `rizer-anchor` or a sibling crate; what's the
   API (tie a destructive op to an anchor so caller-death triggers
   revert/cleanup). Read `rizer-anchor`'s API first.
3. **Wire hcr-safety child-spec-module finding** (#21) -- rizer-childspec now
   gives the finding a home, but the wiring is its own hcr-safety buildout:
   hcr-safety must ingest the project's SUPERVISOR modules' cerl (a project-wide
   input it does not currently take -- it diffs one module's old/new BEAM), plus
   a new `FindingKind` (analogous to `ApplicationCallbackModuleUpgraded`).
   Design the input-plumbing first.

Excluded by the maintainer this session: the OTP-29 adoption pass.

## Last completed

**`supervisor:start_child/2` (codec + live verb).** The last un-shipped
supervisor mutating verb, completing the rizer-supervisor declared domain.
`rizer-supervisor`: `encode_start_child_call` + `parse_start_child_reply` + a
typed `StartChildResult` covering all five OTP reply shapes (`{ok, Child}` /
`{ok, Child, Info}` / `{error, already_present}` / `{error, {already_started,
Child}}` / `{error, Reason}`, `Child` an `Option<Pid>` for the `undefined`/ignore
case). `rizer-supervisor-live`: the `start_child` verb over the shared
`LiveClient`. v0.1 takes the child spec / extra-args as a raw `Term` (the typed
ChildSpec-builder is the remaining consumer-gated refinement). Realotp test ran
+ passed against a live node (`Started` + `AlreadyStarted`). +7 codec unit
tests, +1 realotp.

The prior completions (git log): rizer-childspec (static supervisor child-spec
extractor over Core Erlang, ADR-0010 oracle-inherited, 22 tests),
rizer-rpc-live (base + 17-crate migration), the rizer-erldist honesty chunk.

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

- **Deferral-discipline scrub -- DONE; periodic cross-cutting audit --
  ESTABLISHED.** The scrub sharpened `scope-and-completeness.md` /
  `simplicity.md` / `AGENTS.md` (shape-uncertainty is an explicit
  non-blocker) and reclassified every in-domain costume; the standing
  follow-up is `docs/process/periodic-audit.md` (maintainer-triggered,
  not wired into the loop; axis 1's ready/must-build half is now
  CI-enforced by `check-roadmap-status`). Honest deferrals kept with
  real blockers: `-live` async loop (`rizer-erldist-tokio`), tls-blocking
  native-certs (CI-matrix), epmd-blocking auto-reconnect (creation drift).
- **rizer-erldist honesty -- DONE.** All four items built, latent bugs
  fixed, scope doc reconciled, and the coherence gate broadened to the
  bold-subsection marker-phrase form (so the blind spot can't recur). See
  *Last completed*. Remaining erldist tail: the op-37 differential-ORACLE
  scenario is folded into the encode-direction oracle work below (decode is
  already real-OTP-validated via rizer-node realotp). FRAGMENTS stays a
  bounded deferral; the typed TraceToken is out-of-domain (-> `rizer-seqtrace`).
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
