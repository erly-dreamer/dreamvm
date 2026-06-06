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

**`user_drv` + `group` + `io_server` stack -- Phase D (`-remsh` CLI
flag dispatch).** Phases A (user registration), B (sync io_request),
and C (io:get_line/get_chars) have all landed. Phase D is the final
piece: wire the `-remsh n@host` CLI flag through `dreamvm-cli` into
`user_drv.beam` and drive a live remsh session end-to-end. The
`tprof` end-to-end probe (Gap 2+) is a secondary consumer of the
same io_server substrate.

## Up next

1. **`tprof` end-to-end (Gap 2+).** Gap 1 (`on_load` arm in
   `parse_mfa_spec`) landed. Remaining gaps are documented in the
   tprof probe at `crates/dreamvm/tests/tprof_probe.rs`. Drive the
   probe green.

2. **Chain A AC boot -- `file_server_2` phase.** Prim_tty on_load
   short-circuit landed; the env-seed-after-AC probe is `#[ignore]`d.
   The next hard gate is `file_server_2` booting via the real AC
   kernel supervisor. Unblocks: `net_adm:host_file/0`, `xmerl`
   autoload, `file_io_server` Pid-based IoDevice, `:dets`, the
   Config.Provider runtime injection path, `logger_olp` full smoke,
   rebar3 `file:consult/1`, and the ranch + cowboy boot chain.

3. **Multi-scheduler substrate Phase 1: `dreamvm-sched`
   god-object decomposition.** Must land before the threaded pool.
   See `dreamvm-sched.md` for the split into `Scheduler` (run loop),
   `Environment` (code/atoms/modules/ets), `ControllerSet` (AC/boot).

4. **`put_record/6` (opcode 189) implementation.** The other three
   native-record opcodes (187/188/190/191) are stubbed as always-branch;
   opcode 189 is the creation/update path and is Large (1-2 days per
   the coverage audit). Implement before OTP 29 native-record adoption
   widens. See `docs/process/opcode-coverage-audit-2026-06-06.md`.

## Last completed

**Phase 12 backlog grooming + plan refresh.** 70+ commits landed since Phase
11: investigation docs for stress/soak harness, cluster-ops smoke, OTP version
bump procedure, ct_run empirical (blockers and per-module status), first v0.6
criterion baseline sweep, GC pause regression profile + fix path, file_server_2
boot investigation, ranch 2.2.0 verification probe, gen_event full lifecycle
verification (all 9 scenarios pass), BEAM opcode coverage audit (91.7%, 11
unsupported), Phoenix feature empirical loop, dialyzer static dependency analysis,
and rebar3 BIF cliff map. BIF/opcode landings: os:timestamp/0, init:script_id/0,
code:objfile_extension/0, io:format/3 prim_file fd routing, io:format Phase B
sync io_request round-trip, io:get_line/{1,2} + io:get_chars/{2,3} (Phase C),
list_to_existing_atom/1, erts_internal:breakpoint/4 returns ok (OTP-faithful),
bs_test_tail2 (opcode 121), bs_skip_utf16/32 (opcodes 141/143), native-record
opcodes 187/188/190/191 stubbed as always-branch, fresh-eyes v3 findings applied
(HamtMap BIF re-sort eliminated F1; erts_internal:term_type/map_to_tuple_keys
HamtMap arms F2/F3; rand + process_flag HamtMap-blind fixes F4/F5; io:format
remote-GL fresh-ref F10; io_reply_waiters GL-monitor fix F11; user atom alias
fix F12). Substrate: prim_tty + prim_file + prim_buffer on_load short-circuits,
GC root-set replaced with HashSet (eliminates O(N*R) is_live scan), drain
dist-listener close + sd_notify STOPPING=1, ProcessBifCtx::for_test helper
(eliminated 200+ lines of repeated test scaffolding), dreamvm_dist_ac BEAM
skeleton + dist_app_failover probe un-ignored, fix ref_to_list/pid_to_list/
port_to_list numeric channel_no, max_heap_size kill reason propagated to monitor
DOWN. Acceptance: scenario 2 partition+heal, scenario 4 dynamic add/remove
(nodeup/nodedown + pg convergence), rolling-upgrade 2PC smoke. Benches: ring,
sieve, gen_server ping-pong criterion suite landed. Backlog updated to reflect
closed items and newly surfaced gaps.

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

- **Fresh-eyes v3 review complete; resolved.** The cross-agent
  design dust-ups (SortedMap+HamtMap, persistent_term per-VM,
  port_table on ProcessBifCtx) were audited by fresh-eyes v3.
  All critical/important findings (F1-F5, F10-F12) are applied.
  Remaining nits (F6 for_test helper, F7/F8/F9 persistent_term)
  are documented in the findings doc -- F6 was already addressed by
  ProcessBifCtx::for_test, F7/F8 are acceptable non-blocking
  divergences, F9 is a framework-invariant panic only.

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
