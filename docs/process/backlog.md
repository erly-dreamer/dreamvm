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
ripe.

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

# v0.6-IN -- knock-on effects from the OTP-29.0.1 bump

The OTP-29.0.1 bump landed (see plan.md *Last completed*). The
following items surfaced during the bump and are now v0.6-IN:

- **New BIFs in OTP 29 that the source walker reports:**
  ~~`erlang:is_integer/3`~~ CLOSED (#ot-1): BIF implemented in
  `dreamvm-bif-erlang::type_tests::bif_is_integer_3`; 10 unit tests
  (in-range, out-of-range, boundary, non-integer term, badarg on
  non-integer LB/UB, negative range, cost) in
  `tests/type_test_bifs.rs`.
  ~~`erlang:exit_signal/{2,3}`~~ CLOSED (alias agent): both arities
  implemented in `dreamvm-bif-erlang::process` (shim_exit_signal_2 +
  shim_exit_signal_3). The `priority` option in /3 is accepted but
  deferred (no priority aliases yet). Registered in
  `PROCESS_BIF_REGISTRY`.
  ~~`erlang:is_record/1`~~ CLOSED (v0.6 sweep): BIF returns `false` for all
  terms; OTP 29 native records are not yet representable in DREAM's runtime,
  so `false` is BEAM-faithful for all current `.beam` inputs. Implemented in
  `dreamvm-bif-erlang` `type_tests.rs`.
  ~~`stdlib:graph` (full module)~~ CLOSED (v0.6 stdlib sweep): see stdlib
  section below.
- ~~**`persistent_term:put_new/2`** (OTP 28.4+)~~ CLOSED (#ot-3):
  BIF implemented in `dreamvm-persistent-term::bifs::persistent_term_put_new_2_inner`;
  dispatched via `dispatch.rs`; BIF table entry in `BifTable::new()`.
  4 unit tests (absent key returns true, stored value readable,
  existing key returns false, does not overwrite) in
  `tests/oracle.rs`; BIF table check updated to include `put_new/2`.
  Note: the backlog text "does not have it" was stale -- the
  implementation had already landed in the v0.6 sweep.
- ~~**`kernel:trace` session API** (OTP 27+) -- now load-bearing;
  many consumers (tprof, dbg in OTP 27+ mode, recon) switch to it
  as the default path. Legacy `erlang:trace/3` becomes secondary.~~
  CLOSED. Root cause: `erts_internal:trace/{3,4}` had `wants_process
  = true` but were not registered in `PROCESS_BIF_REGISTRY` (the
  `#[bif]` macro suppresses `inventory::submit!` for process-aware
  BIFs; they must be hand-wired). Added entries to
  `PROCESS_BIF_REGISTRY` for `erts_internal:trace/{3,4}`,
  `erts_internal:trace_info/2`, `erlang:trace_info/2`, and
  `erlang:trace_delivered/1`. Added `kernel_trace_session_smoke` test:
  `trace:session_create/3` + `trace:process/4` + `trace:function/4` +
  `trace:session_destroy/1` -- all pass. Session isolation deferred
  (v0.7: sessions share global trace state; see backlog BIF-surface
  section). OTP source: `kernel/src/trace.erl`.
- ~~**`stdlib:json`** becomes the recommended JSON path for stdlib
  code; DREAM's `jiffy` strategy may want a `:json` shim that
  delegates.~~ CLOSED. `json.erl` auto-loads cleanly from the OTP
  stdlib ebin. `json:encode/1`, `json:decode/1` (scalar + map
  round-trip) pass via `json_smoke` + `json_map_roundtrip` tests --
  no native BIFs needed. `json:decode` unicode escape (`\uXXXX` ->
  UTF-8 binary) passes via `json_decode_unicode_escape` test (#ot-4);
  the code path uses `hex_to_int` + binary construction (`<<SAcc/binary,
  CP/utf8>>`), not `bs_match utf8`. Literal non-ASCII UTF-8 input (bytes
  >= 128 in JSON strings) uses the `utf8s0()/utf8s()` state-machine path,
  not bit-syntax matching; no remaining blocker here.
- ~~**`prim_tty` `erlang:load_nif/2` graceful failure path**~~
  CLOSED. `phase3_otp_boot` + `phase4_elixir_boot` + `phase4_user_handler_fires`
  were un-ignored as part of the Phoenix-boot unblock chain (see plan.md
  *Last completed*). The `load_nif` graceful-failure path was resolved
  before these tests were re-enabled.
- ~~**`rand.beam` uses opcode `bif3`** (num 185)~~ CLOSED.
  `Instruction::Bif3` landed in `dreamvm-ir`; `op_bif3` in
  `dreamvm-interp` (commit noted in plan.md as `c98036d`).
  `phase3_otp_boot_modules_lower_cleanly` pinned `("rand", Expect::Ok)`.

# v0.6-IN -- design observations from the v0.6 sweep session

Issues surfaced during the massive parallel-subagent v0.6 landing
AND during the follow-up Phoenix-boot unblock chain. Each is a real
correctness, performance, or hygiene gap that the work itself
revealed (vs items already on the audit list).

## From the Phoenix-boot session

- **Closure-spawn child not scheduled.** After landing
  `erlang:spawn/1` (`8b8d399`), `unlink_ack_protocol_passes` still
  fails -- parent's `receive {b_exiting, B}` times the scheduler-
  drain test out. SpawnIntent::Mfa is set with the closure's
  defining function + args=env, scheduler looks up by name +
  arity=args.len(), enqueues. Suspect: env-only args pushed to x_regs
  but the closure entry expects them at offset != 0, OR child
  enqueued but the Unlink + 'go' signal/message race somewhere.
  Reproduce: `cargo test -p dreamvm-sched --test process_model_flags
  unlink_ack -- --include-ignored --nocapture` + trace child status
  across slots.

- ~~**`erlang:apply/2` unresolvable at spawn entry.**~~ DECLINED.
  Confirmed via `dreamvm-interp/src/lib.rs:7605-7621`
  (`try_intercept_apply2`): `erlang:apply/2` is interpreter-internal
  only -- caught in `op_call_ext` / `op_call_ext_only` before BIF
  lookup, never registered as a BIF, never present in any module's
  `functions` list. The scheduler's `drain_spawn_intents` resolves
  spawn targets via `module.functions.iter().find(...)` and would
  never see it. The closure decomposition in `bif_spawn_1` /
  `bif_spawn_opt_2` IS the right design at the BIF layer -- it
  matches OTP's observable behaviour (parent gets a pid, child runs
  the closure body with env loaded) without forcing the scheduler
  to know about apply intercepts. Adjusted the misleading comment
  to remove the "apply/2 unresolvable" framing.

- ~~**`logger_formatter:format_msg/4` undef cascade.**~~ CLOSED.
  Root cause: `io_lib.beam` failed to load because opcode 186
  (`is_any_native_record`) was unsupported. Added the opcode as an
  always-false guard (DREAM has no native records). With io_lib loading,
  logger_formatter + io_lib_format load cleanly; formatter cascade gone.

- ~~**`io_lib:scan_format/2` undef.**~~ CLOSED with the above. The root
  cause was the `is_any_native_record` lowering gap that prevented
  io_lib.beam from loading. Now fixed by opcode 186 support.

- ~~**`erlang:fun_info_1/3` badarg in Elixir Inspect chain.**~~ CLOSED.
  `erlang:fun_info/2` returned badarg for `new_uniq` key. Fixed: added
  `new_uniq: Option<Box<[u8; 16]>>` to FunClosure, populated from
  `DreamModule::metadata.md5` in `op_make_fun3`. fun_info now returns
  the real 16-byte module MD5 binary for local funs.

- ~~**Defensive wedge sentinel needed.**~~ CLOSED. `#[cfg(debug_assertions)]`
  sentinel in `run_one` scans for Runnable-but-unenqueued processes via
  `Pool::is_in_queue` + `task_pids` at every slot boundary. Logs via
  `tracing::warn!(target: "dreamvm_sched::wedge")` and auto-recovers by
  pushing to `pending_wakeups`. Two tests in
  `dreamvm-sched/tests/wedge_sentinel.rs` pin the detection and the
  no-false-positive invariant. Production release builds pay no cost.

- ~~**`drain_table_signal_wakeups` vs per-slot drain gate
  inconsistency.**~~ CLOSED (Option A, unified). `drain_table_signal_wakeups`
  now handles all three wakeup-needed states: `Waiting` (flip to
  `Runnable` then enqueue -- Category B producers like `apply_dist_events`
  that push to `pending_wakeups` without pre-flipping), `Runnable` (enqueue
  only -- Category A producers that pre-flip), and `Exiting` (enqueue so
  exit cascade runs). The producer contract is fully documented in the
  method's doc comment with precise file:line citations for each producer
  site. The gate previously mishandled `Waiting` targets from dist events,
  which would have silently dropped their wakeup obligation.

- ~~**Stale BIF docstrings audit.**~~ CLOSED. Swept all `#[bif]`
  entries in `erts_internal.rs`; found and fixed two real behavioral
  bugs (term_to_string returning binary instead of charlist;
  processes_next returning a tuple instead of the atom `none`) plus five
  docstring/citation errors (mc_iterator/mc_refill table entries,
  dynamic_node_name/0 + /1 wrong source files, breakpoint/4 wrong arg
  name and wrong classification as NIF). See commit `ef8187d`.

- ~~**Autoload trace doesn't surface in `cargo test`.**~~ CLOSED.
  `dreamvm_test_harness::init_tracing()` wired into `Harness::new()`
  via a `OnceLock`-guarded subscriber install: reads `DREAM_LOG`,
  installs a `fmt::layer()` subscriber when set, silent no-op when
  unset. `DREAM_LOG=dreamvm_interp::dispatch=trace cargo test -p
  dreamvm-test-harness` now surfaces dispatch TRACE events; default
  `just preflight` stays clean.

## From the Phase 9 session (parallel-agent fan-out, post-Phase-8b)

Observations and gaps surfaced during the Phase 9 parallel-agent
fan-out that landed ~60 additional backlog closures (#58-#123) plus
the per-VM Phase 1.5 substrate (#39a-d) and Chain A partial progress
(#36 chunks 1-3). Final session totals: ~76 commits, 18 parallel-agent
batches, opus on #36 + #39 (substrate); sonnet on the rest. Notes:

- **#115 DOP_SPAWN_REQUEST/REPLY** wires remote `spawn/4`. Both wire
  paths (initiator -> target + reply) land with PendingDistSpawnRequest
  + PendingDistSpawnReply queues; integration test in loopback_acceptor.

- **#116 request_system_task substrate** adds `Signal::SystemTask`
  variant + slot-drain dispatcher. Reply delivery to requester works;
  the actual action handlers (gc/check_process_code) are stubs that
  immediately reply ok; real action wiring is a follow-up.

- **#120 scheduler_wall_time accumulators** now real, with toggleable
  per-VM `wall_time_enabled` + per-slot `active_us` / `total_us`
  counters on Scheduler. statistics(scheduler_wall_time) returns the
  expected `[{1, ActiveUs, TotalUs}]` tuple list.

- **#119 trace_info/3 per-session** completes the session-isolation
  chain (#106 + #110): now reads tracees + patterns from the named
  session, returning real values vs the prior `undefined` stub.

- **#108 ERL_DIST_PORT bypass** wires `DistListenerHandle::PlainNoEpmd`
  + `TlsNoEpmd` variants and `DistClient::connect_peer_at` for
  direct address connect. Cluster deployments using ERL_DIST_PORT must
  all share the same port (no per-node port negotiation via EPMD).

- **#106 trace per-session isolation** lands the `SessionMap` keyed
  by `u64` (SESSION_DEFAULT=0 for legacy `erlang:trace/3`). Follow-up:
  thread session_id into interpreter dispatch (`emit_call_event` +
  `call_trace_active` -- currently use SESSION_DEFAULT only).

- **#104 boot_mode storage + gating-deferred**. BootMode enum +
  CliOverrides + VmConfig field landed. Scheduler::run_one autoload
  gate (refuse on-demand load if Embedded) deferred to follow-up.

- **#36 Chain A 3 chunks landed** (fixture, pack_app_descriptor_term
  helper, docs); 6 items remain (kernel AppKeys at runtime;
  placeholder-PID dereg; ac_tab pre-creation move out of Scheduler::new;
  retire try_intercept_application_controller; synthesize kernelProcess
  directive in run_boot_script; phase3 acceptance probe). Documented
  in commit 8d2240a.

- **#97 port_connect + eof DECLINED** for BEAM-compat. Agent's
  implementation inverted both semantics from OTP. Task brief was
  wrong; backlog updated with corrected OTP semantics (port_connect
  delivers to OLD owner via bang-op only; eof option ENABLES message
  replacing default exit signal).

- **Cross-node creation tracking** (#92 follow-up). The strip_creation
  fix landed for the local case. Cross-node case (remote node
  restarts while peer holds its pids) requires substrate to track
  per-peer-node creation history. Documented in commit 82a30ae2;
  promote when a real consumer hits it.

- **OTP test harness logger ETS gap** (#93 finding). The isolated
  Scheduler test harness doesn't init OTP's logger ETS table, so any
  proc_lib:crash_report fires logger:log_allowed which crashes on
  ets:whereis(logger)==undefined. Masks real errors in init/1
  callbacks. Workaround: pre-seed a fake logger ETS table in the
  Harness::new path; or boot the kernel app properly. Promote when
  it blocks more tests.

- **Chain A (#36) partial landing**. Fixture embedded, pack_app_descriptor_term
  helper landed. 6 remaining items documented in commit 8d2240a:
  (1) source kernel AppKeys at runtime; (2) resolve placeholder-PID
  registration conflict; (3) move ac_tab pre-creation out of
  Scheduler::new; (4) retire try_intercept_application_controller;
  (5) synthesize kernelProcess directive in run_boot_script;
  (6) acceptance probe.

- **erlang:monitor/3 [priority] bare-atom option** -- fixed in #93
  side-effect commit 9abf7415. The parse_monitor_opts only handled
  {Key, Val} tuples; global.erl called monitor(process, Pid,
  [priority]) which badarg'd. Single bare-atom arm added. Worth a
  proactive sweep: are there other BIFs with similar tuple-only
  option parsing that should accept bare atoms?

- **Agent worktrees can bleed into main when agents use absolute
  paths.** Several agents this session edited files at
  `/home/devuser/projects/dreamvm/...` instead of within their
  worktree directory; their changes appeared on main before the
  cherry-pick. Cherry-pick mechanism then auto-applied via the
  pre-staged working tree state, sometimes silently ("nothing to
  commit" but HEAD advanced). Mitigation in agent prompts:
  emphasise "use paths inside your worktree directory; do NOT use
  absolute paths". Doesn't fully prevent it but reduces incidence.

- **Backlog observations that name a divergence must be verified
  against OTP before action.** #65 fun_to_list "OTP 21+ NewUniq
  format" turned out to be misdiagnosed -- OTP actually uses
  decimal `OldUniq`, the hex MD5 is `fun_info/2`'s `new_uniq` key.
  Agent caught the misdiagnosis; the backlog entry was wrong.
  Similar: #89 "atom-key ordering" was partially misdiagnosed;
  general atom compare in OTP IS string-order, but flatmap
  atom-KEY compare uses index-order. Fix landed precisely.

- **#74 streaming AEAD divergence**: DREAM's
  `crypto_init/update/final` accepts AEAD ciphers; OTP's
  `ng_crypto_init_nif` rejects them. Classified as additive
  extension. Flag explicitly if a consumer needs OTP-faithful
  rejection.

- **prim_inet:async_accept/2 missing** (task #90, #83 follow-up).
  Final substrate gap for peer module TCP connection path.

- **#39e socket_delivery::REGISTRY** -- 30+ call sites; per-VM
  migration deferred to Phase 2 with async_bif::CURRENT_PID. Two
  reasons grouped: (a) reader tasks spawn before slot context
  exists, (b) substrate refactor too coupled to do piecemeal.

## From the Phase 8b session

Observations and gaps surfaced during the parallel-agent fan-out
that landed ~30 backlog closures (#obs-1 through #cs-3, #res-1
through #ot-4, etc.). Each is something noted-but-not-fully-fixed
that warrants attention in the next session.

- **`#[bif(wants_process = true)]` silently suppresses
  `inventory::submit!`.** A class bug that hid `erts_internal:trace/
  {3,4}`, `trace_info/2`, `trace_delivered/1` from BEAM bytecode for
  the whole milestone. The `#[bif]` macro generates registry
  submission for regular BIFs but not process-aware ones; those must
  be hand-wired into `PROCESS_BIF_REGISTRY` or they are completely
  unreachable. **Audit pass DONE** (Phase 8b end): grep-confirmed
  63 `wants_process=true` BIFs match 63 `PROCESS_BIF_REGISTRY`
  entries. The surface is in sync now. **Tooling fix STILL OPEN**:
  extend `cargo xtask check-bif-duplicates` to also flag any
  `wants_process = true` BIF that lacks a `PROCESS_BIF_REGISTRY`
  entry, so future additions can't silently regress.

- **kernel:trace session isolation is missing.** The session-aware
  API surface works end-to-end, but `Session` is accepted-and-
  discarded -- all sessions share global `TRACE_REGISTRY` state.
  Single-session use cases work; multi-tracer scenarios (one tracer
  watching `:dbg`, another watching `:recon`, etc.) interfere.
  Promote when a real consumer needs isolation.

- **alias_table dead-process cleanup gap.** `ProcessTable::alias_
  table` entries for dead processes are not cleaned up on `exit_
  process`. Semantically benign (sends hit the dead-pid `false`
  return) but a minor memory leak. Fix: drain alias_table entries
  owned by the exiting pid in `exit_process` alongside the link /
  monitor sweeps.

- **`bs_match` `{utf8,...}` commands are forward-compat only.**
  Lowering arms for `utf8`/`utf16`/`utf32` commands added, but
  OTP 29.0.1 emits standalone `bs_get_utf8`/`16`/`32` opcodes; the
  combined-command path is OTP 30+ tooling. No consumer in OTP 29
  exercises these arms; the dispatch is correct but untested by
  any real `.beam` fixture. Re-verify when the OTP toolchain bumps.

- **`uri_string` was actually missing `erlang:split_binary/2`, not
  bs_match utf8.** The test's `#[ignore]` reason misdiagnosed the
  blocker as bit-level repr for ~a milestone. The lesson: when a
  test fails inside an `erlang:raise(error, badarg, ...)` catch
  block, the surface error obscures the root cause. **Pattern**:
  any "blocked on bit-level repr" ignore reason should be re-
  verified against a fresh fixture run; the surface error may be
  hiding a missing BIF.

- **Worktree shared `target/` dir hazard.** Multiple agents
  (`public-key`, `system-flag`, `port-etf`) reported that
  worktrees share the main repo's `target/` directory, causing
  stale binaries when an agent's `cargo test` ran but the binary
  was rebuilt from main. Workaround: use `cargo test --target-dir
  /tmp/dream-wt-target` per agent. **Real fix**: agent worktrees
  should pin a per-worktree `CARGO_TARGET_DIR` env var; or the
  workspace `target/` should be locked when an agent is active.

- **`erlang:disconnect_node/1` cannot return `false`.** Implemented
  as fire-and-forget queue + daemon drain; cannot return `false`
  (not-connected) without a synchronous read of the connection
  pool from layer 6. Deferred to the same seam as the per-VM
  isolation refactor (#39 Phase 1.5).

- **DOP_FRAG send-side missing.** DREAM accepts fragmented inbound
  messages (recv-safe) but does not fragment outgoing payloads
  >64 KB. Large Phoenix Presence state replication may silently
  drop on the wire. Send-side fragmentation requires erly to
  advertise `DFLAG_FRAGMENTS=0x800000` in the default handshake
  flags + a buffer manager. Promote when a real consumer hits the
  wall.

- **`Tracker.Shard` noproc race in 3-daemon cluster.** Investigated
  (#tr-1/#tr-2): not a spawn-timing or name-registration race.
  Working hypothesis: the Shard process is crashing-and-restarting
  due to cross-node Tracker heartbeat traffic arriving right after
  dist connections establish. **Next step**: enable
  `DREAMVM_TRACE_EXIT_TO` on the Shard process name in a 3-daemon
  run to capture the actual exit reason. Existing retry loop in
  `cluster.rs` is a workaround.

- **`SYSTEM_MONITOR` global state flakiness across parallel test
  threads.** The `system_monitor_large_heap_fires` test races
  against the global static under `cargo test`. Already serialized
  via a per-binary `Mutex<()>` in `66b3df2e`. Root fix is per-VM
  isolation (#39 Phase 1.5 includes this).

- **`process_info(Pid, backtrace|stack_size)` cross-process.**
  Returns empty for non-self pids because the call stack lives on
  layer-7 (`ProcessImpl`), inaccessible from layer-6 (the BIF
  surface). Architectural gap: would need a snapshot mechanism
  threaded through the scheduler. Promote when a debugger / observer
  consumer needs it.

- **`PrivateKeyInfo` (PKCS#8) `der_decode` gap.** The public-key
  agent left this open: `pem_decode/1` tags PKCS#8 entries
  correctly but `der_decode('PrivateKeyInfo', Der)` returns
  unknown-type. Phoenix mTLS with PKCS#8-provisioned keys may need
  this. Small chunk: ASN.1 decode -> inner key + recurse to
  `RSAPrivateKey` or `ECPrivateKey`.

- **bin/erl OTP-compat is wired but Gleam still has gaps.** The
  argv[0]-aware dispatch lands (`#erl-1`/`#erl-2`/`#erl-3`); Gleam
  also needs `-eval` dispatch (Chain C second half), `escript`
  module reachability on the code path, and `-boot` with OTP lib
  paths. Documented in backlog as Compat-binary tree work.

## From the v0.6 sweep

## Substrate

- ~~**Wakeup-on-message-arrival into a Runnable process appears
  lost.**~~ CLOSED in `980f2e7`.
- ~~**`inet_db:start_link/0` undef.**~~ CLOSED in `c98036d` (bif3
  opcode 185 lowering -- `inet_db.beam` autoload now succeeds).
- ~~**`pg:notify/4` `{bad_generator, false}` -- map-comprehension
  generator.**~~ CLOSED in `67afba9` (real `erts_internal:mc_iterator/1`
  + `mc_refill/1` ported from OTP source into dreamvm-bif-maps).
- ~~**phash2 Resources stable zero.**~~ CLOSED in `22aadf9`.

- **Per-VM isolation Phase 1.5 -- four globals LANDED; socket_delivery
  DEFERRED.** Phase 1 migrated `persistent_term::STORE` and threaded
  `Arc<SchedulerInfo>`. Phase 1.5 landed cookie store, `IS_ALIVE_OVERRIDE`,
  `LIVE_NODE_ATOM`, and `trace::TRACE_REGISTRY` as per-VM on the new
  `dreamvm_bif_erlang::VmRegistries` struct held by the Scheduler and
  installed via a slot-scoped `CURRENT_VM` thread-local (mirroring the
  shipped `async_bif::set_current_pid` discipline). Two-VM isolation
  probe in `dreamvm-bif-erlang/tests/per_vm_isolation.rs`.
  `dreamvm-resources::socket_delivery::REGISTRY` is intentionally
  DEFERRED to Phase 2: the registry is read by 30+ free-function call
  sites in `dreamvm-bif-{inet,ssl}` plus `dreamvm-host-runtime`, and
  the async reader tasks `tcp.rs::set_active_async` /
  `udp.rs::set_active_async` / `tls.rs::set_active_async` spawn before
  any slot context exists -- threading `Arc<Registry>` through those
  closures touches every socket BIF and is a coherent refactor in its
  own right. Phase 2 picks it up alongside the `async_bif::CURRENT_PID`
  deferral. (Phase 2 -- documented earlier -- covers
  `async_bif::CURRENT_PID` thread-local too.)

## Term repr / maps

- ~~**`as_map` deep-clones SortedMap entries.**~~ FIXED. Changed
  return type to `Option<Cow<'_, [(Term,Term)]>>`. `Repr::Map(SortedMap)`
  path now returns `Cow::Borrowed` (zero allocation); `Repr::HamtMap`
  path returns `Cow::Owned` (unavoidable -- HAMT has no contiguous
  sorted slice). Read-only BIFs (keys, values, get, find, size,
  is_key, to_list, iterator) pay no allocation on the common
  small-map path. Mutating BIFs call `.into_owned()` only when they
  need to mutate the vec.

- **HamtMap conversion has no hysteresis. DECLINED: OTP also
  thrashes.** OTP inserts convert flatmap -> hashmap when
  `n >= MAP_SMALL_MAP_LIMIT` (erl_map.c line 2165); deletes
  convert hashmap -> flatmap when `n <= MAP_SMALL_MAP_LIMIT` (line
  2989, where n is the post-delete size). A map oscillating between
  32 and 33 entries thrashes in OTP too. BEAM-compat says we match
  OTP; adding hysteresis would diverge from OTP behaviour
  (observable via maps:size/1 on the intermediate state). DECLINED.

- **`im 15.x` is archived upstream.** `imbl` is the maintained
  fork. Evaluate before 1.0 commits to a frozen dep.

- **DREAM-vs-OTP atom-key ordering divergence in `Term::cmp`.**
  DREAM uses string order; OTP uses atom-table-index order.
  Equality is correct; `</>` and `compare/2` ordering diverges.
  Documented in `dreamvm-term.md`. Promote to v0.6-IN once a real
  consumer surfaces.

## BIF surface hygiene

- ~~**No compile-time check for duplicate `#[bif]` registrations.**~~
  CLOSED -- `cargo xtask check-bif-duplicates` added; wired into
  `just gate`. Walks the inventory-collected BIFs and `PROCESS_BIF_REGISTRY`,
  reports any `(module, name, arity)` triple registered more than once.
  `dreamvm-bif-jiffy` added to xtask's dep tree for full coverage of the
  linked BIF surface; `dreamvm-bif-pg` noted as the remaining gap (accepted:
  pg BIFs live on a distinct module namespace, collision risk is low, and
  any duplicate would still surface at `BifTable::new()` panic during tests).

- ~~**Trace event emission does HashMap lookup per BIF call.** Even
  with no tracer set, `maybe_emit_call_trace` does
  `table.get(current_pid)` to read flags. OTP keeps trace flags on
  the proc struct so the check is a field load. Move
  `trace_flags: u32 + tracer: Option<ErlPid>` to a fast-path
  accessible from the BIF dispatch site without re-borrowing the
  ProcessTable.~~ CLOSED in task #43. `trace_flags: u32` added to
  `ProcessImpl`; synced from `Process.flags.trace_flags` at slot
  entry in `dreamvm-sched`; both `maybe_emit_call_trace` call sites
  (BIF path and user-module path) in `dreamvm-interp` now guard with
  `self.process.trace_flags != 0` before acquiring `proc_ctx`. Two
  unit tests added: `process_impl_trace_flags_initialised_to_zero`
  and `process_impl_trace_flags_writable`.

- ~~**`erlang:fun_to_list/1` may diverge for OTP 21+ bytecode.**~~
  DECLINED. Verified against OTP 29.0.1 source
  (`~/github/erlang/otp/erts/emulator/beam/erl_printf_term.c` +
  `bif.c::fun_to_list_1`): OTP emits `#Fun<Mod.OldIndex.OldUniq>`
  with decimal values. The hex-MD5 form is what `fun_info/2`
  returns for the `new_uniq` key, not what `fun_to_list` emits.
  DREAM's existing output is BEAM-faithful; the original backlog
  observation was wrong.

- ~~**`erlang:phash2/1,2` for Resources returns stable zero.**~~
  CLOSED in `22aadf9` -- now hashes the `Arc` pointer.

- ~~**`zlib:*` BIFs (9+ entries) landed without differential oracle
  assertions.**~~ CLOSED -- `zlib_oracle.toml` added with 16 entries
  covering `compress/uncompress`, `gzip/gunzip`, `zip/unzip` (round-trip +
  OTP cross-compat vectors), plus streaming deflate/inflate and gzip round-trip
  tests. `cargo xtask gen-zlib-oracle` spot-check added and wired into
  `gen-all-oracles`. All 9 oracle tests green.

- **`init:stop/1` non-integer fall-through.** Integer Status is
  intercepted; non-integer (string/binary) falls through to
  `init.beam`. The init.beam path may not have its stop pathway
  wired (depends on AC remainder). Verify or stub the string case.

- **Cookie warn-on-missing path was lost in cherry-pick conflict
  resolution.** Two agents landed cookie fallback: bif-batch-1
  (warn-and-continue with empty cookie -- security-loud),
  cli-cookie-mode (auto-mint via `erly_cookie::ensure_default` --
  silent). Merge kept auto-mint. Production deploys may want the
  warn path back as an opt-in mode.

- **`ets:tab2file/2` / `file2tab/1` use a DREAM-native ETF
  format, not OTP-compatible.** Operator-written DREAM dump cannot
  load on OTP, and vice versa. Document the divergence loudly or
  switch to OTP's `disk_log` format.

## Boot path

- ~~**prim_tty `case_clause` on `load_nif` error tuple.**~~ Was a
  stale framing. `load_nif/2` returns `ok` (verified in code);
  the three `#[ignore]`'d acceptance probes (phase3_otp_boot,
  phase4_elixir_boot, phase4_user_handler_fires) actually depended
  on the now-fixed signal-queue wakeup wedge + the bif3 + mc_iterator
  chain. All three un-ignored in `f583dd4`.

- **The Rust-AC placeholder still active.** ADR 0012 calls for
  the real OTP `application_controller` gen_server, but the
  current implementation falls back to a placeholder PID that
  responds to a small subset of `gen_server:call` shapes. Boot
  wedge regression above may partly be the placeholder failing
  to reply to a specific call shape. Chain A remainder task #36.

  **#36 progress (session N):** Two substrate chunks landed.
  - `fixtures(#36-chunk1)`: OTP 29.0.1 `application_controller.beam`
    embedded in `dreamvm-test-fixtures` (`otp/application_controller`
    fixture name, accessible via `fixture_bytes` / `otp_fixture_bytes`).
    No more runtime mise-install dependency for AC.beam consumers.
  - `sched(#36-chunk2)`: `pack_app_descriptor_term(name, &AppKeys,
    &AtomTable) -> Term` builds the `{application, Name, [{key, val},
    ...]}` term that `application_controller:start/1` takes as its
    single argument (per `systools_make:pack_app/1`). Re-exports
    `AppKeys`, `AppCallback`, `MaxLimit` from `dreamvm-sched`. Used
    by subsequent chunks to construct the kernel descriptor for the
    `kernelProcess(application_controller, application_controller,
    start, [KernelDescriptor])` boot directive.

  **Remaining work (next session pickup):**

  1. **Kernel `AppKeys` from runtime code path.** Read
     `kernel-VSN/ebin/kernel.app` off the configured code path and
     convert via the existing `load_app_keys_from_bytes` (currently
     private in `application_controller.rs`; expose it). Feed into
     `pack_app_descriptor_term` to produce the descriptor.

  2. **Placeholder registration conflict.** `Scheduler::new`
     pre-registers an anonymous PID under the atom
     `application_controller` (lines ~669-675). The real AC's
     `init/2` (OTP `application_controller.erl:530`) calls
     `register(?AC, self())` and will `badarg` on `already
     registered`. Either:
     (a) skip the placeholder registration entirely (preferred --
         removes a dead seat), and ensure no caller assumes the name
         resolves before boot. The Rust-AC intercept currently
         answers `application_controller:*` calls without needing the
         registered name; once the intercept is gone (item 4), the
         name only resolves after the real AC registers, which is
         the OTP-faithful state; OR
     (b) `unregister(application_controller)` immediately before the
         `kernelProcess` directive runs. Less surgical.

  3. **`ac_tab` ownership + pre-creation.** `Scheduler::new` calls
     `application_controller.ensure_ac_tab(...)` to pre-create
     `ac_tab` owned by the placeholder PID. The real AC's `init/2`
     does `ets:new(ac_tab, [set, public, named_table,
     {read_concurrency, true}])` which would `badarg` on
     already-present. Options:
     (a) drop the pre-creation; rewrite `make_logger_preamble` +
         `seed::seed_sys_config` to write *after* the AC kernelProcess
         directive runs (must move into the boot script downstream of
         the AC start);
     (b) detect the pre-existing table inside the AC at runtime --
         impossible without forking the OTP source, so out.
     (a) is the right move; the seeding then becomes an `apply`
     directive sequence run after `kernelProcess(application_controller)`
     but before `application:ensure_all_started(kernel)`.

  4. **Retire the `try_intercept_application_controller` intercept.**
     With the real AC running, `application_controller:*` calls must
     fall through to the gen_server (via `gen.erl::call(?AC, ...)`),
     not the Rust state machine. The intercept code lives at
     `dreamvm-interp/src/lib.rs:1715` (`dispatch_application_controller`)
     and `:6940` (`try_intercept_application_controller`). Deletion
     plan: gate by whether an OTP-AC PID is registered (the real AC's
     `init/2` registers `?AC`; the placeholder either no longer exists
     per item 2 or is replaced). The `AcQuery` trait users
     (`scheduler.render_process_snapshot` etc.) still need a way to
     ask "is X running?"; reroute those internal readers through a
     direct ETS read against `ac_tab` (`{{loaded, App}, ...}` or
     OTP's actual key shape -- read `application_controller.erl`'s
     `is_running/1` for the canonical shape).

  5. **Kernel descriptor source in `daemon_cmd::run_boot_script`.**
     The current daemon path runs the operator-supplied `.boot`
     script verbatim. For a real OTP release (`-boot start_sasl`,
     `-boot start_clean`) the kernel kernelProcess directive is
     baked into the script and our work is done. For the DREAM
     synthetic boot (`--start app` without `--boot`), the
     `run_start_apps` builder needs to prepend a synthesized
     `kernelProcess(application_controller, ...)` directive before
     the logger preamble, using `pack_app_descriptor_term` over a
     kernel AppKeys parsed from the code path.

  6. **Acceptance probe.** Add `phase3_otp_ac_kernelprocess_boot.rs`
     (or extend `phase3_otp_boot.rs`) to drive a script containing
     the AC kernelProcess directive + the logger preamble + the
     `application:ensure_all_started(kernel)` apply, and assert:
     (a) the AC pid is registered post-boot;
     (b) `ac_tab` is the real OTP-created table (named_table set,
         AC-owned);
     (c) `application_controller:loaded_applications/0` (now going
         through the real gen_server) returns the kernel spec;
     (d) `application:get_env(kernel, logger_level)` (or any
         sys.config-seeded key) returns the seeded value.

  **Risk for the next session:**

  - **Existing tests depending on the Rust-AC intercept break.**
    Every test that calls `application:ensure_all_started/1` against
    the placeholder-and-intercept path needs to either swap to the
    OTP-AC path or remain green via the now-real gen_server. The
    `b1*` / `b1b*` driver fixtures are the biggest cluster.
  - **gen.erl substrate readiness.** The real AC uses
    `gen_server:enter_loop/4` which routes through `gen.erl::call/3`
    -- if there is any latent BIF gap in that path (monitors,
    `erlang:demonitor/2`, timer:tc, etc.) the AC's first `call`
    after registration wedges. The empirical-loop pattern from
    Phase 3 applies: drive, observe undef/wedge, fix, repeat.
  - **Boot-script preamble re-ordering.** The seed.rs `seed_sys_config`
    currently writes BEFORE the AC starts (it has to -- the placeholder
    owns `ac_tab`). With item (a) of point 3, this moves AFTER the AC.
    The OTP-faithful ordering is: AC starts -> AC loads `kernel.app`
    env into `ac_tab` -> sys.config overrides land via
    `application:set_env/3` per-key -> `application:ensure_all_started`.
    Translating that to boot-script directives means a sequence of
    `apply(application, set_env, [App, Key, Val])` directives after
    the AC kernelProcess and before `ensure_all_started`. Plenty of
    iteration surface.

  See `docs/decisions/0012-rust-ac-sunset.md` for the architectural
  decision; ADR 0011 is partially superseded. The `rust-ac` long-
  lived branch preserves the Rust-AC shape for the post-v0.5
  `dreamvm-node-substrate` revival path.

- **`-shutdown_time N` is parsed and logged but not enforced.**
  Production deploys with stuck apps hang on shutdown
  indefinitely. Wire the deadline into the daemon teardown path.

## Tooling / process

- **CARGO_INCREMENTAL=0 workaround for rustc 1.92 ICEs.** Toolchain
  issue (clippy ICEs on a random crate per build). Pin a stable
  rustc in `rust-toolchain.toml` or wait for upstream fix.

- **50+ stale agent worktrees consuming disk.** `git worktree list`
  shows ~50 locked worktrees from prior sessions. A `cargo xtask
  prune-worktrees` (or just a periodic cleanup) would help. The
  harness owns the lock state; consult its cleanup contract first.

- **Default `worktree.baseRef = fresh`** (origin/main) bit hard
  this session when origin was 207 commits behind local.
  `.claude/settings.json` is now pinned to `head`. Future
  sessions: confirm before dispatching agents.

# v0.6-IN -- BEAM-compat parity (must fix)

Cross-cutting clusters. Per-crate detail in scope docs.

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
  `ControllerSet` (OTP services). See `dreamvm-sched.md`.
- **Per-VM isolation of global state (Chain S Phase 1 -- partial).**
  `persistent_term::STORE` is now per-VM (`Arc<PersistentTermTable>` on
  `Scheduler`; threaded via `ProcessBifCtx`; interpreter intercepts
  before BifTable). `erlang:system_info(schedulers/smp_support/
  scheduler_id)` now reads from `ProcessBifCtx::scheduler_info` (also
  landed in Phase 1). Phase 1.5 migrated `dreamvm-bif-erlang::
  {lifecycle::{cookie_store, IS_ALIVE_OVERRIDE, LIVE_NODE_ATOM},
  trace::TRACE_REGISTRY}` onto a per-VM `VmRegistries` struct held
  by the Scheduler; installation goes through a slot-scoped
  `CURRENT_VM` thread-local. Remaining items needing Phase 2+:
  - `socket_delivery::REGISTRY` -- process-wide `OnceLock<Mutex<Registry>>`.
    Threading into socket BIFs requires per-VM handle in BIF call path;
    deferred (30+ call sites in L6/L7 socket BIFs; requires threaded
    `SocketDeliveryRegistry` in `ProcessBifCtx` and socket resource
    constructors; Phase 2+).
  - `async_bif::CURRENT_PID` -- `thread_local`. TLS is per-OS-thread;
    each scheduler thread already has isolation. Observable issue only
    if two schedulers run on the same thread (test isolation). Full
    migration requires threading an attribution handle through socket BIF
    constructors (same scope as socket_delivery migration). Deferred Phase 2+.
- **`PortTable` Send+Sync** for multi-scheduler safety.
- **Signal queue MPSC** instead of single-threaded `VecDeque` for
  multi-scheduler delivery.
- **`DistInboxRouter` pid-affinity sharding** instead of single
  shard (`shards[0]`).
- ~~**`erlang:system_info(schedulers/smp_support/scheduler_id)` dynamic**~~
  -- DONE in Chain S Phase 1. Now reads from `ProcessBifCtx::scheduler_info`
  threaded from the `Scheduler`.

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

~~**Map representation: HAMT for >32 entries** + OTP-faithful compare_maps.~~
~~CLOSED (v0.6 Chain T): `Repr::HamtMap(im::HashMap<Term,Term>)` added;~~
~~`compare_maps_sorted` size-first then sorted-key-order comparison;~~
~~`MAP_SMALL_MAP_LIMIT=32` threshold enforced at constructors.~~

~~**`Repr::Map` sorted-key invariant**.~~ CLOSED (v0.6 Chain T):
~~`SortedMap` newtype; all direct construction sites converted.~~

~~**`Term::atom(Atom)` index-0 collision** audit.~~ CLOSED (v0.6 Chain T):
~~`UNTABLED_GEN=0xFFFF` sentinel; `dreamvm-types::classify` updated.~~

- **Bit-level binary / sub-binary representation.** Non-byte-
  aligned bitstrings surface as `UnsupportedInstruction`. Affects
  `bs_match`, `bs_get_binary2`, `bs_create_bin`, `bs_get_tail`,
  `bs_get_utf{8,16,32}`, `bs_skip_utf{16,32}`, `bs_get_float2`.
  See `dreamvm-term.md` + `dreamvm-interp.md`.
- **Refc-binary repr.** Binary cloning on send is a measured
  Phoenix HTML broadcast cost. Refc-binary semantics needed.

## Distribution

- **`rpc:call/4`** end-to-end. Requires `erly-rpc-tokio`
  integration + `user` process for I/O. ERLY-OWNED on the
  protocol side; DREAM wires it up. (`dreamvm-distribution.md` C3)
- ~~**Distribution fragmentation recv-safe** (`DOP_*_FRAG`, `DFLAG_FRAGMENTS`
  connection kill on fragment frames).~~ CLOSED (#df-1, partial): erly's
  connection state machine now emits `DistEvent::FragmentFrame` (non-fatal
  skip) instead of `BadFrame` (connection kill) for `DIST_FRAG_HEADER`/
  `DIST_FRAG_CONT` frames. DREAM's `PeerConnection::route_events` and
  `route_events_to_inbox` both handle the new variant with a debug-log skip.
  Erly-side: `erly-erldist/src/connection.rs`, `erly-node-tokio/src/conn.rs`,
  `erly-erldist-blocking/src/driver.rs` updated; 7 new unit tests.
  OTP refs: `erts/emulator/beam/external.h` `DIST_FRAG_HEADER='E'`,
  `DIST_FRAG_CONT='F'`; `erts/emulator/beam/dist.h` `DFLAG_FRAGMENTS=0x800000`.
  **Remaining (still open):** send-side fragmentation (DREAM splitting large
  outgoing messages into fragments) requires erly to advertise `DFLAG_FRAGMENTS`
  in the default handshake flags AND a `FragmentBuffer` reassembly in
  `dreamvm-distribution` for inbound reassembly. Deferred: the flag is not yet
  advertised; large Presence states are still split at the application level or
  dropped by OTP (OTP won't fragment without the flag). Track as v0.6-IN follow-on.
- **Distribution group leader + I/O routing.** The `user` process +
  remote IO group leader for distributed `io:format` and `rpc:call`
  output capture. The `DOP_GROUP_LEADER` opcode is wired (v0.6
  Chain D batch); the full IO device routing defers until the `user`
  process is built.
- **`DOP_SPAWN_REQUEST` / `DOP_SPAWN_REPLY`.** Remote `spawn/4`
  and `erpc` spawn don't work. Requires remote-spawn substrate.
  Documented in `dreamvm-distribution.md` Deferred section.
- ~~**`DOP_ALIAS_SEND`.** `monitor/3` alias cross-node doesn't work.
  Requires alias registry.~~ CLOSED: `DistEvent::AliasSend` wired in
  `dreamvm-resources`; `collect_dist_events`, `apply_events_to_table`,
  and `Scheduler::apply_dist_events` all handle it; legacy
  `route_message` updated. Resolves alias ref -> owner pid in
  `ProcessTable::alias_table`; silent drop when alias absent.
- **OTP-28 `DOP_ALTACT_SIG_SEND`** unified signal (`DFLAG_ALTACT_
  SIG`). Not implemented. Documented in scope doc Deferred section.
- ~~**Auto-reconnect after `net_tick_timeout`.** Lost dist
  connections currently permanent until process restart.~~ CLOSED:
  `DreamNode::reconnect_dropped` tracks dropped peers (populated by
  `nodedown_fanout`) and redials them. Daemon's periodic sweep calls
  `reconnect_dropped` alongside `dial_seeds` on every reconnect tick.
- ~~**Simultaneous-connect arbitration.** DREAM silently supersedes
  the old connection where OTP uses node-name arbitration.~~ CLOSED:
  `fold_peer` + `incoming_wins_simultaneous` implements OTP's `MyNode
  > Node` lexicographic tiebreak. Tests in `dreamvm-node::node.rs`.
- **`strip_creation` real stale-pid detection.** Zeroing is safe for
  single-tenant DREAM v0.6. Honest check (compare inbound creation
  vs local node creation) deferred until local creation is threaded
  through the call chain. See `strip_creation` doc in `router.rs` and
  `dreamvm-distribution.md` Deferred section.
- ~~**`erlang:disconnect_node/1` real implementation.**~~ CLOSED (#df-2,
  partial): BIF now returns `ignored` when distribution is not running
  (correct OTP semantics), or queues the disconnect request and returns `true`
  when distribution is running. Daemon drains the queue each event-loop
  iteration (`daemon_cmd.rs` step 3b) and calls `DreamNode::disconnect`.
  OTP source: `erts/preloaded/src/erlang.erl` `disconnect_node/1`.
  **Remaining gap:** the BIF cannot return `false` (node not connected) --
  that requires a synchronous read of the connection pool from the BIF layer,
  which still needs the per-VM node handle seam. `true` is returned optimistically
  for any call when distribution is running. Track as v0.6 follow-on (same seam
  as the multi-scheduler per-VM isolation refactor).

Closed in v0.6 Chain D batch:
- `DOP_GROUP_LEADER` propagation: wired to `Signal::SetGroupLeader`.
- Distribution exit-reason validation: `{error, malformed_reason}`
  substituted for undecipherable peer reasons.
- Cross-node `monitor({name, node}, process)` registered-name target:
  name resolved via `whereis_name` in both router paths.

## Process model + signals

- ~~**`Signal::Down` producer through signal queue.**~~ CLOSED: `exit_process`
  now enqueues `Signal::Down`; `SignalQueue::flush_down_signal` handles
  `demonitor(flush)` scrub from the queue. v0.6 signal-queue batch.
- ~~**Signal priority ordering beyond FIFO.**~~ CLOSED: `SignalQueue` two-queue
  model -- direct kill in `high_prio`, all others FIFO in `inner`. v0.6
  signal-queue batch.
- ~~**Signal drain at non-LoopRec boundaries.**~~ CLOSED: already implemented
  as A.15 (reduction-boundary signal check in `dispatch_loop`). Confirmed by
  `signal_drain_at_reduction_boundary_*` tests.
- ~~**`unlink/1` async semantics with `Signal::Unlink` / `UnlinkAck`.**~~ CLOSED:
  OTP async unlink protocol implemented. `Signal::Unlink { id, from }` queued to
  target; drain replies with `Signal::UnlinkAck { id, from: self }`; caller removes
  target from `links` only on receipt of ack. `Process.links_unlinking:
  HashMap<ErlPid, u64>` tracks in-flight IDs. Dead-target path removes
  immediately (no ack will arrive). Fixture: `unlink_ack_protocol.beam`.
  Tests: 4 new BIF-level unit tests. OTP refs: `bif.c::unlink_1` line 1213,
  `erl_proc_sig_queue.c:6693` (UNLINK drain), `6752` (UNLINK_ACK drain).
- ~~**Exit-propagation iteration order stability.**~~ CLOSED: `Process.links`
  is now `BTreeSet<ErlPid>` (deterministic ascending-pid order). v0.6
  signal-queue batch.
- **Cross-node monitor `{alias, demonitor}` semantics.** Deferred:
  cross-node alias delivery requires the dist path to carry alias
  refs (the local side already resolves via `alias_table`; the
  remote side needs `DOP_ALIAS_SEND` wiring).
- ~~**`monitor/3` alias delivery** (route message to alias owner).~~
  CLOSED. `ProcessTable::deliver_send` handles `Repr::Ref` targets
  by looking up `alias_table` and delivering to the owner's mailbox.
  This path was already wired; `monitor/3` now registers the alias
  in `alias_table` when `{alias, ...}` is present. Confirmed by
  `monitor_3_with_alias_option_registers_alias` and
  `send_to_alias_ref_delivers_to_owner_mailbox` tests.
- ~~**`erlang:alias/0,1` + `unalias/1`** standalone BIFs (not
  registered today).~~ CLOSED. `alias/{0,1}` mint a fresh ref and
  register it in `ProcessTable::alias_table`. `unalias/1` removes
  the entry and returns `true` if the caller owns it, `false`
  otherwise. The `reply` auto-deactivation on receive and `priority`
  alias semantics are deferred (see dreamvm-bif-erlang.md Deferrals).
  16 new unit tests in `dreamvm-bif-erlang::process::tests`.
  Known gap: `alias_table` entries for dead processes are not removed
  on process exit (sends to them are silently dropped via the `send`
  dead-pid path -- correct semantics; just a minor memory leak until
  `exit_process` gains alias cleanup). Low priority.
- ~~**Priority-flag honored in scheduler order.**~~ CLOSED:
  `set_process_priority` + `sync_task_priority` landed in sched. The scheduler
  reads `Process.flags.priority` at every reenqueue. `process_flag(priority, P)`
  calls `SignalDispatch::process_flag_priority` which updates `ProcessFlags`; on
  the next yield/wake the scheduler calls `sync_task_priority` and the new
  priority takes effect. Test: `priority_change_reflected_on_next_reenqueue` in
  `dreamvm-sched` lib tests.
- ~~**`process_flag` real semantics**~~: CLOSED for the following flags:
  - **`error_handler`**: stored on `ProcessFlags.error_handler: Option<AtomIndex>`;
    `process_info(Pid, error_handler)` returns the stored value; `CallExt` undef
    dispatch falls back to `ErrorHandler:undefined_function/3` when the handler
    module is loaded. `process_flag(error_handler, Module)` returns prior value.
  - **`max_heap_size`**: stored; enforced in the scheduler's slot-boundary GC
    trigger -- when `young + old + mailbox(on_heap) > max_heap_size` after GC,
    the process is killed with `{max_heap_size, Limit}`. Fixtures:
    `max_heap_size_flag.beam`.
  - **`fullsweep_after`**: stored and wired to `ProcessHeap::set_max_minor_gcs`.
    Setting N forces a full sweep after N minor collections.
  - **`min_bin_vheap_size`**: stored for honest read-back; no functional GC
    effect at v0.6 (no separate binary vheap -- all terms including binaries
    live on the process heap as `Repr::Binary`).  #ep-3: confirmed no
    consumer fails on the stub; real binary vheap requires a GC repr rework
    (v0.7-CONTINGENT).  See dreamvm-process.md Deferred.
  - **`message_queue_data`**: stored (`ProcessFlags.message_queue_data_off_heap`);
    the `on_heap` vs `off_heap` distinction is used by `max_heap_size`
    enforcement (off_heap mailboxes don't count toward the limit).
  - **`async_dist`**: already stored (no dist-level async path yet; stub correct).
  - ~~**`save_calls`**: stored and wired.~~ CLOSED (#ep-5): `process_flag(save_calls,
    N)` sets `ProcessFlags::save_calls_depth` and sizes the ring buffer;
    the interpreter pushes at user-module `CallExt` dispatch;
    `process_info(Pid, last_calls)` returns `{last_calls, [{M,F,A},...]}` or
    `{last_calls, false}` when disabled.  BIF dispatches not recorded (see
    dreamvm-bif-erlang.md deferred).
- ~~**Multi-ref-per-observer monitor tracking.**~~ CLOSED (pre-existing):
  `monitors_in` is keyed by `ErlRef`, supporting multiple monitors from the
  same observer (each with a distinct ref). Confirmed in scope-doc.
- **Unbounded signal queue / unbounded mailbox.** Production OOM
  risk. `max_heap_size` is BEAM-standard.
- **PARTIALLY CLOSED.** `process_info(Pid, X)` for X in {heap_size,
  total_heap_size, stack_size, reductions, status, memory,
  garbage_collection}: real implementations landed (process_info stubs
  fill-in commit). `dictionary` for `self()` landed via interp intercept;
  cross-process `dictionary` returns `[]` (pdict lives on layer-7
  ProcessImpl; snapshot mechanism deferred). `current_function`,
  `current_location`, `current_stacktrace` for `self()` already served
  by interp intercept; cross-process targets return stub values (require
  layer-7 execution state). `stack_size` returns 0 (cross-process stack
  depth requires layer-7 ProcessImpl; deferred). `initial_call` and
  `monitored_by` landed earlier.
  ~~`backtrace`~~ CLOSED (#ep-4): self-case now formats a `Mod:Fun/Arity\n`
  text binary from the live call stack (interp intercept); cross-process
  returns empty binary (layer 7 not reachable from layer 6).
  ~~`last_calls`~~ CLOSED (#ep-5): `process_flag(save_calls, N)` wired;
  ring buffer on `Process`; interp pushes at user-module CallExt;
  `process_info` returns `{last_calls, [{M,F,A},...]}` or `false`.
  Remaining deferred: cross-process `dictionary` real snapshot,
  `stack_size` real value, `garbage_collecting` status during GC sweep.
- **CLOSED (#sf-2).** `erlang:suspend_process/1` + `erlang:resume_process/1` +
  `ProcessStatus::Suspended`. Single-level boolean suspend (debugger use case);
  multi-level nesting is deferred. Scheduler wakeup paths gate on == Waiting,
  so Suspended is structurally excluded from premature wake. OTP source:
  bif.c:suspend_process_1, erl_process.c:erts_suspend.

## BIF surface gap-fill (erlang module)

- **CLOSED.** `erlang:garbage_collect/{0,1}` no-op -> real GC trigger.
  `ProcessFlags::gc_requested` flag added; scheduler drains it at slot
  boundary to force `gc_minor` even on an empty young generation.
  OTP `bif.c` `garbage_collect_0` / `_1` mirror (deferred-to-slot-boundary
  because BIF layer does not own the register set needed for GC roots).
- **CLOSED.** `erlang:function_exported/3` for user modules: already
  implemented via `ExportRegistry` / `ProcessTable::export_lookup` wired by
  the scheduler at boot. Backlog entry was stale.
- `erlang:load_nif/2` honest result (real load or honest error).
- `erlang:error/3` EEP-54 `error_info` map (OTP 24+) -- options accepted
  and discarded; materialising the map in the stacktrace is deferred
  (no real consumer at v0.6; see dreamvm-bif-erlang.md).
- `erlang:statistics/1` (missing from BIF table).
- **CLOSED.** `erlang:universaltime_to_localtime/1` real timezone: already
  implemented with `chrono::Local` in the v0.6 calendar BIF sweep. Backlog
  entry was stale.
- `erlang:set_cookie/{1,2}` + `get_cookie/{0,1}` BIFs.
- `erlang:node/0`, `erlang:nodes/{0,1}` BIFs.
- `erlang:backtrace_depth` flag.
- `erlang:get/1` + `put/2` BifFn dispatch safety (current stubs
  return wrong values silently if dispatched outside Bif1 override).
- ~~ETF Port serialization (V4_PORT_EXT tag 120) encoding +
  decoding.~~ CLOSED (#et-1): `etf_to_dream_with` + `dream_to_etf_inner`
  in `dreamvm-etf` `conv.rs` now convert `EtfTerm::Port` <-> `Repr::Port`
  via `DreamPort::new`/`inner().clone()`. erly-etf encodes V4_PORT_EXT (tag
  120) always; legacy NEW_PORT_EXT (tag 89) is widened to V4 on decode.
  `round_trip_port` tests added to both `conv.rs` and `codec.rs`.
- `phash2` for Resources (DREAM-additive extension; stable zero
  hash preserved for now; promote when a consumer observes a
  collision gap).
- **CLOSED (Chain B keystone).** `erlang:trace/3` + substrate:
  (a) `ProcessFlags::trace_flags/tracer` on PCB -- LANDED.
  (b) `trace/3` body -- LANDED (`erts_internal:trace/3,4`).
  (c) `trace_pattern/3` -- LANDED (`erts_internal:trace_pattern/3,4`).
  (d) `trace_info/2` read-back -- LANDED.
  (e) `trace_delivered/1` barrier -- LANDED.
  (f) call event emission at `CallExt`/user-module dispatch -- LANDED.
  Remaining deferred items (engineering reasons in `dreamvm-bif-erlang.md`
  Chain B section):
  (f-remaining) `return_to`, `send`, `recv`, `spawn`, `exit`, `gc` hooks --
  **CLOSED** (#obs-1): all six event classes implemented with per-class unit
  tests (emit functions in `trace.rs`) and integration tests in
  `dreamvm-sched/tests/trace_hooks.rs`. OTP citations:
  `return_to` -- `erts_trace_return_to` erl_trace.c:1038;
  `send` -- `trace_send_session` erl_trace.c:792;
  `recv` -- `trace_receive_session` erl_trace.c:871;
  `spawn` -- `trace_proc_spawn` erl_trace.c:1384;
  `exit` -- `trace_proc/am_exit` erl_process.c:14216;
  `gc` -- `trace_gc` erl_trace.c:1439.
  (g) IP-tracer port wiring.
  `system_profile/0,2` config store -- LANDED.
  `system_monitor/0,1,2` config store -- LANDED.
- **CLOSED (#sf-3).** `erlang:trace_pattern/3 [call_count]` per-MFA counter
  (`:cprof` substrate). TraceRegistry gains call_count_enabled: HashSet<MfaKey>
  and call_counts: HashMap<MfaKey, u64>. emit_call_event increments on match.
  trace_info({M,F,A}, call_count) returns {call_count, N} or {call_count, false}.
- `erlang:trace_pattern/3 [call_time]` per-MFA call-time
  accumulator (`:eprof` substrate). DEFERRED: same.
- `erlang:memory/{0,1}` BEAM memory categories (`total`,
  `processes`, `processes_used`, `system`, `atom`, `atom_used`,
  `binary`, `code`, `ets`).
- `erlang:ports/0` (return list of all open ports).
- `erlang:port_info/{1,2}` full keys (`connected`, `name`,
  `command`, `links`, `id`, `input`, `output`, `os_pid`,
  `registered_name`, `monitored_by`).
- `erlang:halt/{0,1,2}` BIF (currently absent; OTP code
  calling `halt/1` hits `undef`).
- `erlang:process_info/1` (arity 1, all-keys form; currently
  not registered).
- **CLOSED.** `process_info/2` keys `total_heap_size`, `heap_size`,
  `memory`, `reductions`, `status`, `garbage_collection`, `stack_size`
  (returns 0; cross-process stack depth deferred), `dictionary` for
  `self()` via interp intercept. All implemented in process_info stubs
  fill-in commit.
- `erlang:system_info` missing keys: `atom_count`, `atom_limit`,
  `ets_count`, `ets_limit`, `port_count`, `port_limit`,
  `memory`, `allocated_areas`, `lock_counters`,
  `microstate_accounting`, `dirty_cpu_schedulers*`,
  `run_queues`, `fullsweep_after`, `min_heap_size`,
  `min_bin_vheap_size`.
- ~~`erts_internal:atomics_*` family (`atomics_new`, `_get`,
  `_put`, `_add`, `_exchange`, `_compare_exchange`, `_info`)
  -- the BIF layer under `atomics.erl`.~~ CLOSED. All implemented
  natively in `dreamvm-bif-erlang::erts_internal`; `atomics.erl`
  auto-loads and delegates to DREAM BIFs.
- ~~**OTP 27+ `kernel:trace` session BIFs**~~ CLOSED (see
  knock-on OTP-29.0.1 section above). Session-scoped API works:
  `trace_session_create/3`, `trace_session_destroy/1`,
  `trace/{3,4}`, `trace_pattern/{3,4}`, `trace_info/{2,3}`.
  Remaining deferred item: **session isolation** -- `trace/{3,4}`
  currently discard the `Session` argument and share the global
  `TRACE_REGISTRY`. True per-session registries and cleanup-on-destroy
  are v0.7 work (no forcing function yet; single-session use
  cases work correctly today).
- **OTP 28+ `kernel:erl_debugger`** BIFs:
  `erts_internal:breakpoint/4`,
  `erts_internal:notify_breakpoint_hit/3`. Back the
  `erl_debugger` kernel module (OTP 28+ process-level debugger).
- `erts_internal:term_to_string/{1,2}` (internal pretty-print
  for error messages).
- `erts_internal:processes_next/1` (underlying
  `erlang:processes_next/1`).
- `erts_internal:purge_module/2` -- backend for `code:purge/1`.
- `erlang:check_old_code/1` -- queries two-version registry.
  Required by `release_handler_1` pre-flight scan.
- `erlang:check_process_code/{2,3}` -- old-code frame scan.
  `/3` async form (`erts_internal:check_process_code/1`).
  Required by `release_handler` and safe `code:purge` paths.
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
  absent from DREAM (only the `process_flag(monitor_nodes, ...)` path
  exists). Used by `global:lock_on_known_node_known/2` (multi-node
  sync path). Not a single-node blocker but required for multi-node
  global operation. OTP source: `bif.c::monitor_node_3`.
- `erlang:system_info(creation)` -- missing from `system_info_value`
  match arms in `dreamvm-interp`. Returns the node creation counter
  used by `global:inform_connection_loss/2` for partition tracking.
  Only called in the `prevent_overlapping_partitions=true` + node-down
  path; not a single-node blocker.
- `erlang:is_builtin/3` -- BIF predicate; dialyzer + `erl_eval`.
- `erlang:seq_trace/{1,2}`, `seq_trace_print/{1,2}`,
- `erlang:seq_trace/{1,2}`, `seq_trace_print/{1,2}`,
  `seq_trace_info/1` -- underlying `seq_trace` kernel module.
  Used by `dbg`, `ttb`, distributed causality tracing.
- ~~`erlang:alias/{0,1}`, `erlang:unalias/1` -- standalone alias
  BIFs (OTP 24+); distinct from `monitor/3` alias option.~~
  CLOSED. Implemented in `dreamvm-bif-erlang::process`.
  Registered in `PROCESS_BIF_REGISTRY`. 16 unit tests.
- `erlang:processes_iterator/0`, `erlang:processes_next/1` --
  OTP 28+ chunked process-table iteration.
- `erlang:link/2` -- 2-arity form with options (OTP 28+,
  `priority` option).
- `erlang:dist_ctrl_*` family (6 BIFs) -- hooks for custom
  distribution transports. DREAM bypasses; auto-loaded OTP
  dist modules calling them silently undef.
- `erlang:date/0`, `erlang:time/0`, `erlang:localtime/0`,
  `erlang:universaltime/0` -- old-style calendar BIFs. Used by
  `error_logger_*`, `log_mf_h`, `sys.erl`,
  `calendar:local_time/0`, `calendar:universal_time/0`.
- `erlang:localtime_to_universaltime/{1,2}` -- inverse of
  `universaltime_to_localtime`.
- `erlang:universaltime_to_posixtime/1` -- inverse of
  `posixtime_to_universaltime`. Used by
  `calendar:datetime_to_system_time/1`,
  `calendar:rfc3339_to_system_time` (logger RFC 3339).
- `erlang:system_info` time-keys (`start_time`, `end_time`,
  `time_warp_mode`, `time_correction`, `time_offset`,
  `os_monotonic_time_source`, `os_system_time_source`).
  `start_time` required by `start_timer/4 {abs, true}`.
- `erlang:statistics/1` time-keys (`wall_clock`, `runtime`,
  `exact_reductions`, `reductions`) -- block eunit timing.
- `erlang:monitor(time_offset, clock_service)` -- must not
  crash in no-time-warp mode; OTel + telemetry arm this.
- `erlang:set_cookie/2` per-node-name override table (distinct
  from `set_cookie/1` global).
- **Zero-length cookie startup warning/error.** If no cookie
  configured AND `~/.erlang.cookie` fallback fails, warn loudly
  (open authentication is a silent security failure).
- `erlang:system_flag/2` real surface: `fullsweep_after`,
  `min_heap_size`, `min_bin_vheap_size`, `backtrace_depth`,
  `cpu_topology`, `schedulers_online`, `microstate_accounting`
  (currently only `system_logger` handled). `observer` writes
  `schedulers_online` interactively.
- `garbage_collecting` process status must be set around the GC
  sweep (`process_info(P, status)` currently never reports it).
- **`erts_internal:*` surface audit (task #79, COMPLETE).**
  OTP 29.0.1 exports 85 distinct `erts_internal:*` entries across
  38 `-export` lines (source: `erts/preloaded/src/erts_internal.erl`).
  Callers audited: `erlang.erl`, `init.erl`, `erl_init.erl`,
  `erts_code_purger.erl`, `counters.erl`, `atomics.erl`,
  `prim_file.erl`, `prim_socket.erl`,
  `erts_dirty_process_signal_handler.erl` (preloaded); plus
  `dist_util.erl`, `code.erl`, `trace.erl`, `net_kernel.erl`,
  `kernel_refc.erl`, `erts_debug.erl`, `heart.erl`,
  `instrument.erl`, `maps.erl`, `string.erl` (stdlib). Elixir stdlib
  contains no direct `erts_internal:` calls.

  **STUBBED** (wrong/incomplete shape -- may cause silent
  misbehaviour on real workloads):

  - `erts_internal:get_dflags/0` -- returns all-zero flag tuple
    (no distribution capabilities advertised); callers: `dist_util:make_this_flags`,
    `dist_util:check_dflags`, `dist_util:handshake_other_started/1`.
    All-zero `mandatory` means DREAM accepts any peer regardless of
    feature support; all-zero `default` means DREAM's own capabilities
    are not advertised during handshake. Nodes connect but negotiate
    no capabilities -- silent compat breakage on feature-dependent
    dist paths. Needs real dist-flags wired from `dreamvm-node`.
  - `erts_internal:processes_next/1` -- always returns `none` (empty
    table); callers: `erlang:processes_next/1`, `erlang:processes/0`
    path. Process listing silently returns `[]`.
  - `erts_internal:trace_info/3` (session-scoped, arity 3) -- returns
    `{Item, undefined}` for all queries; callers: `kernel:trace.erl`
    lines 1253, 1476, 1479. Session-aware trace introspection silently
    returns no data.
  - `erts_internal:trace_session_create/3` + `trace_session_destroy/1`
    -- allocate/drop a no-op opaque handle; no tracing occurs. Callers:
    `kernel:trace.erl` lines 1431, 1452.
  - `erts_internal:breakpoint/4` + `notify_breakpoint_hit/3` -- return
    `ok` immediately; debugger suspension never fires. Callers:
    `erl_debugger`-compiled bytecode (OTP 28+ debugger).
  - `erts_internal:dynamic_node_name/1` (arity 1 setter) -- no-op
    `ok`; callers: `net_kernel.erl` dynamic-name transition path
    (lines 1043, 1382, 2604). DREAM never actually enables dynamic
    naming.
  - `erts_internal:erase_persistent_terms/0` -- no-op `ok` (cannot
    reach the table from BIF layer without a per-VM handle); caller:
    `erl_init.erl:53`. Harmless at boot (called before any
    persistent terms are set), but wrong after hot-restart.
  - `erts_internal:term_to_string/2` (arity 2) -- ignores `Limit`
    arg; no truncation applied. Caller: `init:things_to_string/1`
    (crash dump paths). Low risk in normal operation.
  - `erts_internal:scheduler_wall_time/1` -- always returns `false`
    (previously disabled); caller: `kernel_refc:init/1`. Acceptable
    for boot; `erlang:statistics(scheduler_wall_time)` will always
    report not-enabled.
  - `erts_internal:system_check/1` -- NOT IMPLEMENTED (no BIF
    registered); caller: `heart.erl:511`. `heart` will crash or get
    `undef` when run.

  **MISSING** (no BIF registered; will raise `undef` on the call path):

  Port BIFs -- called by `erlang.erl` port wrappers:
  - `erts_internal:open_port/2` -- `erlang:open_port/2`
  - `erts_internal:port_command/3` -- `erlang:port_command/2,3`
  - `erts_internal:port_connect/2` -- `erlang:port_connect/2`
  - `erts_internal:port_close/1` -- `erlang:port_close/1`
  - `erts_internal:port_control/3` -- `erlang:port_control/3`
  - `erts_internal:port_call/3` -- `erlang:port_call/2,3`
  - `erts_internal:port_info/1` -- `erlang:port_info/1`
  - `erts_internal:port_info/2` -- `erlang:port_info/2`
  - `erts_internal:await_port_send_result/3` -- async port-send
    completion; `erlang.erl` port_command async path

  Process/lifecycle BIFs -- called by `erlang.erl` wrappers:
  - `erts_internal:garbage_collect/1` -- `erlang:garbage_collect/0,2`
    (callers: `erlang.erl:3047`, `3126`)
  - `erts_internal:check_process_code/3` -- `erlang:check_process_code/2,3`
    (callers: `erlang.erl:1603`, `1684`)
  - `erts_internal:check_process_code/1` -- `erlang:check_process_code`
    auto-import alias (caller: `erlang.erl:90` export line)
  - `erts_internal:group_leader/2` -- `erlang:group_leader/2` set path
    (caller: `erlang.erl:3329`)
  - `erts_internal:group_leader/3` -- async `group_leader/2` form
    (caller: `erlang.erl:3332`)
  - `erts_internal:process_flag/3` -- `erlang:process_flag/3` (other-process
    form; caller: `erlang.erl:5523`)
  - `erts_internal:process_display/2` -- `erlang:process_display/2`
    (caller: `erlang.erl:5490`)
  - `erts_internal:suspend_process/2` -- `erlang:suspend_process/2`
    (callers: `erlang.erl:6368`, `6391`)
  - `erts_internal:is_process_alive/2` -- async form; caller:
    `erlang.erl:92` export
  - `erts_internal:request_system_task/3` -- GC + code-purge task
    queue; callers: `erlang.erl:3120,3129`, `erts_code_purger.erl:343`
  - `erts_internal:request_system_task/4` -- 4-arg form; same callers
  - `erts_internal:await_result/1` -- task result await; `erts_internal.erl`
    body (deferred)
  - `erts_internal:flush_monitor_messages/3` -- monitor-ref flush on
    GC path; `erts_internal.erl` body
  - `erts_internal:spawn_request/4` -- OTP spawn-request protocol;
    `erlang:spawn_opt/4,5` with `{monitor,...}` or `{link,...}`
    (caller: `erlang.erl:11257`)
  - `erts_internal:spawn_init/1` -- spawn initialisation; preloaded
    spawn path
  - `erts_internal:spawn_system_process/3` -- start a system process
    (callers: `prim_file.erl:120`, `prim_socket.erl:140`)

  Distribution BIFs -- called by `erlang.erl` / `net_kernel.erl`:
  - `erts_internal:new_connection/1` -- net_kernel connection setup
    (callers: `net_kernel.erl:1064,1161,1554`)
  - `erts_internal:abort_pending_connection/2` -- cancel pending conn
    (callers: `net_kernel.erl:1055,1088,1106,1170,1885`)
  - `erts_internal:create_dist_channel/3` -- wire up dist channel
    (caller: `erlang.erl:6078`)
  - `erts_internal:dist_ctrl_put_data/2` -- dist controller data push
    (dist layer)
  - `erts_internal:dist_spawn_request/4` -- remote spawn
    (callers: `erlang.erl:11052,11444`)
  - `erts_internal:dist_spawn_init/1` -- remote spawn init

  ETS internal BIFs -- called by `instrument.erl` / ETS layer:
  - `erts_internal:gather_alloc_histograms/1` -- allocator histograms
    (caller: `instrument.erl:188`)
  - `erts_internal:gather_carrier_info/1` -- carrier info
    (caller: `instrument.erl:353`)
  - `erts_internal:ets_lookup_binary_info/2` -- ETS binary info
  - `erts_internal:ets_super_user/1` -- ETS super-user mode
  - `erts_internal:ets_info_binary/1` -- ETS binary info
  - `erts_internal:ets_raw_first/1` -- ETS raw iteration
  - `erts_internal:ets_raw_next/2` -- ETS raw iteration

  Code-loading BIFs:
  - `erts_internal:prepare_loading/2` -- code loading entry point;
    `erlang:load_module/2` (caller: `erlang.erl:5450`)
  - `erts_internal:wait_release_literal_area_switch/1` -- literal area
    purge; code-purger path
  - `erts_internal:check_dirty_process_code/2` -- dirty schedulers
    (v0.6-OUT)
  - `erts_internal:is_process_executing_dirty/1` -- dirty schedulers
    (v0.6-OUT)
  - `erts_internal:dirty_process_handle_signals/1` -- dirty scheduler
    signals; `erts_dirty_process_signal_handler.erl:86`

  Diagnostics / misc:
  - `erts_internal:gather_io_bytes/2` -- I/O statistics
  - `erts_internal:gather_microstate_accounting_result/2` -- microstate
    (v0.6-deferred)
  - `erts_internal:await_microstate_accounting_modifications/3` -- same
  - `erts_internal:gather_sched_wall_time_result/1` -- wall-time
    (no instrumentation)
  - `erts_internal:await_sched_wall_time_modifications/2` -- same
  - `erts_internal:system_flag_scheduler_wall_time/1` -- same
  - `erts_internal:get_internal_state_blocked/1` -- internal debug
  - `erts_internal:gather_system_check_result/1` -- health check
    (goes with missing `system_check/1` above)
  - `erts_internal:crasher/6` -- OTP crash facility
  - `erts_internal:set_code_and_literal_cleaner_prio/1` -- code
    cleaner priority
  - `erts_internal:'@flush_monitor_messages_refopt'/0` -- compiler
    internal optimisation hint (not a real runtime call)

  **OK** (well-implemented, covering the auto-loaded OTP boot path):
  `atomics_new/2`, `binary_to_integer/2`, `time_unit/0`,
  `perf_counter_unit/0`, `term_to_string/1`, `cmp_term/2`,
  `term_type/1`, `map_to_tuple_keys/1`, `map_hashmap_children/1`,
  `beamfile_chunk/2`, `beamfile_module_md5/1`,
  `erase_persistent_terms/0` (no-op, boot-safe),
  `dynamic_node_name/0`, `no_aux_work_threads/0`,
  `get_creation/0`, `is_system_process/1`,
  `system_monitor/1`, `system_monitor/3`,
  `trace/3`, `trace/4`, `trace_pattern/3`, `trace_pattern/4`,
  `trace_info/2`, `purge_module/2`, `scheduler_wall_time/1`,
  `map_next/3`, `list_to_integer/2`, `mc_iterator/1`, `mc_refill/1`.
  **OK count: 25.**

  **High-priority gaps** (on common production code paths):

  - **Port BIF set** (`open_port/2`, `port_command/3`, `port_connect/2`,
    `port_close/1`, `port_control/3`, `port_call/3`, `port_info/1,2`,
    `await_port_send_result/3`): every `erlang:open_port`, `port_command`,
    `port_control`, etc. call goes through these. Ports are essential
    for file I/O (stdio), OS commands, TLS, and NIFs. PORT crate
    exists; these need wiring. Follow-on task.
  - **`spawn_system_process/3`**: `prim_file.erl` and `prim_socket.erl`
    call this at startup to spawn the file I/O and socket registry
    processes. Without it, file I/O and socket subsystems fail to
    initialise. Depends on spawn infrastructure.
  - **`prepare_loading/2`**: `erlang:load_module/2` delegates here;
    hot code loading is broken until this is wired.
  - **`garbage_collect/1`**: `erlang:garbage_collect/0,2` raises `undef`
    rather than triggering GC. Not catastrophic (GC still runs on
    schedule) but breaks user-initiated GC calls.
  - **`get_dflags/0` (STUBBED, wrong shape)**: all-zero flags mean
    DREAM advertises no capabilities in dist handshakes. Connections
    succeed but DREAM silently bypasses all capability negotiation.
    Should expose real `dreamvm-node` dist-flags.
  - **`new_connection/1` + `abort_pending_connection/2`** (dist): any
    OTP-standard `net_kernel` connect/disconnect sequence raises `undef`
    on these. Breaks standard Erlang distribution via `net_kernel`.

  Summary: 85 OTP exports total. OK: 25. STUBBED: 10. MISSING: ~50.
- `erts_debug:flat_size/1`, `erts_debug:size/1` -- term word-
  size calculators for memory analysis tools.
- `process_flag/2` `error_handler` flag stored + honored in
  dispatch fallback path (Elixir's `Kernel.ErrorHandler` reads).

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
- **Native HO BIFs yieldable on long inputs (#72 investigation).**
  `lists:map/2`, `foldl/3`, `filter/2`, `foreach/2`, `maps:map/2`,
  `filter/2`, `fold/3` are NOT native intercepts -- they run via the
  `lists.beam`/`maps.beam` Erlang body and yield naturally at every
  fun call via the `fcalls` preemption path. The non-yielding path is
  the native HO BIFs registered in `HoBifTable` (`lists:sort/2`,
  `usort/2`, `merge/3`, `umerge/3`, `filtermap/2`, `zipwith/3`,
  `zipwith3/4`; `maps:merge_with/3`, `intersect_with/3`,
  `iterator/2` fun-order) which use sync `apply_fun` throughout.
  Converting these to trap+resume requires: (a) changing
  `HoBifTable::dispatch` return type from `Result<Term, Exception>` to
  `Result<BifReturn, Exception>`; (b) adding multi-item
  `ApplyFunContinuation` variants (list-tail + acc); (c) adding resume
  handlers in `handle_sentinel_with_pending_apply_fun`. This IS the
  "multi-item apply_fun trap+resume" substrate piece named in the plan.md
  landmines. The `EtsFold` continuation is the template; the same
  pattern applies to list/map iteration. Blocked on the
  `HoBifTable::dispatch` signature change (multi-crate refactor touching
  `dreamvm-bif-lists`, `dreamvm-bif-maps`, `dreamvm-interp`, and
  `dreamvm-error`).
- `re:` PCRE2 engine (currently RE2; no lookahead /
  lookbehind / backreferences).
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
- Real `io_server` protocol replacing the `io:format` /
  `put_chars` / `setopts` / `getopts` intercepts that shadow OTP
  `io.beam`.
- `prim_tty:isatty/1` real check (currently hardcoded `true`).
- `zlib:*` native NIF surface (`open`, `close`, `deflateInit`,
  `deflate`, `inflate`, `compress`, `uncompress`, `zip`, `unzip`,
  `crc32`, `adler32`). Blocks `.ez` archive loading, HTTP gzip,
  `prim_zip.beam`. Note: `term_to_binary [compressed]` no longer
  blocks on this -- DREAM uses flate2 directly for ETF compression.
- ~~`atomics` module: `erts_internal:atomics_*` family (under the
  BIFs cluster above). The pure-Erlang `atomics.beam` wrapper
  works once the BIFs land.~~ CLOSED. BIFs landed; `atomics.erl`
  routes to DREAM native BIFs.
- `prim_buffer` NIF surface. Blocks `file:read_line/1` and
  buffered file I/O (log-file tails, config-file parsers,
  line-by-line escripts).
- `erlang:statistics(wall_clock)` + `statistics(runtime)`
  explicit support. Blocks `eunit` test timing; eunit otherwise
  auto-loads cleanly.
- `tprof` (OTP 26+ profiler). Uses `erlang:trace_pattern/3`.
- **`peer` module substrate (partial -- v0.6-IN).** Gate items
  landed: `open_port/2` + `port_command/2` + `port_close/1` +
  `port_info/1,2` now dispatch through the interpreter to the
  scheduler's PortTable (`try_intercept_port`); `erlang:crc32/{1,2}` +
  `crc32_combine/3` implemented; `init:notify_when_started/1` returns
  `started`. Charlist path fixed in `term_to_string` (OTP's
  `os:find_executable` returns charlists). **Task #83 investigation
  (2026-06-06)** traced the exact call path through
  `peer.erl::init/1` -> `command_line/2` -> `exec(Options)` ->
  `open_port({spawn_executable, Exec}, [...])`. Stacked blockers found
  (all large; none are single-crate one-liners):
  1. **`hide` + `{env, Env}` options cause `badarg` in
     `dreamvm-port/src/ops.rs::parse_one_opt`** (the `_` arm fires).
     `peer.erl` always passes both in its `open_port` call. This is
     the first crash on the origin side. Fix: add `hide` as a no-op
     atom opt and `{env, [...]}` as a tuple opt that plumbs env vars
     to `std::process::Command::env`. `{stderr_to_stdout}` is also
     passed and needs the same treatment.
  2. **`progname` not synthesized in `configure_init_args`**
     (`dreamvm-cli/src/daemon_cmd.rs`). `peer.erl::exec/1` calls
     `init:get_argument(progname)` to find the executable to spawn as
     the peer child. DREAM never sets `progname` unless the operator
     passes `-progname` explicitly; `exec()` falls through to
     `default_erts()` which finds OTP's `erlexec`, not the DREAM
     binary. Fix: set `-progname <dream-binary-path>` in
     `configure_init_args` using `std::env::current_exe()`.
  3. **`-user peer` boot path not wired on the child side.** When
     DREAM is spawned as the peer child (argv contains `-user peer`),
     `user_sup.erl` checks `init:get_argument(user)` and calls
     `peer:start/0` as the user process. DREAM synthesizes `nouser`
     unconditionally in `init_get_argument_answer`, which shadows any
     `-user peer` coming through `erl_flags`. Fix: check `init_args`
     first in the `nouser` synthesis arm; let a real `-user` flag
     from the CLI win.
  4. **`net_kernel:longnames/0` not intercepted.** `peer.erl` calls
     `net_kernel:longnames()` to choose `-sname` vs `-name` for the
     child. DREAM has no intercept for this; falls through to the
     OTP `.beam` which tries to call the `net_kernel` gen_server
     (not running on a non-distributed DREAM node). Fix: add
     `net_kernel:longnames/0` intercept returning `false` (short names)
     when not distributed, or the real long-names flag when it is.
  5. **`prim_inet:async_accept/2` missing for TCP alternative
     connection path.** Only `prim_inet:open/{3,4}` stubs exist.
     The TCP path (`connection => Port`) requires `prim_inet:async_accept`
     to be implemented. (Standard_io path avoids this but requires a
     different connection scheme that doesn't work well with detached
     peers.)
  All five blockers must be resolved before `peer:start_link/1`
  succeeds end-to-end. None are single-crate; items 1-3 are
  tractable per-crate fixes; items 4-5 require deeper substrate work.
  Remaining pre-existing gaps:
  - `DOP_SPAWN_REQUEST`/`DOP_SPAWN_REPLY` for remote-spawn substrate
    (see `dreamvm-distribution.md` Deferred).
  - `port_connect/2` {Port, connected} message to old owner (connect
    succeeds but does not deliver the notification; v0.6-IN).
  - `rex` auto-start: `rpc:start_link` is in OTP's kernel supervisor
    child specs; starts automatically when the OTP kernel supervisor
    boots with distribution. DREAM's kernel boot may need to enable
    the distribution child set (see `kernel.erl::start_distribution`).
  - Full `peer:start/1` end-to-end test (child node spawns, connects
    back, `Node.list()` includes it) requires a full DREAM daemon boot
    with `-sname`. Blocked on `erl_distribution` / `net_kernel` boot
    path in DREAM's OTP-AC runner.
- `xmerl` auto-load verification (rebar3 hex.pm manifest
  parsing). Pure Erlang but uses binary pattern matching.
- `net_adm:ping/1` + `names/0,1` (gated on `rpc:call` from
  ERLY-OWNED cluster).
- ~~`gb_trees`, `gb_sets`, `digraph`, `digraph_utils`, `queue`,
  `filename`, `base64`, `uri_string`, `xmerl`, `sets` (OTP 24+)
  auto-load verification sweep. Surface any `bs_match` or
  unaligned-binary cliffs.~~ DONE (v0.6 stdlib autoload sweep).
  Results: `gb_trees`, `gb_sets`, `digraph`, `digraph_utils`,
  `queue`, `filename`, `base64`, `sets` -- all PASS. `graph`
  (OTP 29 immutable functional graph) -- PASS. `json` scalar
  encode/decode -- PASS. Gaps found:
  - `uri_string` -- FAIL: `lower_bs_match_commands` does not
    handle `{utf8, ...}` selector inside `bs_match`; see new
    entry below.
  - `json` map encode -- FAIL: map comprehension generator
    (`Key := Value <- Map`); see new entry below.
  - `xmerl` -- FAIL: `xmerl_scan` calls `file:get_cwd/0` which
    requires `file_server_2` (Chain F); defer until Chain F lands.
  Tests live in `crates/dreamvm-sched/tests/stdlib_autoload_smoke.rs`.
- ~~**`bs_match` `{utf8,...}` command selector.**~~ CLOSED.
  `BsMatchCommand::Utf8/Utf16/Utf32` variants added to the IR;
  `lower_bs_match_commands` arms added in `dreamvm-ir/src/lower.rs`;
  `run_command` arms added in
  `dreamvm-interp/src/dispatch/binary.rs`.
  Note: OTP 29.0.1 does NOT emit utf8/16/32 inside bs_match command
  lists -- the compiler emits standalone `bs_get_utf8/16/32` opcodes
  instead. The variants are present for forward-compat. The
  `uri_string_smoke` failure was actually caused by missing
  `erlang:split_binary/2` (also fixed; added to `stdlib.rs`).
- ~~**Map comprehension generator (`Key := Value <- Map`).**~~ CLOSED.
  `erts_internal:mc_iterator/1` + `mc_refill/1` ported to
  `dreamvm-bif-maps`; `json_map_roundtrip` now passes.
- `meck`, `proper`, `triq` verification once `apply_fun`
  trap+resume + `code:load_binary/3` + `function_exported/3`
  land.
- ~~`stdlib:json` (OTP 27+ pure-Erlang JSON). Should auto-load
  given UTF8 binary instructions are implemented.~~ CLOSED. Scalar
  encode/decode + map round-trip all pass (`json_smoke` +
  `json_map_roundtrip`). Non-ASCII `json:decode` uses `bs_match utf8`
  (see uri_string gap above) -- deferred.
- `stdlib:zstd` (OTP 28+ NIF-backed compression). No Rust impl
  in DREAM; would undef on any call.
- ~~`stdlib:graph` (new OTP 29 module per source walk).~~ DONE (v0.6
  stdlib sweep): `graph:new/0`, `add_vertex/2`, `add_edge/4`,
  `vertices/1` pass. Immutable functional style (no ETS).
- ~~`kernel:trace` (OTP 27+ session-scoped trace API).~~ CLOSED. See
  knock-on OTP-29.0.1 section above. `kernel_trace_session_smoke`
  passes end-to-end.
- `kernel:erl_debugger` (OTP 28+ process debugger). Gated on
  `erts_internal:breakpoint/4` BIFs above.
- `kernel:seq_trace` -- auto-loads but immediately undefs on
  `erlang:seq_trace/2` (added above).
- `kernel:erts_debug` -- auto-loads but mostly undefs (`flat_
  size`, `size` already in backlog; remaining surface unaudited).
- `dets:*` standalone BIF surface -- distinct from `:mnesia`.
  Many OTP apps use `dets` for lightweight persistent storage.
  Erly has `erly-dets`. Dependency: file write path.
- `os_mon` application (`cpu_sup`, `memsup`, `disksup`).
  `:telemetry_poller`'s default `vm_measurements()` calls
  `memsup:get_system_memory_data/0` + `cpu_sup:avg1/0`. Without
  `:os_mon`, Prometheus VM metrics are missing/crash.
  Dependency: `open_port({spawn_executable, ...})` + erlang:memory.
- `ets:tab2file/2` + `ets:file2tab/1` -- standard ETS persistence.
  Used by `:cover`, dialyzer PLT, operator warm-cache scripts.
- `persistent_term:get/0` (arity-0; list all keys). Missing form.
- `persistent_term:put_new/2` (OTP 28.4+).
- `code:load_abs/1` -- path-based loader. eunit blocker (test
  fixtures specifying file path).
- `code:delete/1` -- complement to `code:purge/1`; current ->
  old slot move without process kill. Used by meck/mox before
  reload. Required by `{remove, ...}` relup instruction.
- `code:replace_path/2` -- updates code path during relup
  `point_of_no_return`.
- OTP 27+ native coverage BIFs: `code:coverage_support/0`,
  `code:get_coverage_mode/{0,1}`, `code:get_coverage/2`,
  `code:reset_coverage/1`, `code:set_coverage_mode/1`. Minimum:
  `coverage_support/0` returns `false` so `cover.erl` falls back
  to form-patch path without crashing.
- `prim_file:sendfile/8` -- zero-copy file-to-socket. Used by
  `file:sendfile/{2-5}` which Bandit + Cowboy use for static files.
- `prim_file:copy/3` -- in-kernel file copy. Used by
  `file:copy/{2,3}`.
- `compile:forms/2` auto-load chain -- gates `meck` (mock
  generation) and `cover` form-patch fallback. Compiler is pure
  Erlang; blockers are bit-binary repr + HAMT maps + ~30
  compiler module auto-load chain.
- `beam_lib:chunks/2` streaming-file-I/O dep -- cover form-patch
  needs `beam_lib:chunks` which needs streaming file reads.

## Network / TLS

Closed in v0.6 Network/TLS surface batch:
- `ssl:connect/{3,4}` client-side TLS -- landed; `{verify, verify_none}` +
  `{verify, verify_peer}` + `{cacertfile}` + SNI + ALPN options; see
  `docs/crates/dreamvm-bif-ssl.md` v0.6 section.
- `ssl:setopts/2`, `inet:setopts/2` real kernel socket options -- landed;
  `nodelay` / `keepalive` / `recbuf` / `sndbuf` applied via `socket2::SockRef`.
- `ssl:getopts/2`, `inet:getopts/2` real socket state read -- landed; same
  options returned from kernel via `getsockopt`.
- `ssl:cipher_suites/2,3` + `ssl:filter_cipher_suites/2` -- landed; rustls
  ring provider cipher suite list as OTP `erl_cipher_suite()` maps.
- `ssl:connection_information/1,2` -- landed; protocol, cipher suite, peer cert,
  session_id.

Closed in this batch:
- **`resolve_port` via `/etc/services` parsing** -- CLOSED. Replaced the
  static 10-name table with `/etc/services` parsing (parse on first call,
  cache in `OnceLock<HashMap>`). Falls back to a built-in table on containers
  without the file. Case-insensitive matching. 6 new unit tests. Located in
  `crates/dreamvm-bif-inet/src/tcp.rs` `build_services_table` /
  `parse_services_line`.
- **Active mode owner-check** -- CLOSED. Added the dead-owner skip guard to
  `deliver_async_io_messages` in `dreamvm-sched/src/lib.rs`: socket deliveries
  whose controlling process has already exited are dropped (not delivered).
  The socket itself is already closed by `close_owned_sockets_for_owner` on
  the process-exit path; the delivery guard prevents a spurious delivery into
  a dead process's phantom mailbox slot. Matches the ports loop which had the
  same guard.

Declined (out-of-domain or already correct):
- **`prim_inet:open/{3,4}` real implementation** -- DECLINED. The stub
  returning `{error, eafnosupport}` IS the correct permanent behavior. OTP's
  `prim_inet:open/6` calls `erlang:open_port({spawn_driver, Driver}, _)` --
  a port-driver primitive DREAM does not implement and has no path to
  implement as a native BIF. All actual socket creation in DREAM bypasses
  `prim_inet:open` entirely via native BIFs (`gen_tcp:listen`,
  `gen_tcp:connect`, `gen_udp:open`). No DREAM consumer ever calls
  `prim_inet:open` directly. The stub lets `inet_config:set_hostname/0`
  fall through to "nohost" at boot, which is correct. A real implementation
  would require the port-driver host (a distinct and much larger piece of
  infrastructure); there is no incremental "real `prim_inet:open`" that is
  not a full port-driver host. See `crates/dreamvm-bif-inet/src/dispatch.rs`
  module-level comment.

Still open:
- Mutual TLS (client certificate verification on the server side). Per
  `docs/crates/dreamvm-bif-ssl.md` Deferred section.
- `ssl:getstat/{1,2}` real counters -- **CLOSED (v0.6)**.  Atomic
  `recv_oct/cnt/max` and `send_oct/cnt/max` counters added to
  `TlsSocketState`; incremented on every `tls_socket_send`, `tls_socket_recv`,
  and active-mode reader read. `getstat/1,2` now returns real values; `recv_avg`
  and `send_avg` derived; `recv_dvi` and `send_pend` remain 0 (no deeper stats
  model warranted).
- `ssl:controlling_process/2` mailbox flush + active-message re-delivery --
  **CLOSED (v0.6, partial)**.  Full OTP-faithful mailbox flush
  (`tcp_sync_input` equivalent) is implemented in
  `bif_controlling_process_2_proc_inner` and exposed via
  `ssl::PROCESS_BIF_REGISTRY`. Wiring the interpreter to dispatch through
  `ssl::PROCESS_BIF_REGISTRY` (the same way it dispatches
  `dreamvm_bif_erlang::PROCESS_BIF_REGISTRY`) is the remaining cross-crate
  step; until then the regular BIF path (ownership + delivery-registry
  re-target only) is used. See `docs/crates/dreamvm-bif-ssl.md`.
- `inet:controlling_process/2` BEAM-faithful semantics (partial): ownership
  transfer is implemented; caller-pid check (`{error, not_owner}`) and
  mailbox flush (`tcp_sync_input`) require caller-pid threading into the BIF
  dispatch surface -- a cross-cutting change touching every BIF crate's
  `BifFn` type. Deferred until the BIF dispatch surface is extended. Per
  `docs/crates/dreamvm-bif-inet.md` deferred section.
- `gen_udp:*` -- **LANDED (v0.6)**. `open/1,2`, `close/1`, `send/3,4`,
  `recv/2,3`, `controlling_process/2` implemented in `udp.rs`. Active mode
  delivers `{udp, S, IP, Port, Data}` via `SocketKind::Udp`. Multicast
  options (`add_membership`, `drop_membership`, `multicast_ttl`,
  `multicast_loop`) landed; `multicast_if` accept-and-ignored (tokio 1.x
  gap). `inet:gethostbyname/1,2` landed via `tokio::net::lookup_host`.
  - **#if-1 CLOSED**: `getopts`/`port`/`sockname` UDP dispatch extended --
    `bif_getopts_2`, `bif_port_1`, `bif_sockname_1` in `tcp.rs` now check
    `UDP_TABLE` via `try_udp_local_addr`/`try_udp_active_mode` pub(crate)
    helpers in `udp.rs`. All three BIFs return correct values for UDP sockets.
  - **#if-2 CLOSED**: `inet:gethostbyname` caching -- 30-second in-process
    LRU cache (`OnceLock<Mutex<HashMap<String, DnsCacheEntry>>>`) in `udp.rs`.
    Successful lookups cached; negative results not cached. Cache hit/miss
    semantics tested.
  - **#if-3 CLOSED**: `multicast_if` real implementation via
    `socket2::SockRef::set_multicast_if_v4`. IPv4 outbound interface set;
    IPv6 returns `{error, einval}` (no interface index from tuple address form).
  - **#if-4 CLOSED**: UDP owner-EOL sweep wired in `dreamvm-sched/src/lib.rs`
    `close_owned_ports`. `close_owned_udp_for_owner` now called alongside
    `close_owned_sockets_for_owner` on process exit.
  See `docs/crates/dreamvm-bif-inet.md` *Deferred / known gaps* (updated).
- TLS session resumption (correctness-acceptable today, perf
  CONTINGENT).
- `ssl:filter_cipher_suites/2` with non-empty filter closures (passthrough
  is correct for `[]` filters; non-empty filters not yet applied).
- SNI server-side dispatch (`{sni_hosts, ...}` / `{sni_fun, F}` in
  `ssl:listen/2`) -- **CLOSED (v0.6, partial)**. `{sni_hosts, [{Name, Opts}]}`
  is implemented via rustls `ResolvesServerCertUsingSni`. `{sni_fun, F}` is
  accepted and ignored (calling an Erlang fun from a rustls handshake callback
  requires crossing the tokio/Erlang scheduler boundary -- deferred). See
  `docs/crates/dreamvm-bif-ssl.md`.
- OCSP stapling.
- Mutual TLS client cert on the client side in `ssl:connect/3,4`.

## Crypto

- **CLOSED (v0.6 chunk 3).** `crypto:public_encrypt/4`, `crypto:private_decrypt/4`.
  RSA PKCS1v1.5 + OAEP-SHA256; key format `[E, N]` / `[E, N, D]`. Backend: `rsa` 0.9.
- **CLOSED (v0.6 chunk 3).** `crypto:sign/4`, `crypto:verify/5` (RSA PKCS1v1.5
  and ECDSA secp256r1+sha256 / secp384r1+sha384). DER-encoded signatures. Backend:
  `rsa` 0.9, `p256` 0.13, `p384` 0.13.
- **CLOSED (v0.6 chunk 3).** `crypto:mod_pow/3`. Backend: `num-bigint::BigUint::modpow`.
- **CLOSED (#sf-1, #sf-4).** `crypto:hash(md4, Bin)` and `crypto:supports(hashes)`
  md4 advertisement. md4 crate (RustCrypto digest-0.10; RFC 1320) wired into
  bif_hash_2 and supports.rs hash_atoms(). Tests: RFC 1320 Section A.5 vectors
  for empty string and "abc".
- **CLOSED (v0.6 chunk 1, partial).** `crypto:hash` blake2b / blake2s: both wired
  (blake2b = 64 bytes, blake2s = 32 bytes).
- **CLOSED (v0.6 chunk 1).** `crypto:mac` cmac (AES-CMAC, RFC 4493) and poly1305
  (RFC 8439). Both wired. Backend: `cmac` 0.7, `poly1305` 0.9.
- **CLOSED (v0.6 chunk 1).** `crypto:hash_init/update/final_xof` streaming XOF
  for shake128/shake256; `crypto:hash_final_xof/2` finalization. `hash_init/1` now
  accepts shake128/shake256. Copy-on-update semantics documented as known deviation.
- **CLOSED (v0.6 chunk 2).** AES-GCM: `crypto_one_time_aead/{6,7}` for aes_128/192/256_gcm
  + chacha20_poly1305. PBKDF2: `crypto:pbkdf2_hmac/5` (landed pre-sweep).
- **CLOSED (#cr-1).** `crypto:supports/*` advertised = backed. Removed `dh` from
  `public_keys` (unbacked; TLS 1.3 gate needs only `ecdh`). `ecdh`, `x25519`, and
  `rsa_pkcs1_pss_padding` remain: these are TLS-discovery atoms satisfied by the
  rustls backend in `dreamvm-bif-ssl`; the TLS handshake runs in rustls, not OTP's
  crypto BIFs. No code path that DREAM actually executes calls `crypto:generate_key/2`
  or `crypto:compute_key/2`. Documented in `supports.rs` comment and scope doc.
- Proportional reduction cost (large hash inputs). v0.6-CONTINGENT: land if perf
  bar measurement shows crypto hash is a bottleneck. See `performance-bar.md`.
- **CLOSED (#pk-1, #pk-2, #pk-3).** `:public_key` essential surface
  for JWT validation, hex.pm cert pinning, Phoenix mutual-auth:
  `public_key:pem_decode/1`, `public_key:pem_entry_decode/1,2`,
  `public_key:der_decode/2` (Certificate/RSAPublicKey/RSAPrivateKey/
  SubjectPublicKeyInfo/ECPrivateKey), `public_key:verify/4`.
  Native Rust BIFs in `dreamvm-bif-crypto/src/pki.rs`. Backends:
  `rustls-pemfile` (PEM), `x509-parser` (cert DER), `rsa` (PKCS#1 keys),
  hand-coded minimal DER parser (SEC1 ECPrivateKey). Returns OTP record
  shapes matching `public_key.hrl` + `OTP-PKIX.asn1`. 8 unit tests.
  Deferred: PKCS#7/PKCS#8/OCSP/CRL/chain-validation (no current consumer);
  encrypted PEM entries (no current consumer).
  Scope doc: `docs/crates/dreamvm-bif-crypto.md`.

## File I/O

- **CLOSED (v0.6 Chain F).** Write side of `prim_file`: `write_file`,
  `delete`, `rename`, `make_dir`, open-for-write modes. All BIF wrappers
  wired and tested (43 tests). Landed in the Chain F prim_file write-side
  + file:* intercept commit.
- **CLOSED (v0.6 Chain F).** Streaming `file:open` / `write` / `close`
  via `prim_file:open/2`, `prim_file:write/2`, `prim_file:close/1`.
  `#file_descriptor{module=prim_file}` resource handle. Streaming read
  (`prim_file:read/{2,3}`) still deferred -- no current consumer.
- **CLOSED (v0.6 Chain F).** `file:native_name_encoding/0` real OS
  detection. Probes `LC_ALL`, `LC_CTYPE`, `LANG` for "UTF-8", matching
  OTP `PRIMITIVE_UTF8_CHECK` in `erl_sys_common_misc.c`. Returns `latin1`
  on explicitly Latin-1 locales; defaults to `utf8` otherwise (modern
  Linux/macOS). `OnceLock` -- detected once on first call.
- **CLOSED (v0.6 Chain F).** `file:read_file_info/{1,2}` proper
  `#file_info{}` -- all 14 fields populated via `std::os::unix::fs::MetadataExt`
  (size, type, access, atime, mtime, ctime, mode, links, major_device,
  minor_device, inode, uid, gid). Time format selectable via `{time,
  posix|local|universal}`. `minor_device` is 0 for non-device files
  (only meaningful for char/block device nodes per `file.hrl`).
- **CLOSED (v0.6 Chain F).** `prim_file:make_link/2` -- real
  `std::fs::hard_link`. `prim_file:make_symlink/2` -- real
  `std::os::unix::fs::symlink` (Unix-only; `{error, enotsup}` on
  non-Unix). `prim_file:read_link/1` -- real `std::fs::read_link`,
  `{error, einval}` for non-symlinks. `prim_file:read_link_all/1` --
  same but returns binary for non-UTF-8 targets.
- **CLOSED (v0.6 Chain F).** `prim_file:rename/2` -- real
  `std::fs::rename`. POSIX atomic-on-same-fs semantics.
- `file_server_2` registered process. Deferred to Chain A (needs OTP AC
  boot to spawn `file_server.beam` as a registered process).
- Async file I/O off scheduler thread (currently blocks). Deferred --
  no scheduler-blocking issue surfaced at current scale; trigger:
  profiler shows file I/O blocking a scheduler thread.
- `prim_file:read/{2,3}`, `position/2`, `truncate/1`, `pread/{2,3}`,
  `pwrite/{2,3}`, `sync/1`, `datasync/1`. Register on demand.

## Code loading

- **`on_load` hook actual execution. RESOLVED (v0.6 G1).**
  `Scheduler::run_on_load_for_module` spawns a BEAM process to run the
  on_load function before making the module visible; on `ok` the module
  is committed, on non-ok `PurgerState::finish_after_on_load` rolls it
  back. `erlang:finish_after_on_load/2` BIF is now wired. Real `.beam`
  test fixtures (`on_load_ok`, `on_load_fail`) prove both paths.
  Modules that use `on_load` for state init (`crypto`, `re`,
  `persistent_term`-writers, etc.) will now initialize correctly.
- ~~`code:purge/1`, `code:soft_purge/1`, `code:is_loaded/1`,
  `code:load_binary/3`, `code:atomic_load/1` BIFs.~~ CLOSED (v0.6
  sweep + cs-2/cs-3 pass). `purge/1`, `soft_purge/1`, `load_binary/3`,
  `atomic_load/1` landed in the v0.6 sweep. `is_loaded/1` now returns the
  OTP-faithful `{file, AbsPath}` shape (was `{file, ModuleNameCharlist}`);
  `source_path` tracking added to `ModuleEntry`.
- ~~Two-version code registry (curr/old generations) for hot reload.~~ CLOSED
  (v0.6 sweep). `ModuleEntry` has `curr` + `old` slots; `load_module` promotes
  `curr -> old` on reload; `purge/1`/`soft_purge/1` wired to
  `PurgerState`; `rollback_to_old` for cluster-reload reverse 2PC. 65+ unit
  tests + oracle green.
- ~~`.beam` archive (`.ez`) loading.~~ CLOSED (cs-1). `ez_archive` module +
  `CodePath::read_module_bytes` handle direct `.ez` code-path entries and
  OTP-style virtual paths (`/path/app-1.0.ez/app-1.0/ebin`). Three integration
  tests (direct `.ez`, virtual subpath, `ensure_loaded` end-to-end) all green.
  zip = 0.6 (deflate-only) added to workspace.
- `.boot` `$ROOT` / `$<Var>` placeholder resolution. ERLY-OWNED
  on the `erly-boot-script` side; DREAM consumes.
- Full `.boot` instruction set coverage (mnesia + others
  currently fail).
- Cover-compiled module support.
- Module-table cache + concurrent registry safety.
- `code:root_dir/0` BIF (widely called by rebar3, mix, dialyzer,
  `ct_run`; currently absent).
- `OTP_VERSION` file at install root for release tooling
  (`mix`, `kerl`, `mise`, `asdf` read it).
- `erlang:load_nif/2` honest result already covered above; add
  `erlang:make_fun/3`, `erlang:fun_info/2` both landed; `fun_to_list/1`
  landed (Phase 8 sweep). `fun_info/2` `new_uniq` key now returns the
  real 16-byte module MD5 (from `DreamModule::metadata.md5`). CLOSED.

## ETS

- ~~Match-spec `{is_function, E, N}` arity-2 form.~~ LANDED (v0.6 guard buildout).
- ~~Match-spec `is_map` / `is_map_key` / `map_size` guards.~~ LANDED (is_map
  and map_size were already present; is_map_key added in v0.6 guard buildout).
- ~~Match-spec `element/2` in guards, `orelse` / `andalso`.~~ LANDED (already
  present; confirmed in v0.6 guard buildout).
- ~~Match-spec arithmetic guards (`+/2`).~~ LANDED (already present; confirmed
  in v0.6 guard buildout).
- ~~`eval_expr` error model: fail-clause vs nil-substitute.~~ LANDED (v0.6 guard
  buildout: `eval_expr` returns `Option<Term>`, `eval_guard` returns
  `Option<bool>`; guard-fail propagates correctly).
- ~~`eval_guard` returning real `Option<bool>`.~~ LANDED (v0.6 guard buildout).
- **`Expr::Var(n)` still returns `Nil` for unbound `$N`** (OTP would fail the
  guard clause). Low-priority; no known match-spec emits unbound `$N` in
  guard position. v0.6-IN when a consumer triggers it.
- ~~`read_concurrency` / `write_concurrency` flags accepted, stored, and read
  back via `ets:info/2`.~~ CLOSED (#ep-1): 8 unit tests; `auto` normalised;
  `setopts` round-trip verified.  Real CATree sharding is v0.6-CONTINGENT
  (see dreamvm-ets.md Deferred).
- `ets:select_count/2`, `rename/2`, `setopts/2`, `safe_fixtable/2`,
  `take/2`, `match_spec_run/2`, `match_spec_compile/1`,
  `repair_continuation/2` (missing BIFs).
- ~~`decentralized_counters` accepted and stored.~~ CLOSED (#ep-2): flag
  parsed, stored in `TableOptions`, returned by `ets:info/2`; 3 unit tests.
  Structural sharded counters deferred to v0.7 (multi-scheduler substrate).
  See dreamvm-ets.md Deferred.

## Application / OTP

- **OTP `application_controller` proper boot (Chain A remainder).**
  Infrastructure landed (fixtures, 5 tests un-ignored). Remaining:
  replace Rust-AC intercept with real OTP `application_controller.beam`
  gen_server started via `kernelProcess` in the boot sequence.
- **`erlang:disconnect_node/1`** -- operator basics; used by
  `net_adm:disconnect_node/1` + production cluster scripts.
  Currently absent.
- ~~**`erlang:set_node_flag/2`** + cluster-ops node flags~~
  ~~(`{hidden, true}`, `{listen, false}`). Used by build tools that~~
  ~~attach as hidden nodes (rebar3 ct, ExUnit distributed).~~
  CLOSED (#nf-1): `erlang:set_node_flag/2` + `erlang:get_node_flag/1`
  implemented as DREAM extensions (`hidden`, `listen` flags). Flag changes
  queue to daemon via `drain_node_flag_changes`; daemon applies
  `DreamNode::with_visibility_mut` / `stop_listening`. Note: these BIFs
  are NOT present in OTP 29 -- the OTP-canonical path is `net_kernel:start/2`
  options. DREAM provides them as tooling-compat extensions with documented
  deviation.
  `erlang:nodes/{0,1,2}` CLOSED (#nf-2): `visible`, `hidden`, `connected`,
  `this`, `known` all implemented via a BIF-layer node pool snapshot pushed
  by the daemon after each `poll_all` cycle (~50ms eventual consistency).
  `DreamNode::nodes_hidden()` added. `nodes/2` extended to enumerate peers
  with `node_type => visible | hidden` and placeholder `connection_id => 0`.
  `nodes/2 connection_id real tracking` CLOSED (#cc-2): `PooledPeer`
  carries a `connection_id: u64` field assigned from a VM-global atomic
  counter (`NEXT_CONNECTION_ID`) on each `fold_peer` call. Exposed via
  `DreamNode::nodes_with_ids()` / `nodes_hidden_with_ids()`; daemon pushes
  real IDs in `update_node_pool`; `bif_nodes_2` now returns the actual counter
  instead of placeholder 0. Matches OTP `erts_find_or_insert_dist_entry` counter
  semantics. `dreamvm-node` + `dreamvm-bif-erlang` + `dreamvm-cli` daemon path.
- **`global` module BIFs** (#93 investigation complete): `global:register_name/{2,3}`,
  `unregister_name/1`, `re_register_name/{2,3}`, `whereis_name/1`,
  `send/2`, `sync/0`, `notify_all_name/3`. Verified: these are NOT
  ERTS BIFs -- they are pure-Erlang functions in `global.erl` that
  call `gen_server:call(global_name_server, ...)`. They auto-load and
  run through the interpreter unchanged. `global.beam` (OTP 29.0.1)
  loads and lowers to IR cleanly (`global_beam_loads_and_lowers_to_ir`
  test green). The `erlang:monitor/3` `[priority]` bare-atom option gap
  found and FIXED in this commit (was rejecting `badarg`; `global:insert_lock/4`
  uses it). Remaining blockers for full single-node smoke: (a) logger ETS
  not initialized in isolated harness -- `proc_lib:crash_report` crashes
  before a real init/1 error can propagate; (b) Chain A AC proper boot
  needed for auto-start through kernel supervisor. Multi-node gaps:
  `erlang:monitor_node/3` (`[allow_passive_connect]`) absent, and
  `erlang:system_info(creation)` missing from `system_info_value` (both
  backlogged separately; not single-node blockers). `erly-global*` crates
  are for *external clients* over dist, not global itself. This entry
  resolves fully once Chain A lands + logger harness is initialized.
- **`global_group` module BIFs**: cluster partitioning. Same
  status as `global` -- pure Erlang, auto-loads, depends on kernel
  being started via Chain A.
- **`release_handler` / `relup` / `appup` / rolling upgrade.**
  ERLY-OWNED scaffolding (`erly-release`).
- **Distributed applications** (failover / takeover).
- **`shutdown_func` / `shutdown_timeout`** kernel env hooks.
- **Live config reload** (`application:config_change/3`).
- **`sys.config` includes** (`{config, "other.config"}` chaining).
- **`code_change/3`** callback invocation in hot reload.
- **`sys` module surface**: `sys:get_state`, `replace_state`,
  `get_status`, `format_status`. OTP introspection tooling
  depends on this. **VERIFIED (#obs-2)**: `sys.beam` auto-loads cleanly
  in DREAM (confirmed by G3 code_change tests which use `sys:suspend/1`,
  `sys:change_code/4`, `sys:resume/1`). `sys:get_status/1` sends
  `{system, From, get_status}` to the target gen_server; DREAM routes this
  through the standard gen_server system-message callback path with no
  DREAM-side BIF work needed. `sys:get_state` / `replace_state` /
  `format_status` are the same pure-Erlang `{system, ...}` dispatch path.
  No blocking BIF gap was found; these work out of the box when `sys.beam`
  is on the code path. Remaining gap: `format_status/1` produces a default
  shape but any `format_status/2` callback in the server module fires through
  the standard gen_server hook -- BEAM-compat.
- **`init:stop/{0,1}` intercept -- CLOSED.** `dispatch_init` now
  handles `stop/0` (exit 0), `stop/1` (integer N -> exit N,
  non-integer falls through to `init.beam`). The `ProcessBifCtx`
  `halt_request` slot propagates the code; `Scheduler::run_one`
  surfaces `RunResult::HaltRequested(i32)`; the daemon exits with the
  correct OS code. See `docs/crates/dreamvm-cli.md`.
- **`init:reboot/0` intercept -- CLOSED.** `dispatch_init` handles
  `reboot/0` via the `-1` sentinel; the daemon exits with code 1 so
  heart/systemd restarts the node. See `docs/crates/dreamvm-cli.md`.
- **Non-zero exit code on `NodeTerminated` -- CLOSED.** Application
  crash (`NodeTerminated`) -> daemon exits 1; `HaltRequested(0)` ->
  exits 0; `HaltRequested(N)` -> exits N.
- **`-shutdown_time N` flag -- PARTIAL (accepted + logged; full
  teardown-deadline enforcement deferred).** `--shutdown-time MS`
  CLI flag is parsed and stored; the daemon logs it but does not yet
  enforce a timeout on the teardown drain. Engineering reason: full
  enforcement requires a teardown drain loop wrapper with a timer; the
  current `HaltRequested` path exits immediately after the intercept
  returns. Track as a follow-on v0.6 chunk.
- **`mix release` embedded mode** -- the `embedded` load mode
  flag conflicts with DREAM's lazy-load model; the boot script
  executor needs `embedded` support so `bin/<app> start`
  scripts work unmodified.
- **Multiple `-config` / `--sys-config` stacking** -- OTP allows
  repeated `-config path` flags; DREAM's `--sys-config` is a
  single `Option<PathBuf>`. Release scripts stack base + overlay.
- **`sys.config` `{config, "other.config"}` include chaining**
  -- documented as deferred; promote to v0.6-IN.
- **Release-directory auto-discovery** -- when running from a
  standard OTP release layout, auto-discover
  `releases/<vsn>/sys.config` + `vm.args` from the release root.
- **`RELEASE_DISTRIBUTION` env var -- CLOSED.** `EnvOverrides` reads
  it; `none` forces non-distributed mode; `name`/`sname` preserve
  the node name. Forwarded as `init_args` for readback.
- **`RELEASE_VSN`, `RELEASE_ROOT`, `RELEASE_TMP`, `RELEASE_PROG`,
  `RELEASE_COMMAND` env var forwarding -- CLOSED.** All forwarded as
  `-release_<key>` init_args flags so `init:get_argument/1` returns
  the correct value. `RELEASE_NODE` also forwarded.
- **`ERL_CRASH_DUMP` env var -- CLOSED.** `EnvOverrides.erl_crash_dump`
  read at startup; overrides `dream.toml [crashdump] path` at the
  environment rung.
- **`ERL_EPMD_ADDRESS` / `ERL_EPMD_PORT` env var reading -- CLOSED.**
  Composed into a `host:port` string and applied as the EPMD address
  override at the environment rung (above dream.toml, below CLI).
- **`ERL_DIST_PORT` support -- PARTIAL (port applied; full EPMD-bypass
  deferred).** `ERL_DIST_PORT` is read and the port is used for the
  dist listener (taking precedence over `--listen-port` and
  `port_range`). Full bypass (skip EPMD registration per OTP 23+
  `-start_epmd false`) requires a `DreamNode::listen_without_epmd`
  path; EPMD registration is still attempted in v0.6. Partial
  implementation is useful for container deployments that have EPMD.
- **Panic hook installation -- CLOSED (v0.6).** `std::panic::set_hook`
  installed in `daemon run_inner`. Writes a CBOR crashdump (ring buffer
  only; process/ETS tables not safely accessible from panic hook) and
  emits the panic message to stderr before abort.
- **SIGUSR1 handler -- CLOSED (v0.6, partial).** tokio signal task
  installed after OTP boot. Writes a CBOR crashdump (ring buffer only)
  without stopping the VM. Full process/ETS snapshot deferred pending
  a cross-thread park-snapshot-resume mechanism; documented in
  `daemon_cmd.rs`. OTP reference: `erts/emulator/sys/unix/sys.c`.
- **SIGUSR2 / `heart` protocol -- CLOSED (noop, v0.6).** tokio signal
  task logs SIGUSR2 and ignores it. TODO in handler comment tracks the
  heart protocol implementation. A noop is the correct interim posture:
  SIGUSR2 default (`SIG_DFL`) terminates the process; a logged noop
  survives a stray SIGUSR2 from a misconfigured heart binary.

## Port

- **CLOSED: Port stdin `block_on` removal** -- trap_io / BifReturn::Trap
  already in place; no block_on in hot path.
- **CLOSED: Port owner-exit auto-close** -- close_owned_ports wired in
  scheduler since v0.4.
- **CLOSED: `port_info/1` `connected` key** -- owner stored as ErlPid;
  {connected, Pid} now in port_info/1 and port_info/2.
- **CLOSED: `{packet, N}` framing** -- PacketMode (Raw/N1/N2/N4/Line)
  in PortConfig; applied by stdout reader task.
- **CLOSED: `{connect, Pid}` ownership transfer** -- port_connect/2
  implemented; BIF registry updated.
- **CLOSED: `open_port({spawn, Cmd})` shell-splitting** -- {spawn, Cmd}
  uses /bin/sh -c; {args, [...]} with spawn raises badarg.
- **CLOSED: `open_port({spawn_executable, Path}, [{args, [Arg]}])`** --
  already worked since v0.3; confirmed in test coverage.
- **CLOSED: Port BIF interpreter dispatch** -- `open_port/2`,
  `port_command/2`, `port_close/1`, `port_connect/2`, `port_info/1,2`
  now route through `try_intercept_port` in the interp dispatch loop.
  `ProcessBifCtx::port_table` carries `&mut PortTable` from the scheduler.
  Charlist path in `term_to_string` fixed (OTP's `os:find_executable`
  returns charlists; previously returned badarg). Smoke tests in
  `dreamvm-sched/tests/port_bif_wiring.rs`.
- **OPEN: `port_connect/2` {Port, connected} delivery** -- `port_connect`
  succeeds and transfers ownership; the `{Port, connected}` notification
  is not delivered. **OTP-faithful semantics (verified)**: the BIF
  `port_connect/2` does NOT send any message; the bang-op path
  `Port ! {Owner, {connect, NewOwner}}` sends `{Port, connected}` to the
  OLD owner (the original `Owner` who issued the connect). A prior
  attempted impl (#97 / commit 3d8f9b0, not merged) diverged by
  delivering to the new owner; declined for BEAM-compat. v0.6-IN; no
  current test consumer.
- **OPEN: `{Port, eof}` exit-signal delivery** -- **OTP-faithful semantics
  (verified)**: by default, port close sends a port-exit signal to the
  owner. The `eof` open_port option REPLACES that exit with a `{Port, eof}`
  message instead. A prior attempted impl (#97 / commit 3d8f9b0, not
  merged) INVERTED the semantics (eof option suppressed the message);
  declined for BEAM-compat. The default exit-signal path requires
  Signal::PortExit in the process signal infrastructure; substrate gap;
  deferred until signal model lands.
- **DEFERRED: `{fd, In, Out}` open_port mode** -- OTP-internal; no v0.6
  consumer. Engineering reason: would require the host process to pass raw
  FDs across the Rust/OS boundary; no forcing function yet.

## pg (Phoenix.PubSub / Phoenix.Tracker substrate)

- ~~`pg:monitor_scope/1` + `pg:monitor/2` caller-pid sentinel.~~
  CLOSED: real caller pid threaded through `dispatch(id, args, caller_pid)`;
  `subscriber_map` tracks Ref->pid; `cleanup_dead_subscriber` sweeps on
  process exit (mirrors OTP data_publisher.erl line 261). 4 cleanup tests.
  Interpreter wiring (Signal::Down -> cleanup) deferred pending scheduler
  context slot.
- ~~pg `data_publisher` (OTP-29) vs legacy `sync` (OTP 23-28) wire
  compat decision.~~ CLOSED: erly-pg-host-core already implements both
  V0 (OTP 23-28 sync/join/leave) and V1 (OTP 29 discover/local_data/update)
  with per-peer version negotiation. No DREAM-side work needed. DREAM's
  pg.beam IS the OTP-29 data_publisher implementation; erly-pg-host-core
  speaks the same wire.
- pg dist-acceptor-wire oracle (not in current Z3 set).

## Compat-binary tree (NEW)

The binaries a BEAM developer reaches for. Elixir and Gleam
compose on `erl`, so the work mostly collapses to faithful `erl`
+ an `erlc` decision + packaging.

- ~~**`erl` argv[0]-aware OTP-compat dispatch**~~ CLOSED (#erl-1).
  `is_otp_shim_invocation()` in `main.rs` detects invocation as `erl`,
  `iex`, `elixir`, or `mix` (via argv[0] basename) and routes to
  `daemon_cmd::run_as_erl(erl_flags)`, bypassing clap.  The full argv
  after argv[0] is fed into `DaemonArgs::erl_flags`, which the existing
  `erl_flags_to_vm_args_text` + `run_erl_shim_flags` machinery already
  handles.  Both Gleam forms (`+B -noshell -boot ... -run escript start`
  and `-pa ... -eval ... -noshell`) route correctly.  Remaining gaps
  (full `-eval` dispatch, `-boot` script executor) are the pre-existing
  deferred items in `dreamvm-cli.md`; the dispatch itself is wired.

- **`erl` (remaining gaps)** -- `-boot`, `+K`, `+M*` flags; nested
  `-args_file` chaining (landed for daemon; not exposed on the bare-erl
  path yet); `.erlang` startup file; `-eval` full dispatch (Chain C
  second half).
- ~~**`erlc`**~~ CLOSED (#me-2). Decision: SHIM system erlc.
  `bin/erlc` in the install tree is a symlink to system erlc
  (created by `cargo xtask install`).  `tools/erlc_shim.sh` is an
  opt-in diagnostic replacement with fallback search + remediation
  message when OTP is absent.  Embed-OTP-compiler deferred to v0.7+.
  Rationale in `docs/crates/dreamvm-cli.md` "erlc and epmd stance".
- **`epmd`** -- erly has `erly-epmd-tokio` (client); decision on
  shipping our own daemon vs piggybacking on system epmd.
- **`heart`** -- heartbeat auto-restart binary.
- **`run_erl`** + **`to_erl`** -- detached console + attach.
- **`erl_call`** -- RPC CLI.
- ~~**`iex` symlink shim**~~ CLOSED (#erl-2). `bin/iex` -> `dreamvm-cli`
  symlink lands in the workspace `bin/` directory alongside `bin/erl`.
  The argv[0]-aware dispatch (#erl-1) routes `iex` invocations through
  the same OTP-compat path.  Elixir release bundle + FHS install are
  follow-on work (the symlink wiring and routing are the load-bearing
  pieces; full Elixir boot requires `-s elixir start_iex` dispatch and
  the `elixir.beam` / `eex.beam` / `mix.beam` modules being loadable
  on the code path -- pre-existing deferred items in the BIF surface
  and compat-binary tree).
- **`gleam`** -- Gleam build tool runs against any BEAM; ensure
  works.
- **`dialyzer`** + **`typer`** -- separate scoping pass; large.
- **`ct_run`** -- common_test framework runner; separate scoping.
- FHS layout decision (where DREAM installs so `which erl`
  resolves).
- asdf / mise / kerl plugin so version-managers work.
- **`~/.erlang.cookie` auto-read** -- when no cookie is
  configured via CLI/env/`dream.toml`, fall back to
  `erly-cookie::read_default()` + `ensure_default()`. Currently
  DREAM uses `""` as default, silently breaking distribution
  with any node that auto-generated its cookie.
- **`-mode` flag parsed + stored -- CLOSED (#104).** `BootMode` enum
  (`Interactive` | `Embedded`) added to `dreamvm-config`. Parsed from
  `-mode` in `erl_flags` / `vm.args` at the CLI rung; stored as
  `VmConfig::boot.boot_mode`. Invalid values surface as
  `ConfigError::BadBootMode`. `init:get_argument(mode)` readback
  still returns whatever `init_args` carries (unchanged).
- **`-mode embedded` code-loading gate** -- `VmConfig::boot.boot_mode`
  is stored but the `Scheduler` on-demand load hook
  (`InterpError::ModuleNotLoaded`) does not yet consult it. In
  `Embedded` mode the hook should skip the `ensure_module_loaded` call
  and arm `failed_autoload` directly (raising `undef` immediately).
  Engineering reason: requires threading `boot_mode` through to
  `run_one` in `dreamvm-sched` -- either as a `Scheduler` field or
  via a flag set at boot time. Follow-on v0.6 chunk.
- **`-eval <Expr>`, `-s M F`, `-run M F [A...]`, `-noshell`** as
  first-class `erl`-compat invocation modes.
- **`.erlang` startup file** (#101) -- OTP reads `$HOME/.erlang`
  (then `filename:basedir(user_config,"erlang")/.erlang`) after boot
  and evaluates each term via `c:erlangrc/0` -> `file:path_eval/2` ->
  `erl_eval:exprs/2`. The `.boot` script path already works: a
  standard OTP `.boot` script ends with `{apply, {c, erlangrc, []}}`
  and `BootExecutor::run` dispatches it through `dreamvm_boot_driver`
  (so `c:erlangrc/0` runs inside the scheduler when stdlib is loaded).
  The lazy-load path (no `--boot`) is blocked on Chain C: stdlib is
  not preloaded, so dispatching `c:erlangrc/0` there would immediately
  fail with `{error, nofile}` from `code:ensure_loaded(c)`. The
  call-site stub in `daemon_cmd.rs::read_erlang_startup_file` logs at
  WARN when `$HOME/.erlang` exists but cannot be evaluated; silent
  when absent. OTP source: `lib/stdlib/src/c.erl::erlangrc/0,1`,
  `lib/sasl/src/systools_make.erl::script_end/1`.
- **Nested `-args_file` inside `vm.args`** -- OTP supports
  recursive args-file chaining; DREAM's parser does not.
- **VM flag wiring from `vm.args`**: `+P` (max processes),
  `+Q` (max ports), `+S` (scheduler count -- currently only
  `dream.toml` does this), `+t` (atom table size), `+Bd`/`+Bi`/
  `+Bc` (break mode), `+zdbbl` (dist buffer busy limit), `+A`
  (async pool size), `+W` (driver warning mode). Today all
  accepted-and-ignored.
- **Reject or warn on unrecognised `+` flags** -- operators
  currently get zero feedback on `vm.args` typos.
- ~~**DREAM install directory layout**~~ CLOSED (#il-3). Decision:
  `~/.local/share/dream/<vsn>/` (per-user XDG, mise-compatible).
  Layout: `bin/erl` (dreamvm-cli binary), `bin/erlc` (symlink to
  system erlc), `bin/epmd` (epmd_shim.sh copy), `erts-<vsn>/bin/`
  (symlinks), `releases/<vsn>/OTP_VERSION`, `lib/` placeholder.
  Rationale + full tree documented in `docs/crates/dreamvm-cli.md`
  "FHS layout decision".
- ~~**`cargo xtask install` recipe**~~ CLOSED (#il-1). Implemented
  in `crates/xtask/src/install.rs`; `just install` is the
  one-step entry point. Produces the FHS tree above; idempotent.
  Requires prior `cargo build --release -p dreamvm-cli`.
- ~~**`mise` plugin**~~ CLOSED (#me-1). `mise-dream/bin/install` +
  `mise-dream/bin/list-all` landed at the workspace root.
  `bin/list-all` reads version from `[workspace.package]` in
  `Cargo.toml`.  `bin/install` builds from source (cargo build +
  cargo xtask install); download-and-extract stub is a commented
  TODO for when GitHub releases ship.  Install: `mise plugin install
  dream ./mise-dream && mise install dream@0.4.0`.
  See `docs/crates/dreamvm-cli.md` "mise plugin" section.
- **`asdf-dream` plugin** for the asdf ecosystem (community
  plugin shape).  Deferred: the `mise-dream/` plugin is
  asdf-protocol-compatible, so asdf users can install it directly
  via `asdf plugin-add dream <repo-url>`.  A separate community
  packaging pass can land post-v0.6.
- ~~**`epmd` shim binary**~~ CLOSED (#il-2). Implemented as
  `scripts/epmd_shim.sh`: `#!/bin/sh` pass-through that resolves
  system epmd from `$ERL_EPMD_PATH`, then `PATH`, then the
  mise install tree. Copied to `bin/epmd` by `cargo xtask install`.
- **`rex` gen_server auto-start** on distributed node boot
  (prerequisite for `erl_call` / `rpc:call` via the legacy
  `rex` path).
- ~~**Gleam compose-chain smoke test**~~ CLOSED (#me-3, FAIL with
  findings).  `gleam run` against DREAM `bin/erl` immediately fails.
  Two invocation forms gleam uses (gleam 1.15.0):
  (a) `erl +B -noshell -boot $ROOT/no_dot_erlang -run escript start
      -extra .../gleam@@compile.erl` -- compile phase.
  (b) `erl -pa <ebin...> -eval testapp@@main:run(testapp) -noshell
      -extra` -- run phase.
  Both fail because DREAM's `bin/erl` (the dreamvm-cli binary) uses
  clap subcommands; `+B` and bare `-pa` are not valid clap subcommands.
  Root gap was the `erl` compat-binary entry.  **PARTIAL FIX LANDED
  (#erl-1):** argv[0]-aware dispatch now routes `erl`/`iex`/`elixir`/
  `mix` invocations through the OTP-compat flag parser, bypassing clap.
  The `+B` clap-rejection is resolved.  Remaining blockers for `gleam run`:
  - `-boot` flag: wired in the existing shim but the `.boot` executor
    needs the `start_clean` / `no_dot_erlang` scripts loadable (code
    path not set yet for the bare-erl path without `-pa`).
  - `-eval` dispatch: still a warn-and-continue stub; the full
    `erl_eval:exprs/2` path is Chain C second half.
  - `escript` module: `escript:start/1` must be loadable from the OTP
    lib path (requires a code path pointing at the OTP erts/ebin or
    the pre-loaded module set).
  Next step: verify `gleam run` smoke-test against the new dispatch with
  a real OTP code path set.

## Observability / introspection (BEAM-shaped only)

- **`:dbg`** -- standard tracer; needed by OTP debugger and
  Observer. Pure Erlang, needs `erlang:trace/3` BIF support.
- **`:recon` / `:redbug`** -- community but ubiquitous; pure
  Erlang. Auto-load + the trace primitives.
  Note: `:recon` and `:redbug` are hex.pm packages not installed
  in the OTP distribution; they are not available as bare beam
  files without a hex dependency. Smoke test requires a rebar3 or
  mix project with the packages fetched; deferred until a test
  project has them as deps. Prerequisite: `erlang:trace/3` BIF
  (already landed as Chain B keystone).
- **`:fprof`** -- ERLY-OWNED (`erly-fprof` + `-tokio` exist);
  DREAM consumes.
- **`:eprof`** -- ERLY-OWNED (`erly-eprof` + `-tokio`).
- **`:lcnt`** -- no erly equivalent; pure Erlang ships with OTP;
  needs `erlang:system_info(lock_counters)` family.
- **`:msacc`** -- ERLY-OWNED (`erly-msacc` + `-blocking` +
  `-tokio`).
- **`observer_cli`** -- community curses; pure Erlang. Drives
  every introspection BIF; smoke test surfaces gaps. Same
  community-package availability constraint as `:recon`.
- **`erlang:trace/3` + trace-spec primitives.**
- **`erlang:system_profile/2`**, **`erlang:system_monitor/{1,2}`**.
- **`erl_crash.dump`** format -- ERLY-OWNED (`erly-crashdump`).
- **SASL error reports + legacy `error_logger` shape.** The
  `error_logger.beam` auto-loads and routes calls through OTP's
  gen_event mechanism. DREAM intercepts `error_logger:get_format_
  depth/0` and `error_logger:limit_term/1` (pure accessors).
  The full legacy SASL report path (error_report, info_report,
  warning_report) routes through `error_logger.beam`'s gen_event
  body; no native intercept needed. Residual gap: `error_logger`
  gen_event subscriptions require the OTP event manager to be
  running (Chain A kernel boot). Without Chain A, `error_logger:
  add_report_handler/1,2` and the gen_event dispatch paths are
  no-ops (gen_server:call to an unregistered name returns
  `noproc`). Not a BIF surface gap; a Chain A dependency.
- **`logger_olp` gen_server lifecycle + overload smoke (#80 deferred)**
  -- `logger_olp.beam` (OTP 29.0.1) loads into DREAM's IR cleanly and all
  four BIF primitives its inner loop depends on work under `run_scheduled`:
  `process_info(self(), message_queue_len)`, `erlang:monotonic_time(microsecond)`,
  `persistent_term:put/get/2`, and `process_flag(message_queue_data/priority)`.
  Verified by `dreamvm-logging/tests/logger_olp_smoke.rs` (5 tests, green).
  The FULL end-to-end smoke (start `logger_olp:start_link/4`, flood with
  `logger_olp:load/2`, observe async->sync->drop mode transitions) requires
  the OTP `timer` server and a live `logger_sup` supervision tree -- both
  blocked on Chain A (`#36` real `application_controller` gen_server boot).
  Land after #36.
- ~~**Logger metadata propagation** through `proc_meta/0`
  (currently silently dropped; observable as no correlation ID in
  Phoenix logs). Wire `'$logger_metadata$'` from process
  dictionary into the BIF path.~~ RESOLVED (option (a) refactor):
  `logger.beam` now runs the full handler chain. `proc_meta/0`
  (line 1971 of `logger.erl`) calls `get_process_metadata/0`
  which calls `erlang:get('$logger_metadata$')` -- a standard
  process dictionary read intercepted by DREAM's pdict path. The
  metadata is assembled into the OTP log event map before
  `emit_log_event/1` receives it; no special DREAM wiring needed.
  The old "silently dropped" description was accurate for the
  prior native BIF intercept path which bypassed the chain
  entirely; option (a) closes it.
- **`logger_std_h` + `logger_olp` substrate** -- allow OTP's
  default handler to run (currently suppressed in `ac_tab`
  seeding). Requires `logger_sup` + `logger_olp` as real
  supervised kernel processes.
- **DREAM crashdump section population -- CLOSED (v0.6).** Snapshot
  accessors landed: `EtsRegistry::ets_snapshot()`, `ProcessTable::
  process_snapshot()`, `Scheduler::fill_crashdump()`,
  `DreamNode::node_crashdump_info()`. `daemon_cmd.rs::write_crashdump_now()`
  is the capture site. Per-process `spawned_as`/`current_function`/
  `reductions`/`stack_heap_words` remain unpopulated (no task-
  introspection accessor crosses the sched/interp boundary; deferred).
  `ModuleInfo` section still empty (code-server snapshot deferred).
- **OTP-compatible text `erl_crash.dump`** (or explicit
  v0.6-OUT decision) -- `crashdump_viewer` + `:recon` dump
  tools expect the text format; DREAM emits CBOR only.
- **Headless `:int` / `:debugger`** -- gated on
  `erlang:suspend_process/1` + `erlang:load_binary/3`. wx GUI
  remains v0.6-OUT; headless breakpoint sessions are v0.6-IN.

## Test discipline / oracles

- HO BIF differential oracle (lists + maps; 16 others). Currently
  documentation-only.
- Atom-table differential oracle.
- Standalone `gen-exception-oracle` xtask.
- jiffy oracle (vs real jiffy NIF).
- TLS handshake differential oracle (currently excluded).
- Mailbox-ordering oracle.
- Signal-propagation oracle.
- Scheduling-fairness oracle.
- GC reduction-count oracle.
- `.provenance.toml` source-file hashes (silent stale fixtures
  today).
- `ProcessImpl<P>` generic leakage cleanup in tests.
- `InterpError::UnsupportedInstruction(String)` programmatic
  introspection (currently String, hard to enumerate).

## Reduction-cost model (cross-cuts substrate + BIFs)

- `BifOutcome::Yield` / `BifReturn::Yield` three-way return
  convention.
- Pre-charge vs post-charge base cost.
- Guard-BIF zero-cost semantics.
- `COST_MULTIPLIER_DENOMINATOR = 0` sentinel correctness (currently
  conflates two things).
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
- `dreamvm-cli` `cluster status` subcommand (control-plane RPC) -- CLOSED
  (#cc-1): `cluster status <peer>` connects via `erly-erldist-tokio` + drives
  an `erly-rpc-tokio::AsyncClient` to issue `erlang:nodes(connected)`,
  `erlang:nodes(hidden)`, and `erlang:statistics(uptime)` RPC calls against
  the peer. Displays visible nodes, hidden nodes, mesh counts, and uptime.
  No local DREAM scheduler required (mirrors `erly-code-tokio` pattern).

---

# Production deployment / SRE primitives (Phase 8b)

Net-new from the SRE-operator angle. What does a production BEAM ops
person reach for daily that DREAM may not yet provide?

## Daemon lifecycle + systemd

- **SIGHUP as log-file reopen signal -- CLOSED (v0.6, partial).**
  SIGHUP now caught; flushes stderr and logs a diagnostic. Full fd
  reopen not implemented (requires `libc`/`nix`; not in workspace
  deps). Engineering reason: `logrotate copytruncate` and `systemd
  journal` are the standard solutions that do not require fd reopen.
  If an operator requirement surfaces that copytruncate cannot satisfy,
  adding `nix` to workspace deps and calling `dup2(2)` is the path.
- **`sd_notify` / `NOTIFY_SOCKET` readiness signal -- CLOSED (v0.6).**
  `sd_notify_ready()` emits `READY=1` after OTP boot completes.
  Implemented via `std::os::unix::net::UnixDatagram` (no external
  crate). Abstract-socket NOTIFY_SOCKET paths not supported (rare;
  gap documented in handler comment).
- **`logger_disk_log_h` file handler** -- OTP's rotating file log
  backend (`max_no_bytes` + `max_no_files`). Required for file-based
  logging (vs stderr-only). Dependency: `disk_log:*` + file write.
- **`DREAM_LOG_FORMAT=json` env / `dream.toml [logging] format` --
  CLOSED (v0.6).** `LoggingConfig::format` field added (`"text"` |
  `"json"`). `daemon run_inner` calls `dreamvm_logging::init(Format::
  Json, level)` when `format == "json"`. `dream.toml [logging] format`
  and `DREAM_LOG_FORMAT` env var both wired.
- **`dreamvm-cli doctor` health-check subcommand -- CLOSED (#cc-3).**
  `doctor [--epmd-address H:P] [--mise-toml F]` runs a battery of local
  checks: EPMD reachable (TCP connect), `~/.erlang.cookie` present and
  readable, `mise.toml` OTP version matches active `erl` on PATH, and
  `/etc/services` readable. Prints `PASS`/`FAIL` + reason per check;
  exits non-zero on any FAIL. Useful as a first-day setup validator and
  pre-launch sanity check in deployment scripts.
- **HTTP `/healthz` + `/readyz` built-in endpoint** -- lightweight
  liveness (process alive) + readiness (AC started + dist mesh
  connected) probes. Avoids bespoke Phoenix middleware for k8s.
  Not done; substantial. The `sd_notify READY=1` path covers systemd
  + k8s-via-systemd. A built-in HTTP endpoint is still a v0.6 item
  for teams that prefer a pure HTTP readiness signal.
- **`ERL_CRASH_DUMP_SECONDS` env var -- CLOSED (v0.6).**
  `CrashdumpConfig::dump_seconds` + `EnvOverrides::erl_crash_dump_seconds`
  added. `write_crashdump_now()` checks a deadline between capture
  sections (ring, process, ETS, node). `0` is treated as "no dump"
  per OTP semantics.

## Cgroup + NUMA + resource awareness

- **cgroup v2 memory limit awareness -- CLOSED (#cg-1).**
  `dreamvm_config::cgroup` module reads `/proc/self/cgroup` to
  resolve the container's cgroup v2 path, reads `memory.max`, and
  parses the limit. `advisory_max_processes` / `advisory_atom_table_size`
  apply scaled defaults (16 384 at <64 MiB, 65 536 at <256 MiB,
  262 144 at <1 GiB, OTP default at >=1 GiB). Applied at daemon boot
  via `apply_cgroup_advisory_defaults` in `daemon_cmd.rs`; explicit
  `+P` wins. Logged at info level when a limit is detected. Unit tests
  cover path construction, parse, advisory scaling, and edge cases.
  OTP 26+ reference: `erts/lib_src/common/erl_misc_utils.c`.
- **`+A N` tokio thread-count knob -- CLOSED (#cg-2).** `+A N` in
  `vm.args` or inline erl_flags now wires into
  `tokio::runtime::Builder::worker_threads`. Parsed via
  `extract_async_threads` before the runtime is constructed in
  `run_inner` (construction-time param, not runtime-reconfigurable).
  Clamped to OTP's [1, 1024] range. Logged at info level.
- **`+stbt` scheduler bind type** -- NUMA-aware CPU affinity. OTP's
  `+stbt db` binds schedulers across NUMA nodes. Multi-socket
  production hardware suffers L3 cache misses without this.
  **Deferred to v0.7.** Approach: `core_affinity` crate + tokio's
  `on_thread_start` hook to call `core_affinity::set_for_current`
  per worker thread. Requires the multi-scheduler substrate (v0.6
  multi-pool) before NUMA binding is meaningful. Wire when
  multi-scheduler lands.
- **Pod-IP node-name interpolation -- CLOSED (#co-1).** `substitute_env_vars`
  helper in `dreamvm-config` processes `${VAR}` references in node-name
  configuration sources against `std::env`. Applied at the three ingestion
  points: `DREAM_NODE` in `EnvOverrides::from_env`, `dream.toml [node]` in
  `resolve()`, and `-name`/`-sname` in `CliOverrides::from_vm_args`. Unknown
  vars stay as the literal `${VAR}`. Unit-tested. Exported as
  `dreamvm_config::substitute_env_vars`.

## Cluster ops + discovery

- **`Phoenix.Tracker.Shard` noproc race on first request (3-daemon
  cluster path).** In `g1b_liveview_mounts_over_https`, the first
  request after `tcp_connectable` can intermittently find
  `Process.whereis(name)` returning `nil` -> `GenServer.call` exits
  `:noproc` -> no response. A retry loop is in place as a workaround
  (cluster.rs lines 82-97). **Investigation (#tr-1/#tr-2 2026-06-05)
  eliminated the three original hypotheses:**
  (a) FALSE -- `ProcessTable::register_name` / `whereis_name` are
  direct `HashMap` writes/reads; no cache, no queue, no timing gap.
  (b) FALSE -- OTP's `gen.erl:init_it` calls `register_name(Name)`
  BEFORE `init_it2` (OTP source: `gen.erl:197`), and `proc_lib:
  init_ack` is sent only after `gen_server:init_it` returns from
  `Module:init/1`. The name is in the registry before the ack is
  delivered to the parent.
  (c) FALSE as a root-cause explanation -- `ensure_all_started`
  synchronously waits (via `dreamvm_app_master:boot/4`'s `init_loop`
  receive) for the `{ack, Master, ok}` sent only after
  `DreamAcceptance.Application.start/2` returns `{ok, SupPid}`. By
  the time `run_start_apps` returns and the daemon enters its drive
  loop, the full supervision tree -- PubSub, Presence, Tracker.Shard,
  and Endpoint (Bandit) -- is fully started and all names are
  registered.
  **Revised diagnosis:** the race is most likely a Tracker.Shard
  crash-and-restart cycle triggered by cross-node pg/Tracker heartbeat
  messages arriving immediately after dist connections are established
  in the 3-daemon case. Between the crash and its supervisor restart,
  `whereis` returns `nil`. The in-process probe avoids this because it
  never establishes dist connections; the single-daemon path avoids it
  because the cluster startup message traffic is absent. Next step:
  instrument with DREAMVM_TRACE_EXIT_TO=Elixir.Phoenix.Tracker.Shard
  (or similar) in a 3-daemon run to confirm the crash-restart
  hypothesis before implementing a targeted fix.
  **Spawn-timing (#tr-2):** DREAM's `drain_spawn_intents` runs at the
  end of each slot (before result processing). A spawned child becomes
  runnable after slot N (when the spawn happens), runs in slot N+1 at
  the earliest, and sends `init_ack` after its `init/1` completes.
  The parent's `start_link` returns only after receiving the ack. This
  is OTP-faithful -- no extra slot inserts between child registration
  and parent observing the start_link return. Source:
  `crates/dreamvm-acceptance/tests/cluster.rs`, comment at line 82.

- **`user_drv` + `group` + `io_server` stack for remsh.** Single
  highest daily-ops pain point. `erl -remsh n@host` requires
  `user_drv`, `group` processes, and functional `io_server`
  protocol on the target node. Without these, every live triage
  operation (Process.list, GenServer.call, :sys.get_state,
  Node.list) requires custom HTTP admin endpoints. **Promote to
  early v0.6 chunk; daily-ops blocker.**
- **`~/.hosts.erlang` parsing -- CLOSED (#co-2).** `parse_hosts_erlang`
  and `read_hosts_erlang` in `dreamvm-config/src/hosts_erlang.rs` parse the
  `file:consult`-style format (quoted/bare atoms, one per dot-terminated line)
  via `erly-erl-term`. `read_hosts_erlang` searches `[cwd, $HOME]` matching
  OTP's path. Result cached in `VmConfig::erlang_hosts` at resolve time.
  `net_adm:host_file/0` is pure Erlang using `file:path_consult/2`.
  **Verified (#nf-3)**: `file:path_consult` calls `file:open/2` (non-raw mode)
  which goes through `file_server_2`. This is the `file_io_server` gap in
  plan.md (known landmine: gated on Chain A real OTP AC boot). Until Chain A
  lands, `net_adm:host_file/0` will error at `file:open/2`. The Rust-side
  `read_hosts_erlang` / `parse_hosts_erlang` in `dreamvm-config` are for
  daemon-side boot caching only and do NOT fix the BEAM-level path.
  Unit-tested with `HostsErlangError` error type. Exported as
  `dreamvm_config::{parse_hosts_erlang, read_hosts_erlang}`.
- **`inet:setopts` multicast options** -- **LANDED (v0.6)** alongside
  `gen_udp`. `add_membership`, `drop_membership`, `multicast_ttl`,
  `multicast_loop` apply via `setsockopt`. `multicast_if` is
  accept-and-ignored (tokio 1.x gap). `Cluster.Strategy.Gossip` can
  now use `gen_udp` + multicast.
- **`kernel sync_nodes_optional` / `sync_nodes_mandatory` env keys --
  CLOSED (#co-3).** `SyncNodesConfig` struct in `dreamvm-config` carries
  `optional`, `mandatory`, and `timeout_ms` from the `kernel` app env.
  `extract_kernel_sync_nodes(sys_config)` extracts these from a parsed
  `sys.config` before seeding to ETS. `VmConfig::sync_nodes` populated at
  `resolve()` (defaults to empty/infinity until wired with sys.config in the
  boot path). `extract_kernel_sync_nodes` is exported from
  `dreamvm_config`. Unit-tested. Boot-path wiring (actual sync wait loop in
  the daemon) is deferred: the extract function is the read-and-store
  minimum; the blocking wait loop is a follow-on chunk once Chain A AC is
  complete.

## Persistence

- **`Config.Provider` runtime injection** -- `application:set_env/3`
  called after boot. Requires AC proper boot (Chain A). Document
  the dependency.
- **`RELEASES` file persistence** -- `release_handler` reads/writes
  `$ROOT/releases/RELEASES` via `file:consult` + `file:write_file`.
  Hard dependency on Chain F (file write side).

## Security primitives (Phase 8b)

Surfaced by the security-auditor angle. Multi-tenant remains OUT;
these are single-tenant production primitives.

### TLS hardening (single-tenant)

- **`ssl:cipher_suites/{2,3}` + `ssl:filter_cipher_suites/2`** --
  BIF stubs returning the rustls-backed list. Any security-conscious
  Phoenix deployment that builds a constrained cipher list calls
  these and currently hits undef.
- **`ssl:connection_information/{1,2}`** -- returns negotiated
  protocol/version/cipher/cert subject. Used by audit logging +
  compliance reporting. Stub from existing `TlsSocketState`.
- **SNI server-side dispatch** (`{sni_hosts, ...}` / `{sni_fun, F}`
  in `ssl:listen/2`). rustls supports via `ResolvesServerCert`.
  Required for multi-domain HTTPS on single IP.
- **OCSP stapling knob** in `dream.toml [tls]` + `ssl:listen/2`
  options. Currently hardcoded `false` with no enable path.
  Required for PCI-DSS + similar regulated environments.

### Crypto API surface

- ~~**`crypto:crypto_init/{3,4}` + `crypto_update/2` +
  `crypto_final/1` + `crypto_one_time/{4,5}` +
  `crypto_one_time_aead/{6,7}`**~~ CLOSED (#74). Streaming cipher
  API landed in `5aea29a`. Covers AES-128/192/256-CTR + GCM and
  ChaCha20/Poly1305. Note: DREAM accepts AEAD ciphers via
  `crypto_init/crypto_update/crypto_final` while OTP's
  `ng_crypto_init_nif` rejects them (one-shot AEAD only).
  Classified as an additive extension -- pure-BEAM code that does
  not call this path observes BEAM-faithful behaviour; code that
  does call it gets a strictly more useful result. Flag if a real
  consumer needs OTP-faithful rejection.
- **`crypto:generate_key/2`** -- ECDH/DH/RSA key generation. Called
  by `public_key:generate_key/1`, OTP TLS key exchange, JWT
  libraries using ECDH-ES.
- **Password hashing strategy.** OTP doesn't ship argon2/bcrypt/
  scrypt; community NIFs (`:argon2_elixir`, `:bcrypt_elixir`,
  `:comeonin`) do. DREAM has no C NIF ABI. **Decision needed:**
  (a) ship `dreamvm-bif-password` (Argon2id + bcrypt + scrypt
  native Rust); (b) make NIF load failure surface clearly with
  guidance; (c) document as v0.6 limitation. (a) is the right
  production answer; (c) is the minimum acceptable.

### `:public_key` surface (beyond sign/verify)

- **`public_key:pkix_path_validation/3` chain broken at
  `crypto:verify/5`.** Silently returns wrong results rather than
  raising undef. Document the call chain in the crypto cluster
  explicitly.
- **PKCS#12 parsing** (#75) -- `.p12` / `.pfx` cert bundle loading for
  `public_key:pkcs12_to_pem/{1,2}` (or equivalent). Common in enterprise
  PKI provisioning. v0.6-CONTINGENT (trigger: operator with PKCS#12
  provisioning). **Backend crate evaluation (2026-06-05):**
  - `public_key:pkcs12_to_pem` does NOT exist in OTP 29.0 (verified
    against `refs/tags/OTP-29.0`). The API must be designed from scratch
    to match OTP's `pem_decode/1` output shape (list of
    `{TypeAtom, DerBin, not_encrypted | CipherInfo}` tuples).
  - `pkcs12 0.2.0-pre.0` (RustCrypto): pre-release; depends on
    `der =0.8.0-rc.10`, `cms =0.3.0-pre.1`, `x509-cert =0.3.0-rc.3`,
    and `pkcs8 =0.11.0-rc.8` -- all incompatible with the workspace's
    stable `pkcs8 0.10` (`der 0.7`). Decryption is a TODO in the crate
    itself (`// todo: add decryption support`). Not usable.
  - `p12 0.6.3`: stable, uses `yasna` (no RustCrypto der conflict), can
    create and decode PKCS#12 bundles. Supports decryption for legacy
    algorithms only: `pbeWithSHAAnd3KeyTripleDESCBC` and
    `pbeWithSHA1And40BitRC2CBC`. Modern OpenSSL (`openssl pkcs12 -export`)
    and Java KeyStore default to PBES2 (AES-256-CBC + PBKDF2-SHA256),
    which `p12` cannot decrypt. Using `p12` would silently fail on the
    most common real-world `.p12` files.
  - **Unblock path**: wait for `pkcs12` crate to reach a stable release
    with compatible `der`/`pkcs8` versions (likely alongside `pkcs8 0.11`
    stable and `der 0.8` stable), or hand-roll PBES2 decryption over
    `p12`'s structure parser using the existing `pkcs5`/`aes`/`pbkdf2`
    crates in the workspace. Neither option is clean today.

### Distribution + cookie security

- **`~/.erlang.cookie` permission check** -- validate file mode
  `& 0o077 == 0` at startup, matching OTP's
  `auth.erl check_cookie_permissions/1`. Warn/refuse on insecure
  permissions. Operator footgun today.
- **Cert-to-node-name CN/SAN pinning in mTLS dist** -- promote
  from "later hardening" comment in `tls_config.rs` to v0.6-IN
  or explicit v0.6-OUT decision. With CA verify but no node-name
  pin, any node with valid cert can impersonate any cluster member.
- **Atom-cap error handling in `etf_to_dream` / dist router** --
  authenticated peer flooding novel atoms can exhaust the atom
  table. Currently panics or misbehaves on `AtomTableError::
  CapExceeded`. Add explicit handling that terminates the dist
  connection cleanly.
- **Depth+size cap on distribution exit-reason terms** -- complement
  to existing exit-reason validation entry. OOM-prevention angle:
  authenticated peer can deliver arbitrarily deep/wide term that
  heap-allocates on the receiver.

### Binary_to_term safety (single-tenant, not multi-tenant)

- **`binary_to_term/2 [safe]` partial enforcement.** Fun terms now
  trigger `badarg` (landed). Atom creation is not restricted (DREAM's
  erly-symbols atom table is globally shared; atoms are effectively
  pre-interned). Full atom-restriction needs dreamvm-etf to expose a
  tag-scanning pass before decode. Promote when a consumer relies on
  atom-creation restriction (Phoenix/Ecto [safe] paths don't require it
  for current workloads -- Fun restriction is the critical one).
- **`binary_to_term` max-term-depth + max-term-size cap** in
  `erly-etf`. Configurable, OTP-faithful defaults. Process
  receiving ETF from network (HTTP body, DB result, dist peer)
  can produce arbitrarily deep/wide term with no DREAM-side guard.

# Resilience + OOM defenses (Phase 8b)

Net-new from the resilience angle. Production-grade defenses BEAM
ships that DREAM is missing.

## VM-wide resource limits

- ~~**`+P` enforcement at spawn.**~~ CLOSED. `ProcessTable` gains
  `max_processes` (default 1 048 576, wired from `+P`), `try_spawn` /
  `try_spawn_link` cap-checked variants, `SpawnLimitError` typed error.
  All BEAM spawn BIFs use the checked path and raise `error:system_limit`
  on overflow. Internal VM paths keep the un-checked `spawn` / `spawn_link`
  (panic on overflow, never user-triggered). Tests: 4 unit tests.
  OTP source: `bif.c::spawn_3` + `erl_process.c::create_process` NULL check.
- ~~**`+e` ETS table enforcement.**~~ CLOSED. `EtsRegistry` gains
  `max_tables` (default 1 400, wired from `+e`). `new_table` returns
  `Err(EtsError::SystemLimit)` -- which maps to `error:system_limit` -- when
  the cap is hit. Tests: 4 unit tests.
  OTP source: `erl_db.c::ets_new_2` + `erl_db.h::DB_DEF_MAX_TABS`.
- ~~**`erlang:system_info(dist_buf_busy_limit)` key.**~~ CLOSED.
  `SchedulerInfo` gains `dist_buf_busy_limit` (default 1 048 576 bytes =
  OTP's `ERTS_DE_BUSY_LIMIT`). `+zdbbl` arg is now stored in bytes.
  `system_info_value` handles the key. Tests: 2 .beam-fixture tests.
  OTP source: `erl_bif_info.c::system_info_1` + `dist.h::ERTS_DE_BUSY_LIMIT`.

## Process-level resource caps (per-process flags wire up)

- **`fullsweep_after` process flag wire to `ProcessHeap::
  set_max_minor_gcs`.** Mechanism exists in GC; wire from flag
  storage is absent.
- ~~**`erlang:system_flag(fullsweep_after, N)`** + similar for
  `min_heap_size`, `min_bin_vheap_size`, `backtrace_depth` --
  VM-wide spawn defaults for these flags.~~ CLOSED (commit 4e3e30c).
  `SpawnDefaults` struct in `dreamvm-process` backed by a
  `OnceLock<Mutex<SpawnDefaults>>`; `system_flag/2` writes to it;
  `Process::new` reads it to seed `ProcessFlags`; `system_info/1`
  reads it for `min_heap_size`, `fullsweep_after`, `min_bin_vheap_size`,
  `backtrace_depth`. Also wired: `multi_scheduling` stub,
  `dirty_cpu_schedulers_online` stub, `error_logger` round-trip.
  11 new tests (4 unit + 7 integration via `.beam` fixtures).
- **`max_heap_size` kill path structural gap.** GC has no
  process-table reference to deliver kill signal from post-GC
  heap overflow check. Structural inter-layer signal needed.

## Network back-pressure + correctness

- ~~**EMFILE -> `{error, emfile}` mapping.**~~ CLOSED (commit 20fc64a).
  `io_error_term` in tcp.rs, udp.rs, and resource.rs now checks raw OS errno
  24 and maps to `emfile`. Also fixes `enotconn`, `eacces`, `etimedout`
  mappings. Tests: `io_error_term_emfile_maps_to_emfile_atom` + 3 siblings.
- ~~**`send_timeout` socket option enforcement.**~~ CLOSED (commit 20fc64a).
  `SocketState` gains `send_timeout_ms` + `send_timeout_close` fields.
  `bif_send_2` races the write against a tokio timeout on expiry returns
  `{error, timeout}`; closes socket if `send_timeout_close=true`. `setopts` +
  `getopts` wired. Test: `setopts_send_timeout_is_enforced_on_send`.
- ~~**`{active, N}` negative delta semantics.**~~ CLOSED (commit 20fc64a).
  `setopts` now accumulates signed-integer N onto `SocketState::active_count`
  (mirrors `inet_drv.c:6962`); result < 0 clamps to 0 (passive), not einval.
  Tests: `setopts_active_negative_delta_{reduces_count,to_zero_goes_passive,
  on_passive_stays_passive_and_returns_ok}`.
- **`{exit_on_close, false}` option** -- TCP half-close semantics
  for HTTP/1.1 pipelines. Currently accepted, ignored.

## Production monitor hooks (system_monitor + system_profile)

- ~~**`{large_heap, N}` GC instrumentation hook.**~~ CLOSED.
  Post-sweep heap sampling + monitor message emission. Wired in
  `dreamvm-sched` at the slot-boundary GC trigger site; emits
  `{monitor, Pid, large_heap, Props}` when `young + old >= N`.
  Fixtures: `system_monitor_large_heap.beam` + integration test
  `system_monitor_large_heap_fires` in `system_monitor_hooks.rs`.
- ~~**`{long_gc, N}` GC wall-clock instrumentation.**~~ CLOSED.
  Duration-precision timing around `gc_minor`; emits
  `{monitor, Pid, long_gc, Props}` including `{timeout, T}` when
  elapsed > threshold (sub-ms comparison via `Duration`).
  Fixtures: `system_monitor_long_gc.beam` + `system_monitor_long_gc_fires`.
- ~~**`{long_schedule, N}` scheduler instrumentation.**~~ CLOSED.
  Wall-clock timing around `Dispatcher::run()` per slot; emits
  `{monitor, Pid, long_schedule, Props}` with `{in,MFA}/{out,MFA}`.
  Fixtures: `system_monitor_long_schedule.beam` + `system_monitor_long_schedule_fires`.
- ~~**`erlang:system_monitor/1` (get-current-settings form).**~~ CLOSED.
  `bif_system_monitor_0` + `bif_system_monitor_1` + `bif_system_monitor_2`
  + `erts_internal:system_monitor/1,3` all landed in a prior session.
  `get_system_monitor_snapshot()` in `trace.rs` parses the stored Term
  into a typed `SystemMonitorSnapshot` for sched-side consumption.
- **`{busy_port, true}` + `{busy_dist_port, true}`** -- back-
  pressure signal from port + dist send paths. No instrumentation
  today; absent from the codebase entirely.
- **`system_profile` event hook points.** `runnable_procs`,
  `scheduler` activity, `exclusive` mode. `ProcessStatus`
  transitions exist; profiling channel hooks don't.

## Rust-substrate OOM safety

- **`std::alloc::set_alloc_error_hook` -- CLOSED (partial).** The
  infrastructure is in place: `install_oom_hook` in `daemon_cmd.rs`
  stores the crashdump path in a process-global `OnceLock`, and
  `oom_hook_fn` (gated on feature `oom-hook`) emits an emergency
  stderr line + writes a ring-only crashdump before panicking.
  The hook is registered via `std::alloc::set_alloc_error_hook`
  which is still unstable (`alloc_error_hook` feature, tracking
  issue #51245) as of Rust 1.92. The feature flag `oom-hook` enables
  the hook on nightly; stable builds get the no-op path. Enable
  once `alloc_error_hook` stabilises.
  OTP reference: `erts/emulator/beam/erl_alloc.c::erts_alloc_error`.

## Other resilience

- **Selective receive reduction charge -- CLOSED.** OTP charges 1
  reduction per scanned non-matching message (`loop_rec_end` FCALLS--
  in `msg_instrs.tab`). DREAM now matches this: `op_loop_rec_end`
  calls `charge_reductions(1)`, and both `LoopRec` and `LoopRecEnd`
  have been set to cost 0 in `StandardCost` so the only charge is
  the explicit one (total = 1 per non-matching scan, matching OTP).
  Test: `selective_receive_large_mailbox_yields_at_budget` in
  `dreamvm-interp` confirms yield fires before scanning 5001 messages
  in a single slot with SLOT_BUDGET=4000.
- **`init:stop/1` noproc cascade impact -- CLOSED.** `init:stop/1` now
  has a real intercept (`dispatch_init` sets `halt_request`); the node
  shuts down cleanly with the supplied exit code instead of continuing
  silently. See the Application/OTP section above.
- **`cancel_timer` thread safety** under multi-scheduler.
  `dreamvm_timer` wheel has no documented thread-safety contract;
  latent bug for multi-scheduler chunk. CONTINGENT on multi-
  scheduler landing.
- **`HEART_COMMAND` env var read -- CLOSED.** `EnvOverrides::heart_command`
  reads `HEART_COMMAND` at daemon startup; `VmConfig::heart_command` stores
  it; `run_node` logs it at `info` level. Heart protocol not yet
  implemented (v0.7 target); field is read-and-store only.
  See `docs/crates/dreamvm-cli.md` "HEART_COMMAND env var (v0.6)".
- **`-heart` flag handling -- CLOSED.** `-heart` is now accepted without
  crashing: the flag is filtered from `init_args` in `configure_init_args`
  so OTP's `heart.erl::check_start_heart/0` sees `error` (the "heart not
  configured" OTP path) and the external heart binary is never spawned.
  A single `tracing::warn!` at startup notifies the operator that
  auto-restart is disabled. Use systemd/Docker restart policies until the
  real heart protocol lands (v0.7 target).
  See `docs/crates/dreamvm-cli.md` "`-heart` flag stub (v0.6)".

# Hot upgrade lifecycle (Phase 8b expansion)

The existing `release_handler` / `relup` / `appup` entry is
ERLY-OWNED but the BIFs + behaviour callbacks it needs are spread
across other clusters. This section names them as a coherent set.

## Release handler dependencies

- **AC proper boot (Chain A) is a hard prerequisite.**
  `release_handler` calls `application_controller:get_master/1`,
  `application:which_applications/0`,
  `application_controller:prep_config_change/0` + `config_change/1`
  + `change_application_data/2` on every install.
- **Chain F (file write) prerequisite.** `release_handler` needs
  `file:consult` + `file:write_file` + `file:rename/2` +
  `file:make_link/2` for `RELEASES` file persistence and
  `set_permanent_files`. Add `file:rename/2` + `file:make_link/2`
  to Chain F work list explicitly.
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

- **`sys:get_status` shape verification.** `release_handler_1:
  get_proc_state` pattern-matches
  `{status, _, {module, _}, [_, State, _, _, _]}` where `State`
  is `running | suspended`. DREAM's gen_server `system_get_status`
  reply shape must match exactly.
- **`gen_statem:system_code_change/4` dispatch.** gen_statem uses
  `code_change/4` (arity 4), not `/3`. Verify DREAM's sys-chain
  dispatches `/4` for gen_statem processes vs `/3` for
  gen_server/gen_event. Currently unverified.
- **`supervisor:code_change/3` upgrade path.** `{update, Mod,
  supervisor}` low-level instruction calls `supervisor:code_
  change/3` which calls `Module:init/1` to get new child spec
  + diffs against current. Live upgrade test needed.

## Cluster semantics doc

- **`code:atomic_load/1` cluster meaning** -- "atomic" is single-
  node; cross-node atomicity requires `sync_nodes` in relup OR
  the DREAM 2PC path. Document when `atomic_load` lands.
- **DREAM 2PC vs OTP `release_handler` division of labour** --
  `release_handler` is per-node (with optional `sync_nodes`
  barriers); DREAM's `dreamvm-code-server-cluster` 2PC is a
  parallel DREAM-native fast path. They don't bridge today.
  Document the division to avoid operator confusion.
- **`restart_emulator` in relup = clean shutdown in DREAM.**
  No in-process restart loop (heart-driven path is OUT); rely
  on systemd/Docker restart policies. Fail loudly on
  `restart_new_emulator` with `{error, no_erts_upgrade_path}`.

# Test infrastructure (Phase 8b expansion)

Beyond differential oracles.

- **`cargo-fuzz` harness for `dreamvm-loader`** -- fuzz target
  over `.beam` chunk parser. Entry: `dreamvm_loader::load_bytes`.
  Contract: returns Err, not panic. Required for resilience.md
  guarantee on user `.beam` files.
- **`cargo-fuzz` harness for `dreamvm-etf` / `erly-etf`** --
  fuzz target over ETF decode. Same panic-free contract.
- **`cargo-fuzz` harness for `dreamvm-distribution`** -- wire
  framing + DOP dispatch + embedded ETF.
- **`loom` concurrency test harness** -- add as dev-dep gated
  `#[cfg(loom)]`. Tests for (a) MPSC signal queue replacement,
  (b) `DistInboxRouter` sharding, (c) `PortTable Send+Sync`.
  Required as DoD on every multi-scheduler substrate chunk.
- **Property differential oracle xtask** -- given a proper
  property module, run against pinned OTP + DREAM, compare
  outcomes. Extends differential discipline to composition-level
  correctness.
- **Rust proptest expansion** to `dreamvm-interp` (load+call
  soundness), `dreamvm-ets` (match-spec purity), `dreamvm-gc`
  (reachability preservation), `dreamvm-distribution` (ETF
  round-trip identity). Proptest already a workspace dep.
- **`proper_statem` / `proper_fsm` stateful unlock** requires
  `erlang:trace/3` in addition to `apply_fun`. Document the two-
  phase dependency.

# Erly consumption (Phase 8b -- DREAM-could-consume-but-doesn't)

Net-new erly crates DREAM should consume for v0.6. Each names a
specific v0.6 use case + wire-up location.

- **`erly-cookie`** -- `daemon_cmd.rs:448` cookie fallback. Wire
  `ensure_default()`. (Already named under known-fix-locations.)
- **`erly-rpc-tokio`** -- `rpc:call/4` substrate. Wire in
  `dreamvm-distribution`. (Already named under ERLY-OWNED.)
- **`erly-io-host-core`** -- substrate-generic `io_protocol`
  group-leader host. Required for distributed `io:format`,
  `rpc:call` output capture, eunit io capture. Wire into a new
  `dreamvm-bif-io` or fold into `dreamvm-host-runtime`.
- **`erly-erpc-host-tokio`** -- erpc `SPAWN_REQUEST` handler.
  Required for `erpc:call/4` (Elixir's default RPC). Wire into
  `dreamvm-host-runtime`.
- **`erly-dist-pool-tokio`** -- async multi-peer connection pool
  + reconnect + fan-out. Wire into `dreamvm-node`. Solves the
  auto-reconnect + `DistInboxRouter` items.
- **`erly-trace-events`** + **`erly-tracer-client`** -- OTP binary
  trace file reader + IP-tracer client. Wire into new `dreamvm-
  trace` crate.
- **`erly-fprof-tokio`** + **`erly-eprof-tokio`** +
  **`erly-msacc-tokio`** + **`erly-cprof-blocking`** +
  **`erly-cover-blocking`** -- profiling/coverage async clients.
  Wire into new `dreamvm-bif-runtime-tools`.
- **`erly-crashdump`** -- OTP `erl_crash.dump` reader. Wire into
  future `dreamvm-crashdump` for OTP-text crashdump emit
  alongside CBOR.
- **`erly-process-info-tokio`** + **`erly-system-info-tokio`** --
  async cross-node introspection clients. Wire into
  `dreamvm-host-runtime` for cluster-ops queries.
- **`erly-persistent-term-tokio`** -- async cross-node
  `persistent_term` queries. Wire into `dreamvm-host-runtime`.
- **`erly-global-tokio`** -- async `global` registered-name
  queries. Wire into `dreamvm-host-runtime`.
- **`erly-anchor-tokio`** -- peer-side cleanup-on-disconnect.
  Required for tracing teardown on observer disconnect.
- **`erly-net-kernel-tokio`** -- async client for `net_kernel:
  get_state`, `connect_node`. Wire into `dreamvm-node`.
- **`erly-code-host-core`** -- substrate-generic `code_server`
  host. Required when peers query DREAM's code server via
  `{code_call, Pid, Req}`. Wire into `dreamvm-host-runtime` or
  new `dreamvm-bif-code-host`.

## Erly-side roadmap items DREAM should track

- **`erly-etf` is the leading 1.0 candidate per erly's plan.**
  `dreamvm-etf` + `dreamvm-distribution` + `dreamvm-bif-erlang` +
  `dreamvm-loader` all depend. Ensure DREAM's thin wrappers are
  clean before erly-etf hits 1.0 (Hyrum's Law kicks in).
- **`erly-sys` oracle is the last unfinished ADR-0008 oracle**
  per erly's plan. DREAM's `sys:get_state`/`replace_state`/
  `get_status` items depend. Watch for the oracle to clear.
- **Phase 9.5 capability triplets active in erly** (`erly-code` +
  `erly-code-blocking`, `erly-port-info` + `erly-port-info-
  blocking`). When erly ships `erly-code-blocking`, DREAM's
  `dreamvm-host-runtime` should pick it up rather than
  reinventing the wire codec.

## Erly crates NOT to consume (preempting future questions)

- `erly-node-blocking`, `erly-erldist-blocking`, `erly-dist-pool-
  blocking`, `erly-rpc-blocking` -- blocking-runtime variants;
  DREAM is tokio.
- `erly-genserver-*`, `erly-supervisor-host-*` -- DREAM runs OTP
  `.beam` files through interp; consuming Rust-native gen_server
  hosting would bypass interp + break BEAM-compat.
- `erly-erl-ast`, `erly-erl-rewrite`, `erly-core-erlang`,
  `erly-spec*`, `erly-types*` (direct) -- static-analysis tools;
  only earn place if Tier 2 JIT triggers.
- `erly-cluster*` (full surface) -- operator control-plane tools,
  not node-participant. DREAM is a participant.
- `erly-mnesia`, `erly-dets`, `erly-disk-log`, `erly-ets-snapshot`
  -- offline file readers, not runtime modules. (DREAM
  implements mnesia/dets BIFs and lets the `.beam` run.)

# Crate organization (new + split + branched)

The v0.6 scope surfaces several real workspace shape changes. Each
needs a scope doc first per ADR 0005, then the skeleton + code.

## New crates

- **`dreamvm-trace`** (layer 6/7). Owns trace flag types, trace-
  event emission helpers used at dispatch sites, IP-tracer port
  resource type, per-MFA match-spec entry storage, `call_time` +
  `call_count` accumulators. `dreamvm-bif-erlang` exposes the
  BIF surface that delegates. Substrate prerequisite for Chain B
  (`:dbg`, `:recon`, `:fprof`, `:eprof`, `:cprof`, `:redbug`,
  `observer_cli`). Land the scope doc + skeleton before
  `erlang:trace/3` work begins.
- **`dreamvm-bif-runtime-tools`** (layer 6). Wraps `erly-fprof`,
  `erly-eprof`, `erly-msacc`, `erly-cprof`, `erly-cover` exposing
  them as BIF surfaces matching the OTP `runtime_tools`
  application boundary. Isolates the erly profiling deps from
  the rest of the BIF tree.
- **`dreamvm-compat-bins`** (layer 8). Umbrella crate for the
  compat-binary tree: `erl`, `erlc`, `iex`, `elixir`, `mix`,
  `gleam`, `epmd`, `heart`, `run_erl`, `to_erl`, `erl_call`,
  `escript`. Each as a `[[bin]]` target. Shared code: vm.args
  parsing, `~/.erlang.cookie` lookup, `$ROOTDIR` resolution,
  env var forwarding. Can split into per-binary crates if any
  individual binary grows substantially.
- **`dreamvm-bif-zlib`** (layer 10). NIF surface for `zlib.beam`
  (open/close/deflate/inflate/compress/uncompress/zip/unzip/crc32/
  adler32). Mirrors `dreamvm-bif-crypto`/`-jiffy`/`-asn1`
  pattern. Unblocks `.ez` archive loading, `term_to_binary
  [compressed]`, HTTP gzip middleware.
- **`dreamvm-bif-prim-buffer`** (layer 10). NIF surface for the
  `prim_buffer` module. Unblocks `file:read_line` and buffered
  file I/O via `prim_file.erl`.

## Crate splits

- **`dreamvm-sched` god-object decomposition** (already v0.6-IN
  under Substrate / scheduler readiness; this entry names the
  shape). Split into:
  - `dreamvm-sched` -- run loop, scheduler pool, reductions,
    timers, BIF dispatch surface.
  - `dreamvm-env` (new, layer 7) -- code server, atom table,
    module table, ETS registry (everything the dispatcher reads
    but the scheduler doesn't drive).
  - `dreamvm-controllers` (new, layer 7) -- ApplicationController,
    AcDispatch, BootExecutor. Could collapse into `dreamvm-sched`
    if the boundary feels artificial; better to split first and
    merge later.
  - Land **before** multi-scheduler (Chain S) because multi-
    scheduler will lock more state than it should without the
    decomposition. Promotes this from "post-1.0 refactor" to
    "v0.6 substrate prerequisite."

## Crates to branch (mirror ADR 0012 pattern)

- **`dreamvm-types`** (84-line scope doc, v0.6-CONTINGENT). Built
  for JIT Tier 2 which only lands if the perf bar demands it.
  Same posture as `dreamvm-application` pre-ADR-0012: built for
  a path we're not currently walking. Recommendation: move to a
  `tier2-prep` branch, remove from `main`, re-pull if/when the
  perf measurement triggers Tier 2 work. Needs an ADR (mirror
  ADR 0012's shape; "Sunset `dreamvm-types` until Tier 2
  measurement").

## Crates to audit

- **`dreamvm-etf` vs `erly-etf` overlap.** DREAM ships
  `dreamvm-etf` alongside the `erly-etf` it consumes. Why both?
  Extensions may belong upstream in erly; or the DREAM-side
  extensions wrap DREAM's `Repr` types and stay here. Research
  thread: walk `dreamvm-etf` exports and decide per-symbol:
  upstream / DREAM-side / merge into `dreamvm-distribution`. Not
  blocking v0.6 but worth a clean-up pass when other distribution
  work touches it.

## Crates NOT to split (preempting future questions)

- **`dreamvm-bif-erlang` (765-line scope doc).** The inventory-
  based `#[bif]` dispatch (ADR 0003) makes implementation-crate
  location invisible to callers. Splitting `erlang:*` BIFs
  across `-process`/`-system`/`-term`/`-time` doesn't change
  behaviour; it just fragments discovery. Per `simplicity.md`
  ("single-user abstraction = costume"), this is a costume.
  Defer.
- **`dreamvm-interp` (935-line scope doc).** A crate split is
  larger than the `dispatch_loop` modularization already
  classified as OUT (simplicity work, not BEAM-compat). Defer.
- **`dreamvm-distribution` (632-line scope doc).** No accreted
  pain yet. Defer.

# Concrete v0.6-IN items with known fix locations

Surfaced by the Phase 8 audits + reframe session; small enough that
the diff location is named.

- **`~/.erlang.cookie` auto-read.** `crates/dreamvm-cli/src/
  daemon_cmd.rs:448` reads
  `config.cookie.clone().unwrap_or_default()`, falling back to
  `""` when no cookie is configured. This silently breaks dist
  with any node that auto-generated its cookie. Fix: when the
  config cookie is `None`, call `erly_cookie::ensure_default()`
  (which OTP's `erl` does) or `erly_cookie::read_default()` (read-
  only). Adds `erly-cookie` dep to `dreamvm-cli` Cargo.toml. Real
  design call: do we auto-create like OTP does, or read-only?
  Recommend `ensure_default` to match BEAM muscle memory.
- ~~**Stale `counters` entry in compat-matrix.**~~ CLOSED. Matrix
  updated: `counters` and `atomics` both marked faithful with full
  BIF surface listed. Residual: `cargo xtask check-compat-matrix`
  lint (cross-checks matrix against BIF table) is still open.
- **Commit SHA references in durable scope docs.** Per CLAUDE.md
  policy, SHAs in scope docs / ADRs / plan.md / stewardship docs
  rot on rebase. Sweep: `dreamvm-bif-erlang.md` (iter 47-52
  headers reference SHAs), `dreamvm-interp.md` (A1a/A1b/A1c
  chunk references). Replace with semantic references (chunk
  name + behaviour, not SHA).
- **`dreamvm-bif-pg` `block_on` (false positive).** The Phase 8
  audit flagged this as a substrate smell; on re-verification it
  is the K1-correct off-slot fallback (in-slot returns
  `BifReturn::Trap`; off-slot block_on for tests / HO-BIF re-
  entry). NO action needed; documented here so future audits do
  not re-raise.
- **Hardcoded `BifRef::new(<int>)` sweep.** The `#[bif]` inventory
  migration broke the JIT test that hardcoded `BifRef::new(0)` for
  `erlang:+/2`; the same pattern may exist in production code or
  other tests. Grep `BifRef::new\(` workspace-wide and reclassify
  each. Likely small but worth doing as a cohesive audit so a
  silent wrong-BIF dispatch in some other path is not waiting to
  fire.
- **`debug_assert!` masking release-build silent corruption.** The
  `gc_bif2` arity check at `dreamvm-interp::lib.rs:7606` is a
  `debug_assert!`. In release builds it compiles out and the
  mis-dispatched BIF runs with wrong arity, producing garbage
  silently. Whole class: any `debug_assert!` that is the only
  guard against a silent-corruption path should be promoted to
  hard `assert!` (acceptable runtime cost) or to a typed-system
  invariant. Audit pass: grep all `debug_assert!` in
  `dreamvm-interp`, `dreamvm-sched`, `dreamvm-bif-erlang`,
  `dreamvm-jit-cranelift`; classify each as guard-against-
  programmer-error (keep) or guard-against-silent-corruption
  (promote).

# Cross-cutting design observations

Surfaced during the v0.6 reframe; not work items per se but bias
future chunk selection.

- **The "stub returns wrong value silently" class of bug** is the
  recurring trap. Across the audits, ~12 instances surfaced:
  `~/.erlang.cookie` empty-string default, `-mode` hardcoded
  `embedded`, `prim_tty:isatty/1` hardcoded `true`, `ssl:setopts`
  silent-ignore, `inet:setopts` silent-ignore, `process_info(P,
  status)` always `running`, `process_info(P, dictionary)` always
  `[]`, `process_info(P, reductions)` always `0`,
  `process_info(P, heap_size)` always `0`, `process_flag(monitor_
  nodes)` returns `0` (not real count), `ssl:getstat` returns all
  zeros, `crypto:supports` advertises unbacked algorithms. Each
  is "accept and return plausible value" rather than "fail
  honestly." The pattern is invisible without testing because no
  exception fires. **Discipline:** when adding or auditing a BIF,
  the decision tree is (a) implement real semantics, (b) return
  honest error (`badarg`, `not_implemented`), or (c) document the
  stub and add a sweep entry -- never silently lie. Add a v0.6
  audit pass: grep every BIF body for hardcoded literal returns +
  silent-accept patterns; classify each as real / honest-error /
  documented-stub.
- **v0.6 backlog clusters are not dependency-sequenced.** Many
  v0.6-IN items are gated on other v0.6-IN items: multi-scheduler
  substrate is a prerequisite for K3 reduction model, GC root-set
  narrowing, signal queue MPSC, per-VM isolation; term repr
  (bit-level binaries) blocks several `bs_*` opcodes; `apply_fun`
  external-fun trap path unblocks telemetry intercept removal;
  trace BIF substrate unblocks `:dbg` / `:fprof` / `:eprof` /
  `:cprof` / `recon` / `redbug`. The flat-cluster shape of the
  backlog does not make these chains explicit. **Recommendation:**
  before the first serious v0.6 chunk, build a dependency DAG
  (could be a separate doc, `docs/process/v0.6-sequencing.md`,
  or annotations within `backlog.md`). The right first chunk is
  the one with the most downstream blocked items, not the one
  closest to ready.
- **Pre-1.0 worktree dirs accumulate.** From the prior session-
  context summary: 24+ locked worktrees at `.claude/worktrees/
  agent-*`. Housekeeping; should be cleaned periodically. Add a
  `cargo xtask clean-worktrees` recipe (or a `just` target) that
  prunes worktree directories whose underlying branches have
  merged.
- **Memory entries for v0.5 / closed phases accumulate.** Memory
  at `~/.claude/projects/-home-devuser-projects-dreamvm/memory/`
  has substantial v0.5-era project entries (`v0_5_phase6_3_*`,
  `v0_5_replan`, etc.) that are now archaeology under v0.6 framing.
  They are not actively wrong but they are noise. Consider a memory
  groomng pass: archive (or delete) v0.5 phase-3 / phase-4 / phase-
  6.3 entries; keep `v0_4_phase2_audit_triage` (durable methodology),
  `v0_4_post_ship_cleanup` (durable methodology), and `v0_6_reframe`
  (current state).

# Migration documentation (v0.6 pre-ship)

User-facing documentation gaps surfaced by the Phase 8 brainstorm.
These do not gate the v0.6 code work but block external evaluators
and BEAM-user migration.

- **"How to install DREAM" guide.** Nothing exists today. At
  minimum: `cargo install dreamvm-cli` developer path; the
  compat-binary tree install path once that ships; the
  `mise install dream@0.6` flow once the plugin ships.
- **"Known limitations for BEAM users" page.** Standalone single-
  page summary of what is not yet supported. The compat matrix is
  too granular; the backlog is internal. This is the page a
  developer lands on when evaluating DREAM.
- **"DREAM crashdump vs OTP crashdump" note** in the diagnostic
  runbook. CBOR vs text format; `crashdump_viewer` cannot read
  DREAM dumps; explain the divergence + the `jq` workflow.
- **"VM tuning guide" standalone doc.** Maps `vm.args` `+P` /
  `+Q` / `+S` / `+M*` / `+h*` flags to what DREAM honors. An
  operator coming from a `+P 1000000 +Q 65536` background has
  no roadmap today.
- **"Hot upgrade workaround"** section in `mix-release-guide.md`.
  Until `release_handler` / appup is implemented, document the
  rolling-restart procedure (drain connections, restart with new
  code, reconnect via `seed_nodes`) and the blue-green pattern.
- **`mix test` against DREAM** explicit empirical scenario entry
  (currently covered only by the broader Mix research thread).
  Distinct blockers: `apply_fun` for ExUnit, `telemetry` for
  instrumented tests, `code:load_binary/3` for `meck`.
- **`mix profile.fprof` / `eprof` / `cprof` / `tprof`** migration
  guide. Cross-link to backlog entries; document that these need
  the trace BIF substrate first.
- ~~**`compat-matrix` stale entries refresh.**~~ CLOSED. `counters`
  and `atomics` rows updated to faithful with full BIF surface.

# v0.6-CONTINGENT -- gated on perf bar

Lands only if `docs/stewardship/performance-bar.md` measurement
says it does. "We might need this someday" is not a trigger.

- **JIT Tier 2** (type-specialized dispatch) + `dreamvm-types`
  lattice consumer. Trigger: Tier 1 + LatencyPolicy +
  multi-scheduler does not meet the perf bar.
- **JIT y_stack model port** -- only if JIT grows cross-catch
  unwinding.
- **JIT reduction accounting (Tier 1)** -- correctness item
  (currently 0 reductions = JIT can spin infinitely). **IN, not
  CONTINGENT** despite living in JIT scope.
- **JIT `BifReturn::Trap` shim correctness** -- correctness;
  same. **IN.**
- **X-register file scale** (NaN-boxing / tagged pointer rep).
  Trigger: per-proc memory floor (32KB * 10k = 320MB) appears in
  perf bar.
- **CATree ETS backend.** Trigger: concurrent ETS contention
  appears under multi-scheduler.
- **Lock-free atom-table read path** (hazard-pointer). Trigger:
  atom intern throughput in profiles.
- **HAMT transition for maps > 32 entries.** Functionally
  correct today; performance diverges on large maps. Trigger:
  Phoenix.Presence with many users in perf bar.
- **`decentralized_counters` for ETS.** Trigger: counter
  contention.
- **TLS session resumption.** Correctness-acceptable; trigger:
  high-connection-rate deployment.
- **Acceptor pool single-mutex.** Phase 6.2 fix deadlock;
  scale-out remains. Trigger: load characterisation.
- **Per-pool GC variation.** Trigger: pool-policy diversity in
  scheduler design.
- **`unsafe-gc` arena, `unsafe-threaded-dispatch`, `unsafe-
  mailbox-linked-list`.** Per ADR 0009: feature-gated, default
  off, requires criterion evidence >=20% improvement on a
  realistic workload.
- **`compile_pattern/1` Aho-Corasick** (currently naive).
  Trigger: multi-pattern matching in perf bar.
- **Proportional reduction costs** for `crypto:hash` on large
  inputs.
- **Streaming / mmap `.beam` load path.** Trigger: load time in
  benchmarks.
- **`SelectVal` Box<[...]>** vs Vec. Trigger: criterion data.

---

# ERLY-OWNED -- route to erly

Primitives DREAM consumes via thin wrapper. When v0.6 surfaces
the gap, route to erly's backlog.

- `:erpc` / `rpc:call/4` -> `erly-rpc-tokio`.
- `.boot` `$ROOT` resolution -> `erly-boot-script`.
- `:fprof` -> `erly-fprof`, `erly-fprof-tokio`.
- `:eprof` -> `erly-eprof`, `erly-eprof-tokio`.
- `:msacc` -> `erly-msacc`, `erly-msacc-blocking`, `erly-msacc-
  tokio`.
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
`docs/process/plan.md` *Last completed* or erly `main`; do not
assume the prep is in place from this doc alone).

---

# v0.6-OUT -- explicitly out of scope

Named here so a cold pickup sees what we declined. Not deferred;
permanently out of v0.6.

- **Multi-tenant primitives.** Per-tenant atom partitioning,
  ETS quotas, reduction budgets, sandbox policies, audit log.
  Out entirely. Revisited from external sources if DREAM ever
  serves a multi-tenant deployment shape.
- **WASM, embedded microcontroller, unikernel.**
- **DREAM-specific OpenTelemetry stack.** Telemetry handlers
  fire correctly per BEAM contract; new DREAM-shaped surfaces
  are out.
- **C NIF ABI compatibility.** Curated Rust reimplementation
  remains the strategy; per-NIF surface ships as needed.
- **Reimplementing every OTP module from scratch.** DREAM
  consumes the OTP `.beam` files where possible; native fast
  paths only where measured.
- **`gen_sctp:*`** unless a consumer appears. SCTP is rare on
  Linux production; the real consumer is almost never present.
- **wxErlang GUI bindings.** Headless only.
- **`mFn:M:F/A`** for proprietary VM extension hooks.

Reclassified from OUT to CONTINGENT (the "no consumer" deferral
didn't hold up to scrutiny -- the consumers are real, just not
on the v0.5 acceptance path):

- **`:mnesia`** -- previously OUT. Reclassify CONTINGENT (trigger:
  any application using mnesia for state). Some OTP applications
  (`:ssh`, legacy `gen_server` patterns, distributed-Erlang
  examples) depend on it indirectly via `disk_log` -> `dets` ->
  mnesia. The deferral is fine but should not be hard OUT.
- **`:ssh` + `:ssh_sftp`** -- previously OUT. Reclassify
  CONTINGENT (trigger: any operator who wants SSH-based
  introspection or any application using SSH for ops access).
  Many production OTP deployments use `:ssh` for remote shell;
  RabbitMQ's management plugin uses it; build tools use it.
- **Atom GC** -- previously OUT under multi-tenant scope.
  Reclassify CONTINGENT (trigger: production node with
  long-running adversarial input). Any long-running BEAM node
  accumulates atoms via `binary_to_term`, dynamic compilation,
  distributed term reception. Default `+t 1048576` limit is real
  and breachable; the single-tenant-trust justification only
  holds if you reject untrusted ETF input. Real risk for v0.6
  production deployments.
- **Adversarial bytecode hardening (single-tenant resilience).**
  Previously OUT, framed as multi-tenant. Reclassify
  CONTINGENT (trigger: any production deployment loading
  bytecode from non-trusted sources -- a Phoenix dep, a hot
  upgrade, a downloaded plugin). Multi-tenant isolation is out;
  basic resilience against a misbehaving `.beam` (malformed
  opcodes, corrupted chunks, infinite-loop in load) is not.
  Per `resilience.md`: "DREAM is user-facing infrastructure; a
  crashing VM is worse than a typed error."

---

# Research threads (dispatch as backlog thins)

The anti-coast mechanism. When `plan.md` *Now* + *Up next* + the
regular backlog above are exhausted, the loop dispatches a
research thread BEFORE declaring done. Each thread is a named
lead that surfaces net-new backlog entries. Threads are refilled
by the work they uncover.

## 1. Stdlib coverage sweep
Enumerate every module + exported function in OTP 28.3 stdlib
(`erts/preloaded/`, `lib/stdlib/`, `lib/kernel/`). Cross-check
against DREAM's coverage (BIFs registered in `BifTable` + auto-
loaded `.beam` modules). Surface unmet entries.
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
dbconnection, presence under heavy churn. Surface the next BIF
cliff. Previous round (`float_to_binary` family,
`binary_to_integer`) landed in v0.5.
Trigger: after each previous round lands.

## 5. OTP-version-bump dry run
Pin OTP 29 in a side branch; regenerate oracles; run all DREAM
tests against the bumped version. Surface every divergence.
Trigger: when OTP 28 -> 29 question becomes ripe (likely Phoenix-
dep forcing).

## 6. Perf bar measurement sweep
Run the v0.6 perf workloads (Phoenix LiveView under load, ring/
fib/sieve/gen_server/ets compute, dist throughput, cold start)
against current main. Record numbers. The gap to OTP defines
whether contingent items (JIT Tier 2, X-reg scale, CATree, etc.)
land.
Trigger: after substrate cleanups land; rerun on each substrate
chunk.

## 7. Cluster ops smoke
Drive `release_handler` rolling upgrade across 3 nodes; net
partition + heal; node drain; dynamic add / remove. Surface every
gap in BEAM-shaped cluster primitives.
Trigger: after `release_handler` scaffolding lands.

## 8. rebar3 / hex empirical loop
Erlang-native build flow: `rebar3 new`, `rebar3 compile`, `rebar3
shell`, `rebar3 eunit`, `rebar3 ct`, `rebar3 release`. Surface
every break for Erlang-native projects (distinct from the Mix
loop in thread 2).
Trigger: after compat-binary phase lands.

## 9. Dialyzer / typer empirical
Run dialyzer over a real Phoenix application using DREAM as the
runtime. Surface every break in the PLT build + analysis flow.
Trigger: after dialyzer scoping pass lands.

## 10. Common Test empirical
Run a real OTP application's `common_test` suite via `ct_run`
against DREAM. Surface every break.
Trigger: after ct_run scoping pass lands.

## 11. Stress / soak
Run a representative Phoenix app for N hours under sustained
mixed load. Watch for memory leaks, file-descriptor leaks,
process-table growth, atom-table growth, signal-queue growth.
Trigger: as v0.6 approaches readiness; gate for the readiness walk.

## 12. Migration documentation smoke
Walk the BEAM-user-to-DREAM migration path with the
`docs/dream-toml-schema.md`, `docs/mix-release-guide.md`,
`docs/operator-observability.md`, etc. Surface every doc gap.
Trigger: pre-1.0 sweep.

Each thread can be extended with more leads as the work uncovers
them. New threads added here as the project encounters new
question categories.

---

# Design smells -- worth a review pass

Patterns surfaced across the v0.6 reframe + audits. Each may
indicate something structural worth revisiting; not all need
immediate action but each warrants a deliberate look during the
next substrate touch.

## Stub-returns-wrong-value class (~12 instances)

Already named in the cross-cutting observations above. The deeper
fix is a discipline: when adding or auditing a BIF, the decision
tree is real-semantics / honest-error (`badarg` / `not_implemented`)
/ documented-stub-with-trigger -- never silently lie. Adding a
new audit pass to grep every BIF body for hardcoded literal
returns + silent-accept patterns; classify each.

## `debug_assert!` masking release-build silent corruption

Surfaced when the `gc_bif2` arity check (`debug_assert!`) compiled
out in release and would have silently dispatched a wrong-arity
BIF. **Rule:** a `debug_assert!` that is the only guard against a
silent-corruption path should be promoted to hard `assert!`
(acceptable runtime cost) or to a typed-system invariant. Audit
pass: grep all `debug_assert!` in interp / sched / bif-erlang /
jit; classify each as guard-against-programmer-error (keep) or
guard-against-silent-corruption (promote).

## Process flags stored-but-ignored

`process_flag/2` accepts ~6 flags that DREAM stores on the Process
struct but does not act on (`priority`, `error_handler`,
`async_dist`, `fullsweep_after`, `min_bin_vheap_size`,
`max_heap_size`, `message_queue_data`). Read-back via
`process_info/2` returns the stored value; behaviour does not
change. Each is a separate BEAM-observable contract that real OTP
code relies on. The pattern is a single design choice ("accept the
flag, defer the wiring") repeated in many places; the cumulative
effect is that several `process_flag/2` semantics are silently
wrong. Fix as a coherent batch under the Process model cluster.

## `on_load` execution gap CLOSED (v0.6 G1)

Previously detected but not executed. The gap was the single most
undersold correctness issue: "module loaded but state never
initialized" surfaced as cryptic downstream errors that looked like
BIF bugs. Now resolved: `Scheduler::run_on_load_for_module` runs
the hook in a spawned process before the module becomes visible.
Modules that use `on_load` for state init (`crypto`, `re`,
`persistent_term`-writers, `prim_file`, `atomics`, etc.) now
initialize correctly.

## `apply_fun` substrate complexity smell

The trap+resume substrate landed across a long arc (#4, #5, #54,
#84, #135) and there's residual complexity. The shape where
DREAM tries to fit BEAM's process-yield semantics into Rust async
is fundamentally lossy: trap futures wrapped in `tokio::spawn`,
noop wakers polled at slot entry, the `ApplyFunCall` continuation
sub-enum, the `pending_apply_fun: Vec<PendingApplyFun>` LIFO
stack for nested HO BIF reentrancy. Each piece was added for a
real reason; the aggregate is fragile (see the JIT shims.rs
ApplyFunCall fix needed during the post-reframe sweep). **Worth a
design review** when the next substantial substrate touch comes
through: is there a cleaner shape that doesn't try to mirror BEAM
semantics through Rust async? Or should the trap protocol grow a
clearer state machine? Not urgent but worth flagging.

## `BifReturn` / `Result` pattern-match fragility

The unsafe-jit shims missed wrapping `BifReturn::ApplyFunCall` in
`Ok(...)` because the scrutinee type was nested
(`Result<BifReturn, Exception>` not `BifReturn`). The compiler
caught it behind a feature flag but only at compile time; the
safe path was correct and the feature-gated path drifted. **Smell:**
the `BifReturn` enum has 3 variants (`Term`, `Trap`, `ApplyFunCall`)
all wrapped in `Result`, giving 4 effective shapes to match. Real
maintenance burden every time a new BIF dispatch site is added.
Consider: is `BifReturn` the right type, or should the trap +
apply-fun paths surface differently (e.g., via separate dispatch
methods on `BifTable`)?

## `erts_internal:*` undocumented surface

The audit hit a wall here. `erts_internal` is OTP-internal by name
but real OTP `.beam` code calls it heavily. DREAM stubs many of
its BIFs and silently returns plausible defaults. The truth-source
is `lib/kernel/src/erts_internal.erl` + the C BIF table in
`erts/emulator/beam/bif.tab`. Worth a one-time enumeration: every
exported function in `erts_internal`, classified as DREAM-
implemented / DREAM-stubbed / DREAM-not-implemented. Outcome
feeds the BIF gap-fill cluster.

## "Single-tenant correct" assumption masking real bugs

Phase 3 scrubbed multi-tenant timeline framing throughout the
docs. But several `// single-tenant is fine` comments in the code
mark spots where the assumption may not actually hold. Examples:
`persistent_term::STORE` is single-process-wide (breaks multi-VM
tests); `async_bif::CURRENT_PID` thread-local (breaks if two
schedulers run on the same thread); `socket_delivery::REGISTRY`
process-wide static (same hazard). Each was "single-tenant
acceptable" in isolation; together they're a class of multi-VM
test-isolation hazards that arrive long before any actual
multi-tenancy. Sweep + reclassify as per-VM isolation work
(already in the Substrate cluster).

## Daemon argv-parsing pipeline has too many entry points

`dreamvm-cli daemon` ingests state via at least four paths:
`erly-config::parse_vm_args` (vm.args file), explicit
`--name`/`--cookie`/`--log-level` CLI flags, the trailing `-- -X`
passthrough re-shaped through the same vm.args parser, `--sys-
config` + `--boot-app` for ETS seeding, `dream.toml [...]` keys,
env vars (`DREAM_COOKIE`, `ERL_COOKIE`, etc.). Each was added for
a real reason; the aggregate is many paths to the same state with
different precedence rules. Consider a documented unified config
pipeline (or at minimum a precedence table) before adding the
next set of v0.6 knobs (`+P`, `+Q`, `-shutdown_time`, etc.).

## ETF dual-crate (`dreamvm-etf` + `erly-etf`)

Already in the *Crate organization* cluster as an audit item.
Surface here because it's a structural concern -- why does DREAM
ship an ETF crate alongside an erly ETF crate it consumes?

# Methodology / cross-session observations

Not work items; design lessons that should bias future decisions.
These accumulated through v0.1-v0.5; they remain useful but are
not v0.6 backlog entries.

- **Bias substrate-decision-time toward smoke-test discipline.**
  `docs/process/smoke-test-discipline.md` is underused. "If I
  move trap state onto Process, what does a Phoenix-dev persona
  see differently?" pulls UX concerns earlier than the empirical
  loop.
- **Multi-scheduler-readiness audit on each substrate change.**
  Every substrate refactor asks: "would this be different if I
  knew multi-scheduler was coming v0.6?" Bias the simpler
  refactor that way.
- **Minimal-daemon test rigs.** A minimal-daemon harness that
  exercises the run-loop + a single trapping BIF + dist accept
  without booting LiveView catches substrate bugs in minutes
  instead of full sessions.
- **Re-examine the BIF intercept-vs-auto-load boundary.** Each
  intercept (ssl, gen_tcp, logger, io) is a future divergence
  risk. Intercept fewer things; lean on auto-load + trap
  substrate. Native intercepts for hot paths only when measured.
- **Intercept-shadows-real-code is recurring design debt.**
  Each new intercept declares its trigger-to-remove in the
  comment; each removal measures the boot stays green after.
- **Intercepts can mask MISSING FIXTURES.** Before deferring an
  intercept removal as "blocked on substrate," try removing
  against a test VM with the OTP modules the intercept would
  call preloaded. Cheaper than profiling, often dispositive.
- **Parallel worktree dispatch needs a shared base commit.**
  Rebase each worktree onto the current main HEAD before
  dispatching agents; otherwise cherry-picks hit conflicts.
- **"No internal consumer yet" is not a valid deferral reason
  for BEAM-compat behaviour.** The audience is `.beam` files
  compiled by real Erlang / Elixir / Gleam, not DREAM's own
  roadmap.
- **Sync `Handle::block_on` in a BIF body is a substrate smell.**
  Freezes every other BEAM process. For sync syscalls, use
  `std::net`; for genuine async, use `trap_io`.
- **Wholesale rewrites must port forward existing fixes.** Any
  non-trivial rewrite that touches the same surface as a recent
  load-bearing fix should grep for the fix's symbols before
  submitting; the fix's commit should land a unit test that
  pins it.
- **Bad-BIF-in-supervised-process cascade is a real diagnostic
  trap.** A symptom of "WS silent for 60s" can root-cause as a
  match-spec gap raising badarg 4 layers up in the supervision
  tree. When WS / response-path latency is the visible symptom
  and dist traces clean, search the daemon log for repeated
  `[error]` from gen_server termination before assuming substrate.
- **Test-fixture identity must be cluster-unique, not VM-unique.**
  Anything that crosses node boundaries must include `node()` or
  `System.system_time/1` to be globally unique;
  `System.unique_integer([:positive])` is per-VM.
- **LV `handle_info` for `Phoenix.Socket.Broadcast` suppresses
  the channel auto-forward to WS.** When a LV intercepts a
  broadcast event, the channel's fastlane is bypassed; cross-node
  LV test assertions should target rendered diff content, not
  the underlying `Phoenix.Socket.Broadcast` shape.
- **Match-spec gaps surface as restart-loop crashes, not loud
  BIF failures.** Crashes inside gen_server hot paths get
  rate-limited by logger; symptoms look like flakes.
- **CWD drift silent merge failure.** After worktree-agent runs,
  shell CWD drifts; `git merge --ff-only <branch>` from a
  worktree dir returns "Already up to date" silently. Prefer
  `git cherry-pick <sha>` and verify with `pwd && git log`
  before each merge batch.

---

# Standing background threads

Ongoing context; each awaits a forcing function.

- **Phase 3-5 empirical loop.** The probes at `crates/dreamvm/
  tests/phase{3,4,5}_*_boot.rs` are now on the regular gate
  (un-ignored by Chain A infrastructure commit). They serve as
  regression guards for the OTP boot path.

- **Erly drift watch.** `../erly` changes under us; build breaks
  on upstream API drift are expected -- accommodate minimally
  on the dreamvm side, do not fix erly, route genuine erly
  concerns to the erly workspace.

- **North star (post-v0.6).** Pure-Rust single-binary DREAM =
  erly's OTP-service hosts (on `NodeSubstrate` seam) + DREAM's
  VM substrate. See ADR 0011, `docs/stewardship/erly-boundary.md`,
  `docs/crates/dreamvm-node-substrate.md`. v0.6 ships on the
  OTP-faithful path; convergence is a 1.x or 2.0 program.
