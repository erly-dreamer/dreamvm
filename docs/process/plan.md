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

**In flight:** nothing.

**Immediately next:** `inet_db:start_link/0` undef gap exposed by the
just-landed wakeup-loss fix (`980f2e7`). Two boot tests
(`phase5_application_ensure_all_started_phoenix`,
`daemon_start_flag_boots_acceptance_app_and_exits_cleanly`) now reach
the kernel-app supervisor and fail trying to start `inet_db`; the
module loads but `inet_db:start_link/0` reports undef. After triage,
pick the next high-leverage chunk from `backlog.md`.

## Up next

1. **Run-loop regression triage** (both items in *Known landmines*).
   The boot-driver wedge in particular blocks every full-OTP-boot
   acceptance test; the daemon hangs because a runnable process is
   not in the run queue. Likely root cause: the signal-queue rework
   (`a28f913195...` worktree -> commits `15cea61` HashSet->BTreeSet,
   `21b0352` Down-through-queue, `f64f378` priority queue) lost a
   wakeup path on message arrival into a Runnable process.
2. **Fresh-eyes review on the v0.6 sweep.** The session landed many
   patches with limited cross-validation; a review pass on the
   sched / signal / trace surfaces is overdue.

## Last completed

**Wakeup loss on signal delivery to parked process (`980f2e7`).**
Four producer sites (`drain_signals` Signal::Unlink ack, `bif_link`,
`bif_unlink`, `bif_monitor_2_inner`) were flipping a parked receiver
Waiting -> Runnable without enqueueing it. The per-slot wake drain
then skipped (its gate is `== Waiting`), leaving the process Runnable
but unscheduled. Fix: the producers now keep status Waiting and push
the receiver onto a wakeup vec; the drain reads `Waiting`, flips, and
`pool.wake`s atomically. Three previously `#[ignore]`'d tests:
`telemetry_handler_fires_via_native_dispatch` un-ignored (passes);
`phase5_application_ensure_all_started_phoenix` +
`daemon_start_flag_boots_acceptance_app_and_exits_cleanly` get past
the wedge but surface a separate `inet_db:start_link/0` undef gap
(now their `#[ignore]` reason). Preflight green (64.1s).

Pre-this: **v0.6 sweep -- ~75 commits across nearly every v0.6-IN cluster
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
  appears lost.**~~ FIXED in `980f2e7`. Root cause was producer sites
  flipping status without enqueueing; the per-slot drain then skipped
  on the pre-flipped status. Four sites converted to push-and-let-
  drain-flip pattern.

- **`inet_db:start_link/0` undef** (NEW, surfaced by the wakeup fix
  in `980f2e7`). Two boot tests now reach the kernel-app supervisor
  and fail starting `inet_db`. Likely the module's `start_link/0`
  export isn't recognised (the BEAM file loads but the function
  resolves to undef). Could be on_load gap, autoload race, or a code-
  server lookup miss. Surfaces in
  `phase5_application_ensure_all_started_phoenix` and
  `daemon_start_flag_boots_acceptance_app_and_exits_cleanly`.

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
  block on it. New consumers surfaced this session: `uri_string`
  (utf8 selector in `bs_match`), `json:decode` non-ASCII.
- **Map comprehension generator (`Key := Value <- Map`)** raises
  `{bad_generator, false}`. Blocks `json:encode(Map)` and any
  module that uses the `:=` generator syntax. Surfaced by the
  stdlib auto-load sweep.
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

- **pg `data_publisher` (OTP-29) vs legacy `sync` (OTP 23-28)
  wire-form compat.** Forcing function: OTP 28 -> 29 bump (likely
  Phoenix-dep driven).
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
