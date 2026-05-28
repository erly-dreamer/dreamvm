# erly plan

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

**OTP 29 adoption (deliberate pin bump; supported range 26-29)** is
the top of the queue. We have already spent time making the workspace
behave against OTP 29, but the deliberate adoption pass is still
parked even though stewardship says no silent OTP-version drift: the
canonical BEAM reference in `mise.toml` is still 28.3, the bundled
`erly_companion` matrix stops at OTP 28, and several deferrals are
explicitly tagged "unblocks at OTP 29." This chunk makes OTP 29 the
actual pinned reference and burns down the work that move unlocks.

Definition of done for this chunk:
- `mise.toml` pins Erlang 29.x and the matching Elixir build.
- Every `OTP 29` entry in `docs/process/otp-pin-bump.md` is either
  landed or rewritten as a narrower residual follow-up with an
  explicit engineering reason.
- `erly-companion-beams` bundles an OTP-29 `.beam`, keeping the
  companion matrix aligned with the declared peer range.
- Affected fixtures, oracles, and generated corpora are regenerated
  against the new pin, with any surfaced OTP-29 drift either fixed in
  the same pass or routed into scope docs / *Open questions*.
- `plan.md` is synced to name the next post-bump blocker.

Immediately next once the pin-bump chunk lands: the async acceptor-path
handshake fix in `erly-erldist-tokio`, then the remaining gated
concurrency follow-ups.

### Carried-forward follow-ups (gated, with engineering reasons)
- **Async acceptor-path handshake bug** in `erly-erldist-tokio`
  (`#[ignore]`'d test at
  `crates/erly-erldist-tokio/tests/realotp.rs::listener_accept_no_epmd`).
  Initiator works; the listener-accept handshake is broken.
  **Unblocks:** Mode B/C in `erly-node-tokio`; real
  `Defer(handler)` wiring for every `-host-tokio` crate.
  **Queue position:** first post-OTP-29-adoption blocker.
- **`erly-dist-pool-blocking` thread-per-peer re-architecture**
  per ADR 0030: adapter `waker()` + per-peer thread + remove
  `tick` + add `with_peer` / `fan_out` / `poll_events` /
  `shutdown`. Consumer migration affects `erly-cluster-fanout`,
  `erly-cover-blocking`, `erly-anchor`, possibly
  `erly-node-blocking`. **Trigger:** before promoting the
  blocking pool to `Status: ready`.
- **Host-tokio Mode A scaffolding** (one crate today):
  `erly-erpc-host-tokio` ships a `SpawnHandler` that returns
  `Reply(default_refused())` with `#[allow(dead_code)]`
  `PendingEntry` / `results_tx` plumbing. **Unblocked by:** the
  async-acceptor fix above. Handler then flips to
  `Defer(handle)` mirroring `erly-erpc-host-blocking`.
- **Wave 4 remaining (2 crates):**
  - `erly-eprof-tokio` -- gleader-discipline async wrapper. An
    earlier attempt left borrow-checker errors on the
    `tokio::sync::Mutex` guard's double-`&mut`. Re-attempt with
    `adapter` and `rpc` in separate `Mutex` cells (or via
    take-then-put) instead of one wrapping `Mutex<(adapter, rpc)>`.
  - `erly-cover-tokio` -- capstone lifecycle wrapper. Native-path
    async session can ship now; form-patch and `ClusterCoverSession`
    paths wait on `erly-anchor-tokio` and async
    `erly-cluster-fanout`.
- **`erly-dist-pool-tokio-local`** (Pattern G: per-core `LocalSet`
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
- **OTP-`inet_tls` inbound differential test (erly-node-blocking).** Deferred:
  the TLS-accept path is proven by a real erly-TLS-client loopback test
  and the TLS/dist protocol is OTP-validated in `erly-erldist-tls-blocking`,
  but an OTP-peer-dials-in-over-`inet_tls` differential needs TLS-dist
  OTP-node support in `erly-otp-harness` (its own infra task). Trigger:
  that harness support lands. (In the erly-node-blocking scope doc's Deferred.)
- **Phase 9.5 sequence.** Nine ADR-0017 BIF-query pairs +
  three lifecycle wrappers shipped. Two BIFs deferred with
  documented unblock triggers (`supervisor:which_child/2` --
  OTP-28+ only; `net_kernel:nodes_info/0` -- opaque internal
  record). `erly-crashdump-trigger` parked on peer-crashdump-
  channel design conversation.
- **Multi-OTP fixture infrastructure + CI matrix.** Shared
  helpers landed; adoption opt-in per crate via `--otp <vsn>`
  pattern in `docs/stewardship/multi-otp-fixtures.md`. Drift
  findings accumulated across edoc, behaviours, supervisor,
  exdoc. The deferred multi-version CI matrix (needs
  `.github/workflows/matrix.yml`, a `just preflight-matrix`
  recipe, a per-version `oracles/fixture-compile/` oracle) is
  likely to be promoted by the buildout itself.
- **Serde adoption (ADR 0014).** Shipped on erly-symbols,
  erly-crashdump, erly-etf, erly-trace-events, plus
  fprof's siblings. Remaining candidates wait for a non-test
  consumer.
- **`erly-project-probe/gleam_demo` third-party drift.**
  Committed `build/packages/glisten` uses `list.range/2`
  which no longer exists in `gleam_stdlib`; filtered out by
  `check-fixtures-compile` today. Needs an upstream-version-
  pinned regeneration pass eventually. Not blocking.
- **Analysis substrate.** `erly-types` + `erly-spec-lower` +
  `erly-types-stdlib` are ready. The tier above (`erly-ir`,
  IR-callgraph, signature inference) is shaped-now / built-at-
  wiring per design doc 04; unscheduled, awaits forcing function.
  `erly-beam-disasm` Type-chunk: lattice exists,
  beam_types decode is its own work-unit.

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

- **First foundation crate to hit 1.0.** `erly-etf` is the
  confirmed leading candidate (exercised without surface gaps
  across phases 3, 6, and 7). Trigger: a consumer that wants
  the SemVer / Hyrum's Law contract ADR 0007 names. Revisit
  when one appears.
- **Foundation-buildout open questions.** `erly-dist-pool-blocking`
  parallel fan-out trigger (which workload makes the benchmark
  fair) remains the only load-bearing one. `erly-node-blocking` Mode C
  concurrency is resolved per ADR 0023 (consumer-controlled
  deferred replies; erly-node-blocking owns no executor). `erly_companion`
  deployment is resolved: bundled `.beam` matrix per peer-OTP
  major via `erly-companion-beams`, with rebar3 / mix.exs `.erl`
  publication for consumers who want the source path.
- **`LowLevelInstruction` consolidation.** erly-relup defines
  a strict-subset enum; erly-appup defines a unified enum.
  Reconciliation earns its place when a downstream consumer
  (e.g. rizer-hcr-safety in rizer-tools) confirms which
  representation consumers prefer.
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
  Likewise, threading the reason through `erly-rpc` ->
  `DriveError::NodeDown` -> the `-live` wrappers' `NodeDown` was
  scoped out (deep ripple, marginal value); revisit if a consumer
  needs to branch on the reason from inside a `-live` call.
- **`erly-logger-events` shape.** Candidate phase-9 crate for
  parsing OTP `logger` event maps + SASL reports + legacy
  `error_logger` formats. Earns its place when the boundary is
  settled; add to roadmap once the scope is named.
- **erldist oracle residual variance in 4 scenarios.** The four
  non-deterministic oracle scenarios are a known deferred item.
  Detail in `docs/crates/erly-erldist.md` Open Q8 and
  `crates/xtask/src/oracle/erldist_canon.rs`.
Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.
