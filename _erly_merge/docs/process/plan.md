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

**Host-fleet `NodeSubstrate` retrofit -- DREAM-pull-sequenced, lead with
`pg-host`.** The seam exists so a host's *logic* runs synchronously on a BYO
scheduler; DREAM is faking that today by wrapping `erly-pg-host-tokio` in a tokio
task with channel bridges (`dreamvm-host-runtime`), which the `-core` retrofit
deletes (see `by-design.md` "What does the `NodeSubstrate` seam abstract"). So
the retrofit is sequenced by DREAM's actual pull, **not** by which extraction is
easiest: `pg-host` is the host DREAM is bridging *now*, so it leads -- extract
`erly-pg-host-core` (sans-io, generic over `NodeSubstrate`) with `-blocking` /
`-tokio` as thin bridges. The crux is reconciling `pg-host-tokio`'s
runtime-specific behaviour (OTP-29 `data_publisher` + legacy peer-broadcast) into
the sans-io core -- a design pass, not a mechanical lift; that design pass IS the
work. `genserver` / `supervisor-host` follow (DREAM's next planned consumers);
the clean `io-host` / `net-kernel-host` drop in priority (no DREAM pull, and the
`-core` pattern is already proven by `file-host` + `code-host`). Mind the
mailbox-owning-host shape (parameterize by the mailbox type `M`, not `S`). The
`pg-host-core` extraction design is **decided** (see `backlog.md`: `PgHost<M>`,
group key `Term`, peer-broadcast moves to the core, peer lifecycle driven by
`NodeUp`/`NodeDown` so the core needs no extra trait).

**In flight (this chunk):** cutting `erly-pg-host-core`. Design fully resolved
against the code (template: `erly-code-host-core` + bridges). Port rules:
tokio's `host.rs`/`protocol.rs` are the superset source; make it sans-io +
generic over `S: NodeSubstrate<Mailbox = M>`; drop `async`; map `node.*` ->
`substrate.*`; `ensure_local` -> `substrate.is_local_pid`; **delete the
`monitor_named` peer-node monitor** (peer-down is `SubstrateEvent::NodeDown`,
peer-discovery is `NodeUp`), so `PeerState.monitor_ref` / `peer_monitor_refs`
go away; `enable_peer_broadcast(substrate, initial_peers: &[NodeName])` + an
`enabled` flag gating the NodeUp-driven discover (the trait has no `peers()`;
bridges supply the set). `handle_event` dispatches Message/MonitorDown/NodeUp/
NodeDown; `handle_peer_message` stays public (oracle asserts its bool). Bridge
asymmetry: blocking routes NodeUp/NodeDown via its `From<MailboxEvent>` impl;
the tokio node delivers peer lifecycle on the **separate** `NodeEvent` stream
(its `MailboxEvent` has no peer variants), so the tokio bridge needs a
`handle_node_event` helper mapping `PeerConnected`/`PeerDisconnected` ->
`NodeUp`/`NodeDown`. Commit sequence: (1) `feat(erly-pg-host-core)` crate +
host + protocol + error + lib + unit tests vs `StubSubstrate` (no oracle); (2)
`test(erly-pg-host-core)` move the differential oracle (fixture + test +
repoint `xtask` `ORACLE_REL`); (3) retrofit `-blocking` bridge; (4) retrofit
`-tokio` bridge; (5) three scope docs + ADR-0005 ready walk. Oracle split out
of (1) per the oracle-bearing-buildout exhaustion rule.

## Up next

Items behind *Now*, all in `backlog.md`:

- **Status-accuracy + readiness fleet pass** (existing top-of-backlog item),
  still including the three `erly-file-host-{core,blocking,tokio}` crates
  (`Status: anticipated`, awaiting the ADR-0005 readiness walk + deferred-oracle
  sign-off). The newly-graduated `erly-node-substrate-conformance` shipped its
  scope doc `ready` with this chunk (test-only infra, like `erly-otp-harness`),
  so it is NOT part of this pass.
- **Tokio node: structured `MailboxEvent::GenCall` + `From<MailboxEvent>`**
  (new). `erly-node-tokio` delivers inbound `'$gen_call'` as a raw `Message`
  with no structured event, so every substrate-generic gen_call host on tokio
  (file-host today; genserver / supervisor-host next) must re-decode with
  `decode_gen_call`. Mirroring the blocking node's structured gen_call event
  removes the duplication. An enabler for the harder tokio host retrofits in
  *Now*. Detail in `backlog.md`.

The Rust-OTP-service host fleet (`genserver` / `supervisor-host` /
`erly-app-control`, on `NodeSubstrate`) remains the post-v0.5 Rust-path work,
sequenced later in the wave plan.

## Last completed

**Cross-substrate behavioural differential -- the `NodeSubstrate` conformance
battery.** Graduated the ADR-0034 de-risking spike crate into
`erly-node-substrate-conformance` (the `StubSubstrate` it houses is load-bearing
across ~10 host-crate test suites; reclassified as test-only infra excluded from
the layer map, alongside `erly-otp-harness`). Added the conformance battery -- the
executable spec of `NodeSubstrate`: an identity-free `Observed` mailbox-outcome
vocabulary, a `ConformanceSubject` seam (substrate + a mailbox-draining
normalizer), and `run_identity` / `run_signals` / `run_all` scenario tiers. Each
scenario *pins* the OTP-correct value (not merely pairwise agreement), so a
shared regression fails too. The signal tier covers monitor-DOWN, trap delivery,
the forcing-function `normal`-from-link survival rule, link-kill cascade, unlink,
and demonitor. Both `erly-node-blocking` and `erly-node-tokio` run the full
battery via a `tests/conformance.rs` whose only substrate-specific code is
`observe` -- normalizing the blocking slot-death `Err(Killed)` vs the tokio
in-band `Killed` event into one shape. Post-v0.5 DREAM runs the same battery
against its own impl.

**...and the exit-signal-rules fix it immediately drove.** The pinned battery
caught both nodes sharing a wrong answer (`exit(Pid, normal)` to a non-trapping
process wrongly killed; the untrappable `kill` mishandled -- tokio neither
rewrote `kill` -> `killed` nor bypassed `trap_exit`), failing-first on both. Fix:
re-applied the previously-reverted unified exit-signal helper to both nodes
(`normal` ignored, `kill` -> `killed`, `kill` bypasses trap; one
`dispatch_exit_to_local` for all callers, redundant `dispatch_exit2_to_local`
gone), and -- the piece the reverted attempt lacked -- migrated the
`erly-supervisor-host-blocking` tests off their `exit(child, normal)` abuse onto
`terminate_local(child)`, the OTP-faithful normal-completion mechanism (the host
observes children via monitor `DOWN`, so it was never coupled to the bug). The
"missing reason-carrying primitive" the revert feared was unnecessary: for
non-normal `R`, `exit(P, R)` and "completed with R" are observationally
identical. The battery now pins all three exit-signal rules. One residual in
`backlog.md` Known bugs: blocking's `is_process_alive` reports `true` for a
killed-but-undrained slot (a mailbox-lifecycle question, not a signal-rule one;
low-stakes).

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
