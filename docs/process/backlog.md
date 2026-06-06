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
- **`Deallocate` / `call_*_last` zero-cost** vs BEAM's 1-reduction
  charge. K3 cluster; affects every function call with a stack
  frame.
- **Idle scheduler work-stealing.** Currently `thread::sleep`; v0.6
  needs parkable worker pool with work-stealing across schedulers.
- **Split `Scheduler` from VM environment.** God-object holds run
  loop + application controller + code server + module table + ets
  registry + atom table + BIF tables. Decompose into `Scheduler`
  (run loop) + `Environment` (code/atoms/modules/ets) +
  `ControllerSet` (OTP services). Land **before** multi-scheduler
  -- it will lock more state than it should without this
  decomposition. See `dreamvm-sched.md`.
- **Per-VM isolation Phase 2.** Phase 1 (persistent_term) and
  Phase 1.5 (cookie_store / IS_ALIVE_OVERRIDE / LIVE_NODE_ATOM /
  TRACE_REGISTRY) landed. Phase 2 covers:
  - `dreamvm-resources::socket_delivery::REGISTRY` -- 30+ free-function
    call sites in `dreamvm-bif-{inet,ssl}` + `dreamvm-host-runtime`;
    reader tasks (`tcp.rs::set_active_async`, `udp.rs::set_active_async`,
    `tls.rs::set_active_async`) spawn before slot context exists.
    Requires threading `Arc<SocketDeliveryRegistry>` through socket
    BIF call paths + reader-task constructors.
  - `async_bif::CURRENT_PID` -- `thread_local`; per-OS-thread isolation
    holds in practice but breaks if two schedulers share a thread.
    Same scope as the socket_delivery migration.
- **`PortTable` Send+Sync** for multi-scheduler safety.
- **Signal queue MPSC** instead of single-threaded `VecDeque` for
  multi-scheduler delivery.
- **`DistInboxRouter` pid-affinity sharding** instead of single
  shard (`shards[0]`).
- **Closure-spawn child not scheduled.** After landing
  `erlang:spawn/1` (8b8d399), `unlink_ack_protocol_passes` still
  fails -- parent's `receive {b_exiting, B}` times the scheduler-
  drain test out. SpawnIntent::Mfa is set with the closure's
  defining function + args=env; scheduler enqueues but child does
  not run. Suspect: env-only args pushed to x_regs but the closure
  entry expects them at offset != 0, OR child enqueued but the
  Unlink + 'go' signal/message race somewhere. Reproduce:
  `cargo test -p dreamvm-sched --test process_model_flags unlink_ack
  -- --include-ignored --nocapture` + trace child status across slots.

## GC + reduction model (K3 cluster)

- **GC reduction-cost charging.** OTP charges reductions for GC
  work; DREAM does not. Scheduler-fairness divergence.
- **Allocation-pressure GC trigger** + `need` parameter for
  `allocate_heap`. Currently GC fires every slot regardless.
- **Live-tagged x_reg root subset.** GC root set includes all 1024
  x_regs; OTP narrows to `live` operand. Over-conserves binaries
  in dead registers.
- **Per-pool GC variation** (multi-scheduler concern).
- **Old-gen initial capacity.** Currently `2 * INITIAL_HEAP_SIZE`
  (466 slots); BEAM starts at 0. Subtle but observable.
- **GC reduction-count differential oracle.** Required guard for
  the K3 items above.

## Term representation

- **Bit-level binary / sub-binary representation.** Non-byte-
  aligned bitstrings surface as `UnsupportedInstruction`. Affects
  `bs_match`, `bs_get_binary2`, `bs_create_bin`, `bs_get_tail`,
  `bs_get_utf{8,16,32}`, `bs_skip_utf{16,32}`, `bs_get_float2`.
  See `dreamvm-term.md` + `dreamvm-interp.md`.
- **Refc-binary repr.** Binary cloning on send is a measured
  Phoenix HTML broadcast cost. Refc-binary semantics needed.
- **DREAM-vs-OTP atom-key ordering divergence in `Term::cmp`.**
  DREAM uses string order; OTP uses atom-table-index order.
  Equality is correct; `</>` and `compare/2` ordering diverges.
  Documented in `dreamvm-term.md`. Promote to v0.6-IN once a real
  consumer surfaces.
- **`im 15.x` is archived upstream.** `imbl` is the maintained
  fork. Evaluate before 1.0 commits to a frozen dep.

## Distribution

- **`rpc:call/4`** end-to-end. Requires `erly-rpc-tokio`
  integration + `user` process for I/O. ERLY-OWNED on the
  protocol side; DREAM wires it up. (`dreamvm-distribution.md` C3)
- **DOP_FRAG send-side missing.** DREAM accepts fragmented inbound
  messages (recv-safe) but does not fragment outgoing payloads
  >64 KB. Large Phoenix Presence state replication may silently
  drop on the wire. Send-side fragmentation requires erly to
  advertise `DFLAG_FRAGMENTS=0x800000` in the default handshake
  flags + a buffer manager. Promote when a real consumer hits the
  wall.
- **Distribution group leader + I/O routing.** The `user` process +
  remote IO group leader for distributed `io:format` and `rpc:call`
  output capture. The `DOP_GROUP_LEADER` opcode is wired; the full
  IO device routing defers until the `user` process is built.
- **OTP-28 `DOP_ALTACT_SIG_SEND`** unified signal (`DFLAG_ALTACT_SIG`).
  Not implemented. Documented in scope doc Deferred section.
- **`strip_creation` real stale-pid detection.** Zeroing is safe for
  single-tenant DREAM v0.6. Honest check (compare inbound creation
  vs local node creation) deferred until local creation is threaded
  through the call chain. See `strip_creation` doc in `router.rs`
  and `dreamvm-distribution.md` Deferred section.
- **Cross-node creation tracking.** Local case landed (#92). Cross-
  node case (remote node restarts while peer holds its pids)
  requires substrate to track per-peer-node creation history.
  Promote when a real consumer hits it.
- **Cross-node monitor `{alias, demonitor}` semantics.** Cross-node
  alias delivery requires the dist path to carry alias refs (local
  side already resolves via `alias_table`; remote side needs
  `DOP_ALIAS_SEND` wiring extended for cross-node).
- **`erlang:disconnect_node/1` cannot return `false`.** Implemented
  as fire-and-forget queue + daemon drain; cannot return `false`
  (not-connected) without a synchronous read of the connection
  pool from layer 6. Deferred to the same seam as the per-VM
  isolation refactor.

## Process model + signals

- **Unbounded signal queue / unbounded mailbox.** Production OOM
  risk. `max_heap_size` is BEAM-standard.
- **alias_table dead-process cleanup gap.** `ProcessTable::alias_table`
  entries for dead processes are not cleaned up on `exit_process`.
  Semantically benign (sends hit the dead-pid `false` return) but
  a minor memory leak. Fix: drain alias_table entries owned by the
  exiting pid in `exit_process` alongside the link / monitor sweeps.
- **`process_info(Pid, backtrace|stack_size)` cross-process.**
  Returns empty for non-self pids because the call stack lives on
  layer-7 (`ProcessImpl`), inaccessible from layer-6 (the BIF
  surface). Architectural gap: would need a snapshot mechanism
  threaded through the scheduler.
- **Cross-process `process_info` for `dictionary`, real
  `stack_size`, `garbage_collecting` status during GC sweep.** Same
  layer-6/7 split as backtrace above.
- **`process_flag(error_handler)` already wired**, but module-loaded
  dispatch fallback still needs more empirical coverage of Elixir's
  `Kernel.ErrorHandler` path.
- **Process flags stored-but-ignored audit.** `process_flag/2`
  accepts ~6 flags that DREAM stores on the Process struct but
  does not act on (`priority`, `error_handler`, `async_dist`,
  `fullsweep_after`, `min_bin_vheap_size`, `max_heap_size`,
  `message_queue_data`). Each is now wired or moving toward wired;
  re-audit periodically to catch new "store-and-ignore" arms.

## BIF surface gap-fill (erlang module)

- `erlang:load_nif/2` honest result (real load or honest error).
- `erlang:error/3` EEP-54 `error_info` map (OTP 24+) -- options
  accepted and discarded; materialising the map in the stacktrace
  is deferred (no real consumer at v0.6).
- `erlang:statistics/1` (missing from BIF table).
- `erlang:set_cookie/{1,2}` + `get_cookie/{0,1}` BIFs.
- `erlang:node/0`, `erlang:nodes/{0,1}` BIFs.
- `erlang:backtrace_depth` flag.
- `erlang:get/1` + `put/2` BifFn dispatch safety (current stubs
  return wrong values silently if dispatched outside Bif1 override).
- `phash2` for Resources (DREAM-additive extension; stable zero
  hash preserved for now; promote when a consumer observes a
  collision gap).
- **Tracer side, still open**: IP-tracer port wiring; `call_time`
  per-MFA accumulator (`:eprof` substrate). DEFERRED.
- `erlang:memory/{0,1}` BEAM memory categories (`total`,
  `processes`, `processes_used`, `system`, `atom`, `atom_used`,
  `binary`, `code`, `ets`).
- `erlang:ports/0` (return list of all open ports).
- `erlang:port_info/{1,2}` full keys (`connected`, `name`,
  `command`, `links`, `id`, `input`, `output`, `os_pid`,
  `registered_name`, `monitored_by`).
- `erlang:halt/{0,1,2}` BIF (currently absent; OTP code calling
  `halt/1` hits `undef`).
- `erlang:process_info/1` (arity 1, all-keys form; currently not
  registered).
- `erlang:system_info` missing keys: `atom_count`, `atom_limit`,
  `ets_count`, `ets_limit`, `port_count`, `port_limit`, `memory`,
  `allocated_areas`, `lock_counters`, `microstate_accounting`,
  `dirty_cpu_schedulers*`, `run_queues`, `fullsweep_after`,
  `min_heap_size`, `min_bin_vheap_size`.
- **OTP 28+ `kernel:erl_debugger`** BIFs:
  `erts_internal:breakpoint/4`, `erts_internal:notify_breakpoint_hit/3`.
  Back the `erl_debugger` kernel module (OTP 28+ process-level
  debugger).
- `erts_internal:term_to_string/{1,2}` (internal pretty-print for
  error messages).
- `erts_internal:processes_next/1` (underlying
  `erlang:processes_next/1`).
- `erts_internal:purge_module/2` -- backend for `code:purge/1`.
- `erlang:check_old_code/1` -- queries two-version registry.
  Required by `release_handler_1` pre-flight scan.
- `erlang:check_process_code/{2,3}` -- old-code frame scan. `/3`
  async form (`erts_internal:check_process_code/1`). Required by
  `release_handler` and safe `code:purge` paths.
- `erlang:adler32/{1,2}` + `adler32_combine/3` on erlang module
  (distinct from `zlib:adler32`).
- `erlang:crc32/{1,2}` + `crc32_combine/3` on erlang module
  (distinct from `zlib:crc32`).
- `erlang:md5/1` + `md5_init/0` + `md5_update/2` + `md5_final/1`
  (legacy MD5 BIFs; used by `beam_lib` chunk identity,
  `systools_make`).
- `erlang:now/0` (deprecated OTP 18+; legacy code).
- `erlang:timestamp/0` -- preferred replacement for `now/0`
  wall-clock 3-tuple. Trivial given existing time substrate.
- `erlang:is_alive/0` -- returns `true` when node has registered
  name. Called by `net_kernel`, `global`.
- `erlang:monitor_node/3` with `[allow_passive_connect]` option --
  absent from DREAM (only the `process_flag(monitor_nodes, ...)`
  path exists). Used by `global:lock_on_known_node_known/2`
  (multi-node sync path). Not a single-node blocker but required
  for multi-node global operation. OTP source:
  `bif.c::monitor_node_3`.
- `erlang:system_info(creation)` -- missing from `system_info_value`
  match arms in `dreamvm-interp`. Returns the node creation counter
  used by `global:inform_connection_loss/2` for partition tracking.
  Only called in the `prevent_overlapping_partitions=true` + node-down
  path; not a single-node blocker.
- `erlang:is_builtin/3` -- BIF predicate; dialyzer + `erl_eval`.
- `erlang:seq_trace/{1,2}`, `seq_trace_print/{1,2}`,
  `seq_trace_info/1` -- underlying `seq_trace` kernel module. Used
  by `dbg`, `ttb`, distributed causality tracing.
- `erlang:processes_iterator/0`, `erlang:processes_next/1` --
  OTP 28+ chunked process-table iteration.
- `erlang:link/2` -- 2-arity form with options (OTP 28+, `priority`
  option).
- `erlang:dist_ctrl_*` family (6 BIFs) -- hooks for custom
  distribution transports. DREAM bypasses; auto-loaded OTP dist
  modules calling them silently undef.
- `erlang:date/0`, `erlang:time/0`, `erlang:localtime/0`,
  `erlang:universaltime/0` -- old-style calendar BIFs. Used by
  `error_logger_*`, `log_mf_h`, `sys.erl`, `calendar:local_time/0`,
  `calendar:universal_time/0`.
- `erlang:localtime_to_universaltime/{1,2}` -- inverse of
  `universaltime_to_localtime`.
- `erlang:universaltime_to_posixtime/1` -- inverse of
  `posixtime_to_universaltime`. Used by
  `calendar:datetime_to_system_time/1`,
  `calendar:rfc3339_to_system_time` (logger RFC 3339).
- `erlang:system_info` time-keys (`start_time`, `end_time`,
  `time_warp_mode`, `time_correction`, `time_offset`,
  `os_monotonic_time_source`, `os_system_time_source`). `start_time`
  required by `start_timer/4 {abs, true}`.
- `erlang:statistics/1` time-keys (`wall_clock`, `runtime`,
  `exact_reductions`, `reductions`) -- block eunit timing.
- `erlang:monitor(time_offset, clock_service)` -- must not crash
  in no-time-warp mode; OTel + telemetry arm this.
- `erlang:set_cookie/2` per-node-name override table (distinct
  from `set_cookie/1` global).
- **Zero-length cookie startup warning/error.** If no cookie
  configured AND `~/.erlang.cookie` fallback fails, warn loudly
  (open authentication is a silent security failure).
- **Cookie warn-on-missing path** as an opt-in mode. The auto-mint
  path won out at cherry-pick time; production deploys may want
  the loud warn variant back.
- `erlang:system_flag/2` real surface: `fullsweep_after`,
  `min_heap_size`, `min_bin_vheap_size`, `backtrace_depth`,
  `cpu_topology`, `schedulers_online`, `microstate_accounting`
  (currently only `system_logger` handled). `observer` writes
  `schedulers_online` interactively.
- `garbage_collecting` process status must be set around the GC
  sweep (`process_info(P, status)` currently never reports it).

### `erts_internal:*` surface gaps

OTP 29.0.1 exports 85 distinct `erts_internal:*` entries; current
DREAM coverage (post-audit #79): 25 OK, ~12 STUBBED, ~48 MISSING.
The high-priority missing/stubbed entries that block real workloads:

**Port BIFs** (called by `erlang.erl` port wrappers; PORT crate
exists, these need wiring):

- `erts_internal:open_port/2` -- `erlang:open_port/2`
- `erts_internal:port_command/3` -- `erlang:port_command/2,3`
- `erts_internal:port_connect/2` -- `erlang:port_connect/2`
- `erts_internal:port_close/1` -- `erlang:port_close/1`
- `erts_internal:port_control/3` -- `erlang:port_control/3`
- `erts_internal:port_call/3` -- `erlang:port_call/2,3`
- `erts_internal:port_info/1` -- `erlang:port_info/1`
- `erts_internal:port_info/2` -- `erlang:port_info/2`
- `erts_internal:await_port_send_result/3` -- async port-send
  completion

**Process/lifecycle**:

- `erts_internal:process_flag/3` -- `erlang:process_flag/3` (other-
  process form; caller: `erlang.erl:5523`)
- `erts_internal:process_display/2` -- `erlang:process_display/2`
- `erts_internal:suspend_process/2` -- `erlang:suspend_process/2`
- `erts_internal:is_process_alive/2` -- async form
- `erts_internal:await_result/1` -- task result await
- `erts_internal:dist_spawn_request/4` -- remote spawn
  (`erlang.erl:11052,11444`)
- `erts_internal:dist_spawn_init/1` -- remote spawn init

**Distribution / dist-channel data path**:

- `erts_internal:dist_ctrl_put_data/2` -- dist controller data push

**ETS internal** (called by `instrument.erl` / ETS layer):

- `erts_internal:gather_alloc_histograms/1` -- stub returning `[]`
  acceptable; promote when allocator histograms become required
- `erts_internal:gather_carrier_info/1` -- same
- `erts_internal:ets_super_user/1` -- ETS super-user mode
- `erts_internal:ets_info_binary/1` -- ETS binary info

**Code-loading**:

- `erts_internal:wait_release_literal_area_switch/1` -- literal
  area purge; code-purger path

**Misc / diagnostics**:

- `erts_internal:gather_io_bytes/2` -- I/O statistics
- `erts_internal:gather_sched_wall_time_result/1` -- wall-time
  cross-scheduler aggregation
- `erts_internal:await_sched_wall_time_modifications/2` -- same
- `erts_internal:system_flag_scheduler_wall_time/1` -- same
- `erts_internal:get_internal_state_blocked/1` -- internal debug
- `erts_internal:crasher/6` -- OTP crash facility
- `erts_internal:set_code_and_literal_cleaner_prio/1` -- code
  cleaner priority

**Stubbed-with-wrong-shape (silent misbehaviour risk)**:

- `erts_internal:get_dflags/0` returns all-zero flag tuple -- means
  DREAM advertises no capabilities in dist handshakes. Should
  expose real `dreamvm-node` dist-flags.
- `erts_internal:erase_persistent_terms/0` returns ok no-op --
  harmless at boot but wrong after hot-restart.
- `erts_internal:term_to_string/2` (arity 2) ignores `Limit` arg.

- `erts_debug:flat_size/1`, `erts_debug:size/1` -- term word-size
  calculators for memory analysis tools.

## Stdlib BIFs

- `lists:sort/2`, `usort/2` fun-comparator forms.
- `lists:merge/3`, `umerge/3` (return `undef` today).
- `lists:filtermap/2`, `zipwith/3`, `zipwith3/4`.
- `maps:iterator/{1,2}`, `maps:next/1` ordered iteration.
- `maps:merge_with/3`, `intersect_with/3` fun-comparator forms.
- `maps:filter/2` iterator argument.
- `maps:update_with/{3,4}` external-fun trap path (currently
  synchronous fallback breaks preemption).
- **HO BIF differential oracle** for `lists` + `maps`
  `fold`/`map`/`filter`/`foreach` + 16 others. Currently
  documentation-only; no assertions run.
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
  backreferences).
- `re:compile/2` options actually honored (`anchored`,
  `no_auto_capture`).
- `rand:seed_s/*` + `rand:uniform_s/*` state-passing API.
- `rand:` OTP-compat sequence (currently Xoshiro256++; OTP is
  `exsss`).
- `rand:` pdict `rand_seed` key written.
- `binary:replace/{3,4}` (missing entirely).
- `binary:compile_pattern/1` real Aho-Corasick (currently naive
  scan).
- `io:format` group-leader routing + `~p` + `~g`.
- Real `io_server` protocol replacing the `io:format` / `put_chars`
  / `setopts` / `getopts` intercepts that shadow OTP `io.beam`.
- `prim_tty:isatty/1` real check (currently hardcoded `true`).
- `zlib:*` native NIF surface (`open`, `close`, `deflateInit`,
  `deflate`, `inflate`, `compress`, `uncompress`, `zip`, `unzip`,
  `crc32`, `adler32`). Blocks `.ez` archive loading, HTTP gzip,
  `prim_zip.beam`. Note: `term_to_binary [compressed]` no longer
  blocks on this -- DREAM uses flate2 directly for ETF compression.
- `prim_buffer` NIF surface. Blocks `file:read_line/1` and buffered
  file I/O (log-file tails, config-file parsers, line-by-line
  escripts).
- `erlang:statistics(wall_clock)` + `statistics(runtime)` explicit
  support. Blocks `eunit` test timing; eunit otherwise auto-loads
  cleanly.
- `tprof` (OTP 26+ profiler). Uses `erlang:trace_pattern/3`.
- **`peer` module substrate (partial).** The exec-from-DREAM-binary
  path is blocked on 5 stacked items (see #83 investigation):
  1. **`hide` + `{env, Env}` options cause `badarg` in
     `dreamvm-port/src/ops.rs::parse_one_opt`** (the `_` arm fires).
     `peer.erl` always passes both. Fix: add `hide` as a no-op atom
     opt and `{env, [...]}` as a tuple opt that plumbs env vars
     to `std::process::Command::env`. `{stderr_to_stdout}` is also
     passed and needs the same treatment.
  2. **`progname` not synthesized in `configure_init_args`**
     (`dreamvm-cli/src/daemon_cmd.rs`). `peer.erl::exec/1` calls
     `init:get_argument(progname)` to find the executable; DREAM
     falls through to `default_erts()` which finds OTP's `erlexec`,
     not the DREAM binary. Fix: set `-progname <dream-binary-path>`
     using `std::env::current_exe()`.
  3. **`-user peer` boot path not wired on the child side.** When
     DREAM is spawned as the peer child (argv contains `-user peer`),
     DREAM synthesizes `nouser` unconditionally in
     `init_get_argument_answer`, which shadows any `-user peer`
     coming through `erl_flags`. Fix: check `init_args` first in
     the `nouser` synthesis arm; let a real `-user` flag win.
  4. **`net_kernel:longnames/0` not intercepted.** `peer.erl` calls
     this to choose `-sname` vs `-name`; DREAM has no intercept;
     falls through to the OTP `.beam` which calls the `net_kernel`
     gen_server (not running on a non-distributed node). Fix: add
     `net_kernel:longnames/0` intercept returning `false` (short
     names) when not distributed.
  5. **`prim_inet:async_accept/2` missing for TCP alternative
     connection path.** Only `prim_inet:open/{3,4}` stubs exist.
  - `DOP_SPAWN_REQUEST`/`DOP_SPAWN_REPLY` wiring landed (#115); the
    `peer:start_link/1` end-to-end test (child node spawns, connects
    back, `Node.list()` includes it) still requires a full DREAM
    daemon boot with `-sname` -- blocked on `erl_distribution` /
    `net_kernel` boot path in DREAM's OTP-AC runner.
- `xmerl` auto-load verification (rebar3 hex.pm manifest parsing).
  Pure Erlang but uses binary pattern matching.
- `net_adm:ping/1` + `names/0,1` (gated on `rpc:call` from
  ERLY-OWNED cluster).
- `xmerl` autoload -- `xmerl_scan` calls `file:get_cwd/0` which
  requires `file_server_2` (Chain F + Chain A). Re-test once Chain A
  AC lands.
- `meck`, `proper`, `triq` verification once `apply_fun` trap+resume
  + `code:load_binary/3` + `function_exported/3` land.
- `stdlib:zstd` (OTP 28+ NIF-backed compression). No Rust impl in
  DREAM; would undef on any call.
- `kernel:erl_debugger` (OTP 28+ process debugger). Gated on
  `erts_internal:breakpoint/4` BIFs above.
- `kernel:seq_trace` -- auto-loads but immediately undefs on
  `erlang:seq_trace/2` (added above).
- `kernel:erts_debug` -- auto-loads but mostly undefs (`flat_size`,
  `size` already in backlog; remaining surface unaudited).
- `dets:*` standalone BIF surface -- distinct from `:mnesia`. Many
  OTP apps use `dets` for lightweight persistent storage. Erly has
  `erly-dets`. Dependency: file write path.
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
- `persistent_term:get/0` (arity-0; list all keys). Missing form.
- `code:load_abs/1` -- path-based loader. eunit blocker (test
  fixtures specifying file path).
- `code:delete/1` -- complement to `code:purge/1`; current -> old
  slot move without process kill. Used by meck/mox before reload.
  Required by `{remove, ...}` relup instruction.
- `code:replace_path/2` -- updates code path during relup
  `point_of_no_return`.
- OTP 27+ native coverage BIFs: `code:coverage_support/0`,
  `code:get_coverage_mode/{0,1}`, `code:get_coverage/2`,
  `code:reset_coverage/1`, `code:set_coverage_mode/1`. Minimum:
  `coverage_support/0` returns `false` so `cover.erl` falls back
  to form-patch path without crashing.
- `prim_file:sendfile/8` -- zero-copy file-to-socket. Used by
  `file:sendfile/{2-5}` which Bandit + Cowboy use for static files.
- `prim_file:copy/3` -- in-kernel file copy. Used by `file:copy/{2,3}`.
- `compile:forms/2` auto-load chain -- gates `meck` (mock
  generation) and `cover` form-patch fallback. Compiler is pure
  Erlang; blockers are bit-binary repr + HAMT maps + ~30 compiler
  module auto-load chain.
- `beam_lib:chunks/2` streaming-file-I/O dep -- cover form-patch
  needs `beam_lib:chunks` which needs streaming file reads.

## Network / TLS

- Mutual TLS (client certificate verification on the server side).
- `ssl:controlling_process/2` mailbox flush wiring: BIF dispatch
  through `ssl::PROCESS_BIF_REGISTRY` parallel to the
  `dreamvm_bif_erlang::PROCESS_BIF_REGISTRY` path. Without it the
  flush call site cannot reach `bif_controlling_process_2_proc_inner`.
- `inet:controlling_process/2` caller-pid check (`{error, not_owner}`)
  + mailbox flush. Requires caller-pid threading into the BIF
  dispatch surface (cross-cutting change touching every BIF crate's
  `BifFn` type).
- TLS session resumption (correctness-acceptable today; perf
  CONTINGENT).
- `ssl:filter_cipher_suites/2` with non-empty filter closures
  (passthrough is correct for `[]` filters; non-empty filters not
  yet applied).
- SNI server-side `{sni_fun, F}` callback -- crossing the
  tokio/rustls boundary into an Erlang fun. Deferred.
- OCSP stapling.
- Mutual TLS client cert on the client side in `ssl:connect/3,4`.
- **`{exit_on_close, false}` socket option** -- TCP half-close
  semantics for HTTP/1.1 pipelines. Currently accepted, ignored.
- **Cert-to-node-name CN/SAN pinning in mTLS dist** -- with CA
  verify but no node-name pin, any node with valid cert can
  impersonate any cluster member. Promote out of "later hardening"
  in `tls_config.rs`.

## Crypto

- `crypto:generate_key/2` -- ECDH/DH/RSA key generation. Called by
  `public_key:generate_key/1`, OTP TLS key exchange, JWT libraries
  using ECDH-ES.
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
- `file_io_server` Pid-based IoDevice (`file:open/2` returning a
  Pid rather than `#file_descriptor{}`). Blocks `:io.format(Fd, ...)`,
  `:dets`, `:disk_log`, and anything that treats the file device
  as a gen_server. Gated on real `file_server_2` running.
- Async file I/O off scheduler thread (currently blocks). Trigger:
  profiler shows file I/O blocking a scheduler thread.
- `prim_file:read/{2,3}`, `position/2`, `truncate/1`, `pread/{2,3}`,
  `pwrite/{2,3}`, `sync/1`, `datasync/1`. Register on demand.

## Code loading

- `.boot` `$ROOT` / `$<Var>` placeholder resolution. ERLY-OWNED on
  the `erly-boot-script` side; DREAM consumes.
- Full `.boot` instruction set coverage (mnesia + others currently
  fail).
- Cover-compiled module support.
- Module-table cache + concurrent registry safety.
- `code:root_dir/0` BIF (widely called by rebar3, mix, dialyzer,
  `ct_run`; currently absent).
- `OTP_VERSION` file at install root for release tooling (`mix`,
  `kerl`, `mise`, `asdf` read it).

## ETS

- **`Expr::Var(n)` returns `Nil` for unbound `$N`** (OTP would fail
  the guard clause). Low-priority; no known match-spec emits
  unbound `$N` in guard position. Promote when a consumer triggers it.
- `ets:select_count/2`, `rename/2`, `setopts/2`, `safe_fixtable/2`,
  `take/2`, `match_spec_run/2`, `match_spec_compile/1`,
  `repair_continuation/2` (missing BIFs).

## Application / OTP

- **Chain A remainder (#36) -- OTP `application_controller` proper
  boot.** Infrastructure landed (fixture, helper, docs). 6 items
  remain:
  1. **Kernel `AppKeys` from runtime code path.** Read
     `kernel-VSN/ebin/kernel.app` off the configured code path and
     convert via the existing `load_app_keys_from_bytes` (currently
     private in `application_controller.rs`; expose it). Feed into
     `pack_app_descriptor_term` to produce the descriptor.
  2. **Placeholder registration conflict.** `Scheduler::new`
     pre-registers an anonymous PID under the atom
     `application_controller` (lines ~669-675). The real AC's
     `init/2` will `badarg` on `already registered`. Preferred:
     skip the placeholder registration entirely once the intercept
     is gone (item 4).
  3. **`ac_tab` ownership + pre-creation.** `Scheduler::new` calls
     `application_controller.ensure_ac_tab(...)` to pre-create
     `ac_tab` owned by the placeholder PID. The real AC's `init/2`
     does `ets:new(ac_tab, ...)` which will `badarg` on
     already-present. Drop the pre-creation; rewrite
     `make_logger_preamble` + `seed::seed_sys_config` to write
     *after* the AC kernelProcess directive runs.
  4. **Retire the `try_intercept_application_controller` intercept.**
     With the real AC running, `application_controller:*` calls
     must fall through to the gen_server. Code lives at
     `dreamvm-interp/src/lib.rs:1715` (`dispatch_application_controller`)
     and `:6940` (`try_intercept_application_controller`). The
     `AcQuery` trait users still need a way to ask "is X running?";
     reroute through a direct ETS read against `ac_tab` per OTP's
     `is_running/1`.
  5. **Kernel descriptor source in `daemon_cmd::run_boot_script`.**
     For the DREAM synthetic boot (`--start app` without `--boot`),
     `run_start_apps` needs to prepend a synthesized
     `kernelProcess(application_controller, ...)` directive before
     the logger preamble, using `pack_app_descriptor_term` over
     kernel AppKeys parsed from the code path.
  6. **Acceptance probe.** Add `phase3_otp_ac_kernelprocess_boot.rs`
     driving a script containing the AC kernelProcess + logger
     preamble + `application:ensure_all_started(kernel)`, asserting:
     AC pid registered, `ac_tab` is the real OTP-created table,
     `application_controller:loaded_applications/0` returns kernel
     spec via real gen_server, `application:get_env(kernel,
     logger_level)` returns the seeded value.
  Risks: existing tests on the Rust-AC intercept path will need to
  swap to OTP-AC. `gen_server:enter_loop/4` substrate readiness
  (monitors, demonitor, etc.) -- empirical fix-as-you-go.
- **`erlang:disconnect_node/1`** -- operator basics; used by
  `net_adm:disconnect_node/1` + production cluster scripts. Real
  implementation requires per-VM node-handle seam.
- **`global` module** auto-loads and runs through interp unchanged.
  Remaining blockers for full single-node smoke: (a) logger ETS not
  initialized in isolated harness -- `proc_lib:crash_report` crashes
  before a real init/1 error can propagate; (b) Chain A AC proper
  boot needed for auto-start through kernel supervisor. Multi-node
  gaps: `erlang:monitor_node/3` `[allow_passive_connect]` absent,
  and `erlang:system_info(creation)` missing from `system_info_value`
  (both backlogged separately).
- **`global_group` module**: cluster partitioning. Same status as
  `global`.
- **`release_handler` / `relup` / `appup` / rolling upgrade.**
  ERLY-OWNED scaffolding (`erly-release`).
- **Distributed applications** (failover / takeover).
- **`shutdown_func` / `shutdown_timeout`** kernel env hooks.
- **Live config reload** (`application:config_change/3`).
- **`sys.config` includes** (`{config, "other.config"}` chaining).
- **`code_change/3`** callback invocation in hot reload.
- **`sys` module surface** -- verified loadable; pure-Erlang routes
  through gen_server system-message dispatch. Watch for
  `format_status/2` callback edge cases.
- **`init:stop/1` non-integer fall-through.** Integer Status is
  intercepted; non-integer (string/binary) falls through to
  `init.beam` whose stop pathway may not be wired (depends on AC
  remainder). Verify or stub the string case.
- **`-shutdown_time N` flag full teardown enforcement.** Parsed +
  logged; the deadline is not yet enforced on the teardown drain.
  Requires a teardown drain loop wrapper with a timer.
- **`mix release` embedded mode** -- the `embedded` load mode flag
  conflicts with DREAM's lazy-load model. `boot_mode` is now stored
  on `VmConfig::boot.boot_mode` (#104); the `Scheduler` on-demand
  load hook (`InterpError::ModuleNotLoaded`) does not yet consult
  it. In `Embedded` mode the hook should skip `ensure_module_loaded`
  and arm `failed_autoload` directly. Requires threading `boot_mode`
  through to `run_one` in `dreamvm-sched`.
- **Multiple `-config` / `--sys-config` stacking** -- OTP allows
  repeated `-config path` flags; DREAM's `--sys-config` is a single
  `Option<PathBuf>`. Release scripts stack base + overlay.
- **Release-directory auto-discovery** -- when running from a
  standard OTP release layout, auto-discover
  `releases/<vsn>/sys.config` + `vm.args` from the release root.
- **`ERL_DIST_PORT` full EPMD bypass.** Port applied; full bypass
  (skip EPMD registration per OTP 23+ `-start_epmd false`) requires
  a `DreamNode::listen_without_epmd` path; EPMD registration is
  still attempted in v0.6.

## Port

- **`port_connect/2` `{Port, connected}` delivery.** OTP-faithful:
  the BIF does NOT send any message; the bang-op path
  `Port ! {Owner, {connect, NewOwner}}` sends `{Port, connected}`
  to the OLD owner. v0.6-IN; no current test consumer.
- **`{Port, eof}` exit-signal delivery.** OTP-faithful: by default,
  port close sends a port-exit signal to the owner; the `eof`
  open_port option REPLACES that exit with a `{Port, eof}` message
  instead. Default exit-signal path requires `Signal::PortExit` in
  the process signal infrastructure; substrate gap.

## pg (Phoenix.PubSub / Phoenix.Tracker substrate)

- pg interpreter wiring: `Signal::Down` -> caller-pid sentinel
  cleanup pending scheduler context slot.
- pg dist-acceptor-wire oracle.

## Compat-binary tree

- **`erl` remaining gaps** -- `-boot`, `+K`, `+M*` flags; nested
  `-args_file` chaining (landed for daemon; not exposed on the
  bare-erl path yet); `.erlang` startup file; `-eval` full
  dispatch (Chain C second half).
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
- **`~/.erlang.cookie` auto-read** -- when no cookie is configured
  via CLI/env/`dream.toml`, fall back to `erly_cookie::read_default()`
  + `ensure_default()`. Today DREAM uses `""` as default, silently
  breaking distribution.
- **`-mode embedded` code-loading gate** -- `VmConfig::boot.boot_mode`
  is stored (#104) but the `Scheduler` on-demand load hook does
  not consult it. See *Application / OTP*.
- **`-eval <Expr>`, `-s M F`, `-run M F [A...]`, `-noshell`** as
  first-class `erl`-compat invocation modes.
- **`.erlang` startup file** (#101) -- the `.boot` script path
  works; the lazy-load path (no `--boot`) is blocked on Chain C:
  stdlib is not preloaded, so dispatching `c:erlangrc/0` there
  would immediately fail with `{error, nofile}` from
  `code:ensure_loaded(c)`. OTP source: `lib/stdlib/src/c.erl::erlangrc/0,1`.
- **Nested `-args_file` inside `vm.args`** -- OTP supports recursive
  args-file chaining; DREAM's parser does not.
- **VM flag wiring from `vm.args`**: `+P`, `+Q`, `+S`, `+t` (atom
  table size), `+Bd`/`+Bi`/`+Bc` (break mode), `+zdbbl`, `+A`, `+W`.
  Several landed; sweep for the remaining accepted-and-ignored.
- **Reject or warn on unrecognised `+` flags** -- operators currently
  get zero feedback on `vm.args` typos.
- **`asdf-dream` plugin** for the asdf ecosystem (community plugin
  shape). The `mise-dream/` plugin is asdf-protocol-compatible.
- **`rex` gen_server auto-start** on distributed node boot
  (prerequisite for `erl_call` / `rpc:call` via the legacy `rex`
  path).

## Observability / introspection (BEAM-shaped only)

- **`:dbg`** -- standard tracer; needed by OTP debugger and
  Observer. Pure Erlang on top of `erlang:trace/3` (now landed).
- **`:recon` / `:redbug`** -- hex.pm packages not in the OTP
  distribution; smoke test requires a rebar3 or mix project with
  the packages fetched.
- **`:fprof`** -- ERLY-OWNED (`erly-fprof` + `-tokio` exist).
- **`:eprof`** -- ERLY-OWNED (`erly-eprof` + `-tokio`).
- **`:lcnt`** -- needs `erlang:system_info(lock_counters)` family.
- **`:msacc`** -- ERLY-OWNED (`erly-msacc` + `-blocking` + `-tokio`).
- **`observer_cli`** -- community curses; pure Erlang. Drives
  every introspection BIF. Same community-package availability
  constraint as `:recon`.
- **`erl_crash.dump`** format -- ERLY-OWNED (`erly-crashdump`).
- **SASL error reports + legacy `error_logger` shape.** Routes
  through OTP's gen_event mechanism; full path needs Chain A
  kernel boot (event manager). Not a BIF surface gap.
- **`logger_olp` full smoke** -- BIF primitives verified; the
  full end-to-end smoke (`logger_olp:start_link/4` flooded with
  `logger_olp:load/2`, observing async->sync->drop transitions)
  needs OTP `timer` server + live `logger_sup` -- blocked on
  Chain A.
- **`logger_std_h` + `logger_olp` substrate** -- allow OTP's
  default handler to run (currently suppressed in `ac_tab`
  seeding). Requires `logger_sup` + `logger_olp` as real
  supervised kernel processes.
- **DREAM crashdump section population** -- per-process
  `spawned_as`/`current_function`/`reductions`/`stack_heap_words`
  remain unpopulated (no task-introspection accessor crosses the
  sched/interp boundary). `ModuleInfo` section still empty (code-
  server snapshot deferred).
- **OTP-compatible text `erl_crash.dump`** (or explicit v0.6-OUT
  decision) -- `crashdump_viewer` + `:recon` dump tools expect
  the text format; DREAM emits CBOR only.
- **Headless `:int` / `:debugger`** -- gated on
  `erlang:suspend_process/1` + `erlang:load_binary/3`. wx GUI
  remains v0.6-OUT; headless breakpoint sessions are v0.6-IN.
- **kernel:trace session isolation.** Sessions accepted-and-
  discarded; all sessions share global `TRACE_REGISTRY`. Single-
  session works; multi-tracer scenarios interfere.

## Test discipline / oracles

- HO BIF differential oracle (lists + maps; 16 others).
- Atom-table differential oracle.
- Standalone `gen-exception-oracle` xtask.
- jiffy oracle (vs real jiffy NIF).
- TLS handshake differential oracle (currently excluded).
- Mailbox-ordering oracle.
- Signal-propagation oracle.
- Scheduling-fairness oracle.
- GC reduction-count oracle.
- `.provenance.toml` source-file hashes (silent stale fixtures today).
- `ProcessImpl<P>` generic leakage cleanup in tests.
- `InterpError::UnsupportedInstruction(String)` programmatic
  introspection (currently String, hard to enumerate).

## Reduction-cost model (cross-cuts substrate + BIFs)

- `BifOutcome::Yield` / `BifReturn::Yield` three-way return convention.
- Pre-charge vs post-charge base cost.
- Guard-BIF zero-cost semantics.
- `COST_MULTIPLIER_DENOMINATOR = 0` sentinel correctness.
- Proportional reduction costs (`size(argN)` / `depth(argN)`).
- Long HO BIFs yieldable mid-iteration.

## Misc latent

- **`Inspect.Reference` format divergence.** DREAM's `ref_to_list`
  emits literal node-name codepoints vs OTP's numeric channel.
  ASCII-only "happens to work"; non-ASCII node names hit
  ArgumentError via Elixir's `IO.iodata_to_binary`. See
  `docs/process/inspect-reference-investigation.md`.
- **Timer cross-node refs.** Currently `nonode@nohost`; cross-node
  cancellation broken.
- **Port idle-poll gap.** Idle node with port I/O never drains
  (silent delivery failure).
- **`dreamvm-cli` `AtomTable::default()` per-call** in helpers.
- **CLI panic on user-supplied input** -- UX failure.

## Daemon lifecycle + systemd

- **SIGHUP full fd reopen** -- copytruncate covers most cases; if
  an operator needs proper fd reopen, adding `nix` to workspace
  deps and calling `dup2(2)` is the path.
- **`logger_disk_log_h` file handler** -- OTP's rotating file log
  backend (`max_no_bytes` + `max_no_files`). Required for file-
  based logging (vs stderr-only). Dependency: `disk_log:*` + file
  write.
- **HTTP `/healthz` + `/readyz` built-in endpoint** -- lightweight
  liveness + readiness probes. Avoids bespoke Phoenix middleware
  for k8s. `sd_notify READY=1` covers systemd; a built-in HTTP
  endpoint is still v0.6 for teams that prefer pure HTTP.

## Cgroup + NUMA + resource awareness

- **`+stbt` scheduler bind type** -- NUMA-aware CPU affinity.
  Multi-socket production hardware suffers L3 cache misses without
  this. Deferred to v0.7: approach is `core_affinity` crate +
  tokio's `on_thread_start` hook to call
  `core_affinity::set_for_current` per worker thread. Requires the
  multi-scheduler substrate before NUMA binding is meaningful.

## Cluster ops + discovery

- **`Phoenix.Tracker.Shard` noproc race in 3-daemon cluster**
  (#tr-1 / #tr-2). Revised diagnosis: a Tracker.Shard
  crash-and-restart cycle triggered by cross-node pg/Tracker
  heartbeat traffic arriving right after dist connections establish.
  Existing retry loop in `cluster.rs` is a workaround. Next step:
  `DREAMVM_TRACE_EXIT_TO=Elixir.Phoenix.Tracker.Shard` in a 3-daemon
  run to confirm and identify the crash reason.
- **`user_drv` + `group` + `io_server` stack for remsh.** Single
  highest daily-ops pain point. `erl -remsh n@host` requires
  `user_drv`, `group` processes, and functional `io_server`
  protocol on the target node. Promote to early v0.6 chunk.
- **`net_adm:host_file/0`** -- pure Erlang using
  `file:path_consult/2`, which goes through `file_server_2`.
  Blocked on Chain A.
- **`kernel sync_nodes_optional` / `sync_nodes_mandatory` boot-path
  wiring.** `SyncNodesConfig` extract is in place; the blocking
  wait loop in the daemon is a follow-on chunk once Chain A is
  complete.

## Persistence

- **`Config.Provider` runtime injection** -- `application:set_env/3`
  called after boot. Requires AC proper boot (Chain A).
- **`RELEASES` file persistence** -- `release_handler` reads/writes
  `$ROOT/releases/RELEASES` via `file:consult` + `file:write_file`.
  Hard dependency on Chain F (file write side, landed).

## Security primitives

### TLS hardening (single-tenant)

- **OCSP stapling knob** in `dream.toml [tls]` + `ssl:listen/2`
  options. Currently hardcoded `false` with no enable path.
  Required for PCI-DSS + similar regulated environments.

### Crypto API surface

- **`crypto:generate_key/2`** (see Crypto cluster).
- **Password hashing strategy** (see Crypto cluster).

### `:public_key` surface

- **`public_key:pkix_path_validation/3` chain broken at
  `crypto:verify/5`.** Silently returns wrong results rather than
  raising undef. Document the call chain in the crypto cluster
  explicitly.
- **`PrivateKeyInfo` (PKCS#8) `der_decode` gap.** `pem_decode/1`
  tags PKCS#8 entries correctly; `der_decode('PrivateKeyInfo', Der)`
  returns unknown-type. Phoenix mTLS with PKCS#8-provisioned keys
  may need this. Chunk: ASN.1 decode -> inner key + recurse to
  `RSAPrivateKey` or `ECPrivateKey`.
- **PKCS#12 parsing** (#75) -- `.p12` / `.pfx` cert bundle loading.
  v0.6-CONTINGENT (trigger: operator with PKCS#12 provisioning).
  Backend evaluation: `pkcs12 0.2.0-pre.0` is pre-release; `p12 0.6.3`
  is stable but lacks PBES2 support (modern OpenSSL default).
  Unblock path: hand-roll PBES2 over `p12`'s structure parser using
  existing `pkcs5`/`aes`/`pbkdf2` deps, or wait for stable `pkcs12`
  crate.

### Distribution + cookie security

- **`~/.erlang.cookie` permission check** -- validate file mode
  `& 0o077 == 0` at startup, matching OTP's
  `auth.erl check_cookie_permissions/1`. Warn/refuse on insecure
  permissions.
- **Atom-cap error handling in `etf_to_dream` / dist router** --
  authenticated peer flooding novel atoms can exhaust the atom
  table. Currently panics or misbehaves on
  `AtomTableError::CapExceeded`. Add explicit handling that
  terminates the dist connection cleanly.
- **Depth+size cap on distribution exit-reason terms** -- complement
  to existing exit-reason validation entry. OOM-prevention angle.

### Binary_to_term safety (single-tenant)

- **`binary_to_term/2 [safe]` full atom-creation restriction.**
  Fun terms now trigger `badarg`. Atom creation is not restricted
  (DREAM's erly-symbols atom table is globally shared). Full
  atom-restriction needs `dreamvm-etf` to expose a tag-scanning
  pass before decode. Promote when a consumer relies on
  atom-creation restriction.
- **`binary_to_term` max-term-depth + max-term-size cap** in
  `erly-etf`. Configurable, OTP-faithful defaults.

## Process-level resource caps

- **`fullsweep_after` process flag wire to `ProcessHeap::set_max_minor_gcs`.**
  Mechanism exists in GC; wire from flag storage is absent.
- **`max_heap_size` kill path structural gap.** GC has no
  process-table reference to deliver kill signal from post-GC heap
  overflow check. Structural inter-layer signal needed.

## Network back-pressure + correctness

- **`{exit_on_close, false}` socket option** (see Network / TLS).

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
- **Chain F (file write) prerequisite -- mostly landed.** Add
  `file:rename/2` + `file:make_link/2` (both landed in Chain F) to
  the smoke list explicitly.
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
  `release_handler` is per-node (with optional `sync_nodes`
  barriers); DREAM's `dreamvm-code-server-cluster` 2PC is a parallel
  DREAM-native fast path. They don't bridge today. Document the
  division.
- **`restart_emulator` in relup = clean shutdown in DREAM.** No in-
  process restart loop (heart-driven path is OUT); rely on
  systemd/Docker restart policies. Fail loudly on
  `restart_new_emulator` with `{error, no_erts_upgrade_path}`.

# Test infrastructure

- **`cargo-fuzz` harness for `dreamvm-loader`** -- fuzz target over
  `.beam` chunk parser. Entry: `dreamvm_loader::load_bytes`. Contract:
  returns Err, not panic. Required for resilience.md guarantee on
  user `.beam` files.
- **`cargo-fuzz` harness for `dreamvm-etf` / `erly-etf`** -- same
  panic-free contract.
- **`cargo-fuzz` harness for `dreamvm-distribution`** -- wire framing
  + DOP dispatch + embedded ETF.
- **`loom` concurrency test harness** -- add as dev-dep gated
  `#[cfg(loom)]`. Tests for (a) MPSC signal queue replacement,
  (b) `DistInboxRouter` sharding, (c) `PortTable Send+Sync`. DoD on
  every multi-scheduler substrate chunk.
- **Property differential oracle xtask** -- given a proper property
  module, run against pinned OTP + DREAM, compare outcomes. Extends
  differential discipline to composition-level correctness.
- **Rust proptest expansion** to `dreamvm-interp` (load+call
  soundness), `dreamvm-ets` (match-spec purity), `dreamvm-gc`
  (reachability preservation), `dreamvm-distribution` (ETF round-
  trip identity). Proptest already a workspace dep.
- **`proper_statem` / `proper_fsm` stateful unlock** requires
  `erlang:trace/3` (landed) + `apply_fun` trap+resume.

# Erly consumption

Net-new erly crates DREAM should consume for v0.6. Each names a
specific v0.6 use case + wire-up location.

- **`erly-cookie`** -- `daemon_cmd.rs` cookie fallback. Wire
  `ensure_default()`.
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
- **`dreamvm-bif-zlib`** (layer 10). NIF surface for `zlib.beam`.
  Unblocks `.ez` archive loading, `term_to_binary [compressed]`,
  HTTP gzip middleware.
- **`dreamvm-bif-prim-buffer`** (layer 10). NIF surface for the
  `prim_buffer` module. Unblocks `file:read_line` and buffered file
  I/O via `prim_file.erl`.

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

- **`~/.erlang.cookie` auto-read.** `crates/dreamvm-cli/src/daemon_cmd.rs:448`
  reads `config.cookie.clone().unwrap_or_default()`, falling back to
  `""` when no cookie is configured. Fix: when the config cookie is
  `None`, call `erly_cookie::ensure_default()` (or
  `erly_cookie::read_default()` read-only). Recommend `ensure_default`
  to match BEAM muscle memory.
- **Commit SHA references in durable scope docs.** Per CLAUDE.md
  policy, SHAs rot on rebase. Sweep: `dreamvm-bif-erlang.md`,
  `dreamvm-interp.md`. Replace with semantic references (chunk name
  + behaviour).
- **Hardcoded `BifRef::new(<int>)` sweep.** The `#[bif]` inventory
  migration broke the JIT test that hardcoded `BifRef::new(0)` for
  `erlang:+/2`; the same pattern may exist in production code or
  other tests. Grep workspace-wide and reclassify each.
- **`debug_assert!` masking release-build silent corruption.** The
  `gc_bif2` arity check at `dreamvm-interp::lib.rs:7606` is a
  `debug_assert!`. In release builds it compiles out and the mis-
  dispatched BIF runs with wrong arity. Audit pass: grep all
  `debug_assert!` in `dreamvm-interp`, `dreamvm-sched`,
  `dreamvm-bif-erlang`, `dreamvm-jit-cranelift`; classify each as
  guard-against-programmer-error (keep) or
  guard-against-silent-corruption (promote to hard `assert!`).
- **`cargo xtask check-compat-matrix` lint** -- cross-checks
  matrix against BIF table. Stale-row prevention.
- **`cargo xtask check-bif-duplicates` extension** -- also flag any
  `wants_process = true` BIF that lacks a `PROCESS_BIF_REGISTRY`
  entry, so future additions can't silently regress.

# Cross-cutting design observations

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
- **Pre-1.0 worktree dirs accumulate.** Add a `cargo xtask
  clean-worktrees` recipe that prunes worktree directories whose
  underlying branches have merged.
- **Memory entries for v0.5 / closed phases accumulate.** Memory
  at `~/.claude/projects/-home-devuser-projects-dreamvm/memory/` has
  substantial v0.5-era project entries. Periodic grooming: archive
  v0.5 phase entries; keep durable methodology entries
  (`v0_4_phase2_audit_triage`, `v0_4_post_ship_cleanup`,
  `v0_6_reframe`).
- **`apply_fun` substrate complexity smell.** The trap+resume
  substrate landed across a long arc (#4/#5/#54/#84/#135). The
  shape where DREAM tries to fit BEAM's process-yield semantics
  into Rust async is fundamentally lossy. **Worth a design review**
  when the next substantial substrate touch comes through.
- **`BifReturn` / `Result` pattern-match fragility.** The unsafe-jit
  shims missed wrapping `BifReturn::ApplyFunCall` in `Ok(...)`
  because the scrutinee type was nested. `BifReturn` enum has 3
  variants (`Term`, `Trap`, `ApplyFunCall`) all wrapped in `Result`,
  giving 4 effective shapes to match. Consider: is `BifReturn` the
  right type, or should the trap + apply-fun paths surface
  differently (e.g., separate dispatch methods on `BifTable`)?
- **"Single-tenant correct" assumption masking real bugs.** Several
  `// single-tenant is fine` comments in the code mark spots where
  the assumption may not hold under multi-VM tests. Each was
  acceptable in isolation; together they form a class of multi-VM
  test-isolation hazards. Sweep + reclassify under per-VM isolation
  Phase 2.
- **Daemon argv-parsing pipeline has too many entry points.**
  vm.args + CLI flags + trailing `--` passthrough + `--sys-config` +
  `dream.toml` + env vars all converge on the same config. Document
  a precedence table before adding the next set of v0.6 knobs.

# Migration documentation (v0.6 pre-ship)

User-facing documentation gaps. These do not gate the v0.6 code
work but block external evaluators and BEAM-user migration.

- **"How to install DREAM" guide.** Nothing exists today. At minimum:
  `cargo install dreamvm-cli` developer path; the compat-binary tree
  install path; the `mise install dream@0.6` flow.
- **"Known limitations for BEAM users" page.** Standalone single-
  page summary of what is not yet supported. The compat matrix is
  too granular; the backlog is internal.
- **"DREAM crashdump vs OTP crashdump" note** in the diagnostic
  runbook. CBOR vs text format; `crashdump_viewer` cannot read DREAM
  dumps; explain the `jq` workflow.
- **"VM tuning guide" standalone doc.** Maps `vm.args` `+P` / `+Q`
  / `+S` / `+M*` / `+h*` flags to what DREAM honors.
- **"Hot upgrade workaround"** section in `mix-release-guide.md`.
  Until `release_handler` / appup is implemented, document the
  rolling-restart procedure.
- **`mix test` against DREAM** explicit empirical scenario entry.
  Distinct blockers: `apply_fun` for ExUnit, `telemetry` for
  instrumented tests, `code:load_binary/3` for `meck`.
- **`mix profile.fprof` / `eprof` / `cprof` / `tprof`** migration
  guide. Cross-link to backlog entries.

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
  Trigger: per-proc memory floor (32KB * 10k = 320MB) appears in
  perf bar.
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
- **`compile_pattern/1` Aho-Corasick** (currently naive). Trigger:
  multi-pattern matching in perf bar.
- **Proportional reduction costs** for `crypto:hash` on large
  inputs.
- **Streaming / mmap `.beam` load path.** Trigger: load time in
  benchmarks.
- **`SelectVal` Box<[...]>** vs Vec. Trigger: criterion data.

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
Trigger: after each previous round lands.

## 5. OTP-version-bump dry run
Run all DREAM tests against the next OTP minor; surface every
divergence.
Trigger: when the OTP bump becomes ripe (Phoenix-dep forcing).

## 6. Perf bar measurement sweep
Run the v0.6 perf workloads (Phoenix LiveView under load, ring/fib/
sieve/gen_server/ets compute, dist throughput, cold start) against
current main. Record numbers.
Trigger: after substrate cleanups land; rerun on each substrate chunk.

## 7. Cluster ops smoke
Drive `release_handler` rolling upgrade across 3 nodes; net
partition + heal; node drain; dynamic add / remove.
Trigger: after `release_handler` scaffolding lands.

## 8. rebar3 / hex empirical loop
Erlang-native build flow: `rebar3 new`, `rebar3 compile`, `rebar3
shell`, `rebar3 eunit`, `rebar3 ct`, `rebar3 release`.
Trigger: after compat-binary phase lands.

## 9. Dialyzer / typer empirical
Run dialyzer over a real Phoenix application using DREAM as the
runtime.
Trigger: after dialyzer scoping pass lands.

## 10. Common Test empirical
Run a real OTP application's `common_test` suite via `ct_run`
against DREAM.
Trigger: after ct_run scoping pass lands.

## 11. Stress / soak
Run a representative Phoenix app for N hours under sustained mixed
load. Watch for memory leaks, FD leaks, process-table growth,
atom-table growth, signal-queue growth.
Trigger: as v0.6 approaches readiness.

## 12. Migration documentation smoke
Walk the BEAM-user-to-DREAM migration path with the
`docs/dream-toml-schema.md`, `docs/mix-release-guide.md`,
`docs/operator-observability.md`. Surface every doc gap.
Trigger: pre-1.0 sweep.

---

# Methodology / cross-session observations

Design lessons that should bias future decisions. Reference material,
not work items.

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
- **Parallel worktree dispatch needs a shared base commit.** Rebase
  each worktree onto the current main HEAD before dispatching
  agents; otherwise cherry-picks hit conflicts.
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
- **CWD drift silent merge failure.** After worktree-agent runs,
  shell CWD drifts; `git merge --ff-only <branch>` from a worktree
  dir returns "Already up to date" silently. Prefer `git cherry-pick
  <sha>` and verify with `pwd && git log` before each merge batch.
- **Backlog observations that name a divergence must be verified
  against OTP before action.** Several "X diverges from OTP"
  entries during prior sweeps turned out misdiagnosed; always
  cite the OTP source line before opening a fix chunk.
- **Agent worktrees can bleed into main when agents use absolute
  paths.** Be explicit in agent prompts: "use paths inside your
  worktree directory; do NOT use absolute paths".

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
