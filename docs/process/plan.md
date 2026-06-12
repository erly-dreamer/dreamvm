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
verdict on BOTH time and memory. The throughput oracle measures erl's
compute IN-PROCESS (`erlang:monotonic_time`), so the ratios are now
EXACT, not floor-subtracted lower bounds. Headline: **4 of 5 compute
workloads FAIL the 1.5x bar** (exact ratios):
- factorial (bignum): **0.68x -- PASS** (DREAM's fast bignum path).
- gen_server ping-pong: **17.5x FAIL**.
- ring (spawn+send): **98x FAIL**.
- fib (bignum-free call/recursion): **125x FAIL**.
- sieve (list-compute): **1513x FAIL** -- the worst by far.
Outputs byte-identical on both VMs (pure perf, not divergence).
(The in-process-erl-timer pass also corrected the old gen_server
"66x [C-floor]" lower bound -- it was over-subtracted noise; true is
17.5x. Old ring/sieve/fib estimates were LOW: 98/1513/125 actual.)

The fib + sieve results are the sharpest signal: with the bignum
confound removed, plain call/recursion is 125x and list-compute is
1513x slower, so **the interpreter dispatch loop itself -- not just the
list/cons hot path -- is the core bottleneck.** sieve (1513x) and fib
(125x) both implicate the dispatch loop; ring (98x) adds spawn cost on
top. List-compute (sieve) is catastrophically slow and deserves its own
profiling pass within the dispatch-loop work.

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
2. **Interpreter dispatch loop (fib 125x, sieve 1513x).** Reshaped from
   "list/cons hot path" to the dispatch loop itself -- profile the
   instruction-dispatch + call path, not just cons handling. sieve's
   1513x says the list/cons path ALSO needs a dedicated profiling pass
   within this work (it is far worse than plain call/recursion).
3. **Substrate phase is ACTIVELY EXECUTING 4-wide (2026-06-12).** The
   parity/gap-fill backlog drained (the stale audit found several "open"
   entries already done, see `backlog-stale-audit-2026-06-12.md`), so the
   work pivoted to substrate -- and contrary to the earlier "single
   stream" expectation, the substrate program DOES parallelize once
   decomposed. Five analysis/design docs (dispatch, memory, GC/list,
   scheduler-decomposition, bit-binary) + the master
   `docs/design/substrate-optimization-roadmap.md` chunk it into
   crate-disjoint lanes. **Convergent root cause: `Term` is a 56-byte
   boxed enum (manual Clone/Drop, not immediate)** -- this explains fib
   125x (boxed Int clones), sieve 1513x (Box-per-cons), AND 248kB/proc
   (7x OTP's word). LANDED this session (all measured + workspace-green):
   - Dispatch: A1 (cur_module hoist) + A2 (inline Int arith) -> **fib
     ~halved** (125x -> ~95x end-to-end, A2 adds ~33% more); A3 (label
     table) in flight.
   - Memory: `Task.module`->Arc (-30kB/proc) + young-heap-grow-on-demand
     (-4kB/proc).
   - GC: reduction-count differential oracle + **K3 heap-pressure trigger
     (sieve GC fires 123->8, 15.4x fewer, no contention spikes)**.
   - Multi-scheduler decomposition: chunks 1-4 of 8 (Arc BifDispatch,
     scalars->atomics, ETS registry &self, code-server &self) -> the
     `Arc<Environment>` that closes ring 98x.
   - Bit-binary: chunks 1-3 of 5 (Repr::BitBinary + match + construct;
     **9 bs_* opcodes unblocked**); chunks 4-5 (BIFs, ETF) in flight.
   - ADR 0013 (narrow `Term`) PROPOSED -- the deepest lever (Term 56->8
     bytes), needs maintainer sign-off (first foundation-tier unsafe +
     Strict-Provenance + ADR-0008 differential bill). Safe stepping-stone
     flagged (Alternative B: box large Repr variants 56->16, no unsafe).
   ROADMAP REMAINING: A4-A5 (toward narrow-Term), decomp 5-8 +
   multi-scheduler runtime (ring), bit-binary 4-5, GC root-narrowing,
   the narrow-Term work (gated on the ADR). The orchestration insight:
   serialize interp/sched-touching chunks (the contention ceiling),
   branch-stack dependent chunks, split features across disjoint files.

Perf-harness follow-ups: ALL landed this session -- `fib` fixture,
peak-RSS measurement, the `gen_server` workload (lazy code-server on
`dream run` via `Vm::configure_code_path`), and the in-process erl-side
timer (exact ratios, `[C-floor]` lower bounds retired). The perf oracle
covers 5 workloads with exact C-BEAM-relative ratios; the harness side
of the perf bar is DONE -- what remains is the substrate optimization
the numbers point to.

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

- **DECIDED (2026-06-12).** `erly-file-host` host-loop shape vs
  DREAM's trap/resume convention. The two conventions do **not**
  conflict -- they meet at two different boundaries. The erly
  `FileHost` host loop (`host.mailbox().recv().await` +
  `handle_event`, ADR-0034 substrate-generic) runs inside a tokio
  task supervised by a DREAM `RustProcess`, exactly the proven
  `dreamvm-host-runtime` pg-host pattern (this is the "second host
  consumer" that the host-runtime *Generic host-trait adapter
  (Option B)* deferred entry named as its forcing function). The
  trap/resume model lives on the **caller** side: a BEAM process
  doing `gen_server:call(file_server_2, ...)` parks on the reply,
  not on the host loop. The adapter lives in `dreamvm-host-runtime`
  (generalised from pg-only to a small host-supervision substrate).
  Full seam in `docs/crates/dreamvm-host-runtime.md` *Deferred ->
  decided* + `docs/crates/dreamvm-bif-file.md` *Open questions*;
  backlog reframed under File I/O. **Not** an open question; it is
  queued Chain-A implementation work.
- **DECIDED (ADR 0017).** JIT Tier 2 go/no-go is settled: **DEFER,
  substrate-first.** The perf bar is MEASURED (4/5 workloads FAIL;
  `docs/process/perf-throughput-2026-06-12.md`) and the three converging
  analyses (ADR 0013) pin the root cause to the 56-byte boxed `Term`,
  which the substrate program (narrow-Term N0-N5, multi-scheduler ADR
  0014, dispatch-loop A1-A5) targets directly. The decisive external
  evidence: C BEAM's own JIT (BeamAsm) is a load-time template/copy-patch
  JIT that buys only ~2x over the OTP interpreter (OTP's own figure),
  while DREAM's gap is 17x-1500x -- so the gap is an interpreter
  representation cost, not a missing JIT, and a template JIT cannot close
  it. Tier 2 + the `dreamvm-types` lattice stay CONTINGENT; the bar is
  RE-MEASURED under the multi-scheduler daemon after the substrate wins
  land, and Tier 2 triggers only if a workload still misses 1.5x *and*
  the residual is dispatch-attributable. The perf bar gets a framing note
  (the oracle is BeamAsm-C-BEAM; the path is the interpreter). Full
  reasoning + trigger + Tier 2 definition in ADR 0017; recorded in
  `docs/crates/dreamvm-jit-cranelift.md` + `dreamvm-types.md`. **Not an
  open question.**
- **DECIDED (ADR 0013).** The narrow `Term` representation, the
  foundation-tier unsafe posture, *and* the `os:putenv`/`os:unsetenv`
  forbid-unsafe blocker are all settled by ADR 0013 (Accepted,
  2026-06-12). The rep is a low-bit tagged `u64` (not NaN-boxing) with
  immediate small int / atom / nil / local pid / port; the unsafe is a
  canonical audited kernel in `dreamvm-term` (amends ADR 0009), and the
  same `forbid`->`deny` + audited-wrapper posture is sanctioned for the
  BIF-tier OS wrappers -- unblocking `os:putenv/2` + `os:unsetenv/1`.
  Roadmap chunks N0-N5 live in the ADR + `backlog.md`'s Term-
  representation section. (Implementation is queued work, not an open
  question.)
- **DECIDED (ADR 0013).** Id-word table keying to retire the ref-
  normalize helpers: ADR 0013 §2 derives `creation` from the node-index
  table rather than storing it per value, so the timer/monitor/alias
  tables key on id-words alone (the OTP posture) and the three
  `normalize_*_for_lookup` shims collapse -- folded into chunk N2's
  node-index work.

## North star (post-v0.6)

The `dreamvm-node-substrate` seam converges DREAM onto erly's
OTP-service hosts (ADR 0011, `docs/stewardship/erly-boundary.md`).
v0.6 ships on the OTP-faithful path; convergence is a 1.x or 2.0
program. Erly side (`erly-node-substrate`,
`erly-node-substrate-conformance`) is already in flight.
