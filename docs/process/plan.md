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

**Scheduler decomposition Phase 3: `Environment` struct.** Phase 1
(ModuleRegistry) and Phase 2 (embedded fixtures → `controllers/fixtures.rs`)
landed; lib.rs down from 8063 → 7862. Phase 3 moves the 17 VM-state
fields off `Scheduler` into one `env: Environment` field — biggest
mechanical commit in the arc. Then Phases 4 (ControllerSet) and 5
(SchedulerIo + run-loop split). Prerequisite for the multi-scheduler
chunk that converges on v0.6. See `docs/design/sched-decomposition.md`
and `dreamvm-sched.md`.

## Up next

1. **Scheduler decomposition Phase 4 (ControllerSet)** -- move
   `application_controller.rs` → `controllers/application.rs` and
   `boot_executor.rs` → `controllers/boot_executor.rs` under a new
   `ControllerSet` struct. Pure relocation behind Phase 3's seam.

2. **Scheduler decomposition Phase 5 (SchedulerIo + run-loop split)**
   -- extract port table + dist inbox + pending halt into `SchedulerIo`;
   split run-loop methods into `run_loop/{mod,drain,exit_policy,
   module_load}.rs`. lib.rs drops to ~500 lines.

3. **inets step 4 (HTTP round-trip)** -- gen_tcp:connect/4 landed;
   probe reaches TCP connect step but is `#[ignore]`d. Prior agent
   ran out of context with only debug-trace eprintlns. Triage cold:
   time one run, identify hot-spot or wedge, then fix.

4. **v5 nits sweep** -- 12 nits from fresh-eyes v5. F2/F9/F12 are
   defensive-cleanup smells; F4/F6/F7/F8 are doc-comment drift; F10
   is a perf carry-over; F14 (external_size compressed shape) is the
   only one with real divergence risk. Address opportunistically.

5. **GC live-tagged x_reg root subset narrowing.** Root set scan
   uses HashSet (O(N+R)); narrowing to the BEAM `live` operand is
   the remaining item. K3 cluster.

**Phase 14 -- v0.6 sweep + scheduler decomp kickoff.** ~25 functional
commits closed multiple Chain A / OTP-tool gates and started the
scheduler decomposition. **Substrate fixes:** HO BIF tail-call
ApplyFunCall frame leak in `op_call_ext_only` (closed mnesia
`create_table` cliff; was the root of pdict/rand/tail-call divergences);
`pending_pdict_writes` drain wired at all 7 process-BIF dispatch sites
(v5 F1, with discard-at-start + discard-on-error invariants);
`send_with_token` io_reply mailbox dedup (no more "Epp: unknown" noise);
`byte_size/bit_size/binary_to_list` accept `MatchContext` (closed
`io:get_line` Pid residue + many bit-syntax consumers); Cons Debug
iterative (v4 F15). **File I/O:** `file:copy/2` with Pid falls through
to `file.beam`; `file:copy/3` with integer ByteCount slices via
shared helper (v4 F2/F3/F4); `set_primary_archive` errors loudly on
no-code-path (v4 F9); `io:setopts`/`getopts` forward to Pid io_servers
(rebar3 cliff). **BIF surface:** `decode_packet/3` honours http vs
http_bin (v4 F13); `external_size/2 [{compressed,_}]` runs real
compression (v4 F14); `system_info` time-key shape corrections +
`cpu_topology` as N cores × 1 thread (v5 F5); `byte_size` MatchContext
rounds up (v5 F3); `init:script_id` charlist (v4 F5); `lists:keyfind/
keysearch/keymember` skip non-tuple list elements (rebar3 cliff);
`rand`: exsplus + `normal_s/{1,3}` + `normal/{0,2}` + pdict `rand_seed`
write queue; `fullsweep_after` spawn-default wired to `ProcessHeap`.
**Probes green:** mnesia full cycle (start → create_table → write →
read); `compile:forms/2` + `compile:file/2` (rebar3 cliff #3);
file_io_server extended with `io:get_line` round-trip;
`put_record_test.beam` loads with stubbed opcode 189.
**Code-loading:** `CodePath::where_is_file` archive scan fallback
(v4 F8 -- closes silent escript app-load failure). **Sched
decomposition:** design doc + Phases 1 (ModuleRegistry extract) +
2 (embedded fixtures → controllers/fixtures.rs); lib.rs 8063 → 7862;
Phase 3 in flight on the new agent pool. **Tooling:** 4-slot
persistent agent worktree pool (replaces ephemeral pattern;
incremental compile preserved between dispatches). **Fresh eyes:**
v4 fully closed (F2/F3/F4/F5/F8/F9/F11/F13/F14/F15 applied); v5
review landed -- 15 findings (0 critical, 3 important, 12 nit);
F1/F3/F5 applied; 12 nits queued.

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

- **Fresh-eyes v5 review complete; important findings resolved.** 15
  findings (0 critical, 3 important, 12 nit). Important resolved:
  F1 (pdict drain at all 7 dispatch sites), F3 (byte_size MatchContext
  rounds up), F5 (cpu_topology shape). 12 nits queued in *Up next*.
  See `docs/process/fresh-eyes-v5-findings.md`.

- **Agent worktree pool.** The ephemeral-worktree-per-dispatch
  pattern triggered full from-scratch workspace compiles and hit
  /tmp pressure twice. Replaced with a 4-slot persistent pool at
  `.claude/agent-pool/slot-{1..4}`. See `scripts/agent-pool-init.sh`
  and `scripts/agent-pool-reset.sh`. Cargo target dirs persist
  between dispatches; reset to main HEAD before each new agent.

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
- **`Inspect.Reference` format divergence.** DREAM's `ref_to_list`
  emits literal node-name codepoints vs OTP's numeric channel.
  ASCII-only "happens to work"; non-ASCII node names hit
  ArgumentError via Elixir's `IO.iodata_to_binary`. See
  `docs/process/inspect-reference-investigation.md`.
- **Timer cross-node refs.** Currently `nonode@nohost`; cross-node
  cancellation broken.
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
