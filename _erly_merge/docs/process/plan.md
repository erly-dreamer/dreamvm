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

**The rizer-tools Pass-12 upstream detour is complete** (both repos
committed). It cleared two things: `rizer-cluster` Session -> `ready` (the
Pass-12 `NodeEngine`'s actual multi-family surface; the audit's Node-vs-Session
framing was corrected in `UPSTREAM-NEEDS-AUDIT.md`), and the `Node::start_X`
Mode-C foundation (start_rpc + NodePeerHandle + a representative
start_process_info_live; ADR-0025 amended and grounded). Both in *Last
completed* / one chunk back. The remaining ~17 `start_X_live` families ship
per-family on demand (ADR-0025 sequencing), not pending work.

**Active: the must-build backlog** the deferral-discipline scrub surfaced --
in-domain features reclassified must-build-before-ready. Highest-value remaining
by tool-builder-test impact:

- Smaller single-feature gaps remaining: `rizer-node` TLS *listener*;
  `rizer-hcr-safety` supervision-tree findings. (Done: `rizer-supervisor`
  `get_callback_module/1`; `rizer-code-server-model` `code:atomic_load/1`;
  `rizer-config` `sys.config` include resolution.) Each: verify the scope-doc
  claim against the code first (the overstatement pattern keeps recurring --
  crashdump-diff claimed scheduler-reductions / typed-allocator-stats /
  typed-MFA data the parent crate does not expose; the supervisor doc claimed
  `get_callback_module` returns `{ok, atom()}` when OTP returns a bare atom;
  the code-server doc framed atomic_load as auto-purging `would_load` when it
  is strict / not_purged; rizer-config already surfaced include *paths* and
  needed only sans-io *resolution*), then build to the real data.
- **Shared `-live` RPC-client base** (architectural; its own thread below) --
  per-instance `rpc_timeout` + async-loop + error patterns land there.

`rizer-callgraph`, `rizer-cluster`, and `rizer-crashdump-diff` are now done;
`rizer-fprof` aggregation already shipped. Each remaining reclassified item is in
its crate's scope doc (pending-implementation / must-build); pull the scope doc
when starting one. Lower-priority parked candidates (`rizer-cover-report`;
anchor-backed destructive-verb wrapper; `supervisor:start_child/2`) and the
OTP-29 / multi-OTP / serde threads remain below.

## Last completed

**`rizer-crashdump-diff` scheduler / allocator / atom-table / stack-trace axes
(must-build chunk).** Closed the four in-domain diff axes the deferral scrub had
reclassified must-build, built to the parent crate's *real* data shapes after
grounding overturned three scope-doc claims: `SchedulerInfo` has no per-scheduler
reductions (run-queue length deltas only); `AllocatorInfo.stats` is untyped
`Vec<(String,String)>` (key->value diff with numeric-or-text `StatChange`, not a
typed mbcs/sbcs schema); `StackFrame.mfa` is `Option<String>` (normalise by
stripping ` + offset`, sequence-diff per pid). Added `SchedulerDelta`,
`DirtyRunQueueDelta`, `AllocatorDelta`/`AllocatorStatChange`/`StatChange`,
`AtomTableDelta`, `StackTraceDelta`/`StackChange` + 9 `CrashDumpDiff` fields,
mirroring the existing `EtsTableDelta` keyed-by-identity pattern; all outputs
sorted for determinism. +22 unit tests, +2 proptests, digest regenerated
(`gen-crashdump-diff-fixtures`). Fresh-eyes review clean (3 NITs fixed: the
regression digest only counted `Diverged` stacks so `ProcessAdded`/`Removed` were
invisible on disjoint-pid fixtures -- added `stacks_added`/`stacks_removed` digest
fields, now guarding the 43<->1543 stack delta; stale crate doc; sharpened the
`DirtyRunQueueKind` isolation comment). Scope doc reconciled with the three
corrections noted inline. `just gate` + `cargo test -p rizer-crashdump-diff` green
(49 unit + 6 realfixture + 6 proptest).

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
- **rizer-erldist must-build backlog (toward ready).** The
  scrub reclassified four in-domain features from "deferred" to
  must-build-before-ready (now in the crate's pending-
  implementation section): dynamic node names (DFLAG_NAME_ME
  initiation -- needs probe-side `'named:'` fixture capture plus
  the identity-update wiring the acceptor-side path is missing),
  the inflight traffic-capture hook (ship the obvious
  `Send + Sync` callback; consumer owns buffering), full
  mandatory-flag-set enforcement (DFLAG_DIST_MANDATORY_25 +
  V4_NC), and ALTACT_SIG_SEND (op 37, OTP 28+, in range). The
  encode-direction differential oracle (Open Q10) is the
  test-discipline half. erldist cannot claim `ready` until this
  set lands; FRAGMENTS stays a legitimate expensive-but-bounded
  deferral, and the typed TraceToken is out-of-domain
  (-> future `rizer-seqtrace`).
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
- **Shared `-live` RPC-client base (~18 crates).** The `-live`
  clients each duplicate the RPC-client pattern (own
  `DEFAULT_RPC_TIMEOUT`, own client struct/options) with no shared
  base -- template-propagation. Two in-domain gaps land there
  rather than as blind 18x field-adds: a per-instance configurable
  `rpc_timeout: Duration` (decided shape; OTP's
  per-call-with-default idiom -- `rpc:call/5` per-call override is a
  deferred refinement with a real trigger), and the duplicated
  async-drive-loop + error-mapping. Forcing function met; needs a
  design pass (what abstraction: a `LiveClient` core + per-crate
  typed wrappers?), not a rushed extraction. NB: `NodePeerHandle`
  (ADR-0025) is the *Node-bound* driver; this base is the
  *standalone* one -- relate the two when designing.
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
