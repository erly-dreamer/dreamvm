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

**In flight:** 3 sonnet sub-agents working in parallel worktrees on
`#43 trace flags PCB fast-path`, `#56 stale BIF docstrings audit`, and
the remaining inet items (`prim_inet:open`, mTLS server, etc.).

**Immediately next:** after this fan-out completes, the biggest
remaining chunks are `#36` (real OTP `application_controller` boot
gen_server) and `#39` (per-VM isolation Phase 1.5 -- five remaining
globals). `#47` (-shutdown_time enforcement) is blocked on `#36`.

## Up next

1. **`#36` Real OTP `application_controller`.** Chain A keystone.
   Fixture infra landed; gen_server boot wiring is the remainder.
   Unblocks `#47` and removes the placeholder PID intercept.
2. **`#39` Per-VM isolation Phase 1.5.** Five remaining globals
   (`lifecycle::STORE`, `IS_ALIVE_OVERRIDE`, `LIVE_NODE_ATOM`,
   `trace::TRACE_REGISTRY`, `socket_delivery::REGISTRY`). Cross-VM
   contamination today on any two-VM test.
3. **Fresh-eyes review on the v0.6 sweep.** The session landed many
   patches with limited cross-validation; a review pass on the
   sched / signal / trace surfaces is overdue.

## Last completed

**Parallel-agent fan-out closing 13 backlog items in one session.**
3 sonnet agents in worktrees + main-driven debug closed: `#40 as_map
Cow`, `#41 HamtMap hysteresis` (declined per OTP), `#42 cargo xtask
check-bif-duplicates`, `#45 zlib differential oracle`, `#49 closure-
spawn unlink_ack` (root cause: run_fixture didn't drive
receive-after timers), `#50 erlang:apply/2 spawn entry` (declined --
closure decomposition IS the design), `#51 logger_formatter cascade`
+ `#52 io_lib:scan_format` + `#53 fun_info_1 badarg` (root cause:
opcode 186 `is_any_native_record` lowering gap + missing
`FunClosure::new_uniq` MD5 field), `#54 defensive wedge sentinel`,
`#55 drain semantics unification` (caught a real latent bug: dist
events targeting `Waiting` processes were silently dropped), `#57
autoload trace in cargo test`, plus inet improvements
(`getservbyname(3)` via `/etc/services`, dead-owner socket-delivery
drop). All preflight-green.

Pre-this: **Phoenix-boot unblock chain (~10 commits the prior
session).** A chained set of substrate fixes that took Phoenix
LiveView + PubSub from "three `#[ignore]`'d wedges" to "boots
through dream_acceptance and serves requests on HTTP/HTTPS":

1. **`980f2e7`** -- signal-queue wakeup-loss fix. Four producer sites
   (`drain_signals` Signal::Unlink ack, `bif_link`, `bif_unlink`,
   `bif_monitor_2_inner`) were flipping a parked receiver
   Waiting -> Runnable without enqueueing it; the per-slot wake drain
   gates on `== Waiting`, so the pre-flipped status was silently
   skipped. Fix: producers keep status Waiting and push the receiver
   onto a wakeup vec; the drain flips + `pool.wake`s atomically.
2. **`c98036d`** -- `bif3` opcode (185) in `dreamvm-ir` + `op_bif3` in
   `dreamvm-interp`. OTP 29's `inet_db` and `rand` modules use the
   non-GC 3-arg BIF form. `phase3_otp_boot_modules_lower_cleanly`
   (rand pinned `Expect::Ok`).
3. **`67afba9`** -- real `erts_internal:mc_iterator/1` + `mc_refill/1`
   in `dreamvm-bif-maps`. The stubs in `dreamvm-bif-erlang` were
   misclassified as binary match-context BIFs returning `false`;
   that surfaced as `{bad_generator, false}` the first time Phoenix
   PubSub hit a `:=` map-comprehension generator.
4. **`22aadf9`** -- `phash2` Resources now hashes the `Arc` pointer
   instead of stable zero (no more collision storm).
5. **`8b8d399`** -- native `erlang:spawn/1` BIF (Fun | {M,F}).
   Closure-decomposition mirrors `bif_spawn_opt_2`; no dependency on
   `erlang.beam` `apply/2`.

Un-ignored across the chain (12 tests):
`telemetry_handler_fires_via_native_dispatch`,
`phase5_application_ensure_all_started_phoenix`,
`daemon_start_flag_boots_acceptance_app_and_exits_cleanly`,
`phase3_otp_boot` + `phase4_elixir_boot` + `phase4_user_handler_fires`
(prim_tty cascade rationale was stale),
`phase6_endpoint_bind` + `phase6_endpoint_bind_https`,
`json_map_roundtrip`,
`map_large_iteration_sorted_order` +
`map_compare_equality_across_representations`,
`max_heap_size_kill_terminates_process`. Preflight green (~75s).

Documented gaps still open (and queued in backlog/tasks):

- `unlink_ack_protocol_passes` -- spawn/1 now resolves but the
  spawned closure does not appear to be scheduled before the
  parent's receive times the scheduler-drain test out. Needs a deeper
  look at the closure-entry / captured-env initial-register
  convention. Ignored with the new boundary in its reason.
- ~~`phase6_3_liveview_mount`~~ -- CLOSED. In-process GET / returns
  200 with LiveView markup; `#[ignore]` dropped. The 3-daemon cluster
  path (G1b) still has a Tracker.Shard noproc race on first request;
  tracked in `cluster.rs` comment and backlog.

Pre-this: **wakeup-loss fix details collapsed into item 1 above.**
**v0.6 sweep -- ~75 commits across nearly every v0.6-IN cluster
(massive parallel-subagent session).** OTP 29.0.1 toolchain bump
(mise + 75 fixture regens + 15 oracle TOML provenance bumps +
`pg:demonitor/2` always-ok); ~80 new `erlang:`+`os:`+`erts_internal:`+
`code:`+`init:`+`zlib:` BIFs (halt, node, cookie, calendar, memory,
statistics, system_info-24-keys, process_info-keys, stacktrace,
iolist_to_iovec, list_to_port/ref, term_to_binary node atom + real
zlib, binary_to_term [safe], phash2 for Funs, md5/crc32/adler32,
exit_signal/is_record/is_integer/3 OTP-29, atomics + 26 erts_internal
sweep, put_new/2, set_node_flag/longnames, etc.); Chain A AC-gated
test infrastructure (5 tests un-ignored, sched/fixtures committed);
Chain B trace substrate keystone (PCB flags, trace/3, trace_pattern/3,
trace_info/2, trace_delivered/1, partial event emission at call
points); Chain C erl-shim flags (`-noshell`/`-s`/`-run`/`-eval` +
args_file chaining + `+`-flag warn-and-continue); Chain D dist
gap-fill (group-leader, exit-reason validation, name-monitor);
Chain F file I/O write side (prim_file + file:* intercept, 16 new
arities + native_name_encoding); Chain H apply_fun trap path
(maps:update_with + ets:foldl single-item); Chain S Phase 1 per-VM
isolation (persistent_term + system_info scheduler keys); Chain T
SortedMap newtype + Repr::HamtMap + atom-index UNTABLED_GEN
sentinel; on_load hook actual execution + finish_after_on_load;
signal queue HashSet->BTreeSet stable order + Down-through-queue +
kill priority; process_flag real semantics (error_handler,
max_heap_size, fullsweep_after, min_bin_vheap_size,
message_queue_data, unlink async with Signal::UnlinkAck); port
surface (spawn shell-split, packet framing, port_connect,
port_info connected key); SSL/TLS extended (ssl:connect client-side,
ssl/inet:setopts/getopts real kernel options, cipher_suites,
connection_information); gen_udp + multicast options +
inet:gethostbyname; crypto extended (streaming cipher API + AEAD +
public-key RSA/ECDSA + mod_pow + blake2b/s + cmac + poly1305); ETS
gap-fill (8 BIFs incl. select_count, rename, take, setopts,
match_spec_compile/run, tab2file/file2tab); code:* BIFs
(root_dir, lib_dir, purge, soft_purge, delete, load_binary,
atomic_load, check_old_code); init:stop/{0,1} + reboot/0 + non-zero
exit + env-var batch (ERL_CRASH_DUMP, ERL_EPMD_*, ERL_DIST_PORT,
RELEASE_*); crashdump section population + panic hook + SIGUSR1
+ SIGUSR2 + SIGHUP + sd_notify READY=1 + ERL_CRASH_DUMP_SECONDS
+ DREAM_LOG_FORMAT=json; peer substrate (port BIF wiring +
init:notify_when_started + crc32 framing); stdlib auto-load sweep
(10 modules verified, 3 `#[ignore]`d with documented gaps); match-spec
is_function/2 + is_map_key/2 (audit confirmed orelse/andalso, +
arithmetic, element/2 in guards, eval_expr/eval_guard error model
already implemented).

Preflight green after the two regression triages below
(`run_ring_*` fixed by gating port-idle-poll on entry_result; two
boot-driver tests `#[ignore]`d pending the signal-queue wakeup
investigation).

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

- ~~**Signal-queue wakeup on message arrival into a Runnable process
  appears lost.**~~ FIXED in `980f2e7`.
- ~~**`inet_db:start_link/0` undef.**~~ FIXED in `c98036d` (bif3
  opcode 185 lowering).
- ~~**`pg:notify/4` `{bad_generator, false}` -- map-comprehension
  generator.**~~ FIXED in `67afba9` (real
  `erts_internal:mc_iterator/1` + `mc_refill/1`).

- **Multiple cross-agent design dust-ups during the sweep.** Three
  pieces of in-flight refactor (SortedMap+HamtMap, persistent_term
  per-VM table, port_table on `ProcessBifCtx`) landed via different
  agents and required hand-merging at cherry-pick time. The repo
  builds + `just gate` passes, but there are likely subtle
  inconsistencies. A fresh-eyes review on (a) every site that
  constructs `Repr::Map`/`HamtMap`, (b) every `ProcessBifCtx`
  initialiser, (c) the persistent_term shim panic surface, would be
  high-value before more sweep work.

### Standing landmines (pre-session)

- **Bit-level binary repr** is a substrate prerequisite for
  `bs_get_integer2` unaligned + several `bs_*` opcode arms +
  `Inspect.Reference` non-ASCII codepath. Multiple v0.6 items
  block on it. `uri_string` unblocked separately: OTP 29.0.1 uses
  standalone `bs_get_utf8` (not `bs_match` utf commands), and the
  actual blocker was `erlang:split_binary/2` (now implemented).
  `json:decode` non-ASCII may still block on bit-level repr.
- ~~**Map comprehension generator (`Key := Value <- Map`)**~~ FIXED
  in `67afba9` -- `mc_iterator/1` + `mc_refill/1` ported from OTP
  source into `dreamvm-bif-maps`. Phoenix PubSub + `json:encode(Map)`
  + any `:=` user lands directly without the stub `{bad_generator,
  false}` failure.
- **`apply_fun` external-fun trap path** still falls back to
  synchronous in the multi-item `ets:foldl/foldr` case. Single-item
  works via the `BifReturn::ApplyFunCall` substrate; multi-item
  needs the iteration state to survive a trap+resume. Required for
  `telemetry:*` intercept removal.
- **Chain A remainder** (full OTP `application_controller.beam`
  gen_server as canonical AC, removing Rust-AC intercept): the
  fixture infrastructure landed; the gen_server boot wiring
  remains. (Note: the boot-driver wedge regression above may be
  masking other Chain A issues that we cannot see until the wakeup
  bug is fixed.)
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
- **Trace event hooks beyond `call`** (return_to, send, recv, spawn,
  exit, gc). Chain B substrate landed but only `call` events are
  emitted. Blocks `:dbg` full coverage, `:fprof`, `:eprof`, `:cprof`,
  `:tprof`, observer_cli activity pane.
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

- ~~**pg `data_publisher` (OTP-29) vs legacy `sync` (OTP 23-28)
  wire-form compat.**~~ RESOLVED: erly-pg-host-core already implements
  both V0 (OTP 23-28 sync/join/leave) and V1 (OTP 29 data_publisher
  discover/local_data/update) with per-peer version negotiation. DREAM's
  pg.beam uses the OTP-29 data_publisher path; erly speaks both. No
  DREAM-side work needed. Verified against OTP source
  (kernel/src/data_publisher.erl, kernel/src/pg.erl).
- **OTP 28.3 -> 29.0.1 coordination with erly.** RESOLVED: bump
  landed (see *Last completed*); erly + DREAM both on OTP 29.0.1 +
  Elixir 1.20.0-rc.6-otp-29.
- **Oracle generators as true regenerators vs spot-checkers** --
  ADR 0008 deferred decision; no forcing function this milestone.
- **`erly-file-host` host-loop shape** (driver-supplied waiting)
  vs DREAM's trap/resume convention -- confirm seam matches the
  K1 async-BIF trap model when a v0.6 chunk drives `file_server_2`.
- ~~**OTP `unlink/1` is async; DREAM is sync.**~~ RESOLVED: async unlink
  protocol implemented. `Signal::UnlinkAck`, `links_unlinking`, `next_unlink_id`
  all landed. v0.6 process-model batch.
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
