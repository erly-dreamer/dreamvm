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
  `ConformanceSubject`): identity/registry + exit/link/monitor/terminate
  scenarios, run against both `erly-node-blocking` and `erly-node-tokio` (and,
  post-v0.5, DREAM's own impl). Each scenario *pins* the OTP-correct value, so a
  shared regression fails too, not only a divergence. The forcing-function
  `normal`-from-link rule is a covered scenario. Residual (carried into the
  exit-signal-rules chunk below, not lost): the untrappable `kill` rewrite and
  `exit(Pid, normal)` no-op are not yet pinned because both nodes share the wrong
  answer (a sibling differential cannot catch a shared bug -- the ADR-0008 OTP
  oracle is still required there); the battery's `run_signals` doc marks the
  boundary and the exit-signal-rules fix adds those scenarios failing-first.
  Coverage not yet exercised (follow-up, in the scope doc's deferred list):
  `send` / `reply_gen_call` / `reply_spawn_request` round-trips and
  monitor-by-name.

- **Status-accuracy + readiness fleet pass.** Three facets of one
  workspace-wide concern: (a) several crates carry `Status: anticipated`
  despite having real `src/` (observed: `erly-global-tokio`,
  `erly-global-host-{blocking,tokio}`, `erly-genserver-blocking`; likely
  more); (b) each needs the full ADR-0005 readiness-checklist walk (DoD,
  oracle, scope-doc accuracy, performance framing) to flip to `ready` -- NOT
  a bulk status flip; (c) the sibling completeness audit -- verify each
  `ready` crate actually covers its declared domain (over-claimed), and which
  `anticipated`-with-`src/` crates are mid-buildout vs complete-but-mislabeled.
  `check-roadmap-status` validates ready/must-build coherence but does not
  flag anticipated-but-implemented; an enhancement that cross-checks
  `Status: anticipated` against a non-stub `src/` would catch the class.
  **DREAM-consumed crates are the sharp edge:** crates DREAM links
  (`erly-erldist-tokio`, `erly-pg-host-{blocking,tokio}`, `erly-global-host-*`,
  `erly-genserver-blocking`, `erly-erpc-host-*`) must have a Status that
  reflects reality. `docs/process/periodic-audit.md` is the natural runner.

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

- **Tokio node: structured `MailboxEvent::GenCall` + `From<MailboxEvent>`.**
  `erly-node-blocking` decodes inbound `'$gen_call'` into a structured
  `MailboxEvent::GenCall { envelope }` before delivery and ships
  `From<MailboxEvent> for SubstrateEvent`. `erly-node-tokio` does neither: its
  `MailboxEvent` has no `GenCall` variant, so inbound gen_calls arrive as raw
  `MailboxEvent::Message` and every substrate-generic gen_call host on tokio
  must re-decode with `decode_gen_call` (today `erly-file-host-tokio`; next the
  `erly-genserver` / `erly-supervisor-host` tokio retrofits). **Decision:** give
  the tokio node the structured `MailboxEvent::GenCall` (+ `SysCall`) variant
  and the `From<MailboxEvent> for SubstrateEvent` bridge, mirroring the blocking
  node, so the bridges stop re-decoding. Surfaced by the `erly-file-host`
  buildout; detail in `by-design.md` ("Why does `erly-file-host`'s tokio bridge
  decode gen_calls itself..."). **Trigger:** the next tokio gen_call host, or
  the cross-substrate differential extending to gen_call delivery. NB: erly-node
  gen_call hosting is dist-peer-only by design (local-caller replies drop); that
  asymmetry is intentional (hosts serve peers; DREAM does local delivery in its
  own `NodeSubstrate`), not part of this item.

- **Host-fleet `NodeSubstrate` retrofit -- incomplete and under-tracked
  (DREAM-blocking).** ADR 0034 mandates every host be generic over
  `NodeSubstrate` so a BYO runtime (DREAM) consumes them by implementing the
  trait once. Only part of the fleet got there. Current matrix (verified by
  grepping `NodeSubstrate` in each `*-host-*/src`):
  - **Generic (done):** `erly-erpc-host-{blocking,tokio}`,
    `erly-pg-host-blocking`, `erly-genserver-blocking`,
    `erly-supervisor-host-blocking`, `erly-global-host-blocking`, and the
    `erly-file-host` and `erly-code-host` families (logic in a generic
    `-core`; the runtime crates are thin bridges). `code-host` was the first
    fleet retrofit after `file-host` -- it proved the `-core` pattern
    generalises (and the tokio side gained the gen_call path it had been
    missing).
  - **Still concrete `&Node` (need retrofit):** the *tokio* siblings of the
    retrofitted blocking hosts -- `erly-pg-host-tokio`,
    `erly-genserver-tokio`, `erly-supervisor-host-tokio`,
    `erly-global-host-tokio` (all still `with_node(&Node, ...)`); plus
    `erly-io-host-{blocking,tokio}` and
    `erly-net-kernel-host-{blocking,tokio}` (concrete on *both* sides, never
    retrofitted). **Note the harder cases:** the `pg-host` / `genserver` /
    `supervisor-host` / `global-host` blocking sides are generic but their
    tokio siblings carry runtime-specific behaviour the blocking side lacks
    (e.g. `pg-host-tokio`'s OTP-29 `data_publisher` + legacy peer-broadcast),
    so the `-core` extraction there must reconcile that divergence -- a design
    pass, not a mechanical lift. `io-host` / `net-kernel-host` are the next
    clean `-core` candidates (no divergent dispatch, like `code-host`).
  **Impact:** DREAM's `dreamvm-host-runtime` already depends on
  `erly-pg-host-tokio` (and plans to consume `erly-genserver-tokio` etc.) via
  its own `NodeSubstrate` impl -- it cannot until these are generic. The
  BYO-runtime promise at the host tier is half-delivered, and the
  blocking-generic / tokio-concrete split is itself an inconsistency smell.
  **Approach:** two shapes are now proven -- erpc-style per-crate generic
  (non-generic struct, methods generic over `S`), and the file-host `-core`
  pattern (generic core + thin runtime bridges, best where there is no
  runtime-divergent dispatch, e.g. `code-host`, `io-host`, `net-kernel-host`).
  Pick per crate. Mind the mailbox-owning-host shape: a host holding a
  registered pid's mailbox parameterizes by the mailbox type `M`, not `S`
  (see `by-design.md`; the tokio guard is transient). **Trigger:** DREAM's
  consumption of any of these hosts, or the next host-tier wave.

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

- **`Node::exit` exit-signal kill/normal rules + the missing normal-completion
  primitive (BOTH nodes; one focused chunk).** Two coupled problems,
  OTP-source-verified, surfaced by an attempted fix that was REVERTED because
  it exposed the second:
  - **The signal-rule bug.** `Node::exit`'s local-pid branch switches only on
    `trap_exit`: tokio does not bypass `trap_exit` for `kill` (untrappable) nor
    rewrite `kill` -> `killed` (a DRIFT vs its own `deliver_inbound_exit`);
    BOTH nodes wrongly KILL on `exit(Pid, normal)` to a non-trapping process,
    which OTP IGNORES (`erlang.erl exit_signal/2` docs lines 2530-2532: "has no
    effect if P is not trapping"; `erl_proc_sig_queue.c:4738-4769`). Both
    siblings agree on the wrong answer, so a sibling differential PASSES -- only
    the OTP rule/oracle catches it.
  - **The prerequisite that blocks the fix.** Making `exit(Pid, normal)` a
    no-op (correct) breaks `erly-supervisor-host-blocking`'s tests, which used
    `node.exit(child, normal)` to simulate a child *completing normally*. That
    is the wrong mechanism: in OTP a process exits `normal` by RETURNING (which
    fires `DOWN(normal)` to monitors), not by being sent `exit/2`. The *normal*
    path already exists and is correct: `terminate_local(&Pid)` fires
    `DOWN(normal)` to monitors AND propagates links (normal-aware) -- verified,
    blocking via `unregister_client_pid` -> `propagate_exit_from_kill(pid,
    normal)`, tokio via `propagate_links_on_death` + `fire_monitor_down_for_pid`;
    the conformance battery's `monitor_down_on_terminate` /
    `link_normal_does_not_propagate` pin exactly this. So once the supervisor
    stops abusing `exit(child, normal)` it can drive normal completion through
    `terminate_local(child)`. What is genuinely missing is a *reason-carrying*
    variant for NON-normal completion: `terminate_local` hardcodes `normal` and
    cannot fire `DOWN(R)` for an arbitrary `R`. (Earlier this bullet claimed
    `terminate_local` "fires no `DOWN`, no link propagation" -- stale; it has
    fired both for some time.)
  **Fix (do together):** (1) add the normal-completion primitive -- a substrate
  op for "process P terminated with reason R" that fires `DOWN(R)` to monitors
  (for ANY R, including `normal`) + link propagation (normal-aware) + slot
  teardown. Design choice: a new op vs widening `terminate_local(&Pid)` ->
  `terminate_local(&Pid, reason)` (15 call sites incl. `erly-genserver-blocking`;
  the spawn-counterpart semantics must stay coherent). (2) apply the unified
  exit-signal helper (tokio's `deliver_inbound_exit` logic, `normal` ignored,
  `kill` -> `killed`, parameterised by `from`; collapses blocking's redundant
  `dispatch_exit2_to_local`). (3) migrate `erly-supervisor-host-*` (+ any other
  host that drives child exits) and their tests onto the new primitive. The
  reverted attempt (one commit) has the working unified helper + failing-first
  tests to lift from. **Latent** today (erpc sends only tuple reasons; the
  supervisor host is `anticipated`, not shipped). Failing realotp/unit probe
  first. Was attempted + reverted this cycle; the substrate-design prerequisite
  makes it a focused chunk, not a drop-in. **Also reconcile here:** the
  post-kill `is_process_alive` semantics. The blocking node lets a killed mailbox
  slot linger (so the kill reason stays readable), so `is_process_alive` reports
  `true` for a just-killed non-trapping pid until the slot is drained / reaped;
  whether that should report `false` immediately (OTP processes a kill signal
  synchronously) is the same exit-signal-rules question. The conformance battery
  sidesteps it (asserts the kill through the mailbox, not via liveness); the fix
  chunk should decide the reap timing and let the battery pin liveness too.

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
- **`erly-supervisor-host-blocking`:** buildout to `ready`. Behaviour
  must-builds all landed; remaining gate is the ADR-0008 differential oracle
  vs OTP `supervisor`, then the ADR-0005 readiness walk. Detail:
  `docs/crates/erly-supervisor-host-blocking.md` "Must build before ready".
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
