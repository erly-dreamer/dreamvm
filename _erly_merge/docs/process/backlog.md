# erly backlog

The durable queue: decided-but-not-yet-done work that is **not** the
current focus. The rolling plan -- *Now* plus the immediately-next item --
lives in `plan.md`; this doc holds everything queued behind it.

Division of labour:

- **Per-crate engineering detail** lives in each crate's
  `docs/crates/<name>.md` *Deferred* / *Out of scope* section. That is the
  source of truth and where an agent working the crate will find it in
  context. This doc carries a one-line **survey pointer** per such item so
  there is a single place to triage "what is queued," without duplicating
  the detail (and letting it drift).
- **Cross-cutting work** (no single scope-doc home) lives here in full.
- **Genuine open questions** (undecided, not yet committed work) stay in
  `plan.md` *Open questions*; this doc is decided-not-done only.

**Grooming rides `docs/process/periodic-audit.md`** (the backlog-hygiene
axis): close done, delete stale, promote ripe, and force the question on
anything parked N audits running with no movement and no trigger -- it is
either out-of-domain-permanent or it gets scheduled. Without that grooming
this doc becomes a graveyard.

## Cross-cutting work

- **Cross-substrate behavioural differential -- DONE (battery landed).** Built
  as `erly-node-substrate-conformance`'s conformance battery (`run_all` over a
  `ConformanceSubject`): identity/registry + the full exit/link/monitor/terminate
  signal rule set, run against both `erly-node-blocking` and `erly-node-tokio`
  (and, post-v0.5, DREAM's own impl). Each scenario *pins* the OTP-correct value,
  so a shared regression fails too, not only a divergence -- which is exactly how
  the battery drove the exit-signal-rules fix (it caught both nodes sharing the
  wrong `exit(Pid, normal)` / `kill` answer; failing-first, then green). All
  three exit-signal rules (`normal` ignored, `kill` -> `killed`, `kill` bypasses
  trap) are now covered. Coverage not yet exercised (follow-up, in the scope
  doc's deferred list): `send` / `reply_gen_call` / `reply_spawn_request`
  round-trips and monitor-by-name.

- **Status-accuracy + readiness fleet pass.** Three facets of one
  workspace-wide concern: (a) several crates carry `Status: anticipated`
  despite having real `src/` (observed: `erly-global-tokio`,
  `erly-genserver-blocking`; likely more); (b) each needs the full ADR-0005
  readiness-checklist walk (DoD, oracle, scope-doc accuracy, performance
  framing) to flip to `ready` -- NOT a bulk status flip; (c) the sibling
  completeness audit -- verify each `ready` crate actually covers its
  declared domain (over-claimed), and which `anticipated`-with-`src/`
  crates are mid-buildout vs complete-but-mislabeled.
  `check-roadmap-status` validates ready/must-build coherence but does not
  flag anticipated-but-implemented; an enhancement that cross-checks
  `Status: anticipated` against a non-stub `src/` would catch the class.
  **DREAM-consumed crates are the sharp edge:** crates DREAM links
  (`erly-erldist-tokio`, `erly-pg-host-{core,blocking,tokio}`,
  `erly-global-host-*`, `erly-genserver-blocking`, `erly-erpc-host-*`) must
  have a Status that reflects reality. The three
  `erly-pg-host-{core,blocking,tokio}` and three
  `erly-global-host-{core,blocking,tokio}` crates shipped `Status: ready
  candidate` (like the `code-host` / `file-host` `-core` families) and join
  this pass for the deliberate `ready` flip; do it coherently across the
  host fleet, not piecemeal.
  `docs/process/periodic-audit.md` is the natural runner.

- **`erly-io-lib` consolidation sweep.** Now a faithful `io_lib:format` /
  `write` renderer exists, sweep hand-rolled partial term-formatters
  (crashdump / trace / profiler output) that could delegate; pursue only
  where it improves clarity (3rd-use rule, not a forced migration). Also the
  `~p`/`~P` multi-line layout work if separate from this sweep.

- **`NodeDownCause` rename.** `erly-node-blocking` and `erly-node-tokio` each
  define a byte-identical node-level `NodeDownReason` (plus identical
  `From<erly_erldist::NodeDownReason>` and an inline `SendNetTickFailed`
  struct); three types share the name `NodeDownReason` (these two + the
  distinct dist-level one), a readability hazard. **Decision:** rename the
  node-level type in both to `NodeDownCause`, leaving
  `erly-erldist::NodeDownReason` as-is. The two node crates are siblings; a
  shared crate for one enum trips the shapeless-new-crates non-goal, so the
  accepted shape is intentional duplication with a disambiguated name. Public
  -API rename; workspace-tested; pre-1.0 churn is free.

- ~~**Tokio node: structured `MailboxEvent::GenCall` + `From<MailboxEvent>`.**~~
  **DONE.** `erly-node-tokio` now decodes inbound `'$gen_call'` and
  `{system,...}` messages into structured `MailboxEvent::GenCall` /
  `MailboxEvent::SysCall` variants before mailbox delivery (mirroring
  `erly-node-blocking`), and ships `From<MailboxEvent> for SubstrateEvent` in
  `erly-node-tokio::substrate_event`. The sys-message decode helpers were lifted
  to `erly-node-substrate` (shared by both node siblings). The tokio bridges
  (`erly-file-host-tokio`, `erly-code-host-tokio`) now call
  `SubstrateEvent::from(event)` without re-decoding, symmetric with the blocking
  bridges. `erly-genserver-tokio` added a `GenCall` arm. The `by-design.md`
  asymmetry entry is updated (historical note + dist-peer-only invariant
  preserved).

- **Host-fleet `NodeSubstrate` retrofit -- incomplete and under-tracked
  (DREAM-blocking).** ADR 0034 mandates every host be generic over
  `NodeSubstrate` so a BYO runtime (DREAM) consumes them by implementing the
  trait once. Only part of the fleet got there. Current matrix (verified by
  grepping `NodeSubstrate` in each `*-host-*/src`):
  - **Generic (done):** `erly-erpc-host-{blocking,tokio}`, and the
    `erly-genserver`, `erly-supervisor-host`, `erly-file-host`,
    `erly-code-host`, `erly-pg-host`, `erly-io-host`, and `erly-global-host`
    families (logic in a generic `-core`; the runtime crates are thin
    bridges).
    `code-host` was the first fleet retrofit after `file-host` -- it proved
    the `-core` pattern generalises. `pg-host` was the third (and first
    DREAM-pull-sequenced) -- it proved the `-core` extraction can *reconcile
    divergent runtime behaviour* (the tokio side's full OTP-29
    `data_publisher` peer-broadcast folded into the sans-io core, the blocking
    side's missing peer-broadcast gained), not just lift uniform dispatch.
    `genserver` was the fourth -- `erly-genserver-core` extracted (the
    blocking side was already substrate-generic; only `run_drive_loop` was
    concrete), and the previously-behind `erly-genserver-tokio` reconciled up
    to parity (added `handle_sys`, `SubstrateEvent` routing, `terminate_local`
    init teardown). Shared `classify` + `outcome_from_*` mappers kill
    sync/async reply-mapping drift. `supervisor-host` was the fifth --
    `erly-supervisor-host-core` extracted (a `SupervisorHost<M>` mailbox-
    parameterized core, with **closures lifted out to the bridges** via a
    `next_pending_start` / `apply_start_result` protocol -- the sync vs async
    closure shapes have no shared signature, and the substrate-generic
    `<S>`-method generic also rules out HRTB-typed storage of an async
    `NodeSubstrateGuard<'a>`-bound closure); the previously-behind
    `erly-supervisor-host-tokio` reconciled to full blocking parity in one
    rebuild (added the `Shutdown` enum, `Modules`, `significant`,
    `AutoShutdown`, `SupervisorEvent`, `PendingAwait`, `drive_retries`,
    `request_terminate_child`, `simple_one_for_one` shared-spec semantics,
    and the by-design.md Killed-vs-Exit intercept).
  - **Still concrete `&Node` (need retrofit):**
    `erly-net-kernel-host-{blocking,tokio}` (concrete on *both* sides, never
    retrofitted; see the carve-out note below).
  - **`global-host` -- DONE (this session).** `erly-global-host-core`
    extracted (sans-io, generic over `NodeSubstrate`); both runtime crates
    are thin bridges (blocking is a re-export -- the blocking node implements
    `NodeSubstrate` directly per ADR 0035; tokio is an async shim acquiring
    `NodeSubstrateGuard` via `Node::substrate().await`). The tokio side had
    drifted to a degraded surface (Atom-only names, no liveness gating, no
    `PidAlreadyRegistered`, non-idempotent unregister) and reconciled up to
    blocking parity in the rebuild. `GlobalHost` holds no per-spec closures,
    so the supervisor-host closure-out protocol did not apply.
  - **`io-host` -- DONE.** `erly-io-host-core` extracted (sans-io, generic
    over `NodeSubstrate`); `-blocking`/`-tokio` are thin bridges. It was the
    clean `-core` candidate (plain-message group-leader host, no gen_call,
    no divergent dispatch) and proved out like `code-host`; the
    blocking-vs-tokio divergence (flat vs deep-iolist/latin1 chardata
    decoding) folded to the OTP-faithful superset in `-core`.
  - **`net-kernel-host` is NOT a clean `-core` candidate** (correcting the
    earlier "clean, like code-host" framing). It is a *stateless `NodeEvent`
    classifier*: it owns no mailbox, registers no name, and calls **no**
    `NodeSubstrate` op -- the node (in `Participate` strategy) does the wire
    replies; the host just maps `NodeEvent::NetKernelQuery` to a typed event
    for observability. Its tokio side is a stub (Mode A has no inbound
    queries). The seam carries mailbox-derived events + peer lifecycle, **not**
    node-level queries, so a substrate-generic `-core` is not expressible today
    without either (a) adding a `SubstrateEvent::NetKernelQuery` variant (seam
    growth for one stateless observer), or (b) an ADR-0034 carve-out for
    observability-only classifier hosts. **This is a decision owed:** the
    crate's own scope-doc ADR-0034 banner ("MUST be generic over
    `NodeSubstrate`, non-negotiable") currently contradicts its "stateless,
    the node handles all replies" body. Lean (b); resolve before the next
    agent picks this up expecting an io-host-style mechanical lift.
  **Impact + sequencing (DREAM-pull, decided at the DREAM-consumption
  research).** The seam's purpose is to run host *logic* synchronously on a BYO
  scheduler; DREAM is faking that today by wrapping `erly-pg-host-tokio` in a
  tokio task with channel bridges (`dreamvm-host-runtime`), the exact impedance
  the `-core` retrofit removes (see `by-design.md` "What does the `NodeSubstrate`
  seam abstract"). So sequence by DREAM's real pull, not by easiest-first:
  1. **`pg-host` -- DONE.** Extracted `erly-pg-host-core` (sans-io, generic over
     `NodeSubstrate`), folding `pg-host-tokio`'s OTP-29 `data_publisher` +
     legacy peer-broadcast into the sans-io core; `-blocking`/`-tokio` are thin
     bridges. `monitor_named` deleted in favour of `NodeUp`/`NodeDown` peer
     lifecycle; oracle moved to `-core`; two pre-existing OTP-fidelity bugs
     (`leave_many` batching, global subscription snapshots) fixed in passing.
  2. `genserver` **-- DONE.** `erly-genserver-core` extracted (sans-io, generic
     over `NodeSubstrate`); `-blocking`/`-tokio` are thin bridges; tokio
     reconciled to parity. Shared `classify` + `outcome_from_*` mappers prevent
     sync/async drift.
  3. `supervisor-host` **-- DONE.** `erly-supervisor-host-core` extracted as
     a mailbox-parameterized `SupervisorHost<M>` (mailbox-owning host, so the
     `<M>` shape mirrored `pg-host-core`); `-blocking`/`-tokio` are thin
     bridges; tokio reconciled to full blocking parity in one rebuild
     (`AutoShutdown` / `significant`, `SupervisorEvent` / `take_events`,
     `PendingAwait` + `escalate_in_flight`, `drive_retries` /
     `has_pending_retries`, `request_terminate_child`, the `Shutdown` enum,
     `Modules`, `simple_one_for_one` shared-spec semantics, and the
     by-design.md Killed-vs-Exit intercept). User closures live in the
     bridges, not the core (the sync vs async closure shapes share no
     signature; the `<S>`-method generic also rules out HRTB-typed storage of
     an async `NodeSubstrateGuard<'a>`-bound closure). The core exposes a
     `next_pending_start` / `apply_start_result` queue protocol the bridges
     drain.
  4. `io-host` **-- DONE.** See the matrix entry above.
  5. `global-host` **-- DONE this session.** `erly-global-host-core`
     extracted (sans-io, generic over `NodeSubstrate`); blocking is a thin
     re-export, tokio is an async shim acquiring `NodeSubstrateGuard` per
     call. The tokio side had drifted to a degraded surface (Atom-only
     names, no liveness gating, no `PidAlreadyRegistered`, non-idempotent
     unregister); reconciled to blocking parity in the rebuild. See the
     matrix entry above for the rest.
  6. `net-kernel-host` remains, but is NOT a mechanical `-core` lift (it is
     a stateless `NodeEvent` classifier with a stubbed tokio side -- see the
     matrix entry); it needs the seam-extension-vs-ADR-0034-carve-out
     decision first, and carries no DREAM pull, so it sits lowest.
  **Approach:** two shapes are proven -- erpc-style per-crate generic
  (non-generic struct, methods generic over `S`), and the file-host `-core`
  pattern (generic core + thin runtime bridges). Pick per crate; `-core` fits the
  DREAM-consumed hosts (DREAM drives the sync `-core` directly). Mind the
  mailbox-owning-host shape: a host holding a registered pid's mailbox
  parameterizes by the mailbox type `M`, not `S` (see `by-design.md`; the tokio
  guard is transient). Note `genserver` did NOT hit the `<M>` shape -- it is
  free-function based (`dispatch_event`/`apply_outcome` take `&mut S` per call),
  not a struct holding a mailbox. `supervisor-host` DID hit the `<M>` shape
  (struct-based, mailbox-owning) -- mirrored `pg-host-core`'s `PgHost<M>`.
  **Trigger:** the remaining retrofit (`net-kernel-host`) is gated on the
  seam-extension-vs-ADR-0034-carve-out decision; queued, not blocking
  DREAM.
  - **`pg-host-core` extraction -- DONE.** `erly-pg-host-core` shipped: the
    full OTP-29 `data_publisher` peer-broadcast folded into a sans-io
    `PgHost<M>` generic over `S: NodeSubstrate<Mailbox = M>` (mailbox type, not
    `S`); group key widened `Atom` -> `Term`; `protocol` + state machine in
    `-core`; the differential oracle moved to `-core` (driven over
    `StubSubstrate`). The seam choice landed as designed: peer lifecycle is
    `SubstrateEvent::NodeUp` (discover) / `NodeDown` (drop peer); the remote-
    named `monitor_named` is deleted (off the seam). `-blocking`/`-tokio` are
    thin bridges; the load-bearing asymmetry is that the blocking node carries
    peer lifecycle on its mailbox (`From<MailboxEvent>`) while the tokio node
    delivers it on the separate `NodeEvent` stream (so the tokio bridge adds a
    `handle_node_event`). `with_substrate` is fallible (`Result`) vs tokio's
    old infallible `with_node` -- the minor pre-1.0 public shift DREAM absorbs.
    Fresh-eyes review fixed two pre-existing tokio bugs in passing (`leave_many`
    batched notification; global subscription snapshots). Three scope docs
    shipped `ready candidate` (the `ready` flip rides the readiness fleet pass).
  - **Settled in passing (the `MonitorTarget::Name` seam question):** named
    monitoring on the seam is *local-only*; remote-named monitoring
    (`{Name, Node}`) is dist-tier, off the seam (off-trait `Node::monitor_named`;
    a VM's own dist layer). Every substrate-generic host monitors by `Pid`, none
    by name. Adding a node to `MonitorTarget::Name` was considered and DECLINED
    (zero-consumer surface). Documented on the type, the trait `monitor` op, and
    `by-design.md`. Not a retrofit task -- closed.

- **`erly-dist-pool-blocking` thread-per-peer re-architecture** (ADR 0030):
  adapter `waker()` + per-peer thread + remove `tick` + add `with_peer` /
  `fan_out` / `poll_events` / `shutdown`. Consumer migration affects
  `erly-cluster-fanout`, `erly-cover-blocking`, `erly-anchor`, possibly
  `erly-node-blocking`. **Trigger:** before promoting the blocking pool to
  `Status: ready`.

- **MSRV CI gate.** MSRV was bumped 1.85 -> 1.88 (ADR 0033 amendment) for the
  workspace's let-chain use, but no CI lane enforces it (`just preflight`
  builds on the dev toolchain). Add a `cargo +1.88 check` / `cargo-msrv` lane
  so the floor is enforced, not just asserted.

- **Scheduled deep lattice proptest run.** `ERLY_TYPES_PROPTEST_CASES` exists
  but no high-count run exercises the long-standing atoms (Function / Map) at
  depth -- two `ImproperList` soundness bugs hid below 2000 cases. Add a
  periodic / `preflight-matrix` deep run.

- **DREAM coordination (post-tokio-retrofit).** The retrofit deleted the
  `SpawnHandler` / `SpawnDecision` / `NodeReplyHandle` /
  `NodeConfig::spawn_handler` public API. DREAM consumes `erly-pg-host-tokio`
  on `erly_node_tokio::Node`, which uses only `SendTarget` (un-forked,
  source-compatible) and is unaffected. A future DREAM prototype that hosts an
  erpc/spawn path on the tokio node adopts the event model
  (`Node::reply_spawn_request` / `Node::substrate()` + `NodeSubstrate`), not
  the deleted handler install.

## Known bugs (latent)

- **`erly-node-blocking` drive loops never poll node events, so node-level
  peer lifecycle never reaches a mailbox-only consumer.** (The vestigial
  `MailboxEvent::NodeUp` / `NodeDown` variants -- never emitted, only two
  `unreachable!()` `From` arms -- were DELETED in the genserver-session cleanup;
  this entry now covers only the remaining drive-loop half.)
  Peer connect/disconnect is delivered in the `Vec<NodeEvent>`
  returned by `Node::poll` (`NodeEvent::PeerConnected` / `PeerDisconnected`, the
  same node-level stream the tokio node exposes via `take_pending_events`), NOT
  on any mailbox. **Surfaced by the pg-host-core extraction:** the blocking
  bridge initially routed peer lifecycle through the dead mailbox path, so
  peer-disconnect overlay cleanup never fired on a real node; fixed by adding a
  `handle_node_event` helper (symmetric to the tokio bridge) that maps
  `NodeEvent::PeerConnected`/`PeerDisconnected` -> `SubstrateEvent::NodeUp`/
  `NodeDown`. **Fleet audit -- one site VERIFIED mis-wired:**
  `erly-genserver-blocking`'s `run_drive_loop(node, mailbox, state)` loops on
  `mailbox.recv()` only and **never calls `node.poll()`**, so its `dispatch_event`
  arms for `SubstrateEvent::NodeUp` / `NodeDown` are unreachable -- a generic
  genserver that relies on node up/down never sees it. (The blocking node has no
  background I/O thread: `mailbox.recv` polls a shared slot with a 1ms sleep;
  `node.poll()` is the sole I/O pump, driven on a separate thread in the test
  harness whose returned `NodeEvent`s are discarded.) Fix: the same
  `handle_node_event`-style channel pg-host now uses, threaded through the drive
  loop. `erly-supervisor-host-blocking` likely shares the shape -- audit both.
  **Decision owed:** either delete the vestigial `MailboxEvent::NodeUp`/`NodeDown`
  variants + their `From` arms (and move all consumers to a node-event helper),
  or make the blocking node actually emit them to `monitor_nodes`-subscribed
  mailboxes (OTP-faithful, but needs a subscription op the `NodeSubstrate` seam
  deliberately lacks). Deleting is the simpler, more honest pre-1.0 move given
  the node-event stream already carries the truth. **Update (genserver
  retrofit):** confirmed the same gap exists in BOTH genserver convenience
  drivers -- `run_drive_loop` (blocking and tokio) waits on the mailbox only, so
  `classify`'s `NodeUp`/`NodeDown` arms are reachable only via a BYO loop that
  feeds node events. The genserver retrofit kept this blocking-symmetric (a
  gen_server's nodeup/nodedown is opt-in `net_kernel:monitor_nodes`, not core to
  operation) and documented it in `erly-genserver-core.md`'s Out-of-scope; it
  did NOT fix the underlying gap. **Trigger:** the `supervisor-host` tokio
  retrofit (which also touches this path), or the readiness fleet pass.

- **`erly-node-tokio` has no awaitable node-event signal, so a tokio host that
  needs BOTH mailbox messages and node events promptly must poll on a tick.**
  `Node::take_pending_events()` is a non-blocking drain; there is no `Notify` /
  channel / `select!`-able primitive that wakes a consumer when a `NodeEvent`
  (`PeerConnected` / `PeerDisconnected` / `SpawnRequest` / `NetKernelQuery`)
  becomes ready. A drive loop that `await`s `mailbox.recv()` between drains
  therefore starves node-event processing whenever the mailbox is quiet -- for
  pg-host-tokio that delays peer-disconnect overlay cleanup indefinitely on a
  stable-membership scope; for **`erly-erpc-host-tokio`** it delays inbound
  `SpawnRequest` handling (its whole purpose), a sharper case. Current workaround
  (now documented in the pg-host-tokio drive-loop sketch): bound the mailbox wait
  with `tokio::time::timeout(tick, recv)`. **Proper fix:** give `erly-node-tokio`
  an awaitable node-event primitive (a `tokio::sync::Notify` woken on enqueue, or
  an mpsc `NodeEvent` receiver) so consumers `select!` over mailbox + node events
  with no polling and no latency floor. Affects every tokio host. **Trigger:**
  the tokio host retrofits, or any consumer needing sub-tick node-event latency.

- **Blocking `is_process_alive` reports `true` for a killed-but-undrained slot.**
  The exit-signal kill/normal rules themselves are now FIXED (the unified
  exit-signal helper -- `normal` ignored, `kill` -> `killed`, `kill` bypasses
  trap -- landed on both nodes, the supervisor host's normal-completion tests
  moved onto `terminate_local`, and the conformance battery pins all three rules;
  the `reason`-carrying `terminate_local` the earlier framing fretted about was
  unnecessary -- for non-normal `R`, `exit(P, R)` and "completed with R" are
  observationally identical). The one residual: the blocking node lets a killed
  mailbox slot linger (so the kill reason stays readable as a slot-death error),
  so `is_process_alive` returns `true` for a just-killed non-trapping pid until
  the slot is drained / reaped. Whether that should read `false` immediately
  (erly processes the kill synchronously, so the process is gone) is a mailbox
  -lifecycle question, not a signal-rule one. The conformance battery sidesteps
  it (asserts the kill through the mailbox, not via liveness). **Latent** and
  low-stakes (`is_process_alive` is racy in OTP too); revisit if a consumer needs
  promptly-correct post-kill liveness. When addressing the reap timing, re-check
  `erly-node-blocking/tests/unit.rs::exit_kill_to_trapping_bypasses_trap`, whose
  liveness gate is implicitly coupled to the current lingering-slot behaviour.

- **`Killed -> Exit` on the tokio `From<MailboxEvent>` -- DECIDED (drivers
  intercept Killed).** The tokio node maps `MailboxEvent::Killed { from, reason }`
  to `SubstrateEvent::Exit { from, reason }` (wire-faithful: OTP's kill signal is
  the same `{'EXIT', From, Reason}` 3-tuple per `erl_proc_sig_queue.c`). The
  semantic hazard -- a host reading `Exit` as "a linked process died, I'm alive"
  when it actually means "my own mailbox is dead" -- is resolved by a canonical
  rule now pinned in `by-design.md` ("Killed-vs-Exit on the substrate seam"):
  every convenience drive loop intercepts `MailboxEvent::Killed` BEFORE the
  `From` conversion, so `SubstrateEvent::Exit` always means "host alive."
  `erly-genserver-tokio`'s `run_drive_loop` follows it; the **supervisor-host
  tokio retrofit MUST do the same** (it consumes the same `From` impl). If the
  convention proves fragile, the tightening is `TryFrom` (drop the `Killed`
  arm). Optionally pin the rule in the `erly-node-substrate-conformance` battery
  when the supervisor lands.

## Wave buildout (concurrency waves, remaining)

- **Wave 4 remaining (2 crates):** `erly-eprof-tokio` (gleader-discipline
  async wrapper; an earlier attempt left borrow-checker errors on the
  `tokio::sync::Mutex` guard's double-`&mut` -- re-attempt with `adapter` and
  `rpc` in separate `Mutex` cells, or take-then-put, not one wrapping
  `Mutex<(adapter, rpc)>`); `erly-cover-tokio` (capstone lifecycle wrapper;
  native-path async session can ship now, form-patch + `ClusterCoverSession`
  wait on `erly-anchor-tokio` and async `erly-cluster-fanout`).
- **`erly-dist-pool-tokio-local`** (Pattern G: per-core `LocalSet` /
  `LocalAsyncAdapter`). Deferred-with-trigger: a thread-per-core consumer
  surfaces a concrete shape.
- **Wave 8 / Wave 9 scope-reductions** (documented per-crate): global-host's
  cluster-wide lock-set protocol; io-host's extended group-leader behaviour;
  erpc-host's alias-reply / abandon / noconnection; code-host's load_module
  mutation; pg-host's cluster-wide CRDT broadcast.
- **Wave 10 deferred-with-trigger:** `tokio-console` integration polish;
  single-threaded async pool variant refinements.

## Per-crate deferrals (survey pointers; detail in each scope doc)

- **`erly-node-tokio`:** outbound `MonitorP` / `DemonitorP` / `Link` /
  `UnlinkId` wire-send + nodedown link EXIT (the *local* link subsystem
  landed); local-name monitor DOWN on local exit; alias registry + cluster
  alias path (OTP-28+ alias-targeted replies on the node-hosted mailbox).
  Detail: `docs/crates/erly-node-tokio.md` Deferred. **Trigger:** next
  node-tokio fidelity pass.
- **`erly-node-blocking`:** inbound-`Exit2` monitor propagation
  (`dispatch_exit2_to_local` returns early for an unsubscribed local pid before
  monitor/link propagation -- the `Exit2` counterpart of the
  `dispatch_exit_to_local` fix); OTP-`inet_tls` inbound differential (needs
  TLS-dist OTP-node support in `erly-otp-harness`); `spawn_defer_timeout`
  (`NodeConfig::spawn_defer_timeout` to auto-refuse stale stashed
  `SPAWN_REQUEST`s; a bare Node with no spawn consumer hangs the peer until its
  own timeout); the stale "anticipated Wave-5 gaps" scope-doc section (accuracy
  pass -- frames as anticipated work that has since landed). Detail:
  `docs/crates/erly-node-blocking.md` Deferred.
- **`erly-supervisor-host-{core,blocking,tokio}`:** buildout to `ready`. All
  three currently `ready candidate`; behaviour must-builds and the ADR-0034
  retrofit landed. Remaining gates: (a) the ADR-0008 differential oracle
  vs OTP `supervisor` (lives on `-core`, exercised across both bridges);
  (b) the ADR-0005 readiness walk per crate; (c) **decide how
  `substrate.exit` failures should propagate from `pump_next` /
  `escalate_in_flight`** -- currently `let _ = substrate.exit(...)`
  (fire-and-forget per OTP's `exit/2` semantics, which is correct for
  "target gone" but discards "substrate machinery broke"); the bridges'
  `drive_pending` would then spin via `DRIVE_SLICE` timeouts forever.
  Reachable only for foreign substrates (the shipped nodes are infallible
  here); propagating Err would let `drive_pending` bail rather than spin.
  Recommend during the readiness walk: a new `SupervisorHostError::Substrate`-
  surfacing variant from these paths, or a documented design decision that
  the discard is intentional. Detail:
  `docs/crates/erly-supervisor-host-core.md`,
  `docs/crates/erly-supervisor-host-blocking.md`,
  `docs/crates/erly-supervisor-host-tokio.md`.
- **`erly-erpc-host-blocking`:** pool-death observability (if all worker
  threads exit, the host accepts + refuses forever with no signal;
  `JoinHandle`s never observed). Detail:
  `docs/crates/erly-erpc-host-blocking.md` Out of scope.
- **`erly-types`:** `ImproperList` structural invariant (soundness depends on
  the raw atom always being wrapped by the ctx constructors -- convention, not
  structure; investigate a crate-private raw ctor / newtype). Detail:
  `docs/crates/erly-types.md` Deferred.
- **`erly-mnesia`:** differential-oracle coverage for a *populated* `snmp`
  ustruct and `Storage::External` per-node classification -- both toolchain
  -blocked (need the `snmp` app configured at table creation / a committed
  backend plugin module), not authoring-effort gaps. Detail:
  `docs/crates/erly-mnesia.md` Deferred.

## Standing background threads

Ongoing context for a cold pickup; each awaits a forcing function.

- **Periodic cross-cutting audit (standing).** `docs/process/periodic-audit.md`
  is the maintainer-triggered sweep. Honest deferrals parked with real
  blockers: tls-blocking native-certs (CI-matrix), epmd-blocking
  auto-reconnect (creation drift).
- **Phase 9.5 residual.** Two BIFs deferred with unblock triggers
  (`supervisor:which_child/2` -- OTP-28+; `net_kernel:nodes_info/0` -- opaque
  internal record); `erly-crashdump-trigger` parked on the peer-crashdump
  -channel design conversation.
- **Multi-OTP fixture follow-through.** `otp-matrix.toml`, harness/Elixir
  version selection, companion-beam matrix, `just preflight-matrix` are wired.
  Remaining: per-crate adoption when a fixture family needs row-specific
  artifacts (`docs/stewardship/multi-otp-fixtures.md` pattern).
- **Serde adoption (ADR 0014).** Shipped on erly-symbols, erly-crashdump,
  erly-etf, erly-trace-events, fprof's siblings. Remaining candidates wait for
  a non-test consumer.
- **Analysis substrate.** `erly-types` + `erly-spec-lower` +
  `erly-types-stdlib` are ready. The tier above (`erly-ir`, IR-callgraph,
  signature inference) is shaped-now / built-at-wiring per design doc 04;
  unscheduled, awaits forcing function. `erly-beam-disasm` resolves the
  external `Type` chunk summary; lowering into full `beam_types` semantics is
  its own work-unit.
