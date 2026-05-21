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

No item is in progress (everything committed; `just preflight` green).
The dominant next-work is the **must-build backlog** the deferral-discipline
scrub surfaced (see *Other active threads* -> "Deferral-discipline scrub"):
in-domain features that were deferred behind costumes and are now reclassified
must-build-before-ready. **`rizer-fprof` aggregation is the first one shipped**
(differential oracle vs `fprof:analyse/1`). Highest-value remaining, by how
badly each breaks the tool-builder test:

- **`rizer-callgraph`** literal `apply/3` + letrec-bound-fun + cross-language
  edges (stdlib uses `apply` constantly; the crate is incomplete without it).
- **`rizer-crashdump-diff`** scheduler / allocator / atom-table / stack-trace
  axes (data already in the parent crate; pick the obvious shape).
- **`rizer-node`** TLS *listener*; **`rizer-config`** `sys.config` includes;
  **`rizer-supervisor`** `get_callback_module/1`; **`rizer-code-server-model`**
  `code:atomic_load/1`; **`rizer-cluster`** extended `*InfoKey` variants;
  **`rizer-hcr-safety`** supervision-tree findings (unblocked).
- **Shared `-live` RPC-client base** (architectural; see its own thread) --
  the per-instance `rpc_timeout` + async-loop + error patterns land there.

Each reclassified item is in its crate's scope doc (pending-implementation /
must-build), so pull the scope doc when starting one. Lower-priority parked
candidates (`rizer-cover-report`; anchor-backed destructive-verb wrapper;
`supervisor:start_child/2`) and the OTP-29 / multi-OTP / serde threads remain
below.

## Last completed

**BEAM-fidelity audit round + deferral-discipline steering correction.**
Triaged a 9-crate / ~39-finding independent audit: ~26 fixes landed (etf
creation-byte masking -> reject; tls X.509 chain validation in MutualAuth;
epmd 254-vs-255 cap with upstream-bug filed; erldist am_Empty / atom-cache
no-evict / Latin-1 cookie / monitor DFlags / not_allowed-status / typed
handshake errors / `into_connection_with_remainder` / alive-resolution knob;
erldist-blocking byte-based tick / hidden-peer tick / `send_blocking`
swallow-fix / canonical challenge + mandatory-flag expansion), 4 declines
recorded audit-side, all findings files resolved. Mid-round the maintainer
caught that "no consumer yet / shape uncertain" had become a costume for
shipping incomplete crates; sharpened `scope-and-completeness.md` +
`simplicity.md` + `AGENTS.md` + `triage.md`, then scrubbed every scope doc's
Deferred section (the must-build backlog in *Now* is the output). Two
follow-on cross-cutting audits: encode-direction oracle gap (erldist + rpc,
recorded as their Open Qs) and a false-positives re-scan (caught the -live
timeout flips). `rizer-fprof` aggregation shipped as the first must-build,
differentially proven. Repo de-referenced from the ephemeral audit space
(all `F-NNNN` stripped). `just preflight` green throughout.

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

- **Deferral-discipline scrub (full workspace).** The
  steering correction sharpened `scope-and-completeness.md`:
  "the API shape is uncertain / we need a consumer to anchor
  the design" is now an explicit non-blocker (pre-1.0 shape is
  cheap to change -> ship the most OTP-faithful obvious shape
  now). `simplicity.md` and `AGENTS.md` updated to match; the
  costume rule governs speculative ergonomics only, never
  in-domain functional completeness. Every crate's
  `Deferred (with engineering reason)` section needs a walk --
  each entry justified by undone work, shape-uncertainty, or
  no-anchoring-consumer is either a must-build-before-ready
  item or honestly out-of-domain.
  `scope-and-completeness.md`'s existing "Drift: deferred until
  a consumer surfaces" callout (cprof/eprof control adapters)
  folds into this sweep. **rizer-erldist is done** (mandatory-
  flags flipped to must-build; dynamic-names/inflight-hook/
  ALTACT_SIG moved to pending-implementation; FRAGMENTS kept as
  the lone honest expensive-but-bounded deferral; typed
  TraceToken moved out-of-domain -> future `rizer-seqtrace`).
  The workspace walk is **done**; every in-domain COSTUME is
  reclassified must-build-before-ready in its crate's scope doc
  (the highest-value ones are listed in *Now*; `rizer-fprof`
  aggregation already shipped). The remaining program is building
  them. Reframe-not-reclassify (real blocker, wording fixed):
  `-live` async drive loop (blocked on a future `rizer-erldist-tokio`);
  tls-blocking native-certs (platform CI-matrix gap); epmd-blocking
  auto-reconnect (creation-drift identity blocker). Out-of-domain:
  rizer-app-resource-diff (view-over-view, ADR 0010). Ergonomics
  (leave): cluster-fanout helpers, rpc `async_call` alias, accessor
  sugar. The recurring shape is template-propagation -- the costume
  spread the same way the decode-only oracle did, which is why a
  periodic cross-cutting audit (below) is the real fix.
- **Periodic cross-cutting audits (discipline to establish).**
  Three template-propagated holes surfaced in one session -- decode-
  only oracles, deferral costumes, and the `-live` RPC-client
  duplication -- none caught by per-commit / per-crate review, all
  caught by sweeping one axis across every crate. The buildout
  template spreads holes as faithfully as patterns. Establish a
  periodic inward sweep (sibling to `docs/upstream-footguns.md`,
  which is already "scanned periodically"): seed checklist =
  oracle-direction completeness (both directions for byte-writers),
  deferral-discipline costumes, identity/pattern duplication
  (`TermDescription`, the `-live` client shape), ADR-0010
  misapplication to text scanners. Not loop.md (that is per-commit);
  this is a periodic meta-audit. Decide its exact home + cadence.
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
- **-live family per-call RPC timeout (~19 crates).** The -live
  RPC clients hardcode `DEFAULT_RPC_TIMEOUT` with no per-call /
  per-instance override; declined/deferred on "needs a family-
  wide convention first" -- the shape-uncertainty costume. OTP's
  RPC contract (`rpc:call/4`, `gen_server:call/3`) takes an
  explicit timeout, so this is in-domain, not ergonomics; surfaced
  by the false-positives re-scan (the first scan wrongly held it).
  **Decided shape:** a per-instance configurable default --
  `rpc_timeout: Duration`, builder-set, defaulting to the existing
  `DEFAULT_RPC_TIMEOUT`. The complete usable floor (OTP's
  per-call-with-default idiom minus the per-call arg); per-call
  override (`rpc:call/5` parity) is a documented refinement,
  deferred with a real trigger (a consumer needing mixed timeouts
  on one client). **But the research found the deeper issue:** all
  ~18 -live crates DUPLICATE the RPC-client pattern -- each defines
  its own `DEFAULT_RPC_TIMEOUT`, its own client struct, its own
  options -- with NO shared base. The timeout gap exists 18x
  because the pattern was copied 18x (the same template-propagation
  behind the decode-only oracle and the deferral costumes -- third
  instance this session). So the timeout fix should NOT be a blind
  18x field-add (entrenches the duplication, double-work later); it
  belongs in a **shared -live RPC-client base** that also absorbs
  the duplicated async-drive-loop and error-mapping patterns. That
  base is a real architectural decision (what abstraction: a
  `LiveClient` core + per-crate typed wrappers? how do typed
  methods compose with shared RPC plumbing?) -- forcing function is
  met (18x dup + multiple cross-cutting gaps), but it needs a design
  pass, not a rushed extraction. NEXT: design the shared -live base;
  land `rpc_timeout` + the async-loop + error patterns there.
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
