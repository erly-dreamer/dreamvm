# DREAM backlog

The durable v0.6 queue. The rolling plan -- *Now* plus the
immediately-next item -- lives in `plan.md`; this doc holds
everything queued behind it.

v0.6 is the production-grade BEAM replacement milestone: full OTP
parity, no known incompatibilities, comparable-or-better perf vs
C BEAM, no DREAM-shaped extensions in scope. 1.0 follows v0.6 per
ADR 0007. See `docs/design/02-roadmap.md`.

Division of labour:

- **Per-crate engineering detail** lives in each crate's
  `docs/crates/<name>.md` *Deferred* / *Out of scope* section.
  This doc carries a one-line pointer per such item.
- **Cross-cutting work** lives here in full.
- **Genuine open questions** stay in `plan.md` *Open questions*;
  this doc is decided-not-done only.
- **Out of scope** items are named explicitly so a cold reader
  sees what we declined.

**Grooming** rides chunk boundaries: close done (delete entries;
the git log is the canonical history), reclassify stale, promote
ripe. This doc is forward-looking; tombstones belong in git.

> **CONFIRMED-RESOLVED (2026-06-12 stale audit) -- treat as struck, do
> NOT re-dispatch.** A backlog audit
> (`docs/process/backlog-stale-audit-2026-06-12.md`) found these entries
> below are already DONE (each cited to a commit + code location);
> physically delete on the next grooming pass:
> (1) `erlang:get/1`+`put/2` BifFn dispatch safety (typed pdict_misroute);
> (2) `system_flag/2` `schedulers_online`; (3) `erlang:raise/2` deletion;
> (4) `NifStartBifIntercept` Trap-return fix; (5) `prim_tty:isatty/1`
> real check (`std::io::IsTerminal`); (6) `string:list_to_float/1`;
> (7) OTP 27+ native coverage BIF stubs; (8) `fullsweep_after` ->
> `ProcessHeap::set_max_minor_gcs` wire. PARTIAL (keep, reframe): zlib
> `deflateParams/3` (BIF exists; only mid-stream-continuity remains);
> `ets:tab2file/2`+`file2tab/1` (implemented; OTP `disk_log`-format
> divergence, not absence).

## Classification

Per `docs/stewardship/scope-and-completeness.md`:

- **v0.6-IN (BEAM-compat parity)** -- DREAM's observable behaviour
  diverges from C BEAM on a real `.beam` input. Must fix for v0.6.
- **v0.6-CONTINGENT** -- DREAM's *result* is BEAM-faithful; the
  *cost* differs. Lands only if the perf bar in
  `docs/stewardship/performance-bar.md` measures the gap.
- **ERLY-OWNED** -- primitive belongs in `~/projects/erly/`;
  DREAM consumes via thin wrapper.
- **v0.6-OUT** -- out of v0.6 scope per the reframe; named here
  so a cold pickup sees the decline.

---

# v0.6-IN -- BEAM-compat parity

## Substrate / scheduler readiness

- **Multi-scheduler / threaded pool execution.** ThroughputPolicy
  + threaded scheduler pool. BEAM has had this since R12 (2007).
  Single-scheduler will lose any perf comparison on multi-core
  hardware. Headline v0.6 substrate item. See
  `docs/crates/dreamvm-sched.md`.
- **Mid-run preemption.** Today a CPU-bound process holds a
  scheduler slot to completion. BEAM yields at function boundaries
  via `fcalls` accounting; DREAM's JIT Tier 1 does not generate
  yield-safe suspension points. Without preemption, fairness
  divergence is observable.
- **`fcalls` carry-forward.** DREAM resets `fcalls` every slot
  instead of carrying forward to the watermark BEAM uses. K3
  cluster.
- **Idle scheduler work-stealing.** Currently `thread::sleep`; v0.6
  needs parkable worker pool with work-stealing across schedulers.
- **Split `Scheduler` from VM environment.** God-object holds run
  loop + application controller + code server + module table + ets
  registry + atom table + BIF tables. Decompose into `Scheduler`
  (run loop) + `Environment` (code/atoms/modules/ets) +
  `ControllerSet` (OTP services). Land **before** multi-scheduler
  -- it will lock more state than it should without this
  decomposition. See `dreamvm-sched.md`.
- **Per-VM isolation: `async_bif::CURRENT_PID` multi-scheduler
  safety.** The CURRENT_PID thread-local breaks if two schedulers
  share a thread (the per-VM `AsyncBifVmState` already carries
  owning-pid attribution). Verify or remove under the
  multi-scheduler substrate chunk; isolation Phases 1/1.5/2 are
  otherwise complete.
- **`PortTable` Send+Sync** for multi-scheduler safety.
- **Signal queue MPSC** instead of single-threaded `VecDeque` for
  multi-scheduler delivery.
- **`DistInboxRouter` pid-affinity sharding** instead of single
  shard (`shards[0]`).
- **Closure-spawn child not scheduled.** After landing
  `erlang:spawn/1`, `unlink_ack_protocol_passes` still fails --
  parent's `receive {b_exiting, B}` times the scheduler-drain test
  out. SpawnIntent::Mfa is set with the closure's defining function
  + args=env; scheduler enqueues but child does not run. Suspect:
  env-only args pushed to x_regs but the closure entry expects them
  at offset != 0, OR child enqueued but the Unlink + 'go'
  signal/message race somewhere. Reproduce:
  `cargo test -p dreamvm-sched --test process_model_flags unlink_ack
  -- --include-ignored --nocapture` + trace child status across slots.

## GC + reduction model (K3 cluster)

- **GC reduction-cost charging.** OTP charges reductions for GC
  work; DREAM does not. Scheduler-fairness divergence.
- **Allocation-pressure GC trigger.** *Slot-boundary trigger landed
  (K3).* GC now fires only when the young heap reaches its limit
  (`young_full()`), not every slot -- sieve(2000) drops from ~123 to 8
  `gc_minor` calls. The `need` parameter for `allocate_heap` and an
  inline allocate-path trigger remain deferred (best landed with GC
  reduction charging; not required for correctness because the young
  generation is a grow-on-demand `Vec`).
- **Live-tagged x_reg root subset.** The GC root set still includes
  all 1024 x_regs; OTP narrows to the `live` operand only.
  Over-conserves binaries in dead registers.
- **Per-pool GC variation** (multi-scheduler concern).
- **Old-gen initial capacity.** Currently `2 * INITIAL_HEAP_SIZE`
  (466 slots); BEAM starts at 0. Subtle but observable.
- **GC reduction-count differential oracle.** Scaffold landed;
  required to guard the K3 items above against regression.
- **`erlang:garbage_collect/0` deferred-GC bug.** The BIF sets
  `proc.flags.gc_requested = true` and returns; the slot runs the rest
  of the function (post-`call_ext` instructions: gc_bif, send, deallocate,
  return) before the run loop triggers GC at the slot boundary. By that
  point `deallocate` has dropped `y_top` to 0, so the GC root scan sees
  no Y-stack data and reaps frame-rooted heap allocations. Observable:
  `system_monitor_large_heap_fires` is `#[ignore]`'d because the heap
  shrinks below the `large_heap` threshold before the monitor check.
  Fixes: run GC inside the BIF body (requires BIF-layer register-set
  access -- currently impractical) or make `garbage_collect/0` yield the
  slot immediately so GC runs with the call-site frame intact. The yield
  path depends on completing preemption wiring (`erlang:yield/0` is a
  no-op stub today).
- **`max_heap_size` kill path structural gap.** The enforcement
  (`kill=true`) and `error_logger` warning (`kill=false`) are wired.
  What remains: GC has no process-table reference to deliver the
  kill signal from a *post-GC* heap overflow check without going
  through the scheduler. The enforcement today is pre-GC; post-GC
  overflow requires a structural inter-layer signal.

## Term representation

- **Native-record "always false" site inventory.** DREAM has no
  native-record (OTP 29) representation; the stance is encoded in
  FOUR places that must all flip together when the repr lands:
  `erlang:is_record/1,2,3` (dreamvm-bif-erlang `type_tests.rs`) and
  the `is_any_native_record` / `is_native_record` /
  `get_record_elements` / `is_record_accessible` opcode arms
  (dreamvm-interp). Each site cites this stance; this entry is the
  single list so the native-record chunk misses none.

- **Bit-level binary / sub-binary representation.** Non-byte-
  aligned bitstrings surface as `UnsupportedInstruction`. Affects
  `bs_match`, `bs_get_binary2`, `bs_create_bin`, `bs_get_tail`,
  `bs_get_utf{8,16,32}`, `bs_get_float2`. See `dreamvm-term.md` +
  `dreamvm-interp.md`.
- **Refc-binary repr.** Binary cloning on send is a measured
  Phoenix HTML broadcast cost. Refc-binary semantics needed.

## Distribution

- **Dist `SPAWN_REQUEST` link arm always fails for remote parents.
  DONE.** Both handlers converged on the shared transport-neutral
  `ProcessTable::apply_dist_spawn_request`: it spawns the child
  locally without requiring the remote parent in the table, records
  the remote pid in the child's link set, and reports `link_setup`.
  The reverse `DOP_EXIT` is wired via the per-connection `dist_links`
  table -- the router path records `(child, remote_parent)` from
  `ApplyOutcome::spawn_links`; the daemon path records it in
  `node.send_spawn_reply`. This also closed the paired "Converge the
  duplicated SPAWN_REQUEST application paths" item (one application
  function, two transport adapters) and unified the two divergent
  error replies (`badarg` vs `system_limit`) on `system_limit`,
  matching OTP `dist.c:3003`. OTP citations: `erl_process.c:13061-13110`
  (DIST_PROC link + dist insert + `ERTS_DIST_SPAWN_FLAG_LINK` reply),
  `dist.h:185`.
  - **Follow-up: node-level integration test for the full chain. DONE.**
    `dreamvm-acceptance/tests/dist_spawn_link_monitor.rs`
    (`spawn_request_link_into_dream_then_child_exit_delivers_exit`)
    drives the full chain over a real wire: a genuine erly initiator
    sends a real `DOP_SPAWN_REQUEST [link]` into a live `DreamNode`,
    DREAM drains it through its actual `poll_all` -> `DistInbox` path
    and replies via the daemon sequence (`apply_dist_spawn_request` ->
    `send_spawn_reply`), killing the child then delivers a reverse
    `DOP_EXIT` the erly peer reads off the wire. The erly peer is the
    differential oracle (it speaks the same wire C BEAM speaks).
    Red-before-green confirmed: a negative mutation (sending
    `[monitor]` where `[link]` is expected) fails the reply-flag
    assertion. Self-skips green when `epmd` is absent (default-run
    gate).
  - **Follow-up (deferred, degenerate race): `erts_link_dist_insert`
    failure window.** OTP (`erl_process.c:13066`) sends
    `link_exit_noconnection` if the dist-link insert fails because the
    connection tore down between spawn and link-insert. DREAM's
    `dist_links.insert` cannot fail and does not model this mid-spawn
    disconnect race. Out of scope for single-tenant resilience; note
    only.
- **Dist `SPAWN_REQUEST` monitor arm. DONE (in-scope half).**
  Parallel of the link arm: `spawn_request(Node, M, F, A, [monitor])`
  from a peer records the remote requester as a watcher of the new
  local child. `collect_dist_events` extracts `SpawnOption::Monitor`
  into `DistEvent::SpawnRequest.monitor`; `apply_dist_spawn_request`
  records `monitors_in[spawn_ref] = remote_watcher` and reports
  `monitor_setup`; the reply sets bit 1
  (`ERTS_DIST_SPAWN_FLAG_MONITOR`). The reverse `DOP_MONITOR_P_EXIT` on
  the child's death is driven by the per-connection `dist_monitors`
  table (`notify_local_exit` already drains it). The single-peer
  `route_events` path is fully wired: it inserts the
  `(spawn_ref, child, remote_watcher)` triple from
  `ApplyOutcome::spawn_monitors`. `[link, monitor]` together work.
  OTP: `erl_process.c:13071-13083` (`erts_monitor_create` /
  `erts_monitor_dist_insert` on SPO_MONITOR), `:13099-13103`
  (`ERTS_DIST_SPAWN_FLAG_MONITOR` reply), `dist.h:186`.
  - **Follow-up: daemon-path monitor wiring. DONE.** The live daemon
    uses the inbox-drain + `DreamNode::send_spawn_reply` path, NOT
    `route_events`. The scheduler carried `monitor_setup` to
    `PendingDistSpawnReply.monitor_setup`; the remaining wiring landed
    as the exact mirror of the `link_setup` -> `dist_links` daemon path:
    `DreamNode::send_spawn_reply` inserts the `(spawn_ref, child, to)`
    triple into the peer connection's `dist_monitors` when
    `monitor_setup`, the `dreamvm-cli` flush passes `entry.monitor_setup`,
    and `PeerConnection::send_spawn_reply` encodes the reply flags as
    `u64::from(link_setup) | (u64::from(monitor_setup) << 1)` (matching
    the single-peer `route_events` encoding). Child exit -> inbound
    `DOP_MONITOR_P_EXIT` on the daemon path is confirmed: the existing
    `notify_local_exit` already drains `dist_monitors`. `[link, monitor]`
    together wire on the daemon path. OTP: `erl_process.c:13071-13077`
    (`erts_monitor_create` keyed on `spawn_ref` + `erts_monitor_dist_insert`),
    `:13099-13106` (`dsflags |= ERTS_DIST_SPAWN_FLAG_MONITOR` -> reply),
    `dist.h:185-186`. Verified by `dreamvm-node`
    `tests/daemon_spawn_reply_monitor.rs` (real loopback peer; red-before-green
    confirmed -- the flag-bit and the `dist_monitors` insert each fail
    their assertion independently when reverted).
  - **Follow-up: peer-initiates-into-DREAM differential. DONE.**
    `dreamvm-acceptance/tests/dist_spawn_link_monitor.rs`
    (`spawn_request_monitor_into_dream_then_child_exit_delivers_down`)
    boots a live `DreamNode` + a real erly initiator, has the peer send
    a real `DOP_SPAWN_REQUEST [monitor]` over the wire, drains it through
    DREAM's real inbound path + `send_spawn_reply` (reply bit 1 asserted
    on the wire), kills the child, and asserts the peer observes the
    reverse `DOP_MONITOR_P_EXIT` keyed on the spawn ref -- the wire-level
    shape of the `{'DOWN', Ref, process, Child, Reason}` a real requester
    resolves. The erly peer is the differential oracle.
  - **Residual (deferred): DREAM-as-initiator + true two-DREAM-daemon.**
    What remains is the *other direction*: DREAM driving
    `spawn_request(Node, M, F, A, [monitor])` as the initiator end to end
    through `erts_internal:dist_spawn_request/4` from inside a running
    daemon (not just the `route_events`/daemon-flush unit paths), and a
    full two-DREAM-daemon pair. The erly `DistConnection` exposes no
    public surface to *accept* an inbound `DOP_SPAWN_REQUEST` and run a
    child + reverse-signal state machine, so the peer-initiates direction
    above is the feasible single-erly-peer differential; the
    DREAM-initiates direction is a candidate when the acceptance suite
    gains a second live DREAM daemon with a control-plane to drive
    `spawn_request` from inside (pairs with the alias/monitor + timer-ref
    two-node residuals below).
- **`rpc:call/4`** end-to-end. Requires `erly-rpc-tokio`
  integration + `user` process for I/O. ERLY-OWNED on the
  protocol side; DREAM wires it up. (`dreamvm-distribution.md` C3)
- **Distribution group leader + I/O routing.** The `user` process +
  remote IO group leader for distributed `io:format` and `rpc:call`
  output capture. The `DOP_GROUP_LEADER` opcode is wired; the full
  IO device routing defers until the `user` process is built.
- **Cross-node creation tracking across reconnects.** A remote node
  restarting *while* a peer holds its pids (and the dist connection
  never fully drops) requires per-peer-node creation history across
  reconnects. Promote when a real consumer hits it.
- **Cross-node monitor `{alias, demonitor}` semantics. DONE
  (lookup-boundary normalization).** The cross-node *demonitor via
  alias/monitor ref* path and the `DOP_ALIAS_SEND` / ALTACT alias-ref
  lookups now survive the creation-stamp round-trip. Root cause was
  exactly the timer-ref bug: monitor / alias / `make_ref` refs are
  minted creation-0 via `fresh_ref()`, the dist encode
  (`LocalNodeIdentity::resolve`) stamps the EPMD creation, and a peer
  bouncing the ref back fed a wire-stamped ref into `monitors_in` /
  `alias_table` (creation-0 keys) -- a miss (leaked monitor / dropped
  alias message). Fix: `dreamvm-distribution::normalize_inbound_ref`
  (the ref sibling of `normalize_inbound_pid`) runs at the
  `collect_dist_events` boundary for `DemonitorP` / `DemonitorPName` /
  `AliasSend` / `AliasExit`, re-minting a live-creation ref to the
  creation-0 key shape and leaving a stale-incarnation ref unchanged
  (lookup miss = correct no-op), per OTP `dec_is_this_node` /
  `NEWER_REFERENCE_EXT` `make_internal_ref`. Legacy `route_message`
  strips unconditionally (`strip_ref_creation`). Red-before-green unit
  + collect->apply tests in `router.rs`; scope docs updated.
  - **Residual (deferred): 2-node daemon differential verification.**
    The fix is driven + asserted at the lookup boundary (synthesized
    wire-round-tripped ref -> assert removal / delivery). A true
    two-node daemon test that mints a real alias/monitor, bounces the
    ref through a live peer, and asserts cross-node demonitor +
    alias-send against C BEAM is the heavier, still-open form -- a
    candidate when the acceptance harness next grows (pairs with the
    timer-ref two-node residual below).
- **Timer surface residuals** (2026-06-12 fix follow-ons): no
  two-node acceptance test bounces a timer ref through a peer and
  cancels (candidate when the acceptance harness next grows);
  `TimerWheel::set_node` has no production caller (dead-ish pre-1.0
  API; only matters if dynamic dist-up via `net_kernel:start/1` ever
  lands, at which point DREAM's pre-dist sentinel-keyed timers would
  epoch-split where OTP's internal refs survive `setnode`).

## Process model + signals

- **Unbounded signal queue / unbounded mailbox.** Production OOM
  risk. `max_heap_size` is BEAM-standard; the signal queue cap is
  not yet wired.
- **`process_info(Pid, backtrace|stack_size)` cross-process.**
  Returns empty for non-self pids because the call stack lives on
  layer-7 (`ProcessImpl`), inaccessible from layer-6 (the BIF
  surface). Architectural gap: needs a snapshot mechanism threaded
  through the scheduler.
- **Cross-process `process_info` for `dictionary`, real
  `stack_size`, `garbage_collecting` status during GC sweep.** Same
  layer-6/7 split as backtrace above.
- **`process_info(Pid, catchlevel)` returns `not_implemented`.**
  OTP 29.0.1 probe: `{catchlevel, 1}` -- an integer (active catch depth).
  DREAM's catch depth is a stack frame attribute inside `ProcessImpl`
  (layer 7), not accessible from layer 6. Honest-error pattern is
  preserved (does not raise badarg); full fix needs the layer-6/7 split
  resolved (same as `backtrace` / `stack_size` above).
  OTP source: `erl_bif_info.c:2168` `ERTS_PI_IX_CATCHLEVEL`.
- **`process_info(Pid, label)` returns `not_implemented`.**
  OTP 29.0.1: `{label, Term | undefined}` -- the process label set by
  `proc_lib:set_label/1` (stored as `'$process_label'` in the process
  dictionary). DREAM's process dictionary lives in `ProcessImpl`
  (layer 7). Fix together with `dictionary` / `stack_size` layer-split.
  OTP source: `erl_bif_info.c:2304` `ERTS_PI_IX_LABEL`.
- **`process_info(Pid, garbage_collection_info)` returns `not_implemented`.**
  OTP 29.0.1: `{garbage_collection_info, [{old_heap_block_size, N}, ...]}` --
  detailed per-process GC counters. DREAM's `ProcessHeap` does not track
  the full OTP GC counter set. Fix when the GC stats surface is added.
  OTP source: `erl_bif_info.c:2096` `ERTS_PI_IX_GARBAGE_COLLECTION_INFO`.
- **`sequential_trace_token` live 5-tuple not reconstructable cross-process.**
  `{sequential_trace_token, [] | {Flags, Label, Serial, Sender, LastCnt}}`.
  DREAM now returns `[]` (correct OTP absent-token sentinel). The live
  5-tuple requires the sender Pid from `SeqTraceToken` (layer 7 state).
  Full implementation deferred until cross-process execution state is
  reachable at layer 6. OTP source: `erl_bif_info.c:2161`.
- **`process_limit` and `port_limit` mismatch with OTP 29.0.1 defaults.**
  OTP 29.0.1 probe: `process_limit = 1048576`, `port_limit = 524288`.
  DREAM reports 262144 and 65536 respectively (reflecting DREAM's actual
  implementation limits). If these values gate external code (e.g. tools
  that scale pools to `process_limit / 2`), align DREAM's constants to
  OTP's defaults. Low risk at v0.6 single-node; note for v0.6 close-out.
- **`process_flag(error_handler)` already wired**, but module-loaded
  dispatch fallback still needs more empirical coverage of Elixir's
  `Kernel.ErrorHandler` path.
- **Process flags stored-but-ignored audit.** `process_flag/2`
  accepts flags that DREAM stores but does not fully act on
  (`priority`, `async_dist`, `message_queue_data`). Re-audit
  periodically.

## BIF surface gap-fill (erlang module)

- **`BifTable::dispatch`'s registry shim has no `catch_unwind`.**
  Only the pool wrapper (`bif_X_bif`) contains panics; a panicking
  BIF body reached via the registry shim kills the VM -- the exact
  class of the pdict REPL crash (2026-06-12). Needs a deliberate
  decision: catch at dispatch vs ban panicking bodies (the pdict fix
  chose typed errors; the next "unreachable" stub is a latent
  crash). resilience.md says degrade gracefully on the BIF path.
- **Three stale interp comments lie about pdict dispatch**
  (post-registration): `dreamvm-interp/src/lib.rs:7002-7007` ("/0
  forms have no BIF-table entries"), `:8637-8642` (+ ~9441 mirror),
  `:10674-10680` ("stubs return `undefined`" -- they panicked, now
  they raise misroute). Comment-only resync; fold into the
  dynamic-apply pdict wiring chunk (same files).
- **gc_bif pdict guards are hard `assert!` in release** while their
  comments and `docs/crates/dreamvm-interp.md` (~:1040) claim
  `debug_assert!`. A hand-crafted `.beam` mapping gc_bif onto a
  now-resolvable pdict BifRef would panic at runtime. Tolerable
  under the single-tenant trust model but contradicts resilience.md;
  reconcile assert-vs-typed-error and fix the doc claim.


- **Fabricated-shape sweep for NIF-surface BIFs (`prim_*`,
  `erts_internal`, anything implemented from a C NIF reading).** Two
  shipped `prim_tty` BIFs had invented contracts that their own unit
  tests then pinned: `wcwidth/1` returned `{ok, Cols}` where the C
  NIF returns a BARE int (badarith in `npwcwidth`'s arithmetic the
  first time a key was echoed), and the terminfo cap-name path only
  accepted flat iolists where the Erlang wrappers pass nested
  `[Char, 0]`. Both passed tests because the tests drove inner
  helpers with pre-flattened, self-invented shapes instead of the
  registered BIF with the OTP wrapper's exact call shape. Sweep the
  other NIF surfaces (`prim_buffer`, `prim_file` paths, `prim_inet`
  shims, `erts_internal`) for the same class: for each BIF, locate
  the C `nif_funcs[]` implementation + the Erlang wrapper call
  shape, and pin BOTH the argument acceptance and the return shape
  in a test that calls the registered BIF. See the test-discipline
  stewardship note added 2026-06-11.
- `erlang:get/1` + `put/2` BifFn dispatch safety (current stubs
  return wrong values silently if dispatched outside Bif1 override).
- `phash2` for Resources (DREAM-additive extension; stable zero
  hash preserved for now; promote when a consumer observes a
  collision gap).
- **Tracer side, still open**: IP-tracer port wiring; `call_time`
  per-MFA accumulator (`:eprof` substrate). DEFERRED.
- **OTP 28+ `kernel:erl_debugger` full attach** (live breakpoint
  suspension + resume) on top of the existing
  `erts_internal:breakpoint/4` / `notify_breakpoint_hit/3` stubs.
  Promote when a consumer drives it.
- Cross-node seq_trace token propagation: remote sends carry no
  token (local-node propagation works). Wire `DOP_SEQ_TRACE_TOKEN`
  augmentation on the dist wire. Required for full `:dbg`
  distributed causality tracing.
- `erlang:system_flag/2` remaining surface: `schedulers_online`
  (currently only `system_logger`, `fullsweep_after`, `min_heap_size`,
  `min_bin_vheap_size`, `backtrace_depth`, `microstate_accounting`,
  `cpu_topology` handled). `observer` writes `schedulers_online`
  interactively; substrate gap is single-scheduler.

## Stdlib BIFs

- `maps:filter/2` iterator argument -- intercepts for `map/2`,
  `filter/2`, `fold/3`, `foreach/2`, `filtermap/2` were dropped;
  auto-load path through `maps.beam` works, but no native fast path.
  Promote when perf bar measures it.
- `maps:update_with/{3,4}` external-fun trap path (currently
  synchronous fallback breaks preemption).
- **HO BIF differential oracle** for `lists` + `maps` -- expand
  beyond the initial 22 entries on the next stdlib sweep.
- **Native HO BIFs yieldable on long inputs.** The non-yielding
  path is the native HO BIFs registered in `HoBifTable`
  (`lists:sort/2`, `usort/2`, `merge/3`, `umerge/3`, `filtermap/2`,
  `zipwith/3`, `zipwith3/4`; `maps:merge_with/3`, `intersect_with/3`,
  `iterator/2` fun-order) which use sync `apply_fun` throughout.
  Converting to trap+resume requires: (a) changing `HoBifTable::dispatch`
  return type from `Result<Term, Exception>` to `Result<BifReturn, Exception>`;
  (b) adding multi-item `ApplyFunContinuation` variants (list-tail +
  acc); (c) adding resume handlers in
  `handle_sentinel_with_pending_apply_fun`. This IS the "multi-item
  apply_fun trap+resume" substrate piece named in the plan.md
  landmines. The `EtsFold` continuation is the template.
- `re:` PCRE2 engine (currently RE2; no lookahead / lookbehind /
  backreferences). PCRE2-only options are discarded with a warning.
- **Retire the `put_chars`/`setopts`/`getopts` intercepts** that
  shadow OTP `io.beam`. The io_server protocol substrate (phases
  A-D) is in place; confirm it has proven solid before retiring.
- `prim_tty:isatty/1`: intercept in place; real check deferred.
- `zlib:*` -- verify full OTP `zlib.beam` coverage on the next
  consumer touch (the common surface is implemented via flate2).
- **`peer` module substrate.** Remaining:
  - `prim_inet:async_accept/2` -- LANDED. Returns `{ok, Integer}` (u16
    counter) matching OTP; the shape bug (`{ok, Ref}`) was fixed in the
    v0.6 NIF-surface sweep.  Known gap: DREAM's counter is a global
    `AtomicU16` shared across all listeners; OTP keeps a per-socket
    counter (`async_ref` field in the driver struct).  In a
    multi-listener deployment two listeners could share counter values,
    so `{inet_async, L1, N, _}` and `{inet_async, L2, N, _}` are not
    globally unique.  `peer.erl` uses `_Ref` (wildcard) so this does not
    break the peer path; a per-listener counter is a correctness
    follow-up when a consumer that correlates refs across listeners
    emerges.
  - The `peer:start_link/1` end-to-end test (child node spawns,
    connects back, `Node.list()` includes it) requires a full DREAM
    daemon boot with `-sname` -- blocked on `erl_distribution` /
    `net_kernel` boot path in DREAM's OTP-AC runner.
- `xmerl` auto-load verification (rebar3 hex.pm manifest parsing).
  Pure Erlang but uses binary pattern matching; `xmerl_scan` calls
  `file:get_cwd/0` which requires `file_server_2` (Chain F +
  Chain A). Re-test once Chain A AC lands.
- `net_adm:ping/1` + `names/0,1` (gated on `rpc:call` from
  ERLY-OWNED cluster).
- **`escript` BIF surface verification.** rebar3 is an OTP escript;
  `escript:script_name/0` auto-loads but the full BIF surface
  (`escript:foldl/3`, `escript:run/2`, `escript:create/2`) is untested.
  Verify against the compat matrix before unblocking rebar3's startup
  path. See `docs/process/rebar3-empirical-investigation.md`.
- `meck`, `proper`, `triq` verification once `apply_fun` trap+resume
  + `code:load_binary/3` + `function_exported/3` land.
- `stdlib:zstd` (OTP 28+ NIF-backed compression). No Rust impl in
  DREAM; would undef on any call.
- `kernel:erl_debugger` (OTP 28+ process debugger). Gated on
  `erts_internal:breakpoint/4` BIFs above.
- `os_mon` application (`cpu_sup`, `memsup`, `disksup`).
  `:telemetry_poller`'s default `vm_measurements()` calls
  `memsup:get_system_memory_data/0` + `cpu_sup:avg1/0`. Without
  `:os_mon`, Prometheus VM metrics are missing/crash. Dependency:
  `open_port({spawn_executable, ...})` + `erlang:memory`.
- `ets:tab2file/2` + `ets:file2tab/1` -- standard ETS persistence.
  Used by `:cover`, dialyzer PLT, operator warm-cache scripts.
  Current DREAM impl uses a DREAM-native ETF format that operators
  cannot round-trip with OTP; document the divergence loudly or
  switch to OTP's `disk_log` format.
- OTP 27+ native coverage BIFs: `code:coverage_support/0`,
  `code:get_coverage_mode/{0,1}`, `code:get_coverage/2`,
  `code:reset_coverage/1`, `code:set_coverage_mode/1` -- stubs
  landed; `coverage_support/0` returns `false` so `cover.erl` falls
  back to form-patch path without crashing.
- `beam_lib:chunks/2` streaming-file-I/O dep -- cover form-patch
  needs `beam_lib:chunks` which needs streaming file reads.
- `OTP_VERSION` file at install root for release tooling (`mix`,
  `kerl`, `mise`, `asdf` read it).
- `json` module (OTP 27+, `stdlib/src/json.erl`) -- pure Erlang,
  auto-loads. No BIF gaps: `json:encode/1` and `json:decode/1` are
  pure Erlang using binary pattern matching. Probed against OTP 29:
  non-ASCII UTF-8 inputs (multibyte, emoji, `\uXXXX` escapes) all
  decode correctly in isolation. Correctness on DREAM depends on
  DREAM's bit-syntax (binary pattern matching) interpreter, not on
  `dreamvm-bif-jiffy`. The sweep hypothesis ("json:decode non-ASCII
  may block on bit-level repr") was probed: the `json` module itself
  is correct; any failure would manifest as a bit-syntax interpreter
  gap, not a jiffy BIF gap. Add a json-module `.beam` fixture
  exercising non-ASCII decode when a bit-syntax correctness sweep
  is scoped. Classification: **CONTINGENT** on bit-level binary repr
  completing.

### Stdlib coverage gaps (2026-06-12)

First-pass sweep: OTP 29.0.1 exports cross-checked against DREAM's
BIF_REGISTRY + PROCESS_BIF_REGISTRY + ETS_BIF_REGISTRY for all
high-value modules. Only BIF-backed (nif_error stub in OTP source)
functions missing from DREAM are classified v0.6-IN; pure-Erlang
functions auto-load from the OTP code path and are only blocked when
their BIF dependencies are absent. Methodology: live `erl` probe for
export lists; OTP source (`~/github/erlang/otp/`) for BIF-backend
verification; OTP source map `nif_error` lines -> function names.

**v0.6-IN (BIF-backed, real parity gaps)**

`erlang` module:
- `erlang:binary_to_list/3` -- RESOLVED. Landed in v0.6 stdlib sweep
  batch. 1-based inclusive slice `Start..Stop` returned as `[byte()]`;
  badarg on any out-of-range or `Stop < Start` per OTP `binary.c:377`.
  Unblocks `binary:bin_to_list/2,3`. Detail in scope doc.
- `erlang:list_to_pid/1` -- RESOLVED. Landed in v0.6 stdlib sweep
  batch. Parses `"<NodeIdx.Id.Serial>"` via `wants_process = true` BIF
  (needs `channel_no_to_atom`). Registered in `PROCESS_BIF_REGISTRY`.
  Detail in scope doc.
- `erlang:term_to_iovec/1,2` -- RESOLVED. Landed in v0.6 stdlib sweep
  batch. Returns single-binary iovec; satisfies
  `iolist_to_binary(term_to_iovec(T)) == term_to_binary(T)`.
  Scatter-gather optimisation deferred (no refc/sub-binary repr yet).
  Detail in scope doc.

`binary` module:
- `binary:list_to_bin/1` -- RESOLVED. Landed in v0.6 stdlib sweep
  batch. Shim delegating to `bif_list_to_binary_inner`. Detail in
  scope doc.
- `binary:longest_common_suffix/1` -- RESOLVED. Landed in v0.6 stdlib
  sweep batch. Suffix comparison over the min-length tail of all input
  binaries. Detail in scope doc.
- `binary:referenced_byte_size/1` -- RESOLVED. Landed in v0.6 stdlib
  sweep batch. Returns own byte size (correct for flat heap binaries;
  sub-binary backing-size deferred until sub-binary repr lands).
  Detail in scope doc.

`os` module:
- `os:env/0` -- RESOLVED. Landed in v0.6 stdlib sweep. Returns
  `[{KeyCharlist, ValueCharlist}]` via `std::env::vars()`. `os:getenv/0`
  (pure-Erlang wrapper that calls `os:env/0`) now works correctly.
  Detail in `docs/crates/dreamvm-bif-erlang.md` "v0.6 os environment
  BIF: `os:env/0`" section.
- `os:putenv/2` + `os:unsetenv/1` -- DEFERRED. `std::env::set_var` and
  `std::env::remove_var` are `pub unsafe fn` in Rust edition 2024.
  The workspace lint `unsafe_code = "forbid"` (and
  `#![forbid(unsafe_code)]` in `dreamvm-bif-erlang`) block any
  `unsafe {}` block in the crate. A feature gate or lint-downgrade
  decision is needed before these can land. Callers (`release_handler`
  during OTP upgrades) will get `undef` until then. See scope doc
  deferred section for the engineering reason and ADR 0009 context.

`ets` module:
- RESOLVED (stdlib-sweep gap-fill): `ets:delete_all_objects/1` -- clears
  all objects, keeps the table, returns `true`. DREAM exposes the public
  arity directly (`Table::clear` under the write lock) rather than the
  `internal_delete_all/2` shim; behaviourally equivalent. Registered in
  `ETS_BIF_REGISTRY` + `EtsRegistry::delete_all_objects`; 2 unit + 1
  oracle test, red-before-green vs OTP 29.0.1.
- RESOLVED (stdlib-sweep gap-fill): `ets:first_lookup/1`,
  `ets:last_lookup/1`, `ets:next_lookup/2`, `ets:prev_lookup/2` --
  OTP-25 combined iterate+lookup. Return `{Key, [Object]}` (object list
  ALWAYS proper; every object for bag/duplicate_bag) or `'$end_of_table'`,
  reusing the existing navigation + lookup machinery via the
  `key_lookup_pair` helper. Registered + `EtsRegistry::{first,last,next,
  prev}_lookup`; 8 unit + 6 oracle tests, red-before-green vs OTP 29.0.1.
- RESOLVED (paginated-match follow-up): `ets:match/1,3`
  (continuation variants), `ets:match_object/1,3` (continuation
  variants) -- BIF-backed paginated traversal. `match/3` is `select/3`
  with the `'$$'` result body, `match_object/3` with `'$_'`; both reuse
  the existing `select3` / `select_continue` batching machinery
  (`EtsRegistry::match3` / `match_continue` / `match_object3` /
  `match_object_continue`). The shared `batch_results` was fixed to
  embed `'$end_of_table'` in the cont slot on a short last page (OTP
  parity, also fixing a pre-existing `select/3` divergence). Registered
  in `ets_bif_table.rs`; 5 oracle + 5 oracle tests, red-before-green vs
  OTP 29.0.1.
- RESOLVED (paginated-match follow-up): `ets:select_replace/2` --
  atomically matches + replaces objects, returning the count replaced.
  Static per-clause key-preservation check (port of OTP
  `db_match_keeps_key`): a key-changing spec is `badarg` even on an
  empty table; replacement need not keep arity, only the key; key
  compared exactly; `bag` rejected, `set`/`ordered_set`/`duplicate_bag`
  supported; atomic under the table write lock. `EtsRegistry::
  select_replace` + `Table::select_replace`; 12 oracle + 12 oracle tests,
  red-before-green vs OTP 29.0.1.
- ~~`ets:select_reverse/1,2,3`~~ -- RESOLVED (2026-06-12). Reuses the
  existing select/select3/batch_results/select_continue machinery;
  ordered_set yields descending key order, hash-backed tables return
  the same result set as `select/2,3,1` per OTP. OTP-cited + live-probed.
- ~~`ets:slot/2`~~ -- RESOLVED (2026-06-12) as a virtual-slot model:
  ordered_set slot I = I-th object in ascending key order (OTP-faithful);
  hash-backed slot I = all objects for the I-th distinct key in HashMap
  iteration order. EOT at slot==count, badarg beyond; negative/non-int
  badarg. **Documented divergence (loud, debug-only):** for hash-backed
  tables DREAM's slot INDEX values differ from C BEAM's internal hash
  bucket numbers (DREAM uses a HashMap, not OTP's bucket array) -- the
  same inherent ordering divergence `ets:select/2` already carries.
  Traversal coverage is complete (slots 0..count-1 reach every object)
  and the EOT/badarg boundaries match OTP; only the opaque index->object
  mapping differs. OTP doc says slot/2 is "mostly for debugging" and
  programs should use first/next, so this is acceptable, but flagged
  here per beam-compatibility loudness. A program that asserts a SPECIFIC
  hash slot index will observe a different object than C BEAM.
- `ets:is_compiled_ms/1` -- BIF-backed (`ets.erl:801`); returns true
  if arg is a compiled match spec. Used by guards in `ets:match_spec_run_r`
  and some user code. Fix: add to `ets_bif_table.rs`; inspect the
  compiled-MS tag.

`string` module:
- `string:list_to_float/1` -- BIF-backed (`string.erl:181`); returns
  `{Float, Rest}` (strtod-style), not `erlang:list_to_float/1`'s
  plain `float()`. Used internally by `string:to_float/1`. Fix: add
  to `crates/dreamvm-bif-erlang/src/stdlib.rs` in the string section;
  call DREAM's float parser and return `{F, <<>>}` or `{error, no_float}`.

`erts_internal`:
- `erts_internal:spawn_request/4` -- already deferred in
  `erts_internal.rs` scope table. Promote to v0.6-IN when a real OTP
  consumer (`peer`, `erpc`, spawn-request-based `proc_lib`) fails an
  acceptance test. Currently DREAM's spawn path bypasses this protocol.

**v0.6-CONTINGENT (blocked on other substrate work)**

- `binary:decode_hex/1`, `binary:encode_hex/1,2` -- pure Erlang in
  OTP 26+ using bit-syntax comprehensions. Auto-load succeeds but will
  crash on any call if DREAM's non-byte-aligned binary operations are
  incomplete. CONTINGENT on bit-level binary repr completing.
**Modules covered by this sweep (no BIF gaps found)**

`math` (100% covered), `lists` (all native BIFs present), `maps`
(all BIF-backed fns present; HO paths deferred separately above),
`calendar` (pure Erlang, auto-load), `proplists` / `dict` / `sets`
/ `ordsets` / `gb_trees` / `gb_sets` / `queue` (all pure Erlang,
auto-load), `io_lib` (pure Erlang, auto-load), `unicode` (coverage
via `unicode_mod.rs`; detailed sub-function sweep deferred),
`gen_server` / `gen_statem` / `gen_event` / `supervisor` /
`proc_lib` (behaviour modules; auto-load; BIF deps verified green).

**Modules not yet swept (follow-up thread)**

`file` (detailed BIF-level; partial from compat matrix only),
`filename` (detailed), `unicode` (sub-function level), `re`
(existing backlog entry for PCRE2 engine), `zlib` (existing backlog
entry), `sasl` / `release_handler` detailed BIF surface, `observer`
/ `runtime_tools` internal BIFs, `inet_db` / `net_kernel` internal
BIFs, `mnesia` / `dets`, `logger`, `dialyzer` / `typer` stdlib deps.

### Continuation: filename / file / unicode / re / zlib / lower-priority (2026-06-12)

Second-pass sweep. Methodology: live `erl` probe for export lists
(`module_info(exports)`); OTP 29.0.1 source for NIF-backend
verification; cross-check against DREAM's `#[bif]` registrations in
`crates/dreamvm-bif-erlang/src/` and `crates/dreamvm-bif-file/src/`
dispatch.rs. Confidence: probed (P) = export list + OTP source
verified; source-inferred (SI) = OTP source only.

**`filename` module -- NO BIF GAPS**

`filename.erl` has zero `nif_error` stubs. All 19 exports are pure
Erlang path manipulation. Auto-loads correctly. Only external
dependency is `file:get_cwd/0` (already intercepted). No action
needed. (P)

**`unicode` module -- no BIF gaps**

- ~~`unicode:bin_is_7bit/1`~~ -- RESOLVED. Landed in
  `src/unicode.rs`. Byte scan returning `true` if all bytes < 128.
  Non-binary arg returns `false` (matches OTP C NIF behaviour:
  `erts_get_aligned_binary_bytes` NULL -> `am_false`).
  OTP source: `erl_unicode.c:unicode_bin_is_7bit_1`.

**`string` module -- already in backlog** (`string:list_to_float/1`
NIF; listed in first-pass 2026-06-12 above). The rest of the OTP 20+
unicode string API (`string:to_graphemes/1`, `next_grapheme/1`,
`next_codepoint/1`, `jaro_similarity/2`, etc.) is pure Erlang and
auto-loads. No new gaps found. (P)

**`re` module -- one NIF gap remaining**

The PCRE2 engine gap is already backlogged (see "Stdlib BIFs" section
above). Two additional NIF-backed functions were absent from DREAM:

- ~~`re:version/0`~~ -- RESOLVED. Landed in `src/re.rs`. Returns a
  static binary `<<"regex-1.12.3 (RE2/Rust)">>` -- the actual backend
  version, honest over PCRE2 impersonation. OTP probe: returns a
  `binary()`. Known consumers: test-only in OTP stdlib; no production
  caller found. Divergence documented in scope doc.
- ~~`re:internal_run/4`~~ -- RESOLVED. Landed in `src/re.rs` as a thin
  delegation to `run_inner`. The `FirstCall` 4th arg is ignored: DREAM's
  `run_inner` is stateless (the global-match position lives in the
  `{offset, X}` Options element, not in the BIF), so `FirstCall=false`
  is identical to `FirstCall=true`. OTP source: `re.erl:820` (spec),
  `:850` (NIF stub), `:1846` (grun2 call site).
  - **Residual (latent, NEW 2026-06-12): `re` `{offset, N}` option not
    advanced in `run_inner`.** `parse_run_options` accepts `{offset, X}`
    but `run_inner` does not advance the scan to position N -- it
    re-scans from 0. OTP's `grun2` drives the global path by re-calling
    `internal_run` with `[{offset, X} | Opts]`, relying on the NIF to
    start at X. DREAM never exercises this because `re:run/3` handles
    `global` natively inside `run_inner` (grun2 is bypassed), so it is a
    latent correctness gap only -- it would surface if the `re.beam`
    `grun2` dispatch path is ever activated. Fix when that path matters:
    honour `{offset, N}` as a start position in `run_inner`.

`re:grun/3`, `re:urun/3`, `re:ucompile/2` are pure Erlang and auto-
load; they call `re:run` / `re:compile` which DREAM intercepts. No
gap. `re:replace/3,4` and `re:split/2,3` are confirmed present as
native BIFs. (P)

**`zlib` module -- remaining NIF gaps**

DREAM intercepts 26 of 29 zlib exports as native BIFs (up from 21).
Confirmed present: `compress/1`, `uncompress/1`, `zip/1`, `unzip/1`,
`gzip/1`, `gunzip/1`, `open/0`, `close/1`, `deflateInit/1,2,6`,
`deflateSetDictionary/2`, `deflate/2,3`, `deflateEnd/1`,
`deflateReset/1`, `deflateParams/3`, `inflateInit/1,2`,
`inflate/2,3`, `safeInflate/2`, `inflateEnd/1`, `inflateReset/1`,
`inflateSetDictionary/2`, `inflateGetDictionary/1`.

Landed in this batch (CLOSED):
- ~~`zlib:deflateReset/1`~~ -- LANDED. Uses `flate2::Compress::reset()`.
- ~~`zlib:inflateReset/1`~~ -- LANDED. Uses `flate2::Decompress::reset()`.
- ~~`zlib:deflateParams/3`~~ -- LANDED. Strategy arg validated but not
  forwarded (flate2 public API has no strategy knob); level updated via
  `set_level`. Mid-stream continuity limitation: because the base
  streaming impl uses `Finish` for sync/full flushes, `deflateParams`
  resets the encoder at the new level rather than true in-stream param
  change. See "deflateParams mid-stream continuity" note in scope doc.
- ~~`zlib:inflateSetDictionary/2`~~ -- LANDED. `flate2::Decompress::
  set_dictionary()` (zlib-rs feature). Dictionary stored on stream for
  `inflateGetDictionary`.
- ~~`zlib:inflateGetDictionary/1`~~ -- LANDED. Returns stored dict or
  `<<>>` when none set.

Also improved: `inflate/2,3` now raises `error:{need_dictionary, Adler}`
(was `error:data_error`); `safeInflate/2` raises
`error:{need_dictionary, Adler, []}` (was `error:data_error`).

Still missing:

- ~~`zlib:inflateInit/3`~~ -- RESOLVED. Landed in `src/zlib_mod.rs`.
  `EosBehavior` enum (`Cut|Reset|Error`) added to `InflateStream`;
  the `safeInflate/2` path honours it at EOS. Invalid atom raises
  `error:bad_eos_behavior` (mirrors `zlib.erl:901` `arg_eos_behavior`).
  OTP source: `zlib.erl:473`; `zlib_nif.c:zlib_inflateInit`.
- `zlib:set_controlling_process/2` -- changes the owning pid of a
  zlib stream (for concurrent handoff). OTP: `zlib.erl:201`. Needs
  scheduler context (currently BIFs do not receive pid). Deferred
  until a consumer surfaces. (P) **v0.6-IN** (low priority).
- `deflateParams/3` mid-stream continuity -- true in-stream level change
  without prior finish requires live Sync/Full flush support in the base
  streaming implementation (see zlib_mod.rs scope doc). (P) **v0.6-IN**.

**`file` module -- three prim_file gaps not yet in scope doc**

The scope doc (`docs/crates/dreamvm-bif-file.md`) already tracks
`advise/4`, `allocate/3`, and `write_file_info/2,3` as deferred.
Three additional prim_file functions are absent from DREAM and from
the scope doc:

- `prim_file:read_line/1` -- RESOLVED. Implemented in
  `crates/dreamvm-bif-file/src/read_line.rs`; CRLF normalised to LF
  per `prim_file.erl:239`; OTP 29.0.1 probe shapes pinned by 5
  integration tests.
- `prim_file:read_handle_info/1,2` -- RESOLVED. fstat via
  `/proc/self/fd/{N}` routes through `fs_ops::read_file_info` for
  time rendering; stat-first + badarg ordering matches OTP; 3
  integration tests.
- `prim_file:altname/1` -- RESOLVED. Stub returning `{error,
  enotsup}` on Linux per OTP 29.0.1 probe; 2 integration tests.

`prim_file:list_dir_all/1` is already handled: the interp
(`dreamvm-interp/src/lib.rs:2669`) delegates it to `list_dir/1`
(DREAM-equivalent; raw filenames not distinguished). (P)

**Lower-priority modules (status, no deep dive)**

- `filename` -- SWEPT (100% coverage; see above).
- `logger` -- pure Erlang, no NIF gaps. Blocked on Chain A
  (`logger_olp`/`logger_sup` kernel supervision). Already in backlog.
- `sasl` -- pure Erlang, no NIF gaps. Blocked on Chain A AC proper
  boot. Already in backlog (release_handler section).
- `observer` -- pure Erlang + wxErlang GUI (OUT: wxErlang). The
  backend process (`observer_backend.erl`) uses only
  `erlang:system_info`, `process_info`, `statistics` -- all in
  backlog already. No new NIF gaps.
- `runtime_tools` -- one NIF crate: `dyntrace.erl` (DTrace/SystemTap
  probes; C NIF ABI, OUT per policy). All other modules (`dbg`, `sys`,
  `proc_lib` wrappers) are pure Erlang. No new BIF gaps.
- `inet_db` -- pure Erlang on prim_inet substrate. Already in backlog
  via inet coverage.
- `net_kernel` -- one NIF: `dflag_unicode_io/1` (`net_kernel.erl:235`;
  checks if remote node supports unicode IO on the distribution
  connection). Not in DREAM. ERLY-OWNED (distribution flag context);
  classify as **ERLY-OWNED** -- route to `erly-net-kernel-tokio` if a
  distribution consumer surfaces it.
- `mnesia` -- pure Erlang, no NIF gaps. CONTINGENT (existing backlog
  entry). Not swept at per-BIF resolution; pure-Erlang auto-load once
  Chain A + file_server_2 land.
- `dets` -- pure Erlang (disk_log-backed), no NIF gaps. CONTINGENT on
  Chain A + file_server_2. Not swept in detail.
- `dialyzer` / `typer` -- pure Erlang, no NIF gaps. Blocked on Chain A
  file I/O (`file:consult`) + `beam_lib:chunks` (streaming file reads).
  Already in backlog (compat-binary tree section).

**Modules covered by this continuation sweep (new v0.6-IN count: 12)**

`filename` (0 gaps), `unicode` (1 gap: `bin_is_7bit/1`), `string`
(0 new gaps beyond first pass), `re` (2 gaps: `version/0`,
`internal_run/4`), `zlib` (7 gaps: `deflateReset/1`, `inflateReset/1`,
`deflateParams/3`, `inflateInit/3`, `inflateSetDictionary/2`,
`inflateGetDictionary/1`, `set_controlling_process/2`), `file`/prim_file
(3 gaps -- RESOLVED: `read_line/1`, `read_handle_info/1,2`, `altname/1`).
Lower-priority modules classified but not swept at per-BIF resolution:
`logger`, `sasl`, `observer`, `runtime_tools`, `inet_db`, `net_kernel`
(one ERLY-OWNED NIF), `mnesia`, `dets`, `dialyzer`/`typer`.

## Network / TLS

- **Ranch echo round-trip probe** -- static investigation complete;
  B1 (prim_tty kernel supervisor) and B2 (file_server_2) are the
  ordered blockers. Once both land, un-ignore the ranch probe and
  confirm no additional BIF gaps. See
  `docs/process/ranch-verify-investigation.md`.
- Mutual TLS: full server-side client certificate verification
  (connect-side client certs and CN/SAN-to-node-name pinning in
  mTLS dist already work).
- `inet:controlling_process/2` caller-pid check (`{error, not_owner}`)
  + mailbox flush. Requires caller-pid threading into the BIF
  dispatch surface (cross-cutting change touching every BIF crate's
  `BifFn` type).
- TLS session resumption (correctness-acceptable today; perf
  CONTINGENT).
- SNI server-side `{sni_fun, F}` callback -- rejected at `ssl:listen`
  time with honest error; full crossing of the tokio/rustls boundary
  into an Erlang fun deferred.
- OCSP stapling -- knob landed (warns + proceeds); rustls
  integration deferred. See Security primitives section.

## Crypto

- **Password hashing strategy.** OTP doesn't ship argon2/bcrypt/scrypt;
  community NIFs (`:argon2_elixir`, `:bcrypt_elixir`, `:comeonin`) do.
  DREAM has no C NIF ABI. **Decision needed:** (a) ship
  `dreamvm-bif-password` (Argon2id + bcrypt + scrypt native Rust);
  (b) make NIF load failure surface clearly with guidance;
  (c) document as v0.6 limitation. (a) is the right production
  answer; (c) is the minimum acceptable.

## File I/O

- `file_server_2` registered process. Deferred to Chain A (needs
  OTP AC boot to spawn `file_server.beam` as a registered process).
- Async file I/O off scheduler thread (currently blocks). Trigger:
  profiler shows file I/O blocking a scheduler thread.
- `{time, T}` badarg parity in `prim_file:read_{file,link}_info/2`:
  unknown time value coerced to `local` instead of OTP's stat-first
  `{error, badarg}`; fix delegates time rendering to erly's
  `fs_ops` and retires the duplicate chrono conversion. See
  `docs/crates/dreamvm-bif-file.md` Deferred.

## Code loading

- `.boot` `$ROOT` / `$<Var>` placeholder resolution. ERLY-OWNED on
  the `erly-boot-script` side; DREAM consumes.
- Full `.boot` instruction set coverage (mnesia + others currently
  fail).
- Cover-compiled module support.
- Module-table cache + concurrent registry safety.

## Application / OTP

- **Chain A remainder (#36) -- OTP `application_controller` proper
  boot.** Remaining for true AC boot parity:
  - The env-seed-after-AC probe (`test/daemon/probe_env_seed_after_ac`)
    is `#[ignore]`d; un-ignore once `file_server_2` runs in test
    harnesses (the probe exercises the seed-after-boot ordering
    which requires a running AC environment).
  - `file_server_2` full boot via AC (Chain A prerequisite for
    many downstream items).
- **`global` module** auto-loads and runs through interp unchanged.
  Remaining blockers for full single-node smoke: Chain A AC proper
  boot needed for auto-start through kernel supervisor. Multi-node
  gaps: `erlang:system_info(creation)` system_info key (backlogged
  separately under BIF surface gap-fill).
- **`global_group` module**: cluster partitioning. Same status as
  `global`.
- **`release_handler` / `relup` / `appup` / rolling upgrade.**
  ERLY-OWNED scaffolding (`erly-release`).
- **Distributed applications** (failover / takeover).
- **`code_change/3`** callback invocation in hot reload.
- **`sys` module surface** -- verified loadable; pure-Erlang routes
  through gen_server system-message dispatch. Watch for
  `format_status/2` callback edge cases.
- **`init:stop/1` non-integer fall-through** -- verify the
  `init.beam` stop pathway against Chain A AC boot.
- **`mix release` embedded mode** -- `VmConfig::boot.boot_mode`
  stored + `Scheduler::run_one` autoload gate wired per integration
  tests. Verify with a real `mix release --mode embedded` flow once
  Chain A AC lands.
- **`ERL_DIST_PORT` inbound EPMD bypass** (skip EPMD registration
  entirely per OTP 23+ `-start_epmd false`; the outbound bypass
  works). Promote when a consumer needs zero-EPMD operation.
- **`Config.Provider` runtime injection** -- `application:set_env/3`
  called after boot. Requires AC proper boot (Chain A file_server_2
  phase).
- **`RELEASES` file end-to-end smoke** (via `release_handler`) --
  gated on Chain A; the `$ROOT/releases/RELEASES` reader/writer
  exists.

## Port

- ~~**`port_connect/2` `{Port, connected}` delivery.**~~ RESOLVED
  (2026-06-12). Confirmed OTP-faithful against `io.c set_port_connected`
  (:2339-2407): the BIF reparents only and sends NOTHING (the prior
  DREAM TODO claiming the BIF should deliver `{Port, connected}` was a
  misread, now corrected); only the bang-op path
  `Port ! {Owner, {connect, NewOwner}}` delivers `{Port, connected}` to
  the OLD owner. `op_send` now intercepts `Repr::Port` targets and
  routes through `dreamvm-port::dispatch_bang_op` (mirroring
  `erts_port_command` io.c:3971: `{_,{connect,_}}` / `{_,{command,_}}` /
  `{_,close}`), delivering the ack via the existing `deliver_send` reply
  path. 5 constructed port tests + 268 interp/69 port green.
  RESIDUALS (NEW 2026-06-12, deferred):
  - **`erlang:send/2` BIF not wired for port targets** -- only the `!`
    opcode (`op_send`) path is fixed; `erlang:send(Port, Msg)` via the
    BIF still hits `deliver_send`'s `BadTarget` -> `badarg`. Needs a
    port branch in the send/2 BIF (reuse `dispatch_bang_op`).
  - **`BangOpResult::Badsig` silently dropped** -- OTP sends a badsig
    exit signal to the port owner on a malformed control message
    (`io.c`); DREAM drops it. Wire the badsig exit-signal delivery.
  - Minor: `port_connect/2`'s now-unused `PortConnectInfo` return is
    dead code (the BIF correctly never delivers the ack) -- cleanup.
- ~~**`{Port, eof}` exit-signal delivery.**~~ DONE. By default a natural
  child EOF sends a port-exit signal (`{'EXIT', Port, normal}` to a
  trapping owner, silent for a non-trapping owner); the `eof` option
  suppresses that and delivers `{Port, eof}` instead. Wired via
  `PortMessage::Exit` + `Scheduler::deliver_port_exit_signal` (no new
  `Signal` variant needed -- the port-exit `From` is a Port, so it
  reuses the exit-signal trap/consume rule at the drain site rather than
  going through the Pid-keyed signal queue). See the `## Signal /
  process` Port-exit DONE entry for details.

## pg (Phoenix.PubSub / Phoenix.Tracker substrate)

- pg interpreter wiring: `Signal::Down` -> caller-pid sentinel
  cleanup pending scheduler context slot.
- pg dist-acceptor-wire oracle.
- **`Phoenix.Tracker.Shard` noproc race in 3-daemon cluster**
  (#tr-1 / #tr-2). Revised diagnosis: a Tracker.Shard
  crash-and-restart cycle triggered by cross-node pg/Tracker
  heartbeat traffic arriving right after dist connections establish.
  Existing retry loop in `cluster.rs` is a workaround. Next step:
  `DREAMVM_TRACE_EXIT_TO=Elixir.Phoenix.Tracker.Shard` in a 3-daemon
  run to confirm and identify the crash reason. Investigation notes
  in `docs/process/tracker-noproc-investigation.md`.

## Compat-binary tree

- **`erl` remaining gaps** -- `-boot`, `+K`, `+M*` flags; nested
  `-args_file` chaining (landed for daemon; not exposed on the
  bare-erl path yet); `.erlang` startup file; `-eval` full
  dispatch (Chain C second half).
- **Inline `-args_file <file>` in erl_flags is never expanded** --
  only `--vm-args` / release-discovered files go through
  `read_vm_args`; an `-args_file` token on the command line is
  recorded as an inert init flag, so a `-noshell` inside the file is
  invisible to both the shell decision and `init:get_argument/1`.
  Surfaced by the 2026-06-11 erl-shim review.
- **erlexec value-consuming flags vs the shim shell scan** -- the
  shim's `erl_shim_wants_shell` groups values by the "non-flag tokens
  follow their flag" rule, but erlexec knows per-flag arity: real OTP
  treats `-env FOO -noshell` as `-env` with two values (shell stays
  ON); the shim reads `-noshell` as a fresh flag and suppresses.
  Faithful fix needs an erlexec-arity table. Known divergence,
  documented here per beam-compatibility loudness; revisit if a real
  tool trips it.
- **Direct bare `iex`/`mix` symlink invocation semantics** -- all
  four shim basenames share the shell-unless-suppressed default, so
  a *direct* bare `iex` (not via Elixir's launcher script, which
  always injects `-noshell`) now opens an Erlang REPL rather than
  idling headless. Right behaviour is an IEx shell -- that rides the
  "Elixir release bundle" item below; basename-aware dispatch is the
  seam when it lands.
- **`epmd`** -- erly has `erly-epmd-tokio` (client); decision on
  shipping our own daemon vs piggybacking on system epmd.
- **`heart`** -- heartbeat auto-restart binary.
- **`run_erl`** + **`to_erl`** -- detached console + attach.
- **`erl_call`** -- RPC CLI.
- **Elixir release bundle + FHS install** -- the `bin/iex` symlink
  is wired; full Elixir boot still needs `-s elixir start_iex`
  dispatch and the `elixir.beam` / `eex.beam` / `mix.beam` modules
  loadable on the code path.
- **`gleam`** -- Gleam build tool runs against any BEAM; verify
  `gleam run` smoke after `-eval` full dispatch + `-boot` script
  executor for `start_clean` / `no_dot_erlang`.
- **`dialyzer`** + **`typer`** -- separate scoping pass; large.
- **`ct_run`** -- common_test framework runner; separate scoping.
- FHS layout decision (where DREAM installs so `which erl` resolves).
- asdf / mise / kerl plugin so version-managers work.
- **`-eval <Expr>`, `-s M F`, `-run M F [A...]`, `-noshell`** as
  first-class `erl`-compat invocation modes. Symptom to recognise
  (flagged independently by two 2026-06-12 investigation agents):
  `dream erl -- -noshell -eval 'io:format(...), halt().'` "hangs" --
  the eval is accepted-and-warned, never executed, so the embedded
  `halt()` never runs and the daemon idles until SIGTERM. Not a new
  bug; it is this gap wearing a confusing costume.
- **`.erlang` startup file** (#101) -- the `.boot` script path
  works; the lazy-load path (no `--boot`) is blocked on Chain C:
  stdlib is not preloaded, so dispatching `c:erlangrc/0` there
  would immediately fail with `{error, nofile}` from
  `code:ensure_loaded(c)`. OTP source: `lib/stdlib/src/c.erl::erlangrc/0,1`.
- **Nested `-args_file` inside `vm.args`** -- OTP supports recursive
  args-file chaining; DREAM's parser does not (daemon path landed;
  bare `erl` path remains).
- **VM flag wiring from `vm.args`**: `+t` (atom table size),
  `+Bd`/`+Bi`/`+Bc` (break mode), `+zdbbl`, `+W`. Most common
  flags landed; sweep for remaining accepted-and-ignored.
- **Reject or warn on unrecognised `+` flags** -- operators currently
  get zero feedback on `vm.args` typos.
- **`asdf-dream` plugin** for the asdf ecosystem.
- **`rex` gen_server auto-start** on distributed node boot
  (prerequisite for `erl_call` / `rpc:call` via the legacy `rex`
  path).

## Observability / introspection (BEAM-shaped only)

- **Introspection key-parity sweep (2026-06-12).** Full per-key detail
  + OTP 29.0.1 citations in `docs/process/key-parity-sweep-2026-06-12.md`.
  In-flight / resolved this session: `system_info` WS-1 garbage_collection
  max_heap_size, WS-4 multi_scheduling, WS-6 thread_pool_size, WS-7
  alloc_util_allocators, `statistics(run_queues)` MS-1, + the
  backtrace_depth/memory DREAM-EXTRA badarg cleanups (dispatched to a
  bif-erlang key-shape chunk). STILL OPEN (not yet dispatched):
  - ~~**WS-9 `system_info(cpu_topology)`**~~ RESOLVED (2026-06-12).
    DREAM was emitting the internal ERTS C-struct flat `[{cpu,...}]`
    form (a stale comment wrongly called it "the OTP read shape" -- OTP
    builds that flat struct then TRAPS to `format_cpu_topology/1` /
    `cput_i2e` which converts it to the nested `[{processor,[{core,
    [{thread,{logical,N}}]}]}]` external form). Since DREAM has no
    hwloc/cpuid detection it now returns `undefined` -- exactly OTP's own
    answer when `system_cpudata == NULL` (erl_cpu_topology.c:1564-1566),
    the only honest answer for a VM that cannot detect topology
    (a synthetic nesting would mislead CPU-binding tools). Comment fixed.
  - **WS-10 `statistics(run_queue_lengths|...|active_tasks_all)`**
    RECLASSIFIED (2026-06-12): NOT a fix-now divergence. DREAM's
    single-element list `[N]` is TRUTHFUL for its single-scheduler model
    (one run queue); the sweep compared it to a 32-core OTP box's
    33-element list, which is a scheduler-COUNT difference, not a shape
    bug. Forcing a multi-element list would lie about DREAM's scheduler
    count. The list NATURALLY grows to one-per-scheduler when the
    multi-scheduler substrate lands -- the per-scheduler length is then
    derived from the real pool, not hardcoded. DEFER to multi-scheduler.
  - **WS-11 `statistics(microstate_accounting)`** -- DREAM returns
    `undefined`; OTP returns a list of maps when msacc is enabled. Low
    priority (msacc off by default).
  - Architectural (leave as-is, documented): `time_warp_mode`/`time_offset`
    (DREAM has no multi_time_warp), `kernel_poll` (false vs true).
- **NIF-surface sweep residuals (2026-06-12).** From the prim_*/erts_internal
  fabricated-shape sweep (full detail in the sweep's commit + report):
  - **`prim_buffer:peek_head/1` missing NIF** -- in OTP `nif_funcs[]` but
    absent in DREAM; called by `prim_buffer:read_iovec/2` <-
    `prim_file:read_line/1`. Implement when read_line's iovec path matters.
  - **`prim_buffer:try_lock/1` + `unlock/1` missing NIFs** -- file-locking
    paths. Promote when a consumer needs prim_buffer locking.
  - **`prim_tty:wcswidth/1` arg-shape** -- OTP C NIF takes a binary of
    4-byte-LE wchar_t; DREAM takes a codepoint-integer list. Not on any
    boot path (internal uses go through wcwidth); fixing would break
    DREAM's own callers -- coordinate if ever wired.
  - **`erts_internal:get_creation/0`** -- DREAM returns `1` for a
    non-distributed node; OTP returns `undefined`. Deferred.
- **`DREAM_LOG_FILE` residuals** (2026-06-12 landing follow-ons): no
  `dream.toml [logging] file` rung (env-only, consistent with
  `DREAM_LOG`; config-file parity would belong in `dreamvm-config`'s
  precedence chain); no rotation / size cap on the file target (fine
  for trace sessions, matters for long-lived daemon logging);
  `dream run` never installs a tracing subscriber at all -- only the
  daemon path calls `dreamvm_logging::init`, so run-path Rust-side
  tracing goes nowhere regardless of target.
- **Fixture-shape audit sweep for case-identity folding.** OTP 29
  erlc folds `case Call of V -> V end` into a tail call and
  known-fun invocations into direct calls; the d1c suite was proving
  precedence on one opcode site while claiming five. Sweep other
  fixture-based tests that use the case-identity trick to claim
  non-tail position (erlang_runtime_bifs.rs already uses arithmetic
  pins; the rest of the tree is unaudited).

- **Dispatch-trace residuals** (the process-BIF + send streams landed
  2026-06-12; boot now shows 469 process_bif + 74 send events where
  it showed zero): `trace_send_bif` is sprinkled at six dispatch
  sites because no shared interp-side wrapper exists around
  `ctx.process_bif_table.dispatch` (different borrow/arg shapes per
  site) -- a future dispatch path can forget both traces; a
  consolidating helper is the follow-up. Minor: `Bif1`/`Bif2`/`GcBif`
  inline-BIF arms still emit no dispatch events (BIF-table only,
  lower diagnostic value), and the pid-id extraction idiom is
  inconsistent (`u64::from(..id())` vs `as u64`).
- **Crash-report stacktraces are shallow.** The user_drv badarg
  crash report carried `error_info` with only
  `[{gen_statem,terminate,7,[]},{proc_lib,init_p_do_apply,3,[]}]` --
  no frames from the actual raising site, and `[]` where OTP carries
  file/line annotations. Each raw-mode shell layer this session
  needed a full dispatch trace to localise what OTP's crash report
  states directly. Audit DREAM's stacktrace capture depth +
  annotation pass-through on the exception path.
- **`:dbg`** -- verification probe added; pure Erlang on top of
  `erlang:trace/3` (landed). Full smoke including IP-tracer port
  wiring is the remaining open scope.
- **`:recon` / `:redbug`** -- hex.pm packages; smoke test probe
  added (ignored in CI). Requires `rebar3` or `mix` project with
  packages fetched.
- **`:fprof`** -- ERLY-OWNED (`erly-fprof` + `-tokio` exist).
- **`:eprof`** -- ERLY-OWNED (`erly-eprof` + `-tokio`).
- **`:lcnt`** -- needs `erlang:system_info(lock_counters)` family
  (stub returns `[]`).
- **`:msacc`** -- ERLY-OWNED (`erly-msacc` + `-blocking` + `-tokio`).
- **`observer_cli`** -- community curses; pure Erlang. Drives
  every introspection BIF. Same community-package availability
  constraint as `:recon`.
- **SASL error reports + legacy `error_logger` shape.** Routes
  through OTP's gen_event mechanism; full path needs Chain A
  kernel boot (event manager). Not a BIF surface gap.
- **`logger_olp` full smoke** -- BIF primitives verified; the
  full end-to-end smoke needs OTP `timer` server + live `logger_sup`
  -- blocked on Chain A.
- **`logger_std_h` + `logger_olp` substrate** -- allow OTP's
  default handler to run. Requires `logger_sup` + `logger_olp` as
  real supervised kernel processes (Chain A).
- **`user_drv` + `group` full stack.** The io_server protocol
  phases (user registration, sync io_request round-trip,
  `io:get_line`/`get_chars`, `-remsh` passthrough) are in; the full
  user_drv/group stack rides the interactive-shell arc in plan.md.
  Largest daily-ops pain.

## Cluster ops + discovery

- **`net_adm:host_file/0`** -- pure Erlang using
  `file:path_consult/2`, which goes through `file_server_2`.
  Probe added (`#[ignore]`d with exact cause). Chain A remainder
  (file_server_2) is the remaining blocker.

## Daemon lifecycle + systemd

- **`logger_disk_log_h` file handler** -- OTP's rotating file log
  backend (`max_no_bytes` + `max_no_files`). Required for file-
  based logging (vs stderr-only). Dependency: `disk_log:*` + file
  write.

## Cgroup + NUMA + resource awareness

- **`+stbt` scheduler bind type** -- NUMA-aware CPU affinity.
  Multi-socket production hardware suffers L3 cache misses without
  this. Deferred to v0.7: approach is `core_affinity` crate +
  tokio's `on_thread_start` hook. Requires multi-scheduler substrate.

## Security primitives

### TLS hardening (single-tenant)

- **OCSP stapling** -- knob landed; full implementation deferred.

  The `[tls] stapling = true` knob and `{stapling, ...}` SSL option
  both parse correctly. When `stapling = true` is requested, DREAM
  emits a `tracing::warn!` once per call and proceeds without stapling.

  Implementation path (rustls integration):
  1. Custom `rustls::server::ResolvesServerCert` wrapping
     `ResolvesServerCertUsingSni`, attaching cached `OcspResponse`
     DER blob to each `CertifiedKey` from `resolve()`.
  2. Background task fetches OCSP responder URL from leaf cert's AIA
     extension, updates cached response before `nextUpdate` expires.
  3. Pass to `ServerConfig::with_cert_resolver`.
  4. Client-side stapling via custom `ServerCertVerifier`.
  5. Wire `TlsConfig::stapling` from `dreamvm-config` into
     `dreamvm-bif-ssl`.

### Crypto API surface

- **Password hashing strategy** (see Crypto cluster).

### `:public_key` surface

- **`public_key:pkix_path_validation/3` leaf -- residual non-standard
  cert algorithms.** The `crypto:verify/{5,6}` leaf is now correct for
  RSA + ECDSA cert signatures (any digest x any wired curve; the
  digest-curve hard-coupling that silently raised `notsup` on common
  pairings like P-256/SHA-384 is fixed and KAT-verified against OTP
  29.0.1). The call chain is documented explicitly in
  `docs/crates/dreamvm-bif-crypto.md` ("The `crypto:verify/5` ->
  `pkix_path_validation/3` chain"). Residual leaf gaps that still break
  a non-standard chain, each raising loud `notsup` (not a silent wrong
  answer): (a) DSS / ed448 / Ed25519ph / ML-DSA leaf signature
  algorithms -- `crypto:verify` supports `rsa`/`ecdsa`/Ed25519 (the
  **Ed25519 EdDSA leaf is resolved**: `crypto:verify(eddsa, none, ...)`
  via `ed25519-dalek`, KAT-verified against OTP 29.0.1 + RFC 8032 --
  see "EdDSA (Ed25519) sign/verify" in the crate scope doc); (b)
  RSASSA-PSS certs that demand a distinct MGF1 md (the `rsa` crate ties
  MGF1 to the signing digest -- see "Bounded PSS residual"). Promote
  per consumer: ed448 / Ed25519ph cert chains need a maintained ed448 /
  prehash-Ed25519 verify backend; ML-DSA needs a PQC backend. Out of
  immediate v0.6 web-PKI scope.
- **`crypto:verify(ecdsa, ...)` narrow error-parity residuals (pre-existing,
  loud, never silent-wrong).** Probed against OTP 29.0.1: (a) an unknown/bogus
  curve atom -> OTP raises `error:badarg` ("Could not get ECDSA public key"),
  DREAM raises `error:notsup`; (b) an `md5` digest -> OTP hashes and returns
  `false` (md5 is a built digest), DREAM raises `error:notsup` (md5 absent from
  `ecdsa_digest`); (c) error *ordering* when both curve and digest are bad --
  OTP resolves the key first (badarg dominates), DREAM checks the digest first.
  All three are loud errors, not a silent wrong `true`/`false`, and exercise no
  real web-PKI cert (md5/bogus-curve ECDSA certs do not occur). Promote only if
  a differential-oracle parity sweep flags them. Curve coverage beyond
  secp256r1/secp384r1 (secp521r1 is actually built in OTP-29) tracks under the
  existing "ECDSA with curves beyond secp256r1/secp384r1" deferred item.
- ~~**`PrivateKeyInfo` (PKCS#8) `der_decode` gap.**~~ RESOLVED
  (2026-06-12). Unencrypted PKCS#8 decodes (RSA inner with `'two-prime'`
  version + EC inner); the RSA `version` field was an integer-0 silent
  divergence (OTP returns the named-integer atom `'two-prime'`) -- fixed
  + tests pin OTP-probed shapes.
- ~~**Encrypted PKCS#8 (`EncryptedPrivateKeyInfo`, PBES2).**~~ RESOLVED
  (2026-06-12). `pem_entry_decode/2` with a password decrypts
  `BEGIN ENCRYPTED PRIVATE KEY` via PBKDF2-HMAC(SHA1/224/256/384/512) +
  AES-128/256-CBC (reusing the crate's existing pbkdf2/cbc primitives,
  no new deps), then recurses into the unencrypted PKCS#8 decode. Wrong
  password -> `badarg` (never silent-wrong). PBES1, AES-192, DES-EDE3,
  unknown KDF/PRF -> loud `notsup`/`badarg`. RESIDUALS (deferred):
  - **Documented divergence (loud): intermediate cipher-info shape.**
    DREAM's `pem_decode/1` returns the encrypted entry's cipher-info as
    `{<<CipherName>>, <<FullEncPkiDer>>}` and re-parses the DER at
    decrypt time, where OTP returns `{CipherName, #'PBES2-params'{Salt,
    IterationCount, KeyDerivationFunc, EncryptionScheme}}`. The common
    `pem_entry_decode(Entry, Password)` path is OTP-correct (DREAM
    re-parses internally); ONLY pure-BEAM code that manually destructures
    the PBES2-params record from the intermediate entry observes a
    divergence (niche). Reproduce OTP's ASN.1-generated record shape if a
    consumer needs it.
  - AES-128-CBC path implemented but lacks a dedicated test (AES-256 +
    SHA-family covered); add an AES-128 fixture test.
  - `pem_entry_decode/2` on an ALREADY-decoded key tuple falls through to
    `badarg`; OTP returns the tuple unchanged. Minor edge.
  - Legacy PBES1 + DES-EDE3 + AES-192: honest-`notsup`, implement per
    consumer demand.
- **PKCS#12 parsing** (#75) -- `.p12` / `.pfx` cert bundle loading.
  v0.6-CONTINGENT (trigger: operator with PKCS#12 provisioning).

### Binary_to_term safety (single-tenant)

- **`binary_to_term/2 [safe]` full atom-creation restriction.**
  Requires a tag-scanning pass before decode (fun-term rejection
  and `max_depth`/`max_size` caps are already enforced). Promote
  when a consumer relies on atom-creation restriction.

## Process-level resource caps

- **`fullsweep_after` process flag wire to `ProcessHeap::set_max_minor_gcs`.**
  Mechanism exists in GC; wire from flag storage is absent.
- **`max_heap_size` post-GC kill path.** The post-GC structural
  signal (cross-layer) remains; pre-GC enforcement and the
  error_logger warning work.

## Production monitor hooks

- **`{busy_port, true}` + `{busy_dist_port, true}`** -- back-
  pressure signal from port + dist send paths. No instrumentation
  today; absent from the codebase entirely.
- **`system_profile` event hook points.** `runnable_procs`,
  `scheduler` activity, `exclusive` mode. `ProcessStatus`
  transitions exist; profiling channel hooks don't.

## Rust-substrate OOM safety

- **`std::alloc::set_alloc_error_hook`** -- infrastructure landed
  (feature-gated `oom-hook`). Stabilise once Rust
  `alloc_error_hook` (#51245) ships stable.

## Other resilience

- **`cancel_timer` thread safety** under multi-scheduler.
  `dreamvm_timer` wheel has no documented thread-safety contract;
  latent bug for multi-scheduler chunk. CONTINGENT on multi-
  scheduler landing.

# Hot upgrade lifecycle

The existing `release_handler` / `relup` / `appup` entry is
ERLY-OWNED but the BIFs + behaviour callbacks it needs are spread
across other clusters. This section names them as a coherent set.

## Release handler dependencies

- **AC proper boot (Chain A) is a hard prerequisite.**
  `release_handler` calls `application_controller:get_master/1`,
  `application:which_applications/0`,
  `application_controller:prep_config_change/0` + `config_change/1`
  + `change_application_data/2` on every install.
- **Add `file:rename/2` + `file:make_link/2` to the release-handler
  smoke list explicitly** (both implemented under Chain F).
- **`application_master:get_child/1` live on DREAM's AC.**
  `release_handler_1:get_supervised_procs` calls
  `application_controller:get_master(App)` then
  `application_master:get_child(MasterPid)`. If the AC placeholder
  doesn't start real masters, `get_supervised_procs` returns `[]`
  and all `{suspend/resume/code_change}` instructions silently
  no-op.
- **`erl_prim_loader:read_file/1`** on DREAM's code path. Used by
  `release_handler_1:load_object_code`. Auto-loaded
  `erl_prim_loader.beam` calls down into `prim_file` (already
  present read side); smoke test needed before relup work.

## Behaviour callback dispatch verification

- **`sys:get_status` shape verification.** `release_handler_1:get_proc_state`
  pattern-matches `{status, _, {module, _}, [_, State, _, _, _]}`
  where `State` is `running | suspended`. DREAM's gen_server
  `system_get_status` reply shape must match exactly.
- **`gen_statem:system_code_change/4` dispatch.** gen_statem uses
  `code_change/4` (arity 4), not `/3`. Verify DREAM's sys-chain
  dispatches `/4` for gen_statem processes vs `/3` for
  gen_server/gen_event.
- **`supervisor:code_change/3` upgrade path.** `{update, Mod,
  supervisor}` low-level instruction calls `supervisor:code_change/3`
  which calls `Module:init/1` to get new child spec + diffs against
  current. Live upgrade test needed.

## Cluster semantics doc

- **`code:atomic_load/1` cluster meaning** -- "atomic" is single-
  node; cross-node atomicity requires `sync_nodes` in relup OR the
  DREAM 2PC path. Document when `atomic_load` lands.
- **DREAM 2PC vs OTP `release_handler` division of labour** --
  `release_handler` is per-node; DREAM's 2PC is a parallel DREAM-native
  fast path. They don't bridge today. Document the division.
  Investigation notes in `docs/design/atomic_load-cluster-semantics.md`.
- **`restart_emulator` in relup = clean shutdown in DREAM.** No in-
  process restart loop (heart-driven path is OUT); rely on
  systemd/Docker restart policies. Fail loudly on
  `restart_new_emulator` with `{error, no_erts_upgrade_path}`.

# Test infrastructure

- **`loom` concurrency harnesses** for (a) the MPSC signal queue
  replacement, (b) `DistInboxRouter` sharding, (c) `PortTable`
  Send+Sync -- the `SocketDeliveryRegistry` harness is the
  template. DoD on every multi-scheduler substrate chunk.
- **Property differential oracle xtask** -- given a proper property
  module, run against pinned OTP + DREAM, compare outcomes. Extends
  differential discipline to composition-level correctness.
- **Rust proptest expansion** to `dreamvm-interp` (load+call
  soundness), `dreamvm-ets` (match-spec purity), `dreamvm-gc`
  (reachability preservation), `dreamvm-distribution` (ETF round-
  trip identity). Proptest already a workspace dep.
- **`proper_statem` / `proper_fsm` stateful unlock** requires
  `erlang:trace/3` (landed) + `apply_fun` trap+resume.
- **`two_sessions_with_different_patterns_each_receive_own_events`
  is flaky** under parallel test execution; trace registry global
  state contention. Passes in isolation. Root fix is the test
  harness sharing VmRegistries across tests. Workaround:
  `cargo test ... -- --test-threads=1` for trace tests, or serialize
  via `serial_test` per-binary mutex.

# Erly consumption

Net-new erly crates DREAM should consume for v0.6. Each names a
specific v0.6 use case + wire-up location.

- **`erly-rpc-tokio`** -- `rpc:call/4` substrate. Wire in
  `dreamvm-distribution`.
- **`erly-io-host-core`** -- substrate-generic `io_protocol` group-
  leader host. Required for distributed `io:format`, `rpc:call`
  output capture, eunit io capture. Wire into a new `dreamvm-bif-io`
  or fold into `dreamvm-host-runtime`.
- **`erly-erpc-host-tokio`** -- erpc `SPAWN_REQUEST` handler.
  Required for `erpc:call/4` (Elixir's default RPC). Wire into
  `dreamvm-host-runtime`.
- **`erly-dist-pool-tokio`** -- async multi-peer connection pool +
  reconnect + fan-out. Wire into `dreamvm-node`. Solves the
  auto-reconnect + `DistInboxRouter` items.
- **`erly-trace-events`** + **`erly-tracer-client`** -- OTP binary
  trace file reader + IP-tracer client. Wire into new `dreamvm-trace`
  crate.
- **`erly-fprof-tokio`** + **`erly-eprof-tokio`** +
  **`erly-msacc-tokio`** + **`erly-cprof-blocking`** +
  **`erly-cover-blocking`** -- profiling/coverage async clients.
  Wire into new `dreamvm-bif-runtime-tools`.
- **`erly-crashdump`** -- OTP `erl_crash.dump` reader. Wire into
  future `dreamvm-crashdump` for OTP-text crashdump emit alongside
  CBOR.
- **`erly-process-info-tokio`** + **`erly-system-info-tokio`** --
  async cross-node introspection clients. Wire into
  `dreamvm-host-runtime` for cluster-ops queries.
- **`erly-persistent-term-tokio`** -- async cross-node
  `persistent_term` queries. Wire into `dreamvm-host-runtime`.
- **`erly-global-tokio`** -- async `global` registered-name
  queries. Wire into `dreamvm-host-runtime`.
- **`erly-anchor-tokio`** -- peer-side cleanup-on-disconnect.
  Required for tracing teardown on observer disconnect.
- **`erly-net-kernel-tokio`** -- async client for
  `net_kernel:get_state`, `connect_node`. Wire into `dreamvm-node`.
- **`erly-code-host-core`** -- substrate-generic `code_server` host.
  Required when peers query DREAM's code server via
  `{code_call, Pid, Req}`. Wire into `dreamvm-host-runtime` or new
  `dreamvm-bif-code-host`.

## Erly-side roadmap items DREAM should track

- **`erly-etf` is the leading 1.0 candidate per erly's plan.**
  `dreamvm-etf` + `dreamvm-distribution` + `dreamvm-bif-erlang` +
  `dreamvm-loader` all depend. Ensure DREAM's thin wrappers are
  clean before erly-etf hits 1.0 (Hyrum's Law kicks in).
- **`erly-sys` oracle is the last unfinished ADR-0008 oracle** per
  erly's plan. DREAM's `sys:get_state`/`replace_state`/`get_status`
  items depend.
- **Phase 9.5 capability triplets active in erly** (`erly-code` +
  `erly-code-blocking`, `erly-port-info` + `erly-port-info-blocking`).
  When erly ships `erly-code-blocking`, DREAM's
  `dreamvm-host-runtime` should pick it up rather than reinventing
  the wire codec.

## Erly crates NOT to consume (preempting future questions)

- `erly-node-blocking`, `erly-erldist-blocking`,
  `erly-dist-pool-blocking`, `erly-rpc-blocking` -- blocking-runtime
  variants; DREAM is tokio.
- `erly-genserver-*`, `erly-supervisor-host-*` -- DREAM runs OTP
  `.beam` files through interp; consuming Rust-native gen_server
  hosting would bypass interp + break BEAM-compat.
- `erly-erl-ast`, `erly-erl-rewrite`, `erly-core-erlang`,
  `erly-spec*`, `erly-types*` (direct) -- static-analysis tools;
  only earn place if Tier 2 JIT triggers.
- `erly-cluster*` (full surface) -- operator control-plane tools,
  not node-participant. DREAM is a participant.
- `erly-mnesia`, `erly-dets`, `erly-disk-log`, `erly-ets-snapshot`
  -- offline file readers, not runtime modules.

# Crate organization

## New crates

- **`dreamvm-trace`** (layer 6/7). Owns trace flag types, trace-
  event emission helpers used at dispatch sites, IP-tracer port
  resource type, per-MFA match-spec entry storage, `call_time` +
  `call_count` accumulators. `dreamvm-bif-erlang` exposes the BIF
  surface that delegates.
- **`dreamvm-bif-runtime-tools`** (layer 6). Wraps `erly-fprof`,
  `erly-eprof`, `erly-msacc`, `erly-cprof`, `erly-cover` exposing
  them as BIF surfaces matching the OTP `runtime_tools` application
  boundary.
- **`dreamvm-compat-bins`** (layer 8). Umbrella crate for the
  compat-binary tree: `erl`, `erlc`, `iex`, `elixir`, `mix`, `gleam`,
  `epmd`, `heart`, `run_erl`, `to_erl`, `erl_call`, `escript`. Each
  as a `[[bin]]` target.

## Crate splits

- **`dreamvm-sched` god-object decomposition** (also under
  Substrate). Split into `dreamvm-sched` (run loop), `dreamvm-env`
  (code/atoms/modules/ets), `dreamvm-controllers` (AC / boot).
  Land before multi-scheduler.

## Crates to branch (mirror ADR 0012 pattern)

- **`dreamvm-types`** (84-line scope doc, v0.6-CONTINGENT). Built
  for JIT Tier 2 which only lands if the perf bar demands it.
  Recommendation: move to a `tier2-prep` branch, remove from `main`,
  re-pull when the perf measurement triggers Tier 2 work. Needs an
  ADR.

## Crates to audit

- **`dreamvm-etf` vs `erly-etf` overlap.** DREAM ships `dreamvm-etf`
  alongside the `erly-etf` it consumes. Why both? Research thread:
  walk `dreamvm-etf` exports and decide per-symbol: upstream /
  DREAM-side / merge into `dreamvm-distribution`. Not blocking v0.6
  but worth a clean-up pass when other distribution work touches it.

# Concrete v0.6-IN items with known fix locations

- **`put_record/6` (opcode 189) -- OTP 29+ native-record creation.**
  Stub landed: modules with opcode 189 load cleanly and a stale call
  raises `error:{badrecord, Id}`. Full impl rated XL: requires
  `Repr::NativeRecord` in `dreamvm-term`, GC integration, per-VM
  `ErtsRecordEntry` table staged across code loads, module-load-time
  registration. Trigger: a real OTP 29 consumer compiles with native
  records (`is_native_record` always branches away in current OTP
  stdlib). See `docs/process/opcode-coverage-audit-2026-06-06.md`.

## Audit round 2 (2026-06-11): cross-crate items with fix locations + decisions

An independent two-round audit landed dozens of in-crate fixes plus a
build wave. These are the remaining items whose
fix spans crates a single-crate agent could not touch; each carries its
OTP citation, fix location, and decision inline. `DECISION:` marks a
direction already settled.

### Critical (corrupts running processes / production paths)

- **Per-process live-frame tracking for `soft_purge` / `check_process_code`.**
  `CodeServer::{soft,hard}_purge` (`dreamvm-code-server`) scan
  `Process.spawn_intent`, but `sched::drain::drain_spawn_intents`
  `take()`s `spawn_intent` once a process materializes -- so a process
  running OLD code past its spawn frame is invisible, and `soft_purge`
  returns `true` (purges live code) under it. `interp::check_process_code/2,3`
  is hard-coded `false` for the same root cause. **This breaks the
  headline Phoenix rolling-reload workload** (purge can drop code a live
  session still runs). OTP `erts_code_purger.erl::check_proc_code/4`
  (:186-245). FIX: a per-process "holds live frames in module M?" query
  in `dreamvm-process`/`dreamvm-interp` (the call stack lives layer-7;
  same layer-6/7 split as `process_info(backtrace)`), consumed by the
  code-server scan. A real failing test needs a running old-code process,
  not the synthetic `spawn_intent` re-insert. XL, architectural.

- **`sched::boot_executor::drive_until_exit` async-delivery race.**
  (`crates/dreamvm-sched/src/controllers/boot_executor.rs` ~521-531, the
  `RunResult::Drained` -> `next_timer_deadline` sleep.) When no process is
  `TrapWaiting` but a socket delivery is in flight, the loop sleeps all the
  way to the nearest `receive ... after` deadline without re-draining the
  socket-delivery registry -- so a `{tcp,...}`/`{ssl,...}` payload pushed by
  a reader task during the sleep is not delivered until a far-off timer
  fires. Affects the **production boot path** and leaves the six `tcp_*`
  probes latently flaky (one was stabilized in-test this session). FIX: cap
  the sleep to a small poll interval when
  `scheduler.socket_delivery_registry().registration_count() > 0`.

### BEAM-compat divergences (v0.6-IN)

- **`erlang:halt/{0,1,2}` skip pending io (RESOLVED).** OTP's default
  is `flush = true` (pending async io / port output drains before the
  OS exit); DREAM was calling `std::process::exit` directly and
  dropping the output. Fixed: the interpreter's `erlang:halt` intercept
  (`dispatch_erlang_runtime_bif`, plus the three dynamic-apply sites
  `Apply` / `ApplyLast` / `apply/3`) routes the flush=true integer path
  through the scheduler halt-drain (the same `SchedulerIo::pending_halt`
  channel `init:stop` uses) *without* running the application-shutdown
  walk. flush=false / `abort` / slogan / off-slot callers keep the
  immediate-exit BIF body (now flushing Rust-side stdio when flush=true).
  Tests in `dreamvm-sched/tests/halt_drain.rs` cover both the
  `call_ext_only` and dynamic-`apply_last` paths. Residual gap below.
- **`fun erlang:halt/0` via a native HO BIF skips the flush-drain.**
  Same class as the `apply_fun_inner` external-fun gap below: a
  `fun erlang:halt/0` dispatched by a *native* higher-order BIF (e.g.
  `lists:foreach(fun erlang:halt/0, [x])`) reaches `apply_fun_inner`'s
  static-BIF arm, which has no `ProcessBifCtx` and takes the immediate
  `process::exit` body rather than the halt-drain. Unusual usage (halt
  as a fun value to a native HO BIF); the three normal dynamic-apply
  sites are covered. Wire the halt-drain into `apply_fun_inner` when the
  external-fun arm gains `ProcessBifCtx` access (the same fix the
  runtime-intercept sweep below needs).
- **Daemon banners pollute the `dream erl` UX.** RESOLVED. Shell-mode
  tracing default raised to `warn`; `daemon_note!`/`daemon_enote!`
  already routed to `tracing::info!` in shell mode; the subscriber
  floor was the missing piece. `DREAM_LOG=info` recovers. Residual:
  `NodeTerminated` in `daemon_cmd.rs` drive thread uses raw `eprintln!`
  (not `daemon_enote!`) -- crash path, acceptable for now but worth
  gating on shell mode in a future cleanup pass.
- **Workspace Cargo version is stale (0.4.0; v0.5 shipped).** Leaks
  into the DREAM-identity surfaces only: `system_version`, the CLI
  boot/daemon banners, and the CBOR crashdump header.
  (`system_info(version)` no longer leaks it -- that key now reports
  the emulated ERTS version per the 2026-06-12 compat survey.) Bump
  `Cargo.toml workspace.package.version` when v0.6 versioning is
  decided; the strings self-heal.

- **Interp-level intercepts unreachable via dynamic apply
  (PARTIALLY RESOLVED).** The `dispatch_runtime_bif` family
  (system_info, memory, statistics, code-loading arms,
  erts_internal) is now reachable through all five dynamic-apply
  sites (`Apply`/`ApplyLast` opcodes, call_fun external-fun branch,
  erlang:apply/2 + /3 intercepts) via
  `dispatch_runtime_bif_for_apply`; the REPL evaluates
  `erlang:system_info(otp_release).` and
  `apply(fun erlang:system_info/1, [K]).` correctly. Remaining
  gaps in the same class: (a) `apply_fun_inner`'s external-fun arm
  (a `fun erlang:system_info/1` dispatched by a *native* HO BIF)
  has no `ProcessBifCtx` and still routes into erlang.beam's
  nif_error stub; (b) the non-runtime intercept families (code /
  init / file / port / persistent_term / pdict CallExt intercepts)
  are still unreachable via dynamic apply -- e.g.
  `apply(persistent_term, get, [K])` from erl_eval. Sweep those
  families the same way. **The pdict family was the sharpest case**
  (2026-06-12) and is now RESOLVED at the five proc_ctx-bearing
  sites: `Dispatcher::dispatch_pdict_bif_for_apply` (the
  `&mut self.process` sibling of `dispatch_runtime_bif_for_apply`)
  is wired at the `Apply`/`ApplyLast` opcodes, the call_fun
  external-fun branch, and the erlang:apply/2 + /3 intercepts,
  checked BEFORE the static BifTable lookup so it preempts the
  misroute stub. `dream erl` now serves `put/get/erase/get_keys`
  through the apply path with OTP-correct values, and the
  evaluator-death shell wedge is resolved (the shell stays
  responsive and `halt().` exits cleanly without needing
  `timeout -k`). Tests:
  `crates/dreamvm-sched/tests/erlang_runtime_bifs.rs` (six
  `pdict_*_via_*` fixtures, one per site, red-before-green verified).
  **Remaining pdict gap (NEW, ignored test):** the HO-BIF path -- an
  external `fun erlang:erase/1` dispatched by a *native* HO BIF
  (`lists:foreach`, `lists:map`, `maps:map`) -- still raises. It is
  NOT a pre-check in `ProcessImpl::apply_fun_inner` (verified: the
  intercept point is never reached for this path); `lists:foreach/2`
  is a native HO BIF whose `apply_fun` call is wrapped by the
  scheduler-side `BifProcess` impl, so the external fun routes around
  the interp-level intercept. Same gap (a) above covers the
  runtime-state family. The ignored test
  `pdict_via_higher_order_bif_apply_fun` reproduces it (OTP 29.0.1:
  `[1, undefined]`); un-ignore when the HO-BIF apply_fun dispatch
  path is investigated and the intercept is placed correctly.
- **Match-spec `IsFunctionArity` requires a literal N at compile
  time.** OTP compiles guard-BIF args as general expressions, so
  `{is_function, '$1', '$2'}` is plausibly legal there but a DREAM
  compile error. Unverified -- probe first, same family as the
  is_record landing.
- ~~**Match-spec list construction compiles as Literal.**~~ RESOLVED
  (dmc_list chunk; the compile path landed earlier and the
  dmc_list x do_catch interaction was pinned 2026-06-12). A list in
  expression/body position now compiles each element via the
  `Expr::List` path (mirroring OTP `dmc_list`), so `[['$1','$2']]`
  returns the BOUND values, all-literal `[a,b,c]` still produces the
  literal list, and a failing element yields `'EXIT'` per the body
  do_catch model. Live-OTP-confirmed: `[[{hd,'$1'},foo]]` over
  `{not_a_list}` -> `[['EXIT',foo]]`. Tests in `match_spec.rs`.
- ~~**Match-spec body do_catch probe vectors / body error model: OTP
  substitutes `'EXIT'` per failing instruction.**~~ RESOLVED
  (do_catch chunk, 2026-06-12). `eval_expr_body` implements OTP's
  `matchCatch` (`erl_db_util.c:5677`, FAIL_TERM `am_EXIT` :2241):
  body eval now substitutes `'EXIT'` per failing instruction and keeps
  the row (recursing into tuples/lists for element-level substitution),
  while GUARDS still drop the row on failure. Live-OTP-confirmed
  matrix: `[{is_record,'$1',42,3}]` -> `['EXIT' x3]`; `{{a,{hd,'$1'}}}`
  -> `{a,'EXIT'}`; `{'and'|'or'|'xor',true,5}` -> `['EXIT' x4]`;
  `{'not','$2'}` over `true/false/5/[1,2]` -> `[false,true,'EXIT','EXIT']`;
  `binary_part` OOB -> `['EXIT']`. 311 lib + 144 oracle tests.
  Residual: `ets:match_spec_run/2` (registry path, no caller pid) still
  guard-fails `self/0`/`node/0` -- see the guard_tab entry below.
- **Match-spec remaining `guard_tab[]` entries**: DONE (guard-set
  completion chunk, 2026-06-12). `is_integer/3`, `is_bitstring/1`,
  `map_get/2`, `node/0`, `node/1`, `min/2`, `max/2`, `binary_part/2,3`,
  and the `self/0` `dmc_self` special form all land; `self/0`/`node/0`
  thread the caller pid via a `MatchEnv` through the select family.
  Residual gap: `ets:match_spec_run/2` (the registry path with no caller
  pid) guard-fails `self/0`/`node/0` -- thread a caller pid into
  `EtsRegistry::match_spec_run` if a real consumer needs them there
  (OTP runs `match_spec_run` in the calling process). See below for the
  comparator divergence this chunk surfaced.
- **Match-spec ordering comparators use total-order, OTP uses
  arithmetic `erts_cmp`.** RESOLVED (comparator-arithmetic chunk). The
  `<`/`>`/`=<`/`>=` guard/body comparators now use the arithmetic order
  via an `arith_cmp` helper (`erts_cmp(A,B,0,0)`): a mixed int/float
  numeric tie is EQUAL, so `1 < 1.0` is false and `1 =< 1.0` is true,
  while cross-type pairs keep the standard term-type rank. `min/2`/`max/2`
  share the same `arith_cmp` home. Probed live on OTP 29.0.1 (the full
  `<`/`>`/`=<`/`>=`/`==`/`/=` x case matrix); red-before-green confirmed;
  5 oracle entries + 7 unit/oracle tests; scope doc + DoD updated. Cited
  `erl_utils.h:125-130` (`CMP_LT`/`CMP_GT`/`CMP_LE`/`CMP_GE`) +
  `erl_bif_guard.c` `slt_2`/`sgt_2`/`sle_2`/`sge_2`.
- **`xtask gen-ets-oracle` spot-checks are hardcoded 1-13.** An
  is_record spot-check (entry 14) would extend coverage; xtask was
  outside the is_record chunk's crate constraint.
- **Hoist a `Term`-level tuple-record predicate.** The is_record
  guard arm added a layer-legal but heavy `dreamvm-ets` ->
  `dreamvm-bif-erlang` dep edge (pulls loader/flate2/chrono into
  ets's build closure). The established sharing pattern for type
  tests is a `Term::is_*` helper in `dreamvm-term`; moving the
  tuple-record predicate there and pointing both consumers at it
  drops the edge. Three-crate refactor; deliberately deferred.
- **`NifStartBifIntercept` panics on a Trap-returning BIF.** The
  intra-module `-nifs([...])` intercept arm in `dreamvm-interp` only
  handles `BifReturn::Term` and panics on `BifReturn::Trap`. Latent:
  `prim_tty:read_nif/3` was exactly that shape until the 2026-06-11
  reshape to a sync read dodged it. Any future async NIF-intercepted
  BIF hits the panic the first time it is called via a local call.
  FIX: thread the Trap future through the intercept arm the same way
  `CallExt` does.
- **Kernel boot logs `Supervisor received unexpected message {'DOWN',
  Ref, process, Pid, normal}`.** Every `--start kernel` boot emits one
  such error report (observed on all `dream erl` runs). Some DREAM
  substrate delivers a monitor DOWN that OTP never sees (a monitor not
  demonitored on the success path, or a DOWN routed to the wrong
  process). Cosmetic in output but a real divergence; locate the
  monitor's origin and fix the leak.
- **ETS compiled match-spec must be a magic ref.** `ets:match_spec_compile/1`
  returns `{'$dream_ms', Spec}` (a tuple); OTP returns a MAGIC REF
  (`erts_db_make_match_prog_ref`), and `ets:is_compiled_ms/1` checks it.
  Observable via `is_reference/1`. Same representation class as `re:compile`,
  `binary:compile_pattern`, and zlib stream handles (all `Repr::Resource`
  where OTP uses `reference()`) -- treat as ONE cross-cutting work item.
  FIX: magic-ref support in `dreamvm-term` + a ref allocator threaded into
  the ETS BIF dispatch convention + a session `Ref -> compiled program` store.
- **Distribution live-path name/alias resolution. DONE (core).** The live
  daemon path (`route_events_to_inbox -> collect_dist_events ->
  sched drain.rs::apply_dist_events`) now resolves registered-name / alias
  targets via new `DistEvent` variants (`dreamvm-resources`) + scheduler drain
  arms (`dreamvm-sched`) + symmetric legacy `apply_events_to_table`
  (`dreamvm-distribution`): `RegExit{name,from,reason}` (op-37 ALTACT exit to a
  name), `AliasExit{alias,from,reason}` (op-37 ALTACT exit to an alias),
  `DemonitorPName{name,ref}` (`DOP_DEMONITOR_P` name target). `NoprocReply`
  gained `watched_name: Option<String>` so a name-target `MONITOR_P` noproc DOWN
  names the watched NAME (`{Name, Node}`), threaded through
  `DreamNode::send_monitor_p_exit_noproc` + `PeerConnection::send_monitor_p_exit_noproc`.
  OTP `dist.c:2367-2683` cited per variant. Red-before-green verified at the
  drain + collect level.
  REMAINING (deferred, separate engineering reasons):
  - **Distributed-spawn options: monitor-on-spawn + arity-vs-arglist badarg.**
    `collect_dist_events` only honours the `link` `SpawnOption`; `monitor`
    needs a parallel arm to the link work (a `dist_monitors` insert on the
    connection + a `ERTS_DIST_SPAWN_FLAG_MONITOR` reply bit + monitor-setup
    threaded through `apply_dist_spawn_request`) -- not trivially adjacent to
    name/alias exit. Arity-vs-arglist mismatch should reply
    `{error, badarg}` rather than spawning. OTP `erl_process.c` SPO_MONITOR +
    `dist.c` arg-list arity check. Group-leader threading already DONE by the
    SPAWN_REQUEST convergence.
  - **2-node differential verification.** The new variants are verified by
    drain-level + collect-level unit tests (synthesised `DistMessage` /
    `DistEvent` + ProcessTable/reply assertions), not a full 2-node daemon
    differential against C BEAM. A live `erl -name` peer doing
    `exit({global,Name}, R)` / `exit(Alias, R)` / `demonitor` of a name monitor
    into a DREAM daemon, asserting the resolved local effect + the
    noproc-DOWN-names-the-name wire shape, is the missing oracle (needs the
    `TEST_ERL_SNAME`-gated harness shape, like `live_node.rs`).
- **Dense channel-number index space.** OTP's remote-node channel number is the
  dense `atom_val(sysname)` (0..MAX_ATOM_INDEX, 0=local); DREAM packs
  `(shard_id<<20)|local`, so `ref_to_list/1`/`pid_to_list/1`/`port_to_list/1`
  output and `list_to_ref/1`/`list_to_port/1` parsing diverge. FIX: a dense
  monotonic global counter in the atom-table index layout + `dreamvm-term::AtomIndex`
  pack/decode + the `bif-erlang/process.rs::ref_node_slot` plumbing.
- **interp HO-BIF trap-resume** (was bundled with `maps:iterator/2` fun Order,
  now landed -- see below). A `.beam` fun passed to a native HO BIF
  (lists:sort/2, filtermap/2) parking on `receive` trips the `apply_fun` fault
  instead of trap-resuming. This is the substrate half
  (`setup_closure_entry`/`ApplyFunCall`, interp lib.rs ~4604-4660) -- still
  deferred. (Related: the `apply_fun` substrate smell already noted in
  cross-cutting observations.)
  DONE: `maps:iterator/2` with a fun Order was unreachable because CallExt
  resolved `BifTable` before `HoBifTable`. Fixed by guarding the regular
  `Some(bif_ref)` arm with `is_maps_iterator_fun_order` so a `Repr::Fun` Order
  falls through to the maps HO fallback (Fallback 2b). Atom-Order forms keep the
  fast path; a non-fun-non-atom Order still raises OTP-correct `badarg`. Covered
  by the `maps_iterator_fun` oracle fixture (descending/ascending walk + badarg,
  `scheduled = true`). Iterator construction uses sync `apply_fun`, so it does
  NOT need the trap-resume substrate above.
- **`controlling_process/2` mailbox flush + non-erlang `PROCESS_BIF_REGISTRY`
  wiring.** Owner-gate done in inet+ssl; the FLUSH (re-deliver queued
  `{tcp,..}`/`{ssl,..}` from old owner to new) needs cross-process mailbox
  access in `dreamvm-sched`. AND the interp only loads
  `dreamvm_bif_erlang::PROCESS_BIF_REGISTRY`; ssl/inet export their own that
  is never wired (`extend_process_bif_resolver` in `dreamvm` / interp).
  DECISION: wire all crates' PROCESS_BIF_REGISTRY into the aggregation (bounded);
  the mailbox-flush is part of the shared "scheduler mailbox-manipulation from a
  BIF" capability below.
- **Scheduler mailbox-manipulation capability** (unblocks several): pg
  `demonitor/2` flush, `controlling_process/2` flush. All need a way for a BIF
  to drain/rewrite another process's mailbox via the scheduler. Design it once.
  (Dist `DemonitorPName` does NOT need this -- it only removes a `monitors_in`
  entry on the named process; done in the live-path name/alias resolution
  chunk above.)
- ~~**`Signal::PortExit` on natural child EOF.**~~ DONE. A plain spawned port
  hitting EOF without soft-EOF now delivers the OTP-default port-exit signal to
  its owner: `{'EXIT', Port, normal}` to a trapping owner, silent unlink for a
  non-trapping owner (reason `normal`), matching `io.c` `driver_failure_term` ->
  `erts_deliver_port_exit(am_normal)`. Implemented as `PortMessage::Exit(reason)`
  in `dreamvm-port` routed through `Scheduler::deliver_port_exit_signal` (reuses
  the process exit-signal trap/consume rule) + `PortTable::remove_port`. The
  `eof` (soft-eof) option still suppresses the signal and delivers `{Port, eof}`;
  `exit_status` still fires its message first and does NOT replace the signal
  (OTP 29.0.1 probe matrix in `docs/crates/dreamvm-port.md`). The `{Port, eof}`
  option-message path was already implemented and is now locked in by test.
- **pg per-scope host isolation + `demonitor/2` flush.** `PgHostHandle`
  (`dreamvm-host-runtime`) has no scope parameter, so pg scopes collapse onto
  one host (OTP `pg:start_link(s1)`+`s2` are independent). DECISION: add a scope
  param to the host API. The demonitor flush is the mailbox-manipulation item.
- **Per-suspender suspend-count semantics.** DREAM models suspension as a single
  `Suspended` bit; OTP keeps a per-suspender nested count
  (`erl_process.c:9064-9210`). Consequences: one `resume_process/1` wakes a
  target suspended N times; any process can resume one it never suspended;
  async `erts_internal:suspend_process/2` returns `not_supported`. Paired change:
  data model in `dreamvm-process` + BIF wiring in `dreamvm-bif-erlang`
  (suspend_process/1 :5662, resume_process/1 :5712, erts_internal:suspend_process/2 :6625).
- **DREAM-wide stacktrace fidelity.** DREAM rebuilds stacktraces from the live
  stack (so `raise/3` does not preserve a caller-supplied trace verbatim) and
  emits `[]` location slots + a DREAM-only `[{ip,N}]` (no per-IP `{file,line}`).
  FIX: thread source-line metadata from the loader through `dreamvm-error`'s
  `StackTrace` + carry the supplied trace on `raise/3`. Broad; user-visible.
- **Top-level bare tail-call into a trapping BIF -> `UnsupportedInstruction`.**
  OTP rewrites heavy tail-BIF sites into a resumable `i_call_ext + deallocate_return`
  frame; DREAM's `Deallocate + CallExtOnly` with an empty stack has no frame to
  resume into. FIX: synthesize a top-level resume frame (interp substrate).
- **Export dual-source-of-truth** (investigate first). `function_exported/3`
  answers from the ExpT-derived registry while external dispatch scans
  `module.functions`. A mutated `.beam` (ExpT `fact/99` vs body `fact/1`) yields a
  registry export naming no dispatchable function. The loader is OTP-faithful
  (`parse_export_table` validates ranges, not arity-vs-body). REPRODUCE the
  auditor's OTP-29 result (`function_exported(factorial,fact,99) -> false`) before
  acting -- it suggests OTP WOULD register the corrupted arity. Spans ir/sched/
  bif-erlang/interp.
- **inet option strictness + `native_name_encoding`.** DECISION: (a) closed-socket
  `setopts/getopts -> {error,einval}` -- do it (low Phoenix risk). (b) `setopts`
  unknown-option strictness: the leniency masks UNIMPLEMENTED options, not
  truly-unknown ones, so the chunk is "audit which options Phoenix/Cowboy pass
  that DREAM ignores -> IMPLEMENT those -> then make truly-unknown strict (einval)",
  gated on a `just acceptance` run. (c) `+fnl`/`+fnu` filename encoding: parse in
  `dreamvm-cli`'s erl-flag parser, store as a VM-global in config/host-runtime,
  thread into `dreamvm-bif-file`'s `path` module (`native_name_encoding/0`
  currently always UTF-8 = OTP's `+fnu` Linux default, so no divergence on the
  supported config).
- **`binary_to_term` compressed-payload atom interning** (narrow residual): the
  new `etf::intern_atoms` (shipped this session) skips `COMPRESSED_EXT`, so a
  compressed non-safe payload's novel atoms still don't reach the node table.
  Needs the erly-etf decompress-then-walk helper (see ERLY-OWNED).

### Resilience / infra

- **`AtomLowerer::lower_atom` fallible (pervasive).** Returns `AtomIndex`
  (not `Result`) at ~40 sites across ir/interp/sched/cli/jit; the same
  `expect("atom table cap")` panics on atom-cap exhaustion. The top-level
  `dreamvm` facade entry points now return typed `VmError`, but deep interning
  sites still panic. DECISION: low priority (atom exhaustion is pathological,
  single-tenant); if closed end-to-end, prefer making only the loader / user-
  bytecode path fallible and leaving truly-internal interning as a framework-
  invariant panic (resilience.md).
- **Restore OTP default `logger_std_h` handler.** Currently suppressed, so
  `logger:get_handler_ids/0` omits `default`. Needs logger_olp/logger_sup
  overload-protection supervision in the scheduler/boot substrate.
- **`error_logger:get_format_depth/0` should read kernel env** (LOW -- deprecated
  since OTP 21). Hardcodes `unlimited`; OTP reads `application:get_env(kernel,
  error_logger_format_depth)` and returns `max(10, Depth)`. Needs ETS access
  from the native BIF surface.

### Test-infra + oracle discipline (ADR 0008)

- **Oracle regenerator project.** Make `gen-bif-oracle` /
  `gen-interp-oracle` / `gen-exception-oracle` FULL regenerators driving
  OTP over the entire committed input set (matching `gen-asn1-oracle`),
  tag genuinely-non-reproducible entries (e.g. distribution handshake
  nonces) with the `curated = true` + `curated_reason` carve-out
  formalized in ADR 0008's Amendments, and retro-tag the existing jiffy /
  distribution curated entries. Also folds in `xtask gen-jiffy-oracle`
  (reads a hardcoded list, not the committed TOML; clones unpinned
  upstream jiffy) and the lists/maps HO oracle drivers (inert `args=[]`
  rows; need an interp-driven harness to run an HO BIF end-to-end).
- **test-harness bindings-aware oracle assertion.** `assert_matches_oracle` calls
  `parse_term_notation` with EMPTY bindings, so oracle entries with `Pid(N)`/`Ref(N)`
  placeholders are SKIPPED. The harness already has `parse_term_with_bindings` +
  `TermBindings`; wire a bindings-aware entry point end-to-end through the
  bif-erlang/process oracle drivers (populate bindings, stop skipping).
- **Centralize `dreamvm-test-fixtures` dev-dep** in `[workspace.dependencies]`
  (spans 13 crates + root). Mechanical; partial conversion is worse than none.

### Cleanups / low

- **`float_to_list_scientific20` duplication.** `dreamvm-bif-lists::construction.rs`
  duplicates the exponent fix-up in `dreamvm-bif-erlang::stdlib::format_scientific_otp`;
  hoist one copy into `dreamvm-term` (shared dep).
- **`erlang:raise/2` is vestigial** (`bif-erlang/stdlib.rs:664`) -- OTP has no
  `raise/2`; the BEAM `raise` instruction only ever supplies error/exit/throw.
  Grep for interp callers; delete pre-1.0 if dead.
- **Remaining RSA-PSS gaps** (`dreamvm-bif-crypto`): distinct `{rsa_mgf1_md, X}`
  where X != signing digest -> `notsup` (the `rsa` crate ties MGF1 to the signing
  digest); a true RFC-8017 MAX-salt (`-2`) verifier. Documented in the crypto
  scope doc; promote when a strict consumer appears.
- **Infra:** the SessionStart worktree hook points cargo `target-dir` at the 63G
  `/tmp` tmpfs; many parallel agent worktrees fill it (ENOSPC). Point worktree
  targets at the on-disk home fs instead (`scripts/init-worktree-cargo.sh`).

### ERLY-OWNED (route to erly agent-pool)

- **Loader accepts the OTP-20 legacy `Atom` chunk that C BEAM rejects.**
  `erly-beam-format::iff.rs::select_atom_chunk` falls back to the latin-1 `Atom`
  chunk; C BEAM rejects with `BEAMFILE_READ_OBSOLETE_ATOM_TABLE`.
- **`[safe]` must decompress `COMPRESSED_EXT` before the safe atom check.**
  OTP decompresses first (`external.c:1744/1758`) then applies the safe check on
  the inflated stream. erly owns the zlib framing; needs an erly-etf decompress
  helper the dreamvm-etf prescan/intern can call (unblocks the compressed
  `binary_to_term` residual above).

# Cross-cutting design observations

- **Opcode coverage at 91.7% (132 active; 11 unsupported).** The
  coverage audit (`docs/process/opcode-coverage-audit-2026-06-06.md`)
  surfaced 11 gaps: `set_tuple_element/3` (pre-OTP-29 `.beam` only;
  zero impact on OTP 29 compiled code), `executable_line/2` and
  `debug_line/4` (coverage-instrumentation-only), native-record opcodes
  187/188/190/191 (stubbed as always-branch; no widespread OTP stdlib
  use yet), and `put_record/6` (opcode 189, Large). The Concrete items
  section above has the actionable entry for opcode 189.
- **`persistent_term:info/0` memory estimate is ~10x-100x low.**
  Fresh-eyes v3 F8: DREAM returns `count * size_of::<Term>() * 2`
  rather than walking stored terms. Observable if an operator reads
  `persistent_term:info()` and compares with OTP. Not blocking; fix
  when a v0.6 perf-instrumentation chunk touches it. Walk with a
  `Term::flat_size`-style estimator and sum.
- **The "stub returns wrong value silently" class of bug** is the
  recurring trap. Each is "accept and return plausible value" rather
  than "fail honestly." **Discipline:** when adding or auditing a
  BIF, the decision tree is (a) implement real semantics, (b) return
  honest error (`badarg`, `not_implemented`), or (c) document the
  stub and add a sweep entry -- never silently lie.
- **v0.6 backlog clusters are not dependency-sequenced.** Multi-
  scheduler substrate is a prerequisite for K3 reduction model, GC
  root-set narrowing, signal queue MPSC, per-VM isolation; term
  repr (bit-level binaries) blocks several `bs_*` opcodes;
  `apply_fun` external-fun trap path unblocks telemetry intercept
  removal. The flat-cluster shape does not make these chains
  explicit. Build a dependency DAG before the next big substrate
  chunk if sequencing becomes the bottleneck.
- **Memory entries for v0.5 / closed phases accumulate.** Memory
  at `~/.claude/projects/-home-devuser-projects-dreamvm/memory/` has
  substantial v0.5-era project entries. Periodic grooming: archive
  v0.5 phase entries; keep durable methodology entries.
- **`apply_fun` substrate complexity smell.** The trap+resume
  substrate landed across a long arc. The shape where DREAM tries to
  fit BEAM's process-yield semantics into Rust async is fundamentally
  lossy. **Worth a design review** when the next substantial
  substrate touch comes through.
- **`BifReturn` / `Result` pattern-match fragility.** The unsafe-jit
  shims missed wrapping `BifReturn::ApplyFunCall` in `Ok(...)`.
  `BifReturn` enum has 3 variants (`Term`, `Trap`, `ApplyFunCall`)
  all wrapped in `Result`, giving 4 effective shapes to match.
  Consider: is `BifReturn` the right type, or should the trap +
  apply-fun paths surface differently?
- **"Single-tenant correct" assumption masking real bugs.** Several
  `// single-tenant is fine` comments mark spots where the assumption
  may not hold under multi-VM tests. Sweep + reclassify under
  per-VM isolation (now Phase 2 landed).
- **Daemon argv-parsing pipeline has too many entry points.**
  vm.args + CLI flags + trailing `--` passthrough + `--sys-config` +
  `dream.toml` + env vars all converge on the same config. Document
  a precedence table before adding the next set of v0.6 knobs.
- **Per-surface key parity (process_info / statistics / port_info /
  system_info) re-verifies on every OTP bump** -- the checklist
  lives in `docs/process/otp-bump-procedure.md`; `bif-gap-sweep`
  catches new MFAs but not new keys on existing BIFs.
- **BIF-layer stubs left in place after interp intercept overrides.**
  `#[interp_override_ok]` acknowledges intentional dual paths. Audit
  any new interp intercept for corresponding BIF-layer stub.
- **Two distinct `Pid` types confuse caller-signature mechanics.**
  `dreamvm_term::Pid` (in-VM packed) vs `erly_symbols::Pid` (raw
  identity). Conversions are `pid.inner().clone()` one way and
  `dreamvm_term::Pid::new(erly_pid)` the other. Document the
  convention at the `wants_process` macro doc + add a compile-time
  check that the parameter type is the expected one.

# Migration documentation (v0.6 pre-ship)

User-facing documentation gaps. These do not gate the v0.6 code
work but block external evaluators and BEAM-user migration.

- **`mix test` against DREAM** explicit empirical scenario entry.
  Distinct blockers: `apply_fun` for ExUnit, `telemetry` for
  instrumented tests, `code:load_binary/3` for `meck`.
- **`tprof` end-to-end** -- gaps documented in the tprof probe;
  fold into `docs/profilers-guide.md` when closed.

---

# v0.6-CONTINGENT -- gated on perf bar

Lands only if `docs/stewardship/performance-bar.md` measurement
says it does. "We might need this someday" is not a trigger.

- **JIT Tier 2** (type-specialized dispatch) + `dreamvm-types`
  lattice consumer. Trigger: Tier 1 + LatencyPolicy + multi-scheduler
  does not meet the perf bar.
- **JIT y_stack model port** -- only if JIT grows cross-catch
  unwinding.
- **JIT reduction accounting (Tier 1)** -- correctness item
  (currently 0 reductions = JIT can spin infinitely). **IN, not
  CONTINGENT** despite living in JIT scope.
- **JIT `BifReturn::Trap` shim correctness** -- correctness; same.
  **IN.**
- **X-register file scale** (NaN-boxing / tagged pointer rep).
  Trigger: per-proc memory floor in perf bar. **TRIGGERED + MEASURED
  (2026-06-12).** `scripts/perf-spawn-rss.sh` measured the actual
  per-idle-process footprint: **DREAM 248 kB/proc vs C BEAM 2.4 kB/proc
  (~103x)** at 10k idle procs (linear; baseline-subtracted). The prior
  32 kB estimate was ~8x too low. BUT the measurement also REDIRECTS
  the work: the register file is only ~32 kB of the 248 kB. See the
  companion `dreamvm-process` per-proc-floor item below -- X-reg-scale
  ALONE leaves DREAM at ~216 kB/proc vs 2.4 kB, so the two must land
  together to move the number. Detail:
  `docs/process/perf-spawn-rss-2026-06-12.md`.
- **`dreamvm-process` per-process memory floor (NEW 2026-06-12, IN, not
  CONTINGENT).** The RSS measurement above isolated ~216 kB/idle-proc
  of footprint BEYOND the ~32 kB register file -- PCB struct sizing,
  initial heap floor, and/or scheduler-queue node allocation in
  `dreamvm-process`. C BEAM's whole idle-proc floor is 2.4 kB. This is
  the dominant component of DREAM's 103x per-proc memory gap and is an
  independent substrate item from X-reg-scale (which only addresses the
  register-file slice). Investigate `dreamvm-process`'s per-process
  allocation: PCB field sizing, `INITIAL_HEAP_SIZE`, and whether idle
  procs over-allocate. Pairs with the multi-scheduler + X-reg-scale
  substrate work. Detail:
  `docs/process/perf-spawn-rss-2026-06-12.md`.
- **CATree ETS backend.** Trigger: concurrent ETS contention
  appears under multi-scheduler.
- **Lock-free atom-table read path** (hazard-pointer). Trigger:
  atom intern throughput in profiles.
- **HAMT transition for maps > 32 entries.** Functionally correct
  today; performance diverges on large maps. Trigger:
  Phoenix.Presence with many users in perf bar.
- **`decentralized_counters` for ETS.** Trigger: counter contention.
- **TLS session resumption.** Correctness-acceptable; trigger:
  high-connection-rate deployment.
- **Acceptor pool single-mutex.** Phase 6.2 fix deadlock; scale-out
  remains. Trigger: load characterisation.
- **Per-pool GC variation.** Trigger: pool-policy diversity in
  scheduler design.
- **`unsafe-gc` arena, `unsafe-threaded-dispatch`, `unsafe-mailbox-
  linked-list`.** Per ADR 0009: feature-gated, default off, requires
  criterion evidence >=20% improvement on a realistic workload.
- **`compile_pattern/1` perf-bar measurement** -- the Aho-Corasick
  implementation is in; measure against the bar when the perf
  sweep runs.
- **Proportional reduction costs** for `crypto:hash` on large
  inputs.
- **Streaming / mmap `.beam` load path.** Trigger: load time in
  benchmarks.
- **`SelectVal` Box<[...]>** vs Vec. Trigger: criterion data.

## Perf-bar measurement status (2026-06-12 sweep)

See `docs/process/perf-bar-measurement-2026-06-12.md`. Second
criterion sweep against `main`. Outcome for the CONTINGENT gates:

- **UPDATE 2026-06-12: two C-BEAM-relative harnesses now exist**
  (`scripts/perf-throughput.sh` time oracle + `scripts/perf-spawn-rss.sh`
  memory oracle), so the time + memory gates are now adjudicable.
  Throughput verdict: 3/4 compute workloads FAIL the 1.5x bar (ring
  ~34-53x, sieve ~165x, fib 90x; factorial 0.69x PASS, bignum-specific).
- **X-register file scale -- TRIGGERED (prerequisite measurement DONE).**
  `scripts/perf-spawn-rss.sh` measured DREAM 248 kB/idle-proc vs C BEAM
  2.4 kB (~103x at 10k); the 32 kB estimate was ~8x low. The X-reg-scale
  CONTINGENT item is promoted (see the entry above), AND the measurement
  surfaced a NEW IN substrate item: ~216 kB of the 248 kB is
  `dreamvm-process` per-proc floor (PCB/heap), not register file -- the
  two must land together. The old "add a peak-RSS measurement" prereq is
  CLOSED.
- **Blocked-on-harness (cannot trigger or clear yet):** JIT Tier 2,
  CATree ETS, decentralized_counters, lock-free atom-table, HAMT
  large-map -- all need harnesses that still do not exist (C BEAM
  throughput oracle `scripts/perf-throughput.sh`, an ETS criterion
  bench, multi-scheduler contention, Phoenix-under-load load rig).
- **Cleared / deferred-correctly:** `unsafe-gc` arena stays
  unevidenced (safe GC clears budget by wide margin); `unsafe-mailbox`
  stays unevidenced (back_match/1000 = 2.8us, far under the 1ms
  trigger).

**Highest-leverage next perf task (UPDATED 2026-06-12):** the
throughput oracle + RSS oracle + fib fixture/bench all landed. The
adjudicated verdict (dispatch loop ~90x on bignum-free call/recursion;
per-proc memory floor ~103x) makes the **interpreter dispatch loop**
and the **`dreamvm-process` per-proc allocation floor** the two
highest-leverage substrate targets. Remaining harness gap: the
`gen_server` workload (blocked on the multi-module headless runner;
IN PROGRESS) and an in-VM erl-side timer to replace the `[C-floor]`
lower bounds.

**Missing benches still blocking gates:** ETS criterion bench (blocks
CATree / decentralized_counters triggers); multi-scheduler contention
rig; Phoenix-under-load load rig. (fibonacci fixture+bench and spawn
peak-RSS measurement -- DONE.)

**Doc drift:** `performance-bar.md` + `perf-bar-baseline-2026-06-06.md`
say "OTP 28.3"; `mise.toml` pins **29.0.1**. Sync in next grooming.

---

# ERLY-OWNED -- route to erly

Primitives DREAM consumes via thin wrapper. When v0.6 surfaces the
gap, route to erly's backlog.

- `:erpc` / `rpc:call/4` -> `erly-rpc-tokio`.
- `.boot` `$ROOT` resolution -> `erly-boot-script`.
- `:fprof` -> `erly-fprof`, `erly-fprof-tokio`.
- `:eprof` -> `erly-eprof`, `erly-eprof-tokio`.
- `:msacc` -> `erly-msacc`, `erly-msacc-blocking`, `erly-msacc-tokio`.
- `erl_crash.dump` generation -> `erly-crashdump`.
- `release_handler` scaffolding -> `erly-release`.
- Cluster ops primitives -> `erly-cluster*`.
- `erly_symbols::Pid` atomicity -> `erly-symbols`.
- `system_info` / `process_info` cross-node primitives ->
  `erly-system-info*`, `erly-process-info*`.
- `port_info` cross-node -> `erly-port-info*`.
- `sys` module host -> `erly-sys*`.
- `net_kernel` host -> `erly-net-kernel*`.
- `global` / `global_group` host -> `erly-global*`.
- `persistent_term` primitives -> `erly-persistent-term*`.
- Pure-Rust OTP-service convergence (`NodeSubstrate` seam) ->
  `erly-node-substrate`, `erly-node-substrate-conformance`,
  `erly-supervisor*`, `erly-genserver*`, `erly-app-runtime*`.

Verify erly-prep before consuming new erly surface (check erly's
`docs/process/plan.md` *Last completed* or erly `main`).

---

# v0.6-OUT -- explicitly out of scope

Named here so a cold pickup sees what we declined. Not deferred;
permanently out of v0.6.

- **Multi-tenant primitives.** Per-tenant atom partitioning, ETS
  quotas, reduction budgets, sandbox policies, audit log.
- **WASM, embedded microcontroller, unikernel.**
- **DREAM-specific OpenTelemetry stack.** Telemetry handlers fire
  correctly per BEAM contract; new DREAM-shaped surfaces are out.
- **C NIF ABI compatibility.** Curated Rust reimplementation
  remains the strategy; per-NIF surface ships as needed.
- **Reimplementing every OTP module from scratch.** DREAM consumes
  the OTP `.beam` files where possible; native fast paths only
  where measured.
- **`gen_sctp:*`** unless a consumer appears.
- **wxErlang GUI bindings.** Headless only.
- **`mFn:M:F/A`** for proprietary VM extension hooks.

Reclassified from OUT to CONTINGENT (the "no consumer" deferral
didn't hold up to scrutiny):

- **`:mnesia`** -- CONTINGENT (trigger: any application using
  mnesia for state).
- **`:ssh` + `:ssh_sftp`** -- CONTINGENT (trigger: any operator
  who wants SSH-based introspection or any application using SSH).
- **Atom GC** -- CONTINGENT (trigger: production node with long-
  running adversarial input). Default `+t 1048576` limit is real
  and breachable.
- **Adversarial bytecode hardening (single-tenant resilience).**
  CONTINGENT (trigger: any production deployment loading bytecode
  from non-trusted sources). Multi-tenant isolation is out; basic
  resilience against a misbehaving `.beam` is not. Per
  `resilience.md`: "DREAM is user-facing infrastructure; a crashing
  VM is worse than a typed error."

---

# Research threads (dispatch as backlog thins)

When `plan.md` *Now* + *Up next* + the regular backlog above are
exhausted, dispatch a research thread BEFORE declaring done.
Each is a named lead that surfaces net-new backlog entries.

## 1. Stdlib coverage sweep
Enumerate every module + exported function in OTP 29.0.1 stdlib
(`erts/preloaded/`, `lib/stdlib/`, `lib/kernel/`). Cross-check
against DREAM's coverage. Surface unmet entries.
Trigger: anytime; cumulative.
First sweep landed 2026-06-12: findings in `## Stdlib BIFs / Stdlib
coverage gaps (2026-06-12)` above. Modules not yet swept at per-BIF
resolution: `file`, `filename`, `unicode` (sub-fn level), `re`,
`zlib`, `sasl`, `observer`, `runtime_tools`, `inet_db`, `net_kernel`,
`mnesia`, `dets`, `logger`.

## 2. Tooling persona empirical loop
Install DREAM via mise. Run a BEAM developer's first-day flow:
`mix new myapp`, `mix deps.get`, `iex -S mix`, `mix test`,
`mix release`. Surface every break.
Trigger: after compat-binary phase lands; rerun on each iteration.

## 3. Observability smoke test
Attach `observer_cli` to a running DREAM node. Surface every
introspection BIF that errors or returns wrong shape. Repeat for
`:dbg`, `:recon`, `:fprof`.
Trigger: after the observability surface lands; rerun on regressions.

## 4. Phoenix-feature empirical loop
Drive the next Phoenix feature trace: channels, sessions, ecto /
dbconnection, presence under heavy churn. Surface the next BIF cliff.
First investigation round landed (`docs/process/phoenix-feature-investigation.md`).
Trigger: after each previous round lands.

## 5. OTP-version-bump dry run
Run all DREAM tests against the next OTP minor; surface every
divergence.
Trigger: when the OTP bump becomes ripe (Phoenix-dep forcing).

## 6. Perf bar measurement sweep
Run the v0.6 perf workloads (Phoenix LiveView under load, ring/fib/
sieve/gen_server/ets compute, dist throughput, cold start) against
current main. Record numbers. First v0.6 criterion baseline landed
(`docs/process/perf-bar-baseline-2026-06-06.md`); ring, sieve, and
gen_server ping-pong criterion benches added.
Trigger: after substrate cleanups land; rerun on each substrate chunk.

## 7. Cluster ops smoke
Drive `release_handler` rolling upgrade across 3 nodes; net
partition + heal; node drain; dynamic add / remove. Plan doc at
`docs/process/cluster-ops-smoke-plan.md`. Remaining piece: full
release_handler end-to-end, gated on Chain A.
Trigger: after `release_handler` scaffolding + Chain A land.

## 8. rebar3 / hex empirical loop
Erlang-native build flow: `rebar3 new`, `rebar3 compile`, `rebar3
shell`, `rebar3 eunit`, `rebar3 ct`, `rebar3 release`. Static BIF
cliff map landed (`docs/process/rebar3-empirical-investigation.md`).
Hard blocker on all commands: `file:consult/1` for `rebar.config`
(needs Chain A `file_server_2`). Use `REBAR_OFFLINE=1` for initial
testing post-Chain A.
Trigger: after Chain A `file_server_2` lands.

## 9. Dialyzer / typer empirical
Run dialyzer over a real Phoenix application using DREAM as the
runtime. Static dependency analysis landed at
`docs/process/dialyzer-empirical-investigation.md`.
Trigger: after dialyzer scoping pass lands.

## 10. Common Test empirical
Run a real OTP application's `common_test` suite via `ct_run`
against DREAM. Empirical investigation landed
(`docs/process/ct-run-empirical-investigation.md`); the remaining
blocker is Chain A `file_server_2` for the full ct_log path.
Trigger: after Chain A `file_server_2` lands.

## 11. Stress / soak
Run a representative Phoenix app for N hours under sustained mixed
load. Watch for memory leaks, FD leaks, process-table growth,
atom-table growth, signal-queue growth. Three gate durations (S1 1h,
S2 8h, S3 24h) and measurement metrics defined in
`docs/process/stress-soak-plan.md`.
Trigger: as v0.6 approaches readiness (S1 before each readiness-walk).

## 12. Migration documentation smoke
Walk the BEAM-user-to-DREAM migration path with the
`docs/dream-toml-schema.md`, `docs/mix-release-guide.md`,
`docs/operator-observability.md`. Surface every doc gap.
Trigger: pre-1.0 sweep.

---

# Methodology / cross-session observations

Design lessons that should bias future decisions. Reference material,
not work items. (Dispatch / worktree / integration lessons live in
`orchestration.md`, not here.)

- **Bias substrate-decision-time toward smoke-test discipline.**
  `docs/process/smoke-test-discipline.md` is underused. "If I move
  trap state onto Process, what does a Phoenix-dev persona see
  differently?" pulls UX concerns earlier than the empirical loop.
- **Multi-scheduler-readiness audit on each substrate change.**
  Every substrate refactor asks: "would this be different if I knew
  multi-scheduler was coming v0.6?" Bias the simpler refactor that
  way.
- **Minimal-daemon test rigs.** A minimal-daemon harness that
  exercises the run-loop + a single trapping BIF + dist accept
  without booting LiveView catches substrate bugs in minutes.
- **Re-examine the BIF intercept-vs-auto-load boundary.** Each
  intercept (ssl, gen_tcp, logger, io) is a future divergence risk.
  Intercept fewer things; lean on auto-load + trap substrate.
- **Intercept-shadows-real-code is recurring design debt.** Each
  new intercept declares its trigger-to-remove in the comment; each
  removal measures the boot stays green after.
- **Intercepts can mask MISSING FIXTURES.** Before deferring an
  intercept removal as "blocked on substrate," try removing against
  a test VM with the OTP modules the intercept would call preloaded.
- **"No internal consumer yet" is not a valid deferral reason for
  BEAM-compat behaviour.** The audience is `.beam` files compiled
  by real Erlang / Elixir / Gleam, not DREAM's own roadmap.
- **Sync `Handle::block_on` in a BIF body is a substrate smell.**
  Freezes every other BEAM process. For sync syscalls, use
  `std::net`; for genuine async, use `trap_io`.
- **Wholesale rewrites must port forward existing fixes.** Any
  non-trivial rewrite that touches the same surface as a recent
  load-bearing fix should grep for the fix's symbols before
  submitting; the fix's commit should land a unit test that pins it.
- **Bad-BIF-in-supervised-process cascade is a real diagnostic
  trap.** A symptom of "WS silent for 60s" can root-cause as a
  match-spec gap raising badarg 4 layers up in the supervision tree.
- **Test-fixture identity must be cluster-unique, not VM-unique.**
  Anything that crosses node boundaries must include `node()` or
  `System.system_time/1`; `System.unique_integer([:positive])` is
  per-VM.
- **LV `handle_info` for `Phoenix.Socket.Broadcast` suppresses the
  channel auto-forward to WS.** Cross-node LV test assertions should
  target rendered diff content, not the underlying
  `Phoenix.Socket.Broadcast` shape.
- **Match-spec gaps surface as restart-loop crashes, not loud BIF
  failures.** Crashes inside gen_server hot paths get rate-limited
  by logger; symptoms look like flakes.
- **Backlog observations that name a divergence must be verified
  against OTP before action.** Several "X diverges from OTP"
  entries during prior sweeps turned out misdiagnosed; always
  cite the OTP source line before opening a fix chunk.

---

# Standing background threads

Ongoing context; each awaits a forcing function.

- **Phase 3-5 empirical loop.** The probes at
  `crates/dreamvm/tests/phase{3,4,5}_*_boot.rs` are on the regular
  gate (un-ignored by Chain A infrastructure). They serve as
  regression guards for the OTP boot path.
- **Erly drift watch.** `../erly` changes under us; build breaks on
  upstream API drift are expected -- accommodate minimally on the
  dreamvm side, do not fix erly, route genuine erly concerns to
  the erly workspace.
- **North star (post-v0.6).** Pure-Rust single-binary DREAM =
  erly's OTP-service hosts (on `NodeSubstrate` seam) + DREAM's VM
  substrate. See ADR 0011, `docs/stewardship/erly-boundary.md`,
  `docs/crates/dreamvm-node-substrate.md`.
