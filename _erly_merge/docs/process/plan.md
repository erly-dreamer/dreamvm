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

**Retrofit the already-built host crates onto `NodeSubstrate` (ADR 0034
follow-on).** The seam + de-risking spike have landed (see *Last
completed*). The next chunk re-targets the existing host crates from a
concrete `&mut Node` to `&mut impl NodeSubstrate`, so the seam gains real
consumers (the spike's `EchoHost` is trivial by design) and the
relapse-to-concrete-`Node` failure mode is closed while the seam is
fresh. This is the validation that matters: a real supervisor /
gen_server / pg host driven through the trait stresses the event surface
the trivial spike did not.

**`erly-genserver-blocking` pilot DONE (landed) -- it settled the
recipe.** The retrofit pattern the remaining hosts follow:
- Generic surface (`spawn_genserver` / `dispatch_event` / `apply_outcome`)
  takes `S: NodeSubstrate`; the reply / spawn / teardown I/O goes through
  the trait. The concrete blocking driver (`run_drive_loop`, which WAITS
  on the concrete `Mailbox`) stays concrete -- that is what "-blocking"
  means; a foreign substrate writes its own loop over the generic
  `dispatch_event` + `apply_outcome`.
- Host events come from `SubstrateEvent` (in `erly-node-substrate`); the
  blocking driver maps `MailboxEvent -> SubstrateEvent` via the
  `From` bridge in `erly-node-blocking::substrate_event`.
- Crate error becomes generic over `S::Error` (`GenServerError<E>` with
  `Substrate(#[source] E)` -- typed source preserved, not stringified).
- The seam gained exactly what the host forced, recorded in the
  `erly-node-substrate` scope doc: `SubstrateEvent::SysCall`, the lifted
  `SystemMessage`, and `NodeSubstrate::terminate_local` (the spawn
  teardown counterpart, needed for OTP-faithful `gen_server:init_it`
  init-failure cleanup over any substrate).

Remaining (blocking hosts; only `erly-node-blocking` implements the trait
today -- tokio waits on `erly-node-tokio`'s impl):
- `erly-supervisor-host-blocking` -- **DONE** (the hard one; see *Last
  completed*). The synchronous shutdown was factored into a resumable
  `PendingTermination` state machine (generic "send exit + record awaited child
  + complete on the fed-in `MonitorDown`") plus a concrete `drive_pending`
  blocking driver that owns the `Mailbox::recv` wait + the `Timeout` deadline
  clock. It forced NO new trait / `SubstrateEvent` extension -- the hardest
  blocking-wait host composes only the existing seam (recorded in the
  `erly-node-substrate` scope-doc extension log as a positive signal). Cross-
  substrate proof landed (`tests/cross_substrate.rs`: a `one_for_all` group
  restart + a `terminate_child` escalation over the spike's `StubSubstrate`).
- `erly-pg-host-blocking` -- **DONE** (third host; see *Last completed*). Forced
  NO seam extension: local-pid enforcement compares against the host's own
  substrate-allocated pid's node (`self_pid.node()`), so no node-name accessor
  was added; the `MonitorDown` departure handler performs no substrate op.
- `erly-global-host-blocking` -- **DONE** (fourth host; see *Last completed*).
  The first to drive a seam extension: two read-only node-state queries
  (`is_process_alive` + `is_local_pid`) -- the OTP `global:where/1` liveness gate
  and the `send` local/remote routing, neither composable from existing ops nor
  derivable from a host-owned self pid (the global host holds none).
- `erly-erpc-host-blocking` -- **DONE** (fifth + last blocking host; the hardest;
  see *Last completed*). It drove the largest seam extension: the inbound
  `SPAWN_REQUEST` sub-protocol now crosses as an event
  (`SubstrateEvent::SpawnRequest` + `reply_spawn_request`, spawn value types
  lifted to `erly-node-substrate`), and `erly-node-blocking`'s synchronous
  `SpawnHandler` install was replaced by the event model (public `SpawnHandler` /
  `SpawnDecision` / `NodeConfig::spawn_handler` deleted). Ratified as ADR 0035.
  The realotp differential passes against real OTP `erpc:call/4`.

**All five blocking hosts are retrofitted; the blocking host retrofit chunk is
COMPLETE.** The tokio hosts wait on `erly-node-tokio` implementing
`NodeSubstrate`
(its `Arc<Mutex<NodeCore>>` model) -- a sub-task sequenced when the
blocking retrofit settles the trait surface.

**Strongly consider pulling `erly-node-tokio implements NodeSubstrate` AHEAD of
breadth work (`erly-file-host`, more hosts).** The whole seam premise -- "one
sync trait serves blocking AND tokio AND BYO" -- is currently proven only for
blocking + a hand-written stub. The `Arc<Mutex<NodeCore>>` async model is the
unvalidated half, and it is the assumption the entire host tier rests on. If
some op (or the cancellation story) resists the async shape, it forces a seam
change that ripples back through all five retrofitted hosts -- cheaper to learn
now than after more hosts pile on. The trait surface just got simpler (the
`ReplyHandle` cut), so this is a good moment.

Definition of done:
- The blocking host crates are generic over `NodeSubstrate`; no concrete
  `&mut Node` bound remains on their public host constructors.
- Any trait / `SubstrateEvent` extension a real host forced is reflected
  in the scope doc, and the spike still compiles + passes.
- `cargo test --workspace` + `just preflight` green.

Also reconcile DREAM-consumed crates' Status (the status-drift discovery
below) -- the hosts DREAM links must read a Status that matches reality.

## Up next

The next active work. `erly-file-host` is the DREAM-v0.5 critical-path
unblocker; pull it ahead of the host retrofit if DREAM resumption is the
priority. Both unblock DREAM resuming against settled assumptions.

- **`erly-file-host` (second DREAM-prep item; after the seam).** The
  local `prim_file` / `file_server` host pairing `erly-file`'s codec --
  the near-term unblocker for DREAM's `application:load/1` ->
  `file:consult` (DREAM Phase 1 consumes it). Real `std::fs` I/O at the
  host tier (allowed per ADR 0028, like `erly-pg-host`'s network I/O).
  Scope doc: `docs/crates/erly-file-host.md`. DoD: a host that serves
  `read_file` / `read_file_info` / `list_dir` / `consult`-shaped reads
  against a `FileRoot`, driven from the node loop.

**These two items are the complete erly-side prep for DREAM's v0.5.**
Once they land, DREAM resumes (its Phase 0 needs no erly-prep; Phase 1
consumes `erly-file-host`). The Rust-OTP-service host fleet (`genserver`
/ `supervisor-host` / `erly-app-control`, on `NodeSubstrate`) is the
post-v0.5 Rust-path work, sequenced later in the wave plan -- not part of
the v0.5 prep. "Work on what's next" past these two reverts to erly's own
roadmap (the carried-forward follow-ups + the wave buildout).

### Carried-forward follow-ups (gated, with engineering reasons)
- **`erly-dist-pool-blocking` thread-per-peer re-architecture**
  per ADR 0030: adapter `waker()` + per-peer thread + remove
  `tick` + add `with_peer` / `fan_out` / `poll_events` /
  `shutdown`. Consumer migration affects `erly-cluster-fanout`,
  `erly-cover-blocking`, `erly-anchor`, possibly
  `erly-node-blocking`. **Trigger:** before promoting the
  blocking pool to `Status: ready`.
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
- **`erly-node-tokio` link subsystem + outbound monitor/link
  wire-send** (OTP-parity vs the blocking node). Mirror
  `erly-node-blocking`'s `links.rs` (`link` / `unlink`, EXIT
  propagation, nodedown EXIT), and emit outbound `MonitorP` /
  `DemonitorP` / `Link` / `UnlinkId`. Monitor *nodedown* DOWNs
  (pid + `{Name, Node}`, `noconnection`) are wired; until the
  wire-send lands, remote monitors fire DOWN only on nodedown,
  not on remote-process exit. Also: local-name monitor DOWN on
  local exit, and mailbox-slot cleanup on peer/handle teardown.
  Detail in the `erly-node-tokio` scope-doc Deferred section.
  **Trigger:** the next node-tokio fidelity pass.
- **`erly-node-blocking` inbound-`Exit2` monitor propagation**
  (residual from the spawn-monitor fidelity pass). The two
  larger gaps that pass targeted are now closed: accepted-spawn
  monitors emit remote `MONITOR_P_EXIT` / `PAYLOAD_MONITOR_P_EXIT`
  (so `erly-erpc-host-blocking` round-trips against real OTP --
  proven by its realotp test), and `dispatch_system_message`
  forwards the per-command reply without the `{ok, _}` wrap. What
  remains: `dispatch_exit2_to_local` (inbound peer `EXIT2` /
  `PAYLOAD_EXIT2`) still returns early for an unsubscribed local
  pid before monitor/link propagation -- the `Exit2` counterpart
  of the `dispatch_exit_to_local` fix. Not on the erpc critical
  path. Detail in the `erly-node-blocking` scope-doc Deferred
  section. **Trigger:** a consumer that monitors an unsubscribed
  node-blocking-hosted pid and expects an inbound peer exit to
  fire `DOWN`.

### Discovered follow-ups (investigate; pursue if they improve the design)
These came out of the runtime-sibling sweep after the audit + follow-up wave.
Per-crate detail lands in the relevant scope doc when each is picked up.
- **`erly-node-blocking` scope-doc spawn-API rewrite (ADR 0035 fallout).** The
  `docs/crates/erly-node-blocking.md` scope doc still documents the *removed*
  synchronous spawn API -- `SpawnHandler`, `SpawnDecision`, `SpawnRequestHandle`,
  `NodeReplyHandle`, `NodeEvent::SpawnRequestDeferred`, `NodeConfig::spawn_handler`,
  `Node::reply_handle` -- across ~25 references (config, public-API, event-ref,
  flow, handler-panic, observability, testing sections). ADR 0035 replaced that
  with the event model (`NodeEvent::SpawnRequest` + `Node::reply_spawn_request`
  by ref, no handler, no reply handle) but the erpc + node-substrate scope docs
  were updated, not this one. `check-scope-docs` validates structure, not API
  accuracy, so it passed. A focused rewrite of the doc's spawn/handler sections;
  the design contract must match the code. (Found during the ReplyHandle cut.)
- **No-spawn-consumer hang + `spawn_defer_timeout` (event-model consequence).**
  In the event model a Node with no spawn-handling consumer no longer
  auto-refuses an inbound `SPAWN_REQUEST` (the old `spawn_handler: None` path
  did); it stashes + surfaces the event, and if nobody replies the peer's
  `spawn_request` / `erpc:call` hangs until its own timeout or the peer
  disconnects (the stash is pruned on disconnect). erpc always replies, so this
  only bites a Node hosting no spawn consumer that receives an unexpected spawn
  request. ADR 0023 already named `NodeConfig::spawn_defer_timeout:
  Option<Duration>` as the follow-up to auto-refuse stale stashed requests;
  pursue if a consumer surfaces a real hang. Document the behaviour in the
  node-blocking scope doc as part of the rewrite above.
- **`erly-erpc-host-blocking` pool-death observability.** If all worker
  threads die, the host accepts + refuses forever with no signal;
  `JoinHandle`s are never observed. Investigate a health / closed signal.
- **`erly-io-lib` consolidation sweep.** Now a faithful `io_lib:format` /
  `write` renderer exists, sweep for hand-rolled partial term-formatters
  (crashdump / trace / profiler output) that could delegate; pursue only
  where it improves clarity (3rd-use rule, not a forced migration).
- **Scheduled deep lattice proptest run.** `ERLY_TYPES_PROPTEST_CASES`
  exists but no high-count run exercises the long-standing atoms
  (Function / Map) at depth -- two `ImproperList` soundness bugs hid below
  2000 cases. Add a periodic / `preflight-matrix` deep run.
- **`erly-types` `ImproperList` raw-atom invariant.** Soundness depends on
  the raw atom always being wrapped by the ctx constructors (convention,
  not structure); investigate enforcing it structurally (crate-private raw
  ctor / a `SpawnedPid`-style newtype).
- ~~**`erly-erldist-tls-tokio` `VerifyError` stringifies its cause (sibling
  sweep owed).** The `-blocking` sibling now preserves a typed source on
  `VerifyError` (`Arc<dyn Error + Send + Sync>` + `source()` override, kept
  `Clone` for the rustls `OtherError` recovery path). `erly-erldist-tls-tokio`
  defines its OWN `VerifyError` (separate type, its own `config.rs`) that still
  collapses the cert-verification cause to a `String`. Mirror the blocking fix
  so transport-agnostic consumers get the same structured error on both tiers.~~ Resolved: `fix(erly-erldist-tls-tokio): preserve typed VerifyError source via Arc`.
- ~~**`erly-elixir-quoted` drops bare-name arity-0 `def` short-form.**
  `def a, do: 1` (no parens) parses its head as a plain `identifier`, not a
  `call`, so `try_extract_function` misses it -- a completeness gap in the
  already-claimed `do:` short-form support (`def f(x), do: ...` IS captured).
  Bounded fix: extend `try_extract_function` to handle the identifier + `do:`
  keyword head. Not a principled deferral; a to-build.~~ Resolved: `fix(erly-elixir-quoted): capture bare-name arity-0 def/defp short-forms`.
- **`erly-mnesia` differential-oracle coverage for `snmp` + external
  backends (residual).** The `cstruct-fields` fixture + the `kind =
  "cstruct"` / `kind = "node"` oracle entries now differentially cover
  seven of the eight typed `#cstruct{}` fields (`access_mode`,
  `load_order`, `majority`, `local_content`, `user_properties`,
  `frag_properties`, `storage_properties`) and `Cstruct::storage_for_node`
  (including the heterogeneous `hetero` table) against OTP 29. Two residual
  gaps remain, both with a real toolchain blocker rather than an
  authoring-effort gap: (a) a *populated* `snmp` ustruct (needs the `snmp`
  app configured at table creation; fixtures pin only the default `[]`),
  and (b) `Storage::External` per-node classification (needs a committed
  backend plugin module, same blocker as the `external_copies` scope-doc
  deferral). Tracked in the erly-mnesia scope doc's deferred section.
- **Stale `Status: anticipated` on already-implemented crates.** The
  workspace-wide scope-doc accuracy sweep found several crates carrying
  `Status: anticipated` whose code is in fact implemented (observed:
  `erly-global-tokio`, `erly-global-host-blocking`, `erly-global-host-tokio`,
  `erly-genserver-blocking`; likely more). `check-roadmap-status` validates
  ready/must-build coherence but does not flag anticipated-but-implemented, so
  these pass silently. This is NOT a mechanical status flip: promoting a crate
  to `ready` requires walking the ADR-0005 release-readiness checklist
  per crate (DoD, oracle, scope-doc accuracy, performance framing). Track as a
  per-crate readiness pass; do not bulk-flip. A `check-roadmap-status`
  enhancement that cross-checks `Status: anticipated` against the crate having a
  non-stub `src/` would catch the class going forward. **DREAM-consumed
  crates are the sharp edge of this:** crates DREAM actually links
  (`erly-erldist-tokio` reads `anticipated (Wave 2)` but DREAM consumes it;
  likewise `erly-pg-host-{blocking,tokio}`, `erly-global-host-*`,
  `erly-genserver-blocking`, `erly-erpc-host-*`) must have a Status that
  reflects reality. Reconcile each DREAM-consumed crate's documented Status
  against what DREAM links as part of this pass.
Surfaced while reconsidering this batch's design decisions.
- **`erly-erldist-tokio` `SendNetTickFailed` gap.** The tokio dist transport
  emits only `NetTickTimeout` + `ConnectionClosed`; it never emits
  `SendNetTickFailed`, because it batches the keepalive tick into `write_buf`
  with user data (so a flush failure is unattributable). The blocking driver
  + OTP (`dist_util.erl:661`) + ADR 0026 all distinguish it. A fix is being
  attempted (attribute a flush failure to `SendNetTickFailed` only when the
  buffer held just the tick); if it needs a write-architecture change it is
  deferred with that engineering reason. Until closed, the tokio adapter
  cannot produce the `PeerDownReason::SendNetTickFailed` the pool map handles.
- **Duplicated node-level `NodeDownReason` -- DECIDED, deferred.**
  `erly-node-blocking` and `erly-node-tokio` each define a byte-identical
  `NodeDownReason` (`Closed`/`PeerNotResponding`/`TickTimeout`/
  `Error(Arc<dyn Error>)`) plus an identical `From<erly_erldist::NodeDownReason>`
  impl plus a duplicated inline `SendNetTickFailed` error-struct. Three types
  share the name `NodeDownReason` (these two + the distinct dist-level one in
  `erly-erldist`), a real readability hazard.
  **Decision:** rename the node-level type in both `erly-node-blocking` and
  `erly-node-tokio` to **`NodeDownCause`**, leaving `erly-erldist::NodeDownReason`
  as-is. The two node crates are siblings (neither depends on the other) and
  the node-level variant set is a different concern from the dist-level one;
  a new shared crate for a single enum trips the shapeless-new-crates non-goal,
  so the accepted shape is intentional duplication with a disambiguated name.
  This is a public-API rename (workspace-tested, no backcompat obligation
  pre-1.0). Deferred to a future session; detail in the node scope docs.
- **Sibling-repo references in committed docs/rustdoc (POLICY CALL).** ~10
  `crates/*/src` rustdoc comments and ~11 `docs/` files (ADRs 0010/0011,
  design 01/02, several scope docs, by-design, companion, plan) name
  sibling-repo crates as "(in rizer-tools)" -- `rizer-spec-diff`,
  `rizer-cover-report`, `rizer-hcr-safety` -- against
  `feedback_no_outside_repo_paths`, in public rustdoc that ships. The clearest
  instance (`erly-code-server-model::ModuleVersion`, which attributed
  ownership to `rizer-hcr-safety (in rizer-tools)`) is already reworded as the
  template. The rest needs a maintainer policy decision on SCOPE before a
  sweep: src rustdoc + scope docs + plan are clear candidates to scrub; ADRs
  are arguably historical record and the design/architecture docs may
  intentionally describe the erly<->rizer ecosystem split. Do not blind-sweep
  -- it would erase deliberate ecosystem context. Reword preserves intent
  ("a higher-layer spec-diff analyzer") without naming the sibling crate/repo.
- **`erly-erldist-blocking` `send_blocking` close-reason specificity (minor,
  by-design).** The F-0004 inbound-requeue fix means `send_blocking` can now
  return `Err(Closed)` where it previously returned `Err(PeerNotResponding)`
  for a dead-peer-mid-send; the precise cause rides on the next poll's
  `Closed` lifecycle event. Accepted trade-off; noted in by-design.md.

### Deferred to a future session (real remaining features)

Substantial, bounded work items that did not land this session. Each has
a concrete scope-doc home; pull it when picking the item up.

- **`erly-supervisor-host-blocking` buildout to `ready`.** The behaviour
  must-build items have all landed (synchronous shutdown + escalation, the
  `SupervisorEvent` surface, `auto_shutdown`, `try_again_restart` deferred-retry,
  the restarting sentinel; see the scope doc's "Landed (no longer gating)"). The
  one remaining gate is the **ADR-0008 differential oracle against OTP
  `supervisor`**, then the full ADR-0005 readiness walk for the `ready` flip.
  The seam retrofit is done and does not change this. Home:
  `docs/crates/erly-supervisor-host-blocking.md` "Must build before ready".
- **`erly-node-tokio` alias registry + cluster alias path.** Alias minting,
  alias -> pid routing, and `AltactSigSend`/`AliasSend` delivery through the
  registry; unblocks OTP-28+ alias-targeted replies on the node-hosted mailbox
  path. Home: `docs/crates/erly-node-tokio.md` Deferred "Alias-targeted signal
  delivery" entry. The cluster-wide alias path co-homes there; pull the cluster
  scope doc when that side surfaces.
- **`erly-erpc-host-blocking` pool-death observability.** If all worker threads
  exit, the host accepts + refuses forever with no signal; `JoinHandle`s are
  never observed. Trigger: a consumer needing a health / closed signal. Home:
  `docs/crates/erly-erpc-host-blocking.md` Out of scope (see the deferred entry
  added this session).
- **`erly-io-lib` consolidation sweep.** Sweep hand-rolled partial term-formatters
  (crashdump / trace / profiler output) that could delegate to the now-complete
  `io_lib:format` / `write` renderer; pursue where it improves clarity (3rd-use
  rule, not a forced migration). Cross-cutting; plan.md is the natural home.
- **`erly-types` `ImproperList` structural invariant + scheduled deep proptest
  run.** (a) Soundness depends on the raw atom always being wrapped by the ctx
  constructors (convention, not structure); investigate enforcing it structurally
  (crate-private raw ctor / newtype). (b) No high-count proptest run exercises
  `Function` / `Map` atoms at depth; add a periodic / `preflight-matrix` deep run.
  Home: `docs/crates/erly-types.md` Deferred section (see entries added this
  session).
- **ADR-0005 readiness walks for `anticipated`-but-implemented crates.** The
  scope-doc accuracy sweep found `erly-global-tokio`, `erly-global-host-blocking`,
  `erly-global-host-tokio`, `erly-genserver-blocking`, and likely more carrying
  `Status: anticipated` despite having real `src/`. This is NOT a bulk status
  flip: each crate needs the full ADR-0005 release-readiness checklist walk (DoD,
  oracle, scope-doc accuracy, performance framing). Per-crate; the relevant scope
  doc is the home for each.
- **Completeness audit.** The sibling of the just-landed accuracy sweep: verify
  each `ready` crate actually covers its declared domain (over-claimed readiness),
  and determine which of the ~36 `anticipated`-with-`src/` crates are mid-buildout
  vs actually-complete-but-mislabeled. Cross-cutting;
  `docs/process/periodic-audit.md` is the natural runner.
- **`NodeDownCause` rename.** Rename the node-level `NodeDownReason` in
  `erly-node-blocking` and `erly-node-tokio` to `NodeDownCause` to disambiguate
  from `erly-erldist::NodeDownReason`. Public-API rename; workspace-tested;
  pre-1.0 churn is free. See the NodeDownReason decision entry above for
  rationale.

Carried-forward deferred features still in the "Carried-forward follow-ups
(gated)" section above: `erly-node-tokio` inbound LINK subsystem + outbound
monitor/link wire-send; `erly-node-blocking` inbound-Exit2 monitor propagation;
`erly-io-lib` `~p`/`~P` multi-line layout (if separate from the consolidation
sweep above).

## Last completed

**`erly-erpc-host-blocking` retrofit onto `NodeSubstrate` (ADR 0035, fifth + last
blocking host; the hardest -- a whole inbound sub-protocol, not a recipe
retrofit).** erpc was coupled to the entire inbound `SPAWN_REQUEST` subsystem
(synchronous `SpawnHandler` install, `SpawnRequest` / `SpawnResponse` /
`SpawnRequestHandle`, `NodeEvent::SpawnRequestDeferred`, `reply_spawn_request`),
none of which was on the seam. Landed the event-based design: lifted `SpawnMfa` /
`SpawnOpts` / `SpawnRequest` / `SpawnResponse` to `erly-node-substrate`; added
`SubstrateEvent::SpawnRequest` + `NodeSubstrate::reply_spawn_request(&Ref,
SpawnResponse)`; **changed `erly-node-blocking`'s architecture** -- the node now
auto-defers every inbound `SPAWN_REQUEST` (stashes a reply handle keyed by ref,
surfaces `NodeEvent::SpawnRequest`), and the public `SpawnHandler` /
`SpawnDecision` / `NodeConfig::spawn_handler` were **deleted** (erpc was their
only real consumer). Rewrote `ErpcHost`: `build` returns `Self` (no handler to
install), `handle_event<S>` decodes + decides + replies in one place (the old
`Arc<Mutex<SharedState>>` pending map is gone), `drain_results<S>` delivers via
`substrate.exit`, `handle_node_events` is the concrete `Node` bridge;
`ErpcHostError<E>` generic. Ratified as ADR 0035; node-substrate extension log +
scope docs updated. A subagent rewrote the node-blocking spawn tests to the event
model (and correctly deleted the now-impossible drop-guard test + adapted the
orphaned `handler.rs` test fixture). The 27-file `NodeConfig { spawn_handler:
None }` literal sweep landed (tokio configs untouched -- tokio keeps its own
`SpawnHandler` until its own reconciliation). Diagnosed + fixed a realotp
test-counting artifact (the event model drains during `rpc_call`'s pump, which
the old `total_drained` local missed -- now a shared counter). **The realotp
differential passes against real OTP `erpc:call/4`** (live, not skipped); all
node-blocking + erpc tests green. `NodeEvent::SpawnRequest` boxes its payload
(clippy `large_enum_variant`).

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

- **MSRV CI gate (follow-up).** The declared MSRV was bumped 1.85 -> 1.88
  (ADR 0033 amendment) to match the workspace's pervasive let-chain use, but
  there is still no CI lane enforcing it (`just preflight` builds on the dev
  toolchain). Add a `cargo +1.88 check` / `cargo-msrv` lane so the declared
  floor is enforced, not just asserted, and future drift is caught.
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
  Reason threading to `NodeDown` is now *done on the async path*:
  `erly-rpc-tokio` carries the real `ClosedReason`
  (`NetTickTimeout` / `Graceful` / `SendNetTickFailed` /
  `ConnectionClosed`) to `AsyncClient`'s `NodeDown` via a
  `CallOutcome::Closed(reason)` waker payload. The *blocking*
  `-live` path still folds to a bare `NodeDown` (the deep-ripple
  threading was scoped out there); revisit if a consumer needs to
  branch on the reason from inside a blocking `-live` call.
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
