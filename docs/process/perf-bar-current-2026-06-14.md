# Perf-bar current state -- 2026-06-14 (post X-reg right-size + C16 dispatch)

The authoritative perf-bar re-measurement on current `main` (the SHIPPED
default build, `default = ["unsafe-arena"]`). Several perf-relevant
changes landed AFTER the prior recorded ratios and made them stale:

1. **C4 cons-arena copying collector default-ON** (`default =
   ["unsafe-arena"]` on `dreamvm` + `dreamvm-cli`) -- the GC-spine flip.
2. **C16 dispatch optimization** -- the per-call `return_module` Arc
   clone dropped from the call/return hot path.
3. **X-register right-size** -- the eager 1024-slot `Vec<Term>`
   per-process register file replaced by a small initial allocation
   (16 slots, grow on demand), reclaiming ~8 kB/proc on top of the
   earlier per-process `BifTable`-Arc-clone fix (~126 kB).

This doc **supersedes** the measurement tables in:

- `perf-bar-measurement-flip-on-2026-06-14.md` (the prior throughput +
  RSS headline -- its sieve/fib/gen_server numbers still roughly hold,
  but its **ring ~99-109x** and **per-proc RSS ~174.2 kB / ~11.5 kB**
  numbers are now stale: ring is ~54-64x and per-proc RSS is ~4.0 kB).
- `perf-cold-start-2026-06-14.md` (the prior cold-start straddle of
  ~94-122ms -- now a clean PASS at ~80ms).

Every number below is from an actual run of the committed rigs on this
host, captured verbatim. No fabricated numbers. The rigs were NOT
rewritten -- they were run as committed
(`scripts/perf-throughput.sh`, `scripts/perf-spawn-rss.sh`,
`scripts/perf-cold-start.sh`, `scripts/perf-dist-throughput.sh`).

## Convention (read before the tables)

The throughput rig reports **ratio = DREAM-compute / C-BEAM-compute**.
**Lower is better; <= 1.5 PASSES the bar; > 1.5 means DREAM is SLOWER
than C BEAM by that factor.** So "ring ~54x" means DREAM is ~54x
*slower* than C BEAM; a drop from ~99x to ~54x is DREAM closing the gap
~2x (still slower, but the gap nearly halved). This is the same
convention the readiness-audit Gate-2 table uses.

The dist rig reports throughput as **C/D = C-BEAM-msgs/s over
DREAM-msgs/s** -- same direction (>= 1 means DREAM slower; <= 1.5
PASSES).

## Environment

- Date: 2026-06-14.
- Host: Linux x86_64 (kernel 7.0.11-arch1-1), 32 logical CPUs. Shared
  dev box -- numbers are indicative, not laboratory-grade; for a release
  gate, re-run on a quiesced host. The prior flip-ON baseline carried
  the same caveat, so the deltas are apples-to-apples in spirit.
- DREAM build: `cargo build --release -p dreamvm-cli`, the now-default
  flip-ON build (`default = ["unsafe-arena"]` confirmed in
  `crates/dreamvm/Cargo.toml:22` + `crates/dreamvm-cli/Cargo.toml:101`).
  Binary: `/home/devuser/dream-slot-1-disk/release/dreamvm-cli`, freshly
  built from `main` at `7de6fe9f` on `agent-slot-1`.
- OTP (oracle): **29.0.1** per `mise.toml` (the rig reports the pinned
  `erl` as "OTP 29"; the pin is 29.0.1).
- Rigs run as committed. Throughput run TWICE (REPS=9 + REPS=11; median
  per pass) for variance; cold-start run TWICE; dist run TWICE.

## 1. Named-workload throughput vs C BEAM (`perf-throughput.sh`)

DREAM start-up floor (subtracted from D-cmp): ~2.75 ms. Sizes:
ring(1000,1000) sieve(2000) factorial(50000) fib(35) gen_server(1000).
All workloads produced **matching results on both VMs** on every pass
(the rig's correctness guard passed -- no BEAM-compat divergence).

| Workload   | Prior flip-ON | Current (REPS=9) | Current (REPS=11) | Delta vs prior      | Verdict | ADR-0018 class |
|------------|---------------|------------------|-------------------|---------------------|---------|----------------|
| factorial  | ~0.32x        | **0.32x**        | 0.33x             | flat (already PASS) | **PASS** | n/a -- DREAM faster (bignum) |
| sieve      | ~8-13x        | **10.4x**        | 13.7x             | flat (within noise) | FAIL    | dispatch (GC spine reclaimed by C4) |
| gen_server | ~10x          | **9.8x**         | 11.8x             | flat (within noise) | FAIL    | mailbox + dispatch |
| fib        | ~51x          | **46.9x**        | 44.9x             | ~1.1x better        | FAIL    | **dispatch (the named microbench floor)** |
| ring       | ~99-109x      | **53.7x**        | 64.3x             | **~1.6-2x better**  | FAIL    | scheduler/spawn + footprint |

Raw D-cmp / C-cmp (REPS=9, ms): ring 106.07 / 1.98; sieve 5.44 / 0.52;
factorial 219.32 / 688.33; fib 2383.16 / 50.86; gen_server 20.75 / 2.12.

### Reading the deltas

- **ring -- the new movement (~99-109x -> ~54-64x, ~1.6-2x better).**
  ring is the spawn/scheduling-bound workload (a ring of 1000 procs
  forwarding 1000 tokens = 1M hops, with the spawn burst on the hot
  path). C4 was "ring flat" by design; the improvement here is the
  **X-register right-size** (the eager 1024-slot per-process `Vec<Term>`
  shrunk to a small initial allocation), which cuts the per-spawn
  allocation + zeroing cost. It is still ~54-64x (spawn/scheduler
  overhead dominates), but the register-file allocation that bloated
  every spawn is gone. This is the per-proc-footprint lever paying off
  on a *time* axis, not just the RSS axis (section 2).
- **fib -- marginally better (~51x -> ~45-47x), still the floor.** fib
  never GCs, so its residual is genuine per-instruction dispatch, and
  ADR 0018 establishes ~1.5x on fib is **not reachable by any
  v0.6-scoped lever**. The small improvement is the C16 call/return
  Arc-clone drop touching the call hot path. fib stays the named
  microbench floor -- gated at best-achievable-by-the-interpreter, NOT
  at 1.5x (per ADR 0018 + `performance-bar.md`).
- **sieve / gen_server -- flat within noise.** sieve ~10-14x (the C4
  GC-spine collapse from ~1043x already shipped; the residual is all
  dispatch, and sieve's compute is now so small -- ~5-7 ms -- that it is
  the noisiest row). gen_server ~10-12x (mailbox round-trip + dispatch).
  Neither the X-reg right-size nor C16 materially moved these; both are
  dispatch/mailbox-bound, the levers named below.
- **factorial -- PASS, stable at ~0.32x.** DREAM is ~3x FASTER than C
  BEAM on the bignum-multiply chain. The single named workload that
  meets the bar; unchanged.

### ring lever localisation -- the scheduler/spawn residual is NOT per-slot (2026-06-14, sched/process lane)

A focused profiling pass attacked ring's "scheduler/spawn" residual
from the `dreamvm-sched` + `dreamvm-process` side. The load-bearing
finding **redirects the lever** and is recorded here so future lanes do
not re-chase the wrong layer:

- **ring runs ~90 token hops per scheduler slot, not one.** Instrumenting
  the per-`run_one` slot clock: `ring(100,1000)` = 100 000 hops drained
  in **1 103 slots** (~90 hops/slot); `ring(100,100)` = 10 000 hops in
  200 slots (~50 hops/slot). The 4000-reduction slot budget lets a
  process run many `receive`/`send`/tail-call cycles before it yields.
  So all **per-slot** overhead -- the `ProcessBifCtx` rebuild (~15
  `Arc` clones + 2 `RwLock<Arc<_>>` reads), the trace/profile-hook
  gates, the heap arena install/exit -- is amortised ~50-90x and is a
  negligible fraction of per-hop cost.
- **Per-slot lock-traffic reduction does not move single-thread ring.**
  A generation-guarded cache that turned the two per-slot
  `RwLock<Arc<_>>` reads (`init_args` + `modules` dispatch table) into a
  `Relaxed` atomic load, plus an `AtomicBool` fast-path gate on the
  unconditional `system_profile` emits, were each built and measured.
  An interleaved A/B (21 reps each, same host, back-to-back to cancel
  drift) on `ring(2000,2000)`: before median 355.4 ms / after 354.0 ms
  (**+0.4%, means identical 358.3 vs 358.5 ms**) -- statistically nil.
  The RwLock pair costs ~35 ns in an empty loop, but at ~90 hops/slot
  that is ~0.4 ns/hop. The changes were **reverted** (no measured payoff
  on the single scheduler the VM runs today; the lock-contention benefit
  is real only at the N>1 direction, which is not yet wired). Per the
  "keep only what helps" discipline, they did not land.
- **The token mailbox queue is not the lever either.** `mailbox_tokens`
  pushes a 64 B `Option<SeqTraceToken>` per message; a microbench of the
  steady-state (depth ~1) push_back/pop_front pair measured ~1.4 ns/op,
  and boxing it to 8 B saved ~0.2 ns/op (~0.2% of ring). Not worth the
  cross-crate churn.
- **Where ring's per-hop cost actually lives:** the dispatch-loop
  opcodes executed ~90x/slot (`op_send` + the `receive`/`LoopRec` drain
  -- `dreamvm-interp`) and the per-message heap copy
  (`Process::push_with_token` -> `Term::copy_into` -- `dreamvm-gc` /
  `dreamvm-term`). These are the SAME dispatch + GC-spine layers that
  bound fib/sieve, not a distinct substrate lever. ring is best read as
  a *dispatch + copy* workload with a small spawn-burst prologue, not a
  scheduler-hand-off workload: the X-register right-size already paid the
  spawn-prologue win (~99x -> ~54-64x). The remaining gap moves with the
  dispatch-encoding / IR-count lever (ADR 0018) and the per-message copy
  path, not with sched/process spawn-or-hand-off code.

## 2. Per-proc RSS vs C BEAM (`perf-spawn-rss.sh`)

VmHWM peak-RSS at N idle processes (`receive after infinity`),
baseline-subtracted to isolate the per-process marginal.

| N      | Prior DREAM kB/proc | Current DREAM kB/proc | C BEAM kB/proc | DREAM/C-BEAM |
|--------|---------------------|------------------------|----------------|--------------|
| 1000   | ~12.1               | **5.1**                | 2.5            | ~2.0x        |
| 10000  | ~11.5               | **4.0**                | 2.4            | **~1.7x**    |

Raw VmHWM (current): N=0 base 14916 kB; N=1000 20040 kB; N=10000
54632 kB. erl: base ~77 MB (75.3 MiB); N=10000 ~101 MB.

- **Per-proc marginal at N=10k: ~11.5 kB -> ~4.0 kB (DREAM), a further
  ~3x reduction. The DREAM/C-BEAM ratio collapsed from ~5x to ~1.7x.**
  This is the **X-register right-size** win measured directly: the
  ~8 kB eager 1024-slot `Vec<Term>` the prior doc named as the dominant
  reducible residual is gone (1024 * 8 B = 8 kB -> ~16 * 8 B initial).
- **Trajectory across the three fixes:** ~174 kB (before the per-process
  `BifTable` deep-clone fix) -> ~11.5 kB (after BifTable-Arc fix) ->
  **~4.0 kB** (after X-reg right-size). The DREAM/C-BEAM ratio went
  ~70x -> ~5x -> **~1.7x**.
- **CONTINGENT trigger verdict: WEAKENED further.** The rig's
  X-register-file-scale verdict was already "WEAKENED" at ~11.5 kB
  (below the 32 kB floor estimate); at ~4.0 kB it is now within ~1.7x
  of C BEAM's own per-proc floor. The deeper scheduler-shared X-register
  model (one X-array per scheduler thread, save/restore only live
  X-regs at context switch, OTP's `ErtsSchedulerData.x_reg_array`) is
  **no longer footprint-justified** -- ~4.0 kB/proc * 10k = ~40 MB, not
  the ~320 MB the original 32 kB estimate forecast. The X-reg work, if
  it ships, must now be justified by the *spawn-time* lever (it still
  has secondary leverage on ring) rather than the memory floor.

## 3. Cold-start latency (`perf-cold-start.sh`, Class 4)

In-process criterion `kernel_boot_to_ready` is the bar number (OTP
kernel boot, no binary-startup noise). Two runs:

| Metric                          | Prior        | Current (run 1 / run 2) | Bar       | Verdict |
|---------------------------------|--------------|-------------------------|-----------|---------|
| scheduler_init (bare-VM floor)  | ~0.3 ms      | 0.274 / 0.272 ms        | --        | --      |
| kernel_boot_to_ready (OTP boot) | ~94-122 ms   | **80.6 / 79.7 ms**      | <100 ms   | **PASS** |

- **Class-4 daemon-no-app cold start now PASSES cleanly (~80 ms <
  100 ms), on both runs.** The prior measurement *straddled* the bar
  (94-122 ms; best-case passed, high-load missed). The current build
  clears it with ~20 ms of headroom on both runs -- the dispatch work
  (C16) that shaved the call hot path helps the OTP-kernel-boot path,
  which is itself a long interpreted instruction stream.
- **Binary wall-clock (informational, NOT the bar):** `dream erl
  -noshell halt(0)` 458.3 ms vs `erl` 109.6 ms (**~4.2x**, down from the
  prior ~538 ms / ~3.4x reported in the prior doc -- note the C-BEAM
  baseline also moved with host noise). This reflects the same dispatch
  overhead the throughput rig shows; it is NOT the Class-4 bar (the
  criterion in-process number is).
- **Phoenix-app cold start (the second Class-4 bullet, <1.5x of `erl
  -boot`) is still NOT measured** -- no acceptance Phoenix boot harness
  with a wall-clock oracle exists. Unchanged gap.

## 4. Distribution throughput (`perf-dist-throughput.sh`, Class 3)

The 2-node dist rig DID run cleanly in this environment (private epmd +
a C-BEAM `erl` responder running rex; DREAM `dist_storm` driver vs an
`erl` rpc-loop baseline against the SAME responder). Two passes:

| Leg          | DREAM msg/s (p1 / p2) | C-BEAM msg/s (p1 / p2) | C/D (p1 / p2) | Verdict |
|--------------|-----------------------|------------------------|---------------|---------|
| small (8 B)  | 52454 / 48947         | 82364 / 78900          | **1.57x / 1.61x** | FAIL (marginal) |
| large (256 KiB) | 10401 / 14245      | 24904 / 17948          | **2.39x / 1.26x** | STRADDLE (host-noisy) |

DREAM-driver RTT percentiles (us, against the C-BEAM responder):
small p50 16-20 / p95 26-27 / p99 34; erpc p50 14-15 / p95 25-26 /
p99 30-33. C-BEAM small p50 12 us.

- **small msg throughput: STRADDLES the 1.5x bar (host-noise-dominated),
  NOT a clean ~1.6x FAIL.** A focused re-measurement on this shared box
  (10 passes, two binaries) put the small-msg C/D across the full range
  **1.18x - 1.77x, median ~1.45-1.47x** -- the ratio bounces across the
  bar boundary run to run with a ~+-0.25 swing driven by host contention
  (sibling `cargo test -p dreamvm` load), not by a stable DREAM deficit.
  DREAM 48.7k-64.1k msg/s; C-BEAM 60.3k-83.4k. RTT p50 16-20 us vs C-BEAM
  12 us (~1.3-1.7x latency). The prior "consistently ~1.6x" reading was a
  3-pass artifact of a busier box; the honest characterisation is "on the
  bar, noise-limited."
- **The "per-message encode/copy overhead" lever was investigated and
  MEASURED -- it is NOT the small-msg bottleneck.** The dist-client hot
  path the rig exercises lives entirely in the *erly* crates
  (`erly-rpc-tokio::AsyncClient` -> `erly-erldist-tokio::DistConnection`
  send/poll -> `erly-erldist` ETF encode/frame); `dreamvm-distribution`'s
  `DistTransport` is a pure pass-through with no leverage here. The real
  per-message waste -- `Connection::send` returning a fresh `Vec` the
  adapter copies again into `write_buf` (alloc + 2 copies/msg), plus a
  fresh 4 KiB `BytesMut` per reply poll -- was removed on the erly branch
  `perf-dist-small-msg-zerocopy` (`send_into` + a reused inbound read
  buffer; wire bytes byte-identical, erly tests green). An **interleaved
  A/B** (6 passes each, same responder, drift-cancelling) showed
  **base vs modified DREAM throughput statistically identical (C/D mean
  1.47x both)**: the 8-byte RTT is dominated by the async round-trip
  machinery (oneshot hop + `select!` driver + read/write syscalls,
  p50 ~16 us), and the encode allocations are a few hundred ns -- below
  the measurement floor. The cleanup is sound (it helps bandwidth /
  high-fanout paths) but it is NOT the lever that flips the small-message
  bar. **Closing this bar needs the async RTT machinery itself
  (channel-hop + driver-loop + syscall count), a deeper change than a
  one-shot safe optimization.**
- **large (256 KiB, past the ~64 KiB dist fragmentation threshold):
  STRADDLES the bar** -- 1.26x on the second pass, 2.39x on the first;
  the C-BEAM baseline itself swung 24904 -> 17948 msg/s, so this leg is
  host-noise-dominated on a shared box. The load-bearing FINDING is
  **correctness**: the fragmentation path WORKS -- DREAM completed all
  1000 large round-trips on both passes (no connection breakage,
  byte_size oracle matched), at ~2.7-3.7 GB/s. Dist fragmentation
  correctness (a v0.6-IN hard prerequisite) is confirmed end-to-end.
- **erpc RTT: p50 14-15 us** -- within ~1.2x of the C-BEAM small-msg
  p50, the tightest dist number.
- **Cluster-formation timing showed n/a** -- the rig's daemon-up signal
  greps the daemon log for "registered with EPMD" within a 30s window
  and did not catch it before the report rendered. This is a
  log-timing/harness artifact, NOT a dist failure: the throughput legs
  all completed against a real responder, proving the dist path is live.
  The formation-timing leg should be re-run on a quiesced host (or the
  log-grep window widened) for a clean cold-formation number; it is not
  a perf regression.

## Gate-2 verdict (current)

**Gate 2 (comparable-or-better perf vs C BEAM): NOT closed. The application
gate PASSES only on the latency-bound synchronous floor; under saturation it
FAILS by ~26x at a MATCHED scheduler count (was reported ~52-70x; that was a
scheduler-default confound -- corrected 2026-06-14).**

The single most important Gate-2 update since the prior flip-ON measurement is a
CORRECTION, not a win: **Workload class 1 (Phoenix LiveView under load) was
deepened (2026-06-14) past the synchronous ping/pong floor, and the deeper modes
break the bar.** The synchronous channel round-trip is at parity (PASS), but a
**saturation** sweep (a pipeline of in-flight requests per client) exposes a
large throughput gap -- the SAME order as fib/sieve -- and **PubSub fan-out**
is ~2-3x over the bar.

**Scheduler-confound correction (2026-06-14):** the original saturation number
(~52-70x) compared DREAM on 1 BEAM scheduler vs C BEAM on 32 -- the rig passed
no `+S` and the VMs' defaults differ (OTP `erl` = ncpu = 32 here; the DREAM
daemon defaults `scheduler_count` to 1). At a MATCHED `+S 1` (both
single-threaded -> zero parallelism confound) the saturation gap is **~26-27x**:
removing C BEAM's 32-way parallelism HALVES the gap but does NOT close it -- the
pure single-thread dispatch+copy gap is ~26x, still a hard FAIL of the same
order as fib/sieve. **fan-out is unchanged at matched schedulers (~2.34x) -- it
was never a scheduler artifact.** The fair `+S 32` vs `+S 32` (full-parallelism)
number is now MEASURABLE (the multi-scheduler WS-serving bug was FIXED
2026-06-14, ADR 0014 -- N>1 now serves with 0 errors + 0 panics; see
`docs/crates/dreamvm-cli.md` "Multi-scheduler serving"): **`+S 32` saturation =
~56x throughput vs C BEAM** (DREAM 1833 rt/s vs C BEAM 102 170 rt/s, 16 clients
x pipeline 8). That is WORSE than the matched `+S 1` ~26x because DREAM keeps
STATIC placement (no mid-flight process migration -- migrating an in-flight IO
process stalls its connection), so serving stays effectively single-scheduler
while C BEAM uses all 32. So the dispatch cliff (~26x at `+S 1`) is real AND the
cross-core parallelism that would close the `+S 32` gap is the documented
post-R6 migration follow-on -- working parallelism does NOT yet bring saturation
toward 1.5x. The synchronous pingpong floor PASSES at `+S 32` (~1.0x, 0 errors,
0 panics) -- it is latency-bound, so single-vs-multi-scheduler does not matter
there.

**Spawn-placement balancing lane (M6, 2026-06-14): the safe cross-core
increment did NOT pan out for serving -- inherited-socket hazard, daemon stays
static.** Root cause of the non-scaling re-confirmed: static spawn placement
(every per-connection handler stays on the acceptor's scheduler). The hoped-for
safe fix was OTP's emigrate-at-enqueue (`select_enqueue_run_queue` ->
`erts_check_emigration_need`, `erl_process.c:6660`) applied to a child's FIRST
enqueue, on the premise that a never-run child owns no I/O. **MEASURED FALSE for
serving:** ThousandIsland hands the freshly-accepted connection SOCKET to the
handler it spawns, so re-homing that child severs the socket -- at `+S 32` the WS
upgrade never completes (placement-ON => 4/4 clients error, 0 roundtrips;
placement-OFF => 0 errors, serves). Same async-I/O-migration hazard as
steal-on-idle, surfacing at spawn time. So the M6 **mechanism** landed +
proven-to-spread (`tests/spawn_placement_balancing.rs`: fixture children fan out
across schedulers, routing coherent, no loss) but the **daemon keeps it OFF**;
the `+S 32` saturation number is UNCHANGED at ~56x (DREAM stays ~1833 rt/s).
Making spawn-placement safe for serving needs the inherited socket resource to
migrate WITH the process -- the same deep work as mid-flight I/O migration (the
sequenced R6 plan in `docs/crates/dreamvm-sched.md`). The lane's honest ceiling
is unchanged: even perfect parallelism recovers DREAM toward the ~26x per-thread
floor (C BEAM itself scales only ~2.2x on this workload), so it is
scaling-hygiene + not-widening, not Gate-2 closure. **Rig note:** the slot's
acceptance `_build` was found stale (LiveView/Bandit deps un-compiled for prod,
breaking the WS upgrade on BOTH VMs); `mix compile` in `acceptance/phoenix_app`
restored it before these measurements. See the Class-1 section below +
`perf-phoenix-liveview-load-2026-06-14.md` (scheduler-confound section + the two
new blockers).

**R6 increment #2 -- socket-resource migration, ROOT CAUSE CORRECTED
(2026-06-14).** The increment chartered as "make spawn-placement safe by
migrating the inherited socket resource with the process" was investigated
end-to-end against the current substrate. Two findings, both evidence-backed:

1. **The previously-recorded M6 root cause is WRONG.** The claim "the inherited
   socket's reactor registration is bound to the acceptor's scheduler, so
   re-homing severs it" does not match the code. There is NO per-scheduler
   reactor registration:
   - The tokio runtime is ONE shared `Builder::new_multi_thread()` runtime
     (`daemon_cmd.rs`); every scheduler thread (primary + siblings) only
     `Handle::enter()`s it -- none owns an I/O driver.
   - Every socket reader / accept future is `handle.spawn`ed onto that shared
     runtime (`spawn_socket_reader`, `bif_prim_inet_async_accept_2`,
     `trap_io`); they run on tokio's IO worker pool, NOT on a scheduler thread.
   - Active-mode delivery (`socket_delivery_registry`), async-accept completion
     (`inet_async_inbox`), and the passive-recv trap (`Process.pending_trap`,
     polled with a noop waker because the `JoinHandle` is already-ready) ALL
     live on VM-wide shared state and are drained by each scheduler filtered on
     `ProcessTable::contains(owner)`. So they FOLLOW the process by residency
     across a re-home -- there is nothing scheduler-bound to "sever."
   The only genuinely scheduler-bound socket state is the in-flight trap future
   on a `TrapWaiting` process, and `Process::is_migratable()` already pins those
   (returns false for `TrapWaiting`), so M6 never re-homes a process mid-trap.

2. **M6-ON still breaks serving -- but as a RACE, not a sever, and with ZERO
   throughput upside.** Measured on the committed rig
   (`scripts/perf-phoenix-liveview-load.sh`, M6 flipped on via the
   `DREAM_SPAWN_PLACEMENT=1` diagnostic gate added to `daemon_cmd.rs`):

   | config (saturation) | DREAM rt/s | errors | note |
   |---|---|---|---|
   | M6 OFF, +S32, 32cl/p8 | 838 | 0 | shipped default (box busier than the recorded ~1833) |
   | M6 ON,  +S32, 32cl/p8 | 0   | 32 | total collapse under saturation |
   | M6 ON,  +S8,  8cl/p4  | ~291| 7 (x3 runs, stable) | degraded, NOT total |
   | M6 ON,  +S4,  4cl/p2  | ~317| 3 | degraded, NOT total |

   The error count tracks concurrency DETERMINISTICALLY (3 @ +S4, 7 @ +S8 every
   run, 32 @ +S32) -- a systematic per-N-connections race, not random noise. A
   true socket-sever would fail 100% of connections deterministically; instead
   4759 trap resumes succeeded at +S4 with only 3 failures. The crash signature
   is an Elixir-side `gen_server` error whose report fails in
   `Inspect.Reference.inspect/2` (a `#Reference<>`), pointing at a monitor/ref
   landing in a bad state during the spawn-time handoff -- a migration race in
   the link/monitor/signal forwarding, NOT a missing "socket migration"
   primitive. Crucially, **M6-ON did NOT raise throughput** (291 rt/s @ +S8 is
   WORSE than the 838 baseline @ +S32): re-homing buys no parallelism here
   because the workload is dispatch/copy-bound, not run-queue-bound -- the
   honest-ceiling prediction (C BEAM scales only ~2.2x; DREAM recovers only
   toward the ~26x per-thread floor) holds.

   **Verdict: no-win, reverted to no shipped behaviour change.** The daemon
   keeps M6 OFF (correct -- serving is 0-error). The `DREAM_SPAWN_PLACEMENT=1`
   gate is left in place as the default-OFF reproduction harness for the next
   engineer. The genuine next step is NOT a socket-resource-migration primitive
   (the sockets already migrate fine); it is hunting the spawn-time migration
   race in link/monitor/signal forwarding (`apply_cross_sched_signal`
   forward-on-miss vs the M6 override-publish window) -- and that hunt is
   correctly DE-PRIORITISED because closing it yields no throughput on this
   workload. The dominant Gate-2 lever remains dispatch/codegen + per-proc
   footprint, not cross-core placement.

See the Class-1 section below +
`perf-phoenix-liveview-load-2026-06-14.md`. ADR 0018 is right that the application workloads (not fib) are
the gate; the finding is that those application workloads do NOT yet clear the
bar under load, even after the confound is removed.

Named compute workloads that PASS: **1 of 5 (factorial)** -- unchanged
count, but ring nearly halved its gap (~99x -> ~54-64x). Per ADR 0018 the
compute-microbench miss (esp. fib) is the structural switch-interpreter floor,
NOT the v0.6 gate.

Across ALL measured workloads (5 compute + 2 dist + cold start + Class-1 app
load = 9):

- **PASS (4):** factorial (~0.32x), cold-start daemon-no-app (~80 ms <
  100 ms, NEWLY passing -- was straddling), the per-proc RSS gap now within
  ~1.7x (the X-reg footprint CONTINGENT is de-triggered), and **Class-1
  Phoenix LiveView SYNCHRONOUS channel round-trip (1.10x at 16 clients,
  0.68x/DREAM-faster at 32) -- PASS only on the latency-bound floor (see the
  saturation FAIL below)**.
- **FAIL, NEWLY measured Class-1 application sub-workloads (2):** Class-1
  **saturation** at a MATCHED `+S 1`: **~26-27x throughput, ~25-28x p50** -- the
  SAME dispatch order as fib/sieve, rock-stable (corrected from the confounded
  ~63-64x, which was DREAM-on-1 vs C-BEAM-on-32). Class-1 **fanout** (PubSub
  broadcast amplification) at matched `+S 1`: ~2.34x rate, ~4.24x p50 (unchanged
  -- never a scheduler artifact). Both over 1.5x. **Re-measured 2026-06-14 after
  the binary-share + copy_into-immediate landings: both unchanged within noise --
  the messaging residual is dispatch-bound, not copy-bound** (the fan-out payload
  is below the 64-B share cutoff; saturation carries no binaries at all). The
  fair `+S 32` vs `+S 32` parallel-throughput number is now MEASURABLE (the N>1
  WS-serving bug was FIXED 2026-06-14, ADR 0014): `+S 32` saturation = **~56x**
  (DREAM stays effectively single-scheduler under static placement vs C BEAM's
  32; closing it is the post-R6 mid-flight-migration follow-on -- see backlog
  "Substrate / scheduler readiness"). Class-1 **presence churn** is BLOCKED on a
  DREAM Tracker interp bug.
- **STRADDLE / noise-limited (1):** dist small-msg throughput (C/D
  1.18x-1.77x, median ~1.45-1.47x) -- on the bar, host-noise-dominated,
  not a stable miss. The obvious "per-message encode/copy" lever was
  measured (erly `send_into` + reused read buffer) and **does not move
  it** (interleaved A/B: 1.47x both); the residual is the async RTT
  machinery, not encode allocations.
- **STRADDLE / host-noisy (1):** dist large-msg (1.26-2.39x) -- but
  fragmentation correctness confirmed.
- **FAIL, dispatch/mailbox-bound (3):** fib (~45-47x, the named
  microbench floor -- gated at best-achievable per ADR 0018, not 1.5x),
  sieve (~10-14x, GC spine reclaimed, residual all dispatch),
  gen_server (~10-12x, mailbox + dispatch).

### The dominant remaining residual

**Interpreter dispatch is the single dominant residual** on the worst
remaining compute FAILs (fib ~46x pure dispatch, sieve ~12x all
dispatch). It is the SAME cliff that perf-blocks the compat-tool boot
path. Per ADR 0018, fib specifically is the structural floor of a
safe-Rust *switch* interpreter and is NOT 1.5x-reachable by any
v0.6-scoped lever; the realistic v0.6 perf gate is the application
workloads + the compute mix, where the levers are
dispatch-encoding/IR-count (ahead of the JIT) + scheduler + mailbox,
NOT the JIT (which buys only ~2x-4x and cannot close fib's ~46x alone).

### Highest-leverage remaining lever, per workload

| Workload   | Residual         | Highest-leverage lever (ADR-0018 priority)                       |
|------------|------------------|------------------------------------------------------------------|
| fib        | pure dispatch    | instruction encoding (superinstructions / operand pre-resolution) + IR instruction-count reduction; gated at best-achievable, NOT 1.5x |
| sieve      | dispatch         | same dispatch-encoding/IR-count attack (GC spine already reclaimed by C4) |
| gen_server | mailbox+dispatch | mailbox round-trip path + the dispatch lever above              |
| ring       | dispatch + copy  | dispatch-encoding/IR-count (per-hop opcodes, ~90/slot) + the per-message heap-copy path -- NOT a per-slot sched/spawn lever (localised 2026-06-14: spawn-prologue already paid by the X-reg right-size; per-slot overhead is amortised ~90x and measured nil on single-thread ring) |
| dist small | async RTT path   | NOT the encode/copy allocations (measured: erly `send_into` + reused read buffer = 1.47x both, no move). The residual is the async round-trip: oneshot channel-hop + `select!` driver loop + read/write syscall count. Straddles the bar (1.18x-1.77x, median ~1.46x), host-noise-limited; the remaining lever is erly-side async RTT. |

### Class-1 Phoenix-LiveView under load -- NOW MEASURED (2026-06-14)

The Class-1 gap below is **closed for the measurable slice**. A new load rig
(`scripts/perf-phoenix-liveview-load.sh` + the `ws-load-client` driver from
`crates/dreamvm-acceptance/src/ws_load.rs`) boots the same compiled
`dream_acceptance` Phoenix app on DREAM (shipped flip-ON) and C BEAM (OTP
29.0.1, same ebins + sys.config) and drives N concurrent TLS WebSocket
clients through the Phoenix.Channel ping/pong round-trip -- the real
message/IO-bound application hot path (handle_in/3 -> reply -> WS frame),
the floor of the LiveView-event path. Full methodology + verbatim output:
`docs/process/perf-phoenix-liveview-load-2026-06-14.md`.

**Result: MIXED -- the synchronous floor PASSES, saturation + fan-out FAIL.**
The rig was deepened (2026-06-14) with three more driver modes; 3 of the 4
Class-1 sub-workloads are now measured on DREAM (was 1), and the verdict is no
longer a clean PASS:

| Sub-workload (mode)   | ratio (DREAM vs C BEAM)            | verdict |
|-----------------------|------------------------------------|---------|
| pingpong (sync floor) | 1.03-1.10x throughput + latency    | PASS    |
| saturation (`+S 1` vs `+S 1`)| **~26-27x** throughput, ~25-28x p50 | **FAIL** |
| fanout (`+S 1` vs `+S 1`)  | ~2.34x deliveries/s, ~4.24x p50 | **FAIL** |
| presence churn        | not measurable (DREAM Tracker crash) | BLOCKED |
| saturation (`+S 32` vs `+S 32`)| not measurable (DREAM N>1 WS bug) | BLOCKED |

(Saturation/fanout above are at a MATCHED `+S 1`. The earlier ~63-64x saturation
figure was a scheduler-default confound -- DREAM-on-1 vs C-BEAM-on-32; corrected
2026-06-14, see the Gate-2 verdict's scheduler-confound paragraph.)

**Re-measured 2026-06-14 (slot-2 lane) after the large-binary message-copy share
(`term_copy` binary1m ~1400x) + the `copy_into` immediate fast path: fan-out and
saturation are UNCHANGED within noise.** The copy half of the messaging cost
improved enormously on the microbench but moved the Phoenix path by zero,
because the fan-out payload is below the share cutoff -- the broadcast term is
the tiny on-heap tuple `{:bump, 1}` (not a binary; the int already takes the
immediate fast path) and the LiveView diff serializes to a sub-64-B on-heap
binary (still copied inline). The residual is **dispatch-bound, not copy-bound**:
the N per-delivery re-render + diff + JSON-serialize + scheduler hand-offs are
interpreter dispatch, the same cliff that bounds fib/sieve/saturation. Saturation
carries no binaries at all and is ~100% dispatch+scheduler -- the cleanest proxy
for the cliff carried into the app path. The copy lever is now spent for this
workload; closing fan-out/saturation needs the dispatch-encoding / IR-count
lever (ADR 0018) + scheduler/mailbox, not more copy work. The binary-share is
the correct fix for *large-payload* fan-out (big assigns / large JSON frames /
asset pushes), which the current rig cannot exercise (no `--payload-size` knob).
Full re-measurement + decomposition: `perf-phoenix-liveview-load-2026-06-14.md`.

Original synchronous ping/pong (still holds, the latency-bound floor):
16 clients 1.10x throughput / 1.07x p50 / 1.40x p99 PASS; 32 clients 0.68x
throughput (DREAM faster) PASS.

**Revised reading:** the earlier "Gate-2 app-workload PASSES" was true only for
the latency-bound synchronous request shape. The **saturation** mode (pipeline
of in-flight requests per client) makes the SAME app workload throughput-bound
and the gap is ~26-27x at a MATCHED `+S 1` -- the SAME order as the fib/sieve
dispatch microbenches, and rock-stable across runs (DREAM ~1730-1870 rt/s
regardless of `+S`; C BEAM ~47-49k rt/s at `+S 1`, ~98-131k at `+S 32`). The
earlier ~63-64x was a scheduler-default confound (DREAM-on-1 vs C-BEAM-on-32);
removing C BEAM's parallelism halves the gap but the residual ~26x is the pure
single-thread dispatch cost and is still a hard FAIL. So the dispatch cliff DOES
carry into the application path once it stops being RTT-bound. **fanout** (1
publish -> N LV re-render diffs) is ~2.34x at matched `+S 1` (unchanged from the
confounded run -- never a scheduler artifact, modest, within reach); 400/400
deliveries correct every run
(BEAM-compat intact). The 2026-06-14 binary-share + copy_into-immediate landings
left both UNCHANGED within noise -- the messaging residual is dispatch, not copy
(see the re-measurement note in the table above). **presence churn** is blocked by a real DREAM interp bug: the
Phoenix.Tracker heartbeat crashes (`FunctionClauseError in
Phoenix.Tracker.State.down_replicas/1` -- a `for {k,v} <- map` comprehension
yields the wrong shape). Filed; routed to the interp/maps lane.

Full methodology + verbatim output for all modes:
`docs/process/perf-phoenix-liveview-load-2026-06-14.md`.

### What was NOT measured (honest gaps)

- **Class-1 Phoenix-LiveView: saturation + fan-out + `+S 32`-vs-`+S 32` NOW
  MEASURED (and FAIL); Presence churn BLOCKED; browser render still not
  measured.** The sync floor PASSES (`+S 32` ~1.0x, 0 errors, 0 panics); at a
  MATCHED `+S 1` saturation (~26-27x, corrected from the confounded ~63-64x) and
  fan-out (~2.34x) FAIL (re-measured 2026-06-14 post binary-share; unchanged --
  dispatch-bound, not copy-bound). The fair `+S 32`-vs-`+S 32` number is now
  MEASURABLE (the N>1 WS-serving bug was FIXED 2026-06-14, ADR 0014) and =
  **~56x** saturation -- WORSE than matched `+S 1` because DREAM keeps static
  placement (no mid-flight migration), so serving stays effectively
  single-scheduler vs C BEAM's 32. Closing it (working cross-core parallelism)
  is the post-R6 mid-flight-migration follow-on; it does NOT yet bring saturation
  toward 1.5x. Presence churn is blocked on a DREAM Tracker interp bug
  (`down_replicas/1` map-comprehension). 3 of 4 sub-workloads now have a DREAM
  number; the gate is no longer "PASS".
- **Class-1 fan-out of LARGE payloads (>64 B).** The binary-share win benefits
  fan-out of large payloads, but the rig's fan-out payload (`{:bump, 1}` + a
  sub-64-B counter diff) is below the cutoff, so the share is unexercised here.
  No `--payload-size` knob exists; a payload-size sweep (crate-source follow-on)
  is owed to find the crossover at which the binary-share starts moving fan-out.
- **Class-4 Phoenix-app cold start** (the <1.5x-of-`erl -boot` bullet).
  No acceptance Phoenix boot wall-clock harness. NOT MEASURED.
- **Cluster cold-formation timing** -- the dist rig's formation leg
  returned n/a (log-grep window artifact, not a failure). Re-run on a
  quiesced host for a clean number.

## Backlog item filed

The dist small-msg straddle is reframed (see Section 4): not a stable
~1.6x miss but a host-noise-limited bar-boundary case, and the obvious
per-message encode/copy lever was measured and rejected. The remaining
lever -- the async RTT machinery -- is captured in the backlog under
Class-3 dist throughput with the measurement notes (interleaved A/B,
1.47x both). The erly zero-copy cleanup is preserved on the erly branch
`perf-dist-small-msg-zerocopy` (not merged: it does not move this bar and
belongs to the erly gate/pool, not this dreamvm lane).

### Follow-up measurement note (dist-client lane)

The dreamvm-distribution crate has NO leverage on the small-msg RTT: the
hot path is entirely the erly dist-client stack (`erly-rpc-tokio` ->
`erly-erldist-tokio` -> `erly-erldist`). Any real small-msg lever is an
erly change (async driver / channel-hop / syscall-batching), routed
through the erly agent-pool, not a dreamvm slot.
