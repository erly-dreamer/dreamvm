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
| saturation (pipeline) | ~52-70x throughput, ~105-112x p50| FAIL    |
| fanout (PubSub amp.)  | ~2.0-2.2x rate, ~3.0-3.3x latency| FAIL    |
| presence churn        | not measurable (Tracker crash)   | BLOCKED |

**The earlier "Gate-2 app-workload PASSES" headline was true only for the
latency-bound synchronous floor.** Under saturation (throughput-bound) and
fan-out (message-amplified) -- the dimensions the bar's "messages/sec" and
"sessions at saturation" bullets actually name -- DREAM is over the bar, the
saturation gap being the SAME ~50-70x order as the dispatch microbenches. So
the dispatch cliff DOES carry into the application path once the workload stops
being RTT-bound. The lever is the same one `perf-bar-current` names:
dispatch-encoding/IR-count + per-message mailbox/copy, not the JIT. fan-out's
~2-3x is the within-reach part; saturation's ~50-70x is the hard part and is the
real Class-1 perf story for v0.6.
