# Perf -- Phoenix LiveView under load (Workload class 1), DREAM vs C BEAM -- 2026-06-14

The first real measurement of the v0.6 **Workload class 1** gate
(`docs/stewardship/performance-bar.md` -- "Phoenix LiveView under load").
Until now this gate was UNMEASURABLE: no load rig existed, only the
acceptance suite (which proves correctness, not throughput). The honest-gaps
section of `perf-bar-current-2026-06-14.md` records it as NOT MEASURED. This
doc closes that gap.

ADR 0018 is the reason it matters: the v0.6 perf gate is NOT the compute
microbenches (fib is the structural switch-interpreter dispatch floor,
gated at best-achievable, not 1.5x). **The real gate is the application
workloads** -- Phoenix LiveView, distribution throughput, cold start -- which
are message/IO-bound, exactly where a BeamAsm-class JIT contributes ~1x and
the substrate (scheduler + mailbox + IO), not dispatch, is the lever. This
rig measures that gate on the slice that runs on a headless box.

> ## CORRECTION (2026-06-14, scheduler-confound lane) -- the ~52-70x saturation number was a MATCHED-SCHEDULER artifact; the honest gap is ~26x
>
> The original saturation run below compared **DREAM on 1 BEAM scheduler vs C
> BEAM on 32**: the rig passed no `+S` to either VM, so each used its own
> default -- OTP `erl` defaults `+S` to the logical-core count (32 on this
> host), the DREAM daemon defaults `scheduler_count` to **1**
> (`daemon_cmd.rs`). Confirmed empirically: the dist-less DREAM daemon spawns
> exactly **1** scheduler OS thread at its default and **32** at `+S 32` (OS
> thread count 34 -> 65); C BEAM reports `schedulers_online` 1 and 32 under
> `+S 1` / `+S 32`. So the ~52-70x was part confound, part real dispatch gap.
>
> **At a MATCHED scheduler count the saturation gap is ~26-27x, not ~52-70x:**
>
> | comparison                | DREAM rt/s | C BEAM rt/s | ratio   | verdict |
> |---------------------------|-----------:|------------:|--------:|---------|
> | `+S 1` vs `+S 1` (run 1)  |     1863.7 |     48667.3 | **26.1x** | FAIL |
> | `+S 1` vs `+S 1` (run 2)  |     1731.4 |     47025.3 | **27.2x** | FAIL |
> | original (1 vs 32, default)|    ~1870  |    98k-131k | ~52-70x | FAIL |
>
> DREAM's saturated throughput is ~1730-1870 rt/s **regardless of `+S`** (it
> was always effectively 1 -- see the multi-sched blocker). C BEAM's drops from
> ~98-131k (32 sched) to ~47-49k (1 sched), a ~2-2.7x parallel-scaling factor.
> Halving out C BEAM's parallelism HALVES the gap (~52-70x -> ~26x) -- but
> **~26x is still a hard FAIL**, the SAME order as fib/sieve. fan-out is
> UNCHANGED at matched `+S 1` (~2.34x deliveries, ~4.24x p50) -- it was never a
> scheduler artifact.
>
> **The MATCHED `+S 32` vs `+S 32` comparison cannot be taken:** DREAM cannot
> serve WS traffic at N>1 today (a real multi-scheduler IO-serving bug -- see
> the new section "Multi-scheduler under WS load is BROKEN" below). So the
> honest single-thread-vs-single-thread number (~26x) is the fair dispatch-cost
> isolation; the parallel-throughput comparison is blocked on that bug.
>
> **Net for the Gate-2 escalation:** the confound REDUCED the saturation gap by
> ~2x but did NOT collapse it -- the dispatch cliff is real and Gate-2 saturation
> still FAILs by ~26x at matched schedulers. The escalation STANDS (with the
> number corrected from ~52-70x to ~26x). See the new sections below + the
> readiness-audit Gate-2 box. NB: DREAM's default `+S 1` is itself an
> OTP-divergence (OTP defaults to ncpu) worth a follow-up once multi-sched
> serving is fixed.

## Headline

**The Gate-2 app-workload PASS holds only on the latency-bound floor; under
saturation + fan-out it BREAKS the bar.** The synchronous ping/pong round-trip
(one ping-at-a-time per client) is at parity (~1.0x, PASS) -- that is the
original headline below, and it stands. But the deeper Class-1 sub-workloads,
measured here for the first time, are over the bar:

- **PubSub broadcast fan-out: ~2.0-2.2x deliveries/s, ~3.0-3.3x fan-out
  latency (FAIL, but a modest factor).** Stable across runs at 8 subscribers.
- **Saturation sweep (8 in-flight/client): ~52-70x throughput, ~105-112x p50
  (FAIL, hard).** This is the counterexample. The synchronous pattern hid it
  because per-client throughput was RTT-bound and the server never saturated;
  with a pipeline of in-flight requests, DREAM's per-message dispatch +
  scheduler cost is fully exposed -- the SAME dispatch cliff (fib ~46x, sieve
  ~12x) DOES carry into the application path once the workload is
  throughput-bound rather than latency-bound.
- **Presence churn: BLOCKED on DREAM** by a real Phoenix.Tracker heartbeat
  crash (a `for {k, v} <- map` comprehension over the replicas map yields the
  wrong shape -> `FunctionClauseError in Phoenix.Tracker.State.down_replicas/1`
  once 2+ presences exist on a `nonode@nohost` node). An interp/maps bug, not a
  driver bug -- the same crash bounds the fan-out window to <1.5s (see below).

**Revised reading of ADR 0018's thesis:** the application path is at parity on
the *latency-bound* synchronous request shape, but the dispatch cliff is NOT
fully amortised away on the *throughput-bound* (saturation) and
*message-amplified* (fan-out) shapes. The earlier "the dispatch cliff does NOT
carry into the application path" was true only for the synchronous floor; the
saturation number is the first counterexample, and it is large.

### Original headline (synchronous ping/pong floor -- still holds)

**DREAM is within 1.5x of C BEAM on the synchronous channel round-trip -- it
PASSES that slice of the Workload-class-1 bar.** At 16 concurrent clients DREAM
is ~1.0-1.1x of C BEAM on throughput and p50. At 32 concurrent clients DREAM is
*faster* than C BEAM (throughput 0.68x). This is the message/IO-bound,
latency-dominated floor of the LiveView-event path.

## What the rig measures

The rig (`scripts/perf-phoenix-liveview-load.sh`) boots the **same compiled
`dream_acceptance` Phoenix app** -- the acceptance suite's app, already
proven byte-correct on both VMs (`crates/dreamvm-acceptance/tests/`) -- on:

- **DREAM**: the shipped flip-ON release `dreamvm-cli daemon` (`default =
  ["unsafe-arena"]`, the C4 copying collector live), dist-less single-node,
  HTTPS endpoint, `[boot] start_apps = ["dream_acceptance"]`.
- **C BEAM**: the mise-pinned OTP 29.0.1 `erl`, the *same* ebins on the code
  path (`-pa`), the *same* HTTPS sys.config (server:true, cert/key, Bandit),
  `application:ensure_all_started(dream_acceptance)`.

Both serve over real TLS WebSockets. The load driver
(`ws-load-client`, built from `crates/dreamvm-acceptance/src/ws_load.rs`)
opens N concurrent TLS WebSocket clients, each joins the
`DreamAcceptanceWeb.PingChannel` (`ping:loadN`) and fires `"ping"`
`phx_event`s back-to-back, waiting for each `{"pong": true}` reply before the
next. Every round-trip is timed.

**Why ping/pong is the right path:** a `phx_event` walks the full
Phoenix.Channel dispatch -> `handle_in/3` -> reply -> JSON-serialize -> WS
frame path inside the VM. That is the message/IO-bound application hot path
the bar names -- the server-side path a LiveView event also takes. It is the
*floor* of the LiveView-event path (mount/event/diff is strictly heavier), so
this is a clearly-labelled lower-bound proxy for LiveView-event throughput.
It is NOT a synthetic microbench: it exercises the real Phoenix supervision
tree, the real serializer, real Bandit WS framing, the real mailbox + GC +
scheduler substrate, end to end over a real socket.

**BEAM-compat:** the rig adds load + timing on top of the already-proven
correctness path. The same `.beam` modules serve both VMs; the rig does not
change app semantics. Both legs reported zero errors on every pass.

## Convention

Throughput ratio = **C-BEAM / DREAM** (>=1 means DREAM slower). Latency ratio
= **DREAM / C-BEAM** (>=1 means DREAM slower). Lower is better in both;
**<= 1.5 PASSES** the v0.6 bar; > 1.5 means DREAM is slower by that factor.
Same direction as every other rig + the readiness-audit Gate-2 table.

## Environment

- Date: 2026-06-14. Host: Linux x86_64 (kernel 7.0.11-arch1-1), 32 logical
  CPUs. Shared dev box -- numbers are indicative, not laboratory-grade; for a
  release gate re-run on a quiesced host. (Same caveat as the other rigs.)
- DREAM: `/home/devuser/dream-slot-1-disk/release/dreamvm-cli`, the shipped
  flip-ON release build.
- C BEAM: mise OTP 29.0.1 (`erl`), the pinned oracle.
- Both run the same `acceptance/phoenix_app/_build/prod/lib` ebins + OTP +
  Elixir stdlib ebins, the same HTTPS sys.config, the same load driver.

## Results (verbatim rig output)

### Pass 1 -- 16 concurrent clients, 4000ms

```
  metric                          DREAM         C BEAM      ratio  verdict
  throughput (rt/s)               339.7          374.8      1.10x     PASS
  latency p50 (us)              43971.0        41053.0      1.07x     PASS
  latency p99 (us)              59221.0        42319.0      1.40x     PASS
  errors: DREAM=0 C BEAM=0
  Overall verdict: PASS
```

Raw: DREAM 1443 roundtrips / 4248.3ms; C BEAM 1552 roundtrips / 4140.5ms.

### Pass 2 -- 32 concurrent clients, 5000ms

```
  metric                          DREAM         C BEAM      ratio  verdict
  throughput (rt/s)               695.8          475.6      0.68x     PASS
  latency p50 (us)              43602.0        44408.0      0.98x     PASS
  latency p99 (us)              73360.0       109877.0      0.67x     PASS
  errors: DREAM=0 C BEAM=0
  Overall verdict: PASS
```

Raw: DREAM 3467+ roundtrips; C BEAM 3467 roundtrips / 7289.3ms.

## Deeper modes (2026-06-14, the Class-1 completion)

The rig was extended with three driver modes (additive to the same
`ws_load.rs` driver + `ws-load-client` binary + script; reusing the
boot/PKI/TLS-WS/dual-VM scaffolding). The script now runs a set of MODES
(`MODE` env; default `pingpong saturation` -- the two robust in sequence;
`MODE=fanout` / `MODE=presence` standalone; `MODE=all` runs every mode in one
daemon). Convention unchanged: rate ratio = C-BEAM/DREAM, latency ratio =
DREAM/C-BEAM, lower better, <=1.5 PASSES.

### Mode: saturation -- concurrent-in-flight ping/pong (the throughput knee)

`run_saturation` keeps `--pipeline` requests in flight per client at once
(default 8), instead of one-at-a-time. This removes the per-client RTT
serialization that bounded `pingpong`, so the number approaches the server's
true service rate. Verbatim (16 clients, pipeline 8, 5000ms; two runs):

```
  metric                         DREAM        C BEAM     ratio  verdict
  sat throughput rt/s           1869.1      131109.4    70.15x     FAIL   (run 1)
  sat throughput rt/s           1878.7       98105.8    52.22x     FAIL   (run 2)
  latency p50 (us)             62945.0         561.0   112.20x     FAIL   (run 1)
  latency p50 (us)             62452.0         592.0   105.49x     FAIL   (run 2)
  errors: DREAM=0 C BEAM=0
```

**This is the load-bearing counterexample.** DREAM's saturated throughput is
~1870 rt/s and rock-stable across runs; C BEAM does ~98k-131k rt/s. The gap is
~52-70x -- the SAME order as the fib/sieve dispatch microbenches. The
synchronous `pingpong` mode (~1.0x PASS) was latency-bound: each client waited a
full ~41ms RTT before the next ping, so the server was idle most of the time and
the comparison measured RTT, not service rate. Pipeline depth 8 saturates the
server and exposes per-message dispatch + scheduler cost. The ADR-0018 thesis
("dispatch cliff does not carry into the app path") holds for the latency-bound
floor but NOT for the throughput-bound shape.

### Mode: fanout -- PubSub broadcast fan-out (message amplification)

`run_fanout` mounts M subscriber LiveViews on the `acceptance:counter` topic
plus one publisher; the publisher fires K `increment` events, each broadcasting
`{:bump, 1}` to every subscriber, which re-renders and pushes a `diff` (1
publish -> M deliveries). This is the same broadcast->N-subscriber path
`g1b_pubsub_broadcast_crosses_nodes` proves correct, measured single-node for
throughput. Verbatim (8 subscribers, 50 bumps, 3 standalone runs):

```
  metric                         DREAM        C BEAM     ratio  verdict
  deliveries/sec                2108.5        4345.9     2.06x     FAIL   (run 1)
  deliveries/sec                2066.5        4456.9     2.16x     FAIL   (run 2)
  deliveries/sec                2098.8        4304.4     2.05x     FAIL   (run 3)
  fanout p50 (us)              79814.0       25463.0     3.13x     FAIL   (run 1)
  fanout p50 (us)              75052.0       24750.0     3.03x     FAIL   (run 2)
  fanout p50 (us)              75143.0       22711.0     3.31x     FAIL   (run 3)
  errors: DREAM=0 C BEAM=0   (400/400 deliveries every run on both VMs)
```

DREAM delivers all 50*8 = 400 diffs correctly on every run (BEAM-compat
intact), at ~2.0-2.2x lower throughput and ~3x higher fan-out latency than C
BEAM. This is the message-amplification path the bar names ("cross-node PubSub
broadcast, messages/sec"): one publish fans out to N mailbox deliveries + N LV
re-renders + N diff serializations, all per-message dispatch + heap-copy work --
exactly the lever `perf-bar-current` names for ring/sieve. A modest factor
(~2-3x), unlike saturation's ~52-70x, but still over the 1.5x bar.

At 16 subscribers a clean run gave ~3.4x deliveries/s and ~5.4x fan-out p50, but
the measurement is FRAGILE at that scale: mounting 17 LiveViews (each a GET that
on DREAM cold-autoloads the LV dependency closure) can exceed the 1.5s
Presence-heartbeat window (below) before the burst finishes, collapsing the
delivery count. 8 subscribers is the scale that measures reliably on DREAM.

### Mode: presence -- BLOCKED on DREAM (real Tracker bug)

`run_presence_churn` drives join/leave churn (each `Presence.track`/untrack ->
`presence_diff`). On C BEAM it runs cleanly; on DREAM it cannot be measured
because the Phoenix.Tracker heartbeat crashes once 2+ presences are tracked:

```
** (FunctionClauseError) no function clause matching in
   Phoenix.Tracker.State.down_replicas/1
   Phoenix.Tracker.State.down_replicas({nonode@nohost, 1781453297627496})
     state.ex:667 (called from clocks/1, push_delta_generation/2, handle_info/2)
```

`down_replicas/1` is `for {replica, :down} <- replicas, do: replica` over the
`replicas` MAP. The crash arg is the bare KEY tuple `{nonode@nohost, vsn}`, not
a `{key, value}` pair -- DREAM's map-comprehension generator (`for {k, v} <-
map`) is yielding the wrong shape on this map, so the generator pattern fails.
This is an **interp/maps bug** (outside this lane: acceptance/bench/scripts),
not a driver or app bug. It fires on the Tracker's 1500ms heartbeat, ~1.5s after
the second presence appears, which is why the fan-out burst is timed to complete
inside that window. It also matches the symptom family in
`docs/process/tracker-noproc-investigation.md`. Filed as the blocker below.

## Re-measurement after the binary-share + copy_into-immediate landings (2026-06-14, slot-2 measurement lane)

Two messaging-cost changes landed AFTER the numbers above and were expected to
move the fan-out path (which pays one heap-copy per subscriber delivery):

1. **Large refc-binary message-copy share** (`docs/crates/dreamvm-term.md`):
   binaries over the on-heap limit (`ONHEAP_BINARY_LIMIT` = 64 B) are now shared
   across the copy boundary via an `Arc<Boxed>` refcount bump instead of a
   byte-copy. `term_copy` criterion: binary1m **~15.1 us -> ~10.7 ns (~1400x)**,
   binary64k ~617 ns -> ~11 ns. **binary64 stays ~27-29 ns -- on-heap, still
   copied inline** (it is below the share cutoff).
2. **`copy_into` immediate fast path** -- bare-word terms short-circuit the
   arena-copy setup.

This lane rebuilt the shipped flip-ON release (`default = ["unsafe-arena"]`,
binary-share commit in branch history) and re-ran `MODE=fanout` (standalone, the
valid-DREAM-number invocation) + the default `pingpong`+`saturation` set against
the same OTP 29.0.1 oracle. Verbatim.

### fanout re-measured -- 8 subscribers, 50 bumps, 3 standalone runs

```
  metric                         DREAM        C BEAM     ratio  verdict
  deliveries/sec                2049.9        4469.9     2.18x     FAIL   (run 1)
  deliveries/sec                2081.9        4459.2     2.14x     FAIL   (run 2)
  deliveries/sec                1937.4        4333.2     2.24x     FAIL   (run 3)
  fanout p50 (us)              82818.0       24204.0     3.42x     FAIL   (run 1)
  fanout p50 (us)              82388.0       24204.0     3.40x     FAIL   (run 2)
  fanout p50 (us)              81603.0       25468.0     3.20x     FAIL   (run 3)
  fanout p99 (us)             128036.0       41348.0     3.10x     FAIL   (run 1)
  errors: DREAM=0 C BEAM=0   (400/400 deliveries every run on both VMs)
```

### saturation + pingpong re-measured -- 16 clients, pipeline 8, 5000ms, 2 runs

```
  metric                         DREAM        C BEAM     ratio  verdict
  pp throughput (rt/s)           365.0         378.4     1.04x     PASS   (run A)
  pp throughput (rt/s)           368.1         378.8     1.03x     PASS   (run B)
  pp latency p50 (us)          42518.0       41007.0     1.04x     PASS   (run A)
  sat throughput rt/s           1829.9      117881.4    64.42x     FAIL   (run A)
  sat throughput rt/s           1799.9      114199.2    63.45x     FAIL   (run B)
  sat latency p50 (us)         63872.0         491.0   130.09x     FAIL   (run A)
  sat latency p50 (us)         66070.0         540.0   122.35x     FAIL   (run B)
  errors: DREAM=0 C BEAM=0
```

### The binary-share moved fan-out by ZERO -- and that is the load-bearing finding

| Sub-workload | prior ratio          | re-measured ratio    | delta from binary-share |
|--------------|----------------------|----------------------|-------------------------|
| fanout rate  | ~2.0-2.2x            | **~2.14-2.24x**      | **none (within noise)** |
| fanout p50   | ~3.0-3.3x            | **~3.20-3.42x**      | **none (within noise)** |
| saturation rate | ~52-70x           | **~63-64x**          | **none (within noise)** |
| saturation p50  | ~105-112x         | **~122-130x**        | none (within noise)     |
| pingpong rate   | ~1.0-1.1x         | **~1.03-1.04x**      | flat (still PASS)       |

The ~1400x binary-copy win is real and enormous on the `term_copy` microbench,
but it does **not move the Phoenix fan-out path one bit**. The reason is in the
payload shapes, verified against the app source (`page_live.ex`):

- **The broadcast term is `{:bump, 1}`** (`page_live.ex:56`) -- a 2-tuple of an
  atom and a small integer. That is the message `copy_into`-ed into each of the
  N subscriber mailboxes. It is NOT a binary at all; it is a tiny on-heap tuple
  (the `1` already takes the `copy_into` immediate fast path). The binary-share
  branch is never reached.
- **The diff frame is the changed counter** (`render/1`:
  `<div id="counter">{@count}</div>`) -- the LV diff is a few bytes of JSON
  (`{"0":"N"}`-ish). Serialized that is an **on-heap binary under 64 B**, which
  the term.md note explicitly says is **still copied inline** (binary64 ~27-29
  ns, unchanged). Below the share cutoff by construction.

So real Phoenix PubSub/LiveView fan-out at this payload size sees no benefit
from the large-binary share: every message on the path is either a small term
or a sub-64-B binary, both still copied. The binary-share win lands on a
**different** workload -- large JSON frames (>64 B), big LiveView assigns, file
or asset payloads -- not the small-diff counter fan-out the rig drives.

### Payload size is NOT tunable in the rig (docs-only lane)

The fan-out payload (`{:bump, 1}` + the counter diff) is fixed by the
`dream_acceptance` app; `BUMPS` controls broadcast *count*, not *size*, and the
`ws-load-client` driver exposes no `--payload-size` knob. Adding one is a
crate-source change (out of this measurement lane's scope). The right framing of
the binary-share win for fan-out is therefore **conditional**: it benefits
fan-out *of large payloads* (the share scales with payload size); the
small-diff counter path the rig measures is below the cutoff and is unmoved.
A payload-size sweep is the follow-on that would quantify the crossover -- filed
below.

### Decomposing the residual -- it is DISPATCH-bound, not copy-bound

With the copy half now proven NOT to be the fan-out lever, the residual
decomposes as follows. Per delivery on the fan-out path the VM pays:

1. **PubSub broadcast walk** -- one `Phoenix.PubSub.broadcast` looks up the
   topic's subscriber set (an ETS registry) and sends `{:bump, 1}` to each of N
   subscriber pids. N mailbox enqueues.
2. **N mailbox copies** -- each enqueue `copy_into`s the `{:bump, 1}` 2-tuple
   into the target process heap. Tiny + immediate-fast-pathed; **this is the
   only "copy" cost and it is already minimal** (the binary-share doesn't touch
   it; the immediate fast path already does).
3. **N process wakeups + scheduler hand-offs** -- each subscriber LV is
   scheduled, runs `handle_info({:bump, by}, ...)` -> `update(:count)`.
4. **N LiveView re-renders + diff computations** -- the heaviest interpreted
   work: `Phoenix.LiveView.Diff` walks the template, computes the changed
   fragment. Pure interpreted Elixir, all dispatch.
5. **N JSON serializations + N WS frames** -- Jason encodes the diff to a small
   binary; Bandit frames it. Interpreted serialize + IO.

Steps 3-5 are **interpreter dispatch + scheduler hand-off**, not copy. The
copy (step 2) was the *hypothesised* lever the binary-share would attack, and
the re-measurement proves it was the wrong hypothesis for this payload size:
moving copy from ~enormous-on-large-binaries to O(1) changed the fan-out ratio
by zero, because the fan-out path never carried a large binary. **The fan-out
residual is the same dispatch cliff that bounds fib/sieve/saturation, paid N
times per publish over the per-LV re-render + diff + serialize path** -- exactly
the "per-message dispatch + heap-copy work, the lever `perf-bar-current` names
for ring/sieve" that the original doc already suspected, now confirmed by the
null result of the copy fix.

Saturation tells the same story even more sharply: it carries NO binaries at all
(ping/pong is a fixed `"ping"`/`{"pong":true}` text frame), so the ~63-64x gap
is **100% per-message dispatch + scheduler**, and the binary-share predictably
moved it by zero. Saturation is the cleanest single-number proxy for the
dispatch cliff carried into the application path.

### Headline: the messaging gap is DISPATCH-bound, not copy-bound

**After the ~1400x large-binary-copy win, the Phoenix messaging gap (fan-out
~2.2x, saturation ~64x) is unchanged. The fan-out and saturation residuals are
the interpreter dispatch cliff (per-delivery re-render + diff + serialize +
scheduler hand-off), not message-copy cost.** The binary-share is a huge
*absolute* win and the correct fix for large-payload fan-out, but at the
small-diff payload the rig drives it lands below the cutoff and does NOT flip
the Class-1 bar. The copy lever is spent for this workload; the remaining lever
is the dispatch-encoding / IR-count attack (ADR 0018) + the scheduler/mailbox
hand-off path -- the same lever that bounds the compute microbenches. Closing
fan-out/saturation needs the dispatch cliff addressed, not more copy work.

### Follow-on filed -- payload-size fan-out sweep

The binary-share win's *crossover payload size* for fan-out is unmeasured: the
rig has no `--payload-size` knob, so the small-diff counter path (below 64 B) is
the only fan-out shape measurable today. A follow-on (crate-source, not this
lane) would add a tunable broadcast-payload size to `ws_load.rs` + the
`dream_acceptance` app and sweep it, to find the payload size at which the
binary-share starts moving fan-out (predicted: just above 64 B, growing
sharply with size). That quantifies which real Phoenix workloads (large
assigns, big JSON frames) the binary-share actually helps. Filed to the
acceptance/rig backlog.

## Scheduler-count confound + matched-scheduler re-measurement (2026-06-14, scheduler-confound lane)

The CORRECTION box at the top of this doc summarises the finding; this section
records the evidence and the new measurements verbatim.

### The confound: DREAM defaulted to 1 scheduler, C BEAM to 32

The rig (before this lane) passed no `+S` to either VM, so each used its own
default. OTP `erl` defaults `+S` to the logical-core count; the DREAM daemon
defaults `config.scheduler.scheduler_count` to **1** (`daemon_cmd.rs`, the
`unwrap_or(1)`). On this 32-core host that means the saturation run compared
**DREAM on 1 BEAM scheduler vs C BEAM on 32** -- an apples-to-oranges
throughput comparison for a throughput-bound workload.

Confirmed empirically (not asserted):

- **C BEAM**: `erl +S 1 -eval 'erlang:system_info(schedulers_online)'` -> `1`;
  `+S 32` -> `32`. Default (no flag) -> `32` (= ncpu).
- **DREAM**: the dist-less daemon spawns its scheduler OS threads in
  `drive_scheduler_until_signal` (one `dreamvm-scheduler-N` thread per `+S`).
  Counting `/proc/<pid>/task` on the daemon's exact rig-boot shape:
  default (no `+S`) and `+S 1` -> **34** OS threads, **0** sibling scheduler
  threads (N=1); `+S 32` -> **65** OS threads, **31** named sibling scheduler
  threads (+ the primary = 32). The `+S` flag parses into
  `vm_flags.schedulers` -> `config.scheduler.scheduler_count` -> the N-thread
  `SchedulerSet` (`vm_config.rs`, `daemon_cmd.rs`). So the rig's DREAM leg ran
  on exactly **1** scheduler; the wiring to lift it is live.

  (Note: `daemon_cmd.rs` still logs a stale "multi-scheduler is a v0.6 target
  (single-scheduler at v0.5)" INFO line on `+S`; the text is outdated -- the
  N-thread set IS spawned -- but it is harmless. Flagged for cleanup, not
  touched in this docs/rig lane.)

### `+S` is now a rig knob (`SCHEDULERS` env)

`scripts/perf-phoenix-liveview-load.sh` gained a `SCHEDULERS` env var that
passes `+S N` to BOTH legs (DREAM via `daemon -- +S N`, C BEAM via `erl +S N`),
so the comparison can be taken at a matched count. Unset (the default) preserves
the prior each-VM-default behaviour but the printed header now flags it
`MISMATCHED`. `SCHEDULERS=1` is the honest single-thread isolation;
`SCHEDULERS=32` is the full-parallelism gate (currently blocked on DREAM -- see
below).

### Matched `+S 1` vs `+S 1` -- the honest dispatch-cost isolation

16 clients, pipeline 8, 5000ms. Both VMs single-threaded -> zero parallelism
confound -> the ratio is the pure per-message dispatch + copy + mailbox cost.
Verbatim (two runs + the standalone fanout):

```
  metric                         DREAM        C BEAM     ratio  verdict
  pp throughput (rt/s)           369.0         380.6     1.03x     PASS
  pp latency p50 (us)          42037.0       41013.0     1.02x     PASS
  sat throughput rt/s           1863.7       48667.3    26.11x     FAIL   (run 1)
  sat throughput rt/s           1731.4       47025.3    27.16x     FAIL   (run 2)
  sat latency p50 (us)         62840.0        2481.0    25.33x     FAIL   (run 1)
  sat latency p50 (us)         68743.0        2484.0    27.67x     FAIL   (run 2)
  sat latency p99 (us)        169292.0        4133.0    40.96x     FAIL   (run 1)
  errors: DREAM=0 C BEAM=0
```

```
  metric (fanout, 8 subs, 50 bumps, +S 1 standalone)
                                 DREAM        C BEAM     ratio  verdict
  deliveries/sec                1808.8        4234.8     2.34x     FAIL
  fanout p50 (us)              99950.0       23572.0     4.24x     FAIL
  fanout p99 (us)             138317.0       42146.0     3.28x     FAIL
  errors: DREAM=0 C BEAM=0   (400/400 deliveries both VMs)
```

Reading:

- **Saturation: ~26-27x at matched `+S 1`** (was ~52-70x at 1-vs-32). DREAM's
  saturated throughput is ~1730-1870 rt/s, IDENTICAL to its number in every
  prior run (it was always on 1 scheduler). C BEAM's drops from ~98-131k (32
  sched) to ~47-49k (1 sched) -- a ~2-2.7x parallel-scaling factor. Removing C
  BEAM's parallelism HALVES the gap, confirming roughly half the original
  ~52-70x was the scheduler-default confound. **But the residual ~26x is the
  pure single-thread dispatch gap, still the SAME order as fib/sieve, still a
  hard FAIL.** The dispatch cliff is real, not a measurement artifact.
- **fan-out: ~2.34x deliveries, ~4.24x p50 at matched `+S 1`** -- unchanged
  from the original ~2.0-2.2x. fan-out was NEVER a scheduler artifact: at 8
  subscribers neither VM parallelises the fan-out much, so matching schedulers
  does not move it. It is a genuine ~2-3x dispatch-bound gap.
- **pingpong: ~1.03x PASS** -- the latency-bound floor holds at matched
  schedulers (it always did; it is RTT-bound, not throughput-bound).

### Multi-scheduler under WS load is BROKEN -- `+S 32` vs `+S 32` cannot be measured

The honest full-parallelism comparison (DREAM `+S 32` vs C BEAM `+S 32`) is
**blocked by a real DREAM multi-scheduler defect**: the dist-less daemon at N>1
does not service inbound WebSocket traffic.

Observed (all reproducible):

- `+S 32`, 16 clients: **every client errors, 0 roundtrips**, and the daemon
  emits "shutdown complete" almost immediately followed by a storm of ~30+
  `PANIC ... A Tokio 1.x context was found, but it is being shutdown` (the N=32
  sibling scheduler threads touch tokio timers after the runtime began tearing
  down) -> repeated `erl_crash.dump` writes.
- Isolated to load, not boot: `+S 32` **idle** with the app started stays alive
  8s+ with **0 panics**. The teardown is TRIGGERED by inbound WS traffic.
- `+S 32`, **1 client, pipeline 1**: the daemon does NOT crash, but the single
  client still gets **0 roundtrips / 1 error / a ~15s timeout**. The TCP connect
  succeeds (the port is bound) but the TLS+WS handshake never completes -- the
  request never reaches the app (no further daemon log activity after boot).

Diagnosis (from the daemon source + the symptom): the dist-less N>1 path spawns
N scheduler OS threads over the shared `Arc<Environment>`, but the inbound-IO
serving path (Bandit / ThousandIsland acceptor + per-connection handler
processes driven by mio readiness) is not correctly driven across siblings: a
connection-handler process scheduled on a sibling never makes progress on its
socket, so the handshake stalls; under multi-connection load the stall escalates
into a teardown + the sibling-thread tokio-shutdown panic storm. The primary
drive thread also lacks the `park_for_io` backoff the siblings have (it busy-
loops on `Drained`), a separate smell on the same path.

**This is a critical, loud finding: DREAM multi-scheduler is NOT production-ready
for IO-bound inbound serving.** It is the gating reason the `+S 32`-vs-`+S 32`
fair-parallelism number cannot be produced today; it must be fixed before DREAM
can claim parallel-throughput parity (or before its default `+S` can be raised
to ncpu to match OTP). The N=1 path (the shipped default, and what the
acceptance suite + every differential oracle exercises) is unaffected and
remains correct. Filed as a blocker below.

## Reading the numbers

- **The absolute p50 (~44ms) is the synchronous round-trip pattern, not a VM
  deficit.** Each client sends one ping and waits for its pong before the
  next, so per-client throughput is bounded by RTT, and 16-32 clients share
  the box. The shape is identical on both VMs (C BEAM p50 ~41-44ms too), so
  the comparison is apples-to-apples -- the ratio is what gates, and it is at
  or below parity.
- **DREAM scales BETTER from 16 to 32 clients than C BEAM here.** DREAM
  throughput 339.7 -> 695.8 rt/s (~2.05x), C BEAM 374.8 -> 475.6 rt/s
  (~1.27x). On this host DREAM's multi-scheduler + the flip-ON collector
  handled the added concurrency with more headroom; p99 went the right way
  (DREAM 59ms -> 73ms vs C BEAM 42ms -> 110ms). One run on a shared box is not
  a release-grade claim, but the direction is unambiguous: DREAM is at least
  at parity, and pulls ahead under more concurrency.
- **The ADR-0018 thesis holds for the synchronous floor, but NOT under
  saturation.** On the latency-bound ping/pong the application path is at
  parity (fib's ~46x dispatch cliff does not bite when the client waits a full
  RTT between requests). But the saturation mode (pipeline 8) makes the same
  workload throughput-bound and the gap jumps to ~52-70x -- the SAME order as
  fib/sieve. So "the dispatch-dominated microbench is not a representative
  production path" is only half-true: it is not representative of the
  *latency-bound* request shape, but it IS representative of the
  *throughput-bound* (saturation) and *message-amplified* (fan-out) shapes the
  bar also names. The synchronous-floor PASS and the saturation FAIL are both
  real; which one gates depends on whether the production workload is
  latency-bound or throughput-bound.

## Honest scope -- what is and is NOT measured

MEASURED (all on both VMs, same app bytes, real Phoenix supervision tree, real
serializer, real Bandit WS framing, real mailbox + GC + scheduler substrate):
- **pingpong** -- synchronous Phoenix.Channel round-trip throughput + p50/p99
  latency under concurrency. PASS (~1.0-1.1x). The latency-bound floor.
- **saturation** -- concurrent-in-flight ping/pong (pipeline 8). FAIL (~52-70x
  throughput, ~105-112x p50). The throughput knee; the dispatch counterexample.
- **fanout** -- PubSub broadcast fan-out (1 publish -> N LV re-render diffs).
  FAIL (~2.0-2.2x deliveries/s, ~3.0-3.3x fan-out p50, stable at 8 subs).

NOT MEASURED / BLOCKED (remaining Class-1 gaps):
- **Presence churn -- BLOCKED on DREAM** by the Phoenix.Tracker heartbeat crash
  (a map-comprehension interp bug; see the presence-mode section). The
  `run_presence_churn` driver exists and runs on C BEAM; it cannot produce a
  DREAM number until the interp bug is fixed. This is the honest "first
  counterexample / blocker", not a missing rig.
- **Browser render / LiveView diff.** No headless browser; the rig drives the
  server-side LiveView mount + re-render + diff path (the heavier server path,
  via the fanout mode), not a real browser event loop.
- **Cross-node fan-out / presence.** Measured single-node here for throughput;
  `tests/cluster.rs` proves the cross-node versions correct. A multi-node churn
  rig (`start_cluster_with_acceptance_app` under load) is a heavier follow-on.
- **Rolling reload mid-traffic.** Acceptance proves correctness
  (`g1b_rolling_reload`); a latency-variance-under-reload measurement is owed.

## Blocker filed -- multi-scheduler (N>1) does not serve inbound WS traffic

The dist-less DREAM daemon at `+S N` (N>1) accepts the TCP connect (port binds)
but never completes the TLS+WS handshake -- the request never reaches the app.
Under multi-connection load this escalates into an immediate "shutdown complete"
+ a storm of `PANIC ... A Tokio 1.x context was found, but it is being shutdown`
from the sibling scheduler threads (crashdumps written repeatedly). Isolated to
inbound IO load (an `+S 32` daemon idle with the app started stays up cleanly;
1 client gets 0 roundtrips + a 15s timeout with no crash; 16 clients crash the
node). Root area: the N>1 inbound-IO serving path (Bandit/ThousandIsland
acceptor + per-connection handler processes driven by mio readiness) is not
correctly driven across sibling schedulers; the primary drive thread also
busy-loops on `Drained` without the siblings' `park_for_io` backoff. **This
blocks the fair `+S 32` vs `+S 32` parallel-throughput measurement and is the
gating defect for any "DREAM multi-scheduler is production-ready" claim.** The
shipped N=1 default path (and all differential oracles) is unaffected. Routed to
the sched/process/cli multi-scheduler lane (out of acceptance/bench/scripts
scope). See the readiness-audit Gate-2 box + the backlog.

## Blocker filed -- Phoenix.Tracker map-comprehension crash

`for {k, v} <- replicas_map` in `Phoenix.Tracker.State.down_replicas/1` yields
the bare key tuple instead of `{key, value}` on DREAM, raising
`FunctionClauseError` on the Tracker's multi-presence heartbeat (`nonode@nohost`
single-node). Repro: `MODE=fanout CLIENTS=2 BUMPS=4` with the publish settle
raised above 1500ms, or `MODE=presence`. This blocks Presence-churn measurement
and bounds fan-out to a <1.5s burst. Routed to the interp/maps lane (out of
acceptance/bench/scripts scope). See the backlog Class-1 entry.

## Rig invocation

```bash
# default modes (pingpong + saturation -- the two robust in sequence)
scripts/perf-phoenix-liveview-load.sh

# fanout / presence MUST run STANDALONE against a fresh daemon for a valid
# DREAM number: their burst has to beat the ~1.5s Tracker-heartbeat-crash
# window, which a preceding 5s load mode would blow.
MODE=fanout CLIENTS=8 BUMPS=50 scripts/perf-phoenix-liveview-load.sh
MODE=presence scripts/perf-phoenix-liveview-load.sh   # BLOCKED on DREAM (bug)

# tune load: clients/subscribers, duration, pipeline depth, bumps, churns
CLIENTS=16 DURATION_MS=5000 PIPELINE=8 scripts/perf-phoenix-liveview-load.sh

# MATCHED scheduler count (the fair comparison). Unset = each VM's own default
# (erl=ncpu, dream daemon=1 -- MISMATCHED, the original confound).
SCHEDULERS=1  scripts/perf-phoenix-liveview-load.sh   # both single-threaded (dispatch isolation)
SCHEDULERS=32 scripts/perf-phoenix-liveview-load.sh   # both full-parallel (BLOCKED on DREAM N>1 WS bug)

# every mode in one daemon (fanout/presence then unreliable on DREAM)
MODE=all scripts/perf-phoenix-liveview-load.sh

# point at a prebuilt binary, keep the temp dir
DREAM_BIN=/path/to/dreamvm-cli KEEP_TMP=1 scripts/perf-phoenix-liveview-load.sh
```

Prerequisite: `just acceptance-fixtures` (builds the Phoenix app ebins). The
rig builds the release `dreamvm-cli` and the `ws-load-client` driver itself.

## Verdict for the v0.6 perf gate

**Workload class 1 (Phoenix LiveView under load): the synchronous floor PASSES;
saturation + fan-out FAIL the 1.5x bar; Presence churn is blocked on a DREAM
interp bug.** Of the four Class-1 sub-workloads, 3 are now measured on DREAM
(was 1) and the verdict is mixed:

| Sub-workload          | ratio (DREAM vs C BEAM)          | verdict |
|-----------------------|----------------------------------|---------|
| pingpong (sync floor) | ~1.0-1.1x throughput + latency   | PASS    |
| saturation (`+S 1` vs `+S 1`) | **~26-27x** throughput, ~25-28x p50 | FAIL |
| fanout (`+S 1` vs `+S 1`) | ~2.34x rate, ~4.24x latency  | FAIL    |
| presence churn        | not measurable (Tracker crash)   | BLOCKED |
| saturation (`+S 32` vs `+S 32`) | not measurable (DREAM N>1 WS bug) | BLOCKED |

(**Corrected 2026-06-14, scheduler-confound lane.** The earlier saturation
numbers (~63-64x throughput, ~122-130x p50) were DREAM-on-1-scheduler vs
C-BEAM-on-32 -- the rig passed no `+S` and the VMs' defaults differ (erl=ncpu,
dream daemon=1). At a MATCHED `+S 1` the saturation gap is ~26-27x: removing
C BEAM's 32-way parallelism halves the gap but does NOT close it -- the pure
single-thread dispatch gap is ~26x, the SAME order as fib/sieve. fan-out is
unchanged (never a scheduler artifact). The fair `+S 32` vs `+S 32` number is
BLOCKED on a DREAM multi-scheduler IO-serving bug, see the blocker above.)

(Re-measured 2026-06-14 after the binary-share + copy_into-immediate landings:
fanout + saturation unchanged within noise -- the messaging gap is
dispatch-bound, not copy-bound. See the re-measurement section above.)

**The earlier "Gate-2 app-workload PASSES" headline was true only for the
latency-bound synchronous floor.** Under saturation (throughput-bound) and
fan-out (message-amplified) -- the dimensions the bar's "messages/sec" and
"sessions at saturation" bullets actually name -- DREAM is over the bar. At a
MATCHED single scheduler the saturation gap is ~26x (corrected from the
confounded ~52-70x; see the scheduler-confound section) -- still the SAME order
as the dispatch microbenches. So the dispatch cliff DOES carry into the
application path once the workload stops being RTT-bound; the scheduler-default
confound exaggerated it ~2x but did not create it. The lever is the same one
`perf-bar-current` names: dispatch-encoding/IR-count + per-message mailbox/copy,
not the JIT. fan-out's ~2-3x is the within-reach part; saturation's ~26x is the
hard part and is the real Class-1 perf story for v0.6. (Separately, the fair
`+S 32` vs `+S 32` parallel-throughput number is blocked on a DREAM N>1
WS-serving bug -- DREAM cannot yet use multiple schedulers to serve inbound load
at all, which must be fixed before parallel-throughput parity can even be
attempted.)
