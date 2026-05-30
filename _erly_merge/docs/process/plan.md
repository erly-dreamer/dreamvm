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
Rust-path work, sequenced later in the wave plan -- not part of the v0.5 prep.
"Work on what's next" past `erly-file-host` reverts to erly's own roadmap (the
carried-forward follow-ups + the wave buildout).

- **DREAM coordination (post-tokio-retrofit).** The tokio retrofit deleted the
  `SpawnHandler` / `SpawnDecision` / `NodeReplyHandle` / `NodeConfig::spawn_handler`
  public API. DREAM consumes `erly-pg-host-tokio` on `erly_node_tokio::Node`
  (`dreamvm-host-runtime`); that host uses only `SendTarget` (un-forked onto
  `erly-node-substrate`, source-compatible) and is unaffected by the spawn-API
  removal. If a future DREAM prototype hosts an erpc/spawn path on the tokio
  node, it adopts the event model (`Node::reply_spawn_request` /
  `Node::substrate()` + `NodeSubstrate`) rather than the deleted handler install.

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
- **`erly-node-tokio` outbound monitor/link wire-send + nodedown
  link EXIT** (OTP-parity vs the blocking node). The *local* link
  subsystem landed with the `NodeSubstrate` retrofit (`links.rs`
  `LinkRegistry`, `link` / `unlink`, local EXIT propagation with
  the OTP `normal`-from-link rule, `terminate_local`). What
  remains deferred: emit outbound `MonitorP` / `DemonitorP` /
  `Link` / `UnlinkId` to peers, and fire `{'EXIT', Pid,
  noconnection}` to linked locals on nodedown. Monitor *nodedown*
  DOWNs (pid + `{Name, Node}`, `noconnection`) are wired; until
  the wire-send lands, remote monitors fire DOWN only on nodedown,
  not on remote-process exit. Also: local-name monitor DOWN on
  local exit. Detail in the `erly-node-tokio` scope-doc Deferred
  section. **Trigger:** the next node-tokio fidelity pass.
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
- **Cross-substrate behavioural differential (top design follow-up).** The OTP
  exit/link/monitor/trap_exit rules cannot be shared across `erly-node-blocking`,
  `erly-node-tokio`, and DREAM (the rules are inseparable from each substrate's
  representation; the effects-core extraction was researched against the real
  DREAM code and DECLINED -- see `by-design.md` "Why isn't the OTP process
  semantics shared..."). The only guard against the implementations drifting is a
  differential: drive identical scenarios through each `impl NodeSubstrate` and
  assert identical observable outcomes. **Forcing function:** the `normal`-from-
  link drift bug shipped this cycle and was caught only by review. Extend the
  spike's `differential.rs` (today: identity/registry ops over blocking + stub)
  to exit/link/monitor/terminate, add the tokio node as a subject, and author the
  scenarios as a reusable conformance battery (the executable spec of
  `NodeSubstrate`) so DREAM can drive it against its own impl post-v0.5. Graduate
  it out of the `-spike` crate. The pure leaf data structures (`LinkRegistry`,
  `NamedProcessRegistry`, `NodeDownReason`, `decode_spawn_opts`) are a separate
  two-sibling identity-once tidy-up, do-when-touching, no forcing function.
- **`Node::exit` exit-reason gaps -- two distinct bugs, OTP-source-verified.**
  The local-pid branch of `NodeCore::exit` switches only on `trap_exit`. Two gaps,
  with DIFFERENT blast radius (verified against `bif.c::send_exit_signal_bif`:1751
  `exit2_suicide` + `erl_proc_sig_queue.c`:4758-4769):
  - **`kill` (tokio-only -- a DRIFT bug).** `erly-node-tokio`'s `Node::exit`
    (core.rs:816-840) does NOT bypass `trap_exit` for `kill` (kill is untrappable)
    and does NOT rewrite `kill` -> `killed`. `erly-node-blocking`'s
    `dispatch_exit_to_local` and tokio's OWN `deliver_inbound_exit` both handle it.
    So tokio's local exit diverges from its inbound exit and from the blocking
    sibling. A cross-substrate differential catches this (the impls disagree).
  - **`normal` to a non-trapping process (BOTH nodes -- a SHARED bug).**
    `exit(Pid, normal)` to a non-trapping process that is not the sender itself is
    IGNORED in OTP (`normal_kills` is set only for the self-exit case,
    `c_p->common.id == id`; otherwise `erl_proc_sig_queue.c:4758` ignores it). Both
    `erly-node-tokio`'s `Node::exit` AND `erly-node-blocking`'s
    `dispatch_exit_to_local` (the `from_link=false` path) wrongly KILL the process.
    Only tokio's `deliver_inbound_exit` ignores it correctly. Because both siblings
    agree on the wrong answer, a cross-substrate differential would PASS while both
    are wrong -- this class is caught only by an OTP oracle (realotp probe), not by
    the sibling differential. A sharp reminder that the cross-substrate differential
    guards DRIFT, not SHARED bugs; the OTP oracle is still required.
  Both gaps are latent (erpc sends tuple reasons, never `kill`/`normal`). **Fix
  shape:** route all local exit-signal delivery through one helper that implements
  the full kill/normal/trap rules (the logic tokio's `deliver_inbound_exit` already
  has, parameterised by `from`); apply to both nodes. Failing realotp probe first.
- **`erly-node-blocking` scope-doc "anticipated Wave-5 gaps" section is stale.**
  The spawn-API rewrite landed (the doc now matches the event model). Residual:
  a "future API extensions surfacing during the Wave-5 host-tier-1 buildout"
  section still frames as *anticipated* work that has since landed (pluggable
  gen_call dispatch via `SubstrateEvent::GenCall`, the host-tier retrofit). A
  smaller accuracy pass to reconcile that section against what shipped.
- **`spawn_defer_timeout` (deferred feature; event-model consequence).** A Node
  with no spawn-handling consumer no longer auto-refuses an inbound
  `SPAWN_REQUEST` (documented now in the node-blocking scope doc): it stashes +
  surfaces the event, and if nobody replies the peer's `spawn_request` /
  `erpc:call` hangs until its own timeout or the peer disconnects (stash pruned
  on disconnect). erpc always replies, so this only bites a bare Node receiving
  an unexpected spawn request. `NodeConfig::spawn_defer_timeout: Option<Duration>`
  (ADR 0023) to auto-refuse stale stashed requests is the named follow-up;
  pursue if a consumer surfaces a real hang.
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
note.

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
