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

## Now

**`erly-file-host` (DREAM-v0.5 critical-path unblocker).** With the
`erly-node-tokio` seam validation landed (see *Last completed*), the foundational
seam assumption the whole host tier rests on is de-risked, and `erly-file-host`
is the remaining erly-side prep for DREAM's v0.5.

- **`erly-file-host`.** The local `prim_file` / `file_server` host pairing
  `erly-file`'s codec -- the near-term unblocker for DREAM's
  `application:load/1` -> `file:consult` (DREAM Phase 1 consumes it). Real
  `std::fs` I/O at the host tier (allowed per ADR 0028, like `erly-pg-host`'s
  network I/O). Scope doc: `docs/crates/erly-file-host.md`. DoD: a host that
  serves `read_file` / `read_file_info` / `list_dir` / `consult`-shaped reads
  against a `FileRoot`, driven from the node loop.

## Up next

`erly-file-host` (*Now*) is the last erly-side prep for DREAM's v0.5; once it
lands, DREAM resumes (its Phase 0 needs no erly-prep; Phase 1 consumes
`erly-file-host`). The Rust-OTP-service host fleet (`genserver` /
`supervisor-host` / `erly-app-control`, on `NodeSubstrate`) is the post-v0.5
Rust-path work, sequenced later in the wave plan.

Past `erly-file-host`, "work on what's next" reverts to erly's own roadmap.
The queued candidates -- the cross-substrate differential, the wave buildout,
the status-accuracy fleet pass, the latent `Node::exit` bug, per-crate
deferrals -- live in `backlog.md`, prioritised there. Pull the top-ranked item
that fits the moment into *Now* when `erly-file-host` reaches DoD.

## Last completed

**`erly-node-tokio` implements `NodeSubstrate` -- the seam's unproven half
validated.** The `Arc<tokio::sync::Mutex<NodeCore>>` async node now implements
the sync `NodeSubstrate` trait via a `NodeSubstrateGuard` returned by
`Node::substrate().await`: the consumer's drive loop awaits the lock, then calls
the synchronous trait ops on the guard -- the `await` lives in the driver, never
behind a trait method. **The seam held unchanged: no op resisted the
non-blocking shape, and the async node forced NO new trait or `SubstrateEvent`
surface.** That is the validation that mattered -- the whole host tier's premise
("one sync trait serves blocking AND tokio AND BYO") is now proven on a real
async node, not just the blocking node plus a stub. The tokio node adopted the
event model (ADR 0035): inbound `SPAWN_REQUEST`s auto-defer and surface as
`NodeEvent::SpawnRequest`, answered via `Node::reply_spawn_request`; the public
`SpawnHandler` / `SpawnDecision` / `NodeReplyHandle` / `NodeConfig::spawn_handler`
were deleted. Value types (`SendTarget`, gen_call, `Spawn*`) un-forked onto
`erly-node-substrate`. The local link subsystem (`LinkRegistry` + `link` /
`unlink` + EXIT propagation to linked locals, with the OTP `normal`-from-link
rule) and `terminate_local` landed to satisfy the trait; outbound `Link` /
`UnlinkId` wire-send stays deferred, consistent with the existing outbound
`MonitorP` deferral. `erly-erpc-host-tokio` was retrofitted generic over the
trait (mirroring `erly-erpc-host-blocking`): `build(handler_fn)` returns just the
host, the async handler dispatches via `tokio::spawn`, and the realotp
differential drives it through the guard against live OTP `erpc:call/4`. A direct
`NodeSubstrate` contract test drives a real tokio `Node` through the trait
surface. Detail in the git log + the per-crate scope docs + the ADR 0035 tokio
note. Follow-ups it surfaced (the cross-substrate differential, the `Node::exit`
exit-reason bug, the declined effects-core) are in `backlog.md` and
`by-design.md`.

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
