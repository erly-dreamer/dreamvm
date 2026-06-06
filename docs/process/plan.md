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

**Multi-scheduler substrate Phase 1: `dreamvm-sched` god-object
decomposition.** Chain A is now mostly closed: file_server_2 B1/B2/B3
all green (file:open returns a Pid; file_io_server protocol works
end-to-end). Phoenix endpoint binds. dets/rebar3/mnesia probes all
advance well past their prior cliffs. The next load-bearing v0.6
chunk is the scheduler split into `Scheduler` (run loop),
`Environment` (code/atoms/modules/ets), `ControllerSet` (AC/boot) --
prerequisite for the threaded pool, multi-pool, and work-stealing
work that converges on v0.6. See `dreamvm-sched.md`.

## Up next

1. **mnesia Phase 2** -- B1 (mnesia_rpc deadlock) was setelement/3
   missing; landed. caller_y_top y-register fix closed the
   `{tidstore, ...}` follow-on residue. The mnesia probe now reaches
   create_table and reports `{already_exists, my_tab}` -- either a
   probe-state issue or a schema-tracking divergence. Drive the
   `create_table -> write -> read` cycle green.

2. **inets step 4 (HTTP round-trip)** -- gen_tcp:connect/4 landed.
   The probe reaches the TCP connect step but is `#[ignore]`d pending
   profiling (slow in debug). Profile + un-ignore.

3. **`user_drv` + `group` + `io_server` -- Phase D** -- `-remsh n@host`
   CLI flag wiring. Phases A/B/C all landed. Phase D drives a live
   remsh session end-to-end.

4. **`tprof` end-to-end (Gap 2+).** Probe at
   `crates/dreamvm/tests/tprof_probe.rs`. Drive green.

5. **`put_record/6` (opcode 189) implementation.** Other native-record
   opcodes (187/188/190/191) stubbed as always-branch; 189 is the
   creation/update path, Large (1-2 days per the coverage audit).
   See `docs/process/opcode-coverage-audit-2026-06-06.md`.

6. **`rebar3` cliff #3 (`compile:file/2` chain)** -- escript startup
   probe green; the next blocker is the `compile:file/2` invocation
   path used by `rebar3 compile` against a hex-fetched dep.

7. **`io:get_line` Pid path deadlock (residue 2)** -- after the
   caller_y_top fix, file_io_server `io:get_line` no longer crashes
   but the `IoReplyPassthrough` slot is never filled. Bisect.

## Last completed

**Phase 13 -- production-stack readiness sweep.** ~40 commits closed multiple
long-standing Chain A / Phoenix / OTP-tool gates. **Substrate fixes:** caller_y_top
on ReturnFrame closes a deep y-register misalignment bug surfaced by `call_last K`
with `K < frame_size` (broke file_io_server `get_line/4`, mnesia `do_set_schema`,
rebar3 archive read paths -- the same bug surface as the prior `{tidstore, 32, [], 1}`
mnesia residue); op_apply_last fixed to pop the caller's frame on BIF returns
(closes dets `position/2 -> prim_file:position/2` silent badarg surface; was
masking dets:open/insert/lookup); `Cons` Hash/Eq/Ord/Clone made iterative
(fixed phase6 stack overflow on 100+ element lists). **Chain A B3 (file_io_server):**
`file:open/2`/`write/2`/`close/1` now route through OTP's `file.beam` ->
`file_io_server:start_link/3` and return a Pid; `file:read(Pid, N)` works via
io_request protocol; `net_kernel:dflag_unicode_io/1` wired so `bc_req/3` selects
the correct arity-3 io_request shape. **BIFs:** `gen_tcp:connect/4` native (unblocks
inets/httpc), `erlang:setelement/3` (unblocks mnesia past `do_set_schema`),
`erlang:make_tuple/2,3` + `erlang:external_size/1,2`, `io:rows/0,1` + `io:columns/0,1`
honest stubs, `ets:info/1,2` -> undefined for missing table (was badarg), `system_info`
tuple-key dispatch + 6 observer_cli atom keys, `code:ensure_modules_loaded/1`,
`init:get_plain_arguments/0` + `InitArgs.plain_arguments` storage, `init:script_id/0`
returns `"Erlang/OTP"` charlist (v4 F5), `file:consult/1` + `file:copy/2,3` (native
via prim_file), `file:pread/pwrite` async-trap routing, `prim_file:read_file_info/1`
badarg on non-paths (BEAM-compat), `erlang:alias/{0,1}` + `erlang:unalias/1`,
`erts_internal:notify_breakpoint_hit/3`. **Loader/IR:** `erl_prim_loader:set_primary_archive/4`
implemented end-to-end via `CodePath.primary_archive` (closes rebar3 escript startup);
`CodePath::where_is_file` falls back to archive scan (v4 F8, closes silent escript
app-load failure). **Opcodes:** `bs_test_tail2` (121), `bs_skip_utf16` (141),
`bs_skip_utf32` (143). **Port:** `open_port` accepts `use_stdio`/`nouse_stdio`/`{line,N}`
(unblocks rebar_utils:sh). **Probes/empirical investigations:** ct_run/dets/inets/
escript/observer_cli/rebar3/Phoenix-channels/mnesia/gen_event/gen_statem all-modes/
supervisor all-shapes (one_for_all/rest_for_one/simple_one_for_one) -- each landed
its investigation doc and a probe test, several already green (gen_event, gen_statem
all modes, all supervisor strategies, observer_cli BIF surface, dets full cycle,
rebar3 escript startup, phoenix endpoint bind, telemetry attach_many). **Sched:**
BootExecutor `drive_until_exit` pumps TrapWaiting and receive-after timers on
`Drained`; wall-clock budget on retry sleeps (v4 F11, was 16-min worst case);
`prim_file` + `prim_buffer` + `prim_tty` on_load short-circuited (unblocks ranch);
init:run_on_load_handlers/0 intercepted. **Acceptance:** Phoenix Channel raw-WS
probe (UserSocket + PingChannel + WS test harness); 2PC rolling-upgrade scenario
landed (3-node cluster, prepare/commit, happy-path + abort-on-prepare-fail). **Fresh
eyes v3** all critical/important findings applied (F1/F2/F3/F4/F5/F10/F11/F12);
**v4** review surfaced 16 (0 critical, 7 important) -- F5, F8, F11 applied; F2/F3/F9/F13
documented in findings doc, pending small follow-ons.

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

- **Fresh-eyes v4 review complete; partially resolved.** 16 findings
  (0 critical, 7 important, 9 nit). Resolved: F5 (init:script_id
  charlist), F8 (where_is_file primary-archive scan), F11
  (BootExecutor wall-clock retry budget). Pending: F2 (file:copy/2
  with Pid inputs raises badarg -- post-B3 fallout), F3 (file:copy/3
  integer ByteCount unsupported), F9 (set_primary_archive silently
  discards registration when ctx.code_path is None), F13
  (decode_packet/3 ignores http vs http_bin distinction). See
  `docs/process/fresh-eyes-v4-findings.md`.

- **Stale agent worktrees / branches.** ~100 prunable worktree dirs
  + `worktree-agent-*` branches accumulated during the Phase 13
  agent-fanout sweep. Run `cargo xtask prune-worktrees` between
  sessions. The fresh-eyes-v4 agent leaked a branch named
  `fresh-eyes-v4` onto the main worktree (cleaned up); subsequent
  sessions should watch for similar drift.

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
- **Chain A file_server_2 phase.** The Rust-AC intercept is retired
  and real OTP AC boots. The next hard gate is `file_server_2`
  booting via the kernel supervisor. Unblocks io_server Pid-device,
  dets, net_adm:host_file, xmerl, and several more.
- **Multi-scheduler substrate** is the load-bearing v0.6 item:
  fcalls carry-forward + multi-pool + work-stealing + per-VM
  isolation of global state + signal queue MPSC + `PortTable`
  Send+Sync all converge here. Per-VM isolation Phases 1, 1.5, and
  2 all landed; `async_bif::CURRENT_PID` full multi-thread safety
  is the remaining per-VM item under the multi-scheduler chunk.
- **`file_io_server` Pid-based IoDevice.** Chain F write side landed
  prim_file + a `file:*` intercept, but `file:open/2` returns a
  `#file_descriptor{}` rather than the OTP-faithful Pid. Blocks
  `:io.format(Fd, ...)`, `:dets`, `:disk_log`, and anything that
  treats the file device as a gen_server. Gated on real
  `file_server_2` running, which is gated on Chain A AC boot.
- **`Inspect.Reference` format divergence.** DREAM's `ref_to_list`
  emits literal node-name codepoints vs OTP's numeric channel.
  ASCII-only "happens to work"; non-ASCII node names hit
  ArgumentError via Elixir's `IO.iodata_to_binary`. See
  `docs/process/inspect-reference-investigation.md`.
- **Timer cross-node refs.** Currently `nonode@nohost`; cross-node
  cancellation broken.
- **`dreamvm-cli` `AtomTable::default()` per-call** in helpers;
  now a HashSet for pdict detection but AtomTable default still
  creates a new table per call in some arg-parse paths.
- **CLI panic on user-supplied input** -- UX failure; partially
  addressed (too-long app name now returns usage error).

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
