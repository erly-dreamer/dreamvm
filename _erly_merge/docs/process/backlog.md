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

- **Cross-substrate behavioural differential (top design follow-up).** The
  OTP exit/link/monitor/trap_exit rules cannot be shared across
  `erly-node-blocking`, `erly-node-tokio`, and DREAM (the rules are
  inseparable from each substrate's representation; the effects-core
  extraction was researched against the real DREAM code and DECLINED -- see
  `by-design.md` "Why isn't the OTP process semantics shared..."). The guard
  against the implementations drifting is a differential: drive identical
  scenarios through each `impl NodeSubstrate` and assert identical
  observable outcomes. **Forcing function:** the `normal`-from-link drift bug
  shipped and was caught only by review. Extend the spike's `differential.rs`
  (today: identity/registry ops over blocking + stub) to
  exit/link/monitor/terminate, add the tokio node as a subject, author the
  scenarios as a reusable conformance battery (the executable spec of
  `NodeSubstrate`) so DREAM can drive it against its own impl post-v0.5, and
  graduate it out of the `-spike` crate. NB: a sibling differential guards
  DRIFT, not SHARED bugs (see the `Node::exit` bug below) -- the ADR-0008 OTP
  oracle is still required.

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
    `erly-file-host` family (logic in the generic `-core`; the runtime crates
    are thin bridges).
  - **Still concrete `&Node` (need retrofit):** the *tokio* siblings of the
    retrofitted blocking hosts -- `erly-pg-host-tokio`,
    `erly-genserver-tokio`, `erly-supervisor-host-tokio`,
    `erly-global-host-tokio` (all still `with_node(&Node, ...)`); plus
    `erly-code-host-{blocking,tokio}`, `erly-io-host-{blocking,tokio}`, and
    `erly-net-kernel-host-{blocking,tokio}` (concrete on *both* sides, never
    retrofitted).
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

- **`Node::exit` exit-reason gaps -- two distinct bugs, OTP-source-verified**
  (`bif.c::send_exit_signal_bif`:1751 `exit2_suicide` +
  `erl_proc_sig_queue.c`:4758-4769). The local-pid branch of `NodeCore::exit`
  switches only on `trap_exit`:
  - **`kill` (tokio-only -- a DRIFT bug).** `erly-node-tokio`'s `Node::exit`
    (core.rs:816-840) does NOT bypass `trap_exit` for `kill` (untrappable) and
    does NOT rewrite `kill` -> `killed`. `erly-node-blocking`'s
    `dispatch_exit_to_local` and tokio's OWN `deliver_inbound_exit` both handle
    it -- so tokio's local exit diverges from its inbound exit and the sibling.
    A cross-substrate differential catches this.
  - **`normal` to a non-trapping process (BOTH nodes -- a SHARED bug).**
    `exit(Pid, normal)` to a non-trapping process that is not the sender is
    IGNORED in OTP (`normal_kills` set only for self-exit, `c_p->common.id ==
    id`). Both `erly-node-tokio`'s `Node::exit` AND `erly-node-blocking`'s
    `dispatch_exit_to_local` (`from_link=false`) wrongly KILL it; only tokio's
    `deliver_inbound_exit` ignores it. Both siblings agree on the wrong answer,
    so the cross-substrate differential PASSES -- only an OTP oracle catches it.
  Both latent (erpc sends tuple reasons, never `kill`/`normal`). **Fix:** route
  all local exit-signal delivery through one helper with the full
  kill/normal/trap rules (tokio's `deliver_inbound_exit` logic, parameterised
  by `from`); apply to both nodes. Failing realotp probe first.

- **`erly-erldist-tokio` `SendNetTickFailed` gap.** The tokio dist transport
  emits only `NetTickTimeout` + `ConnectionClosed`; it never emits
  `SendNetTickFailed` because it batches the keepalive tick into `write_buf`
  with user data (a flush failure is unattributable). The blocking driver +
  OTP (`dist_util.erl:661`) + ADR 0026 distinguish it. A fix is being
  attempted (attribute a flush failure to `SendNetTickFailed` only when the
  buffer held just the tick); if it needs a write-architecture change it is
  deferred with that reason. Belongs in the `erly-erldist-tokio` scope doc when
  picked up. Until closed, the tokio adapter cannot produce
  `PeerDownReason::SendNetTickFailed`.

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
