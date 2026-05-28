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

**Async deferred spawn replies and refusal cleanup.** The tokio
node now has Mode B/C listener and EPMD registration support. The
next active work is the spawn-request layer that was deliberately
left blocked: add async deferred spawn replies to
`erly-node-tokio`, then flip `erly-erpc-host-tokio` from its
refusal scaffold to live `SpawnDecision::Defer` dispatch. In a
separate small fix, clean up the remaining
`erly-erldist-blocking` `unknown@unknown` accept-refusal
fabrication so blocking matches the tokio refusal shape.
Scope docs: `docs/crates/erly-node-tokio.md`,
`docs/crates/erly-erpc-host-tokio.md`, and
`docs/crates/erly-erldist-blocking.md`.

Definition of done for this chunk:
- `erly-node-tokio` has blocking-parity async deferred spawn
  reply machinery: `SpawnDecision::Defer`, a spawn request handle,
  a node reply handle, and `SPAWN_REPLY` send with link / monitor
  flags.
- `erly-node-tokio` routes inbound `SPAWN_REQUEST` messages to the
  configured `SpawnHandler` and emits a deferred-spawn event for
  host crates.
- `erly-erpc-host-tokio` valid `erpc:execute_call/4` requests
  return `SpawnDecision::Defer`; handler futures run on tokio tasks,
  and `drain_results` delivers `{Ref, return | error, Result}` via
  the node.
- Real OTP `erpc:call/4` into a visible tokio node returns the
  handler result.
- `erly-erldist-blocking` no longer fabricates `unknown@unknown`
  on accept-refusal paths where the peer name is unavailable, or
  the remaining API blocker is documented in its scope doc.
- `just preflight` is green. Run `just preflight-matrix` before
  release, since it is the release-readiness gate.

### Carried-forward follow-ups (gated, with engineering reasons)
- **`erly-dist-pool-blocking` thread-per-peer re-architecture**
  per ADR 0030: adapter `waker()` + per-peer thread + remove
  `tick` + add `with_peer` / `fan_out` / `poll_events` /
  `shutdown`. Consumer migration affects `erly-cluster-fanout`,
  `erly-cover-blocking`, `erly-anchor`, possibly
  `erly-node-blocking`. **Trigger:** before promoting the
  blocking pool to `Status: ready`.
- **Host-tokio deferred-spawn scaffolding** (one crate today):
  `erly-erpc-host-tokio` ships a `SpawnHandler` that returns
  `Reply(default_refused())` with `#[allow(dead_code)]`
  `PendingEntry` / `results_tx` plumbing. **Trigger:** async
  deferred spawn replies in `erly-node-tokio`. Handler then flips
  to `Defer(handle)` mirroring `erly-erpc-host-blocking`.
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

**`erly-node-tokio` Mode B/C connection substrate.** The async node
now has `Node::start` for EPMD-registered Mode C nodes,
`Node::start_no_epmd` for Mode B tests / external registration,
and `Node::listen_addr` for discovering the bound listener port.
The accept loop owns the tokio dist listener, keeps EPMD
registration alive, splits TCP accept from handshake completion,
and registers accepted peers as inbound before reusing the same
per-peer drive task as outbound connections. Mode B loopback tests
cover inbound peer registration and remote-name mailbox delivery;
the Mode C test proves EPMD lookup can connect to the registered
tokio node. `erly-erpc-host-tokio` is updated to document the real
remaining blocker: async deferred spawn replies are not implemented
yet, so the host stays on `Reply(default_refused())`.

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
- **Multi-OTP fixture follow-through.** `otp-matrix.toml`,
  harness version selection, Elixir version selection,
  companion-beam matrix generation, and `just preflight-matrix`
  are wired. Remaining work is per-crate adoption when a fixture
  family needs row-specific committed artifacts, using
  `docs/stewardship/multi-otp-fixtures.md` as the pattern.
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
  `erly-beam-disasm` resolves the external `Type` chunk summary;
  lowering into full `beam_types` semantics remains its own
  work-unit.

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
