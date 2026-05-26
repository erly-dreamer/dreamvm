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

**Async acceptor-path handshake fix in `rizer-erldist-tokio`** is the
top of the queue. Its `#[ignore]`'d test
(`tests/realotp.rs::listener_accept_no_epmd`) is the single largest
unblock left in the workspace: it gates Mode B/C in
`rizer-node-tokio`, which gates real (non-scaffolding) wiring for
every `-host-tokio` crate. The initiator path is solid; the bug is
specifically on the listener accept side.

The concurrency buildout otherwise landed end-to-end (Waves 0-9
complete; Wave 10's pool-multiplexing item landed; the other two
Wave-10 items stay deferred-with-trigger). Detail is in the git log
and in `docs/process/concurrency-buildout-plan.md`; this section
only names the next thing.

### Carried-forward follow-ups (gated, with engineering reasons)
- **Async acceptor-path handshake bug** in `rizer-erldist-tokio`
  (`#[ignore]`'d test at
  `crates/rizer-erldist-tokio/tests/realotp.rs::listener_accept_no_epmd`).
  Initiator works; the listener-accept handshake is broken.
  **Unblocks:** Mode B/C in `rizer-node-tokio`; real
  `Defer(handler)` wiring for every `-host-tokio` crate.
- **`rizer-dist-pool-blocking` thread-per-peer re-architecture**
  per ADR 0030: adapter `waker()` + per-peer thread + remove
  `tick` + add `with_peer` / `fan_out` / `poll_events` /
  `shutdown`. Consumer migration affects `rizer-cluster-fanout`,
  `rizer-cover-blocking`, `rizer-anchor`, possibly
  `rizer-node-blocking`. **Trigger:** before promoting the
  blocking pool to `Status: ready`.
- **Host-tokio Mode A scaffolding** (one crate today):
  `rizer-erpc-host-tokio` ships a `SpawnHandler` that returns
  `Reply(default_refused())` with `#[allow(dead_code)]`
  `PendingEntry` / `results_tx` plumbing. **Unblocked by:** the
  async-acceptor fix above. Handler then flips to
  `Defer(handle)` mirroring `rizer-erpc-host-blocking`.
- **Wave 4 remaining (2 crates):**
  - `rizer-eprof-tokio` -- gleader-discipline async wrapper. An
    earlier attempt left borrow-checker errors on the
    `tokio::sync::Mutex` guard's double-`&mut`. Re-attempt with
    `adapter` and `rpc` in separate `Mutex` cells (or via
    take-then-put) instead of one wrapping `Mutex<(adapter, rpc)>`.
  - `rizer-cover-tokio` -- capstone lifecycle wrapper. Native-path
    async session can ship now; form-patch and `ClusterCoverSession`
    paths wait on `rizer-anchor-tokio` and async
    `rizer-cluster-fanout`.
- **`rizer-dist-pool-tokio-local`** (Pattern G: per-core `LocalSet`
  / `LocalAsyncAdapter` variant). Deferred-with-trigger:
  a thread-per-core consumer surfaces a concrete shape.
- **Wave 10 deferred-with-trigger:** `tokio-console` integration
  polish; single-threaded async pool variant refinements. Each
  revisits when its workload trigger fires.
- **Wave 8 / Wave 9 scope-reductions** documented per-crate:
  global-host's cluster-wide lock-set protocol; io-host's extended
  group-leader behaviour; erpc-host's alias-reply / abandon /
  noconnection; code-host's load_module mutation; pg-host's
  cluster-wide CRDT broadcast.

## Last completed

**Concurrency buildout.** Ten waves (~70 commits) landing the
sans-io / `-blocking` / `-tokio` capability triplet across the
toolbox: rename sweep, shared pool types, async adapter tier,
async pool with `TaskPerPeer` + `Multiplexed` layouts, 15 of 17
async capability clients, async node substrate (Mode A), host
crates for eight locally-participating BEAM protocols in both
runtimes, and the Wave 10 pool-multiplexing item. Detail in
`docs/process/concurrency-buildout-plan.md` and the git log;
remaining gated work is named under *Carried-forward
follow-ups* above.

### Other active threads (parked behind the buildout)

- **Periodic cross-cutting audit -- standing follow-up.** The
  deferral-discipline scrub is done (sharpened `scope-and-completeness` /
  `simplicity` / `AGENTS`; axis-1 ready/must-build now CI-enforced by
  `check-roadmap-status`); `docs/process/periodic-audit.md` is the
  maintainer-triggered standing audit. Honest deferrals still parked with
  real blockers: tls-blocking native-certs (CI-matrix), epmd-blocking
  auto-reconnect (creation drift).
  Per-finding detail (erldist FRAGMENTS, encode-oracle coverage, rpc
  alias-ref) lives in the relevant scope-doc Open questions.
- **OTP-`inet_tls` inbound differential test (rizer-node-blocking).** Deferred:
  the TLS-accept path is proven by a real rizer-TLS-client loopback test
  and the TLS/dist protocol is OTP-validated in `rizer-erldist-tls-blocking`,
  but an OTP-peer-dials-in-over-`inet_tls` differential needs TLS-dist
  OTP-node support in `rizer-otp-harness` (its own infra task). Trigger:
  that harness support lands. (In the rizer-node-blocking scope doc's Deferred.)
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
  likely to be promoted by the buildout itself.
- **Serde adoption (ADR 0014).** Shipped on rizer-symbols,
  rizer-crashdump, rizer-etf, rizer-trace-events, plus
  fprof's siblings. Remaining candidates wait for a non-test
  consumer.
- **`rizer-project-probe/gleam_demo` third-party drift.**
  Committed `build/packages/glisten` uses `list.range/2`
  which no longer exists in `gleam_stdlib`; filtered out by
  `check-fixtures-compile` today. Needs an upstream-version-
  pinned regeneration pass eventually. Not blocking.
- **Analysis substrate.** `rizer-types` + `rizer-spec-lower` +
  `rizer-types-stdlib` are ready. The tier above (`rizer-ir`,
  IR-callgraph, signature inference) is shaped-now / built-at-
  wiring per design doc 04; unscheduled, awaits forcing function.
  `rizer-spec-diff` per-position data: trigger met (PrimedType
  pattern proven in diarizer); hoist vs local-echo decision
  deferred. `rizer-beam-disasm` Type-chunk: lattice exists,
  beam_types decode is its own work-unit.

## Recent discoveries

(empty -- prior discoveries routed to scope docs / by-design / git
log; see the *Update protocol* note above on the loop's expected
state for this section.)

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
- **Foundation-buildout open questions.** `rizer-dist-pool-blocking`
  parallel fan-out trigger (which workload makes the benchmark
  fair) remains the only load-bearing one. `rizer-node-blocking` Mode C
  concurrency is resolved per ADR 0023 (consumer-controlled
  deferred replies; rizer-node-blocking owns no executor). `rizer_companion`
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
- **rizer-spec-diff per-position consumer-facing data.** Trigger
  met (`rizer-types` shipped + the PrimedType serializable-projection
  pattern is proven in diarizer-types). Open design choice: hoist
  `PrimedType` into a rizer crate or define a spec-diff-local echo.
  Detail in `docs/crates/rizer-spec-diff.md`. Listed under *Up next*.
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
