# DREAM plan

The rolling plan: *Now* plus the immediately-next item. Past items
are pruned; the doc stays small because the loop reads it every
session.

The **durable queue** -- decided-but-not-yet-done work behind *Now*
-- lives in `backlog.md`, not here. **Per-crate engineering detail**
lives in each crate's `docs/crates/<name>.md`. This doc carries
neither; it names the current work-unit and points at the others.

Target: <=250 lines. A growing backlog is `backlog.md`'s problem,
not a reason to bloat this doc.

See `loop.md` for how to update this file.

## Update protocol

- *Now* is **only** in-progress work plus the immediately-next
  item. Not a running history of the milestone.
- *Last completed* is **capped at one item** and overwritten on
  each chunk completion -- not appended to. The git log is the
  canonical history.
- A "chunk" is the DoD-reaching unit, not the commit.
- *Recent discoveries* gets distilled and emptied at each loop
  step. A non-empty section after a commit means the loop was not
  followed.
- Queued work behind *Now* goes to `backlog.md`. *Open questions*
  is for genuinely-undecided items only.

## Where DREAM is

**v0.5 shipped.** Phoenix LiveView clustered (3 nodes, PubSub +
Presence, TLS, hot reload) passes on `main`. The headline
acceptance is green.

**v0.6 is the current target.** Production-grade BEAM replacement:
full OTP parity (no known incompatibilities), comparable-or-better
performance vs C BEAM on the named workloads, empty BEAM-shaped
backlog. 1.0 follows v0.6 per ADR 0007. See
`docs/design/02-roadmap.md` for the full v0.6 scope and
`docs/process/backlog.md` for the v0.6 work queue.

The v0.6 backlog was reshaped from the audit; ~200 cross-cutting +
per-crate items grouped into clusters (substrate / GC + reduction
model / term repr / distribution / process model / BIF surface /
stdlib BIFs / network+TLS / crypto / file I/O / code loading / ETS /
OTP application / port / compat-binary tree / observability / test
discipline / reduction-cost model). Some items are CONTINGENT on
the perf bar (JIT Tier 2, X-reg scale, CATree ETS, etc.); some are
explicitly OUT (multi-tenant, WASM, embedded, OTel stack).

## Now

**Next:** `#36` Chain A daemon-path seed reordering. With items 2/3/4
landed (placeholder name + `ac_tab` pre-creation removed, Rust-AC
intercept retired, 4 cascading probes rewired through `ac_tab` lookup,
new acceptance probe un-ignored), the in-process probes pass against
real OTP `application_controller.beam`. The daemon path
(`daemon_cmd::seed_env_table -> seed_sys_config / seed_app_env`) still
writes ETS objects directly *before* `run_start_apps` runs the
synthesized AC kernelProcess, so real AC's `ets:new(ac_tab, ...)` will
`badarg`. Move those seeds into `BootInstruction::Apply(ets:insert)`
emitted after the kernelProcess directive.

## Up next

1. **`#36` Chain A daemon seed reordering.** `seed_sys_config` /
   `seed_app_env` should emit `BootInstruction::Apply(ets:insert)`
   the daemon prepends after the AC kernelProcess directive. Drops the
   pre-AC ETS write that collides with real-AC `init/2`. The
   `dreamvm_application` apply intercept + integration test for the
   `--start dream_acceptance` daemon path will trip on the conflict
   the moment a Phoenix fixture is present in CI.
2. **Per-VM isolation Phase 2.** `dreamvm-resources::socket_delivery::REGISTRY`
   (30+ call sites in inet/ssl/host-runtime; reader tasks spawn
   before slot context exists) + `async_bif::CURRENT_PID` thread-local.
   Both need `Arc<Registry>` threaded through socket BIF call paths
   + reader-task constructors.

3. **Fresh-eyes review on the recent sched / signal / trace / per-VM
   substrate surfaces.** Multiple parallel-agent landings across the
   v0.6 sweep + Phase 9 + Phase 10 haven't been cross-validated.
4. **PortConfig brittle-to-extend cleanup.** Either Default impl +
   struct-update syntax or builder pattern. Next field add (e.g.
   for `{exit_on_close, false}` semantic or `nice` priority) will
   hurt the next set of call sites.

## Last completed

**`#36` Chain A items 2 + 3 + 4 (keystone).** Two commits landed:
sched dropped the placeholder name registration + the `ensure_ac_tab`
pre-creation, then the Rust-AC intercept retired
(`try_intercept_application_controller` +
`dispatch_application_controller` + `AcQuery`/`AcDispatch`/`AcDispatchOutcome`
traits + the dispatch-side helpers + `ProcessBifCtx::ac_query` field
all deleted). The inherent `ApplicationController` methods stay (used
by sched for node-teardown bookkeeping + cluster-ops
`change_application_data` / `config_change`). New
`dreamvm_sched::is_app_running(ets, atoms, caller, app)` helper
performs the OTP `ets:lookup(ac_tab, {application_master, AppName})`
the real gen_server tracks via. The 4 cascading probes
(`phase3_otp_boot`, `phase4_elixir_boot`, `phase5_phoenix_boot`,
`phase6_3_liveview_mount`) now prepend the
`kernelProcess(application_controller, start, [PackedKernel])`
directive and call `is_app_running` instead of the stale
`ctrl.is_running`. phase4/phase5 wrap their `BootExecutor::run` in a
`std::thread::scope` with `BEAM_INTERP_STACK_SIZE` (the real-AC boot
recurses deeper through `apply_fun` + Inspect.Algebra than the
retired Rust-AC intercept). `phase3_otp_ac_kernelprocess_boot.rs`
un-ignored, passes against OTP 29.0.1.

Daemon-path seed reordering (the seeds still write ETS directly
pre-AC; collides with real AC's `ets:new(ac_tab, ...)`) carries
forward as the next sub-chunk.

**`#36` Chain A items 1 + 5 + 6.** Three chunks landed: (1)
`load_app_keys_from_bytes` made `pub` with a typed `AppKeysLoadError`,
new `kernel_app_keys_from_code_path` helper walks the runtime code
path for `kernel.app` -- substrate for the daemon-side preamble. (5)
`daemon_cmd::run_start_apps` now prepends a synthesized
`kernelProcess(application_controller, start, [PackedKernel])`
directive when kernel.app is on the code path and no `.boot` ran;
operators get the OTP-faithful AC boot via `-pa $OTP/lib/kernel-VSN/
ebin`. Added `pack_app_descriptor_etf` helper (ETF wrapper over
`pack_app_descriptor_term`) for the BootInstruction wire format. (6)
`phase3_otp_ac_kernelprocess_boot.rs` acceptance probe added,
`#[ignore]`d pending items 2/3/4 -- documents the green-state
contract: real OTP `register/2`, real OTP `ets:new(ac_tab, ...)`,
intercept-free call path, real `ets:lookup_element` for env reads.
4 new unit tests on the helpers; preflight green.

**Phase 10 backlog grooming + BIF top-up.** Major backlog cleanup
(3551 -> ~1450 lines: removed CLOSED/DECLINED/DONE tombstones, the
"Phoenix-boot session" / "Phase 9 session" / "Phase 8b session"
historical note sections, and stale "X is missing" entries verified
against the codebase). New BIF surface this session: `erlang:dist_ctrl_*`
honest-error stubs (6 BIFs); `code:load_abs/1` + `code:replace_path/2`;
`port` accepts `stderr_to_stdout` open_port option (peer.erl blocker);
`erlang:seq_trace/2` + `seq_trace_print/{1,2}` + `seq_trace_info/1`
with per-process SeqTraceToken state; `erlang:processes_iterator/0`
+ `processes_next/1`; `erts_debug:flat_size/1` + `size/1`;
`erlang:ports/0` + `process_info/1` + `link/2` (B1 agent);
`erlang:check_process_code/{2,3}`; `erlang:monitor(time_offset,
clock_service)` no-time-warp stub; `erts_internal:check_process_code/1`
self-form; `erts_internal:erase_persistent_terms/0` wired through
per-VM PersistentTermTable. Promoted silent-corruption `debug_assert!`
to hard `assert!` in interp gc_bif1/2/3 + sched ApplyFun Q5 + bif-erlang
duplicate-resolver guard. Many "missing" backlog entries verified as
already-landed during the grooming (cookie auto-read, progname synth,
-user peer wiring, longnames intercept, alias_table cleanup, time/date
BIF set, md5/crc32/adler32 + combine forms, system_info time-keys,
purge_module, monitor_node opts, term_to_string Limit). Preflight green
throughout.

**`#36` Chain A keystone -- substrate chunks 1+2 (partial).** OTP
29.0.1 `application_controller.beam` embedded as a `dreamvm-test-
fixtures` fixture (`otp/application_controller`); `pack_app_descriptor_term`
helper added to `dreamvm-sched` (re-exports `AppKeys`, `AppCallback`,
`MaxLimit`) builds the `{application, Name, [{Key, Val}, ...]}` term
that `application_controller:start/1` takes per `systools_make:pack_app/1`.
7 unit tests on the shape; preflight green at every commit. Remaining
work (kernel `AppKeys` from code path, placeholder dereg, `ac_tab`
pre-creation removal, AC intercept retirement, boot-script preamble
re-ordering, acceptance probe) detailed in `backlog.md` under "The
Rust-AC placeholder still active."

**Phase 8b parallel-agent fan-out -- ~30 backlog items closed in one
session.** Agents in worktrees closed: Chain B trace hooks beyond
`call` (return_to / send / recv / spawn / exit / gc -- #obs-1); `+P`
process-cap + `+e` ETS-table-cap + `dist_buf_busy_limit` enforcement
(#res-1/#res-2/#res-3); `public_key` PEM/DER/verify native BIFs
(#pk-1/#pk-2/#pk-3); `erlang:alias/{0,1}` + `unalias/1` (#al-1–3);
ETF Port V4_PORT_EXT round-trip (#et-1); `erlang:split_binary/2` +
`BsMatchCommand::Utf8/16/32` IR + dispatch (#bs-1); `erlang:
system_flag/2` VM-wide spawn defaults + `system_info` read-back
(#sys-1/#sys-2); `erlang:disconnect_node/1` queue-dispatch (#df-2);
distribution FragmentFrame non-fatal (#df-1); `erlang:set_node_flag/2`
+ `nodes/1` all types (#nf-1/#nf-2); `trace/{3,4}` process-BIF
registry wiring; config cluster-ops (#co-1–3) + env-var substitute
fix; `crypto:suspend_process/1` + `resume_process/1` (#sf-2);
`trace_pattern/3 [call_count]` cprof substrate (#sf-3); `crypto:hash
md4` + `supports` advertisement (#sf-1/#sf-4); `process_info` stubs
(heap/memory/gc/status/reductions/dictionary); `process_flag` real
semantics (#ep-3/#ep-4/#ep-5: min_bin_vheap_size doc, backtrace,
save_calls/last_calls); ETS `read/write_concurrency` + `decentralized_
counters` (#ep-1/#ep-2); SSL getstat + controlling_process flush + SNI
sni_hosts (#ssl-1–3); inet UDP dispatch gaps + DNS cache + multicast_if
+ owner-EOL (#if-1–4); system_monitor large_heap/long_gc/long_schedule;
OTP-29 knock-on tests (#ot-1–4); compat-binary FHS + epmd shim + erlc
shim; cgroup-aware defaults (#cg-1–2); .ez archive loading + is_loaded
path tracking (#cs-1/#cs-3). Preflight green.

## Scope decisions (v0.5 -> v0.6 carry-forward)

- **OTP-AC is the boot driver** (ADR 0012). The Rust-AC was
  retired from main; preserved on `rust-ac` branch. Revival
  requires a fresh ADR with a real trigger.
- **File I/O + io_lib are erly-first**
  (`docs/stewardship/erly-boundary.md`): consume `erly-file-host`
  + `erly-io-lib`.
- **OTP bumping to 29.0.1** (user-directed early in v0.6 -- top
  priority sequencing per `v0.6-sequencing.md`). Closes the
  "OTP 28.3 -> 29 coordination with erly" open question; coordinates
  with erly's `mise.toml` bump. Slotted before any other v0.6 chunk
  begins so the rest of v0.6 targets the right oracle reference.
- **Acceptance harness extends to v0.6**: from "Phoenix boots"
  to "Phoenix runs production-grade under load" -- concurrent
  sessions, cross-node Presence churn, rolling reload mid-traffic,
  partition+heal, BEAM-developer first-day flow.

## Known landmines

Surface when a chunk reaches them. Detail in `backlog.md`.

### Active regressions from the v0.6 sweep

- **Multiple cross-agent design dust-ups during the sweep.** Three
  pieces of in-flight refactor (SortedMap+HamtMap, persistent_term
  per-VM table, port_table on `ProcessBifCtx`) landed via different
  agents and required hand-merging at cherry-pick time. The repo
  builds + `just gate` passes, but there are likely subtle
  inconsistencies. A fresh-eyes review on (a) every site that
  constructs `Repr::Map`/`HamtMap`, (b) every `ProcessBifCtx`
  initialiser, (c) the persistent_term shim panic surface, would be
  high-value before more sweep work.
  Closed regressions (signal-queue wakeup, inet_db bif3, pg
  map-comprehension) are in the git log; removed from here.

### Standing landmines (pre-session)

- **Bit-level binary repr** is a substrate prerequisite for
  `bs_get_integer2` unaligned + several `bs_*` opcode arms +
  `Inspect.Reference` non-ASCII codepath. Multiple v0.6 items
  block on it. `uri_string` unblocked separately: OTP 29.0.1 uses
  standalone `bs_get_utf8` (not `bs_match` utf commands), and the
  actual blocker was `erlang:split_binary/2` (now implemented).
  `json:decode` non-ASCII may still block on bit-level repr.
- **`apply_fun` external-fun trap path** still falls back to
  synchronous in the multi-item `ets:foldl/foldr` case. Single-item
  works via the `BifReturn::ApplyFunCall` substrate; multi-item
  needs the iteration state to survive a trap+resume. Required for
  `telemetry:*` intercept removal.
- **Chain A remainder** (full OTP `application_controller.beam`
  gen_server as canonical AC, removing Rust-AC intercept): the
  fixture infrastructure landed; the gen_server boot wiring
  remains.
- **Multi-scheduler substrate** is the load-bearing v0.6 item:
  fcalls carry-forward + multi-pool + work-stealing + per-VM
  isolation of global state + signal queue MPSC + `PortTable`
  Send+Sync all converge here. Phase 1 (per-VM isolation of
  `persistent_term::STORE`) landed this session; Phase 2
  (`socket_delivery::REGISTRY` + `async_bif::CURRENT_PID`)
  documented as deferred.
- **`file_io_server` Pid-based IoDevice.** Chain F write side landed
  prim_file + a `file:*` intercept, but `file:open/2` returns a
  `#file_descriptor{}` rather than the OTP-faithful Pid. Blocks
  `:io.format(Fd, ...)`, `:dets`, `:disk_log`, and anything that
  treats the file device as a gen_server. Gated on real
  `file_server_2` running, which is gated on Chain A AC boot.
- **DREAM-vs-OTP atom ordering divergence.** `Term::cmp` on atom
  keys uses string order (DREAM) vs atom-table-index order (OTP).
  Equality is correct; `</>` and `compare/2` ordering diverges for
  atoms. Surfaced by the Chain T map-compare work; documented in
  the scope doc with a `compare_maps` test sidestepping the issue.
  Not yet on the v0.6-IN list because no consumer has been bitten.
- **`im` crate vs `imbl`.** The HamtMap dep is `im 15.x` which is
  archived upstream; `imbl` is the maintained fork. Worth
  evaluating before 1.0 commits to an upstream-frozen dep.
- **CWD drift silent merge failure** (memory entry): after
  worktree-agent runs, `git merge --ff-only` from a worktree dir
  returns "Already up to date" silently. Use `git cherry-pick <sha>`
  after `cd /home/devuser/projects/dreamvm` and verify with
  `pwd && git log` before each batch. This bit hard this session;
  also surfaced: `git stash pop` in main can replay state into a
  worktree-branch checkout that drifted -- always confirm
  `git branch --show-current` is `main` before each cherry-pick
  batch.
- **Stale worktree base default.** Default `worktree.baseRef` is
  `fresh` (origin/main), not `head`. Caused massive merge pain when
  origin was 207 commits behind local. Fixed mid-session via
  `.claude/settings.json`. Future sessions should verify the
  setting and rebase any worktrees that pre-date the fix.

## Recent discoveries

(Empty per the update protocol. Discoveries get distilled into
durable destinations: scope docs, backlog, memory, ADRs.)

## Open questions

Genuinely-undecided items only. Decided-but-not-done is
`backlog.md`; per-crate questions live in each crate's scope-doc
*Open questions* section.

- **Oracle generators as true regenerators vs spot-checkers** --
  ADR 0008 deferred decision; no forcing function this milestone.
- **`erly-file-host` host-loop shape** (driver-supplied waiting)
  vs DREAM's trap/resume convention -- confirm seam matches the
  K1 async-BIF trap model when a v0.6 chunk drives `file_server_2`.
- **JIT Tier 2 trigger condition.** "Perf bar measurement says
  Tier 1 doesn't meet it" is the trigger; the exact bar shape
  for each workload class is named in
  `docs/stewardship/performance-bar.md`. The chunk that runs
  the measurement is itself the trigger evaluator.

## North star (post-v0.6)

The `dreamvm-node-substrate` seam converges DREAM onto erly's
OTP-service hosts (ADR 0011, `docs/stewardship/erly-boundary.md`).
v0.6 ships on the OTP-faithful path; convergence is a 1.x or 2.0
program. Erly side (`erly-node-substrate`,
`erly-node-substrate-conformance`) is already in flight.
