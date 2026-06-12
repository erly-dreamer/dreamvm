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

**Phase shift: the BEAM-shaped parallel-friendly backlog is largely
cleared (2026-06-12, ~40 chunks).** A 4-agent worktree-parallel
session swept the bounded, crate-disjoint parity / gap-fill backlog
to near-exhaustion (git log is the record): the match-spec parity
ladder, the full distributed-spawn arc (link+monitor, single-peer +
daemon, 2-node-acceptance-verified), the entire ETS stdlib family,
two stdlib coverage sweeps + their gap-fill (os:env, the bif-erlang
BIF batches, prim_file, the zlib family, EdDSA, mTLS, port-exit,
jiffy, re/unicode), and daemon/shell UX hygiene -- fixing a long run
of real BEAM divergences along the way.

**What remains is mostly substrate, and the perf bar is now
ADJUDICATED + DEEPENED.** `scripts/perf-throughput.sh` (the
DREAM-vs-`erl` wall-clock oracle; `just perf-throughput`,
`docs/process/perf-throughput-2026-06-12.md`) plus
`scripts/perf-spawn-rss.sh` (peak-RSS-at-N-idle-procs;
`docs/process/perf-spawn-rss-2026-06-12.md`) now give a C-BEAM-relative
verdict on BOTH time and memory. Headline: **3 of 4 compute workloads
FAIL the 1.5x bar** -- ring (spawn+send, ~34-53x), sieve (list-compute,
~165x), and fib (bignum-free call/recursion, **90x**) -- while only
factorial PASSes (0.69x), and only because of DREAM's fast bignum path.
Outputs byte-identical on both VMs (pure perf, not divergence). Method:
subtract each VM's start-up floor and adjudicate on *compute*.

The fib result is the sharpest signal: with the bignum confound
removed, plain call/recursion is still ~90x slower, so **the
interpreter dispatch loop itself -- not just the list/cons hot path --
is the core bottleneck.** sieve (165x) and fib (90x) both implicate the
dispatch loop; ring (50x) adds spawn cost on top.

So the v0.6 perf priorities are now CONFIRMED + MEASURED:
1. **Process-spawn cost + per-process memory floor.** ring ~50x on
   time; the RSS harness measured the footprint the X-register-scale
   CONTINGENT trigger is about: **DREAM 248 kB/idle-proc vs C BEAM
   2.4 kB (~103x); the prior 32 kB estimate was ~8x too low.**
   X-reg-scale is now HARD-triggered. BUT a companion finding redirects
   it: the register file is only ~32 kB of the 248 kB; the other
   **~216 kB/proc is PCB / heap-floor overhead in `dreamvm-process`**,
   so X-reg-scale alone leaves DREAM at ~216 kB vs 2.4 kB -- the
   per-process allocation floor in `dreamvm-process` is an INDEPENDENT
   substrate item that must land alongside. (Re-measure spawn *time*
   under the multi-scheduler daemon, not single-shot `dream run`,
   before committing the time-side fix shape.)
2. **Interpreter dispatch loop (fib 90x, sieve 165x).** Reshaped from
   "list/cons hot path" to the dispatch loop itself -- profile the
   instruction-dispatch + call path, not just cons handling.
3. **Substrate (single-stream):** multi-scheduler, GC reduction
   model, bit-level binaries, Chain A `file_server_2` -- these don't
   parallelize cleanly. The headline substrate work is single-stream;
   bounded parity/gap-fill + perf-harness chunks still parallelize and
   are being swept 4-wide as a secondary stream.

Perf-harness follow-ups: `fib` fixture, peak-RSS measurement, AND the
`gen_server` workload (via lazy code-server on the `dream run` headless
path -- `Vm::configure_code_path`) all landed this session. The perf
oracle now covers 5 workloads; gen_server is 66x FAIL [C-floor],
consistent with ring/fib -- the dispatch loop is the shared bottleneck
across every non-bignum workload. Still open: an in-VM erl-side timer
to replace the `[C-floor]` lower bounds.

Orchestration mechanics (disk-route heavy builds; orchestrator
reviews since worktree agents can't self-dispatch one; verify each
slot branch committed before integrating; watch for `rust_out`) are
in the `feedback_four_agent_disk_routing_orchestration` memory.

## Up next

1. **Phase 1b pty test race open question** -- multi_thread runtime
   landed for one path; the second still hangs on the dev-container
   pty's master-to-slave forwarding limit. Documented; un-ignore once
   the substrate change is sound.

2. **`mix release` embedded mode** -- `VmConfig::boot.boot_mode` stored
   + `Scheduler::run_one` autoload gate wired. Verify with a real
   `mix release --mode embedded` flow once Chain A AC lands.

## Last completed

**Perf-adjudication + secondary 4-wide sweep, 2026-06-12.** A second
4-agent worktree-parallel session running ALONGSIDE the perf work.
Landed (each crate-tested + orchestrator-reviewed + cherry-picked
linear): `string:list_to_float/1` (strtod-style `{Float,Rest}` with
SAVE_E/LOAD_E exponent rollback) + `re:internal_run/4`;
`ets:select_reverse/1,2,3` + `ets:slot/2` (virtual-slot model;
ordered_set OTP-faithful, hash-backed contract-faithful with a
documented HashMap-index divergence); the `fib` perf fixture +
criterion bench + oracle workload (the 90x dispatch-loop signal); the
peak-RSS-at-10k-idle-procs harness (`scripts/perf-spawn-rss.sh`,
248 kB/proc vs C BEAM 2.4 kB -> X-reg-scale trigger confirmed +
the `dreamvm-process` per-proc-floor companion finding). Git log is
the authoritative list; perf numbers in the two perf docs.

## Scope decisions (v0.5 -> v0.6 carry-forward)

- **OTP-AC is the boot driver** (ADR 0012). The Rust-AC was
  retired from main; preserved on `rust-ac` branch. Revival
  requires a fresh ADR with a real trigger.
- **File I/O + io_lib are erly-first**
  (`docs/stewardship/erly-boundary.md`): consume `erly-file-host`
  + `erly-io-lib`.
- **Acceptance harness extends to v0.6**: from "Phoenix boots"
  to "Phoenix runs production-grade under load" -- concurrent
  sessions, cross-node Presence churn, rolling reload mid-traffic,
  partition+heal, BEAM-developer first-day flow.

## Known landmines

Surface when a chunk reaches them. Detail in `backlog.md`.
(Dispatch/worktree landmines live in `orchestration.md`.)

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
- **CLI panic on user-supplied input** -- UX failure; partially
  addressed (too-long app name now returns usage error).

## Recent discoveries

(Empty per the update protocol. Discoveries get distilled into
durable destinations: scope docs, backlog, memory, ADRs.)

## Open questions

Genuinely-undecided items only. Decided-but-not-done is
`backlog.md`; per-crate questions live in each crate's scope-doc
*Open questions* section.

- **`erly-file-host` host-loop shape** (driver-supplied waiting)
  vs DREAM's trap/resume convention -- confirm seam matches the
  K1 async-BIF trap model when a v0.6 chunk drives `file_server_2`.
- **JIT Tier 2 trigger condition.** "Perf bar measurement says
  Tier 1 doesn't meet it" is the trigger; the exact bar shape
  for each workload class is named in
  `docs/stewardship/performance-bar.md`. The chunk that runs
  the measurement is itself the trigger evaluator.
- **`unsafe_code = "forbid"` vs the BIF layer's OS wrappers.**
  Rust edition 2024 made `std::env::set_var`/`remove_var` `unsafe fn`,
  so the workspace `forbid(unsafe_code)` blocks `os:putenv/2` +
  `os:unsetenv/1` (surfaced 2026-06-12). BIF crates are thin wrappers
  over inherently-unsafe OS primitives (env mutation, signals, process
  title); a narrow per-crate `unsafe` allowance (forbid->deny + a
  documented, audited wrapper, distinct from ADR 0009's *perf*-unsafe
  gate) may be the right posture for the BIF tier. Needs a decision /
  ADR before that family of BIFs can land.
- **Id-word table keying to retire the ref-normalize helpers.** Timer,
  monitor, and alias tables all key on the full `ErlRef` (incl.
  creation), so every locally-minted ref that crosses the dist wire and
  bounces back misses the lookup -- fixed three times now with
  `normalize_*_for_lookup` shims (timer, then monitor/alias 2026-06-12).
  OTP's internal-ref repr carries no creation; keying these tables on
  id-words alone would collapse all the shims. Spans
  `dreamvm-term`/`dreamvm-process` keying -- a future cleanup, not yet
  a backlog entry.

## North star (post-v0.6)

The `dreamvm-node-substrate` seam converges DREAM onto erly's
OTP-service hosts (ADR 0011, `docs/stewardship/erly-boundary.md`).
v0.6 ships on the OTP-faithful path; convergence is a 1.x or 2.0
program. Erly side (`erly-node-substrate`,
`erly-node-substrate-conformance`) is already in flight.
